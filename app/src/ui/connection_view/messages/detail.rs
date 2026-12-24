//! 右侧详情面板：选中消息的完整负载、元信息、v5 属性与复制操作。

use gpui_kit::base::SelectableText;
use gpui_kit::component::button::{Button, ButtonGroup};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{ClipboardItem, Context, IntoElement, SharedString, div, px};

use crate::model::MqttRecord;
use crate::ui::widgets::format_time;

use super::super::util::{details_copy_text, format_payload_detail};
use super::*;

/// 选中消息的详情面板：列表点击后出现在右侧，Esc / 关闭按钮收起。
pub(super) fn render_detail(
    view: &ConnectionView,
    record: &MqttRecord,
    cx: &mut Context<ConnectionView>,
) -> impl IntoElement {
    let border = cx.theme().border;
    let muted = cx.theme().muted_foreground;
    let mono = cx.theme().mono_font_family.clone();
    let received = matches!(record.direction, Direction::Received);
    let seq = record.seq;
    let size_bytes = record
        .raw_bytes
        .as_ref()
        .map_or(record.payload.len(), |b| b.len());
    let full_time = {
        use chrono::TimeZone as _;
        match chrono::Local.timestamp_millis_opt(record.timestamp) {
            chrono::LocalResult::Single(t) => t.format("%Y-%m-%d %H:%M:%S%.3f").to_string(),
            _ => format_time(record.timestamp, true),
        }
    };

    // ── 头部：主题 + 复制主题/负载/详情 + 关闭 ─────────────────────────────
    let topic = record.topic.to_string();
    let record_for_use = record.clone();
    let copy_payload = record.payload.clone();
    let copy_detail = details_copy_text(record, true);
    let header = h_flex()
        .w_full()
        .h_9()
        .px_2()
        .gap_1()
        .items_center()
        .border_b_1()
        .border_color(border)
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden()
                .text_ellipsis()
                .text_sm()
                .font_semibold()
                .font_family(mono.clone())
                .child(record.topic.to_string()),
        )
        .child(
            Button::new(SharedString::from(format!("detail-use-{seq}")))
                .icon(IconName::SendHorizontal)
                .ghost()
                .xsmall()
                .tooltip(i18n::t("msg.use_in_publish"))
                .accessibility_label(i18n::t("msg.use_in_publish"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.request_use_record_in_publish(record_for_use.clone(), window, cx);
                })),
        )
        .child(
            Button::new(SharedString::from(format!("detail-copy-topic-{seq}")))
                .icon(IconName::Copy)
                .ghost()
                .xsmall()
                .tooltip(i18n::t("msg.copy_topic"))
                .accessibility_label(i18n::t("msg.copy_topic"))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    cx.write_to_clipboard(ClipboardItem::new_string(topic.clone()));
                    window
                        .push_notification(Notification::success(i18n::t("msg.topic_copied")), cx);
                }),
        )
        .child(
            Button::new(SharedString::from(format!("detail-copy-payload-{seq}")))
                .icon(IconName::Copy)
                .ghost()
                .xsmall()
                .tooltip(i18n::t("msg.copy_payload"))
                .accessibility_label(i18n::t("msg.copy_payload"))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    cx.write_to_clipboard(ClipboardItem::new_string(copy_payload.to_string()));
                    window.push_notification(
                        Notification::success(i18n::t("msg.payload_copied")),
                        cx,
                    );
                }),
        )
        .child(
            Button::new(SharedString::from(format!("detail-copy-detail-{seq}")))
                .icon(IconName::Copy)
                .ghost()
                .xsmall()
                .tooltip(i18n::t("msg.copy_details"))
                .accessibility_label(i18n::t("msg.copy_details"))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    cx.write_to_clipboard(ClipboardItem::new_string(copy_detail.clone()));
                    window.push_notification(
                        Notification::success(i18n::t("msg.details_copied")),
                        cx,
                    );
                }),
        )
        .child(
            Button::new(SharedString::from(format!("detail-close-{seq}")))
                .icon(IconName::Close)
                .ghost()
                .xsmall()
                .tooltip(i18n::t("msg.detail_close"))
                .accessibility_label(i18n::t("msg.detail_close"))
                .on_click(cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.close_detail(cx);
                })),
        );

    // ── 元信息 ────────────────────────────────────────────────────────────
    let direction_label = if received {
        i18n::t("dir.received")
    } else {
        i18n::t("dir.published")
    };
    let mut meta = h_flex().w_full().flex_wrap().gap_1().px_2().py_1();
    for (label, tone) in [
        (
            direction_label.to_string(),
            if received {
                cx.theme().primary
            } else {
                cx.theme().success
            },
        ),
        (format!("QoS {}", record.qos), muted),
    ] {
        meta = meta.child(
            div()
                .px_1p5()
                .py_0p5()
                .rounded_sm()
                .bg(tone.alpha(0.12))
                .text_xs()
                .text_color(tone)
                .child(label),
        );
    }
    if record.retain {
        meta = meta.child(
            div()
                .px_1p5()
                .py_0p5()
                .rounded_sm()
                .bg(cx.theme().warning.alpha(0.15))
                .text_xs()
                .text_color(cx.theme().warning)
                .child("retain"),
        );
    }
    for text in [full_time.clone(), format!("{size_bytes} B")] {
        meta = meta.child(
            div()
                .px_1p5()
                .py_0p5()
                .rounded_sm()
                .bg(cx.theme().muted)
                .text_xs()
                .text_color(muted)
                .font_family(mono.clone())
                .child(text),
        );
    }
    if record.payload_truncated {
        meta = meta.child(
            div()
                .px_1p5()
                .py_0p5()
                .rounded_sm()
                .bg(cx.theme().warning.alpha(0.15))
                .text_xs()
                .text_color(cx.theme().warning)
                .child(i18n::tf(
                    "msg.truncated",
                    &[("n", &(MAX_PAYLOAD_RETAIN / 1024))],
                )),
        );
    }

    // ── 负载：格式切换 + 内容 + 复制 ──────────────────────────────────────
    let fmt = view.detail_format;
    let detail_text = format_payload_detail(&record.payload, record.raw_bytes.as_deref(), fmt);
    let fmt_group = ButtonGroup::new(SharedString::from(format!("detail-fmt-{seq}")))
        .compact()
        .children(
            [
                DetailFormat::Auto,
                DetailFormat::Text,
                DetailFormat::Hex,
                DetailFormat::Base64,
            ]
            .into_iter()
            .map(|f| {
                Button::new(SharedString::from(format!(
                    "detail-fmt-btn-{}-{}",
                    seq,
                    f.index()
                )))
                .label(i18n::t(f.label()))
                .small()
                .selected(f == fmt)
            }),
        )
        .on_click(cx.listener(|this, ixs: &Vec<usize>, _, cx| {
            cx.stop_propagation();
            if let Some(&i) = ixs.first() {
                this.detail_format = DetailFormat::from_index(i);
                cx.notify();
            }
        }));

    let payload_toolbar = h_flex().w_full().gap_1().items_center().child(fmt_group);

    // ── v5 属性 ───────────────────────────────────────────────────────────
    let mut props = v_flex().gap_1().px_2().pb_2();
    if !record.user_properties.is_empty() {
        let kv: String = record
            .user_properties
            .iter()
            .map(|(k, v)| format!("{k} = {v}"))
            .collect::<Vec<_>>()
            .join("\n");
        props = props
            .child(
                div()
                    .text_sm()
                    .font_semibold()
                    .child(i18n::t("preset.user_props")),
            )
            .child(
                div()
                    .font_family(mono.clone())
                    .text_xs()
                    .overflow_hidden()
                    .child(SelectableText::new(
                        SharedString::from(format!("detail-props-user-{seq}")),
                        kv,
                    )),
            );
    }
    for (idx, (label, value)) in [
        ("Content-Type", record.content_type.clone()),
        ("Response Topic", record.response_topic.clone()),
        ("Correlation Data", record.correlation_data.clone()),
        (
            i18n::t("msg.expiry"),
            record
                .message_expiry_interval
                .map(|v| i18n::tf("msg.seconds", &[("n", &v)])),
        ),
        (
            i18n::t("sub.identifier_field"),
            record.subscription_identifier.map(|v| v.to_string()),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        if let Some(v) = value {
            props = props.child(
                h_flex()
                    .gap_1()
                    .text_xs()
                    .child(div().text_color(muted).child(format!("{label}:")))
                    .child(div().font_family(mono.clone()).child(SelectableText::new(
                        SharedString::from(format!("detail-props-value-{seq}-{idx}")),
                        v,
                    ))),
            );
        }
    }

    v_flex()
        .track_focus(&view.detail_focus)
        .on_key_down(cx.listener(|this, ev: &gpui_kit::KeyDownEvent, _, cx| {
            // Esc 关闭详情（焦点由点行动作交给本面板）
            if ev.keystroke.key == "escape" {
                cx.stop_propagation();
                this.close_detail(cx);
            }
        }))
        .h_full()
        .w_full()
        .min_w(px(0.))
        .overflow_hidden()
        .bg(cx.theme().background)
        .child(header)
        .child(meta)
        .child(payload_toolbar)
        .child(
            div()
                .flex_1()
                .min_h(px(0.))
                .mx_2()
                .mb_2()
                .p_2()
                .rounded_md()
                .bg(cx.theme().background)
                .border_1()
                .border_color(border)
                .overflow_y_scrollbar()
                .font_family(mono.clone())
                .text_sm()
                .child(SelectableText::new(
                    SharedString::from(format!("detail-payload-{seq}")),
                    detail_text,
                )),
        )
        .when(
            !record.user_properties.is_empty() || has_v5_props(record),
            |v| v.child(props),
        )
}

/// 是否携带任意 v5 扩展属性（用户属性之外）。
fn has_v5_props(record: &MqttRecord) -> bool {
    record.content_type.is_some()
        || record.response_topic.is_some()
        || record.correlation_data.is_some()
        || record.message_expiry_interval.is_some()
        || record.subscription_identifier.is_some()
}
