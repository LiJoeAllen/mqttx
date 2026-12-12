//! 桥接预设确认框：CLI/MCP 的 `presets.create` 在此过第二道门。
//!
//! 第一道门是设置开关（`allow_cli_preset_management`，默认关），在桥接分发层；
//! 本框是第二道：展示将保存的内容，「保存」后经 `add_publish_preset` 落盘并
//! 放行 RPC，「取消/关闭」回绝请求。同一时刻 `pending_preset` 至多一笔；
//! 若 GUI 正被其它对话框占用，立即回绝并回收暂存，避免 RPC 悬死。

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme as _, StyledExt as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, Hsla, IntoElement, ParentElement as _, SharedString, Styled as _, WeakEntity, Window, div,
    px,
};
use mqttx_core::agent::{AgentError, PresetSummary};

use crate::bridge::PendingPreset;
use crate::model::PublishPreset;
use crate::ui::app::MqttXApp;
use crate::ui::i18n;

/// 将要保存的预设快照：进对话框闭包前拍好全部展示数据。
/// `open_dialog` 的构建闭包是 Fn（可多次调用），快照按 Clone 进入。
#[derive(Clone)]
struct ConfirmSnapshot {
    name: String,
    topic: String,
    qos: u8,
    retain: bool,
    payload_preview: String,
}

impl ConfirmSnapshot {
    fn from_preset(preset: &PublishPreset) -> Self {
        let summary = PresetSummary::from_preset(preset);
        Self {
            name: summary.name,
            topic: summary.topic,
            qos: summary.qos,
            retain: summary.retain,
            payload_preview: summary.payload_preview,
        }
    }

    fn render(self, mono: SharedString, muted: Hsla, muted_bg: Hsla) -> impl IntoElement {
        let qos_chip = if self.retain {
            SharedString::from(format!("Q{} · {}", self.qos, i18n::t("common.retain")))
        } else {
            SharedString::from(format!("Q{}", self.qos))
        };
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_sm()
                            .font_semibold()
                            .overflow_hidden()
                            .child(SharedString::from(self.name)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .bg(muted_bg)
                            .text_color(muted)
                            .child(qos_chip),
                    ),
            )
            .child(label_row(
                "pub.topic_placeholder",
                self.topic,
                mono.clone(),
                muted,
                false,
            ))
            .child(label_row(
                "preset.payload_field",
                self.payload_preview,
                mono,
                muted,
                true,
            ))
    }
}

/// 一行「标签 + 值」。
fn label_row(
    label_key: &'static str,
    value: String,
    mono: SharedString,
    muted: Hsla,
    muted_value: bool,
) -> impl IntoElement {
    h_flex()
        .gap_2()
        .items_start()
        .child(
            div()
                .w(px(64.))
                .flex_none()
                .text_xs()
                .text_color(muted)
                .child(i18n::t(label_key)),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_sm()
                .font_family(mono)
                .when(muted_value, |d| d.text_color(muted))
                .overflow_hidden()
                .child(SharedString::from(value)),
        )
}

/// 弹出确认框。占用冲突时立即回绝暂存中的请求。
pub fn open_confirm(weak: &WeakEntity<MqttXApp>, window: &mut Window, cx: &mut App) {
    let Some(app) = weak.upgrade() else {
        return;
    };
    if window.has_active_dialog(cx) {
        app.update(cx, |app, _cx| {
            if let Some(p) = app.pending_preset.take() {
                let _ = p.reply.send(Err(AgentError::internal(
                    "MQTTX window is busy with another dialog",
                )));
            }
        });
        return;
    }
    let Some(snapshot) = app
        .read(cx)
        .pending_preset
        .as_ref()
        .map(|p| ConfirmSnapshot::from_preset(&p.preset))
    else {
        return;
    };
    let mono = cx.theme().mono_font_family.clone();
    let muted = cx.theme().muted_foreground;
    let muted_bg = cx.theme().muted;

    let ok_app = app.clone();
    let cancel_app = app.clone();
    let saved_name = snapshot.name.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let snapshot = snapshot.clone();
        let mono = mono.clone();
        let ok_app = ok_app.clone();
        let cancel_app = cancel_app.clone();
        let saved_name = saved_name.clone();
        dialog
            .w(px(480.))
            .title(i18n::t("bridge.preset_confirm_title"))
            // 确认是强制的二选一：禁掉右上 X / 点遮罩 / Esc 三个旁路出口，
            // 只留「保存 / 取消」——否则任何旁路关闭都会让 pending_preset
            // 悬死（RPC 超时且暂存位永久占住）
            .close_button(false)
            .overlay_closable(false)
            .keyboard(false)
            .child(snapshot.render(mono, muted, muted_bg))
            .footer(
                h_flex()
                    .w_full()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("bridge-preset-cancel")
                            .label(i18n::t("common.cancel"))
                            .outline()
                            .on_click(move |_, window, cx| {
                                cancel_app.update(cx, |app, _cx| {
                                    if let Some(p) = app.pending_preset.take() {
                                        let _ = p.reply.send(Err(PendingPreset::deny_error()));
                                    }
                                });
                                window.push_notification(
                                    Notification::success(i18n::t("bridge.preset_ignored")),
                                    cx,
                                );
                                window.close_dialog(cx);
                            }),
                    )
                    .child(
                        Button::new("bridge-preset-save")
                            .label(i18n::t("common.save"))
                            .primary()
                            .on_click(move |_, window, cx| {
                                ok_app.update(cx, |app, _cx| {
                                    if let Some(p) = app.pending_preset.take() {
                                        let value = p.summary_json();
                                        let PendingPreset { preset, reply } = p;
                                        app.add_publish_preset(preset);
                                        let _ = reply.send(Ok(value));
                                    }
                                });
                                window.push_notification(
                                    Notification::success(i18n::tf(
                                        "bridge.preset_saved",
                                        &[("name", &saved_name)],
                                    )),
                                    cx,
                                );
                                window.close_dialog(cx);
                            }),
                    ),
            )
    });
}
