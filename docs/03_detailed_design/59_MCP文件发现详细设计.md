# 59. 详细设计 — MCP 文件发现（实验性）

## 1. 定位与状态

- 状态：**实验性**。不属于默认构建，CI 不启用，未纳入发布门禁与覆盖率统计。
- 用途：在工作区内按语义、词法或混合方式检索文件，供 Agent 经 MCP 工具调用；可选地向同机的对等进程转发查询（A2A）。
- 与文档任务模块无依赖：不读写 `meta.turso`，不产生事件链记录，也不经 `Engine` 的外传门禁（见第 4 节的约束）。

## 2. 特性门控

| 项 | 说明 |
|---|---|
| Cargo 特性 | `onnx = ["dep:ort", "dep:tokenizers", "dep:ndarray", "dep:safetensors"]`，默认 `default = []` |
| 受控模块 | `src/lib.rs` 中 `#[cfg(feature = "onnx")] pub mod mcp_file_discovery;` 与 `pub mod mcp_file_discovery_mcp;` |
| 命令 | `ladon doc file-discovery <search｜similar｜…>`（`src/doctask_cli.rs` 的 `DocCmd::FileDiscovery`，同样受 `onnx` 门控） |
| 构建 | `cargo build --features onnx`；`ort` 使用 `load-dynamic`，运行时需要自备 ONNX Runtime 动态库与模型文件 |

未启用 `onnx` 时上述模块与命令都不编译，`ladon` 的其余功能不受影响。

## 3. 模块

| 文件 | 职责 |
|---|---|
| `mcp_file_discovery/mod.rs` | `FileDiscoveryEngine`：组装索引器、混合排序器、重排序器；`start_watcher`、`start_a2a`、`reindex_full`、`reindex_incremental`、`save` |
| `config.rs` | `FileDiscoveryConfig` 及各子配置；默认索引目录 `.ladon/file_discovery`，默认 α=0.7、top_k=10（上限 100） |
| `chunker.rs` | 以行为单位、按字节长度分块（`chunk_size` 默认 512、`chunk_overlap` 64、`min_chunk_size` 50），可按代码结构切分 |
| `embedding.rs` | `EmbeddingProvider`：本地 ONNX（BGE/E5 类模型，均值或 CLS 池化）与 OpenAI 兼容的远程 API |
| `index.rs` | `Indexer`：HNSW 向量索引（`hnsw_rs`）与 BM25 词法索引，持久化到索引目录 |
| `search.rs` | `HybridRanker`：semantic、lexical、hybrid 三种模式，按 α 加权合并并去重；路径前缀与文件类型过滤 |
| `reranker.rs` | 本地 Cross-Encoder（BGE-reranker 类）或基于 LLM 的重排序 |
| `watcher.rs` | `FileWatcher`（`notify`，去抖 500 ms）与 `scan_workspace`；默认忽略 `.git/**`、`.ladon/**`、`target/**`、`node_modules/**`、`*.tmp`、`*.log` 与隐藏文件 |
| `a2a.rs` | `A2AGateway`：绑定策略校验、对等发现、心跳、带令牌的 TCP 查询与 `ResponseMerger` 结果合并 |
| `tools.rs` | `FileDiscoveryTools`：工具描述与处理函数 |
| `mcp_file_discovery_mcp.rs` | 7 个 MCP 工具：`file_discovery_search`、`_similar`、`_rerank`、`_reindex`、`_index_status`、`_a2a_query`、`_a2a_advertise`；`serve` 目前未被任何命令调用，没有接入 `ladon mcp-serve`，也没有独立二进制 |

## 4. 安全模型

文件发现会把工作区内容送入本地或远程嵌入模型，并可能对其他进程应答查询，因此必须满足以下规则。这些规则正由一项并行的加固工作写入代码；下表“写作时的代码”一列是 2026-12-19 观察到的状态，以代码与其测试为准。

| 规则 | 要求 | 写作时的代码 |
|---|---|---|
| 工作区边界 | 只索引、只返回 `workspace_root` 之内的路径；规范化后越界、经链接到达工作区之外的路径一律拒绝；查询参数中的路径前缀不能指向工作区之外 | 已加入：`mod.rs` 的 `IndexScope::admit` 拒绝含 `..` 的路径、符号链接与规范化后越出根目录的路径（`archive::assert_under_workspace`），并排除 `.ladon`、`.git`；监视事件经 `IndexScope::excludes`，无法定位到根目录下的路径一律排除 |
| `.LADONignore` | 被 `.LADONignore`（含嵌套规则文件与全局规则）排除或标记为敏感的文件不分块、不嵌入、不进入索引，也不出现在任何结果中；规则不可读时按拒绝处理 | 已加入：`IndexScope` 加载 `LadonPolicy`，根目录缺少 `.LADONignore` 时拒绝启动；被规则排除的路径不被读取，规则判定出错时按排除处理；另叠加 `WatcherConfig.ignored_patterns` |
| A2A 仅回环 | 默认只绑定回环地址，只与同机进程通信，且不做组播发现；绑定非回环地址必须显式开启 | 已加入：`A2AConfig.bind_addr` 默认 `127.0.0.1`，非回环地址要求 `allow_non_loopback`；回环模式下关闭组播发现（`a2a.rs` 的 `validate_config` 与网关启动逻辑） |
| A2A 令牌 | 共享令牌由用户选择配置（opt-in）；绑定非回环地址时必须配置；配置后每个请求都要携带正确令牌，否则被拒绝；令牌不得出现在日志与错误文本中 | 已加入：`A2AConfig.auth_token`，空令牌被拒绝，按常数时间比较，`Debug` 输出中被遮蔽 |
| 远程嵌入 | 远程 API 的地址与密钥来自用户配置；敏感文件的内容不得发往远程端点 | 由配置决定，没有敏感性检查 |

在上述规则全部落地并有测试覆盖之前，文件发现不应在含敏感内容的工作区中启用 A2A 或远程嵌入。

## 5. 测试

- 模块内单元测试只在 `cargo test --features onnx` 下编译。
- `src/doctask_cli.rs` 的测试按 `cfg!(feature = "onnx")` 调整 `DocCmd` 的预期数量。
- 没有对应的 `design/testcases.json` 条目，也没有对应的需求编号。
