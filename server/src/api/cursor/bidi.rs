//! Decodes ordered Cursor Bidi appends and resolves the target route.

use prost::Message;

use crate::{
    cursor::protocol::proto::{agent::v1 as agent, aiserver::v1 as ai},
    cursor::transport::TransportRegistry,
    model::{ModelDirectory, ModelSelection},
    Error, Result,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppendEncoding {
    Hex,
    Binary,
}

pub struct DecodedAppend {
    pub request_id: String,
    pub seqno: i64,
    pub message: agent::AgentClientMessage,
    /// The exact AgentClientMessage bytes the client sent.
    pub payload: Vec<u8>,
    pub encoding: AppendEncoding,
    pub parent_request_id: Option<String>,
    pub parent_tool_call_id: Option<String>,
}

impl DecodedAppend {
    pub fn model_id(&self) -> Option<&str> {
        submitted_model(self.run_request()?).map(|(id, _)| id)
    }

    pub fn conversation_id(&self) -> Option<&str> {
        let agent::agent_client_message::Message::RunRequest(request) =
            self.message.message.as_ref()?
        else {
            return None;
        };
        request
            .conversation_id
            .as_deref()
            .filter(|id| !id.is_empty())
    }

    pub fn run_request(&self) -> Option<&agent::AgentRunRequest> {
        match self.message.message.as_ref()? {
            agent::agent_client_message::Message::RunRequest(request) => Some(request),
            _ => None,
        }
    }
}

pub fn decode(request: &ai::BidiAppendRequest) -> Result<DecodedAppend> {
    decode_with_headers(request, &axum::http::HeaderMap::new())
}

pub fn decode_with_headers(
    request: &ai::BidiAppendRequest,
    headers: &axum::http::HeaderMap,
) -> Result<DecodedAppend> {
    let parent_request_id = headers
        .get("x-parent-request-id")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let parent_tool_call_id = headers
        .get("x-parent-agent-tool-call-id")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let request_id = request
        .request_id
        .as_ref()
        .map(|id| id.request_id.as_str())
        .filter(|id| !id.is_empty())
        .ok_or_else(|| Error::Protocol("BidiAppend request_id is required".into()))?;
    let has_hex = !request.data.is_empty();
    let has_binary = !request.data_binary.is_empty();
    let encoding = match (has_hex, has_binary) {
        (true, true) => {
            return Err(Error::Protocol(
                "BidiAppend carries both data and data_binary; send exactly one".into(),
            ));
        }
        (true, false) => AppendEncoding::Hex,
        (false, true) => AppendEncoding::Binary,
        (false, false) => {
            return Err(Error::Protocol(
                "BidiAppend contains no AgentClientMessage".into(),
            ));
        }
    };
    let payload = match encoding {
        AppendEncoding::Hex => hex::decode(&request.data)
            .map_err(|error| Error::Protocol(format!("invalid BidiAppend hex: {error}")))?,
        AppendEncoding::Binary => request.data_binary.clone(),
    };
    if request.append_seqno < 0 {
        return Err(Error::Protocol(
            "BidiAppend append_seqno must be nonnegative".into(),
        ));
    }
    let message = agent::AgentClientMessage::decode(payload.as_slice())?;
    Ok(DecodedAppend {
        request_id: request_id.into(),
        seqno: request.append_seqno,
        message,
        payload,
        encoding,
        parent_request_id,
        parent_tool_call_id,
    })
}

/// One resolved dispatch target for a first append. The routing decision and
/// its ownership registration happen under the same coordinator lock, so a
/// concurrent switch cannot slip between resolution and dispatch.
pub enum DispatchDecision {
    /// A model switch owns the conversation until its target is accepted.
    Switch(crate::cursor::switch::SwitchTicket),
    /// An ordinary turn claimed the conversation until its target is accepted.
    Ordinary(crate::cursor::switch::DispatchClaim),
}

pub struct ResolvedTarget {
    pub selection: ModelSelection,
    pub session_id: String,
    pub dispatch: DispatchDecision,
}

impl std::fmt::Debug for ResolvedTarget {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ResolvedTarget")
            .field("selection", &self.selection.id())
            .field("session_id", &self.session_id)
            .finish()
    }
}

impl std::fmt::Debug for DispatchDecision {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Switch(ticket) => formatter
                .debug_tuple("Switch")
                .field(&ticket.switch_id)
                .field(&ticket.revision)
                .finish(),
            Self::Ordinary(claim) => formatter.debug_tuple("Ordinary").field(claim).finish(),
        }
    }
}

impl ResolvedTarget {
    pub fn route(&self) -> crate::store::RouteKind {
        route_kind(&self.selection)
    }
}

fn submitted_model(
    request: &agent::AgentRunRequest,
) -> Option<(&str, &[agent::requested_model::ModelParameterValue])> {
    // A concrete requested_model wins. Legacy model_details may supply the
    // concrete BYOK target behind Auto's `default` placeholder.
    let requested = request
        .requested_model
        .as_ref()
        .filter(|model| !model.model_id.trim().is_empty());
    if let Some(model) = requested.filter(|model| model.model_id.trim() != "default") {
        return Some((&model.model_id, &model.parameters));
    }
    if let Some(details) = request
        .model_details
        .as_ref()
        .filter(|model| !model.model_id.trim().is_empty())
    {
        let parameters = requested
            .map(|model| model.parameters.as_slice())
            .unwrap_or_default();
        return Some((&details.model_id, parameters));
    }
    requested.map(|model| (model.model_id.as_str(), model.parameters.as_slice()))
}

pub fn requested_selection(
    directory: &ModelDirectory,
    request: &agent::AgentRunRequest,
) -> Result<Option<ModelSelection>> {
    let Some((model_id, submitted)) = submitted_model(request) else {
        return Ok(None);
    };
    ModelSelection::from_submission(
        directory,
        model_id,
        submitted.iter().map(|p| (p.id.as_str(), p.value.as_str())),
    )
    .map(Some)
}

async fn requested_target(
    registry: &TransportRegistry,
    decoded: &DecodedAppend,
    request: &agent::AgentRunRequest,
) -> Result<(String, Option<ModelSelection>)> {
    let directory =
        crate::model_catalog::configured_directory(registry.store(), registry.plugins())
            .await
            .map_err(|error| Error::Protocol(error.to_string()))?;
    let session_id = decoded
        .conversation_id()
        .map(str::to_owned)
        .or_else(|| request.conversation_id.clone())
        .unwrap_or_else(|| decoded.request_id.clone());
    Ok((session_id, requested_selection(&directory, request)?))
}

pub async fn simulated_parallel_build_session(
    registry: &TransportRegistry,
    decoded: &DecodedAppend,
) -> Result<Option<String>> {
    let Some(request) = decoded.run_request() else {
        return Ok(None);
    };
    let Some(agent::conversation_action::Action::UserMessageAction(action)) = request
        .action
        .as_ref()
        .and_then(|action| action.action.as_ref())
    else {
        return Ok(None);
    };
    if !action.user_message.as_ref().is_some_and(|message| {
        message.simulated_msg_reason == Some(agent::SimulatedMsgReason::BuildInParallel as i32)
    }) {
        return Ok(None);
    }

    let (session_id, requested) = requested_target(registry, decoded, request).await?;
    let selection = match requested {
        Some(selection) => Some(selection),
        None => registry
            .store()
            .conversation_route(&session_id)
            .await?
            .map(|route| route.model_selection),
    };
    let Some(selection @ ModelSelection::Local { .. }) = selection else {
        return Ok(None);
    };
    ensure_configured_local(registry, &selection).await?;
    Ok(Some(session_id))
}

/// Resolves a first append to Local or Official. Projection continuation is
/// used when the request carries no model identity, or when a saved Local route
/// receives Auto's unresolved `default` placeholder. An explicit different
/// model is a switch.
pub async fn resolve_target(
    registry: &TransportRegistry,
    decoded: &DecodedAppend,
) -> Result<ResolvedTarget> {
    let Some(request) = decoded.run_request() else {
        return Err(Error::Protocol(
            "first BidiAppend message must be a RunRequest".into(),
        ));
    };
    let (session_id, requested) = requested_target(registry, decoded, request).await?;
    let switches = registry.switches();
    if let Some(projection) = registry.store().conversation_route(&session_id).await? {
        // Cursor omits legacy model_details whenever selectedModels is present.
        // Auto's `default` therefore supplies no replacement for a saved Local
        // route. Keep Official Auto switches unchanged; new Auto stays Official.
        let saved_local = matches!(&projection.route, crate::store::RouteKind::Local);
        let requested = requested.filter(|selection| {
            !(saved_local
                && matches!(
                    selection,
                    ModelSelection::Official { model, .. } if model.trim() == "default"
                ))
        });
        let retry = switches.retry_required(&session_id);
        let Some(selection) = requested else {
            if retry {
                return Err(Error::Protocol(
                    "model-selection-required: the previous model switch needs an explicit model"
                        .into(),
                ));
            }
            ensure_configured_local(registry, &projection.model_selection).await?;
            let claim = switches.claim_dispatch(&session_id)?;
            return Ok(ResolvedTarget {
                selection: projection.model_selection,
                session_id,
                dispatch: DispatchDecision::Ordinary(claim),
            });
        };
        let same = route_kind(&selection) == route_kind(&projection.model_selection)
            && selection.id() == projection.model_selection.id();
        ensure_configured_local(registry, &selection).await?;
        let dispatch = if retry || !same {
            DispatchDecision::Switch(switches.begin(&session_id, selection.clone())?)
        } else {
            DispatchDecision::Ordinary(switches.claim_dispatch(&session_id)?)
        };
        return Ok(ResolvedTarget {
            selection,
            session_id,
            dispatch,
        });
    }
    let Some(selection) = requested else {
        return Err(Error::Protocol(
            "model-selection-required: the first RunRequest selects no model".into(),
        ));
    };
    ensure_configured_local(registry, &selection).await?;
    let claim = switches.claim_dispatch(&session_id)?;
    Ok(ResolvedTarget {
        selection,
        session_id,
        dispatch: DispatchDecision::Ordinary(claim),
    })
}

async fn ensure_configured_local(
    registry: &TransportRegistry,
    selection: &ModelSelection,
) -> Result<()> {
    let ModelSelection::Local { id, .. } = selection else {
        return Ok(());
    };
    let directory =
        crate::model_catalog::configured_directory(registry.store(), registry.plugins())
            .await
            .map_err(|error| Error::Protocol(error.to_string()))?;
    match directory.require_available(id) {
        Ok(_) => Ok(()),
        Err(Error::Config(message)) if message.ends_with("is not configured") => {
            Err(Error::Protocol(format!(
                "model-not-configured: local model '{id}' has no configuration"
            )))
        }
        Err(error) => Err(Error::Protocol(error.to_string())),
    }
}

pub fn route_kind(selection: &ModelSelection) -> crate::store::RouteKind {
    match selection {
        ModelSelection::Local { .. } => crate::store::RouteKind::Local,
        ModelSelection::Official { .. } => crate::store::RouteKind::Official,
    }
}

#[cfg(test)]
#[path = "../../tests/unit/api/cursor/bidi_routes.rs"]
mod tests;
