//! Durable file publication.

use std::path::Path;

/// Atomically replaces `target` with `source` without removing `target` first.
/// If replacement fails, the previous target remains in place.
pub(crate) fn replace_file(source: &Path, target: &Path) -> std::io::Result<()> {
    std::fs::rename(source, target)
}
