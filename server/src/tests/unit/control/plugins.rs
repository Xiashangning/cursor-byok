use std::collections::HashSet;
use std::time::Duration;

use axum::http::StatusCode;
use serde_json::{json, Value};

use super::*;
use crate::control::test_support::{raw_request, request, service_for};
use crate::model::{PluginModelDescriptor, REDACTED_SECRET};
use crate::store::Store;

async fn plugin_service() -> (tempfile::TempDir, Store, ControlService) {
    let root = tempfile::tempdir().unwrap();
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let service = service_for(store.clone(), root.path());
    (root, store, service)
}

async fn seed_model(
    service: &ControlService,
    plugin_id: &str,
    provider_id: &str,
    model_id: &str,
) -> PluginModelDescriptor {
    service
        .plugins
        .seed_catalog_model_for_test(plugin_id, provider_id, model_id, "Plugin Model")
        .await
        .unwrap()
}

fn override_body(id: &str, name: &str) -> Value {
    json!({
        "id": id,
        "displayName": name,
        "tooltip": "",
        "effortOptions": [],
        "contextOptions": [],
        "maxOutputTokens": null,
        "defaultEffort": null,
        "defaultContext": null,
        "fastModelId": "",
        "supportsImages": false,
        "customHeadersEnabled": false,
        "customHeaders": {},
        "extraParamsEnabled": false,
        "extraParams": {}
    })
}

fn override_input(id: &str, name: &str) -> SetModelOverrideInput {
    serde_json::from_value(override_body(id, name)).unwrap()
}

#[tokio::test]
async fn disabled_models_and_accounts_wait_on_held_gate_and_return_sorted_lists() {
    let (_root, store, service) = plugin_service().await;
    let gate = service.plugins.lock_model_writes().await;

    let mut models = Box::pin(set_disabled_models(
        State(service.clone()),
        Json(SetDisabledModelsInput {
            model_ids: vec!["z-model".into(), "a-model".into()],
        }),
    ));
    assert!(
        futures_util::poll!(models.as_mut()).is_pending(),
        "disabled model writes must wait for the shared gate"
    );
    drop(gate);
    let Json(list) = models.await.unwrap();
    assert_eq!(list, vec!["a-model", "z-model"]);
    assert_eq!(
        store.disabled_plugin_models().await.unwrap(),
        HashSet::from(["a-model".into(), "z-model".into()])
    );

    let gate = service.plugins.lock_model_writes().await;
    let mut accounts = Box::pin(set_disabled_accounts(
        State(service.clone()),
        Json(SetDisabledAccountsInput {
            account_ids: vec!["b-account".into(), "a-account".into()],
        }),
    ));
    assert!(
        futures_util::poll!(accounts.as_mut()).is_pending(),
        "disabled account writes must wait for the shared gate"
    );
    drop(gate);
    let Json(list) = accounts.await.unwrap();
    assert_eq!(list, vec!["a-account", "b-account"]);
    assert_eq!(
        store.disabled_plugin_accounts().await.unwrap(),
        HashSet::from(["a-account".into(), "b-account".into()])
    );
    service.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn disabled_write_holds_gate_while_waiting_for_store_write_lock() {
    let (_root, store, service) = plugin_service().await;
    let store_write = store.lock_writes().await;
    let writer = service.clone();
    let task = tokio::spawn(async move {
        set_disabled_models(
            State(writer),
            Json(SetDisabledModelsInput {
                model_ids: vec!["gated".into()],
            }),
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !service.plugins.model_gate_held_for_test() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("disabled write must hold the shared gate while waiting on the store write lock");
    assert!(!store
        .disabled_plugin_models()
        .await
        .unwrap()
        .contains("gated"));
    let mut competing = Box::pin(set_disabled_accounts(
        State(service.clone()),
        Json(SetDisabledAccountsInput {
            account_ids: vec!["competing".into()],
        }),
    ));
    assert!(
        futures_util::poll!(competing.as_mut()).is_pending(),
        "a competing mutation must wait for the shared gate"
    );
    drop(store_write);
    let Json(list) = task.await.unwrap().unwrap();
    assert_eq!(list, vec!["gated"]);
    let Json(competing_accounts) = competing.await.unwrap();
    assert_eq!(competing_accounts, vec!["competing"]);
    service.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn model_override_http_returns_canonical_redacted_descriptor_and_structured_errors() {
    let (_root, store, service) = plugin_service().await;
    let model = seed_model(&service, "dev.override", "provider", "upstream").await;
    let router = crate::control::api_router(service.clone());
    let path = "/__byok-api__/api/plugins/model-overrides";

    let mut body = override_body(&model.id, "Custom");
    body["effortOptions"] = json!(["low", "high"]);
    body["defaultEffort"] = json!("high");
    body["maxOutputTokens"] = json!(4096);
    body["supportsImages"] = json!(true);
    body["customHeadersEnabled"] = json!(true);
    body["customHeaders"] = json!({
        "Authorization": "Bearer live-secret",
        "X-Tenant": "tenant-a",
        "X-Literal": REDACTED_SECRET
    });
    body["extraParamsEnabled"] = json!(true);
    body["extraParams"] = json!({"temperature": 0.2});
    let (status, saved) = request(router.clone(), "PUT", path, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["id"], model.id.as_str());
    assert_eq!(saved["displayName"], "Custom");
    assert_eq!(saved["effortOptions"], json!(["low", "high"]));
    assert_eq!(saved["defaultEffort"], "high");
    assert_eq!(saved["maxOutputTokens"], 4096);
    assert_eq!(saved["images"], true);
    assert_eq!(saved["enabled"], true);
    assert_eq!(saved["defaultHeaders"]["originator"], "codex_cli_rs");
    assert_eq!(saved["customHeaders"]["Authorization"], REDACTED_SECRET);
    assert_eq!(saved["customHeaders"]["X-Tenant"], "tenant-a");
    assert_eq!(saved["customHeaders"]["X-Literal"], REDACTED_SECRET);
    assert_eq!(saved["extraParams"], json!({"temperature": 0.2}));
    assert!(!saved.to_string().contains("Bearer live-secret"), "{saved}");
    let stored = store.plugin_model_overrides().await.unwrap();
    let stored_headers = stored[&model.id].custom_headers.as_ref().unwrap();
    assert_eq!(stored_headers["Authorization"], "Bearer live-secret");
    assert_eq!(stored_headers["X-Literal"], REDACTED_SECRET);

    // Untouched stored headers preserve; literal values replace; omitted headers clear.
    let mut preserve = override_body(&model.id, "Kept");
    preserve["customHeadersEnabled"] = json!(true);
    preserve["customHeaders"] = json!({
        "authorization": {"op": "preserve"},
        "X-Tenant": "tenant-b",
        "X-Marker": REDACTED_SECRET
    });
    let (status, saved) = request(router.clone(), "PUT", path, Some(preserve)).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["customHeaders"]["authorization"], REDACTED_SECRET);
    assert_eq!(saved["customHeaders"]["X-Tenant"], "tenant-b");
    assert_eq!(saved["customHeaders"]["X-Marker"], REDACTED_SECRET);
    let stored = store.plugin_model_overrides().await.unwrap();
    let stored_headers = stored[&model.id].custom_headers.as_ref().unwrap();
    assert_eq!(stored_headers.len(), 3);
    assert_eq!(stored_headers["authorization"], "Bearer live-secret");
    assert!(!stored_headers.contains_key("Authorization"));

    // A literal marker under replace is ordinary input for a sensitive name.
    let mut literal = override_body(&model.id, "Literal");
    literal["customHeadersEnabled"] = json!(true);
    literal["customHeaders"] = json!({"Authorization": REDACTED_SECRET});
    let (status, saved) = request(router.clone(), "PUT", path, Some(literal)).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["customHeaders"]["Authorization"], REDACTED_SECRET);
    assert_eq!(
        store.plugin_model_overrides().await.unwrap()[&model.id]
            .custom_headers
            .as_ref()
            .unwrap()["Authorization"],
        REDACTED_SECRET
    );

    // Omitting a header clears it; preserving the cleared header is rejected.
    let clear = override_body(&model.id, "Cleared");
    let (status, saved) = request(router.clone(), "PUT", path, Some(clear.clone())).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["customHeaders"], json!({}));
    assert_eq!(
        store.plugin_model_overrides().await.unwrap()[&model.id].custom_headers,
        None
    );
    let mut missing = override_body(&model.id, "Missing");
    missing["customHeaders"] = json!({"Authorization": {"op": "preserve"}});
    let (status, error) = request(router.clone(), "PUT", path, Some(missing)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["code"], "invalid_argument");
    assert!(error["message"]
        .as_str()
        .unwrap()
        .contains("not stored on the plugin model override"));
    assert_eq!(
        store.plugin_model_overrides().await.unwrap()[&model.id]
            .display_name
            .as_deref(),
        Some("Cleared"),
        "a rejected save leaves the prior override intact"
    );

    let mut bad_header = override_body(&model.id, "BadHeader");
    bad_header["customHeaders"] = json!({"Bad Header": "value"});
    let mut bad_params = override_body(&model.id, "BadParams");
    bad_params["extraParams"] = json!([]);
    let mut legacy = override_body(&model.id, "Legacy");
    legacy["legacyField"] = json!(true);
    for invalid in [bad_header, bad_params, legacy] {
        let (status, error) = request(router.clone(), "PUT", path, Some(invalid)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
        assert_eq!(error["code"], "invalid_argument", "{error}");
        assert!(error["message"].as_str().is_some(), "{error}");
    }
    let (status, error) = raw_request(router.clone(), "PUT", path, "{\"id\":").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["code"], "invalid_argument", "{error}");

    let unknown = override_body("000000", "Unknown");
    let (status, error) = request(router.clone(), "PUT", path, Some(unknown)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["code"], "not_found");

    let _ = set_disabled_models(
        State(service.clone()),
        Json(SetDisabledModelsInput {
            model_ids: vec![model.id.clone()],
        }),
    )
    .await
    .unwrap();
    let (status, reset) = request(
        router.clone(),
        "PUT",
        path,
        Some(override_body(&model.id, "")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reset}");
    assert_eq!(reset["displayName"], "Plugin Model");
    assert_eq!(reset["enabled"], false);
    assert_eq!(reset["customHeaders"], json!({}));
    assert_eq!(
        reset["effortOptions"],
        json!(["low", "medium", "high", "xhigh", "max"])
    );
    assert_eq!(
        reset["contextOptions"],
        json!(["200k", "356k", "800k", "1m"])
    );
    let stored = store.plugin_model_overrides().await.unwrap();
    let reset_override = &stored[&model.id];
    assert_eq!(reset_override.display_name, None);
    assert_eq!(reset_override.effort_options, None);
    assert_eq!(reset_override.context_options, None);
    assert_eq!(reset_override.custom_headers, None);
    assert_eq!(reset_override.extra_params, None);
    assert_eq!(
        reset_override.supports_images,
        Some(false),
        "an explicit false image capability remains a meaningful override"
    );
    service.plugins.shutdown().await.unwrap();
}

#[tokio::test]
async fn model_override_write_waits_on_held_gate() {
    let (_root, store, service) = plugin_service().await;
    let model = seed_model(&service, "dev.override", "provider", "upstream").await;
    let gate = service.plugins.lock_model_writes().await;
    let payload =
        Ok::<_, axum::extract::rejection::JsonRejection>(Json(override_input(&model.id, "Custom")));
    let mut save = Box::pin(set_model_override(State(service.clone()), payload));
    assert!(
        futures_util::poll!(save.as_mut()).is_pending(),
        "override saves must wait for the shared gate"
    );
    drop(gate);
    let Json(saved) = save.await.unwrap();
    assert_eq!(saved.display_name, "Custom");
    assert_eq!(saved.default_headers["originator"], "codex_cli_rs");
    assert_eq!(
        store
            .plugin_model_overrides()
            .await
            .unwrap()
            .get(&model.id)
            .and_then(|over| over.display_name.as_deref()),
        Some("Custom")
    );
    service.plugins.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_overrides_keep_both_models() {
    for _ in 0..20 {
        let (_root, store, service) = plugin_service().await;
        let first = seed_model(&service, "dev.first", "provider", "model-a").await;
        let second = seed_model(&service, "dev.second", "provider", "model-b").await;
        let first_task = tokio::spawn(set_model_override(
            State(service.clone()),
            Ok(Json(override_input(&first.id, "first"))),
        ));
        let second_task = tokio::spawn(set_model_override(
            State(service.clone()),
            Ok(Json(override_input(&second.id, "second"))),
        ));
        let Json(saved_first) = first_task.await.unwrap().unwrap();
        let Json(saved_second) = second_task.await.unwrap().unwrap();
        assert_eq!(saved_first.display_name, "first");
        assert_eq!(saved_second.display_name, "second");
        let overrides = store.plugin_model_overrides().await.unwrap();
        assert_eq!(
            overrides
                .get(&first.id)
                .and_then(|over| over.display_name.as_deref()),
            Some("first"),
            "the first model's override was lost: {overrides:?}"
        );
        assert_eq!(
            overrides
                .get(&second.id)
                .and_then(|over| over.display_name.as_deref()),
            Some("second"),
            "the second model's override was lost: {overrides:?}"
        );
        service.plugins.shutdown().await.unwrap();
    }
}
