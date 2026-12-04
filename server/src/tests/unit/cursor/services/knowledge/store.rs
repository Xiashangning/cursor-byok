use super::*;
use std::sync::Arc;

fn record(id: &str, knowledge: &str, created_at: &str) -> RuleRecord {
    RuleRecord {
        id: id.into(),
        knowledge: knowledge.into(),
        title: format!("title-{id}"),
        created_at: created_at.into(),
        is_generated: false,
        git_origin: String::new(),
    }
}

fn journal(store: &RuleStore) -> Vec<JournalEntry> {
    store.read_meta().unwrap().journal
}

#[test]
fn upserts_lists_and_removes_rules() {
    let root = tempfile::tempdir().unwrap();
    let store = RuleStore::open(root.path().join("rules")).unwrap();
    store
        .upsert(&record("100", "older", "2026-01-01T00:00:00.000Z"))
        .unwrap();
    store
        .upsert(&record("200", "newer", "2026-02-01T00:00:00.000Z"))
        .unwrap();

    let listed = store.list().unwrap();
    assert_eq!(
        listed
            .iter()
            .map(|rule| rule.id.as_str())
            .collect::<Vec<_>>(),
        ["200", "100"],
        "list is sorted by created_at descending"
    );
    assert_eq!(listed[0].knowledge, "newer");
    assert_eq!(listed[0].title, "title-200");

    store.remove("200").unwrap();
    assert!(store.get("200").unwrap().is_none());
    assert_eq!(store.list().unwrap().len(), 1);
}

#[test]
fn rejects_path_traversal_ids() {
    let root = tempfile::tempdir().unwrap();
    let store = RuleStore::open(root.path().join("rules")).unwrap();
    assert!(store.get("../escape").is_err());
    assert!(store.get("a/b").is_err());
    assert!(store.get("").is_err());
}

#[test]
fn compacts_offline_journal() {
    let root = tempfile::tempdir().unwrap();
    let store = RuleStore::open(root.path().join("rules")).unwrap();

    // 离线新增后再更新:回放 add 即可携带最新内容,不产生 update 日志。
    store
        .upsert_and_record_add(&record("local-a", "v1", "2026-01-01T00:00:00.000Z"), None)
        .unwrap();
    store
        .upsert_and_record_update(&record("local-a", "v2", "2026-01-01T00:00:00.000Z"))
        .unwrap();
    assert_eq!(
        journal(&store),
        vec![JournalEntry {
            op: JournalOp::Add,
            id: "local-a".into(),
            composer_id: None,
        }]
    );

    // 离线新增后又删除:上游从未见过它,日志清空。
    store.remove_and_record("local-a").unwrap();
    assert!(journal(&store).is_empty());

    // 更新上游已有规则:多次更新合并为一条;删除后 update 日志被顶替。
    let existing = record("42", "v1", "2026-01-01T00:00:00.000Z");
    store.upsert_and_record_update(&existing).unwrap();
    store.upsert_and_record_update(&existing).unwrap();
    assert_eq!(
        journal(&store),
        vec![JournalEntry {
            op: JournalOp::Update,
            id: "42".into(),
            composer_id: None,
        }]
    );
    store.remove_and_record("42").unwrap();
    assert_eq!(
        journal(&store),
        vec![JournalEntry {
            op: JournalOp::Remove,
            id: "42".into(),
            composer_id: None,
        }]
    );
}

#[test]
fn promote_renames_rule_and_journal_ids() {
    let root = tempfile::tempdir().unwrap();
    let store = RuleStore::open(root.path().join("rules")).unwrap();
    store
        .upsert_and_record_add(
            &record("local-a", "content", "2026-01-01T00:00:00.000Z"),
            None,
        )
        .unwrap();

    store.promote_and_pop("local-a", "17353272").unwrap();

    assert!(store.get("local-a").unwrap().is_none());
    let promoted = store.get("17353272").unwrap().unwrap();
    assert_eq!(promoted.knowledge, "content");
    assert_eq!(promoted.title, "title-local-a");
    assert!(journal(&store).is_empty());
}

#[test]
fn promotion_conflict_preserves_both_rules_scope_and_journal() {
    for managed in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let store = RuleStore::open(root.path().join("rules")).unwrap();
        let mut pending = record("local-a", "pending", "2026-01-01T00:00:00Z");
        pending.git_origin = "repoA".into();
        store.upsert_and_record_add(&pending, None).unwrap();
        let mut occupied = record("42", "original", "2026-01-02T00:00:00Z");
        occupied.git_origin = "repoB".into();
        if managed {
            store.upsert(&occupied).unwrap();
        } else {
            std::fs::write(store.rule_path("42"), b"manual original").unwrap();
        }
        let before = std::fs::read(store.meta_path()).unwrap();
        let error = store.promote_and_pop("local-a", "42").unwrap_err();
        assert!(error.to_string().contains("already occupied"));
        let before: serde_json::Value = serde_json::from_slice(&before).unwrap();
        let after: serde_json::Value =
            serde_json::from_slice(&std::fs::read(store.meta_path()).unwrap()).unwrap();
        assert_eq!(after, before);
        assert_eq!(store.get("local-a").unwrap().unwrap(), pending);
        assert_eq!(
            std::fs::read(store.rule_path("42")).unwrap(),
            if managed {
                b"original".as_slice()
            } else {
                b"manual original".as_slice()
            }
        );
        let reopened = RuleStore::open(store.root.clone()).unwrap();
        assert_eq!(
            reopened.get("42").unwrap().unwrap().knowledge,
            if managed {
                "original"
            } else {
                "manual original"
            }
        );
        assert_eq!(
            reopened.scope("42").unwrap(),
            managed.then(|| "repoB".into())
        );
        assert!(!reopened.pending_ids().unwrap().contains("42"));
        assert_eq!(journal(&reopened), journal(&store));
        assert!(!store.transaction_path().exists());
    }
}

#[test]
fn occupied_target_keeps_its_own_pending_intent_after_conflict() {
    for promoting in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let rules = root.path().join("rules");
        let store = RuleStore::open(rules.clone()).unwrap();
        store
            .upsert_and_record_add(&record("local-a", "source", "2026-01-01T00:00:00Z"), None)
            .unwrap();
        let mut target = record("42", "target pending", "2026-01-02T00:00:00Z");
        target.git_origin = "repoB".into();
        store.upsert_and_record_update(&target).unwrap();
        let before = journal(&store);
        let error = if promoting {
            store.promote_and_pop("local-a", "42").unwrap_err()
        } else {
            store
                .insert_new(&record("42", "incoming", "2026-01-03T00:00:00Z"))
                .unwrap_err()
        };
        assert!(error.to_string().contains("already occupied"));
        let reopened = RuleStore::open(rules.clone()).unwrap();
        assert!(reopened.pending_ids().unwrap().contains("42"));
        let meta = reopened.read_meta().unwrap();
        assert_eq!(meta.journal, before);
        assert_eq!(reopened.scope("42").unwrap().as_deref(), Some("repoB"));
        assert_eq!(
            std::fs::read(rules.join("42.md")).unwrap(),
            b"target pending"
        );
        assert_eq!(std::fs::read(rules.join("local-a.md")).unwrap(), b"source");
        assert_eq!(reopened.get("42").unwrap().unwrap(), target);
    }
}

#[test]
fn replace_all_mirrors_upstream_state() {
    let root = tempfile::tempdir().unwrap();
    let store = RuleStore::open(root.path().join("rules")).unwrap();
    store
        .upsert(&record("stale", "gone soon", "2026-01-01T00:00:00.000Z"))
        .unwrap();

    store
        .replace_all(&[record(
            "17353272",
            "from upstream",
            "2026-02-01T00:00:00.000Z",
        )])
        .unwrap();

    let listed = store.list().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, "17353272");
    assert_eq!(listed[0].knowledge, "from upstream");
    assert!(store.get("stale").unwrap().is_none());
}

#[test]
fn replace_all_preserves_local_only_rules_and_metadata() {
    let root = tempfile::tempdir().unwrap();
    let store = RuleStore::open(root.path().join("rules")).unwrap();
    let local = RuleRecord {
        git_origin: "repo-local".into(),
        ..record("local-only", "keep me", "2026-01-01T00:00:00.000Z")
    };
    store.upsert(&local).unwrap();
    store
        .upsert(&record("stale", "delete me", "2026-01-01T00:00:00.000Z"))
        .unwrap();

    store
        .replace_all(&[record("fresh", "from upstream", "2026-02-01T00:00:00.000Z")])
        .unwrap();

    assert_eq!(store.get(&local.id).unwrap(), Some(local.clone()));
    assert_eq!(
        store.scope(&local.id).unwrap().as_deref(),
        Some("repo-local")
    );
    assert!(store.get("stale").unwrap().is_none());
    assert_eq!(
        store.get("fresh").unwrap().unwrap().knowledge,
        "from upstream"
    );
}

#[test]
fn corrupt_metadata_is_reported_without_losing_scope_or_journal_bytes() {
    let root = tempfile::tempdir().unwrap();
    let rules = root.path().join("rules");
    let store = RuleStore::open(rules.clone()).unwrap();
    store
        .upsert(&record("100", "kept", "2026-01-01T00:00:00.000Z"))
        .unwrap();
    std::fs::write(rules.join(META_FILE), b"{broken").unwrap();

    assert!(
        store.list().is_err(),
        "unknown scope must never become a global rule"
    );
    assert_eq!(std::fs::read(rules.join(META_FILE)).unwrap(), b"{broken");
    assert_eq!(std::fs::read(rules.join("100.md")).unwrap(), b"kept");
    assert!(store
        .upsert(&record("200", "newer", "2026-02-01T00:00:00.000Z"))
        .is_err());
}

#[test]
fn replace_all_ignores_invalid_markdown_names() {
    let root = tempfile::tempdir().unwrap();
    let rules = root.path().join("rules");
    let store = RuleStore::open(rules.clone()).unwrap();
    std::fs::write(rules.join("My Notes.md"), "hand written").unwrap();

    store
        .replace_all(&[record(
            "17353272",
            "from upstream",
            "2026-02-01T00:00:00.000Z",
        )])
        .unwrap();

    let listed = store.list().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, "17353272");
    // 非法文件名不是本地镜像的一部分,原样保留而不是让镜像失败。
    assert!(rules.join("My Notes.md").exists());
}

#[test]
fn metadata_io_errors_are_reported() {
    let root = tempfile::tempdir().unwrap();
    let rules = root.path().join("rules");
    let store = RuleStore::open(rules.clone()).unwrap();
    std::fs::create_dir(rules.join(META_FILE)).unwrap();

    assert!(store.list().is_err());
}

#[test]
fn recovers_interrupted_markdown_and_journal_commit() {
    let root = tempfile::tempdir().unwrap();
    let rules = root.path().join("rules");
    let store = RuleStore::open(rules.clone()).unwrap();
    let pending = record("local-a", "durable", "2026-01-01T00:00:00.000Z");
    let transaction = Transaction {
        meta: Meta {
            rules: BTreeMap::from([(pending.id.clone(), rule_meta(&pending))]),
            journal: vec![JournalEntry {
                op: JournalOp::Add,
                id: pending.id.clone(),
                composer_id: None,
            }],
        },
        writes: BTreeMap::from([(pending.id.clone(), pending.knowledge.clone())]),
        deletes: Vec::new(),
    };
    write_atomic(
        &rules.join(TRANSACTION_FILE),
        &serde_json::to_vec(&transaction).unwrap(),
    )
    .unwrap();
    drop(store);

    let recovered = RuleStore::open(rules.clone()).unwrap();
    assert_eq!(
        recovered.get("local-a").unwrap().unwrap().knowledge,
        "durable"
    );
    assert_eq!(
        recovered.journal_front().unwrap().unwrap().op,
        JournalOp::Add
    );
    assert!(!rules.join(TRANSACTION_FILE).exists());
}

#[test]
fn mirror_deletes_only_previously_managed_rules() {
    let root = tempfile::tempdir().unwrap();
    let store = RuleStore::open(root.path().join("rules")).unwrap();
    store
        .upsert(&record("stale", "managed", "2026-01-01T00:00:00Z"))
        .unwrap();
    std::fs::write(store.rule_path("manual_rule"), b"manual bytes\r\n").unwrap();
    store
        .replace_all(&[record("fresh", "upstream", "2026-01-02T00:00:00Z")])
        .unwrap();
    assert!(!store.rule_path("stale").exists());
    assert_eq!(
        std::fs::read(store.rule_path("manual_rule")).unwrap(),
        b"manual bytes\r\n"
    );
    assert_eq!(store.get("fresh").unwrap().unwrap().knowledge, "upstream");
    assert!(!store.read_meta().unwrap().rules.contains_key("manual_rule"));
}

#[test]
fn invalid_utf8_rule_does_not_hide_valid_rules_or_change_bad_bytes() {
    let root = tempfile::tempdir().unwrap();
    let store = RuleStore::open(root.path().join("rules")).unwrap();
    store
        .upsert(&record("good", "valid", "2026-01-01T00:00:00Z"))
        .unwrap();
    std::fs::write(store.rule_path("bad"), [0xff, 0xfe]).unwrap();
    let listed = store.list().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, "good");
    assert_eq!(listed[0].knowledge, "valid");
    assert_eq!(std::fs::read(store.rule_path("bad")).unwrap(), [0xff, 0xfe]);
}

#[test]
fn malformed_transaction_is_quarantined_without_losing_valid_metadata() {
    let root = tempfile::tempdir().unwrap();
    let rules = root.path().join("rules");
    let store = RuleStore::open(rules.clone()).unwrap();
    let mut good = record("good", "valid", "2026-01-01T00:00:00Z");
    good.git_origin = "repoA".into();
    store.upsert_and_record_add(&good, None).unwrap();
    std::fs::write(rules.join(TRANSACTION_FILE), b"{broken").unwrap();
    let reopened = RuleStore::open(rules.clone()).unwrap();
    assert_eq!(reopened.get("good").unwrap().unwrap(), good);
    assert_eq!(reopened.journal_front().unwrap().unwrap().id, "good");
    let backup = std::fs::read_dir(&rules)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".transaction.json.corrupt-")
        })
        .unwrap();
    assert_eq!(std::fs::read(backup).unwrap(), b"{broken");
    assert!(!rules.join(TRANSACTION_FILE).exists());
}

#[test]
fn invalid_metadata_is_reported_without_salvaging_or_rewriting_files() {
    let root = tempfile::tempdir().unwrap();
    let rules = root.path().join("rules");
    let store = RuleStore::open(rules.clone()).unwrap();
    std::fs::write(store.rule_path("good"), b"good bytes").unwrap();
    std::fs::write(store.rule_path("bad"), b"scoped unknown").unwrap();
    let original = br#"{"rules":{"good":{"git_origin":"repoA"},"bad":{"git_origin":42},"../evil":{}},"journal":[{"op":"add","id":"good"},{"op":"unknown","id":"bad"}]}"#;
    std::fs::write(rules.join(META_FILE), original).unwrap();
    assert!(store.list().is_err());
    assert!(store.journal_front().is_err());
    assert!(store
        .upsert(&record("fresh", "new", "2026-01-02T00:00:00Z"))
        .is_err());
    assert_eq!(std::fs::read(rules.join(META_FILE)).unwrap(), original);
    assert_eq!(
        std::fs::read(store.rule_path("good")).unwrap(),
        b"good bytes"
    );
    assert_eq!(
        std::fs::read(store.rule_path("bad")).unwrap(),
        b"scoped unknown"
    );
    assert!(!store.rule_path("fresh").exists());
    assert_eq!(
        std::fs::read_dir(&rules)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.to_string_lossy().contains(".corrupt-"))
            .count(),
        0
    );
    let reopened = RuleStore::open(rules).unwrap();
    assert!(reopened.list().is_err());
    assert!(reopened.get("good").is_err());
}

#[test]
fn mirror_refuses_to_destroy_pending_offline_changes() {
    let root = tempfile::tempdir().unwrap();
    let store = RuleStore::open(root.path().join("rules")).unwrap();
    store
        .upsert_and_record_add(&record("local-a", "pending", "2026-01-01T00:00:00Z"), None)
        .unwrap();
    assert!(store.replace_all(&[]).is_err());
    assert_eq!(store.get("local-a").unwrap().unwrap().knowledge, "pending");
    assert_eq!(store.journal_front().unwrap().unwrap().id, "local-a");
}

#[test]
fn offline_add_keeps_its_composer_across_updates_and_restarts() {
    let root = tempfile::tempdir().unwrap();
    let rules = root.path().join("rules");
    let store = RuleStore::open(rules.clone()).unwrap();
    store
        .upsert_and_record_add(
            &record("local-a", "v1", "2026-01-01T00:00:00Z"),
            Some("composer-1"),
        )
        .unwrap();
    // Updating a never-synced add keeps its original Add intent.
    store
        .upsert_and_record_update(&record("local-a", "v2", "2026-01-01T00:00:00Z"))
        .unwrap();
    let reopened = RuleStore::open(rules).unwrap();
    assert_eq!(
        reopened
            .journal_front()
            .unwrap()
            .unwrap()
            .composer_id
            .as_deref(),
        Some("composer-1")
    );
}

#[test]
fn separate_stores_for_the_same_root_share_one_lock() {
    let root = tempfile::tempdir().unwrap();
    let rules = root.path().join("rules");
    let first = RuleStore::open(rules.clone()).unwrap();
    let second = RuleStore::open(rules).unwrap();
    assert!(Arc::ptr_eq(&first.lock, &second.lock));
}

#[test]
fn a_separate_store_waits_for_the_current_operation_instead_of_reading_it() {
    let root = tempfile::tempdir().unwrap();
    let rules = root.path().join("rules");
    let writer = RuleStore::open(rules.clone()).unwrap();
    let reader = RuleStore::open(rules).unwrap();

    let held = writer.lock.lock();
    assert!(
        reader.lock.try_lock().is_none(),
        "a separately opened store must share the writer's guard"
    );
    drop(held);
    assert!(
        reader.lock.try_lock().is_some(),
        "the shared guard must be released with the writer"
    );

    // Completion, not absence: the reader must finish once the guard is free.
    let (done, finished) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        reader.list().unwrap();
        done.send(()).unwrap();
    });
    finished
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("the reader must proceed once the owner releases the lock");
    thread.join().unwrap();
}

#[test]
fn lists_hand_written_markdown_without_metadata() {
    let root = tempfile::tempdir().unwrap();
    let store = RuleStore::open(root.path().join("rules")).unwrap();
    std::fs::write(root.path().join("rules/manual_rule.md"), "hand written").unwrap();

    let listed = store.list().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, "manual_rule");
    assert_eq!(listed[0].title, "manual_rule");
    assert_eq!(listed[0].knowledge, "hand written");
}
