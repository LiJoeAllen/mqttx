//! 发布：参数收集/发送、发布预设 chip 条/选择器与保存对话框。

use crate::ui::IconName;
use gpui_kit::component::IndexPath;
use gpui_kit::component::button::{Button, ButtonVariant};
use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::input::{Input, Textarea};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{h_flex, notification::Notification, v_flex};
use gpui_kit::{App, Context, Entity, IntoElement, SharedString, Window, div, px};

use crate::model::{PayloadFormat, PublishParams, PublishPreset, render_template};
use crate::ui::dialogs::save_preset_dialog;
use crate::ui::widgets::{KvEditor, field, named_select};

use super::presets::{PresetPicker, recent_presets, short_name, unique_name};
use super::*;
use crate::ui::i18n;

impl ConnectionView {
    /// 发布栏收起后的细条：抽屉把手。
    pub(super) fn render_publish_rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .w_full()
            .h(px(34.))
            .px_3()
            .items_center()
            .gap_2()
            .flex_shrink_0()
            .border_t_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().secondary)
            .child(
                Button::new("pub-rail-expand")
                    .icon(IconName::PanelBottomOpen)
                    .ghost()
                    .small()
                    .tooltip(i18n::t("pub.expand"))
                    .accessibility_label(i18n::t("pub.expand"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.publish_collapsed = false;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(i18n::t("pub.collapsed_hint")),
            )
    }

    /// 发布当前面板参数。入口有三：发送按钮、发布主题框内 Enter、
    /// 全局 Ctrl+Enter action（app/mod.rs 注册）。
    pub(crate) fn do_publish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 未连接时消息发不出去，先拦截给出与订阅路径一致的提示
        if !self.engine.is_connected(&self.conn_id) {
            window.push_notification(Notification::warning(i18n::t("pub.offline_not_sent")), cx);
            return;
        }
        let mut params = self.collect_publish_params(cx);
        if params.topic.trim().is_empty() {
            window.push_notification(Notification::warning(i18n::t("pub.topic_required")), cx);
            return;
        }
        // 过期秒数输入非法时 collect 会静默得到 None，这里显式拦截避免误发
        let expiry_raw = self.msg_expiry.read(cx).value().to_string();
        if !expiry_raw.trim().is_empty() && params.message_expiry_interval.is_none() {
            window.push_notification(Notification::warning(i18n::t("pub.expiry_invalid")), cx);
            return;
        }

        let vars = self
            .with_app(cx, |app| app.variables.clone())
            .unwrap_or_default();
        params.topic = render_template(&params.topic, &vars);
        params.payload = render_template(&params.payload, &vars);
        // {{topic}} 等变量渲染后可能变空串，渲染完成后再校验一次
        if params.topic.trim().is_empty() {
            window.push_notification(Notification::warning(i18n::t("pub.topic_required")), cx);
            return;
        }
        // {{变量}} 同样作用于用户属性的 key/value
        params.user_properties = params
            .user_properties
            .into_iter()
            .map(|(k, v)| (render_template(&k, &vars), render_template(&v, &vars)))
            .collect();
        // v5 文本属性（Content-Type / Response Topic / Correlation Data）一并注入
        params.content_type = params.content_type.map(|v| render_template(&v, &vars));
        params.response_topic = params.response_topic.map(|v| render_template(&v, &vars));
        params.correlation_data = params.correlation_data.map(|v| render_template(&v, &vars));

        if let PayloadFormat::Json = params.payload_format
            && let Err(e) = serde_json::from_str::<serde_json::Value>(&params.payload)
        {
            window.push_notification(
                Notification::warning(i18n::tf("pub.json_invalid", &[("e", &e)])),
                cx,
            );
            return;
        }
        match params.payload_format.encode(&params.payload) {
            Ok(bytes) => params.raw_bytes = Some(bytes),
            Err(e) => {
                window.push_notification(Notification::warning(e), cx);
                return;
            }
        }

        // v3.1.1 忽略 v5 属性，避免残留输入带进发布报文
        if !self.is_v5(cx) {
            params.user_properties.clear();
            params.content_type = None;
            params.message_expiry_interval = None;
            params.response_topic = None;
            params.correlation_data = None;
        }
        // 发出的消息若会被当前过滤条件隐藏（方向/订阅/搜索），发布记录在
        // 消息流里看不到，用户容易误以为没发出去，此时给一条显式反馈
        let query = self.filter.read(cx).value().to_lowercase();
        let hidden = self.msg_dir == DirFilter::Received
            || self
                .sub_filter
                .as_deref()
                .map(|f| !topic_matches(f, &params.topic))
                .unwrap_or(false)
            || (!query.is_empty()
                && !contains_ignore_case(&params.topic, &query)
                && !contains_ignore_case(&params.payload, &query));
        self.engine.publish(self.conn_id.clone(), params);
        if hidden {
            window.push_notification(Notification::success(i18n::t("pub.sent_hidden")), cx);
        }
    }

    /// 读取当前发布面板上的参数（模板渲染前的原始值）；保存预设与发布共用，
    /// 须覆盖全部 v5 属性与用户属性。
    fn collect_publish_params(&self, cx: &App) -> PublishParams {
        let qos = self.pub_qos.read(cx).selected_value().copied().unwrap_or(0) as u8;
        let format = PayloadFormat::ALL[self
            .payload_format
            .read(cx)
            .selected_value()
            .copied()
            .unwrap_or(0)];
        let opt = |s: String| {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        };
        PublishParams {
            topic: self.pub_topic.read(cx).value().to_string(),
            payload: self.payload.read(cx).value().to_string(),
            payload_format: format,
            qos,
            retain: self.retain,
            user_properties: self.user_props.read(cx).pairs(cx),
            content_type: opt(self.content_type.read(cx).value().to_string()),
            message_expiry_interval: {
                let t = self.msg_expiry.read(cx).value().to_string();
                let t = t.trim();
                if t.is_empty() {
                    None
                } else {
                    t.parse::<u32>().ok()
                }
            },
            response_topic: opt(self.response_topic.read(cx).value().to_string()),
            correlation_data: opt(self.correlation_data.read(cx).value().to_string()),
            ..Default::default()
        }
    }

    /// 把预设应用到发布面板控件。
    fn apply_publish_preset(
        &mut self,
        params: &PublishParams,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pub_topic
            .update(cx, |s, cx| s.set_value(params.topic.clone(), window, cx));
        self.payload
            .update(cx, |s, cx| s.set_value(params.payload.clone(), window, cx));
        // 预设未指定 Content-Type 时清空旧值，避免上一次输入残留
        let ct = params.content_type.clone().unwrap_or_default();
        self.content_type
            .update(cx, |s, cx| s.set_value(ct, window, cx));
        let expiry = params
            .message_expiry_interval
            .map(|v| v.to_string())
            .unwrap_or_default();
        self.msg_expiry
            .update(cx, |s, cx| s.set_value(expiry, window, cx));
        let rt = params.response_topic.clone().unwrap_or_default();
        self.response_topic
            .update(cx, |s, cx| s.set_value(rt, window, cx));
        let cd = params.correlation_data.clone().unwrap_or_default();
        self.correlation_data
            .update(cx, |s, cx| s.set_value(cd, window, cx));
        // KvEditor 不支持运行时整体替换，直接重建实体回填用户属性
        self.user_props =
            cx.new(|cx| KvEditor::new("pub", &params.user_properties, false, window, cx));
        self._user_props_sub = cx.subscribe(&self.user_props, |this, _, _: &KvEditorEvent, cx| {
            this.mark_preset_dirty(cx);
        });
        let qos_idx = params.qos.min(2) as usize;
        self.pub_qos.update(cx, |s, cx| {
            s.set_selected_index(Some(IndexPath::new(qos_idx)), window, cx)
        });
        let fmt_idx = PayloadFormat::ALL
            .iter()
            .position(|f| *f == params.payload_format)
            .unwrap_or(0);
        self.payload_format.update(cx, |s, cx| {
            s.set_selected_index(Some(IndexPath::new(fmt_idx)), window, cx)
        });
        self.retain = params.retain;
        // 同步模板变量面板：预设替换了模板，旧占位符行必须随之清理，
        // 否则残留行仍会写回全局变量
        self.sync_var_rows(window, cx);
        cx.notify();
    }

    fn active_preset_name(&self, cx: &App) -> Option<String> {
        let id = self.active_preset_id.as_ref()?;
        self.with_app(cx, |app| {
            app.presets
                .iter()
                .find(|p| &p.id == id)
                .map(|p| p.name.clone())
        })
        .flatten()
    }

    fn has_v5_values(&self, cx: &App) -> bool {
        !self.content_type.read(cx).value().trim().is_empty()
            || !self.msg_expiry.read(cx).value().trim().is_empty()
            || !self.response_topic.read(cx).value().trim().is_empty()
            || !self.correlation_data.read(cx).value().trim().is_empty()
            || !self.user_props.read(cx).pairs(cx).is_empty()
    }

    fn ensure_preset_picker(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<PresetPicker> {
        if self.preset_picker.is_none() {
            let view = cx.weak_entity();
            self.preset_picker = Some(cx.new(|cx| PresetPicker::new(view, window, cx)));
        }
        self.preset_picker
            .clone()
            .expect("preset picker initialized")
    }

    /// 点 chip / 选择器行：dirty 时先确认放弃，clean 时直接套用。
    pub(crate) fn request_apply_preset(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.preset_dirty && self.active_preset_id.is_some() {
            let name = self.active_preset_name(cx).unwrap_or_default();
            let weak = cx.weak_entity();
            let target = id.clone();
            window.open_alert_dialog(cx, move |alert, _, _| {
                let weak = weak.clone();
                let target = target.clone();
                let name = name.clone();
                alert
                    .centered()
                    .title(i18n::t("pub.preset_unsaved_title"))
                    .description(i18n::tf("pub.preset_unsaved_desc", &[("name", &name)]))
                    .button_props(
                        DialogButtonProps::default()
                            .show_cancel(true)
                            .cancel_text(i18n::t("common.cancel"))
                            .ok_text(i18n::t("pub.preset_discard_switch"))
                            .ok_variant(ButtonVariant::Primary),
                    )
                    .on_ok(move |_, window, cx| {
                        weak.update(cx, |view, cx| {
                            view.apply_preset_by_id(&target, window, cx);
                        })
                        .ok();
                        true
                    })
            });
        } else {
            self.apply_preset_by_id(&id, window, cx);
        }
    }

    /// 把指定预设应用为当前文档，并记录最近使用时间。
    pub(crate) fn apply_preset_by_id(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(params) = self
            .with_app(cx, |app| {
                app.presets
                    .iter()
                    .find(|p| p.id == id)
                    .map(|p| p.params.clone())
            })
            .flatten()
        else {
            return;
        };
        self.apply_publish_preset(&params, window, cx);
        self.active_preset_id = Some(id.to_string());
        self.preset_dirty = false;
        if let Some(app) = self.app.upgrade() {
            app.update(cx, |app, cx| {
                app.touch_publish_preset(id);
                cx.notify();
            });
        }
        cx.notify();
    }

    /// 把发布面板当前内容写回 active preset（不弹窗）。
    pub(crate) fn update_active_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.active_preset_id.clone() else {
            return;
        };
        let expiry_raw = self.msg_expiry.read(cx).value().to_string();
        let params = self.collect_publish_params(cx);
        if !expiry_raw.trim().is_empty() && params.message_expiry_interval.is_none() {
            window.push_notification(Notification::warning(i18n::t("pub.expiry_invalid")), cx);
            return;
        }
        let Some(name) = self.active_preset_name(cx) else {
            return;
        };
        if let Some(app) = self.app.upgrade() {
            app.update(cx, |app, cx| {
                app.update_publish_preset(&id, params);
                cx.notify();
            });
        }
        self.preset_dirty = false;
        window.push_notification(
            Notification::success(i18n::tf("pub.preset_updated", &[("name", &name)])),
            cx,
        );
        cx.notify();
    }

    /// 打开「另存为」对话框；名称预填当前副本名或主题前 20 字。
    pub(crate) fn open_save_preset_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let expiry_raw = self.msg_expiry.read(cx).value().to_string();
        let params = self.collect_publish_params(cx);
        if !expiry_raw.trim().is_empty() && params.message_expiry_interval.is_none() {
            window.push_notification(Notification::warning(i18n::t("pub.expiry_invalid")), cx);
            return;
        }
        let presets = self
            .with_app(cx, |app| app.presets.clone())
            .unwrap_or_default();
        let active_name = self
            .active_preset_id
            .as_ref()
            .and_then(|id| presets.iter().find(|p| &p.id == id).map(|p| p.name.clone()));
        let base = if let Some(name) = active_name {
            i18n::tf("preset.copy_name", &[("name", &name)])
        } else {
            let topic = self.pub_topic.read(cx).value().to_string();
            let t = topic.trim();
            if t.is_empty() {
                i18n::t("preset.default_name").to_string()
            } else {
                t.chars().take(20).collect()
            }
        };
        let existing: Vec<String> = presets.iter().map(|p| p.name.clone()).collect();
        let suggested = unique_name(&base, &existing);
        self.preset_name
            .update(cx, |s, cx| s.set_value(suggested, window, cx));
        let view = cx.weak_entity();
        save_preset_dialog::open(view, self.preset_name.clone(), params, presets, window, cx);
    }

    /// 保存对话框确认后落盘：新建或明确覆盖，并把结果设为 active。
    pub(crate) fn commit_save_preset(
        &mut self,
        name: String,
        params: PublishParams,
        overwrite_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let mut active_id = None;
        let mut overwritten = false;
        app.update(cx, |app, cx| {
            if let Some(id) = overwrite_id.as_deref()
                && app.presets.iter().any(|p| p.id == id)
            {
                app.update_publish_preset(id, params.clone());
                active_id = Some(id.to_string());
                overwritten = true;
            } else {
                let mut preset = PublishPreset::new(name.clone(), params.clone());
                preset.last_used_at = Some(chrono::Utc::now().timestamp_millis());
                active_id = Some(preset.id.clone());
                let mut presets = app.presets.clone();
                presets.push(preset);
                app.save_presets(presets);
            }
            cx.notify();
        });
        self.active_preset_id = active_id;
        self.preset_dirty = false;
        let msg = if overwritten {
            i18n::tf("pub.preset_overwritten", &[("name", &name)])
        } else {
            i18n::t("pub.preset_saved").to_string()
        };
        window.push_notification(Notification::success(msg), cx);
        cx.notify();
    }

    /// 消息详情入口：dirty 时先确认放弃，再载入发布面板。
    pub(crate) fn request_use_record_in_publish(
        &mut self,
        record: MqttRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.preset_dirty && self.active_preset_id.is_some() {
            let name = self.active_preset_name(cx).unwrap_or_default();
            let weak = cx.weak_entity();
            let record = record.clone();
            window.open_alert_dialog(cx, move |alert, _, _| {
                let weak = weak.clone();
                let record = record.clone();
                let name = name.clone();
                alert
                    .centered()
                    .title(i18n::t("pub.preset_unsaved_title"))
                    .description(i18n::tf("pub.preset_unsaved_load_desc", &[("name", &name)]))
                    .button_props(
                        DialogButtonProps::default()
                            .show_cancel(true)
                            .cancel_text(i18n::t("common.cancel"))
                            .ok_text(i18n::t("pub.preset_discard_load"))
                            .ok_variant(ButtonVariant::Primary),
                    )
                    .on_ok(move |_, window, cx| {
                        weak.update(cx, |view, cx| {
                            view.load_record_in_publish(record.clone(), window, cx);
                        })
                        .ok();
                        true
                    })
            });
        } else {
            self.load_record_in_publish(record, window, cx);
        }
    }

    /// 把消息内容载入发布面板：JSON 自动识别，二进制按 Base64/Hex。
    fn load_record_in_publish(
        &mut self,
        record: MqttRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (payload, format) = if let Some(raw) = record.raw_bytes.as_ref() {
            let format = match self.detail_format {
                DetailFormat::Hex => PayloadFormat::Hex,
                DetailFormat::Base64 => PayloadFormat::Base64,
                _ => PayloadFormat::Base64,
            };
            let text = match format {
                PayloadFormat::Hex => raw.iter().map(|b| format!("{b:02x}")).collect::<String>(),
                _ => {
                    use base64::Engine as _;
                    base64::engine::general_purpose::STANDARD.encode(raw)
                }
            };
            (text, format)
        } else {
            let format = if serde_json::from_str::<serde_json::Value>(&record.payload).is_ok() {
                PayloadFormat::Json
            } else {
                PayloadFormat::Plaintext
            };
            (record.payload.to_string(), format)
        };

        self.publish_collapsed = false;
        self.pub_topic.update(cx, |s, cx| {
            s.set_value(record.topic.to_string(), window, cx)
        });
        self.payload
            .update(cx, |s, cx| s.set_value(payload, window, cx));
        let fmt_idx = PayloadFormat::ALL
            .iter()
            .position(|f| *f == format)
            .unwrap_or(0);
        self.payload_format.update(cx, |s, cx| {
            s.set_selected_index(Some(IndexPath::new(fmt_idx)), window, cx)
        });
        let qos_idx = record.qos.min(2) as usize;
        self.pub_qos.update(cx, |s, cx| {
            s.set_selected_index(Some(IndexPath::new(qos_idx)), window, cx)
        });
        self.retain = record.retain;
        self.content_type.update(cx, |s, cx| {
            s.set_value(record.content_type.clone().unwrap_or_default(), window, cx)
        });
        self.msg_expiry.update(cx, |s, cx| {
            s.set_value(
                record
                    .message_expiry_interval
                    .map(|v| v.to_string())
                    .unwrap_or_default(),
                window,
                cx,
            )
        });
        self.response_topic.update(cx, |s, cx| {
            s.set_value(
                record.response_topic.clone().unwrap_or_default(),
                window,
                cx,
            )
        });
        self.correlation_data.update(cx, |s, cx| {
            s.set_value(
                record.correlation_data.clone().unwrap_or_default(),
                window,
                cx,
            )
        });
        let user_properties = record.user_properties.as_ref();
        self.user_props = cx.new(|cx| KvEditor::new("pub", user_properties, false, window, cx));
        self._user_props_sub = cx.subscribe(&self.user_props, |this, _, _: &KvEditorEvent, cx| {
            this.mark_preset_dirty(cx);
        });
        self.show_props = record.content_type.is_some()
            || record.message_expiry_interval.is_some()
            || record.response_topic.is_some()
            || record.correlation_data.is_some()
            || !user_properties.is_empty();
        self.active_preset_id = None;
        self.preset_dirty = false;
        self.preset_picker_open = false;
        self.sync_var_rows(window, cx);
        window.push_notification(Notification::success(i18n::t("msg.loaded_to_publish")), cx);
        cx.notify();
    }

    pub(super) fn render_publish_bar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let pub_topic = self.pub_topic.clone();
        let payload = self.payload.clone();
        let pub_qos = self.pub_qos.clone();
        let payload_format = self.payload_format.clone();
        let content_type = self.content_type.clone();
        let msg_expiry = self.msg_expiry.clone();
        let response_topic = self.response_topic.clone();
        let correlation_data = self.correlation_data.clone();
        let user_props = self.user_props.clone();
        let retain = self.retain;
        let show_props = self.show_props;
        let show_vars = self.show_vars;
        let is_v5 = self.is_v5(cx);

        // 发布预设
        let presets = self
            .with_app(cx, |app| app.presets.clone())
            .unwrap_or_default();
        // 预设可能在管理框里被删除：清掉失效的 active，避免脏状态挂在幽灵预设上
        if let Some(id) = self.active_preset_id.as_ref()
            && !presets.iter().any(|p| &p.id == id)
        {
            self.active_preset_id = None;
            self.preset_dirty = false;
        }
        let active = self.active_preset_id.clone();
        let has_v5 = is_v5 || self.has_v5_values(cx);
        let connected = self.engine.is_connected(&self.conn_id);
        // 当前提取到的占位符数量（仅用于提示，行构建在 sync_var_rows 完成）
        let var_count = extract_placeholder_keys(
            &self.pub_topic.read(cx).value(),
            &self.payload.read(cx).value(),
        )
        .len();

        let mut card = v_flex()
            .w_full()
            .border_t_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().secondary)
            .px_3()
            .py_2()
            .gap_2();

        if !presets.is_empty() {
            card = card.child(self.render_preset_strip(window, &presets, active.as_deref(), cx));
        }

        let preset_entry = presets
            .is_empty()
            .then(|| self.render_preset_entry(window, cx).into_any_element());

        card = card.child(
            h_flex()
                .gap_2()
                .items_center()
                // 主题框内 Enter 直接发送（Ctrl+Enter 走全局 action，任意焦点可用）
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "pub-topic-wrap-{}",
                            self.conn_id
                        )))
                        .flex_1()
                        .min_w(px(0.))
                        .on_key_down(cx.listener(
                            |this, ev: &gpui_kit::KeyDownEvent, window, cx| {
                                if ev.keystroke.key == "enter" && !ev.keystroke.modifiers.control {
                                    cx.stop_propagation();
                                    this.do_publish(window, cx);
                                }
                            },
                        ))
                        .child(Input::new(&pub_topic).small()),
                )
                .child(
                    div()
                        .w(px(92.))
                        .child(named_select(&pub_qos, i18n::t("pub.qos")).small()),
                )
                .child(
                    div().w(px(124.)).child(
                        named_select(&payload_format, i18n::t("pub.payload_format")).small(),
                    ),
                )
                .when_some(preset_entry, |h, el| h.child(el))
                .child({
                    // 变量注入开关：展开/收起内联绑定面板
                    let count = var_count;
                    Button::new("vars-toggle")
                        .icon(IconName::Variable)
                        .ghost()
                        .small()
                        .when(show_vars, |b| b.selected(true))
                        // 负载/主题中没有 {{变量}} 时面板无内容可展开，
                        // 禁用并说明原因，避免点了没反应
                        .disabled(count == 0)
                        .tooltip(if count > 0 {
                            i18n::tf("pub.vars_count", &[("n", &count)])
                        } else {
                            i18n::t("pub.vars_none").to_string()
                        })
                        .accessibility_label(i18n::t("pub.vars").to_string())
                        .on_click(cx.listener(|this, _, window, cx| {
                            if this.show_vars {
                                this.show_vars = false;
                                cx.notify();
                            } else {
                                this.sync_var_rows(window, cx);
                            }
                        }))
                })
                .child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .child(
                            Switch::new("retain")
                                .checked(retain)
                                .accessibility_label(i18n::t("common.retain"))
                                .on_change(cx.listener(|this, v, _, cx| {
                                    this.retain = *v;
                                    this.mark_preset_dirty(cx);
                                    cx.notify();
                                })),
                        )
                        .child(div().text_xs().child(i18n::t("common.retain"))),
                )
                .when(has_v5, |h| {
                    h.child(
                        Button::new("toggle-props")
                            .icon(IconName::SlidersHorizontal)
                            .ghost()
                            .small()
                            .when(show_props, |b| b.selected(true))
                            .tooltip(i18n::t("pub.mqtt5_props"))
                            .accessibility_label(i18n::t("pub.mqtt5_props"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_props = !this.show_props;
                                cx.notify();
                            })),
                    )
                })
                .child(
                    Button::new(SharedString::from(format!("publish-{}", self.conn_id)))
                        .icon(IconName::SendHorizontal)
                        .label(i18n::t("common.send"))
                        .primary()
                        .small()
                        // 未连接时禁用，Ctrl+Enter 路径由 do_publish 内的前置检查兜底
                        .disabled(!connected)
                        .when(!connected, |b| b.tooltip(i18n::t("pub.send_disabled")))
                        .on_click(cx.listener(|this, _, window, cx| this.do_publish(window, cx))),
                )
                // 发布栏抽屉把手：收起整个底部面板
                .child(
                    Button::new("pub-collapse")
                        .icon(IconName::PanelBottom)
                        .ghost()
                        .small()
                        .tooltip(i18n::t("pub.collapse"))
                        .accessibility_label(i18n::t("pub.collapse"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.publish_collapsed = true;
                            cx.notify();
                        })),
                ),
        );

        card = card.child(
            div()
                .id(SharedString::from(format!("payload-wrap-{}", self.conn_id)))
                .h(px(110.))
                .rounded_md()
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().background)
                .p_1()
                // Ctrl+Enter 发送由全局 action 兜底（焦点在本框内也能触发）
                .child(Textarea::new(&payload)),
        );

        // 内联变量绑定面板：仅在展开且已提取到占位符时渲染
        if show_vars && !self.var_rows.is_empty() {
            card = card.child(self.render_vars_panel(cx));
        }

        if show_props && has_v5 {
            let mut panel = v_flex().gap_2().w_full();
            if !is_v5 {
                panel = panel.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(i18n::t("preset.v5_hint")),
                );
            }
            panel = panel
                .child(
                    h_flex()
                        .gap_2()
                        .w_full()
                        .child(
                            div()
                                .w(px(220.))
                                .child(field("Content-Type", Input::new(&content_type).small())),
                        )
                        .child(div().w(px(120.)).child(field(
                            i18n::t("pub.expiry_field"),
                            Input::new(&msg_expiry).small(),
                        )))
                        .child(
                            div().flex_1().min_w(px(0.)).child(field(
                                "Response Topic",
                                Input::new(&response_topic).small(),
                            )),
                        )
                        .child(div().flex_1().min_w(px(0.)).child(field(
                            "Correlation Data",
                            Input::new(&correlation_data).small(),
                        ))),
                )
                .child(user_props.clone());
            card = card.child(panel);
        }
        card
    }

    /// 发布栏顶部的最近使用 chip 条。
    fn render_preset_strip(
        &mut self,
        window: &mut Window,
        presets: &[PublishPreset],
        active: Option<&str>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let dirty = self.preset_dirty;
        let ordered = recent_presets(presets, active, 5);
        let mut chips: Vec<gpui_kit::AnyElement> = Vec::new();
        for p in &ordered {
            let is_active = active == Some(p.id.as_str());
            let is_dirty = is_active && dirty;
            let id = p.id.clone();
            let label = if is_dirty {
                format!("{} •", short_name(&p.name, 10))
            } else {
                short_name(&p.name, 10)
            };
            let tooltip = if p.params.topic.trim().is_empty() {
                p.name.clone()
            } else {
                format!("{}\n{}", p.name, p.params.topic)
            };
            let a11y = if is_dirty {
                i18n::tf("pub.preset_dirty_a11y", &[("name", &p.name)])
            } else {
                p.name.clone()
            };
            let button = Button::new(SharedString::from(format!("preset-chip-{}", p.id)))
                .label(label)
                .ghost()
                .xsmall()
                .when(is_active, |b| b.selected(true))
                .tooltip(tooltip)
                .accessibility_label(a11y)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.preset_picker_open = false;
                    cx.notify();
                    this.request_apply_preset(id.clone(), window, cx);
                }));
            chips.push(button.into_any_element());
            if is_dirty {
                let update = Button::new("preset-update")
                    .icon(IconName::Check)
                    .label(i18n::t("pub.preset_update_short"))
                    .ghost()
                    .xsmall()
                    .tooltip(i18n::tf("pub.preset_update_tip", &[("name", &p.name)]))
                    .accessibility_label(i18n::tf("pub.preset_update_tip", &[("name", &p.name)]))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.update_active_preset(window, cx)),
                    );
                chips.push(update.into_any_element());
            }
        }
        let count = presets.len();
        let all_trigger = Button::new(SharedString::from(format!("preset-all-{}", self.conn_id)))
            .icon(IconName::ChevronDown)
            .label(i18n::tf("pub.preset_all", &[("n", &count.to_string())]))
            .ghost()
            .xsmall()
            .tooltip(i18n::t("pub.preset_menu"))
            .accessibility_label(i18n::t("pub.preset_menu"));
        chips.push(
            self.render_preset_popover(window, all_trigger, cx)
                .into_any_element(),
        );
        h_flex()
            .w_full()
            .gap_1()
            .items_center()
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(i18n::t("pub.presets")),
            )
            .children(chips)
    }

    /// 0 个预设时的入口按钮 + 空态选择器。
    fn render_preset_entry(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let trigger = Button::new(SharedString::from(format!("preset-open-{}", self.conn_id)))
            .icon(IconName::Bookmark)
            .label(i18n::t("pub.presets"))
            .ghost()
            .small()
            .tooltip(i18n::t("pub.preset_menu"))
            .accessibility_label(i18n::t("pub.preset_menu"));
        self.render_preset_popover(window, trigger, cx)
    }

    /// 可搜索选择器浮层；触发按钮由调用方给出。
    fn render_preset_popover(
        &mut self,
        window: &mut Window,
        trigger: Button,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let picker = self.ensure_preset_picker(window, cx);
        let weak_view = cx.weak_entity();
        let picker_for_content = picker.clone();
        let picker_for_open = picker.clone();
        Popover::new(SharedString::from(format!(
            "preset-picker-{}",
            self.conn_id
        )))
        .anchor(gpui_kit::Anchor::BottomLeft)
        .w(px(360.))
        .open(self.preset_picker_open)
        .on_open_change(move |open, window, cx| {
            if let Some(view) = weak_view.upgrade() {
                view.update(cx, |view, cx| {
                    view.preset_picker_open = *open;
                    cx.notify();
                });
            }
            if *open {
                picker_for_open.update(cx, |picker, cx| {
                    picker.reset_for_open(window, cx);
                    picker.focus_search(window, cx);
                });
            }
        })
        .content(move |_, _, _| picker_for_content.clone())
        .trigger(trigger)
    }
}
