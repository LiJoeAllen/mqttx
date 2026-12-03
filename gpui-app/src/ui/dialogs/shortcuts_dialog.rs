//! 快捷键速查对话框：全局/工作区快捷键一览。
//!
//! 快捷键此前只存在于代码的 `bind_keys` 里，用户无从发现；这里与
//! `app/mod.rs` 的 `bind_keys` 列表保持人工同步——增删绑定须同步登记。

use gpui_kit::component::button::Button;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    App, Entity, InteractiveElement as _, ParentElement as _, SharedString, Styled as _, Window,
    div, px,
};

use crate::ui::app::MqttXApp;
use crate::ui::i18n;

/// (按键串, 说明文案 i18n key)。与 app/mod.rs 的 bind_keys 一一对应。
const ENTRIES: [(&str, &str); 13] = [
    ("Ctrl+N", "shortcut.new_connection"),
    ("Ctrl+,", "shortcut.settings"),
    ("Ctrl+Shift+E", "shortcut.export"),
    ("Ctrl+Shift+I", "shortcut.import"),
    ("Ctrl+Shift+R", "shortcut.resmon"),
    ("Ctrl+Enter", "shortcut.publish"),
    ("Ctrl+B", "shortcut.sidebar"),
    ("Ctrl+W", "shortcut.close_tab"),
    ("Ctrl+Tab", "shortcut.next_tab"),
    ("Ctrl+Shift+Tab", "shortcut.prev_tab"),
    ("Ctrl+F", "shortcut.focus_filter"),
    ("Enter", "shortcut.submit"),
    ("Esc", "shortcut.cancel_edit"),
];

pub fn open(_app: Entity<MqttXApp>, window: &mut Window, cx: &mut App) {
    // 对话框是栈式叠加：多个入口不加守卫会压入第二个模态（同 settings_dialog）
    if window.has_active_dialog(cx) {
        return;
    }
    // 主题色在打开前捕获（Hsla 可复制），构建闭包内不再取 cx。
    // 悬停色用 secondary 与按键徽章的 muted 区分，否则行悬停时徽章融入背景
    let key_bg = cx.theme().muted;
    let hover_bg = cx.theme().secondary;
    window.open_dialog(cx, move |dialog, _, _| {
        let mut body = v_flex().gap_1().max_h(px(420.)).overflow_y_scrollbar();
        for (keys, desc_key) in ENTRIES {
            body = body.child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .hover(move |row| row.bg(hover_bg))
                    .child(
                        div()
                            .w(px(150.))
                            .flex_shrink_0()
                            .text_xs()
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .bg(key_bg)
                            .child(SharedString::from(keys.to_string())),
                    )
                    .child(
                        div()
                            .text_sm()
                            .flex_1()
                            .min_w(px(0.))
                            .child(i18n::t(desc_key)),
                    ),
            );
        }
        dialog
            .w(px(420.))
            .title(i18n::t("shortcut.title"))
            .child(body)
            .footer(
                h_flex().justify_end().w_full().child(
                    Button::new("shortcut-close")
                        .label(i18n::t("common.close"))
                        .outline()
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ),
            )
    });
}
