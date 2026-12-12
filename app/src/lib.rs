//! MQTTX 桌面应用：GPUI 界面与平台集成。
//!
//! 数据模型、持久化、MQTT 引擎与 i18n 已拆入 `mqttx-core`，这里保留
//! 原有路径的再导出，避免 UI 调用点大范围改路径。

// 语言包实际内嵌在 mqttx-core；这里重复加载同一份语言文件，仅为满足
// `extend!(gpui_component)` 展开时对 `crate::_rust_i18n_backend` 的需求。
rust_i18n::i18n!("../crates/mqttx-core/locales", fallback = "en");

/// 把 gpui-kit 组件内置文案（按钮/日历/空态等）并入当前语言包。
/// 启动时调用一次；extend! 展开引用本 crate 的 _rust_i18n_backend，
/// 必须在 lib 内调用（bin crate 的 crate:: 指向不同根）。
pub fn init_i18n() {
    use gpui_kit::component as gpui_component;
    rust_i18n::extend!(gpui_component);
}

/// 注册官方捆绑主题预设（38 个）。必须在 `gpui_kit::init` 之后、
/// 打开窗口之前调用（bootstrap 阶段）：注册触发 ThemeRegistry 的
/// 全局观察者回调（Theme::change + 全窗刷新），在窗口已挂满 UI 时
/// 连续注册会引发大规模重绘级联。
pub fn init_themes(cx: &mut gpui_kit::App) {
    ui::app::theme::register_bundled_themes(cx);
}

pub use mqttx_core::{aliyun, model, mqtt, store};

pub(crate) mod bridge;
pub mod platform;
pub mod sysmon;
pub mod ui;
pub mod update;
