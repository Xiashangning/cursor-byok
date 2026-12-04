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
    let mut draft = model.clone().into_input();
    draft.model_id.clear();
    let draft = store.update_model(&model.model_hash, &draft).await.unwrap();
    let before = store.commit_settings().await.unwrap();
    let (status, error) = commit_request(
        router.clone(),
        "PUT",
        json!({
            "mode": "custom", "model_id": draft.model_hash
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert!(error["message"].as_str().unwrap().contains("draft"));
    assert_eq!(store.commit_settings().await.unwrap(), before);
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

// The barrier is per ControlService, never global. It stops a real PUT at the
// write boundary while a model mutation completes. No sleep, retry or scheduler
// luck decides which operation owns the write lock first.
async fn commit_save_after_model_change(change: &str) {
    use std::sync::Arc;
    let root = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let model = crate::control::test_support::create_test_model(&store).await;
    let mut service = crate::control::test_support::service_for(store.clone(), root.path());
    service
        .set_commit_settings(CommitSettings {
            mode: CommitMode::Custom,
            model_id: model.model_hash.clone(),
            prompt: "original prompt".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    service.commit_save_barrier = Some(barrier.clone());
    let router = crate::control::api_router(service.clone());
    let save = tokio::spawn(commit_request(
        router,
        "PUT",
        json!({
            "mode": "custom", "model_id": model.model_hash, "prompt": "stale save"
        }),
    ));
    barrier.wait().await;
    if change == "delete" {
        store.delete_model(&model.model_hash).await.unwrap();
    } else {
        let mut input = model.clone().into_input();
        if change == "rename" {
            input.api_key = "replacement-key".into();
        } else {
            input.model_id.clear();
        }
        let changed = store.update_model(&model.model_hash, &input).await.unwrap();
        assert_ne!(changed.model_hash, model.model_hash);
        assert_eq!(
            store.commit_settings().await.unwrap().model_id,
            changed.model_hash
        );
    }
    let after_change = store.commit_settings().await.unwrap();
    if change == "delete" {
        assert_eq!(after_change.mode, CommitMode::Direct);
        assert!(after_change.model_id.is_empty());
    } else {
        assert_eq!(after_change.mode, CommitMode::Custom);
    }
    assert_eq!(after_change.prompt, "original prompt");
    barrier.wait().await;
    let (status, body) = tokio::time::timeout(std::time::Duration::from_secs(10), save)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "stale save must be rejected: {body}"
    );
    assert_eq!(body["code"], "invalid_argument");
    assert_eq!(store.commit_settings().await.unwrap(), after_change);
    assert!(store.model(&model.model_hash).await.unwrap().is_none());
    service.plugins.shutdown().await.unwrap();
    store.pool().close().await;
}

#[tokio::test]
async fn commit_put_interleaved_delete_does_not_restore_deleted_selection() {
    commit_save_after_model_change("delete").await;
}

#[tokio::test]
async fn commit_put_interleaved_identity_update_does_not_restore_old_id() {
    commit_save_after_model_change("rename").await;
}

#[tokio::test]
async fn commit_put_interleaved_draft_update_preserves_unavailable_reference() {
    commit_save_after_model_change("draft").await;
}

#[tokio::test]
async fn commit_put_holds_model_write_lock_from_resolution_through_save() {
    use std::sync::Arc;
    let root = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let model = crate::control::test_support::create_test_model(&store).await;
    let mut service = crate::control::test_support::service_for(store.clone(), root.path());
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    service.commit_resolved_barrier = Some(barrier.clone());
    let router = crate::control::api_router(service.clone());
    let save = tokio::spawn(commit_request(
        router,
        "PUT",
        json!({
            "mode": "custom", "model_id": model.model_hash, "prompt": "saved first"
        }),
    ));
    barrier.wait().await;
    let mut acquire = Box::pin(store.writes.lock());
    let held_during_resolution = futures_util::poll!(acquire.as_mut()).is_pending();
    drop(acquire);
    let mut input = model.clone().into_input();
    input.api_key = "next-key".into();
    let mut update = Box::pin(store.update_model(&model.model_hash, &input));
    let mutation_waited = futures_util::poll!(update.as_mut()).is_pending();
    barrier.wait().await;
    let (response, changed) = tokio::join!(save, update);
    let (status, body) = response.unwrap();
    let changed = changed.unwrap();
    assert!(
        held_during_resolution,
        "validated model snapshot must remain protected until persistence"
    );
    assert!(mutation_waited);
    assert_eq!(status, StatusCode::OK, "{body}");
    let saved = store.commit_settings().await.unwrap();
    assert_eq!(saved.mode, CommitMode::Custom);
    assert_eq!(saved.model_id, changed.model_hash);
    assert_eq!(saved.prompt, "saved first");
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
