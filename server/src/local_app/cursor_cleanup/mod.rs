//! Permanently removes inactive Cursor conversations, orphaned data and caches.
//!
//! ```text
//! scan   read-only inventory → sessions the UI offers for deletion
//! plan   expand the selection → session paths, database records and optional caches
//! apply  re-read the inventory, re-check the selection, then delete
//! ```
//!
//! Apply rebuilds the plan from the current inventory. It only deletes if the
//! expanded conversation IDs and preview totals still match the confirmation.
mod apply;
mod inventory;
mod keys;
mod paths;
mod plan;
mod process;
mod projects;
mod scan;
mod sql;
mod workspaces;

use serde::{Deserialize, Serialize};

use crate::{Error, Result};

pub use paths::CursorPaths;
pub use scan::{default_selection, Scan, Session, SessionKind};

/// A cleanup selection. Empty `ids` with `include_cache` only clears caches.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct CleanupRequest {
    #[serde(default)]
    pub ids: Vec<String>,
    #[serde(default)]
    pub include_cache: bool,
    #[serde(default)]
    pub include_browser: bool,
    #[serde(default)]
    pub include_history: bool,
    #[serde(default)]
    pub include_ai_tracking: bool,
}

/// What a selection deletes. `apply` returns the plan it executed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub selection: CleanupRequest,
    pub conversation_ids: std::collections::BTreeSet<String>,
    /// Selected conversations, before subagents are added.
    pub sessions: usize,
    /// Conversations deleted, including subagents of the selected roots.
    pub conversations: usize,
    pub files: u64,
    pub bytes: u64,
    /// Selected session headers and key/value records, excluding the search index.
    pub database_rows: u64,
    pub orphan_database_rows: u64,
    pub orphan_database_bytes: u64,
    pub orphan_layout_rows: u64,
    pub orphan_layout_bytes: u64,
    pub recent_workspace_entries: u64,
    pub project_files: u64,
    pub project_bytes: u64,
    pub cache_files: u64,
    pub cache_bytes: u64,
    pub browser_files: u64,
    pub browser_bytes: u64,
    pub history_files: u64,
    pub history_bytes: u64,
    pub ai_tracking_files: u64,
    pub ai_tracking_bytes: u64,
    pub stale_workspace_files: u64,
    pub stale_workspace_bytes: u64,
}

pub async fn scan() -> Result<Scan> {
    scan_at(&CursorPaths::resolve()?, process::cursor_running().await).await
}

pub async fn plan(request: CleanupRequest) -> Result<Plan> {
    plan_at(&CursorPaths::resolve()?, &request).await
}

pub async fn apply(request: Plan) -> Result<Plan> {
    let paths = CursorPaths::resolve()?;
    apply_at(&paths, &request, process::cursor_running).await
}

pub(crate) async fn scan_at(paths: &CursorPaths, cursor_running: bool) -> Result<Scan> {
    let inventory = inventory::load_inventory(paths).await?;
    let cache = paths.cache_directories();
    let browser = paths.browser_directories();
    let history = paths.history_directories();
    let ai_tracking = paths.ai_tracking_directories();
    let (stale_workspace_files, stale_workspace_bytes) =
        paths::stats(&inventory.workspace_prune.directories);
    Ok(Scan {
        cursor_running,
        sessions: scan::sessions(&inventory),
        cache_bytes: paths::stats(&cache).1,
        orphan_database_rows: count_keys(&inventory.orphan_database_keys),
        orphan_database_bytes: inventory.orphan_database_bytes,
        orphan_layout_rows: count_keys(&inventory.orphan_layout_keys),
        orphan_layout_bytes: inventory.orphan_layout_bytes,
        recent_workspace_entries: inventory.workspace_prune.removed_entries,
        browser_bytes: paths::stats(&browser).1,
        history_bytes: paths::stats(&history).1,
        ai_tracking_bytes: paths::stats(&ai_tracking).1,
        stale_workspace_files,
        stale_workspace_bytes,
    })
}

fn count_keys(
    databases: &std::collections::HashMap<
        std::path::PathBuf,
        std::collections::HashMap<String, Vec<String>>,
    >,
) -> u64 {
    databases
        .values()
        .flat_map(|tables| tables.values())
        .map(|keys| keys.len() as u64)
        .sum()
}

pub(crate) async fn plan_at(paths: &CursorPaths, request: &CleanupRequest) -> Result<Plan> {
    Ok(resolve_plan(paths, request).await?.0)
}

async fn resolve_plan(
    paths: &CursorPaths,
    request: &CleanupRequest,
) -> Result<(Plan, plan::Targets)> {
    let inventory = inventory::load_inventory(paths).await?;
    let roots = plan::resolve_roots(&inventory, &request.ids)?;
    let targets = plan::build(paths, &inventory, &roots, request).await?;
    Ok((plan::summarize(roots, request, &targets), targets))
}

fn require_stopped(running: bool) -> Result<()> {
    if running {
        return Err(Error::Config(
            "Cursor 正在运行。请完全退出 Cursor 后重试。".into(),
        ));
    }
    Ok(())
}

pub(crate) async fn apply_at<F: std::future::Future<Output = bool>>(
    paths: &CursorPaths,
    preview: &Plan,
    mut cursor_running: impl FnMut() -> F,
) -> Result<Plan> {
    require_stopped(cursor_running().await)?;
    let (executed, targets) = resolve_plan(paths, &preview.selection).await?;
    if &executed != preview {
        return Err(Error::Config("清理范围已变化，请重新预览后再执行。".into()));
    }
    require_stopped(cursor_running().await)?;
    apply::execute(paths, targets).await?;
    Ok(executed)
}

#[cfg(test)]
#[path = "../../tests/unit/local_app/cursor_cleanup/mod.rs"]
mod tests;
