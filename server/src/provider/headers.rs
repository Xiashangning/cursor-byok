use std::collections::HashMap;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

use crate::model::ProviderType;

pub(crate) const CODEX_USER_AGENT: &str = "codex_cli_rs/0.172.0 (external, cli)";
pub(crate) const CLAUDE_CODE_USER_AGENT: &str = "claude-cli/2.1.332 (external, cli)";
pub(crate) const KIMI_CODE_CLI_VERSION: &str = "2.7.3";
pub(crate) const QODER_CLI_VERSION: &str = "1.1.97";

const OPENAI_HEADERS: &[(&str, &str)] = &[
    ("User-Agent", CODEX_USER_AGENT),
    ("originator", "codex_cli_rs"),
];
const ANTHROPIC_HEADERS: &[(&str, &str)] =
    &[("User-Agent", CLAUDE_CODE_USER_AGENT), ("x-app", "cli")];
const GROK_HEADERS: &[(&str, &str)] = &[
    ("User-Agent", "xai-grok-workspace/1.0.92"),
    ("x-grok-client-version", "1.0.92"),
    ("x-grok-client-identifier", "grok-shell"),
];
const KIMI_HEADERS: &[(&str, &str)] = &[
    ("User-Agent", "kimi-code-cli/2.7.3"),
    ("X-Msh-Platform", "kimi_code_cli"),
    ("X-Msh-Version", KIMI_CODE_CLI_VERSION),
];
const QODER_HEADERS: &[(&str, &str)] = &[
    ("X-IDE-Platform", "qoder_cli"),
    ("X-Version", QODER_CLI_VERSION),
];
const TRAE_HEADERS: &[(&str, &str)] = &[("x-app-id", "6eefa01c-1036-4c7e-9ca5-d891f63bfcd8")];

fn headers(values: &[(&str, &str)]) -> HashMap<String, String> {
    values
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

pub(crate) fn protocol_headers(provider_type: ProviderType) -> HashMap<String, String> {
    headers(match provider_type {
        ProviderType::Anthropic => ANTHROPIC_HEADERS,
        ProviderType::OpenAiChat | ProviderType::OpenAiResponses | ProviderType::Plugin => {
            OPENAI_HEADERS
        }
    })
}

pub(crate) fn plugin_headers(provider_type: &str) -> HashMap<String, String> {
    headers(match provider_type {
        "anthropic" => ANTHROPIC_HEADERS,
        "xai" => GROK_HEADERS,
        "kimi" => KIMI_HEADERS,
        "qoder" => QODER_HEADERS,
        "trae" => TRAE_HEADERS,
        _ => OPENAI_HEADERS,
    })
}

pub(crate) fn merge_headers(
    mut defaults: HashMap<String, String>,
    overrides: &HashMap<String, String>,
) -> HashMap<String, String> {
    for (name, value) in overrides {
        if let Some(existing) = defaults
            .keys()
            .find(|existing| existing.eq_ignore_ascii_case(name))
            .cloned()
        {
            defaults.remove(&existing);
        }
        defaults.insert(name.clone(), value.clone());
    }
    defaults
}

pub(crate) fn header_map(values: HashMap<String, String>) -> HeaderMap {
    values
        .into_iter()
        .filter_map(|(name, value)| {
            let name = HeaderName::try_from(name).ok()?;
            let value = HeaderValue::try_from(value).ok()?;
            Some((name, value))
        })
        .collect()
}

#[cfg(test)]
#[path = "../tests/unit/provider/headers.rs"]
mod tests;
