use crate::model::{ModelDirectory, ModelSelection, Resolution};
use crate::plugin::PluginModelDescriptor;

fn descriptor(provider: &str, upstream: &str) -> PluginModelDescriptor {
    PluginModelDescriptor {
        id: ModelDirectory::plugin_model_id("dev.example", provider, upstream),
        plugin_id: "dev.example".into(),
        provider_id: provider.into(),
        model_id: upstream.into(),
        display_name: "Same name".into(),
        context_options: vec!["200k".into(), "1m".into()],
        effort_options: vec!["low".into(), "high".into()],
        ..Default::default()
    }
}

#[test]
fn tuple_identity_is_a_stable_six_hex_hash_and_provider_specific() {
    let mut identities = std::collections::HashSet::new();
    for plugin in ["dev.example", "other.plugin"] {
        for provider in ["first", "second"] {
            for upstream in [
                "org/same",
                " org/same ",
                "a:b/c-[context=x]\n模型",
                "a\nb",
                "a:b",
            ] {
                let id = ModelDirectory::plugin_model_id(plugin, provider, upstream);
                assert_eq!(id.len(), 6);
                assert!(
                    id.bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
                    "identity must be lowercase hex: {id}"
                );
                assert!(identities.insert(id));
            }
        }
    }
    assert_ne!(
        ModelDirectory::plugin_model_id("a", "b", "c:d"),
        ModelDirectory::plugin_model_id("a", "b:c", "d")
    );
}

#[test]
fn two_providers_with_the_same_model_are_selectable_and_names_are_ambiguous() {
    let first = descriptor("first", "org/same");
    let second = descriptor("second", "org/same");
    let directory = ModelDirectory::new(&[], &[first.clone(), second.clone()]).unwrap();
    for descriptor in [&first, &second] {
        assert!(
            matches!(directory.resolve(&descriptor.id), Resolution::Matched { id, .. } if id == descriptor.id)
        );
        let upper = descriptor.id.to_ascii_uppercase();
        assert_eq!(directory.resolve_exact(&upper), Resolution::NotFound);
    }
    for name in ["Same name", "org/same"] {
        assert!(
            matches!(directory.resolve(name), Resolution::Ambiguous { candidates } if candidates.len() == 2)
        );
    }
    let single = ModelDirectory::new(&[], std::slice::from_ref(&first)).unwrap();
    assert!(matches!(single.resolve("org/same"), Resolution::Matched { id, .. } if id == first.id));
}

fn wire_selection(directory: &ModelDirectory, input: &str) -> crate::Result<ModelSelection> {
    let request = crate::cursor::protocol::proto::agent::v1::AgentRunRequest {
        requested_model: Some(crate::cursor::protocol::proto::agent::v1::RequestedModel {
            model_id: input.into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    Ok(
        crate::api::cursor::bidi::requested_selection(directory, &request)?
            .expect("requested model is present"),
    )
}

#[test]
fn local_id_syntax_is_rejected_without_intercepting_ordinary_official_names() {
    let directory = ModelDirectory::default();
    for id in [
        "0a1b2c",
        "0a1b2c-200k-low",
        "0a1b2c[context=200k,reasoning=low,fast=true]",
    ] {
        let error = wire_selection(&directory, id).unwrap_err();
        let expected =
            format!("local model ID '{id}' is not configured; select an advertised model ID");
        assert!(
            matches!(&error, crate::Error::Config(message) if message == &expected),
            "{id}: {error}"
        );
    }
    for name in [
        "gpt-5",
        "claude-sonnet-4",
        "plugin-model",
        "plugins/gpt-5",
        "plugin:00:11:22",
        "deadbeef-official",
        "079292410",
        "org/model",
    ] {
        assert!(
            matches!(wire_selection(&directory, name).unwrap(), ModelSelection::Official { model, .. } if model == name)
        );
    }
    // Reserved IDs cannot be reinterpreted as a display/upstream alias.
    let named_like_old_id = descriptor("first", "0a1b2c");
    let directory = ModelDirectory::new(&[], &[named_like_old_id]).unwrap();
    let error = wire_selection(&directory, "0a1b2c").unwrap_err();
    assert!(
        matches!(
            &error,
            crate::Error::Config(message)
                if message == "local model ID '0a1b2c' is not configured; select an advertised model ID"
        ),
        "error: {error}"
    );
}
