//! Model discovery for the control API: probes provider endpoints for their
//! model catalogs and normalizes the returned result.
use std::time::Duration;

use reqwest::header::{HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::{Error, Result};

use super::ControlService;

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
#[serde(deny_unknown_fields)]
pub struct ModelDiscoveryInput {
    pub base_url: String,
    pub api_key: crate::model::SecretOperation,
    #[serde(default)]
    pub model_hash: Option<String>,
    #[serde(default)]
    pub custom_headers_enabled: bool,
    #[serde(default)]
    pub custom_headers: crate::model::HeaderTargetMap,
}

impl ControlService {
    pub async fn discover_models(&self, input: &ModelDiscoveryInput) -> Result<DiscoveredModels> {
        // Validate URL syntax before credential/header operation resolution. Keep
        // the raw input for preserve comparison and the normalized URL for dispatch.
        let base_url = crate::model::normalize_request_url(&input.base_url)
            .map_err(crate::model::as_model_validation)?;
        let credentials = self
            .catalog()
            .resolve_discovery_credentials(
                input.model_hash.as_deref(),
                &input.base_url,
                &input.api_key,
                input.custom_headers_enabled,
                &input.custom_headers,
            )
            .await?;
        let client = self.clients.default_client().await?;
        discover_models_from_endpoint(
            &client,
            &base_url,
            &credentials.api_key,
            &credentials.custom_headers,
        )
        .await
    }
}

async fn discover_models_from_endpoint(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    custom_headers: &serde_json::Value,
) -> Result<DiscoveredModels> {
    discover_models_with_deadline(
        client,
        base_url,
        api_key,
        custom_headers,
        DISCOVERY_DEADLINE,
    )
    .await
}

async fn discover_models_with_deadline(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    custom_headers: &serde_json::Value,
    deadline: Duration,
) -> Result<DiscoveredModels> {
    tokio::time::timeout(
        deadline,
        discover_models(client, base_url, api_key, custom_headers),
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
        crate::provider::headers::protocol_headers(),
        &custom,
    )
    .into_iter()
    .map(|(name, value)| (name, serde_json::Value::String(value)))
    .collect::<serde_json::Map<_, _>>();
    let effective_headers = serde_json::Value::Object(effective_headers);
    let custom_headers = &effective_headers;
    let mut models = openai_models_at(
        client,
        model_discovery_url(base_url)?,
        api_key,
        custom_headers,
    )
    .await?;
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
    // （/coding、/api/paas/v4 等），直接 set_path("/v1/models") 会把这些前缀
    // 吃掉，发现请求必然 404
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
    if !status.is_success() {
        let text = String::from_utf8_lossy(&body);
        return Err(Error::Provider(format!(
            "model discovery failed ({status}): {}",
            bounded_body(&text)
        )));
    }
    serde_json::from_slice(&body).map_err(|error| {
        let text = String::from_utf8_lossy(&body);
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
