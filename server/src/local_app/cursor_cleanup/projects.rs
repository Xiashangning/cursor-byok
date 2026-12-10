//! Retires project directories once none of their transcripts survive.
use std::{
    collections::{BTreeSet, HashSet},
    path::{Path, PathBuf},
};

use super::{
    paths::{self, CursorPaths},
    Result,
};

/// Project cleanup split by how the plan reports it: orphan transcripts are
/// session files, retired caches/tools are project files, and empty dirs carry
/// no bytes.
#[derive(Default)]
pub(super) struct ProjectPrune {
    pub transcript_paths: Vec<PathBuf>,
    pub project_paths: Vec<PathBuf>,
    pub empty_dirs: Vec<PathBuf>,
}

/// `known` lists conversation ids that still have a database record or are
/// queued; every other transcript directory is orphaned.
pub(super) fn prune(
    paths_root: &CursorPaths,
    known: &HashSet<String>,
    deleted: &BTreeSet<String>,
) -> Result<ProjectPrune> {
    let mut prune = ProjectPrune::default();
    for project in paths_root.project_directories()? {
        let transcripts = project.join("agent-transcripts");
        let mut remaining = 0;
        if paths::unlinked(&transcripts) && transcripts.is_dir() {
            for entry in std::fs::read_dir(&transcripts)? {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                if entry.file_type()?.is_dir() && paths::is_uuid(&name) {
                    if deleted.contains(&name) {
                        continue;
                    }
                    if !known.contains(&name) {
                        if paths::unlinked(&entry.path()) {
                            prune.transcript_paths.push(entry.path());
                        }
                        continue;
                    }
                }
                remaining += 1;
            }
        }

        if remaining > 0 {
            continue;
        }
        if transcripts.is_dir() {
            prune.empty_dirs.push(transcripts);
        }
        for cache in ["mcps", "terminals", "agent-tools"] {
            push_dir(&mut prune.project_paths, &project.join(cache));
        }
        push_dir(
            &mut prune.project_paths,
            &project.join("canvases/node_modules"),
        );
        push_file(
            &mut prune.project_paths,
            &project.join("canvases/tsconfig.json"),
        );
        let canvases = project.join("canvases");
        if paths::unlinked(&canvases) && generated_canvas_only(&canvases) {
            prune.empty_dirs.push(canvases);
        }
        if disposable(&project) {
            prune.empty_dirs.push(project);
        }
    }
    Ok(prune)
}

fn push_dir(paths: &mut Vec<PathBuf>, path: &Path) {
    if paths::unlinked(path) && path.is_dir() {
        paths.push(path.to_owned());
    }
}

fn push_file(paths: &mut Vec<PathBuf>, path: &Path) {
    if paths::unlinked(path) && path.is_file() {
        paths.push(path.to_owned());
    }
}

fn disposable(project: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(project) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        match name.as_ref() {
            "agent-transcripts" | "mcps" | "terminals" | "agent-tools" => {}
            "canvases" => {
                if !generated_canvas_only(&entry.path()) {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

fn generated_canvas_only(directory: &Path) -> bool {
    let Ok(children) = std::fs::read_dir(directory) else {
        return false;
    };
    children.flatten().all(|child| {
        matches!(
            child.file_name().to_str(),
            Some("node_modules" | "tsconfig.json")
        )
    })
}
