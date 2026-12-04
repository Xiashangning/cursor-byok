use crate::fs::replace_file;

#[test]
fn failed_replacement_preserves_existing_target() {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("target.json");
    std::fs::write(&target, "old").unwrap();

    assert!(replace_file(&root.path().join("missing"), &target).is_err());
    assert_eq!(std::fs::read_to_string(target).unwrap(), "old");
}

#[test]
fn replacement_overwrites_existing_target() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source.json");
    let target = root.path().join("target.json");
    std::fs::write(&source, "new").unwrap();
    std::fs::write(&target, "old").unwrap();

    replace_file(&source, &target).unwrap();
    assert_eq!(std::fs::read_to_string(target).unwrap(), "new");
    assert!(!source.exists());
}
