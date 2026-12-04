//! Local-loop lock, path fail-closed, and inherited fd 9 tests.
//!
//! Child helpers use the system `node` only for `fs.fstatSync`; the product
//! runtime version is verified separately in `node.rs`.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[cfg(unix)]
use std::os::unix::fs::symlink;

use super::{FileIdentity, LocalLoopLease, LOCK_FILE_NAME};

const FD9_CHILD: &str = "BYOK_FD9_CHILD";
const FD9_MARKER: &str = "BYOK_FD9_MARKER";
const FD9_DATA_DIR: &str = "BYOK_FD9_DATA_DIR";

fn fixture() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("data")).unwrap();
    root
}

fn data_dir(root: &tempfile::TempDir) -> PathBuf {
    root.path().join("data")
}

/// A concurrent test can fork while this lease's descriptor is open; the
/// kernel releases the lock, but a transient holder may outlive `drop`.
fn acquire_eventually(path: &Path) -> LocalLoopLease {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match LocalLoopLease::acquire(path) {
            Ok(lease) => return lease,
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            Err(error) => panic!("local-loop lock was not released: {error}"),
        }
    }
}

#[test]
fn acquire_creates_the_lock_beside_the_storage_directory() {
    let root = fixture();
    let lease = LocalLoopLease::acquire(&data_dir(&root)).unwrap();
    let canonical = fs::canonicalize(data_dir(&root)).unwrap();
    assert_eq!(lease.path(), canonical.join(LOCK_FILE_NAME));
    assert!(lease.path().is_file());
    assert!(!canonical.join("local-loop").exists());
    assert_eq!(
        FileIdentity::of_path(lease.path()).unwrap(),
        lease.identity()
    );
}

#[test]
fn a_second_lease_is_denied_and_drop_releases_the_lock() {
    let root = fixture();
    let lease = LocalLoopLease::acquire(&data_dir(&root)).unwrap();
    let error = LocalLoopLease::acquire(&data_dir(&root)).unwrap_err();
    assert!(error.to_string().contains("owned by another"), "{error}");
    drop(lease);
    let _lease = acquire_eventually(&data_dir(&root));
}

#[test]
fn missing_or_non_directory_data_root_is_rejected_without_creating_a_lock() {
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("missing");
    let error = LocalLoopLease::acquire(&missing).unwrap_err();
    assert!(error.to_string().contains("does not exist"), "{error}");
    assert!(!missing.exists());

    let file = root.path().join("file");
    fs::write(&file, b"").unwrap();
    let error = LocalLoopLease::acquire(&file).unwrap_err();
    assert!(error.to_string().contains("not a directory"), "{error}");
}

#[test]
fn hardlinked_lock_is_rejected() {
    let root = fixture();
    let lock = data_dir(&root).join(LOCK_FILE_NAME);
    fs::write(&lock, b"").unwrap();
    fs::hard_link(&lock, data_dir(&root).join("other.lock")).unwrap();
    let error = LocalLoopLease::acquire(&data_dir(&root)).unwrap_err();
    assert!(error.to_string().contains("hard links"), "{error}");
}

#[test]
fn directory_and_dangling_symlink_locks_are_rejected() {
    let root = fixture();
    fs::create_dir(data_dir(&root).join(LOCK_FILE_NAME)).unwrap();
    let error = LocalLoopLease::acquire(&data_dir(&root)).unwrap_err();
    assert!(error.to_string().contains("not a regular file"), "{error}");

    #[cfg(unix)]
    {
        let root = fixture();
        symlink(
            root.path().join("absent"),
            data_dir(&root).join(LOCK_FILE_NAME),
        )
        .unwrap();
        let error = LocalLoopLease::acquire(&data_dir(&root)).unwrap_err();
        assert!(error.to_string().contains("dangling symlink"), "{error}");
    }
}

#[test]
fn symlinked_lock_resolves_to_the_shared_target() {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("real.lock");
    fs::write(&target, b"").unwrap();
    for name in ["first", "second"] {
        let directory = root.path().join(name);
        fs::create_dir(&directory).unwrap();
        symlink(&target, directory.join(LOCK_FILE_NAME)).unwrap();
    }
    let lease = LocalLoopLease::acquire(&root.path().join("first")).unwrap();
    assert_eq!(lease.path(), fs::canonicalize(&target).unwrap());
    let error = LocalLoopLease::acquire(&root.path().join("second")).unwrap_err();
    assert!(error.to_string().contains("owned by another"), "{error}");
}

#[cfg(unix)]
fn node_helper(root: &Path) -> PathBuf {
    let path = root.join("check-fd9.cjs");
    fs::write(
        &path,
        r#"const fs = require("node:fs");
const fd = Number(process.env.BYOK_LOCAL_LOOP_LOCK_FD || "9");
const expected = process.env.BYOK_LOCAL_LOOP_LOCK_PATH;
try {
  const inherited = fs.fstatSync(fd);
  const lock = fs.statSync(expected);
  if (inherited.dev !== lock.dev || inherited.ino !== lock.ino) {
    console.error("identity-mismatch");
    process.exit(2);
  }
  console.log("ok");
} catch (error) {
  console.error(String(error));
  process.exit(3);
}
"#,
    )
    .unwrap();
    path
}

#[cfg(unix)]
fn assert_node_available() {
    Command::new("node")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("the fd 9 helper requires a node executable on PATH");
}

#[cfg(unix)]
#[test]
fn child_inherits_the_lock_as_fd_9_without_and_with_a_parent_fd_9() {
    assert_node_available();
    let root = fixture();
    let helper = node_helper(root.path());
    let lease = LocalLoopLease::acquire(&data_dir(&root)).unwrap();

    let mut command = Command::new("node");
    command
        .arg(&helper)
        .env("BYOK_LOCAL_LOOP_LOCK_FD", "9")
        .env("BYOK_LOCAL_LOOP_LOCK_PATH", lease.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    lease.configure_child(&mut command).unwrap();
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "helper failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "ok");

    let mut without = Command::new("node");
    without
        .arg(&helper)
        .env("BYOK_LOCAL_LOOP_LOCK_FD", "9")
        .env("BYOK_LOCAL_LOOP_LOCK_PATH", lease.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = without.output().unwrap();
    assert!(
        !output.status.success(),
        "fd 9 must not exist without inheritance"
    );

    let mut foreign = Command::new("node");
    foreign
        .arg(&helper)
        .env("BYOK_LOCAL_LOOP_LOCK_FD", "9")
        .env("BYOK_LOCAL_LOOP_LOCK_PATH", root.path().join("other.lock"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    fs::write(root.path().join("other.lock"), b"").unwrap();
    lease.configure_child(&mut foreign).unwrap();
    let output = foreign.output().unwrap();
    assert!(
        !output.status.success(),
        "a foreign lock path must not match"
    );
}

#[cfg(unix)]
#[test]
fn an_orphaned_child_keeps_the_lock_after_the_guard_is_dropped() {
    let root = fixture();
    let lease = LocalLoopLease::acquire(&data_dir(&root)).unwrap();
    let mut command = Command::new("sh");
    command.arg("-c").arg("sleep 30");
    lease.configure_child(&mut command).unwrap();
    let mut child = command.spawn().unwrap();
    drop(lease);

    let error = LocalLoopLease::acquire(&data_dir(&root)).unwrap_err();
    assert!(error.to_string().contains("owned by another"), "{error}");

    child.kill().unwrap();
    child.wait().unwrap();
    let _lease = acquire_eventually(&data_dir(&root));
}

#[cfg(unix)]
#[test]
fn two_children_keep_the_lock_until_both_exit() {
    let root = fixture();
    let lease = LocalLoopLease::acquire(&data_dir(&root)).unwrap();
    let spawn = || {
        let mut command = Command::new("sh");
        command.arg("-c").arg("sleep 30");
        lease.configure_child(&mut command).unwrap();
        command.spawn().unwrap()
    };
    let mut first = spawn();
    let mut second = spawn();
    drop(lease);

    assert!(LocalLoopLease::acquire(&data_dir(&root)).is_err());
    first.kill().unwrap();
    first.wait().unwrap();
    assert!(LocalLoopLease::acquire(&data_dir(&root)).is_err());
    second.kill().unwrap();
    second.wait().unwrap();
    let _lease = acquire_eventually(&data_dir(&root));
}

#[cfg(unix)]
#[test]
#[ignore = "re-executed by parent_fd9_occupancy_is_overwritten_in_the_child"]
fn child_fd9_occupied_spawns_lock() {
    if std::env::var_os(FD9_CHILD).is_none() {
        return;
    }
    assert_node_available();
    let data = PathBuf::from(std::env::var_os(FD9_DATA_DIR).unwrap());
    let marker = PathBuf::from(std::env::var_os(FD9_MARKER).unwrap());
    fs::create_dir_all(&data).unwrap();
    let lease = LocalLoopLease::acquire(&data).unwrap();
    let null = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/null")
        .unwrap();
    use std::os::fd::AsRawFd;
    // SAFETY: the test deliberately occupies this process's fd 9 before
    // spawning; the child pre_exec must overwrite it with the lock.
    unsafe {
        assert!(libc::dup2(null.as_raw_fd(), 9) >= 0);
    }
    let helper = node_helper(&data);
    let mut command = Command::new("node");
    command
        .arg(&helper)
        .env("BYOK_LOCAL_LOOP_LOCK_FD", "9")
        .env("BYOK_LOCAL_LOOP_LOCK_PATH", lease.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    lease.configure_child(&mut command).unwrap();
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "child in occupied-fd-9 process failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    fs::write(marker, b"ok").unwrap();
}

#[cfg(unix)]
#[test]
fn parent_fd9_occupancy_is_overwritten_in_the_child() {
    let root = tempfile::tempdir().unwrap();
    let marker = root.path().join("marker");
    let data = root.path().join("data");
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "local_loop::lease::tests::child_fd9_occupied_spawns_lock",
            "--ignored",
            "--nocapture",
        ])
        .env(FD9_CHILD, "1")
        .env(FD9_MARKER, &marker)
        .env(FD9_DATA_DIR, &data)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "child test failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read_to_string(marker).unwrap(), "ok");
}
