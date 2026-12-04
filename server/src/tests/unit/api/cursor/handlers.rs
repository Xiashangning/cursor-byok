use super::*;
use crate::cursor::protocol::proto::{agent::v1 as agent, aiserver::v1 as ai};
use crate::cursor::transport::TransportRegistry;
use crate::model::ModelInvocation;
use crate::provider::{Provider, ProviderStream};
use axum::http::HeaderMap;
use prost::Message;
use std::collections::HashMap;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

struct NoProvider;

impl Provider for NoProvider {
    fn stream(&self, _: ModelInvocation, _: CancellationToken) -> ProviderStream {
        panic!("identity resolution must not call the provider")
    }
}

async fn registry() -> TransportRegistry {
    let store = crate::store::Store::connect("sqlite::memory:")
        .await
        .unwrap();
    TransportRegistry::test_new(store, Arc::new(NoProvider))
}

fn decoded(
    request: agent::AgentRunRequest,
    request_id: &str,
    parent_tool_call_id: Option<&str>,
) -> bidi::DecodedAppend {
    let message = agent::AgentClientMessage {
        message: Some(agent::agent_client_message::Message::RunRequest(request)),
    };
    let append = ai::BidiAppendRequest {
        data: hex::encode(message.encode_to_vec()),
        request_id: Some(ai::BidiRequestId {
            request_id: request_id.into(),
        }),
        append_seqno: 0,
        data_binary: Vec::new(),
    };
    let mut headers = HeaderMap::new();
    if let Some(tool_call) = parent_tool_call_id {
        headers.insert("x-parent-agent-tool-call-id", tool_call.parse().unwrap());
    }
    bidi::decode_with_headers(&append, &headers).unwrap()
}

fn child_request(kind: &str, parent: &str) -> agent::AgentRunRequest {
    agent::AgentRunRequest {
        subagent_type_name: Some(kind.into()),
        transcript_parent_conversation_id: Some(parent.into()),
        ..Default::default()
    }
}

#[tokio::test]
async fn ordinary_subagent_identity_uses_the_parent_header() {
    let registry = registry().await;
    let root = decoded(agent::AgentRunRequest::default(), "parent-request", None);
    conversation_identity(None, &root, &registry, "parent-conversation")
        .await
        .unwrap();

    let child = decoded(
        child_request("generalPurpose", "parent-conversation"),
        "child-request",
        Some("call-parent"),
    );
    assert_eq!(
        conversation_identity(None, &child, &registry, "child-conversation")
            .await
            .unwrap(),
        serde_json::json!({
            "subagent_kind": "generalPurpose",
            "parent_conversation_id": "parent-conversation",
            "parent_tool_call_id": "call-parent",
            "root_conversation_id": "parent-conversation",
        })
    );
}

#[tokio::test]
async fn grandchild_identity_derives_the_parent_root() {
    let registry = registry().await;
    let root = decoded(agent::AgentRunRequest::default(), "root-request", None);
    conversation_identity(None, &root, &registry, "root-conversation")
        .await
        .unwrap();

    let child = decoded(
        child_request("generalPurpose", "root-conversation"),
        "child-request",
        Some("call-child"),
    );
    conversation_identity(None, &child, &registry, "child-conversation")
        .await
        .unwrap();

    let grandchild = decoded(
        child_request("generalPurpose", "child-conversation"),
        "grandchild-request",
        Some("call-grandchild"),
    );
    let identity = conversation_identity(None, &grandchild, &registry, "grandchild-conversation")
        .await
        .unwrap();
    assert_eq!(identity["parent_conversation_id"], "child-conversation");
    assert_eq!(identity["root_conversation_id"], "root-conversation");
}

#[tokio::test]
async fn incomplete_child_identity_is_reported_instead_of_becoming_a_root() {
    let registry = registry().await;
    let missing_parent = decoded(
        agent::AgentRunRequest {
            subagent_type_name: Some("generalPurpose".into()),
            ..Default::default()
        },
        "child-request",
        Some("call-parent"),
    );
    let error = conversation_identity(None, &missing_parent, &registry, "child-conversation")
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("conversation-identity-incomplete: child session child-conversation"),
        "{error}"
    );

    let missing_tool_call = decoded(
        child_request("generalPurpose", "parent-conversation"),
        "child-request",
        None,
    );
    let error = conversation_identity(None, &missing_tool_call, &registry, "child-conversation")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("parent_tool_call_id"), "{error}");
}

#[tokio::test]
async fn child_identity_reads_the_state_tool_call_when_the_header_is_absent() {
    let registry = registry().await;
    let root = decoded(agent::AgentRunRequest::default(), "root-request", None);
    conversation_identity(None, &root, &registry, "parent-conversation")
        .await
        .unwrap();

    let mut request = child_request("generalPurpose", "parent-conversation");
    request.conversation_state = Some(agent::ConversationStateStructure {
        subagent_runs_by_parent_tool_call_id: HashMap::from([(
            "call-child".into(),
            agent::SubagentRunState {
                subagent_id: Some("child-conversation".into()),
                ..Default::default()
            },
        )]),
        ..Default::default()
    });
    let child = decoded(request, "child-request", None);
    let identity = conversation_identity(None, &child, &registry, "child-conversation")
        .await
        .unwrap();
    assert_eq!(identity["parent_tool_call_id"], "call-child");
    assert_eq!(identity["root_conversation_id"], "parent-conversation");
}

#[tokio::test]
async fn root_session_identity_stays_null_and_registers_its_root() {
    let registry = registry().await;
    let root = decoded(agent::AgentRunRequest::default(), "root-request", None);
    assert_eq!(
        conversation_identity(None, &root, &registry, "root-conversation")
            .await
            .unwrap(),
        serde_json::json!({
            "subagent_kind": null,
            "parent_conversation_id": null,
            "parent_tool_call_id": null,
            "root_conversation_id": null,
        })
    );
    assert_eq!(
        registry
            .record_lineage("root-conversation", None)
            .unwrap()
            .root_conversation_id,
        "root-conversation"
    );
}

#[tokio::test]
async fn renderer_child_resolves_parent_from_the_parent_request_route() {
    let registry = registry().await;
    registry.record_lineage("root", None).unwrap();
    registry.record_lineage("parent", Some("root")).unwrap();
    let parent = TransportHandle::pending("parent-request", "parent", "parent-turn");
    registry.insert_local(parent.clone()).await;
    parent.fail_terminal("parent has settled");

    let mut child = decoded(
        agent::AgentRunRequest {
            subagent_type_name: Some("shell".into()),
            ..Default::default()
        },
        "child-request",
        Some("parent-tool"),
    );
    child.parent_request_id = Some("parent-request".into());
    let identity = conversation_identity(None, &child, &registry, "child")
        .await
        .unwrap();
    assert_eq!(
        identity,
        serde_json::json!({
            "subagent_kind": "shell",
            "parent_conversation_id": "parent",
            "parent_tool_call_id": "parent-tool",
            "root_conversation_id": "root",
        })
    );
}

#[tokio::test]
async fn conflicting_parent_request_and_transcript_are_rejected() {
    let registry = registry().await;
    registry
        .insert_local(TransportHandle::pending(
            "parent-request",
            "parent",
            "parent-turn",
        ))
        .await;
    let mut child = decoded(
        child_request("shell", "different-parent"),
        "child-request",
        Some("parent-tool"),
    );
    child.parent_request_id = Some("parent-request".into());
    let error = conversation_identity(None, &child, &registry, "child")
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("conversation-identity-inconsistent"),
        "{error}"
    );
}

#[tokio::test]
async fn unknown_parent_request_does_not_create_a_root_child() {
    let registry = registry().await;
    let mut child = decoded(
        agent::AgentRunRequest {
            subagent_type_name: Some("shell".into()),
            ..Default::default()
        },
        "child-request",
        Some("parent-tool"),
    );
    child.parent_request_id = Some("unknown-parent-request".into());
    let error = conversation_identity(None, &child, &registry, "child")
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("missing parent_conversation_id"),
        "{error}"
    );
}

#[tokio::test]
async fn resumed_child_resolves_stale_parent_request_from_current_parent_checkpoint() {
    let registry = registry().await;
    let parent = decoded(
        agent::AgentRunRequest {
            conversation_state: Some(agent::ConversationStateStructure {
                subagent_runs_by_parent_tool_call_id: HashMap::from([(
                    "spawn-tool".into(),
                    agent::SubagentRunState {
                        subagent_id: Some("child".into()),
                        ..Default::default()
                    },
                )]),
                ..Default::default()
            }),
            ..Default::default()
        },
        "current-parent-request",
        None,
    );
    conversation_identity(None, &parent, &registry, "parent")
        .await
        .unwrap();
    let mut child = decoded(
        agent::AgentRunRequest {
            subagent_type_name: Some("shell".into()),
            ..Default::default()
        },
        "child-resume",
        Some("resume-tool"),
    );
    child.parent_request_id = Some("prior-parent-request".into());
    let identity = conversation_identity(None, &child, &registry, "child")
        .await
        .unwrap();
    assert_eq!(identity["parent_conversation_id"], "parent");
    assert_eq!(identity["root_conversation_id"], "parent");
    assert_eq!(identity["parent_tool_call_id"], "resume-tool");
}

#[tokio::test]
async fn child_wakeup_without_lineage_fields_keeps_the_registered_identity() {
    let registry = registry().await;
    registry.record_lineage("parent", None).unwrap();
    let first = decoded(
        child_request("generalPurpose", "parent"),
        "first-child-request",
        Some("spawn-tool"),
    );
    let expected = conversation_identity(None, &first, &registry, "child")
        .await
        .unwrap();
    let wakeup = decoded(
        agent::AgentRunRequest {
            action: Some(agent::ConversationAction {
                action: Some(
                    agent::conversation_action::Action::BackgroundTaskCompletionAction(
                        Default::default(),
                    ),
                ),
                ..Default::default()
            }),
            ..Default::default()
        },
        "child-wakeup-request",
        None,
    );
    assert_eq!(
        conversation_identity(None, &wakeup, &registry, "child")
            .await
            .unwrap(),
        expected
    );
}

#[tokio::test]
async fn a_known_child_cannot_change_its_parent_or_kind() {
    let registry = registry().await;
    let first = decoded(
        child_request("generalPurpose", "parent"),
        "first-child-request",
        Some("spawn-tool"),
    );
    conversation_identity(None, &first, &registry, "child")
        .await
        .unwrap();
    for (kind, parent) in [("shell", "parent"), ("generalPurpose", "other-parent")] {
        let changed = decoded(
            child_request(kind, parent),
            "changed-request",
            Some("resume-tool"),
        );
        let error = conversation_identity(None, &changed, &registry, "child")
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("conversation-identity-inconsistent"),
            "{error}"
        );
    }
}

#[tokio::test]
async fn native_worktree_child_resolves_parent_headers_before_workspace_creation() {
    let registry = registry().await;
    registry
        .insert_local(TransportHandle::pending(
            "parent-run",
            "parent",
            "parent-turn",
        ))
        .await;
    let request = agent::AgentRunRequest {
        conversation_id: Some("child".into()),
        subagent_type_name: Some(worktree::BEST_OF_N_SUBAGENT.into()),
        conversation_state: Some(agent::ConversationStateStructure {
            previous_workspace_uris: vec!["file:///tmp/fixture".into()],
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut child = decoded(request, "child-run", Some("native-task"));
    child.parent_request_id = Some("parent-run".into());
    let prepared = best_of_n_child_for_append(&registry, &child)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(prepared.identity.parent_conversation_id, "parent");
    assert_eq!(prepared.identity.parent_tool_call_id, "native-task");
    assert_eq!(
        prepared.workspace,
        worktree::WorkspaceKind::Local(std::path::PathBuf::from("/tmp/fixture"))
    );
}
