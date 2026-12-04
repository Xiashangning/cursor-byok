use super::*;
use crate::model::{ModelSelection, SelectionParameters};

fn selection(reasoning: Option<&str>) -> ModelSelection {
    ModelSelection::Local {
        id: "byok-model".into(),
        parameters: SelectionParameters {
            reasoning: reasoning.map(str::to_owned),
            ..Default::default()
        },
    }
}

#[test]
fn subagent_model_preferences_reach_runtime_without_implicit_explore_inheritance() {
    let resolved = ResolvedModel::new(selection(None), None);
    for (kind, model_id) in [
        ("inherit", None),
        ("disabled", None),
        ("model", Some("byok-other")),
    ] {
        let preference = inference_pb::RunInferenceResolvedSubagentModelOverride {
            subagent_type: "explore".into(),
            kind: kind.into(),
            model_id: model_id.map(str::to_owned),
        };
        let metadata = RunMetadata {
            subagent_model_overrides: vec![preference.clone()],
            ..Default::default()
        };
        let prompt = run_ready_with_metadata(&resolved, &metadata)
            .prompt_model_metadata
            .unwrap();
        assert_eq!(
            prompt.subagent_model_config.unwrap().overrides,
            vec![preference]
        );
    }
    let prompt = run_ready(&resolved).prompt_model_metadata.unwrap();
    assert_eq!(
        prompt.feature_flags["enableExploreParentModelInheritance"].value,
        Some(inference_pb::run_inference_flag_value::Value::BoolValue(
            false
        ))
    );
}
