//! 应用设置对话框：主题、消息缓存、时间戳、自动检查更新、数据/日志目录、关于。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::clipboard::Clipboard;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::select::SelectState;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, StyledExt as _, WindowExt as _, h_flex,
    notification::Notification, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    Window, div, px,
};

use crate::model::{AppSettings, LanguagePref, MAX_CONNECTION_MESSAGE_BYTES, ThemeModePref};
use crate::mqtt::MqttEngine;
use crate::ui::IconName;
use crate::ui::app::MqttXApp;
use crate::ui::i18n;
use crate::ui::widgets::{OptionDelegate, field, make_select, named_select};
use crate::update::{self, UpdateInfo};

fn theme_labels() -> [&'static str; 3] {
    [
        i18n::t("theme.system"),
        i18n::t("theme.light"),
        i18n::t("theme.dark"),
    ]
}
fn language_labels() -> [&'static str; 3] {
    // 选项文案随界面语言切换：System 项在中文界面显示「跟随系统」，
    // 英文界面显示 "Follow system"（"中文" / "English" 两个自然语言名固定）
    [
        i18n::t(crate::model::LanguagePref::System.label()),
        i18n::t(crate::model::LanguagePref::Zh.label()),
        i18n::t(crate::model::LanguagePref::En.label()),
    ]
}

/// 消息缓存条数的合法范围：太少不够回看，太多占内存
const MAX_MESSAGES_MIN: usize = 100;
const MAX_MESSAGES_MAX: usize = 100_000;

const SITE_URL: &str = "https://mqttx.app";
const REPO_URL: &str = "https://github.com/LiJoeAllen/mqttx";

/// 更新检查/安装在设置对话框内的展示状态。
#[derive(Debug, Clone)]
enum UpdateUi {
    Idle,
    Checking,
    UpToDate,
    Available(Box<UpdateInfo>),
    Downloading {
        downloaded: u64,
        total: u64,
    },
    /// 已下载到暂存区，等待用户选择安装时机
    ReadyToInstall(Box<update::StagedUpdate>),
    Failed(String),
}

struct SettingsDialog {
    engine: Arc<MqttEngine>,
    /// 宿主 app：更新链路的持久化日志经由它落盘
    app: Entity<MqttXApp>,
    theme: Entity<SelectState<OptionDelegate>>,
    /// 官方捆绑预设选择（"Linear" + 38 个注册名），与外观模式互斥
    theme_preset: Entity<SelectState<OptionDelegate>>,
    /// 预设下拉的选项名（SelectState 只回索引，展示名由此表查）
    preset_names: Vec<String>,
    language: Entity<SelectState<OptionDelegate>>,
    max_messages: Entity<InputState>,
    show_millis: bool,
    auto_check_update: bool,
    mcp_bridge_enabled: bool,
    /// 允许 CLI/MCP 创建发布预设（每笔仍需窗口内确认）
    allow_cli_preset_management: bool,
    /// 窗口云母材质开关（仅 Windows 11 22H2+ 生效）
    translucent_window: bool,
    data_dir: PathBuf,
    log_dir: PathBuf,
    update: UpdateUi,
}

impl SettingsDialog {
    fn new(
        engine: Arc<MqttEngine>,
        app: Entity<MqttXApp>,
        initial: AppSettings,
        preset_names: Vec<String>,
        dirs: (PathBuf, PathBuf),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (data_dir, log_dir) = dirs;
        let theme_idx = match initial.theme {
            ThemeModePref::System => 0,
            ThemeModePref::Light => 1,
            ThemeModePref::Dark => 2,
        };
        // 预设下拉选项：Linear 在首，其余为 ThemeRegistry 全部注册名（open() 传入）
        let preset_idx = preset_names
            .iter()
            .position(|n| {
                n == &initial.theme_preset
                    || (initial.theme_preset == crate::ui::app::theme::DEFAULT_PRESET
                        && n == crate::ui::app::theme::LINEAR_PRESET_LABEL)
            })
            .unwrap_or(0);
        let preset_labels: Vec<&str> = preset_names.iter().map(String::as_str).collect();
        let preset_select = make_select(&preset_labels, preset_idx, window, cx);
        let lang_idx = match initial.language {
            LanguagePref::System => 0,
            LanguagePref::Zh => 1,
            LanguagePref::En => 2,
        };
        Self {
            engine,
            app,
            preset_names,
            theme: make_select(&theme_labels(), theme_idx, window, cx),
            theme_preset: preset_select,
            language: make_select(&language_labels(), lang_idx, window, cx),
            max_messages: cx.new(|cx| {
                InputState::new(window, cx).default_value(initial.max_messages.to_string())
            }),
            show_millis: initial.show_millis,
            auto_check_update: initial.auto_check_update,
            mcp_bridge_enabled: initial.mcp_bridge_enabled,
            allow_cli_preset_management: initial.allow_cli_preset_management,
            translucent_window: initial.translucent_window,
            data_dir,
            log_dir,
            update: UpdateUi::Idle,
        }
    }

    fn run_check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.update = UpdateUi::Checking;
        cx.notify();
        let rx = self.engine.run_blocking(update::check_latest);
        cx.spawn_in(window, async move |this, cx| {
            let result = rx
                .recv()
                .await
                .unwrap_or(Err(i18n::t("update.task_lost").to_string()));
            this.update_in(cx, |s, _window, cx| {
                s.update = match result {
                    Ok(Some(info)) => {
                        s.app.update(cx, |app, _cx| {
                            app.app_log(
                                crate::model::LogLevel::Info,
                                "ota.found",
                                i18n::tf("log.ota.found", &[("v", &info.version)]),
                            );
                        });
                        UpdateUi::Available(Box::new(info))
                    }
                    Ok(None) => UpdateUi::UpToDate,
                    Err(e) => UpdateUi::Failed(e),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn run_update(&mut self, info: &UpdateInfo, window: &mut Window, cx: &mut Context<Self>) {
        self.update = UpdateUi::Downloading {
            downloaded: 0,
            total: info.size,
        };
        cx.notify();
        let (prog_tx, prog_rx) = smol::channel::unbounded();
        let info = info.clone();
        let version = info.version.clone();
        let rx: smol::channel::Receiver<Result<update::StagedUpdate, String>> =
            self.engine.run_blocking(move || {
                update::download_and_stage(&info, &|d, t| {
                    let _ = prog_tx.try_send((d, t));
                })
            });
        cx.spawn_in(window, async move |this, cx| {
            while let Ok((downloaded, total)) = prog_rx.recv().await {
                this.update_in(cx, |s, _window, cx| {
                    s.update = UpdateUi::Downloading { downloaded, total };
                    cx.notify();
                })
                .ok();
            }
            // 进度通道关闭：拿到最终结果
            let result = rx
                .recv()
                .await
                .unwrap_or(Err(i18n::t("update.task_lost").to_string()));
            this.update_in(cx, |s, _window, cx| {
                match &result {
                    Ok(_) => s.app.update(cx, |app, _cx| {
                        app.app_log(
                            crate::model::LogLevel::Info,
                            "ota.staged_manual",
                            i18n::tf("log.ota.staged_manual", &[("v", &version)]),
                        );
                    }),
                    Err(e) => s.app.update(cx, |app, _cx| {
                        app.app_log(
                            crate::model::LogLevel::Error,
                            "ota.download_failed",
                            i18n::tf("log.ota.download_failed", &[("v", &version), ("e", e)]),
                        );
                    }),
                }
                s.update = match result {
                    Ok(staged) => UpdateUi::ReadyToInstall(Box::new(staged)),
                    Err(e) => UpdateUi::Failed(e),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn fmt_mb(bytes: u64) -> String {
        format!("{:.1} MB", bytes as f64 / (1024. * 1024.))
    }

    /// 关于区的更新行：按钮 + 状态 + 下载进度。
    fn render_update_row(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let row = |button: gpui_kit::AnyElement, status: gpui_kit::AnyElement, accent: bool| {
            h_flex().gap_2().items_center().child(button).child(
                div()
                    .text_xs()
                    .text_color(if accent {
                        cx.theme().accent
                    } else {
                        cx.theme().muted_foreground
                    })
                    .child(status),
            )
        };
        match &self.update {
            UpdateUi::Idle => row(
                Button::new("check-update")
                    .label(i18n::t("update.check"))
                    .outline()
                    .xsmall()
                    .on_click(cx.listener(|this, _, window, cx| this.run_check(window, cx)))
                    .into_any_element(),
                i18n::t("update.check_hint").into_any_element(),
                false,
            ),
            UpdateUi::Checking => row(
                Button::new("check-update")
                    .label(i18n::t("update.checking"))
                    .outline()
                    .xsmall()
                    .loading(true)
                    .into_any_element(),
                i18n::t("update.checking_long").into_any_element(),
                false,
            ),
            UpdateUi::UpToDate => row(
                Button::new("check-update")
                    .label(i18n::t("update.recheck"))
                    .outline()
                    .xsmall()
                    .on_click(cx.listener(|this, _, window, cx| this.run_check(window, cx)))
                    .into_any_element(),
                i18n::t("update.up_to_date").into_any_element(),
                false,
            ),
            UpdateUi::Available(info) => {
                let ver = info.version.clone();
                let info_for_click = info.clone();
                row(
                    Button::new("apply-update")
                        .label(i18n::tf("update.apply", &[("v", &ver)]))
                        .primary()
                        .xsmall()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.run_update(&info_for_click, window, cx)
                        }))
                        .into_any_element(),
                    i18n::tf("update.found", &[("v", &ver)]).into_any_element(),
                    true,
                )
            }
            UpdateUi::ReadyToInstall(staged) => {
                let ver = staged.version.clone();
                let staged_now = staged.clone();
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().accent)
                            .child(i18n::tf("update.ready", &[("v", &ver)])),
                    )
                    .when(
                        update::install_mode() == update::InstallMode::Installed,
                        |v| {
                            v.child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(i18n::t("update.installer_note")),
                            )
                        },
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(
                                Button::new("upd-now")
                                    .label(i18n::t("update.install_now"))
                                    .primary()
                                    .xsmall()
                                    .on_click(move |_, window, cx| {
                                        if let Err(e) = update::install_staged(&staged_now) {
                                            window.push_notification(
                                                Notification::error(i18n::tf(
                                                    "update.install_failed",
                                                    &[("e", &e)],
                                                )),
                                                cx,
                                            );
                                        } else {
                                            cx.quit();
                                        }
                                    }),
                            )
                            .child(
                                Button::new("upd-later")
                                    .label(i18n::t("update.install_later"))
                                    .outline()
                                    .xsmall()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        // 写入同意标记：下次启动据此自动安装
                                        if let UpdateUi::ReadyToInstall(staged) = &this.update {
                                            // 同意标记绑定版本 + 暂存文件哈希
                                            update::mark_install_consent(staged);
                                        }
                                        this.update = UpdateUi::Idle;
                                        window.push_notification(
                                            Notification::info(i18n::t("update.staged")),
                                            cx,
                                        );
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("upd-discard")
                                    .label(i18n::t("update.discard"))
                                    .outline()
                                    .xsmall()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if let UpdateUi::ReadyToInstall(staged) = &this.update {
                                            update::discard_staged(staged);
                                        }
                                        this.update = UpdateUi::Idle;
                                        window.push_notification(
                                            Notification::info(i18n::t("update.discarded")),
                                            cx,
                                        );
                                        cx.notify();
                                    })),
                            ),
                    )
            }
            UpdateUi::Downloading { downloaded, total } => {
                let pct = if *total > 0 {
                    *downloaded as f32 / *total as f32
                } else {
                    0.
                };
                let status = if *total > 0 {
                    i18n::tf(
                        "update.downloading",
                        &[
                            ("pct", &format!("{:.0}", pct * 100.)),
                            ("done", &Self::fmt_mb(*downloaded)),
                            ("total", &Self::fmt_mb(*total)),
                        ],
                    )
                } else {
                    i18n::tf(
                        "update.downloading_size",
                        &[("done", &Self::fmt_mb(*downloaded))],
                    )
                };
                v_flex()
                    .gap_1()
                    // 服务器未返回 Content-Length（total=0）时百分比恒为 0，
                    // 渲染进度条只会让用户误以为卡死；只保留递增的字节数文案
                    .when(*total > 0, |v| {
                        v.child(
                            gpui_kit::component::progress::Progress::new("update-progress")
                                .value(pct * 100.),
                        )
                    })
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(status),
                    )
            }
            UpdateUi::Failed(e) => row(
                Button::new("check-update")
                    .label(i18n::t("common.retry"))
                    .outline()
                    .xsmall()
                    .on_click(cx.listener(|this, _, window, cx| this.run_check(window, cx)))
                    .into_any_element(),
                i18n::tf("update.failed", &[("e", &e)]).into_any_element(),
                false,
            ),
        }
    }

    fn collect(&self, cx: &App) -> Result<AppSettings, String> {
        let theme = match self.theme.read(cx).selected_value() {
            Some(1) => ThemeModePref::Light,
            Some(2) => ThemeModePref::Dark,
            _ => ThemeModePref::System,
        };
        let language = match self.language.read(cx).selected_value() {
            Some(1) => LanguagePref::Zh,
            Some(2) => LanguagePref::En,
            _ => LanguagePref::System,
        };
        // 展示名 → 存储名（Linear ↔ "linear"，官方预设用注册名）。
        // SelectState 只回索引，展示名从构造时的选项表查
        let theme_preset = self
            .theme_preset
            .read(cx)
            .selected_value()
            .copied()
            .and_then(|idx| self.preset_names.get(idx))
            .map(|l| crate::ui::app::theme::preset_storage_name(l))
            .unwrap_or_else(|| crate::ui::app::theme::DEFAULT_PRESET.to_string());
        // 显式校验范围而非静默钳制：越界直接报错，不落盘
        let max_messages = self
            .max_messages
            .read(cx)
            .value()
            .trim()
            .parse::<usize>()
            .map_err(|_| {
                i18n::tf(
                    "settings.max_messages_invalid",
                    &[("min", &MAX_MESSAGES_MIN), ("max", &MAX_MESSAGES_MAX)],
                )
            })?;
        if !(MAX_MESSAGES_MIN..=MAX_MESSAGES_MAX).contains(&max_messages) {
            return Err(i18n::tf(
                "settings.max_messages_invalid",
                &[("min", &MAX_MESSAGES_MIN), ("max", &MAX_MESSAGES_MAX)],
            ));
        }
        // 四个字段全部显式写出，避免 ..Default::default() 把开关项重置为默认值
        Ok(AppSettings {
            theme,
            language,
            theme_preset,
            max_messages,
            show_millis: self.show_millis,
            auto_check_update: self.auto_check_update,
            mcp_bridge_enabled: self.mcp_bridge_enabled,
            allow_cli_preset_management: self.allow_cli_preset_management,
            translucent_window: self.translucent_window,
        })
    }
}

/// 用系统文件管理器打开目录；失败弹 toast（不写日志，避免与日志落盘互相触发）。
fn open_in_file_manager(path: &Path, window: &mut Window, cx: &mut App) {
    #[cfg(target_os = "windows")]
    let mut cmd = std::process::Command::new("explorer");
    #[cfg(target_os = "macos")]
    let mut cmd = std::process::Command::new("open");
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = std::process::Command::new("xdg-open");

    cmd.arg(path);
    if let Err(e) = cmd.spawn() {
        window.push_notification(
            Notification::error(i18n::tf("settings.open_dir_failed", &[("e", &e)])),
            cx,
        );
    }
}

impl Render for SettingsDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let data_dir = self.data_dir.to_string_lossy().into_owned();
        let log_dir = self.log_dir.to_string_lossy().into_owned();
        let data_dir_for_open = self.data_dir.clone();
        let log_dir_for_open = self.log_dir.clone();

        v_flex()
            .gap_4()
            .w(px(500.))
            .child(field(
                i18n::t("settings.theme_preset"),
                named_select(&self.theme_preset, i18n::t("settings.theme_preset")),
            ))
            .child(field(
                i18n::t("settings.theme"),
                named_select(&self.theme, i18n::t("settings.theme")),
            ))
            .child(field(
                i18n::t("settings.language"),
                named_select(&self.language, i18n::t("settings.language")),
            ))
            .child(field(
                i18n::t("settings.max_messages"),
                Input::new(&self.max_messages),
            ))
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(i18n::tf(
                        "settings.byte_budget",
                        &[(
                            "n",
                            &format!("{}", MAX_CONNECTION_MESSAGE_BYTES / (1024 * 1024)),
                        )],
                    )),
            )
            .child(
                h_flex()
                    .justify_between()
                    .child(div().text_sm().child(i18n::t("settings.show_millis")))
                    .child(
                        Switch::new("show-millis")
                            .checked(self.show_millis)
                            .accessibility_label(i18n::t("settings.show_millis"))
                            .on_change(cx.listener(|this, v, _, cx| {
                                this.show_millis = *v;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                h_flex()
                    .justify_between()
                    .items_start()
                    .gap_4()
                    .child(
                        v_flex()
                            .gap_1()
                            .flex_1()
                            .min_w(px(0.))
                            .child(div().text_sm().child(i18n::t("settings.allow_cli_presets")))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(i18n::t("settings.allow_cli_presets_desc")),
                            ),
                    )
                    .child(
                        Switch::new("allow-cli-presets")
                            .checked(self.allow_cli_preset_management)
                            .flex_none()
                            .accessibility_label(i18n::t("settings.allow_cli_presets"))
                            .on_change(cx.listener(|this, v, _, cx| {
                                this.allow_cli_preset_management = *v;
                                cx.notify();
                            })),
                    ),
            )
            // 仅 Windows 展示：其他平台没有 Mica，开关只会造成困惑
            .when(cfg!(target_os = "windows"), |c| {
                c.child(
                    h_flex()
                        .justify_between()
                        .child(
                            div()
                                .text_sm()
                                .child(i18n::t("settings.translucent_window")),
                        )
                        .child(
                            Switch::new("translucent-window")
                                .checked(self.translucent_window)
                                .accessibility_label(i18n::t("settings.translucent_window"))
                                .on_change(cx.listener(|this, v, _, cx| {
                                    this.translucent_window = *v;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child(
                h_flex()
                    .justify_between()
                    .child(div().text_sm().child(i18n::t("settings.auto_update")))
                    .child(
                        Switch::new("auto-check-update")
                            .checked(self.auto_check_update)
                            .accessibility_label(i18n::t("settings.auto_update"))
                            .on_change(cx.listener(|this, v, _, cx| {
                                this.auto_check_update = *v;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                h_flex()
                    .justify_between()
                    .items_start()
                    .gap_4()
                    .child(
                        v_flex()
                            .gap_1()
                            .flex_1()
                            .min_w(px(0.))
                            .child(div().text_sm().child(i18n::t("settings.mcp_bridge")))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(i18n::t("settings.mcp_bridge_desc")),
                            ),
                    )
                    .child(
                        Switch::new("mcp-bridge")
                            .checked(self.mcp_bridge_enabled)
                            .flex_none()
                            .accessibility_label(i18n::t("settings.mcp_bridge"))
                            .on_change(cx.listener(|this, v, _, cx| {
                                this.mcp_bridge_enabled = *v;
                                cx.notify();
                            })),
                    ),
            )
            .child(div().h(px(1.)).bg(cx.theme().border).w_full())
            .child(field(
                i18n::t("settings.data_dir"),
                h_flex()
                    .gap_1()
                    .w_full()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_xs()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_color(cx.theme().muted_foreground)
                            .child(data_dir.clone()),
                    )
                    .child(Clipboard::new("copy-data-dir").value(data_dir.clone()))
                    .child(
                        Button::new("open-data-dir")
                            .icon(IconName::FolderOpen)
                            .label(i18n::t("settings.open_dir"))
                            .outline()
                            .xsmall()
                            .on_click(move |_, window, cx| {
                                open_in_file_manager(&data_dir_for_open, window, cx);
                            }),
                    ),
            ))
            .child(field(
                i18n::t("settings.log_dir"),
                h_flex()
                    .gap_1()
                    .w_full()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_xs()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_color(cx.theme().muted_foreground)
                            .child(log_dir.clone()),
                    )
                    .child(
                        Button::new("open-log-dir")
                            .icon(IconName::FolderOpen)
                            .label(i18n::t("settings.open_log_dir"))
                            .outline()
                            .xsmall()
                            .on_click(move |_, window, cx| {
                                // 日志目录可能尚未创建（从未产生过日志）
                                if let Err(e) = std::fs::create_dir_all(&log_dir_for_open) {
                                    window.push_notification(
                                        Notification::error(i18n::tf(
                                            "settings.mkdir_failed",
                                            &[("e", &e)],
                                        )),
                                        cx,
                                    );
                                    return;
                                }
                                open_in_file_manager(&log_dir_for_open, window, cx);
                            }),
                    ),
            ))
            .child(div().h(px(1.)).bg(cx.theme().border).w_full())
            .child(
                v_flex().gap_1().child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_sm()
                                .font_semibold()
                                .child(i18n::t("settings.about")),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(i18n::tf(
                                    "settings.version_line",
                                    &[
                                        ("v", &update::current_version()),
                                        ("src", &update::UPDATE_SOURCE),
                                    ],
                                ))
                                .child(i18n::t("settings.license")),
                        )
                        .child(self.render_update_row(window, cx))
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(i18n::t("settings.tagline")),
                        )
                        .child(
                            h_flex()
                                .gap_1()
                                .child(
                                    Button::new("about-site")
                                        .label("mqttx.app")
                                        .ghost()
                                        .xsmall()
                                        .tooltip(SITE_URL)
                                        .on_click(|_, _, cx| cx.open_url(SITE_URL)),
                                )
                                .child(
                                    Button::new("about-repo")
                                        .label("github.com/LiJoeAllen/mqttx")
                                        .ghost()
                                        .xsmall()
                                        .tooltip(REPO_URL)
                                        .on_click(|_, _, cx| cx.open_url(REPO_URL)),
                                ),
                        ),
                ),
            )
    }
}

pub fn open(app: Entity<MqttXApp>, window: &mut Window, cx: &mut App) {
    // 对话框是栈式叠加：标题栏菜单、快捷键、行内按钮等多个入口都会调 open，
    // 不加守卫会压入第二个模态，同 id 的控件在两层之间串台
    if window.has_active_dialog(cx) {
        return;
    }
    let (engine, initial, preset_names, data_dir, log_dir) = {
        let state = app.read(cx);
        (
            state.engine.clone(),
            state.settings.clone(),
            crate::ui::app::theme::theme_preset_names(cx),
            state.data_dir(),
            state.log_dir(),
        )
    };
    let dialog_view: Entity<SettingsDialog> = cx.new(|cx| {
        SettingsDialog::new(
            engine,
            app.clone(),
            initial,
            preset_names,
            (data_dir, log_dir),
            window,
            cx,
        )
    });
    let app_save = app.clone();
    window.open_dialog(cx, move |dialog, _window, _cx| {
        let body = dialog_view.clone();
        let for_collect = dialog_view.clone();
        let app_for_save = app_save.clone();
        dialog
            .w(px(560.))
            .title(i18n::t("titlebar.settings"))
            .child(body)
            .footer(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .w_full()
                    .child(
                        Button::new("settings-cancel")
                            .label(i18n::t("common.cancel"))
                            .outline()
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("settings-ok")
                            .label(i18n::t("common.save"))
                            .primary()
                            .on_click(move |_, window, cx| {
                                let result = for_collect.read(cx).collect(cx);
                                match result {
                                    Ok(settings) => {
                                        // save_settings 内部会 apply_theme + 整窗 refresh
                                        app_for_save.update(cx, |a, cx| {
                                            a.save_settings(settings, window, cx);
                                            cx.notify();
                                        });
                                        window.close_dialog(cx);
                                    }
                                    Err(e) => {
                                        window.push_notification(Notification::error(e), cx);
                                    }
                                }
                            }),
                    ),
            )
    });
}
