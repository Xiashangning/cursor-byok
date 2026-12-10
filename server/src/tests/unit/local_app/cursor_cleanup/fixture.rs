//! Builds an isolated Cursor installation for cleanup tests.
#![allow(dead_code)]

use super::{databases::*, files::*};
use crate::local_app::cursor_cleanup::CursorPaths;

pub(super) const ACTIVE: &str = "11111111-1111-1111-1111-111111111111";
pub(super) const HISTORY: &str = "22222222-2222-2222-2222-222222222222";
pub(super) const EMPTY: &str = "33333333-3333-3333-3333-333333333333";
pub(super) const ORPHAN: &str = "44444444-4444-4444-4444-444444444444";
pub(super) const ARCHIVED: &str = "55555555-5555-5555-5555-555555555555";
pub(super) const SUBAGENT: &str = "66666666-6666-6666-6666-666666666666";
pub(super) const DRAFT: &str = "77777777-7777-7777-7777-777777777777";
pub(super) const BLOB_LIVE: &str =
    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
pub(super) const BLOB_BINARY_REF: &str =
    "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
pub(super) const TIMESTAMP: i64 = 1_700_000_000_000;

pub(super) struct Fixture {
    directory: tempfile::TempDir,
    pub(super) paths: CursorPaths,
}

impl Fixture {
    pub(super) fn root(&self) -> &std::path::Path {
        self.directory.path()
    }

    pub(super) fn non_cache_files(
        &self,
    ) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
        let cache = self.root().join("Library/Application Support/Cursor/Cache");
        walkdir::WalkDir::new(self.root())
            .into_iter()
            .map(|entry| entry.unwrap())
            .filter(|entry| entry.file_type().is_file() && !entry.path().starts_with(&cache))
            .map(|entry| {
                (
                    entry.path().to_owned(),
                    std::fs::read(entry.path()).unwrap(),
                )
            })
            .collect()
    }
}

pub(super) async fn fixture() -> Fixture {
    let directory = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
    let support = directory.path().join("Library/Application Support/Cursor");
    let dot_cursor = directory.path().join(".cursor");
    for relative in [
        "User/globalStorage",
        "User/workspaceStorage/ws1",
        "User/globalStorage/anysphere.cursor-agent-host",
        "AgentStores/cursor_agent_stores",
        "Cache",
    ] {
        std::fs::create_dir_all(support.join(relative)).unwrap();
    }
    write_global_db(&support.join("User/globalStorage/state.vscdb")).await;
    write_workspace_db(&support.join("User/workspaceStorage/ws1/state.vscdb")).await;
    write_agent_host_db(
        &support
            .join("User/globalStorage/anysphere.cursor-agent-host")
            .join("data.sqlite"),
    )
    .await;
    write_search_db(&support.join("User/globalStorage/conversation-search.db")).await;
    write_files(&dot_cursor, &support);
    let stores = support.join("AgentStores/cursor_agent_stores");
    Fixture {
        directory,
        paths: CursorPaths::at(dot_cursor, support, stores),
    }
}
