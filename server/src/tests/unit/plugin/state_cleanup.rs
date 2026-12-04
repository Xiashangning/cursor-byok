use super::*;

/// Strict inventory keeps refusing malformed identities (identity must never be
/// guessed), but the cleanup inventory must not let the same damage block the
/// repair path.
#[tokio::test]
async fn cleanup_inventory_skips_damaged_identity_instead_of_blocking_clear() {
    let (root, state) = store();
    let directory = root.path().join("data/com.damaged");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("models-bad key.json"), r#"[{"id":"model"}]"#).unwrap();
    std::fs::write(directory.join("models-valid.json"), r#"[{"id":""}]"#).unwrap();

    assert!(
        state.settings_ids("com.damaged").await.is_err(),
        "strict identity inventory must keep rejecting malformed keys"
    );
    let (models, accounts) = state.cleanup_ids("com.damaged").await.unwrap();
    assert!(models.is_empty());
    assert!(accounts.is_empty());

    state.clear("com.damaged").await.unwrap();
    assert!(!directory.exists());
}
