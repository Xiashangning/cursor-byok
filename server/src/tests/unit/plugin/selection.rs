use super::*;

fn record(id: &str, state: ResourceState, private_data: serde_json::Value) -> ResourceRecord {
    ResourceRecord {
        id: id.to_owned(),
        key: id.to_owned(),
        private_data,
        state,
        created_at_ms: 0,
        updated_at_ms: 0,
    }
}

fn pro(id: &str) -> ResourceRecord {
    record(
        id,
        ResourceState::Ready,
        serde_json::json!({"quota": {"planLabel": "Pro"}}),
    )
}

fn free(id: &str) -> ResourceRecord {
    record(id, ResourceState::Ready, serde_json::json!({}))
}

#[test]
fn ready_keeps_ready_and_expired_cooling_but_not_future_cooling_or_invalid() {
    let records = vec![
        pro("a"),
        record(
            "b",
            ResourceState::Cooling {
                retry_at_ms: Some(500),
                message: None,
            },
            serde_json::json!({}),
        ),
        record(
            "c",
            ResourceState::Cooling {
                retry_at_ms: Some(1_500),
                message: None,
            },
            serde_json::json!({}),
        ),
        record(
            "d",
            ResourceState::Invalid {
                message: Some("revoked".into()),
            },
            serde_json::json!({}),
        ),
    ];
    let ready = ready(&records, 1_000);
    let ids: Vec<_> = ready.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["a", "b"]);
}

#[test]
fn sort_stable_orders_by_id_without_guessing_private_plan_fields() {
    let mut records = vec![free("z"), pro("m"), free("a"), pro("b")];
    sort_stable(&mut records);
    let ids: Vec<_> = records.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["a", "b", "m", "z"]);
}

#[test]
fn order_candidates_filters_then_sorts() {
    let records = vec![
        free("z"),
        record(
            "x",
            ResourceState::Cooling {
                retry_at_ms: Some(2_000),
                message: None,
            },
            serde_json::json!({}),
        ),
        pro("m"),
    ];
    let ordered = order_candidates(&records, 1_000);
    let ids: Vec<_> = ordered.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["m", "z"]);
}

#[test]
fn affinity_index_is_stable_and_in_range() {
    let first = affinity_index("session-1", 4);
    for _ in 0..8 {
        assert_eq!(affinity_index("session-1", 4), first);
    }
    for key in ["s1", "s2", "s3", "another-session", "第四个会话"] {
        assert!(affinity_index(key, 4) < 4);
    }
}

#[test]
fn failover_only_before_any_output_and_with_remaining_candidates() {
    assert!(can_failover(false, 0, 3));
    assert!(can_failover(false, 1, 3));
    // 已输出后禁止重放。
    assert!(!can_failover(true, 0, 3));
    // 最后一个候选失败即终止,没有下一候选。
    assert!(!can_failover(false, 2, 3));
    assert!(!can_failover(false, 0, 1));
}
