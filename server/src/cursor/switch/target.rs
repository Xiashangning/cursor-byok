//! Local/Official switch target and checkpoint preparation.
//!
//! Preparation runs after the old source has drained and before target
//! dispatch. It owns checkpoint validation/export evidence, the Official to
//! Local reconcile barrier and its temporary pre-dispatch route, and the typed
//! values handed to the HTTP dispatch path.

use std::{sync::Arc, time::Duration};

use base64::Engine;
use serde_json::{json, Value};

use crate::{
    cursor::{
        switch::{
            checkpoint::validate_canonical_checkpoint, validate_bridge_blobs, BlobRoute,
            BlobRouteGuard, Checkpoint, SourceContext, SourceTurn, SwitchCoordinator, SwitchPhase,
            SwitchTicket,
        },
        transport::{TransportHandle, TransportRegistry},
    },
    local_loop::{metadata::ResolvedModel, Frame, FrameType},
    model::{ModelSelection, SelectionParameters},
    store::RouteKind,
    Error, Result,
};

#[derive(Clone, Debug, Default)]
pub struct ClientCheckpoint {
    pub history: Option<Vec<u8>>,
    pub blobs: Vec<(Vec<u8>, Vec<u8>)>,
}

impl ClientCheckpoint {
    fn history_bytes(&self) -> &[u8] {
        self.history.as_deref().unwrap_or_default()
    }

    fn validate(&self, expected: Option<&str>) -> Result<Option<String>> {
        validate_canonical_checkpoint(self.history_bytes(), &self.blobs, expected)
    }
}

pub struct TargetInput {
    pub request_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub seqno: i64,
    pub selection: ModelSelection,
    pub checkpoint: ClientCheckpoint,
    /// Resolved request identity for the Local barrier and dispatch.
    pub conversation_identity: Value,
}

pub struct LocalTarget {
    pub pre_dispatch: Option<Arc<TransportHandle>>,
    pub blob_guard: Option<BlobRouteGuard>,
    pub selection: Value,
    pub fingerprint: String,
    pub conversation_identity: Value,
}

pub struct OfficialTarget {
    pub model: String,
    pub parameters: SelectionParameters,
    pub history: Option<Vec<u8>>,
    pub blobs: Vec<(Vec<u8>, Vec<u8>)>,
}

pub enum PreparedTarget {
    Local(LocalTarget),
    Official(OfficialTarget),
}

struct BarrierResult {
    last_event_id: Option<String>,
    history: Option<Vec<u8>>,
}

pub async fn prepare(
    registry: &TransportRegistry,
    switches: &SwitchCoordinator,
    context: &SourceContext,
    ticket: &SwitchTicket,
    input: TargetInput,
) -> Result<PreparedTarget> {
    if matches!(&input.selection, ModelSelection::Local { .. }) {
        prepare_local(registry, switches, context, ticket, input)
            .await
            .map(PreparedTarget::Local)
    } else {
        prepare_official(registry, switches, context, ticket, input)
            .await
            .map(PreparedTarget::Official)
    }
}

async fn prepare_local(
    registry: &TransportRegistry,
    switches: &SwitchCoordinator,
    context: &SourceContext,
    ticket: &SwitchTicket,
    input: TargetInput,
) -> Result<LocalTarget> {
    let recorded = context.recorded.as_ref();
    let official_recorded = recorded.is_some_and(|source| source.route == RouteKind::Official);
    validate_local_target_checkpoint(context, &input.checkpoint)?;
    if official_recorded && context.active.is_some() {
        switches.set_phase(&input.session_id, SwitchPhase::Barrier);
        let mut pre_dispatch = PreDispatchRoute::register(
            registry,
            &input.request_id,
            &input.session_id,
            &input.turn_id,
            input.seqno,
        )
        .await;
        let handle = pre_dispatch.handle();
        let guard = switches
            .open_blob_route(BlobRoute {
                handle: Arc::clone(&handle),
            })
            .await;
        let barrier: Result<(Value, String)> = async {
            let (selection, fingerprint) = resolve_local(registry, input.selection.clone()).await?;
            let expected = expected_cancellation(ticket, recorded).ok_or_else(|| {
                Error::Protocol(
                    "switch-retry-required: Official source identity is unavailable".into(),
                )
            })?;
            let open = barrier_open(
                true,
                "switch",
                input.checkpoint.history_bytes(),
                &selection,
                &fingerprint,
                &input.conversation_identity,
            );
            let response = registry
                .bridge()
                .checkpoint_barrier(
                    Some(&input.request_id),
                    Some(&input.session_id),
                    Some(&input.turn_id),
                    &ticket.switch_id,
                    ticket.revision,
                    "reconcile_client",
                    Some(expected),
                    Some(open),
                )
                .await?;
            barrier_evidence(
                &response.frame,
                response.blobs,
                "switch-retry-required: reconcile barrier returned no history",
            )?;
            Ok((selection, fingerprint))
        }
        .await;
        return match barrier {
            Ok((selection, fingerprint)) => {
                pre_dispatch.disarm();
                Ok(LocalTarget {
                    pre_dispatch: Some(handle),
                    blob_guard: Some(guard),
                    selection,
                    fingerprint,
                    conversation_identity: input.conversation_identity,
                })
            }
            Err(error) => {
                drop(guard);
                discard_pre_dispatch(registry, &input.request_id, &handle, &error.to_string())
                    .await;
                pre_dispatch.disarm();
                Err(error)
            }
        };
    }
    let (selection, fingerprint) = resolve_local(registry, input.selection).await?;
    Ok(LocalTarget {
        pre_dispatch: None,
        blob_guard: None,
        selection,
        fingerprint,
        conversation_identity: input.conversation_identity,
    })
}

async fn prepare_official(
    registry: &TransportRegistry,
    switches: &SwitchCoordinator,
    context: &SourceContext,
    ticket: &SwitchTicket,
    input: TargetInput,
) -> Result<OfficialTarget> {
    let recorded = context.recorded.as_ref();
    let old_route = registry
        .store()
        .conversation_route(&input.session_id)
        .await?
        .map(|route| route.route)
        .unwrap_or(RouteKind::Official);
    let source_route = recorded.map(|source| source.route).unwrap_or(old_route);
    if source_route == RouteKind::Official {
        switches.set_phase(&input.session_id, SwitchPhase::Barrier);
        let last = validate_official_target_checkpoint(recorded, &input.checkpoint)?;
        // A restart clears the in-memory source but not the durable
        // projection. Adopt the client checkpoint's old request id.
        if recorded.is_none() {
            if let Some(request_id) = last {
                switches.record_source(
                    &input.session_id,
                    SourceTurn {
                        request_id,
                        turn_id: String::new(),
                        route: RouteKind::Official,
                    },
                );
            }
        }
    }
    if source_route == RouteKind::Local {
        switches.set_phase(&input.session_id, SwitchPhase::Barrier);
        // Validate the runtime export and close the Local capability before
        // Official dispatch. Only the client snapshot supplies target history
        // and its blob closure.
        match export_latest(
            registry,
            switches,
            &input.session_id,
            &input.request_id,
            &input.turn_id,
            ticket,
        )
        .await
        {
            Ok(_) => {}
            Err(error) if is_stale_session(&error) => {}
            Err(error) => return Err(error),
        }
    }
    validate_official_target_checkpoint(None, &input.checkpoint)?;
    Ok(OfficialTarget {
        model: input.selection.id().to_owned(),
        parameters: input.selection.parameters().clone(),
        history: input.checkpoint.history,
        blobs: input.checkpoint.blobs,
    })
}

fn validate_local_target_checkpoint(
    context: &SourceContext,
    checkpoint: &ClientCheckpoint,
) -> Result<()> {
    if context.active.is_some() {
        return Ok(());
    }
    let Some(source) = context
        .recorded
        .as_ref()
        .filter(|source| source.route == RouteKind::Official)
    else {
        return Ok(());
    };
    checkpoint.validate(Some(&source.request_id))?;
    Ok(())
}

fn validate_official_target_checkpoint(
    recorded: Option<&SourceTurn>,
    checkpoint: &ClientCheckpoint,
) -> Result<Option<String>> {
    checkpoint.validate(recorded.map(|source| source.request_id.as_str()))
}

async fn export_latest(
    registry: &TransportRegistry,
    switches: &SwitchCoordinator,
    session_id: &str,
    request_id: &str,
    turn_id: &str,
    ticket: &SwitchTicket,
) -> Result<Checkpoint> {
    let _gate = switches.blob_lock().await;
    let reply = registry
        .bridge()
        .checkpoint_barrier(
            Some(request_id),
            Some(session_id),
            Some(turn_id),
            &ticket.switch_id,
            ticket.revision,
            "export_latest",
            None,
            None,
        )
        .await?;
    barrier_evidence(
        &reply.frame,
        reply.blobs,
        "switch-retry-required: export returned no history",
    )
}

fn barrier_evidence(
    frame: &Frame,
    blobs: Vec<crate::local_loop::bridge::SwitchBlob>,
    missing_history: &str,
) -> Result<Checkpoint> {
    let result = parse_barrier_result(frame)?;
    let history = result
        .history
        .ok_or_else(|| Error::Protocol(missing_history.into()))?;
    Ok(Checkpoint {
        history,
        blobs: validate_bridge_blobs(blobs)?,
        last_event_id: result.last_event_id,
    })
}

fn parse_barrier_result(frame: &Frame) -> Result<BarrierResult> {
    if frame.kind() == FrameType::Error {
        return Err(super::switch_frame_error(frame));
    }
    if let Some(error) = frame.bridge_error() {
        return Err(super::result_error(error));
    }
    let history = frame.binary().map(Vec::from);
    Ok(BarrierResult {
        last_event_id: frame.string("last_event_id").map(str::to_owned),
        history,
    })
}

fn is_stale_session(error: &Error) -> bool {
    error.to_string().contains("stale-request")
}

fn expected_cancellation(ticket: &SwitchTicket, source: Option<&SourceTurn>) -> Option<Value> {
    source.map(|source| {
        json!({
            "switch_id": ticket.switch_id,
            "request_id": source.request_id,
            "turn_id": source.turn_id,
            "reason": "model-switch",
        })
    })
}

fn barrier_open(
    allow_create: bool,
    retry_context: &str,
    history: &[u8],
    selection: &Value,
    fingerprint: &str,
    conversation_identity: &Value,
) -> Value {
    json!({
        "allow_create": allow_create,
        "retry_context": retry_context,
        "data_base64": base64::engine::general_purpose::STANDARD.encode(history),
        "model_selection": selection,
        "model_config_fingerprint": fingerprint,
        "conversation_identity": conversation_identity,
        "workspace_override": Value::Null,
    })
}

pub async fn resolve_local(
    registry: &TransportRegistry,
    selection: ModelSelection,
) -> Result<(Value, String)> {
    let directory =
        crate::model_catalog::configured_directory(registry.store(), registry.plugins()).await?;
    let entry = directory
        .require_available(selection.id())
        .map_err(|error| Error::Protocol(error.to_string()))?;
    let resolved = ResolvedModel::from_configured(selection, &entry.model);
    Ok((
        serde_json::to_value(&resolved.selection)?,
        resolved.fingerprint,
    ))
}

/// Registers the pre-dispatch route and removes it if the preparation future is
/// cancelled before the route is handed to the dispatch path.
struct PreDispatchRoute {
    registry: TransportRegistry,
    request_id: String,
    handle: Arc<TransportHandle>,
    armed: bool,
}

impl PreDispatchRoute {
    async fn register(
        registry: &TransportRegistry,
        request_id: &str,
        session_id: &str,
        turn_id: &str,
        initial_seqno: i64,
    ) -> Self {
        let handle = TransportHandle::pending(request_id, session_id, turn_id);
        handle.inbox().mark_initial(initial_seqno);
        let route = Self {
            registry: registry.clone(),
            request_id: request_id.to_owned(),
            handle: Arc::clone(&handle),
            armed: true,
        };
        registry.insert_local(handle).await;
        route
    }

    fn handle(&self) -> Arc<TransportHandle> {
        Arc::clone(&self.handle)
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PreDispatchRoute {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let registry = self.registry.clone();
        let request_id = std::mem::take(&mut self.request_id);
        let handle = Arc::clone(&self.handle);
        runtime.spawn(async move {
            discard_pre_dispatch(
                &registry,
                &request_id,
                &handle,
                "switch request was cancelled",
            )
            .await;
        });
    }
}

/// A Local target reuses the session identity; the caller decides whether a
/// barrier opened it. This helper creates the pre-dispatch route used for
/// client KV GETs during an Official→Local barrier. The first append seqno is
/// consumed here, before any barrier GET can race it, so a fast client reply
/// is contiguous instead of waiting for a frame the inbox never sees.
pub async fn pre_dispatch_handle(
    registry: &TransportRegistry,
    request_id: &str,
    session_id: &str,
    turn_id: &str,
    initial_seqno: i64,
) -> Arc<TransportHandle> {
    let handle = TransportHandle::pending(request_id, session_id, turn_id);
    handle.inbox().mark_initial(initial_seqno);
    registry.insert_local(handle.clone()).await;
    handle
}

/// Fails and removes a temporary pre-dispatch/checkpoint route. Existing
/// subscribers receive the failure terminal; no new subscriber can join.
pub async fn discard_pre_dispatch(
    registry: &TransportRegistry,
    request_id: &str,
    handle: &Arc<TransportHandle>,
    message: &str,
) {
    if !handle.is_terminal() {
        handle.fail_terminal(message).await;
        if tokio::time::timeout(Duration::from_secs(10), handle.wait_terminal())
            .await
            .is_ok()
        {
            registry.remove_local(request_id, handle).await;
            handle.release().await;
            return;
        }
        registry.remove_local(request_id, handle).await;
        let deferred = Arc::clone(handle);
        tokio::spawn(async move {
            deferred.wait_terminal().await;
            deferred.release().await;
        });
        return;
    }
    registry.remove_local(request_id, handle).await;
    handle.release().await;
}

#[cfg(test)]
#[path = "../../tests/unit/cursor/switch_target.rs"]
mod tests;
