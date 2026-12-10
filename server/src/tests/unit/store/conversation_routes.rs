use super::*;
use crate::model::{ModelSelection, SelectionParameters};

fn route(conversation_id: &str, model: &str) -> ConversationRoute {
    ConversationRoute {
        conversation_id: conversation_id.into(),
        route: RouteKind::Local,
        model_selection: ModelSelection::Local {
            id: model.into(),
            parameters: SelectionParameters::default(),
        },
        subagent_kind: None,
    }
}

async fn store() -> Store {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("routes.db").display()
    ))
    .await
    .unwrap();
    std::mem::forget(directory);
    store
}

#[tokio::test]
async fn claim_is_first_writer_wins_and_round_trips_four_fields() {
    let store = store().await;
    let first = route("conversation-1", "model-a");
    let claimed = store.claim_conversation_route(&first).await.unwrap();
    assert_eq!(claimed, first);

    let second = route("conversation-1", "model-b");
    let existing = store.claim_conversation_route(&second).await.unwrap();
    assert_eq!(existing.model_selection.id(), "model-a");
    assert_eq!(existing.route, RouteKind::Local);
    assert_eq!(existing.subagent_kind, None);
}

#[tokio::test]
async fn official_route_keeps_its_model_and_child_kind() {
    let store = store().await;
    let mut official = route("conversation-2", "gpt-5");
    official.route = RouteKind::Official;
    official.model_selection = ModelSelection::Official {
        model: "gpt-5".into(),
        parameters: SelectionParameters::default(),
    };
    official.subagent_kind = Some("generalPurpose".into());
    store.claim_conversation_route(&official).await.unwrap();

    let loaded = store
        .conversation_route("conversation-2")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(loaded.route, RouteKind::Official);
    assert_eq!(loaded.model_selection.id(), "gpt-5");
    assert_eq!(loaded.subagent_kind.as_deref(), Some("generalPurpose"));
}

#[tokio::test]
async fn unknown_conversation_has_no_projection() {
    let store = store().await;
    assert!(store
        .conversation_route("conversation-missing")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn replace_updates_route_and_model_but_keeps_an_existing_child_kind() {
    let store = store().await;
    let mut original = route("conversation-replace", "model-a");
    original.subagent_kind = Some("explore".into());
    store.claim_conversation_route(&original).await.unwrap();

    let mut replaced = route("conversation-replace", "gpt-5");
    replaced.route = RouteKind::Official;
    replaced.model_selection = ModelSelection::Official {
        model: "gpt-5".into(),
        parameters: SelectionParameters::default(),
    };
    replaced.subagent_kind = Some("generalPurpose".into());
    store.replace_conversation_route(&replaced).await.unwrap();

    let loaded = store
        .conversation_route("conversation-replace")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(loaded.route, RouteKind::Official);
    assert_eq!(loaded.model_selection.id(), "gpt-5");
    assert_eq!(
        loaded.subagent_kind.as_deref(),
        Some("explore"),
        "an existing child kind is never overwritten"
    );
}

#[tokio::test]
async fn replace_fills_a_missing_child_kind() {
    let store = store().await;
    store
        .claim_conversation_route(&route("conversation-kind", "model-a"))
        .await
        .unwrap();

    let mut replaced = route("conversation-kind", "model-b");
    replaced.subagent_kind = Some("generalPurpose".into());
    store.replace_conversation_route(&replaced).await.unwrap();

    let loaded = store
        .conversation_route("conversation-kind")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(loaded.model_selection.id(), "model-b");
    assert_eq!(loaded.subagent_kind.as_deref(), Some("generalPurpose"));
}

#[tokio::test]
async fn replace_of_an_unknown_conversation_changes_nothing() {
    let store = store().await;
    store
        .replace_conversation_route(&route("conversation-missing", "model-a"))
        .await
        .unwrap();
    assert!(store
        .conversation_route("conversation-missing")
        .await
        .unwrap()
        .is_none());
}
