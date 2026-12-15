//! 消息区：顶栏过滤/工具条、消息流渲染、单条消息行与日志视图。

use crate::ui::IconName;
use gpui_kit::component::button::{Button, ButtonGroup, ButtonVariant};
use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{Context, IntoElement, SharedString, div, px};

use crate::store::MessageExportFormat;

use crate::model::{
    ConnectionStatus, Direction, LogLevel, MAX_PAYLOAD_RETAIN, MqttRecord, render_will_templates,
};
use crate::ui::widgets::format_time;

use super::*;
use crate::ui::i18n;

/// 可见列表渲染上限：默认缓冲 2000，超限时只保留最新 N 条。
pub(super) const MAX_VISIBLE_MESSAGES: usize = 5000;

/// 重建守卫：过滤键未变时跳过全量重建（输入/渲染热路径），
/// 但恢复跟随、清空等底层数据已变化的场景必须强制重建。
fn should_rebuild(force: bool, current: Option<&VisibleKey>, next: &VisibleKey) -> bool {
    force || current != Some(next)
}

mod detail;
mod list;
mod snapshot;

impl ConnectionView {
    // ── 可见列表 / 跟随 / 选中 ────────────────────────────────────────────────

    /// 全量重建可见列表：仅在过滤变化、暂停恢复、清空、初始打开时调用。
    /// 增量接收走 [`Self::on_message`]，避免高频流下每条消息全量扫描。
    /// `force` 用于过滤键未变但底层消息已变化的场景（恢复跟随 / 清空）。
    pub(super) fn rebuild_visible(&mut self, force: bool, cx: &mut Context<Self>) {
        let query = self.filter.read(cx).value().to_lowercase();
        let key = VisibleKey {
            query: query.clone(),
            dir: self.msg_dir,
            sub_filter: self.sub_filter.clone(),
        };
        if !should_rebuild(force, self.visible_key.as_ref(), &key) {
            return;
        }
        self.visible_key = Some(key);
        let conn = self.conn_id.clone();
        let records = self
            .with_app(cx, |app| {
                app.messages
                    .get(conn.as_str())
                    .map_or_else(Vec::new, |ring| {
                        snapshot::build_visible(
                            ring,
                            &query,
                            self.msg_dir,
                            self.sub_filter.as_deref(),
                            MAX_VISIBLE_MESSAGES,
                        )
                    })
            })
            .unwrap_or_default();
        let len = records.len();
        *self.visible.borrow_mut() = records.into();
        self.scroller.update(cx, |s, cx| s.reset(len, cx));
        // 选中记录被过滤排除时清除；被环形缓冲驱逐不算（详情持有克隆）
        if let Some(record) = &self.detail_record
            && !snapshot::record_matches(record, &query, self.msg_dir, self.sub_filter.as_deref())
        {
            self.clear_selection();
        }
    }

    /// 新消息到达：未跟随时增量追加/驱逐；硬冻结时只累加计数并重绘工具条。
    /// `last` / `first_seq` 由事件泵传入（本视图不能在 App update 内读 App）。
    pub(crate) fn on_message(
        &mut self,
        last: Option<MqttRecord>,
        first_seq: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        if self.paused {
            self.paused_incoming += 1;
            cx.notify();
            return;
        }
        let query = self.filter.read(cx).value().to_lowercase();
        let dir = self.msg_dir;
        let sub_filter = self.sub_filter.clone();
        let mut removed = 0usize;
        let mut appended = false;
        if let Some(record) = last {
            let mut v = self.visible.borrow_mut();
            if snapshot::record_matches(&record, &query, dir, sub_filter.as_deref()) {
                v.push_back(record);
                appended = true;
                if v.len() > MAX_VISIBLE_MESSAGES {
                    v.pop_front();
                    removed += 1;
                }
            }
            // 环形缓冲驱逐：把可见列表头部已被淘汰的记录同步移除
            let cutoff = first_seq.unwrap_or(u64::MAX);
            while v.front().is_some_and(|r| r.seq < cutoff) {
                v.pop_front();
                removed += 1;
            }
        }
        if removed > 0 || appended {
            self.scroller.update(cx, |s, cx| {
                if removed > 0 {
                    s.splice(0..removed, 0, cx);
                }
                if appended {
                    s.append(1, cx);
                }
            });
            cx.notify();
        }
    }

    /// 选中一条消息：详情持有克隆并硬冻结列表，避免选中行被顶走。
    pub(super) fn select_message(&mut self, seq: u64, cx: &mut Context<Self>) {
        let record = self.visible.borrow().iter().find(|r| r.seq == seq).cloned();
        let Some(record) = record else {
            return;
        };
        self.selected = Some(seq);
        self.detail_record = Some(record);
        self.detail_owner = Some(seq);
        self.detail_format = DetailFormat::Auto;
        // 只有“本来在跟随”时才算自动暂停：用户手动暂停后选中消息，
        // 关闭详情不应擅自恢复实时流
        self.auto_paused = !self.paused;
        self.paused = true;
        cx.notify();
    }

    /// 清除选中并收起详情（不改变跟随状态，由调用方决定是否恢复）。
    pub(super) fn clear_selection(&mut self) {
        self.selected = None;
        self.detail_record = None;
    }

    /// 关闭详情面板：如果暂停是选中消息触发的，恢复跟随并滚到最新。
    /// 用户手动按下的暂停不在此列，保持冻结。
    pub(super) fn close_detail(&mut self, cx: &mut Context<Self>) {
        self.clear_selection();
        if self.auto_paused {
            self.auto_paused = false;
            self.set_following(true, cx);
        }
    }

    /// 切换「跟随最新」：开启恢复实时并滚到最新；关闭进入硬冻结。
    pub(super) fn set_following(&mut self, on: bool, cx: &mut Context<Self>) {
        if on {
            self.paused = false;
            self.auto_paused = false;
            self.paused_incoming = 0;
            // 强制重建：冻结期间到达的消息只进了环形缓冲，没有追加进可见列表
            self.rebuild_visible(true, cx);
            self.scroller.update(cx, |s, cx| s.scroll_to_end(cx));
        } else {
            self.paused = true;
            self.auto_paused = false;
        }
        cx.notify();
    }

    /// 过滤变化（搜索输入 / 方向 / 订阅过滤）：取消暂停并回到最新。
    pub(super) fn on_filter_changed(&mut self, cx: &mut Context<Self>) {
        self.paused = false;
        self.auto_paused = false;
        self.paused_incoming = 0;
        // 过滤键变化时 rebuild 自身会重建；键未变时保留增量列表即可
        self.rebuild_visible(false, cx);
        self.scroller.update(cx, |s, cx| s.scroll_to_end(cx));
        cx.notify();
    }

    pub(super) fn render_top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let id = self.conn_id.clone();
        let (name, status, is_v5, error) = self
            .with_app(cx, |app| {
                let cfg = app.connections.iter().find(|c| c.id == id);
                (
                    cfg.map(|c| c.name.clone()).unwrap_or_else(|| id.clone()),
                    app.statuses
                        .get(&id)
                        .copied()
                        .unwrap_or(ConnectionStatus::Disconnected),
                    cfg.map(|c| c.protocol.is_v5()).unwrap_or(true),
                    app.errors.get(&id).cloned(),
                )
            })
            .unwrap_or((id.clone(), ConnectionStatus::Disconnected, true, None));
        let connected = matches!(status, ConnectionStatus::Connected);
        let connecting = matches!(status, ConnectionStatus::Connecting);
        let _ = is_v5;

        let status_text = i18n::t(status.label());
        let status_tone = match status {
            ConnectionStatus::Connected => cx.theme().success,
            ConnectionStatus::Connecting => cx.theme().warning,
            ConnectionStatus::Error => cx.theme().danger,
            ConnectionStatus::Disconnected => cx.theme().muted_foreground,
        };
        // Error 状态把失败原因展示出来，避免只有「错误」二字无从排查：
        // 文案经归因化给出可操作提示；原始错误串保留在连接按钮的 tooltip 里供排查
        let error_display = error
            .as_ref()
            .map(|raw| match crate::mqtt::error_hint(raw) {
                Some(key) => i18n::t(key).to_string(),
                None => raw.clone(),
            });
        let error_hint = matches!(status, ConnectionStatus::Error)
            .then_some(error_display.clone())
            .flatten();

        h_flex()
            .w_full()
            .items_center()
            .gap_2()
            .px_3()
            .h_12()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(div().size(px(8.)).rounded_full().bg(status_tone))
            .child(div().text_sm().font_semibold().child(name))
            .child(
                h_flex()
                    .items_center()
                    .gap_1()
                    .px_1p5()
                    .py_0p5()
                    .rounded_md()
                    .bg(status_tone.alpha(0.12))
                    .child(div().size(px(5.)).rounded_full().bg(status_tone))
                    .child(div().text_xs().text_color(status_tone).child(status_text)),
            )
            // Error 副文本展示失败原因（截断避免挤掉按钮）
            .when_some(error_hint.clone(), |h, e| {
                h.child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(e),
                )
            })
            .when(error_hint.is_none(), |h| h.child(div().flex_1()))
            .child(
                Button::new(SharedString::from(format!("conn-toggle-{}", self.conn_id)))
                    .icon(if connected {
                        IconName::Square
                    } else {
                        IconName::PlugZap
                    })
                    .label(if connected {
                        i18n::t("sidebar.disconnect")
                    } else if connecting {
                        i18n::t("status.connecting")
                    } else {
                        i18n::t("sidebar.connect")
                    })
                    .when(connected, |b| b.danger().ghost())
                    .when(!connected, |b| b.primary().ghost())
                    // Connecting 期间禁用，避免重复点击重启连接流程
                    .disabled(connecting)
                    .small()
                    .when_some(error.clone(), |b, e| b.tooltip(e))
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        // Connecting 期间（按钮禁用之外再兜一层）不响应，防止重复 connect 重启流程
                        let connecting = this
                            .with_app(cx, |app| {
                                app.statuses.get(&this.conn_id)
                                    == Some(&ConnectionStatus::Connecting)
                            })
                            .unwrap_or(false);
                        if connecting {
                            return;
                        }
                        let cfg = this.config(cx);
                        if let Some(mut cfg) = cfg {
                            if this.engine.is_connected(&cfg.id) {
                                this.engine.close(&cfg.id, true);
                            } else {
                                // 遗嘱 {{变量}} 在每次连接时按当前全局变量求值
                                let vars = this
                                    .with_app(cx, |app| app.variables.clone())
                                    .unwrap_or_default();
                                render_will_templates(&mut cfg, &vars);
                                this.engine.connect(cfg);
                            }
                        }
                    })),
            )
    }

    pub(super) fn render_messages(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        // 初始重建：页签创建发生在 MqttXApp update 内，不能在 new 里读 App，
        // 这里补一次（visible_key 为 None 即尚未构建过）。
        if self.visible_key.is_none() {
            self.rebuild_visible(false, cx);
            let len = self.visible.borrow().len();
            self.scroller.update(cx, |s, cx| s.reset(len, cx));
        }
        let conn = self.conn_id.clone();
        let dir = self.msg_dir;
        let total = self
            .with_app(cx, |app| {
                app.messages.get(conn.as_str()).map_or(0, |m| m.len())
            })
            .unwrap_or(0);
        let matched_total = self.visible.borrow().len();
        let list = list::render_list(self, cx).into_any_element();
        // 选中消息时右侧展开详情；未选中时列表占满宽度
        let body = if let Some(record) = self.detail_record.clone() {
            // 分栏必须放在有确定宽度的容器里：直接作为 flex 子项时，
            // 面板组的 size_full 会被初始宽度撑满，详情面板右侧的按钮会被挤出窗口。
            // 两侧都保持可收缩：窄窗口下按比例收敛，不会把详情挤出右边界；
            // 用户拖出的详情宽度随 ui-state 持久化，下次打开沿用。
            let detail_width = self
                .with_app(cx, |app| app.detail_width())
                .unwrap_or(crate::ui::app::DETAIL_WIDTH_DEFAULT);
            let app_weak = self.app.clone();
            div()
                .flex_1()
                .w_full()
                .min_w(px(0.))
                .h_full()
                .child(
                    h_resizable(SharedString::from(format!("msg-split-{}", self.conn_id)))
                        .with_state(&self.split_state)
                        .on_resize(move |state, _, cx| {
                            if let Some(size) = state.read(cx).sizes().get(1) {
                                let width = size.as_f32();
                                if let Some(app) = app_weak.upgrade() {
                                    app.update(cx, |app, cx| {
                                        app.set_detail_width(width);
                                        cx.notify();
                                    });
                                }
                            }
                        })
                        .child(
                            resizable_panel()
                                .size(px(480.))
                                .size_range(px(240.)..px(1200.))
                                .child(list),
                        )
                        .child(
                            resizable_panel()
                                .size(px(detail_width))
                                .size_range(
                                    px(crate::ui::app::DETAIL_WIDTH_MIN)
                                        ..px(crate::ui::app::DETAIL_WIDTH_MAX),
                                )
                                .child(detail::render_detail(self, &record, cx)),
                        ),
                )
                .into_any_element()
        } else {
            list
        };

        // 收发统计（累计条数 + 最近 5 秒速率）；尚无消息时整段隐藏
        let stats_line = self
            .with_app(cx, |app| {
                let s = app.msg_stats.get(conn.as_str())?;
                if s.rx_total + s.tx_total == 0 {
                    return None;
                }
                let rate = s.rate_per_sec(chrono::Local::now().timestamp_millis());
                Some(i18n::tf(
                    "msg.stats",
                    &[("rx", &s.rx_total), ("tx", &s.tx_total), ("rate", &rate)],
                ))
            })
            .flatten();

        // 方向过滤 seg
        let dir_group = ButtonGroup::new(SharedString::from(format!("msg-dir-{}", self.conn_id)))
            .compact()
            .children(
                [DirFilter::All, DirFilter::Received, DirFilter::Published]
                    .into_iter()
                    .map(|d| {
                        Button::new(SharedString::from(format!(
                            "msg-dir-btn-{}-{}",
                            self.conn_id,
                            d.index()
                        )))
                        .label(i18n::t(d.label()))
                        .small()
                        .selected(d == dir)
                    }),
            )
            .on_click(cx.listener(|this, ixs: &Vec<usize>, _, cx| {
                if let Some(&i) = ixs.first() {
                    this.msg_dir = DirFilter::from_index(i);
                    // 方向过滤变化：取消暂停并按新条件重建列表
                    this.on_filter_changed(cx);
                }
            }));

        // 订阅过滤 chip（点击订阅项激活）
        let filter_chip = self.sub_filter.clone().map(|topic| {
            h_flex()
                .gap_1()
                .items_center()
                .px_1p5()
                .py_0p5()
                .rounded_md()
                .bg(cx.theme().secondary)
                .max_w(px(180.))
                .child(
                    gpui_kit::component::Icon::new(IconName::ListFilter)
                        .xsmall()
                        .text_color(cx.theme().muted_foreground),
                )
                .child(
                    div()
                        .text_xs()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(topic),
                )
                .child(
                    Button::new(SharedString::from(format!(
                        "msg-filter-clear-{}",
                        self.conn_id
                    )))
                    .icon(IconName::Close)
                    .ghost()
                    .xsmall()
                    .tooltip(i18n::t("msg.clear_sub_filter"))
                    .accessibility_label(i18n::t("msg.clear_sub_filter"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.sub_filter = None;
                        this.on_filter_changed(cx);
                    })),
                )
        });

        v_flex()
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .bg(cx.theme().background)
            .child(
                h_flex()
                    .h_11()
                    .px_3()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(dir_group)
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "msg-filter-wrap-{}",
                                self.conn_id
                            )))
                            .flex_1()
                            .min_w(px(0.))
                            // Esc 清空过滤词：高频调试时比全选删除顺手
                            .on_key_down(cx.listener(
                                |this, ev: &gpui_kit::KeyDownEvent, window, cx| {
                                    if ev.keystroke.key == "escape" {
                                        cx.stop_propagation();
                                        this.filter.update(cx, |s, cx| s.set_value("", window, cx));
                                        // set_value 不发 Change 事件，必须显式重建
                                        this.on_filter_changed(cx);
                                    }
                                },
                            ))
                            .child(
                                Input::new(&self.filter).small().prefix(
                                    gpui_kit::component::Icon::new(IconName::Search).small(),
                                ),
                            ),
                    )
                    .children(filter_chip)
                    .child(
                        div()
                            .text_xs()
                            .px_1p5()
                            .text_color(cx.theme().muted_foreground)
                            // 计数显示当前可见条数（受 MAX_VISIBLE_MESSAGES 截断）
                            .child(i18n::tf("msg.count", &[("n", &matched_total)])),
                    )
                    .when(self.paused, |h| {
                        h.child(
                            div()
                                .text_xs()
                                .px_1p5()
                                .text_color(cx.theme().warning)
                                .child(i18n::tf(
                                    "msg.paused_count",
                                    &[("n", &self.paused_incoming)],
                                )),
                        )
                    })
                    // 收发统计：累计条数 + 最近 5 秒速率（无消息时隐藏）
                    .when_some(stats_line, |h, line| {
                        h.child(
                            div()
                                .text_xs()
                                .px_1p5()
                                .text_color(cx.theme().muted_foreground)
                                .child(line),
                        )
                    })
                    .when(matched_total >= MAX_VISIBLE_MESSAGES, |h| {
                        h.child(
                            div()
                                .text_xs()
                                .px_1p5()
                                .text_color(cx.theme().muted_foreground)
                                .child(i18n::tf(
                                    "msg.list_truncated",
                                    &[("n", &MAX_VISIBLE_MESSAGES)],
                                )),
                        )
                    })
                    .child({
                        // 导出当前过滤后的消息：JSON 结构化留存 / CSV 表格分析。
                        // 导出走全量过滤命中，不受可见列表上限约束
                        let view_weak = cx.weak_entity();
                        let export_disabled = total == 0;
                        Button::new(SharedString::from(format!("msg-export-{}", self.conn_id)))
                            .icon(IconName::Download)
                            .ghost()
                            .small()
                            .disabled(export_disabled)
                            .tooltip(i18n::t("msg.export_tooltip"))
                            .accessibility_label(i18n::t("msg.export_tooltip"))
                            .dropdown_menu(move |menu, _, _| {
                                let mut m = menu;
                                for (fmt, label) in [
                                    (MessageExportFormat::Json, i18n::t("msg.export_json")),
                                    (MessageExportFormat::Csv, i18n::t("msg.export_csv")),
                                ] {
                                    let vw = view_weak.clone();
                                    m = m.item(PopupMenuItem::new(label).on_click(
                                        move |_, window, cx| {
                                            vw.update(cx, |v, cx| {
                                                let records = v.collect_export_records(cx);
                                                if let Some(app) = v.app.upgrade() {
                                                    app.update(cx, |app, cx| {
                                                        app.export_messages(
                                                            records, fmt, window, cx,
                                                        )
                                                    });
                                                }
                                            })
                                            .ok();
                                        },
                                    ));
                                }
                                m
                            })
                    })
                    .child({
                        // 跟随最新：跟随中暂停进入硬冻结；未跟随（含向上滚动）
                        // 恢复实时并滚到最新
                        let following = !self.paused && self.scroller.read(cx).is_following_tail();
                        Button::new(SharedString::from(format!("msg-follow-{}", self.conn_id)))
                            .icon(if following {
                                IconName::Pause
                            } else {
                                IconName::Play
                            })
                            .ghost()
                            .small()
                            .when(!following, |b| b.selected(true))
                            .tooltip(if following {
                                i18n::t("msg.pause_tooltip")
                            } else {
                                i18n::t("msg.resume_tooltip")
                            })
                            .accessibility_label(if following {
                                i18n::t("common.pause")
                            } else {
                                i18n::t("common.resume")
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                let following =
                                    !this.paused && this.scroller.read(cx).is_following_tail();
                                this.set_following(!following, cx);
                            }))
                    })
                    .child({
                        let weak = cx.weak_entity();
                        let clear_id = self.conn_id.clone();
                        // 清空针对连接的全部消息（非过滤结果）：
                        // 禁用与否依据总数，过滤命中 0 条不应禁用
                        let empty = total == 0;
                        Button::new(SharedString::from(format!("msg-clear-{}", self.conn_id)))
                            .icon(IconName::Eraser)
                            .ghost()
                            .small()
                            .disabled(empty)
                            .tooltip(i18n::t("msg.clear_tooltip"))
                            .accessibility_label(i18n::t("msg.clear_tooltip"))
                            .on_click(move |_, window, cx| {
                                // 清空不可撤销，先弹二次确认
                                let weak = weak.clone();
                                let clear_id = clear_id.clone();
                                window.open_alert_dialog(cx, move |alert, _, _| {
                                    let weak = weak.clone();
                                    let clear_id = clear_id.clone();
                                    alert
                                        .centered()
                                        .title(i18n::t("msg.clear_title"))
                                        .description(i18n::t("msg.clear_confirm"))
                                        .button_props(
                                            DialogButtonProps::default()
                                                .show_cancel(true)
                                                .cancel_text(i18n::t("common.cancel"))
                                                .ok_text(i18n::t("common.clear"))
                                                .ok_variant(ButtonVariant::Danger),
                                        )
                                        .on_ok(move |_, _, cx| {
                                            weak.update(cx, |view, cx| {
                                                view.clear_selection();
                                                view.detail_owner = None;
                                                view.detail_format = DetailFormat::Auto;
                                                if let Some(app) = view.app.upgrade() {
                                                    app.update(cx, |app, cx| {
                                                        app.clear_messages(&clear_id);
                                                        cx.notify();
                                                    });
                                                }
                                                // 清空后恢复跟随：直接显示最新
                                                view.set_following(true, cx);
                                            })
                                            .ok();
                                            true
                                        })
                                });
                            })
                    }),
            )
            .child(body)
    }

    /// 收集当前过滤条件命中的全部消息（导出用）。
    /// 与 render_messages 的过滤规则保持一致，但不受可见列表上限约束。
    pub(super) fn collect_export_records(&self, cx: &App) -> Vec<MqttRecord> {
        let query = self.filter.read(cx).value().to_lowercase();
        let conn = self.conn_id.clone();
        let dir = self.msg_dir;
        let sub_filter = self.sub_filter.clone();
        self.with_app(cx, |app| {
            let Some(m) = app.messages.get(conn.as_str()) else {
                return Vec::new();
            };
            m.iter()
                .rev()
                .filter(|r| {
                    let dir_ok = match dir {
                        DirFilter::All => true,
                        DirFilter::Received => r.direction == Direction::Received,
                        DirFilter::Published => r.direction == Direction::Published,
                    };
                    let query_ok = query.is_empty()
                        || contains_ignore_case(&r.topic, &query)
                        || contains_ignore_case(&r.payload, &query);
                    let sub_ok = sub_filter
                        .as_deref()
                        .is_none_or(|f| topic_matches(f, &r.topic));
                    dir_ok && query_ok && sub_ok
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default()
    }

    pub(super) fn render_logs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let conn = self.conn_id.clone();
        let show_millis = self
            .with_app(cx, |app| app.settings.show_millis)
            .unwrap_or(true);
        let logs: Vec<_> = self
            .with_app(cx, |app| {
                app.logs
                    .iter()
                    .rev()
                    .filter(|l| l.connection_id == conn)
                    // 与 app.rs 的 MAX_LOGS=3000 对齐，避免渲染截断早于存储上限
                    .take(MAX_RENDERED_LOGS)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        let mut body = v_flex().flex_1().overflow_y_scrollbar().p_2().gap_0p5();
        if logs.is_empty() {
            body = body.child(
                v_flex()
                    .p_4()
                    .gap_2()
                    .items_center()
                    .child(
                        gpui_kit::component::Icon::new(IconName::ScrollText)
                            .text_color(cx.theme().muted_foreground),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(i18n::t("msg.no_logs")),
                    ),
            );
        }
        let log_hover = cx.theme().muted;
        for l in logs {
            let color = match l.level {
                LogLevel::Error => cx.theme().danger,
                LogLevel::Warn => cx.theme().warning,
                LogLevel::Debug => cx.theme().muted_foreground,
                LogLevel::Info => cx.theme().foreground,
            };
            body = body.child(
                h_flex()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .hover(move |this| this.bg(log_hover))
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(format_time(l.timestamp, show_millis)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .w_10()
                            .text_color(color)
                            .child(l.level.label()),
                    )
                    .child(
                        div()
                            .text_sm()
                            .flex_1()
                            .min_w(px(0.))
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(format!("[{}] {}", l.event, l.message)),
                    ),
            );
        }
        v_flex()
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .bg(cx.theme().background)
            .child(
                h_flex()
                    .h_11()
                    .px_3()
                    .items_center()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .child(i18n::t("msg.log_title")),
                    ),
            )
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(query: &str, dir: DirFilter) -> VisibleKey {
        VisibleKey {
            query: query.to_string(),
            dir,
            sub_filter: None,
        }
    }

    #[test]
    fn rebuild_guard_skips_same_key_but_force_always_rebuilds() {
        let k = key("locker", DirFilter::All);
        assert!(
            !should_rebuild(false, Some(&k), &k),
            "过滤键未变时不应全量重建"
        );
        assert!(
            should_rebuild(true, Some(&k), &k),
            "恢复跟随/清空必须绕过过滤键守卫"
        );
        assert!(should_rebuild(false, None, &k), "首次打开必须重建");
        assert!(
            should_rebuild(false, Some(&k), &key("locker", DirFilter::Received)),
            "方向过滤变化必须重建"
        );
        assert!(
            should_rebuild(false, Some(&k), &key("other", DirFilter::All)),
            "搜索词变化必须重建"
        );
    }
}
