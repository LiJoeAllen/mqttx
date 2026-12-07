//! 发布预设：最近使用排序、命名与发布栏选择器。

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{AnyInputState, Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, WeakEntity, Window, div, px,
};

use crate::model::PublishPreset;
use crate::ui::i18n;

use super::ConnectionView;

/// 发布栏 chip 条：当前预设永远第一，其余按最近使用降序，最多 `limit` 个。
///
/// 没有 `last_used_at` 的预设保持原有创建顺序（`sort_by` 是稳定排序）。
pub(super) fn recent_presets(
    presets: &[PublishPreset],
    active: Option<&str>,
    limit: usize,
) -> Vec<PublishPreset> {
    let mut out = Vec::new();
    if let Some(active) = active
        && let Some(p) = presets.iter().find(|p| p.id == active)
    {
        out.push(p.clone());
    }
    let mut rest: Vec<&PublishPreset> = presets
        .iter()
        .filter(|p| active != Some(p.id.as_str()))
        .collect();
    rest.sort_by(|a, b| {
        b.last_used_at
            .unwrap_or(i64::MIN)
            .cmp(&a.last_used_at.unwrap_or(i64::MIN))
    });
    for p in rest {
        if out.len() >= limit {
            break;
        }
        out.push(p.clone());
    }
    out
}

/// 在已有名称集合里生成不重名的新名称：`base`、`base 2`、`base 3`……
pub(crate) fn unique_name(base: &str, existing: &[String]) -> String {
    let base = base.trim();
    if !existing.iter().any(|n| n == base) {
        return base.to_string();
    }
    let mut n = 2;
    loop {
        let candidate = format!("{base} {n}");
        if !existing.iter().any(|name| name == &candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// chip 上显示的名称：按字符截断，超长加省略号。
pub(super) fn short_name(name: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (n, c) in name.chars().enumerate() {
        if n == max_chars {
            out.push('…');
            return out;
        }
        out.push(c);
    }
    out
}

/// 发布栏的可搜索预设选择器。由 `ConnectionView` 持有，作为 Popover 内容。
pub(super) struct PresetPicker {
    view: WeakEntity<ConnectionView>,
    search: Entity<InputState>,
    cursor: usize,
    /// 当前过滤结果按 id 排列，供键盘上下移动使用
    visible: Vec<String>,
    _search_sub: Subscription,
}

impl PresetPicker {
    pub(super) fn new(
        view: WeakEntity<ConnectionView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder(i18n::t("pub.preset_search_ph")));
        let _search_sub = cx.subscribe(&search, |this, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.cursor = 0;
                cx.notify();
            }
        });
        Self {
            view,
            search,
            cursor: 0,
            visible: Vec::new(),
            _search_sub,
        }
    }

    /// 打开浮层时清空上次搜索并聚焦输入框。
    pub(super) fn reset_for_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |s, cx| s.set_value("", window, cx));
        self.cursor = 0;
        self.visible.clear();
        cx.notify();
    }

    /// 打开浮层后把焦点交给搜索框。
    pub(super) fn focus_search(&self, window: &mut Window, cx: &mut App) {
        let handle = AnyInputState::from(self.search.clone()).focus_handle(cx);
        window.focus(&handle, cx);
    }

    fn snapshot(&self, cx: &App) -> Option<(Vec<PublishPreset>, Option<String>)> {
        let view = self.view.upgrade()?;
        let presets = view.read_with(cx, |view, cx| {
            view.with_app(cx, |app| app.presets.clone())
                .unwrap_or_default()
        });
        let active = view.read(cx).active_preset_id.clone();
        Some((presets, active))
    }

    fn filtered<'a>(&self, presets: &'a [PublishPreset], query: &str) -> Vec<&'a PublishPreset> {
        let q = query.trim().to_lowercase();
        let mut list: Vec<&PublishPreset> = presets
            .iter()
            .filter(|p| {
                q.is_empty()
                    || p.name.to_lowercase().contains(&q)
                    || p.params.topic.to_lowercase().contains(&q)
            })
            .collect();
        list.sort_by(|a, b| {
            b.last_used_at
                .unwrap_or(i64::MIN)
                .cmp(&a.last_used_at.unwrap_or(i64::MIN))
        });
        list
    }

    fn close(&self, cx: &mut App) {
        if let Some(view) = self.view.upgrade() {
            view.update(cx, |view, cx| {
                view.preset_picker_open = false;
                cx.notify();
            });
        }
    }

    fn apply_by_id(&self, id: String, window: &mut Window, cx: &mut App) {
        let Some(view) = self.view.upgrade() else {
            return;
        };
        view.update(cx, |view, cx| {
            view.preset_picker_open = false;
            cx.notify();
            view.request_apply_preset(id, window, cx);
        });
    }

    fn apply_cursor(&mut self, window: &mut Window, cx: &mut App) {
        if let Some(id) = self.visible.get(self.cursor).cloned() {
            self.apply_by_id(id, window, cx);
        }
    }
}

impl Render for PresetPicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some((presets, active)) = self.snapshot(cx) else {
            return v_flex().into_any_element();
        };
        let query = self.search.read(cx).value().to_string();
        let list = self.filtered(&presets, &query);
        self.visible = list.iter().map(|p| p.id.clone()).collect();
        if self.cursor >= list.len() {
            self.cursor = list.len().saturating_sub(1);
        }

        let muted = cx.theme().muted_foreground;
        let mono = cx.theme().mono_font_family.clone();
        let accent = cx.theme().accent;
        let secondary = cx.theme().secondary;
        let muted_bg = cx.theme().muted;
        let badge_bg = cx.theme().secondary;
        let search = self.search.clone();

        let mut rows = v_flex()
            .id("preset-picker-list")
            .gap_0p5()
            .max_h(px(280.))
            .overflow_y_scrollbar();
        if list.is_empty() {
            let empty_text = if presets.is_empty() {
                i18n::t("pub.preset_empty_hint")
            } else {
                i18n::t("pub.preset_no_match")
            };
            rows = rows.child(
                v_flex()
                    .p_3()
                    .items_center()
                    .child(div().text_xs().text_color(muted).child(empty_text)),
            );
        }
        for (i, p) in list.iter().enumerate() {
            let selected = active.as_deref() == Some(p.id.as_str());
            let is_cursor = self.cursor == i;
            let id = p.id.clone();
            let name = p.name.clone();
            let topic = p.params.topic.clone();
            let qos = p.params.qos;
            let retain = p.params.retain;
            let format = p.params.payload_format.label();
            let view = self.view.clone();
            rows = rows.child(
                div()
                    .id(("preset-picker-row", i))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .when(selected, |d| d.bg(accent.alpha(0.12)))
                    .when(!selected && is_cursor, |d| d.bg(secondary))
                    .when(!selected && !is_cursor, |d| {
                        d.hover(move |h| h.bg(muted_bg))
                    })
                    .on_click(move |_, window, cx| {
                        if let Some(view) = view.upgrade() {
                            view.update(cx, |view, cx| {
                                view.preset_picker_open = false;
                                cx.notify();
                                view.request_apply_preset(id.clone(), window, cx);
                            });
                        }
                    })
                    .child(
                        v_flex()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap_1()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.))
                                            .text_sm()
                                            .font_semibold()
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
                                    .font_family(mono.clone())
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(topic),
                            ),
                    ),
            );
        }

        let save_label = if active.is_some() {
            i18n::t("pub.preset_save_as")
        } else {
            i18n::t("pub.save_preset")
        };
        let view_for_save = self.view.clone();
        let view_for_manage = self.view.clone();
        let footer = h_flex()
            .w_full()
            .gap_2()
            .justify_end()
            .child(
                Button::new("preset-picker-manage")
                    .label(i18n::t("pub.manage_presets"))
                    .ghost()
                    .xsmall()
                    .on_click(move |_, window, cx| {
                        if let Some(view) = view_for_manage.upgrade() {
                            let app = view.read(cx).app.upgrade();
                            view.update(cx, |view, cx| {
                                view.preset_picker_open = false;
                                cx.notify();
                            });
                            if let Some(app) = app {
                                crate::ui::dialogs::presets_dialog::open(app, window, cx);
                            }
                        }
                    }),
            )
            .child(
                Button::new("preset-picker-save")
                    .label(save_label)
                    .primary()
                    .xsmall()
                    .on_click(move |_, window, cx| {
                        if let Some(view) = view_for_save.upgrade() {
                            view.update(cx, |view, cx| {
                                view.preset_picker_open = false;
                                cx.notify();
                                view.open_save_preset_dialog(window, cx);
                            });
                        }
                    }),
            );

        v_flex()
            .id("preset-picker")
            .w_full()
            .gap_2()
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                match ev.keystroke.key.as_str() {
                    "up" => {
                        this.cursor = this.cursor.saturating_sub(1);
                        cx.stop_propagation();
                        cx.notify();
                    }
                    "down" => {
                        if this.cursor + 1 < this.visible.len() {
                            this.cursor += 1;
                            cx.notify();
                        }
                        cx.stop_propagation();
                    }
                    "enter" => {
                        this.apply_cursor(window, cx);
                        cx.stop_propagation();
                    }
                    "escape" => {
                        this.close(cx);
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }))
            .child(Input::new(&search).small().w_full())
            .child(rows)
            .child(footer)
            .into_any_element()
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PublishParams;

    fn preset(id: &str, name: &str, last_used_at: Option<i64>) -> PublishPreset {
        let mut p = PublishPreset::new(name, PublishParams::default());
        p.id = id.into();
        p.last_used_at = last_used_at;
        p
    }

    #[test]
    fn recent_pins_active_and_orders_by_last_used() {
        let presets = vec![
            preset("a", "A", Some(100)),
            preset("b", "B", None),
            preset("c", "C", Some(300)),
            preset("d", "D", Some(200)),
        ];
        let out = recent_presets(&presets, Some("a"), 3);
        assert_eq!(
            out.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["a", "c", "d"]
        );
        // active 不再重复出现，且 limit 生效
        assert_eq!(out.len(), 3);
    }

    #[test]
    fn recent_without_active_uses_last_used_and_stable_order() {
        let presets = vec![
            preset("a", "A", None),
            preset("b", "B", None),
            preset("c", "C", Some(10)),
        ];
        let out = recent_presets(&presets, None, 5);
        assert_eq!(
            out.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["c", "a", "b"]
        );
    }

    #[test]
    fn recent_ignores_missing_active() {
        let presets = vec![preset("a", "A", Some(10))];
        let out = recent_presets(&presets, Some("gone"), 1);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, "a");
    }

    #[test]
    fn unique_name_appends_number() {
        let existing = vec!["温度上报".to_string(), "温度上报 2".to_string()];
        assert_eq!(unique_name("温度上报", &existing), "温度上报 3");
        assert_eq!(unique_name("新预设", &existing), "新预设");
    }

    #[test]
    fn short_name_truncates_by_chars() {
        assert_eq!(short_name("温度上报", 4), "温度上报");
        assert_eq!(short_name("温度上报很长的名字", 4), "温度上报…");
        assert_eq!(short_name("abcd", 4), "abcd");
        assert_eq!(short_name("abcde", 4), "abcd…");
    }
}
