//! Verifies the local WriteGitCommitMessage engine end to end on the wire.
use super::support;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use support::{fake_provider::FakeProvider, fixtures::temp_store};

use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
};
use cursor_server::{
    api::cursor,
    cursor::{
        protocol::{connect, proto::localmock::aiserver::v1 as ai},
        transport::TransportRegistry,
    },
    model::{
        ContentPart, ModelConfigInput, ModelInvocation, ModelRequest, ModelSpec, ModelType,
        ProjectedContent, PromptSpec, OPENAI_CHAT_ENDPOINT,
    },
    network::NetworkClients,
    plugin::{
        InstallPluginResponse, PluginModelDescriptor, PluginRegistry, PluginRuntime,
        PluginRuntimeState,
    },
    provider::{FinishReason, ModelEvent, Provider, ProviderRouter},
    store::{
        CommitMode, CommitPromptLocale, CommitSettings, PluginModelOverride, TabMode, TabSettings,
        DEFAULT_COMMIT_PROMPT_ZH_CN,
    },
};
use futures_util::StreamExt;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

async fn commit_router(
    store: cursor_server::store::Store,
    provider: FakeProvider,
    data_root: &std::path::Path,
) -> (axum::Router, TransportRegistry) {
    let clients = NetworkClients::new(store.clone());
    let registry = TransportRegistry::test_new(store, Arc::new(provider));
    let proxy = cursor::proxy::CursorProxy::for_test(clients, "http://127.0.0.1:1".into());
    let knowledge = cursor_server::cursor::services::knowledge::KnowledgeService::with_root(
        data_root.join("rules"),
    )
    .unwrap();
    (
        cursor::router_with_proxy(registry.clone(), proxy, knowledge),
        registry,
    )
}

fn model_input(model_id: &str) -> ModelConfigInput {
    ModelConfigInput {
        sort_order: 1,
        display_name: "Qwen Flash".into(),
        group_name: None,
        model_type: ModelType::OpenAi,
        base_url: "https://example.com/v1".into(),
        use_full_url: false,
        api_key: "test-key".into(),
        tooltip_data: "模型介绍".into(),
        model_id: model_id.into(),
        fast_model_id: String::new(),
        default_context: Some("200k".into()),
        default_effort: Some("low".into()),
        effort_options: vec!["low".into()],
        context_options: vec!["200k".into()],
        openai_endpoint: OPENAI_CHAT_ENDPOINT.into(),
        openai_extra_params_enabled: false,
        openai_extra_params: serde_json::json!({}),
        custom_headers_enabled: false,
        custom_headers: serde_json::json!({}),
        anthropic_extra_params_enabled: false,
        anthropic_extra_params: serde_json::json!({}),
        context_window_tokens: None,
        max_completion_tokens: None,
        anthropic_max_tokens: None,
        thinking_budget_tokens: None,
        supports_images: false,
    }
}

async fn post_commit_message(
    router: axum::Router,
    request: ai::WriteGitCommitMessageRequest,
) -> axum::response::Response {
    let body = connect::encode_message(&request).unwrap();
    router
        .oneshot(
            Request::post("/aiserver.v1.AiService/WriteGitCommitMessage")
                .header(header::CONTENT_TYPE, "application/proto")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap()
}

fn diff_request(diff: &str) -> ai::WriteGitCommitMessageRequest {
    ai::WriteGitCommitMessageRequest {
        diffs: vec![diff.into()],
        previous_commit_messages: vec!["feat: 上一次提交".into()],
        explicit_context: None,
        credentials: None,
    }
}

async fn capture_server(
    label: &'static str,
) -> (
    String,
    tokio::sync::mpsc::Receiver<(axum::http::HeaderMap, axum::body::Bytes)>,
    tokio_util::sync::CancellationToken,
    tokio::task::JoinHandle<()>,
) {
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    let (capture, receiver) = mpsc::channel(2);
    let app = axum::Router::new().route(
        "/aiserver.v1.AiService/WriteGitCommitMessage",
        axum::routing::post(move |request: Request<Body>| {
            let capture = capture.clone();
            async move {
                let (parts, body) = request.into_parts();
                let body = to_bytes(body, 64 * 1024).await.unwrap();
                capture.send((parts.headers, body)).await.unwrap();
                label
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let cancellation = CancellationToken::new();
    let stop = cancellation.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(stop.cancelled_owned())
            .await
            .unwrap();
    });
    (format!("http://{address}"), receiver, cancellation, server)
}

#[tokio::test]
async fn direct_commit_uses_cursor_upstream_even_when_tab_has_a_custom_destination() {
    let (official, mut official_requests, official_stop, official_server) =
        capture_server("official").await;
    let (tab, mut tab_requests, tab_stop, tab_server) = capture_server("tab").await;
    let (directory, store) = temp_store().await;
    store
        .set_tab_settings(cursor_server::store::TabSettings {
            mode: cursor_server::store::TabMode::Custom,
            address: tab,
        })
        .await
        .unwrap();
    let clients = NetworkClients::new(store.clone());
    let registry = TransportRegistry::test_new(store, Arc::new(FakeProvider::default()));
    let proxy = cursor::proxy::CursorProxy::for_test(clients, official);
    let knowledge = cursor_server::cursor::services::knowledge::KnowledgeService::with_root(
        directory.path().join("rules"),
    )
    .unwrap();
    let router = cursor::router_with_proxy(registry.clone(), proxy, knowledge);
    let request = diff_request("staged-private-diff");
    let body = connect::encode_message(&request).unwrap();
    let response = router
        .oneshot(
            Request::post("/aiserver.v1.AiService/WriteGitCommitMessage")
                .header(header::CONTENT_TYPE, "application/proto")
                .header(header::AUTHORIZATION, "Bearer authorized-cursor-credential")
                .body(Body::from(body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(response.into_body(), 64 * 1024).await.unwrap(),
        "official"
    );
    let (headers, captured) = official_requests
        .try_recv()
        .expect("the exact Commit RPC reached Cursor upstream");
    assert_eq!(captured, body);
    assert_eq!(
        headers[header::AUTHORIZATION],
        "Bearer authorized-cursor-credential"
    );
    assert!(
        tab_requests.try_recv().is_err(),
        "TAB must receive neither staged bytes nor credentials"
    );
    official_stop.cancel();
    tab_stop.cancel();
    official_server.await.unwrap();
    tab_server.await.unwrap();
    registry.shutdown().await.unwrap();
    registry.store().pool().close().await;
}

/// A stored `public` row is not migrated: saving it is refused, so an old
/// configuration surfaces as an error instead of silently routing somewhere the
/// user did not choose.
#[tokio::test]
async fn a_removed_commit_destination_is_rejected_instead_of_migrated() {
    let (directory, store) = temp_store().await;
    let saved = store
        .set_commit_settings(CommitSettings {
            mode: cursor_server::store::CommitMode::Custom,
            model_id: "  ".into(),
            ..Default::default()
        })
        .await;
    assert!(
        saved.is_err(),
        "a custom destination without a model must be refused"
    );
    assert!(
        store.commit_settings().await.unwrap().is_direct(),
        "the refusal must leave the previous destination untouched"
    );
    // The removed wire value no longer deserializes at all.
    assert!(
        serde_json::from_str::<CommitSettings>(r#"{"mode":"public"}"#).is_err(),
        "the removed public destination must not be accepted"
    );
    assert!(
        serde_json::from_str::<CommitSettings>(r#"{"mode":"third_party"}"#).is_err(),
        "the removed third_party destination must not be accepted"
    );
    let _ = directory;
    store.pool().close().await;
}

#[tokio::test]
async fn third_party_commit_reaches_only_the_selected_model_endpoint() {
    async fn model_server() -> (
        String,
        tokio::sync::mpsc::Receiver<(axum::http::HeaderMap, serde_json::Value)>,
        tokio_util::sync::CancellationToken,
        tokio::task::JoinHandle<()>,
    ) {
        use tokio::sync::mpsc;
        use tokio_util::sync::CancellationToken;

        let (capture, receiver) = mpsc::channel(2);
        let app = axum::Router::new().route(
            "/v1/chat/completions",
            axum::routing::post(move |request: Request<Body>| {
                let capture = capture.clone();
                async move {
                    let (parts, body) = request.into_parts();
                    let body = to_bytes(body, 64 * 1024).await.unwrap();
                    capture
                        .send((parts.headers, serde_json::from_slice(&body).unwrap()))
                        .await
                        .unwrap();
                    (
                        [("content-type", "text/event-stream")],
                        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"feat: external model\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let cancellation = CancellationToken::new();
        let stop = cancellation.clone();
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(stop.cancelled_owned())
                .await
                .unwrap();
        });
        (format!("http://{address}"), receiver, cancellation, server)
    }

    let (official, mut official_requests, official_stop, official_server) =
        capture_server("official").await;
    let (tab, mut tab_requests, tab_stop, tab_server) = capture_server("tab").await;
    let (model_url, mut model_requests, model_stop, model_server) = model_server().await;

    let (directory, store) = temp_store().await;
    store
        .set_tab_settings(cursor_server::store::TabSettings {
            mode: cursor_server::store::TabMode::Custom,
            address: tab,
        })
        .await
        .unwrap();
    let mut input = model_input("qwen/commit-external");
    input.base_url = format!("{model_url}/v1/chat/completions");
    input.use_full_url = true;
    input.api_key = "third-party-key".into();
    let model = store.create_model(&input).await.unwrap();
    store
        .set_commit_settings(CommitSettings {
            mode: cursor_server::store::CommitMode::Custom,
            model_id: model.model_hash.clone(),
            ..Default::default()
        })
        .await
        .unwrap();

    let clients = NetworkClients::new(store.clone());
    let plugins = PluginRegistry::at(
        store.clone(),
        PluginRuntime::at(directory.path().join("plugins/runtime")).unwrap(),
        "1.0.0".into(),
        directory.path().to_path_buf(),
    )
    .unwrap();
    let provider = Arc::new(ProviderRouter::new(
        store.clone(),
        plugins.clone(),
        clients.clone(),
        Duration::from_secs(5),
        Duration::from_secs(5),
    ));
    let registry =
        TransportRegistry::test_new_with_plugins(store.clone(), Some(plugins.clone()), provider);
    let proxy = cursor::proxy::CursorProxy::for_test(clients, official);
    let knowledge = cursor_server::cursor::services::knowledge::KnowledgeService::with_root(
        directory.path().join("rules"),
    )
    .unwrap();
    let router = cursor::router_with_proxy(registry.clone(), proxy, knowledge);
    let body = connect::encode_message(&diff_request("staged-third-party-diff")).unwrap();
    let response = router
        .oneshot(
            Request::post("/aiserver.v1.AiService/WriteGitCommitMessage")
                .header(header::CONTENT_TYPE, "application/proto")
                .header(header::AUTHORIZATION, "Bearer cursor-only-credential")
                .body(Body::from(body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let decoded: ai::WriteGitCommitMessageResponse = prost::Message::decode(&body[..]).unwrap();
    assert_eq!(decoded.commit_message, "feat: external model");

    let (headers, captured) = model_requests
        .try_recv()
        .expect("third-party mode must reach the configured model endpoint");
    assert_eq!(headers[header::AUTHORIZATION], "Bearer third-party-key");
    assert_eq!(captured["model"], "qwen/commit-external");
    assert!(
        captured.to_string().contains("staged-third-party-diff"),
        "the staged diff must reach the selected endpoint: {captured}"
    );
    assert!(
        official_requests.try_recv().is_err(),
        "third-party mode must not also call Cursor upstream"
    );
    assert!(
        tab_requests.try_recv().is_err(),
        "TAB settings must not receive third-party traffic"
    );

    official_stop.cancel();
    model_stop.cancel();
    tab_stop.cancel();
    official_server.await.unwrap();
    model_server.await.unwrap();
    tab_server.await.unwrap();
    registry.shutdown().await.unwrap();
    store.pool().close().await;
}

#[tokio::test]
async fn commit_message_is_generated_through_configured_model() {
    let (_directory, store) = temp_store().await;
    let created = store
        .create_model(&model_input("qwen/qwen3-flash"))
        .await
        .unwrap();
    store
        .set_commit_settings(CommitSettings {
            mode: cursor_server::store::CommitMode::Custom,
            parameters: Default::default(),
            model_id: created.model_hash.clone(),
            prompt: String::new(),
            prompt_locale: CommitPromptLocale::ZhCn,
        })
        .await
        .unwrap();
    let provider = FakeProvider::default();
    provider.push(vec![
        ModelEvent::TextStart,
        ModelEvent::TextDelta("```\nCommit message: feat: 新增提交引擎\n```".into()),
        ModelEvent::TextEnd,
        ModelEvent::Done(FinishReason::Stop),
    ]);
    let (router, registry) = commit_router(store, provider.clone(), _directory.path()).await;

    let response = post_commit_message(router, diff_request("diff --git a/engine.rs")).await;

    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let decoded: ai::WriteGitCommitMessageResponse = prost::Message::decode(&body[..]).unwrap();
    assert_eq!(decoded.commit_message, "feat: 新增提交引擎");

    let requests = provider.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].prompt.instructions,
        DEFAULT_COMMIT_PROMPT_ZH_CN.trim()
    );
    let ProjectedContent::Parts(parts) = &requests[0].history[0].content else {
        panic!("expected user text parts");
    };
    let ContentPart::Text { text } = &parts[0] else {
        panic!("expected text part");
    };
    assert!(text.contains("diff --git a/engine.rs"));
    assert!(text.contains("- feat: 上一次提交"));
    registry.shutdown().await.unwrap();
    registry.store().pool().close().await;
}

#[tokio::test]
async fn custom_prompt_and_model_from_commit_settings_are_used() {
    let (_directory, store) = temp_store().await;
    let created = store
        .create_model(&model_input("qwen/qwen3-coder"))
        .await
        .unwrap();
    store
        .set_commit_settings(CommitSettings {
            mode: cursor_server::store::CommitMode::Custom,
            parameters: Default::default(),
            model_id: created.model_hash,
            prompt: "自定义提交提示词".into(),
            prompt_locale: CommitPromptLocale::ZhCn,
        })
        .await
        .unwrap();
    let provider = FakeProvider::default();
    provider.push(vec![
        ModelEvent::TextDelta("chore: 清理旧代码".into()),
        ModelEvent::Done(FinishReason::Stop),
    ]);
    let (router, registry) = commit_router(store, provider.clone(), _directory.path()).await;

    let response = post_commit_message(router, diff_request("diff --git a/old.rs")).await;

    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let decoded: ai::WriteGitCommitMessageResponse = prost::Message::decode(&body[..]).unwrap();
    assert_eq!(decoded.commit_message, "chore: 清理旧代码");
    assert_eq!(
        provider.requests()[0].prompt.instructions,
        "自定义提交提示词"
    );
    registry.shutdown().await.unwrap();
    registry.store().pool().close().await;
}

#[tokio::test]
async fn deleting_selected_commit_model_routes_the_next_request_to_cursor_upstream() {
    use tokio_util::sync::CancellationToken;

    let (capture, mut received) = tokio::sync::mpsc::channel(1);
    let upstream = axum::Router::new().route(
        "/aiserver.v1.AiService/WriteGitCommitMessage",
        axum::routing::post(move |request: Request<Body>| {
            let capture = capture.clone();
            async move {
                let (parts, body) = request.into_parts();
                let body = to_bytes(body, 64 * 1024).await.unwrap();
                capture.send((parts.headers, body)).await.unwrap();
                "cursor-after-delete"
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let cancellation = CancellationToken::new();
    let stop = cancellation.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, upstream)
            .with_graceful_shutdown(stop.cancelled_owned())
            .await
            .unwrap();
    });
    let (directory, store) = temp_store().await;
    let model = store
        .create_model(&model_input("deleted-model"))
        .await
        .unwrap();
    store
        .set_commit_settings(CommitSettings {
            mode: cursor_server::store::CommitMode::Custom,
            model_id: model.model_hash.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
    store
        .set_tab_settings(cursor_server::store::TabSettings {
            mode: cursor_server::store::TabMode::Custom,
            address: "http://127.0.0.1:1".into(),
        })
        .await
        .unwrap();
    store.delete_model(&model.model_hash).await.unwrap();
    assert!(store.commit_settings().await.unwrap().is_direct());
    let clients = NetworkClients::new(store.clone());
    let provider = FakeProvider::default();
    let registry = TransportRegistry::test_new(store, Arc::new(provider.clone()));
    let proxy = cursor::proxy::CursorProxy::for_test(clients, format!("http://{address}"));
    let knowledge = cursor_server::cursor::services::knowledge::KnowledgeService::with_root(
        directory.path().join("rules"),
    )
    .unwrap();
    let router = cursor::router_with_proxy(registry.clone(), proxy, knowledge);
    let body = connect::encode_message(&diff_request("private-diff-after-delete")).unwrap();
    let response = router
        .oneshot(
            Request::post("/aiserver.v1.AiService/WriteGitCommitMessage")
                .header(header::CONTENT_TYPE, "application/proto")
                .header(header::AUTHORIZATION, "Bearer cursor-after-delete")
                .body(Body::from(body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(response.into_body(), 64 * 1024).await.unwrap(),
        "cursor-after-delete"
    );
    let (headers, captured) = received.try_recv().expect("Cursor received the Commit RPC");
    assert_eq!(captured, body);
    assert_eq!(headers[header::AUTHORIZATION], "Bearer cursor-after-delete");
    assert!(
        provider.requests().is_empty(),
        "no local model request after deletion"
    );
    cancellation.cancel();
    server.await.unwrap();
    registry.shutdown().await.unwrap();
    registry.store().pool().close().await;
}

#[tokio::test]
async fn commit_message_errors_map_to_status_and_payload() {
    for (case, configured_model, events, request, status, expected) in [
        (
            "empty diffs",
            true,
            vec![],
            ai::WriteGitCommitMessageRequest::default(),
            StatusCode::BAD_REQUEST,
            "diffs are required",
        ),
        (
            "tool call",
            true,
            vec![ModelEvent::ToolCallStart {
                index: 0,
                call_id: "call-1".into(),
                name: "shell".into(),
            }],
            diff_request("diff --git a/x.rs"),
            StatusCode::BAD_GATEWAY,
            "must not invoke tools",
        ),
        (
            "missing model",
            false,
            vec![],
            diff_request("diff --git a/x.rs"),
            StatusCode::BAD_REQUEST,
            "not configured",
        ),
    ] {
        let (_directory, store) = temp_store().await;
        let model_id = store
            .create_model(&model_input("qwen/qwen3-flash"))
            .await
            .unwrap()
            .model_hash;
        store
            .set_commit_settings(CommitSettings {
                mode: cursor_server::store::CommitMode::Custom,
                parameters: Default::default(),
                model_id: model_id.clone(),
                prompt: String::new(),
                prompt_locale: CommitPromptLocale::ZhCn,
            })
            .await
            .unwrap();
        if !configured_model {
            // A dangling selection is corrupt state, not normal model deletion:
            // the supported delete API now restores Cursor's default direct path.
            sqlx::query("DELETE FROM model_configs WHERE model_hash = ?")
                .bind(&model_id)
                .execute(store.pool())
                .await
                .unwrap();
        }
        let provider = FakeProvider::default();
        if !events.is_empty() {
            provider.push(events);
        }
        let (router, registry) = commit_router(store, provider, _directory.path()).await;
        let response = post_commit_message(router, request).await;
        assert_eq!(response.status(), status, "{case}");
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        let text = std::str::from_utf8(&body).unwrap();
        assert!(text.contains(expected), "{case}: {text}");
        registry.shutdown().await.unwrap();
        registry.store().pool().close().await;
    }
}

/// Captures any method/path so a built-in bystander destination cannot hide a
/// misroute behind a 404. Existing helpers only capture the Commit RPC path.
async fn capture_any(
    label: &'static str,
) -> (
    String,
    tokio::sync::mpsc::Receiver<(String, axum::http::HeaderMap, axum::body::Bytes)>,
    tokio_util::sync::CancellationToken,
    tokio::task::JoinHandle<()>,
) {
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    let (capture, receiver) = mpsc::channel(2);
    let app = axum::Router::new().fallback(move |request: Request<Body>| {
        let capture = capture.clone();
        async move {
            let (parts, body) = request.into_parts();
            let body = to_bytes(body, 64 * 1024).await.unwrap();
            capture
                .send((parts.uri.path().to_owned(), parts.headers, body))
                .await
                .unwrap();
            label
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let cancellation = CancellationToken::new();
    let stop = cancellation.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(stop.cancelled_owned())
            .await
            .unwrap();
    });
    (format!("http://{address}"), receiver, cancellation, server)
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .map(|directory| directory.join(name))
            .find(|candidate| candidate.is_file())
    })
}

/// Deno is a declared precondition for the four plugin tests below. The runtime
/// is pinned by `server/deno-runtime.json`; `BYOK_DENO` or `deno` on `PATH` must
/// supply exactly that version. Commit-model *routing* is covered by the
/// non-Deno tests in this file, so only real plugin execution needs the binary.
fn host_deno() -> PathBuf {
    let path = if let Some(value) = std::env::var_os("BYOK_DENO") {
        let path = PathBuf::from(value);
        if path.is_file() {
            path
        } else if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
            find_on_path(name).unwrap_or_else(|| {
                panic!(
                    "BYOK_DENO does not point to a Deno executable: {}",
                    path.display()
                )
            })
        } else {
            panic!(
                "BYOK_DENO does not point to a Deno executable: {}",
                path.display()
            );
        }
    } else {
        find_on_path("deno").unwrap_or_else(|| {
            panic!(
                "plugin tests execute a real Deno provider plugin: install Deno {} or set BYOK_DENO",
                cursor_server::deno::version()
            )
        })
    };
    let version = std::process::Command::new(&path)
        .arg("--version")
        .output()
        .unwrap_or_else(|error| panic!("cannot run {}: {error}", path.display()));
    let stdout = String::from_utf8_lossy(&version.stdout);
    let reported = stdout
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("deno "))
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or_else(|| panic!("unexpected `deno --version` output: {stdout}"));
    assert_eq!(
        reported,
        cursor_server::deno::version(),
        "the plugin runtime is pinned by server/deno-runtime.json; {} reports {reported}",
        path.display()
    );
    path
}

/// Places the host Deno where the production installer would put it and lets
/// `PluginRuntime` validate it. The plugin data, runtime and SDK all stay under
/// the test's temporary data directory.
async fn ready_plugin_runtime(data_root: &Path) -> PluginRuntime {
    let asset = cursor_server::deno::RuntimeAsset::current()
        .expect("integration tests run on a supported platform");
    let runtime_root = data_root.join("plugins/runtime");
    let executable = runtime_root
        .join("deno")
        .join(format!("v{}", cursor_server::deno::version()))
        .join(asset.target)
        .join(asset.executable_name());
    std::fs::create_dir_all(
        executable
            .parent()
            .expect("runtime executable has a parent directory"),
    )
    .unwrap();
    std::fs::copy(host_deno(), &executable).expect("copy the host Deno into the runtime layout");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let runtime = PluginRuntime::at(runtime_root).unwrap();
    for _ in 0..1200 {
        let status = runtime.status();
        match status.state {
            PluginRuntimeState::Ready => return runtime,
            PluginRuntimeState::Failed => panic!(
                "plugin runtime validation failed: {}",
                status.error.unwrap_or_default()
            ),
            _ => tokio::time::sleep(Duration::from_millis(25)).await,
        }
    }
    panic!(
        "plugin runtime did not become ready: {:?}",
        runtime.status()
    );
}

/// Installs the fixture through the public user-install path, which also runs
/// the real model sync worker.
async fn install_commit_plugin(plugins: &PluginRegistry) -> PluginModelDescriptor {
    let source = tempfile::tempdir().unwrap();
    std::fs::write(
        source.path().join("plugin.json"),
        r#"{"apiVersion":1,"id":"dev.commit-provider","name":"Commit Provider","version":"1.0.0","icon":"icon.svg","entry":"main.ts"}"#,
    )
    .unwrap();
    std::fs::write(
        source.path().join("icon.svg"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
    )
    .unwrap();
    std::fs::write(
        source.path().join("main.ts"),
        include_str!("../../fixtures/commit_provider.ts"),
    )
    .unwrap();
    match plugins.install_plugin(source.path(), false).await.unwrap() {
        InstallPluginResponse::Installed {
            model_sync_error, ..
        } => assert!(
            model_sync_error.is_none(),
            "plugin model sync failed: {model_sync_error:?}"
        ),
        other => panic!("expected a new plugin install, got {other:?}"),
    }
    let mut models = plugins.configured_models().await.unwrap();
    assert_eq!(models.len(), 1, "the fixture publishes exactly one model");
    models.remove(0)
}

struct PluginCommit {
    _directory: tempfile::TempDir,
    store: cursor_server::store::Store,
    plugins: PluginRegistry,
    registry: TransportRegistry,
    router: axum::Router,
    model: PluginModelDescriptor,
}

impl PluginCommit {
    async fn start(official: String, tab: String, builtin: String) -> Self {
        let (directory, store) = temp_store().await;
        store
            .set_tab_settings(TabSettings {
                mode: TabMode::Custom,
                address: tab,
            })
            .await
            .unwrap();
        // A built-in model whose endpoint is captured: if custom routing fell
        // back to a built-in destination, this server would record the call.
        let mut input = model_input("qwen/builtin-bystander");
        input.base_url = format!("{builtin}/v1/chat/completions");
        input.use_full_url = true;
        store.create_model(&input).await.unwrap();
        let runtime = ready_plugin_runtime(directory.path()).await;
        let plugins = PluginRegistry::at(
            store.clone(),
            runtime,
            "1.0.0".into(),
            directory.path().to_path_buf(),
        )
        .unwrap();
        let model = install_commit_plugin(&plugins).await;
        let clients = NetworkClients::new(store.clone());
        let provider = Arc::new(ProviderRouter::new(
            store.clone(),
            plugins.clone(),
            clients.clone(),
            Duration::from_secs(30),
            Duration::from_secs(30),
        ));
        let registry = TransportRegistry::test_new_with_plugins(
            store.clone(),
            Some(plugins.clone()),
            provider,
        );
        let proxy = cursor::proxy::CursorProxy::for_test(clients, official);
        let knowledge = cursor_server::cursor::services::knowledge::KnowledgeService::with_root(
            directory.path().join("rules"),
        )
        .unwrap();
        let router = cursor::router_with_proxy(registry.clone(), proxy, knowledge);
        Self {
            _directory: directory,
            store,
            plugins,
            registry,
            router,
            model,
        }
    }

    async fn select(&self, model_id: &str) {
        self.store
            .set_commit_settings(CommitSettings {
                mode: CommitMode::Custom,
                model_id: model_id.into(),
                ..Default::default()
            })
            .await
            .unwrap();
    }

    async fn finish(self) {
        self.registry.shutdown().await.unwrap();
        self.plugins.shutdown().await.unwrap();
        self.store.pool().close().await;
    }
}

#[tokio::test]
async fn commit_settings_put_over_http_accepts_both_sources_and_rejects_unavailable() {
    use cursor_server::control::{AccessToken, ControlService};
    use serde_json::{json, Value};

    let (directory, store) = temp_store().await;
    let runtime = ready_plugin_runtime(directory.path()).await;
    let plugins = PluginRegistry::at(
        store.clone(),
        runtime.clone(),
        "test".into(),
        directory.path().to_path_buf(),
    )
    .unwrap();
    let plugin = install_commit_plugin(&plugins).await;
    let (endpoint, mut model_requests, endpoint_stop, endpoint_server) =
        capture_any("unused").await;
    let mut input = model_input("builtin");
    input.base_url = format!("{endpoint}/v1");
    let builtin = store.create_model(&input).await.unwrap();
    let clients = NetworkClients::new(store.clone());
    let service = ControlService::at(
        store.clone(),
        Arc::new(FakeProvider::default()),
        runtime,
        plugins.clone(),
        clients,
        AccessToken::resolve(&store, Some("test-token".into()))
            .await
            .unwrap(),
        directory.path().to_path_buf(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let stop = tokio_util::sync::CancellationToken::new();
    let shutdown = stop.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, cursor_server::control::api_router(service))
            .with_graceful_shutdown(shutdown.cancelled_owned())
            .await
            .unwrap();
    });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("http://{address}/__byok-api__/api/settings/commit");
    async fn put(client: &reqwest::Client, url: &str, body: Value) -> (StatusCode, Value) {
        let response = client
            .put(url)
            .bearer_auth("test-token")
            .json(&body)
            .send()
            .await
            .unwrap();
        (response.status(), response.json().await.unwrap())
    }
    for id in [&builtin.model_hash, &plugin.id] {
        let (status, saved) = put(
            &client,
            &url,
            json!({
                "mode": "custom", "model_id": format!(" {id} "),
                "prompt": " preserved ", "prompt_locale": "en-US"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        assert_eq!(saved["mode"], "custom");
        assert_eq!(saved["model_id"], *id);
        assert_eq!(saved["prompt"], "preserved");
        assert_eq!(saved["prompt_locale"], "en-US");
        let fetched: Value = client
            .get(&url)
            .bearer_auth("test-token")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        for field in ["mode", "model_id", "parameters", "prompt", "prompt_locale"] {
            assert_eq!(fetched[field], saved[field]);
        }
    }
    let original = store.commit_settings().await.unwrap();
    for id in ["", "  ", "unknown-model"] {
        let (status, error) = put(
            &client,
            &url,
            json!({
                "mode": "custom", "model_id": id, "prompt": "rejected"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
        assert_eq!(error["code"], "invalid_argument");
        assert_eq!(store.commit_settings().await.unwrap(), original);
    }
    store
        .set_disabled_plugin_models(&HashSet::from([plugin.id.clone()]))
        .await
        .unwrap();
    let (status, error) = put(
        &client,
        &url,
        json!({
            "mode": "custom", "model_id": plugin.id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert!(error["message"]
        .as_str()
        .unwrap()
        .contains("not configured or is disabled"));
    assert_eq!(store.commit_settings().await.unwrap(), original);
    store
        .set_disabled_plugin_models(&HashSet::new())
        .await
        .unwrap();
    // This removes the real persisted plugin model catalog; no fake descriptor
    // or direct helper call stands in for loss of configuration.
    plugins.clear_data(&plugin.plugin_id).await.unwrap();
    assert!(plugins.configured_models().await.unwrap().is_empty());
    let (status, error) = put(
        &client,
        &url,
        json!({
            "mode": "custom", "model_id": plugin.id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["code"], "invalid_argument");
    assert_eq!(store.commit_settings().await.unwrap(), original);
    let (status, direct) = put(
        &client,
        &url,
        json!({
            "mode": "direct", "model_id": plugin.id,
            "parameters": {"context": "1m", "reasoning": "high", "fast": true},
            "prompt": " direct prompt "
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{direct}");
    assert_eq!(direct["mode"], "direct");
    assert_eq!(direct["model_id"], "");
    assert_eq!(direct["parameters"], json!({}));
    assert_eq!(
        store.commit_settings().await.unwrap().prompt,
        "direct prompt"
    );
    assert!(
        model_requests.try_recv().is_err(),
        "saving settings must not execute a provider"
    );
    assert!(store.llm_calls(10).await.unwrap().is_empty());
    stop.cancel();
    endpoint_stop.cancel();
    server.await.unwrap();
    endpoint_server.await.unwrap();
    plugins.shutdown().await.unwrap();
    store.pool().close().await;
}

fn assert_no_request(
    requests: &mut tokio::sync::mpsc::Receiver<(axum::http::HeaderMap, axum::body::Bytes)>,
    destination: &str,
) {
    assert!(
        requests.try_recv().is_err(),
        "{destination} must not receive Commit traffic"
    );
}

#[tokio::test]
async fn plugin_custom_commit_executes_the_installed_provider() {
    let (official, mut official_requests, official_stop, official_server) =
        capture_server("official").await;
    let (tab, mut tab_requests, tab_stop, tab_server) = capture_server("tab").await;
    let (builtin, mut builtin_requests, builtin_stop, builtin_server) =
        capture_any("builtin").await;
    let fixture = PluginCommit::start(official, tab, builtin).await;
    fixture.select(&fixture.model.id).await;

    let response = post_commit_message(
        fixture.router.clone(),
        diff_request("plugin-private-diff --git a/plugin.rs"),
    )
    .await;

    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let decoded: ai::WriteGitCommitMessageResponse = prost::Message::decode(&body[..]).unwrap();
    assert_eq!(decoded.commit_message, "feat: diff prompt commit/upstream");
    let records = fixture.store.llm_calls(10).await.unwrap();
    assert_eq!(records.len(), 1, "exactly one plugin provider call");
    let record = &records[0];
    assert_eq!(
        record.model_hash.as_deref(),
        Some(fixture.model.id.as_str())
    );
    assert_eq!(record.provider_type, "plugin");
    assert_eq!(record.request_url, "plugin://dev.commit-provider/commit");
    assert_eq!(record.provider_url, "plugin://dev.commit-provider/commit");
    assert_eq!(record.model_id, "commit/upstream");
    assert_eq!(record.status, "completed");
    assert_no_request(&mut official_requests, "the Cursor upstream");
    assert_no_request(&mut tab_requests, "the TAB destination");
    assert!(
        builtin_requests.try_recv().is_err(),
        "the built-in destination must not be called"
    );

    fixture.finish().await;
    official_stop.cancel();
    tab_stop.cancel();
    builtin_stop.cancel();
    official_server.await.unwrap();
    tab_server.await.unwrap();
    builtin_server.await.unwrap();
}

async fn plugin_received_output_limit(
    router: &ProviderRouter,
    model_id: &str,
    requested: Option<u64>,
) -> Option<u64> {
    let mut model = ModelSpec::new(model_id);
    model.max_output_tokens = requested;
    let invocation = ModelInvocation {
        call_id: uuid::Uuid::new_v4().to_string(),
        invocation_id: uuid::Uuid::new_v4().to_string(),
        conversation_id: uuid::Uuid::new_v4().to_string(),
        provider_call_index: 0,
        request: ModelRequest {
            model,
            prompt: PromptSpec {
                instructions: "probe-output-limit".into(),
                tools: Vec::new(),
            },
            history: Vec::new(),
        },
    };
    let events = tokio::time::timeout(
        Duration::from_secs(15),
        router
            .stream(invocation, CancellationToken::new())
            .collect::<Vec<_>>(),
    )
    .await
    .expect("plugin invocation completes");
    let text = events
        .into_iter()
        .filter_map(|event| match event.unwrap() {
            ModelEvent::TextDelta(text) => Some(text),
            _ => None,
        })
        .collect::<String>();
    let (_, value) = text.rsplit_once("maxOutputTokens=").unwrap();
    (value != "null").then(|| value.parse().unwrap())
}

#[tokio::test]
async fn plugin_output_token_limit_is_the_minimum_of_request_and_descriptor() {
    let (official, _official_requests, official_stop, official_server) =
        capture_server("official").await;
    let (tab, _tab_requests, tab_stop, tab_server) = capture_server("tab").await;
    let (builtin, _builtin_requests, builtin_stop, builtin_server) = capture_any("builtin").await;
    let fixture = PluginCommit::start(official, tab, builtin).await;
    let router = ProviderRouter::new(
        fixture.store.clone(),
        fixture.plugins.clone(),
        NetworkClients::new(fixture.store.clone()),
        Duration::from_secs(15),
        Duration::from_secs(15),
    );
    for (descriptor, requested, expected) in [
        (Some(4096), Some(8192), Some(4096)),
        (Some(4096), Some(2048), Some(2048)),
        (None, Some(2048), Some(2048)),
        (Some(4096), None, Some(4096)),
        (None, None, None),
    ] {
        fixture
            .store
            .set_plugin_model_override(
                &fixture.model.id,
                PluginModelOverride {
                    max_output_tokens: descriptor,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(
            plugin_received_output_limit(&router, &fixture.model.id, requested).await,
            expected,
            "descriptor={descriptor:?}, request={requested:?}"
        );
    }

    fixture.finish().await;
    official_stop.cancel();
    tab_stop.cancel();
    builtin_stop.cancel();
    official_server.await.unwrap();
    tab_server.await.unwrap();
    builtin_server.await.unwrap();
}

#[tokio::test]
async fn a_disabled_plugin_commit_model_is_rejected_before_any_destination() {
    let (official, mut official_requests, official_stop, official_server) =
        capture_server("official").await;
    let (tab, mut tab_requests, tab_stop, tab_server) = capture_server("tab").await;
    let (builtin, mut builtin_requests, builtin_stop, builtin_server) =
        capture_any("builtin").await;
    let fixture = PluginCommit::start(official, tab, builtin).await;
    fixture.select(&fixture.model.id).await;
    fixture
        .store
        .set_disabled_plugin_models(&HashSet::from([fixture.model.id.clone()]))
        .await
        .unwrap();

    let marker = "disabled-private-diff";
    let response = post_commit_message(
        fixture.router.clone(),
        diff_request(&format!("{marker} --git a/disabled.rs")),
    )
    .await;

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let text = std::str::from_utf8(&body).unwrap();
    assert!(text.contains("not configured or is disabled"), "{text}");
    assert!(
        !text.contains(marker),
        "the refusal must not echo the diff: {text}"
    );
    assert!(
        fixture.store.llm_calls(10).await.unwrap().is_empty(),
        "a disabled model must not create a provider call"
    );
    assert_no_request(&mut official_requests, "the Cursor upstream");
    assert_no_request(&mut tab_requests, "the TAB destination");
    assert!(
        builtin_requests.try_recv().is_err(),
        "the built-in destination must not be called"
    );

    fixture.finish().await;
    official_stop.cancel();
    tab_stop.cancel();
    builtin_stop.cancel();
    official_server.await.unwrap();
    tab_server.await.unwrap();
    builtin_server.await.unwrap();
}

#[tokio::test]
async fn an_unknown_plugin_commit_model_is_rejected_before_any_destination() {
    let (official, mut official_requests, official_stop, official_server) =
        capture_server("official").await;
    let (tab, mut tab_requests, tab_stop, tab_server) = capture_server("tab").await;
    let (builtin, mut builtin_requests, builtin_stop, builtin_server) =
        capture_any("builtin").await;
    let fixture = PluginCommit::start(official, tab, builtin).await;
    let unknown = cursor_server::model::ModelDirectory::plugin_model_id(
        "dev.commit-provider",
        "commit",
        "commit/missing",
    );
    fixture.select(&unknown).await;

    let marker = "unknown-private-diff";
    let response = post_commit_message(
        fixture.router.clone(),
        diff_request(&format!("{marker} --git a/unknown.rs")),
    )
    .await;

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let text = std::str::from_utf8(&body).unwrap();
    assert!(text.contains("not configured or is disabled"), "{text}");
    assert!(
        !text.contains(marker),
        "the refusal must not echo the diff: {text}"
    );
    assert!(
        fixture.store.llm_calls(10).await.unwrap().is_empty(),
        "an unknown model must not create a provider call"
    );
    assert_no_request(&mut official_requests, "the Cursor upstream");
    assert_no_request(&mut tab_requests, "the TAB destination");
    assert!(
        builtin_requests.try_recv().is_err(),
        "the built-in destination must not be called"
    );

    fixture.finish().await;
    official_stop.cancel();
    tab_stop.cancel();
    builtin_stop.cancel();
    official_server.await.unwrap();
    tab_server.await.unwrap();
    builtin_server.await.unwrap();
}
