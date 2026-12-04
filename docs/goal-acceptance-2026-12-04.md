# postgresx 产品验收记录（2026-12-04）

## 验收对象

- 事项 #18 第 1b 步。分支为 `fix/acceptance-readiness-20261204`，版本为 `0.1.2`。
- 本地 `origin/main` 基线为 `9aca9da43a407f4d0f6dc3cdf734442cb854e00c`，收到的候选为 `793045f79149858128920c4f8ca5a80bcc62c76c`。
- 首轮冻结提交为 `02fa27c14fcfa7061332050aa2bb2c773bc8d1f1`，首轮记录提交为 `04a9dd03fba4300ff857545d9b0d505f688b7b3a`。
- 本轮实测代码、测试和规范冻结于 `d800bb298dc28677c7dd29fab4acacec8e299a58`。本次记录修订是其直接子提交。记录提交以 `git log -1 --format=%H -- docs/goal-acceptance-2026-12-04.md` 读取。交接时核对两提交之间仅有本记录的差异。
- 行为以 [标准](标准.md) 和 [API](API.md) 为准。工作区 postgresx 规格的 00、11、12 和特性 002 提供适用与分层口径。2026-12-03 的发布基线读数只作历史参考。

## 批量读写测试映射

首轮 AGY Claude Opus 5.5 跨家族盲审（会话 `cb42335f-4872-40d6-a291-808081b670af`）裁决 PASS（0 BLOCKER / 0 MAJOR）。本次提交闭合 m1–m9，待增量复审。

| 盲审建议 | 本轮处理 |
| --- | --- |
| m1、m2 | 池、连接、事务的批量入口依次检查状态、拒绝空白 SQL、短路空批次，合法非空批次才进入 I/O。[标准](标准.md) §3 和 [API](API.md) 同步这一顺序 |
| m3、m4 | `AGENTS.md` 的 P0 命令与 `checklist.md` 对齐，目录树加入本记录 |
| m5 | [标准](标准.md) §5 区分默认离线运行的集成测试与显式运行的真连用例 |
| m6 | 真连在池、连接、事务三层均以两个输入断言读取值和顺序，包含连接级 UPDATE 后的 `batch_a_upd` |
| m7 | 离线验证关池或脱池优先返回 `Connection`。真连验证连接和 Active 事务拒绝空白 SQL，事务仍为 Active。唯一键冲突使事务进入 Failed，批量读写拒绝空批次和空白 SQL，随后可回滚 |
| m8、m9 | 本记录列出门禁出处、重新打包读数和后续跟踪项。示例使用相对路径或环境占位符 |

- 特性 002 仍登记 12 个 TDD 入口。SDD 的 5 条 `SPEC-MAP` 对应 [标准](标准.md) 的 5 个二级章节。S-3 断言池级批量读写的空批次行为、空白 SQL 的 `Config` 错误及位置 `#1`。
- `api_surface` 约束 `PgStatement` 及三层批量签名。`ping_unreachable` 验证不可达地址的失败路径。本轮未新增池级部分提交或调用方重试幂等专项验证。

## 六层测试

下表按本轮 `cargo test --all-features`、`cargo test --all-targets`、benchmark 和真连命令的实际结果分层。

| 层 | 路径与结果 |
| --- | --- |
| TDD | `tdd_contracts` 12 通过，批量前置校验另见红绿探测 |
| SDD | `sdd_spec` 5 通过，含 S-3 批量断言 |
| Unit | `src/` 内联测试 67 通过 |
| Integration | `api_surface` 9、`config_env` 9、`aidd_boundary` 9、`pure_functions` 11 通过 |
| Benchmark | `hot_path` 的常规运行和 `--quick` 冒烟均通过 |
| E2E | `ping_unreachable` 5 通过，真连 `e2e_postgres` 1 通过，另有 `live_postgres` 12 项真连冒烟通过 |

## 离线行为门禁

九项命令包括 [标准](标准.md) §5 的七条、工作区 postgresx 规格 12 的 benchmark 冒烟，以及本次派活要求的 rustdoc `-D warnings`。默认 Rust 为 1.99.0。Rust 1.89.0 工具链已安装。测试命令使用本地测试配置，Cargo 依赖解析可访问注册表。

| 命令 | 实测结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 退出 0。在冻结的代码与测试提交上复查通过 |
| `cargo clippy --all-targets --all-features -- -D warnings` | 退出 0 |
| `cargo test --all-features` | 退出 0。129 通过、0 失败、15 忽略，其中 13 个真连用例在下节实跑，其余 2 个为 doc-test |
| `cargo test --all-targets` | 退出 0。127 通过、0 失败、13 个真连用例默认忽略。基准 50,000 次，每次 3.052 µs |
| `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features` | 退出 0，生成 rustdoc |
| `cargo package --no-verify` | 退出 0，冻结提交打包 39 文件，含首轮验收记录。记录提交后复跑同一命令，确认 39 文件及新版记录在包内 |
| `cargo deny check` | 退出 0，advisories、bans、licenses、sources 均为 ok |
| `cargo +1.89 check --all-features` | 退出 0 |
| `cargo bench --bench hot_path -- --quick` | 退出 0，1,000 次，每次 500 ns。此数字是本轮读数 |

## 公开面与真连

将 `WORKSPACE` 设为工作区根目录。核对器在工作区脚本目录。命令从目标 worktree 执行，`--crate-dir "$PWD"` 指向该 worktree，`--target-dir` 将构建产物留在目标树的忽略目录。

| 命令 | 实测结果 |
| --- | --- |
| `node "$WORKSPACE/scripts/verify-e2e-coverage.mjs" postgresx --crate-dir "$PWD" --no-coverage --target-dir "$PWD/target/item18-public"` | 退出 0。权威公开条目 221，清单 221，无缺项、多项或重复。本次调用只核对清单 |
| `cargo test --test live_postgres -- --ignored --test-threads=1` | 退出 0，12 通过、0 失败、0 忽略 |
| `cargo test --test e2e_postgres -- --include-ignored --test-threads=1` | 退出 0，1 通过、0 失败、0 忽略 |
| `node "$WORKSPACE/scripts/verify-e2e-coverage.mjs" postgresx --crate-dir "$PWD" --target-dir "$PWD/target/item18-coverage"` | 退出 0。`cargo-llvm-cov 0.9.1` 实测公开函数执行 105/105，公开清单仍为 221/221 |

真连凭据仅从工作区 `.config/postgresx.env` 导入命令进程环境。测试输出入日志前过滤密码和连接串。证据范围为该测试实例及此次使用的配置。

## 批量前置校验变异

从冻结提交用 `git archive HEAD` 解包至临时目录 `<tmp>/mut-postgresx-item18-r2`。每个变异均从原文件出发，只移除一个批量方法的状态检查。

| 方法 | 删除项 | 命令 | 实测 |
| --- | --- | --- | --- |
| `PostgresPool::execute_batch` | `ensure_open()?` | `cargo test --lib closed_pool_takes_precedence_over_blank_batch_sql` | 退出 101，空白 SQL 未按关池状态返回 `Connection` |
| `PostgresPool::query_batch` | `ensure_open()?` | `cargo test --lib closed_pool_takes_precedence_over_blank_batch_sql` | 退出 101，空白 SQL 未按关池状态返回 `Connection` |
| `PgConnection::execute_batch` | 对 `client` 的前置状态检查 | `cargo test --lib discarded_connection_rejects_empty_and_blank_batches` | 退出 101，脱池后空批次未返回 `Connection` |
| `PgConnection::query_batch` | 对 `client` 的前置状态检查 | `cargo test --lib discarded_connection_rejects_empty_and_blank_batches` | 退出 101，脱池后空批次未返回 `Connection` |

恢复原文件后用 `cmp` 核对字节，`cargo test --lib` 重新编译并退出 0，67 通过、0 失败。临时目录已删除。事务状态与连接、事务的空白 SQL 校验在真连 E2E 中验证。

## INV 适用口径

采用工作区 postgresx 规格 11 的适用矩阵。

- 现行适用为 INV-01、INV-02、INV-05、INV-07 至 INV-16。依据为参数化入口及批量断言、配置与 TLS 校验、状态机、超时及错误分类、脱敏、COPY 限制和迁移行为。
- 部分适用为 INV-03、INV-04、INV-06。现行证据涵盖 URL 规则、建池前校验、有界取连接和失败路径。独立 keyword-DSN 合同、建池重建漂移专项以及 `Clean` recycle 专项留在此次结论之外。
- INV-17、INV-18 不适用。现行实现无 `time_storage`，且为零内部依赖。

## 记录检查与验收结论

工作区 Documentation Harness 显式检查该路径时退出 2，报告 `DH-003`「路径不是受管 Markdown」。记录另行核对 UTF-8 无 BOM、LF、仓内 Markdown 链接、本机绝对路径和凭据明文。

| 项 | 结论 |
| --- | --- |
| R1 | 通过。m1–m9 处理见映射表。冻结提交与验收记录分开提交，`Cargo.lock`、`.gitlab-ci.yml` 无改动 |
| R2 | 通过。冻结提交九项命令退出 0，记录提交后重新打包退出 0 |
| R3 | 通过。公开清单 221/221，公开函数执行 105/105，两组真连用例分别通过 12 项和 1 项 |
| R4 | 通过。四个独立变异命中目标断言，恢复后 67 项单测通过，副本已删除 |
| R5 | 通过。记录与冻结代码绑定，编码、链接和内容检查通过。交接核对记录提交与工作树状态 |

## 后续跟踪与边界

- Cargo 仍报告锁中的 `pin-project-lite v0.2.17` 已被 yanked。后续独立评估升级，复跑锁文件相关门禁。
- `.gitlab-ci.yml` 的 `.rust` 镜像为 `rust:1.88`，低于 crate 的 MSRV 1.89。后续独立核对 CI 镜像与作业工具链。
- 本轮结果供增量盲审和后续验收。记录不产生整仓 GO、新版 scoped `INTERNAL_PRODUCTION_RELEASED`、package stable、生产发布或合入权。
