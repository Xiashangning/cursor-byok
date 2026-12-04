use crate::api::cursor::upstream::{rewrite, OfficialTarget};
use crate::cursor::protocol::proto::agent::v1 as agent;
use crate::model::SelectionParameters;
use prost::Message;

fn message() -> agent::AgentClientMessage {
    agent::AgentClientMessage {
        message: Some(agent::agent_client_message::Message::RunRequest(
            agent::AgentRunRequest {
                conversation_id: Some("conversation".into()),
                conversation_state: Some(agent::ConversationStateStructure::default()),
                action: Some(agent::ConversationAction {
                    action: Some(agent::conversation_action::Action::UserMessageAction(
                        agent::UserMessageAction {
                            user_message: Some(agent::UserMessage {
                                text: "hello".into(),
                                message_id: "user-1".into(),
                                ..Default::default()
                            }),
                            request_context: Some(agent::RequestContext {
                                env: Some(agent::RequestContextEnv {
                                    workspace_paths: vec!["/old".into()],
                                    project_folder: "/old".into(),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                    )),
                    ..Default::default()
                }),
                run_id: Some("old-run".into()),
                agent_session_id: Some("old-session".into()),
                client_llm_gateway_credential: Some(Default::default()),
                requested_model: Some(agent::RequestedModel {
                    model_id: "local-model".into(),
                    ..Default::default()
                }),
                model_details: Some(agent::ModelDetails {
                    model_id: "local-model".into(),
                    display_model_id: "local-model".into(),
                    display_name: "Local Model".into(),
                    aliases: vec!["local-alias".into()],
                    ..Default::default()
                }),
                selected_subagent_models: vec![agent::RequestedModel {
                    model_id: "local-subagent".into(),
                    credentials: Some(agent::requested_model::Credentials::ApiKeyCredentials(
                        agent::ApiKeyCredentials {
                            api_key: "secret".into(),
                            base_url: None,
                        },
                    )),
                    ..Default::default()
                }],
                ..Default::default()
            },
        )),
    }
}

#[test]
fn official_rewrite_replaces_identity_and_workspace_and_keeps_canonical_text() {
    let history = agent::ConversationStateStructure {
        turns: vec![vec![9; 32]],
        file_states: std::collections::HashMap::from([("/tmp/a".into(), vec![1, 2, 3, 4])]),
        ..Default::default()
    }
    .encode_to_vec();
    let target = OfficialTarget {
        model: "official-model".into(),
        parameters: SelectionParameters {
            context: Some("200k".into()),
            reasoning: Some("high".into()),
            fast: Some(true),
        },
        history: Some(history.clone()),
        blobs: vec![(vec![7; 32], vec![1, 2, 3])],
        workspace: Some("/worktrees/child".into()),
    };
    let bytes = rewrite(&message(), &target).unwrap();
    let rewritten = agent::AgentClientMessage::decode(bytes.as_slice()).unwrap();
    let Some(agent::agent_client_message::Message::RunRequest(request)) = rewritten.message else {
        panic!("expected a RunRequest");
    };
    assert_eq!(
        request
            .model_details
            .as_ref()
            .map(|details| details.model_id.as_str()),
        Some("official-model")
    );
    assert_eq!(
        request
            .requested_model
            .as_ref()
            .map(|model| model.model_id.as_str()),
        Some("official-model")
    );
    assert_eq!(
        request
            .requested_model
            .as_ref()
            .map(|model| model.parameters.len()),
        Some(3)
    );
    assert_eq!(request.run_id, None);
    assert_eq!(request.agent_session_id, None);
    assert!(request.client_llm_gateway_credential.is_none());
    assert!(request.selected_subagent_models.is_empty());
    assert!(request.selected_subagent_model_details.is_empty());
    assert!(request.subagent_model_overrides.is_empty());
    let details = request.model_details.as_ref().unwrap();
    assert!(details.aliases.is_empty());
    assert!(details.display_name.is_empty());
    assert!(details.display_name_short.is_empty());
    assert_eq!(details.max_mode, None);
    assert_eq!(
        request
            .conversation_state
            .as_ref()
            .map(|state| state.turns.clone()),
        Some(vec![vec![9; 32]])
    );
    assert_eq!(
        request
            .conversation_state
            .as_ref()
            .map(|state| state.previous_workspace_uris.clone()),
        Some(vec!["/worktrees/child".into()])
    );
    let env = request
        .action
        .as_ref()
        .and_then(|action| action.action.as_ref())
        .and_then(|action| match action {
            agent::conversation_action::Action::UserMessageAction(user) => {
                user.request_context.as_ref()
            }
            _ => None,
        })
        .and_then(|context| context.env.as_ref())
        .unwrap();
    assert_eq!(env.workspace_paths, vec!["/worktrees/child"]);
    assert_eq!(env.project_folder, "/worktrees/child");
    assert_eq!(request.pre_fetched_blobs.len(), 1);
    assert_eq!(request.pre_fetched_blobs[0].id, vec![7; 32]);
}

#[test]
fn official_rewrite_deduplicates_prefetched_blobs_and_rejects_non_run_messages() {
    let mut original = message();
    if let Some(agent::agent_client_message::Message::RunRequest(request)) =
        original.message.as_mut()
    {
        request.pre_fetched_blobs = vec![agent::PreFetchedBlob {
            id: vec![7; 32],
            value: vec![1, 2, 3],
        }];
    }
    let target = OfficialTarget {
        model: "official".into(),
        parameters: Default::default(),
        history: None,
        blobs: vec![(vec![7; 32], vec![1, 2, 3])],
        workspace: None,
    };
    let rewritten =
        agent::AgentClientMessage::decode(rewrite(&original, &target).unwrap().as_slice()).unwrap();
    let Some(agent::agent_client_message::Message::RunRequest(request)) = rewritten.message else {
        panic!("expected a RunRequest");
    };
    assert_eq!(request.pre_fetched_blobs.len(), 1);

    let other = agent::AgentClientMessage {
        message: Some(agent::agent_client_message::Message::ClientHeartbeat(
            Default::default(),
        )),
    };
    assert!(rewrite(&other, &target).is_err());
}

#[test]
fn local_model_injection_preserves_history_bytes() {
    let mut original = message();
    if let Some(agent::agent_client_message::Message::RunRequest(request)) =
        original.message.as_mut()
    {
        request.conversation_state = Some(agent::ConversationStateStructure {
            turns: vec![vec![7; 32]],
            root_prompt_messages_json: vec![b"opaque-history".to_vec()],
            ..Default::default()
        });
    }
    let bytes = original.encode_to_vec();
    let patched = crate::api::cursor::upstream::inject_local_model(&bytes, "byok-model").unwrap();
    let decoded = agent::AgentClientMessage::decode(patched.as_slice()).unwrap();
    let Some(agent::agent_client_message::Message::RunRequest(request)) = decoded.message else {
        panic!("expected a RunRequest");
    };
    assert_eq!(
        request
            .requested_model
            .as_ref()
            .map(|model| model.model_id.as_str()),
        Some("byok-model")
    );
    assert_eq!(
        request
            .conversation_state
            .as_ref()
            .map(|state| state.encode_to_vec()),
        original.message.as_ref().and_then(|message| match message {
            agent::agent_client_message::Message::RunRequest(request) => request
                .conversation_state
                .as_ref()
                .map(|state| state.encode_to_vec()),
            _ => None,
        })
    );
}

#[test]
fn local_model_injection_preserves_a_large_history_without_reencoding_it() {
    let mut original = message();
    let large = vec![7u8; 1024 * 1024];
    if let Some(agent::agent_client_message::Message::RunRequest(request)) =
        original.message.as_mut()
    {
        request.conversation_state = Some(agent::ConversationStateStructure {
            root_prompt_messages_json: vec![large.clone()],
            turns: vec![vec![3; 32]],
            ..Default::default()
        });
    }
    let bytes = original.encode_to_vec();
    let patched = crate::api::cursor::upstream::inject_local_model(&bytes, "byok-model").unwrap();
    let decoded = agent::AgentClientMessage::decode(patched.as_slice()).unwrap();
    let Some(agent::agent_client_message::Message::RunRequest(request)) = decoded.message else {
        panic!("expected a RunRequest");
    };
    assert_eq!(
        request
            .conversation_state
            .unwrap()
            .root_prompt_messages_json,
        vec![large]
    );
}
