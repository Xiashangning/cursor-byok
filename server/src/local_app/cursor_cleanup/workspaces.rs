//! Removes stale local workspaces from directory storage and the recent lists.
use std::{collections::HashMap, path::PathBuf};

use serde_json::Value;
use url::Url;

use super::{paths::CursorPaths, Error, Result};

pub(super) struct WorkspacePrune {
    pub directories: Vec<PathBuf>,
    pub updates: Vec<(&'static str, Vec<u8>)>,
    pub storage_json: Option<Vec<u8>>,
    pub removed_entries: u64,
}

/// Prunes workspaces whose `file://` folder no longer exists. Remote workspaces
/// and anything that cannot be proven stale are retained.
pub(super) fn prune(
    paths: &CursorPaths,
    metadata: Option<&[u8]>,
    recent: Option<&[u8]>,
    projects: Option<&[u8]>,
) -> Result<WorkspacePrune> {
    let mut removed_entries = 0;
    let mut updates = Vec::new();
    let mut folders = HashMap::new();

    if let Some(raw) = metadata {
        let mut value = parse(raw, "workspaceMetadata.entries")?;
        let entries = array(&mut value, "entries", "workspaceMetadata.entries")?;
        for entry in entries.iter() {
            if let (Some(id), Some(uri)) = (
                entry.get("workspaceId").and_then(Value::as_str),
                entry.get("folderUri").and_then(Value::as_str),
            ) {
                folders.insert(id.to_owned(), uri.to_owned());
            }
        }
        let before = entries.len();
        entries.retain(|entry| !entry_stale(entry));
        removed_entries += (before - entries.len()) as u64;
        if entries.len() != before {
            updates.push(("workspaceMetadata.entries", compact(&value)?));
        }
    }

    if let Some(raw) = recent {
        let mut value = parse(raw, "history.recentlyOpenedPathsList")?;
        let entries = array(&mut value, "entries", "history.recentlyOpenedPathsList")?;
        let before = entries.len();
        entries.retain(|entry| {
            entry
                .get("folderUri")
                .and_then(Value::as_str)
                .is_none_or(|uri| missing_local(uri).is_none())
        });
        removed_entries += (before - entries.len()) as u64;
        if entries.len() != before {
            updates.push(("history.recentlyOpenedPathsList", compact(&value)?));
        }
    }

    if let Some(raw) = projects {
        let mut value = parse(raw, "cursor/glass.additionalProjects")?;
        let entries = value
            .as_array_mut()
            .ok_or_else(|| invalid("cursor/glass.additionalProjects"))?;
        let before = entries.len();
        entries.retain(|entry| {
            entry
                .pointer("/workspaceIdentifier/uri/external")
                .or_else(|| entry.pointer("/workspaceIdentifier/uri/path"))
                .and_then(Value::as_str)
                .is_none_or(|uri| missing_local(uri).is_none())
        });
        removed_entries += (before - entries.len()) as u64;
        if entries.len() != before {
            updates.push(("cursor/glass.additionalProjects", compact(&value)?));
        }
    }

    let mut directories = Vec::new();
    for directory in paths.workspace_directories()? {
        let Some(id) = directory.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if id == "empty-window" {
            continue;
        }
        if folders
            .get(id)
            .is_some_and(|uri| missing_local(uri).is_some())
        {
            directories.push(directory);
        }
    }

    let storage = paths.storage_file();
    let storage_json = if storage.is_file() {
        if !super::paths::checked_unlinked(&storage)? {
            return Err(Error::Config(format!(
                "cannot inventory linked Cursor path: {}",
                storage.display()
            )));
        }
        let mut value = parse(&std::fs::read(&storage)?, "storage.json")?;
        let before = value
            .pointer("/profileAssociations/workspaces")
            .and_then(Value::as_object)
            .map_or(0, serde_json::Map::len);
        if let Some(workspaces) = value
            .pointer_mut("/profileAssociations/workspaces")
            .and_then(Value::as_object_mut)
        {
            workspaces.retain(|uri, _| missing_local(uri).is_none());
        }
        let after = value
            .pointer("/profileAssociations/workspaces")
            .and_then(Value::as_object)
            .map_or(0, serde_json::Map::len);
        removed_entries += (before - after) as u64;
        (before != after).then(|| pretty(&value)).transpose()?
    } else {
        None
    };

    Ok(WorkspacePrune {
        directories,
        updates,
        storage_json,
        removed_entries,
    })
}

fn array<'a>(value: &'a mut Value, key: &str, name: &str) -> Result<&'a mut Vec<Value>> {
    value
        .get_mut(key)
        .and_then(Value::as_array_mut)
        .ok_or_else(|| invalid(name))
}

fn entry_stale(entry: &Value) -> bool {
    entry
        .get("folderUri")
        .and_then(Value::as_str)
        .is_some_and(|uri| missing_local(uri).is_some())
}

fn missing_local(uri: &str) -> Option<PathBuf> {
    let url = Url::parse(uri).ok()?;
    if url.scheme() != "file" {
        return None;
    }
    let path = url.to_file_path().ok()?;
    (!path.exists()).then_some(path)
}

fn parse(raw: &[u8], name: &str) -> Result<Value> {
    serde_json::from_slice(raw).map_err(|_| invalid(name))
}

fn invalid(name: &str) -> Error {
    Error::Config(format!("无法读取 Cursor 的工作区列表：{name}"))
}

fn compact(value: &Value) -> Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(|_| invalid("workspace update"))
}

fn pretty(value: &Value) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(value).map_err(|_| invalid("storage.json"))?;
    bytes.push(b'\n');
    Ok(bytes)
}
