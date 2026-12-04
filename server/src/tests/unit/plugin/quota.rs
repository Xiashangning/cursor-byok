use super::{
    super::{descriptor::ResourceMetric, state::ResourceState},
    *,
};

fn account(metrics: Vec<ResourceMetric>) -> PluginResourceView {
    PluginResourceView {
        id: "resource".into(),
        state: ResourceState::Ready,
        display_name: "account".into(),
        tier: None,
        metrics,
        created_at_ms: 0,
    }
}

fn metric(id: &str, zh_label: &str, value: f64) -> ResourceMetric {
    ResourceMetric {
        id: id.into(),
        label: serde_json::json!({ "zh-CN": zh_label, "en-US": id }),
        unit: "percent".into(),
        value,
        total: None,
        reset_at_ms: None,
    }
}

/// 生产契约是本地时区的 `YYYY-MM-DD HH:MM`;这里用显式格式独立构造期望值,
/// 不复用 `format_reset`,避免期望值由被测实现自证。
fn local_wall_clock(reset_ms: i64) -> String {
    use chrono::{Datelike, Timelike};
    let local = chrono::DateTime::from_timestamp_millis(reset_ms)
        .expect("valid reset timestamp")
        .with_timezone(&chrono::Local);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        local.year(),
        local.month(),
        local.day(),
        local.hour(),
        local.minute()
    )
}

#[test]
fn averages_same_metric_across_accounts() {
    let block = quota_block(&[
        account(vec![
            metric("weekly", "周额度", 80.0),
            metric("five-hour", "5 小时窗口", 90.0),
        ]),
        account(vec![
            metric("weekly", "周额度", 60.0),
            metric("five-hour", "5 小时窗口", 100.0),
        ]),
    ])
    .unwrap();
    assert_eq!(block, "额度：\n- 周额度 70%\n- 5 小时窗口 95%");
}

#[test]
fn monthly_quota_is_included_in_dynamic_model_notes() {
    let block = quota_block(&[account(vec![
        metric("five-hour", "5 小时窗口", 60.0),
        metric("weekly", "周额度", 50.0),
        metric("monthly", "月额度", 80.0),
    ])])
    .unwrap();
    assert_eq!(
        block,
        "额度：\n- 5 小时窗口 60%\n- 周额度 50%\n- 月额度 80%"
    );
}

#[test]
fn metrics_present_in_only_one_account_still_show() {
    let block = quota_block(&[
        account(vec![metric("weekly", "周额度", 82.4)]),
        account(Vec::new()),
    ])
    .unwrap();
    assert_eq!(block, "额度：\n- 周额度 82%");
}

#[test]
fn count_quota_averages_only_accounts_with_a_total() {
    let mut with_total = metric("reset-cards", "重置卡", 12.0);
    with_total.unit = "count".into();
    with_total.total = Some(100.0);
    let mut without_total = metric("reset-cards", "重置卡", 6.0);
    without_total.unit = "count".into();
    // 缺总量的账号不稀释总量均值:12/100 与 6 平均为 9/100,而不是 9/50。
    let block = quota_block(&[account(vec![with_total]), account(vec![without_total])]).unwrap();
    assert_eq!(block, "额度：\n- 重置卡 9/100");
}

#[test]
fn earliest_reset_appends_a_reset_marker_to_the_item() {
    let mut single = metric("weekly", "周额度", 80.0);
    single.reset_at_ms = Some(1_792_753_794_979);
    let block = quota_block(&[account(vec![single])]).unwrap();
    assert_eq!(
        block,
        format!(
            "额度：\n- 周额度 80%（{} 重置）",
            local_wall_clock(1_792_753_794_979)
        )
    );

    // 多账号取最早的重置时间。
    let mut later = metric("weekly", "周额度", 60.0);
    later.reset_at_ms = Some(1_800_000_000_000);
    let mut earlier = metric("weekly", "周额度", 60.0);
    earlier.reset_at_ms = Some(1_700_000_000_000);
    let block = quota_block(&[account(vec![later]), account(vec![earlier])]).unwrap();
    assert_eq!(
        block,
        format!(
            "额度：\n- 周额度 60%（{} 重置）",
            local_wall_clock(1_700_000_000_000)
        )
    );
}

#[test]
fn reset_marker_stays_on_its_own_item() {
    // 每个窗口的重置时间跟随各自条目,不提到整个额度块末尾。
    let mut five_hour = metric("five-hour", "5 小时窗口", 100.0);
    five_hour.reset_at_ms = Some(1_792_753_794_979);
    let mut weekly = metric("weekly", "周额度", 89.0);
    weekly.reset_at_ms = Some(1_793_200_000_000);
    let block = quota_block(&[account(vec![five_hour, weekly])]).unwrap();
    assert_eq!(
        block,
        format!(
            "额度：\n- 5 小时窗口 100%（{} 重置）\n- 周额度 89%（{} 重置）",
            local_wall_clock(1_792_753_794_979),
            local_wall_clock(1_793_200_000_000)
        )
    );
}

#[test]
fn missing_metrics_produce_no_block() {
    assert_eq!(quota_block(&[account(Vec::new())]), None);
    assert_eq!(quota_block(&[]), None);
}

#[test]
fn falls_back_to_plain_string_labels() {
    let mut plain = metric("weekly", "周额度", 50.0);
    plain.label = serde_json::Value::String("Weekly".into());
    let block = quota_block(&[account(vec![plain])]).unwrap();
    assert_eq!(block, "额度：\n- Weekly 50%");
}
