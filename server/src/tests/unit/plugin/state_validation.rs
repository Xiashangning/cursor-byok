use super::*;

#[test]
fn obsolete_retry_field_is_rejected_instead_of_silently_ready() {
    assert!(serde_json::from_value::<ResourceState>(
        serde_json::json!({"status":"cooling","retry_at_ms":i64::MAX})
    )
    .is_err());
    let current: ResourceState =
        serde_json::from_value(serde_json::json!({"status":"cooling","retryAtMs":i64::MAX}))
            .unwrap();
    assert!(!current.is_ready(0));
}

#[tokio::test]
async fn independent_stores_reject_a_stale_resource_patch() {
    let (root, first) = store();
    let second = PluginStateStore::new(PluginDataStore::at(root.path().join("data")).unwrap());
    first
        .upsert_resources(
            "com.cas",
            "account",
            vec![ResourceDraft {
                key: "account".into(),
                private_data: serde_json::json!({"token":"old"}),
                state: None,
            }],
        )
        .await
        .unwrap();
    let stale = first
        .resources("com.cas", "account")
        .await
        .unwrap()
        .remove(0);
    let (a, b) = tokio::join!(
        first.apply_patch(
            "com.cas",
            "account",
            &stale,
            ResourcePatch {
                private_data: Some(serde_json::json!({"token":"one"})),
                state: None
            }
        ),
        second.apply_patch(
            "com.cas",
            "account",
            &stale,
            ResourcePatch {
                private_data: Some(serde_json::json!({"token":"two"})),
                state: None
            }
        )
    );
    assert_ne!(
        a.is_ok(),
        b.is_ok(),
        "one exact revision can be updated only once"
    );
    let current = second
        .resources("com.cas", "account")
        .await
        .unwrap()
        .remove(0);
    assert!(current.updated_at_ms > stale.updated_at_ms);
    assert_eq!(
        current.private_data["token"],
        if a.is_ok() { "one" } else { "two" }
    );
}

#[tokio::test]
async fn independent_data_stores_serialize_read_modify_write() {
    let root = tempfile::tempdir().unwrap();
    let a = PluginDataStore::at(root.path().join("data")).unwrap();
    let b = PluginDataStore::at(root.path().join("data")).unwrap();
    a.update("com.counter", "count", &serde_json::json!(0))
        .await
        .unwrap();
    let increment = |store: PluginDataStore| async move {
        for _ in 0..10 {
            store
                .modify("com.counter", "count", |current| {
                    Ok(serde_json::json!(current.as_u64().unwrap() + 1))
                })
                .await
                .unwrap();
        }
    };
    tokio::join!(increment(a.clone()), increment(b));
    assert_eq!(a.read("com.counter", "count").await.unwrap(), 20);
}

#[tokio::test]
async fn clear_removes_a_file_without_following_a_symlink() {
    let root = tempfile::tempdir().unwrap();
    let data = PluginDataStore::at(root.path().join("data")).unwrap();
    std::fs::write(root.path().join("data/com.file"), "damaged path").unwrap();
    data.clear("com.file").await.unwrap();
    assert!(!root.path().join("data/com.file").exists());
    #[cfg(unix)]
    {
        let outside = root.path().join("keep");
        std::fs::write(&outside, "private").unwrap();
        std::os::unix::fs::symlink(&outside, root.path().join("data/com.link")).unwrap();
        data.clear("com.link").await.unwrap();
        assert_eq!(std::fs::read_to_string(outside).unwrap(), "private");
    }
}
