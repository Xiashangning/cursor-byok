use super::*;

#[test]
fn protocol_identities_match_the_current_cli_releases() {
    assert_eq!(
        protocol_headers(ProviderType::OpenAiResponses),
        HashMap::from([
            ("User-Agent".into(), CODEX_USER_AGENT.into()),
            ("originator".into(), "codex_cli_rs".into()),
        ])
    );
    assert_eq!(
        protocol_headers(ProviderType::Anthropic),
        HashMap::from([
            ("User-Agent".into(), CLAUDE_CODE_USER_AGENT.into()),
            ("x-app".into(), "cli".into()),
        ])
    );
}

#[test]
fn plugin_identities_use_their_cli_or_protocol_fallback() {
    assert_eq!(
        plugin_headers("openai"),
        protocol_headers(ProviderType::OpenAiResponses)
    );
    assert_eq!(
        plugin_headers("anthropic"),
        protocol_headers(ProviderType::Anthropic)
    );
    assert_eq!(
        plugin_headers("unknown"),
        protocol_headers(ProviderType::OpenAiResponses)
    );
    assert_eq!(
        plugin_headers("xai")["User-Agent"],
        "xai-grok-workspace/1.0.92"
    );
    assert_eq!(plugin_headers("kimi")["X-Msh-Version"], "2.7.3");
    assert_eq!(plugin_headers("qoder")["X-Version"], "1.1.97");
    assert_eq!(
        plugin_headers("trae"),
        HashMap::from([(
            "x-app-id".into(),
            "6eefa01c-1036-4c7e-9ca5-d891f63bfcd8".into()
        )]),
        "Trae owns its request identity instead of inheriting OpenAI headers"
    );
}

#[test]
fn overrides_replace_header_names_case_insensitively() {
    let merged = merge_headers(
        protocol_headers(ProviderType::OpenAiResponses),
        &HashMap::from([("uSeR-aGeNt".into(), "custom".into())]),
    );
    assert_eq!(merged.len(), 2);
    assert_eq!(merged["uSeR-aGeNt"], "custom");
    assert!(!merged.contains_key("User-Agent"));
}
