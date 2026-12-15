//! 消息列表：固定列头 + 单行虚拟滚动（MessageScroller，底部跟随）。

use std::rc::Rc;

use gpui_kit::SharedString;
use gpui_kit::StyleRefinement;
use gpui_kit::WeakEntity;
use gpui_kit::component::message_scroller::MessageScroller;
use gpui_kit::component::resizable::{ResizablePanel, h_resizable, resizable_panel};

use crate::model::{Direction, MqttRecord, Subscription};
use crate::ui::app::{
    MESSAGE_COLUMN_WIDTHS_DEFAULT, MESSAGE_COLUMN_WIDTHS_MAX, MESSAGE_COLUMN_WIDTHS_MIN,
};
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

    let header = render_header(view, cx);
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
    let widths = current_column_widths(view, cx);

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
                widths,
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

/// 与消息行共用同一列宽的列头：六列都是可拖动分栏，拖拽时通过列宽状态
/// 实时同步数据行（`_columns_obs` 重绘视图），松手后写入 ui-state。
fn render_header(
    view: &ConnectionView,
    cx: &mut Context<ConnectionView>,
) -> impl IntoElement + use<> {
    let muted = cx.theme().muted_foreground;
    let border = cx.theme().border;
    let saved = current_column_widths(view, cx);
    let app_weak = view.app.clone();
    div()
        .w_full()
        .h(px(26.))
        .px_2()
        .border_b_1()
        .border_color(border)
        .child(
            h_resizable(SharedString::from(format!("msg-cols-{}", view.conn_id)))
                .with_state(&view.columns_state)
                .on_resize(move |state, _, cx| {
                    let sizes = state.read(cx).sizes();
                    if sizes.len() == 6 {
                        let widths: [f32; 6] = std::array::from_fn(|i| sizes[i].as_f32());
                        if let Some(app) = app_weak.upgrade() {
                            app.update(cx, |app, cx| {
                                app.set_message_column_widths(widths);
                                cx.notify();
                            });
                        }
                    }
                })
                .child(header_panel(
                    saved[0],
                    MESSAGE_COLUMN_WIDTHS_MIN[0],
                    MESSAGE_COLUMN_WIDTHS_MAX[0],
                    header_cell()
                        .child(div().w(px(3.)))
                        .child(div().w(px(8.)))
                        .child(header_label(cx, muted, i18n::t("msg.col_time"))),
                ))
                .child(header_panel(
                    saved[1],
                    MESSAGE_COLUMN_WIDTHS_MIN[1],
                    MESSAGE_COLUMN_WIDTHS_MAX[1],
                    header_cell()
                        .justify_center()
                        .child(header_label(cx, muted, "↕")),
                ))
                .child(header_panel(
                    saved[2],
                    MESSAGE_COLUMN_WIDTHS_MIN[2],
                    MESSAGE_COLUMN_WIDTHS_MAX[2],
                    header_cell().child(header_label(cx, muted, i18n::t("msg.col_topic"))),
                ))
                .child(header_panel(
                    saved[3],
                    MESSAGE_COLUMN_WIDTHS_MIN[3],
                    MESSAGE_COLUMN_WIDTHS_MAX[3],
                    header_cell().child(header_label(cx, muted, i18n::t("msg.col_qos"))),
                ))
                .child(header_panel(
                    saved[4],
                    MESSAGE_COLUMN_WIDTHS_MIN[4],
                    MESSAGE_COLUMN_WIDTHS_MAX[4],
                    header_cell().justify_end().child(header_label(
                        cx,
                        muted,
                        i18n::t("msg.col_size"),
                    )),
                ))
                .child(header_panel(
                    saved[5],
                    MESSAGE_COLUMN_WIDTHS_MIN[5],
                    MESSAGE_COLUMN_WIDTHS_MAX[5],
                    header_cell().child(header_label(cx, muted, i18n::t("msg.col_payload"))),
                )),
        )
}

fn header_panel(width: f32, min: f32, max: f32, cell: gpui_kit::Div) -> ResizablePanel {
    resizable_panel()
        .size(px(width))
        .size_range(px(min)..px(max))
        .child(cell)
}

fn header_cell() -> gpui_kit::Div {
    div()
        .w_full()
        .h_full()
        .min_w(px(0.))
        .flex()
        .items_center()
        .pr_2()
}

fn header_label(
    cx: &Context<ConnectionView>,
    muted: gpui_kit::Hsla,
    text: &'static str,
) -> gpui_kit::Div {
    div()
        .text_xs()
        .font_family(cx.theme().mono_font_family.clone())
        .text_color(muted)
        .child(text)
}

/// 当前生效的列宽：表头测量完成后以 ResizableState 的实时尺寸为准（拖动中
/// 实时变化）；首帧/状态尚未测量时回落到持久化宽度。
fn current_column_widths(view: &ConnectionView, cx: &App) -> [f32; 6] {
    let sizes = view.columns_state.read(cx).sizes();
    if sizes.len() == 6 && sizes.iter().any(|s| (s.as_f32() - 100.0).abs() > 0.01) {
        std::array::from_fn(|i| sizes[i].as_f32())
    } else {
        view.with_app(cx, |app| app.message_column_widths())
            .unwrap_or(MESSAGE_COLUMN_WIDTHS_DEFAULT)
    }
}

/// 单行消息：时间/方向/主题/QoS/大小/负载预览，点击选中并打开详情。
pub(super) fn render_row(
    cx: &gpui_kit::App,
    record: &MqttRecord,
    widths: [f32; 6],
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
        .items_center()
        .border_b_1()
        .border_color(border)
        .cursor_pointer()
        .when(selected, |row| row.bg(cx.theme().accent.alpha(0.12)))
        .hover(move |row| row.bg(cx.theme().muted))
        // 左侧订阅色条：无订阅色时保持透明占位，保证列对齐
        .child(
            row_cell(widths[0])
                .child(
                    div()
                        .w(px(3.))
                        .h(px(ROW_HEIGHT - 6.))
                        .rounded_full()
                        .when_some(sub_color, |bar, hue| bar.bg(hue_color(hue))),
                )
                .child(div().w(px(8.)).flex_none())
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .text_ellipsis()
                        .text_xs()
                        .text_color(muted)
                        .font_family(mono.clone())
                        .child(format_time(record.timestamp, show_millis)),
                ),
        )
        .child(
            row_cell(widths[1]).justify_center().child(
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
            row_cell(widths[2]).child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_sm()
                    .font_family(mono.clone())
                    .when_some(sub_color, |t, hue| t.text_color(hue_color(hue)))
                    .child(record.topic.to_string()),
            ),
        )
        .child(
            row_cell(widths[3]).child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .font_family(mono.clone())
                    .child(format!("Q{}", record.qos)),
            ),
        )
        .child(
            row_cell(widths[4]).justify_end().child(
                div()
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
            ),
        )
        .child(
            row_cell(widths[5]).child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_sm()
                    .text_color(muted)
                    .font_family(mono.clone())
                    .child(record.preview.to_string()),
            ),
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

/// 数据行的列单元：固定宽度（含右侧 8px 间距），与列头分栏宽度一一对应。
fn row_cell(width: f32) -> gpui_kit::Div {
    div()
        .w(px(width))
        .flex_none()
        .min_w(px(0.))
        .h_full()
        .flex()
        .items_center()
        .pr_2()
}
