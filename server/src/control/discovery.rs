//! Model discovery for the control API: probes provider endpoints for their
//! model catalogs and normalizes the returned result.
use std::time::Duration;

use reqwest::header::{HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::{
    model::{ModelType, ProviderType},
    Error, Result,
};

use super::service::{empty_json_object_ref, restore_redacted_headers, ControlService};

/// Upper bound for one complete discovery, including every pagination request.
/// Individual HTTP requests keep their own shorter timeout.
const DISCOVERY_DEADLINE: Duration = Duration::from_secs(60);
/// A model catalog is small; refuse to buffer an unbounded provider response.
const RESPONSE_BODY_LIMIT: usize = 2 * 1024 * 1024;
/// Error text quotes the provider body, but never without a bound.
const ERROR_BODY_LIMIT: usize = 2 * 1024;

#[derive(Clone, Debug, Serialize)]
pub struct DiscoveredModels {
    pub models: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ModelDiscoveryInput {
    #[serde(rename = "type")]
    pub model_type: ModelType,
    pub base_url: String,
    pub api_key: String,
    /// 编辑已有模型时带上哈希:编辑器往返的是脱敏配置(REDACTED_SECRET 占位符),
    /// 占位符密钥/敏感头由服务端回填。
    #[serde(default)]
    pub model_hash: Option<String>,
    #[serde(default)]
    pub custom_headers_enabled: bool,
    #[serde(default = "empty_json_object")]
    pub custom_headers: serde_json::Value,
}

fn empty_json_object() -> serde_json::Value {
    serde_json::json!({})
}

impl ControlService {
    pub async fn discover_models(&self, input: &ModelDiscoveryInput) -> Result<DiscoveredModels> {
        let (api_key, custom_headers) = self.discovery_credentials(input).await?;
        let client = self.clients.default_client().await?;
        let base_url = crate::model::normalize_request_url(&input.base_url)?;
        discover_models_from_endpoint(
            &client,
            match input.model_type {
                ModelType::OpenAi => ProviderType::OpenAiResponses,
                ModelType::Anthropic => ProviderType::Anthropic,
            },
            &base_url,
            &api_key,
            if input.custom_headers_enabled {
                &custom_headers
            } else {
                empty_json_object_ref()
            },
        )
        .await
    }

    /// 编辑已有模型时,编辑器里往返的是脱敏配置(REDACTED_SECRET 占位符),
    /// 发现模型前从存储回填;占位符语义与更新模型一致(空串即「清除」,不回填)。
    /// 一旦回填了存储的密钥,目标 URL 必须仍是该模型自己配置的地址,
    /// 否则等于把密钥发给调用方指定的任意服务器。
    async fn discovery_credentials(
        &self,
        input: &ModelDiscoveryInput,
    ) -> Result<(String, serde_json::Value)> {
        let Some(model_hash) = input.model_hash.as_deref() else {
            return Ok((input.api_key.clone(), input.custom_headers.clone()));
        };
        let stored = self
            .store
            .model(model_hash)
            .await?
            .ok_or_else(|| Error::RunNotFound(format!("model {model_hash}")))?;
        let redacted_key = input.api_key == crate::model::REDACTED_SECRET;
        let api_key = if redacted_key {
            stored.api_key.clone()
        } else {
            input.api_key.clone()
        };
        let mut custom_headers = input.custom_headers.clone();
        let backfilled_headers =
            restore_redacted_headers(&mut custom_headers, &stored.custom_headers);
        if (redacted_key && !api_key.is_empty()) || backfilled_headers > 0 {
            let requested = crate::model::normalize_request_url(&input.base_url)?;
            let configured = crate::model::normalize_request_url(&stored.base_url)?;
            if requested.trim_end_matches('/') != configured.trim_end_matches('/') {
                return Err(Error::Config(
                    "model discovery with stored credentials requires the model's configured base URL; re-enter the API key to discover from a different URL".into(),
                ));
            }
        }
        Ok((api_key, custom_headers))
    }
}

async fn discover_models_from_endpoint(
    client: &reqwest::Client,
    provider_type: ProviderType,
    base_url: &str,
    api_key: &str,
    custom_headers: &serde_json::Value,
) -> Result<DiscoveredModels> {
    discover_models_with_deadline(
        client,
        provider_type,
        base_url,
        api_key,
        custom_headers,
        DISCOVERY_DEADLINE,
    )
    .await
}

async fn discover_models_with_deadline(
    client: &reqwest::Client,
    provider_type: ProviderType,
    base_url: &str,
    api_key: &str,
    custom_headers: &serde_json::Value,
    deadline: Duration,
) -> Result<DiscoveredModels> {
    tokio::time::timeout(
        deadline,
        discover_models(client, provider_type, base_url, api_key, custom_headers),
    )
    .await
    .map_err(|_| {
        Error::Provider(format!(
            "model discovery exceeded its overall deadline of {deadline:?}"
        ))
    })?
}

async fn discover_models(
    client: &reqwest::Client,
    provider_type: ProviderType,
    base_url: &str,
    api_key: &str,
    custom_headers: &serde_json::Value,
) -> Result<DiscoveredModels> {
    let custom = custom_headers
        .as_object()
        .ok_or_else(|| Error::Config("custom headers must be an object".into()))?
        .iter()
        .map(|(name, value)| {
            value
                .as_str()
                .map(|value| (name.clone(), value.to_owned()))
                .ok_or_else(|| Error::Config(format!("custom header {name} must be a string")))
        })
        .collect::<Result<std::collections::HashMap<_, _>>>()?;
    let effective_headers = crate::provider::headers::merge_headers(
        crate::provider::headers::protocol_headers(provider_type),
        &custom,
    )
    .into_iter()
    .map(|(name, value)| (name, serde_json::Value::String(value)))
    .collect::<serde_json::Map<_, _>>();
    let effective_headers = serde_json::Value::Object(effective_headers);
    let custom_headers = &effective_headers;
    let mut models = match provider_type {
        ProviderType::OpenAiChat | ProviderType::OpenAiResponses => {
            openai_models_at(
                client,
                model_discovery_url(base_url)?,
                api_key,
                custom_headers,
            )
            .await?
        }
        ProviderType::Anthropic => {
            anthropic_models_at(
                client,
                model_discovery_url(base_url)?,
                api_key,
                custom_headers,
            )
            .await?
        }
        ProviderType::Plugin => {
            return Err(Error::Config(
                "plugin providers discover models through their plugin".into(),
            ))
        }
    };
    models.sort();
    models.dedup();
    Ok(DiscoveredModels { models })
}

fn model_discovery_url(base_url: &str) -> Result<Url> {
    let mut url = Url::parse(base_url)
        .map_err(|error| Error::Config(format!("invalid model request URL: {error}")))?;
    if url.host_str().is_none() {
        return Err(Error::Config(
            "model request URL must contain a host".into(),
        ));
    }
    // 在现有路径上追加，而不是整段替换：多数编程套餐的 API 挂在子路径下
    // （/api/anthropic、/coding、/api/paas/v4 等），直接 set_path("/v1/models")
    // 会把这些前缀吃掉，发现请求必然 404
    let path = url.path().trim_end_matches('/');
    let versioned = crate::model::has_trailing_version(path);
    let new_path = if path
        .rsplit('/')
        .next()
        .is_some_and(|part| matches!(part.to_ascii_lowercase().as_str(), "model" | "models"))
    {
        path.to_owned()
    } else if let Some(parent) = path.strip_suffix("/chat/completions") {
        // 完整请求 URL：剥掉端点段（chat/completions 是两段），换成 models
        format!("{parent}/models")
    } else if let Some(parent) = path
        .strip_suffix("/responses")
        .or_else(|| path.strip_suffix("/messages"))
        .or_else(|| path.strip_suffix("/completions"))
    {
        format!("{parent}/models")
    } else if path.is_empty() {
        "/v1/models".to_string()
    } else if versioned {
        // 已带版本段（/v1、/api/v3、/api/paas/v4）：只补 models
        format!("{path}/models")
    } else {
        format!("{path}/v1/models")
    };
    url.set_path(&new_path);
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

async fn openai_models_at(
    client: &reqwest::Client,
    url: Url,
    api_key: &str,
    custom_headers: &serde_json::Value,
) -> Result<Vec<String>> {
    let mut request = client.get(url);
    if !api_key.is_empty() {
        request = request.bearer_auth(api_key);
    }
    let response = apply_discovery_headers(request, custom_headers)?
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await?;
    let body = discovery_body(response).await?;
    Ok(model_ids(body.get("data").unwrap_or(&body)))
}

async fn anthropic_models_at(
    client: &reqwest::Client,
    url: Url,
    api_key: &str,
    custom_headers: &serde_json::Value,
) -> Result<Vec<String>> {
    let mut after_id = None::<String>;
    let mut cursors = std::collections::BTreeSet::new();
    let mut found = std::collections::BTreeSet::new();
    for _ in 0..100 {
        let mut request = client
            .get(url.clone())
            .query(&[("limit", "100")])
            .header("anthropic-version", "2026-10-21");
        if !api_key.is_empty() {
            request = request.header("x-api-key", api_key);
        }
        if let Some(after_id) = &after_id {
            request = request.query(&[("after_id", after_id)]);
        }
        let response = apply_discovery_headers(request, custom_headers)?
            .timeout(std::time::Duration::from_secs(15))
            .send()
            .await?;
        let body = discovery_body(response).await?;
        found.extend(model_ids(body.get("data").unwrap_or(&body)));
        if body.get("has_more").and_then(serde_json::Value::as_bool) != Some(true) {
            return Ok(found.into_iter().collect());
        }
        after_id = body
            .get("last_id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        if !after_id
            .as_ref()
            .is_some_and(|cursor| !cursor.is_empty() && cursors.insert(cursor.clone()))
        {
            return Err(Error::Provider(
                "Anthropic model response has_more with missing or repeated cursor".into(),
            ));
        }
    }
    Err(Error::Provider(
        "Anthropic model discovery exceeded 100 pages".into(),
    ))
}

async fn discovery_body(mut response: reqwest::Response) -> Result<serde_json::Value> {
    let status = response.status();
    if let Some(length) = response.content_length() {
        if length > RESPONSE_BODY_LIMIT as u64 {
            return Err(Error::Provider(format!(
                "model discovery failed ({status}): response body of {length} bytes exceeds the {RESPONSE_BODY_LIMIT}-byte limit"
            )));
        }
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len().saturating_add(chunk.len()) > RESPONSE_BODY_LIMIT {
            return Err(Error::Provider(format!(
                "model discovery failed ({status}): response body exceeds the {RESPONSE_BODY_LIMIT}-byte limit"
            )));
        }
        body.extend_from_slice(&chunk);
    }
    let text = String::from_utf8_lossy(&body);
    if !status.is_success() {
        return Err(Error::Provider(format!(
            "model discovery failed ({status}): {}",
            bounded_body(&text)
        )));
    }
    serde_json::from_slice(&body).map_err(|error| {
        Error::Provider(format!(
            "invalid model discovery response ({status}): {error}: {}",
            bounded_body(&text)
        ))
    })
}

fn bounded_body(body: &str) -> String {
    if body.len() <= ERROR_BODY_LIMIT {
        return body.to_owned();
    }
    let mut end = ERROR_BODY_LIMIT;
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}… (truncated)", &body[..end])
}

fn model_ids(value: &serde_json::Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| match item {
            serde_json::Value::String(id) => Some(id.clone()),
            serde_json::Value::Object(object) => object
                .get("id")
                .or_else(|| object.get("name"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
            _ => None,
        })
        .collect()
}

fn apply_discovery_headers(
    mut request: reqwest::RequestBuilder,
    headers: &serde_json::Value,
) -> Result<reqwest::RequestBuilder> {
    let object = headers
        .as_object()
        .ok_or_else(|| Error::Config("custom headers must be an object".into()))?;
    for (name, value) in object {
        let value = value
            .as_str()
            .ok_or_else(|| Error::Config(format!("custom header {name} must be a string")))?;
        let name = HeaderName::try_from(name)
            .map_err(|error| Error::Config(format!("invalid header name: {error}")))?;
        let value = HeaderValue::try_from(value)
            .map_err(|error| Error::Config(format!("invalid header value: {error}")))?;
        request = request.header(name, value);
    }
    Ok(request)
}

#[cfg(test)]
#[path = "../tests/unit/control/discovery.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/unit/control/discovery_fetch.rs"]
mod discovery_tests;

#[cfg(test)]
#[path = "../tests/unit/control/discovery_deadline.rs"]
mod deadline_tests;
