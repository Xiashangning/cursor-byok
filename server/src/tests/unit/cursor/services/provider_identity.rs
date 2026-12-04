use super::*;
use crate::model::{ModelDirectory, Resolution};

#[test]
fn advertisements_and_variants_preserve_both_provider_identities() {
    let models: Vec<_> = ["first", "second"]
        .into_iter()
        .map(|provider| PluginModelDescriptor {
            id: ModelDirectory::plugin_model_id("dev.example", provider, "org/same"),
            plugin_id: "dev.example".into(),
            provider_id: provider.into(),
            model_id: "org/same".into(),
            display_name: "Same".into(),
            context_options: vec!["200k".into(), "1m".into()],
            effort_options: vec!["low".into(), "high".into()],
            ..Default::default()
        })
        .collect();
    let directory = ModelDirectory::new(&[], &models).unwrap();
    let available: Vec<_> = models
        .iter()
        .map(|model| available_plugin_model(model, None, None))
        .collect();
    let usable: Vec<_> = models.iter().map(usable_plugin_model).collect();
    // Exercise the actual wire encoding as well as the struct projections.
    let available = AvailableModelsAddition::decode(
        AvailableModelsAddition {
            model_names: models.iter().map(|model| model.id.clone()).collect(),
            models: available,
        }
        .encode_to_vec()
        .as_slice(),
    )
    .unwrap();
    let usable = UsableModelsAddition::decode(
        UsableModelsAddition { models: usable }
            .encode_to_vec()
            .as_slice(),
    )
    .unwrap();
    assert_ne!(available.model_names[0], available.model_names[1]);
    for (index, model) in models.iter().enumerate() {
        assert_eq!(available.model_names[index], model.id);
        assert_eq!(available.models[index].name, model.id);
        assert_eq!(
            available.models[index].server_model_name.as_deref(),
            Some(model.id.as_str())
        );
        assert_eq!(usable.models[index].model_id, model.id);
        assert_eq!(usable.models[index].display_model_id, model.id);
        for variant in &available.models[index].variants {
            for slug in [
                variant.legacy_slug.as_ref().unwrap(),
                variant.variant_string_representation.as_ref().unwrap(),
            ] {
                assert!(
                    matches!(directory.resolve_exact(slug), Resolution::Matched { id, .. } if id == model.id),
                    "{slug}"
                );
            }
        }
    }
    assert_eq!(
        default_model_details(&[], &models).unwrap().model_id,
        models[0].id
    );
    assert_eq!(default_model_response(&[], &models).model, models[0].id);
    assert_eq!(
        default_model_nudge_response(&[], &models).models_with_no_default_switch,
        available.model_names
    );
}
