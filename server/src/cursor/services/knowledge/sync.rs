//! Replays durable offline changes and mirrors only complete upstream lists.
use std::collections::BTreeMap;

use axum::{
    body::Body,
    http::{header, HeaderMap, HeaderValue, Method, Request, StatusCode},
};
use prost::Message;

use crate::{
    api::cursor::proxy,
    cursor::{destination, protocol::connect},
    Error, Result,
};

use super::{
    store::{JournalOp, RuleRecord, RuleStore},
    KnowledgeBaseAddRequest, KnowledgeBaseAddResponse, KnowledgeBaseListItem,
    KnowledgeBaseRemoveRequest, KnowledgeBaseRemoveResponse, KnowledgeBaseUpdateRequest,
    KnowledgeBaseUpdateResponse,
};

const ADD_PATH: &str = "/aiserver.v1.AiService/KnowledgeBaseAdd";
const UPDATE_PATH: &str = "/aiserver.v1.AiService/KnowledgeBaseUpdate";
const REMOVE_PATH: &str = "/aiserver.v1.AiService/KnowledgeBaseRemove";

#[derive(Default)]
pub struct Replay {
    pub ready: bool,
    /// Exists only for the current request, never persisted as an alias table.
    pub promoted: BTreeMap<String, String>,
    pub rejection: Option<proxy::BufferedResponse>,
}

pub async fn replay(
    upstream: &proxy::CursorProxy,
    headers: &HeaderMap,
    store: &RuleStore,
    target: Option<&str>,
) -> Result<Replay> {
    let mut replay = Replay::default();
    let count = match store.journal_len() {
        Ok(count) => count,
        Err(Error::Store(error)) => {
            // Unknown metadata means no local read/write is safe. Leave every
            // byte in place, but do not disable unrelated upstream service.
            tracing::error!(%error, "local rules cache disabled; upstream-only until explicit recovery");
            replay.ready = true;
            return Ok(replay);
        }
        Err(error) => return Err(error),
    };
    // Failed/unreadable records retain their intent and are visited once per
    // request. Only a request for that ID receives its current rejection.
    for _ in 0..count {
        let Some(entry) = store.journal_front()? else {
            break;
        };
        let outcome = match entry.op {
            JournalOp::Add => replay_add(upstream, headers, store, &entry).await,
            JournalOp::Update => replay_update(upstream, headers, store, &entry.id).await,
            JournalOp::Remove => replay_remove(upstream, headers, store, &entry.id).await,
        };
        match outcome {
            Err(Error::Io(error)) => {
                tracing::error!(id = entry.id, %error, "unreadable journal rule deferred; bytes and intent retained");
                store.defer_journal()?;
            }
            Err(error) => return Err(error),
            Ok(ReplayOutcome::Advanced(promoted)) => {
                if let Some(id) = promoted {
                    replay.promoted.insert(entry.id, id);
                }
            }
            Ok(ReplayOutcome::Unreachable) => return Ok(replay),
            Ok(ReplayOutcome::Rejected(response)) => {
                tracing::warn!(id = entry.id, status = %response.status, "offline change rejected; local intent retained");
                if target == Some(entry.id.as_str()) {
                    replay.rejection = Some(response);
                    return Ok(replay);
                }
                store.defer_journal()?;
            }
        }
    }
    replay.ready = true;
    Ok(replay)
}

pub fn mirror(
    store: &RuleStore,
    items: Vec<KnowledgeBaseListItem>,
    scope: &str,
    complete: bool,
) -> Result<()> {
    let pending = store.pending_ids()?;
    let records = items
        .into_iter()
        .filter(|item| !pending.contains(&item.id))
        .map(|item| {
            let git_origin = if scope.is_empty() {
                store.scope(&item.id)?.unwrap_or_default()
            } else {
                scope.to_owned()
            };
            Ok(RuleRecord {
                id: item.id,
                knowledge: item.knowledge,
                title: item.title,
                created_at: item.created_at,
                is_generated: item.is_generated,
                git_origin,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    if complete && pending.is_empty() {
        store.replace_all(&records)
    } else {
        for record in records {
            store.mirror_upsert(&record)?;
        }
        Ok(())
    }
}

enum ReplayOutcome {
    Advanced(Option<String>),
    Unreachable,
    Rejected(proxy::BufferedResponse),
}

fn local_rejection(message: impl Into<String>) -> ReplayOutcome {
    ReplayOutcome::Rejected(proxy::BufferedResponse {
        status: StatusCode::CONFLICT,
        headers: HeaderMap::new(),
        body: message.into().into_bytes().into(),
    })
}

async fn replay_add(
    upstream: &proxy::CursorProxy,
    headers: &HeaderMap,
    store: &RuleStore,
    entry: &super::store::JournalEntry,
) -> Result<ReplayOutcome> {
    let id = entry.id.as_str();
    let Some(record) = store.get(id)? else {
        return Ok(local_rejection(format!(
            "pending add {id} has no local rule; intent retained"
        )));
    };
    let message = KnowledgeBaseAddRequest {
        knowledge: record.knowledge,
        title: record.title,
        git_origin: record.git_origin,
        composer_id: entry.composer_id.clone(),
    };
    let response = match send(upstream, headers, ADD_PATH, &message).await {
        SendOutcome::Ok(response) => response,
        SendOutcome::Rejected(response) => return Ok(ReplayOutcome::Rejected(response)),
        SendOutcome::Unreachable => return Ok(ReplayOutcome::Unreachable),
    };
    let reply = connect::decode_unary::<KnowledgeBaseAddResponse>(&response.body)
        .map_err(|error| Error::Provider(format!("invalid replay add response: {error}")))?;
    if !reply.success {
        return Ok(ReplayOutcome::Rejected(response));
    }
    if reply.id.is_empty() {
        return Ok(local_rejection(
            "upstream accepted add without an ID; intent retained",
        ));
    }
    // Preserve both local files and the pending intent when promotion conflicts.
    if let Err(error) = store.promote_and_pop(id, &reply.id) {
        return Ok(local_rejection(format!(
            "accepted upstream add {} could not be promoted: {error}",
            reply.id
        )));
    }
    Ok(ReplayOutcome::Advanced(Some(reply.id)))
}

async fn replay_update(
    upstream: &proxy::CursorProxy,
    headers: &HeaderMap,
    store: &RuleStore,
    id: &str,
) -> Result<ReplayOutcome> {
    let Some(record) = store.get(id)? else {
        return Ok(local_rejection(format!(
            "pending update {id} has no local rule; intent retained"
        )));
    };
    let message = KnowledgeBaseUpdateRequest {
        id: id.into(),
        knowledge: record.knowledge,
        title: record.title,
    };
    let response = match send(upstream, headers, UPDATE_PATH, &message).await {
        SendOutcome::Ok(response) => response,
        SendOutcome::Rejected(response) => return Ok(ReplayOutcome::Rejected(response)),
        SendOutcome::Unreachable => return Ok(ReplayOutcome::Unreachable),
    };
    let reply = connect::decode_unary::<KnowledgeBaseUpdateResponse>(&response.body)
        .map_err(|error| Error::Provider(format!("invalid replay update response: {error}")))?;
    if !reply.success {
        return Ok(ReplayOutcome::Rejected(response));
    }
    store.pop_journal()?;
    Ok(ReplayOutcome::Advanced(None))
}

async fn replay_remove(
    upstream: &proxy::CursorProxy,
    headers: &HeaderMap,
    store: &RuleStore,
    id: &str,
) -> Result<ReplayOutcome> {
    let message = KnowledgeBaseRemoveRequest { id: id.into() };
    let response = match send(upstream, headers, REMOVE_PATH, &message).await {
        SendOutcome::Ok(response) => response,
        SendOutcome::Rejected(response) => return Ok(ReplayOutcome::Rejected(response)),
        SendOutcome::Unreachable => return Ok(ReplayOutcome::Unreachable),
    };
    let reply = connect::decode_unary::<KnowledgeBaseRemoveResponse>(&response.body)
        .map_err(|error| Error::Provider(format!("invalid replay remove response: {error}")))?;
    if !reply.success {
        return Ok(ReplayOutcome::Rejected(response));
    }
    store.pop_journal()?;
    Ok(ReplayOutcome::Advanced(None))
}

enum SendOutcome {
    Ok(proxy::BufferedResponse),
    Rejected(proxy::BufferedResponse),
    Unreachable,
}

async fn send(
    upstream: &proxy::CursorProxy,
    template: &HeaderMap,
    path: &str,
    message: &impl Message,
) -> SendOutcome {
    let mut headers = template.clone();
    headers.remove(destination::UPSTREAM_URL_HEADER);
    headers.remove(header::CONTENT_LENGTH);
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/proto"),
    );
    let mut request = Request::new(Body::from(message.encode_to_vec()));
    *request.method_mut() = Method::POST;
    *request.uri_mut() = path.parse().expect("replay path is a valid URI");
    *request.headers_mut() = headers;
    match proxy::forward_buffered(upstream, request).await {
        Ok(response) if response.status.is_success() => SendOutcome::Ok(response),
        Ok(response) if response.status.is_server_error() => SendOutcome::Unreachable,
        Ok(response) => SendOutcome::Rejected(response),
        Err(error) => {
            tracing::warn!(path, %error, "rules upstream unreachable");
            SendOutcome::Unreachable
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/cursor/services/knowledge/sync.rs"]
mod tests;
