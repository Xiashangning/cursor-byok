use super::*;
use crate::{network::NetworkClients, store::Store};
use axum::{
    http::{Response, StatusCode},
    routing::post,
    Router,
};
use tokio_util::sync::CancellationToken;

fn record(id: &str) -> RuleRecord {
    RuleRecord {
        id: id.into(),
        knowledge: "knowledge".into(),
        title: "title".into(),
        created_at: "2026-01-01T00:00:00.000Z".into(),
        is_generated: false,
        git_origin: "repoA".into(),
    }
}

#[test]
fn mirror_preserves_unowned_uuid_markdown_across_all_list_paths_and_reopen() {
    const ID: &str = "e6296d5f-3d71-4f46-923a-f6980d98bc31";
    for (complete, scope, pending) in [
        (true, "", false),
        (false, "", false),
        (false, "repoA", false),
        (true, "", true),
    ] {
        let root = tempfile::tempdir().unwrap();
        let rules = root.path().join("rules");
        let store = RuleStore::open(rules.clone()).unwrap();
        std::fs::write(rules.join(format!("{ID}.md")), b"manual UUID bytes\r\n").unwrap();
        store.upsert(&record("owned")).unwrap();
        if pending {
            store
                .upsert_and_record_add(&record("local-pending"), None)
                .unwrap();
        }
        let items = || {
            vec![
                KnowledgeBaseListItem {
                    id: ID.into(),
                    knowledge: "remote collision".into(),
                    ..KnowledgeBaseListItem::default()
                },
                KnowledgeBaseListItem {
                    id: "owned".into(),
                    knowledge: "owned refreshed".into(),
                    ..KnowledgeBaseListItem::default()
                },
            ]
        };
        mirror(&store, items(), scope, complete).unwrap();
        drop(store);
        let reopened = RuleStore::open(rules.clone()).unwrap();
        mirror(&reopened, items(), scope, complete).unwrap();
        assert_eq!(
            std::fs::read(rules.join(format!("{ID}.md"))).unwrap(),
            b"manual UUID bytes\r\n"
        );
        assert_eq!(
            reopened.scope(ID).unwrap(),
            None,
            "handwritten files must not become managed"
        );
        assert_eq!(
            reopened.get("owned").unwrap().unwrap().knowledge,
            "owned refreshed"
        );
        assert_eq!(reopened.scope("owned").unwrap().as_deref(), Some("repoA"));
        assert_eq!(reopened.journal_len().unwrap(), usize::from(pending));
        if pending {
            assert_eq!(
                reopened.get("local-pending").unwrap().unwrap(),
                record("local-pending")
            );
        }
    }
}

#[tokio::test]
async fn business_rejections_preserve_status_bytes_and_intent_for_all_operations() {
    for op in [JournalOp::Add, JournalOp::Update, JournalOp::Remove] {
        let root = tempfile::tempdir().unwrap();
        let rules = root.path().join("rules");
        let store = RuleStore::open(rules.clone()).unwrap();
        let (path, body) = match op {
            JournalOp::Add => {
                store
                    .upsert_and_record_add(&record("local-a"), None)
                    .unwrap();
                (
                    ADD_PATH,
                    KnowledgeBaseAddResponse {
                        success: false,
                        id: String::new(),
                    }
                    .encode_to_vec(),
                )
            }
            JournalOp::Update => {
                store.upsert_and_record_update(&record("42")).unwrap();
                (
                    UPDATE_PATH,
                    KnowledgeBaseUpdateResponse { success: false }.encode_to_vec(),
                )
            }
            JournalOp::Remove => {
                store.upsert(&record("42")).unwrap();
                store.remove_and_record("42").unwrap();
                (
                    REMOVE_PATH,
                    KnowledgeBaseRemoveResponse { success: false }.encode_to_vec(),
                )
            }
        };
        let id = if op == JournalOp::Add {
            "local-a"
        } else {
            "42"
        };
        let expected = body.clone();
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = calls.clone();
        let app = Router::new().route(
            path,
            post(move || {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let body = body.clone();
                async move { Response::new(Body::from(body)) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let shutdown = stop.clone();
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(shutdown.cancelled_owned())
                .await
                .unwrap();
        });
        let database = Store::connect("sqlite::memory:").await.unwrap();
        let upstream = proxy::CursorProxy::for_test(
            NetworkClients::new(database.clone()),
            format!("http://{address}"),
        );
        let result = replay(&upstream, &HeaderMap::new(), &store, Some(id))
            .await
            .unwrap();
        let rejection = result.rejection.unwrap();
        assert_eq!(rejection.status, StatusCode::OK);
        assert_eq!(rejection.body, expected);
        let reopened = RuleStore::open(rules).unwrap();
        let entry = reopened.journal_front().unwrap().unwrap();
        assert_eq!(entry.op, op);
        assert_eq!(entry.id, id);
        // Restart retains the intent, not a persisted copy of the failure response.
        let repeated = replay(&upstream, &HeaderMap::new(), &reopened, Some(id))
            .await
            .unwrap();
        assert_eq!(repeated.rejection.unwrap().body, expected);
        assert_eq!(reopened.journal_len().unwrap(), 1);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        stop.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
        database.pool().close().await;
    }
}
