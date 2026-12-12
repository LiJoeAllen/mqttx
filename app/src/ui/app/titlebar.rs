//! 标题栏：窗口控制、钉子置顶、主题切换与全局动作菜单。

use gpui_kit::component::button::Button;
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::component::{ThemeMode, TitleBar, h_flex, notification::Notification};
use gpui_kit::{Context, IntoElement, Window, div, px};

use crate::model::ThemeModePref;
use crate::ui::IconName;

use super::*;
use crate::ui::i18n;
use gpui_kit::Action as _;

impl MqttXApp {
    pub(super) fn render_titlebar(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let app_weak = cx.entity().downgrade();
        // 非 Windows 平台 `set_topmost` 恒为 false，渲染一个必然报错的按钮只会让人困惑
        let pin_button = if cfg!(target_os = "windows") {
            Some(
                Button::new("pin-window")
                    .icon(if self.pinned {
                        IconName::PinOff
                    } else {
                        IconName::Pin
                    })
                    .ghost()
                    .small()
                    .tooltip(if self.pinned {
                        i18n::t("titlebar.unpin")
                    } else {
                        i18n::t("titlebar.pin")
                    })
                    .accessibility_label(if self.pinned {
                        i18n::t("titlebar.unpin")
                    } else {
                        i18n::t("titlebar.pin")
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        let next = !this.pinned;
                        if crate::platform::set_topmost(window, next) {
                            this.pinned = next;
                            cx.notify();
                        } else {
                            window.push_notification(
                                Notification::error(i18n::t("titlebar.pin_failed")),
                                cx,
                            );
                        }
                    })),
            )
        } else {
            None
        };

        TitleBar::new().child(
            h_flex()
                .w_full()
                .h_full()
                .items_center()
                .justify_between()
                .pl_2()
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(crate::ui::logo::logo(
                            px(26.),
                            cx.theme().primary,
                            cx.theme().primary_foreground,
                        ))
                        .child(div().text_sm().font_semibold().child("MQTTX"))
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(i18n::t("titlebar.subtitle")),
                        ),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .pr_2()
                        .items_center()
                        // 整条标题栏被 gpui-component 标记为 WindowControlArea::Drag
                        // （WM_NCHITTEST 返回 HTCAPTION），点击会变成拖动窗口。
                        // 按钮簇必须遮挡鼠标：hit_test 收集到 BlockMouse hitbox
                        // 即截断，父级 Drag 区不再命中，按钮才能收到点击。
                        .occlude()
                        .child(
                            Button::new("new-connection")
                                .icon(IconName::Plus)
                                .label(i18n::t("titlebar.new_connection"))
                                .primary()
                                .small()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_connection_form(None, window, cx);
                                })),
                        )
                        .children(pin_button)
                        .child(self.render_theme_toggle(cx))
                        .child(
                            Button::new("more-menu")
                                .icon(IconName::Ellipsis)
                                .ghost()
                                .small()
                                .tooltip(i18n::t("titlebar.more_menu"))
                                .accessibility_label(i18n::t("titlebar.more_menu"))
                                .dropdown_menu(move |menu, _, _| {
                                    let w1 = app_weak.clone();
                                    let w2 = app_weak.clone();
                                    let w3 = app_weak.clone();
                                    menu.item(
                                        PopupMenuItem::new(i18n::t("titlebar.aliyun")).on_click(
                                            move |_, window, cx| {
                                                if let Some(entity) = w1.upgrade() {
                                                    crate::ui::dialogs::aliyun_dialog::open(
                                                        entity, window, cx,
                                                    );
                                                }
                                            },
                                        ),
                                    )
                                    .item(
                                        PopupMenuItem::new(i18n::t("titlebar.variables")).on_click(
                                            move |_, window, cx| {
                                                if let Some(entity) = w2.upgrade() {
                                                    crate::ui::dialogs::variables_dialog::open(
                                                        entity, window, cx,
                                                    );
                                                }
                                            },
                                        ),
                                    )
                                    .item(PopupMenuItem::new(i18n::t("titlebar.resmon")).on_click(
                                        move |_, window, cx| {
                                            window.dispatch_action(
                                                OpenResourceMonitor.boxed_clone(),
                                                cx,
                                            );
                                        },
                                    ))
                                    .separator()
                                    .item(PopupMenuItem::new(i18n::t("titlebar.export")).on_click(
                                        move |_, window, cx| {
                                            window.dispatch_action(
                                                ExportConnections.boxed_clone(),
                                                cx,
                                            );
                                        },
                                    ))
                                    .item(PopupMenuItem::new(i18n::t("titlebar.import")).on_click(
                                        move |_, window, cx| {
                                            window.dispatch_action(
                                                ImportConnections.boxed_clone(),
                                                cx,
                                            );
                                        },
                                    ))
                                    .separator()
                                    .item(PopupMenuItem::new(i18n::t("shortcut.open")).on_click(
                                        move |_, window, cx| {
                                            if let Some(entity) = w3.upgrade() {
                                                crate::ui::dialogs::shortcuts_dialog::open(
                                                    entity, window, cx,
                                                );
                                            }
                                        },
                                    ))
                                    .item(
                                        PopupMenuItem::new(i18n::t("titlebar.settings")).on_click(
                                            move |_, window, cx| {
                                                window.dispatch_action(
                                                    OpenSettings.boxed_clone(),
                                                    cx,
                                                );
                                            },
                                        ),
                                    )
                                }),
                        ),
                ),
        )
    }

    fn render_theme_toggle(&self, cx: &mut Context<Self>) -> Button {
        let dark = cx.theme().mode == ThemeMode::Dark;
        Button::new("toggle-theme")
            .icon(if dark { IconName::Sun } else { IconName::Moon })
            .ghost()
            .small()
            .tooltip(if dark {
                i18n::t("titlebar.switch_light")
            } else {
                i18n::t("titlebar.switch_dark")
            })
            .accessibility_label(if dark {
                i18n::t("titlebar.switch_light")
            } else {
                i18n::t("titlebar.switch_dark")
            })
            .on_click(cx.listener(|this, _, window, cx| {
                let next = if cx.theme().mode == ThemeMode::Dark {
                    ThemeModePref::Light
                } else {
                    ThemeModePref::Dark
                };
                let mut s = this.settings.clone();
                s.theme = next;
                this.save_settings(s, window, cx);
                cx.notify();
            }))
    }
}
