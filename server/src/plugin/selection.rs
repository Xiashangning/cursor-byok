//! 候选账号的选择规则:过滤、排序、亲和与故障转移判定的纯函数。
//! 不触碰插件运行时与持久化状态,便于直接单测;所有权与执行仍归 registry。
use super::state::ResourceRecord;

#[cfg(test)]
use super::state::ResourceState;

/// 只保留当前可用的候选:Ready,或冷却已到期。
pub(super) fn ready(records: &[ResourceRecord], now_ms: i64) -> Vec<ResourceRecord> {
    records
        .iter()
        .filter(|record| record.state.is_ready(now_ms))
        .cloned()
        .collect()
}

/// 插件 privateData 的套餐字段不属于宿主选择契约；按稳定资源 ID 排序，
/// 再由 registry 选择会话亲和或轮询起点，不猜测套餐字段/标签。
pub(super) fn sort_stable(records: &mut [ResourceRecord]) {
    records.sort_by(|a, b| a.id.cmp(&b.id));
}

/// 过滤就绪候选并按资源 ID 稳定排序;顺序即故障转移的尝试顺序。
pub(super) fn order_candidates(active: &[ResourceRecord], now_ms: i64) -> Vec<ResourceRecord> {
    let mut candidates = ready(active, now_ms);
    sort_stable(&mut candidates);
    candidates
}

/// 会话亲和的首选下标:同 key 在候选数量不变时恒定。
pub(super) fn affinity_index(key: &str, len: usize) -> usize {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut hasher);
    (hasher.finish() as usize) % len
}

/// Applies the preferred account or round-robin position without changing
/// the remaining candidates' relative order.
pub(super) fn rotate_candidates(
    records: &mut [ResourceRecord],
    affinity: Option<&str>,
    turn: usize,
) {
    if records.is_empty() {
        return;
    }
    let start = affinity.map_or(turn % records.len(), |key| {
        affinity_index(key, records.len())
    });
    records.rotate_left(start);
}

/// 故障转移判定:仅在尚未发出任何事件且还有下一候选时允许切换,
/// 已输出后禁止重放。
pub(super) fn can_failover(emitted: bool, attempt: usize, attempts: usize) -> bool {
    !emitted && attempt + 1 < attempts
}

#[cfg(test)]
#[path = "../tests/unit/plugin/selection.rs"]
mod tests;
