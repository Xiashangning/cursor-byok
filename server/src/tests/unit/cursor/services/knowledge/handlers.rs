use super::store::JournalOp;
use super::*;
use crate::{network::NetworkClients, store::Store};
use axum::{
    http::{StatusCode, Uri},
    Router,
};
use std::{collections::VecDeque, sync::Mutex};
use tokio_util::sync::CancellationToken;

type Captures = Arc<Mutex<Vec<(String, Bytes)>>>;
struct Fixture {
    _root: tempfile::TempDir,
    service: KnowledgeService,
    proxy: proxy::CursorProxy,
    requests: Captures,
    stop: CancellationToken,
    server: tokio::task::JoinHandle<()>,
    database: Store,
}

impl Fixture {
    async fn new(responses: Vec<(StatusCode, Vec<u8>)>) -> Self {
        let root = tempfile::tempdir().unwrap();
        let service = KnowledgeService::with_root(root.path().join("rules")).unwrap();
        let responses = Arc::new(Mutex::new(VecDeque::from(responses)));
        let requests = Captures::default();
        let capture = requests.clone();
        let app = Router::new().fallback(move |uri: Uri, body: Bytes| {
            let response = responses
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected upstream request");
            capture.lock().unwrap().push((uri.path().into(), body));
            async move { response }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let cancellation = stop.clone();
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(cancellation.cancelled_owned())
                .await
                .unwrap();
        });
        let database = Store::connect("sqlite::memory:").await.unwrap();
        let proxy = proxy::CursorProxy::for_test(
            NetworkClients::new(database.clone()),
            format!("http://{address}"),
        );
        Self {
            _root: root,
            service,
            proxy,
            requests,
            stop,
            server,
            database,
        }
    }

    async fn call(&self, method: &str, message: impl Message) -> Response<Body> {
        self.call_with_authorization(method, message, Some("Bearer official-knowledge-test"))
            .await
    }

    async fn call_local(&self, method: &str, message: impl Message) -> Response<Body> {
        self.call_with_authorization(method, message, None).await
    }

    async fn call_with_authorization(
        &self,
        method: &str,
        message: impl Message,
        authorization: Option<&str>,
    ) -> Response<Body> {
        let mut request = Request::post(format!("/aiserver.v1.AiService/KnowledgeBase{method}"))
            .header(header::CONTENT_TYPE, "application/proto");
        if let Some(authorization) = authorization {
            request = request.header(header::AUTHORIZATION, authorization);
        }
        let request = request.body(Body::from(message.encode_to_vec())).unwrap();
        let upstream = Extension(self.proxy.clone());
        let service = Extension(self.service.clone());
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            match method {
                "Add" => add(upstream, service, request).await,
                "List" => list(upstream, service, request).await,
                "Update" => update(upstream, service, request).await,
                "Remove" => remove(upstream, service, request).await,
                _ => panic!("unknown method"),
            }
            .unwrap()
        })
        .await
        .expect("Knowledge handler deadline")
    }

    async fn finish(self) {
        self.stop.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(5), self.server)
            .await
            .unwrap()
            .unwrap();
        self.database.pool().close().await;
    }
}

fn record(id: &str, scope: &str) -> RuleRecord {
    RuleRecord {
        id: id.into(),
        knowledge: format!("bytes-{id}"),
        title: id.into(),
        created_at: "2026-01-01T00:00:00Z".into(),
        is_generated: false,
        git_origin: scope.into(),
    }
}
fn item(id: &str) -> KnowledgeBaseListItem {
    KnowledgeBaseListItem {
        id: id.into(),
        knowledge: "upstream".into(),
        title: id.into(),
        created_at: "2026-01-02T00:00:00Z".into(),
        is_generated: true,
    }
}

#[tokio::test]
async fn local_mock_crud_is_complete_without_upstream_or_official_journal() {
    let fixture = Fixture::new(Vec::new()).await;
    let added = fixture
        .call_local(
            "Add",
            KnowledgeBaseAddRequest {
                knowledge: "local rule".into(),
                title: "local title".into(),
                git_origin: "repoA".into(),
                composer_id: None,
            },
        )
        .await;
    let added =
        KnowledgeBaseAddResponse::decode(to_bytes(added.into_body(), 4096).await.unwrap()).unwrap();
    assert!(added.success);
    assert!(added.id.starts_with(store::LOCAL_ID_PREFIX));

    let listed = fixture
        .call_local("List", KnowledgeBaseListRequest::default())
        .await;
    let listed =
        KnowledgeBaseListResponse::decode(to_bytes(listed.into_body(), 4096).await.unwrap())
            .unwrap();
    assert!(listed.success);
    assert_eq!(listed.all_results.len(), 1);
    assert_eq!(listed.all_results[0].id, added.id);
    assert_eq!(listed.all_results[0].knowledge, "local rule");

    let updated = fixture
        .call_local(
            "Update",
            KnowledgeBaseUpdateRequest {
                id: added.id.clone(),
                knowledge: "updated local rule".into(),
                title: "updated local title".into(),
            },
        )
        .await;
    assert!(
        KnowledgeBaseUpdateResponse::decode(to_bytes(updated.into_body(), 4096).await.unwrap())
            .unwrap()
            .success
    );
    assert_eq!(
        fixture
            .service
            .inner
            .store
            .get(&added.id)
            .unwrap()
            .unwrap()
            .knowledge,
        "updated local rule"
    );

    let removed = fixture
        .call_local(
            "Remove",
            KnowledgeBaseRemoveRequest {
                id: added.id.clone(),
            },
        )
        .await;
    assert!(
        KnowledgeBaseRemoveResponse::decode(to_bytes(removed.into_body(), 4096).await.unwrap())
            .unwrap()
            .success
    );
    assert!(fixture
        .service
        .inner
        .store
        .get(&added.id)
        .unwrap()
        .is_none());
    assert_eq!(fixture.service.inner.store.journal_len().unwrap(), 0);
    assert!(fixture.requests.lock().unwrap().is_empty());
    fixture.finish().await;
}

#[tokio::test]
async fn limited_and_scoped_lists_merge_without_deleting_other_rules_or_widening_scope() {
    for (limit, scope, keep_other) in [
        (Some(1), None, true),
        (Some(0), None, true),
        (None, Some("repoA"), true),
        (None, None, false),
    ] {
        let results = if limit == Some(0) {
            vec![]
        } else if scope.is_some() {
            vec![item("c")]
        } else {
            vec![item("a")]
        };
        let fixture = Fixture::new(vec![(
            StatusCode::OK,
            KnowledgeBaseListResponse {
                success: true,
                all_results: results,
            }
            .encode_to_vec(),
        )])
        .await;
        let store = &fixture.service.inner.store;
        store.upsert(&record("a", "repoA")).unwrap();
        store.upsert(&record("b", "repoB")).unwrap();
        let response = fixture
            .call(
                "List",
                KnowledgeBaseListRequest {
                    limit,
                    git_origin: scope.map(str::to_owned),
                },
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(store.get("a").unwrap().unwrap().git_origin, "repoA");
        if let Some(scope) = scope {
            assert_eq!(store.get("c").unwrap().unwrap().git_origin, scope);
        }
        if limit == Some(1) {
            assert_eq!(store.get("a").unwrap().unwrap().knowledge, "upstream");
        }
        assert_eq!(
            store.get("b").unwrap().is_some(),
            keep_other,
            "{limit:?}/{scope:?}"
        );
        fixture.finish().await;
    }
}

#[tokio::test]
async fn explicit_client_rejections_do_not_become_local_success() {
    for status in [
        StatusCode::BAD_REQUEST,
        StatusCode::UNAUTHORIZED,
        StatusCode::FORBIDDEN,
    ] {
        for method in ["Add", "List", "Update", "Remove"] {
            let fixture = Fixture::new(vec![(status, b"upstream denied".to_vec())]).await;
            let store = &fixture.service.inner.store;
            store.upsert(&record("a", "repoA")).unwrap();
            let response = match method {
                "Add" => {
                    fixture
                        .call(
                            method,
                            KnowledgeBaseAddRequest {
                                knowledge: "new".into(),
                                title: "new".into(),
                                git_origin: "repoA".into(),
                                composer_id: None,
                            },
                        )
                        .await
                }
                "List" => {
                    fixture
                        .call(method, KnowledgeBaseListRequest::default())
                        .await
                }
                "Update" => {
                    fixture
                        .call(
                            method,
                            KnowledgeBaseUpdateRequest {
                                id: "a".into(),
                                knowledge: "changed".into(),
                                title: "changed".into(),
                            },
                        )
                        .await
                }
                _ => {
                    fixture
                        .call(method, KnowledgeBaseRemoveRequest { id: "a".into() })
                        .await
                }
            };
            assert_eq!(response.status(), status);
            assert_eq!(
                to_bytes(response.into_body(), 4096).await.unwrap(),
                "upstream denied"
            );
            assert_eq!(store.get("a").unwrap().unwrap(), record("a", "repoA"));
            assert_eq!(store.list().unwrap().len(), 1);
            assert_eq!(store.journal_len().unwrap(), 0);
            fixture.finish().await;
        }
    }
}

#[tokio::test]
async fn promoted_id_is_used_only_for_the_current_update_or_remove_request() {
    for method in ["Update", "Remove"] {
        let response = if method == "Update" {
            KnowledgeBaseUpdateResponse { success: true }.encode_to_vec()
        } else {
            KnowledgeBaseRemoveResponse { success: true }.encode_to_vec()
        };
        let fixture = Fixture::new(vec![
            (
                StatusCode::OK,
                KnowledgeBaseAddResponse {
                    success: true,
                    id: "42".into(),
                }
                .encode_to_vec(),
            ),
            (StatusCode::OK, response),
        ])
        .await;
        fixture
            .service
            .inner
            .store
            .upsert_and_record_add(&record("local-a", "repoA"), None)
            .unwrap();
        if method == "Update" {
            fixture
                .call(
                    method,
                    KnowledgeBaseUpdateRequest {
                        id: "local-a".into(),
                        knowledge: "changed".into(),
                        title: "changed".into(),
                    },
                )
                .await;
            assert_eq!(
                fixture
                    .service
                    .inner
                    .store
                    .get("42")
                    .unwrap()
                    .unwrap()
                    .knowledge,
                "changed"
            );
            assert_eq!(
                fixture
                    .service
                    .inner
                    .store
                    .get("42")
                    .unwrap()
                    .unwrap()
                    .git_origin,
                "repoA"
            );
        } else {
            fixture
                .call(
                    method,
                    KnowledgeBaseRemoveRequest {
                        id: "local-a".into(),
                    },
                )
                .await;
            assert!(fixture.service.inner.store.get("42").unwrap().is_none());
        }
        {
            let requests = fixture.requests.lock().unwrap();
            assert_eq!(requests.len(), 2);
            assert_eq!(
                KnowledgeBaseAddRequest::decode(requests[0].1.clone())
                    .unwrap()
                    .git_origin,
                "repoA"
            );
            let id = if method == "Update" {
                KnowledgeBaseUpdateRequest::decode(requests[1].1.clone())
                    .unwrap()
                    .id
            } else {
                KnowledgeBaseRemoveRequest::decode(requests[1].1.clone())
                    .unwrap()
                    .id
            };
            assert_eq!(id, "42");
        }
        assert_eq!(fixture.service.inner.store.journal_len().unwrap(), 0);
        fixture.finish().await;
    }
}

#[tokio::test]
async fn rejected_replay_is_returned_without_creating_a_new_offline_success() {
    let fixture = Fixture::new(vec![(StatusCode::FORBIDDEN, b"replay denied".to_vec())]).await;
    let store = &fixture.service.inner.store;
    store
        .upsert_and_record_add(&record("local-a", "repoA"), None)
        .unwrap();
    let response = fixture
        .call(
            "Update",
            KnowledgeBaseUpdateRequest {
                id: "local-a".into(),
                knowledge: "current request".into(),
                title: "new".into(),
            },
        )
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(store.list().unwrap().len(), 1);
    assert_eq!(store.journal_len().unwrap(), 1);
    assert_eq!(store.journal_front().unwrap().unwrap().id, "local-a");
    fixture.finish().await;
}

#[tokio::test]
async fn rejection_keeps_intent_and_does_not_block_healthy_replay_or_unrelated_rpcs() {
    let list_body = KnowledgeBaseListResponse {
        success: true,
        all_results: vec![item("local-bad"), item("42")],
    }
    .encode_to_vec();
    let fixture = Fixture::new(vec![
        (StatusCode::FORBIDDEN, b"permanent denial".to_vec()),
        (
            StatusCode::OK,
            KnowledgeBaseAddResponse {
                success: true,
                id: "42".into(),
            }
            .encode_to_vec(),
        ),
        (StatusCode::OK, list_body.clone()),
        (StatusCode::FORBIDDEN, b"permanent denial".to_vec()),
        (
            StatusCode::OK,
            KnowledgeBaseAddResponse {
                success: true,
                id: "99".into(),
            }
            .encode_to_vec(),
        ),
    ])
    .await;
    let store = &fixture.service.inner.store;
    store
        .upsert_and_record_add(&record("local-bad", "repoA"), None)
        .unwrap();
    store
        .upsert_and_record_add(&record("local-good", "repoB"), None)
        .unwrap();
    let response = fixture
        .call("List", KnowledgeBaseListRequest::default())
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(response.into_body(), 4096).await.unwrap(),
        list_body
    );
    assert_eq!(
        store.get("local-bad").unwrap().unwrap(),
        record("local-bad", "repoA")
    );
    assert_eq!(store.get("42").unwrap().unwrap().git_origin, "repoB");
    let reopened = RuleStore::open(fixture._root.path().join("rules")).unwrap();
    let entry = reopened.journal_front().unwrap().unwrap();
    assert_eq!(entry.id, "local-bad");
    assert_eq!(entry.op, JournalOp::Add);
    let response = fixture
        .call(
            "Add",
            KnowledgeBaseAddRequest {
                knowledge: "new".into(),
                title: "new".into(),
                git_origin: "repoC".into(),
                composer_id: None,
            },
        )
        .await;
    assert!(
        KnowledgeBaseAddResponse::decode(to_bytes(response.into_body(), 4096).await.unwrap())
            .unwrap()
            .success
    );
    assert_eq!(store.journal_len().unwrap(), 1);
    assert_eq!(store.journal_front().unwrap().unwrap().id, "local-bad");
    assert_eq!(fixture.requests.lock().unwrap().len(), 5);
    fixture.finish().await;
}

#[tokio::test]
async fn undecodable_metadata_isolates_only_local_cache_and_preserves_all_original_bytes() {
    for malformed in [
        b"{broken".as_slice(),
        br#"{"rules":{},"journal":[{"op":"unknown"}]}"#.as_slice(),
    ] {
        let body = KnowledgeBaseListResponse {
            success: true,
            all_results: vec![item("fresh")],
        }
        .encode_to_vec();
        let fixture = Fixture::new(vec![
            (StatusCode::OK, body.clone()),
            (StatusCode::FORBIDDEN, b"denied".to_vec()),
        ])
        .await;
        let rules = fixture._root.path().join("rules");
        std::fs::write(rules.join("scoped.md"), b"unknown scope bytes").unwrap();
        std::fs::write(rules.join("meta.json"), malformed).unwrap();
        let response = fixture
            .call("List", KnowledgeBaseListRequest::default())
            .await;
        assert_eq!(to_bytes(response.into_body(), 4096).await.unwrap(), body);
        let denied = fixture
            .call("List", KnowledgeBaseListRequest::default())
            .await;
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        let request = Request::post("/aiserver.v1.AiService/KnowledgeBaseList")
            .body(Body::from(
                KnowledgeBaseListRequest::default().encode_to_vec(),
            ))
            .unwrap();
        assert!(
            list(
                Extension(fixture.proxy.clone()),
                Extension(fixture.service.clone()),
                request
            )
            .await
            .is_err(),
            "offline cache with unknown scope must fail closed"
        );
        assert_eq!(std::fs::read(rules.join("meta.json")).unwrap(), malformed);
        assert_eq!(
            std::fs::read(rules.join("scoped.md")).unwrap(),
            b"unknown scope bytes"
        );
        assert!(!rules.join("fresh.md").exists());
        assert_eq!(fixture.requests.lock().unwrap().len(), 2);
        fixture.finish().await;
    }
}

#[tokio::test]
async fn missing_rule_files_keep_unconfirmed_add_and_update_intents_pending() {
    for (id, add) in [("local-missing", true), ("42", false)] {
        let fixture = Fixture::new(vec![(
            StatusCode::OK,
            KnowledgeBaseListResponse::default().encode_to_vec(),
        )])
        .await;
        let store = &fixture.service.inner.store;
        if add {
            store
                .upsert_and_record_add(&record(id, "repoA"), None)
                .unwrap();
        } else {
            store
                .upsert_and_record_update(&record(id, "repoA"))
                .unwrap();
        }
        std::fs::remove_file(fixture._root.path().join(format!("rules/{id}.md"))).unwrap();
        let response = fixture
            .call("List", KnowledgeBaseListRequest::default())
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let reopened = RuleStore::open(fixture._root.path().join("rules")).unwrap();
        let entry = reopened.journal_front().unwrap().unwrap();
        assert_eq!(entry.id, id);
        assert_eq!(
            entry.op,
            if add {
                JournalOp::Add
            } else {
                JournalOp::Update
            }
        );
        assert_eq!(
            fixture.requests.lock().unwrap().len(),
            1,
            "missing intent was never sent upstream or silently acknowledged"
        );
        fixture.finish().await;
    }
}

#[tokio::test]
async fn duplicate_upstream_ids_are_rejected_without_rewriting_existing_files() {
    const ID: &str = "6117ef27-1824-4a26-804d-323191a44e41";
    for replaying in [false, true] {
        for managed in [false, true] {
            let fixture = Fixture::new(vec![(
                StatusCode::OK,
                KnowledgeBaseAddResponse {
                    success: true,
                    id: ID.into(),
                }
                .encode_to_vec(),
            )])
            .await;
            let rules = fixture._root.path().join("rules");
            let occupied_path = rules.join(format!("{ID}.md"));
            if managed {
                fixture
                    .service
                    .inner
                    .store
                    .upsert(&record(ID, "repoB"))
                    .unwrap();
            } else {
                std::fs::write(&occupied_path, b"manual original\r\n").unwrap();
            }
            let original = std::fs::read(&occupied_path).unwrap();
            fixture
                .service
                .inner
                .store
                .upsert(&record("healthy", "repoC"))
                .unwrap();
            if replaying {
                fixture
                    .service
                    .inner
                    .store
                    .upsert_and_record_add(&record("local-a", "repoA"), None)
                    .unwrap();
            }
            let before_meta = std::fs::read(rules.join("meta.json")).unwrap();
            let response = if replaying {
                fixture
                    .call(
                        "Update",
                        KnowledgeBaseUpdateRequest {
                            id: "local-a".into(),
                            knowledge: "changed".into(),
                            title: "changed".into(),
                        },
                    )
                    .await
            } else {
                fixture
                    .call(
                        "Add",
                        KnowledgeBaseAddRequest {
                            knowledge: "new".into(),
                            title: "new".into(),
                            git_origin: "repoA".into(),
                            composer_id: None,
                        },
                    )
                    .await
            };
            assert_eq!(response.status(), StatusCode::CONFLICT);
            assert!(String::from_utf8(
                to_bytes(response.into_body(), 4096).await.unwrap().to_vec()
            )
            .unwrap()
            .contains("already occupied"));
            let store = &fixture.service.inner.store;
            assert_eq!(std::fs::read(&occupied_path).unwrap(), original);
            assert_eq!(std::fs::read(rules.join("meta.json")).unwrap(), before_meta);
            assert_eq!(store.scope(ID).unwrap(), managed.then(|| "repoB".into()));
            assert!(!store.pending_ids().unwrap().contains(ID));
            assert_eq!(
                store.get(ID).unwrap().unwrap().knowledge,
                if managed {
                    format!("bytes-{ID}")
                } else {
                    "manual original\r\n".into()
                }
            );
            assert!(store.list().unwrap().iter().any(|rule| rule.id == ID));
            assert_eq!(
                store.get("healthy").unwrap().unwrap().knowledge,
                "bytes-healthy"
            );
            assert_eq!(store.scope("healthy").unwrap().as_deref(), Some("repoC"));
            assert_eq!(store.journal_len().unwrap(), usize::from(replaying));
            if replaying {
                assert_eq!(
                    store.get("local-a").unwrap().unwrap(),
                    record("local-a", "repoA")
                );
                let entry = store.journal_front().unwrap().unwrap();
                assert_eq!(entry.id, "local-a");
                assert_eq!(entry.op, JournalOp::Add);
            }
            let reopened = RuleStore::open(rules.clone()).unwrap();
            assert_eq!(
                reopened.get(ID).unwrap().unwrap(),
                store.get(ID).unwrap().unwrap()
            );
            {
                let requests = fixture.requests.lock().unwrap();
                assert_eq!(requests.len(), 1);
                assert!(requests[0].0.ends_with("KnowledgeBaseAdd"));
            }
            fixture.finish().await;
        }
    }
}

#[tokio::test]
async fn damaged_metadata_disables_local_cache_while_unrelated_upstream_data_proceeds() {
    for original in [
        br#"{"rules":{"bad":{"git_origin":42},"good":{"git_origin":"repoA"}},"journal":[]}"#.as_slice(),
        br#"{"rules":{"bad":{"git_origin":"repoB"},"good":{"git_origin":"repoA"}},"journal":[{"op":"future-op","id":"bad","payload":"retained"}]}"#.as_slice(),
    ] {
        let body = KnowledgeBaseListResponse {
            success: true,
            all_results: vec![item("bad"), item("fresh")],
        }
        .encode_to_vec();
        let fixture = Fixture::new(vec![(StatusCode::OK, body.clone())]).await;
        let rules = fixture._root.path().join("rules");
        std::fs::write(rules.join("bad.md"), b"original scoped rule").unwrap();
        std::fs::write(rules.join("good.md"), b"good bytes").unwrap();
        std::fs::write(rules.join("meta.json"), original).unwrap();

        let response = fixture.call("List", KnowledgeBaseListRequest::default()).await;
        assert_eq!(to_bytes(response.into_body(), 4096).await.unwrap(), body);
        let reopened = RuleStore::open(rules.clone()).unwrap();
        assert!(reopened.list().is_err());
        assert!(reopened.get("good").is_err());
        assert_eq!(std::fs::read(rules.join("meta.json")).unwrap(), original);
        assert_eq!(
            std::fs::read(rules.join("bad.md")).unwrap(),
            b"original scoped rule"
        );
        assert_eq!(std::fs::read(rules.join("good.md")).unwrap(), b"good bytes");
        assert!(!rules.join("fresh.md").exists());
        assert_eq!(
            std::fs::read_dir(&rules)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.to_string_lossy().contains(".corrupt-"))
                .count(),
            0
        );
        assert_eq!(fixture.requests.lock().unwrap().len(), 1);
        fixture.finish().await;
    }
}

#[tokio::test]
async fn business_false_is_returned_without_writing_a_local_add() {
    let body = KnowledgeBaseAddResponse {
        success: false,
        id: String::new(),
    }
    .encode_to_vec();
    let fixture = Fixture::new(vec![(StatusCode::OK, body.clone())]).await;
    let response = fixture
        .call(
            "Add",
            KnowledgeBaseAddRequest {
                knowledge: "rejected".into(),
                title: "new".into(),
                git_origin: "repoA".into(),
                composer_id: None,
            },
        )
        .await;
    assert_eq!(to_bytes(response.into_body(), 4096).await.unwrap(), body);
    assert!(fixture.service.inner.store.list().unwrap().is_empty());
    assert_eq!(fixture.service.inner.store.journal_len().unwrap(), 0);
    fixture.finish().await;
}

#[tokio::test]
async fn current_update_and_remove_business_false_preserve_rules_without_offline_success() {
    for method in ["Update", "Remove"] {
        for promoted in [false, true] {
            // Explicit false plus an unknown field: returning a freshly encoded
            // local success/failure would lose these exact upstream bytes.
            let denied = vec![0x08, 0x00, 0x98, 0x06, 0x01];
            let mut responses = Vec::new();
            if promoted {
                responses.push((
                    StatusCode::OK,
                    KnowledgeBaseAddResponse {
                        success: true,
                        id: "42".into(),
                    }
                    .encode_to_vec(),
                ));
            }
            responses.push((StatusCode::OK, denied.clone()));
            let fixture = Fixture::new(responses).await;
            let original_id = if promoted { "local-a" } else { "42" };
            let original = record(original_id, "repoA");
            let store = &fixture.service.inner.store;
            if promoted {
                store.upsert_and_record_add(&original, None).unwrap();
            } else {
                store.upsert(&original).unwrap();
            }
            let rules = fixture._root.path().join("rules");
            let before = std::fs::read(rules.join("meta.json")).unwrap();
            let response = if method == "Update" {
                fixture
                    .call(
                        method,
                        KnowledgeBaseUpdateRequest {
                            id: original_id.into(),
                            knowledge: "must not apply".into(),
                            title: "must not apply".into(),
                        },
                    )
                    .await
            } else {
                fixture
                    .call(
                        method,
                        KnowledgeBaseRemoveRequest {
                            id: original_id.into(),
                        },
                    )
                    .await
            };
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(to_bytes(response.into_body(), 4096).await.unwrap(), denied);
            let reopened = RuleStore::open(rules.clone()).unwrap();
            let mut expected = original;
            expected.id = "42".into();
            assert_eq!(reopened.get("42").unwrap().unwrap(), expected);
            assert_eq!(reopened.list().unwrap().len(), 1);
            assert_eq!(reopened.journal_len().unwrap(), 0);
            assert_eq!(
                std::fs::read(rules.join("42.md")).unwrap(),
                expected.knowledge.as_bytes()
            );
            if promoted {
                assert!(reopened.get("local-a").unwrap().is_none());
            } else {
                assert_eq!(std::fs::read(rules.join("meta.json")).unwrap(), before);
            }
            {
                let requests = fixture.requests.lock().unwrap();
                assert_eq!(requests.len(), if promoted { 2 } else { 1 });
                let (path, body) = requests.last().unwrap();
                assert!(path.ends_with(&format!("KnowledgeBase{method}")));
                let id = if method == "Update" {
                    KnowledgeBaseUpdateRequest::decode(body.clone()).unwrap().id
                } else {
                    KnowledgeBaseRemoveRequest::decode(body.clone()).unwrap().id
                };
                assert_eq!(id, "42");
            }
            fixture.finish().await;
        }
    }
}

#[tokio::test]
async fn upstream_add_success_survives_a_later_local_cache_write_failure() {
    let root = tempfile::tempdir().unwrap();
    let service = KnowledgeService::with_root(root.path().join("rules")).unwrap();
    let meta = root.path().join("rules/meta.json");
    let reply = KnowledgeBaseAddResponse {
        success: true,
        id: "official-id".into(),
    }
    .encode_to_vec();
    let expected = reply.clone();
    let app = Router::new().fallback(move || {
        // The handler already replayed its empty journal before this response.
        std::fs::create_dir(&meta).unwrap();
        let reply = reply.clone();
        async move { reply }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let stop = CancellationToken::new();
    let shutdown = stop.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(shutdown.cancelled_owned())
            .await
            .unwrap()
    });
    let database = Store::connect("sqlite::memory:").await.unwrap();
    let proxy = proxy::CursorProxy::for_test(
        NetworkClients::new(database.clone()),
        format!("http://{address}"),
    );
    let message = KnowledgeBaseAddRequest {
        knowledge: "accepted bytes".into(),
        title: "title".into(),
        git_origin: "repoA".into(),
        composer_id: None,
    };
    let request = Request::post("/aiserver.v1.AiService/KnowledgeBaseAdd")
        .header(header::AUTHORIZATION, "Bearer official-knowledge-test")
        .body(Body::from(message.encode_to_vec()))
        .unwrap();
    let response = add(Extension(proxy), Extension(service), request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(response.into_body(), 4096).await.unwrap(),
        expected
    );
    assert!(!root.path().join("rules/official-id.md").exists());
    stop.cancel();
    tokio::time::timeout(std::time::Duration::from_secs(3), server)
        .await
        .unwrap()
        .unwrap();
    database.pool().close().await;
}

#[tokio::test]
async fn unreadable_journal_rule_does_not_hide_healthy_local_rules() {
    let fixture = Fixture::new(vec![
        (
            StatusCode::OK,
            KnowledgeBaseAddResponse {
                success: true,
                id: "42".into(),
            }
            .encode_to_vec(),
        ),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            b"list unavailable".to_vec(),
        ),
    ])
    .await;
    let store = &fixture.service.inner.store;
    store.upsert(&record("good", "repoA")).unwrap();
    store
        .upsert_and_record_add(&record("local-bad", "repoA"), None)
        .unwrap();
    let bad = fixture._root.path().join("rules/local-bad.md");
    std::fs::write(&bad, [0xff, 0xfe]).unwrap();
    store
        .upsert_and_record_add(&record("local-healthy", "repoA"), None)
        .unwrap();
    let response = fixture
        .call("List", KnowledgeBaseListRequest::default())
        .await;
    let response =
        KnowledgeBaseListResponse::decode(to_bytes(response.into_body(), 4096).await.unwrap())
            .unwrap();
    let mut ids = response
        .all_results
        .iter()
        .map(|record| record.id.as_str())
        .collect::<Vec<_>>();
    ids.sort();
    assert_eq!(ids, ["42", "good"]);
    assert_eq!(store.journal_len().unwrap(), 1);
    assert_eq!(store.journal_front().unwrap().unwrap().id, "local-bad");
    assert_eq!(std::fs::read(bad).unwrap(), [0xff, 0xfe]);
    {
        let requests = fixture.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].0, "/aiserver.v1.AiService/KnowledgeBaseList");
        assert_eq!(
            KnowledgeBaseAddRequest::decode(requests[0].1.clone())
                .unwrap()
                .knowledge,
            "bytes-local-healthy"
        );
    }
    fixture.finish().await;
}

#[tokio::test]
async fn offline_add_replays_its_composer_and_scope_after_restart() {
    let mut fixture = Fixture::new(vec![
        (StatusCode::SERVICE_UNAVAILABLE, Vec::new()),
        (
            StatusCode::OK,
            KnowledgeBaseAddResponse {
                success: true,
                id: "17353272".into(),
            }
            .encode_to_vec(),
        ),
        (
            StatusCode::OK,
            KnowledgeBaseListResponse {
                success: true,
                all_results: vec![item("17353272")],
            }
            .encode_to_vec(),
        ),
    ])
    .await;
    let response = fixture
        .call(
            "Add",
            KnowledgeBaseAddRequest {
                knowledge: "offline".into(),
                title: "offline title".into(),
                git_origin: "repoA".into(),
                composer_id: Some("composer-9".into()),
            },
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let rules = fixture._root.path().join("rules");
    fixture.service = KnowledgeService::with_root(rules).unwrap();

    let response = fixture
        .call("List", KnowledgeBaseListRequest::default())
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    {
        let requests = fixture.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert!(requests[1].0.ends_with("KnowledgeBaseAdd"));
        let replayed = KnowledgeBaseAddRequest::decode(requests[1].1.clone()).unwrap();
        assert_eq!(replayed.composer_id.as_deref(), Some("composer-9"));
        assert_eq!(replayed.git_origin, "repoA");
        assert_eq!(replayed.knowledge, "offline");
        assert_eq!(replayed.title, "offline title");
    }
    fixture.finish().await;
}
