//! Cross-process tests for the database lease. A child process either holds
//! the lease, probes it, or starts a real App; the parent observes denial and
//! release from outside that process.
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

#[cfg(unix)]
use std::os::unix::fs::symlink;

use crate::{lease::DatabaseLease, store::Store, App, Config, Error};

const CHILD_DATABASE: &str = "BYOK_LEASE_DATABASE";
const CHILD_MARKER: &str = "BYOK_LEASE_MARKER";
const HOLDER: &str = "lease::tests::child_holds_lease";
const PROBE: &str = "lease::tests::child_probes_lease";
const APP: &str = "lease::tests::child_app_holds_lease";

/// A lock holder killed by its owner must release ownership through the OS,
/// not through any recorded owner metadata.
#[test]
fn killed_holder_releases_the_lease_to_the_next_process() {
    let fixture = Fixture::new();
    let mut holder = fixture.spawn(HOLDER, "holder");
    holder.wait_for_marker(Duration::from_secs(30));

    let error = DatabaseLease::acquire_path(&fixture.database)
        .expect_err("a second process must not acquire a held lease");
    assert!(
        matches!(error, Error::Config(ref message) if message.contains("in use")),
        "unexpected second-owner error: {error}"
    );

    holder.kill();
    let lease = DatabaseLease::acquire_path(&fixture.database)
        .expect("the kernel must release a killed holder's lease");
    assert!(lease.lock_path().ends_with("cursor-byok.db.lock"));
}

/// The owner rejects a child process; dropping the owner admits it.
#[test]
fn owner_rejects_a_child_process_and_releases_on_drop() {
    let fixture = Fixture::new();
    let lease = DatabaseLease::acquire_path(&fixture.database).unwrap();

    fixture
        .spawn(PROBE, "denied")
        .expect_marker("denied", Duration::from_secs(30));

    drop(lease);
    fixture
        .spawn(PROBE, "released")
        .expect_marker("acquired", Duration::from_secs(30));
}

/// The real server App owns the lease from construction until it is dropped,
/// including the first run that creates the database.
#[test]
fn app_startup_holds_the_lease_until_drop() {
    let fixture = Fixture::new_missing();
    fixture
        .spawn(APP, "app")
        .expect_marker("held", Duration::from_secs(60));
}

/// The URL form used by the server and the path form used by the CLI must
/// resolve to the same lock.
#[test]
fn url_and_path_forms_derive_the_same_lock() {
    let fixture = Fixture::new();
    let url = format!("sqlite://{}", fixture.database.display());
    let lease = DatabaseLease::acquire(&url).unwrap();
    assert!(lease.lock_path().ends_with("cursor-byok.db.lock"));
    let error = DatabaseLease::acquire_path(&fixture.database)
        .expect_err("URL and path forms must contend on one lock");
    assert!(matches!(error, Error::Config(_)));
}

/// A symlink and its real target are one database and must contend in both
/// directions.
#[cfg(unix)]
#[test]
fn symlinked_database_and_real_path_share_one_lease() {
    let fixture = Fixture::new();
    let link = fixture.root.path().join("link.db");
    symlink(&fixture.database, &link).unwrap();

    let lease = DatabaseLease::acquire_path(&link).unwrap();
    let real_lock = fs::canonicalize(fixture.root.path())
        .unwrap()
        .join("cursor-byok.db.lock");
    assert_eq!(lease.lock_path(), real_lock);
    assert_eq!(
        lease.database_path(),
        fs::canonicalize(&fixture.database).unwrap(),
        "the lease must expose the canonical database it protects"
    );
    let error = DatabaseLease::acquire_path(&fixture.database)
        .expect_err("the real path must contend with the symlink lease");
    assert!(matches!(error, Error::Config(_)));

    drop(lease);
    let lease = DatabaseLease::acquire_path(&fixture.database).unwrap();
    let error = DatabaseLease::acquire_path(&link)
        .expect_err("the symlink must contend with the real-path lease");
    assert!(matches!(error, Error::Config(_)));
    drop(lease);
}

/// A second name for the same inode is a bypass that cannot be fixed by
/// canonicalizing paths.
#[test]
fn hardlinked_database_is_rejected_without_side_effects() {
    let fixture = Fixture::new();
    let other = fixture.root.path().join("other");
    fs::create_dir(&other).unwrap();
    let second = other.join("second.db");
    fs::hard_link(&fixture.database, &second).unwrap();

    for path in [&fixture.database, &second] {
        let error = DatabaseLease::acquire_path(path)
            .expect_err("a hard-linked database can be opened under another name");
        assert!(
            matches!(error, Error::Config(ref message) if message.contains("hard link")),
            "unexpected hardlink error: {error}"
        );
    }
    assert!(!fixture.root.path().join("cursor-byok.db.lock").exists());
    assert!(!other.join("second.db.lock").exists());

    #[cfg(unix)]
    {
        let link = fixture.root.path().join("hardlink-symlink.db");
        symlink(&fixture.database, &link).unwrap();
        let error = DatabaseLease::acquire_path(&link)
            .expect_err("a symlink must not hide a hard-linked target");
        assert!(
            matches!(error, Error::Config(ref message) if message.contains("hard link")),
            "unexpected symlinked hardlink error: {error}"
        );
        assert!(!fixture
            .root
            .path()
            .join("hardlink-symlink.db.lock")
            .exists());
    }
}

/// A dangling symlink points at no database; creating one through it would
/// make the target's lock identity depend on an absent file.
#[cfg(unix)]
#[test]
fn dangling_symlink_is_rejected_without_side_effects() {
    let fixture = Fixture::new_missing();
    let missing = fixture.root.path().join("missing.db");
    let link = fixture.root.path().join("dangling.db");
    symlink(&missing, &link).unwrap();

    let error = DatabaseLease::acquire_path(&link)
        .expect_err("a dangling symlink has no database to lease");
    assert!(
        matches!(error, Error::Config(ref message) if message.contains("dangling symlink")),
        "unexpected dangling symlink error: {error}"
    );
    assert!(!missing.exists());
    assert!(!fixture.root.path().join("dangling.db.lock").exists());
}

/// The old empty-path behavior derived a lock from the current directory and
/// created it. Rejecting the path must happen before any filesystem write.
#[test]
fn empty_database_path_is_rejected_without_lock_side_effects() {
    let fixture = Fixture::new_missing();
    let work = fixture.root.path().join("work");
    fs::create_dir(&work).unwrap();

    fixture
        .spawn_at(PROBE, "empty", Path::new(""), Some(&work))
        .expect_marker("denied", Duration::from_secs(30));
    assert!(
        !fixture.root.path().join("work.lock").exists(),
        "rejecting an empty path must not derive a lock from the current directory"
    );
}

/// Directories, devices, and other non-regular files are not databases.
#[test]
fn non_file_database_path_is_rejected_without_side_effects() {
    let fixture = Fixture::new_missing();
    let directory = fixture.root.path().join("data");
    fs::create_dir(&directory).unwrap();

    let error =
        DatabaseLease::acquire_path(&directory).expect_err("a directory is not a database file");
    assert!(
        matches!(error, Error::Config(ref message) if message.contains("not a regular file")),
        "unexpected non-file error: {error}"
    );
    assert!(!fixture.root.path().join("data.lock").exists());
}

/// A symlink to a directory follows the same non-file rejection.
#[cfg(unix)]
#[test]
fn symlink_to_non_file_is_rejected() {
    let fixture = Fixture::new_missing();
    let directory = fixture.root.path().join("data");
    fs::create_dir(&directory).unwrap();
    let link = fixture.root.path().join("data-link");
    symlink(&directory, &link).unwrap();

    let error =
        DatabaseLease::acquire_path(&link).expect_err("a symlink to a directory is not a database");
    assert!(
        matches!(error, Error::Config(ref message) if message.contains("not a regular file")),
        "unexpected symlink-to-directory error: {error}"
    );
}

/// A missing database file is still a valid first run, and the lease must not
/// prevent the store from creating it.
#[tokio::test]
async fn new_database_is_created_under_the_lease() {
    let fixture = Fixture::new_missing();
    let lease = DatabaseLease::acquire_path(&fixture.database).unwrap();
    assert!(!fixture.database.exists());

    let store = Store::connect(&format!("sqlite://{}", fixture.database.display()))
        .await
        .unwrap();
    drop(store);

    assert!(fixture.database.is_file());
    drop(lease);
}

/// `:memory:` has no shared file, so it must fail explicitly instead of
/// creating a meaningless side lock.
#[test]
fn memory_database_is_rejected_explicitly() {
    for url in [
        "sqlite::memory:",
        "sqlite://:memory:",
        "sqlite://?mode=memory",
    ] {
        let error = DatabaseLease::acquire(url)
            .expect_err("an in-memory database has no cross-process owner");
        assert!(
            matches!(error, Error::Config(ref message) if message.contains("file-backed")),
            "unexpected error for {url}: {error}"
        );
    }
}

struct Fixture {
    root: tempfile::TempDir,
    database: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let fixture = Self::new_missing();
        fs::write(&fixture.database, b"").unwrap();
        fixture
    }

    fn new_missing() -> Self {
        let root = tempfile::tempdir().unwrap();
        let database = root.path().join("cursor-byok.db");
        Self { root, database }
    }

    fn spawn(&self, test: &str, label: &str) -> ChildProcess {
        self.spawn_at(test, label, &self.database, None)
    }

    fn spawn_at(
        &self,
        test: &str,
        label: &str,
        database: &Path,
        cwd: Option<&Path>,
    ) -> ChildProcess {
        let marker = self.root.path().join(format!("{label}.marker"));
        let log_path = self.root.path().join(format!("{label}.log"));
        let log = fs::File::create(&log_path).unwrap();
        let data_dir = self.root.path();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", test, "--nocapture"])
            .env(CHILD_DATABASE, database)
            .env(CHILD_MARKER, &marker)
            .env(crate::config::DATA_DIR_ENV, data_dir)
            .env("HOME", self.root.path())
            .env("XDG_CONFIG_HOME", self.root.path().join("config"))
            .env("XDG_CACHE_HOME", self.root.path().join("cache"))
            .env_remove("CURSOR_DATABASE_URL")
            .env_remove("BYOK_REQUIRE_DENO")
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log));
        if let Some(cwd) = cwd {
            command.current_dir(cwd);
        }
        let child = command.spawn().unwrap();
        ChildProcess {
            child,
            marker,
            log_path,
        }
    }
}

struct ChildProcess {
    child: Child,
    marker: PathBuf,
    log_path: PathBuf,
}

impl ChildProcess {
    fn wait_for_marker(&mut self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while !self.marker.exists() {
            if let Some(status) = self.child.try_wait().unwrap() {
                panic!(
                    "child exited before writing {}: {status}\n{}",
                    self.marker.display(),
                    self.log()
                );
            }
            if Instant::now() >= deadline {
                self.kill();
                panic!(
                    "child did not write {} within {timeout:?}\n{}",
                    self.marker.display(),
                    self.log()
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn expect_marker(mut self, expected: &str, timeout: Duration) {
        self.wait_for_marker(timeout);
        let status = self.wait(timeout);
        let actual = fs::read_to_string(&self.marker).unwrap();
        assert!(
            status.success() && actual == expected,
            "expected marker {expected:?}, got {actual:?} with {status}\n{}",
            self.log()
        );
    }

    fn wait(&mut self, timeout: Duration) -> std::process::ExitStatus {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            if Instant::now() >= deadline {
                self.kill();
                panic!("child did not exit within {timeout:?}\n{}", self.log());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    fn log(&self) -> String {
        fs::read_to_string(&self.log_path).unwrap_or_default()
    }
}

impl Drop for ChildProcess {
    fn drop(&mut self) {
        self.kill();
    }
}

#[test]
fn child_holds_lease() {
    let Some(database) = std::env::var_os(CHILD_DATABASE) else {
        return;
    };
    let marker = std::env::var_os(CHILD_MARKER).unwrap();
    let lease = DatabaseLease::acquire_path(Path::new(&database)).unwrap();
    fs::write(marker, lease.lock_path().to_string_lossy().as_bytes()).unwrap();
    // The parent kills this process; the bounded sleep only keeps a broken
    // fixture from lingering forever.
    for _ in 0..600 {
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn child_probes_lease() {
    let Some(database) = std::env::var_os(CHILD_DATABASE) else {
        return;
    };
    let marker = std::env::var_os(CHILD_MARKER).unwrap();
    let outcome = match DatabaseLease::acquire_path(Path::new(&database)) {
        Ok(lease) => {
            drop(lease);
            "acquired"
        }
        Err(Error::Config(_)) => "denied",
        Err(error) => panic!("unexpected probe error: {error}"),
    };
    fs::write(marker, outcome).unwrap();
}

#[test]
fn child_app_holds_lease() {
    let Some(database) = std::env::var_os(CHILD_DATABASE) else {
        return;
    };
    let marker = std::env::var_os(CHILD_MARKER).unwrap();
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let config = Config {
                listen_addr: "127.0.0.1:0".parse().unwrap(),
                database_url: format!("sqlite://{}", Path::new(&database).display()),
                provider_request_timeout: Duration::from_secs(60),
                provider_stream_idle_timeout: Duration::from_secs(60),
                console: None,
                use_persisted_ports: false,
                access_token: Some("lease-lease-test".into()),
                app_version: "test".into(),
            };
            let app = App::new(config).await.unwrap();
            assert!(
                DatabaseLease::acquire_path(Path::new(&database)).is_err(),
                "App::new must own the database lease"
            );
            fs::write(&marker, b"held").unwrap();
            drop(app);
            let released = DatabaseLease::acquire_path(Path::new(&database))
                .expect("dropping App must release the database lease");
            drop(released);
        });
}
