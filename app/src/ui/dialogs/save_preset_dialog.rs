//! 「另存为预设」对话框：名称 + 保存摘要 + 重名二次确认。

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{AnyInputState, Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, Subscription, WeakEntity, Window, div, px,
};

use crate::model::{PublishParams, PublishPreset};
use crate::ui::connection_view::ConnectionView;
use crate::ui::i18n;
use crate::ui::widgets::field;

struct SavePresetDialog {
    view: WeakEntity<ConnectionView>,
    name: Entity<InputState>,
    params: PublishParams,
    presets: Vec<PublishPreset>,
    /// 第一次点保存遇到重名时记录 (id, name)；第二次点保存才覆盖
    overwrite: Option<(String, String)>,
    error: Option<SharedString>,
    payload_bytes: usize,
    _name_sub: Subscription,
}

impl SavePresetDialog {
    fn new(
        view: WeakEntity<ConnectionView>,
        name: Entity<InputState>,
        params: PublishParams,
        presets: Vec<PublishPreset>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let _name_sub = cx.subscribe(&name, |this, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.error = None;
                this.overwrite = None;
                cx.notify();
            }
        });
        let handle = AnyInputState::from(name.clone()).focus_handle(cx);
        window.focus(&handle, cx);
        Self {
            view,
            name,
            payload_bytes: params.payload.len(),
            params,
            presets,
            overwrite: None,
            error: None,
            _name_sub,
        }
    }

    fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let name = self.name.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.error = Some(i18n::t("pub.preset_name_required").into());
            self.overwrite = None;
            cx.notify();
            return false;
        }
        let existing = self
            .presets
            .iter()
            .find(|p| p.name == name)
            .map(|p| (p.id.clone(), p.name.clone()));
        if let Some((id, existing_name)) = existing {
            let confirmed = self
                .overwrite
                .as_ref()
                .is_some_and(|(confirmed_id, _)| confirmed_id == &id);
            if !confirmed {
                self.error = None;
                self.overwrite = Some((id, existing_name));
                cx.notify();
                return false;
            }
        }
        let overwrite_id = self.overwrite.as_ref().map(|(id, _)| id.clone());
        let Some(view) = self.view.upgrade() else {
            return true;
        };
        view.update(cx, |view, cx| {
            view.commit_save_preset(name, self.params.clone(), overwrite_id, window, cx);
        });
        true
    }
}

impl Render for SavePresetDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let danger = cx.theme().danger;

        let topic = if self.params.topic.trim().is_empty() {
            "—".to_string()
        } else {
            self.params.topic.clone()
        };
        let summary = v_flex()
            .gap_1()
            .p_2()
            .rounded_md()
            .bg(cx.theme().secondary)
            .child(summary_row(
                i18n::t("pub.preset_summary_topic"),
                topic,
                muted,
            ))
            .child(summary_row(
                i18n::t("pub.preset_summary_payload"),
                i18n::tf(
                    "pub.preset_summary_bytes",
                    &[("n", &self.payload_bytes.to_string())],
                ),
                muted,
            ))
            .child(summary_row(
                i18n::t("pub.preset_summary_format"),
                self.params.payload_format.label().to_string(),
                muted,
            ))
            .child(summary_row(
                i18n::t("pub.preset_summary_qos"),
                format!(
                    "QoS {}{}",
                    self.params.qos,
                    if self.params.retain { " · Retain" } else { "" }
                ),
                muted,
            ));

        let mut body = v_flex()
            .w_full()
            .gap_3()
            .child(field(i18n::t("aliyun.preset_name"), Input::new(&self.name)))
            .child(summary);
        if let Some(err) = self.error.clone() {
            body = body.child(
                div()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(danger.alpha(0.1))
                    .text_color(danger)
                    .text_sm()
                    .child(err),
            );
        }
        if let Some((_, name)) = self.overwrite.clone() {
            body = body.child(
                div()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(border)
                    .text_xs()
                    .child(i18n::tf("pub.preset_overwrite_hint", &[("name", &name)])),
            );
        }
        body
    }
}

fn summary_row(label: &'static str, value: String, muted: gpui_kit::Hsla) -> impl IntoElement {
    h_flex()
        .w_full()
        .gap_3()
        .items_start()
        .child(
            div()
                .w(px(72.))
                .flex_shrink_0()
                .text_xs()
                .text_color(muted)
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_sm()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .child(value),
        )
}

pub fn open(
    view: WeakEntity<ConnectionView>,
    name: Entity<InputState>,
    params: PublishParams,
    presets: Vec<PublishPreset>,
    window: &mut Window,
    cx: &mut App,
) {
    if window.has_active_dialog(cx) {
        return;
    }
    let dialog_view = cx.new(|cx| SavePresetDialog::new(view, name, params, presets, window, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        let body = dialog_view.clone();
        let for_save = dialog_view.clone();
        dialog
            .w(px(460.))
            .title(i18n::t("pub.save_title"))
            .child(body)
            .footer(
                h_flex()
                    .w_full()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("save-preset-cancel")
                            .label(i18n::t("common.cancel"))
                            .outline()
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("save-preset-ok")
                            .label(i18n::t("common.save"))
                            .primary()
                            .on_click(move |_, window, cx| {
                                let close = for_save.update(cx, |d, cx| d.commit(window, cx));
                                if close {
                                    window.close_dialog(cx);
                                }
                            }),
                    ),
            )
    });
}
