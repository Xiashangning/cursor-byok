//! Detects a running Cursor IDE, which blocks deletion of its databases.
//!
//! Only the desktop app and its helpers count: `cursor-agent` is a separate
//! CLI that outlives the IDE and does not hold the IDE databases.
use tokio::process::Command;

pub(super) async fn cursor_running() -> bool {
    #[cfg(unix)]
    let output = Command::new("ps").args(["-axo", "comm="]).output().await;
    #[cfg(windows)]
    let output = Command::new("tasklist")
        .args(["/FO", "CSV", "/NH"])
        .output()
        .await;
    #[cfg(any(unix, windows))]
    {
        let Ok(output) = output else { return true };
        if !output.status.success() || !output.stderr.is_empty() {
            return true;
        }
        listing_blocks_cleanup(std::str::from_utf8(&output.stdout).ok(), cfg!(windows))
    }
    #[cfg(not(any(unix, windows)))]
    {
        true
    }
}

pub(super) fn listing_blocks_cleanup(listing: Option<&str>, windows_csv: bool) -> bool {
    let Some(listing) = listing.filter(|s| !s.trim().is_empty()) else {
        return true;
    };
    listing.lines().any(|line| {
        let mut name = line.trim();
        if windows_csv {
            // tasklist's first quoted field is the image name, not the whole row.
            let Some((image, _)) = name
                .strip_prefix('"')
                .and_then(|row| row.split_once("\",\""))
            else {
                return true;
            };
            if image.is_empty() {
                return true;
            }
            name = image;
        }
        let basename = name
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let name = basename.strip_suffix(".exe").unwrap_or(&basename);
        name == "cursor" || name.starts_with("cursor helper")
    })
}
