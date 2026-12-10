//! Expands a selection into paths and database records. Shared content blobs are retained.
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
};

use serde_json::Value;
use sqlx::Row;

use super::{
    inventory::{expand_targets, Inventory},
    keys,
    paths::{self, CursorPaths},
    projects, sql, CleanupRequest, Error, Plan, Result,
};

const PLAN_REGISTRY: &str = "composer.planRegistry";

/// The fully resolved work of one cleanup, built immediately before execution.
#[derive(Default)]
pub(super) struct Targets {
    pub conversation_ids: BTreeSet<String>,
    pub session_paths: Vec<PathBuf>,
    pub cache_paths: Vec<PathBuf>,
    pub browser_paths: Vec<PathBuf>,
    pub history_paths: Vec<PathBuf>,
    pub ai_tracking_paths: Vec<PathBuf>,
    pub stale_workspace_paths: Vec<PathBuf>,
    pub project_paths: Vec<PathBuf>,
    pub project_empty_dirs: Vec<PathBuf>,
    /// Database file → table → keys carrying a deleted conversation id.
    pub database_keys: HashMap<PathBuf, HashMap<String, Vec<String>>>,
    pub orphan_database_keys: HashMap<PathBuf, HashMap<String, Vec<String>>>,
    pub orphan_layout_keys: HashMap<PathBuf, HashMap<String, Vec<String>>>,
    pub item_updates: Vec<(String, Vec<u8>)>,
    pub storage_json: Option<Vec<u8>>,
    pub header_count: u64,
    pub orphan_database_bytes: u64,
    pub orphan_layout_bytes: u64,
    pub recent_workspace_entries: u64,
}

/// Rejects any id the current inventory does not offer. A conversation that
/// became active, or disappeared, since the UI scan must never be deleted.
pub(super) fn resolve_roots(
    inventory: &Inventory,
    requested: &[String],
) -> Result<BTreeSet<String>> {
    let mut roots = BTreeSet::new();
    for id in requested {
        if roots.contains(id) {
            continue;
        }
        if !inventory.offers(id) || !inventory.deletable(id) {
            return Err(Error::Config(format!(
                "会话 {id} 当前不可清理：它可能已在 Cursor 中打开，或已不存在。请重新扫描。"
            )));
        }
        roots.insert(id.clone());
    }
    Ok(roots)
}

pub(super) async fn build(
    paths: &CursorPaths,
    inventory: &Inventory,
    roots: &BTreeSet<String>,
    request: &CleanupRequest,
) -> Result<Targets> {
    let conversation_ids = expand_targets(&inventory.headers, roots);
    let mut session_paths = inventory.session_paths(&conversation_ids);
    let known: HashSet<String> = inventory
        .headers
        .keys()
        .chain(inventory.search_updated.keys())
        .chain(inventory.protected.iter())
        .cloned()
        .collect();
    let mut project_paths = Vec::new();
    let mut project_empty_dirs = Vec::new();
    if !conversation_ids.is_empty() {
        let project = projects::prune(paths, &known, &conversation_ids)?;
        session_paths.extend(project.transcript_paths);
        project_paths = project.project_paths;
        project_empty_dirs = project.empty_dirs;
        for (id, directory) in &inventory.local_loop_roots {
            if !known.contains(id) && !conversation_ids.contains(id) {
                session_paths.push(directory.clone());
            }
        }
    }
    let (registry, mut plan_files) = prune_plan_registry(paths, inventory, &conversation_ids)?;
    session_paths.append(&mut plan_files);

    let mut item_updates = Vec::new();
    for (key, value) in &inventory.workspace_prune.updates {
        item_updates.push(((*key).to_owned(), value.clone()));
    }
    if let Some(value) = registry {
        item_updates.push((PLAN_REGISTRY.to_owned(), value));
    }
    for (key, value) in &inventory.tab_places {
        if let Some(value) = prune_places(value, inventory, &conversation_ids)? {
            item_updates.push((key.clone(), value));
        }
    }

    let mut database_keys = HashMap::new();
    for database in paths.state_databases()? {
        let keys = matching_keys(&database, &conversation_ids).await?;
        // Headers may exist without matching key/value records.
        if !keys.is_empty() || database == paths.global_db() {
            database_keys.insert(database, keys);
        }
    }

    let header_count = conversation_ids
        .iter()
        .filter(|id| inventory.headers.contains_key(*id))
        .count() as u64;
    Ok(Targets {
        conversation_ids,
        session_paths,
        cache_paths: if request.include_cache {
            paths.cache_directories()
        } else {
            Vec::new()
        },
        browser_paths: if request.include_browser {
            paths.browser_directories()
        } else {
            Vec::new()
        },
        history_paths: if request.include_history {
            paths.history_directories()
        } else {
            Vec::new()
        },
        ai_tracking_paths: if request.include_ai_tracking {
            paths.ai_tracking_directories()
        } else {
            Vec::new()
        },
        stale_workspace_paths: inventory.workspace_prune.directories.clone(),
        project_paths,
        project_empty_dirs,
        database_keys,
        orphan_database_keys: inventory.orphan_database_keys.clone(),
        orphan_layout_keys: inventory.orphan_layout_keys.clone(),
        item_updates,
        storage_json: inventory.workspace_prune.storage_json.clone(),
        header_count,
        orphan_database_bytes: inventory.orphan_database_bytes,
        orphan_layout_bytes: inventory.orphan_layout_bytes,
        recent_workspace_entries: inventory.workspace_prune.removed_entries,
    })
}

/// Keys of `cursorDiskKV` and `ItemTable` owned by a selected conversation.
async fn matching_keys(
    database: &Path,
    ids: &BTreeSet<String>,
) -> Result<HashMap<String, Vec<String>>> {
    let mut connection = sql::open(database).await?;
    let mut matched = HashMap::new();
    for table in ["cursorDiskKV", "ItemTable"] {
        if !sql::table_exists(&mut connection, table).await? {
            continue;
        }
        let mut keys = Vec::new();
        sql::for_each_row(
            &mut connection,
            &format!("SELECT key FROM {table}"),
            |row| {
                let key: String = row.get("key");
                if keys::conversation_owner(&key)
                    .or_else(|| keys::layout_owner(&key))
                    .is_some_and(|owner| ids.contains(owner))
                {
                    keys.push(key);
                }
            },
        )
        .await?;
        if !keys.is_empty() {
            matched.insert(table.to_owned(), keys);
        }
    }
    Ok(matched)
}

fn orphaned(inventory: &Inventory, id: &str) -> bool {
    !inventory.offers(id) && !inventory.protected.contains(id)
}

fn prune_plan_registry(
    paths: &CursorPaths,
    inventory: &Inventory,
    deleted: &BTreeSet<String>,
) -> Result<(Option<Vec<u8>>, Vec<PathBuf>)> {
    let Some(raw) = inventory.plan_registry.as_deref() else {
        return Ok((None, Vec::new()));
    };
    let mut value: Value = serde_json::from_slice(raw)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| Error::Config("无法读取 Cursor 的计划注册表。".into()))?;
    let plans = paths.plans_directory();
    let mut files = Vec::new();
    let object = value.as_object_mut().expect("checked above");
    let before = object.len();
    object.retain(|_, entry| {
        let Some(created) = entry.get("createdBy").and_then(Value::as_str) else {
            return true;
        };
        if !deleted.contains(created) && !orphaned(inventory, created) {
            return true;
        }
        if let Some(path) = entry
            .pointer("/uri/fsPath")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .filter(|path| path.starts_with(&plans) && paths::unlinked(path) && path.is_file())
        {
            files.push(path);
        }
        false
    });
    if object.len() == before {
        return Ok((None, files));
    }
    let bytes = serde_json::to_vec(&value)
        .map_err(|_| Error::Config("无法写入 Cursor 的计划注册表。".into()))?;
    Ok((Some(bytes), files))
}

fn prune_places(
    raw: &[u8],
    inventory: &Inventory,
    deleted: &BTreeSet<String>,
) -> Result<Option<Vec<u8>>> {
    let mut value: Value = serde_json::from_slice(raw)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| Error::Config("无法读取 Cursor 的标签页位置。".into()))?;
    let Some(tabs) = value.get_mut("tabs").and_then(Value::as_object_mut) else {
        return Ok(None);
    };
    let before = tabs.len();
    tabs.retain(|key, _| {
        let Some(id) = key.strip_prefix("side-chat:") else {
            return true;
        };
        !deleted.contains(id) && !orphaned(inventory, id)
    });
    if tabs.len() == before {
        return Ok(None);
    }
    let bytes = serde_json::to_vec(&value)
        .map_err(|_| Error::Config("无法写入 Cursor 的标签页位置。".into()))?;
    Ok(Some(bytes))
}

pub(super) fn summarize(
    roots: BTreeSet<String>,
    request: &CleanupRequest,
    targets: &Targets,
) -> Plan {
    let (files, bytes) = paths::stats(&targets.session_paths);
    let (cache_files, cache_bytes) = paths::stats(&targets.cache_paths);
    let (browser_files, browser_bytes) = paths::stats(&targets.browser_paths);
    let (history_files, history_bytes) = paths::stats(&targets.history_paths);
    let (ai_tracking_files, ai_tracking_bytes) = paths::stats(&targets.ai_tracking_paths);
    let (stale_workspace_files, stale_workspace_bytes) =
        paths::stats(&targets.stale_workspace_paths);
    let (project_files, project_bytes) = paths::stats(&targets.project_paths);
    let database_rows = targets
        .database_keys
        .values()
        .flat_map(|tables| tables.values())
        .map(|keys| keys.len() as u64)
        .sum::<u64>()
        + targets.header_count;
    Plan {
        sessions: roots.len(),
        selection: request.clone(),
        conversation_ids: targets.conversation_ids.clone(),
        conversations: targets.conversation_ids.len(),
        files,
        bytes,
        database_rows,
        orphan_database_rows: count_keys(&targets.orphan_database_keys),
        orphan_database_bytes: targets.orphan_database_bytes,
        orphan_layout_rows: count_keys(&targets.orphan_layout_keys),
        orphan_layout_bytes: targets.orphan_layout_bytes,
        recent_workspace_entries: targets.recent_workspace_entries,
        project_files,
        project_bytes,
        cache_files,
        cache_bytes,
        browser_files,
        browser_bytes,
        history_files,
        history_bytes,
        ai_tracking_files,
        ai_tracking_bytes,
        stale_workspace_files,
        stale_workspace_bytes,
    }
}

fn count_keys(databases: &HashMap<PathBuf, HashMap<String, Vec<String>>>) -> u64 {
    databases
        .values()
        .flat_map(|tables| tables.values())
        .map(|keys| keys.len() as u64)
        .sum()
}
