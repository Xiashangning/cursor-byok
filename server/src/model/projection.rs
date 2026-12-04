//! Provider-visible message shapes used by every provider adapter.
use serde::{Deserialize, Serialize};

use super::{
    AssistantPart, OpenAiPhase, ProviderReplayState, ReasoningPart, Role, ToolCallContent,
    ToolResultContent,
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum ProjectedContent {
    Parts(Vec<super::ContentPart>),
    Assistant {
        text: String,
        thinking: String,
        replay_state: Option<ProviderReplayState>,
        calls: Vec<ToolCallContent>,
        /// Ordered assistant parts when the wire carried an explicit order.
        /// Empty means the adapter uses reasoning, text, then tool calls.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        parts: Vec<AssistantPart>,
        #[serde(default)]
        reasoning: Vec<ReasoningPart>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_message_id: Option<String>,
        #[serde(default, skip_serializing_if = "OpenAiPhase::is_unset")]
        openai_phase: OpenAiPhase,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        anthropic_native_content: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lineage_tag: Option<String>,
    },
    ToolResult(ToolResultContent),
}

impl ProjectedContent {
    pub fn assistant(text: String, thinking: String, calls: Vec<ToolCallContent>) -> Self {
        Self::Assistant {
            text,
            thinking,
            replay_state: None,
            calls,
            parts: Vec::new(),
            reasoning: Vec::new(),
            provider_message_id: None,
            openai_phase: OpenAiPhase::Unset,
            anthropic_native_content: None,
            lineage_tag: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ProjectedMessage {
    pub message_id: String,
    pub role: Role,
    pub content: ProjectedContent,
}
