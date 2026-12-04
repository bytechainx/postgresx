# postgresx v0.2.0 验收记录

## 验收对象

- 日期为 2026-12-04，分支为 `release/v0.2.0-20261204`。
- 基线为 `origin/main` 的 `2239f12ca52adc2978dfc56195ab68c9cea64569`。前序 scoped 签署 MR 为 `!859`（事项 #36）。前序实测见 [v0.1.2 验收记录](goal-acceptance-2026-12-04.md)。
- 本轮冻结提交为 `dc0dc163560d95b32e8dd40fa8dbe3470ebffb9b`。本记录单独提交，直接继承冻结提交。
- `Cargo.toml`、`Cargo.lock` 和 [变更记录](../CHANGELOG.md) 切版至 `0.2.0`。[标准](标准.md) 与 [API](API.md) 同步版本。GitLab CI 的 `.rust` 镜像改为 `rust:1.89`，`msrv` 作业的安装条件同步使用 `1.89`。
- `cargo update -p pin-project-lite` 将 `0.2.17` 升至 `0.2.19`。锁文件差异仅涉及该依赖的版本与校验和，以及 `postgresx` 自身版本。运行时源码和测试与基线一致。

## 离线门禁

在冻结提交上从目标 worktree 运行。默认工具链为 Rust 1.99.0，MSRV 检查使用 Rust 1.89.0。Cargo 注册表用于依赖解析和打包，真连用例在下节显式运行。

| 命令 | 实测结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 退出 0，格式检查通过 |
| `cargo clippy --all-targets --all-features -- -D warnings` | 退出 0 |
| `cargo test --all-features` | 退出 0，129 通过、0 失败、15 忽略（13 个真连用例与 2 个文档测试） |
| `cargo test --all-targets` | 退出 0，127 通过、0 失败、13 个真连用例忽略。热路径运行 50000 次，每次 22.666µs |
| `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features` | 退出 0，生成 rustdoc |
| `cargo package --no-verify` | 退出 0，打包 39 个文件，yanked 告警 0 条。提交本记录后复跑此命令，核对包内新增本记录且总数为 40 |
| `cargo deny check` | 退出 0，advisories、bans、licenses、sources 均为 ok。输出有 9 条重复依赖版本告警和 2 条未匹配许可证告警 |
| `cargo +1.89 check --all-features` | 退出 0 |
| `cargo bench --bench hot_path -- --quick` | 退出 0，1000 次，每次 382ns |

基准读数用于冒烟。本轮未设置性能回归阈值。

## 公开面与真连

将 `WORKSPACE` 设为工作区根。以下命令从目标 worktree 运行。真连与覆盖率测量仅从 `$WORKSPACE/.config/postgresx.env` 加载凭据。

| 命令 | 实测结果 |
| --- | --- |
| `node "$WORKSPACE/scripts/verify-e2e-coverage.mjs" postgresx --crate-dir "$PWD" --no-coverage --target-dir "$PWD/target/v020-public"` | 退出 0，权威公开条目 221，清单 221，无缺项、多项或重复 |
| `cargo test --test live_postgres -- --ignored --test-threads=1` | 退出 0，12 通过、0 失败、0 忽略 |
| `cargo test --test e2e_postgres -- --include-ignored --test-threads=1` | 退出 0，1 通过、0 失败、0 忽略 |
| `node "$WORKSPACE/scripts/verify-e2e-coverage.mjs" postgresx --crate-dir "$PWD" --target-dir "$PWD/target/v020-coverage"` | 退出 0，公开条目 221/221，`cargo-llvm-cov 0.9.1` 实测公开函数执行 105/105 |

## 验收边界

本记录仅证明上述冻结提交及所列检查的实测结果。整仓 GO、`cargo publish` 和 v3 Harness `publishable=true` 均不由本记录授权。本步骤以本地提交交接，后续独立审查使用冻结提交与本记录提交复核。
