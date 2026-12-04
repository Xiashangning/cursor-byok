use super::*;

#[test]
fn discovers_only_valid_skills_and_preserves_file_contents() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("skills");
    fs::create_dir_all(root.join("category/my-skill/scripts")).unwrap();
    fs::write(root.join("category/my-skill/SKILL.md"), "instructions").unwrap();
    fs::write(
        root.join("category/my-skill/scripts/run.sh"),
        b"echo test\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("not_a_skill")).unwrap();
    fs::write(root.join("not_a_skill/SKILL.md"), "ignored").unwrap();

    let skills = load_skills(&root).unwrap();

    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0].name, "my-skill");
    assert_eq!(skills[0].files.len(), 2);
    assert!(skills[0].files.iter().any(|file| file.relative_path
        == "category/my-skill/scripts/run.sh"
        && file.contents == b"echo test\n"));
}

#[test]
fn cursor_user_skills_take_priority_over_open_standard_user_skills() {
    let directory = tempfile::tempdir().unwrap();
    let cursor = directory.path().join(".cursor/skills");
    let agents = directory.path().join(".agents/skills");
    fs::create_dir_all(cursor.join("shared")).unwrap();
    fs::create_dir_all(agents.join("shared")).unwrap();
    fs::write(cursor.join("shared/SKILL.md"), "cursor").unwrap();
    fs::write(agents.join("shared/SKILL.md"), "agents").unwrap();

    let skills = load_user_skills(&[cursor, agents]).unwrap();

    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0].files[0].contents, b"cursor");
}

#[test]
fn endpoint_requires_its_random_token() {
    let server = SkillSyncServer::at(PathBuf::from("/missing"), "secret");

    assert!(server
        .script_for_path("/.cursor-byok/remote-ssh/skills/secret/unix")
        .is_some());
    assert!(server
        .script_for_path("/.cursor-byok/remote-ssh/skills/wrong/unix")
        .is_none());
}

#[cfg(unix)]
#[test]
fn unix_sync_keeps_remote_collisions_and_prunes_deleted_local_skills() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("local");
    let home = directory.path().join("remote-home");
    fs::create_dir_all(source.join("keep-remote")).unwrap();
    fs::create_dir_all(source.join("synced/scripts")).unwrap();
    fs::write(source.join("keep-remote/SKILL.md"), "local").unwrap();
    fs::write(source.join("synced/SKILL.md"), "first").unwrap();
    fs::write(source.join("synced/scripts/run.sh"), "#!/bin/sh\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            source.join("synced/scripts/run.sh"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    fs::create_dir_all(home.join(".cursor/skills/keep-remote")).unwrap();
    fs::write(home.join(".cursor/skills/keep-remote/SKILL.md"), "remote").unwrap();

    let first = render_unix(&load_skills(&source).unwrap());
    let output = std::process::Command::new("bash")
        .env("HOME", &home)
        .arg("-c")
        .arg(first)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        fs::read_to_string(home.join(".cursor/skills/keep-remote/SKILL.md")).unwrap(),
        "remote"
    );
    assert!(!home
        .join(".cursor/skills/cursor-byok-synced/keep-remote/SKILL.md")
        .exists());
    assert_eq!(
        fs::read_to_string(home.join(".cursor/skills/cursor-byok-synced/synced/SKILL.md")).unwrap(),
        "first"
    );
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(home.join(".cursor/skills/cursor-byok-synced/synced/SKILL.md"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(home.join(".cursor/skills/cursor-byok-synced/synced/scripts/run.sh"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }

    fs::remove_dir_all(source.join("synced")).unwrap();
    let second = render_unix(&load_skills(&source).unwrap());
    let output = std::process::Command::new("bash")
        .env("HOME", &home)
        .arg("-c")
        .arg(second)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(!home
        .join(".cursor/skills/cursor-byok-synced/synced/SKILL.md")
        .exists());
}

#[cfg(unix)]
#[test]
fn unix_sync_refuses_an_unowned_managed_directory_without_blocking_ssh() {
    let directory = tempfile::tempdir().unwrap();
    let home = directory.path().join("remote-home");
    let managed = home.join(".cursor/skills/cursor-byok-synced");
    fs::create_dir_all(&managed).unwrap();
    fs::write(managed.join("user-file"), "keep").unwrap();

    let output = std::process::Command::new("bash")
        .env("HOME", &home)
        .arg("-c")
        .arg(render_unix(&[]))
        .output()
        .unwrap();

    assert!(output.status.success());
    assert_eq!(
        fs::read_to_string(managed.join("user-file")).unwrap(),
        "keep"
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("continuing"));
}

#[test]
fn powershell_sync_uses_a_separate_owned_directory() {
    let skills = vec![Skill {
        name: "my-skill".into(),
        files: vec![SkillFile {
            relative_path: "my-skill/SKILL.md".into(),
            contents: b"instructions".to_vec(),
            executable: false,
        }],
    }];

    let script = render_windows(&skills);

    assert!(script.contains("cursor-byok-synced"));
    assert!(script.contains("skills-stage-$PID"));
    assert!(script.contains(".cursor-byok-managed"));
    assert!(script.contains("$existing.Contains('my-skill')"));
    assert!(script.contains(&STANDARD.encode("instructions")));
}
