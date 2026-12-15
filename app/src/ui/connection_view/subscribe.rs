//! 订阅：表单操作、订阅列表渲染与主题配色。

use crate::ui::IconName;
use gpui_kit::component::IndexPath;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{h_flex, notification::Notification, v_flex};
use gpui_kit::{Context, IntoElement, SharedString, Window, component::tooltip::Tooltip, div, px};

use crate::model::{SubscribeOptions, Subscription, TopicTreeNode, most_specific_subscription};
use crate::ui::widgets::{field, named_select};

use super::*;
use crate::ui::i18n;

/// 订阅树每个节点最多展开的下级行数，其余用计数提示。
const MAX_CHILD_ROWS: usize = 200;
/// 订阅树的总行数上限，防止洪峰把面板撑爆。
const MAX_TREE_ROWS: usize = 2000;

impl ConnectionView {
    /// 订阅面板收起后的窄 rail：抽屉把手。
    pub(super) fn render_subs_rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .w(px(32.))
            .h_full()
            .flex_shrink_0()
            .items_center()
            .pt_2()
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().sidebar_foreground)
            .border_r_1()
            .border_color(cx.theme().border)
            .child(
                Button::new("subs-rail-expand")
                    .icon(IconName::PanelLeftOpen)
                    .ghost()
                    .small()
                    .tooltip(i18n::t("sub.expand"))
                    .accessibility_label(i18n::t("sub.expand"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.subs_collapsed = false;
                        cx.notify();
                    })),
            )
    }

    /// 订阅按 (连接, 主题) 唯一：先摘掉旧条目再走 `add_subscription`，
    /// 借它入列 + `save_subscriptions` 落盘的逻辑完成 upsert（storage 字段是私有的）。
    /// 落盘顺序以 add 时为准，入列后移回原位以保持界面顺序稳定。
    fn upsert_subscription(&self, sub: Subscription, cx: &mut Context<Self>) {
        let Some(app_entity) = self.app.upgrade() else {
            return;
        };
        app_entity.update(cx, |app, cx| {
            let slot = app
                .subscriptions
                .iter()
                .position(|s| s.connection_id == sub.connection_id && s.topic == sub.topic);
            app.subscriptions
                .retain(|s| !(s.connection_id == sub.connection_id && s.topic == sub.topic));
            let new_id = sub.id.clone();
            app.add_subscription(sub);
            if let Some(pos) = slot
                && let Some(from) = app.subscriptions.iter().position(|s| s.id == new_id)
            {
                let moved = app.subscriptions.remove(from);
                app.subscriptions
                    .insert(pos.min(app.subscriptions.len()), moved);
            }
            cx.notify();
        });
        cx.notify();
    }

    fn set_subscription_color(&mut self, sub_id: &str, hue: Option<f32>, cx: &mut Context<Self>) {
        let sub = self
            .with_app(cx, |app| {
                app.subscriptions.iter().find(|s| s.id == sub_id).cloned()
            })
            .flatten();
        if let Some(mut sub) = sub {
            sub.color = hue;
            self.upsert_subscription(sub, cx);
        }
    }

    /// 启停订阅：置灰/恢复行显示，并在已连接时对引擎退订/重订。
    fn toggle_subscription_enabled(&mut self, sub_id: &str, cx: &mut Context<Self>) {
        let Some(mut sub) = self
            .with_app(cx, |app| {
                app.subscriptions.iter().find(|s| s.id == sub_id).cloned()
            })
            .flatten()
        else {
            return;
        };
        sub.enabled = !sub.enabled;
        let enabled = sub.enabled;
        let topic = sub.topic.clone();
        let conn = self.conn_id.clone();
        // 停用的订阅不再参与消息过滤：指向它的过滤（精确主题、通配符下的
        // 实际主题过滤）一并清掉；若还有其它启用订阅覆盖同一过滤则保留
        let filter_cleared = !enabled
            && self.sub_filter.as_deref().is_some_and(|f| {
                let owned = f == topic
                    || (!f.contains('+')
                        && !f.contains('#')
                        && super::util::topic_matches(&topic, f));
                owned
                    && self
                        .with_app(cx, |app| {
                            !app.subscriptions.iter().any(|s| {
                                s.connection_id == conn
                                    && s.enabled
                                    && s.id != sub_id
                                    && super::util::topic_matches(&s.topic, f)
                            })
                        })
                        .unwrap_or(true)
            });
        if filter_cleared {
            self.sub_filter = None;
        }
        self.upsert_subscription(sub.clone(), cx);
        if self.engine.is_connected(&conn) {
            if enabled {
                self.engine
                    .subscribe_with_options(conn, sub.clone(), SubscribeOptions::from(&sub));
            } else {
                self.engine.unsubscribe(conn, topic);
            }
        }
        if filter_cleared {
            self.on_filter_changed(cx);
        }
    }

    /// 回填输入区进入编辑态；旧订阅保留到提交时才替换，中途放弃不丢数据。
    fn start_edit_subscription(
        &mut self,
        sub: &Subscription,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editing = Some(sub.topic.clone());
        self.sub_topic
            .update(cx, |s, cx| s.set_value(sub.topic.clone(), window, cx));
        let qos_idx = (sub.qos.min(2)) as usize;
        self.sub_qos.update(cx, |s, cx| {
            s.set_selected_index(Some(IndexPath::new(qos_idx)), window, cx)
        });
        let alias = sub.alias.clone().unwrap_or_default();
        self.sub_alias
            .update(cx, |s, cx| s.set_value(alias, window, cx));
        let ident = sub
            .sub_identifier
            .map(|v| v.to_string())
            .unwrap_or_default();
        self.sub_identifier
            .update(cx, |s, cx| s.set_value(ident, window, cx));
        self.sub_no_local = sub.no_local;
        self.sub_rap = sub.retain_as_published;
        let rh_idx = sub.retain_handling.min(2) as usize;
        self.sub_retain_handling.update(cx, |s, cx| {
            s.set_selected_index(Some(IndexPath::new(rh_idx)), window, cx)
        });
        self.sub_show_advanced = true;
        cx.notify();
    }

    /// 重置订阅表单（主题/别名/高级字段）：新增提交与取消编辑共用，
    /// 避免高级选项残留到下一次订阅。
    fn reset_subscribe_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sub_topic
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.sub_alias
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.sub_identifier
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.sub_no_local = false;
        self.sub_rap = false;
        self.sub_retain_handling.update(cx, |s, cx| {
            s.set_selected_index(Some(IndexPath::new(0)), window, cx)
        });
        // 编辑态会强制展开高级选项；取消/提交新增后收起，避免空表单位置残留
        self.sub_show_advanced = false;
    }

    // ── 订阅 / 发布动作 ─────────────────────────────────────────────────────

    fn do_subscribe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.sub_topic.read(cx).value().to_string();
        let topics = split_topic_list(&raw);
        if topics.is_empty() {
            window.push_notification(Notification::warning(i18n::t("sub.topic_required")), cx);
            return;
        }
        let qos = self.sub_qos.read(cx).selected_value().copied().unwrap_or(0) as u8;
        let alias_raw = self.sub_alias.read(cx).value().to_string();
        let alias = {
            let t = alias_raw.trim();
            (!t.is_empty()).then(|| t.to_string())
        };
        let is_v5 = self.is_v5(cx);
        // v5 选项只对 v5 连接生效，v4 下不读取（避免无效输入阻断订阅）
        let mut sub_identifier = None;
        if is_v5 {
            let ident = self.sub_identifier.read(cx).value().to_string();
            let t = ident.trim();
            if !t.is_empty() {
                match t.parse::<u32>() {
                    Ok(v) if v > 0 => sub_identifier = Some(v),
                    _ => {
                        window.push_notification(
                            Notification::warning(i18n::t("sub.identifier_invalid")),
                            cx,
                        );
                        return;
                    }
                }
            }
        }
        let no_local = self.sub_no_local;
        let rap = self.sub_rap;
        let retain_handling = self
            .sub_retain_handling
            .read(cx)
            .selected_value()
            .copied()
            .unwrap_or(0) as u8;

        let connected = self.engine.is_connected(&self.conn_id);
        let conn = self.conn_id.clone();

        // 记录编辑来源：编辑态提交后以目标订阅回填，保住编辑上下文
        let was_editing = self.editing.clone();
        // 改名编辑时旧记录随后会被删除，先取出供新主题承接 id/color/enabled
        let editing_old = was_editing.as_ref().and_then(|old_topic| {
            self.with_app(cx, |app| {
                app.subscriptions
                    .iter()
                    .find(|s| s.connection_id == conn && s.topic == *old_topic)
                    .cloned()
            })
            .flatten()
        });

        // 编辑提交：旧主题不在新列表里时先移除（含引擎退订），新主题由下方 upsert 覆盖
        if let Some(old_topic) = self.editing.take()
            && !topics.contains(&old_topic)
        {
            if self.sub_filter.as_deref() == Some(old_topic.as_str()) {
                self.sub_filter = None;
                self.on_filter_changed(cx);
            }
            if let Some(app_entity) = self.app.upgrade() {
                app_entity.update(cx, |app, cx| {
                    app.remove_subscription(&conn, &old_topic);
                    cx.notify();
                });
            }
        }

        for topic in &topics {
            // 按 (连接, 主题) 查旧记录：继承 id/color/enabled，避免重复提交把备注色清掉、
            // 把停用中的订阅静默重启
            let existing = self
                .with_app(cx, |app| {
                    app.subscriptions
                        .iter()
                        .find(|s| s.connection_id == conn && s.topic == *topic)
                        .cloned()
                })
                .flatten();
            let sub = match existing {
                Some(mut old) => {
                    old.qos = qos;
                    old.alias = alias.clone();
                    if is_v5 {
                        old.sub_identifier = sub_identifier;
                        old.no_local = no_local;
                        old.retain_as_published = rap;
                        old.retain_handling = retain_handling;
                    }
                    old
                }
                None => {
                    // 改名编辑的单主题提交：新主题承接旧记录身份与备注，避免改名丢数据
                    if topics.len() == 1
                        && let Some(mut old) = editing_old.clone()
                    {
                        old.topic = topic.clone();
                        old.qos = qos;
                        old.alias = alias.clone();
                        if is_v5 {
                            old.sub_identifier = sub_identifier;
                            old.no_local = no_local;
                            old.retain_as_published = rap;
                            old.retain_handling = retain_handling;
                        }
                        old
                    } else {
                        let mut sub = Subscription::new(conn.clone(), topic.clone(), qos);
                        sub.alias = alias.clone();
                        if is_v5 {
                            sub.sub_identifier = sub_identifier;
                            sub.no_local = no_local;
                            sub.retain_as_published = rap;
                            sub.retain_handling = retain_handling;
                        }
                        sub
                    }
                }
            };
            // 继承到的停用订阅保持退订状态，不因重新提交被拉起
            let keep_disabled = !sub.enabled;
            self.upsert_subscription(sub.clone(), cx);
            if connected && !keep_disabled {
                self.engine.subscribe_with_options(
                    conn.clone(),
                    sub.clone(),
                    SubscribeOptions::from(&sub),
                );
            }
        }
        if !connected {
            let hint = if self.config(cx).map(|c| c.auto_resubscribe).unwrap_or(true) {
                i18n::t("sub.saved_offline_resub")
            } else {
                i18n::t("sub.saved_offline")
            };
            window.push_notification(Notification::warning(hint), cx);
        }

        // 编辑态：以刚保存的目标订阅回填表单继续保留上下文；
        // 新增态：清空主题/别名并重置高级字段，避免残留到下一次订阅
        if was_editing.is_some() && topics.len() == 1 {
            let target = topics[0].clone();
            let saved = self
                .with_app(cx, |app| {
                    app.subscriptions
                        .iter()
                        .find(|s| s.connection_id == conn && s.topic == target)
                        .cloned()
                })
                .flatten();
            if let Some(saved) = saved {
                self.start_edit_subscription(&saved, window, cx);
            } else {
                self.editing = None;
                self.reset_subscribe_form(window, cx);
            }
        } else {
            self.editing = None;
            self.reset_subscribe_form(window, cx);
        }
        cx.notify();
    }

    pub(super) fn render_subscribe_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let sub_topic = self.sub_topic.clone();
        let sub_qos = self.sub_qos.clone();
        let sub_alias = self.sub_alias.clone();
        let is_v5 = self.is_v5(cx);
        let editing_topic = self.editing.clone();
        let editing = editing_topic.is_some();
        let show_advanced = self.sub_show_advanced && is_v5;

        let mut bar = v_flex()
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().secondary);
        bar = bar.child(
            h_flex()
                .gap_2()
                .px_3()
                .h_12()
                .items_center()
                // 编辑态显式提示目标主题，避免被误当成新增提交
                .when_some(editing_topic.clone(), |h, topic| {
                    h.child(
                        div()
                            .px_1p5()
                            .py_0p5()
                            .rounded_md()
                            .bg(cx.theme().warning.alpha(0.15))
                            .text_xs()
                            .text_color(cx.theme().warning)
                            .child(i18n::tf("sub.editing", &[("topic", &topic)])),
                    )
                })
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "sub-topic-wrap-{}",
                            self.conn_id
                        )))
                        .flex_1()
                        .min_w(px(0.))
                        // Enter 直接提交订阅；Esc 退出编辑态或清空输入，
                        // 调试时不必为每次订阅伸手点按钮
                        .on_key_down(cx.listener(
                            |this, ev: &gpui_kit::KeyDownEvent, window, cx| {
                                if ev.keystroke.key == "enter"
                                    && !ev.keystroke.modifiers.control
                                    && !ev.keystroke.modifiers.alt
                                {
                                    cx.stop_propagation();
                                    this.do_subscribe(window, cx);
                                } else if ev.keystroke.key == "escape" {
                                    cx.stop_propagation();
                                    if this.editing.is_some() {
                                        this.editing = None;
                                        this.reset_subscribe_form(window, cx);
                                    } else {
                                        this.sub_topic
                                            .update(cx, |s, cx| s.set_value("", window, cx));
                                    }
                                    cx.notify();
                                }
                            },
                        ))
                        .child(Input::new(&sub_topic).small()),
                )
                .child(
                    div()
                        .w(px(96.))
                        .child(named_select(&sub_qos, i18n::t("sub.qos")).small()),
                )
                .child(div().w(px(112.)).child(Input::new(&sub_alias).small()))
                .when(is_v5, |h| {
                    h.child(
                        Button::new(SharedString::from(format!("sub-adv-{}", self.conn_id)))
                            .icon(IconName::SlidersHorizontal)
                            .label(i18n::t("common.advanced"))
                            .ghost()
                            .small()
                            .when(show_advanced, |b| b.selected(true))
                            .tooltip(i18n::t("sub.mqtt5_options"))
                            .accessibility_label(i18n::t("sub.mqtt5_options"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.sub_show_advanced = !this.sub_show_advanced;
                                cx.notify();
                            })),
                    )
                })
                .child(
                    Button::new(SharedString::from(format!("subscribe-{}", self.conn_id)))
                        .icon(if editing {
                            IconName::Check
                        } else {
                            IconName::Plus
                        })
                        .label(if editing {
                            i18n::t("common.update")
                        } else {
                            i18n::t("common.subscribe")
                        })
                        // 编辑用 warning 色与新增的 primary 区分
                        .when(editing, |b| b.warning())
                        .when(!editing, |b| b.primary())
                        .small()
                        .on_click(cx.listener(|this, _, window, cx| this.do_subscribe(window, cx))),
                )
                .when(editing, |h| {
                    h.child(
                        Button::new(SharedString::from(format!(
                            "sub-edit-cancel-{}",
                            self.conn_id
                        )))
                        .icon(IconName::Close)
                        .ghost()
                        .small()
                        .tooltip(i18n::t("sub.cancel_edit"))
                        .accessibility_label(i18n::t("sub.cancel_edit"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.editing = None;
                            // 清空回填到输入框的主题/别名/高级字段，回到新增态
                            this.reset_subscribe_form(window, cx);
                            cx.notify();
                        })),
                    )
                }),
        );

        if show_advanced {
            let sub_identifier = self.sub_identifier.clone();
            let sub_no_local = self.sub_no_local;
            let sub_rap = self.sub_rap;
            let sub_retain_handling = self.sub_retain_handling.clone();
            bar = bar.child(
                h_flex()
                    .gap_4()
                    .px_3()
                    .pb_2()
                    .items_start()
                    .child(div().w(px(150.)).child(field(
                        i18n::t("sub.identifier_field"),
                        Input::new(&sub_identifier).small(),
                    )))
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .pt_4()
                            .child(
                                Switch::new("sub-no-local")
                                    .checked(sub_no_local)
                                    .accessibility_label(i18n::t("sub.no_local"))
                                    .on_change(cx.listener(|this, v, _, cx| {
                                        this.sub_no_local = *v;
                                        cx.notify();
                                    })),
                            )
                            .child(div().text_sm().child(i18n::t("sub.no_local"))),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .pt_4()
                            .child(
                                Switch::new("sub-rap")
                                    .checked(sub_rap)
                                    .accessibility_label(i18n::t("sub.rap"))
                                    .on_change(cx.listener(|this, v, _, cx| {
                                        this.sub_rap = *v;
                                        cx.notify();
                                    })),
                            )
                            .child(div().text_sm().child(i18n::t("sub.rap"))),
                    )
                    .child(div().w(px(150.)).child(field(
                        i18n::t("sub.retain_handling"),
                        named_select(&sub_retain_handling, i18n::t("sub.retain_handling")).small(),
                    ))),
            );
        }
        bar
    }

    pub(super) fn render_subscriptions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let conn = self.conn_id.clone();
        let (subs, tree, root_folded) = self
            .with_app(cx, |app| {
                let subs: Vec<Subscription> = app
                    .subscriptions
                    .iter()
                    .filter(|s| s.connection_id == conn)
                    .cloned()
                    .collect();
                let stats = app.topic_stats.get(conn.as_str());
                let collapsed = &self.sub_tree_collapsed;
                // 收起的节点不构建下级：每帧开销与可见行数成正比
                let tree = crate::model::build_topic_tree(
                    &subs,
                    stats,
                    app.sub_traffic.get(conn.as_str()),
                    |path| collapsed.contains(path),
                );
                let root_folded = stats.and_then(|s| s.root_folded().cloned());
                (subs, tree, root_folded)
            })
            .unwrap_or_default();
        let now_ms = chrono::Local::now().timestamp_millis();

        let mut list = v_flex().gap_0p5().py_1();
        if tree.is_empty() && root_folded.is_none() {
            list = list.child(
                v_flex()
                    .p_3()
                    .gap_2()
                    .items_center()
                    .child(
                        gpui_kit::component::Icon::new(IconName::Hash)
                            .text_color(cx.theme().muted_foreground),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .text_center()
                            .child(i18n::t("sub.empty_hint")),
                    ),
            );
        } else {
            let mut rows: Vec<gpui_kit::AnyElement> = Vec::new();
            for node in &tree {
                self.push_tree_rows(node, &subs, 0, now_ms, &mut rows, cx);
            }
            if rows.len() >= MAX_TREE_ROWS {
                rows.push(self.render_note_row(
                    0,
                    &i18n::tf("sub.tree_truncated", &[("n", &MAX_TREE_ROWS)]),
                    cx,
                ));
            }
            if let Some(folded) = &root_folded {
                rows.push(self.render_note_row(
                    0,
                    &i18n::tf(
                        "sub.tree_folded",
                        &[
                            ("topics", &folded.topics),
                            ("count", &Self::fmt_count(folded.count)),
                        ],
                    ),
                    cx,
                ));
            }
            list = list.children(rows);
        }

        v_flex()
            .w_full()
            .min_w(px(0.))
            .h_full()
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().sidebar_foreground)
            // 深色主题下订阅面板与消息区同色，补一条分隔线保持边界可辨
            .border_r_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .h_11()
                    .px_3()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .child(i18n::t("connview.subscriptions")),
                    )
                    .child(
                        Button::new("subs-collapse")
                            .icon(IconName::PanelLeftClose)
                            .ghost()
                            .xsmall()
                            .tooltip(i18n::t("sub.collapse"))
                            .accessibility_label(i18n::t("sub.collapse"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.subs_collapsed = true;
                                cx.notify();
                            })),
                    ),
            )
            .child(div().flex_1().overflow_y_scrollbar().px_2().child(list))
    }

    /// 深度优先展开订阅树：每个节点先出自己这一行，再递归下级。
    /// 收起的节点不深入；同级下级与总行数都有上限，洪峰下面板不被打爆。
    fn push_tree_rows(
        &self,
        node: &TopicTreeNode,
        subs: &[Subscription],
        depth: usize,
        now_ms: i64,
        out: &mut Vec<gpui_kit::AnyElement>,
        cx: &mut Context<Self>,
    ) {
        let collapsed = self.sub_tree_collapsed.contains(&node.path);
        let row = if node.subscription.is_some() {
            self.render_subscription_row(node, depth, now_ms, collapsed, cx)
        } else {
            self.render_topic_row(node, subs, depth, now_ms, collapsed, cx)
        };
        out.push(row);
        if collapsed || out.len() >= MAX_TREE_ROWS {
            return;
        }
        for child in node.children.iter().take(MAX_CHILD_ROWS) {
            self.push_tree_rows(child, subs, depth + 1, now_ms, out, cx);
            if out.len() >= MAX_TREE_ROWS {
                return;
            }
        }
        if node.children.len() > MAX_CHILD_ROWS {
            out.push(self.render_note_row(
                depth + 1,
                &i18n::tf(
                    "sub.tree_more",
                    &[("n", &(node.children.len() - MAX_CHILD_ROWS))],
                ),
                cx,
            ));
        }
        if let Some(folded) = &node.folded
            && folded.count > 0
        {
            out.push(self.render_note_row(
                depth + 1,
                &i18n::tf(
                    "sub.tree_folded",
                    &[
                        ("topics", &folded.topics),
                        ("count", &Self::fmt_count(folded.count)),
                    ],
                ),
                cx,
            ));
        }
    }

    /// 树内的说明行：「还有 N 项」「另有 N 个主题已折叠」等。
    fn render_note_row(
        &self,
        depth: usize,
        text: &str,
        cx: &Context<Self>,
    ) -> gpui_kit::AnyElement {
        div()
            .pl(px(6.0 + depth as f32 * 12.0 + 14.0))
            .pr_2()
            .pb(px(2.))
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(text.to_string())
            .into_any_element()
    }

    /// 折叠/展开按钮；无子节点时占位保持缩进对齐。
    fn tree_toggle(
        &self,
        key: &str,
        collapsed: bool,
        togglable: bool,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        if !togglable {
            return div().w(px(14.)).flex_shrink_0().into_any_element();
        }
        let click_key = key.to_string();
        let label = if collapsed {
            i18n::t("sub.tree_expand")
        } else {
            i18n::t("sub.tree_collapse")
        };
        Button::new(SharedString::from(format!("sub-tree-toggle-{key}")))
            .icon(if collapsed {
                IconName::ChevronRight
            } else {
                IconName::ChevronDown
            })
            .ghost()
            .xsmall()
            .tooltip(label)
            .accessibility_label(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.sub_tree_collapsed.remove(&click_key) {
                    this.sub_tree_collapsed.insert(click_key.clone());
                }
                cx.notify();
            }))
            .into_any_element()
    }

    /// 条数 + 最近速率徽标（速率只在最近 5 秒有流量时展示）。
    fn render_traffic(
        count: u64,
        rate: f32,
        last_seen_ms: Option<i64>,
        now_ms: i64,
        cx: &Context<Self>,
    ) -> Vec<gpui_kit::AnyElement> {
        let muted_fg = cx.theme().muted_foreground;
        let mut out = Vec::new();
        if count > 0 {
            out.push(
                div()
                    .text_xs()
                    .px_1()
                    .rounded_sm()
                    .bg(cx.theme().muted)
                    .text_color(muted_fg)
                    .child(Self::fmt_count(count))
                    .into_any_element(),
            );
        }
        if let Some(seen) = last_seen_ms
            && now_ms.saturating_sub(seen) <= 5_000
            && rate >= 0.05
        {
            let text = if rate < 10.0 {
                format!("{rate:.1}/s")
            } else {
                format!("{rate:.0}/s")
            };
            out.push(
                div()
                    .text_xs()
                    .text_color(muted_fg)
                    .child(text)
                    .into_any_element(),
            );
        }
        out
    }

    fn fmt_count(n: u64) -> String {
        if n < 10_000 {
            n.to_string()
        } else {
            format!("{:.1}k", n as f64 / 1000.0)
        }
    }

    /// 主题层级行：显示这一层的段名与子树流量，与订阅行共用一套缩进。
    /// 没有下级的是具体主题（带匹配订阅的色点），点击按该主题精确过滤；
    /// 有下级的是层级，点击按 `前缀/#` 过滤。
    fn render_topic_row(
        &self,
        node: &TopicTreeNode,
        subs: &[Subscription],
        depth: usize,
        now_ms: i64,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let muted_fg = cx.theme().muted_foreground;
        let hover_bg = cx.theme().muted;
        let leaf = !node.has_children;
        // 根节点 path 为空，拼出来正好是 `/#`
        let filter = if leaf {
            node.path.clone()
        } else {
            format!("{}/#", node.path)
        };
        let active = self.sub_filter.as_deref() == Some(filter.as_str());
        let click_filter = filter.clone();
        // 具体主题带上最具体匹配订阅的颜色，与消息流的着色对得上
        let color = leaf
            .then(|| most_specific_subscription(subs, &node.path))
            .flatten()
            .and_then(|s| s.color);
        let mark = if let Some(hue) = color {
            div().size(px(6.)).rounded_full().bg(hue_color(hue))
        } else if leaf {
            div().size(px(6.)).rounded_full().bg(muted_fg)
        } else {
            div()
        };
        let tip_path = node.path.clone();
        h_flex()
            .id(SharedString::from(format!("sub-tree-topic-{}", node.path)))
            .gap_1p5()
            .items_center()
            .pl(px(6.0 + depth as f32 * 12.0))
            .pr_2()
            .py_1()
            .rounded_md()
            .when(active, |t| t.bg(cx.theme().secondary))
            .when(!active, |t| t.hover(move |this| this.bg(hover_bg)))
            .child(self.tree_toggle(&node.path, collapsed, node.has_children, cx))
            // 占位与订阅行的颜色按钮同宽（实测 16px），两种行的文本起点对齐
            .child(
                div()
                    .w(px(16.))
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .justify_center()
                    .child(mark),
            )
            .child(
                h_flex()
                    .id(SharedString::from(format!(
                        "sub-tree-topic-click-{}",
                        node.path
                    )))
                    .flex_1()
                    .min_w(px(0.))
                    .cursor_pointer()
                    .tooltip(move |window, cx| {
                        Tooltip::new(SharedString::from(tip_path.clone())).build(window, cx)
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.sub_filter =
                            if this.sub_filter.as_deref() == Some(click_filter.as_str()) {
                                None
                            } else {
                                Some(click_filter.clone())
                            };
                        this.on_filter_changed(cx);
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_sm()
                            .when(!leaf, |t| t.text_color(muted_fg))
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(node.display_segment().to_string()),
                    ),
            )
            .children(Self::render_traffic(
                node.total,
                node.rate,
                node.last_seen_ms,
                now_ms,
                cx,
            ))
            .into_any_element()
    }

    /// 订阅节点：保留原订阅行的颜色/启停/编辑/退订操作，并加上层级、折叠与流量徽标。
    fn render_subscription_row(
        &self,
        node: &TopicTreeNode,
        depth: usize,
        now_ms: i64,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let Some(sub) = node.subscription.as_ref() else {
            return div().into_any_element();
        };
        // 订阅行的条数是它自己匹配到的消息数。精确订阅同时是具体主题：
        // 停用后若仍被别的订阅收到，明细会比匹配数多，取较大者
        let matched = node.matched.as_ref();
        let observed = node.observed.as_ref();
        let count = matched
            .map_or(0, |m| m.count)
            .max(observed.map_or(0, |o| o.count));
        let rate = observed.map_or(0.0, |o| o.rate);
        let last_seen = (count > 0).then(|| {
            matched
                .map_or(0, |m| m.last_seen_ms)
                .max(observed.map_or(0, |o| o.last_seen_ms))
        });
        let hover_bg = cx.theme().muted;
        let muted_fg = cx.theme().muted_foreground;
        let enabled = sub.enabled;
        let is_active = enabled && self.sub_filter.as_deref() == Some(sub.topic.as_str());
        let topic = sub.topic.clone();
        let sub_id = sub.id.clone();
        let alias = sub.alias.clone().filter(|a| !a.trim().is_empty());
        let primary = alias
            .clone()
            .unwrap_or_else(|| node.display_segment().to_string());

        // 颜色按钮：已设色显示色点，未设显示灰色「+」
        let color_btn = {
            let weak_menu = cx.weak_entity();
            let sid = sub_id.clone();
            let trigger_id = SharedString::from(format!("sub-color-{}", sub_id));
            let trigger = if let Some(hue) = sub.color {
                Button::new(trigger_id)
                    .ghost()
                    .xsmall()
                    .tooltip(i18n::t("sub.color"))
                    .accessibility_label(i18n::t("sub.color"))
                    .child(
                        div()
                            .size(px(11.))
                            .rounded_full()
                            .bg(hue_color(hue))
                            .border_1()
                            .border_color(cx.theme().border),
                    )
            } else {
                Button::new(trigger_id)
                    .ghost()
                    .xsmall()
                    .tooltip(i18n::t("sub.color"))
                    .accessibility_label(i18n::t("sub.color"))
                    .child(
                        div()
                            .size(px(11.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .bg(cx.theme().muted)
                            .text_color(muted_fg)
                            .text_xs()
                            .child("+"),
                    )
            };
            let swatch_border = cx.theme().background;
            trigger.dropdown_menu(move |mut menu, _, _| {
                for (hue, name) in PRESET_HUES {
                    let weak = weak_menu.clone();
                    let sid = sid.clone();
                    let swatch = hue_color(hue);
                    let label = SharedString::from(crate::ui::i18n::t(name));
                    menu = menu.item(
                        PopupMenuItem::element(move |_, _| {
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .size(px(10.))
                                        .rounded_full()
                                        .bg(swatch)
                                        .border_1()
                                        .border_color(swatch_border),
                                )
                                .child(div().text_sm().child(label.clone()))
                        })
                        .on_click(move |_, _, cx| {
                            weak.update(cx, |view, cx| {
                                view.set_subscription_color(&sid, Some(hue), cx);
                            })
                            .ok();
                        }),
                    );
                }
                menu = menu.separator();
                let weak_rand = weak_menu.clone();
                let sid_rand = sid.clone();
                menu = menu.item(PopupMenuItem::new(i18n::t("sub.color_random")).on_click(
                    move |_, _, cx| {
                        let hue = (uuid::Uuid::new_v4().as_u128() % 360) as f32;
                        weak_rand
                            .update(cx, |view, cx| {
                                view.set_subscription_color(&sid_rand, Some(hue), cx);
                            })
                            .ok();
                    },
                ));
                let weak_clear = weak_menu.clone();
                let sid_clear = sid.clone();
                menu = menu.item(PopupMenuItem::new(i18n::t("sub.color_clear")).on_click(
                    move |_, _, cx| {
                        weak_clear
                            .update(cx, |view, cx| {
                                view.set_subscription_color(&sid_clear, None, cx);
                            })
                            .ok();
                    },
                ));
                menu
            })
        };

        let eye_sid = sub_id.clone();
        let eye_btn = Button::new(SharedString::from(format!("sub-eye-{}", sub_id)))
            .icon(if enabled {
                IconName::Eye
            } else {
                IconName::EyeOff
            })
            .ghost()
            .xsmall()
            .tooltip(if enabled {
                i18n::t("sub.disable")
            } else {
                i18n::t("sub.enable")
            })
            .accessibility_label(if enabled {
                i18n::t("sub.disable")
            } else {
                i18n::t("sub.enable")
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_subscription_enabled(&eye_sid, cx);
            }));

        let edit_sid = sub_id.clone();
        let edit_btn = Button::new(SharedString::from(format!("sub-edit-{}", sub_id)))
            .icon(IconName::Pencil)
            .ghost()
            .xsmall()
            .tooltip(i18n::t("sub.edit"))
            .accessibility_label(i18n::t("sub.edit"))
            .on_click(cx.listener(move |this, _, window, cx| {
                let sub = this
                    .with_app(cx, |app| {
                        app.subscriptions.iter().find(|s| s.id == edit_sid).cloned()
                    })
                    .flatten();
                if let Some(sub) = sub {
                    this.start_edit_subscription(&sub, window, cx);
                }
            }));

        let del_cid = self.conn_id.clone();
        let del_topic = topic.clone();
        let del_btn = Button::new(SharedString::from(format!("sub-del-{}", sub_id)))
            .icon(IconName::Close)
            .ghost()
            .xsmall()
            .tooltip(i18n::t("sub.unsubscribe"))
            .accessibility_label(i18n::t("sub.unsubscribe"))
            .on_click(cx.listener(move |this, _, _, cx| {
                // 若删除的是当前过滤主题，一并清掉消息过滤并重建列表
                let filter_cleared = this.sub_filter.as_deref() == Some(del_topic.as_str());
                if filter_cleared {
                    this.sub_filter = None;
                }
                if let Some(app) = this.app.upgrade() {
                    app.update(cx, |app, cx| {
                        app.remove_subscription(&del_cid, &del_topic);
                        cx.notify();
                    });
                }
                // 只有删除的是正在编辑的主题才退出编辑态，编辑别的不受影响
                if this.editing.as_deref() == Some(del_topic.as_str()) {
                    this.editing = None;
                }
                if filter_cleared {
                    this.on_filter_changed(cx);
                } else {
                    cx.notify();
                }
            }));

        let filter_topic = topic.clone();
        let click_zone = h_flex()
            .id(SharedString::from(format!("sub-click-{}", sub_id)))
            .flex_1()
            .min_w(px(0.))
            .when(enabled, |z| {
                z.cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.sub_filter =
                            if this.sub_filter.as_deref() == Some(filter_topic.as_str()) {
                                None
                            } else {
                                Some(filter_topic.clone())
                            };
                        // 订阅过滤变化：取消暂停并按新条件重建列表
                        this.on_filter_changed(cx);
                    }))
            })
            // 行内只显示最后一段（尾斜杠订阅更是只剩一个 `/`）；
            // 完整过滤器与尾斜杠的语义放在提示里
            .tooltip({
                let text = if sub.topic.ends_with('/') {
                    format!("{} — {}", sub.topic, i18n::t("sub.trailing_slash_hint"))
                } else {
                    sub.topic.clone()
                };
                move |window, cx| Tooltip::new(SharedString::from(text.clone())).build(window, cx)
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_w(px(0.))
                    .gap_0p5()
                    .child(
                        div()
                            .text_sm()
                            .overflow_hidden()
                            .text_ellipsis()
                            .when(!enabled, |t| t.text_color(muted_fg))
                            .child(primary),
                    )
                    .when_some(alias, |v, _| {
                        v.child(
                            div()
                                .text_xs()
                                .text_color(muted_fg)
                                .overflow_hidden()
                                .text_ellipsis()
                                .child(topic.clone()),
                        )
                    }),
            );

        h_flex()
            .id(SharedString::from(format!(
                "sub-{}-{}",
                self.conn_id, sub.id
            )))
            .gap_1p5()
            .items_center()
            .pl(px(6.0 + depth as f32 * 12.0))
            .pr_2()
            .py_1p5()
            .rounded_md()
            .when(is_active, |t| t.bg(cx.theme().secondary))
            .when(!is_active, |t| t.hover(move |this| this.bg(hover_bg)))
            .when(!enabled, |t| t.opacity(0.55))
            .child(self.tree_toggle(&node.path, collapsed, node.has_children, cx))
            .child(color_btn)
            .child(click_zone)
            .children(Self::render_traffic(count, rate, last_seen, now_ms, cx))
            .child(
                div()
                    .text_xs()
                    .px_1()
                    .rounded_sm()
                    .bg(cx.theme().muted)
                    .text_color(muted_fg)
                    .child(format!("Q{}", sub.qos)),
            )
            .child(eye_btn)
            .child(edit_btn)
            .child(del_btn)
            .into_any_element()
    }
}
