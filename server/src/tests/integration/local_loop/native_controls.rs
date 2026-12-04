//! Synthetic Bidi client baseline, not evidence of native Cursor UI controls.
//! Reuses the real Node/provider harness; first-text gates prevent timing races.

use super::*;
use tokio::sync::oneshot;

const TREE: [(&str, Option<&str>); 5] = [
    ("parent", None),
    ("child-a", Some("parent")),
    ("child-b", Some("parent")),
    ("grandchild", Some("child-a")),
    ("great-grandchild", Some("grandchild")),
];

fn tree_message(model: &str, id: &str, parent: Option<&str>) -> pb::AgentClientMessage {
    let mut message = run_message(model);
    let Some(pb::agent_client_message::Message::RunRequest(request)) = &mut message.message else {
        unreachable!()
    };
    request.conversation_id = Some(id.into());
    if let Some(parent) = parent {
        request.subagent_type_name = Some("generalPurpose".into());
        request.transcript_parent_conversation_id = Some(parent.into());
        request
            .conversation_state
            .as_mut()
            .unwrap()
            .subagent_runs_by_parent_tool_call_id
            .insert(
                format!("call-{id}"),
                pb::SubagentRunState {
                    parent_tool_call_id: format!("call-{id}"),
                    subagent_id: Some(id.into()),
                    environment: pb::SubagentExecutionEnvironment::Local as i32,
                    status: pb::SubagentRunStatus::Running as i32,
                    ..Default::default()
                },
            );
    }
    message
}

#[tokio::test]
async fn independent_run_tree_parent_and_child_own_cancel_paths() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let harness = harness(ProviderMode::Hold).await;
        let mut ready = Vec::new();
        let mut commands = Vec::new();
        let mut settled = Vec::new();
        let mut runs = Vec::new();
        for (id, parent) in TREE {
            let (ready_tx, ready_rx) = oneshot::channel();
            let (cancel_tx, cancel_rx) = oneshot::channel();
            let (settled_tx, settled_rx) = oneshot::channel();
            ready.push(ready_rx);
            commands.push(cancel_tx);
            settled.push(settled_rx);
            let harness = &harness;
            runs.push(async move {
                let output = drive_message_with_gate(
                    harness,
                    id,
                    tree_message(&harness.model_hash, id, parent),
                    None,
                    Some(FirstTextGate {
                        ready: ready_tx,
                        cancel: cancel_rx,
                    }),
                )
                .await;
                settled_tx.send(()).unwrap();
                output
            });
        }
        let coordinate = async {
            for barrier in ready {
                barrier
                    .await
                    .expect("Run ended before first inference output");
            }
            assert_eq!(harness.requests.load(Ordering::SeqCst), TREE.len());
            let mut commands = commands.into_iter();
            let mut settled = settled.into_iter();
            commands.next().unwrap().send(true).unwrap();
            settled.next().unwrap().await.unwrap();
            commands.next().unwrap().send(true).unwrap();
            settled.next().unwrap().await.unwrap();
            // This baseline does not claim subtree cancellation: later host
            // work must change the grandchild expectations for that contract.
            for command in commands {
                command.send(false).unwrap();
            }
            harness.release.notify_waiters();
            for completion in settled {
                completion.await.unwrap();
            }
        };
        let (outputs, ()) = tokio::join!(futures_util::future::join_all(runs), coordinate);
        for (index, output) in outputs.iter().enumerate() {
            assert!(
                output.terminal.is_some(),
                "{} missing terminal",
                TREE[index].0
            );
            if index < 2 {
                assert_eq!(terminal_code(output), Some("canceled"), "{}", TREE[index].0);
                assert_eq!(output.text, "first");
            } else {
                assert_eq!(terminal_code(output), None, "{}", TREE[index].0);
                assert_eq!(output.text, "first second", "{}", TREE[index].0);
            }
        }
    })
    .await
    .expect("independent Run lifecycle barriers did not settle");
}

#[test]
fn cancel_subagent_wire_preserves_conversation_and_tool_call_targets() {
    for id in ["child-a", "call-child-a"] {
        let message = pb::AgentClientMessage {
            message: Some(pb::agent_client_message::Message::ConversationAction(
                pb::ConversationAction {
                    action: Some(pb::conversation_action::Action::CancelSubagentAction(
                        pb::CancelSubagentAction {
                            subagent_id: id.into(),
                        },
                    )),
                    ..Default::default()
                },
            )),
        };
        let bytes = message.encode_to_vec();
        let decoded = pb::AgentClientMessage::decode(bytes.as_slice()).unwrap();
        assert_eq!(decoded, message);
    }
}
