//! Real ProviderRouter text dispatch and its persistence gate.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    http::{header, HeaderMap},
    routing::post,
    Router,
};
use cursor_server::{
    model::{ModelInvocation, ModelRequest, ModelSpec, PromptSpec},
    network::NetworkClients,
    plugin::{PluginRegistry, PluginRuntime},
    provider::{FinishReason, ModelEvent, Provider, ProviderRouter},
    store::Store,
};
use futures_util::StreamExt;
use tokio_util::sync::CancellationToken;

use super::support;

async fn fixture() -> (
    tempfile::TempDir,
    Store,
    ProviderRouter,
    std::net::SocketAddr,
    tokio::task::JoinHandle<()>,
    String,
    Arc<Mutex<HeaderMap>>,
) {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("provider.db").display()
    ))
    .await
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\" world\"},\"finish_reason\":\"stop\"}],",
        "\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":7,\"total_tokens\":18}}\n\n",
        "data: [DONE]\n\n",
    );
    let captured = Arc::new(Mutex::new(HeaderMap::new()));
    let request_headers = Arc::clone(&captured);
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |headers: HeaderMap| {
            *request_headers.lock().unwrap() = headers;
            async move { ([(header::CONTENT_TYPE, "text/event-stream")], sse) }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let model = store
        .create_model(&support::openai_model_input("router-text", None))
        .await
        .unwrap();
    let mut input = model.clone().into_input();
    input.base_url = format!("http://{address}/v1/chat/completions");
    input.use_full_url = true;
    store.update_model(&model.model_hash, &input).await.unwrap();
    let model_hash = store
        .models()
        .await
        .unwrap()
        .first()
        .expect("one configured model")
        .model_hash
        .clone();
    let runtime = PluginRuntime::at(directory.path().join("plugins/runtime")).unwrap();
    let plugins = PluginRegistry::at(
        store.clone(),
        runtime,
        "test".into(),
        directory.path().to_path_buf(),
    )
    .unwrap();
    let provider = ProviderRouter::new(
        store.clone(),
        plugins,
        NetworkClients::new(store.clone()),
        Duration::from_secs(5),
        Duration::from_secs(5),
    );
    (
        directory, store, provider, address, server, model_hash, captured,
    )
}

fn invocation(model_hash: &str) -> ModelInvocation {
    ModelInvocation {
        call_id: uuid::Uuid::new_v4().to_string(),
        invocation_id: uuid::Uuid::new_v4().to_string(),
        conversation_id: uuid::Uuid::new_v4().to_string(),
        provider_call_index: 0,
        request: ModelRequest {
            model: ModelSpec::new(model_hash),
            prompt: PromptSpec {
                instructions: "be brief".into(),
                tools: Vec::new(),
            },
            history: vec![],
        },
    }
}

#[tokio::test]
async fn router_streams_text_and_records_one_call() {
    let (_directory, store, provider, _address, server, model_hash, captured) = fixture().await;
    let invocation = invocation(&model_hash);
    let invocation_id = invocation.invocation_id.clone();
    let conversation_id = invocation.conversation_id.clone();
    let mut stream = provider.stream(invocation, CancellationToken::new());
    let mut text = String::new();
    let mut done = None;
    let mut usage = None;
    while let Some(event) = stream.next().await {
        match event.unwrap() {
            ModelEvent::TextDelta(delta) => text.push_str(&delta),
            ModelEvent::Usage(value) => usage = Some(value),
            ModelEvent::Done(reason) => done = Some(reason),
            _ => {}
        }
    }
    assert_eq!(text, "hello world");
    assert_eq!(done, Some(FinishReason::Stop));
    assert_eq!(usage.unwrap().input_tokens, Some(11));
    let calls = store.llm_calls(10).await.unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].status, "completed");
    assert_eq!(calls[0].invocation_id, invocation_id);
    assert_eq!(calls[0].conversation_id, conversation_id);
    assert_eq!(calls[0].provider_call_index, 0);
    let headers = captured.lock().unwrap();
    assert_eq!(
        headers.get(header::USER_AGENT).unwrap(),
        "codex_cli_rs/0.172.0 (external, cli)"
    );
    assert_eq!(headers.get("originator").unwrap(), "codex_cli_rs");
    drop(headers);
    server.abort();
}

#[tokio::test]
async fn router_custom_headers_replace_cli_defaults_case_insensitively() {
    let (_directory, store, provider, _address, server, model_hash, captured) = fixture().await;
    let model = store.model(&model_hash).await.unwrap().unwrap();
    let mut input = model.into_input();
    input.custom_headers_enabled = true;
    input.custom_headers = serde_json::json!({"uSeR-aGeNt": "custom-agent"});
    store.update_model(&model_hash, &input).await.unwrap();

    let events = provider
        .stream(invocation(&model_hash), CancellationToken::new())
        .collect::<Vec<_>>()
        .await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    let headers = captured.lock().unwrap();
    assert_eq!(headers.get(header::USER_AGENT).unwrap(), "custom-agent");
    assert_eq!(headers.get("originator").unwrap(), "codex_cli_rs");
    drop(headers);
    server.abort();
}

#[tokio::test]
async fn recorder_start_failure_prevents_provider_dispatch() {
    let requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = Arc::clone(&requests);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let observed = Arc::clone(&observed);
            async move {
                observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    "data: [DONE]\n\n",
                )
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("closed.db").display()
    ))
    .await
    .unwrap();
    let model = store
        .create_model(&support::openai_model_input("router-text", None))
        .await
        .unwrap();
    let mut input = model.clone().into_input();
    input.base_url = format!("http://{address}/v1/chat/completions");
    input.use_full_url = true;
    store.update_model(&model.model_hash, &input).await.unwrap();
    let model_hash = store
        .models()
        .await
        .unwrap()
        .first()
        .expect("one configured model")
        .model_hash
        .clone();
    let plugins = PluginRegistry::at(
        store.clone(),
        PluginRuntime::at(directory.path().join("plugins/runtime")).unwrap(),
        "test".into(),
        directory.path().to_path_buf(),
    )
    .unwrap();
    let provider = ProviderRouter::new(
        store.clone(),
        plugins,
        NetworkClients::new(store.clone()),
        Duration::from_secs(5),
        Duration::from_secs(5),
    );
    store.pool().close().await;
    let mut stream = provider.stream(invocation(&model_hash), CancellationToken::new());
    let error = stream.next().await.expect("dispatch error").unwrap_err();
    assert!(matches!(error, cursor_server::Error::Database(_)));
    assert!(stream.next().await.is_none());
    assert_eq!(requests.load(std::sync::atomic::Ordering::SeqCst), 0);
    server.abort();
}
