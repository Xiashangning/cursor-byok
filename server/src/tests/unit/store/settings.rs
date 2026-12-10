use super::{
    AppApiSettings, CommitMode, CommitSettings, DesktopSettings, PluginModelOverride, ProxyMode,
    ProxySettingsInput, Store, PROXY_SETTINGS_KEY,
};
use crate::Error;

#[tokio::test]
async fn image_generation_preserves_only_credentials_for_the_same_destination() {
    use super::ImageGenerationSettingsInput;
    use crate::model::REDACTED_SECRET;
    let store = Store::connect("sqlite::memory:").await.unwrap();
    assert!(!store.image_generation_settings().await.unwrap().enabled());
    let input = |url: &str, model: &str, key: &str| ImageGenerationSettingsInput {
        base_url: url.into(),
        model: model.into(),
        api_key: key.into(),
    };
    let url = "http://127.0.0.1:12345/v1";
    for invalid in [
        input(url, "image", ""),
        input(url, "image", REDACTED_SECRET),
        input("file:///tmp/images", "image", "key"),
        input("https://user:pass@example.org", "image", "key"),
    ] {
        assert!(store.set_image_generation_settings(invalid).await.is_err());
    }
    let saved = store
        .set_image_generation_settings(input(url, "image", "first-key"))
        .await
        .unwrap();
    assert_eq!(saved.api_key, REDACTED_SECRET);
    assert_eq!(store.image_generation_settings().await.unwrap(), saved);
    store
        .set_image_generation_settings(input(url, "another", REDACTED_SECRET))
        .await
        .unwrap();
    assert!(store
        .set_image_generation_settings(input("https://other.invalid", "image", REDACTED_SECRET))
        .await
        .is_err());
    let secret = store.image_generation_settings_secret().await.unwrap();
    assert_eq!(
        (
            secret.model.as_str(),
            secret.api_key.as_str(),
            secret.base_url.as_str()
        ),
        ("another", "first-key", url)
    );
    store
        .set_image_generation_settings(input(url, "another", "second-key"))
        .await
        .unwrap();
    assert_eq!(
        store
            .image_generation_settings_secret()
            .await
            .unwrap()
            .api_key,
        "second-key"
    );
    store
        .set_image_generation_settings(Default::default())
        .await
        .unwrap();
    let cleared = store.image_generation_settings_secret().await.unwrap();
    assert!(!cleared.enabled());
    assert!(cleared.api_key.is_empty());
}

/// The `outbound_proxy` row exactly as builds before the `system` -> `default`
/// rename wrote it.
const LEGACY_PROXY_ROW: &str =
    r#"{"mode":"system","address":"","auth_enabled":false,"username":"","password":""}"#;

#[test]
fn default_proxy_mode_uses_the_default_wire_value() {
    assert_eq!(ProxyMode::default(), ProxyMode::Default);
    assert_eq!(
        serde_json::to_string(&ProxyMode::default()).unwrap(),
        "\"default\""
    );
    assert_eq!(
        serde_json::from_str::<ProxyMode>("\"default\"").unwrap(),
        ProxyMode::Default
    );
    assert!(serde_json::from_str::<ProxyMode>("\"system\"").is_err());
}

#[tokio::test]
async fn plugin_model_override_round_trips_and_drops_empty_entries() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let model_id = "07929241";
    assert!(store.plugin_model_overrides().await.unwrap().is_empty());

    store
        .set_plugin_model_override(
            model_id,
            PluginModelOverride {
                display_name: Some("  Kimi K2 ".into()),
                tooltip: Some("   ".into()),
                effort_options: Some(vec!["low".into(), " ".into()]),
                context_options: Some(Vec::new()),
                max_output_tokens: Some(0),
                default_effort: Some(" HIGH ".into()),
                default_context: Some(" 1M ".into()),
                fast_model_id: Some("  ".into()),
                supports_images: None,
                custom_headers_enabled: Some(true),
                custom_headers: Some(std::collections::HashMap::from([(
                    "X-Test".into(),
                    "1".into(),
                )])),
                extra_params_enabled: Some(true),
                extra_params: Some(serde_json::json!({"temperature": 0.2})),
            },
        )
        .await
        .unwrap();
    let overrides = store.plugin_model_overrides().await.unwrap();
    // 轴归一后为 ["low"]:"high" 在白名单但不在轴上,默认档位锚定轴首项 "low"
    // (与内置模型保存同规则:默认值有效则保留,否则取最终轴首项)。
    assert_eq!(
        overrides.get(model_id),
        Some(&PluginModelOverride {
            display_name: Some("Kimi K2".into()),
            tooltip: None,
            effort_options: Some(vec!["low".into()]),
            context_options: None,
            max_output_tokens: None,
            default_effort: Some("low".into()),
            default_context: Some("1m".into()),
            fast_model_id: None,
            supports_images: None,
            custom_headers_enabled: Some(true),
            custom_headers: Some(std::collections::HashMap::from([(
                "X-Test".into(),
                "1".into()
            )])),
            extra_params_enabled: Some(true),
            extra_params: Some(serde_json::json!({"temperature": 0.2})),
        })
    );

    store
        .set_plugin_model_override(model_id, PluginModelOverride::default())
        .await
        .unwrap();
    assert!(store.plugin_model_overrides().await.unwrap().is_empty());
}

/// 显式空 Effort 轴或未提供轴都不形成 effort 覆盖;即使同时携带
/// 默认值,store 也只保存 None,绝不写入宿主五档。其他覆盖存在时条目保留。
#[tokio::test]
async fn plugin_effort_empty_axis_resets_axis_and_default() {
    let database = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        database.path().join("test.db").display()
    ))
    .await
    .unwrap();
    let model_id = "07929241";

    for effort_options in [Some(Vec::new()), None] {
        store
            .set_plugin_model_override(
                model_id,
                PluginModelOverride {
                    display_name: Some("Custom".into()),
                    effort_options,
                    default_effort: Some("high".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let overrides = store.plugin_model_overrides().await.unwrap();
        let kept = overrides
            .get(model_id)
            .expect("the display-name override keeps the entry");
        assert_eq!(kept.effort_options, None);
        assert_eq!(kept.default_effort, None);
    }

    // 空轴是唯一覆盖时,条目整体删除。
    store
        .set_plugin_model_override(
            model_id,
            PluginModelOverride {
                effort_options: Some(Vec::new()),
                default_effort: Some("high".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(store.plugin_model_overrides().await.unwrap().is_empty());
}

#[tokio::test]
async fn commit_locale_and_integration_preference_round_trip_without_losing_plugin_settings() {
    use super::{CommitPromptLocale, CommitSettings};
    let store = Store::connect("sqlite::memory:").await.unwrap();
    assert!(store.cursor_takeover_enabled().await.unwrap());
    let id = "07929241";
    let over = PluginModelOverride {
        display_name: Some("Custom".into()),
        ..Default::default()
    };
    store
        .set_plugin_model_override(id, over.clone())
        .await
        .unwrap();
    store
        .set_disabled_plugin_models(&std::collections::HashSet::from([id.to_owned()]))
        .await
        .unwrap();
    let settings = CommitSettings {
        mode: CommitMode::Direct,
        model_id: String::new(),
        parameters: Default::default(),
        prompt: String::new(),
        prompt_locale: CommitPromptLocale::EnUs,
    };
    store.set_commit_settings(settings.clone()).await.unwrap();
    store.set_cursor_takeover_enabled(false).await.unwrap();
    assert_eq!(store.commit_settings().await.unwrap(), settings);
    assert_eq!(
        settings.effective_prompt(),
        super::DEFAULT_COMMIT_PROMPT_EN_US.trim()
    );
    assert!(!store.cursor_takeover_enabled().await.unwrap());
    assert!(store.disabled_plugin_models().await.unwrap().contains(id));
    assert_eq!(
        store.plugin_model_overrides().await.unwrap().get(id),
        Some(&over)
    );
    store
        .set_disabled_plugin_models(&std::collections::HashSet::new())
        .await
        .unwrap();
    assert!(store.disabled_plugin_models().await.unwrap().is_empty());
    for locale in [CommitPromptLocale::EnUs, CommitPromptLocale::ZhCn] {
        let custom = CommitSettings {
            prompt: " custom ".into(),
            prompt_locale: locale,
            ..Default::default()
        };
        assert_eq!(
            store
                .set_commit_settings(custom)
                .await
                .unwrap()
                .effective_prompt(),
            "custom"
        );
    }
}

/// 清空插件只删除该插件的模型开关、模型覆盖与账号停用标记,其他插件保持原样。
#[tokio::test]
async fn clearing_plugin_settings_keeps_other_plugins() {
    use std::collections::HashSet;
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let cleared = "07929241";
    let kept = "7b3a6f3a";
    for id in [cleared, kept] {
        store
            .set_plugin_model_override(
                id,
                PluginModelOverride {
                    display_name: Some("Custom".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        store
            .set_disabled_plugin_models(&std::collections::HashSet::from([id.to_owned()]))
            .await
            .unwrap();
    }
    store
        .set_disabled_plugin_accounts(&HashSet::from([
            "account-a".to_owned(),
            "account-b".to_owned(),
        ]))
        .await
        .unwrap();

    store
        .clear_plugin_settings(&[cleared.to_owned()], &["account-a".to_owned()])
        .await
        .unwrap();

    assert_eq!(
        store.disabled_plugin_models().await.unwrap(),
        HashSet::from([kept.to_owned()])
    );
    assert_eq!(
        store
            .plugin_model_overrides()
            .await
            .unwrap()
            .into_keys()
            .collect::<Vec<_>>(),
        vec![kept]
    );
    assert_eq!(
        store.disabled_plugin_accounts().await.unwrap(),
        HashSet::from(["account-b".to_owned()])
    );
}

#[tokio::test]
async fn unreadable_proxy_rows_require_explicit_replacement() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    for row in [
        LEGACY_PROXY_ROW,
        "not json",
        r#"{"mode":"default","address":5,"auth_enabled":false,"username":"","password":""}"#,
    ] {
        Store::write_setting(store.pool(), PROXY_SETTINGS_KEY, row)
            .await
            .unwrap();
        let error = store.proxy_settings().await.unwrap_err();
        assert!(error.to_string().contains("outbound_proxy"), "{error}");
        // A partial save cannot recover a missing password from a corrupt row.
        assert!(store
            .set_proxy_settings(ProxySettingsInput {
                mode: ProxyMode::Custom,
                address: "http://localhost:7890".into(),
                auth_enabled: true,
                username: "alice".into(),
                password: None,
            })
            .await
            .is_err());
        assert_eq!(
            store
                .read_setting(PROXY_SETTINGS_KEY)
                .await
                .unwrap()
                .as_deref(),
            Some(row)
        );
        store
            .replace_proxy_settings(ProxySettingsInput::default())
            .await
            .unwrap();
        assert_eq!(
            store.proxy_settings_secret().await.unwrap().mode,
            ProxyMode::Default
        );
        assert!(!store.proxy_settings().await.unwrap().has_password);
    }
}

#[tokio::test]
async fn complete_proxy_replacement_uses_only_the_supplied_credentials() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    Store::write_setting(store.pool(), PROXY_SETTINGS_KEY, "not json")
        .await
        .unwrap();
    let saved = store
        .replace_proxy_settings(ProxySettingsInput {
            mode: ProxyMode::Custom,
            address: " http://localhost:7890 ".into(),
            auth_enabled: true,
            username: " alice ".into(),
            password: Some("new-secret".into()),
        })
        .await
        .unwrap();
    assert_eq!(saved.mode, ProxyMode::Custom);
    assert_eq!(saved.address, "http://localhost:7890");
    assert_eq!(saved.username, "alice");
    assert!(saved.has_password);
    assert_eq!(
        store.proxy_settings_secret().await.unwrap().password,
        "new-secret"
    );
    store
        .replace_proxy_settings(ProxySettingsInput {
            mode: ProxyMode::Custom,
            address: "http://localhost:7890".into(),
            auth_enabled: true,
            username: "alice".into(),
            password: Some(String::new()),
        })
        .await
        .unwrap();
    assert!(store
        .proxy_settings_secret()
        .await
        .unwrap()
        .password
        .is_empty());
}

#[tokio::test]
async fn invalid_proxy_replacement_keeps_the_existing_row_unchanged() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let valid = r#"{"mode":"custom","address":"http://localhost:7890","auth_enabled":true,"username":"alice","password":"kept"}"#;
    for row in [LEGACY_PROXY_ROW, valid] {
        Store::write_setting(store.pool(), PROXY_SETTINGS_KEY, row)
            .await
            .unwrap();
        for (input, expected) in [
            (
                ProxySettingsInput {
                    mode: ProxyMode::Custom,
                    address: "not a URL".into(),
                    ..Default::default()
                },
                "invalid proxy address: relative URL without a base",
            ),
            (
                ProxySettingsInput {
                    mode: ProxyMode::Custom,
                    address: "file:///tmp/proxy".into(),
                    ..Default::default()
                },
                "proxy address must use http, https, socks5, or socks5h",
            ),
            (
                ProxySettingsInput {
                    mode: ProxyMode::Custom,
                    address: "http://localhost:7890".into(),
                    auth_enabled: true,
                    password: None,
                    ..Default::default()
                },
                "complete proxy replacement requires an explicit password when authentication is enabled",
            ),
        ] {
            let error = store.replace_proxy_settings(input).await.unwrap_err();
            assert!(
                matches!(&error, Error::Config(message) if message == expected),
                "{error}"
            );
            assert_eq!(
                store
                    .read_setting(PROXY_SETTINGS_KEY)
                    .await
                    .unwrap()
                    .as_deref(),
                Some(row)
            );
        }
    }
}

#[tokio::test]
async fn complete_proxy_save_can_overwrite_a_corrupt_row() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    Store::write_setting(store.pool(), PROXY_SETTINGS_KEY, "not json")
        .await
        .unwrap();
    store
        .set_proxy_settings(ProxySettingsInput::default())
        .await
        .unwrap();
    assert_eq!(
        store.proxy_settings().await.unwrap().mode,
        ProxyMode::Default
    );
}

#[tokio::test]
async fn authenticated_partial_save_with_a_password_overwrites_a_corrupt_row() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    Store::write_setting(store.pool(), PROXY_SETTINGS_KEY, "not json")
        .await
        .unwrap();
    store
        .set_proxy_settings(ProxySettingsInput {
            mode: ProxyMode::Custom,
            address: "http://localhost:7890".into(),
            auth_enabled: true,
            username: "alice".into(),
            password: Some("new-secret".into()),
        })
        .await
        .unwrap();
    let secret = store.proxy_settings_secret().await.unwrap();
    assert_eq!(secret.address, "http://localhost:7890");
    assert_eq!(secret.username, "alice");
    assert_eq!(secret.password, "new-secret");
}

#[tokio::test]
async fn partial_proxy_save_treats_an_explicit_empty_password_as_preserve() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    store
        .set_proxy_settings(ProxySettingsInput {
            mode: ProxyMode::Custom,
            address: "http://localhost:7890".into(),
            auth_enabled: true,
            username: "alice".into(),
            password: Some("kept".into()),
        })
        .await
        .unwrap();
    store
        .set_proxy_settings(ProxySettingsInput {
            mode: ProxyMode::Custom,
            address: "http://localhost:7891".into(),
            auth_enabled: true,
            username: "alice".into(),
            password: Some(String::new()),
        })
        .await
        .unwrap();
    let secret = store.proxy_settings_secret().await.unwrap();
    assert_eq!(secret.address, "http://localhost:7891");
    assert_eq!(secret.password, "kept");
}

#[tokio::test]
async fn proxy_authentication_disabled_clears_the_password() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    store
        .set_proxy_settings(ProxySettingsInput {
            mode: ProxyMode::Custom,
            address: "http://localhost:7890".into(),
            auth_enabled: true,
            username: "alice".into(),
            password: Some("secret".into()),
        })
        .await
        .unwrap();
    let saved = store
        .set_proxy_settings(ProxySettingsInput::default())
        .await
        .unwrap();
    assert!(!saved.has_password);
    assert!(store
        .proxy_settings_secret()
        .await
        .unwrap()
        .password
        .is_empty());
    for address in ["invalid", "file:///tmp/proxy", "ftp://localhost"] {
        assert!(store
            .set_proxy_settings(ProxySettingsInput {
                mode: ProxyMode::Custom,
                address: address.into(),
                ..Default::default()
            })
            .await
            .is_err());
    }
}

#[tokio::test]
async fn single_port_updates_preserve_the_other_port() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let (service, proxy) = tokio::join!(store.set_service_port(40123), store.set_proxy_port(40234));
    service.unwrap();
    proxy.unwrap();
    assert_eq!(
        store.port_settings().await.unwrap(),
        super::PortSettings {
            proxy_port: 40234,
            service_port: 40123
        }
    );
}

#[test]
fn desktop_settings_without_ui_preferences_keep_dark_and_system() {
    let settings: DesktopSettings =
        serde_json::from_str(r#"{"silent_start":true,"show_dock_icon":false}"#).unwrap();

    assert_eq!(
        settings,
        DesktopSettings {
            silent_start: true,
            show_dock_icon: false,
            theme: "default-dark".into(),
            locale: "system".into(),
        }
    );
}

#[tokio::test]
async fn desktop_settings_round_trip_ui_preferences() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    assert_eq!(
        store.desktop_settings().await.unwrap(),
        DesktopSettings::default()
    );

    let saved = DesktopSettings {
        silent_start: true,
        show_dock_icon: false,
        theme: "default-light".into(),
        locale: "zh-CN".into(),
    };
    store.set_desktop_settings(saved.clone()).await.unwrap();

    assert_eq!(store.desktop_settings().await.unwrap(), saved);
}

#[test]
fn commit_mode_round_trips_and_removed_modes_are_rejected() {
    for (mode, wire) in [
        (CommitMode::Direct, "\"direct\""),
        (CommitMode::Custom, "\"custom\""),
    ] {
        assert_eq!(serde_json::to_string(&mode).unwrap(), wire);
        assert_eq!(serde_json::from_str::<CommitMode>(wire).unwrap(), mode);
    }
    // The removed destinations are not silently migrated to `direct`.
    for removed in ["\"public\"", "\"third_party\""] {
        assert!(
            serde_json::from_str::<CommitMode>(removed).is_err(),
            "{removed} must be rejected, not mapped to another destination"
        );
    }
    let legacy: CommitSettings = serde_json::from_str(
        r#"{"model_id":"official-model","parameters":{"context":"1m"},"prompt":"keep","prompt_locale":"en-US"}"#,
    )
    .unwrap();
    assert_eq!(legacy.mode, CommitMode::Direct);
    assert!(legacy.is_direct());
    // A whole stored row keeps failing, so a stale row surfaces as an error
    // instead of routing somewhere the user did not choose.
    assert!(serde_json::from_str::<CommitSettings>(r#"{"mode":"public"}"#).is_err());
    assert!(serde_json::from_str::<CommitSettings>(r#"{"mode":"third_party"}"#).is_err());
}

#[tokio::test]
async fn direct_does_not_persist_a_model_selection() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let saved = store
        .set_commit_settings(CommitSettings {
            mode: CommitMode::Direct,
            model_id: "official-model".into(),
            parameters: crate::model::SelectionParameters {
                context: Some("1m".into()),
                ..Default::default()
            },
            prompt: "keep".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(saved.mode, CommitMode::Direct);
    assert!(
        saved.model_id.is_empty(),
        "direct must not keep a model selection"
    );
    assert_eq!(saved.parameters, Default::default());
    assert_eq!(saved.prompt, "keep");
}

#[tokio::test]
async fn custom_requires_an_explicit_model_before_persisting() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    for model_id in ["", "  "] {
        let error = store
            .set_commit_settings(CommitSettings {
                mode: CommitMode::Custom,
                model_id: model_id.into(),
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert!(
            matches!(error, crate::Error::Config(_)),
            "{model_id:?}: {error}"
        );
        assert!(
            store.commit_settings().await.unwrap().is_direct(),
            "a rejected custom selection must not overwrite direct settings"
        );
    }
}

#[tokio::test]
async fn custom_persists_the_normalized_identity_it_was_given() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let saved = store
        .set_commit_settings(CommitSettings {
            mode: CommitMode::Custom,
            model_id: "  plugin:6162:70:6d  ".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(saved.mode, CommitMode::Custom);
    assert_eq!(saved.model_id, "plugin:6162:70:6d");
}

#[test]
fn removed_commit_modes_are_not_accepted_on_write() {
    // `deny_unknown_fields` is not used, so the exact failure is at the enum.
    let error = serde_json::from_str::<CommitSettings>(r#"{"mode":"public","prompt":"x"}"#)
        .expect_err("public is not a Commit mode");
    assert!(error.to_string().contains("unknown variant"), "{error}");
}

#[tokio::test]
async fn commit_selection_waits_for_write_ownership_before_validation() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let write = store.writes.lock().await;
    store.pool().close().await;
    let save = store.set_commit_settings(CommitSettings {
        mode: CommitMode::Custom,
        model_id: "missing".into(),
        ..Default::default()
    });
    tokio::pin!(save);
    assert!(futures_util::poll!(&mut save).is_pending());
    drop(write);
    assert!(save.await.is_err());
}

#[tokio::test]
async fn app_api_settings_default_to_disabled_and_persist() {
    let directory = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", directory.path().join("test.db").display());
    let store = Store::connect(&url).await.unwrap();

    assert_eq!(
        store.app_api_settings().await.unwrap(),
        AppApiSettings { enabled: false }
    );
    let enabled = AppApiSettings { enabled: true };
    assert_eq!(store.set_app_api_settings(enabled).await.unwrap(), enabled);
    // 重新连接后读到同一个开关。
    assert_eq!(
        Store::connect(&url)
            .await
            .unwrap()
            .app_api_settings()
            .await
            .unwrap(),
        enabled
    );
}

/// Two interleaved proxy saves must not lose the password. Save 1 changes
/// the address keeping the stored password; save 2 sets a new password.
/// Whichever save lands last must have read the other's write, so the new
/// password always survives. (Runs many truly concurrent iterations so the
/// stale-read window is hit reliably if the read ever moves outside the
/// write lock.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_proxy_saves_do_not_lose_the_password() {
    let input = |address: &str, password: Option<&str>| ProxySettingsInput {
        mode: ProxyMode::Custom,
        address: address.into(),
        auth_enabled: true,
        username: "alice".into(),
        password: password.map(Into::into),
    };
    for _ in 0..20 {
        let store = Store::connect("sqlite::memory:").await.unwrap();
        store
            .set_proxy_settings(input("http://start:0", None))
            .await
            .unwrap();

        let first = store.clone();
        let second = store.clone();
        let (save_a, save_b) = tokio::join!(
            tokio::spawn(async move {
                first
                    .set_proxy_settings(input("http://a:1", None))
                    .await
                    .unwrap()
            }),
            tokio::spawn(async move {
                second
                    .set_proxy_settings(input("http://b:2", Some("new")))
                    .await
                    .unwrap()
            }),
        );
        save_a.unwrap();
        save_b.unwrap();

        // The new password must survive; a save that read the state before
        // the other's write would clobber it back to the empty password.
        let secret = store.proxy_settings_secret().await.unwrap();
        assert_eq!(secret.password, "new");
        assert!(secret.auth_enabled);
        assert!(
            matches!(secret.address.as_str(), "http://a:1" | "http://b:2"),
            "unexpected address: {}",
            secret.address
        );
    }
}
