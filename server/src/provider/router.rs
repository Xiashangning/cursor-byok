//! Routes model requests to built-in configurations or stable plugin model IDs.
use std::{sync::Arc, time::Duration};

use async_stream::try_stream;
use futures_util::StreamExt;
use tokio_util::sync::CancellationToken;

use crate::{
    config::{ProviderConfig, ProviderKind},
    model::{
        ConfiguredModel, ModelDirectory, ModelInvocation, ModelLatency, NewLlmCall, ProviderType,
        Resolution,
    },
    plugin::PluginRegistry,
    store::Store,
    Error, Result,
};

use super::{
    normalize::NormalizedProvider, recorder::CancelOnDrop, AnthropicProvider, CallRecorder,
    OpenAiChatProvider, OpenAiResponsesProvider, Provider, ProviderStream,
};

pub struct ProviderRouter {
    store: Store,
    plugins: PluginRegistry,
    clients: crate::network::NetworkClients,
    request_timeout: Duration,
    stream_idle_timeout: Duration,
}

fn upstream_model_id(route: &ConfiguredModel, fast: bool) -> Result<&str> {
    match route {
        ConfiguredModel::Builtin(config) => config.upstream_model_id(fast),
        ConfiguredModel::Plugin(descriptor) => {
            if fast {
                if let Some(fast_model_id) = descriptor
                    .fast_model_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                {
                    return Ok(fast_model_id);
                }
            }
            Ok(&descriptor.model_id)
        }
    }
}

fn route_replay_scope(
    route: &ConfiguredModel,
    selected: &str,
    fast: bool,
) -> Result<serde_json::Value> {
    match route {
        ConfiguredModel::Builtin(config) => Ok(replay_scope(
            selected,
            config.provider_type().as_str(),
            &config.request_url()?,
            upstream_model_id(route, fast)?,
        )),
        ConfiguredModel::Plugin(descriptor) => Ok(replay_scope(
            selected,
            "plugin",
            &format!(
                "plugin://{}/{}",
                descriptor.plugin_id, descriptor.provider_id
            ),
            upstream_model_id(route, fast)?,
        )),
    }
}

impl ProviderRouter {
    async fn resolve_route(
        store: &Store,
        plugins: &PluginRegistry,
        selected: &str,
    ) -> Result<ConfiguredModel> {
        let directory = ModelDirectory::configured(store, Some(plugins)).await?;
        let id = match directory.resolve_exact(selected) {
            Resolution::Matched { id, .. } => id,
            Resolution::NotFound => {
                return Err(Error::Config(format!(
                    "model '{selected}' is not configured"
                )))
            }
            Resolution::Ambiguous { candidates } => {
                return Err(Error::Config(format!(
                    "model '{selected}' is ambiguous; use one of the model IDs: {}",
                    candidates.join(", ")
                )))
            }
        };
        Ok(directory.require_available(&id)?.model.clone())
    }

    pub fn new(
        store: Store,
        plugins: PluginRegistry,
        clients: crate::network::NetworkClients,
        request_timeout: Duration,
        stream_idle_timeout: Duration,
    ) -> Self {
        Self {
            store,
            plugins,
            clients,
            request_timeout,
            stream_idle_timeout,
        }
    }
}

impl Provider for ProviderRouter {
    fn plugin_catalog<'a>(
        &'a self,
    ) -> futures_util::future::BoxFuture<'a, Result<Vec<crate::plugin::PluginModelDescriptor>>>
    {
        Box::pin(async move { self.plugins.configured_models().await })
    }

    fn stream(
        &self,
        invocation: ModelInvocation,
        cancellation: CancellationToken,
    ) -> ProviderStream {
        let store = self.store.clone();
        let plugins = self.plugins.clone();
        let clients = self.clients.clone();
        let request_timeout = self.request_timeout;
        let stream_idle_timeout = self.stream_idle_timeout;
        Box::pin(try_stream! {
            let selected = invocation.request.model.model_id.clone();
            let route = Self::resolve_route(&store, &plugins, &selected).await?;
            let fast = invocation.request.model.latency == ModelLatency::Fast;
            let upstream_model_id = upstream_model_id(&route, fast)?.to_owned();
            let scope = route_replay_scope(&route, &selected, fast)?;
            let (recorder, _cancel_on_drop, mut stream, replay_scope): (CallRecorder, CancelOnDrop, ProviderStream, serde_json::Value) =
                match route {
                    ConfiguredModel::Builtin(model) => {
                    let mut routed = invocation.clone();
                    let provider_type = model.provider_type();
                    let request_url = model.request_url()?;
                    restore_replay_for_route(&mut routed.request.history, &scope);
                    model.configure(&mut routed.request.model);
                    routed.request.model.extra_params =
                        super::request_template::render_json_strings(
                            model.extra_params(),
                            &invocation.conversation_id,
                        );
                    routed.request.model.model_id = upstream_model_id.clone();
                    let recorder = start_recorder(&store, &routed, &model.model_hash, &model.display_name, provider_type, &request_url, &upstream_model_id).await?;
                    let guard = recorder.cancel_on_drop();
                    let mut headers = super::headers::header_map(super::headers::protocol_headers(provider_type));
                    if model.custom_headers_enabled {
                        let custom = custom_headers(&model.custom_headers, &invocation.conversation_id)?;
                        for (name, value) in &custom {
                            headers.insert(name.clone(), value.clone());
                        }
                    }
                    let config = ProviderConfig {
                        kind: provider_kind(provider_type),
                        request_url,
                        api_key: model.api_key.clone(),
                        custom_headers: headers,
                        max_output_tokens: model.max_output_tokens(),
                    };
                    let client = clients.provider_client(request_timeout).await?;
                    let provider = build_observed(&config, recorder.clone(), client);
                    (recorder, guard, provider.stream(routed, cancellation.clone()), scope)
                    },
                    ConfiguredModel::Plugin(descriptor) => {
                    let request_url =
                        format!("plugin://{}/{}", descriptor.plugin_id, descriptor.provider_id);
                    let mut descriptor = descriptor;
                    descriptor.model_id = upstream_model_id.clone();
                    let recorder = start_recorder(&store, &invocation, &selected, &descriptor.display_name, ProviderType::Plugin, &request_url, &upstream_model_id).await?;
                    let guard = recorder.cancel_on_drop();
                    let mut routed = invocation.clone();
                    restore_replay_for_route(&mut routed.request.history, &scope);
                    routed.request.model.display_name = Some(descriptor.display_name.clone());
                    routed.request.model.max_output_tokens = super::output_token_limit(
                        routed.request.model.max_output_tokens,
                        descriptor.max_output_tokens,
                    );
                    let provider: Arc<dyn Provider> = Arc::new(NormalizedProvider::new(Arc::new(PluginModelProvider {
                        registry: plugins.clone(),
                        descriptor,
                        recorder: recorder.clone(),
                    })));
                    (recorder, guard, provider.stream(routed, cancellation.clone()), scope)
                }
            };

            let stream_started = std::time::Instant::now();
            tracing::debug!(
                model = %selected,
                request_timeout_ms = request_timeout.as_millis() as u64,
                stream_idle_timeout_ms = stream_idle_timeout.as_millis() as u64,
                "provider stream created"
            );
            let mut last_event_time = std::time::Instant::now();
            let mut event_count: u64 = 0;
            loop {
                let event = match next_provider_event(&mut stream, stream_idle_timeout).await {
                    Ok(Some(event)) => event,
                    Ok(None) => break,
                    Err(_) => {
                        let elapsed_ms = stream_started.elapsed().as_millis() as u64;
                        let error = stream_idle_timeout_error(stream_idle_timeout);
                        tracing::warn!(
                            error = %error,
                            elapsed_ms,
                            event_count,
                            idle_timeout_ms = stream_idle_timeout.as_millis() as u64,
                            "provider stream idle timeout"
                        );
                        Err(error)
                    }
                };
                let now = std::time::Instant::now();
                let gap_ms = now.duration_since(last_event_time).as_millis() as u64;
                let elapsed_ms = now.duration_since(stream_started).as_millis() as u64;
                event_count += 1;
                match event {
                    Ok(mut event) => {
                        if let super::ModelEvent::ProviderReplayState(state) = &mut event {
                            state.value = serde_json::json!({"route":replay_scope, "payload":state.value});
                        }
                        if gap_ms > 5000 {
                            tracing::debug!(
                                gap_ms,
                                elapsed_ms,
                                event = event_name(&event),
                                event_count,
                                "slow gap detected between provider events"
                            );
                        }
                        recorder.event(&event).await?;
                        let terminal = matches!(event, super::ModelEvent::Done(_));
                        last_event_time = now;
                        yield event;
                        if terminal {
                            return;
                        }
                    }
                    Err(error) => {
                        let error = normalize_provider_stream_error(error, request_timeout);
                        tracing::debug!(
                            error = %error,
                            elapsed_ms,
                            gap_ms,
                            event_count,
                            "provider stream error"
                        );
                        recorder.failed(&error).await?;
                        Err(error)?;
                    }
                }
            }
            finish_stream(&recorder, &cancellation).await?;
        })
    }
}

fn replay_scope(selected: &str, provider: &str, url: &str, upstream: &str) -> serde_json::Value {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    for part in [selected, provider, url, upstream] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    // URLs may include credentials. Persist only a deterministic fingerprint.
    serde_json::Value::String(hex::encode(hash.finalize()))
}

/// Persisted replay is opaque outside this boundary. Only the exact route
/// that produced it can unwrap it; unscoped or foreign state is discarded.
fn restore_replay_for_route(
    history: &mut [crate::model::ProjectedMessage],
    scope: &serde_json::Value,
) {
    for message in history {
        let crate::model::ProjectedContent::Assistant { replay_state, .. } = &mut message.content
        else {
            continue;
        };
        let Some(state) = replay_state.as_mut() else {
            continue;
        };
        if state.value.get("route") == Some(scope) && state.value.get("payload").is_some() {
            state.value = state.value["payload"].take();
        } else {
            *replay_state = None;
        }
    }
}

fn event_name(event: &super::ModelEvent) -> &'static str {
    match event {
        super::ModelEvent::Start { .. } => "Start",
        super::ModelEvent::ResponseMetadata { .. } => "ResponseMetadata",
        super::ModelEvent::TextStart => "TextStart",
        super::ModelEvent::TextDelta(_) => "TextDelta",
        super::ModelEvent::TextEnd => "TextEnd",
        super::ModelEvent::ThinkingStart => "ThinkingStart",
        super::ModelEvent::ThinkingDelta(_) => "ThinkingDelta",
        super::ModelEvent::ThinkingEnd => "ThinkingEnd",
        super::ModelEvent::ToolCallStart { .. } => "ToolCallStart",
        super::ModelEvent::ToolCallArgumentsDelta { .. } => "ToolCallArgsDelta",
        super::ModelEvent::ToolCallEnd { .. } => "ToolCallEnd",
        super::ModelEvent::ProviderReplayState(_) => "ReplayState",
        super::ModelEvent::Usage(_) => "Usage",
        super::ModelEvent::Done(_) => "Done",
    }
}

async fn start_recorder(
    store: &Store,
    invocation: &ModelInvocation,
    model_hash: &str,
    display_name: &str,
    provider_type: ProviderType,
    request_url: &str,
    model_id: &str,
) -> Result<CallRecorder> {
    let recorded_url = crate::model::redact_url_credentials(request_url);
    CallRecorder::start(
        store.clone(),
        NewLlmCall {
            call_id: invocation.call_id.clone(),
            invocation_id: invocation.invocation_id.clone(),
            conversation_id: invocation.conversation_id.clone(),
            provider_call_index: i64::try_from(invocation.provider_call_index).map_err(|_| {
                Error::Store("provider_call_index exceeds the SQLite integer range".into())
            })?,
            model_hash: Some(model_hash.into()),
            provider_type,
            provider_url: recorded_url.clone(),
            request_type: provider_type,
            request_url: recorded_url,
            model_id: model_id.into(),
            display_name: display_name.into(),
            reasoning_effort: invocation.request.model.reasoning.effort.clone(),
            context_window_tokens: invocation.request.model.context_window_tokens,
            fast: invocation.request.model.latency == ModelLatency::Fast,
            message_count: invocation.request.history.len(),
            tool_count: invocation.request.prompt.tools.len(),
            detailed: false,
        },
    )
    .await
}

async fn finish_stream(recorder: &CallRecorder, cancellation: &CancellationToken) -> Result<()> {
    if recorder.is_finished() {
        return Ok(());
    }
    if cancellation.is_cancelled() {
        recorder.cancelled().await
    } else {
        let error = Error::Provider("provider stream ended without Done".into());
        recorder.failed(&error).await?;
        Err(error)
    }
}

/// 插件模型的 Provider 实现;对路由与规范化层完全等同于内置 Provider。
/// 描述符由路由分支从目录解析并透传,执行流不再重复解析。
struct PluginModelProvider {
    registry: PluginRegistry,
    descriptor: crate::plugin::PluginModelDescriptor,
    recorder: CallRecorder,
}

impl Provider for PluginModelProvider {
    fn stream(
        &self,
        invocation: ModelInvocation,
        cancellation: CancellationToken,
    ) -> ProviderStream {
        self.registry.stream_model(
            self.descriptor.clone(),
            invocation,
            cancellation,
            self.recorder.clone(),
        )
    }
}

fn provider_kind(provider_type: ProviderType) -> ProviderKind {
    match provider_type {
        ProviderType::OpenAiChat => ProviderKind::OpenAiChat,
        ProviderType::OpenAiResponses => ProviderKind::OpenAiResponses,
        ProviderType::Anthropic => ProviderKind::Anthropic,
        // 内置模型的 provider_type 只来自 ModelType,不可能是插件。
        ProviderType::Plugin => unreachable!("plugin models never use built-in provider configs"),
    }
}

async fn next_provider_event(
    stream: &mut ProviderStream,
    idle_timeout: Duration,
) -> std::result::Result<Option<Result<super::ModelEvent>>, tokio::time::error::Elapsed> {
    tokio::time::timeout(idle_timeout, stream.next()).await
}

fn stream_idle_timeout_error(idle_timeout: Duration) -> Error {
    Error::Provider(format!(
        "provider stream idle timeout: no events received for {} seconds ({} minutes)",
        idle_timeout.as_secs(),
        idle_timeout.as_secs() / 60
    ))
}

fn request_timeout_error(request_timeout: Duration) -> Error {
    Error::Provider(format!(
        "provider request timed out after {} seconds ({} minutes)",
        request_timeout.as_secs(),
        request_timeout.as_secs() / 60
    ))
}

fn normalize_provider_stream_error(error: Error, request_timeout: Duration) -> Error {
    match error {
        Error::Http(source) if source.is_timeout() => request_timeout_error(request_timeout),
        Error::Http(source) if source.is_body() => Error::Provider(format!(
            "provider stream transport failed while reading the response body: {}",
            root_error_message(&source)
        )),
        error => error,
    }
}

fn root_error_message(error: &(dyn std::error::Error + 'static)) -> String {
    let mut current = error;
    while let Some(source) = current.source() {
        current = source;
    }
    current.to_string()
}

fn custom_headers(
    value: &serde_json::Value,
    conversation_id: &str,
) -> Result<reqwest::header::HeaderMap> {
    let rendered = super::request_template::render_json_strings(value, conversation_id);
    let object = rendered
        .as_object()
        .ok_or_else(|| Error::Config("custom headers must be an object".into()))?;
    let mut headers = reqwest::header::HeaderMap::new();
    for (name, value) in object {
        let name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
            .map_err(|error| Error::Config(format!("invalid custom header name: {error}")))?;
        let value = value
            .as_str()
            .ok_or_else(|| Error::Config("custom header values must be strings".into()))?;
        let value = reqwest::header::HeaderValue::from_str(value)
            .map_err(|error| Error::Config(format!("invalid custom header value: {error}")))?;
        headers.insert(name, value);
    }
    Ok(headers)
}

fn build_observed(
    config: &ProviderConfig,
    recorder: CallRecorder,
    client: reqwest::Client,
) -> Arc<dyn Provider> {
    let provider: Arc<dyn Provider> = match config.kind {
        ProviderKind::OpenAiChat => {
            Arc::new(OpenAiChatProvider::new(client, config.clone()).with_recorder(Some(recorder)))
        }
        ProviderKind::OpenAiResponses => Arc::new(
            OpenAiResponsesProvider::new(client, config.clone()).with_recorder(Some(recorder)),
        ),
        ProviderKind::Anthropic => {
            Arc::new(AnthropicProvider::new(client, config.clone()).with_recorder(Some(recorder)))
        }
    };
    Arc::new(NormalizedProvider::new(provider))
}

#[cfg(test)]
#[path = "../tests/unit/provider/router.rs"]
mod tests;
