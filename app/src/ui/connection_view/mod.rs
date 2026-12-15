//! 单个连接的工作区：订阅列表 + 消息流 + 发布面板 + 日志。
//!
//! - [`subscribe`] 订阅表单/列表的操作与渲染
//! - [`messages`] 顶栏过滤、消息流与日志渲染
//! - [`publish`] 发布表单/预设的操作与渲染
//! - [`vars`] 模板变量面板
//! - [`util`] topic 匹配、格式化等纯函数
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::message_scroller::MessageScrollerState;
use gpui_kit::component::resizable::{ResizableState, h_resizable, resizable_panel};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::select::SelectEvent;
use gpui_kit::component::select::SelectState;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, StyledExt as _,
    WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription as InputSubscription, Window, div, px,
};

use crate::model::{ConnectionConfig, MqttRecord};
use crate::mqtt::MqttEngine;
use crate::ui::app::MqttXApp;
use crate::ui::i18n;
use crate::ui::widgets::{
    KvEditor, KvEditorEvent, OptionDelegate, make_select, refresh_placeholder, refresh_select,
    refresh_textarea_placeholder,
};

mod messages;
pub(crate) mod presets;
mod publish;
mod subscribe;
mod util;
mod vars;
use util::*;

const QOS: [&str; 3] = ["QoS 0", "QoS 1", "QoS 2"];
const PAYLOAD_FORMATS: [&str; 4] = ["Plaintext", "JSON", "Base64", "Hex"];
/// Retain Handling 0/1/2 的下拉文案
fn retain_handling_labels() -> [&'static str; 3] {
    [i18n::t("sub.rh0"), i18n::t("sub.rh1"), i18n::t("sub.rh2")]
}
/// 日志渲染上限，与 app.rs 的 MAX_LOGS 保持一致
const MAX_RENDERED_LOGS: usize = 3000;
/// 订阅色板预设：色相（度）+ 名称
const PRESET_HUES: [(f32, &str); 10] = [
    (0., "color.red"),
    (30., "color.orange"),
    (60., "color.yellow"),
    (120., "color.green"),
    (160., "color.cyan"),
    (200., "color.blue"),
    (240., "color.indigo"),
    (270., "color.purple"),
    (300., "color.magenta"),
    (330., "color.rose"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Panel {
    Messages,
    Logs,
}

/// 消息流方向过滤（与搜索、订阅过滤叠加生效）
#[derive(Clone, Copy, PartialEq, Eq)]
enum DirFilter {
    All,
    Received,
    Published,
}

impl DirFilter {
    /// 返回 i18n 语义 key；Hex/Base64 为语言中性字面量。
    fn label(self) -> &'static str {
        match self {
            Self::All => "common.all",
            Self::Received => "dir.received",
            Self::Published => "dir.published",
        }
    }

    fn index(self) -> usize {
        match self {
            Self::All => 0,
            Self::Received => 1,
            Self::Published => 2,
        }
    }

    fn from_index(i: usize) -> Self {
        match i {
            1 => Self::Received,
            2 => Self::Published,
            _ => Self::All,
        }
    }
}

/// 展开消息详情里的 payload 展示格式。任一时刻只展开一条消息，
/// 视图级单值即可视作「逐消息」选择。
#[derive(Clone, Copy, PartialEq, Eq)]
enum DetailFormat {
    Auto,
    Text,
    Hex,
    Base64,
}

impl DetailFormat {
    /// 返回 i18n 语义 key；Hex/Base64 为语言中性字面量。
    fn label(self) -> &'static str {
        match self {
            Self::Auto => "common.auto",
            Self::Text => "common.text",
            Self::Hex => "Hex",
            Self::Base64 => "Base64",
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Auto => 0,
            Self::Text => 1,
            Self::Hex => 2,
            Self::Base64 => 3,
        }
    }

    fn from_index(i: usize) -> Self {
        match i {
            1 => Self::Text,
            2 => Self::Hex,
            3 => Self::Base64,
            _ => Self::Auto,
        }
    }
}

/// 可见列表的过滤键：变化时才全量重建（增量接收走 `record_matches`）。
#[derive(PartialEq)]
struct VisibleKey {
    query: String,
    dir: DirFilter,
    sub_filter: Option<String>,
}

pub struct ConnectionView {
    conn_id: String,
    app: gpui_kit::WeakEntity<MqttXApp>,
    engine: Arc<MqttEngine>,

    // ── 订阅 ──
    sub_topic: Entity<InputState>,
    sub_qos: Entity<SelectState<OptionDelegate>>,
    sub_alias: Entity<InputState>,
    // v5 高级订阅选项
    sub_identifier: Entity<InputState>,
    sub_no_local: bool,
    sub_rap: bool,
    sub_retain_handling: Entity<SelectState<OptionDelegate>>,
    sub_show_advanced: bool,
    /// 编辑中的旧主题：提交时用旧主题移除原订阅，避免改名过程丢数据
    editing: Option<String>,
    /// 点击订阅项激活的消息过滤主题（再点一次取消）
    sub_filter: Option<String>,
    /// 订阅树：被用户折叠的节点路径（过滤器层级）
    sub_tree_collapsed: std::collections::HashSet<String>,

    // 发布
    pub_topic: Entity<InputState>,
    payload: Entity<TextareaState>,
    pub_qos: Entity<SelectState<OptionDelegate>>,
    payload_format: Entity<SelectState<OptionDelegate>>,
    retain: bool,
    content_type: Entity<InputState>,
    user_props: Entity<KvEditor>,
    msg_expiry: Entity<InputState>,
    response_topic: Entity<InputState>,
    correlation_data: Entity<InputState>,
    show_props: bool,

    // 过滤与面板
    filter: Entity<InputState>,
    panel: Panel,
    /// 当前选中的消息 seq（右侧详情）
    selected: Option<u64>,
    /// 详情面板持有的消息克隆：不随环形缓冲驱逐而消失
    detail_record: Option<MqttRecord>,
    /// 当前 detail_format 归属的消息：切换到另一条消息时据此重置格式，
    /// 同一条内折叠/展开则保留用户选择
    detail_owner: Option<u64>,
    msg_dir: DirFilter,
    detail_format: DetailFormat,
    /// 跟随最新（false = 硬冻结：不追加可见列表，仅累加 paused_incoming）
    paused: bool,
    /// 暂停是否由“选中消息打开详情”自动触发；关闭详情时据此决定是否恢复跟随
    auto_paused: bool,
    /// 未跟随期间到达的新消息数（恢复时清零，工具条展示用）
    paused_incoming: u64,
    /// 订阅面板抽屉收起状态（会话内有效）
    subs_collapsed: bool,
    /// 底部发布栏抽屉收起状态（会话内有效）
    publish_collapsed: bool,
    /// 可见消息列表（旧 → 新，最多 MAX_VISIBLE_MESSAGES 条）
    visible: Rc<RefCell<VecDeque<MqttRecord>>>,
    /// 可见列表对应的过滤键；变化时全量重建
    visible_key: Option<VisibleKey>,
    /// 消息列表虚拟滚动状态（tail follow / 回到最新）
    scroller: Entity<MessageScrollerState>,
    /// 订阅面板 ↔ 工作区的分栏状态
    subs_resize: Entity<ResizableState>,
    /// 消息列表 + 详情的分栏状态（宽度随 ui-state 持久化）
    split_state: Entity<ResizableState>,
    /// 消息流列宽拖动状态（时间/方向/主题/QoS/大小/负载）
    columns_state: Entity<ResizableState>,
    /// 列宽状态变化时重绘视图，让数据行与表头实时同步（拖拽中每帧刷新）
    _columns_obs: InputSubscription,
    /// 右侧详情面板的焦点句柄：点行后把焦点交给详情，Esc 在面板内关闭
    detail_focus: gpui_kit::FocusHandle,
    /// 搜索框输入订阅（变化即取消暂停并重建可见列表）
    _filter_sub: InputSubscription,

    // 预设
    preset_name: Entity<InputState>,
    /// 当前绑定到发布面板的预设 id；None = 草稿未绑定预设
    active_preset_id: Option<String>,
    /// 当前预设被修改、尚未写回
    preset_dirty: bool,
    /// 发布栏选择器实体（首次渲染时创建）
    preset_picker: Option<Entity<presets::PresetPicker>>,
    /// 选择器浮层是否打开
    preset_picker_open: bool,
    /// 发布字段变更订阅：任一字段变化即置 dirty
    _preset_subs: Vec<InputSubscription>,
    /// 用户属性编辑器重建后需要重新订阅
    _user_props_sub: InputSubscription,

    // 发布面板内联变量绑定
    /// 「变量」小节展开状态（仅在提取到占位符时渲染整节）
    show_vars: bool,
    /// 提取到的 `{{key}}` → 值输入框与变更订阅，按提取顺序排列
    var_rows: Vec<(String, Entity<InputState>, InputSubscription)>,
}

impl ConnectionView {
    pub fn new(
        conn_id: String,
        app: gpui_kit::WeakEntity<MqttXApp>,
        engine: std::sync::Arc<MqttEngine>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let sub_topic =
            cx.new(|cx| InputState::new(window, cx).placeholder(i18n::t("sub.topic_placeholder")));
        let sub_qos = make_select(&QOS, 0, window, cx);
        let sub_alias = cx.new(|cx| InputState::new(window, cx).placeholder(i18n::t("sub.alias")));
        let sub_identifier =
            cx.new(|cx| InputState::new(window, cx).placeholder(i18n::t("sub.identifier")));
        let sub_retain_handling = make_select(&retain_handling_labels(), 0, window, cx);
        let pub_topic =
            cx.new(|cx| InputState::new(window, cx).placeholder(i18n::t("pub.topic_placeholder")));
        let payload = cx.new(|cx| {
            TextareaState::new(window, cx).placeholder(i18n::t("pub.payload_placeholder"))
        });
        let pub_qos = make_select(&QOS, 0, window, cx);
        let payload_format = make_select(&PAYLOAD_FORMATS, 0, window, cx);
        let content_type =
            cx.new(|cx| InputState::new(window, cx).placeholder(i18n::t("pub.content_type_ph")));
        let msg_expiry =
            cx.new(|cx| InputState::new(window, cx).placeholder(i18n::t("pub.seconds_hint")));
        let response_topic =
            cx.new(|cx| InputState::new(window, cx).placeholder(i18n::t("pub.response_topic_ph")));
        let correlation_data =
            cx.new(|cx| InputState::new(window, cx).placeholder(i18n::t("pub.correlation_ph")));
        let filter =
            cx.new(|cx| InputState::new(window, cx).placeholder(i18n::t("msg.filter_placeholder")));
        // 搜索框输入变化 → 取消暂停并重建可见列表（Esc 清空走 set_value，
        // 不发 Change，由调用处显式触发 on_filter_changed）
        let _filter_sub = cx.subscribe(&filter, |this, _, ev: &InputEvent, cx| {
            if !matches!(ev, InputEvent::Change) {
                return;
            }
            this.on_filter_changed(cx);
        });
        let user_props = cx.new(|cx| KvEditor::new("pub", &[], false, window, cx));
        let preset_name =
            cx.new(|cx| InputState::new(window, cx).placeholder(i18n::t("pub.preset_name_hint")));
        let scroller = cx.new(|cx| MessageScrollerState::new(0, cx));
        let subs_resize = cx.new(|_| ResizableState::default());
        let split_state = cx.new(|_| ResizableState::default());
        let columns_state = cx.new(|_| ResizableState::default());
        let _columns_obs = cx.observe(&columns_state, |_, _, cx| cx.notify());
        let detail_focus = cx.focus_handle();
        let _user_props_sub = cx.subscribe(&user_props, |this, _, _: &KvEditorEvent, cx| {
            this.mark_preset_dirty(cx);
        });

        let mut this = Self {
            conn_id,
            app,
            engine,
            sub_topic,
            sub_qos,
            sub_alias,
            sub_identifier,
            sub_no_local: false,
            sub_rap: false,
            sub_retain_handling,
            sub_show_advanced: false,
            editing: None,
            sub_filter: None,
            sub_tree_collapsed: std::collections::HashSet::new(),
            pub_topic,
            payload,
            pub_qos,
            payload_format,
            retain: false,
            content_type,
            user_props,
            msg_expiry,
            response_topic,
            correlation_data,
            show_props: false,
            filter,
            panel: Panel::Messages,
            selected: None,
            detail_record: None,
            detail_owner: None,
            msg_dir: DirFilter::All,
            detail_format: DetailFormat::Auto,
            paused: false,
            auto_paused: false,
            paused_incoming: 0,
            subs_collapsed: false,
            publish_collapsed: false,
            visible: Rc::new(RefCell::new(VecDeque::new())),
            visible_key: None,
            scroller,
            subs_resize,
            split_state,
            columns_state,
            _columns_obs,
            detail_focus,
            _filter_sub,
            preset_name,
            active_preset_id: None,
            preset_dirty: false,
            preset_picker: None,
            preset_picker_open: false,
            _preset_subs: Vec::new(),
            _user_props_sub,
            show_vars: true,
            var_rows: Vec::new(),
        };
        let mut preset_subs = Vec::new();
        preset_subs.push(
            cx.subscribe(&this.pub_topic, |this, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.mark_preset_dirty(cx);
                }
            }),
        );
        preset_subs.push(cx.subscribe(&this.payload, |this, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.mark_preset_dirty(cx);
            }
        }));
        for entity in [
            &this.content_type,
            &this.msg_expiry,
            &this.response_topic,
            &this.correlation_data,
        ] {
            preset_subs.push(cx.subscribe(entity, |this, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.mark_preset_dirty(cx);
                }
            }));
        }
        preset_subs.push(cx.subscribe(
            &this.pub_qos,
            |this, _, _: &SelectEvent<OptionDelegate>, cx| this.mark_preset_dirty(cx),
        ));
        preset_subs.push(cx.subscribe(
            &this.payload_format,
            |this, _, _: &SelectEvent<OptionDelegate>, cx| this.mark_preset_dirty(cx),
        ));
        this._preset_subs = preset_subs;
        // 注意：此处不能读取 App——页签创建发生在 MqttXApp 的 update 闭包内，
        // 读取会 panic。初始重建延迟到首次渲染（见 render_messages）。
        this
    }

    fn with_app<R>(&self, cx: &App, f: impl FnOnce(&MqttXApp) -> R) -> Option<R> {
        self.app.upgrade().map(|a| f(a.read(cx)))
    }

    /// 发布字段变化：只有绑定预设时才需要显示 dirty。
    fn mark_preset_dirty(&mut self, cx: &mut Context<Self>) {
        if self.active_preset_id.is_some() && !self.preset_dirty {
            self.preset_dirty = true;
            cx.notify();
        }
    }

    fn config(&self, cx: &App) -> Option<ConnectionConfig> {
        let id = self.conn_id.clone();
        self.with_app(cx, |app| {
            app.connections.iter().find(|c| c.id == id).cloned()
        })
        .flatten()
    }

    fn is_v5(&self, cx: &App) -> bool {
        self.config(cx).map(|c| c.protocol.is_v5()).unwrap_or(true)
    }

    /// 当前是否处于日志面板（引擎日志事件据此决定是否刷新本视图）。
    pub fn shows_logs(&self) -> bool {
        matches!(self.panel, Panel::Logs)
    }

    /// Ctrl+F：把焦点移到消息过滤框（键盘直达过滤入口）。
    pub fn focus_filter(&self, window: &mut Window, cx: &mut App) {
        let handle =
            gpui_kit::component::input::AnyInputState::from(self.filter.clone()).focus_handle(cx);
        window.focus(&handle, cx);
    }
}

impl Render for ConnectionView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let panel = self.panel;
        let workspace = v_flex()
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .child(
                TabBar::new("workspace-tabs")
                    .segmented()
                    .selected_index(if panel == Panel::Messages { 0 } else { 1 })
                    .child(
                        Tab::new()
                            .label(i18n::t("connview.messages"))
                            .selected(panel == Panel::Messages)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.panel = Panel::Messages;
                                cx.notify();
                            })),
                    )
                    .child(
                        Tab::new()
                            .label(i18n::t("connview.logs"))
                            .selected(panel == Panel::Logs)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.panel = Panel::Logs;
                                cx.notify();
                            })),
                    ),
            )
            .child(match panel {
                Panel::Messages => self.render_messages(cx).into_any_element(),
                Panel::Logs => self.render_logs(cx).into_any_element(),
            })
            .into_any_element();
        let body = if self.subs_collapsed {
            h_flex()
                .flex_1()
                .min_h(px(0.))
                // 订阅面板抽屉：收起时只剩窄 rail
                .child(self.render_subs_rail(cx).into_any_element())
                .child(workspace)
                .into_any_element()
        } else {
            let subs_width = self
                .with_app(cx, |app| app.subs_width())
                .unwrap_or(crate::ui::app::SUBS_WIDTH_DEFAULT);
            let subs = self.render_subscriptions(cx).into_any_element();
            let app_weak = self.app.clone();
            div()
                .flex_1()
                .min_h(px(0.))
                .min_w(px(0.))
                .child(
                    h_resizable(SharedString::from(format!("conn-body-{}", self.conn_id)))
                        .with_state(&self.subs_resize)
                        .on_resize(move |state, _, cx| {
                            if let Some(size) = state.read(cx).sizes().first() {
                                let width = size.as_f32();
                                if let Some(app) = app_weak.upgrade() {
                                    app.update(cx, |app, cx| {
                                        app.set_subs_width(width);
                                        cx.notify();
                                    });
                                }
                            }
                        })
                        .child(
                            resizable_panel()
                                .size(px(subs_width))
                                .size_range(
                                    px(crate::ui::app::SUBS_WIDTH_MIN)
                                        ..px(crate::ui::app::SUBS_WIDTH_MAX),
                                )
                                .fixed()
                                .child(subs),
                        )
                        .child(resizable_panel().child(workspace)),
                )
                .into_any_element()
        };
        v_flex()
            .size_full()
            .min_w(px(0.))
            .child(self.render_top_bar(cx))
            .child(self.render_subscribe_bar(cx))
            .child(body)
            .child(if self.publish_collapsed {
                self.render_publish_rail(cx).into_any_element()
            } else {
                self.render_publish_bar(window, cx).into_any_element()
            })
    }
}

impl ConnectionView {
    /// 语言切换后重刷在构造时固化的控件文案：Retain Handling 下拉与各输入框
    /// 占位符。QoS / 负载格式 / 传输方式是语言无关的技术术语，不在此列。
    /// 由 `MqttXApp::save_settings` 调用，切语言不再需要重开页签。
    pub(crate) fn refresh_labels(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        refresh_select(
            &self.sub_retain_handling,
            &retain_handling_labels(),
            window,
            cx,
        );
        refresh_placeholder(
            &self.sub_topic,
            i18n::t("sub.topic_placeholder"),
            window,
            cx,
        );
        refresh_placeholder(&self.sub_alias, i18n::t("sub.alias"), window, cx);
        refresh_placeholder(&self.sub_identifier, i18n::t("sub.identifier"), window, cx);
        refresh_placeholder(
            &self.pub_topic,
            i18n::t("pub.topic_placeholder"),
            window,
            cx,
        );
        refresh_textarea_placeholder(
            &self.payload,
            i18n::t("pub.payload_placeholder"),
            window,
            cx,
        );
        refresh_placeholder(
            &self.content_type,
            i18n::t("pub.content_type_ph"),
            window,
            cx,
        );
        refresh_placeholder(&self.msg_expiry, i18n::t("pub.seconds_hint"), window, cx);
        refresh_placeholder(
            &self.response_topic,
            i18n::t("pub.response_topic_ph"),
            window,
            cx,
        );
        refresh_placeholder(
            &self.correlation_data,
            i18n::t("pub.correlation_ph"),
            window,
            cx,
        );
        refresh_placeholder(&self.filter, i18n::t("msg.filter_placeholder"), window, cx);
        refresh_placeholder(
            &self.preset_name,
            i18n::t("pub.preset_name_hint"),
            window,
            cx,
        );
        cx.notify();
    }
}
