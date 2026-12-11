//! 事务内的参数化批量执行与查询。

// [INPUT]: 依赖事务状态机与 batch 的协议级 pipeline。
// [OUTPUT]: 实现 PgTransaction 的批量执行与查询入口。
// [POS]: 在事务连接上执行批次，沿用事务的失败与连接归还语义。
// [PROTOCOL]: 变更时更新此头部，然后检查 CLAUDE.md

use tokio_postgres::Row;

use crate::batch::{self, PgStatement};
use crate::error::{PostgresError, PostgresResult};

use super::{PgTransaction, TxStatus};

impl PgTransaction {
    /// 批量参数化 `EXECUTE`：同一事务连接上并发下发（协议级 pipeline），
    /// 返回与输入同序的影响行数。空批次返回空 `Vec`。
    ///
    /// 先检查事务为 `Active`，再校验语句和处理空批次。与 [`Self::execute`]
    /// 同一状态机语义：执行前进入 `Failed`，仅在全部
    /// 成功后回到 `Active`；语句级错误释放连接但保持 `Failed`（可 `ROLLBACK`）。
    /// 批内仍处于同一事务内——任一失败时调用方可回滚整批。
    ///
    /// # Errors
    ///
    /// 事务非 `Active`、批内含空 SQL、执行超时或任一语句失败时返回对应 [`PostgresError`]。
    pub async fn execute_batch(
        &mut self,
        statements: &[PgStatement<'_>],
    ) -> PostgresResult<Vec<u64>> {
        self.ensure_active()?;
        batch::validate_statements(statements)?;
        if statements.is_empty() {
            return Ok(Vec::new());
        }
        let guard = self.take_guard_after_validation()?;
        let client: &tokio_postgres::Client = &**guard.object()?;
        match tokio::time::timeout(
            self.operation_timeout,
            batch::execute_all(client, statements),
        )
        .await
        {
            Ok(Ok(rows)) => {
                self.client = Some(guard.release()?);
                self.state = TxStatus::Active;
                Ok(rows)
            }
            Ok(Err(error)) => {
                self.client = Some(guard.release()?);
                Err(error)
            }
            Err(error) => Err(PostgresError::Timeout(format!(
                "postgres 事务 execute_batch 超时；连接已丢弃: {error}"
            ))),
        }
    }

    /// 批量参数化查询：同一事务连接上并发下发，返回与输入同序的行集。
    /// 状态机语义与 [`Self::execute_batch`] 相同。
    ///
    /// # Errors
    ///
    /// 事务非 `Active`、批内含空 SQL、执行超时或任一语句失败时返回对应 [`PostgresError`]。
    pub async fn query_batch(
        &mut self,
        statements: &[PgStatement<'_>],
    ) -> PostgresResult<Vec<Vec<Row>>> {
        self.ensure_active()?;
        batch::validate_statements(statements)?;
        if statements.is_empty() {
            return Ok(Vec::new());
        }
        let guard = self.take_guard_after_validation()?;
        let client: &tokio_postgres::Client = &**guard.object()?;
        match tokio::time::timeout(self.operation_timeout, batch::query_all(client, statements))
            .await
        {
            Ok(Ok(rows)) => {
                self.client = Some(guard.release()?);
                self.state = TxStatus::Active;
                Ok(rows)
            }
            Ok(Err(error)) => {
                self.client = Some(guard.release()?);
                Err(error)
            }
            Err(error) => Err(PostgresError::Timeout(format!(
                "postgres 事务 query_batch 超时；连接已丢弃: {error}"
            ))),
        }
    }
}
