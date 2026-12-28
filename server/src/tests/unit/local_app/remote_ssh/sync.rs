use super::*;

fn write_file(path: &std::path::Path, contents: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

#[cfg(unix)]
fn unavailable_python_path(directory: &std::path::Path) -> std::ffi::OsString {
    let bin = directory.join("unavailable-python");
    fs::create_dir_all(&bin).unwrap();
    let python = bin.join("python3");
    fs::write(&python, "#!/bin/sh\nexit 1\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&python, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut paths = vec![bin];
    paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    std::env::join_paths(paths).unwrap()
}

#[cfg(unix)]
fn remote_settings_path(home: &std::path::Path) -> PathBuf {
    home.join(REMOTE_SETTINGS_DIR).join("settings.json")
}

#[cfg(unix)]
fn assert_remote_settings(path: &std::path::Path) {
    let values = crate::local_app::settings::read_at(path).unwrap();
    assert_eq!(values["http.useLocalProxyConfiguration"], false);
    assert_eq!(values["cursorAgentHost.remoteInferenceRoute"], "always");
}

#[cfg(unix)]
fn run_unix(home: &std::path::Path) {
    run_unix_script(home, render_unix(&[]));
}

#[cfg(unix)]
fn run_unix_script(home: &std::path::Path, script: String) {
    let output = std::process::Command::new("bash")
        .env("HOME", home)
        .arg("-c")
        .arg(script)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn user_skill_discovery_preserves_cursor_priority_and_file_contents() {
    let directory = tempfile::tempdir().unwrap();
    let cursor = directory.path().join(".cursor/skills");
    let agents = directory.path().join(".agents/skills");
    write_file(&cursor.join("category/shared/SKILL.md"), "cursor");
    write_file(
        &cursor.join("category/shared/scripts/run.sh"),
        b"echo test\n",
    );
    write_file(&cursor.join("not_a_skill/SKILL.md"), "ignored");
    write_file(&agents.join("shared/SKILL.md"), "agents");

    let skills = load_user_skills(&[cursor, agents]).unwrap();

    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0].name, "shared");
    assert_eq!(skills[0].files.len(), 2);
    assert!(
        skills[0]
            .files
            .iter()
            .any(|file| file.relative_path == "category/shared/SKILL.md"
                && file.contents == b"cursor")
    );
    assert!(skills[0].files.iter().any(|file| file.relative_path
        == "category/shared/scripts/run.sh"
        && file.contents == b"echo test\n"));
}

#[test]
fn endpoint_generates_platform_sync_scripts() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("skills");
    write_file(&source.join("my-skill/SKILL.md"), "instructions");
    let server = RemoteSyncServer::at(source, "secret");

    for platform in ["unix", "windows"] {
        let script = server
            .script_for_path(&format!("/.cursor-byok/remote-ssh/sync/secret/{platform}"))
            .unwrap();
        assert!(script.contains(&STANDARD.encode("instructions")));
        assert!(script.contains("\"http.useLocalProxyConfiguration\": false"));
        assert!(script.contains("\"cursorAgentHost.remoteInferenceRoute\": \"always\""));
    }
}

#[cfg(unix)]
#[test]
fn unix_sync_writes_managed_skills_and_preserves_remote_collisions() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("local");
    let home = directory.path().join("remote-home");
    write_file(&source.join("keep-remote/SKILL.md"), "local");
    write_file(&source.join("synced/SKILL.md"), "synced");
    let remote_skill = home.join(".cursor/skills/keep-remote/SKILL.md");
    write_file(&remote_skill, "remote");

    run_unix_script(&home, render_unix(&load_skills(&source).unwrap()));

    assert_eq!(fs::read_to_string(remote_skill).unwrap(), "remote");
    assert_eq!(
        fs::read_to_string(home.join(".cursor/skills/cursor-byok-synced/synced/SKILL.md")).unwrap(),
        "synced"
    );
}

#[cfg(unix)]
#[test]
fn unix_sync_creates_and_updates_remote_settings() {
    let directory = tempfile::tempdir().unwrap();
    let home = directory.path().join("remote-home");
    let output = std::process::Command::new("bash")
        .env("HOME", &home)
        .env("PATH", unavailable_python_path(directory.path()))
        .arg("-c")
        .arg(render_unix(&[]))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let settings = remote_settings_path(&home);
    assert_remote_settings(&settings);
    write_file(
        &settings,
        r#"{
  // keep comment
  "editor.fontSize": 14,
  "http.useLocalProxyConfiguration": true,
  "cursorAgentHost.remoteInferenceRoute": "never",
  "custom": { "http.useLocalProxyConfiguration": true },
}
"#,
    );

    run_unix(&home);

    assert_eq!(
        fs::read_to_string(&settings).unwrap(),
        r#"{
  // keep comment
  "editor.fontSize": 14,
  "http.useLocalProxyConfiguration": false,
  "cursorAgentHost.remoteInferenceRoute": "always",
  "custom": { "http.useLocalProxyConfiguration": true },
}
"#
    );
}

#[cfg(unix)]
#[test]
fn settings_only_unix_sync_preserves_managed_skills() {
    let directory = tempfile::tempdir().unwrap();
    let home = directory.path().join("remote-home");
    let managed_skill = home.join(".cursor/skills/cursor-byok-synced/keep/SKILL.md");
    write_file(&managed_skill, "keep");

    run_unix_script(&home, render_unix_settings());

    assert_eq!(fs::read_to_string(managed_skill).unwrap(), "keep");
    assert_remote_settings(&remote_settings_path(&home));
}
