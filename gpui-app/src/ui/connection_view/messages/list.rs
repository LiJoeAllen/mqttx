//! 消息列表：固定列头 + 单行虚拟滚动（MessageScroller，底部跟随）。

use std::rc::Rc;

use gpui_kit::SharedString;
use gpui_kit::StyleRefinement;
use gpui_kit::WeakEntity;
use gpui_kit::component::message_scroller::MessageScroller;

use crate::model::{Direction, MqttRecord, Subscription};
use crate::ui::widgets::format_time;

use super::super::util::pick_subscription_color;
use super::*;

/// 行高固定 32px：单行扫读并留出一档呼吸感（正文 sm / 元数据 xs），
/// 负载细节在右侧详情面板查看。
pub(super) const ROW_HEIGHT: f32 = 32.0;

/// 列头 + 虚拟滚动列表；空列表渲染空状态。
pub(super) fn render_list(
    view: &ConnectionView,
    cx: &mut Context<ConnectionView>,
) -> gpui_kit::AnyElement {
    let count = view.visible.borrow().len();
    let query = view.filter.read(cx).value().to_lowercase();
    let filtering =
        !query.is_empty() || view.sub_filter.is_some() || view.msg_dir != DirFilter::All;

    let header = render_header(cx);
    if count == 0 {
        return v_flex()
            .flex_1()
            .min_h(px(0.))
            .child(header)
            .child(
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .p_4()
                    .child(
                        div()
                            .size(px(56.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .bg(cx.theme().muted)
                            .child(
                                gpui_kit::component::Icon::new(IconName::MailOpen)
                                    .size_6()
                                    .text_color(cx.theme().muted_foreground),
                            ),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(if filtering {
                                i18n::t("msg.no_match")
                            } else {
                                i18n::t("msg.empty")
                            }),
                    ),
            )
            .into_any_element();
    }

    let conn = view.conn_id.clone();
    let subs: Rc<Vec<Subscription>> = Rc::new(
        view.with_app(cx, |app| {
            app.subscriptions
                .iter()
                .filter(|s| s.connection_id == conn)
                .cloned()
                .collect()
        })
        .unwrap_or_default(),
    );
    let show_millis = view
        .with_app(cx, |app| app.settings.show_millis)
        .unwrap_or(true);
    let records = view.visible.clone();
    let weak = cx.entity().downgrade();
    let selected = view.selected;

    let list = MessageScroller::new(
        SharedString::from(format!("msg-scroller-{}", view.conn_id)),
        view.scroller.clone(),
        move |ix, _, cx| {
            let Some(record) = records.borrow().get(ix).cloned() else {
                return div().h(px(ROW_HEIGHT)).into_any_element();
            };
            let sub_color = pick_subscription_color(&subs, &record.topic);
            render_row(
                cx,
                &record,
                selected == Some(record.seq),
                sub_color,
                show_millis,
                weak.clone(),
            )
            .into_any_element()
        },
    )
    .jump_button(true)
    .with_jump_button_label(i18n::t("msg.back_to_latest"))
    // 覆盖 MessageScroller 聊天流默认的行内边距（px_3 + pb_8），
    // 让行距回到固定的 28px，并与列头的 px_2 对齐
    .with_row_style(StyleRefinement::default().px(px(0.)).pb(px(0.)))
    .scrollbar(true);

    v_flex()
        .flex_1()
        .min_h(px(0.))
        .child(header)
        .child(list)
        .into_any_element()
}

/// 与消息行共用同一列宽的固定列头。
fn render_header(cx: &Context<ConnectionView>) -> impl IntoElement {
    let muted = cx.theme().muted_foreground;
    h_flex()
        .h(px(26.))
        .px_2()
        .gap_2()
        .items_center()
        .border_b_1()
        .border_color(cx.theme().border)
        .text_xs()
        .text_color(muted)
        // 与行首的 3px 订阅色条占位对齐
        .child(div().w(px(3.)).flex_none())
        .child(column_time().child(i18n::t("msg.col_time")))
        .child(column_dir().child("↕"))
        .child(column_topic().child(i18n::t("msg.col_topic")))
        .child(column_qos().child(i18n::t("msg.col_qos")))
        .child(column_size().child(i18n::t("msg.col_size")))
        .child(column_preview().child(i18n::t("msg.col_payload")))
}

/// 单行消息：时间/方向/主题/QoS/大小/负载预览，点击选中并打开详情。
pub(super) fn render_row(
    cx: &gpui_kit::App,
    record: &MqttRecord,
    selected: bool,
    sub_color: Option<f32>,
    show_millis: bool,
    weak: WeakEntity<ConnectionView>,
) -> impl IntoElement {
    let border = cx.theme().border;
    let muted = cx.theme().muted_foreground;
    let mono = cx.theme().mono_font_family.clone();
    let received = matches!(record.direction, Direction::Received);
    let accent = if received {
        cx.theme().primary
    } else {
        cx.theme().success
    };
    let seq = record.seq;
    let size_bytes = record
        .raw_bytes
        .as_ref()
        .map_or(record.payload.len(), |b| b.len());

    let label = format!(
        "{} {} {} Q{}",
        if received {
            i18n::t("dir.received")
        } else {
            i18n::t("dir.published")
        },
        record.topic,
        format_time(record.timestamp, show_millis),
        record.qos
    );

    h_flex()
        .id(SharedString::from(format!("msg-row-{}", seq)))
        .w_full()
        .h(px(ROW_HEIGHT))
        .px_2()
        .gap_2()
        .items_center()
        .border_b_1()
        .border_color(border)
        .cursor_pointer()
        .when(selected, |row| row.bg(cx.theme().accent.alpha(0.12)))
        .hover(move |row| row.bg(cx.theme().muted))
        // 左侧订阅色条：无订阅色时保持透明占位，保证列对齐
        .child(
            div()
                .w(px(3.))
                .h(px(ROW_HEIGHT - 6.))
                .rounded_full()
                .when_some(sub_color, |bar, hue| bar.bg(hue_color(hue))),
        )
        .child(
            div()
                .w(px(80.))
                .flex_none()
                .text_xs()
                .text_color(muted)
                .font_family(mono.clone())
                .child(format_time(record.timestamp, show_millis)),
        )
        .child(
            div().w(px(16.)).flex_none().flex().justify_center().child(
                gpui_kit::component::Icon::new(if received {
                    IconName::ArrowDown
                } else {
                    IconName::ArrowUp
                })
                .size_3()
                .text_color(accent),
            ),
        )
        .child(
            column_topic()
                .overflow_hidden()
                .text_ellipsis()
                .text_sm()
                .font_family(mono.clone())
                .when_some(sub_color, |t, hue| t.text_color(hue_color(hue)))
                .child(record.topic.to_string()),
        )
        .child(
            div()
                .w(px(30.))
                .flex_none()
                .text_xs()
                .text_color(muted)
                .font_family(mono.clone())
                .child(format!("Q{}", record.qos)),
        )
        .child(
            div()
                .w(px(52.))
                .flex_none()
                .text_xs()
                .text_color(if record.payload_truncated {
                    cx.theme().warning
                } else {
                    muted
                })
                .font_family(mono.clone())
                // 与列头的右对齐保持一致，数字按个位对齐便于扫读
                .text_right()
                .child(if record.payload_truncated {
                    format!("{}+ B", size_bytes)
                } else {
                    format!("{} B", size_bytes)
                }),
        )
        .child(
            column_preview()
                .overflow_hidden()
                .text_ellipsis()
                .text_sm()
                .text_color(muted)
                .font_family(mono.clone())
                .child(record.preview.to_string()),
        )
        .accessibility_id(label.clone())
        .aria_label(label)
        .role(gpui_kit::Role::Button)
        .on_click(move |_, window, cx| {
            if let Some(view) = weak.upgrade() {
                view.update(cx, |this, cx| {
                    this.select_message(seq, cx);
                    // 焦点交给详情面板：Esc 在面板内直接关闭，不依赖鼠标
                    if this.detail_record.is_some() {
                        window.focus(&this.detail_focus, cx);
                    }
                });
            }
        })
}

// ─── 列宽（列头与行共用） ─────────────────────────────────────────────────────

/// 可伸缩列：`flex_basis(0)` 不能省。默认 `basis: auto` 会先按单元格内容
/// 计算基础宽度，列头（短标签）与数据行（长主题/负载）因此得到不同的列边界，
/// 表现为表头 QoS/大小/负载整体偏移。basis 归零后两边都只按 grow 因子分配。
fn grow_column(grow: f32) -> gpui_kit::Div {
    div().flex_grow(grow).flex_basis(px(0.)).min_w(px(0.))
}

fn column_time() -> gpui_kit::Div {
    div().w(px(80.)).flex_none()
}

fn column_dir() -> gpui_kit::Div {
    div().w(px(16.)).flex_none().flex().justify_center()
}

fn column_topic() -> gpui_kit::Div {
    grow_column(1.2)
}

fn column_qos() -> gpui_kit::Div {
    div().w(px(30.)).flex_none()
}

fn column_size() -> gpui_kit::Div {
    div().w(px(52.)).flex_none().text_right()
}

fn column_preview() -> gpui_kit::Div {
    grow_column(2.0)
}
