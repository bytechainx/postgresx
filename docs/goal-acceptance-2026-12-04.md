# postgresx 产品验收记录（2026-12-04）

## 验收对象

- 事项 #18 第 1 步。分支为 `fix/acceptance-readiness-20261204`，版本为 `0.1.2`。
- 本地 `origin/main` 基线为 `9aca9da43a407f4d0f6dc3cdf734442cb854e00c`，收到的候选为 `793045f79149858128920c4f8ca5a80bcc62c76c`。
- 实测代码与测试冻结于 `02fa27c14fcfa7061332050aa2bb2c773bc8d1f1`。本记录由其直接子提交加入。记录提交以 `git log -1 --format=%H -- docs/goal-acceptance-2026-12-04.md` 读取。交接时核对两提交之间仅有本记录的差异。
- 行为以 [标准](标准.md) 和 [API](API.md) 为准。工作区 postgresx 规格的 00、11、12 和特性 002 提供适用与分层口径。2026-12-03 的发布基线读数只作历史参考。

## 批量读写测试映射

`793045f` 将关池判定、批内空 SQL 校验和空批次处理放在池级读写借用连接之前。关池先返回 `Connection`。开池时，空批次返回空结果，含空白 SQL 的批次返回带位置的 `Config` 错误，合法非空批次才尝试借连接。

- 特性 002 的本仓登记仍为 12 个入口。逐条核对 `tests/tdd_contracts.rs` 的探针和所指用例，12/12 对齐。批量入口的红绿探针落实在 `src/pool.rs` 的单测和下文变异记录。
- `tests/sdd_spec.rs` 的 5 条 `SPEC-MAP` 与标准的 5 个二级章节一一对应。S-3 新增执行和查询空批次、合法参数化语句后跟空白 SQL、双路径返回 `Config` 与位置 `#1` 的断言。
- `api_surface` 约束 `PgStatement` 的可用性及池、连接、事务的批量读写签名。`ping_unreachable` 验证到不可达地址的失败路径。`e2e_postgres` 实际调用池、连接、事务的 6 个批量方法，并断言写入计数及返回行数。本轮批量变异只探测池级前置校验。部分提交、调用方重试幂等和专项结果顺序缺少本轮独立探针。

## 六层测试

分层命令为 `cargo test --lib --test tdd_contracts --test sdd_spec --test api_surface --test config_env --test aidd_boundary --test pure_functions --test ping_unreachable`，退出 0。

| 层 | 路径与结果 |
| --- | --- |
| TDD | `tdd_contracts` 12 通过，批量前置校验另见红绿探测 |
| SDD | `sdd_spec` 5 通过，含 S-3 批量断言 |
| Unit | `src/` 内联测试 65 通过 |
| Integration | `api_surface` 9、`config_env` 9、`aidd_boundary` 9、`pure_functions` 11 通过 |
| Benchmark | `hot_path` 的常规运行和 `--quick` 冒烟均通过 |
| E2E | `ping_unreachable` 5 通过，真连 `e2e_postgres` 1 通过，另有 `live_postgres` 12 项真连冒烟通过 |

## 离线行为门禁

默认 Rust 为 1.99.0。Rust 1.89.0 工具链已安装。测试命令使用本地测试配置，Cargo 依赖解析可访问注册表。

| 命令 | 实测结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 退出 0。在冻结的代码与测试提交上复查通过 |
| `cargo clippy --all-targets --all-features -- -D warnings` | 退出 0 |
| `cargo test --all-features` | 退出 0。127 通过、0 失败、15 忽略，其中 13 个真连用例在下节实跑，其余 2 个为 doc-test |
| `cargo test --all-targets` | 退出 0。125 通过、0 失败、13 个真连用例默认忽略。基准 50,000 次，每次 17.233 µs |
| `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features` | 退出 0，生成 rustdoc |
| `cargo package --no-verify` | 退出 0，冻结的代码与测试提交打包 38 文件。Cargo 报告锁中的 `pin-project-lite v0.2.17` 已被 yanked |
| `cargo deny check` | 退出 0，advisories、bans、licenses、sources 均为 ok |
| `cargo +1.89 check --all-features` | 退出 0 |
| `cargo bench --bench hot_path -- --quick` | 退出 0，1,000 次，每次 4.127 µs。此数字是本轮读数 |

## 公开面与真连

核对器在工作区脚本目录。命令从目标 worktree 执行，`--crate-dir "$PWD"` 指向该 worktree，`--target-dir` 将构建产物留在目标树的忽略目录。

| 命令 | 实测结果 |
| --- | --- |
| `node /home/workspace/bytechainx/scripts/verify-e2e-coverage.mjs postgresx --crate-dir "$PWD" --no-coverage --target-dir "$PWD/target/item18-public"` | 退出 0。权威公开条目 221，清单 221，无缺项、多项或重复。本次调用只核对清单 |
| `cargo test --test live_postgres -- --ignored --test-threads=1` | 退出 0，12 通过、0 失败、0 忽略 |
| `cargo test --test e2e_postgres -- --include-ignored --test-threads=1` | 退出 0，1 通过、0 失败、0 忽略 |
| `node /home/workspace/bytechainx/scripts/verify-e2e-coverage.mjs postgresx --crate-dir "$PWD" --target-dir "$PWD/target/item18-coverage"` | 退出 0。`cargo-llvm-cov 0.9.1` 实测公开函数执行 105/105，公开清单仍为 221/221 |

真连凭据仅从工作区 `.config/postgresx.env` 导入命令进程环境。测试输出入日志前过滤密码和连接串。证据范围为该测试实例及此次使用的配置。

## 批量前置校验变异

从实测提交用 `git archive HEAD` 解包到 `/tmp/mut-postgresx-item18`。每个变异均基于原文件，只移除池级一个方法的一处校验。

| 方法 | 删除项 | 命令 | 实测 |
| --- | --- | --- | --- |
| `execute_batch` | `ensure_open()?` | `cargo test --lib closed_pool_rejects_batch_operations` | 退出 101，空写批次未返回 `Connection` |
| `query_batch` | `ensure_open()?` | `cargo test --lib closed_pool_rejects_batch_operations` | 退出 101，空读批次未返回 `Connection` |
| `execute_batch` | `validate_statements(statements)?` | `cargo test --lib empty_sql_in_batch_rejected_before_io` | 退出 101，空白 SQL 未返回 `Config` |
| `query_batch` | `validate_statements(statements)?` | `cargo test --lib empty_sql_in_batch_rejected_before_io` | 退出 101，空白 SQL 未返回 `Config` |

直接移回旧文件后，首次 `cargo test --lib` 复用了变异构建产物，退出 101，64 通过、1 失败。重新解包冻结提交，用 `git show HEAD:src/pool.rs | cmp - /tmp/mut-postgresx-item18/src/pool.rs` 核对原文件字节，更新副本源文件时间后重跑 `cargo test --lib`。Cargo 重新编译，退出 0，65 通过、0 失败。首次探测和恢复复验均清理副本，`test ! -e /tmp/mut-postgresx-item18` 退出 0。

## INV 适用口径

采用工作区 postgresx 规格 11 的适用矩阵。

- 现行适用为 INV-01、INV-02、INV-05、INV-07 至 INV-16。依据为参数化入口及批量断言、配置与 TLS 校验、状态机、超时及错误分类、脱敏、COPY 限制和迁移行为。
- 部分适用为 INV-03、INV-04、INV-06。现行证据涵盖 URL 规则、建池前校验、有界取连接和失败路径。独立 keyword-DSN 合同、建池重建漂移专项以及 `Clean` recycle 专项留在此次结论之外。
- INV-17、INV-18 不适用。现行实现无 `time_storage`，且为零内部依赖。

## 记录检查与验收结论

工作区 Documentation Harness 显式检查该路径时退出 2，报告 `DH-003`「路径不是受管 Markdown」。记录另行核对 UTF-8 无 BOM、LF、仓内 Markdown 链接及凭据明文。

| 项 | 结论 |
| --- | --- |
| A1 | 通过。TDD 12/12，SDD 5/5，批量预校验断言已随代码与测试提交冻结 |
| A2 | 通过。规定的九个命令退出 0，打包告警见上表 |
| A3 | 通过。静态清单 221/221，公开函数执行 105/105，两组真连用例分别通过 12 项和 1 项 |
| A4 | 通过。四个独立变异命中预期断言，原版重新编译后 65 项通过，副本已删除 |
| A5 | 通过。验收记录与冻结代码绑定，交接校验记录提交与工作树状态 |

本记录不产生整仓 GO、新版 scoped `INTERNAL_PRODUCTION_RELEASED`、package stable、生产发布或合入权。跨家族盲审及元仓库同步属于后续步骤。
