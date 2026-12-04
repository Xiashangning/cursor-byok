use super::*;

fn write_plugin(directory: &Path, id: &str, name: &str) {
    fs::create_dir_all(directory.join("assets")).unwrap();
    fs::write(
        directory.join("plugin.json"),
        format!(
            r#"{{
                  "apiVersion": 1,
                  "id": "{id}",
                  "name": "{name}",
                  "version": "0.1.0",
                  "icon": "assets/icon.svg",
                  "entry": "main.ts"
                }}"#
        ),
    )
    .unwrap();
    fs::write(directory.join("main.ts"), "export {}\n").unwrap();
    fs::write(
        directory.join("assets/icon.svg"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
    )
    .unwrap();
}

fn loader(root: &Path) -> PluginDefinitionLoader {
    PluginDefinitionLoader::for_test(root).unwrap()
}

#[tokio::test]
async fn rejects_sources_containing_managed_credentials_before_evaluation() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("managed/plugins/data/fake");
    write_plugin(&source, "example.user.plugin", "Private data");
    fs::write(source.join("tokens.json"), r#"{"refresh_token":"private"}"#).unwrap();
    let error = prepare(
        &root.path().join("managed/plugins/installed"),
        &loader(root.path()),
        "1.0.1",
        &source,
        Path::new("missing-deno"),
        false,
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("managed data"));
    assert!(!root.path().join("managed/plugins/installing").exists());
}

#[tokio::test]
async fn rejects_sources_equal_to_or_containing_the_managed_data_root() {
    let root = tempfile::tempdir().unwrap();
    let managed = root.path().join("managed");
    let installed = managed.join("plugins/installed");
    std::fs::create_dir_all(&managed).unwrap();
    for source in [managed.clone(), root.path().to_path_buf()] {
        let error = prepare(
            &installed,
            &loader(root.path()),
            "1.0.1",
            &source,
            Path::new("missing-deno"),
            false,
        )
        .await
        .unwrap_err();
        assert!(
            error.to_string().contains("managed data"),
            "accepted {source:?}: {error}"
        );
    }
}

#[tokio::test]
async fn rejects_a_built_in_plugin_id() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    write_plugin(&source, "dev.cursorbyok.examples.codex-auth", "Codex");
    let error = prepare(
        &root.path().join("managed/plugins/installed"),
        &loader(root.path()),
        "1.0.1",
        &source,
        Path::new("deno"),
        false,
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("built in"));
    assert!(!root.path().join("managed/plugins/installing").exists());
}

#[tokio::test]
async fn reports_an_existing_plugin_without_copying() {
    let root = tempfile::tempdir().unwrap();
    let installed = root.path().join("managed/plugins/installed");
    let destination = installed.join("example.user.plugin");
    write_plugin(&destination, "example.user.plugin", "Installed");
    fs::write(destination.join("marker.txt"), "keep").unwrap();
    let source = root.path().join("source");
    write_plugin(&source, "example.user.plugin", "Replacement");

    let outcome = prepare(
        &installed,
        &loader(root.path()),
        "1.0.1",
        &source,
        Path::new("deno"),
        false,
    )
    .await
    .unwrap();
    match outcome {
        PrepareOutcome::Exists { name, .. } => assert_eq!(name, "Installed"),
        PrepareOutcome::Pending(_) => panic!("existing plugin was staged"),
    }
    assert_eq!(
        fs::read_to_string(destination.join("marker.txt")).unwrap(),
        "keep"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn failed_evaluation_keeps_the_installed_copy() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let installed = root.path().join("managed/plugins/installed");
    let destination = installed.join("example.user.plugin");
    write_plugin(&destination, "example.user.plugin", "Installed");
    fs::write(destination.join("marker.txt"), "keep").unwrap();
    let source = root.path().join("source");
    write_plugin(&source, "example.user.plugin", "Replacement");
    let executable = root.path().join("fail.sh");
    fs::write(&executable, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();

    let error = prepare(
        &installed,
        &loader(root.path()),
        "1.0.1",
        &source,
        &executable,
        true,
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("failed"));
    assert_eq!(
        fs::read_to_string(destination.join("marker.txt")).unwrap(),
        "keep"
    );
    assert!(
        !root.path().join("managed/plugins/installing").exists()
            || fs::read_dir(root.path().join("managed/plugins/installing"))
                .unwrap()
                .next()
                .is_none()
    );
}

#[cfg(unix)]
#[test]
fn rejects_a_symlink_that_leaves_the_source_directory() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    write_plugin(&source, "example.user.plugin", "Example");
    let outside = root.path().join("outside.txt");
    fs::write(&outside, "secret").unwrap();
    std::os::unix::fs::symlink(&outside, source.join("leaked.txt")).unwrap();
    let destination = root.path().join("staged");
    let error = copy_plugin_tree(
        &source,
        &destination,
        CopyLimits {
            max_files: 20,
            max_bytes: 1024,
        },
    )
    .unwrap_err();
    assert!(error.to_string().contains("escapes"));
    assert!(!destination.exists());
}

#[cfg(unix)]
#[test]
fn copies_an_internal_symlink_as_a_regular_file() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    write_plugin(&source, "example.user.plugin", "Example");
    std::os::unix::fs::symlink(source.join("main.ts"), source.join("alias.ts")).unwrap();
    let destination = root.path().join("staged");
    copy_plugin_tree(
        &source,
        &destination,
        CopyLimits {
            max_files: 20,
            max_bytes: 1024,
        },
    )
    .unwrap();
    assert!(fs::symlink_metadata(destination.join("alias.ts"))
        .unwrap()
        .file_type()
        .is_file());
    assert_eq!(
        fs::read_to_string(destination.join("alias.ts")).unwrap(),
        fs::read_to_string(source.join("main.ts")).unwrap()
    );
}

#[test]
fn rejects_a_plugin_with_too_many_files() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    write_plugin(&source, "example.user.plugin", "Example");
    fs::write(source.join("extra.ts"), "export {}\n").unwrap();
    let destination = root.path().join("staged");
    let error = copy_plugin_tree(
        &source,
        &destination,
        CopyLimits {
            max_files: 2,
            max_bytes: 1024,
        },
    )
    .unwrap_err();
    assert!(error.to_string().contains("more than 2 files"));
    assert!(!destination.exists());
}

#[test]
fn swap_replaces_the_destination_and_removes_staging() {
    let root = tempfile::tempdir().unwrap();
    let staging = root.path().join("staging");
    let destination = root
        .path()
        .join("managed/plugins/installed")
        .join("example.user.plugin");
    fs::create_dir_all(&staging).unwrap();
    fs::write(staging.join("main.ts"), "new\n").unwrap();
    fs::create_dir_all(&destination).unwrap();
    fs::write(destination.join("main.ts"), "old\n").unwrap();
    swap_directory(&staging, &destination).unwrap();
    assert_eq!(
        fs::read_to_string(destination.join("main.ts")).unwrap(),
        "new\n"
    );
    assert!(!staging.exists());
    assert!(!root
        .path()
        .join("managed/plugins/installed")
        .join(".example.user.plugin-replacing")
        .exists());
}
