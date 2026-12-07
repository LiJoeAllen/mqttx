# 消息预设交互重设计 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 把发布预设改造成「当前文档」模型：可快速切换、可一键更新、另存为/覆盖有确认、管理框安全编辑，并支持从收到的消息载入发布面板。

**Architecture:** 在 `ConnectionView` 增加 active preset / dirty / picker 状态；新增 `PresetPicker` 实体负责搜索选择器；新增 `SavePresetDialog` 实体负责另存为与覆盖确认；管理框改为可搜索、本地草稿、dirty 保护；消息详情调用 `ConnectionView::use_record_in_publish`。

**Tech Stack:** Rust、GPUI / gpui-kit、serde、chrono、rust-i18n。

**Spec:** `docs/superpowers/specs/2026-12-07-message-preset-redesign-design.md`

## Global Constraints

- 在 master 直接改，不开 worktree。
- `presets.json` 旧数据必须可读；`last_used_at` 用 `#[serde(default)]`。
- 中英词条成对，`i18n::t/tf` 字面量必须都有词条。
- 纯图标按钮保留 tooltip + accessibility label。
- 不新增依赖；使用 `gpui-kit` 已有的 Popover / Button / Input / Dialog。
- 质量闸门：`cargo test -p mqttx-desktop --lib`、`cargo +stable clippy -p mqttx-desktop --all-targets -- -D warnings`、`cargo fmt --all --check`。
- 构建覆盖链接参数：`$env:RUSTFLAGS="-C link-arg=-Wl,--stack,67108864"`。

## Review Focus

- 0 个预设时仍能发现并保存第一个预设。
- dirty 时切换预设/消息载入不会静默丢失修改。
- 重名保存不会静默覆盖，第二次点击才覆盖。
- 管理框新建后取消不会留下空预设，切换行不会丢修改。
- 收到的二进制消息载入发布面板后按 Base64/Hex 能还原。

---

### Task 1: 模型与 App 方法

**Files:**
- Modify: `gpui-app/src/model/publish.rs`
- Modify: `gpui-app/src/ui/app/actions.rs`
- Modify: `gpui-app/src/model/mod.rs`
- Test: `gpui-app/src/model/mod.rs`

**Interfaces:**
- Produces: `PublishPreset.last_used_at: Option<i64>`; `MqttXApp::touch_publish_preset(&mut self, id: &str)`; `MqttXApp::update_publish_preset(&mut self, id: &str, params: PublishParams)`.
- Consumes: existing `save_presets` storage path.

- [ ] 在 `PublishPreset` 增加 `#[serde(default)] pub last_used_at: Option<i64>`；`new` 设为 `None`。
- [ ] 在 `actions.rs` 实现 `touch_publish_preset` 与 `update_publish_preset`，写 `Utc::now().timestamp_millis()` 并 `storage.save_presets`。
- [ ] 更新所有 `PublishPreset` 字面量（包括测试）。
- [ ] 测试：旧 JSON 无 `last_used_at` 可反序列化；roundtrip 保留时间戳。
- [ ] 运行 `cargo test -p mqttx-desktop --lib model`。

### Task 2: 纯函数与测试

**Files:**
- Create: `gpui-app/src/ui/connection_view/presets.rs`
- Modify: `gpui-app/src/ui/connection_view/mod.rs`（`mod presets;`）
- Test: `gpui-app/src/ui/connection_view/presets.rs`

**Interfaces:**
- Produces: `pub(super) fn recent_presets(presets: &[PublishPreset], active: Option<&str>, limit: usize) -> Vec<PublishPreset>`; `pub(super) fn unique_name(base: &str, existing: &[String]) -> String`; `pub(super) fn short_name(name: &str, max_chars: usize) -> String`.
- Consumes: `PublishPreset`.

- [ ] 写失败测试：active 置顶、按 `last_used_at` 降序、不重复、limit 生效；重名追加 ` 2/3`；短名截断带省略号。
- [ ] 实现三个纯函数。
- [ ] 运行对应 `cargo test -p mqttx-desktop --lib presets`。

### Task 3: KvEditor 变更事件

**Files:**
- Modify: `gpui-app/src/ui/widgets/kv_editor.rs`
- Modify: `gpui-app/src/ui/widgets/mod.rs`（如需要导出）
- Test: 现有 widget 测试或新增轻量测试

**Interfaces:**
- Produces: `KvEditorEvent::Change` + `EventEmitter<KvEditorEvent>`；row 输入变化时 emit。
- Consumes: `InputEvent`.

- [ ] 添加 `_subs: Vec<Subscription>`，在 `push` 中订阅 key/value 的 `InputEvent::Change` 并 `cx.emit(KvEditorEvent::Change)`。
- [ ] 运行 `cargo test -p mqttx-desktop --lib`（先确认不破坏变量面板）。

### Task 4: ConnectionView 状态、更新/另存为、chip 条与选择器

**Files:**
- Modify: `gpui-app/src/ui/connection_view/mod.rs`
- Modify: `gpui-app/src/ui/connection_view/publish.rs`
- Modify: `gpui-app/src/ui/connection_view/presets.rs`
- Test: `presets.rs` 纯函数；手动验证

**Interfaces:**
- Consumes: Task 1 app methods、Task 2 helpers、Task 3 event。
- Produces: `ConnectionView { active_preset_id, preset_dirty, preset_picker, preset_picker_open, _preset_subs, _user_props_sub }`; `apply_preset_by_id`、`request_apply_preset`、`update_active_preset`、`commit_save_preset`、`use_record_in_publish`。

- [ ] `ConnectionView::new` 初始化状态并为所有发布字段建立 dirty 订阅；`KvEditor` 重建时重订阅。
- [ ] 实现 `PresetPicker` 实体：搜索、过滤、最近排序、↑↓/Enter/Esc、行徽章、footer 保存/管理。
- [ ] 发布栏：0 预设的有字按钮/空态；≥1 预设的 chip 条（active + 最近 + 更新 + 全部）；Popover 挂载 picker。
- [ ] 实现 apply/update/另存为入口与 dirty 确认。
- [ ] 运行 `cargo test`/`clippy` 增量。

### Task 5: 另存为对话框

**Files:**
- Create: `gpui-app/src/ui/dialogs/save_preset_dialog.rs`（或放在 `presets.rs`）
- Modify: `gpui-app/src/ui/dialogs/mod.rs`
- Modify: `gpui-app/src/ui/connection_view/publish.rs`
- Test: 手动 + 纯函数

**Interfaces:**
- Consumes: `ConnectionView::commit_save_preset`、`preset_name` InputState、preset list snapshot。
- Produces: `open_save_preset_dialog(...)` with summary + collision second-click confirm.

- [ ] 摘要行（主题/负载字节/QoS/Retain/格式），名称预填且唯一。
- [ ] 第一次点保存遇重名只显示 inline 警告，第二次才覆盖。
- [ ] 空名/非法 expiry 拦截。
- [ ] 保存后成为 active。

### Task 6: 管理对话框

**Files:**
- Modify: `gpui-app/src/ui/dialogs/presets_dialog.rs`
- Test: 手动

- [ ] 加搜索框、列表徽章、880px/260px、列表滚动。
- [ ] 新建改本地草稿；复制立即保存；删除仅此处。
- [ ] dirty 订阅 + 切换/关闭确认；禁用标题栏 X 与遮罩关闭。
- [ ] MQTT 5 属性折叠 + 计数 + 提示。
- [ ] 名称重复/空名 inline 错误。

### Task 7: 消息 → 发布

**Files:**
- Modify: `gpui-app/src/ui/connection_view/messages/detail.rs`
- Modify: `gpui-app/src/ui/connection_view/mod.rs`
- Test: 手动

- [ ] 详情头部加「在发布中使用」按钮（tooltip + accessibility）。
- [ ] `use_record_in_publish` 带 topic/payload/qos/retain/v5；JSON/二进制格式判断；dirty 确认；展开发布栏。
- [ ] 载入后 active 清空、toast。

### Task 8: i18n、格式、全量验证

**Files:**
- Modify: `gpui-app/locales/en.yml`
- Modify: `gpui-app/locales/zh-CN.yml`

- [ ] 补齐所有新词条（中英占位符一致）。
- [ ] `cargo fmt --all`
- [ ] `cargo test -p mqttx-desktop --lib`
- [ ] `cargo +stable clippy -p mqttx-desktop --all-targets -- -D warnings`
- [ ] `cargo fmt --all --check`
- [ ] 实机验证清单：0/1/6 预设、dirty 切换、更新、另存为重名、管理框搜索/复制/新建取消/切换保护、消息载入、v3/v5、语言切换。
