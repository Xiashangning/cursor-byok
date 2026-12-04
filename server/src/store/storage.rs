//! Accounts for database storage and clears disposable call details.

use crate::Result;

use super::Store;

impl Store {
    /// 数据库文件占用（页数 × 页大小）。
    pub async fn database_bytes(&self) -> Result<i64> {
        let page_size: i64 = sqlx::query_scalar("PRAGMA page_size")
            .fetch_one(&self.pool)
            .await?;
        let page_count: i64 = sqlx::query_scalar("PRAGMA page_count")
            .fetch_one(&self.pool)
            .await?;
        Ok(page_size * page_count)
    }

    #[cfg(test)]
    pub(crate) async fn clear_detail_storage(&self) -> Result<()> {
        let _write = self.writes.lock().await;
        self.clear_detail_storage_locked().await
    }

    /// `clear_detail_storage` 的锁内版本;调用方必须已持有 `writes`。
    /// 在线 cleanup 只清可再生成的详细 payload:Calls 汇总、路由投影、
    /// worktree ownership 和 Node host 状态都保持不变。
    pub(crate) async fn clear_detail_storage_locked(&self) -> Result<()> {
        let mut transaction = self.pool.begin().await?;
        Self::clear_detail_storage_tx(&mut transaction).await?;
        transaction.commit().await?;
        Ok(())
    }

    async fn clear_detail_storage_tx(
        transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    ) -> Result<()> {
        sqlx::query("DELETE FROM llm_call_requests")
            .execute(&mut **transaction)
            .await?;
        sqlx::query("DELETE FROM llm_call_response_chunks")
            .execute(&mut **transaction)
            .await?;
        // 正文清空后，调用记录不能再声称有详细记录。
        sqlx::query("UPDATE llm_calls SET detailed = 0 WHERE detailed = 1")
            .execute(&mut **transaction)
            .await?;
        Ok(())
    }
}
#[cfg(test)]
#[path = "../tests/unit/store/storage.rs"]
mod tests;
