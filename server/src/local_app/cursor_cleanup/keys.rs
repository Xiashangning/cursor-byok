//! Recognizes the `cursorDiskKV` and `ItemTable` records owned by one conversation.

const AGENT_PANES: &str = "glass.agentConversationPanes.";
const PROJECT_PANES: &str = "glass.projectConversationPanes.";
const FULLSCREEN: &str = "cursor/glass.editorPanelFullscreen/";
const TABS: &str = "cursor/glass.tabs.v2/";

/// The conversation that owns a key/value record, if the key family is known.
pub(super) fn conversation_owner(key: &str) -> Option<&str> {
    let (kind, fields) = key.split_once(':')?;
    match kind {
        "composerData" => (!fields.is_empty() && !fields.contains(':')).then_some(fields),
        "bubbleId" => {
            let (owner, bubble) = fields.split_once(':')?;
            (!owner.is_empty() && !bubble.is_empty() && !bubble.contains(':')).then_some(owner)
        }
        "composerConvHeaders"
        | "checkpointId"
        | "ofsContent"
        | "codeBlockPartialInlineDiffFates" => {
            let (owner, rest) = fields.split_once(':')?;
            (!owner.is_empty() && !rest.is_empty()).then_some(owner)
        }
        "composerRootWriterDiagnostic" | "composerTranscriptHeightTailIde" => {
            (!fields.is_empty() && !fields.contains(':')).then_some(fields)
        }
        _ => None,
    }
}

/// The conversation whose durable window state a layout key belongs to.
pub(super) fn layout_owner(key: &str) -> Option<&str> {
    for prefix in [AGENT_PANES, PROJECT_PANES, FULLSCREEN] {
        if let Some(owner) = key.strip_prefix(prefix) {
            return (!owner.is_empty() && !owner.contains('/')).then_some(owner);
        }
    }
    let mut parts = key.strip_prefix(TABS)?.split('/');
    parts.next()?;
    let owner = parts.next()?;
    (parts.next()? == "state.json" && parts.next().is_none() && !owner.is_empty()).then_some(owner)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "11111111-1111-1111-1111-111111111111";

    #[test]
    fn conversation_keys_require_an_exact_owner() {
        for key in [
            format!("composerData:{ID}"),
            format!("bubbleId:{ID}:bubble"),
            format!("composerConvHeaders:{ID}:000000"),
            format!("checkpointId:{ID}:checkpoint"),
            format!("ofsContent:{ID}:file:///tmp/file.rs"),
            format!("codeBlockPartialInlineDiffFates:{ID}:block"),
            format!("composerRootWriterDiagnostic:{ID}"),
            format!("composerTranscriptHeightTailIde:{ID}"),
        ] {
            assert_eq!(conversation_owner(&key), Some(ID), "{key}");
        }
        for key in [
            format!("unknown:{ID}"),
            format!("agentKv:blob:{ID}"),
            format!("composer.content.{ID}"),
            format!("composerData:{ID}-suffix"),
            format!("composerData:{ID}:extra"),
            format!("bubbleId:{ID}:bubble:extra"),
        ] {
            assert_ne!(conversation_owner(&key), Some(ID), "{key}");
        }
    }

    #[test]
    fn layout_keys_require_the_conversation_segment() {
        for key in [
            format!("glass.agentConversationPanes.{ID}"),
            format!("glass.projectConversationPanes.{ID}"),
            format!("cursor/glass.editorPanelFullscreen/{ID}"),
            format!("cursor/glass.tabs.v2/window/{ID}/state.json"),
        ] {
            assert_eq!(layout_owner(&key), Some(ID), "{key}");
        }
        for key in [
            "cursor/glass.tabs.v2/window/state.json".to_owned(),
            "cursor/glass.tabs.v2/window/other/places.json".to_owned(),
            "glass.agentConversationPanes.".to_owned(),
        ] {
            assert_eq!(layout_owner(&key), None, "{key}");
        }
    }
}
