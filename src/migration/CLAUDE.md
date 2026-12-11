# 迁移模块

父级：[项目结构](../../AGENTS.md)

- `../migration.rs`：定义公开类型、历史表名和锁键。
- `definition.rs`：校验迁移元数据，计算 SQL 正文的 SHA-256 checksum。
- `runner.rs`：按版本编排校验与执行，读取历史表并汇总结果。
- `status.rs`：比对计划与历史记录，报告 checksum 差异与未知版本。
- `transaction.rs`：持事务级 advisory lock，锁内重读版本并原子写入 DDL 和历史。

[PROTOCOL]: 变更时更新此头部，然后检查 CLAUDE.md
