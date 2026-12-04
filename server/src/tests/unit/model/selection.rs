use super::*;

#[test]
fn structured_selection_round_trip() {
    for value in [
        serde_json::json!({"kind":"local","id":"abcd1234","parameters":{"context":"200k","reasoning":"high","fast":false}}),
        serde_json::json!({"kind":"official","model":"unknown-model","parameters":{}}),
    ] {
        let selection: ModelSelection = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(selection).unwrap(), value);
    }
}

#[test]
fn selection_parameters_project_over_model_defaults() {
    let mut model = ModelSpec::new("provider-model");
    model.latency = ModelLatency::Fast;
    SelectionParameters {
        context: Some("1m".into()),
        reasoning: Some("high".into()),
        fast: Some(false),
    }
    .apply_to(&mut model);
    assert_eq!(model.context_window_tokens, Some(1_000_000));
    assert!(model.reasoning.enabled);
    assert!(!model.reasoning.explicitly_disabled);
    assert_eq!(model.reasoning.effort.as_deref(), Some("high"));
    assert_eq!(model.latency, ModelLatency::Standard);

    SelectionParameters {
        context: Some("not-a-token-count".into()),
        reasoning: Some("none".into()),
        fast: Some(true),
    }
    .apply_to(&mut model);
    assert_eq!(model.context_window_tokens, Some(1_000_000));
    assert!(!model.reasoning.enabled);
    assert!(model.reasoning.explicitly_disabled);
    assert_eq!(model.reasoning.effort, None);
    assert_eq!(model.latency, ModelLatency::Fast);
}
