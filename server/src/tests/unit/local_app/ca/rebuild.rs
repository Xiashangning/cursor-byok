use super::*;

#[test]
fn missing_ca_stays_missing_until_initialized_and_cannot_be_rebuilt() {
    let root = tempfile::tempdir().unwrap();
    let manager = CaManager::at(root.path().join("ca"));
    assert!(matches!(manager.state().unwrap(), CaState::Missing));
    assert!(manager
        .rebuild(true)
        .unwrap_err()
        .to_string()
        .contains("initialize"));
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn unreadable_paths_are_errors_and_confirmed_rebuild_preserves_them() {
    for name in ["ca.crt", "ca.key"] {
        let root = tempfile::tempdir().unwrap();
        let manager = CaManager::at(root.path().join("ca"));
        fs::create_dir_all(manager.dir.join(name)).unwrap();
        fs::write(manager.dir.join(name).join("keep"), b"unchanged").unwrap();
        for error in [
            manager.state().err().unwrap(),
            manager.rebuild(true).unwrap_err(),
        ] {
            assert!(error
                .to_string()
                .contains(&manager.dir.join(name).display().to_string()));
            assert!(error.to_string().contains("read CA file"));
        }
        assert!(manager.initialize_local().is_err());
        assert_eq!(
            fs::read(manager.dir.join(name).join("keep")).unwrap(),
            b"unchanged"
        );
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }
}

#[test]
fn ca_directory_io_error_never_authorizes_rebuilding() {
    let root = tempfile::tempdir().unwrap();
    let manager = CaManager::at(root.path().join("ca"));
    fs::write(&manager.dir, b"not a directory").unwrap();
    assert!(manager.state().is_err());
    assert!(manager.rebuild(true).is_err());
    assert_eq!(fs::read(&manager.dir).unwrap(), b"not a directory");
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
}

#[cfg(unix)]
#[test]
fn permission_failure_is_visible_and_cannot_replace_a_valid_ca() {
    let root = tempfile::tempdir().unwrap();
    let manager = CaManager::at(root.path().join("ca"));
    manager.generate().unwrap();
    let cert = fs::read(manager.cert_path()).unwrap();
    let key = fs::read(manager.key_path()).unwrap();
    let original_permissions = fs::metadata(manager.key_path()).unwrap().permissions();
    fs::set_permissions(manager.key_path(), fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(manager.key_path()).is_ok() {
        fs::set_permissions(manager.key_path(), original_permissions).unwrap();
        // A root container or a filesystem that ignores modes can read the
        // fixture, and the permission-denied path would silently go untested.
        panic!(
            "mode-000 fixture is readable, so the permission-failure path cannot be tested; \
             run this test as a non-root user"
        );
    }
    let state = manager.state();
    let initialized = manager.initialize_local();
    let rebuilt = manager.rebuild(true);
    fs::set_permissions(manager.key_path(), original_permissions).unwrap();
    assert!(state.unwrap_err().to_string().contains("ca.key"));
    assert!(initialized.is_err());
    assert!(rebuilt.unwrap_err().to_string().contains("ca.key"));
    assert_eq!(fs::read(manager.cert_path()).unwrap(), cert);
    assert_eq!(fs::read(manager.key_path()).unwrap(), key);
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    manager.load().unwrap();
}

#[test]
fn readable_non_utf8_is_invalid_content_not_an_io_failure() {
    let root = tempfile::tempdir().unwrap();
    let manager = CaManager::at(root.path().join("ca"));
    fs::create_dir(&manager.dir).unwrap();
    fs::write(manager.cert_path(), [0xff, 0xfe]).unwrap();
    fs::write(manager.key_path(), b"invalid key").unwrap();
    assert!(matches!(manager.state().unwrap(), CaState::Invalid));
    assert!(manager.initialize_local().is_err());
    assert_eq!(fs::read(manager.cert_path()).unwrap(), [0xff, 0xfe]);
}

#[test]
fn valid_pair_cannot_be_rebuilt_even_when_confirmation_is_present() {
    let root = tempfile::tempdir().unwrap();
    let manager = CaManager::at(root.path().join("ca"));
    manager.generate().unwrap();
    let cert = fs::read(manager.cert_path()).unwrap();
    let key = fs::read(manager.key_path()).unwrap();
    assert!(manager
        .rebuild(true)
        .unwrap_err()
        .to_string()
        .contains("CA files are valid"));
    assert_eq!(fs::read(manager.cert_path()).unwrap(), cert);
    assert_eq!(fs::read(manager.key_path()).unwrap(), key);
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
}

#[test]
fn interrupted_rebuild_requires_confirmation_and_retains_the_previous_directory() {
    let root = tempfile::tempdir().unwrap();
    let manager = CaManager::at(root.path().join("ca"));
    let previous = root.path().join("ca.previous-interrupted");
    fs::create_dir(&previous).unwrap();
    fs::write(previous.join("ca.key"), b"previous key").unwrap();
    assert!(matches!(manager.state().unwrap(), CaState::Invalid));
    assert!(manager.initialize_local().is_err());
    assert!(!manager.dir.exists());
    assert!(manager.rebuild(false).is_err());
    manager.rebuild(true).unwrap();
    manager.load().unwrap();
    assert_eq!(fs::read(previous.join("ca.key")).unwrap(), b"previous key");
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 2);
}

#[test]
fn generated_ca_is_published_as_a_loadable_pair_without_shared_temporary_files() {
    let directory = tempfile::tempdir().unwrap();
    let manager = CaManager::at(directory.path().join("ca"));
    manager.initialize_local().unwrap();
    manager.load().unwrap();
    assert!(manager.cert_path().is_file());
    assert!(manager.key_path().is_file());
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    #[cfg(unix)]
    assert_eq!(
        fs::metadata(manager.key_path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[test]
fn failed_ca_publication_keeps_existing_directory_and_publishes_neither_file() {
    let directory = tempfile::tempdir().unwrap();
    let manager = CaManager::at(directory.path().join("ca"));
    fs::create_dir(&manager.dir).unwrap();
    fs::write(manager.dir.join("user-file"), b"keep").unwrap();
    assert!(manager.generate().is_err());
    assert_eq!(fs::read(manager.dir.join("user-file")).unwrap(), b"keep");
    assert!(!manager.cert_path().exists());
    assert!(!manager.key_path().exists());
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
}

#[test]
fn archived_ca_is_restored_when_real_generation_publication_fails() {
    let root = tempfile::tempdir().unwrap();
    let manager = CaManager::at(root.path().join("ca"));
    fs::create_dir(&manager.dir).unwrap();
    fs::write(manager.key_path(), b"previous damaged key").unwrap();
    fs::write(manager.dir.join("keep"), b"previous extra file").unwrap();
    let mut generation_error = String::new();
    let error = manager
        .rebuild_with_generation(true, |manager| {
            assert!(!manager.dir.exists(), "archive must precede generation");
            // Block the real generate() publication, then remove only our blocker
            // to leave the original directory recoverable by production rollback.
            fs::write(&manager.dir, b"publication blocker")?;
            let error = manager.generate().unwrap_err();
            generation_error = error.to_string();
            fs::remove_file(&manager.dir)?;
            Err(error)
        })
        .unwrap_err();
    assert_eq!(error.to_string(), generation_error);
    assert_eq!(
        fs::read(manager.key_path()).unwrap(),
        b"previous damaged key"
    );
    assert_eq!(
        fs::read(manager.dir.join("keep")).unwrap(),
        b"previous extra file"
    );
    assert!(!manager.cert_path().exists());
    assert!(matches!(manager.local_files().unwrap(), LocalCa::Invalid));
    // The archive has been restored; failed staging directories are removed.
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
}

#[test]
fn generation_and_rollback_failures_preserve_both_causes_and_the_archive() {
    let root = tempfile::tempdir().unwrap();
    let manager = CaManager::at(root.path().join("ca"));
    fs::create_dir(&manager.dir).unwrap();
    fs::write(manager.key_path(), b"previous damaged key").unwrap();
    let mut generation_error = String::new();
    let error = manager
        .rebuild_with_generation(true, |manager| {
            assert!(!manager.dir.exists());
            // Keep the file in place: generation cannot publish a directory and
            // rollback cannot replace a file with the archived directory either.
            fs::write(&manager.dir, b"publication and rollback blocker")?;
            let error = manager.generate().unwrap_err();
            generation_error = error.to_string();
            Err(error)
        })
        .unwrap_err()
        .to_string();
    let archived = fs::read_dir(root.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("ca.previous-")
        })
        .unwrap();
    let rollback_error = fs::rename(&archived, &manager.dir).unwrap_err().to_string();
    assert!(
        error.contains(&format!("CA rebuild failed: {generation_error}")),
        "{error}"
    );
    assert!(
        error.contains(&format!("failed: {rollback_error}")),
        "{error}"
    );
    assert!(
        error.contains(&format!("previous CA retained at {}", archived.display())),
        "{error}"
    );
    assert_eq!(
        fs::read(archived.join("ca.key")).unwrap(),
        b"previous damaged key"
    );
    assert_eq!(
        fs::read(&manager.dir).unwrap(),
        b"publication and rollback blocker"
    );
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 2);
    // Once the external obstruction is removed, the interrupted archive still
    // demands explicit recovery rather than automatic initialization.
    fs::remove_file(&manager.dir).unwrap();
    assert!(matches!(manager.local_files().unwrap(), LocalCa::Invalid));
    assert!(manager.initialize_local().is_err());
    assert!(manager.rebuild(false).is_err());
}

#[test]
fn ca_residue_and_invalid_pairs_require_confirmed_rebuild_and_are_retained() {
    for (name, contents) in [("ca.tmp", "unfinished"), ("ca.key", "damaged key")] {
        let root = tempfile::tempdir().unwrap();
        let manager = CaManager::at(root.path().join("ca"));
        fs::create_dir(&manager.dir).unwrap();
        fs::write(manager.dir.join(name), contents).unwrap();
        assert!(matches!(manager.state().unwrap(), CaState::Invalid));
        assert!(manager.initialize_local().is_err());
        assert!(manager.rebuild(false).is_err());
        assert_eq!(
            fs::read_to_string(manager.dir.join(name)).unwrap(),
            contents
        );
        manager.rebuild(true).unwrap();
        manager.load().unwrap();
        let archived = fs::read_dir(root.path())
            .unwrap()
            .filter_map(|entry| {
                let entry = entry.unwrap();
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("ca.previous-")
                    .then_some(entry.path())
            })
            .collect::<Vec<_>>();
        assert_eq!(archived.len(), 1);
        assert_eq!(
            fs::read_to_string(archived[0].join(name)).unwrap(),
            contents
        );
    }
}
