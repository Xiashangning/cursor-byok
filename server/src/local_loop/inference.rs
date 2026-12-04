//! Runs provider invocations requested by the Node bridge.
//!
//! The bridge sends 3.27 `InferenceStreamRequest` bytes; this module maps them
//! to `ModelInvocation`, runs the real `ProviderRouter`, and streams
//! `InferenceStreamResponse` bytes back. The wire invocation id stays on the
//! wire; the canonical UUIDs are the Calls/provider identity.
//!
//! One `(lifecycle, inference run)` multiplexes concurrent invocations by wire
//! id. Cancellation is per invocation, finish cancels the whole run, and every
//! provider dispatch owns its own `CallRecorder` through `ProviderRouter`.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};

use futures_util::StreamExt;
use prost::Message;
use serde_json::json;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    cursor::protocol::proto::inference::aiserver::v1 as inference_pb,
    local_loop::{ipc, metadata, FrameType, Lifecycle, OutboundFrame},
    model::{ModelInvocation, ModelSelection, ModelSpec},
    provider::{CatalogModel, ModelEvent, Provider},
    store::Store,
    Error, Result,
};

use super::protocol_projection::{
    extended_usage, model_request, replay_responses, response_for_event, response_info,
    StreamAccumulator,
};

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);

type RunKey = (String, String);

/// The run-request path needs a frame output seam so the rejection tests can
/// assert no provider dispatch without constructing a real Node lifecycle.
pub(crate) trait FrameSink: Send + Sync {
    fn id(&self) -> &str;
    fn send<'a>(
        &'a self,
        frame: OutboundFrame,
    ) -> futures_util::future::BoxFuture<'a, std::result::Result<(), ipc::Error>>;
}

impl FrameSink for Lifecycle {
    fn id(&self) -> &str {
        Lifecycle::id(self)
    }

    fn send<'a>(
        &'a self,
        frame: OutboundFrame,
    ) -> futures_util::future::BoxFuture<'a, std::result::Result<(), ipc::Error>> {
        Box::pin(async move { Lifecycle::send(self, frame).await })
    }
}

struct RunRecord {
    lifecycle_id: String,
    session_id: String,
    resolved: metadata::ResolvedModel,
    state: Mutex<RunState>,
    heartbeat: Mutex<Option<CancellationToken>>,
}

#[derive(Clone, Debug)]
struct FinishedRun {
    session_id: String,
    cancelled_invocation_ids: Vec<String>,
}

#[derive(Default)]
struct RunState {
    finished: Option<Vec<String>>,
    invocations: HashMap<String, InvocationRecord>,
    used: HashSet<String>,
    cancelled: HashSet<String>,
}

#[derive(Debug)]
struct InvocationStart {
    generation: u64,
    cancel: CancellationToken,
}

struct InvocationRecord {
    generation: u64,
    cancel: CancellationToken,
}

impl RunRecord {
    async fn admit_invoke(
        &self,
        wire_id: &str,
        generation: u64,
    ) -> std::result::Result<InvocationStart, &'static str> {
        let mut state = self.state.lock().await;
        if state.finished.is_some() {
            return Err("invocation-finished");
        }
        if !state.used.insert(wire_id.to_owned()) {
            return Err("protocol-error");
        }
        let cancel = CancellationToken::new();
        state.invocations.insert(
            wire_id.to_owned(),
            InvocationRecord {
                generation,
                cancel: cancel.clone(),
            },
        );
        Ok(InvocationStart { generation, cancel })
    }

    async fn complete_invocation(&self, wire_id: &str, generation: u64) {
        let mut state = self.state.lock().await;
        if state
            .invocations
            .get(wire_id)
            .is_some_and(|record| record.generation == generation)
        {
            state.invocations.remove(wire_id);
        }
    }

    async fn cancel_invocation(&self, wire_id: &str) -> Option<&'static str> {
        let mut state = self.state.lock().await;
        if let Some(record) = state.invocations.remove(wire_id) {
            record.cancel.cancel();
            state.cancelled.insert(wire_id.to_owned());
            Some("cancelled")
        } else if state.cancelled.contains(wire_id) {
            Some("already_cancelled")
        } else {
            None
        }
    }

    async fn finish(&self) -> (&'static str, Vec<String>) {
        self.finish_run(&inference_pb::RunInferenceFinishRun::default())
            .await
    }

    async fn finish_run(
        &self,
        finish: &inference_pb::RunInferenceFinishRun,
    ) -> (&'static str, Vec<String>) {
        let mut state = self.state.lock().await;
        if let Some(cancelled) = &state.finished {
            return ("already_finished", cancelled.clone());
        }
        let mut cancelled_ids = state.invocations.keys().cloned().collect::<Vec<_>>();
        let active = std::mem::take(&mut state.invocations);
        for (wire_id, record) in active {
            record.cancel.cancel();
            state.cancelled.insert(wire_id);
        }
        cancelled_ids.sort();
        state.finished = Some(cancelled_ids.clone());
        if let Some(stop) = self.heartbeat.lock().await.take() {
            stop.cancel();
        }
        (
            if finish.aborted {
                "aborted"
            } else {
                "finished"
            },
            cancelled_ids,
        )
    }

    async fn close(&self) {
        let _ = self.finish().await;
    }

    async fn suppress(&self, wire_id: &str) -> bool {
        let state = self.state.lock().await;
        state.finished.is_some()
            || state.cancelled.contains(wire_id)
            || !state.invocations.contains_key(wire_id)
    }

    #[cfg(test)]
    fn test() -> Self {
        Self {
            lifecycle_id: "lifecycle".into(),
            session_id: "session".into(),
            resolved: metadata::ResolvedModel::new(
                ModelSelection::Local {
                    id: "model".into(),
                    parameters: Default::default(),
                },
                None,
            ),
            state: Mutex::new(RunState::default()),
            heartbeat: Mutex::new(None),
        }
    }
}

pub struct InferenceService {
    store: Store,
    provider: Arc<dyn Provider>,
    runs: Mutex<HashMap<RunKey, Arc<RunRecord>>>,
    finished_runs: Mutex<HashMap<RunKey, FinishedRun>>,
    finished_order: Mutex<VecDeque<RunKey>>,
    lifecycle_call_ids: Mutex<HashMap<String, HashSet<String>>>,
    next_invocation: AtomicU64,
}

impl InferenceService {
    pub fn new(store: Store, provider: Arc<dyn Provider>) -> Self {
        Self {
            store,
            provider,
            runs: Mutex::new(HashMap::new()),
            finished_runs: Mutex::new(HashMap::new()),
            finished_order: Mutex::new(VecDeque::new()),
            lifecycle_call_ids: Mutex::new(HashMap::new()),
            next_invocation: AtomicU64::new(1),
        }
    }

    async fn remember_finished_run(&self, key: RunKey, run: FinishedRun) {
        const MAX_FINISHED_RUNS: usize = 256;
        self.finished_runs.lock().await.insert(key.clone(), run);
        let mut order = self.finished_order.lock().await;
        order.push_back(key);
        while order.len() > MAX_FINISHED_RUNS {
            let Some(oldest) = order.pop_front() else {
                break;
            };
            self.finished_runs.lock().await.remove(&oldest);
        }
    }

    pub async fn handle_run_request(
        &self,
        frame: &ipc::Frame,
        lifecycle: Arc<Lifecycle>,
    ) -> Result<()> {
        let sink: Arc<dyn FrameSink> = lifecycle;
        self.handle_run_request_with_sink(frame, sink).await
    }

    pub(crate) async fn handle_run_request_with_sink(
        &self,
        frame: &ipc::Frame,
        sink: Arc<dyn FrameSink>,
    ) -> Result<()> {
        let correlation = correlation(frame)?;
        let run_id = required(frame, "inference_run_id")?;
        let session_id = required(frame, "session_id")?;
        let request_id = required(frame, "request_id")?;
        let selection: ModelSelection =
            serde_json::from_value(frame.field("model_selection").cloned().ok_or_else(|| {
                Error::Protocol("inference_run_request has no model selection".into())
            })?)
            .map_err(|error| Error::Protocol(format!("invalid model selection: {error}")))?;
        if !matches!(selection, ModelSelection::Local { .. }) {
            return send_error(
                sink.as_ref(),
                correlation,
                Some(&request_id),
                "model-not-configured",
                "never",
                "inference run requires a configured local model",
            )
            .await;
        }
        let request = inference_pb::RunInferenceRunRequest::decode(
            frame
                .binary()
                .ok_or_else(|| Error::Protocol("inference_run_request has no payload".into()))?,
        )?;
        if let Err(error) = metadata::validate_agent_mode(request.agent_mode.as_deref())
            .and_then(|()| metadata::validate_agent_mode(request.turn_agent_mode.as_deref()))
        {
            return send_error(
                sink.as_ref(),
                correlation,
                Some(&request_id),
                "unsupported-agent-mode",
                "never",
                &error.to_string(),
            )
            .await;
        }
        if !request.conversation_id.is_empty() && request.conversation_id != session_id.as_str() {
            return send_error(
                sink.as_ref(),
                correlation,
                Some(&request_id),
                "protocol-error",
                "never",
                "run request conversation id does not match the session",
            )
            .await;
        }
        let directory = match self.model_directory().await {
            Ok(directory) => directory,
            Err(error) => {
                return send_error(
                    sink.as_ref(),
                    correlation,
                    Some(&request_id),
                    "protocol-error",
                    "never",
                    &error.to_string(),
                )
                .await;
            }
        };
        let resolved = match directory.resolve_exact(selection.id()) {
            crate::model::Resolution::Matched { id, .. } => {
                match directory.require_available(&id) {
                    Ok(entry) => {
                        metadata::ResolvedModel::from_configured(selection.clone(), &entry.model)
                    }
                    Err(error) => {
                        return send_error(
                            sink.as_ref(),
                            correlation,
                            Some(&request_id),
                            "protocol-error",
                            "never",
                            &error.to_string(),
                        )
                        .await;
                    }
                }
            }
            crate::model::Resolution::NotFound => {
                return send_error(
                    sink.as_ref(),
                    correlation,
                    Some(&request_id),
                    "model-not-configured",
                    "never",
                    "local model is not configured",
                )
                .await;
            }
            crate::model::Resolution::Ambiguous { candidates } => {
                return send_error(
                    sink.as_ref(),
                    correlation,
                    Some(&request_id),
                    "protocol-error",
                    "never",
                    &format!(
                        "model '{}' is ambiguous; use one of the model IDs: {}",
                        selection.id(),
                        candidates.join(", ")
                    ),
                )
                .await;
            }
        };
        if let Some(requested) = request.requested_model.as_ref() {
            if !requested_model_matches(&requested.model_id, resolved.selection.id()) {
                return send_error(
                    sink.as_ref(),
                    correlation,
                    Some(&request_id),
                    "protocol-error",
                    "never",
                    "run request requested_model does not match the explicit model selection",
                )
                .await;
            }
        }
        if resolved.fingerprint != required(frame, "model_config_fingerprint")? {
            return send_error(
                sink.as_ref(),
                correlation,
                Some(&request_id),
                "protocol-error",
                "never",
                "model config fingerprint does not match the resolved configuration",
            )
            .await;
        }
        let catalog = Self::catalog(&directory);
        let subagent_model_overrides =
            match resolve_subagent_model_overrides(&request.subagent_model_overrides, &catalog) {
                Ok(overrides) => overrides,
                Err(error) => {
                    return send_error(
                        sink.as_ref(),
                        correlation,
                        Some(&request_id),
                        "model-not-configured",
                        "never",
                        &error.to_string(),
                    )
                    .await
                }
            };
        let run_metadata = metadata::RunMetadata {
            rules: metadata::load_rules(&self.store),
            catalog,
            subagent_model_overrides,
        };
        let ready = metadata::run_ready_with_metadata(&resolved, &run_metadata).encode_to_vec();
        let run_key = (sink.id().to_owned(), run_id.clone());
        let subagent_catalog_description =
            metadata::subagent_catalog_description(&resolved, &run_metadata);
        let record = Arc::new(RunRecord {
            lifecycle_id: sink.id().to_owned(),
            session_id,
            resolved,
            state: Mutex::new(RunState::default()),
            heartbeat: Mutex::new(None),
        });
        let mut runs = self.runs.lock().await;
        let finished = self.finished_runs.lock().await;
        if runs.contains_key(&run_key) || finished.contains_key(&run_key) {
            drop(finished);
            drop(runs);
            return send_error(
                sink.as_ref(),
                correlation,
                Some(&request_id),
                "protocol-error",
                "never",
                "inference run is already ready",
            )
            .await;
        }
        drop(finished);
        runs.insert(run_key, Arc::clone(&record));
        drop(runs);
        let stop = CancellationToken::new();
        *record.heartbeat.lock().await = Some(stop.clone());
        spawn_heartbeat(sink.clone(), run_id.clone(), stop);
        sink.send(
            OutboundFrame::new(FrameType::InferenceRunReady, sink.id())
                .value("response_to", json!(correlation))
                .string("inference_run_id", run_id)
                .value(
                    "subagent_catalog_description",
                    json!(subagent_catalog_description),
                )
                .binary(ready),
        )
        .await
        .map_err(|error| Error::Protocol(error.to_string()))?;
        Ok(())
    }

    pub async fn handle_invoke(
        self: &Arc<Self>,
        frame: &ipc::Frame,
        lifecycle: Arc<Lifecycle>,
    ) -> Result<()> {
        let sink: Arc<dyn FrameSink> = lifecycle;
        self.handle_invoke_with_sink(frame, sink).await
    }

    /// The production invoke path. The sink seam only replaces frame delivery,
    /// so tests exercise the same decode, admission, provider stream, and
    /// stream accumulator as a real lifecycle.
    pub(crate) async fn handle_invoke_with_sink(
        self: &Arc<Self>,
        frame: &ipc::Frame,
        lifecycle: Arc<dyn FrameSink>,
    ) -> Result<()> {
        let correlation = correlation(frame)?;
        let run_id = required(frame, "inference_run_id")?;
        let wire_id = required(frame, "wire_invocation_id")?;
        let run_key = (lifecycle.id().to_owned(), run_id.clone());
        let run = self.runs.lock().await.get(&run_key).cloned();
        let Some(run) = run else {
            let (code, message) = if self.finished_runs.lock().await.contains_key(&run_key) {
                ("invocation-finished", "inference run is finished")
            } else {
                ("invocation-not-found", "inference run is not ready")
            };
            return send_error(
                lifecycle.as_ref(),
                correlation,
                None,
                code,
                "never",
                message,
            )
            .await;
        };
        let invoke = match inference_pb::RunInferenceInvokeModel::decode(
            frame
                .binary()
                .ok_or_else(|| Error::Protocol("inference_invoke has no payload".into()))?,
        ) {
            Ok(request) => request,
            Err(error) => {
                return send_error(
                    lifecycle.as_ref(),
                    correlation,
                    None,
                    "protocol-error",
                    "never",
                    &format!("invalid RunInferenceInvokeModel: {error}"),
                )
                .await;
            }
        };
        let request = match invoke.request {
            Some(request) if invoke.invocation_id == wire_id => request,
            _ => {
                return send_error(
                    lifecycle.as_ref(),
                    correlation,
                    None,
                    "protocol-error",
                    "never",
                    "RunInferenceInvokeModel needs a full request and matching invocation id",
                )
                .await
            }
        };
        if let Err(error) = validate_invoke_identity(&request, &wire_id, &run) {
            return send_error(
                lifecycle.as_ref(),
                correlation,
                None,
                "protocol-error",
                "never",
                &error.to_string(),
            )
            .await;
        }
        let model_request = match model_request(&request, &run.resolved.spec) {
            Ok(request) => request,
            Err(error) => {
                return send_error(
                    lifecycle.as_ref(),
                    correlation,
                    None,
                    "protocol-error",
                    "never",
                    &error.to_string(),
                )
                .await;
            }
        };
        let generation = self.next_invocation.fetch_add(1, Ordering::Relaxed);
        let started = match run.admit_invoke(&wire_id, generation).await {
            Ok(started) => started,
            Err(code) => {
                let message = if code == "invocation-finished" {
                    "inference run is finished"
                } else {
                    "wire invocation id was already used in this run"
                };
                return send_error(
                    lifecycle.as_ref(),
                    correlation,
                    None,
                    code,
                    "never",
                    message,
                )
                .await;
            }
        };
        let invocation = ModelInvocation {
            call_id: Uuid::new_v4().to_string(),
            invocation_id: Uuid::new_v4().to_string(),
            conversation_id: run.session_id.clone(),
            provider_call_index: 0,
            request: model_request,
        };
        self.lifecycle_call_ids
            .lock()
            .await
            .entry(lifecycle.id().to_owned())
            .or_default()
            .insert(invocation.call_id.clone());
        let stream = self.provider.stream(invocation, started.cancel);
        let model = run.resolved.spec.clone();
        tokio::spawn(async move {
            stream_invocation(
                stream,
                lifecycle,
                correlation,
                run_id,
                wire_id.clone(),
                Arc::clone(&run),
                model,
            )
            .await;
            run.complete_invocation(&wire_id, started.generation).await;
        });
        Ok(())
    }

    pub async fn handle_cancel(&self, frame: &ipc::Frame, lifecycle: Arc<Lifecycle>) -> Result<()> {
        let correlation = correlation(frame)?;
        let run_id = required(frame, "inference_run_id")?;
        let wire_id = required(frame, "wire_invocation_id")?;
        let run_key = (lifecycle.id().to_owned(), run_id.clone());
        let Some(run) = self.runs.lock().await.get(&run_key).cloned() else {
            return send_error(
                lifecycle.as_ref(),
                correlation,
                None,
                "invocation-not-found",
                "never",
                "inference run is not ready",
            )
            .await;
        };
        let status = run.cancel_invocation(&wire_id).await;
        let Some(status) = status else {
            return send_error(
                lifecycle.as_ref(),
                correlation,
                None,
                "invocation-not-found",
                "never",
                "wire invocation is not active",
            )
            .await;
        };
        lifecycle
            .send(
                OutboundFrame::new(FrameType::InferenceCancelResult, lifecycle.id())
                    .value("response_to", json!(correlation))
                    .string("inference_run_id", run_id)
                    .string("wire_invocation_id", wire_id)
                    .string("status", status),
            )
            .await
            .map_err(|error| Error::Protocol(error.to_string()))
    }

    pub async fn handle_finish(&self, frame: &ipc::Frame, lifecycle: Arc<Lifecycle>) -> Result<()> {
        let correlation = correlation(frame)?;
        let run_id = required(frame, "inference_run_id")?;
        let run_key = (lifecycle.id().to_owned(), run_id.clone());
        let finish = match inference_pb::RunInferenceFinishRun::decode(
            frame
                .binary()
                .ok_or_else(|| Error::Protocol("inference_finish has no payload".into()))?,
        ) {
            Ok(finish) => finish,
            Err(error) => {
                return send_error(
                    lifecycle.as_ref(),
                    correlation,
                    None,
                    "protocol-error",
                    "never",
                    &format!("invalid RunInferenceFinishRun: {error}"),
                )
                .await
            }
        };
        let mut runs = self.runs.lock().await;
        let (status, cancelled) = if let Some(run) = runs.remove(&run_key) {
            let (status, cancelled) = run.finish_run(&finish).await;
            self.remember_finished_run(
                run_key.clone(),
                FinishedRun {
                    session_id: run.session_id.clone(),
                    cancelled_invocation_ids: cancelled.clone(),
                },
            )
            .await;
            (status, cancelled)
        } else if let Some(finished) = self.finished_runs.lock().await.get(&run_key) {
            (
                "already_finished",
                finished.cancelled_invocation_ids.clone(),
            )
        } else {
            drop(runs);
            return send_error(
                lifecycle.as_ref(),
                correlation,
                None,
                "invocation-not-found",
                "never",
                "inference run is not ready",
            )
            .await;
        };
        drop(runs);
        lifecycle
            .send(
                OutboundFrame::new(FrameType::InferenceFinishResult, lifecycle.id())
                    .value("response_to", json!(correlation))
                    .string("inference_run_id", run_id)
                    .string("status", status)
                    .value("cancelled_invocation_ids", json!(cancelled)),
            )
            .await
            .map_err(|error| Error::Protocol(error.to_string()))
    }

    /// Model-switch hook. Drops every run record of the session and
    /// establishes the boundary for a new resolved model. Provider replay state
    /// never lives in this service: it is route-scoped in each wire message, so
    /// there is no cross-request cache to keep.
    pub async fn clear_private_state(&self, session_id: &str) {
        let runs = self.runs.lock().await;
        let matching = runs
            .values()
            .filter(|run| run.session_id == session_id)
            .cloned()
            .collect::<Vec<_>>();
        drop(runs);
        for run in matching {
            run.close().await;
        }
        self.runs
            .lock()
            .await
            .retain(|_, run| run.session_id != session_id);
        let removed = self
            .finished_runs
            .lock()
            .await
            .iter()
            .filter(|(_, run)| run.session_id == session_id)
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        let mut finished = self.finished_runs.lock().await;
        for key in &removed {
            finished.remove(key);
        }
        drop(finished);
        self.finished_order
            .lock()
            .await
            .retain(|key| !removed.contains(key));
    }

    /// Marks only this Node lifecycle's running Calls interrupted. Startup
    /// recovery remains global; unrelated same-process calls are not owned here.
    pub async fn recover_interrupted(&self, lifecycle_id: &str) {
        let call_ids = self
            .lifecycle_call_ids
            .lock()
            .await
            .get(lifecycle_id)
            .map(|ids| ids.iter().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        if let Err(error) = self
            .store
            .recover_llm_calls_interrupted_for(&call_ids)
            .await
        {
            tracing::warn!(
                target: "cursor_server::local_loop",
                lifecycle_id,
                %error,
                "failed to mark running provider calls interrupted"
            );
        }
    }

    pub async fn close_lifecycle(&self, lifecycle_id: &str) {
        let mut runs = self.runs.lock().await;
        for run in runs.values() {
            if run.lifecycle_id == lifecycle_id {
                run.close().await;
            }
        }
        runs.retain(|_, run| run.lifecycle_id != lifecycle_id);
        self.finished_runs
            .lock()
            .await
            .retain(|(lifecycle, _), _| lifecycle != lifecycle_id);
        self.finished_order
            .lock()
            .await
            .retain(|(lifecycle, _)| lifecycle != lifecycle_id);
        self.lifecycle_call_ids.lock().await.remove(lifecycle_id);
    }

    pub async fn close_all(&self) {
        let lifecycle_ids = self
            .runs
            .lock()
            .await
            .values()
            .map(|run| run.lifecycle_id.clone())
            .collect::<Vec<_>>();
        for lifecycle_id in lifecycle_ids {
            self.close_lifecycle(&lifecycle_id).await;
        }
    }

    /// One configured-model snapshot for both dispatch metadata and the
    /// run-ready subagent catalog. Source order is store order, then plugins.
    async fn model_directory(&self) -> Result<crate::model::ModelDirectory> {
        let models = self.store.models().await?;
        let plugins = self.provider.plugin_catalog().await?;
        crate::model::ModelDirectory::new(&models, &plugins)
    }

    fn catalog(directory: &crate::model::ModelDirectory) -> Vec<CatalogModel> {
        directory
            .published()
            .map(|entry| match &entry.model {
                crate::model::ConfiguredModel::Builtin(model) => CatalogModel {
                    id: model.model_hash.clone(),
                    display_name: model.display_name.clone(),
                    upstream_model_id: model.model_id.clone(),
                    aliases: std::iter::once(model.fast_model_id.clone())
                        .filter(|value| !value.trim().is_empty())
                        .collect(),
                    max_output_tokens: model.max_completion_tokens.or(model.anthropic_max_tokens),
                    supports_fast: !model.fast_model_id.trim().is_empty(),
                    axis: model.variant_axis(),
                },
                crate::model::ConfiguredModel::Plugin(descriptor) => CatalogModel {
                    id: descriptor.id.clone(),
                    display_name: descriptor.display_name.clone(),
                    upstream_model_id: descriptor.model_id.clone(),
                    aliases: descriptor
                        .fast_model_id
                        .as_deref()
                        .filter(|value| !value.trim().is_empty())
                        .map(str::to_owned)
                        .into_iter()
                        .collect(),
                    max_output_tokens: descriptor.max_output_tokens,
                    supports_fast: descriptor
                        .fast_model_id
                        .as_deref()
                        .is_some_and(|value| !value.trim().is_empty()),
                    axis: descriptor.variant_axis(),
                },
            })
            .collect()
    }
}

fn resolve_subagent_model_overrides(
    overrides: &[inference_pb::RunInferenceSubagentModelOverride],
    catalog: &[CatalogModel],
) -> Result<Vec<inference_pb::RunInferenceResolvedSubagentModelOverride>> {
    use inference_pb::run_inference_subagent_model_override::Selection;
    overrides
        .iter()
        .filter_map(|entry| {
            let (kind, model_id) = match entry.selection.as_ref()? {
                Selection::Inherit(true) => ("inherit", None),
                Selection::Disabled(true) => ("disabled", None),
                Selection::Model(requested) => {
                    let Some(model) = catalog.iter().find(|model| {
                        model.id == requested.model_id
                            || model
                                .axis
                                .parse_slug(&model.id, &requested.model_id)
                                .is_some()
                    }) else {
                        return Some(Err(Error::Protocol(format!(
                            "subagent model is not configured: {}",
                            requested.model_id
                        ))));
                    };
                    let mut parts = model
                        .axis
                        .parse_slug(&model.id, &requested.model_id)
                        .or_else(|| model.axis.default_parts());
                    if let Some(parts) = parts.as_mut() {
                        for parameter in &requested.parameters {
                            match parameter.id.as_str() {
                                "context" => parts.context = parameter.value.clone(),
                                "effort" | "reasoning" => {
                                    parts.effort = Some(parameter.value.clone())
                                }
                                "fast" => parts.fast = parameter.value == "true",
                                _ => {}
                            }
                        }
                    }
                    let slug = parts
                        .map(|parts| model.axis.bake_slug(&model.id, &parts))
                        .unwrap_or_else(|| model.id.clone());
                    ("model", Some(slug))
                }
                _ => return None,
            };
            Some(Ok(
                inference_pb::RunInferenceResolvedSubagentModelOverride {
                    subagent_type: entry.subagent_type.clone(),
                    kind: kind.into(),
                    model_id,
                },
            ))
        })
        .collect()
}

fn validate_invoke_identity(
    request: &inference_pb::InferenceStreamRequest,
    wire_id: &str,
    run: &RunRecord,
) -> Result<()> {
    if let Some(payload_id) = request.invocation_id.as_deref() {
        if payload_id != wire_id {
            return Err(Error::Protocol(
                "invoke frame and protobuf invocation ids differ".into(),
            ));
        }
    }
    if let Some(conversation_id) = request
        .conversation_id
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        if conversation_id != run.session_id.as_str() {
            return Err(Error::Protocol(
                "invoke conversation id does not match the run session".into(),
            ));
        }
    }
    if let Some(model_id) = request
        .model_id
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        if !requested_model_matches(model_id, run.resolved.selection.id()) {
            return Err(Error::Protocol(
                "invoke model id does not match the resolved run model".into(),
            ));
        }
    }
    Ok(())
}

/// Exact id, or a variant slug of that id. A different canonical model is a
/// mismatch; the explicit selection stays authoritative.
fn requested_model_matches(requested: &str, canonical: &str) -> bool {
    requested.is_empty()
        || requested == canonical
        || requested
            .strip_prefix(canonical)
            .is_some_and(|suffix| suffix.starts_with('-') || suffix.starts_with('['))
}

fn spawn_heartbeat(lifecycle: Arc<dyn FrameSink>, run_id: String, stop: CancellationToken) {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = stop.cancelled() => return,
                _ = tokio::time::sleep(HEARTBEAT_INTERVAL) => {}
            }
            let frame = OutboundFrame::new(FrameType::InferenceHeartbeat, lifecycle.id())
                .string("inference_run_id", run_id.clone());
            if lifecycle.send(frame).await.is_err() {
                return;
            }
        }
    });
}

async fn stream_invocation(
    mut stream: crate::provider::ProviderStream,
    lifecycle: Arc<dyn FrameSink>,
    correlation: u32,
    run_id: String,
    wire_id: String,
    run: Arc<RunRecord>,
    model: ModelSpec,
) {
    // The 3.27 runtime resolves the invocation id from this response and
    // compares it with the wire id it invoked; it must stay the wire id.
    let identity = inference_pb::InferenceStreamResponse {
        response: Some(
            inference_pb::inference_stream_response::Response::InvocationId(
                inference_pb::InferenceInvocationIdInfo {
                    invocation_id: wire_id.clone(),
                },
            ),
        ),
        ..Default::default()
    };
    if send_stream_frame(
        &run,
        lifecycle.as_ref(),
        correlation,
        &run_id,
        &wire_id,
        identity,
        false,
    )
    .await
    .is_err()
    {
        return;
    }
    let mut state = StreamAccumulator::default();
    let mut terminal_error: Option<Error> = None;
    let started = std::time::Instant::now();
    loop {
        let event = stream.next().await;
        let Some(event) = event else {
            break;
        };
        let event = match event {
            Ok(event) => event,
            Err(error) => {
                terminal_error = Some(error);
                break;
            }
        };
        state.apply_event(&event);
        match &event {
            ModelEvent::Start { .. }
            | ModelEvent::ResponseMetadata { .. }
            | ModelEvent::TextStart
            | ModelEvent::ThinkingStart
            | ModelEvent::ThinkingEnd => {}
            ModelEvent::ToolCallStart { call_id, name, .. } => {
                if call_id.trim().is_empty() || name.trim().is_empty() {
                    terminal_error = Some(Error::Protocol(
                        "provider tool call start requires non-empty id and name".into(),
                    ));
                    break;
                }
                let response = response_for_event(&event).expect("tool call start maps");
                if send_stream_frame(
                    &run,
                    lifecycle.as_ref(),
                    correlation,
                    &run_id,
                    &wire_id,
                    state.stamp(response, started),
                    false,
                )
                .await
                .is_err()
                {
                    return;
                }
            }
            ModelEvent::ToolCallArgumentsDelta { index, .. } => {
                let Some(tool) = state.tool(*index) else {
                    terminal_error = Some(Error::Protocol(
                        "provider tool call arguments reference an unknown tool index".into(),
                    ));
                    break;
                };
                if tool.call_id.is_empty() {
                    terminal_error = Some(Error::Protocol(
                        "provider tool call arguments arrived before a tool call start".into(),
                    ));
                    break;
                }
                let mut response = response_for_event(&event).expect("tool call arguments map");
                if let Some(inference_pb::inference_stream_response::Response::ToolCallPart(part)) =
                    response.response.as_mut()
                {
                    part.tool_call_id = tool.call_id.clone();
                }
                if send_stream_frame(
                    &run,
                    lifecycle.as_ref(),
                    correlation,
                    &run_id,
                    &wire_id,
                    state.stamp(response, started),
                    false,
                )
                .await
                .is_err()
                {
                    return;
                }
            }
            ModelEvent::TextDelta(_) => {
                let response = response_for_event(&event).expect("text delta maps");
                if send_stream_frame(
                    &run,
                    lifecycle.as_ref(),
                    correlation,
                    &run_id,
                    &wire_id,
                    state.stamp(response, started),
                    false,
                )
                .await
                .is_err()
                {
                    return;
                }
            }
            ModelEvent::TextEnd => {
                let response = response_for_event(&event).expect("text end maps");
                if send_stream_frame(
                    &run,
                    lifecycle.as_ref(),
                    correlation,
                    &run_id,
                    &wire_id,
                    state.stamp(response, started),
                    false,
                )
                .await
                .is_err()
                {
                    return;
                }
            }
            ModelEvent::ThinkingDelta(_) => {
                let response = response_for_event(&event).expect("thinking delta maps");
                if send_stream_frame(
                    &run,
                    lifecycle.as_ref(),
                    correlation,
                    &run_id,
                    &wire_id,
                    state.stamp(response, started),
                    false,
                )
                .await
                .is_err()
                {
                    return;
                }
            }
            ModelEvent::ToolCallEnd { index } => {
                let Some(tool) = state.tool(*index).cloned() else {
                    continue;
                };
                let complete = inference_pb::InferenceStreamResponse {
                    response: Some(
                        inference_pb::inference_stream_response::Response::ToolCallPart(
                            inference_pb::InferenceToolCallStreamPart {
                                tool_call_id: tool.call_id.clone(),
                                tool_name: tool.name.clone(),
                                args: tool.arguments.clone(),
                                is_complete: true,
                                tool_index: i32::try_from(*index).ok(),
                                call_signature: None,
                            },
                        ),
                    ),
                    ..Default::default()
                };
                if send_stream_frame(
                    &run,
                    lifecycle.as_ref(),
                    correlation,
                    &run_id,
                    &wire_id,
                    state.stamp(complete, started),
                    false,
                )
                .await
                .is_err()
                {
                    return;
                }
            }
            ModelEvent::Usage(usage) => {
                let response = response_for_event(&event).expect("usage maps");
                if send_stream_frame(
                    &run,
                    lifecycle.as_ref(),
                    correlation,
                    &run_id,
                    &wire_id,
                    state.stamp(response, started),
                    false,
                )
                .await
                .is_err()
                {
                    return;
                }
                let extended = extended_usage(*usage, &model);
                let response = inference_pb::InferenceStreamResponse {
                    response: Some(
                        inference_pb::inference_stream_response::Response::ExtendedUsage(extended),
                    ),
                    ..Default::default()
                };
                if send_stream_frame(
                    &run,
                    lifecycle.as_ref(),
                    correlation,
                    &run_id,
                    &wire_id,
                    state.stamp(response, started),
                    false,
                )
                .await
                .is_err()
                {
                    return;
                }
            }
            ModelEvent::ProviderReplayState(replay) => {
                for response in replay_responses(replay) {
                    if send_stream_frame(
                        &run,
                        lifecycle.as_ref(),
                        correlation,
                        &run_id,
                        &wire_id,
                        state.stamp(response, started),
                        false,
                    )
                    .await
                    .is_err()
                    {
                        return;
                    }
                }
            }
            ModelEvent::Done(_) => {}
        }
    }
    if let Some(error) = terminal_error {
        let response = error_response(&error);
        let _ = send_stream_frame(
            &run,
            lifecycle.as_ref(),
            correlation,
            &run_id,
            &wire_id,
            state.stamp(response, started),
            false,
        )
        .await;
    } else {
        let response = response_info(&state, &model);
        if send_stream_frame(
            &run,
            lifecycle.as_ref(),
            correlation,
            &run_id,
            &wire_id,
            state.stamp(response, started),
            false,
        )
        .await
        .is_err()
        {
            return;
        }
    }
    let _ = send_stream_frame(
        &run,
        lifecycle.as_ref(),
        correlation,
        &run_id,
        &wire_id,
        inference_pb::InferenceStreamResponse::default(),
        true,
    )
    .await;
}

async fn send_stream_frame(
    run: &RunRecord,
    lifecycle: &dyn FrameSink,
    correlation: u32,
    run_id: &str,
    wire_id: &str,
    response: inference_pb::InferenceStreamResponse,
    end: bool,
) -> std::result::Result<(), ipc::Error> {
    if run.suppress(wire_id).await {
        return Ok(());
    }
    let mut frame = OutboundFrame::new(FrameType::InferenceStream, lifecycle.id())
        .value("response_to", json!(correlation))
        .string("inference_run_id", run_id)
        .string("wire_invocation_id", wire_id)
        .binary(response.encode_to_vec());
    if end {
        frame = frame.value("end", json!(true));
    }
    lifecycle.send(frame).await
}

fn error_response(error: &Error) -> inference_pb::InferenceStreamResponse {
    let class = classify_stream_error(error);
    inference_pb::InferenceStreamResponse {
        response: Some(inference_pb::inference_stream_response::Response::Error(
            inference_pb::InferenceStreamError {
                message: error.to_string(),
                code: class.code.into(),
                is_input_token_limit_error: class.input_limit,
                is_output_token_limit_error: class.output_limit,
                error_type: class.error_type as i32,
            },
        )),
        ..Default::default()
    }
}

/// One classification drives `code`, `error_type`, and both booleans so the
/// wire fields can never disagree. HTTP status and SSE error text share the
/// same provider message matchers.
struct StreamErrorClass {
    code: &'static str,
    error_type: inference_pb::InferenceStreamErrorType,
    input_limit: bool,
    output_limit: bool,
}

fn stream_error_class(
    code: &'static str,
    error_type: inference_pb::InferenceStreamErrorType,
) -> StreamErrorClass {
    StreamErrorClass {
        code,
        error_type,
        input_limit: matches!(
            error_type,
            inference_pb::InferenceStreamErrorType::InputTokenLimit
        ),
        output_limit: matches!(
            error_type,
            inference_pb::InferenceStreamErrorType::OutputTokenLimit
        ),
    }
}

fn classify_stream_error(error: &Error) -> StreamErrorClass {
    use inference_pb::InferenceStreamErrorType as Kind;
    match error {
        Error::ProviderStatus { status, message } => match status.as_u16() {
            400 if is_output_token_limit_text(message) => {
                stream_error_class("output-token-limit", Kind::OutputTokenLimit)
            }
            400 if is_input_token_limit_text(message) => {
                stream_error_class("input-token-limit", Kind::InputTokenLimit)
            }
            400 => stream_error_class("provider-error", Kind::Unknown),
            401 => stream_error_class("authentication", Kind::Authentication),
            403 => stream_error_class("permission", Kind::Permission),
            // The runtime maps every 413 to a context-window overflow.
            413 => stream_error_class("input-token-limit", Kind::InputTokenLimit),
            429 => stream_error_class("rate-limit", Kind::RateLimit),
            500..=599 => stream_error_class("overloaded", Kind::Overloaded),
            _ => stream_error_class("provider-error", Kind::Unknown),
        },
        Error::ProviderRefusal(_) => stream_error_class("content-filter", Kind::ContentFilter),
        Error::Cancelled => stream_error_class("cancelled", Kind::Unknown),
        // SSE error events arrive without an HTTP status.
        Error::Provider(message) if is_output_token_limit_text(message) => {
            stream_error_class("output-token-limit", Kind::OutputTokenLimit)
        }
        Error::Provider(message) if is_input_token_limit_text(message) => {
            stream_error_class("input-token-limit", Kind::InputTokenLimit)
        }
        Error::Provider(message) if is_overloaded_text(message) => {
            stream_error_class("overloaded", Kind::Overloaded)
        }
        Error::Provider(message) if is_rate_limit_text(message) => {
            stream_error_class("rate-limit", Kind::RateLimit)
        }
        _ => stream_error_class("provider-error", Kind::Unknown),
    }
}

/// Mirrors the Cursor runtime's `isObservedInputTokenLimitMessage` fragments.
/// A bare `max_tokens` mention is not evidence of either limit.
fn is_input_token_limit_text(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    [
        "context length",
        "input token",
        "prompt is too long",
        "maximum prompt length",
        "input is too long",
        "context_length_exceeded",
        "payload too large",
        "request size cannot exceed",
        "exceeds the maximum allowed input length",
        "request size exceeds model context window",
    ]
    .iter()
    .any(|fragment| message.contains(fragment))
        || (message.contains("input exceeds") && message.contains("context window"))
        || (message.contains("message size") && message.contains("mb limit"))
        || (message.contains("max tokens of") && message.contains("exceeded"))
}

/// The runtime's output-limit substring plus the real Anthropic and OpenAI
/// messages. `max_tokens` on its own stays a generic provider error.
fn is_output_token_limit_text(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    [
        "exceeded max output tokens",
        "maximum allowed number of output tokens",
        "max_tokens is too large",
        "max_completion_tokens is too large",
        "max_output_tokens is too large",
        "output token limit",
    ]
    .iter()
    .any(|fragment| message.contains(fragment))
}

fn is_overloaded_text(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    message.contains("overloaded") || message.contains("server_error")
}

fn is_rate_limit_text(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    message.contains("rate limit")
        || message.contains("rate_limit")
        || message.contains("too many requests")
}

fn correlation(frame: &ipc::Frame) -> Result<u32> {
    frame
        .u64("correlation_id")
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| Error::Protocol("local-loop frame has no correlation id".into()))
}

fn required(frame: &ipc::Frame, key: &str) -> Result<String> {
    frame
        .string(key)
        .map(str::to_owned)
        .ok_or_else(|| Error::Protocol(format!("local-loop frame is missing {key}")))
}

async fn send_error(
    lifecycle: &dyn FrameSink,
    correlation: u32,
    request_id: Option<&str>,
    code: &str,
    retry: &str,
    message: &str,
) -> Result<()> {
    let mut frame = OutboundFrame::new(FrameType::Error, lifecycle.id())
        .string("code", code)
        .string("message", message)
        .string("retry", retry)
        .value("correlation_id", json!(correlation));
    if let Some(request_id) = request_id {
        frame = frame.string("request_id", request_id);
    }
    lifecycle
        .send(frame)
        .await
        .map_err(|error| Error::Protocol(error.to_string()))
}

#[cfg(test)]
#[path = "../tests/unit/local_loop/inference.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/unit/model/inference_mapping.rs"]
mod mapping_tests;
