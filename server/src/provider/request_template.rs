//! Renders per-invocation placeholders in user-configured provider request values.

const SESSION_ID_PLACEHOLDER: &str = "{{SessionId}}";

pub(super) fn render_json_strings(
    value: &serde_json::Value,
    conversation_id: &str,
) -> serde_json::Value {
    match value {
        serde_json::Value::String(value) => {
            serde_json::Value::String(value.replace(SESSION_ID_PLACEHOLDER, conversation_id))
        }
        serde_json::Value::Array(values) => serde_json::Value::Array(
            values
                .iter()
                .map(|value| render_json_strings(value, conversation_id))
                .collect(),
        ),
        serde_json::Value::Object(values) => serde_json::Value::Object(
            values
                .iter()
                .map(|(name, value)| (name.clone(), render_json_strings(value, conversation_id)))
                .collect(),
        ),
        value => value.clone(),
    }
}

#[cfg(test)]
#[path = "../tests/unit/provider/request_template.rs"]
mod tests;
