use super::*;

#[test]
fn renders_session_id_in_nested_json_string_values() {
    let template = serde_json::json!({
        "session": "{{SessionId}}",
        "nested": {
            "label": "conversation={{SessionId}}/{{SessionId}}",
            "values": ["{{SessionId}}", 42, true, null]
        }
    });

    assert_eq!(
        render_json_strings(&template, "cursor-conversation-id"),
        serde_json::json!({
            "session": "cursor-conversation-id",
            "nested": {
                "label": "conversation=cursor-conversation-id/cursor-conversation-id",
                "values": ["cursor-conversation-id", 42, true, null]
            }
        })
    );
}

#[test]
fn leaves_json_property_names_and_unrelated_strings_unchanged() {
    let template = serde_json::json!({
        "{{SessionId}}": "literal",
        "other": "{{sessionId}}"
    });

    assert_eq!(
        render_json_strings(&template, "cursor-conversation-id"),
        template
    );
}
