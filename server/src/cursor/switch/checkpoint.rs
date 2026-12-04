//! Canonical Cursor checkpoint closure validation and blob projection.

use std::collections::{HashMap, HashSet};

use prost::Message;

use crate::{cursor::protocol::proto::agent::v1 as pb, Error, Result};

/// How a canonical checkpoint field addresses its blob closure. `Json` leaves
/// are inline JSON unless they are exactly 32 bytes; `Leaf` references are
/// opaque blobs with no nested references of their own.
enum RefTarget {
    Json,
    Leaf,
    Message(&'static str),
}

struct RefField {
    number: u32,
    target: RefTarget,
    map: bool,
}

struct NestedField {
    number: u32,
    target: &'static str,
}

struct Schema {
    name: &'static str,
    refs: &'static [RefField],
    nested: &'static [NestedField],
}

/// The 3.27 runtime's blob-reference metadata pruned to the reference-bearing
/// types reachable from a canonical checkpoint. Field numbers and reference
/// kinds come from `BLOB_REFERENCE_METADATA_BY_MESSAGE_ID`; embedded turn
/// wrappers are internal runtime structures, so their fields are declared
/// together with the metadata types below.
const SCHEMAS: &[Schema] = &[
    Schema {
        name: "agent.v1.ConversationStep",
        refs: &[],
        nested: &[NestedField {
            number: 2,
            target: "agent.v1.ToolCall",
        }],
    },
    Schema {
        name: "agent.v1.ToolCall",
        refs: &[],
        nested: &[
            NestedField {
                number: 8,
                target: "agent.v1.ReadToolCall",
            },
            NestedField {
                number: 19,
                target: "agent.v1.TaskToolCall",
            },
            NestedField {
                number: 34,
                target: "agent.v1.TruncatedToolCall",
            },
        ],
    },
    Schema {
        name: "agent.v1.ReadToolCall",
        refs: &[],
        nested: &[NestedField {
            number: 2,
            target: "agent.v1.ReadToolResult",
        }],
    },
    Schema {
        name: "agent.v1.ReadToolResult",
        refs: &[],
        nested: &[NestedField {
            number: 1,
            target: "agent.v1.ReadToolSuccess",
        }],
    },
    Schema {
        name: "agent.v1.ReadToolSuccess",
        refs: &[
            RefField {
                number: 9,
                target: RefTarget::Leaf,
                map: false,
            },
            RefField {
                number: 10,
                target: RefTarget::Leaf,
                map: false,
            },
        ],
        nested: &[],
    },
    Schema {
        name: "agent.v1.TaskToolCall",
        refs: &[],
        nested: &[NestedField {
            number: 2,
            target: "agent.v1.TaskResult",
        }],
    },
    Schema {
        name: "agent.v1.TaskResult",
        refs: &[],
        nested: &[NestedField {
            number: 1,
            target: "agent.v1.TaskSuccess",
        }],
    },
    Schema {
        name: "agent.v1.TaskSuccess",
        refs: &[],
        nested: &[NestedField {
            number: 1,
            target: "agent.v1.ConversationStep",
        }],
    },
    Schema {
        name: "agent.v1.TruncatedToolCall",
        refs: &[RefField {
            number: 1,
            target: RefTarget::Message("agent.v1.ConversationStep"),
            map: false,
        }],
        nested: &[NestedField {
            number: 5,
            target: "agent.v1.ToolCall",
        }],
    },
    Schema {
        name: "agent.v1.UserMessage",
        refs: &[
            RefField {
                number: 10,
                target: RefTarget::Message("agent.v1.ConversationStateStructure"),
                map: false,
            },
            RefField {
                number: 18,
                target: RefTarget::Leaf,
                map: false,
            },
            RefField {
                number: 19,
                target: RefTarget::Leaf,
                map: false,
            },
        ],
        nested: &[NestedField {
            number: 3,
            target: "agent.v1.SelectedContext",
        }],
    },
    Schema {
        name: "agent.v1.SelectedContext",
        refs: &[],
        nested: &[
            NestedField {
                number: 1,
                target: "agent.v1.SelectedImage",
            },
            NestedField {
                number: 2,
                target: "agent.v1.InvocationContext",
            },
            NestedField {
                number: 9,
                target: "agent.v1.SelectedExternalLink",
            },
            NestedField {
                number: 16,
                target: "agent.v1.ExtraContextEntry",
            },
            NestedField {
                number: 20,
                target: "agent.v1.SelectedGitPRDiffSelection",
            },
            NestedField {
                number: 21,
                target: "agent.v1.SelectedPullRequest",
            },
            NestedField {
                number: 23,
                target: "agent.v1.SelectedVideo",
            },
            NestedField {
                number: 25,
                target: "agent.v1.SelectedDocument",
            },
        ],
    },
    Schema {
        name: "agent.v1.SelectedImage",
        refs: &[RefField {
            number: 1,
            target: RefTarget::Leaf,
            map: false,
        }],
        nested: &[NestedField {
            number: 9,
            target: "agent.v1.SelectedImage.BlobIdWithData",
        }],
    },
    Schema {
        name: "agent.v1.SelectedImage.BlobIdWithData",
        refs: &[RefField {
            number: 1,
            target: RefTarget::Leaf,
            map: false,
        }],
        nested: &[],
    },
    Schema {
        name: "agent.v1.SelectedVideo",
        refs: &[RefField {
            number: 1,
            target: RefTarget::Leaf,
            map: false,
        }],
        nested: &[NestedField {
            number: 9,
            target: "agent.v1.SelectedVideo.BlobIdWithData",
        }],
    },
    Schema {
        name: "agent.v1.SelectedVideo.BlobIdWithData",
        refs: &[RefField {
            number: 1,
            target: RefTarget::Leaf,
            map: false,
        }],
        nested: &[],
    },
    Schema {
        name: "agent.v1.SelectedDocument",
        refs: &[RefField {
            number: 1,
            target: RefTarget::Leaf,
            map: false,
        }],
        nested: &[NestedField {
            number: 9,
            target: "agent.v1.SelectedDocument.BlobIdWithData",
        }],
    },
    Schema {
        name: "agent.v1.SelectedDocument.BlobIdWithData",
        refs: &[RefField {
            number: 1,
            target: RefTarget::Leaf,
            map: false,
        }],
        nested: &[],
    },
    Schema {
        name: "agent.v1.SelectedExternalLink",
        refs: &[RefField {
            number: 6,
            target: RefTarget::Leaf,
            map: false,
        }],
        nested: &[],
    },
    Schema {
        name: "agent.v1.SelectedGitPRDiffSelection",
        refs: &[RefField {
            number: 6,
            target: RefTarget::Message("agent.v1.SelectedGitPRDiffSelection"),
            map: false,
        }],
        nested: &[],
    },
    Schema {
        name: "agent.v1.SelectedPullRequest",
        refs: &[RefField {
            number: 7,
            target: RefTarget::Message("agent.v1.SelectedPullRequest"),
            map: false,
        }],
        nested: &[],
    },
    Schema {
        name: "agent.v1.InvocationContext",
        refs: &[RefField {
            number: 10,
            target: RefTarget::Message("agent.v1.InvocationContext"),
            map: false,
        }],
        nested: &[],
    },
    Schema {
        name: "agent.v1.ExtraContextEntry",
        refs: &[RefField {
            number: 2,
            target: RefTarget::Leaf,
            map: false,
        }],
        nested: &[],
    },
    Schema {
        name: "agent.v1.ConversationSummaryArchive",
        refs: &[
            RefField {
                number: 1,
                target: RefTarget::Json,
                map: false,
            },
            RefField {
                number: 4,
                target: RefTarget::Json,
                map: false,
            },
        ],
        nested: &[],
    },
    Schema {
        name: "agent.v1.ShellConversationTurnStructure",
        refs: &[
            RefField {
                number: 1,
                target: RefTarget::Leaf,
                map: false,
            },
            RefField {
                number: 2,
                target: RefTarget::Leaf,
                map: false,
            },
        ],
        nested: &[],
    },
];

fn schema(name: &str) -> Option<&'static Schema> {
    SCHEMAS.iter().find(|schema| schema.name == name)
}

struct BlobSet {
    by_hash: HashMap<[u8; 32], Vec<u8>>,
}

impl BlobSet {
    fn new(blobs: &[(Vec<u8>, Vec<u8>)]) -> Result<Self> {
        use sha2::{Digest, Sha256};
        let mut by_hash: HashMap<[u8; 32], Vec<u8>> = HashMap::new();
        for (id, bytes) in blobs {
            let hash: [u8; 32] = id.as_slice().try_into().map_err(|_| {
                Error::Protocol("checkpoint-blob-invalid: blob id must be 32 bytes".into())
            })?;
            if Sha256::digest(bytes).as_slice() != id.as_slice() {
                return Err(Error::Protocol(
                    "checkpoint-blob-invalid: prefetched blob bytes do not match the hash".into(),
                ));
            }
            match by_hash.get(&hash) {
                Some(existing) if existing != bytes => {
                    return Err(Error::Protocol(
                        "checkpoint-blob-invalid: one hash carries different bytes".into(),
                    ))
                }
                Some(_) => {}
                None => {
                    by_hash.insert(hash, bytes.clone());
                }
            }
        }
        Ok(Self { by_hash })
    }

    fn get(&self, reference: &[u8], what: &str) -> Result<&[u8]> {
        self.by_hash
            .get(reference)
            .map(Vec::as_slice)
            .ok_or_else(|| Error::Protocol(format!("checkpoint-blob-missing: {what} is missing")))
    }
}

struct TurnRef {
    request_id: String,
    has_content: bool,
}

struct Walker<'a> {
    blobs: &'a BlobSet,
    seen: HashSet<[u8; 32]>,
}

impl<'a> Walker<'a> {
    fn new(blobs: &'a BlobSet) -> Self {
        Self {
            blobs,
            seen: HashSet::new(),
        }
    }

    /// Resolves one 32-byte reference and reports whether this call is the
    /// first traversal of that blob.
    fn touch(&mut self, reference: &[u8], what: &str) -> Result<(&'a [u8], bool)> {
        let hash: [u8; 32] = reference.try_into().map_err(|_| {
            Error::Protocol(format!(
                "checkpoint-invalid: {what} reference must be a 32-byte SHA-256 id"
            ))
        })?;
        let bytes = self.blobs.get(reference, what)?;
        Ok((bytes, self.seen.insert(hash)))
    }

    fn walk_ref(&mut self, value: &[u8], target: &RefTarget) -> Result<()> {
        // The runtime does not treat an unset proto3 bytes field as a blob.
        if value.is_empty() {
            return Ok(());
        }
        match target {
            RefTarget::Json => {
                if value.len() == 32 {
                    self.touch(value, "a json blob")?;
                } else if serde_json::from_slice::<serde_json::Value>(value).is_err() {
                    return Err(Error::Protocol(
                        "checkpoint-invalid: inline json checkpoint leaf is not valid JSON".into(),
                    ));
                }
                Ok(())
            }
            RefTarget::Leaf => {
                self.touch(value, "a checkpoint blob")?;
                Ok(())
            }
            RefTarget::Message(name) => {
                let (bytes, first) = self.touch(value, "a checkpoint blob")?;
                if !first {
                    return Ok(());
                }
                if *name == "agent.v1.ConversationStateStructure" {
                    self.walk_state(bytes)?;
                } else if *name == "agent.v1.SubagentPersistedState" {
                    self.walk_subagent_state(bytes)?;
                } else if let Some(schema) = schema(name) {
                    self.walk_message(schema, bytes)?;
                }
                Ok(())
            }
        }
    }

    fn walk_subagent_state(&mut self, bytes: &[u8]) -> Result<()> {
        let state = pb::SubagentPersistedState::decode(bytes)
            .map_err(|error| Error::Protocol(format!("checkpoint-invalid: {error}")))?;
        if let Some(state) = state.conversation_state {
            self.walk_state(&state.encode_to_vec())?;
        }
        Ok(())
    }

    fn walk_map_ref(&mut self, entry: &[u8], target: &RefTarget) -> Result<()> {
        let mut input = entry;
        while !input.is_empty() {
            let (tag, rest) = read_varint(input)?;
            input = rest;
            let field = tag >> 3;
            let wire = tag & 7;
            if wire == 2 && field == 2 {
                let (length, rest) = read_varint(input)?;
                let length = usize::try_from(length).map_err(|_| {
                    Error::Protocol("checkpoint-invalid: map value overflow".into())
                })?;
                let (value, rest) = rest.split_at_checked(length).ok_or_else(|| {
                    Error::Protocol("checkpoint-invalid: truncated map value".into())
                })?;
                input = rest;
                self.walk_ref(value, target)?;
                continue;
            }
            input = skip_field(input, wire)?;
        }
        Ok(())
    }

    fn walk_message(&mut self, message_schema: &'static Schema, bytes: &[u8]) -> Result<()> {
        let mut input = bytes;
        while !input.is_empty() {
            let (tag, rest) = read_varint(input)?;
            input = rest;
            let field = u32::try_from(tag >> 3).unwrap_or(u32::MAX);
            let wire = tag & 7;
            if wire != 2 {
                input = skip_field(input, wire)?;
                continue;
            }
            let (length, rest) = read_varint(input)?;
            let length = usize::try_from(length)
                .map_err(|_| Error::Protocol("checkpoint-invalid: field overflow".into()))?;
            let (value, rest) = rest
                .split_at_checked(length)
                .ok_or_else(|| Error::Protocol("checkpoint-invalid: truncated field".into()))?;
            input = rest;
            if let Some(reference) = message_schema.refs.iter().find(|item| item.number == field) {
                if reference.map {
                    self.walk_map_ref(value, &reference.target)?;
                } else {
                    self.walk_ref(value, &reference.target)?;
                }
                continue;
            }
            if let Some(nested) = message_schema
                .nested
                .iter()
                .find(|item| item.number == field)
            {
                if let Some(nested_schema) = schema(nested.target) {
                    self.walk_message(nested_schema, value)?;
                }
            }
        }
        Ok(())
    }

    fn walk_state(&mut self, bytes: &[u8]) -> Result<Option<TurnRef>> {
        let state = pb::ConversationStateStructure::decode(bytes)
            .map_err(|error| Error::Protocol(format!("checkpoint-invalid: {error}")))?;
        for value in &state.root_prompt_messages_json {
            self.walk_ref(value, &RefTarget::Json)?;
        }
        for value in &state.todos {
            self.walk_ref(value, &RefTarget::Message("agent.v1.TodoItem"))?;
        }
        if let Some(value) = &state.summary {
            self.walk_ref(value, &RefTarget::Message("agent.v1.ConversationSummary"))?;
        }
        if let Some(value) = &state.plan {
            self.walk_ref(value, &RefTarget::Message("agent.v1.ConversationPlan"))?;
        }
        if let Some(value) = &state.summary_archive {
            self.walk_ref(
                value,
                &RefTarget::Message("agent.v1.ConversationSummaryArchive"),
            )?;
        }
        for value in &state.summary_archives {
            self.walk_ref(
                value,
                &RefTarget::Message("agent.v1.ConversationSummaryArchive"),
            )?;
        }
        for value in state.file_states.values() {
            self.walk_ref(value, &RefTarget::Leaf)?;
        }
        for value in state.subagent_state_refs.values() {
            self.walk_ref(
                value,
                &RefTarget::Message("agent.v1.SubagentPersistedState"),
            )?;
        }
        let mut last = None;
        for reference in &state.turns {
            if let Some(turn) = self.walk_turn(reference)? {
                last = Some(turn);
            }
        }
        Ok(last)
    }

    fn walk_turn(&mut self, reference: &[u8]) -> Result<Option<TurnRef>> {
        let (bytes, first) = self.touch(reference, "a canonical turn blob")?;
        let mut agent = None;
        let mut shell = None;
        let mut input = bytes;
        while !input.is_empty() {
            let (tag, rest) = read_varint(input)?;
            input = rest;
            let field = tag >> 3;
            let wire = tag & 7;
            if wire == 2 && (field == 1 || field == 2) {
                let (length, rest) = read_varint(input)?;
                let length = usize::try_from(length).map_err(|_| {
                    Error::Protocol("checkpoint-invalid: turn length overflow".into())
                })?;
                let (value, rest) = rest
                    .split_at_checked(length)
                    .ok_or_else(|| Error::Protocol("checkpoint-invalid: truncated turn".into()))?;
                input = rest;
                if field == 1 {
                    agent = Some(value);
                } else {
                    shell = Some(value);
                }
                continue;
            }
            input = skip_field(input, wire)?;
        }
        if first {
            if let Some(shell) = shell {
                if let Some(schema) = schema("agent.v1.ShellConversationTurnStructure") {
                    self.walk_message(schema, shell)?;
                }
            }
        }
        agent
            .map(|bytes| self.walk_agent_turn(bytes, first))
            .transpose()
    }

    fn walk_agent_turn(&mut self, bytes: &[u8], walk_refs: bool) -> Result<TurnRef> {
        let mut request_id = None;
        let mut has_content = false;
        let mut input = bytes;
        while !input.is_empty() {
            let (tag, rest) = read_varint(input)?;
            input = rest;
            let field = tag >> 3;
            let wire = tag & 7;
            if wire != 2 {
                input = skip_field(input, wire)?;
                continue;
            }
            let (length, rest) = read_varint(input)?;
            let length = usize::try_from(length).map_err(|_| {
                Error::Protocol("checkpoint-invalid: agent turn length overflow".into())
            })?;
            let (value, rest) = rest.split_at_checked(length).ok_or_else(|| {
                Error::Protocol("checkpoint-invalid: truncated agent turn".into())
            })?;
            input = rest;
            match field {
                1 => {
                    has_content = has_content || !value.is_empty();
                    if walk_refs {
                        self.walk_ref(value, &RefTarget::Message("agent.v1.UserMessage"))?;
                    }
                }
                2 => {
                    has_content = true;
                    if walk_refs {
                        self.walk_ref(value, &RefTarget::Message("agent.v1.ConversationStep"))?;
                    }
                }
                3 => {
                    request_id = Some(String::from_utf8(value.to_vec()).map_err(|_| {
                        Error::Protocol("checkpoint-invalid: request id is not UTF-8".into())
                    })?);
                }
                _ => {}
            }
        }
        Ok(TurnRef {
            request_id: request_id.ok_or_else(|| {
                Error::Protocol("checkpoint-invalid: agent turn has no request id".into())
            })?,
            has_content,
        })
    }
}

/// Verifies the complete recursive blob closure of a canonical checkpoint and
/// returns the last agent turn's request id. Every prefetched blob is checked
/// for shape, hash and duplicate conflicts; every reference reachable from the
/// history must be present. `expected` additionally requires the checkpoint to
/// end with that cancelled request and to carry committed content.
pub fn validate_canonical_checkpoint(
    history: &[u8],
    blobs: &[(Vec<u8>, Vec<u8>)],
    expected: Option<&str>,
) -> Result<Option<String>> {
    let set = BlobSet::new(blobs)?;
    let mut walker = Walker::new(&set);
    let last = walker.walk_state(history)?;
    if let Some(expected) = expected {
        match &last {
            Some(turn) if turn.request_id == expected => {
                if !turn.has_content {
                    return Err(Error::Protocol(
                        "checkpoint-invalid: cancelled checkpoint turn has no committed content"
                            .into(),
                    ));
                }
            }
            _ => {
                return Err(Error::Protocol(
                    "checkpoint-invalid: checkpoint does not end with the cancelled request".into(),
                ))
            }
        }
    }
    Ok(last.map(|turn| turn.request_id))
}

fn read_varint(input: &[u8]) -> Result<(u64, &[u8])> {
    let mut value = 0u64;
    for (index, byte) in input.iter().take(10).enumerate() {
        value |= u64::from(byte & 0x7f) << (index * 7);
        if byte & 0x80 == 0 {
            return Ok((value, &input[index + 1..]));
        }
    }
    Err(Error::Protocol(
        "checkpoint-invalid: malformed protobuf varint".into(),
    ))
}

fn skip_field(input: &[u8], wire: u64) -> Result<&[u8]> {
    match wire {
        0 => {
            let (_, rest) = read_varint(input)?;
            Ok(rest)
        }
        1 => input
            .get(8..)
            .ok_or_else(|| Error::Protocol("checkpoint-invalid: truncated fixed64".into())),
        2 => {
            let (length, rest) = read_varint(input)?;
            let length = usize::try_from(length)
                .map_err(|_| Error::Protocol("checkpoint-invalid: length overflow".into()))?;
            rest.get(length..)
                .ok_or_else(|| Error::Protocol("checkpoint-invalid: truncated field".into()))
        }
        5 => input
            .get(4..)
            .ok_or_else(|| Error::Protocol("checkpoint-invalid: truncated fixed32".into())),
        _ => Err(Error::Protocol(
            "checkpoint-invalid: unsupported protobuf wire type".into(),
        )),
    }
}
