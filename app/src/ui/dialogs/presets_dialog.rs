//! 发布预设管理对话框：搜索、新建本地草稿、编辑、复制、删除（二次确认）。
//! 保存按 **id** 更新，name 与其他预设冲突时报错不落盘；模板存原文，发送时才渲染。

use crate::ui::IconName;
use crate::ui::i18n;
use gpui_kit::component::IndexPath;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::resizable::{ResizableState, h_resizable, resizable_panel};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::select::{SelectEvent, SelectState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _, WindowExt as _, h_flex,
    notification::Notification, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, div, px,
};

use crate::model::{PayloadFormat, PublishParams, PublishPreset};
use crate::ui::app::MqttXApp;
use crate::ui::connection_view::presets::unique_name;
use crate::ui::widgets::{
    KvEditor, KvEditorEvent, OptionDelegate, field, make_select, named_select,
};

const QOS: [&str; 3] = ["QoS 0", "QoS 1", "QoS 2"];
const PAYLOAD_FORMATS: [&str; 4] = ["Plaintext", "JSON", "Base64", "Hex"];
/// 列表里 payload 预览的最大字符数（压平换行后截断）
const LIST_PAYLOAD_PREVIEW_CHARS: usize = 24;

struct PresetsDialog {
    app: Entity<MqttXApp>,
    /// 与 `app.presets` 同步的本地工作副本；所有变更经 `persist` 落盘
    presets: Vec<PublishPreset>,
    /// 当前编辑项下标；None = 未选中（或正在编辑新草稿）
    selected: Option<usize>,
    /// 正在编辑尚未保存的新预设
    is_new: bool,
    new_draft: Option<PublishPreset>,
    search: Entity<InputState>,

    name: Entity<InputState>,
    topic: Entity<InputState>,
    payload: Entity<TextareaState>,
    qos: Entity<SelectState<OptionDelegate>>,
    retain: bool,
    payload_format: Entity<SelectState<OptionDelegate>>,
    content_type: Entity<InputState>,
    msg_expiry: Entity<InputState>,
    response_topic: Entity<InputState>,
    correlation_data: Entity<InputState>,
    user_props: Entity<KvEditor>,

    show_v5: bool,
    dirty: bool,
    name_error: Option<SharedString>,
    split_state: Entity<ResizableState>,
    _search_sub: Subscription,
    _field_subs: Vec<Subscription>,
    _user_props_sub: Subscription,
}

/// 列表 payload 预览：换行/制表符压平后截取前 N 字符。
/// 单次遍历、越过上限即返回——预览在 render 里对每条预设执行，
/// 不能为 24 个字符扫描并复制整个 payload（预设模板可达几十 KB）。
fn payload_preview(payload: &str) -> String {
    let mut out = String::new();
    for (n, c) in payload.chars().enumerate() {
        if n == LIST_PAYLOAD_PREVIEW_CHARS {
            out.push('…');
            return out;
        }
        out.push(match c {
            '\n' | '\r' | '\t' => ' ',
            other => other,
        });
    }
    out
}

fn default_new_name(presets: &[PublishPreset]) -> String {
    let base = i18n::t("preset.default_name").to_string();
    if !presets.iter().any(|p| p.name == base) {
        return base;
    }
    let mut n = 2;
    loop {
        let candidate = i18n::tf("preset.default_name_n", &[("n", &n.to_string())]);
        if !presets.iter().any(|p| p.name == candidate) {
            return candidate;
        }
        n += 1;
    }
}

impl PresetsDialog {
    fn new(
        app: Entity<MqttXApp>,
        presets: Vec<PublishPreset>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // 有预设时默认选中第一项并回填表单，避免打开即空白
        let first = presets.first().cloned();
        let selected = if presets.is_empty() { None } else { Some(0) };
        let params = first.as_ref().map(|p| p.params.clone()).unwrap_or_default();

        let name_value = first.as_ref().map(|p| p.name.clone()).unwrap_or_default();
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(i18n::t("pub.preset_name_hint"))
                .default_value(name_value)
        });
        let topic = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(i18n::t("pub.topic_preset_ph"))
                .default_value(params.topic.clone())
        });
        let payload = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(i18n::t("pub.payload_preset_ph"))
                .default_value(params.payload.clone())
        });
        let qos = make_select(&QOS, params.qos.min(2) as usize, window, cx);
        let fmt_idx = PayloadFormat::ALL
            .iter()
            .position(|f| *f == params.payload_format)
            .unwrap_or(0);
        let payload_format = make_select(&PAYLOAD_FORMATS, fmt_idx, window, cx);
        let content_type = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(i18n::t("pub.content_type_ph"))
                .default_value(params.content_type.clone().unwrap_or_default())
        });
        let msg_expiry = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(i18n::t("pub.seconds_hint"))
                .default_value(
                    params
                        .message_expiry_interval
                        .map(|v| v.to_string())
                        .unwrap_or_default(),
                )
        });
        let response_topic = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(i18n::t("pub.response_topic_ph"))
                .default_value(params.response_topic.clone().unwrap_or_default())
        });
        let correlation_data = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(i18n::t("pub.correlation_ph"))
                .default_value(params.correlation_data.clone().unwrap_or_default())
        });
        let user_props =
            cx.new(|cx| KvEditor::new("preset-props", &params.user_properties, false, window, cx));
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder(i18n::t("pub.preset_search_ph")));
        let _search_sub = cx.subscribe(&search, |_, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        });
        let split_state = cx.new(|_| ResizableState::default());

        let mut field_subs = Vec::new();
        field_subs.push(cx.subscribe(&name, |this, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                let value = this.name.read(cx).value().trim().to_string();
                let own_id = this
                    .selected
                    .and_then(|idx| this.presets.get(idx))
                    .map(|p| p.id.clone());
                this.name_error = if !value.is_empty()
                    && this
                        .presets
                        .iter()
                        .any(|p| Some(&p.id) != own_id.as_ref() && p.name == value)
                {
                    Some(i18n::tf("preset.name_exists", &[("name", &value)]).into())
                } else {
                    None
                };
                this.mark_dirty(cx);
                cx.notify();
            }
        }));
        field_subs.push(cx.subscribe(&payload, |this, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.mark_dirty(cx);
            }
        }));
        for entity in [
            &topic,
            &content_type,
            &msg_expiry,
            &response_topic,
            &correlation_data,
        ] {
            field_subs.push(cx.subscribe(entity, |this, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.mark_dirty(cx);
                }
            }));
        }
        field_subs.push(
            cx.subscribe(&qos, |this, _, _: &SelectEvent<OptionDelegate>, cx| {
                this.mark_dirty(cx)
            }),
        );
        field_subs.push(cx.subscribe(
            &payload_format,
            |this, _, _: &SelectEvent<OptionDelegate>, cx| this.mark_dirty(cx),
        ));
        let _user_props_sub = cx.subscribe(&user_props, |this, _, _: &KvEditorEvent, cx| {
            this.mark_dirty(cx);
        });

        Self {
            app,
            presets,
            selected,
            is_new: false,
            new_draft: None,
            search,
            name,
            topic,
            payload,
            qos,
            retain: params.retain,
            payload_format,
            content_type,
            msg_expiry,
            response_topic,
            correlation_data,
            user_props,
            show_v5: false,
            dirty: false,
            name_error: None,
            split_state,
            _search_sub,
            _field_subs: field_subs,
            _user_props_sub,
        }
    }

    fn mark_dirty(&mut self, cx: &mut Context<Self>) {
        if !self.dirty {
            self.dirty = true;
            cx.notify();
        }
    }

    fn has_selection(&self) -> bool {
        self.selected.is_some() || self.is_new
    }

    fn can_save(&self) -> bool {
        self.has_selection()
    }

    /// 把本地工作副本写回 `app.presets` 并落盘（内部调 `save_presets`）。
    fn persist(&self, cx: &mut Context<Self>) {
        let presets = self.presets.clone();
        self.app.update(cx, |a, cx| {
            a.save_presets(presets);
            cx.notify();
        });
    }

    /// 读取表单当前值为发布参数（不渲染模板，存原文）。
    fn collect(&self, cx: &App) -> PublishParams {
        let qos = self.qos.read(cx).selected_value().copied().unwrap_or(0) as u8;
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
            topic: self.topic.read(cx).value().to_string(),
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

    fn set_user_props(
        &mut self,
        pairs: &[(String, String)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.user_props = cx.new(|cx| KvEditor::new("preset-props", pairs, false, window, cx));
        self._user_props_sub = cx.subscribe(&self.user_props, |this, _, _: &KvEditorEvent, cx| {
            this.mark_dirty(cx);
        });
    }

    /// 选中项回填表单，进入编辑态。
    fn load(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.presets.get(idx).cloned() else {
            return;
        };
        self.selected = Some(idx);
        self.is_new = false;
        self.new_draft = None;
        let params = p.params.clone();
        self.name
            .update(cx, |s, cx| s.set_value(p.name, window, cx));
        self.topic
            .update(cx, |s, cx| s.set_value(params.topic.clone(), window, cx));
        self.payload
            .update(cx, |s, cx| s.set_value(params.payload.clone(), window, cx));
        let qos_idx = params.qos.min(2) as usize;
        self.qos.update(cx, |s, cx| {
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
        self.set_user_props(&params.user_properties, window, cx);
        self.dirty = false;
        self.name_error = None;
        cx.notify();
    }

    fn load_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.new_draft.clone() else {
            return;
        };
        self.selected = None;
        self.is_new = true;
        let params = draft.params.clone();
        self.name
            .update(cx, |s, cx| s.set_value(draft.name, window, cx));
        self.topic
            .update(cx, |s, cx| s.set_value(params.topic, window, cx));
        self.payload
            .update(cx, |s, cx| s.set_value(params.payload, window, cx));
        self.qos.update(cx, |s, cx| {
            s.set_selected_index(Some(IndexPath::new(0)), window, cx)
        });
        self.payload_format.update(cx, |s, cx| {
            s.set_selected_index(Some(IndexPath::new(0)), window, cx)
        });
        self.retain = false;
        self.content_type
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.msg_expiry
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.response_topic
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.correlation_data
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.set_user_props(&[], window, cx);
        self.dirty = false;
        self.name_error = None;
        self.show_v5 = false;
        cx.notify();
    }

    /// 清空表单并退出编辑态（删除后无剩余预设时调用）。
    fn clear_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = None;
        self.is_new = false;
        self.new_draft = None;
        self.name.update(cx, |s, cx| s.set_value("", window, cx));
        self.topic.update(cx, |s, cx| s.set_value("", window, cx));
        self.payload.update(cx, |s, cx| s.set_value("", window, cx));
        self.qos.update(cx, |s, cx| {
            s.set_selected_index(Some(IndexPath::new(0)), window, cx)
        });
        self.payload_format.update(cx, |s, cx| {
            s.set_selected_index(Some(IndexPath::new(0)), window, cx)
        });
        self.retain = false;
        self.content_type
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.msg_expiry
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.response_topic
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.correlation_data
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.set_user_props(&[], window, cx);
        self.dirty = false;
        self.name_error = None;
        cx.notify();
    }

    fn create_new_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = default_new_name(&self.presets);
        self.new_draft = Some(PublishPreset::new(name, PublishParams::default()));
        self.load_new(window, cx);
    }

    fn request_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dirty {
            let weak = cx.weak_entity();
            window.open_alert_dialog(cx, move |alert, _, _| {
                let weak = weak.clone();
                alert
                    .centered()
                    .title(i18n::t("preset.discard_title"))
                    .description(i18n::t("preset.discard_desc_new"))
                    .button_props(
                        DialogButtonProps::default()
                            .show_cancel(true)
                            .cancel_text(i18n::t("common.cancel"))
                            .ok_text(i18n::t("preset.discard_ok"))
                            .ok_variant(ButtonVariant::Primary),
                    )
                    .on_ok(move |_, window, cx| {
                        weak.update(cx, |d, cx| d.create_new_now(window, cx)).ok();
                        true
                    })
            });
        } else {
            self.create_new_now(window, cx);
        }
    }

    /// 「保存」：name 校验 + 冲突检查通过后按 id 更新，再落盘。
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.has_selection() {
            window.push_notification(Notification::warning(i18n::t("preset.pick_first")), cx);
            return false;
        }
        let name = self.name.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.name_error = Some(i18n::t("pub.preset_name_required").into());
            cx.notify();
            return false;
        }
        let own_id = self
            .selected
            .and_then(|idx| self.presets.get(idx))
            .map(|p| p.id.clone());
        if self
            .presets
            .iter()
            .any(|p| Some(&p.id) != own_id.as_ref() && p.name == name)
        {
            self.name_error = Some(i18n::tf("preset.name_exists", &[("name", &name)]).into());
            cx.notify();
            return false;
        }
        // 过期秒数输入了但解析失败 → 拒绝保存（与发布路径校验一致）
        let expiry_raw = self.msg_expiry.read(cx).value().to_string();
        let params = self.collect(cx);
        if !expiry_raw.trim().is_empty() && params.message_expiry_interval.is_none() {
            window.push_notification(Notification::warning(i18n::t("pub.expiry_invalid")), cx);
            return false;
        }
        self.name_error = None;
        if self.is_new {
            let Some(mut draft) = self.new_draft.take() else {
                return false;
            };
            draft.name = name.clone();
            draft.params = params;
            self.presets.push(draft);
            self.persist(cx);
            let idx = self.presets.len() - 1;
            self.load(idx, window, cx);
            window.push_notification(
                Notification::success(i18n::tf("preset.saved", &[("name", &name)])),
                cx,
            );
            return true;
        }
        let Some(idx) = self.selected else {
            return false;
        };
        if let Some(p) = self.presets.get_mut(idx) {
            p.name = name.clone();
            p.params = params;
        }
        self.persist(cx);
        self.dirty = false;
        self.load(idx, window, cx);
        window.push_notification(
            Notification::success(i18n::tf("preset.saved", &[("name", &name)])),
            cx,
        );
        true
    }

    fn duplicate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(idx) = self.selected else {
            return;
        };
        let Some(p) = self.presets.get(idx).cloned() else {
            return;
        };
        let base = i18n::tf("preset.copy_name", &[("name", &p.name)]);
        let existing: Vec<String> = self.presets.iter().map(|p| p.name.clone()).collect();
        let name = unique_name(&base, &existing);
        let mut copy = PublishPreset::new(name.clone(), p.params.clone());
        copy.last_used_at = None;
        self.presets.push(copy);
        self.persist(cx);
        let new_idx = self.presets.len() - 1;
        self.load(new_idx, window, cx);
        window.push_notification(
            Notification::success(i18n::tf("preset.duplicated", &[("name", &name)])),
            cx,
        );
    }

    fn request_load(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected == Some(idx) && !self.is_new {
            return;
        }
        if self.dirty {
            let weak = cx.weak_entity();
            window.open_alert_dialog(cx, move |alert, _, _| {
                let weak = weak.clone();
                let idx = idx;
                alert
                    .centered()
                    .title(i18n::t("preset.discard_title"))
                    .description(i18n::t("preset.discard_desc_switch"))
                    .button_props(
                        DialogButtonProps::default()
                            .show_cancel(true)
                            .cancel_text(i18n::t("common.cancel"))
                            .ok_text(i18n::t("preset.discard_ok"))
                            .ok_variant(ButtonVariant::Primary),
                    )
                    .on_ok(move |_, window, cx| {
                        weak.update(cx, |d, cx| d.load(idx, window, cx)).ok();
                        true
                    })
            });
        } else {
            self.load(idx, window, cx);
        }
    }

    /// 关闭前检查 dirty；有修改时弹确认并返回 false。
    fn can_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.dirty {
            return true;
        }
        let weak = cx.weak_entity();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let weak = weak.clone();
            alert
                .centered()
                .title(i18n::t("preset.discard_title"))
                .description(i18n::t("preset.discard_desc_close"))
                .button_props(
                    DialogButtonProps::default()
                        .show_cancel(true)
                        .cancel_text(i18n::t("common.cancel"))
                        .ok_text(i18n::t("preset.discard_ok"))
                        .ok_variant(ButtonVariant::Primary),
                )
                .on_ok(move |_, _, cx| {
                    weak.update(cx, |d, cx| {
                        d.dirty = false;
                        cx.notify();
                    })
                    .ok();
                    true
                })
        });
        false
    }

    /// 「删除」：`open_alert_dialog` 二次确认后从列表移除并落盘。
    fn ask_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(idx) = self.selected else {
            return;
        };
        let pid = self.presets[idx].id.clone();
        let pname = self.presets[idx].name.clone();
        let weak = cx.weak_entity();
        // 与发布预设下拉的删除确认保持一致：不可撤销操作先弹二次确认
        window.open_alert_dialog(cx, move |alert, _, _| {
            let weak = weak.clone();
            let pid = pid.clone();
            let pname = pname.clone();
            alert
                .centered()
                .title(i18n::t("pub.delete_title"))
                .description(i18n::tf("pub.delete_confirm", &[("name", &pname)]))
                .button_props(
                    DialogButtonProps::default()
                        .show_cancel(true)
                        .cancel_text(i18n::t("common.cancel"))
                        .ok_text(i18n::t("common.delete"))
                        .ok_variant(ButtonVariant::Danger),
                )
                .on_ok(move |_, window, cx| {
                    weak.update(cx, |d, cx| {
                        d.presets.retain(|p| p.id != pid);
                        d.persist(cx);
                        if d.presets.is_empty() {
                            d.selected = None;
                            d.clear_form(window, cx);
                        } else {
                            // 删除后选中项前移，取原位置（越界则取最后一项）
                            let next = idx.min(d.presets.len() - 1);
                            d.load(next, window, cx);
                        }
                    })
                    .ok();
                    true
                })
        });
    }
}

impl Render for PresetsDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let selected_bg = cx.theme().accent.alpha(0.12);
        let hover_bg = cx.theme().muted;
        let badge_bg = cx.theme().secondary;
        let warning = cx.theme().warning;
        let warning_bg = warning.alpha(0.15);
        let mono_font = cx.theme().mono_font_family.clone();
        let query = self.search.read(cx).value().to_lowercase();
        let filtered: Vec<usize> = self
            .presets
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                query.is_empty()
                    || p.name.to_lowercase().contains(&query)
                    || p.params.topic.to_lowercase().contains(&query)
            })
            .map(|(i, _)| i)
            .collect();

        // 左：预设列表（name + topic + 徽章 + payload 预览；空态提示）
        let mut list = v_flex().gap_0p5();
        if self.is_new {
            // 新草稿行跟随表单实时值，避免列表里一直显示默认名
            let draft_name = self.name.read(cx).value().to_string();
            let draft_topic = self.topic.read(cx).value().to_string();
            if query.is_empty()
                || draft_name.to_lowercase().contains(&query)
                || draft_topic.to_lowercase().contains(&query)
            {
                list = list.child(
                    div()
                        .id("preset-list-new")
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(selected_bg)
                        .child(
                            v_flex()
                                .gap_0p5()
                                .child(
                                    h_flex()
                                        .gap_1()
                                        .items_center()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w(px(0.))
                                                .text_sm()
                                                .overflow_hidden()
                                                .text_ellipsis()
                                                .whitespace_nowrap()
                                                .child(draft_name),
                                        )
                                        .child(
                                            div()
                                                .px_1()
                                                .py_0p5()
                                                .rounded_sm()
                                                .bg(warning_bg)
                                                .text_xs()
                                                .text_color(warning)
                                                .child(i18n::t("preset.unsaved")),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .child(draft_topic),
                                ),
                        ),
                );
            }
        }
        if !self.presets.is_empty() && filtered.is_empty() {
            list = list.child(
                v_flex().p_3().items_center().child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child(i18n::t("pub.preset_no_match")),
                ),
            );
        } else if self.presets.is_empty() && !self.is_new {
            list = list.child(
                v_flex()
                    .p_3()
                    .gap_1()
                    .items_center()
                    .child(
                        gpui_kit::component::Icon::new(IconName::Bookmark)
                            .text_color(cx.theme().muted_foreground),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(muted)
                            .text_center()
                            .child(i18n::t("preset.empty")),
                    ),
            );
        }
        for i in filtered {
            let p = &self.presets[i];
            let selected = self.selected == Some(i) && !self.is_new;
            let name = p.name.clone();
            let topic = p.params.topic.clone();
            let preview = payload_preview(&p.params.payload);
            let qos = p.params.qos;
            let retain = p.params.retain;
            let format = p.params.payload_format.label();
            list = list.child(
                div()
                    .id(("preset-list-item", i))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .when(selected, |d| d.bg(selected_bg))
                    .when(!selected, |d| d.hover(move |this| this.bg(hover_bg)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.request_load(i, window, cx);
                    }))
                    .child(
                        v_flex()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.))
                                            .text_sm()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .child(name),
                                    )
                                    .child(badge(format!("QoS {qos}"), badge_bg, muted))
                                    .when(retain, |h| h.child(badge("Retain", badge_bg, muted)))
                                    .child(badge(format, badge_bg, muted)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(topic),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(mono_font.clone())
                                    .text_color(muted)
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(preview),
                            ),
                    ),
            );
        }

        // 右：编辑表单（不渲染模板，全部存原文）
        let retain = self.retain;
        let v5_count = [
            self.content_type.read(cx).value(),
            self.msg_expiry.read(cx).value(),
            self.response_topic.read(cx).value(),
            self.correlation_data.read(cx).value(),
        ]
        .iter()
        .filter(|s| !s.trim().is_empty())
        .count()
            + self.user_props.read(cx).pairs(cx).len();
        let mut form = v_flex()
            .flex_1()
            .min_w(px(0.))
            .gap_2()
            .child(field(i18n::t("aliyun.preset_name"), Input::new(&self.name)))
            .when_some(self.name_error.clone(), |v, err| {
                v.child(div().text_sm().text_color(cx.theme().danger).child(err))
            })
            .child(field(
                i18n::t("pub.topic_placeholder"),
                Input::new(&self.topic),
            ))
            .child(field(
                i18n::t("preset.payload_field"),
                Textarea::new(&self.payload).h(px(140.)),
            ))
            .child(
                h_flex()
                    .gap_2()
                    .child(div().w(px(110.)).child(field(
                        "QoS",
                        named_select(&self.qos, i18n::t("pub.qos")).small(),
                    )))
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .pt_4()
                            .child(
                                Switch::new("preset-retain")
                                    .checked(retain)
                                    .accessibility_label(i18n::t("common.retain"))
                                    .on_change(cx.listener(|this, v, _, cx| {
                                        this.retain = *v;
                                        this.mark_dirty(cx);
                                        cx.notify();
                                    })),
                            )
                            .child(div().text_sm().child(i18n::t("common.retain"))),
                    )
                    .child(
                        div().flex_1().min_w(px(0.)).child(field(
                            i18n::t("preset.payload_format"),
                            named_select(&self.payload_format, i18n::t("preset.payload_format"))
                                .small(),
                        )),
                    ),
            )
            .child(div().h(px(1.)).bg(cx.theme().border).w_full())
            .child(
                Button::new("preset-v5-toggle")
                    .icon(if self.show_v5 {
                        IconName::ChevronUp
                    } else {
                        IconName::ChevronDown
                    })
                    .label(i18n::tf(
                        "preset.v5_props_count",
                        &[("n", &v5_count.to_string())],
                    ))
                    .ghost()
                    .xsmall()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_v5 = !this.show_v5;
                        cx.notify();
                    })),
            );
        if self.show_v5 {
            form = form
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(i18n::t("preset.v5_hint")),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().min_w(px(0.)).child(field(
                            "Content-Type",
                            Input::new(&self.content_type).small(),
                        )))
                        .child(div().w(px(120.)).child(field(
                            i18n::t("pub.expiry_field"),
                            Input::new(&self.msg_expiry).small(),
                        ))),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().min_w(px(0.)).child(field(
                            "Response Topic",
                            Input::new(&self.response_topic).small(),
                        )))
                        .child(div().flex_1().min_w(px(0.)).child(field(
                            "Correlation Data",
                            Input::new(&self.correlation_data).small(),
                        ))),
                )
                .child(field(i18n::t("preset.user_props"), self.user_props.clone()));
        }

        // 左：列表 + 新建（可拖动宽度）
        let left = v_flex()
            .w_full()
            .min_w(px(0.))
            .gap_1()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .child(i18n::t("preset.section")),
                            )
                            .when(self.dirty, |h| {
                                h.child(badge(i18n::t("preset.unsaved"), warning_bg, warning))
                            }),
                    )
                    .child(
                        Button::new("preset-new")
                            .icon(IconName::Plus)
                            .label(i18n::t("common.new"))
                            .ghost()
                            .xsmall()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.request_new(window, cx);
                            })),
                    ),
            )
            .child(Input::new(&self.search).small().w_full())
            .child(div().text_xs().text_color(muted).child(i18n::tf(
                "preset.count",
                &[("n", &self.presets.len().to_string())],
            )))
            .child(
                v_flex()
                    .id("preset-list")
                    .gap_0p5()
                    .max_h(px(460.))
                    .overflow_y_scrollbar()
                    .child(list),
            );
        let list_width = self.app.read(cx).presets_list_width();
        let app_entity = self.app.clone();
        h_resizable("preset-manager-split")
            .with_state(&self.split_state)
            .on_resize(move |state, _, cx| {
                if let Some(size) = state.read(cx).sizes().first() {
                    let width = size.as_f32();
                    app_entity.update(cx, |app, cx| {
                        app.set_presets_list_width(width);
                        cx.notify();
                    });
                }
            })
            .child(
                resizable_panel()
                    .size(px(list_width))
                    .size_range(
                        px(crate::ui::app::PRESETS_LIST_WIDTH_MIN)
                            ..px(crate::ui::app::PRESETS_LIST_WIDTH_MAX),
                    )
                    .fixed()
                    .pr_3()
                    .child(left),
            )
            // 右：表单
            .child(resizable_panel().child(form))
    }
}

fn badge(
    label: impl Into<SharedString>,
    bg: gpui_kit::Hsla,
    fg: gpui_kit::Hsla,
) -> impl IntoElement {
    let label: SharedString = label.into();
    div()
        .px_1()
        .py_0p5()
        .rounded_sm()
        .bg(bg)
        .text_color(fg)
        .text_xs()
        .child(label)
}

pub fn open(app: Entity<MqttXApp>, window: &mut Window, cx: &mut App) {
    // 对话框是栈式叠加：标题栏菜单、快捷键、行内按钮等多个入口都会调 open，
    // 不加守卫会压入第二个模态，同 id 的控件在两层之间串台
    if window.has_active_dialog(cx) {
        return;
    }
    let presets = app.read(cx).presets.clone();
    let dialog_view: Entity<PresetsDialog> =
        cx.new(|cx| PresetsDialog::new(app, presets, window, cx));
    window.open_dialog(cx, move |dialog, _, cx| {
        let body = dialog_view.clone();
        let for_save = dialog_view.clone();
        let for_delete = dialog_view.clone();
        let for_copy = dialog_view.clone();
        let for_cancel = dialog_view.clone();
        let for_close = dialog_view.clone();
        let has_selection = dialog_view.read(cx).selected.is_some();
        let can_save = dialog_view.read(cx).can_save();
        dialog
            .w(px(880.))
            .title(i18n::t("preset.manage_title"))
            .close_button(false)
            .overlay_closable(false)
            .on_cancel(move |_, window, cx| for_cancel.update(cx, |d, cx| d.can_close(window, cx)))
            .child(body)
            .footer(
                h_flex()
                    .w_full()
                    .justify_between()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("preset-copy")
                                    .icon(IconName::Copy)
                                    .label(i18n::t("preset.duplicate"))
                                    .ghost()
                                    .disabled(!has_selection)
                                    .on_click(move |_, window, cx| {
                                        for_copy.update(cx, |d, cx| d.duplicate(window, cx));
                                    }),
                            )
                            .child(
                                Button::new("preset-delete")
                                    .icon(IconName::Trash)
                                    .label(i18n::t("common.delete"))
                                    .danger()
                                    .outline()
                                    .disabled(!has_selection)
                                    .on_click(move |_, window, cx| {
                                        for_delete.update(cx, |d, cx| d.ask_delete(window, cx));
                                    }),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("preset-close")
                                    .label(i18n::t("common.cancel"))
                                    .outline()
                                    .on_click(move |_, window, cx| {
                                        let can =
                                            for_close.update(cx, |d, cx| d.can_close(window, cx));
                                        if can {
                                            window.close_dialog(cx);
                                        }
                                    }),
                            )
                            .child(
                                Button::new("preset-save")
                                    .label(i18n::t("common.save"))
                                    .primary()
                                    .disabled(!can_save)
                                    .on_click(move |_, window, cx| {
                                        for_save.update(cx, |d, cx| d.save(window, cx));
                                    }),
                            ),
                    ),
            )
    });
}
