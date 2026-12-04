use super::*;
#[tokio::test]
async fn writes_reads_and_removes_json() {
    let root = tempfile::tempdir().unwrap();
    let store = PluginDataStore::at(root.path().join("data")).unwrap();
    store
        .update(
            "com.example",
            "state",
            &serde_json::json!({"token":"secret"}),
        )
        .await
        .unwrap();
    assert_eq!(
        store.read("com.example", "state").await.unwrap()["token"],
        "secret"
    );
    let persisted = root.path().join("data/com.example/state.json");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&std::fs::read(persisted).unwrap()).unwrap()
            ["token"],
        "secret"
    );
    store.clear("com.example").await.unwrap();
    assert!(store.read("com.example", "state").await.unwrap().is_null());
}
