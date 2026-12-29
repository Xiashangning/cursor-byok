//! Facade constant and target-label tests.

use super::{local_target, target_for, CLIENT_VERSION};

#[test]
fn client_version_is_the_only_supported_cursor_surface() {
    assert_eq!(CLIENT_VERSION, "3.27.22");
}

#[test]
fn target_labels_match_the_extracted_manifest() {
    assert_eq!(target_for("macos", "aarch64"), Some("darwin-arm64"));
    assert_eq!(target_for("macos", "x86_64"), Some("darwin-x64"));
    assert_eq!(target_for("linux", "aarch64"), Some("linux-arm64"));
    assert_eq!(target_for("linux", "x86_64"), Some("linux-x64"));
    assert_eq!(target_for("windows", "x86_64"), None);
    assert_eq!(target_for("freebsd", "aarch64"), None);
    assert_eq!(
        local_target(),
        target_for(std::env::consts::OS, std::env::consts::ARCH)
    );
}

mod turn;
