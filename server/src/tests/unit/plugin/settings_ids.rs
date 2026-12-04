use super::*;

#[tokio::test]
async fn inventories_exact_provider_identity_from_model_keys() {
    let (_root, state) = store();
    let upstream = " org/same:with-[delimiters]\n模型 ";
    let model =
        StoredModel::from_definition(&serde_json::json!({"id":upstream,"displayName":"Same"}))
            .unwrap();
    for provider in ["first", "second-a.b_c"] {
        state
            .replace_models("dev.example", provider, std::slice::from_ref(&model))
            .await
            .unwrap();
    }
    let (mut ids, accounts) = state.settings_ids("dev.example").await.unwrap();
    ids.sort();
    let mut expected: Vec<_> = ["first", "second-a.b_c"]
        .iter()
        .map(|provider| {
            crate::model::ModelDirectory::plugin_model_id("dev.example", provider, upstream)
        })
        .collect();
    expected.sort();
    assert_eq!(ids, expected);
    assert!(accounts.is_empty());
    assert_eq!(
        state.models("dev.example", "second-a.b_c").await.unwrap()[0].id,
        upstream
    );
}

#[tokio::test]
async fn malformed_provider_keys_never_guess_a_default_provider() {
    for key in [
        "models-",
        "models--first",
        "models-first--second",
        "models-first:second",
        "models-first second",
    ] {
        let (root, state) = store();
        // Simulate an existing on-disk key, including keys the public data API rejects.
        let directory = root.path().join("data/dev.example");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join(format!("{key}.json")), r#"[{"id":"same"}]"#).unwrap();
        assert!(state.settings_ids("dev.example").await.is_err(), "{key}");
    }
}

#[tokio::test]
async fn blank_upstream_ids_are_rejected_and_nonblank_whitespace_is_preserved() {
    for id in ["", " ", "\n\t"] {
        assert!(
            StoredModel::from_definition(&serde_json::json!({"id":id,"displayName":"Model"}))
                .is_err()
        );
        let (_root, state) = store();
        state
            .data
            .update(
                "dev.example",
                "models-first",
                &serde_json::json!([{"id":id}]),
            )
            .await
            .unwrap();
        assert!(state.settings_ids("dev.example").await.is_err());
    }
    let model =
        StoredModel::from_definition(&serde_json::json!({"id":" same ","displayName":"Model"}))
            .unwrap();
    assert_eq!(model.id, " same ");
}
