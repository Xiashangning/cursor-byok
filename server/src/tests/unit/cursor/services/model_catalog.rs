use axum::body::{to_bytes, Bytes};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use super::*;

/// A minimal official catalog: `model_names = ["official"]` (tag 1), followed by
/// an unknown field 99=7 that must survive byte-for-byte.
const OFFICIAL_CATALOG: &[u8] = &[
    0x0a, 0x08, b'o', b'f', b'f', b'i', b'c', b'i', b'a', b'l', 0x98, 0x06, 0x07,
];

struct EmptyProvider;

impl crate::provider::Provider for EmptyProvider {
    fn stream(
        &self,
        _: crate::model::ModelInvocation,
        _: tokio_util::sync::CancellationToken,
    ) -> crate::provider::ProviderStream {
        Box::pin(futures_util::stream::empty())
    }
}

async fn registry_with_one_model() -> (crate::store::Store, TransportRegistry, String) {
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let configured = store.create_model(&model().into_input()).await.unwrap();
    let registry = TransportRegistry::test_new(store.clone(), Arc::new(EmptyProvider));
    (store, registry, configured.model_hash)
}

async fn fake_upstream(
    status: axum::http::StatusCode,
    body: Vec<u8>,
    calls: Arc<AtomicUsize>,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = axum::Router::new().fallback(move || {
        let calls = calls.clone();
        let body = body.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            (status, body)
        }
    });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{address}"), server)
}

fn catalog_request(path: &str, authorization: Option<&str>) -> Request<Body> {
    let mut builder = Request::post(path);
    if let Some(authorization) = authorization {
        builder = builder.header(header::AUTHORIZATION, authorization);
    }
    builder.body(Body::empty()).unwrap()
}

async fn available_model_names(response: Response<Body>) -> Vec<String> {
    AvailableModelsAddition::decode(to_bytes(response.into_body(), 65536).await.unwrap())
        .unwrap()
        .model_names
}

async fn usable_model_names(response: Response<Body>) -> Vec<String> {
    UsableModelsAddition::decode(to_bytes(response.into_body(), 65536).await.unwrap())
        .unwrap()
        .models
        .into_iter()
        .map(|model| model.model_id)
        .collect()
}

#[tokio::test]
async fn local_identity_serves_the_local_catalog_without_contacting_official() {
    let (store, registry, hash) = registry_with_one_model().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let (address, server) =
        fake_upstream(axum::http::StatusCode::OK, Vec::new(), calls.clone()).await;
    let proxy = proxy::CursorProxy::for_test(crate::network::NetworkClients::new(store), address);
    for authorization in [
        None,
        Some("Bearer ".to_owned()),
        Some(crate::local_app::local_cursor_authorization()),
    ] {
        let response = available_models(
            axum::extract::State(registry.clone()),
            Extension(proxy.clone()),
            catalog_request(
                "/aiserver.v1.AiService/AvailableModels",
                authorization.as_deref(),
            ),
        )
        .await
        .unwrap();
        assert_eq!(available_model_names(response).await, vec![hash.clone()]);

        let response = usable_models(
            axum::extract::State(registry.clone()),
            Extension(proxy.clone()),
            catalog_request(
                "/agent.v1.AgentService/GetUsableModels",
                authorization.as_deref(),
            ),
        )
        .await
        .unwrap();
        assert_eq!(usable_model_names(response).await, vec![hash.clone()]);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    server.abort();
}

fn push_varint(mut value: usize, out: &mut Vec<u8>) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// Hand-written `agent.v1.GetUsableModelsResponse` wire fixture. The nested
/// `ApiKeyCredentials.api_key` crosses 127 bytes, forcing multi-byte length
/// prefixes inside the `ModelDetails` message. Decoding this as
/// `AvailableModelsResponse.model_names` reads those varint bytes as a string
/// and fails UTF-8 validation.
fn long_usable_models_wire(api_key_len: usize) -> Vec<u8> {
    let mut credentials = vec![0x0a];
    push_varint(api_key_len, &mut credentials);
    credentials.extend(std::iter::repeat_n(b'k', api_key_len));

    let model_id = b"official-long-key";
    let mut model = vec![0x0a];
    push_varint(model_id.len(), &mut model);
    model.extend_from_slice(model_id);
    model.push(0x42); // ModelDetails.api_key_credentials = 8
    push_varint(credentials.len(), &mut model);
    model.extend_from_slice(&credentials);

    let mut response = vec![0x0a]; // GetUsableModelsResponse.models = 1
    push_varint(model.len(), &mut response);
    response.extend_from_slice(&model);
    response
}

#[test]
fn long_usable_fixture_is_rejected_by_the_catalog_subset() {
    // This is the pre-fix failure mode: CatalogResponse.model_names decodes the
    // ModelDetails bytes as a UTF-8 string and trips over multi-byte lengths.
    let wire = long_usable_models_wire(160);
    assert!(CatalogResponse::decode(wire.as_slice()).is_err());
}

#[test]
fn usable_models_rejects_a_non_proto_content_type() {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        "text/html".try_into().unwrap(),
    );
    let error = merge_usable_models_response(
        proxy::BufferedResponse {
            status: axum::http::StatusCode::OK,
            headers,
            body: Bytes::from_static(&[0x0a, 0x00]),
        },
        Vec::new(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("content type"));
}

#[tokio::test]
async fn official_usable_models_with_a_long_api_key_is_merged() {
    let (store, registry, hash) = registry_with_one_model().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let mut official = long_usable_models_wire(160);
    official.extend_from_slice(&[0x98, 0x06, 0x07]); // unknown field 99 must survive
    let (address, server) =
        fake_upstream(axum::http::StatusCode::OK, official.clone(), calls.clone()).await;
    let proxy = proxy::CursorProxy::for_test(crate::network::NetworkClients::new(store), address);
    let response = usable_models(
        axum::extract::State(registry),
        Extension(proxy),
        catalog_request(
            "/agent.v1.AgentService/GetUsableModels",
            Some("Bearer real-account-token"),
        ),
    )
    .await
    .unwrap();
    let body = to_bytes(response.into_body(), 65536).await.unwrap();
    assert_eq!(&body[..official.len()], official.as_slice());
    let addition = UsableModelsAddition::decode(&body[official.len()..]).unwrap();
    assert_eq!(addition.models[0].model_id, hash);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn official_empty_usable_models_response_is_merged() {
    let (store, registry, hash) = registry_with_one_model().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let (address, server) =
        fake_upstream(axum::http::StatusCode::OK, Vec::new(), calls.clone()).await;
    let proxy = proxy::CursorProxy::for_test(crate::network::NetworkClients::new(store), address);
    let response = usable_models(
        axum::extract::State(registry),
        Extension(proxy),
        catalog_request(
            "/agent.v1.AgentService/GetUsableModels",
            Some("Bearer real-account-token"),
        ),
    )
    .await
    .unwrap();
    let body = to_bytes(response.into_body(), 65536).await.unwrap();
    let addition = UsableModelsAddition::decode(body.as_ref()).unwrap();
    assert_eq!(addition.models[0].model_id, hash);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn wire_valid_non_usable_models_body_is_rejected() {
    let (store, registry, _) = registry_with_one_model().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let (address, server) = fake_upstream(
        axum::http::StatusCode::OK,
        vec![0x98, 0x06, 0x07],
        calls.clone(),
    )
    .await;
    let proxy = proxy::CursorProxy::for_test(crate::network::NetworkClients::new(store), address);
    let error = usable_models(
        axum::extract::State(registry),
        Extension(proxy),
        catalog_request(
            "/agent.v1.AgentService/GetUsableModels",
            Some("Bearer real-account-token"),
        ),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("usable models"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn usable_models_entry_without_an_id_is_rejected() {
    let (store, registry, _) = registry_with_one_model().await;
    let calls = Arc::new(AtomicUsize::new(0));
    // models = [{}]
    let (address, server) =
        fake_upstream(axum::http::StatusCode::OK, vec![0x0a, 0x00], calls.clone()).await;
    let proxy = proxy::CursorProxy::for_test(crate::network::NetworkClients::new(store), address);
    let error = usable_models(
        axum::extract::State(registry),
        Extension(proxy),
        catalog_request(
            "/agent.v1.AgentService/GetUsableModels",
            Some("Bearer real-account-token"),
        ),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("without an id"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn official_identity_appends_local_models_to_the_official_catalog() {
    let (store, registry, hash) = registry_with_one_model().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let official = Bytes::from_static(OFFICIAL_CATALOG);
    let (address, server) =
        fake_upstream(axum::http::StatusCode::OK, official.to_vec(), calls.clone()).await;
    let proxy = proxy::CursorProxy::for_test(crate::network::NetworkClients::new(store), address);
    let response = available_models(
        axum::extract::State(registry),
        Extension(proxy),
        catalog_request(
            "/aiserver.v1.AiService/AvailableModels",
            Some("Bearer real-account-token"),
        ),
    )
    .await
    .unwrap();
    let body = to_bytes(response.into_body(), 65536).await.unwrap();
    assert_eq!(&body[..official.len()], official.as_ref());
    let addition = AvailableModelsAddition::decode(&body[official.len()..]).unwrap();
    assert_eq!(addition.model_names, vec![hash]);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}

/// One official model with `default_on=true` and an unknown field 99 inside the
/// model. The unknown bytes must survive the default-on rewrite.
fn official_catalog_with_default_model() -> Vec<u8> {
    let name = b"official-model";
    let mut model = vec![0x0a]; // name
    push_varint(name.len(), &mut model);
    model.extend_from_slice(name);
    model.extend_from_slice(&[0x10, 0x01]); // default_on = true
    model.extend_from_slice(&[0x98, 0x06, 0x07]); // unknown field 99 = 7

    let mut catalog = vec![0x0a]; // model_names
    push_varint(b"official".len(), &mut catalog);
    catalog.extend_from_slice(b"official");
    catalog.push(0x12); // models
    push_varint(model.len(), &mut catalog);
    catalog.extend_from_slice(&model);
    catalog.extend_from_slice(&[0x98, 0x06, 0x07]); // unknown field 99 = 7
    catalog
}

#[tokio::test]
async fn official_catalog_bytes_are_unchanged_without_local_models() {
    let official = official_catalog_with_default_model();
    let response = merge_response(
        proxy::BufferedResponse {
            status: axum::http::StatusCode::OK,
            headers: Default::default(),
            body: Bytes::from(official.clone()),
        },
        Vec::new(),
    )
    .unwrap();
    let merged = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(merged.as_ref(), official.as_slice());
}

#[tokio::test]
async fn byok_models_are_the_only_default_on_models_in_the_merged_catalog() {
    let (store, registry, hash) = registry_with_one_model().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let official = official_catalog_with_default_model();
    let (address, server) =
        fake_upstream(axum::http::StatusCode::OK, official, calls.clone()).await;
    let proxy = proxy::CursorProxy::for_test(crate::network::NetworkClients::new(store), address);
    let response = available_models(
        axum::extract::State(registry),
        Extension(proxy),
        catalog_request(
            "/aiserver.v1.AiService/AvailableModels",
            Some("Bearer real-account-token"),
        ),
    )
    .await
    .unwrap();
    let body = to_bytes(response.into_body(), 65536).await.unwrap();
    let merged = AvailableModelsAddition::decode(body.as_ref()).unwrap();
    let official_model = merged
        .models
        .iter()
        .find(|model| model.name == "official-model")
        .expect("official model survives the merge");
    assert!(!official_model.default_on);
    let byok = merged
        .models
        .iter()
        .find(|model| model.name == hash)
        .expect("local model is appended");
    assert!(byok.default_on);
    // One unknown field 99 inside the model, one at the catalog top level.
    assert_eq!(
        body.windows(3)
            .filter(|window| *window == [0x98, 0x06, 0x07])
            .count(),
        2
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn official_catalog_failure_falls_back_to_the_local_catalog() {
    let (store, registry, hash) = registry_with_one_model().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let (address, server) = fake_upstream(
        axum::http::StatusCode::UNAUTHORIZED,
        b"not logged in".to_vec(),
        calls.clone(),
    )
    .await;
    let proxy = proxy::CursorProxy::for_test(crate::network::NetworkClients::new(store), address);
    let response = available_models(
        axum::extract::State(registry),
        Extension(proxy),
        catalog_request(
            "/aiserver.v1.AiService/AvailableModels",
            Some("Bearer real-account-token"),
        ),
    )
    .await;
    let response = response.unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    assert_eq!(
        response.headers()[axum::http::header::CONTENT_TYPE],
        "application/proto"
    );
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let local = AvailableModelsAddition::decode(body.as_ref()).unwrap();
    assert_eq!(local.model_names, vec![hash]);
    assert_eq!(local.models.len(), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn malformed_official_catalog_body_is_not_merged() {
    let (store, registry, _) = registry_with_one_model().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let (address, server) = fake_upstream(
        axum::http::StatusCode::OK,
        b"<html>not a protobuf catalog</html>".to_vec(),
        calls.clone(),
    )
    .await;
    let proxy = proxy::CursorProxy::for_test(crate::network::NetworkClients::new(store), address);
    let error = available_models(
        axum::extract::State(registry),
        Extension(proxy),
        catalog_request(
            "/aiserver.v1.AiService/AvailableModels",
            Some("Bearer real-account-token"),
        ),
    )
    .await;
    assert!(error.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn local_identity_serves_the_local_default_model_without_contacting_official() {
    let (_store, registry, hash) = registry_with_one_model().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let (_address, server) =
        fake_upstream(axum::http::StatusCode::OK, Vec::new(), calls.clone()).await;
    for authorization in [None, Some(crate::local_app::local_cursor_authorization())] {
        let response = default_model(
            axum::extract::State(registry.clone()),
            catalog_request(
                "/aiserver.v1.AiService/GetDefaultModel",
                authorization.as_deref(),
            ),
        )
        .await
        .unwrap();
        let body = to_bytes(response.into_body(), 65536).await.unwrap();
        assert_eq!(DefaultModelResponse::decode(body).unwrap().model, hash);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    server.abort();
}

#[tokio::test]
async fn official_identity_uses_local_default_model_and_nudge_without_upstream() {
    let (store, registry, hash) = registry_with_one_model().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let (address, server) =
        fake_upstream(axum::http::StatusCode::OK, Vec::new(), calls.clone()).await;
    let proxy = proxy::CursorProxy::for_test(crate::network::NetworkClients::new(store), address);
    // Keep a live proxy in the fixture: neither local-only handler may use it.
    let _proxy = proxy;
    let response = default_model(
        axum::extract::State(registry.clone()),
        catalog_request(
            "/aiserver.v1.AiService/GetDefaultModel",
            Some("Bearer real-account-token"),
        ),
    )
    .await
    .unwrap();
    let body = to_bytes(response.into_body(), 65536).await.unwrap();
    assert_eq!(DefaultModelResponse::decode(body).unwrap().model, hash);

    let response = default_model_nudge(
        axum::extract::State(registry),
        catalog_request(
            "/aiserver.v1.AiService/GetDefaultModelNudgeData",
            Some("Bearer real-account-token"),
        ),
    )
    .await
    .unwrap();
    let body = to_bytes(response.into_body(), 65536).await.unwrap();
    assert_eq!(
        DefaultModelNudgeDataResponse::decode(body)
            .unwrap()
            .models_with_no_default_switch,
        vec![hash]
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    server.abort();
}

#[tokio::test]
async fn official_identity_forwards_the_official_cli_default_model() {
    let (store, registry, _) = registry_with_one_model().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let upstream = b"official-cli-default";
    let (address, server) =
        fake_upstream(axum::http::StatusCode::OK, upstream.to_vec(), calls.clone()).await;
    let proxy = proxy::CursorProxy::for_test(crate::network::NetworkClients::new(store), address);
    let response = default_model_for_cli(
        axum::extract::State(registry),
        Extension(proxy),
        catalog_request(
            "/agent.v1.AgentService/GetDefaultModelForCli",
            Some("Bearer real-account-token"),
        ),
    )
    .await
    .unwrap();
    let body = to_bytes(response.into_body(), 65536).await.unwrap();
    assert_eq!(
        body.as_ref(),
        upstream.as_slice(),
        "the official CLI default must be the upstream body, not a rebuilt catalog"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}
#[path = "provider_identity.rs"]
mod provider_identity;
use crate::model::OPENAI_CHAT_ENDPOINT;

#[tokio::test]
async fn copied_drafts_are_not_published_as_available_models() {
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let input = model().into_input();
    let configured = store.create_model(&input).await.unwrap();
    let mut draft = input;
    draft.display_name = "Draft copy".into();
    draft.model_id.clear();
    store.create_model(&draft).await.unwrap();
    let directory = crate::model::ModelDirectory::configured(&store, None)
        .await
        .unwrap();
    let published = directory.published().collect::<Vec<_>>();
    assert_eq!(published.len(), 1);
    assert_eq!(published[0].id, configured.model_hash);
}

fn model() -> ModelConfig {
    ModelConfig {
        model_hash: "local-model-hash".into(),
        display_name: "Local Model".into(),
        base_url: "https://provider.example/v1/chat/completions".into(),
        use_full_url: true,
        api_key: "provider-secret".into(),
        tooltip_data: "Local Model".into(),
        model_id: "upstream-model".into(),
        openai_endpoint: OPENAI_CHAT_ENDPOINT.into(),
        ..Default::default()
    }
}

#[test]
fn cli_model_details_use_local_routing_credentials() {
    let details = usable_model(&model());
    assert_eq!(details.model_id, "local-model-hash");
    assert_eq!(details.display_name, "Local Model");
    let agent::model_details::Credentials::ApiKeyCredentials(credentials) =
        details.credentials.expect("API credentials")
    else {
        panic!("expected API key credentials");
    };
    assert_eq!(credentials.api_key, CLI_LOCAL_MODEL_API_KEY);
    assert_eq!(credentials.base_url, None);
    assert_ne!(credentials.api_key, "provider-secret");
}

#[test]
fn cli_plugin_model_details_use_local_routing_credentials() {
    let details = usable_plugin_model(&PluginModelDescriptor {
        id: "plugin:test/provider/model".into(),
        plugin_id: "plugin:test".into(),
        plugin_name: "Test Plugin".into(),
        provider_id: "provider".into(),
        model_id: "model".into(),
        display_name: "Plugin Model".into(),
        provider_type: "test".into(),
        enabled: true,
        effort_options: vec!["low".into(), "medium".into(), "high".into()],
        context_options: vec!["200k".into(), "1m".into()],
        ..Default::default()
    });
    assert_eq!(details.model_id, "plugin:test/provider/model");
    let agent::model_details::Credentials::ApiKeyCredentials(credentials) =
        details.credentials.expect("API credentials")
    else {
        panic!("expected API key credentials");
    };
    assert_eq!(credentials.api_key, CLI_LOCAL_MODEL_API_KEY);
    assert_eq!(credentials.base_url, None);
}

#[test]
fn cli_default_responses_use_the_local_model_hash() {
    let models = vec![model()];
    let details = default_model_details(&models, &[]).expect("default model");
    assert_eq!(details.model_id, "local-model-hash");

    let response = default_model_response(&models, &[]);
    assert_eq!(response.model, "local-model-hash");
    assert_eq!(response.thinking_model, "local-model-hash");

    let nudge = default_model_nudge_response(&models, &[]);
    assert_eq!(
        nudge.models_with_no_default_switch,
        vec!["local-model-hash"]
    );
}

#[test]
fn maps_byok_model_to_local_catalog_fields() {
    let model = ModelConfig {
        model_hash: "33ceed20".into(),
        display_name: "DeepSeek V4 Flash".into(),
        base_url: "https://example.com/v1/responses".into(),
        use_full_url: true,
        api_key: "secret".into(),
        tooltip_data: "DeepSeek V4 Flash".into(),
        model_id: "deepseek-v4-flash".into(),
        fast_model_id: "deepseek-v4-flash-fast".into(),
        effort_options: vec!["low".into(), "high".into()],
        context_options: vec!["272k".into(), "1m".into()],
        openai_endpoint: "/v1/responses".into(),
        context_window_tokens: Some(272_000),
        supports_images: true,
        ..Default::default()
    };

    let mapped = available_model(&model);
    assert_eq!(mapped.name, "33ceed20");
    assert!(mapped.default_on);
    assert_eq!(mapped.supports_agent, Some(true));
    assert_eq!(mapped.degradation_status, Some(0));
    assert_eq!(mapped.supports_thinking, Some(true));
    assert_eq!(mapped.supports_images, Some(true));
    assert_eq!(mapped.supports_max_mode, Some(false));
    assert_eq!(mapped.context_token_limit, Some(272_000));
    assert_eq!(mapped.context_token_limit_for_max_mode, Some(272_000));
    assert_eq!(mapped.supports_non_max_mode, Some(true));
    assert_eq!(mapped.supports_plan_mode, Some(true));
    assert_eq!(mapped.supports_sandboxing, Some(true));
    assert_eq!(mapped.supports_cmd_k, Some(false));
    assert_eq!(
        mapped.client_display_name.as_deref(),
        Some("DeepSeek V4 Flash")
    );
    assert_eq!(mapped.server_model_name.as_deref(), Some("33ceed20"));
    assert_eq!(mapped.named_model_section_index, Some(1));
    assert_eq!(
        mapped
            .tooltip_data
            .as_ref()
            .and_then(|tooltip| tooltip.markdown_content.as_deref()),
        Some("**DeepSeek V4 Flash**<br>DeepSeek V4 Flash")
    );
    assert_eq!(mapped.vendor_name.as_deref(), Some("cursor"));
    assert_eq!(mapped.parameter_definitions.len(), 3);
    let context = mapped
        .parameter_definitions
        .iter()
        .find(|parameter| parameter.id == "context")
        .unwrap();
    let context_values = context
        .parameter_type
        .as_ref()
        .unwrap()
        .enum_parameter
        .as_ref()
        .unwrap()
        .values
        .iter()
        .map(|value| value.value.as_str())
        .collect::<Vec<_>>();
    assert_eq!(context_values, ["272k", "1m"]);
    let reasoning = mapped
        .parameter_definitions
        .iter()
        .find(|parameter| parameter.id == "reasoning")
        .unwrap();
    let reasoning_values = reasoning
        .parameter_type
        .as_ref()
        .unwrap()
        .enum_parameter
        .as_ref()
        .unwrap()
        .values
        .iter()
        .map(|value| value.value.as_str())
        .collect::<Vec<_>>();
    assert_eq!(reasoning_values, ["low", "high"]);
    assert_eq!(mapped.variants.len(), 8);
    assert!(
        mapped.legacy_slugs.is_empty(),
        "variant slugs must reach the server intact instead of collapsing to the base model"
    );
    assert_eq!(mapped.model_picker_badges.len(), 1);
    assert_eq!(mapped.model_picker_badges[0].label, "example.com");
    assert!(!mapped.model_picker_badges[0].dismiss_on_selection);
    let default = mapped
        .variants
        .iter()
        .find(|variant| variant.is_default_non_max_config == Some(true))
        .unwrap();
    assert_eq!(
        default.variant_string_representation.as_deref(),
        Some("33ceed20[context=272k,reasoning=low,fast=false]")
    );
    assert_eq!(
        default
            .parameter_values
            .iter()
            .map(|parameter| parameter.id.as_str())
            .collect::<Vec<_>>(),
        vec!["context", "reasoning", "fast"]
    );
    let vendor = mapped.vendor.expect("vendor");
    assert_eq!(vendor.id, 6);
    assert_eq!(vendor.display_name, "Cursor");
    assert!(usable_model(&model).thinking_details.is_some());
}

#[test]
fn variant_resolution_models_keep_exact_slugs_out_of_the_picker_and_agent_defaults() {
    let mut model = model();
    model.model_hash = "33ceed20".into();
    model.effort_options = vec!["low".into(), "high".into()];
    model.context_options = vec!["200k".into(), "1m".into()];
    let mapped = available_model(&model);

    let resolved = variant_resolution_models(&mapped);
    assert_eq!(resolved.len(), mapped.variants.len());
    for variant in &mapped.variants {
        let slug = variant.legacy_slug.as_ref().unwrap();
        let entry = resolved.iter().find(|entry| &entry.name == slug).unwrap();
        assert!(
            entry.default_on,
            "Cursor must not replace the selection as turned off"
        );
        assert_eq!(entry.supports_agent, Some(false));
        assert_eq!(entry.is_hidden, Some(true));
        assert_eq!(entry.server_model_name.as_ref(), Some(slug));
        assert!(entry.parameter_definitions.is_empty());
        assert!(entry.variants.is_empty());
        assert!(entry.legacy_slugs.is_empty());
        assert!(entry.named_model_section_index.is_none());
    }
}

fn subagent_display_fixture() -> Vec<AvailableModel> {
    let mut model = model();
    model.model_hash = "33ceed20".into();
    model.display_name = "DeepSeek V4 Flash".into();
    model.effort_options = vec!["low".into(), "high".into()];
    model.context_options = vec!["200k".into(), "1m".into()];
    model.fast_model_id = "deepseek-fast".into();
    let mapped = available_model(&model);
    let mut catalog = vec![mapped.clone()];
    catalog.extend(variant_resolution_models(&mapped));
    catalog
}

fn cursor_resolved_model_id(model_name: &str, catalog: &[AvailableModel]) -> String {
    // Mirror resolveToCatalogName + resolvePersistedModelIdForRead in the
    // ordinary (non-private-inference) client path used by subagent fixup.
    for model in catalog {
        if model.name == model_name {
            return model.name.clone();
        }
    }
    for model in catalog {
        if model.legacy_slugs.iter().any(|slug| slug == model_name) {
            return model.name.clone();
        }
    }
    if catalog.iter().any(|model| model.name != "default") {
        "default".into()
    } else {
        model_name.into()
    }
}

#[test]
fn cursor_keeps_default_and_non_default_variant_slugs_for_dispatch() {
    let catalog = subagent_display_fixture();
    for slug in ["33ceed20-200k-low", "33ceed20-1m-high-fast"] {
        assert_eq!(cursor_resolved_model_id(slug, &catalog), slug);
    }
    assert_eq!(cursor_resolved_model_id("33ceed20", &catalog), "33ceed20");
}

#[test]
fn models_without_a_configured_fast_variant_do_not_advertise_fast() {
    let mut model = model();
    model.model_hash = "33ceed20".into();
    model.effort_options = vec!["low".into()];
    model.context_options = vec!["200k".into()];

    let mapped = available_model(&model);
    assert!(
        mapped
            .parameter_definitions
            .iter()
            .all(|parameter| parameter.id != "fast"),
        "Fast must not be published without a configured upstream variant"
    );
    assert_eq!(mapped.variants.len(), 1);
    assert!(mapped.variants.iter().all(|variant| variant
        .parameter_values
        .iter()
        .all(|parameter| parameter.id != "fast")));
    assert!(mapped.legacy_slugs.is_empty());
    assert_eq!(
        mapped.variants[0].variant_string_representation.as_deref(),
        Some("33ceed20[context=200k,reasoning=low]")
    );
}

#[test]
fn plugin_tooltip_renders_quota_as_italic_list_and_notes_underlined() {
    let quota =
        "额度：\n- 5 小时窗口 100%（2026-10-05 19:48 重置）\n- 周额度 89%（2026-10-10 23:48 重置）";
    // 备注与动态内容之间用 <br><br> 强制空一行;空白备注等同于无备注。
    assert_eq!(
        plugin_tooltip(Some("Kimi K2"), Some(quota), None),
        Some(format!(
            "Kimi K2<br><br><i>{}</i>",
            quota.replace('\n', "<br>")
        ))
    );
    assert_eq!(
        plugin_tooltip(Some("  "), Some(quota), None),
        Some(format!("<i>{}</i>", quota.replace('\n', "<br>")))
    );
    // 额度块整段斜体,促销/额度消耗文案仍各自下划线,两者之间空一行。
    assert_eq!(
        plugin_tooltip(
            Some("Qoder"),
            Some("额度：\n- 周额度 70%"),
            Some("限免 · 1x 额度消耗")
        ),
        Some("Qoder<br><br><i>额度：<br>- 周额度 70%</i>\n\n<u>限免 · 1x 额度消耗</u>".to_owned())
    );
    assert_eq!(
        plugin_tooltip(Some("Kimi K2"), None, None),
        Some("Kimi K2".to_owned())
    );
    assert_eq!(plugin_tooltip(None, None, None), None);
}

#[test]
fn model_tooltips_start_with_the_bold_display_name() {
    let mut model = model();
    model.display_name = "Local Model".into();
    model.tooltip_data = "Local note".into();
    assert_eq!(
        model_tooltip(&model).markdown_content.as_deref(),
        Some("**Local Model**<br>Local note")
    );
    model.tooltip_data.clear();
    assert_eq!(
        model_tooltip(&model).markdown_content.as_deref(),
        Some("**Local Model**")
    );

    let plugin = PluginModelDescriptor {
        id: "plugin:test/provider/model".into(),
        plugin_id: "plugin:test".into(),
        plugin_name: "Test Plugin".into(),
        provider_id: "provider".into(),
        model_id: "model".into(),
        display_name: "Plugin Model".into(),
        description: Some("Plugin note".into()),
        provider_type: "xai".into(),
        enabled: true,
        ..Default::default()
    };
    let mapped = available_plugin_model(&plugin, None, Some("动态备注"));
    assert_eq!(
        mapped
            .tooltip_data
            .and_then(|tooltip| tooltip.markdown_content)
            .as_deref(),
        Some("**Plugin Model**<br>Plugin note<br><br><u>动态备注</u>")
    );
}

#[tokio::test]
async fn appends_models_without_reencoding_official_fields() {
    // A real catalog field plus unknown field 99 = 7 stands in for every
    // official field this service does not know.
    let official = Bytes::from_static(OFFICIAL_CATALOG);
    let addition = AvailableModelsAddition {
        model_names: vec!["f246010a".into()],
        models: Vec::new(),
    }
    .encode_to_vec();
    let response = merge_response(
        proxy::BufferedResponse {
            status: axum::http::StatusCode::OK,
            headers: Default::default(),
            body: official.clone(),
        },
        addition.clone(),
    )
    .unwrap();
    let merged = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(&merged[..official.len()], official.as_ref());
    assert_eq!(&merged[official.len()..], addition);
}

#[tokio::test]
async fn updates_connect_length_when_catalog_is_framed() {
    let official = [0x0a, 0x01, b'x'];
    let mut framed = BytesMut::new();
    framed.put_u8(0);
    framed.put_u32(official.len() as u32);
    framed.extend_from_slice(&official);
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(axum::http::header::CONTENT_LENGTH, framed.len().into());
    let response = merge_response(
        proxy::BufferedResponse {
            status: axum::http::StatusCode::OK,
            headers,
            body: framed.freeze(),
        },
        vec![0x0a, 0x01, b'x'],
    )
    .unwrap();
    assert_eq!(response.headers()[axum::http::header::CONTENT_LENGTH], "11");
    let merged = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(u32::from_be_bytes(merged[1..5].try_into().unwrap()), 6);
    assert_eq!(&merged[5..8], &official);
}

#[tokio::test]
async fn non_success_upstream_falls_back_to_the_local_catalog() {
    let local = AvailableModelsAddition {
        model_names: vec!["f246010a".into()],
        models: Vec::new(),
    }
    .encode_to_vec();
    let response = merge_response(
        proxy::BufferedResponse {
            status: axum::http::StatusCode::UNAUTHORIZED,
            headers: Default::default(),
            body: Bytes::from_static(b"not logged in"),
        },
        local.clone(),
    )
    .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    assert_eq!(
        response.headers()[axum::http::header::CONTENT_TYPE],
        "application/proto"
    );
    assert_eq!(
        to_bytes(response.into_body(), usize::MAX).await.unwrap(),
        local
    );
}

#[tokio::test]
async fn wire_valid_but_non_catalog_protobuf_is_not_merged() {
    // Field 99 = 7 decodes as an empty message: wire-valid, semantically unrelated.
    let error = merge_response(
        proxy::BufferedResponse {
            status: axum::http::StatusCode::OK,
            headers: Default::default(),
            body: Bytes::from_static(&[0x98, 0x06, 0x07]),
        },
        Vec::new(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("catalog"));
}

#[tokio::test]
async fn official_catalog_models_field_alone_is_a_valid_catalog() {
    let official = CatalogResponse {
        model_names: Vec::new(),
        models: vec![CatalogModel {
            name: "official-model".into(),
        }],
        ..Default::default()
    }
    .encode_to_vec();
    let response = merge_response(
        proxy::BufferedResponse {
            status: axum::http::StatusCode::OK,
            headers: Default::default(),
            body: Bytes::from(official.clone()),
        },
        vec![0x0a, 0x01, b'x'],
    )
    .unwrap();
    let merged = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(&merged[..official.len()], official.as_slice());
    assert_eq!(&merged[official.len()..], &[0x0a, 0x01, b'x']);
}

#[tokio::test]
async fn catalog_model_without_a_name_is_not_merged() {
    // models = [{}] (tag 2, zero-length entry).
    let error = merge_response(
        proxy::BufferedResponse {
            status: axum::http::StatusCode::OK,
            headers: Default::default(),
            body: Bytes::from_static(&[0x12, 0x00]),
        },
        Vec::new(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("name"));
}

#[tokio::test]
async fn framed_catalog_with_a_non_proto_content_type_is_not_merged() {
    let official = [0x0a, 0x01, b'x'];
    let mut framed = BytesMut::new();
    framed.put_u8(0);
    framed.put_u32(official.len() as u32);
    framed.extend_from_slice(&official);
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        "text/html".try_into().unwrap(),
    );
    let error = merge_response(
        proxy::BufferedResponse {
            status: axum::http::StatusCode::OK,
            headers,
            body: framed.freeze(),
        },
        Vec::new(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("content type"));
}

#[tokio::test]
async fn official_empty_catalog_with_composer_config_is_a_valid_catalog() {
    // composer_model_config = {} (tag 4, zero-length): a legal empty catalog
    // carrying only a non-model schema field.
    let official = [0x22, 0x00, 0x98, 0x06, 0x07];
    let response = merge_response(
        proxy::BufferedResponse {
            status: axum::http::StatusCode::OK,
            headers: Default::default(),
            body: Bytes::copy_from_slice(&official),
        },
        vec![0x0a, 0x01, b'x'],
    )
    .unwrap();
    let merged = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(&merged[..official.len()], &official);
    assert_eq!(&merged[official.len()..], &[0x0a, 0x01, b'x']);
}

#[tokio::test]
async fn official_empty_catalog_with_display_configuration_is_a_valid_catalog() {
    // display_configuration = {} (tag 15, zero-length).
    let official = [0x7a, 0x00];
    let response = merge_response(
        proxy::BufferedResponse {
            status: axum::http::StatusCode::OK,
            headers: Default::default(),
            body: Bytes::copy_from_slice(&official),
        },
        vec![0x0a, 0x01, b'x'],
    )
    .unwrap();
    let merged = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(&merged[..official.len()], &official);
}

#[tokio::test]
async fn official_empty_catalog_with_explicit_false_use_model_parameters_is_valid() {
    // use_model_parameters = false (tag 11 varint 0): a known top-level field.
    let official = [0x58, 0x00];
    let response = merge_response(
        proxy::BufferedResponse {
            status: axum::http::StatusCode::OK,
            headers: Default::default(),
            body: Bytes::copy_from_slice(&official),
        },
        vec![0x0a, 0x01, b'x'],
    )
    .unwrap();
    let merged = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(&merged[..official.len()], &official);
}

#[tokio::test]
async fn blank_model_name_entry_is_not_merged() {
    // model_names = ["x", ""]
    let body = [0x0a, 0x01, b'x', 0x0a, 0x00];
    let error = merge_response(
        proxy::BufferedResponse {
            status: axum::http::StatusCode::OK,
            headers: Default::default(),
            body: Bytes::copy_from_slice(&body),
        },
        Vec::new(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("name"));
}

#[tokio::test]
async fn empty_body_still_honors_the_content_type_contract() {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        "text/html".try_into().unwrap(),
    );
    let error = merge_response(
        proxy::BufferedResponse {
            status: axum::http::StatusCode::OK,
            headers,
            body: Bytes::new(),
        },
        Vec::new(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("content type"));
}

#[tokio::test]
async fn empty_proto_body_is_a_valid_empty_catalog() {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        "application/proto".try_into().unwrap(),
    );
    let response = merge_response(
        proxy::BufferedResponse {
            status: axum::http::StatusCode::OK,
            headers,
            body: Bytes::new(),
        },
        vec![0x0a, 0x01, b'x'],
    )
    .unwrap();
    assert_eq!(
        to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .as_ref(),
        &[0x0a, 0x01, b'x']
    );
}

#[derive(Clone, PartialEq, Message)]
struct RoutedVisibility {
    #[prost(bool, optional, tag = "40")]
    visible: Option<bool>,
}

#[test]
fn local_models_stay_out_of_the_routed_model_view() {
    let native = available_model(&model());
    let plugin = available_plugin_model(
        &PluginModelDescriptor {
            id: "plugin:test/provider/model".into(),
            plugin_id: "plugin:test".into(),
            plugin_name: "Test Plugin".into(),
            provider_id: "provider".into(),
            model_id: "model".into(),
            display_name: "Plugin Model".into(),
            provider_type: "xai".into(),
            enabled: true,
            ..Default::default()
        },
        None,
        None,
    );
    for mapped in [native, plugin] {
        let visibility = RoutedVisibility::decode(mapped.encode_to_vec().as_slice()).unwrap();
        assert_eq!(
            visibility.visible,
            Some(false),
            "the Cursor settings page lists models outside the routed view"
        );
    }
}

#[test]
fn plugin_models_use_the_cursor_vendor_expected_by_the_settings_page() {
    let model = PluginModelDescriptor {
        id: "plugin:test/provider/model".into(),
        plugin_id: "plugin:test".into(),
        plugin_name: "Test Plugin".into(),
        provider_id: "provider".into(),
        model_id: "model".into(),
        display_name: "Plugin Model".into(),
        provider_type: "xai".into(),
        enabled: true,
        ..Default::default()
    };
    let mapped = available_plugin_model(&model, None, None);
    let vendor = mapped.vendor.expect("vendor");
    assert_eq!(vendor.id, 6);
    assert_eq!(vendor.display_name, "Cursor");
    assert_eq!(mapped.vendor_name.as_deref(), Some("cursor"));
}

#[test]
fn usable_models_response_is_bound_to_the_agent_schema() {
    let protocol = include_str!("../../../../../proto/localmock_agent.proto");
    let (_, response) = protocol
        .split_once("message GetUsableModelsResponse {")
        .unwrap();
    let (response, _) = response.split_once("\n}\n").unwrap();
    assert!(response.contains("repeated ModelDetails models = 1;"));
}

#[test]
fn vendor_and_catalog_fields_are_bound_to_the_extracted_protocol() {
    let protocol = include_str!("../../../../../proto/localmock_aiserver.proto");
    let (_, vendor_enum) = protocol.split_once("enum ModelVendorId {").unwrap();
    let (vendor_enum, _) = vendor_enum.split_once('}').unwrap();
    assert!(vendor_enum.contains("MODEL_VENDOR_ID_UNSPECIFIED = 0;"));
    assert!(vendor_enum.contains("MODEL_VENDOR_ID_CURSOR = 6;"));
    let (_, response) = protocol
        .split_once("message AvailableModelsResponse {")
        .unwrap();
    assert!(response.contains("repeated string model_names = 1;"));
    assert!(response.contains("repeated AvailableModel models = 2;"));
    assert!(response.contains("optional AvailableModelsResponse.ModelVendor vendor = 42;"));
    let (_, model) = response.split_once("message AvailableModel {").unwrap();
    assert!(model.contains("string name = 1;"));
    assert!(model.contains("optional bool visible_in_routed_model_view = 40;"));
}
