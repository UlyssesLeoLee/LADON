# LADON API 合同

- `ladon-agent-openapi.yaml`：63 个资源路径的目标 HTTP 合同。其中 46 个为 Agent API 路径；另 17 个（`/v1/storage/rules` 至 `/v1/insights/suggestions/{suggestion_id}/approve`，`operationId` 以 `v13_` 开头）是 V1.3 的占位条目，描述为 `DESIGN ONLY`，只有通用的请求头与响应码。**不包含可运行 HTTP Server**。
- `ladon-agent-capabilities.yaml`：按已实现、仅库函数、未暴露、MCP、CLI 适配、未实现分组；与 `src/agent_api.rs::capabilities()` 同名的能力以其中的状态为准。
- `src/agent_api.rs`：当前 Rust 本地只读目录/文件/历史/规则 API；需在可信应用内调用。
- `src/auth.rs`：纯 RBAC 判定，**不替代** OIDC/JWT 验证。
- 跨终端服务需追加真正的认证与租户隔离，不能直接开放现有 CLI。
