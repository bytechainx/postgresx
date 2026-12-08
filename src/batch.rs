//! 批量参数化读写：[`PgStatement`] 与同连接并发执行原语。
//!
//! # 语义
//!
//! 批量入口把多条参数化语句在**同一条连接**上并发下发——tokio-postgres
//! 允许对同一 `Client` 并发持有查询 future，协议层按序管道化（pipelined），
//! 因此一次批量调用只占用一次池借用，却能把多次网络往返重叠起来。
//!
//! - **不是**事务：批内语句互不原子；任一语句失败时其余语句可能已在
//!   服务端完成（部分提交），重试必须由调用方做记录级幂等；
//! - **不是** simple-query 多语句：仍走 extended protocol + `$N` 参数，
//!   与单条入口同一安全约束（禁止拼接用户输入）；
//! - 超时/取消由调用方（[`crate::conn::PgConnection`] /
//!   [`crate::tx::PgTransaction`]）按既有 guard 语义处理：连接脱池。

use futures_util::future::try_join_all;
use tokio_postgres::{types::ToSql, Client, Row};

use crate::error::{map_tokio_error, PostgresError, PostgresResult};

/// 批量语句：一条参数化 SQL 与其参数。
///
/// 与 [`crate::PostgresPool::execute`] / [`crate::PgConnection::execute`]
/// 同约束：只接受 `$1..$N` 占位符与 [`ToSql`] 参数。
#[derive(Clone, Copy)]
pub struct PgStatement<'a> {
    /// 参数化 SQL 文本。
    pub sql: &'a str,
    /// 与占位符一一对应的参数（可为空切片）。
    pub params: &'a [&'a (dyn ToSql + Sync)],
}

impl std::fmt::Debug for PgStatement<'_> {
    /// 只打印 SQL 文本与参数个数（不回显参数取值，避免敏感值进入日志）。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgStatement")
            .field("sql", &self.sql)
            .field("params_len", &self.params.len())
            .finish()
    }
}

/// 校验批次形状：全部语句必须在任何 I/O 之前通过检查。
pub(crate) fn validate_statements(statements: &[PgStatement<'_>]) -> PostgresResult<()> {
    for (index, statement) in statements.iter().enumerate() {
        if statement.sql.trim().is_empty() {
            return Err(PostgresError::Config(format!(
                "批量语句 #{index} 的 sql 不能为空"
            )));
        }
    }
    Ok(())
}

/// 在同一连接上并发执行全部 `execute`，返回与输入同序的影响行数。
///
/// `try_join_all` 驱动所有 future 并发轮询，tokio-postgres 将其管道化下发；
/// 首个错误立即返回（其余在途语句仍可能完成，见模块文档的部分提交语义）。
pub(crate) async fn execute_all(
    client: &Client,
    statements: &[PgStatement<'_>],
) -> PostgresResult<Vec<u64>> {
    let futures = statements
        .iter()
        .map(|statement| client.execute(statement.sql, statement.params));
    try_join_all(futures).await.map_err(map_tokio_error)
}

/// 在同一连接上并发执行全部 `query`，返回与输入同序的行集。
pub(crate) async fn query_all(
    client: &Client,
    statements: &[PgStatement<'_>],
) -> PostgresResult<Vec<Vec<Row>>> {
    let futures = statements
        .iter()
        .map(|statement| client.query(statement.sql, statement.params));
    try_join_all(futures).await.map_err(map_tokio_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_sql_in_batch_is_rejected_before_io() {
        let statements = [
            PgStatement {
                sql: "SELECT 1",
                params: &[],
            },
            PgStatement {
                sql: "   ",
                params: &[],
            },
        ];
        let error = validate_statements(&statements).expect_err("空 sql 必须拒绝");
        assert!(matches!(error, PostgresError::Config(_)));
        assert!(error.to_string().contains("#1"));

        validate_statements(&[]).expect("空批次合法（no-op）");
        validate_statements(&statements[..1]).expect("合法批次");
    }
}
