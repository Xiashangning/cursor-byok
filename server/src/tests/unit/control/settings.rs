use super::*;

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn commit_request(router: Router, method: &str, body: Value) -> (StatusCode, Value) {
    let response = router
        .oneshot(
            Request::builder()
                .method(method)
                .uri("/__byok-api__/api/settings/commit")
                .header("authorization", "Bearer test")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn commit_put_builtin_validation_and_direct_round_trip() {
    let root = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let model = crate::control::test_support::create_test_model(&store).await;
    let service = crate::control::test_support::service_for(store.clone(), root.path());
    let router = crate::control::api_router(service.clone());
    let (status, saved) = commit_request(
        router.clone(),
        "PUT",
        json!({
            "mode": "custom", "model_id": format!("  {}  ", model.model_hash),
            "prompt": "  keep prompt  ", "prompt_locale": "en-US",
            "parameters": {"context": "1m", "reasoning": "high"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["mode"], "custom");
    assert_eq!(saved["model_id"], model.model_hash);
    assert_eq!(saved["prompt"], "keep prompt");
    // Bare model identity takes its configured defaults, not unvalidated client parameters.
    assert_eq!(
        saved["parameters"],
        json!({"context": "200k", "reasoning": "medium", "fast": false})
    );
    assert_eq!(saved["prompt_locale"], "en-US");
    let previous = store.commit_settings().await.unwrap();
    for id in ["", "  ", "unknown-model"] {
        let (status, error) = commit_request(
            router.clone(),
            "PUT",
            json!({
                "mode": "custom", "model_id": id, "prompt": "must not persist"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
        assert_eq!(error["code"], "invalid_argument");
        assert_eq!(store.commit_settings().await.unwrap(), previous);
    }
    let mut incomplete = model.clone().into_input();
    incomplete.model_id.clear();
    let incomplete =
        crate::model_catalog::test_support::update_model(&store, &model.model_hash, &incomplete)
            .await;
    assert!(matches!(incomplete, Err(crate::Error::ModelValidation(_))));
    sqlx::query("UPDATE model_configs SET model_id = '' WHERE model_hash = ?")
        .bind(&model.model_hash)
        .execute(store.pool())
        .await
        .unwrap();
    let before = store.commit_settings().await.unwrap();
    let (status, error) = commit_request(
        router.clone(),
        "PUT",
        json!({
            "mode": "custom", "model_id": model.model_hash
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert!(
        error["message"].as_str().unwrap().contains("model ID"),
        "{error}"
    );
    assert_eq!(store.commit_settings().await.unwrap(), before);
    sqlx::query("UPDATE model_configs SET model_id = 'reasoning-model' WHERE model_hash = ?")
        .bind(&model.model_hash)
        .execute(store.pool())
        .await
        .unwrap();
    let (status, direct) = commit_request(
        router.clone(),
        "PUT",
        json!({
            "mode": "direct", "model_id": "stale", "parameters": {"context": "1m"},
            "prompt": " direct prompt "
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{direct}");
    assert_eq!(direct["model_id"], "");
    assert_eq!(direct["parameters"], json!({}));
    assert_eq!(direct["prompt"], "direct prompt");
    let (status, fetched) = commit_request(router, "GET", json!(null)).await;
    assert_eq!(status, StatusCode::OK);
    for field in ["mode", "model_id", "parameters", "prompt", "prompt_locale"] {
        assert_eq!(fetched[field], direct[field]);
    }
    service.plugins.shutdown().await.unwrap();
    store.pool().close().await;
}

#[test]
fn commit_view_exposes_the_two_modes_and_no_public_endpoint() {
    let view = CommitSettingsView::new(
        CommitSettings {
            mode: crate::store::CommitMode::Custom,
            model_id: "1234abcd".into(),
            ..Default::default()
        },
        CommitPromptLocale::EnUs,
    );
    let value = serde_json::to_value(view).unwrap();
    assert_eq!(value["mode"], "custom");
    assert_eq!(value["model_id"], "1234abcd");
    // Commit has no public destination any more, so the view must not carry it.
    assert!(
        value.get("public_url").is_none(),
        "commit view must not advertise a public endpoint: {value}"
    );
}

#[test]
fn commit_default_prompt_locale_comes_from_interface_language() {
    let mut headers = HeaderMap::new();
    headers.insert(header::ACCEPT_LANGUAGE, "zh-CN".parse().unwrap());
    assert_eq!(requested_commit_locale(&headers), CommitPromptLocale::ZhCn);

    headers.insert(header::ACCEPT_LANGUAGE, "en-US".parse().unwrap());
    assert_eq!(requested_commit_locale(&headers), CommitPromptLocale::EnUs);
}

#[test]
fn commit_locale_follows_http_case_and_whitespace_rules() {
    // Language ranges and field parameter names are case-insensitive, and a
    // weight allows optional whitespace after its `;` separator. Each case
    // changes result when the corresponding rule is dropped.
    for (value, expected) in [
        ("ZH-CN;q=0.9, en-US;q=0.5", CommitPromptLocale::ZhCn),
        ("zh-CN;Q=0.5, en-US;q=0.9", CommitPromptLocale::EnUs),
        ("zh-CN; q=0.5, en-US; q=0.9", CommitPromptLocale::EnUs),
    ] {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_LANGUAGE, value.parse().unwrap());
        assert_eq!(requested_commit_locale(&headers), expected, "{value}");
    }
}

#[test]
fn the_default_commit_settings_serialize_as_direct() {
    let value = serde_json::to_value(CommitSettingsView::new(
        CommitSettings::default(),
        CommitPromptLocale::ZhCn,
    ))
    .unwrap();
    assert_eq!(value["mode"], "direct");
    assert_eq!(value["model_id"], "");
    assert_eq!(value["parameters"], serde_json::json!({}));
}
