//! Independent best-of-n worktree ownership.
//!
//! One row per child conversation. The physical directory and branch are owned
//! here, not inferred from the deleted run/message/tool tables. State is
//! expressed by the durable columns only: completed, model-switch paused,
//! active request, or prepared/incomplete.

use serde::{Deserialize, Serialize};
use sqlx::Row;

use crate::{store::Store, Result};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeRecord {
    pub conversation_id: String,
    pub parent_conversation_id: String,
    pub parent_tool_call_id: String,
    pub current_parent_tool_call_id: String,
    pub repo_root: String,
    pub worktree_path: String,
    pub branch: String,
    pub base_commit: String,
    pub remote: bool,
    pub active_request_id: Option<String>,
    pub pause_reason: Option<String>,
    pub completed_at_ms: Option<i64>,
    pub created_at_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorktreeState {
    Active,
    Paused,
    Completed,
    Incomplete,
}

impl WorktreeRecord {
    pub fn state(&self) -> WorktreeState {
        if self.completed_at_ms.is_some() {
            WorktreeState::Completed
        } else if self.pause_reason.is_some() {
            WorktreeState::Paused
        } else if self.active_request_id.is_some() {
            WorktreeState::Active
        } else {
            WorktreeState::Incomplete
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewWorktree {
    pub conversation_id: String,
    pub parent_conversation_id: String,
    pub parent_tool_call_id: String,
    pub current_parent_tool_call_id: String,
    pub repo_root: String,
    pub worktree_path: String,
    pub branch: String,
    pub base_commit: String,
    pub remote: bool,
    pub active_request_id: Option<String>,
    pub created_at_ms: i64,
}

const COLUMNS: &str = "conversation_id, parent_conversation_id, parent_tool_call_id,
    current_parent_tool_call_id, repo_root, worktree_path, branch, base_commit,
    remote, active_request_id, pause_reason, completed_at_ms, created_at_ms";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActiveClear {
    Cleared(WorktreeRecord),
    NotOwner(WorktreeRecord),
    Paused(WorktreeRecord),
    Completed(WorktreeRecord),
    Missing,
}

impl Store {
    pub async fn insert_worktree(&self, worktree: &NewWorktree) -> Result<()> {
        let _write = self.writes.lock().await;
        sqlx::query(
            "INSERT INTO best_of_n_worktrees(
                conversation_id, parent_conversation_id, parent_tool_call_id,
                current_parent_tool_call_id, repo_root, worktree_path, branch,
                base_commit, remote, active_request_id, pause_reason,
                completed_at_ms, created_at_ms)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, NULL, ?)",
        )
        .bind(&worktree.conversation_id)
        .bind(&worktree.parent_conversation_id)
        .bind(&worktree.parent_tool_call_id)
        .bind(&worktree.current_parent_tool_call_id)
        .bind(&worktree.repo_root)
        .bind(&worktree.worktree_path)
        .bind(&worktree.branch)
        .bind(&worktree.base_commit)
        .bind(worktree.remote)
        .bind(&worktree.active_request_id)
        .bind(worktree.created_at_ms)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn worktree(&self, conversation_id: &str) -> Result<Option<WorktreeRecord>> {
        self.worktree_locked(conversation_id).await
    }

    pub async fn worktree_by_current_dispatch(
        &self,
        parent_conversation_id: &str,
        tool_call_id: &str,
    ) -> Result<Option<WorktreeRecord>> {
        let row = sqlx::query(&format!(
            "SELECT {COLUMNS} FROM best_of_n_worktrees
             WHERE parent_conversation_id = ? AND current_parent_tool_call_id = ?"
        ))
        .bind(parent_conversation_id)
        .bind(tool_call_id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(row_worktree).transpose()
    }

    pub async fn worktree_by_original_dispatch(
        &self,
        parent_conversation_id: &str,
        tool_call_id: &str,
    ) -> Result<Option<WorktreeRecord>> {
        let row = sqlx::query(&format!(
            "SELECT {COLUMNS} FROM best_of_n_worktrees
             WHERE parent_conversation_id = ? AND parent_tool_call_id = ?"
        ))
        .bind(parent_conversation_id)
        .bind(tool_call_id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(row_worktree).transpose()
    }

    pub async fn worktrees(&self) -> Result<Vec<WorktreeRecord>> {
        let rows = sqlx::query(&format!(
            "SELECT {COLUMNS} FROM best_of_n_worktrees ORDER BY created_at_ms, conversation_id"
        ))
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(row_worktree).collect()
    }

    /// Activates one child request. A different active owner is a conflict, not
    /// a replacement. Resuming a paused or incomplete row clears the pause only
    /// after the caller has verified the physical worktree.
    pub async fn activate_worktree(
        &self,
        conversation_id: &str,
        request_id: &str,
        current_parent_tool_call_id: &str,
    ) -> Result<WorktreeRecord> {
        let _write = self.writes.lock().await;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let row = sqlx::query(&format!(
            "SELECT {COLUMNS} FROM best_of_n_worktrees WHERE conversation_id = ?"
        ))
        .bind(conversation_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| crate::Error::Store("worktree ownership disappeared".into()))?;
        let current = row_worktree(row)?;
        if current.completed_at_ms.is_some() {
            return Err(crate::Error::Config(format!(
                "worktree for {conversation_id} is completed; a new child cannot reuse it"
            )));
        }
        if let Some(active) = current.active_request_id.as_deref() {
            if active != request_id {
                return Err(crate::Error::Config(format!(
                    "worktree for {conversation_id} is owned by active request {active}"
                )));
            }
        }
        sqlx::query(
            "UPDATE best_of_n_worktrees
             SET active_request_id = ?, current_parent_tool_call_id = ?, pause_reason = NULL
             WHERE conversation_id = ?
               AND completed_at_ms IS NULL
               AND (active_request_id IS NULL OR active_request_id = ?)",
        )
        .bind(request_id)
        .bind(current_parent_tool_call_id)
        .bind(conversation_id)
        .bind(request_id)
        .execute(&mut *tx)
        .await?;
        let row = sqlx::query(&format!(
            "SELECT {COLUMNS} FROM best_of_n_worktrees WHERE conversation_id = ?"
        ))
        .bind(conversation_id)
        .fetch_one(&mut *tx)
        .await?;
        let updated = row_worktree(row)?;
        tx.commit().await?;
        Ok(updated)
    }

    /// Ends the active child request without changing the physical ownership.
    /// The conditional UPDATE is the atomic decision: a paused or completed row
    /// is returned as such and never treated as an ordinary failure.
    pub async fn clear_worktree_active(
        &self,
        conversation_id: &str,
        request_id: &str,
    ) -> Result<ActiveClear> {
        let _write = self.writes.lock().await;
        let sql = format!(
            "UPDATE best_of_n_worktrees
             SET active_request_id = NULL
             WHERE conversation_id = ? AND active_request_id = ?
               AND pause_reason IS NULL AND completed_at_ms IS NULL
             RETURNING {COLUMNS}"
        );
        let row = sqlx::query(&sql)
            .bind(conversation_id)
            .bind(request_id)
            .fetch_optional(&self.pool)
            .await?;
        if let Some(row) = row {
            return Ok(ActiveClear::Cleared(row_worktree(row)?));
        }
        let Some(row) = self.worktree_locked(conversation_id).await? else {
            return Ok(ActiveClear::Missing);
        };
        Ok(match row.state() {
            WorktreeState::Paused => ActiveClear::Paused(row),
            WorktreeState::Completed => ActiveClear::Completed(row),
            _ => ActiveClear::NotOwner(row),
        })
    }

    async fn worktree_locked(&self, conversation_id: &str) -> Result<Option<WorktreeRecord>> {
        let row = sqlx::query(&format!(
            "SELECT {COLUMNS} FROM best_of_n_worktrees WHERE conversation_id = ?"
        ))
        .bind(conversation_id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(row_worktree).transpose()
    }

    /// Model-switch pause keeps the directory and branch. The caller has
    /// already stopped the request; a different active owner is a conflict.
    pub async fn pause_worktree(
        &self,
        conversation_id: &str,
        request_id: &str,
    ) -> Result<WorktreeRecord> {
        let _write = self.writes.lock().await;
        let sql = format!(
            "UPDATE best_of_n_worktrees
             SET active_request_id = NULL, pause_reason = 'model-switch'
             WHERE conversation_id = ? AND completed_at_ms IS NULL
               AND (active_request_id IS NULL OR active_request_id = ?)
             RETURNING {COLUMNS}"
        );
        let row = sqlx::query(&sql)
            .bind(conversation_id)
            .bind(request_id)
            .fetch_optional(&self.pool)
            .await?;
        if let Some(row) = row {
            return row_worktree(row);
        }
        let Some(row) = self.worktree_locked(conversation_id).await? else {
            return Err(crate::Error::Config(format!(
                "worktree for {conversation_id} cannot be paused; it is missing"
            )));
        };
        Err(crate::Error::Config(match row.state() {
            WorktreeState::Completed => {
                format!("worktree for {conversation_id} is completed and cannot be paused")
            }
            WorktreeState::Active => format!(
                "worktree for {conversation_id} is owned by active request {}",
                row.active_request_id.as_deref().unwrap_or("unknown")
            ),
            _ => format!("worktree for {conversation_id} cannot be paused in its current state"),
        }))
    }

    pub async fn complete_worktree(
        &self,
        conversation_id: &str,
        request_id: &str,
        completed_at_ms: i64,
    ) -> Result<WorktreeRecord> {
        let _write = self.writes.lock().await;
        let sql = format!(
            "UPDATE best_of_n_worktrees
             SET active_request_id = NULL, pause_reason = NULL, completed_at_ms = ?
             WHERE conversation_id = ? AND completed_at_ms IS NULL
               AND pause_reason IS NULL
               AND (active_request_id IS NULL OR active_request_id = ?)
             RETURNING {COLUMNS}"
        );
        let row = sqlx::query(&sql)
            .bind(completed_at_ms)
            .bind(conversation_id)
            .bind(request_id)
            .fetch_optional(&self.pool)
            .await?;
        if let Some(row) = row {
            return row_worktree(row);
        }
        let Some(row) = self.worktree_locked(conversation_id).await? else {
            return Err(crate::Error::Config(format!(
                "worktree for {conversation_id} cannot be completed; it is missing"
            )));
        };
        Err(crate::Error::Config(match row.state() {
            WorktreeState::Completed => {
                format!("worktree for {conversation_id} is already completed")
            }
            WorktreeState::Active => format!(
                "worktree for {conversation_id} is owned by active request {}",
                row.active_request_id.as_deref().unwrap_or("unknown")
            ),
            WorktreeState::Paused => {
                format!("worktree for {conversation_id} is paused and cannot be completed")
            }
            WorktreeState::Incomplete => {
                format!("worktree for {conversation_id} cannot be completed in its current state")
            }
        }))
    }

    /// Best-effort restore used when a resumed paused child fails before
    /// dispatch. It never changes a row that another request owns.
    pub async fn restore_paused_worktree(
        &self,
        conversation_id: &str,
        request_id: &str,
    ) -> Result<Option<WorktreeRecord>> {
        let _write = self.writes.lock().await;
        let sql = format!(
            "UPDATE best_of_n_worktrees
             SET active_request_id = NULL, pause_reason = 'model-switch'
             WHERE conversation_id = ? AND active_request_id = ?
               AND completed_at_ms IS NULL
             RETURNING {COLUMNS}"
        );
        let row = sqlx::query(&sql)
            .bind(conversation_id)
            .bind(request_id)
            .fetch_optional(&self.pool)
            .await?;
        if let Some(row) = row {
            return row_worktree(row).map(Some);
        }
        let Some(row) = self.worktree_locked(conversation_id).await? else {
            return Ok(None);
        };
        Ok((row.state() == WorktreeState::Paused).then_some(row))
    }

    pub async fn delete_worktree(&self, conversation_id: &str) -> Result<bool> {
        let _write = self.writes.lock().await;
        let changed = sqlx::query("DELETE FROM best_of_n_worktrees WHERE conversation_id = ?")
            .bind(conversation_id)
            .execute(&self.pool)
            .await?
            .rows_affected();
        Ok(changed == 1)
    }
}

fn row_worktree(row: sqlx::sqlite::SqliteRow) -> Result<WorktreeRecord> {
    Ok(WorktreeRecord {
        conversation_id: row.try_get("conversation_id")?,
        parent_conversation_id: row.try_get("parent_conversation_id")?,
        parent_tool_call_id: row.try_get("parent_tool_call_id")?,
        current_parent_tool_call_id: row.try_get("current_parent_tool_call_id")?,
        repo_root: row.try_get("repo_root")?,
        worktree_path: row.try_get("worktree_path")?,
        branch: row.try_get("branch")?,
        base_commit: row.try_get("base_commit")?,
        remote: row.try_get::<i64, _>("remote")? != 0,
        active_request_id: row.try_get("active_request_id")?,
        pause_reason: row.try_get("pause_reason")?,
        completed_at_ms: row.try_get("completed_at_ms")?,
        created_at_ms: row.try_get("created_at_ms")?,
    })
}

#[cfg(test)]
#[path = "../tests/unit/store/worktrees.rs"]
mod tests;
