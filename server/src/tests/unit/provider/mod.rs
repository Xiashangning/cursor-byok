use super::*;

#[test]
fn extra_params_override_effort_without_axis_validation() {
    for (field, original, replacement) in [
        (
            "reasoning_effort",
            serde_json::json!("low"),
            serde_json::json!("turbo"),
        ),
        (
            "reasoning",
            serde_json::json!({"effort":"low"}),
            serde_json::json!({"effort":"turbo"}),
        ),
        (
            "output_config",
            serde_json::json!({"effort":"low"}),
            serde_json::json!({"effort":"turbo"}),
        ),
    ] {
        let mut body = serde_json::json!({"model":"model"});
        body[field] = original;
        let mut extra = serde_json::json!({});
        extra[field] = replacement.clone();
        merge_extra_params(&mut body, &extra).unwrap();
        assert_eq!(body[field], replacement);
        assert_eq!(body["model"], "model");
    }
    let mut body = serde_json::json!({"model":"model"});
    assert!(merge_extra_params(&mut body, &serde_json::json!({"model":"other"})).is_err());
}

#[test]
fn extra_params_merge_nested_objects_and_replace_other_values() {
    let mut body = serde_json::json!({
        "model": "model",
        "reasoning": {"summary": "auto", "effort": "high"},
        "metadata": {"tags": ["generated"], "keep": true},
    });
    merge_extra_params(
        &mut body,
        &serde_json::json!({
            "reasoning": {"summary": "detailed"},
            "metadata": {"tags": ["custom"]},
        }),
    )
    .unwrap();
    assert_eq!(
        body["reasoning"],
        serde_json::json!({"summary": "detailed", "effort": "high"})
    );
    // Arrays replace as leaves; sibling keys of their parent object survive.
    assert_eq!(
        body["metadata"],
        serde_json::json!({"tags": ["custom"], "keep": true})
    );
    // Explicit null clears the generated subtree instead of merging into it.
    merge_extra_params(&mut body, &serde_json::json!({"reasoning": null})).unwrap();
    assert_eq!(body["reasoning"], serde_json::Value::Null);
    // A custom object replaces a generated non-object leaf.
    let mut body = serde_json::json!({"model": "model", "output_config": "generated"});
    merge_extra_params(
        &mut body,
        &serde_json::json!({"output_config": {"effort": "high"}}),
    )
    .unwrap();
    assert_eq!(body["output_config"], serde_json::json!({"effort": "high"}));
}

#[test]
fn sse_transport_errors_are_not_relabelled_as_parse_errors() {
    let error = map_sse_error(
        "test provider",
        eventsource_stream::EventStreamError::Transport(crate::Error::Provider(
            "connection closed".into(),
        )),
    );

    let crate::Error::Provider(message) = error else {
        panic!("transport error category must be preserved");
    };
    assert_eq!(message, "connection closed");
}

#[test]
fn provider_error_events_extract_flat_and_nested_messages() {
    assert_provider_error(
        "OpenAI Responses",
        serde_json::json!({
            "type": "error",
            "message": "Internal error during token generation"
        }),
        "OpenAI Responses error: Internal error during token generation",
    );
    assert_provider_error(
        "OpenAI Chat",
        serde_json::json!({
            "error": {"message": "quota exceeded", "type": "server_error"}
        }),
        "OpenAI Chat error: quota exceeded",
    );
    assert_provider_error(
        "Anthropic",
        serde_json::json!({
            "type": "error",
            "error": {"type": "overloaded_error", "message": "Overloaded"}
        }),
        "Anthropic error: Overloaded",
    );
    assert_provider_error(
        "OpenAI Responses",
        serde_json::json!({
            "type": "response.failed",
            "response": {"error": {"message": "generation failed"}}
        }),
        "OpenAI Responses error: generation failed",
    );
}

#[test]
fn successful_provider_events_are_not_errors() {
    assert!(provider_event_error(
        "OpenAI Responses",
        &serde_json::json!({"type": "response.completed", "error": null})
    )
    .is_none());
}

fn assert_provider_error(label: &str, value: serde_json::Value, expected: &str) {
    let Some(crate::Error::Provider(message)) = provider_event_error(label, &value) else {
        panic!("expected provider error");
    };
    assert_eq!(message, expected);
}
