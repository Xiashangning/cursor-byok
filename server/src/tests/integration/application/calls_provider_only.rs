//! HTTP contract for the provider-only Calls list and detail.
use super::support;

use std::{sync::Arc, time::Duration};

use support::fixtures::temp_store;

use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
    Router,
};
use cursor_server::{
    control::{self, AccessToken},
    model::{NewLlmCall, ProviderType},
    network::NetworkClients,
    plugin::{PluginRegistry, PluginRuntime},
    provider::ProviderRouter,
    store::Store,
};
use serde_json::Value;
use tower::ServiceExt;

const ACCESS_TOKEN: &str = "test-access-token";

async fn setup() -> (tempfile::TempDir, Router, Store) {
    let (directory, store) = temp_store().await;
    let runtime = PluginRuntime::at(directory.path().join("plugins/runtime")).unwrap();
    let plugins = PluginRegistry::at(
        store.clone(),
        runtime.clone(),
        "0.1.0".into(),
        directory.path().to_path_buf(),
    )
    .unwrap();
    let provider = Arc::new(ProviderRouter::new(
        store.clone(),
        plugins.clone(),
        NetworkClients::new(store.clone()),
        Duration::from_secs(5),
        Duration::from_secs(5),
    ));
    let access_token = AccessToken::resolve(&store, Some(ACCESS_TOKEN.into()))
        .await
        .unwrap();
    let control = control::ControlService::at(
        store.clone(),
        provider,
        runtime,
        plugins,
        NetworkClients::new(store.clone()),
        access_token,
        directory.path().to_path_buf(),
    );
    (directory, control::api_router(control), store)
}

fn call(call_id: &str, index: i64) -> NewLlmCall {
    NewLlmCall {
        call_id: call_id.into(),
        invocation_id: "invocation".into(),
        conversation_id: "conversation".into(),
        provider_call_index: index,
        model_hash: Some("plugin:test/provider-model".into()),
        provider_type: ProviderType::Plugin,
        provider_url: "plugin://test".into(),
        request_type: ProviderType::Plugin,
        request_url: "plugin://test".into(),
        model_id: "provider-model".into(),
        display_name: "Provider Model".into(),
        reasoning_effort: None,
        context_window_tokens: None,
        fast: false,
        message_count: 1,
        tool_count: 0,
        detailed: false,
    }
}

async fn get(router: Router, path: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("GET")
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {ACCESS_TOKEN}"))
        .body(Body::empty())
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn calls_list_has_only_provider_invocations() {
    let (_directory, router, store) = setup().await;
    for (call_id, index) in [("call-0", 0_i64), ("call-1", 1)] {
        store.start_llm_call(&call(call_id, index)).await.unwrap();
        store
            .finish_llm_call(call_id, "completed", Some("stop"), 3, None, None)
            .await
            .unwrap();
    }

    let (status, body) = get(router, "/__byok-api__/api/llm-calls").await;
    assert_eq!(status, StatusCode::OK);
    let rows = body.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert!(row.get("call_kind").is_none());
        assert!(row.get("route").is_none());
        assert!(row.get("run_id").is_none());
        assert_eq!(row["invocation_id"], "invocation");
        assert_eq!(row["provider_type"], "plugin");
    }
    let legacy_tables: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'cursor_run_traces'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(legacy_tables, 0);
    store.pool().close().await;
}

#[tokio::test]
async fn call_detail_is_provider_payload_only() {
    let (_directory, router, store) = setup().await;
    store.start_llm_call(&call("call", 0)).await.unwrap();
    store
        .finish_llm_call(
            "call",
            "cancelled",
            Some("cancelled"),
            3,
            Some("cancelled"),
            None,
        )
        .await
        .unwrap();

    let (status, detail) = get(router.clone(), "/__byok-api__/api/llm-calls/call").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["call"]["call_id"], "call");
    assert_eq!(detail["call"]["invocation_id"], "invocation");
    assert!(detail.get("request").is_some());
    assert!(detail.get("response_chunks").is_some());
    assert!(detail.get("cursor_trace").is_none());

    let (missing, body) = get(router, "/__byok-api__/api/llm-calls/cursor:1:request").await;
    assert_eq!(missing, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], "not_found");
    store.pool().close().await;
}
