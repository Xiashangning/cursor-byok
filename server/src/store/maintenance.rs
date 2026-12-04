//! Store maintenance: the online cache-only cleanup and the base reset used by
//! the offline entry point.
//!
//! `clean_database` deletes only rebuildable detail payloads and reclaims free
//! pages. It never reads or deletes Node host state, route projections, or
//! worktree ownership. Business data is cleared only by the offline reset in
//! `super::Store::reset_database`, which the offline entry composes with both leases and the
//! physical worktree preflight.
use serde::{Deserialize, Serialize};

use crate::{Error, Result};

use super::Store;

const STORAGE_RESET_RESULT_KEY: &str = "storage_reset_result";

/// One-time outcome of an offline storage reset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageResetStatus {
    Succeeded,
    Failed,
}

/// Consumable reset report exposed by the desktop result endpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageResetResult {
    pub status: StorageResetStatus,
    pub message: Option<String>,
    pub freed_bytes: i64,
}

/// Internal record. A child that dies before writing its final result leaves
/// `Pending`; the next normal startup reports that the reset did not finish.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StorageResetRecordStatus {
    Pending,
    Succeeded,
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StorageResetRecord {
    status: StorageResetRecordStatus,
    message: Option<String>,
    freed_bytes: i64,
}

impl StorageResetRecord {
    fn pending() -> Self {
        Self {
            status: StorageResetRecordStatus::Pending,
            message: None,
            freed_bytes: 0,
        }
    }

    fn from_result(result: &StorageResetResult) -> Self {
        Self {
            status: match result.status {
                StorageResetStatus::Succeeded => StorageResetRecordStatus::Succeeded,
                StorageResetStatus::Failed => StorageResetRecordStatus::Failed,
            },
            message: result.message.clone(),
            freed_bytes: result.freed_bytes,
        }
    }

    fn result(self) -> StorageResetResult {
        let Self {
            status,
            message,
            freed_bytes,
        } = self;
        let pending = status == StorageResetRecordStatus::Pending;
        StorageResetResult {
            status: match status {
                StorageResetRecordStatus::Succeeded => StorageResetStatus::Succeeded,
                StorageResetRecordStatus::Pending | StorageResetRecordStatus::Failed => {
                    StorageResetStatus::Failed
                }
            },
            message: message.or_else(|| {
                pending.then(|| {
                    "storage reset did not finish; the deleted scope and freed space are unknown"
                        .to_owned()
                })
            }),
            freed_bytes,
        }
    }
}

/// 数据库侧手动清理的结果。
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct DatabaseCleanup {
    /// 清理后的数据库文件占用。
    pub bytes: i64,
    /// 数据库文件减少的字节数。
    pub freed_bytes: i64,
}

/// 重置数据库失败时事务的真实提交状态。
///
/// 调用方不得用行数推断提交点：空库也会完成一次提交。`COMMIT` 之前的错误按
/// `BeforeCommit` 报告；`COMMIT` 本身返回错误时磁盘上是否已经落盘无法由返回值
/// 证明，按 `CommitUncertain` 报告；`COMMIT` 成功后的外键检查、`VACUUM` 与尺寸
/// 读取失败按 `Committed` 报告。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResetCommit {
    BeforeCommit,
    CommitUncertain,
    Committed,
}

#[derive(Debug)]
pub(crate) struct ResetDatabaseError {
    pub(crate) commit: ResetCommit,
    pub(crate) error: Error,
}

impl ResetDatabaseError {
    fn before_commit(error: impl Into<Error>) -> Self {
        Self {
            commit: ResetCommit::BeforeCommit,
            error: error.into(),
        }
    }

    fn commit_uncertain(error: impl Into<Error>) -> Self {
        Self {
            commit: ResetCommit::CommitUncertain,
            error: error.into(),
        }
    }

    fn after_commit(error: impl Into<Error>) -> Self {
        Self {
            commit: ResetCommit::Committed,
            error: error.into(),
        }
    }
}

impl From<Error> for ResetDatabaseError {
    fn from(error: Error) -> Self {
        Self::before_commit(error)
    }
}

impl From<sqlx::Error> for ResetDatabaseError {
    fn from(error: sqlx::Error) -> Self {
        Self::before_commit(error)
    }
}

/// Tables checked after a reset. They are the only tables with foreign keys;
/// `best_of_n_worktrees` and `conversation_routes` have none.
const RESET_FK_CHILDREN: &[&str] = &["llm_call_requests", "llm_call_response_chunks", "llm_calls"];

impl Store {
    /// 在线 cache-only 清理：删除详细请求/响应正文、把对应调用标记为非详细，
    /// 最后回收空闲页。`llm_calls` 汇总、路由投影、worktree ownership 与
    /// 模型/应用设置全部保留；文件缓存由控制层一并清除。
    ///
    /// 维护持有写协调锁：详细的 chunk 写入只在 `detailed = 1` 时发生，因此
    /// 清理后仍在进行的调用不会把 payload 重新写回。
    pub async fn clean_database(&self) -> Result<DatabaseCleanup> {
        let _write = self.writes.lock().await;
        let before = self.database_bytes().await?;
        self.clear_detail_storage_locked().await?;
        sqlx::query("VACUUM").execute(&self.pool).await?;
        let bytes = self.database_bytes().await?;
        Ok(DatabaseCleanup {
            bytes,
            freed_bytes: (before - bytes).max(0),
        })
    }

    /// 数据库侧的业务数据 reset，只供离线入口在取得双锁并完成物理
    /// worktree preflight 后调用。保留 `model_configs`、`service_settings`、
    /// 插件环境与可重建缓存；清空 routes、worktree 登记与全部 Calls 明细。
    ///
    /// 重置不能静默丢失 worktree 所有权：物理目录和分支不在数据库里，删除
    /// 登记行后应用再也找不到它们。调用方必须先结算全部行，这里只接受空表。
    pub async fn reset_database(&self) -> Result<DatabaseCleanup> {
        let _write = self.writes.lock().await;
        self.reset_database_locked()
            .await
            .map_err(|failure| {
                if failure.commit != ResetCommit::BeforeCommit {
                    tracing::warn!(commit = ?failure.commit, "database reset failed after commit began");
                }
                failure.error
            })
    }

    /// `reset_database` 的锁内版本；调用方必须已持有 `writes`。
    pub(crate) async fn reset_database_locked(
        &self,
    ) -> Result<DatabaseCleanup, ResetDatabaseError> {
        let worktrees: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM best_of_n_worktrees")
            .fetch_one(&self.pool)
            .await?;
        if worktrees > 0 {
            return Err(Error::Config(format!(
                "cannot reset storage while {worktrees} worktree(s) are registered; remove their directories and branches first"
            ))
            .into());
        }
        let before = self.database_bytes().await?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        for table in [
            "llm_call_response_chunks",
            "llm_call_requests",
            "llm_calls",
            "conversation_routes",
            "best_of_n_worktrees",
        ] {
            sqlx::query(&format!("DELETE FROM {table}"))
                .execute(&mut *tx)
                .await?;
        }
        tx.commit()
            .await
            .map_err(ResetDatabaseError::commit_uncertain)?;
        Self::verify_foreign_keys(&self.pool)
            .await
            .map_err(ResetDatabaseError::after_commit)?;
        sqlx::query("VACUUM")
            .execute(&self.pool)
            .await
            .map_err(ResetDatabaseError::after_commit)?;
        let bytes = self
            .database_bytes()
            .await
            .map_err(ResetDatabaseError::after_commit)?;
        tracing::info!(freed_bytes = before - bytes, "storage reset completed");
        Ok(DatabaseCleanup {
            bytes,
            freed_bytes: (before - bytes).max(0),
        })
    }

    /// Marks a reset as in flight. The maintenance child overwrites this row
    /// with its final result after `reset_offline` finishes.
    pub async fn write_storage_reset_pending(&self) -> Result<()> {
        self.store_setting(
            STORAGE_RESET_RESULT_KEY,
            &serde_json::to_string(&StorageResetRecord::pending())?,
        )
        .await
    }

    /// Persists the one-time reset outcome. `service_settings` survives
    /// `reset_database`, so this write remains possible after the reset.
    pub async fn write_storage_reset_result(&self, result: &StorageResetResult) -> Result<()> {
        self.store_setting(
            STORAGE_RESET_RESULT_KEY,
            &serde_json::to_string(&StorageResetRecord::from_result(result))?,
        )
        .await
    }

    /// Reads and deletes the one-time reset result. A pending row is consumed
    /// as a failure: the child never finished, so no success may be claimed.
    pub async fn take_storage_reset_result(&self) -> Result<Option<StorageResetResult>> {
        let _write = self.writes.lock().await;
        let value: Option<String> =
            sqlx::query_scalar("SELECT value_json FROM service_settings WHERE setting_key = ?")
                .bind(STORAGE_RESET_RESULT_KEY)
                .fetch_optional(&self.pool)
                .await?;
        let Some(value) = value else {
            return Ok(None);
        };
        sqlx::query("DELETE FROM service_settings WHERE setting_key = ?")
            .bind(STORAGE_RESET_RESULT_KEY)
            .execute(&self.pool)
            .await?;
        let record: StorageResetRecord = serde_json::from_str(&value).map_err(|error| {
            Error::Config(format!("invalid stored storage reset result: {error}"))
        })?;
        Ok(Some(record.result()))
    }

    async fn verify_foreign_keys(pool: &sqlx::SqlitePool) -> Result<()> {
        for table in RESET_FK_CHILDREN {
            let violations: i64 = sqlx::query_scalar(&format!(
                "SELECT COUNT(*) FROM pragma_foreign_key_check('{table}')"
            ))
            .fetch_one(pool)
            .await?;
            if violations > 0 {
                return Err(Error::Store(format!(
                    "database reset left {violations} foreign key violations in {table}"
                )));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "../tests/unit/store/maintenance.rs"]
mod tests;
