use super::*;

#[tokio::test]
async fn built_in_save_waits_for_held_shared_plugin_model_gate() {
    let f = fixture().await;
    let gate = f.plugins.lock_model_writes().await;
    let input = target("gated-model");
    let mut save = Box::pin(f.catalog.create_models(std::slice::from_ref(&input)));
    assert!(
        futures_util::poll!(save.as_mut()).is_pending(),
        "a built-in save must wait for the shared plugin model gate"
    );
    drop(gate);
    let saved = save.await.unwrap();
    assert_eq!(saved[0].model_id, "gated-model");
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn concurrent_built_in_creates_serialize_on_the_gate_and_one_conflicts() {
    let f = fixture().await;
    let first_input = target("same-model");
    let second_input = first_input.clone();
    let (first, second) = tokio::join!(
        f.catalog.create_models(std::slice::from_ref(&first_input)),
        f.catalog.create_models(std::slice::from_ref(&second_input)),
    );
    let loser = match (first, second) {
        (Ok(_), Err(error)) | (Err(error), Ok(_)) => error,
        other => panic!("expected one committed create and one conflict, got {other:?}"),
    };
    assert_conflict(loser);
    assert_eq!(f.store.models().await.unwrap().len(), 1);
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn update_and_duplicate_also_wait_for_the_shared_plugin_model_gate() {
    let f = fixture().await;
    let created = f.catalog.create_models(&[target("model-a")]).await.unwrap();
    let hash = created[0].model_hash.clone();
    let update_input = preserve_target("model-a");

    let gate = f.plugins.lock_model_writes().await;
    let update_request = vec![update_item(&hash, update_input)];
    let mut update = Box::pin(f.catalog.update_models(&update_request));
    assert!(futures_util::poll!(update.as_mut()).is_pending());
    drop(gate);
    update.await.unwrap();

    let gate = f.plugins.lock_model_writes().await;
    let duplicate_input = preserve_target("model-copy");
    let mut duplicate = Box::pin(f.catalog.duplicate_model(&hash, &duplicate_input));
    assert!(futures_util::poll!(duplicate.as_mut()).is_pending());
    drop(gate);
    let copy = duplicate.await.unwrap();
    assert_eq!(copy.model_id, "model-copy");
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn delete_and_reorder_wait_for_held_shared_model_gate() {
    let f = fixture().await;
    let created = f
        .catalog
        .create_models(&[target("model-a"), target("model-b"), target("model-c")])
        .await
        .unwrap();
    let first = created[0].model_hash.clone();
    let second = created[1].model_hash.clone();
    let third = created[2].model_hash.clone();
    let gate = f.plugins.lock_model_writes().await;
    let mut delete = Box::pin(f.catalog.delete_model(&first));
    let order = vec![third.clone(), second.clone()];
    let mut reorder = Box::pin(f.catalog.reorder_models(&order));
    assert!(futures_util::poll!(delete.as_mut()).is_pending());
    assert!(futures_util::poll!(reorder.as_mut()).is_pending());
    drop(gate);
    delete.await.unwrap();
    let reordered = reorder.await.unwrap();
    assert_eq!(reordered.len(), 2);
    assert_eq!(reordered[0].model_hash, third);
    assert_eq!(reordered[0].sort_order, 1);
    assert_eq!(reordered[1].model_hash, second);
    assert_eq!(reordered[1].sort_order, 2);
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn delete_holds_the_gate_while_waiting_for_store_write_lock() {
    let f = fixture().await;
    let created = f
        .catalog
        .create_models(&[target("model-a"), target("model-b")])
        .await
        .unwrap();
    let removed = created[0].model_hash.clone();
    let store_write = f.store.lock_writes().await;
    let catalog = f.catalog.clone();
    let delete = tokio::spawn(async move { catalog.delete_model(&removed).await });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if f.plugins.model_gate_held_for_test() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("delete must hold the plugin gate while waiting on the store write lock");
    let competing_input = [target("model-c")];
    let mut competing = Box::pin(f.catalog.create_models(&competing_input));
    assert!(
        futures_util::poll!(competing.as_mut()).is_pending(),
        "a competing mutation must wait for delete's shared gate"
    );
    drop(store_write);
    delete.await.unwrap().unwrap();
    competing.await.unwrap();
    assert_eq!(f.store.models().await.unwrap().len(), 2);
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn reorder_holds_the_gate_while_waiting_for_store_write_lock() {
    let f = fixture().await;
    let created = f
        .catalog
        .create_models(&[target("model-a"), target("model-b")])
        .await
        .unwrap();
    let first = created[0].model_hash.clone();
    let second = created[1].model_hash.clone();
    let store_write = f.store.lock_writes().await;
    let catalog = f.catalog.clone();
    let order = vec![second.clone(), first.clone()];
    let reorder = tokio::spawn(async move { catalog.reorder_models(&order).await });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if f.plugins.model_gate_held_for_test() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("reorder must hold the plugin gate while waiting on the store write lock");
    let mut competing = Box::pin(f.catalog.delete_model(&first));
    assert!(
        futures_util::poll!(competing.as_mut()).is_pending(),
        "a competing mutation must wait for reorder's shared gate"
    );
    drop(store_write);
    let reordered = reorder.await.unwrap().unwrap();
    assert_eq!(reordered[0].model_hash, second);
    competing.await.unwrap();
    assert_eq!(f.store.models().await.unwrap().len(), 1);
    f.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn plugin_clear_data_and_built_in_save_serialize_through_one_gate() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        root.path().join("gate-order.db").display()
    ))
    .await
    .unwrap();
    let plugins =
        PluginRegistry::catalog_test_registry(store.clone(), root.path().to_path_buf()).unwrap();
    let catalog = ModelCatalog::new(store.clone(), plugins.clone());
    let gate = plugins.lock_model_writes().await;
    let mut clear = Box::pin(plugins.clear_data("com.gate"));
    assert!(
        futures_util::poll!(clear.as_mut()).is_pending(),
        "plugin clear_data must wait for the shared model gate"
    );
    drop(gate);
    clear.await.unwrap();
    let saved = catalog
        .create_models(&[target("after-clear")])
        .await
        .unwrap();
    assert_eq!(saved[0].model_id, "after-clear");
    plugins.shutdown().await.unwrap();
}
