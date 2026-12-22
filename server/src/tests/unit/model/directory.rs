use super::*;
use crate::model::ModelConfig;

fn builtin(id: &str, display_name: &str, model_id: &str) -> ModelConfig {
    ModelConfig {
        model_hash: id.into(),
        display_name: display_name.into(),
        model_id: model_id.into(),
        effort_options: vec!["low".into(), "high".into()],
        context_options: vec!["200k".into(), "1m".into()],
        ..Default::default()
    }
}

fn plugin(id: &str, display_name: &str, model_id: &str) -> PluginModelDescriptor {
    PluginModelDescriptor {
        id: id.into(),
        plugin_id: "dev.example".into(),
        plugin_name: "Example".into(),
        provider_id: "codex".into(),
        model_id: model_id.into(),
        display_name: display_name.into(),
        provider_type: "openai".into(),
        enabled: true,
        effort_options: vec!["low".into(), "high".into()],
        context_options: vec!["200k".into(), "1m".into()],
        ..Default::default()
    }
}

fn directory() -> ModelDirectory {
    ModelDirectory::new(
        &[builtin("11112222", "DeepSeek", "deepseek-chat")],
        &[plugin("33334444", "GPT-5", "org/gpt-5")],
    )
    .unwrap()
}

#[test]
fn exact_ids_resolve_across_both_sources() {
    let directory = directory();
    assert_eq!(
        directory.resolve("11112222"),
        Resolution::Matched {
            id: "11112222".into(),
            parts: None
        }
    );
    assert_eq!(
        directory.resolve("33334444"),
        Resolution::Matched {
            id: "33334444".into(),
            parts: None
        }
    );
    assert_eq!(directory.resolve("11112223"), Resolution::NotFound);
}

#[test]
fn names_match_case_insensitively_and_slugs_carry_parts() {
    let directory = directory();
    for (key, expected) in [
        ("DeepSeek", "11112222"),
        ("deepseek", "11112222"),
        ("GPT-5", "33334444"),
        ("org/gpt-5", "33334444"),
    ] {
        assert_eq!(
            directory.resolve(key),
            Resolution::Matched {
                id: expected.into(),
                parts: None
            },
            "key {key}"
        );
    }
    let Resolution::Matched { id, parts } = directory.resolve("11112222-1m-low") else {
        panic!("variant slug must resolve")
    };
    assert_eq!(id, "11112222");
    let parts = parts.unwrap();
    assert_eq!(parts.context, "1m");
    assert_eq!(parts.effort.as_deref(), Some("low"));
    assert_eq!(
        directory.resolve("11112222-1M-LOW"),
        directory.resolve("11112222-1m-low")
    );
}

#[test]
fn duplicate_names_return_all_candidates_instead_of_picking_one() {
    let directory = ModelDirectory::new(
        &[builtin("11112222", "DeepSeek", "deepseek-chat")],
        &[plugin("33334444", "DeepSeek", "other-model")],
    )
    .unwrap();
    let Resolution::Ambiguous { candidates } = directory.resolve("DeepSeek") else {
        panic!("duplicate display names must be ambiguous")
    };
    let mut expected = vec!["11112222".to_string(), "33334444".to_string()];
    expected.sort();
    let mut got = candidates;
    got.sort();
    assert_eq!(got, expected);
    // 只有重名的那个名字歧义;上游模型名仍然唯一命中。
    assert_eq!(
        directory.resolve("other-model"),
        Resolution::Matched {
            id: "33334444".into(),
            parts: None
        }
    );
}

#[test]
fn builtin_id_conflicts_are_rejected_with_both_sides_named() {
    let error = ModelDirectory::new(
        &[
            builtin("11112222", "Model A", "model-a"),
            builtin("11112222", "Model B", "model-b"),
        ],
        &[],
    )
    .unwrap_err();
    let message = error.to_string();
    assert!(message.contains("11112222"), "message: {message}");
    assert!(message.contains("Model A"), "message: {message}");
    assert!(message.contains("Model B"), "message: {message}");
}

#[test]
fn cross_source_id_conflicts_are_rejected() {
    let error = ModelDirectory::new(
        &[builtin("11112222", "Builtin", "builtin-model")],
        &[plugin("11112222", "Plugin Model", "plugin-model")],
    )
    .unwrap_err();
    let message = error.to_string();
    assert!(message.contains("Builtin"), "message: {message}");
    assert!(message.contains("Plugin Model"), "message: {message}");
}

#[test]
fn plugin_providers_cannot_share_an_identity() {
    let first = plugin("33334444", "First", "same-model");
    let mut second = first.clone();
    second.provider_id = "other-provider".into();
    let error = ModelDirectory::new(&[], &[first, second]).unwrap_err();
    assert!(
        matches!(
            &error,
            crate::Error::Config(message)
                if message.starts_with("model ID conflict: '33334444'")
        ),
        "error: {error}"
    );
}

#[test]
fn unknown_keys_are_not_found() {
    let directory = directory();
    assert_eq!(directory.resolve("unknown"), Resolution::NotFound);
    assert_eq!(directory.resolve(""), Resolution::NotFound);
    // 与任何 base 都不匹配的 slug。
    assert_eq!(directory.resolve("11112222-2m-low"), Resolution::NotFound);
}

#[test]
fn entries_carry_canonical_source_facts() {
    let directory = directory();
    let builtin_entry = directory.get("11112222").unwrap();
    assert!(matches!(builtin_entry.model, ConfiguredModel::Builtin(_)));
    assert_eq!(builtin_entry.upstream_model_id, "deepseek-chat");
    let plugin_entry = directory.get("33334444").unwrap();
    let ConfiguredModel::Plugin(plugin) = &plugin_entry.model else {
        panic!("plugin entry must retain its descriptor");
    };
    assert_eq!(plugin.provider_id, "codex");
    assert_eq!(plugin_entry.upstream_model_id, "org/gpt-5");
}

#[test]
fn default_parts_fall_back_to_the_first_axis_option() {
    let directory = directory();
    let parts = directory.default_parts("11112222").unwrap();
    assert_eq!(parts.context, "200k");
    assert_eq!(parts.effort.as_deref(), Some("low"));
    assert!(directory.default_parts("missing").is_none());
}

#[test]
fn incomplete_builtin_rows_fail_closed_without_draft_semantics() {
    let mut incomplete = builtin("55556666", "Incomplete", "");
    incomplete.base_url = "https://example.com/v1".into();
    incomplete.api_key = "secret".into();
    let directory = ModelDirectory::new(&[incomplete], &[]).unwrap();

    assert_eq!(
        directory.get("55556666").unwrap().availability(),
        &ModelAvailability::MissingModelId
    );
    let error = directory.require_available("55556666").unwrap_err();
    assert!(
        error.to_string().contains("must define a model ID"),
        "{error}"
    );
    assert!(!error.to_string().contains("draft"));
}
