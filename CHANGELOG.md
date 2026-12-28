# LADON Explorer Change Log

## 0.5.2 — 2026-12-28

### 界面

- 设置移到窗口右上角的齿轮按钮（F10）。再点一次、点“完成”或按 Esc，回到打开设置之前的页面。设置页中 Google Drive、NAS 和归档默认值排在前面，只读的 Agent API 列表排在最后。
- 地址栏新增侧栏开关、后退、前进、上一级、刷新按钮，并显示当前文件夹的完整路径（原先始终只显示工作区根目录）。搜索框可一键清除。
- 左侧导航去掉重复的“快速访问”（与“文件浏览”相同）和“搜索”（用上方搜索框或 Ctrl+F），改用图标，留给文件夹树的空间更大。
- 右键菜单在鼠标位置打开，原先固定在窗口右侧。
- 工具栏显示文件夹的项数，取代与实际同步无关的“已同步”字样。
- 文件、文件夹树和导航的行在鼠标经过时高亮；文件图标垂直居中；次要文字和主按钮的颜色加深，更易辨认。
- 详情面板不再为隐藏的按钮留出空白；版本卡片的按钮分两行，不再超出卡片。
- 修正：收起侧栏后窗口变矮、下方留白。
- 修正：打开版本历史等页面后，窗口快捷键失效。
- 确认对话框的按钮写明操作（如“移入回收站”），删除用红色。

### 键盘与鼠标

- 新增快捷键：Alt+← / Alt+→ 后退、前进，鼠标侧键同样可用；Alt+↑ 上一级；F5 刷新。
- 选中文件时：Enter 打开；Ctrl+C 复制；F2 重命名；Delete 删除；Ctrl+R 记录此文件；Ctrl+H 查看完整历史；Ctrl+Shift+N 添加到 NAS 目录；Ctrl+Shift+G 添加到谷歌网盘目录；Shift+F10 或菜单键打开右键菜单。
- 文件列表中：Home / End 选择第一项、最后一项。原有的 Ctrl+F 搜索、Ctrl+B 收起侧栏、Esc 关闭、Backspace 上一级保持不变。
- 右键菜单的每一项在右侧显示对应的快捷键。

### 右键菜单

- “添加到 NAS 目录”“添加到谷歌网盘目录”对所有可记录的文件可用。原先只对已记录的文件可用，未记录的文件总是灰色。
- 文件尚未记录时，先记录，再归档它的最新版本。归档完成后列表刷新，文件显示为已记录。

### 记录速度

- 小节很多的文档（例如上千个标题）在第一次记录时，版本记录只保存前 200 个小节，其余以个数表示。原先会把全部小节写入一行数据库记录。事件哈希不包含小节列表，完整性校验不受影响。
- 仍待确认：普通大小的文件记录只需几十毫秒，记录仍然偏慢的情况需要具体文件类型和大小来定位。

## 0.5.1 — 2026-12-27

### Google 云盘

- 点击“Google 云端硬盘”不再弹出“请先打开工作区”的提示：没有可显示的内容时列表为空，并说明原因。
- 读取云端列表的索引改为一次读取。原先每个文件、每个版本都单独打开一次数据库连接，2000 个文件的工作区要约 4.9 秒；现在约 0.07 秒，列出的文件相同。

### 左侧导航与右键菜单

- 设置了 NAS 文件夹后，“This PC”和左侧文件夹树中出现“NAS 文件夹”一行，与“Google 云端硬盘”相同：双击打开的是归档到 NAS 的文件列表，同样可以下载和打开。
- 右键菜单的高度按菜单项计算，并保持在窗口之内：位置靠下时整体上移，不再被窗口截断。
- 右键菜单新增“添加到 NAS 目录”和“添加到谷歌网盘目录”：把所选文件最新一次记录的版本归档到对应位置。文件尚未记录时菜单项不可用，并提示先“记录此文件”。

## 0.5.0 — 2026-12-27

### 软件更新

- 设置页新增“软件更新”：“检查更新”读取 GitHub 发布页的版本列表（含试用构建）；发现更新时，“下载并安装”会先下载安装包，核对 `SHA256SUMS` 中的校验值（与 GitHub 列出的摘要不一致时放弃），确认后 LADON 关闭，静默安装完成并自动重新启动。
- 下载只接受本仓库发布页地址；校验不符的下载会重试，仍不符则不保留、不安装。安装记录写在 `%LOCALAPPDATA%\LADON\updates\update.log`。
- 注意：0.5.0 之前的版本没有这个入口，需要手动安装 0.5.0 一次。

### Google 云盘

- 双击“Google 云端硬盘”时，若没有打开的工作区，会自动打开上次打开过的工作区并列出其归档文件；从未打开过工作区时提示先打开一个工作区。
- 登录 Google 账户后，驱动器列表出现“Google 云端硬盘”虚拟盘。双击打开的是云端视图，不是本地驱动器，也不能展开。
- 云端视图列出当前工作区中已归档到 Google Drive 的文件：每个文件显示最新的已归档版本、大小和归档时间，文件夹由路径生成。只能看到本工具归档过的文件，因为登录范围是 `drive.file`。
- “下载”把文件保存到“下载”文件夹；“打开”先取回到 `%LOCALAPPDATA%\LADON\cloud-cache`，再用系统默认程序打开。两者取回的文件都标记为来自网络。缓存目录不会自动清理。
- 程序和脚本（如 `.exe`、`.ps1`、`.bat`、`.msi`）运行前会先弹出确认。
- 取回需要设置 `LADON_ARCHIVE_KEY_HEX`，且文件夹策略允许远程归档。单个文件上限 512 MiB。

## 0.4.0 — 2026-12-27

### 升级须知

- **行为变化**：出厂默认值是“仅本地、允许远程：关”，因此新建的工作区默认不能归档，包括 `ladon archive --provider local` 和 NAS。需先修改默认值，或在设置页把默认值应用到当前工作区。已有工作区没有该文件，不受影响。
- 使用 Hermes 与文档任务前，每个工作区（包括新建的）需要先运行一次 `ladon --root "<工作区路径>" doc migrate`。LADON 不会自动升级数据库；从 Hermes 启动失败时会显示这条命令。

### 设置与归档

- 新增设置页，取代原来的存储页：Agent API 能力列表（只读）、Google Drive 登录状态、NAS 文件夹、文件夹常规设置。旧的 `nas-folder.txt` 会自动导入一次。
- 文件夹默认值生效：新建工作区（图形界面打开驱动器、`ladon init`）时，设置页的“文件夹常规设置”被复制到 `.ladon/folder_policy.json`，归档与备份队列上传按它放行或拒绝。
- Google Drive 位置随归档方式确定：“个人应用数据”写入 appDataFolder；“团队云盘文件夹”写入 `LADON_GOOGLE_FOLDER_ID` 指定的文件夹，未设置时拒绝。
- 图形界面归档到 Google Drive 时可使用 `ladon google-login` 保存的登录，不再只依赖环境变量中的令牌。

### Google Drive 登录（登录代理）

- `ladon google-login` 与设置页的“登录 Google 账户”改为通过登录代理（默认 `https://ladon-login-agent.vercel.app`）完成授权。Web 应用客户端的密钥只保存在代理服务端，设备上不再需要。
- 设备用临时密钥接收加密后的刷新令牌，只保存在本机（DPAPI）。访问令牌通过代理续期，代理不保存任何令牌。
- 已保存的登录不再需要 `LADON_GOOGLE_CLIENT_ID`。`LADON_LOGIN_AGENT_URL` 可替换代理地址，仅接受 https 或本机回环地址。
- 设置页的 Agent API 默认折叠，附带各状态的说明。

### 图形界面与 Hermes

- FileSpace 页显示受跟踪文件的快照；文档任务页显示真实的任务与批注。
- “生成变更计划”预览恢复到上一版本的差异，不写入文件；建议卡片使用本地标签规则。
- 新增“在 Hermes 中打开”与命令 `ladon hermes launch [--resume]`：在新的控制台窗口中启动会话，并在那里询问披露同意。
- 移除尚无后端的团队、成员、共享与账户入口。

### 修复与测试

- 安装向导此前不会安装 `ladon-gui.exe`，也没有图形界面的开始菜单项；现在两者都会安装，卸载时一并移除。安装包版本取自 `VERSION` 文件，不再写死为旧版本号。
- 文件发现（实验性，默认构建不含）：长度不同的向量相似度为 0，此前可能误报为 1。
- 新增文件发现的公式测试与命令行端到端测试，以及设置、归档策略的集成测试。
- 未验证：真实 Google Drive 账户的归档、真实 NAS、同意披露之后的 Hermes 会话；手工系统测试（ST）与用户验收测试（UAT）未执行。本版本为试用构建。

## 0.3.0 — 2026-12-20

从 `main` 发布（`fix/compile-errors` 合入）。0.2.0 试用构建于 2026-12-19 从 `dev` 线发布，本版本包含其全部功能，另加以下图形界面接入与构建、测试修复。`v0.1.0` 标签指向一条分叉分支上的提交 `62de15c`，没有对应的发布。

### 图形界面

- `ladon-gui` 的每个控件都有实际行为：有内核支持的控件调用内核；尚无后端的控件明确提示“尚未接入”，不再静默无响应。新增 `ui-prototype/tests/it_ui_actions.rs`（11 个用例）。

### 构建与测试修复

- Windows 构建恢复：`build.rs` 编译 `native/shell_menu.cpp` 的失败已修复。
- 非 Windows 平台的 `winconsole` 测试桩把标准句柄视为真实控制台（与 `TC-972` 一致），Hermes 控制台检查不再在 Linux 上拒绝所有启动。
- 文件发现的 BM25 词法索引改用 Lucene 式 IDF `ln(1 + (N − df + 0.5) / (df + 0.5))`：出现在多数文档（或唯一文档）中的词不再权重为零。
- 测试修正：`it_entry_legacy` 记录当前命令行输出；`it_console` 改用 `edit_task` 实际比较的 `task_edit_hash`；`agent_api` 越界测试真正触达越界检查；`it_hermes_launch` 的 PATH/PATHEXT 查找只在 Windows 上运行，子进程使用 `LADON_SETTINGS_DIR` 而不读取用户真实设置。
- `cargo test --all-targets --locked` 在 Ubuntu 与 Windows CI 上全部通过（Windows 本机 36 个测试目标、513 个用例）；`clippy` 无错误。`fmt` 检查仍不通过（69 个文件未按 rustfmt 格式化），该检查不阻塞。

### 文件发现（实验性，默认构建不含）

- 新增 `src/mcp_file_discovery/`（分块、嵌入、HNSW 向量索引 + BM25 词法索引、混合排序、重排序、文件监视、A2A 对等查询）与 MCP 工具定义 `src/mcp_file_discovery_mcp.rs`（7 个工具）。
- 两个模块与命令 `ladon doc file-discovery` 只在 `--features onnx` 构建中存在；默认构建与 CI 不启用该特性。`mcp_file_discovery_mcp::serve` 尚未接入 `ladon mcp-serve`，也没有独立的服务二进制。设计见 `docs/03_detailed_design/59_MCP文件发现详细设计.md`。
- `ladon-explorer` 与 `ladon-ui-prototype` 的版本号同步为 0.3.0；`reqwest` 增加 `blocking` 特性。

### WP14–WP20（2026-12-03 完成）

- **WP14 受控方案与恢复**：补全 `doctask_plan.rs`、`doctask_store.rs`、`doctask_cli.rs`、`doctask_mcp.rs`（`doc_plan_submit`、CAS 原子应用、Windows 联接与外传校验、`doc recover` 恢复收敛），`it_doctask_plan` 10/10 通过。
- **WP15 真实控制台抽象**：完成 `src/winconsole.rs`（`RealConsole` 与测试桩），`winconsole::tests` 5/5 通过（`tc970`～`tc974`）。
- **WP16 Hermes 受控启动与披露检查**：完成 `src/hermes.rs` 与 `entry.rs`（临时覆盖层/指令文件生命周期、环境变量清洗、离散参数传递、`self_check_mcp_serve` 无死锁 EOF 2s 退出、恢复披露检查），`hermes::tests` 4/4 与 `it_hermes_launch` 6/6 通过。
- **WP17 交互控制台与命令注册表**：完成 `src/console.rs` 与 `doctask_cli.rs`（37 条 `DocCmd` 统一注册、`console` 别名与人工专属退出码 5、收件箱哈希绑定批准），`it_console` 6/6 与 `it_console_binary`（`NFR-044` 实测冷启动 **5.544s** `<= 10s`）通过。
- **WP18 Windows Shell 文档即任务入口**：完成 `entry.rs` 离散参数启动 `ladon --root <root> console --open <path>`（`CREATE_NEW_CONSOLE`）并同步 `40_WindowsShell菜单与隔离.md`，`entry::tests` 27/27 与 `it_arch_guard` 4/4 通过。
- **WP19 端到端验收、覆盖率与文档同步**：新增 `tests/it_doctask_owner_day.rs`（`IT-070` / `UAT-01` / `UAT-05` 3/3 通过）；根 crate 全量 `cargo test --locked --offline --all-targets -j 2` 35 个测试目标、435 passed、0 failed、0 ignored；根 crate `cargo-llvm-cov` 行覆盖率 **85.02%**（`.quality/coverage/lcov.info`）；同步 `.quality/` 17 份文档与哈希、`design/{requirements,testcases}.json`、`docs/04_tests/要求追踪_测试管理.xlsx` 及相关设计/测试/操作文档。
- **WP20 PE 图标嵌入与系统文件图标**：在 `build.rs` 接入 `rc_tool::compile_icon_if_windows()`，`it_build_rc_tool` 5/5、`it_exe_icon` 1/1 通过；`ui-prototype/src/fileicon.rs`（`cargo-llvm-cov --lib` 行覆盖率 **95.75%**）与 `Build-Package.ps1` 验证 `ladon.exe` 和 release `ladon-gui.exe` 均嵌入 `RT_ICON=3` 与 `RT_GROUP_ICON=14`。
- **已知未完成与门禁说明**：`ST-076`～`ST-089` 手工系统测试仍为 `Not Run`；非提权 Windows shell 下 `ui-prototype` 的 `it_624_root_candidate_links_refused` 因缺少 `SeCreateSymbolicLinkPrivilege` 失败（39/40）；根 crate 总行覆盖率 85.02% 低于 90% 发布门禁，且历史遗留 GUI/云端 P0（`REQ-026, 029, 056, 062, 067, 069, 072, 094` 为 Deferred，`REQ-023, 025, 027, 030, 042, 060, 070` 与 Shell GUI `0x7003` 为 Partial）仍待后续版本闭环。

### CI 与追踪

- `rust-ci.yml` 不再在测试前执行 `cargo generate-lockfile`，`--locked` 检查已提交的 `Cargo.lock`。
- `e2e-tests.yml` 改为仅手动触发的占位工作流：`tests/e2e` 的 Playwright 套件无法运行，待重写。
- `design/testcases.json` 中引用的测试函数不存在的条目恢复为 `Design` / `Planned`。

### 覆盖率与门禁

- 根 crate `cargo-llvm-cov` 行覆盖率 **85.02%**（WP19 实测），低于严格高于 90% 的发布门禁；本版本为试用构建。

## 0.2.0 — 2026-12-19

- **WP14–WP20 补充**（相对 2026-11-27 已发布的 0.0.4 试用构建）：受控方案与恢复（`doctask_plan`/`doctask_store`/`doctask_cli`/`doctask_mcp`，`doc_plan_submit`、CAS 原子应用、Windows 联接与外传校验、`doc recover` 恢复收敛）；真实控制台抽象（`winconsole`）；Hermes 受控启动与披露检查（`hermes`/`entry`，环境变量清洗、离散参数传递、恢复披露检查）；交互控制台与 37 条 `DocCmd` 命令注册表（`console`，人工专属退出码 5、收件箱哈希绑定批准）；Windows Shell 文档即任务入口（`ladon --root <root> console --open <path>`，`CREATE_NEW_CONSOLE`）；PE 图标嵌入（`build.rs` 接入 `rc_tool`、`ui-prototype/src/fileicon.rs`）；`.quality/` 设计与测试文档、哈希同步。
- **新增 `mcp_file_discovery` 模块（ULYS-310～318）**：AI 辅助文件发现 MCP 系统——分块（chunker）、配置（config）、嵌入（embedding）、向量索引（hnsw）、混合搜索（search）、重排序（reranker）、A2A 传输、文件监视（watcher）与 MCP 工具（`mcp_file_discovery_mcp`）；修复其中 Send/Sync 与异步锁问题。
- **测试与 CI**：agent_api、crypto、shell、tagging、winconsole 覆盖率测试增强；新增 e2e-tests 工作流、更新 coverage 工作流；修复 `mcp_file_discovery` 测试代码 4 处编译错误（错误路径导入、同步测试调用异步函数），`scan_workspace` 忽略规则改为相对工作区根路径匹配（此前绝对路径无法命中 `target/**` 等相对 glob）。
- **版本说明**：`v0.1.0` 标签曾被一条分叉的 agent 分支占用且发布失败（无对应 GitHub Release），本版本直接编号 0.2.0，从 dev/main 线发布。
- 未执行：手工系统测试（ST）、用户验收测试（UAT）；依赖真实 NAS、Google Drive 账户与 Hermes 的用例。
- 质量门禁（覆盖率严格高于 90%）未通过，本版本为试用构建。

## 0.0.4 (WP14–WP20 补充) — 2026-12-03

- **WP14 受控方案与恢复**：补全 `doctask_plan.rs`、`doctask_store.rs`、`doctask_cli.rs`、`doctask_mcp.rs`（`doc_plan_submit`、CAS 原子应用、Windows 联接与外传校验、`doc recover` 恢复收敛），`it_doctask_plan` 10/10 通过。
- **WP15 真实控制台抽象**：完成 `src/winconsole.rs`（`RealConsole` 与测试桩），`winconsole::tests` 5/5 通过（`tc970`～`tc974`）。
- **WP16 Hermes 受控启动与披露检查**：完成 `src/hermes.rs` 与 `entry.rs`（临时覆盖层/指令文件生命周期、环境变量清洗、离散参数传递、`self_check_mcp_serve` 无死锁 EOF 2s 退出、恢复披露检查），`hermes::tests` 4/4 与 `it_hermes_launch` 6/6 通过。
- **WP17 交互控制台与命令注册表**：完成 `src/console.rs` 与 `doctask_cli.rs`（37 条 `DocCmd` 统一注册、`console` 别名与人工专属退出码 5、收件箱哈希绑定批准），`it_console` 6/6 与 `it_console_binary`（`NFR-044` 实测冷启动 **5.544s** `<= 10s`）通过。
- **WP18 Windows Shell 文档即任务入口**：完成 `entry.rs` 离散参数启动 `ladon --root <root> console --open <path>`（`CREATE_NEW_CONSOLE`）并同步 `40_WindowsShell菜单与隔离.md`，`entry::tests` 27/27 与 `it_arch_guard` 4/4 通过。
- **WP19 端到端验收、覆盖率与文档同步**：新增 `tests/it_doctask_owner_day.rs`（`IT-070` / `UAT-01` / `UAT-05` 3/3 通过）；根 crate 全量 `cargo test --locked --offline --all-targets -j 2` 35 个测试目标、435 passed、0 failed、0 ignored；根 crate `cargo-llvm-cov` 行覆盖率 **85.02%**（`.quality/coverage/lcov.info`）；同步 `.quality/` 17 份文档与哈希、`design/{requirements,testcases}.json`、`docs/04_tests/要求追踪_测试管理.xlsx` 及相关设计/测试/操作文档。
- **WP20 PE 图标嵌入与系统文件图标**：在 `build.rs` 接入 `rc_tool::compile_icon_if_windows()`，`it_build_rc_tool` 5/5、`it_exe_icon` 1/1 通过；`ui-prototype/src/fileicon.rs`（`cargo-llvm-cov --lib` 行覆盖率 **95.75%**）与 `Build-Package.ps1` 验证 `ladon.exe` 和 release `ladon-gui.exe` 均嵌入 `RT_ICON=3` 与 `RT_GROUP_ICON=14`。
- **已知未完成与门禁说明**：`ST-076`～`ST-089` 手工系统测试仍为 `Not Run`；非提权 Windows shell 下 `ui-prototype` 的 `it_624_root_candidate_links_refused` 因缺少 `SeCreateSymbolicLinkPrivilege` 失败（39/40）；根 crate 总行覆盖率 85.02% 低于 90% 发布门禁，且历史遗留 GUI/云端 P0（`REQ-026, 029, 056, 062, 067, 069, 072, 094` 为 Deferred，`REQ-023, 025, 027, 030, 042, 060, 070` 与 Shell GUI `0x7003` 为 Partial）仍待后续版本闭环。

## 0.0.4 — 2026-11-27

- 新增文档任务内核（文档即任务）：基线、锚点、批注、任务、状态机与事件哈希链。迁移 004 增加 14 张表；迁移前成对备份数据库与预写日志，已有备份不会被覆盖。
- 新增一次性命令 `ladon doc …`：基线、批注、任务、状态迁移、批准、证据、关闭、校验、历史、锚点、报告与 .NEMA 导出。人工专属命令要求真实控制台，经管道调用时退出码为 5。
- 新增 MCP 服务器 `ladon mcp-serve`（stdio，13 个工具）：Agent 只读取经传输门禁允许的内容，内容返回前先写入披露记录。
- 外传门禁：`Engine::remote_read_allowed`、`remote_version_allowed` 与 `remote_path_allowed`。`AgentApi` 的读取、列目录与搜索、`ignore-check`、`tag-folder` 以及文档任务的报告与 .NEMA 导出统一经门禁判定；规则不可用时一律拒绝。
- 规则策略：嵌套规则文件名不区分大小写；含 `..` 组件的路径被拒绝；`reload_policy` 丢弃尚未安装的较早后台扫描。
- 其他修复：恢复拒绝经链接到达工作区之外的目标；登录回调忽略无关连接直到带正确 `state` 的回调到达；监视批次先处理规则文件事件，批次等待不再阻塞运行时；内容存储在信任已有对象之前先验证其内容。
- 命令行入口移入库（`entry.rs`），主程序只做一次调用，便于测试。
- 测试：发布构建在内核测试（`cargo test --all-targets`）与图形原型测试全部通过后才产出安装包。本机运行记录见 `docs/04_tests/46_测试执行记录与缺陷.md`。
- 未执行：手工系统测试（ST）、用户验收测试（UAT）、覆盖率门禁，以及依赖真实 NAS、Google Drive 账户与 Hermes 的用例。
- 未包含：`ladon console` 与 Hermes 启动器、方案的计划/应用/恢复、`doc close --comment` 与 `doc evidence add --ref`、文件图标、Agent 关联（A2A）、智能体记忆库、Google Drive 图形界面接入、文档任务页接入真实数据。
- 质量门禁（覆盖率严格高于 90%）尚未通过，本版本为试用构建。

## 0.0.3 — 2026-11-24

- 许可证改为 AGPL-3.0；`reqwest` 使用系统证书库校验 HTTPS 证书。
- 图形界面与内核：根规则文件缺失时拒绝打开工作区、捕获与归档；`LADON_GLOBAL_IGNORE` 设为空字符串、指向不存在或不可读的文件时加载失败。
- 恢复：回滚与放置不再替换恢复期间出现的同名文件；临时、备份与中间文件位于 `.ladon/restore`；恢复后备份无法删除时不再失败，备份残留在该目录中。
- 扫描：单个文件采集失败时继续扫描并执行删除检查，最后汇总报告失败的文件。
- 远程 AI 标签不发送排除内容的副本（按内容判断）；`allow_remote_read` 同样按内容判断。
- 命令行：历史、校验、标签、批注与任务接受 Windows 绝对路径与 `.\`、`./` 形式的相对路径；已删除的受跟踪文件的绝对路径可以查询。
- 监视器：根规则文件按大小写不敏感的名称重新加载；目录事件触发一次全量扫描。
- 删除：无法进入回收站的项目由系统询问是否永久删除，取消则不删除。
- 测试结果：2026-11-24 的运行中，内核库测试 80 项、集成测试 87 项，合计 167 项通过、0 项失败（debug）；图形原型 71 项通过、0 项失败。
- 未执行：手工系统测试（ST）、用户验收测试（UAT）、覆盖率门禁、依赖真实 NAS 与 Google Drive 账户的用例。
- 质量门禁（覆盖率严格高于 90%）尚未运行，本版本为试用构建。

## 0.0.2 — 2026-11-23

- 产品名称统一为 LADON：窗口标题、安装包、快捷方式与安装目录。
- 启动后默认打开“此电脑”页，列出本机存在的驱动器，并显示每个驱动器是否已是工作区；点击驱动器即可打开，未初始化的驱动器需先初始化。
- 驱动器根目录（如 `C:`）可以像文件夹一样打开和初始化；用户主目录本身仍不能作为工作区。
- 图形界面 `ladon-gui.exe` 以 Windows 图形程序方式启动，启动时不再弹出控制台窗口。
- Windows 安装包提供 MSI（`LADON-0.0.2-x64.msi`），按当前用户安装；再次运行已安装的 MSI 可修改、修复或删除。
- 测试结果：该版本原记载的 104 项通过没有执行记录支持，未纳入记录；图形原型模型单元测试 19 项、集成测试 27 项通过（2026-11-23）。
- 未执行：手工系统测试（ST，30 项）、用户验收测试（UAT，5 项），以及依赖真实 NAS、Google Drive、真实账户的用例；MSI 维护界面的交互验收尚未记录。
- 未包含：恢复（restore）的图形入口；图形界面未接入 NAS 与 Google Drive 归档；回收站删除；新建、重命名、复制、移动、排序等文件夹操作；“此电脑”页不显示容量与驱动器类型。
- 质量门禁（覆盖率严格高于 90%）尚未运行，本版本为试用构建。

## 0.0.1 — 2026-11-20

- 内核（Rust crate `ladon-explorer` 0.0.1）：本地扫描与捕获、Turso 版本账本与哈希链、内容寻址存储（CAS）、`.LADONignore` 策略、Agent 文件夹 API 与标签；命令行程序 `ladon.exe`。
- 图形界面 `ladon-gui.exe`（原生 Slint，不经安装向导安装）：打开与初始化工作区、浏览文件夹、记录文件、版本历史、版本差异比较（仅文本文件）；文件夹列表约每 2 秒轮询刷新一次，仅在浏览页显示时进行；Ctrl+B 折叠侧栏；详情面板默认折叠，选中文件时自动展开。
- Windows 安装向导与试用 zip（`packaging/windows`，入口 `Setup.cmd`）：向导只安装命令行程序 `ladon.exe`；zip 随附图形程序 `ladon-gui.exe`（构建时指定 `-GuiBinary`），解压后可直接运行。
- 测试结果：根 crate 的内核测试（`cargo test --release`，执行记录日期 2026-11-20，单次运行日期未记录）104 项通过、0 项失败；其中 `tc404` 在无法创建符号链接与目录联接且未设置 `LADON_REQUIRE_LINK_TESTS` 时不作断言。图形原型（独立 crate `ui-prototype`，执行日期未记录）模型单元测试 18 项、集成测试 26 项通过。
- 未执行：手工系统测试（ST，30 项）与用户验收测试（UAT，5 项）；单元测试 UT-024～029，集成测试 IT-007～014 与 IT-021～030；依赖真实 NAS、Google Drive、真实账户或真实 Windows shell 会话的用例。
- 未包含：恢复（restore）的图形入口及内核恢复安全加固；图形界面未接入 NAS 与 Google Drive 归档（命令行 `archive` 已有 nas、google_drive 两类 provider 代码，真实环境未验证）；回收站删除；新建、重命名、复制、移动、排序等文件夹操作。
- 质量门禁（覆盖率严格高于 90%）尚未运行，本版本为试用构建。

## V1.3 — 2026-11-18

- 保留 V1.2 的 72 功能要件、28 非功能要件、Windows 原生 Shell 菜单桥、Agent API、文档任务和 14 SVG。
- 新增 REQ-073～100，NFR-029～043：Drive 个人/团队存储规则、Vercel 最小控制面、跨终端历史和授权、UI 侧栏真回流、底部状态融合、涌现式建议。
- 新增 `src/storage_rules.rs`、`src/cloud_journal.rs`、`src/ui_layout.rs`、`src/emergence.rs` 及 Rust 单测；已有 Drive Provider 增加 appDataFolder 选择。
- Vercel/Turso 示例新增 Google OIDC 验签、成员空间查询及 7 天密文聊天中继（长期聊天归档仍在用户 Drive/NAS）。
- 增加 SQL 003、Drive 对象协议、V1.3 Agent OpenAPI 新目标接口。
- 新增 6 SVG + PNG、场景总览和自适应/聊天/右键/渐隐的交互 HTML。
- 测试规格扩充至 UT 55 / IT 30 / ST 74；全部执行状态保留 `未执行`。
- 明确未实现和安全边界；本版本为工程设计与源码基线候选。

## V1.2

V1.2 的实现与文档变更参见 `docs/00_guide/02_V1.2变更影响与实施等级.md`。
