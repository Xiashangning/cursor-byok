use super::*;

fn skill_sync() -> SkillSyncServer {
    SkillSyncServer::at(PathBuf::from("/missing"), "test-token")
}

fn managed_dir() -> PathBuf {
    PathBuf::from("/fixture/remote-ssh")
}

#[test]
fn generated_config_pushes_skills_without_remote_forwarding() {
    let rendered = render_config(
        std::path::Path::new("/Users/test/My Config/ssh"),
        &managed_dir(),
        &[],
    );

    assert!(!rendered.contains("RemoteForward"));
    assert!(!rendered.contains("RemoteCommand"));
    assert!(!rendered.contains("ExitOnForwardFailure"));
    assert!(rendered.contains("PermitLocalCommand yes"));
    if cfg!(unix) {
        assert!(rendered.contains("ControlMaster auto"));
        assert!(rendered.contains("ControlPath \"/fixture/remote-ssh/cm-%C\""));
        assert!(rendered.contains("ControlPersist 60"));
    }
    assert!(rendered.contains(&local_command(&managed_dir(), "unix")));
    assert!(rendered.contains("Include \"/Users/test/My Config/ssh\""));
}

#[cfg(unix)]
#[test]
fn generated_config_is_accepted_by_openssh() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source config");
    let generated = directory.path().join("generated config");
    fs::write(&source, "Host example\n    HostName example.com\n").unwrap();
    fs::write(&generated, render_config(&source, &managed_dir(), &[])).unwrap();

    let output = match std::process::Command::new("ssh")
        .args(["-G", "-F"])
        .arg(&generated)
        .arg("example")
        .output()
    {
        Ok(output) => output,
        // A missing client must not turn this configuration contract into a
        // silently skipped green test.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            panic!("this configuration test requires an OpenSSH client: {error}")
        }
        Err(error) => panic!("run ssh -G: {error}"),
    };

    assert!(
        output.status.success(),
        "ssh rejected generated config: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let resolved = String::from_utf8_lossy(&output.stdout);
    assert!(resolved.contains("hostname example.com"));
    assert!(
        resolved.contains("permitlocalcommand yes"),
        "resolved config must run the local skill helper: {resolved}"
    );
    assert!(
        resolved.contains("push-skills.sh"),
        "resolved config omitted the local skill helper: {resolved}"
    );
    assert!(
        resolved.contains("controlmaster auto") && resolved.contains("cm-"),
        "resolved config omitted the control socket: {resolved}"
    );
    assert!(
        !resolved.contains("remoteforward"),
        "resolved config must not forward a remote port: {resolved}"
    );
}

#[test]
fn unowned_managed_settings_require_manual_repair_not_guessed_originals() {
    let directory = tempfile::tempdir().unwrap();
    let settings_path = directory.path().join("settings.json");
    let managed_dir = directory.path().join("data").join(DIRECTORY_NAME);
    fs::create_dir_all(&managed_dir).unwrap();
    settings::update_at(&settings_path, |values| {
        values.insert(
            CONFIG_KEY.into(),
            path_value(&managed_dir.join(CONFIG_FILE_NAME)),
        );
        values.insert("remote.SSH.enableRemoteCommand".into(), Value::Bool(true));
    })
    .unwrap();
    let before = fs::read_to_string(&settings_path).unwrap();
    let error = enable(
        &settings_path,
        &managed_dir,
        "http://127.0.0.1:31245",
        31245,
        &skill_sync(),
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("manually repair"), "{error}");
    assert_eq!(fs::read_to_string(&settings_path).unwrap(), before);
}

#[test]
fn windows_hosts_get_their_platform_helper_before_the_unix_default() {
    let rendered = render_config(
        std::path::Path::new("/home/test/.ssh/config"),
        &managed_dir(),
        &["windows-box".into()],
    );
    let windows = rendered.find("Host windows-box").unwrap();
    let windows_command = rendered
        .find(&local_command(&managed_dir(), "windows"))
        .unwrap();
    let fallback = rendered.find("Host *").unwrap();
    let unix_command = rendered
        .find(&local_command(&managed_dir(), "unix"))
        .unwrap();

    assert!(windows < windows_command && windows_command < fallback);
    assert!(fallback < unix_command);
}

#[test]
fn unix_helper_fetches_skills_locally_and_pushes_over_a_separate_connection() {
    let directory = tempfile::tempdir().unwrap();
    let windows_command = windows_remote_command();
    let config = directory.path().join(CONFIG_FILE_NAME);
    let helper = unix_skill_helper(
        directory.path(),
        &config,
        std::path::Path::new("/Users/test/My Config/ssh"),
        "http://127.0.0.1:31245/.cursor-byok/remote-ssh/skills/token/unix",
        "http://127.0.0.1:31245/.cursor-byok/remote-ssh/skills/token/windows",
        &windows_command,
        &directory.path().join(SKILL_LOG),
    );

    assert!(helper.contains("curl -fsS --max-time 15 --noproxy '*'"));
    assert!(
        helper.contains("url='http://127.0.0.1:31245/.cursor-byok/remote-ssh/skills/token/unix'")
    );
    assert!(helper
        .contains("url='http://127.0.0.1:31245/.cursor-byok/remote-ssh/skills/token/windows'"));
    assert!(helper.contains("-F '/Users/test/My Config/ssh'"));
    assert!(helper.contains("-o BatchMode=yes"));
    assert!(helper.contains("-o ControlMaster=no"));
    assert!(helper.contains("remote_command='bash -s'"));
    assert!(helper.contains("remote_command='powershell -NoProfile -EncodedCommand "));
    assert!(helper.contains(&windows_command));
    assert!(helper.contains("--worker"));
    assert!(helper.contains("nohup sh \"$0\" --worker"));
    assert!(helper.contains("-O check"));
    assert!(helper.contains(&format!("config='{}'", config.display())));
    assert!(!helper.contains("NODE_EXTRA_CA_CERTS"));
    assert!(!helper.contains("HTTP_PROXY"));
}

#[cfg(unix)]
#[test]
fn unix_helper_is_valid_posix_shell() {
    let directory = tempfile::tempdir().unwrap();
    let windows_command = windows_remote_command();
    let path = directory.path().join(SKILL_HELPER_UNIX);
    fs::write(
        &path,
        unix_skill_helper(
            directory.path(),
            &directory.path().join(CONFIG_FILE_NAME),
            std::path::Path::new("/Users/test/My Config/ssh"),
            "http://127.0.0.1:31245/.cursor-byok/remote-ssh/skills/token/unix",
            "http://127.0.0.1:31245/.cursor-byok/remote-ssh/skills/token/windows",
            &windows_command,
            &directory.path().join(SKILL_LOG),
        ),
    )
    .unwrap();

    let output = std::process::Command::new("sh")
        .arg("-n")
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "generated helper has invalid shell syntax: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
