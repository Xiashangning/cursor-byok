use crate::control::test_support::{raw_request, request, service_for};
use axum::http::StatusCode;
use serde_json::{json, Value};

fn target(model_id: &str, api_key: Value) -> Value {
    json!({
        "sort_order": 1,
        "display_name": format!("Model {model_id}"),
        "group_name": null,
        "base_url": "https://api.example.com/v1",
        "use_full_url": false,
        "api_key": api_key,
        "tooltip_data": "note",
        "model_id": model_id,
        "fast_model_id": "",
        "default_context": null,
        "default_effort": null,
        "effort_options": ["low", "high"],
        "context_options": ["200k", "1m"],
        "openai_endpoint": "/v1/responses",
        "openai_extra_params_enabled": false,
        "openai_extra_params": {},
        "custom_headers_enabled": true,
        "custom_headers": {
            "Authorization": "Bearer literal-token",
            "X-Tenant": "tenant-a"
        },
        "context_window_tokens": null,
        "max_completion_tokens": null,
        "supports_images": false
    })
}

fn preserve_target(model_id: &str) -> Value {
    target(model_id, json!({"op": "preserve"}))
}

#[tokio::test]
async fn defaults_endpoint_returns_flat_openai_template_without_secrets_or_type() {
    let directory = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let service = service_for(store.clone(), directory.path());
    let router = crate::control::api_router(service.clone());
    let (status, defaults) =
        request(router, "GET", "/__byok-api__/api/models/defaults", None).await;
    assert_eq!(status, StatusCode::OK, "{defaults}");
    assert_eq!(defaults["base_url"], "");
    assert_eq!(defaults["use_full_url"], false);
    assert_eq!(defaults["openai_endpoint"], "/v1/responses");
    assert_eq!(
        defaults["effort_options"],
        json!(["low", "medium", "high", "xhigh", "max"])
    );
    assert_eq!(
        defaults["context_options"],
        json!(["200k", "356k", "800k", "1m"])
    );
    assert_eq!(defaults["custom_headers_enabled"], false);
    assert_eq!(
        defaults["custom_headers"],
        json!({
            "User-Agent": "codex_cli_rs/0.172.0 (external, cli)",
            "originator": "codex_cli_rs"
        })
    );
    assert_eq!(defaults["supports_images"], false);
    assert_eq!(defaults["sort_order"], 0);
    assert_eq!(defaults["group_name"], Value::Null);
    assert_eq!(defaults["tooltip_data"], "");
    assert_eq!(defaults["model_id"], "");
    assert_eq!(defaults["fast_model_id"], "");
    assert_eq!(defaults["default_context"], Value::Null);
    assert_eq!(defaults["default_effort"], Value::Null);
    assert_eq!(defaults["openai_extra_params_enabled"], false);
    assert_eq!(defaults["openai_extra_params"], json!({}));
    assert_eq!(defaults["context_window_tokens"], Value::Null);
    assert_eq!(defaults["max_completion_tokens"], Value::Null);
    assert!(defaults.get("api_key").is_none());
    assert!(defaults.get("display_name").is_none());
    assert!(defaults.get("type").is_none());
    assert!(defaults.get("model_type").is_none());
    service.plugins.shutdown().await.unwrap();
    store.pool().close().await;
}

#[tokio::test]
async fn create_batch_returns_redacted_canonical_models_in_request_order() {
    let directory = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let service = service_for(store.clone(), directory.path());
    let router = crate::control::api_router(service.clone());
    let first = target("model-a", json!({"op": "replace", "value": "secret-a"}));
    let second = target("model-b", json!({"op": "replace", "value": "secret-b"}));
    let (status, created) = request(
        router.clone(),
        "POST",
        "/__byok-api__/api/models",
        Some(json!({"models": [first, second]})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let created = created.as_array().unwrap();
    assert_eq!(created.len(), 2);
    assert!(created[0]["display_name"]
        .as_str()
        .unwrap()
        .contains("model-a"));
    assert!(created[1]["display_name"]
        .as_str()
        .unwrap()
        .contains("model-b"));
    assert_eq!(created[0]["base_url"], "https://api.example.com/v1");
    assert_eq!(created[0]["api_key"], crate::model::REDACTED_SECRET);
    assert_eq!(
        created[0]["custom_headers"]["Authorization"],
        crate::model::REDACTED_SECRET
    );
    assert_eq!(created[0]["custom_headers"]["X-Tenant"], "tenant-a");
    assert_eq!(store.models().await.unwrap().len(), 2);
    service.plugins.shutdown().await.unwrap();
    store.pool().close().await;
}

#[tokio::test]
async fn create_rejects_invalid_targets_and_conflicts_with_structured_errors() {
    let directory = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let service = service_for(store.clone(), directory.path());
    let router = crate::control::api_router(service.clone());

    let (status, error) = request(
        router.clone(),
        "POST",
        "/__byok-api__/api/models",
        Some(json!({"models": []})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["code"], "invalid_argument");

    for invalid in [
        target("model-a", json!({"op": "preserve"})),
        target("model-a", json!({"op": "clear"})),
        target("", json!({"op": "replace", "value": "key"})),
        target("model-a", json!({"op": "replace", "value": "   "})),
    ] {
        let (status, error) = request(
            router.clone(),
            "POST",
            "/__byok-api__/api/models",
            Some(json!({"models": [invalid]})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
        assert_eq!(error["code"], "invalid_argument");
    }

    let mut bad_url = target("model-url", json!({"op": "replace", "value": "key"}));
    bad_url["base_url"] = json!("ftp://example.com/v1");
    let (status, error) = request(
        router.clone(),
        "POST",
        "/__byok-api__/api/models",
        Some(json!({"models": [bad_url]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");

    let mut legacy = target("legacy", json!({"op": "replace", "value": "key"}));
    legacy["type"] = json!("openai");
    let (status, error) = request(
        router.clone(),
        "POST",
        "/__byok-api__/api/models",
        Some(json!({"models": [legacy]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["code"], "invalid_argument");

    let (status, error) = raw_request(
        router.clone(),
        "POST",
        "/__byok-api__/api/models",
        "{not json",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["code"], "invalid_argument");

    let secret = "sk-live-secret-do-not-echo";
    let (status, error) = request(
        router.clone(),
        "POST",
        "/__byok-api__/api/models",
        Some(json!({"models": [{"api_key": secret}]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["code"], "invalid_argument");
    assert!(!error.to_string().contains(secret), "{error}");

    let input = target("model-a", json!({"op": "replace", "value": "secret-a"}));
    let (status, created) = request(
        router.clone(),
        "POST",
        "/__byok-api__/api/models",
        Some(json!({"models": [input.clone()]})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let (status, error) = request(
        router.clone(),
        "POST",
        "/__byok-api__/api/models",
        Some(json!({"models": [input]})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "conflict");
    service.plugins.shutdown().await.unwrap();
    store.pool().close().await;
}

#[tokio::test]
async fn update_batch_resolves_explicit_secret_operations_and_preserves_canonical_url() {
    let directory = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let service = service_for(store.clone(), directory.path());
    let router = crate::control::api_router(service.clone());
    let create_input = target("model-a", json!({"op": "replace", "value": "secret-a"}));
    let (status, created) = request(
        router.clone(),
        "POST",
        "/__byok-api__/api/models",
        Some(json!({"models": [create_input]})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let current_hash = created[0]["model_hash"].as_str().unwrap().to_owned();

    // Preserve succeeds across canonical-equivalent trailing slash / case spellings
    // and allows changing the upstream model_id.
    let mut preserve = preserve_target("model-b");
    preserve["base_url"] = json!("  HTTPS://API.EXAMPLE.COM:443/v1/  ");
    preserve["custom_headers"] = json!({
        "authorization": {"op": "preserve"},
        "X-Tenant": "tenant-b"
    });
    let (status, updated) = request(
        router.clone(),
        "PUT",
        "/__byok-api__/api/models/batch",
        Some(json!({"models": [{"current_hash": current_hash, "input": preserve}]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    let updated = &updated[0];
    assert_ne!(updated["model_hash"], current_hash.as_str());
    assert_eq!(updated["base_url"], "https://api.example.com/v1");
    assert_eq!(updated["model_id"], "model-b");
    assert_eq!(updated["api_key"], crate::model::REDACTED_SECRET);
    assert_eq!(
        updated["custom_headers"]["authorization"],
        crate::model::REDACTED_SECRET
    );
    assert_eq!(updated["custom_headers"]["X-Tenant"], "tenant-b");
    let stored = store
        .model(updated["model_hash"].as_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.api_key, "secret-a");
    assert_eq!(
        stored.custom_headers["authorization"],
        "Bearer literal-token"
    );
    assert!(store.model(&current_hash).await.unwrap().is_none());
    let new_hash = updated["model_hash"].as_str().unwrap().to_owned();

    // A changed canonical base_url cannot preserve the API key.
    let mut changed_url = preserve_target("model-b");
    changed_url["base_url"] = json!("https://other.example.com/v1");
    let (status, error) = request(
        router.clone(),
        "PUT",
        "/__byok-api__/api/models/batch",
        Some(json!({"models": [{"current_hash": new_hash, "input": changed_url}]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["code"], "invalid_argument");

    // Omitted headers clear; literal marker under explicit replace is ordinary.
    let mut replace = target(
        "model-b",
        json!({"op": "replace", "value": crate::model::REDACTED_SECRET}),
    );
    replace["base_url"] = json!("https://api.example.com/v1");
    replace["custom_headers"] = json!({"X-Tenant": crate::model::REDACTED_SECRET});
    replace["custom_headers_enabled"] = json!(true);
    let (status, replaced) = request(
        router.clone(),
        "PUT",
        "/__byok-api__/api/models/batch",
        Some(json!({"models": [{"current_hash": new_hash, "input": replace}]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{replaced}");
    let stored = store
        .model(replaced[0]["model_hash"].as_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.api_key, crate::model::REDACTED_SECRET);
    assert_eq!(
        stored.custom_headers["X-Tenant"],
        crate::model::REDACTED_SECRET
    );
    assert!(stored.custom_headers.get("Authorization").is_none());
    service.plugins.shutdown().await.unwrap();
    store.pool().close().await;
}

#[tokio::test]
async fn update_batch_is_atomic_on_stale_validation_and_conflict() {
    let directory = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let service = service_for(store.clone(), directory.path());
    let router = crate::control::api_router(service.clone());
    let first = target("model-a", json!({"op": "replace", "value": "secret-a"}));
    let mut second = target("model-b", json!({"op": "replace", "value": "secret-b"}));
    second["display_name"] = json!("Second");
    let (status, created) = request(
        router.clone(),
        "POST",
        "/__byok-api__/api/models",
        Some(json!({"models": [first, second]})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let first_hash = created[0]["model_hash"].as_str().unwrap().to_owned();
    let second_hash = created[1]["model_hash"].as_str().unwrap().to_owned();

    let (status, error) = request(
        router.clone(),
        "PUT",
        "/__byok-api__/api/models/batch",
        Some(json!({"models": []})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");

    let mut rename = preserve_target("model-a");
    rename["display_name"] = json!("Renamed");
    let (status, error) = request(
        router.clone(),
        "PUT",
        "/__byok-api__/api/models/batch",
        Some(json!({"models": [
            {"current_hash": first_hash, "input": rename},
            {"current_hash": "missing-hash", "input": preserve_target("model-b")}
        ]})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["code"], "not_found");
    assert_eq!(
        store
            .model(&first_hash)
            .await
            .unwrap()
            .unwrap()
            .display_name,
        "Model model-a"
    );

    // Changing first's identity to match second's existing identity conflicts.
    let colliding = target("model-b", json!({"op": "replace", "value": "secret-b"}));
    let (status, error) = request(
        router.clone(),
        "PUT",
        "/__byok-api__/api/models/batch",
        Some(json!({"models": [
            {"current_hash": first_hash, "input": colliding}
        ]})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "conflict");

    // A later invalid target rolls back the earlier valid edit.
    let mut valid = preserve_target("model-a");
    valid["display_name"] = json!("Should Roll Back");
    let mut invalid = preserve_target("model-b");
    invalid["model_id"] = json!("");
    let (status, error) = request(
        router.clone(),
        "PUT",
        "/__byok-api__/api/models/batch",
        Some(json!({"models": [
            {"current_hash": first_hash, "input": valid},
            {"current_hash": second_hash, "input": invalid}
        ]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(
        store
            .model(&first_hash)
            .await
            .unwrap()
            .unwrap()
            .display_name,
        "Model model-a"
    );
    assert_eq!(
        store
            .model(&second_hash)
            .await
            .unwrap()
            .unwrap()
            .display_name,
        "Second"
    );
    service.plugins.shutdown().await.unwrap();
    store.pool().close().await;
}

#[tokio::test]
async fn duplicate_save_resolves_preserve_from_source_and_never_mutates_source() {
    let directory = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let service = service_for(store.clone(), directory.path());
    let router = crate::control::api_router(service.clone());
    let source_input = target("model-a", json!({"op": "replace", "value": "secret-a"}));
    let (status, created) = request(
        router.clone(),
        "POST",
        "/__byok-api__/api/models",
        Some(json!({"models": [source_input]})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let source_hash = created[0]["model_hash"].as_str().unwrap().to_owned();
    let source_before = store.model(&source_hash).await.unwrap().unwrap();

    let mut duplicate = preserve_target("model-copy");
    duplicate["display_name"] = json!("Copy");
    duplicate["custom_headers"] = json!({
        "Authorization": {"op": "preserve"},
        "X-Tenant": "tenant-copy"
    });
    let (status, copy) = request(
        router.clone(),
        "POST",
        &format!("/__byok-api__/api/models/{source_hash}/duplicate"),
        Some(duplicate.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{copy}");
    assert_ne!(copy["model_hash"], source_hash.as_str());
    assert_eq!(copy["model_id"], "model-copy");
    assert_eq!(copy["api_key"], crate::model::REDACTED_SECRET);
    assert_eq!(
        copy["custom_headers"]["Authorization"],
        crate::model::REDACTED_SECRET
    );
    assert_eq!(copy["custom_headers"]["X-Tenant"], "tenant-copy");
    let target = store
        .model(copy["model_hash"].as_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(target.api_key, "secret-a");
    assert_eq!(
        target.custom_headers["Authorization"],
        "Bearer literal-token"
    );
    let source_after = store.model(&source_hash).await.unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(source_after).unwrap(),
        serde_json::to_value(source_before).unwrap()
    );

    let (status, error) = request(
        router.clone(),
        "POST",
        "/__byok-api__/api/models/missing-hash/duplicate",
        Some(duplicate.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["code"], "not_found");

    let mut empty_id = duplicate.clone();
    empty_id["model_id"] = json!("");
    let (status, error) = request(
        router.clone(),
        "POST",
        &format!("/__byok-api__/api/models/{source_hash}/duplicate"),
        Some(empty_id),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");

    let mut conflict = duplicate;
    conflict["model_id"] = json!("model-a");
    let (status, error) = request(
        router.clone(),
        "POST",
        &format!("/__byok-api__/api/models/{source_hash}/duplicate"),
        Some(conflict),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "conflict");
    assert_eq!(store.models().await.unwrap().len(), 2);
    service.plugins.shutdown().await.unwrap();
    store.pool().close().await;
}

#[tokio::test]
async fn unknown_explicit_header_operations_are_rejected() {
    let directory = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let service = service_for(store.clone(), directory.path());
    let router = crate::control::api_router(service.clone());
    let mut input = target("model-a", json!({"op": "replace", "value": "key"}));
    input["custom_headers"] = json!({"X-Test": {"op": "clear"}});
    let (status, error) = request(
        router,
        "POST",
        "/__byok-api__/api/models",
        Some(json!({"models": [input]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["code"], "invalid_argument");
    service.plugins.shutdown().await.unwrap();
    store.pool().close().await;
}

#[tokio::test]
async fn delete_model_returns_204_resets_commit_and_maps_missing_to_structured_404() {
    let directory = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let service = service_for(store.clone(), directory.path());
    let router = crate::control::api_router(service.clone());
    let input = target("model-a", json!({"op": "replace", "value": "secret-a"}));
    let (status, created) = request(
        router.clone(),
        "POST",
        "/__byok-api__/api/models",
        Some(json!({"models": [input]})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let hash = created[0]["model_hash"].as_str().unwrap().to_owned();
    service
        .catalog()
        .set_commit_settings(crate::store::CommitSettings {
            mode: crate::store::CommitMode::Custom,
            model_id: hash.clone(),
            parameters: crate::model::SelectionParameters {
                context: Some("1m".into()),
                ..Default::default()
            },
            prompt: "Keep prompt".into(),
            prompt_locale: crate::store::CommitPromptLocale::EnUs,
        })
        .await
        .unwrap();

    let (status, body) = request(
        router.clone(),
        "DELETE",
        &format!("/__byok-api__/api/models/{hash}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(body, Value::Null);
    assert!(store.model(&hash).await.unwrap().is_none());
    let settings = store.commit_settings().await.unwrap();
    assert_eq!(settings.mode, crate::store::CommitMode::Direct);
    assert!(settings.model_id.is_empty());
    assert_eq!(settings.parameters, Default::default());
    assert_eq!(settings.prompt, "Keep prompt");
    assert_eq!(
        settings.prompt_locale,
        crate::store::CommitPromptLocale::EnUs
    );

    let (status, error) = request(
        router,
        "DELETE",
        &format!("/__byok-api__/api/models/{hash}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["code"], "not_found");
    service.plugins.shutdown().await.unwrap();
    store.pool().close().await;
}

#[tokio::test]
async fn reorder_returns_redacted_models_in_request_order_and_rejects_stale_sets() {
    let directory = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let service = service_for(store.clone(), directory.path());
    let router = crate::control::api_router(service.clone());
    let first = target("model-a", json!({"op": "replace", "value": "secret-a"}));
    let second = target("model-b", json!({"op": "replace", "value": "secret-b"}));
    let (status, created) = request(
        router.clone(),
        "POST",
        "/__byok-api__/api/models",
        Some(json!({"models": [first, second]})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let first_hash = created[0]["model_hash"].as_str().unwrap().to_owned();
    let second_hash = created[1]["model_hash"].as_str().unwrap().to_owned();

    let (status, reordered) = request(
        router.clone(),
        "PUT",
        "/__byok-api__/api/models/order",
        Some(json!({"model_hashes": [second_hash, first_hash]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reordered}");
    let reordered = reordered.as_array().unwrap();
    assert_eq!(reordered.len(), 2);
    assert_eq!(reordered[0]["model_hash"], second_hash.as_str());
    assert_eq!(reordered[0]["sort_order"], 1);
    assert_eq!(reordered[1]["model_hash"], first_hash.as_str());
    assert_eq!(reordered[1]["sort_order"], 2);
    assert_eq!(reordered[0]["api_key"], crate::model::REDACTED_SECRET);
    assert_eq!(
        reordered[0]["custom_headers"]["Authorization"],
        crate::model::REDACTED_SECRET
    );
    assert_eq!(reordered[0]["custom_headers"]["X-Tenant"], "tenant-a");

    for stale in [
        json!([second_hash]),
        json!([second_hash, second_hash]),
        json!([second_hash, first_hash, "extra"]),
        json!([second_hash, "stale-hash"]),
    ] {
        let (status, error) = request(
            router.clone(),
            "PUT",
            "/__byok-api__/api/models/order",
            Some(json!({"model_hashes": stale})),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{error}");
        assert_eq!(error["code"], "conflict");
    }
    let (status, error) = request(
        router,
        "PUT",
        "/__byok-api__/api/models/order",
        Some(json!({"model_hashes": [], "extra": true})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["code"], "invalid_argument");
    assert_eq!(
        store
            .models()
            .await
            .unwrap()
            .iter()
            .map(|model| model.model_hash.clone())
            .collect::<Vec<_>>(),
        vec![second_hash, first_hash]
    );
    service.plugins.shutdown().await.unwrap();
    store.pool().close().await;
}
