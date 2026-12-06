use super::*;
use crate::local_loop::protocol_projection::model_request;
use crate::model::{ContentPart, ModelSpec, ProjectedContent};

fn core_message(
    role: inference_pb::InferenceMessageRole,
    content: inference_pb::inference_core_message::Content,
) -> inference_pb::InferenceCoreMessage {
    inference_pb::InferenceCoreMessage {
        role: role as i32,
        content: Some(content),
        ..Default::default()
    }
}

fn text(value: &str) -> inference_pb::inference_core_message::Content {
    inference_pb::inference_core_message::Content::Text(value.into())
}

fn json_input(value: &serde_json::Value) -> prost_types::Value {
    let kind = match value {
        serde_json::Value::Null => prost_types::value::Kind::NullValue(0),
        serde_json::Value::Bool(value) => prost_types::value::Kind::BoolValue(*value),
        serde_json::Value::Number(value) => {
            prost_types::value::Kind::NumberValue(value.as_f64().unwrap())
        }
        serde_json::Value::String(value) => prost_types::value::Kind::StringValue(value.clone()),
        serde_json::Value::Array(values) => {
            prost_types::value::Kind::ListValue(prost_types::ListValue {
                values: values.iter().map(json_input).collect(),
            })
        }
        serde_json::Value::Object(values) => {
            prost_types::value::Kind::StructValue(prost_types::Struct {
                fields: values
                    .iter()
                    .map(|(key, value)| (key.clone(), json_input(value)))
                    .collect(),
            })
        }
    };
    prost_types::Value { kind: Some(kind) }
}

#[test]
fn does_not_duplicate_result_text_mirrored_in_experimental_content() {
    let request = inference_pb::InferenceStreamRequest {
        messages: vec![inference_pb::InferenceCoreMessage {
            role: inference_pb::InferenceMessageRole::Tool as i32,
            content: Some(inference_pb::inference_core_message::Content::ToolContent(
                inference_pb::InferenceToolResultContent {
                    parts: vec![inference_pb::InferenceToolResultPart {
                        tool_call_id: "call-1".into(),
                        tool_name: "TodoWrite".into(),
                        result: Some(prost_types::Value {
                            kind: Some(prost_types::value::Kind::StringValue("tool output".into())),
                        }),
                        experimental_content: vec![inference_pb::InferenceContentPart {
                            part: Some(inference_pb::inference_content_part::Part::Text(
                                inference_pb::InferenceTextPart {
                                    text: "tool output".into(),
                                    provider_options: None,
                                },
                            )),
                        }],
                        ..Default::default()
                    }],
                },
            )),
            ..Default::default()
        }],
        ..Default::default()
    };

    let mapped = model_request(&request, &ModelSpec::new("model-a")).unwrap();
    let ProjectedContent::ToolResult(result) = &mapped.history[0].content else {
        panic!("tool output should map to a tool result");
    };
    assert_eq!(result.text_view(), "tool output");
    assert_eq!(
        result.provider_parts,
        vec![crate::model::ContentPart::Text {
            text: "tool output".into()
        }]
    );
}

#[test]
fn tool_results_project_to_plaintext_or_json_text() {
    for (tool_name, result, expected, is_error) in [
        (
            "ReadFile",
            serde_json::json!({
                "content": [
                    {"type": "text", "text": "first line"},
                    {"type": "text", "text": "second line"}
                ],
                "isError": false
            }),
            serde_json::json!("first line\n\nsecond line"),
            false,
        ),
        (
            "Shell",
            serde_json::json!({
                "content": [{"type": "text", "text": "shell output"}],
                "isError": true
            }),
            serde_json::json!("shell output"),
            true,
        ),
        (
            "AnyTool",
            serde_json::json!("plain output"),
            serde_json::json!("plain output"),
            false,
        ),
        (
            "UnknownTool",
            serde_json::json!({"structured": {"value": 7}}),
            serde_json::json!({"structured": {"value": 7.0}}),
            false,
        ),
    ] {
        let request = inference_pb::InferenceStreamRequest {
            messages: vec![inference_pb::InferenceCoreMessage {
                role: inference_pb::InferenceMessageRole::Tool as i32,
                content: Some(inference_pb::inference_core_message::Content::ToolContent(
                    inference_pb::InferenceToolResultContent {
                        parts: vec![inference_pb::InferenceToolResultPart {
                            tool_call_id: "call-1".into(),
                            tool_name: tool_name.into(),
                            result: Some(json_input(&result)),
                            ..Default::default()
                        }],
                    },
                )),
                ..Default::default()
            }],
            ..Default::default()
        };

        let mapped = model_request(&request, &ModelSpec::new("model-a")).unwrap();
        let ProjectedContent::ToolResult(result) = &mapped.history[0].content else {
            panic!("{tool_name} result should map to a tool result");
        };
        let text = result.text_view();
        let actual = serde_json::from_str::<serde_json::Value>(&text)
            .unwrap_or(serde_json::Value::String(text));
        assert_eq!(actual, expected, "{tool_name}");
        assert_eq!(result.is_error, is_error, "{tool_name}");
    }
}

#[test]
fn preserves_rendered_image_content_for_provider_history() {
    let request = inference_pb::InferenceStreamRequest {
        messages: vec![inference_pb::InferenceCoreMessage {
            role: inference_pb::InferenceMessageRole::Tool as i32,
            content: Some(inference_pb::inference_core_message::Content::ToolContent(
                inference_pb::InferenceToolResultContent {
                    parts: vec![inference_pb::InferenceToolResultPart {
                        tool_call_id: "call-image".into(),
                        tool_name: "ComputerUse".into(),
                        result: Some(json_input(&serde_json::json!({
                            "content": [
                                {"type": "text", "text": "screenshot"},
                                {"type": "image", "data": "aGk=", "mimeType": "image/png"}
                            ],
                            "isError": false
                        }))),
                        ..Default::default()
                    }],
                },
            )),
            ..Default::default()
        }],
        ..Default::default()
    };

    let mapped = model_request(&request, &ModelSpec::new("model-a")).unwrap();
    let ProjectedContent::ToolResult(result) = &mapped.history[0].content else {
        panic!("image result should map to a tool result");
    };
    assert_eq!(result.text_view(), "screenshot");
    assert!(result.parts.iter().any(|part| {
        matches!(
            part,
            crate::model::ToolResultPart::Image { image }
                if matches!(image, crate::model::ToolResultImage::Data { data, mime_type }
                    if data == b"hi" && mime_type == "image/png")
        )
    }));
    assert!(result.provider_parts.iter().any(|part| {
        matches!(
            part,
            crate::model::ContentPart::Image { data, mime_type }
                if data == b"hi" && mime_type == "image/png"
        )
    }));
}

#[tokio::test]
async fn aborted_finish_reports_aborted_without_leaking_invocations() {
    let run = RunRecord::test();
    let started = run.admit_invoke("wire", 1).await.unwrap();
    assert_eq!(
        run.finish_run(&inference_pb::RunInferenceFinishRun {
            aborted: true,
            ..Default::default()
        })
        .await,
        ("aborted", vec!["wire".into()])
    );
    assert!(started.cancel.is_cancelled());
}

#[tokio::test]
async fn cancel_is_idempotent_and_a_wire_id_cannot_be_reused() {
    let run = RunRecord::test();
    let started = run.admit_invoke("wire", 7).await.unwrap();
    assert_eq!(run.cancel_invocation("wire").await, Some("cancelled"));
    assert!(started.cancel.is_cancelled());
    assert_eq!(
        run.cancel_invocation("wire").await,
        Some("already_cancelled")
    );
    assert_eq!(
        run.admit_invoke("wire", 8).await.unwrap_err(),
        "protocol-error"
    );
    run.complete_invocation("wire", started.generation).await;
    assert_eq!(
        run.cancel_invocation("wire").await,
        Some("already_cancelled")
    );
}

#[tokio::test]
async fn an_old_completion_cannot_remove_another_invocation() {
    let run = RunRecord::test();
    let old = run.admit_invoke("old", 1).await.unwrap();
    let current = run.admit_invoke("current", 2).await.unwrap();
    run.complete_invocation("old", old.generation).await;
    assert!(!old.cancel.is_cancelled());
    assert!(!current.cancel.is_cancelled());
    assert!(run.state.lock().await.invocations.contains_key("current"));
    run.complete_invocation("current", old.generation).await;
    assert!(run.state.lock().await.invocations.contains_key("current"));
}

#[tokio::test]
async fn concurrent_invoke_and_finish_have_no_uncancelled_post_finish_dispatch() {
    for generation in 0..100 {
        let run = Arc::new(RunRecord::test());
        let barrier = Arc::new(tokio::sync::Barrier::new(3));
        let invoke = {
            let run = Arc::clone(&run);
            let barrier = Arc::clone(&barrier);
            tokio::spawn(async move {
                barrier.wait().await;
                run.admit_invoke("wire", generation).await
            })
        };
        let finish = {
            let run = Arc::clone(&run);
            let barrier = Arc::clone(&barrier);
            tokio::spawn(async move {
                barrier.wait().await;
                run.finish().await
            })
        };
        barrier.wait().await;
        let admitted = invoke.await.unwrap();
        let (status, cancelled) = finish.await.unwrap();
        assert_eq!(status, "finished");
        match admitted {
            Ok(started) => {
                assert_eq!(cancelled, ["wire"]);
                assert!(started.cancel.is_cancelled());
            }
            Err(code) => {
                assert_eq!(code, "invocation-finished");
                assert!(cancelled.is_empty());
            }
        }
        assert!(run.state.lock().await.invocations.is_empty());
    }
}

#[tokio::test]
async fn late_completion_from_a_closed_lifecycle_cannot_touch_the_new_lifecycle() {
    let old = RunRecord::test();
    let old_invocation = old.admit_invoke("wire-0", 1).await.unwrap();
    old.close().await;
    assert!(old_invocation.cancel.is_cancelled());
    assert_eq!(
        old.admit_invoke("wire-late", 3).await.unwrap_err(),
        "invocation-finished"
    );

    let new = RunRecord::test();
    let new_invocation = new.admit_invoke("wire-0", 2).await.unwrap();
    old.complete_invocation("wire-0", old_invocation.generation)
        .await;
    assert!(!new_invocation.cancel.is_cancelled());
    assert!(new.state.lock().await.invocations.contains_key("wire-0"));
}

#[test]
fn preserves_raw_base64_inference_images_and_repeated_history() {
    use inference_pb::{inference_content_part::Part, inference_core_message::Content};
    let image = inference_pb::InferenceContentPart {
        part: Some(Part::Image(inference_pb::InferenceImagePart {
            data: "aGk=".into(),
            mime_type: Some("image/png".into()),
            ..Default::default()
        })),
    };
    let request = inference_pb::InferenceStreamRequest {
        messages: vec![core_message(
            inference_pb::InferenceMessageRole::User,
            Content::Parts(inference_pb::InferenceContentParts { parts: vec![image] }),
        )],
        ..Default::default()
    };
    let first = model_request(&request, &ModelSpec::new("model-a")).unwrap();
    assert!(
        matches!(&first.history[0].content, ProjectedContent::Parts(parts)
        if matches!(&parts[0], ContentPart::Image { mime_type, data } if mime_type == "image/png" && data == b"hi"))
    );
    let mut next = request.clone();
    next.messages.push(core_message(
        inference_pb::InferenceMessageRole::User,
        text("describe the screenshot"),
    ));
    let next = model_request(&next, &ModelSpec::new("model-a")).unwrap();
    assert_eq!(
        serde_json::to_value(&first.history).unwrap(),
        serde_json::to_value(&next.history[..1]).unwrap()
    );
}

#[test]
fn resolves_requested_subagent_preferences_and_rejects_unknown_models() {
    use inference_pb::run_inference_subagent_model_override::Selection;
    let catalog = crate::model::ModelDirectory::new(
        &[crate::model::ModelConfig {
            model_hash: "child-model".into(),
            model_id: "upstream".into(),
            base_url: "https://example.org".into(),
            api_key: "test".into(),
            ..Default::default()
        }],
        &[],
    )
    .unwrap();
    let preference = |selection| inference_pb::RunInferenceSubagentModelOverride {
        subagent_type: "explore".into(),
        selection: Some(selection),
    };
    let preferences = vec![
        preference(Selection::Inherit(true)),
        preference(Selection::Disabled(true)),
        preference(Selection::Model(inference_pb::InferenceRequestedModel {
            model_id: "child-model".into(),
            ..Default::default()
        })),
    ];
    let resolved = resolve_subagent_model_overrides(&preferences, &catalog).unwrap();
    assert_eq!(
        resolved
            .iter()
            .map(|item| item.kind.as_str())
            .collect::<Vec<_>>(),
        ["inherit", "disabled", "model"]
    );
    assert_eq!(resolved[2].model_id.as_deref(), Some("child-model"));
    assert!(resolve_subagent_model_overrides(
        &[preference(Selection::Model(
            inference_pb::InferenceRequestedModel {
                model_id: "missing-model".into(),
                ..Default::default()
            }
        ))],
        &catalog
    )
    .is_err());
}

#[test]
fn subagent_preferences_resolve_exact_and_parameterized_models() {
    let catalog = crate::model::ModelDirectory::new(
        &[crate::model::ModelConfig {
            model_hash: "child".into(),
            fast_model_id: "upstream-fast".into(),
            model_id: "upstream".into(),
            base_url: "https://example.org".into(),
            api_key: "test".into(),
            context_options: vec!["200k".into(), "1m".into()],
            effort_options: vec!["off".into(), "max".into()],
            default_context: Some("200k".into()),
            default_effort: Some("max".into()),
            ..Default::default()
        }],
        &[],
    )
    .unwrap();
    for (requested, expected) in [
        ("child", "child-1m-max-fast"),
        ("child-200k-off", "child-200k-off"),
    ] {
        let resolved = resolve_subagent_model_overrides(
            &[inference_pb::RunInferenceSubagentModelOverride {
                subagent_type: "explore".into(),
                selection: Some(
                    inference_pb::run_inference_subagent_model_override::Selection::Model(
                        inference_pb::InferenceRequestedModel {
                            model_id: requested.into(),
                            parameters: vec![
                                inference_pb::InferenceModelParameterValue {
                                    id: "context".into(),
                                    value: "1m".into(),
                                },
                                inference_pb::InferenceModelParameterValue {
                                    id: "fast".into(),
                                    value: "true".into(),
                                },
                                inference_pb::InferenceModelParameterValue {
                                    id: "reasoning".into(),
                                    value: "max".into(),
                                },
                            ],
                            ..Default::default()
                        },
                    ),
                ),
            }],
            &catalog,
        )
        .unwrap();
        assert_eq!(resolved[0].model_id.as_deref(), Some(expected));
    }
}
