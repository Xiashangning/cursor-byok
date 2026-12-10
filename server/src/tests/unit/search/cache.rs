use tempfile::tempdir;

use super::{cache_bytes, cache_directories, clear_caches, clear_directories};

#[test]
fn an_instance_cache_set_is_derived_from_that_instance_root_only() {
    let directory = tempdir().unwrap();
    let first = directory.path().join("first");
    let second = directory.path().join("second");
    for root in [&first, &second] {
        for path in [
            root.join("cache/models/potion-code-16M-v2/model.safetensors"),
            root.join("cache/web/page.txt"),
            root.join("logs/current.log"),
        ] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"bytes").unwrap();
        }
    }

    assert_eq!(
        cache_directories(&first),
        vec![first.join("cache").join("web"), first.join("logs")]
    );

    assert_eq!(clear_caches(&first).unwrap(), 10);
    for directory in cache_directories(&first) {
        assert!(std::fs::read_dir(&directory).unwrap().next().is_none());
    }
    assert!(first
        .join("cache/models/potion-code-16M-v2/model.safetensors")
        .is_file());
    assert!(second.join("cache/web/page.txt").is_file());
}

#[test]
fn clears_cached_web_pages_and_keeps_embedding_models() {
    let root = tempdir().unwrap();
    let models = root.path().join("cache/models/potion-code-16M-v2");
    let web = root.path().join("cache/web");
    let logs = root.path().join("logs");
    for (path, bytes) in [
        (models.join("model.safetensors"), 2048usize),
        (web.join("page.txt"), 7),
        (logs.join("current.log"), 3),
    ] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![0u8; bytes]).unwrap();
    }

    let directories = cache_directories(root.path());
    let freed = clear_directories(&directories).unwrap();

    assert_eq!(freed, 10);
    for directory in directories {
        assert!(std::fs::read_dir(&directory).unwrap().next().is_none());
    }
    assert!(models.join("model.safetensors").is_file());
}

#[cfg(unix)]
fn write_cache_bytes(path: &std::path::Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// `cache -> <other>` must not make the instance's cache target point at
/// another tree. Both counting and clearing refuse before touching a target.
#[cfg(unix)]
#[test]
fn a_cache_parent_symlink_outside_the_instance_root_is_refused_before_reading_or_clearing() {
    use std::os::unix::fs::symlink;

    let directory = tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let instance = root.join("instance");
    let other = root.join("other");
    std::fs::create_dir_all(&instance).unwrap();
    let page = other.join("web/page.txt");
    let notes = other.join("notes.txt");
    write_cache_bytes(&page, b"page");
    write_cache_bytes(&notes, b"notes");
    symlink(&other, instance.join("cache")).unwrap();

    let read_error = cache_bytes(&instance).unwrap_err().to_string();
    assert!(
        read_error.contains("outside the instance root"),
        "{read_error}"
    );
    let clear_error = clear_caches(&instance).unwrap_err().to_string();
    assert!(
        clear_error.contains("outside the instance root"),
        "{clear_error}"
    );

    assert_eq!(std::fs::read(&page).unwrap(), b"page");
    assert_eq!(std::fs::read(&notes).unwrap(), b"notes");
    let link = std::fs::symlink_metadata(instance.join("cache")).unwrap();
    assert!(link.file_type().is_symlink());
    assert_eq!(std::fs::read_link(instance.join("cache")).unwrap(), other);
}

/// A link in the final component is refused instead of being replaced by a
/// real directory. The link and the target bytes stay untouched.
#[cfg(unix)]
#[test]
fn final_cache_symlinks_are_refused_and_preserved() {
    use std::os::unix::fs::symlink;

    let directory = tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let instance = root.join("instance");
    let other = root.join("other");
    std::fs::create_dir_all(instance.join("cache")).unwrap();
    let page = other.join("web/page.txt");
    write_cache_bytes(&page, b"page");
    let web_link = instance.join("cache/web");
    symlink(other.join("web"), &web_link).unwrap();

    let read_error = cache_bytes(&instance).unwrap_err().to_string();
    assert!(read_error.contains("symbolic link"), "{read_error}");
    let clear_error = clear_caches(&instance).unwrap_err().to_string();
    assert!(clear_error.contains("symbolic link"), "{clear_error}");

    assert_eq!(std::fs::read(&page).unwrap(), b"page");
    let metadata = std::fs::symlink_metadata(&web_link).unwrap();
    assert!(metadata.file_type().is_symlink());
}

/// A final link that points inside the instance root is refused too: the
/// maintenance contract does not silently replace any final cache link.
#[cfg(unix)]
#[test]
fn a_final_cache_symlink_inside_the_instance_root_is_also_refused() {
    use std::os::unix::fs::symlink;

    let directory = tempdir().unwrap();
    let instance = directory.path().join("instance");
    let relocated = instance.join("cache/relocated-web");
    let page = relocated.join("page.txt");
    write_cache_bytes(&page, b"page");
    symlink(&relocated, instance.join("cache/web")).unwrap();

    let read_error = cache_bytes(&instance).unwrap_err().to_string();
    assert!(read_error.contains("symbolic link"), "{read_error}");
    let clear_error = clear_caches(&instance).unwrap_err().to_string();
    assert!(clear_error.contains("symbolic link"), "{clear_error}");
    assert_eq!(std::fs::read(&page).unwrap(), b"page");
    let link = std::fs::symlink_metadata(instance.join("cache/web")).unwrap();
    assert!(link.file_type().is_symlink());
}

/// An intermediate symlink that stays inside the instance root is allowed:
/// maintenance clears through the link and keeps the link itself.
#[cfg(unix)]
#[test]
fn an_intermediate_cache_symlink_inside_the_instance_root_is_cleared_through_the_link() {
    use std::os::unix::fs::symlink;

    let directory = tempdir().unwrap();
    let instance = directory.path().join("instance");
    let real_cache = instance.join("cache-real");
    let page = real_cache.join("web/page.txt");
    let model = real_cache.join("models/embedding/model.bin");
    write_cache_bytes(&page, &[0u8; 7]);
    write_cache_bytes(&model, &[0u8; 2048]);
    symlink(&real_cache, instance.join("cache")).unwrap();

    assert_eq!(cache_bytes(&instance).unwrap(), 7);
    assert_eq!(clear_caches(&instance).unwrap(), 7);

    assert!(std::fs::read_dir(real_cache.join("web"))
        .unwrap()
        .next()
        .is_none());
    assert!(model.is_file());
    let link = std::fs::symlink_metadata(instance.join("cache")).unwrap();
    assert!(link.file_type().is_symlink());
    assert_eq!(
        std::fs::read_link(instance.join("cache")).unwrap(),
        real_cache
    );
}

/// An existing final component that is not a directory is a static cache
/// conflict. Counting and clearing return the same error before bytes are read.
#[test]
fn a_regular_file_cache_target_is_refused() {
    let directory = tempdir().unwrap();
    let instance = directory.path().join("instance");
    let web = instance.join("cache/web");
    std::fs::create_dir_all(web.parent().unwrap()).unwrap();
    std::fs::write(&web, b"not a directory").unwrap();

    let read_error = cache_bytes(&instance).unwrap_err().to_string();
    let clear_error = clear_caches(&instance).unwrap_err().to_string();
    assert_eq!(
        read_error, clear_error,
        "cache_bytes and clear_caches must share one preflight verdict"
    );
    assert!(
        read_error.contains(&format!(
            "cache directory {} exists but is not a directory",
            web.canonicalize().unwrap().display()
        )),
        "{read_error}"
    );
    assert_eq!(std::fs::read(&web).unwrap(), b"not a directory");
}

/// A regular file at the cache root hides the target. It is the same static
/// non-directory conflict through an intermediate component and must name the
/// conflicting component itself, not only the deeper target whose path happens
/// to contain that component as a prefix.
#[test]
fn a_regular_file_at_the_cache_root_is_refused_with_the_conflicting_component() {
    let directory = tempdir().unwrap();
    let instance = directory.path().join("instance");
    let cache = instance.join("cache");
    std::fs::create_dir_all(&instance).unwrap();
    std::fs::write(&cache, b"not a directory").unwrap();

    let read_error = cache_bytes(&instance).unwrap_err().to_string();
    let clear_error = clear_caches(&instance).unwrap_err().to_string();
    assert_eq!(
        read_error, clear_error,
        "cache_bytes and clear_caches must share one preflight verdict"
    );
    assert!(
        read_error.contains(&cache.display().to_string()),
        "{read_error}"
    );
    let conflict = format!("{} exists but is not a directory", cache.display());
    assert!(
        read_error.contains(&conflict),
        "the error must name the conflicting component, not only the deeper target: {read_error}"
    );
    assert_eq!(std::fs::read(&cache).unwrap(), b"not a directory");
}

/// An unreadable target is a static cache conflict, and the error names it.
#[cfg(unix)]
#[test]
fn an_unreadable_cache_target_is_refused() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempdir().unwrap();
    let instance = directory.path().join("instance");
    let web = instance.join("cache/web");
    std::fs::create_dir_all(&web).unwrap();
    std::fs::write(web.join("page.txt"), b"page").unwrap();
    std::fs::set_permissions(&web, std::fs::Permissions::from_mode(0o000)).unwrap();

    let read = cache_bytes(&instance);
    let clear = clear_caches(&instance);
    std::fs::set_permissions(&web, std::fs::Permissions::from_mode(0o755)).unwrap();
    let read_error = read.unwrap_err().to_string();
    let clear_error = clear.unwrap_err().to_string();

    assert_eq!(
        read_error, clear_error,
        "cache_bytes and clear_caches must share one preflight verdict"
    );
    assert!(
        read_error.contains(&format!(
            "cache directory {} cannot be read",
            web.canonicalize().unwrap().display()
        )),
        "{read_error}"
    );
    assert!(read_error.contains("cannot be read"), "{read_error}");
    assert_eq!(std::fs::read(web.join("page.txt")).unwrap(), b"page");
}

/// A directory that can be listed but not searched passes the `read_dir`
/// probe and only fails while its children are read. The error must name the
/// target and state that the cache may already be partially cleared. This is
/// not a claim that mode bits prove portability: the test runs the real
/// traversal on this platform.
#[cfg(unix)]
#[test]
fn an_unsearchable_cache_target_reports_the_target_and_partial_cleanup() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempdir().unwrap();
    let instance = directory.path().join("instance");
    let web = instance.join("cache/web");
    std::fs::create_dir_all(&web).unwrap();
    std::fs::write(web.join("page.txt"), b"page").unwrap();
    std::fs::set_permissions(&web, std::fs::Permissions::from_mode(0o444)).unwrap();

    let read = cache_bytes(&instance);
    let clear = clear_caches(&instance);
    std::fs::set_permissions(&web, std::fs::Permissions::from_mode(0o755)).unwrap();

    let read_error = read.unwrap_err().to_string();
    let clear_error = clear.unwrap_err().to_string();
    let canonical_web = web.canonicalize().unwrap();
    assert!(
        read_error.contains(&format!(
            "cannot read cache directory {}:",
            canonical_web.display()
        )),
        "the read error must name the canonical target: {read_error}"
    );
    assert!(
        clear_error.contains(&format!(
            "cannot read cache directory {}:",
            canonical_web.display()
        )) && clear_error.contains("may already be cleared"),
        "the clear error must name the canonical target and partial cleanup: {clear_error}"
    );
    assert_eq!(std::fs::read(web.join("page.txt")).unwrap(), b"page");
}

/// A readable directory that cannot be modified passes preflight and the byte
/// walk, then the removal step fails on the OS write permission. The error
/// must name the target instead of degrading to a bare `PermissionDenied`.
#[cfg(unix)]
#[test]
fn a_read_only_cache_target_reports_the_target_and_partial_cleanup() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempdir().unwrap();
    let instance = directory.path().join("instance");
    let web = instance.join("cache/web");
    std::fs::create_dir_all(web.join("nested")).unwrap();
    std::fs::write(web.join("page.txt"), b"page").unwrap();
    std::fs::set_permissions(&web, std::fs::Permissions::from_mode(0o555)).unwrap();

    let clear = clear_caches(&instance);
    std::fs::set_permissions(&web, std::fs::Permissions::from_mode(0o755)).unwrap();

    let clear_error = clear.unwrap_err().to_string();
    let canonical_web = web.canonicalize().unwrap();
    assert!(
        clear_error.contains(&format!(
            "cannot clear cache directory {}:",
            canonical_web.display()
        )),
        "the removal error must name the canonical target: {clear_error}"
    );
    assert!(
        clear_error.contains("may already be partially cleared"),
        "{clear_error}"
    );
    assert_eq!(std::fs::read(web.join("page.txt")).unwrap(), b"page");
}
