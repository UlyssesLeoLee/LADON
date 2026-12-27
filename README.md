# LADON Explorer

LADON 是一个本地优先、事件驱动的文件历史与文档治理内核，主要面向 Windows。它为工作区中的文件记录不可篡改的版本链，用 `.LADONignore` 控制哪些内容可以外传，并在此之上提供“文档即任务”的批注、任务、方案与审批流程。Agent 经 MCP（通常由 Hermes CLI 启动）只能读取门禁允许的内容，可以提交提案与方案；批准、应用等人工专属操作必须在真实控制台由人完成。

- 版本：0.1.0（`Cargo.toml`），尚未发布；各版本说明见 `CHANGELOG.md`
- 最低 Rust 版本（MSRV）：1.91
- 许可证：AGPL-3.0

## 代码结构

| 部分 | 位置 | 说明 |
|---|---|---|
| 内核 | `src/engine.rs`、`store.rs`、`crypto.rs`、`diff.rs`、`policy.rs`、`archive.rs`、`provider.rs`、`search.rs`、`tagging.rs`、`nema.rs` | 捕获与版本链（Turso + 内容寻址存储）、校验、Diff、`.LADONignore` 规则与外传门禁、归档（`local`、`nas`、`google_drive`）、检索、批量标签、.NEMA 图谱 |
| 文档任务 | `src/doctask_*.rs`、`sql/004_document_tasks.sql` | 基线、锚点、批注、任务状态机、方案与应用、对账、报告与导出，事件哈希链 |
| MCP 与 Hermes | `src/mcp.rs`、`doctask_mcp.rs`、`hermes.rs`、`console.rs` | stdio MCP 服务器 `ladon mcp-serve`（文档任务工具）、Hermes CLI 的受控启动与自检、交互控制台 |
| Windows 外壳 | `src/shell.rs`、`winconsole.rs`、`native/shell_menu.cpp`、`build.rs` | 经典右键菜单宿主、控制台模式与 Ctrl+C 处理、kill-on-close 作业、PE 图标 |
| 图形界面 | `ui-prototype/` | Slint 原型 `ladon-gui`，独立的 Cargo 工作区，特性 `kernel`、`gui` |
| 打包 | `packaging/windows/` | `Build-Package.ps1`、安装与卸载脚本、WiX MSI（`msi/`） |
| 文件发现（实验性） | `src/mcp_file_discovery/`、`mcp_file_discovery_mcp.rs` | 仅 `--features onnx` 构建；见 `docs/03_detailed_design/59_MCP文件发现详细设计.md` |
| 其他 | `api/`、`protocol/`、`server/vercel/`、`sql/` | Agent API 目标合同、Drive 存储协议、Vercel 控制面样例、迁移 001～004 |

## 构建与测试

```bash
cargo build --release              # 生成 target/release/ladon(.exe)
cargo test --all-targets --locked  # 根 crate 的单元与集成测试
cargo clippy --all-targets --locked

# 图形界面是独立工作区
cd ui-prototype
cargo build --release              # 生成 ladon-gui
cargo test

# 实验性文件发现（需要自备 ONNX Runtime 动态库与模型）
cargo build --features onnx
```

CI 见 `.github/workflows/`：`rust-ci.yml`（fmt、test、clippy、Windows 冒烟）与 `coverage.yml`（`cargo-llvm-cov`）。`e2e-tests.yml` 目前停用。

## 命令行

所有命令都接受 `--root <工作区>`（默认当前目录）。

- 历史：`init`、`scan`、`watch`、`capture`、`files`、`history`、`verify`、`diff`、`grep`
- 规则与标签：`ignore-check`、`sensitive-add`、`tag-folder`、`tags`
- 恢复与归档：`plan`、`restore --approve`、`archive --provider <local|nas|google_drive>`、`google-login`、`google-logout`
- 文档任务：`doc <子命令>`（基线、批注、任务、方案、依赖、证据、校验、导出、迁移等）、`annotate`、`task`
- 图谱：`parallel <graph_file>`（读取 .NEMA 依赖边，输出可并行的批次）
- Agent 与控制台：`mcp-serve --launch <id>`、`hermes doctor|print-config|status`、`console`、`agent-capabilities`、`agent-list`
- Windows：`shell-menu`、`file-space`

人工专属的 `doc` 命令要求真实控制台，经管道调用时退出码为 5。

## 文档

| 位置 | 内容 |
|---|---|
| `docs/00_guide` | 交付说明、实施状态与关键风险 |
| `docs/01_requirements` | 需求（REQ）、非功能需求、用例与验收标准 |
| `docs/02_basic_design` | 基本设计 |
| `docs/03_detailed_design` | 详细设计；文档任务与 Hermes 见 57 号，文件发现见 59 号 |
| `docs/04_tests` | UT／IT／ST 设计、执行记录、追踪工作簿 |
| `docs/05_operations` | 安装、备份恢复、升级迁移、WBS |
| `design/` | `requirements.json`、`nfrs.json`、`testcases.json` 与图谱 |
| `.quality/` | 按源文件维护的设计文档、测试设计与计划 |

## 已知限制

- 恢复授权未完成：`restore` 只要求 `--approve`，`RestorePlan::check_authorization` 尚无权限与过期检查，REQ-011 状态为 Partial。
- 离线备份队列 `src/queue.rs` 已实现但未接入任何命令。
- 文件发现为实验性功能，默认构建与 CI 不包含；远程嵌入尚无敏感性检查，MCP 工具也未接入 `mcp-serve`。安全规则（工作区边界、`.LADONignore`、A2A 默认仅回环与令牌）见 59 号设计文档。
- `server/vercel/` 是未部署的样例，没有接入内核。
- 手工系统测试（ST）与用户验收测试（UAT）尚未执行；根 crate 行覆盖率 85.02%，低于 90% 的发布门禁。
