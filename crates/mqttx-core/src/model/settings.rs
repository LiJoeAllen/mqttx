//! 应用设置：连接状态枚举、主题偏好与全局设置项。

use serde::{Deserialize, Serialize};

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConnectionStatus {
    #[default]
    Disconnected,
    Connecting,
    Connected,
    Error,
}

impl ConnectionStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Disconnected => "status.disconnected",
            Self::Connecting => "status.connecting",
            Self::Connected => "status.connected",
            Self::Error => "status.error",
        }
    }
}

// ─── 应用设置 ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemeModePref {
    Light,
    Dark,
    #[default]
    System,
}

impl ThemeModePref {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "theme.system",
            Self::Light => "theme.light",
            Self::Dark => "theme.dark",
        }
    }
}

/// 界面语言偏好。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LanguagePref {
    /// 首次启动按系统语言解析（zh 开头 → 中文，其余 → English）
    #[default]
    System,
    /// 中文
    Zh,
    /// English
    En,
}

impl LanguagePref {
    pub const ALL: [Self; 3] = [Self::System, Self::Zh, Self::En];

    /// 返回语言包语义键（与 ConnectionStatus / ThemeModePref 同一约定），
    /// 显示文案经 i18n::t 解析——语言选项本身也要跟着界面语言走。
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "lang.system",
            Self::Zh => "lang.zh",
            Self::En => "lang.en",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default)]
    pub theme: ThemeModePref,
    /// 界面语言（跟随系统 / 中文 / English）
    #[serde(default)]
    pub language: LanguagePref,
    /// 主题预设名："linear"（默认，受外观模式控制）或官方捆绑预设名
    /// （自带明暗，外观模式开关对其无效）
    #[serde(default = "default_theme_preset")]
    pub theme_preset: String,
    /// 每条连接在内存中保留的最大消息条数
    #[serde(default = "default_max_messages")]
    pub max_messages: usize,
    /// 时间戳是否显示毫秒
    #[serde(default = "default_true")]
    pub show_millis: bool,
    /// 是否自动检查更新（占位，暂不实现更新）
    #[serde(default = "default_true")]
    pub auto_check_update: bool,
    /// 是否启用本机 CLI/MCP 桥接（仅监听 127.0.0.1）
    #[serde(default)]
    pub mcp_bridge_enabled: bool,
    /// 是否允许 CLI/MCP 创建发布预设。默认关；开启后每笔创建仍需在窗口内确认
    #[serde(default)]
    pub allow_cli_preset_management: bool,
    /// 窗口云母材质（Mica）。仅在 Windows 11 22H2（内部版本 22621）及以上的
    /// 系统生效，其余系统自动回退纯色背景
    #[serde(default = "default_true")]
    pub translucent_window: bool,
}

fn default_max_messages() -> usize {
    2000
}

fn default_theme_preset() -> String {
    "linear".to_string()
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: ThemeModePref::default(),
            language: LanguagePref::default(),
            theme_preset: default_theme_preset(),
            max_messages: default_max_messages(),
            show_millis: true,
            auto_check_update: true,
            mcp_bridge_enabled: false,
            allow_cli_preset_management: false,
            translucent_window: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_settings_keep_bridge_disabled() {
        let settings: AppSettings = serde_json::from_str(r#"{"max_messages": 1000}"#).unwrap();
        assert!(!settings.mcp_bridge_enabled);
        assert_eq!(settings.max_messages, 1000);
    }

    #[test]
    fn bridge_toggle_roundtrips() {
        let settings = AppSettings {
            mcp_bridge_enabled: true,
            ..Default::default()
        };
        let json = serde_json::to_string(&settings).unwrap();
        let back: AppSettings = serde_json::from_str(&json).unwrap();
        assert!(back.mcp_bridge_enabled);
    }
}

// ─── 单元测试 ────────────────────────────────────────────────────────────────
