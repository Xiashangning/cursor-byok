use super::*;
use std::str::FromStr;

#[test]
fn provider_timeout_defaults_match_runtime_boundaries() {
    assert_eq!(
        DEFAULT_PROVIDER_STREAM_IDLE_TIMEOUT,
        Duration::from_secs(30 * 60)
    );
    assert_eq!(
        DEFAULT_PROVIDER_REQUEST_TIMEOUT,
        Duration::from_secs(60 * 60)
    );
}

#[test]
fn managed_data_dir_defaults_to_the_production_home_directory() {
    let home = std::env::temp_dir().join("cursor-byok-config-home");

    let data_dir = resolve_managed_data_dir(None, Some(&home)).unwrap();

    assert_eq!(data_dir, home.join(".cursor-byok"));
}

#[test]
fn managed_data_dir_accepts_only_absolute_overrides() {
    let configured = std::env::temp_dir().join("cursor-byok-config-override");
    let resolved = resolve_managed_data_dir(Some(configured.as_os_str()), None).unwrap();
    assert_eq!(resolved, configured);

    let error = resolve_managed_data_dir(Some(OsStr::new("relative/data")), None).unwrap_err();
    assert!(error
        .to_string()
        .contains("CURSOR_BYOK_DATA_DIR must be an absolute path"));
}

#[test]
fn database_must_be_a_direct_child_of_the_instance_root() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    std::fs::create_dir_all(data.join("sub")).unwrap();
    let url = |path: &Path| format!("sqlite://{}", path.display());

    assert!(validate_database_in_root(&url(&data.join("cursor-byok.db")), &data).is_ok());
    assert!(validate_database_in_root(&url(&data.join("custom.db")), &data).is_ok());
    for outside in [
        data.join("sub/cursor-byok.db"),
        directory.path().join("outside.db"),
    ] {
        let error = validate_database_in_root(&url(&outside), &data)
            .unwrap_err()
            .to_string();
        assert!(error.contains("direct child"), "{error}");
    }
}

#[test]
fn database_validation_uses_lease_path_resolution() {
    let current = std::env::current_dir().unwrap();
    assert!(validate_database_in_root("sqlite://cursor-byok.db", &current).is_ok());
    let other = tempfile::tempdir().unwrap();
    let error = validate_database_in_root("sqlite://cursor-byok.db", other.path())
        .unwrap_err()
        .to_string();
    assert!(error.contains("direct child"), "{error}");

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("real.db"), b"").unwrap();
        symlink(root.path().join("real.db"), root.path().join("link.db")).unwrap();
        assert!(validate_database_in_root(
            &format!("sqlite://{}", root.path().join("link.db").display()),
            root.path()
        )
        .is_ok());

        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("real.db"), b"").unwrap();
        symlink(
            outside.path().join("real.db"),
            root.path().join("escape.db"),
        )
        .unwrap();
        let error = validate_database_in_root(
            &format!("sqlite://{}", root.path().join("escape.db").display()),
            root.path(),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("direct child"), "{error}");
    }
}

#[test]
fn memory_database_urls_have_no_instance_root() {
    let root = tempfile::tempdir().unwrap();
    for url in [
        "sqlite::memory:",
        "sqlite://:memory:",
        "sqlite://memory.db?mode=memory",
        "sqlite://file::memory:?cache=shared",
    ] {
        let error = validate_database_in_root(url, root.path())
            .unwrap_err()
            .to_string();
        assert!(error.contains("instance root"), "{url}: {error}");
    }
}

#[test]
fn path_database_resolution_rejects_query_percent_fragment_and_uri_forms() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let database = data.join("cursor-byok.db");
    std::fs::write(&database, b"").unwrap();

    for (raw, expected) in [
        (
            format!("{}?cache=shared", database.display()),
            "contains SQLite URL syntax",
        ),
        (
            format!("{}%3Fcache=shared", database.display()),
            "contains SQLite URL syntax",
        ),
        (
            format!("{}#fragment", database.display()),
            "contains SQLite URL syntax",
        ),
        (
            format!("file:{}", database.display()),
            "is a SQLite URL or in-memory name",
        ),
        (
            format!("sqlite:{}", database.display()),
            "is a SQLite URL or in-memory name",
        ),
        (":memory:".to_string(), "is a SQLite URL or in-memory name"),
    ] {
        let error = resolve_path_database_in_root(Path::new(&raw), &data)
            .unwrap_err()
            .to_string();
        assert!(error.contains(expected), "{raw}: {error}");
    }
}

#[test]
fn path_database_resolution_returns_one_canonical_identity() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let database = data.join("cursor-byok.db");
    std::fs::write(&database, b"").unwrap();

    let resolved = resolve_path_database_in_root(&database, &data).unwrap();
    assert_eq!(resolved.path, std::fs::canonicalize(&database).unwrap());
    assert_eq!(
        resolved.instance_root,
        std::fs::canonicalize(&data).unwrap()
    );
    let options = sqlx::sqlite::SqliteConnectOptions::from_str(&resolved.url).unwrap();
    assert_eq!(
        options.get_filename(),
        resolved.path,
        "the URL used by Store::connect and the lease path must be one identity"
    );
}

#[test]
fn path_database_resolution_preserves_a_space_bearing_path() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data dir");
    std::fs::create_dir_all(&data).unwrap();
    let database = data.join("cursor byok.db");
    std::fs::write(&database, b"").unwrap();

    let resolved = resolve_path_database_in_root(&database, &data).unwrap();
    assert_eq!(resolved.path, std::fs::canonicalize(&database).unwrap());
    let options = sqlx::sqlite::SqliteConnectOptions::from_str(&resolved.url).unwrap();
    assert_eq!(
        options.get_filename(),
        resolved.path,
        "a space in the path must not change the database identity"
    );
}

#[test]
fn missing_instance_root_is_reported_with_its_path_and_stays_missing() {
    let root = tempfile::tempdir().unwrap();
    let arbitrary = root.path().join("arbitrary");
    std::fs::create_dir_all(&arbitrary).unwrap();
    let database = arbitrary.join("cursor-byok.db");
    std::fs::write(&database, b"").unwrap();
    let missing = root.path().join("missing-instance");

    let error = resolve_path_database_in_root(&database, &missing)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("cannot resolve the Cursor BYOK data directory"),
        "{error}"
    );
    assert!(error.contains(&missing.display().to_string()), "{error}");
    assert!(!missing.exists(), "validation must not create the root");
}

#[cfg(unix)]
#[test]
fn path_database_resolution_rejects_symlink_escape_and_url_syntax_targets() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let outside = root.path().join("outside");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let outside_database = outside.join("cursor-byok.db");
    std::fs::write(&outside_database, b"").unwrap();
    let escape = data.join("escape.db");
    symlink(&outside_database, &escape).unwrap();
    let error = resolve_path_database_in_root(&escape, &data)
        .unwrap_err()
        .to_string();
    assert!(error.contains("direct child"), "{error}");

    let odd_target = data.join("odd?name.db");
    std::fs::write(&odd_target, b"").unwrap();
    let odd_link = data.join("odd-link.db");
    symlink(&odd_target, &odd_link).unwrap();
    let error = resolve_path_database_in_root(&odd_link, &data)
        .unwrap_err()
        .to_string();
    assert!(error.contains("URL syntax"), "{error}");
}
