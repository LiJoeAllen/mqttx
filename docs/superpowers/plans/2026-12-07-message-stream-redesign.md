# 消息流重构实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 把消息面板从「顶部最新 + 行内单条展开」重构为「底部跟随的单行列表 + 按需右侧详情」，让高频消息可扫读、可停留、可查单条。

**Architecture:** 列表用 gpui-kit 0.10 的 `MessageScroller`（虚拟列表 + tail follow + 回到最新）承载；可见消息快照在数据/过滤变化时重建，避免每帧扫描环形缓冲。选中一条后在 `h_resizable` 的右栏渲染详情，列表不再因展开而跳动。暂停/跟随统一为一个状态，暂停时冻结快照、消息仍入缓冲。

**Tech Stack:** Rust edition 2024、GPUI 0.3、gpui-kit 0.10（`MessageScroller`、`h_resizable`）、serde、rust-i18n。

**Spec:** `docs/superpowers/specs/2026-12-07-message-stream-redesign-design.md`

## Global Constraints

- 不新增第三方依赖；沿用 GPUI / gpui-kit 0.10。
- 行高固定 28px；详情默认 380px，范围 280–720px；列表最小宽度 360px。
- 可见渲染上限 5000 条；默认消息缓存 2000 条，不改变设置默认值。
- 列表顺序必须是旧 → 新，最新在底部；初始/恢复跟随滚到最底部。
- i18n 中英词条成对新增，占位符一致；所有纯图标按钮保留 tooltip + accessibility_label。
- 不持久化新的 UI 字段；详情宽度只在本标签页会话内保留。
- 不改订阅面板、发布面板、日志面板、导出/清空的数据语义。

## Review Focus

- 高频消息持续到达时仍能贴底跟随，且用户向上滚动后不会被新消息顶走。
- 暂停/选中后消息继续入缓冲，恢复时能看到暂停期间的新消息，不丢条。
- 超长 JSON（>40 行）在列表仍是一行，详情内可滚动查看；非文本负载切 Hex 不失真。
- 过滤命中 0 条、选中消息被过滤/驱逐/清空时，详情自动关闭且不残留悬空选中。
- 窗口变窄且详情打开时，列表不被压到不可用；详情可关闭/拖窄。

---

### Task 1: 单行负载预览

**Files:**
- Modify: `gpui-app/src/model/message.rs`
- Test: `gpui-app/src/model/message.rs`（`preview_tests`）

**Interfaces:**
- Produces: `compute_preview(payload: &str) -> String` 改为始终单行、最多 200 字符；保留非文本提示。
- Consumes: 无。

- [ ] **Step 1: 改写失败测试**

把 `preview_tests` 里的 `preview_json_is_pretty_and_complete_for_typical_payloads` 换成：

```rust
#[test]
fn preview_json_is_single_line() {
    let out = compute_preview(r#"{"type":"heartbeat","data":{"rssi":-52}}"#);
    assert!(!out.contains('\n'), "JSON 预览必须单行: {out}");
    assert!(out.contains("\"rssi\":-52"), "JSON 字段应保留: {out}");
}

#[test]
fn preview_caps_at_200_chars() {
    let out = compute_preview(&"x".repeat(500));
    assert!(out.chars().count() <= 201, "超长负载应截断: {}", out.chars().count());
    assert!(out.ends_with('…'));
}

#[test]
fn preview_flattens_whitespace() {
    assert_eq!(compute_preview("hello\nworld\t!"), "hello world !");
}
```

保留 `preview_non_json_still_flat` 与二进制提示测试；删除断言多行 JSON 的测试。

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p mqttx-desktop --lib model::message::preview_tests`
Expected: FAIL（`preview_json_is_single_line` 因多行 JSON 失败）。

- [ ] **Step 3: 实现单行预览**

在 `message.rs` 中：
- 删除 `PREVIEW_MAX_LINES` 与 `truncate_preview` 的多行逻辑。
- `compute_preview`：JSON 用 `serde_json::to_string`（紧凑）而不是 `to_string_pretty`；所有换行/制表符替换为空格；按字符截断到 200，超出补 `…`；非文本提示保持。
- 更新 `preview` 字段与 `compute_preview` 的文档注释，明确「列表单行预览，详情按需美化」。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p mqttx-desktop --lib model::message::preview_tests`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add gpui-app/src/model/message.rs
git commit -m "feat(messages): 列表预览改为单行截断"
```

---

### Task 2: 可见列表过滤与重建（纯函数）

**Files:**
- Create: `gpui-app/src/ui/connection_view/messages/snapshot.rs`
- Modify: `gpui-app/src/ui/connection_view/messages.rs`（声明 `mod snapshot;`、新增 `MAX_VISIBLE_MESSAGES`）
- Modify: `gpui-app/src/model/message.rs`（新增 `first_seq` / `last_seq`）
- Test: 同上文件内的 `#[cfg(test)]`

**Interfaces:**
- Produces:
  - `pub(super) fn build_visible(ring: &MessageRing, query: &str, dir: DirFilter, sub_filter: Option<&str>, cap: usize) -> Vec<MqttRecord>`
    返回旧→新的匹配记录；超过 `cap` 时只保留最新 `cap` 条。
  - `pub(super) fn record_matches(record: &MqttRecord, query: &str, dir: DirFilter, sub_filter: Option<&str>) -> bool`
    `query` 由调用方保证已小写；增量接收新消息时复用此判断。
  - `MessageRing::first_seq(&self) -> Option<u64>`、`last_seq(&self) -> Option<u64>`
  - `pub(super) const MAX_VISIBLE_MESSAGES: usize = 5000;`（放在 `messages.rs`）
- Consumes: `DirFilter`、`MessageRing`、`MqttRecord`。

- [ ] **Step 1: 写失败测试**

在 `snapshot.rs`：

```rust
#[cfg(test)]
mod tests {
    use super::{build_visible, record_matches};
    use crate::model::{Direction, MessageRing, MqttRecord};
    use std::sync::Arc;

    fn rec(seq: u64, topic: &str, payload: &str, dir: Direction) -> MqttRecord {
        MqttRecord {
            seq,
            connection_id: Arc::from("c"),
            direction: dir,
            topic: Arc::from(topic),
            payload: Arc::from(payload),
            qos: 0,
            retain: false,
            timestamp: seq as i64,
            user_properties: Arc::from(Vec::<(String, String)>::new()),
            content_type: None,
            response_topic: None,
            correlation_data: None,
            message_expiry_interval: None,
            subscription_identifier: None,
            payload_truncated: false,
            raw_bytes: None,
            preview: Arc::from(payload),
        }
    }

    #[test]
    fn keeps_oldest_to_newest_and_caps_latest() {
        let mut ring = MessageRing::new(10);
        for i in 0..6 {
            ring.push(rec(i, "a/b", "x", Direction::Received), 10);
        }
        let records = build_visible(&ring, "", super::super::DirFilter::All, None, 3);
        assert_eq!(records.iter().map(|r| r.seq).collect::<Vec<_>>(), vec![3, 4, 5]);
    }

    #[test]
    fn filters_combine_before_cap() {
        let mut ring = MessageRing::new(10);
        ring.push(rec(1, "a/b", "Hello", Direction::Received), 10);
        ring.push(rec(2, "a/b", "world", Direction::Published), 10);
        ring.push(rec(3, "a/c", "hello", Direction::Received), 10);
        let records =
            build_visible(&ring, "hello", super::super::DirFilter::Received, Some("a/+"), 1);
        assert_eq!(records.iter().map(|r| r.seq).collect::<Vec<_>>(), vec![3]);
    }

    #[test]
    fn record_matches_direction_query_and_subscription() {
        let r = rec(1, "a/c", "Hello", Direction::Received);
        assert!(record_matches(&r, "hello", super::super::DirFilter::Received, Some("a/+")));
        assert!(!record_matches(&r, "hello", super::super::DirFilter::Published, Some("a/+")));
        assert!(!record_matches(&r, "nope", super::super::DirFilter::Received, Some("a/+")));
        assert!(!record_matches(&r, "hello", super::super::DirFilter::Received, Some("b/#")));
    }
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p mqttx-desktop --lib ui::connection_view::messages::snapshot`
Expected: FAIL（模块/函数不存在）。

- [ ] **Step 3: 实现 `snapshot.rs`**

- 在 `messages.rs` 顶部加 `mod snapshot;` 与 `const MAX_VISIBLE_MESSAGES: usize = 5000;`（`messages/` 目录可与 `messages.rs` 共存）。
- `record_matches`：方向、`contains_ignore_case`（topic/payload）、`topic_matches`；`query` 为空直接视为匹配。
- `build_visible`：先计数，再第二遍跳过 `matched.saturating_sub(cap)` 个匹配，按环形缓冲原顺序克隆其余记录；`query` 只小写一次。
- `MessageRing` 增加 `first_seq` / `last_seq`，返回队首/队尾 `seq`。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p mqttx-desktop --lib ui::connection_view::messages::snapshot`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add gpui-app/src/model/message.rs gpui-app/src/ui/connection_view/messages.rs gpui-app/src/ui/connection_view/messages/snapshot.rs
git commit -m "feat(messages): 可见列表过滤与重建纯函数"
```

---

### Task 3: 视图状态、快照缓存与滚动器

**Files:**
- Modify: `gpui-app/src/ui/connection_view/mod.rs`（字段与 `new`）
- Modify: `gpui-app/src/ui/connection_view/messages.rs`（同步/选中/跟随方法）
- Modify: `gpui-app/src/ui/app/events.rs`

**Interfaces:**
- Produces:
  - `ConnectionView::rebuild_visible(&mut self, cx: &mut Context<Self>)`
  - `ConnectionView::on_message(&mut self, cx: &mut Context<Self>)`
  - `ConnectionView::on_filter_changed(&mut self, cx: &mut Context<Self>)`
  - `ConnectionView::select_message(&mut self, seq: u64, cx: &mut Context<Self>)`
  - `ConnectionView::clear_selection(&mut self)`
  - `ConnectionView::set_following(&mut self, on: bool, cx: &mut Context<Self>)`
- Consumes: `snapshot::build_visible/record_matches`、`MAX_VISIBLE_MESSAGES`、`MessageScrollerState`、`ResizableState`。

- [ ] **Step 1: 字段替换**

在 `ConnectionView` 中：
- 删除 `expanded`；保留 `detail_owner` / `detail_format`，新增：
  ```rust
  selected: Option<u64>,
  detail_record: Option<MqttRecord>,
  scroller: Entity<gpui_kit::component::message_scroller::MessageScrollerState>,
  split_state: Entity<gpui_kit::component::resizable::ResizableState>,
  visible: std::rc::Rc<std::cell::RefCell<std::collections::VecDeque<MqttRecord>>>,
  visible_key: Option<VisibleKey>,
  _filter_sub: InputSubscription,
  ```
- 新增私有结构：
  ```rust
  #[derive(PartialEq)]
  struct VisibleKey {
      query: String,
      dir: DirFilter,
      sub_filter: Option<String>,
  }
  ```
- `new` 中创建 `scroller`（`MessageScrollerState::new(0, cx)`）与 `split_state`（`ResizableState::default()`）；订阅 `filter` 的 `InputEvent::Change` 到 `on_filter_changed`，并保存 `_filter_sub`。
- 构造 `Self` 后调用一次 `rebuild_visible(cx)`，并把 `scroller` reset 到初始 `visible.len()`。

- [ ] **Step 2: 实现重建与增量方法**

在 `messages.rs` 的 `impl ConnectionView` 中：
- `rebuild_visible`：读取 `filter.value().to_lowercase()`、`msg_dir`、`sub_filter`；`visible_key` 相同时直接返回。否则调用 `snapshot::build_visible(ring, ..., MAX_VISIBLE_MESSAGES)`，`*visible.borrow_mut() = records.into()`，更新 `visible_key`，并 `scroller.update(cx, |s, cx| s.reset(visible.borrow().len(), cx))`。若 `detail_record` 已存在且 `record_matches` 不再匹配当前过滤 → `clear_selection`。
- `on_message`：先取环形缓冲最后一条记录 `ring.iter().next_back().cloned()`；`paused` 时只 `paused_incoming += 1; cx.notify();` 并返回。否则 `let mut v = visible.borrow_mut();`：
  - 若 `record_matches(record, ...)`：`v.push_back(record.clone())`；若 `v.len() > MAX_VISIBLE_MESSAGES`，`pop_front` 计为 `removed`。
  - 环形驱逐：`while v.front().is_some_and(|r| r.seq < ring.first_seq.unwrap_or(0))` 移除头部并累加 `removed`。
  - 释放 borrow；`removed > 0` → `scroller.splice(0..removed, 0)`；新消息匹配 → `scroller.append(1)`；`cx.notify()`。
- `select_message`：`visible.borrow().iter().find(|r| r.seq == seq).cloned()`，设置 `selected/detail_record=Some(record.clone())/detail_owner/detail_format=Auto`，`paused=true`，`cx.notify()`。选中记录固定，不因后续驱逐清空。
- `clear_selection`：清 `selected/detail_record`，`cx.notify()` 由调用方负责。
- `set_following(true)`：`paused=false; paused_incoming=0; rebuild_visible; scroller.scroll_to_end;`；`false`：`paused=true`。
- `on_filter_changed`：`paused=false; paused_incoming=0; rebuild_visible; scroller.scroll_to_end; cx.notify()`。方向/订阅过滤变更也调用同一方法。

- [ ] **Step 3: 事件泵改为调用 `on_message`**

`gpui-app/src/ui/app/events.rs` 的 `notify_message_view`：

```rust
fn notify_message_view(&self, connection_id: &str, cx: &mut Context<Self>) {
    let Some(view) = self.views.get(connection_id) else { return; };
    view.update(cx, |v, cx| v.on_message(cx));
}
```

删除 `is_paused` / `bump_paused_incoming` 的旧调用路径（字段可暂时保留，供后续任务删除）。

- [ ] **Step 4: 编译检查**

Run: `cargo check -p mqttx-desktop`
Expected: PASS；若 `MessageScrollerState` 未在 `gpui_kit::component` 导出，改用 `gpui_kit::component::message_scroller::MessageScrollerState`。

- [ ] **Step 5: 提交**

```bash
git add gpui-app/src/ui/connection_view/mod.rs gpui-app/src/ui/connection_view/messages.rs gpui-app/src/ui/app/events.rs
git commit -m "refactor(messages): 缓存可见快照并接入虚拟滚动器"
```

---

### Task 4: 列表渲染与单行消息行

**Files:**
- Create: `gpui-app/src/ui/connection_view/messages/list.rs`
- Modify: `gpui-app/src/ui/connection_view/messages.rs`（声明 `mod list;`，`render_messages` 改用 `list::render_list`）

**Interfaces:**
- Produces:
  - `pub(super) const ROW_HEIGHT: Pixels = px(28.);`
  - `pub(super) fn render_list(&self, cx: &mut Context<Self>) -> impl IntoElement`
  - `pub(super) fn render_row(record: &MqttRecord, selected: bool, sub_color: Option<f32>, show_millis: bool, weak: WeakEntity<ConnectionView>) -> impl IntoElement`
- Consumes: `MessageScroller`、`visible`、`scroller`、`snapshot`。

- [ ] **Step 1: 实现列头与行**

`list.rs`：
- 列头固定 28px：`时间 | 方向 | 主题 | Q | 大小 | 负载预览`，列宽与行共用。
- `render_row` 使用 `h_flex().h(px(28.))`，单行不换行；主题按订阅色、左侧 3px 色条；`record.preview` 单行省略；`payload_truncated` 显示小警示标；`accessibility_label` 拼方向/主题/时间/QoS，`on_click` 调用 `weak.update(cx, |this, cx| this.select_message(record.seq, cx))`。
- 大小 = `raw_bytes.len()` 优先，否则 `payload.len()`。

- [ ] **Step 2: 实现 `render_list`**

```rust
let records = self.visible.clone();
let subs = std::rc::Rc::new(/* app subscriptions for conn */);
let weak = cx.entity().downgrade();
let selected = self.selected;
let show_millis = ...;
MessageScroller::new(
    SharedString::from(format!("msg-scroller-{}", self.conn_id)),
    self.scroller.clone(),
    move |ix, _, _| {
        let Some(r) = records.borrow().get(ix).cloned() else {
            return div().h(ROW_HEIGHT).into_any_element();
        };
        render_row(&r, selected == Some(r.seq), pick_subscription_color(&subs, &r.topic), show_millis, weak.clone())
            .into_any_element()
    },
)
.jump_button(true)
.with_jump_button_label(i18n::t("msg.back_to_latest"))
.scrollbar(true)
```

- 列表为空时渲染现有 MailOpen 空状态；`filtering` 判断沿用 `query/sub_filter/dir`。
- 列头在 `MessageScroller` 外，固定不滚动。

- [ ] **Step 3: 接入 `render_messages`**

`messages.rs` 删除旧的 `render_message_row` 与列表循环；`render_messages` 末尾改为：

```rust
.child(list::render_list(self, cx))
```

暂时保留 `render_messages` 里的工具条，详情后续任务接入。

- [ ] **Step 4: 编译检查**

Run: `cargo check -p mqttx-desktop`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add gpui-app/src/ui/connection_view/messages.rs gpui-app/src/ui/connection_view/messages/list.rs
git commit -m "feat(messages): 单行虚拟列表与列头"
```

---

### Task 5: 右侧详情面板

**Files:**
- Create: `gpui-app/src/ui/connection_view/messages/detail.rs`
- Modify: `gpui-app/src/ui/connection_view/messages.rs`（声明 `mod detail;`，删除旧详情代码）

**Interfaces:**
- Produces: `pub(super) fn render_detail(&self, record: &MqttRecord, cx: &mut Context<Self>) -> impl IntoElement`
- Consumes: `format_payload_detail`、`details_copy_text`、`detail_format`、`clear_selection`。

- [ ] **Step 1: 实现详情面板**

`detail.rs`：
- 头部：主题（等宽、省略、tooltip）、复制主题、关闭（`msg.detail_close`）。
- 元信息：方向、QoS、retain、完整时间、大小、订阅色标记。
- 格式 `ButtonGroup`（Auto/Text/Hex/Base64），点击更新 `detail_format`；切换选中消息重置 Auto（在 `select_message` 已做）。
- 负载块：`format_payload_detail`；`max_h` + `overflow_y_scrollbar`，长报文内部滚动。
- 复制负载、复制详情按钮（沿用现有 Notification 文案）。
- v5 属性区：用户属性、Content-Type、Response Topic、Correlation Data、Expiry、Subscription Identifier。
- 空态不渲染（无选中时整个详情栏不出现）。

- [ ] **Step 2: 删除旧行内详情**

删除 `messages.rs` 中 `render_message_row` 内的 `if expanded { ... }` 块与相关 `expanded` 引用；`DetailFormat`/`detail_owner` 保留给详情面板。

- [ ] **Step 3: 编译检查**

Run: `cargo check -p mqttx-desktop`
Expected: PASS。

- [ ] **Step 4: 提交**

```bash
git add gpui-app/src/ui/connection_view/messages.rs gpui-app/src/ui/connection_view/messages/detail.rs
git commit -m "feat(messages): 右侧详情面板"
```

---

### Task 6: 分栏布局与工具条跟随

**Files:**
- Modify: `gpui-app/src/ui/connection_view/messages.rs`（`render_messages`、工具条）
- Modify: `gpui-app/src/ui/connection_view/mod.rs`（`split_state` 已在 Task 3）

**Interfaces:**
- Produces: `render_messages` 在 `selected.is_some()` 时渲染 `h_resizable` 列表 + 详情；工具条 `msg-follow-*` 按钮。
- Consumes: `list::render_list`、`detail::render_detail`、`set_following`。

- [ ] **Step 1: 分栏**

```rust
let list = list::render_list(self, cx).into_any_element();
let body = if let Some(record) = self.detail_record.clone() {
    h_resizable("msg-split")
        .with_state(&self.split_state)
        .child(resizable_panel().size(px(600.)).size_range(px(360.)..px(1200.)).child(list))
        .child(resizable_panel().size(px(380.)).size_range(px(280.)..px(720.))
            .child(detail::render_detail(self, &record, cx)))
        .into_any_element()
} else {
    list
};
```

- [ ] **Step 2: 工具条**

- 删除暂停横幅与旧暂停按钮。
- 把按钮改为「跟随最新」开关：图标 Pause/Play；`following = !self.paused && self.scroller.read(cx).is_following_tail()`；点击：
  - 正在跟随 → `set_following(false)`
  - 否则 → `set_following(true)`
- 暂停时显示 `i18n::tf("msg.paused_count", &[("n", &self.paused_incoming)])`；否则显示计数/统计。
- 删除 `msg.latest_only` 的 300 条逻辑；计数显示 `visible.borrow().len()`，
  达到 `MAX_VISIBLE_MESSAGES` 时显示 `msg.list_truncated`（5000）。
- 保留导出/清空；清空确认回调里调用 `clear_selection` 并 `set_following(true)`。

- [ ] **Step 3: 编译检查**

Run: `cargo check -p mqttx-desktop`
Expected: PASS。

- [ ] **Step 4: 提交**

```bash
git add gpui-app/src/ui/connection_view/messages.rs
git commit -m "feat(messages): 分栏详情与跟随开关"
```

---

### Task 7: 词条、无障碍与 README

**Files:**
- Modify: `gpui-app/locales/zh-CN.yml`、`gpui-app/locales/en.yml`
- Modify: `README.md`
- Test: `gpui-app/src/ui/i18n.rs`（现有覆盖率测试）

**Interfaces:**
- Produces: `msg.back_to_latest`、`msg.paused_count`、`msg.detail_close`、`msg.list_truncated` 等词条。
- Consumes: 无。

- [ ] **Step 1: 添加中英词条**

在 zh-CN / en 各新增（值请按现有语气）：

```yaml
"msg.back_to_latest": "回到最新"
"msg.paused_count": "已暂停 · {n} 条新消息"
"msg.detail_close": "关闭详情"
"msg.list_truncated": "仅显示最近 {n} 条"
```

英文对应 `Back to latest` / `Paused · {n} new` / `Close details` / `Showing latest {n}`。

- [ ] **Step 2: 无障碍**

- 列表行：`accessibility_label` 包含方向、主题、时间、QoS。
- 跟随开关、回到最新、详情关闭：tooltip + accessibility_label。

- [ ] **Step 3: README**

更新功能列表中的「消息流」与「JSON 预览」两条：底部跟随、单行预览、右侧详情、虚拟列表、5000 条上限、JSON 美化仅在详情。

- [ ] **Step 4: 运行词条测试**

Run: `cargo test -p mqttx-desktop --lib ui::i18n`
Expected: PASS（中英齐全、占位符一致、调用点覆盖）。

- [ ] **Step 5: 提交**

```bash
git add gpui-app/locales/zh-CN.yml gpui-app/locales/en.yml README.md
git commit -m "docs(messages): 新消息流词条与说明"
```

---

### Task 8: 验证与收尾

**Files:**
- Modify: 仅在验证发现问题时改动对应文件。

- [ ] **Step 1: 单元测试**

Run: `cargo test -p mqttx-desktop --lib`
Expected: 全部 PASS（既有 49 个 + 新增预览/快照测试）。

- [ ] **Step 2: 格式与 Clippy**

Run: `cargo fmt --all --check`
Expected: 无输出（通过）。

Run: `cargo clippy -p mqttx-desktop --all-targets -- -D warnings`
Expected: 零告警。若本机 nightly 报 `clippy::large_unopt_stack_frames`（CI stable 1.100 无此 lint），改用 `cargo +stable clippy -p mqttx-desktop --all-targets -- -D warnings` 复核。

- [ ] **Step 3: 实机验证**

Run: `$env:RUSTFLAGS="-C link-arg=-Wl,--stack,67108864"; cargo run -p mqttx-desktop`

连接 `broker.emqx.io:1883`，订阅 `test/#`，在发布面板循环发送带 JSON 的负载，逐项确认：

- 高频时列表贴底跟随，不被顶走；
- 向上滚后出现「回到最新」，新消息不改变阅读位置；
- 点一条消息，详情常驻、列表冻结；关闭详情后可用「回到最新」恢复；
- 超长 JSON 在列表一行，详情内滚动；非文本负载 Hex 正确；
- 过滤 0 条、清空、切订阅过滤时详情正确关闭；
- 拖详情分隔条、Esc 关闭详情、窄窗口仍可用。

- [ ] **Step 4: 最终提交**

```bash
git add -A
git status --porcelain
git commit -m "feat(messages): 底部跟随列表与右侧详情"
```

> Windows 上不要用 `git add -A` 兜底；按路径添加，提交前核对 `git status --porcelain`（见 README 提交约定）。本任务如无额外改动，可跳过提交。

---

## Self-Review

- **Spec coverage:** 布局、列表、详情、工具条跟随、i18n/无障碍、性能、验证均有对应任务。
- **Step scan:** 每个任务有独立可验证交付；UI 任务用 `cargo check` + 实机验证，纯函数任务用单元测试。
- **Type consistency:** 快照/重建、`on_message`/`rebuild_visible`/`set_following` 命名在各任务一致；`DetailFormat` 保留原类型。
- **Review Focus:** 高频跟随、暂停、超长负载、过滤/驱逐、窄窗口均有测试或手工验证步骤。审查提出的
  「软/硬跟随、选中固定、过滤取消暂停、增量维护、暂停仍重绘」五个点已写入设计文档。
