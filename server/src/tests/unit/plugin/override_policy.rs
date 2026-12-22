use super::*;
use crate::model::REDACTED_SECRET;

fn input(id: &str) -> SetModelOverrideInput {
    serde_json::from_value(serde_json::json!({
        "id": id,
        "displayName": "Custom",
        "tooltip": "",
        "effortOptions": ["low", "high"],
        "contextOptions": [],
        "maxOutputTokens": null,
        "defaultEffort": null,
        "defaultContext": null,
        "fastModelId": "",
        "supportsImages": false,
        "customHeadersEnabled": false,
        "customHeaders": {},
        "extraParamsEnabled": false,
        "extraParams": {}
    }))
    .unwrap()
}

fn preserve() -> HeaderTarget {
    HeaderTarget::Preserve(PreserveHeaderOperation {
        op: PreserveHeaderOp::Preserve,
    })
}

fn headers(entries: Vec<(&str, HeaderTarget)>) -> HeaderTargetMap {
    entries
        .into_iter()
        .map(|(name, target)| (name.to_owned(), target))
        .collect()
}

#[test]
fn normalize_stored_trims_resets_and_drops_empty_values() {
    let normalized = normalize_stored(PluginModelOverride {
        display_name: Some("  Kimi K2 ".into()),
        tooltip: Some("   ".into()),
        effort_options: Some(vec!["low".into(), " ".into()]),
        context_options: Some(vec![" 200K ".into(), "1M".into(), "200k".into()]),
        max_output_tokens: Some(0),
        default_effort: Some(" HIGH ".into()),
        default_context: Some(" 500K ".into()),
        fast_model_id: Some("  ".into()),
        supports_images: Some(true),
        custom_headers_enabled: Some(true),
        custom_headers: Some(HashMap::new()),
        extra_params_enabled: Some(false),
        extra_params: Some(serde_json::json!({})),
    });
    assert_eq!(normalized.display_name.as_deref(), Some("Kimi K2"));
    assert_eq!(normalized.tooltip, None);
    assert_eq!(normalized.effort_options, Some(vec!["low".into()]));
    assert_eq!(normalized.default_effort.as_deref(), Some("low"));
    assert_eq!(
        normalized.context_options,
        Some(vec!["200k".into(), "1m".into()])
    );
    assert_eq!(normalized.default_context.as_deref(), Some("200k"));
    assert_eq!(normalized.max_output_tokens, None);
    assert_eq!(normalized.fast_model_id, None);
    assert_eq!(normalized.supports_images, Some(true));
    assert_eq!(normalized.custom_headers_enabled, Some(true));
    assert_eq!(normalized.custom_headers, None);
    assert_eq!(normalized.extra_params_enabled, None);
    assert_eq!(normalized.extra_params, None);

    let empty = PluginModelOverride {
        display_name: Some("  ".into()),
        effort_options: Some(Vec::new()),
        default_effort: Some("high".into()),
        context_options: Some(vec![" ".into()]),
        default_context: Some("1m".into()),
        ..Default::default()
    };
    assert_eq!(
        normalize_stored(empty.clone()),
        PluginModelOverride::default()
    );
    assert!(normalize_overrides(HashMap::from([(
        "default".into(),
        PluginModelOverride::default()
    )]))
    .is_empty());
    let remaining = normalize_overrides(HashMap::from([
        ("empty".into(), empty),
        (
            "off-axis".into(),
            PluginModelOverride {
                effort_options: Some(vec!["low".into(), "high".into()]),
                default_effort: Some("max".into()),
                context_options: Some(vec!["200k".into(), "1m".into()]),
                default_context: Some("400k".into()),
                ..Default::default()
            },
        ),
        (
            "token-default".into(),
            PluginModelOverride {
                context_options: Some(vec!["200k".into(), "1m".into()]),
                default_context: Some("200000".into()),
                ..Default::default()
            },
        ),
    ]));
    assert!(!remaining.contains_key("empty"));
    let off = &remaining["off-axis"];
    assert_eq!(off.default_effort.as_deref(), Some("low"));
    assert_eq!(off.default_context.as_deref(), Some("200k"));
    assert_eq!(
        remaining["token-default"].default_context.as_deref(),
        Some("200k")
    );
}

#[test]
fn explicit_headers_preserve_replace_literal_marker_and_clear() {
    let prior = PluginModelOverride {
        custom_headers: Some(HashMap::from([
            ("Authorization".into(), "Bearer stored".into()),
            ("X-Tenant".into(), "tenant-a".into()),
            ("X-Old".into(), "old".into()),
        ])),
        ..Default::default()
    };
    let mut replace = input("id");
    replace.custom_headers_enabled = true;
    replace.custom_headers = headers(vec![
        ("authorization", preserve()),
        ("X-Tenant", HeaderTarget::Literal("tenant-b".into())),
        ("X-Literal", HeaderTarget::Literal(REDACTED_SECRET.into())),
    ]);
    let resolved = resolve_override(&replace, Some(&prior)).unwrap().unwrap();
    let stored = resolved.custom_headers.unwrap();
    assert_eq!(stored["authorization"], "Bearer stored");
    assert_eq!(stored["X-Tenant"], "tenant-b");
    assert_eq!(stored["X-Literal"], REDACTED_SECRET);
    assert!(!stored.contains_key("X-Old"), "omitted header clears");

    // A literal marker under replace is ordinary input, even for a sensitive name.
    replace.custom_headers = headers(vec![(
        "Authorization",
        HeaderTarget::Literal(REDACTED_SECRET.into()),
    )]);
    let stored = resolve_override(&replace, Some(&prior))
        .unwrap()
        .unwrap()
        .custom_headers
        .unwrap();
    assert_eq!(stored["Authorization"], REDACTED_SECRET);
    assert!(!stored.contains_key("X-Tenant"));

    // Clearing every reset field keeps only an explicit image capability override;
    // stored entries that normalize to no override disappear through the policy.
    let mut reset = input("id");
    reset.display_name.clear();
    reset.effort_options.clear();
    assert_eq!(
        resolve_override(&reset, None).unwrap(),
        Some(PluginModelOverride {
            supports_images: Some(false),
            ..Default::default()
        })
    );
}

#[test]
fn preserve_requires_a_stored_prior_override_header() {
    let mut input = input("id");
    input
        .custom_headers
        .insert("Authorization".into(), preserve());
    for prior in [
        None,
        Some(PluginModelOverride {
            custom_headers: Some(HashMap::from([("X-Tenant".into(), "tenant-a".into())])),
            ..Default::default()
        }),
    ] {
        assert!(matches!(
            resolve_override(&input, prior.as_ref()),
            Err(Error::ModelValidation(message)) if message.contains("not stored on the plugin model override")
        ));
    }
}

#[test]
fn invalid_headers_and_extra_params_are_validation_errors() {
    let mut bad_name = input("id");
    bad_name
        .custom_headers
        .insert("Bad Header".into(), HeaderTarget::Literal("v".into()));
    assert!(matches!(
        resolve_override(&bad_name, None),
        Err(Error::ModelValidation(_))
    ));

    let mut bad_value = input("id");
    bad_value
        .custom_headers
        .insert("X-Test".into(), HeaderTarget::Literal("line\nbreak".into()));
    assert!(matches!(
        resolve_override(&bad_value, None),
        Err(Error::ModelValidation(_))
    ));

    let mut bad_params = input("id");
    bad_params.extra_params = serde_json::json!([]);
    assert!(matches!(
        resolve_override(&bad_params, None),
        Err(Error::ModelValidation(_))
    ));
}

#[test]
fn wire_input_accepts_explicit_operations_and_rejects_unknown_fields() {
    let mut value = serde_json::json!({
        "id": "id",
        "displayName": "Custom",
        "tooltip": "",
        "effortOptions": [],
        "contextOptions": [],
        "maxOutputTokens": null,
        "defaultEffort": null,
        "defaultContext": null,
        "fastModelId": "",
        "supportsImages": false,
        "customHeadersEnabled": false,
        "customHeaders": {},
        "extraParamsEnabled": false,
        "extraParams": {}
    });
    value["customHeaders"] = serde_json::json!({
        "Authorization": {"op": "preserve"},
        "X-Literal": REDACTED_SECRET
    });
    let parsed: SetModelOverrideInput = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(parsed.custom_headers["Authorization"], preserve());
    assert_eq!(
        parsed.custom_headers["X-Literal"],
        HeaderTarget::Literal(REDACTED_SECRET.into())
    );

    value["customHeaders"] = serde_json::json!({"Authorization": {"op": "clear"}});
    assert!(serde_json::from_value::<SetModelOverrideInput>(value.clone()).is_err());
    value["customHeaders"] = serde_json::json!({});
    value["legacyField"] = serde_json::json!(true);
    assert!(serde_json::from_value::<SetModelOverrideInput>(value).is_err());
}

#[tokio::test]
async fn cold_unready_override_save_fails_closed() {
    let root = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let runtime = crate::plugin::PluginRuntime::at(root.path().join("plugins/runtime")).unwrap();
    let registry =
        crate::plugin::PluginRegistry::at(store, runtime, "test".into(), root.path().to_path_buf())
            .unwrap();
    registry.set_runtime_ready_for_test(false);
    let error = match registry.save_model_override(&input("000000")).await {
        Ok(_) => panic!("cold unready override lookup must fail closed"),
        Err(error) => error,
    };
    assert!(
        matches!(&error, Error::Config(message) if message.contains("warmed")),
        "{error}"
    );
    registry.shutdown().await.unwrap();
}

#[tokio::test]
async fn unknown_model_id_is_not_found() {
    let root = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    let registry =
        crate::plugin::PluginRegistry::catalog_test_registry(store, root.path().to_path_buf())
            .unwrap();
    let error = match registry.save_model_override(&input("000000")).await {
        Ok(_) => panic!("unknown model id must fail"),
        Err(error) => error,
    };
    assert!(matches!(error, Error::ModelNotFound(message) if message == "plugin model 000000"));
    registry.shutdown().await.unwrap();
}

#[tokio::test]
async fn damaged_stored_rows_normalize_through_plugin_policy() {
    let database = tempfile::tempdir().unwrap();
    let store = crate::store::Store::connect(&format!(
        "sqlite://{}",
        database.path().join("damaged.db").display()
    ))
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO service_settings(setting_key, value_json) VALUES (?, ?) \
         ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json",
    )
    .bind("plugin_model_overrides")
    .bind(
        r#"{
            "blank-axis":{"displayName":"Blank","effortOptions":["  "],"defaultEffort":"high","contextOptions":[" "],"defaultContext":"1m"},
            "off-axis":{"displayName":"Off","effortOptions":["low","high"],"defaultEffort":"max","contextOptions":["200k","1m"],"defaultContext":"400k"},
            "token-default":{"contextOptions":["200k","1m"],"defaultContext":"200000"},
            "empty-row":{"displayName":"  ","effortOptions":[],"defaultEffort":"high"},
            "07929241":{"displayName":"Custom","effortOptions":[]}
        }"#,
    )
    .execute(store.pool())
    .await
    .unwrap();
    let overrides = normalize_overrides(store.plugin_model_overrides().await.unwrap());
    assert!(!overrides.contains_key("empty-row"));
    let blank = &overrides["blank-axis"];
    assert_eq!(blank.effort_options, None);
    assert_eq!(blank.default_effort, None);
    assert_eq!(blank.context_options, None);
    assert_eq!(blank.default_context, None);
    assert_eq!(blank.display_name.as_deref(), Some("Blank"));
    let off = &overrides["off-axis"];
    assert_eq!(off.effort_options, Some(vec!["low".into(), "high".into()]));
    assert_eq!(off.default_effort.as_deref(), Some("low"));
    assert_eq!(off.context_options, Some(vec!["200k".into(), "1m".into()]));
    assert_eq!(off.default_context.as_deref(), Some("200k"));
    assert_eq!(
        overrides["token-default"].default_context.as_deref(),
        Some("200k")
    );
    let damaged = &overrides["07929241"];
    assert_eq!(damaged.effort_options, None);
    assert_eq!(damaged.default_effort, None);
    assert_eq!(damaged.display_name.as_deref(), Some("Custom"));
}
