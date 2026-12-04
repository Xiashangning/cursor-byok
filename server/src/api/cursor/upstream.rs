//! Official-target request rewrite.
//!
//! Same-model continuation forwards the client bytes unchanged. A model
//! switch or a best-of-n child needs the full 3.27 schema: the canonical
//! conversation state, the explicit Official model, and the worktree path are
//! re-encoded, while provider-private request identity/credentials are removed.

use prost::Message;

use crate::{
    cursor::protocol::{
        connect,
        proto::{agent::v1 as agent, aiserver::v1 as ai},
    },
    model::SelectionParameters,
    Error, Result,
};

#[derive(Clone)]
pub struct OfficialTarget {
    pub model: String,
    pub parameters: SelectionParameters,
    /// Client-supplied canonical history. `None` leaves the request state unchanged.
    pub history: Option<Vec<u8>>,
    /// Client-prefetched blobs validated as the closure of `history`.
    pub blobs: Vec<(Vec<u8>, Vec<u8>)>,
    /// Best-of-n child worktree path.
    pub workspace: Option<String>,
}

impl OfficialTarget {
    pub fn continuation(model: String, parameters: SelectionParameters) -> Self {
        Self {
            model,
            parameters,
            history: None,
            blobs: Vec::new(),
            workspace: None,
        }
    }
}

pub fn rewrite(message: &agent::AgentClientMessage, target: &OfficialTarget) -> Result<Vec<u8>> {
    let mut message = message.clone();
    let Some(agent::agent_client_message::Message::RunRequest(request)) = message.message.as_mut()
    else {
        return Err(Error::Protocol(
            "official rewrite requires a RunRequest".into(),
        ));
    };

    if let Some(history) = &target.history {
        let state = agent::ConversationStateStructure::decode(history.as_slice())
            .map_err(|error| Error::Protocol(format!("checkpoint-invalid: {error}")))?;
        request.conversation_state = Some(state);
    }

    let model = target.model.clone();
    let parameters = requested_parameters(&target.parameters);
    let requested = request
        .requested_model
        .get_or_insert_with(agent::RequestedModel::default);
    requested.model_id = model.clone();
    requested.parameters = parameters;
    requested.credentials = None;
    if let Some(details) = request.model_details.as_mut() {
        details.model_id = model.clone();
        details.display_model_id = model.clone();
        details.display_name.clear();
        details.display_name_short.clear();
        details.aliases.clear();
        details.max_mode = None;
        details.credentials = None;
        details.thinking_details = None;
    }

    // Provider-private request identity and BYOK gateway credentials never
    // travel to Official after a switch. Canonical history and user text stay.
    request.run_id = None;
    request.agent_session_id = None;
    request.client_llm_gateway_credential = None;
    request.selected_subagent_models.clear();
    request.selected_subagent_model_details.clear();
    request.subagent_model_overrides.clear();

    if let Some(workspace) = &target.workspace {
        rewrite_workspace(request, workspace)?;
    }

    for (id, value) in &target.blobs {
        if !request
            .pre_fetched_blobs
            .iter()
            .any(|blob| blob.id.as_slice() == id.as_slice())
        {
            request.pre_fetched_blobs.push(agent::PreFetchedBlob {
                id: id.clone(),
                value: value.clone(),
            });
        }
    }

    Ok(message.encode_to_vec())
}

fn requested_parameters(
    parameters: &SelectionParameters,
) -> Vec<agent::requested_model::ModelParameterValue> {
    let mut values = Vec::new();
    if let Some(context) = &parameters.context {
        values.push(agent::requested_model::ModelParameterValue {
            id: "context".into(),
            value: context.clone(),
        });
    }
    if let Some(reasoning) = &parameters.reasoning {
        values.push(agent::requested_model::ModelParameterValue {
            id: "effort".into(),
            value: reasoning.clone(),
        });
    }
    if let Some(fast) = parameters.fast {
        values.push(agent::requested_model::ModelParameterValue {
            id: "fast".into(),
            value: fast.to_string(),
        });
    }
    values
}

fn rewrite_workspace(request: &mut agent::AgentRunRequest, workspace: &str) -> Result<()> {
    let state = request
        .conversation_state
        .as_mut()
        .ok_or_else(|| Error::Protocol("worktree-identity-required: child has no state".into()))?;
    state.previous_workspace_uris = vec![workspace.to_owned()];
    let Some(action) = request.action.as_mut() else {
        return Ok(());
    };
    let Some(agent::conversation_action::Action::UserMessageAction(user)) = action.action.as_mut()
    else {
        return Ok(());
    };
    if let Some(context) = user.request_context.as_mut() {
        if let Some(env) = context.env.as_mut() {
            env.workspace_paths = vec![workspace.to_owned()];
            env.project_folder = workspace.to_owned();
        }
    }
    Ok(())
}

/// Re-encodes one BidiAppend body after its AgentClientMessage was rewritten.
pub fn reencode_append(append: &ai::BidiAppendRequest, payload: Vec<u8>) -> Result<Vec<u8>> {
    let mut append = append.clone();
    if !append.data.is_empty() && append.data_binary.is_empty() {
        append.data = hex::encode(payload);
        append.data_binary.clear();
    } else {
        append.data_binary = payload;
        append.data.clear();
    }
    connect::encode_message(&append).map(|bytes| bytes.to_vec())
}

pub fn decode_append(body: &[u8]) -> Result<ai::BidiAppendRequest> {
    connect::decode_unary(body)
}

pub fn prefetched_blobs(request: &agent::AgentRunRequest) -> Vec<(Vec<u8>, Vec<u8>)> {
    request
        .pre_fetched_blobs
        .iter()
        .map(|blob| (blob.id.clone(), blob.value.clone()))
        .collect()
}

#[cfg(test)]
#[path = "../../tests/unit/api/cursor/upstream.rs"]
mod tests;

/// Adds the Local model identity at the protobuf wire level, without decoding
/// or re-encoding `conversation_state`. Existing field 3/9 payloads are
/// replaced in place; all other fields, including unknown fields and the
/// history bytes, are copied unchanged.
pub fn inject_local_model(payload: &[u8], model_id: &str) -> Result<Vec<u8>> {
    let mut outer = Vec::with_capacity(payload.len() + model_id.len() + 16);
    let mut input = payload;
    let mut patched = false;
    while !input.is_empty() {
        let (tag, rest) = read_wire_varint(input)?;
        let field = tag >> 3;
        if field == 1 && tag & 7 == 2 {
            let (length, rest) = read_wire_varint(rest)?;
            let length = usize::try_from(length)
                .map_err(|_| Error::Protocol("invalid RunRequest length".into()))?;
            let (request, remainder) = match (rest.get(..length), rest.get(length..)) {
                (Some(request), Some(remainder)) => (request, remainder),
                _ => return Err(Error::Protocol("truncated RunRequest".into())),
            };
            let request = patch_run_request(request, model_id)?;
            write_wire_field(&mut outer, 1, 2, &request);
            input = remainder;
            patched = true;
            continue;
        }
        let (end, value) = copy_wire_field(input, tag)?;
        outer.extend_from_slice(&input[..end]);
        input = &input[end..];
        let _ = value;
    }
    if !patched {
        return Err(Error::Protocol(
            "AgentClientMessage has no RunRequest".into(),
        ));
    }
    Ok(outer)
}

fn patch_run_request(request: &[u8], model_id: &str) -> Result<Vec<u8>> {
    let mut details = Vec::new();
    write_wire_field(&mut details, 1, 2, model_id.as_bytes());
    let mut requested = Vec::new();
    write_wire_field(&mut requested, 1, 2, model_id.as_bytes());
    let mut output = Vec::with_capacity(request.len() + details.len() + requested.len() + 8);
    let mut input = request;
    let mut wrote_details = false;
    let mut wrote_requested = false;
    while !input.is_empty() {
        let (tag, _) = read_wire_varint(input)?;
        let field = tag >> 3;
        let wire = tag & 7;
        let (end, _) = wire_field_end(input, tag)?;
        match (field, wire) {
            (3, 2) if !wrote_details => {
                let inner = wire_message_value(input, tag)?;
                let patched = replace_string_field1(inner, model_id.as_bytes())?;
                write_wire_field(&mut output, 3, 2, &patched);
                wrote_details = true;
            }
            (9, 2) if !wrote_requested => {
                let inner = wire_message_value(input, tag)?;
                let patched = replace_string_field1(inner, model_id.as_bytes())?;
                write_wire_field(&mut output, 9, 2, &patched);
                wrote_requested = true;
            }
            (3 | 9, 2) => {}
            _ => output.extend_from_slice(&input[..end]),
        }
        input = &input[end..];
    }
    if !wrote_details {
        write_wire_field(&mut output, 3, 2, &details);
    }
    if !wrote_requested {
        write_wire_field(&mut output, 9, 2, &requested);
    }
    Ok(output)
}

fn wire_message_value(input: &[u8], _tag: u64) -> Result<&[u8]> {
    let (_, rest) = read_wire_varint(input)?;
    let (length, after) = read_wire_varint(rest)?;
    let length =
        usize::try_from(length).map_err(|_| Error::Protocol("protobuf length overflow".into()))?;
    after
        .get(..length)
        .ok_or_else(|| Error::Protocol("truncated message".into()))
}

fn replace_string_field1(message: &[u8], value: &[u8]) -> Result<Vec<u8>> {
    let mut output = Vec::with_capacity(message.len() + value.len() + 4);
    let mut input = message;
    let mut replaced = false;
    while !input.is_empty() {
        let (tag, _) = read_wire_varint(input)?;
        let field = tag >> 3;
        let wire = tag & 7;
        let (end, _) = wire_field_end(input, tag)?;
        if field == 1 && wire == 2 {
            write_wire_field(&mut output, 1, 2, value);
            replaced = true;
        } else {
            output.extend_from_slice(&input[..end]);
        }
        input = &input[end..];
    }
    if !replaced {
        write_wire_field(&mut output, 1, 2, value);
    }
    Ok(output)
}

fn read_wire_varint(input: &[u8]) -> Result<(u64, &[u8])> {
    let mut value = 0u64;
    for (index, byte) in input.iter().take(10).enumerate() {
        value |= u64::from(byte & 0x7f) << (index * 7);
        if byte & 0x80 == 0 {
            return Ok((value, &input[index + 1..]));
        }
    }
    Err(Error::Protocol("invalid protobuf varint".into()))
}

fn wire_field_end(input: &[u8], tag: u64) -> Result<(usize, Option<u64>)> {
    let (_, rest) = read_wire_varint(input)?;
    let tag_len = input.len() - rest.len();
    match tag & 7 {
        0 => {
            let (value, after) = read_wire_varint(rest)?;
            Ok((tag_len + rest.len() - after.len(), Some(value)))
        }
        1 => rest
            .get(8..)
            .map(|after| (tag_len + rest.len() - after.len(), None))
            .ok_or_else(|| Error::Protocol("truncated fixed64".into())),
        2 => {
            let (length, after_length) = read_wire_varint(rest)?;
            let length = usize::try_from(length)
                .map_err(|_| Error::Protocol("protobuf length overflow".into()))?;
            let prefix = tag_len + rest.len() - after_length.len();
            after_length
                .get(length..)
                .map(|_| (prefix + length, None))
                .ok_or_else(|| Error::Protocol("truncated field".into()))
        }
        5 => rest
            .get(4..)
            .map(|after| (tag_len + rest.len() - after.len(), None))
            .ok_or_else(|| Error::Protocol("truncated fixed32".into())),
        _ => Err(Error::Protocol("unsupported protobuf wire type".into())),
    }
}

fn copy_wire_field(input: &[u8], tag: u64) -> Result<(usize, &[u8])> {
    let (end, _) = wire_field_end(input, tag)?;
    Ok((end, &input[..end]))
}

fn write_wire_varint(output: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        output.push((value as u8 & 0x7f) | 0x80);
        value >>= 7;
    }
    output.push(value as u8);
}

fn write_wire_field(output: &mut Vec<u8>, field: u64, wire: u64, value: &[u8]) {
    write_wire_varint(output, (field << 3) | wire);
    write_wire_varint(output, value.len() as u64);
    output.extend_from_slice(value);
}
