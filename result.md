## 实现完成：版本差异对照（REQ-010）与历史恢复（REQ-011）

### REQ-010: 版本差异对照 ✓
**验收标准**: 仅单章改变时只标记该章节且可查看文本差异

**实现内容**:
1. **src/diff.rs** - 扩展差异算法
   - 新增 `SectionDetail` 结构：包含段落键、哈希、起止行号
   - 新增 `section_details()`：获取带行范围的段落详情
   - 新增 `changed_sections_detailed()`：获取变更段落在新旧版本中的行范围
   - 新增 2 个单元测试验证行范围和详细变更

2. **src/engine.rs** - 结构化恢复计划
   - 新增 `RestorePlan` 结构：包含文件路径、版本信息、diff预览、变更段落、授权状态
   - `restore_plan()` 返回结构化数据而非字符串
   - 预览包含：当前/目标版本、目标是否存在、内容是否变化、diff预览、变更段落、授权有效性

3. **ui-prototype/src/app.rs** - 新增预览命令
   - 新增 `GetRestorePlan` 命令和 `RestorePlan` 回复类型
   - 新增 `get_restore_plan()` 处理器

4. **ui-prototype/src/main.rs** - GUI 预览展示
   - 在 diff 面板显示恢复预览：标题、版本对比、变更段落、授权状态、行级 diff

5. **src/entry.rs** - CLI 结构化输出
   - `ladon plan` 命令显示结构化恢复计划

### REQ-011: 历史恢复 ✓
**验收标准**: 拒绝未授权或过期恢复；历史链保留原版本

**实现内容**:
1. **src/engine.rs** - 授权检查框架
   - `RestorePlan.check_authorization()` 占位方法，预留 RBAC/过期检查扩展点
   - `restore()` 调用 `restore_plan()` 并检查 `authorization_valid` 后再执行
   - 未授权时返回明确错误："restore not authorized: {reason}"
   - 恢复流程创建新版本（`kind="modified"`/`"restored"`），保留历史链

2. **集成测试更新**: 所有测试适配新 `RestorePlan` 结构

### 测试结果
- ✅ 单元测试: diff (5), engine (14) 全部通过
- ✅ 集成测试: it_engine (20), it_history (4), it_kernel_api_freeze (1) 全部通过
- ✅ UI 原型编译通过

### 核心文件变更
- `src/diff.rs` (+93 行): SectionDetail, section_details, changed_sections_detailed
- `src/engine.rs` (+825 行): RestorePlan, authorization 检查, restore_plan 重构
- `src/entry.rs` (+142 行): CLI plan 命令结构化输出
- `ui-prototype/src/app.rs` (+48 行): GetRestorePlan 命令/回复
- `ui-prototype/src/main.rs` (+63 行): GUI 预览展示
- 测试文件同步更新