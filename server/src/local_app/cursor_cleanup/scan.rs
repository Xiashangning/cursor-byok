//! Turns an inventory into the session list the UI offers for deletion.
use std::{
    collections::{BTreeSet, HashSet},
    fs,
    io::{BufRead, BufReader},
    path::Path,
};

use serde::Serialize;
use serde_json::Value;

use super::inventory::Inventory;

/// Why a session is offered for deletion. The UI defaults the selection to
/// `Empty` and `Orphan`; everything else must be picked explicitly.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    /// No message was ever stored for the conversation.
    Empty,
    /// Data exists on disk with no `composerHeaders` row describing it.
    Orphan,
    /// Archived in `composerHeaders` or in the search index.
    Archived,
    /// An ordinary inactive conversation.
    History,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Session {
    pub id: String,
    pub kind: SessionKind,
    pub title: String,
    pub preview: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    /// Messages stored for this conversation, across every storage Cursor uses.
    pub message_count: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Scan {
    /// True while Cursor still holds its databases; deletion stays blocked.
    pub cursor_running: bool,
    pub sessions: Vec<Session>,
    pub cache_bytes: u64,
    pub orphan_database_rows: u64,
    pub orphan_database_bytes: u64,
    pub orphan_layout_rows: u64,
    pub orphan_layout_bytes: u64,
    pub recent_workspace_entries: u64,
    pub browser_bytes: u64,
    pub history_bytes: u64,
    pub ai_tracking_bytes: u64,
    pub stale_workspace_files: u64,
    pub stale_workspace_bytes: u64,
}

fn classify(id: &str, inventory: &Inventory) -> Option<SessionKind> {
    if !inventory.deletable(id) {
        return None;
    }
    let header = inventory.headers.get(id);
    if inventory.search_archived.contains(id) || header.is_some_and(|h| h.archived) {
        return Some(SessionKind::Archived);
    }
    if inventory.search_updated.contains_key(id) || inventory.parents_with_history.contains(id) {
        return Some(SessionKind::History);
    }
    if header.is_none() {
        return Some(SessionKind::Orphan);
    }
    if inventory.messages.get(id).copied().unwrap_or(0) == 0 {
        return Some(SessionKind::Empty);
    }
    Some(SessionKind::History)
}

pub(super) fn sessions(inventory: &Inventory) -> Vec<Session> {
    let mut ids: BTreeSet<&str> = inventory.headers.keys().map(String::as_str).collect();
    ids.extend(inventory.transcript_roots.keys().map(String::as_str));
    ids.extend(inventory.store_roots.keys().map(String::as_str));
    ids.extend(inventory.search_updated.keys().map(String::as_str));

    let mut sessions: Vec<Session> = ids
        .into_iter()
        .filter_map(|id| {
            let kind = classify(id, inventory)?;
            Some(build_session(id, kind, inventory))
        })
        .collect();
    sessions.sort_by(|left, right| {
        right
            .updated_at_ms
            .cmp(&left.updated_at_ms)
            .then_with(|| left.id.cmp(&right.id))
    });
    sessions
}

fn build_session(id: &str, kind: SessionKind, inventory: &Inventory) -> Session {
    let header = inventory.headers.get(id);
    let preview = inventory
        .transcript_roots
        .get(id)
        .into_iter()
        .flatten()
        .find_map(|directory| first_user_message(directory, id))
        .unwrap_or_default();
    let title = header
        .map(|header| header.name.trim())
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            inventory
                .search_titles
                .get(id)
                .map(|title| title.trim())
                .filter(|title| !title.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| {
            preview
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "无标题会话".to_owned());
    Session {
        id: id.to_owned(),
        kind,
        title,
        preview,
        created_at_ms: header.map_or(0, |header| header.created_at_ms),
        updated_at_ms: header
            .map(|header| header.updated_at_ms)
            .filter(|value| *value > 0)
            .or_else(|| inventory.search_updated.get(id).copied())
            .unwrap_or(0),
        message_count: inventory.messages.get(id).copied().unwrap_or(0),
    }
}

/// The first user turn of a transcript, used as the list preview. Only the
/// first lines are read; a transcript can be hundreds of megabytes.
fn first_user_message(directory: &Path, id: &str) -> Option<String> {
    let path = directory.join(format!("{id}.jsonl"));
    if !super::paths::unlinked(&path) || !path.is_file() {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    for line in BufReader::new(file).lines().take(20) {
        let line = line.ok()?;
        let value: Value = serde_json::from_str(&line).ok()?;
        if value.get("role").and_then(Value::as_str) != Some("user") {
            continue;
        }
        let text = message_text(&value);
        if !text.is_empty() {
            return Some(text);
        }
    }
    None
}

/// Cursor writes user text as a string, a content-part array, or a top-level
/// `text`/`richText` field depending on the surface that produced it.
fn message_text(value: &Value) -> String {
    let content = value
        .get("message")
        .and_then(|message| message.get("content"))
        .or_else(|| value.get("content"));
    let text = match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => ["text", "richText"]
            .iter()
            .filter_map(|key| value.get(*key).and_then(Value::as_str))
            .find(|text| !text.trim().is_empty())
            .unwrap_or_default()
            .to_owned(),
    };
    let query = text
        .split_once("<user_query>")
        .and_then(|(_, rest)| rest.split_once("</user_query>"))
        .map(|(query, _)| query.to_owned())
        .unwrap_or(text);
    query
        .trim()
        .chars()
        .map(|character| {
            if character.is_control() && character != '\n' {
                ' '
            } else {
                character
            }
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Ids the UI would pre-select: everything with no content and no owner.
pub fn default_selection(sessions: &[Session]) -> HashSet<String> {
    sessions
        .iter()
        .filter(|session| matches!(session.kind, SessionKind::Empty | SessionKind::Orphan))
        .map(|session| session.id.clone())
        .collect()
}
