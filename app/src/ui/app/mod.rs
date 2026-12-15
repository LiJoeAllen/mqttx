//! 应用外壳：标题栏 + 连接侧边栏 + 多标签连接视图 + 引擎事件泵。
//!
//! - [`events`] 引擎事件 → 应用状态（连接状态、消息、日志）
//! - [`actions`] 用户动作（连接/订阅/预设/设置等状态写操作）
//! - [`io`] 连接配置导入导出
//! - [`theme`] 主题应用
//! - [`titlebar`] / [`sidebar`] / [`main_area`] 渲染分区
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::InputState;
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::resizable::{ResizableState, h_resizable, resizable_panel};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    ActiveTheme as _, Selectable as _, Sizable as _, StyledExt as _, Theme, ThemeMode,
    WindowExt as _, h_flex, notification::Notification, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Bounds, Context, Entity, InteractiveElement as _, IntoElement,
    KeyBinding, ParentElement as _, Pixels, Render, StatefulInteractiveElement as _, Styled as _,
    Window, WindowBounds, div, px,
};

use crate::aliyun::AliyunPreset;
use crate::model::{
    AppSettings, ConnectionConfig, ConnectionStatus, GlobalVariable, LogEntry, MessageRing,
    PublishPreset, SubAgg, Subscription, ThemeModePref, TopicStats,
};
use crate::mqtt::MqttEngine;
use crate::store::{Storage, UiState, WindowFrame};
use crate::ui::connection_view::ConnectionView;
use crate::ui::i18n::{self, Lang};
use crate::update;

mod actions;
mod events;
mod io;
mod main_area;
mod sidebar;
pub(crate) mod theme;
mod titlebar;

use theme::apply_theme;

const MAX_LOGS: usize = 3000;
/// 可拖动分栏默认宽度与范围（逻辑像素）。持久化值读取/写入都按该范围收敛，
/// 避免旧状态或手改 ui-state.json 把某一栏挤到不可用。
pub(crate) const SIDEBAR_WIDTH_DEFAULT: f32 = 264.;
pub(crate) const SIDEBAR_WIDTH_MIN: f32 = 180.;
pub(crate) const SIDEBAR_WIDTH_MAX: f32 = 420.;
pub(crate) const SUBS_WIDTH_DEFAULT: f32 = 248.;
pub(crate) const SUBS_WIDTH_MIN: f32 = 180.;
pub(crate) const SUBS_WIDTH_MAX: f32 = 440.;
pub(crate) const DETAIL_WIDTH_DEFAULT: f32 = 340.;
pub(crate) const DETAIL_WIDTH_MIN: f32 = 240.;
pub(crate) const DETAIL_WIDTH_MAX: f32 = 640.;
pub(crate) const PRESETS_LIST_WIDTH_DEFAULT: f32 = 260.;
pub(crate) const PRESETS_LIST_WIDTH_MIN: f32 = 180.;
pub(crate) const PRESETS_LIST_WIDTH_MAX: f32 = 380.;
pub(crate) const ALIYUN_LIST_WIDTH_DEFAULT: f32 = 160.;
pub(crate) const ALIYUN_LIST_WIDTH_MIN: f32 = 110.;
pub(crate) const ALIYUN_LIST_WIDTH_MAX: f32 = 300.;
/// 消息流列宽（时间 / 方向 / 主题 / QoS / 大小 / 负载），含单元格右侧间距。
pub(crate) const MESSAGE_COLUMN_WIDTHS_DEFAULT: [f32; 6] = [104., 24., 150., 36., 56., 210.];
pub(crate) const MESSAGE_COLUMN_WIDTHS_MIN: [f32; 6] = [90., 22., 60., 32., 48., 60.];
pub(crate) const MESSAGE_COLUMN_WIDTHS_MAX: [f32; 6] = [240., 80., 1200., 120., 220., 1600.];

fn clamp_width(value: Option<f32>, default: f32, min: f32, max: f32) -> f32 {
    value
        .filter(|v| v.is_finite())
        .unwrap_or(default)
        .clamp(min, max)
}

fn normalize_message_column_widths(values: Option<Vec<f32>>) -> [f32; 6] {
    let mut out = MESSAGE_COLUMN_WIDTHS_DEFAULT;
    if let Some(values) = values {
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = clamp_width(
                values.get(i).copied(),
                MESSAGE_COLUMN_WIDTHS_DEFAULT[i],
                MESSAGE_COLUMN_WIDTHS_MIN[i],
                MESSAGE_COLUMN_WIDTHS_MAX[i],
            );
        }
    }
    out
}
/// 引擎 → UI 的事件队列容量（有界，见 `MqttEngine::emit` 的丢弃策略）
const EVENT_QUEUE_CAPACITY: usize = 1024;

// 应用级快捷键动作（context=None：任意焦点状态下都匹配）。
gpui_kit::actions!(
    mqttx,
    [
        NewConnection,
        OpenSettings,
        ExportConnections,
        ImportConnections,
        OpenResourceMonitor,
        PublishMessage,
        ToggleSidebar,
        CloseActiveTab,
        NextTab,
        PrevTab,
        FocusMessageFilter
    ]
);

/// 侧边栏分组过滤；chips 只做列表过滤，分组重命名/删除通过编辑连接的分组字段完成。
#[derive(Clone, PartialEq, Eq)]
enum GroupFilter {
    All,
    Ungrouped,
    Named(String),
}

/// 全局 action 回调只有 `&mut App`：先 defer 出当前分发栈，再取活动窗口回到实体执行，
/// 避免在窗口借用期间重入 `update`。
fn run_on_active_window(
    cx: &mut App,
    weak: gpui_kit::WeakEntity<MqttXApp>,
    f: impl FnOnce(Entity<MqttXApp>, &mut Window, &mut App) + 'static,
) {
    let Some(handle) = cx.active_window() else {
        return;
    };
    cx.defer(move |cx| {
        let Some(entity) = weak.upgrade() else {
            return;
        };
        let _ = handle.update(cx, move |_, window, cx| f(entity, window, cx));
    });
}

pub struct MqttXApp {
    storage: Storage,
    pub engine: std::sync::Arc<MqttEngine>,
    _pump: gpui_kit::Task<()>,
    /// 变量落盘防抖泵：消费防抖触发并统一写盘（与引擎事件泵同型）
    _vars_pump: gpui_kit::Task<()>,
    // ── 持久化数据 ──
    pub connections: Vec<ConnectionConfig>,
    pub subscriptions: Vec<Subscription>,
    pub presets: Vec<PublishPreset>,
    pub variables: Vec<GlobalVariable>,
    pub aliyun_presets: Vec<AliyunPreset>,
    pub settings: AppSettings,

    // ── 运行时状态 ──
    pub statuses: HashMap<String, ConnectionStatus>,
    pub errors: HashMap<String, String>,
    /// 每连接消息环形缓冲：键为驻留后的连接 ID，条数 + 字节预算双重约束
    pub messages: HashMap<Arc<str>, MessageRing>,
    /// 每连接收发统计（累计条数 + 最近 5 秒滑窗速率），随消息入缓冲累加
    pub msg_stats: HashMap<Arc<str>, crate::model::MsgStats>,
    /// 每连接实际收到的主题统计（订阅树「流量感知」的数据源）
    pub topic_stats: HashMap<Arc<str>, TopicStats>,
    /// 每订阅权威流量聚合（keyed by 连接 id）：订阅树节点计数以此为准，
    /// 不随主题明细的 LRU 淘汰失真
    pub sub_traffic: HashMap<Arc<str>, HashMap<String, SubAgg>>,
    /// Arc 共享：日志面板每帧最多克隆 3000 条，深拷贝会让渲染线程每秒
    /// 产生数十万次 String 堆分配；改 Arc 后仅增加引用计数
    pub logs: VecDeque<Arc<LogEntry>>,
    pub seq: u64,

    // ── 标签与视图 ──
    open_tabs: Vec<String>,
    active_tab: Option<String>,
    views: HashMap<String, Entity<ConnectionView>>,

    search: Entity<InputState>,
    /// 分组过滤状态（chips 点击切换，与搜索条件叠加）
    group_filter: GroupFilter,
    /// 原生文件对话框进行中标记（对话框阻塞后台线程，防止重复弹出）
    file_dialog_open: bool,
    /// 按日期缓存的日志文件句柄（日期, 文件），避免每条日志都重新打开文件
    log_file: Option<(String, std::fs::File)>,
    /// 变量落盘防抖：编辑期间置脏，停顿 500ms 后由 vars 泵统一写盘
    variables_dirty: bool,
    /// 变量落盘防抖触发通道（引擎定时器到点后发令）
    variables_flush_tx: smol::channel::Sender<()>,
    /// 系统外观变化订阅：设置为「跟随系统」时重应用主题，随实体存活
    _appearance_obs: gpui_kit::Subscription,
    /// 窗口置顶状态（标题栏钉子按钮切换）
    pinned: bool,
    /// 连接侧栏抽屉收起状态（Ctrl+B / rail 按钮切换，随 ui-state 持久化）
    sidebar_collapsed: bool,
    /// 可拖动分栏宽度（逻辑像素，随 ui-state 持久化）
    sidebar_width: f32,
    subs_width: f32,
    detail_width: f32,
    presets_list_width: f32,
    aliyun_list_width: f32,
    /// 消息流六列宽度（逻辑像素）
    message_column_widths: [f32; 6],
    /// 侧栏 ↔ 主区分栏状态（拖拽中由组件维护）
    sidebar_resize: Entity<ResizableState>,
    /// 上次窗口帧（大小/位置/最大化），bounds 观察器更新，随 ui-state 落盘
    last_window_frame: Option<WindowFrame>,
    /// 最近一次窗口帧变化的时刻：泵据此判断是否已静止满 500ms 才写盘
    /// （schedule_debounced 无法取消已排定的定时器，靠静止检查抑制拖动期间的写盘）
    last_bounds_change: Option<std::time::Instant>,
    /// 窗口帧落盘防抖触发通道（观察器发令 + 泵重排用）
    bounds_flush_tx: smol::channel::Sender<()>,
    /// 窗口帧观察订阅：随实体存活，drop 即取消
    _bounds_obs: gpui_kit::Subscription,
    /// 窗口帧落盘防抖泵
    _bounds_pump: gpui_kit::Task<()>,
    /// 本机 CLI/MCP 桥接运行时（设置开启时存在）
    pub(crate) bridge: Option<crate::bridge::BridgeRuntime>,
    /// CLI/MCP 会话内订阅：不落盘，重连时随 on_connected 恢复
    pub(crate) agent_subs: Vec<Subscription>,
    /// 等待窗口确认的桥接建预设请求（presets.create 暂存区，同一时刻至多一笔）
    pub(crate) pending_preset: Option<crate::bridge::PendingPreset>,
    /// 主窗口句柄：桥接线程用它弹确认框（单窗口应用，new 时锁定）
    pub(crate) window_handle: gpui_kit::AnyWindowHandle,
    /// clientId 占用（SessionTakenOver）已弹过确认的连接：**取消后本会话
    /// 永不再弹**；「确认改随机」时移除记录以重新允许下一次提示。弹窗时
    /// 悲观插入——对话框开着期间与取消后的再次被踢都不会重复弹
    takeover_declined: std::collections::HashSet<String>,
}

impl MqttXApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let storage = Storage::new();
        let connections = storage.load_connections();
        let subscriptions = storage.load_subscriptions();
        let presets = storage.load_presets();
        let variables = storage.load_variables();
        let aliyun_presets = storage.load_aliyun();
        let settings = storage.load_settings();

        // 官方捆绑预设已在 bootstrap（main）注册，这里按保存的选择分派
        if settings.theme_preset != theme::DEFAULT_PRESET {
            if !theme::apply_theme_preset(&settings.theme_preset, cx) {
                apply_theme(settings.theme, cx);
            }
        } else {
            apply_theme(settings.theme, cx);
        }
        // 窗口材质（Mica）：Windows 11 22H2+ 按设置启用。上面的主题应用刚把
        // 表面色重载成实色，这里统一补半透明；backdrop 在首帧前同步生效
        let material = settings.translucent_window && crate::platform::supports_mica();
        crate::platform::set_window_material(window, material);
        theme::apply_material_tint(cx, material);
        // 界面语言：设置显式指定优先，跟随系统时按系统 locale 解析
        i18n::set_lang(match settings.language {
            crate::model::LanguagePref::Zh => Lang::Zh,
            crate::model::LanguagePref::En => Lang::En,
            crate::model::LanguagePref::System => i18n::from_system(),
        });

        // 有界事件队列：引擎侧对高频事件（消息/日志）做丢弃并计数，保证 UI 消费
        // 不过来时内存有上界。1024 × 单条最大 128KB ≈ 最坏 128MB，常规消息下几百 KB。
        let (tx, rx) = smol::channel::bounded(EVENT_QUEUE_CAPACITY);
        let engine = MqttEngine::new(tx);

        let weak = cx.entity().downgrade();
        let pump = cx.spawn_in(
            window,
            async move |_this, cx: &mut gpui_kit::AsyncWindowContext| {
                while let Ok(event) = rx.recv().await {
                    weak.update_in(cx, |app, window, cx| {
                        app.on_engine_event(event, window, cx);
                    })
                    .ok();
                }
            },
        );

        // 变量落盘防抖泵：persist_variables_soon 经引擎定时器（500ms）发来触发，
        // 到点后统一把脏变量写盘。编辑期间内存即时生效，磁盘只按停顿节流，
        // 避免连续键入时每个键击都触发一次 fsync。
        let (flush_tx, flush_rx) = smol::channel::bounded::<()>(1);
        let weak = cx.entity().downgrade();
        let vars_pump = cx.spawn_in(
            window,
            async move |_this, cx: &mut gpui_kit::AsyncWindowContext| {
                while flush_rx.recv().await.is_ok() {
                    weak.update_in(cx, |app, _window, _cx| {
                        if app.variables_dirty {
                            app.variables_dirty = false;
                            app.storage.save_variables(&app.variables);
                        }
                    })
                    .ok();
                }
            },
        );

        // 窗口帧落盘防抖泵：只有窗口连续静止满 500ms 才写盘。
        // schedule_debounced 的定时器不可取消，拖动期间每次 bounds 变化都会排一个，
        // 所以泵被唤醒后先检查静止时长，不足则按剩余时间重排（通道容量 1 自动合并）
        const BOUNDS_QUIET: std::time::Duration = std::time::Duration::from_millis(500);
        let (bounds_tx, bounds_rx) = smol::channel::bounded::<()>(1);
        let weak = cx.entity().downgrade();
        let bounds_pump = cx.spawn_in(
            window,
            async move |_this, cx: &mut gpui_kit::AsyncWindowContext| {
                while bounds_rx.recv().await.is_ok() {
                    weak.update_in(cx, |app, _window, _cx| {
                        let Some(changed) = app.last_bounds_change else {
                            return;
                        };
                        let elapsed = changed.elapsed();
                        if elapsed < BOUNDS_QUIET {
                            // 仍在拖动/缩放：按剩余静止时间重排检查
                            app.engine.schedule_debounced(
                                BOUNDS_QUIET - elapsed,
                                app.bounds_flush_tx.clone(),
                            );
                            return;
                        }
                        app.persist_ui_state();
                    })
                    .ok();
                }
            },
        );

        // 窗口大小/位置记忆：bounds 变化时更新内存中的窗口帧，防抖落盘
        let bounds_obs = {
            let bounds_tx_obs = bounds_tx.clone();
            cx.observe_window_bounds(window, move |app, window, _cx| {
                let to_frame = |b: Bounds<Pixels>| WindowFrame {
                    x: b.origin.x.as_f32(),
                    y: b.origin.y.as_f32(),
                    width: b.size.width.as_f32(),
                    height: b.size.height.as_f32(),
                    maximized: false,
                };
                app.last_window_frame = Some(match window.window_bounds() {
                    WindowBounds::Windowed(b) => to_frame(b),
                    WindowBounds::Maximized(b) => {
                        let mut f = to_frame(b);
                        f.maximized = true;
                        f
                    }
                    WindowBounds::Fullscreen(b) => to_frame(b),
                });
                app.last_bounds_change = Some(std::time::Instant::now());
                app.engine.schedule_debounced(
                    std::time::Duration::from_millis(500),
                    bounds_tx_obs.clone(),
                );
            })
        };

        // OTA：清理上次自更新遗留文件；开启自动检查则后台静默检查并下载，
        // 下载完成后弹对话框征得同意再安装（不自动重启）。
        update::cleanup_old();
        // 自动连接：勾选「启动时自动连接」的连接逐个拉起（引擎异步建连）
        for cfg in connections
            .iter()
            .filter(|c| c.auto_connect)
            .cloned()
            .collect::<Vec<_>>()
        {
            let mut cfg = cfg;
            crate::model::render_will_templates(&mut cfg, &variables);
            engine.connect(cfg);
        }

        // 会话恢复：载入上次打开的标签页（过滤掉已删除的连接）。
        // 若无可恢复标签且启用了自动连接，则自动打开第一个自动连接的工作区，
        // 避免「连接已在后台连上、主区却演空态」的不连贯。
        let ui_state = storage.load_ui_state();
        let conn_ids: std::collections::HashSet<String> =
            connections.iter().map(|c| c.id.clone()).collect();
        let restored_tabs: Vec<String> = ui_state
            .open_tabs
            .into_iter()
            .filter(|id| conn_ids.contains(id))
            .collect();
        let restored_active = ui_state.active_tab.filter(|id| restored_tabs.contains(id));
        let auto_first = connections
            .iter()
            .find(|c| c.auto_connect)
            .map(|c| c.id.clone());
        let defer_tabs = restored_tabs.clone();
        let defer_active = restored_active.clone();
        cx.defer_in(window, move |app, window, cx| {
            if defer_tabs.is_empty() {
                if let Some(id) = auto_first {
                    app.open_tab(&id, window, cx);
                }
                return;
            }
            for id in defer_tabs {
                app.open_tab(&id, window, cx);
            }
            if let Some(id) = defer_active {
                app.active_tab = Some(id);
            }
            cx.notify();
        });
        if settings.auto_check_update {
            let rx = engine.run_blocking(update::check_and_download);
            let weak = cx.entity().downgrade();
            cx.spawn_in(
                window,
                async move |_this, cx: &mut gpui_kit::AsyncWindowContext| {
                    match rx.recv().await {
                        Ok(Ok(Some(staged))) => {
                            weak.update_in(cx, |app, window, cx| {
                                app.app_log(
                                    crate::model::LogLevel::Info,
                                    "ota.staged_auto",
                                    i18n::tf("log.ota.staged_auto", &[("v", &staged.version)]),
                                );
                                let app_entity = cx.entity();
                                window.open_dialog(cx, move |dialog, _, _cx| {
                                    let app_entity = app_entity.clone();
                                    let staged = staged.clone();
                                    let staged_skip = staged.clone();
                                    let staged_consent = staged.clone();
                                    dialog
                                        .w(px(440.))
                                        .title(i18n::t("update.ready_title"))
                                        .child(
                                            v_flex()
                                                .gap_2()
                                                .child(div().text_sm().child(i18n::tf(
                                                    "update.ready_body",
                                                    &[("v", &staged.version)],
                                                )))
                                                .when(
                                                    update::install_mode()
                                                        == update::InstallMode::Installed,
                                                    |v| {
                                                        v.child(div().text_xs().child(i18n::t(
                                                            "update.installer_note",
                                                        )))
                                                    },
                                                ),
                                        )
                                        .footer(
                                            h_flex()
                                                .gap_2()
                                                .justify_end()
                                                .w_full()
                                                .child(
                                                    Button::new("upd-skip")
                                                        .label(i18n::t("update.not_now"))
                                                        .outline()
                                                        .on_click(move |_, window, cx| {
                                                            // 拒绝本次更新：删除暂存包，
                                                            // 下次启动不会被自动安装
                                                            update::discard_staged(&staged_skip);
                                                            window.close_dialog(cx);
                                                        }),
                                                )
                                                .child(
                                                    Button::new("upd-later")
                                                        .label(i18n::t("update.install_later"))
                                                        .outline()
                                                        .on_click(move |_, window, cx| {
                                                            // 同意标记：启动时据此自动安装；
                                                            // 用户跳过对话框则不会强制升级
                                                            update::mark_install_consent(
                                                                &staged_consent,
                                                            );
                                                            window.close_dialog(cx);
                                                        }),
                                                )
                                                .child(
                                                    Button::new("upd-now")
                                                        .label(i18n::t("update.install_now"))
                                                        .primary()
                                                        .on_click(move |_, window, cx| {
                                                            window.close_dialog(cx);
                                                            let install =
                                                                update::install_staged(&staged);
                                                            if let Err(e) = &install {
                                                                app_entity.update(cx, |app, _cx| {
                                                                    app.app_log(
                                                                        crate::model::LogLevel::Error,
                                                                        "ota.install_failed",
                                                                        i18n::tf(
                                                                            "log.ota.install_failed",
                                                                            &[("v", &staged.version), ("e", e)],
                                                                        ),
                                                                    );
                                                                });
                                                            }
                                                            match install {
                                                                Err(e) => {
                                                                    window.push_notification(
                                                                        Notification::error(i18n::tf(
                                                                            "update.install_failed",
                                                                            &[("e", &e)],
                                                                        )),
                                                                        cx,
                                                                    );
                                                                }
                                                                Ok(()) => {
                                                                    app_entity.update(cx, |app, _cx| {
                                                                        app.app_log(
                                                                            crate::model::LogLevel::Info,
                                                                            "ota.install_now",
                                                                            i18n::tf(
                                                                                "log.ota.install_now",
                                                                                &[("v", &staged.version)],
                                                                            ),
                                                                        );
                                                                    });
                                                                    cx.quit();
                                                                }
                                                            }
                                                        }),
                                                ),
                                        )
                                });
                            })
                            .ok();
                        }
                        // 检查/下载失败不打扰用户，但也不能完全无声
                        Ok(Err(e)) => {
                            eprintln!("[app] 启动更新检查失败: {e}");
                            // 离线/超时/代理拦截是用户环境的常态，只留本地日志；
                            // 发布数据异常（缺资产、缺侧车、哈希不符）才进错误追踪。
                            if !update::is_offline_failure(&e) {
                                sentry::capture_message(
                                    &format!("startup update check failed: {e}"),
                                    sentry::Level::Warning,
                                );
                            }
                        }
                        _ => {}
                    }
                },
            )
            .detach();
        }

        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder(i18n::t("sidebar.search")));

        // 自验后门：MQTTX_OPEN_RESMON=1 启动时直接打开资源监控
        // （与 MQTTX_VERSION_OVERRIDE 同类的测试入口，供自动化验证 UI）。
        // defer 到 effects 阶段执行，避免在 MqttXApp 构造借用内嵌套打开
        if std::env::var("MQTTX_OPEN_RESMON").as_deref() == Ok("1") {
            cx.defer_in(window, move |_, window, cx| {
                crate::ui::dialogs::resource_dialog::open(cx.entity(), window, cx);
            });
        }

        // 「跟随系统」：监听系统外观（深浅色）变化，仅在设置为 System 时重应用主题。
        // 订阅需随实体存活，dropped 即取消，故存入字段。
        let appearance_weak = cx.entity().downgrade();
        let appearance_obs = window.observe_window_appearance(move |window, cx| {
            let Some(app) = appearance_weak.upgrade() else {
                return;
            };
            // 官方捆绑预设自带明暗，系统深浅切换不干预（避免冲掉用户选择）
            if app.read(cx).settings.theme_preset != theme::DEFAULT_PRESET {
                return;
            }
            if app.read(cx).settings.theme != ThemeModePref::System {
                return;
            }
            let mode = ThemeMode::from(window.appearance());
            Theme::change(mode, Some(window), cx);
            // 主题重载把表面色恢复成实色，材质模式的半透明需要重应用
            let material =
                app.read(cx).settings.translucent_window && crate::platform::supports_mica();
            theme::apply_material_tint(cx, material);
            // Theme::change 只更新全局令牌，不保证整窗重绘；未损坏区域会
            // 滞留旧主题像素（实测发布栏长期不收敛），强制重画一次
            window.refresh();
        });

        // ── 全局快捷键：绑定 + action 注册 ──
        // 元素级 on_action 依赖焦点路径，无焦点时分发从树根开始收不到；
        // 全局 action 在冒泡末端必达，经 defer 取窗口避免在分发栈内重入。
        cx.bind_keys([
            KeyBinding::new("ctrl-n", NewConnection, None),
            KeyBinding::new("ctrl-,", OpenSettings, None),
            KeyBinding::new("ctrl-shift-e", ExportConnections, None),
            KeyBinding::new("ctrl-shift-i", ImportConnections, None),
            KeyBinding::new("ctrl-shift-r", OpenResourceMonitor, None),
            KeyBinding::new("ctrl-enter", PublishMessage, None),
            KeyBinding::new("ctrl-b", ToggleSidebar, None),
            KeyBinding::new("ctrl-w", CloseActiveTab, None),
            KeyBinding::new("ctrl-tab", NextTab, None),
            KeyBinding::new("ctrl-shift-tab", PrevTab, None),
            KeyBinding::new("ctrl-f", FocusMessageFilter, None),
        ]);
        let weak = cx.entity().downgrade();
        // Context 上有同名 on_action（绘制期注册），这里必须走 App 的全局注册
        App::on_action::<NewConnection>(cx, move |_, cx| {
            let w = weak.clone();
            run_on_active_window(cx, w, |entity, window, cx| {
                if window.has_active_dialog(cx) {
                    return;
                }
                entity.update(cx, |app, cx| app.open_connection_form(None, window, cx));
            });
        });
        let weak = cx.entity().downgrade();
        App::on_action::<OpenSettings>(cx, move |_, cx| {
            let w = weak.clone();
            run_on_active_window(cx, w, |entity, window, cx| {
                if window.has_active_dialog(cx) {
                    return;
                }
                crate::ui::dialogs::settings_dialog::open(entity, window, cx);
            });
        });
        let weak = cx.entity().downgrade();
        App::on_action::<OpenResourceMonitor>(cx, move |_, cx| {
            let w = weak.clone();
            run_on_active_window(cx, w, |entity, window, cx| {
                if window.has_active_dialog(cx) {
                    return;
                }
                crate::ui::dialogs::resource_dialog::open(entity, window, cx);
            });
        });
        let weak = cx.entity().downgrade();
        App::on_action::<ExportConnections>(cx, move |_, cx| {
            let w = weak.clone();
            run_on_active_window(cx, w, |entity, window, cx| {
                // 与新建/设置一致：对话框打开时不叠加文件对话框
                if window.has_active_dialog(cx) {
                    return;
                }
                entity.update(cx, |app, cx| app.export_connections(window, cx));
            });
        });
        let weak = cx.entity().downgrade();
        App::on_action::<ImportConnections>(cx, move |_, cx| {
            let w = weak.clone();
            run_on_active_window(cx, w, |entity, window, cx| {
                if window.has_active_dialog(cx) {
                    return;
                }
                entity.update(cx, |app, cx| app.import_connections(window, cx));
            });
        });
        // Ctrl+Enter 全局发送：焦点在负载框、QoS 下拉或任意位置都能发送，
        // 不再依赖焦点恰好落在某个输入框上（无标签页时静默忽略）
        let weak = cx.entity().downgrade();
        App::on_action::<PublishMessage>(cx, move |_, cx| {
            let w = weak.clone();
            run_on_active_window(cx, w, |entity, window, cx| {
                if window.has_active_dialog(cx) {
                    return;
                }
                entity.update(cx, |app, cx| {
                    if let Some(tab) = app.active_tab.clone()
                        && let Some(view) = app.views.get(&tab).cloned()
                    {
                        view.update(cx, |view, cx| view.do_publish(window, cx));
                    }
                });
            });
        });
        // Ctrl+B 抽屉式收起/展开连接侧栏
        let weak = cx.entity().downgrade();
        App::on_action::<ToggleSidebar>(cx, move |_, cx| {
            let w = weak.clone();
            run_on_active_window(cx, w, |entity, _, cx| {
                entity.update(cx, |app, cx| app.toggle_sidebar(cx));
            });
        });
        // Ctrl+W 关闭当前标签页
        let weak = cx.entity().downgrade();
        App::on_action::<CloseActiveTab>(cx, move |_, cx| {
            let w = weak.clone();
            run_on_active_window(cx, w, |entity, _, cx| {
                entity.update(cx, |app, cx| {
                    if let Some(tab) = app.active_tab.clone() {
                        app.close_tab(&tab, cx);
                    }
                });
            });
        });
        // Ctrl+Tab / Ctrl+Shift+Tab 在打开的标签页间循环切换
        let weak = cx.entity().downgrade();
        App::on_action::<NextTab>(cx, move |_, cx| {
            let w = weak.clone();
            run_on_active_window(cx, w, |entity, _, cx| {
                entity.update(cx, |app, cx| app.cycle_tab(1, cx));
            });
        });
        let weak = cx.entity().downgrade();
        App::on_action::<PrevTab>(cx, move |_, cx| {
            let w = weak.clone();
            run_on_active_window(cx, w, |entity, _, cx| {
                entity.update(cx, |app, cx| app.cycle_tab(-1, cx));
            });
        });
        // Ctrl+F 聚焦当前工作区的消息过滤框
        let weak = cx.entity().downgrade();
        App::on_action::<FocusMessageFilter>(cx, move |_, cx| {
            let w = weak.clone();
            run_on_active_window(cx, w, |entity, window, cx| {
                if window.has_active_dialog(cx) {
                    return;
                }
                entity.update(cx, |app, cx| {
                    if let Some(tab) = app.active_tab.clone()
                        && let Some(view) = app.views.get(&tab).cloned()
                    {
                        view.update(cx, |view, cx| view.focus_filter(window, cx));
                    }
                });
            });
        });

        // 设置开启时延迟到实体构造后启动桥接：start_bridge 需要 cx.entity()。
        if settings.mcp_bridge_enabled {
            cx.defer_in(window, |app, window, cx| {
                if let Err(e) = app.start_bridge(cx) {
                    app.settings.mcp_bridge_enabled = false;
                    app.storage.save_settings(&app.settings);
                    window.push_notification(
                        Notification::error(i18n::tf("settings.mcp_bridge_failed", &[("e", &e)])),
                        cx,
                    );
                }
            });
        }

        let sidebar_resize = cx.new(|_| ResizableState::default());

        Self {
            storage,
            engine,
            _pump: pump,
            _vars_pump: vars_pump,
            connections,
            subscriptions,
            presets,
            variables,
            aliyun_presets,
            settings,
            statuses: HashMap::new(),
            errors: HashMap::new(),
            messages: HashMap::new(),
            msg_stats: HashMap::new(),
            topic_stats: HashMap::new(),
            sub_traffic: HashMap::new(),
            logs: VecDeque::with_capacity(MAX_LOGS),
            seq: 0,
            // 标签恢复统一走下方 defer 的 open_tab（负责创建视图实体），
            // 这里不能预填 open_tabs：预填会让 open_tab 误判标签已存在而跳过建视图
            open_tabs: Vec::new(),
            active_tab: None,
            views: HashMap::new(),
            search,
            group_filter: GroupFilter::All,
            file_dialog_open: false,
            log_file: None,
            variables_dirty: false,
            variables_flush_tx: flush_tx,
            _appearance_obs: appearance_obs,
            pinned: false,
            sidebar_collapsed: ui_state.sidebar_collapsed,
            sidebar_width: clamp_width(
                ui_state.sidebar_width,
                SIDEBAR_WIDTH_DEFAULT,
                SIDEBAR_WIDTH_MIN,
                SIDEBAR_WIDTH_MAX,
            ),
            subs_width: clamp_width(
                ui_state.subs_width,
                SUBS_WIDTH_DEFAULT,
                SUBS_WIDTH_MIN,
                SUBS_WIDTH_MAX,
            ),
            detail_width: clamp_width(
                ui_state.detail_width,
                DETAIL_WIDTH_DEFAULT,
                DETAIL_WIDTH_MIN,
                DETAIL_WIDTH_MAX,
            ),
            presets_list_width: clamp_width(
                ui_state.presets_list_width,
                PRESETS_LIST_WIDTH_DEFAULT,
                PRESETS_LIST_WIDTH_MIN,
                PRESETS_LIST_WIDTH_MAX,
            ),
            aliyun_list_width: clamp_width(
                ui_state.aliyun_list_width,
                ALIYUN_LIST_WIDTH_DEFAULT,
                ALIYUN_LIST_WIDTH_MIN,
                ALIYUN_LIST_WIDTH_MAX,
            ),
            message_column_widths: normalize_message_column_widths(ui_state.message_column_widths),
            sidebar_resize,
            // 初始值取持久化的上次窗口帧：用户未拖动/缩放时（观察器未触发）
            // 落盘不得把它抹掉
            last_window_frame: ui_state.window,
            last_bounds_change: None,
            bounds_flush_tx: bounds_tx,
            _bounds_obs: bounds_obs,
            _bounds_pump: bounds_pump,
            bridge: None,
            agent_subs: Vec::new(),
            pending_preset: None,
            window_handle: window.window_handle(),
            takeover_declined: std::collections::HashSet::new(),
        }
    }

    /// 启动本机桥接（已启动则无操作）。
    pub(crate) fn start_bridge(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        if self.bridge.is_some() {
            return Ok(());
        }
        let runtime = crate::bridge::start(
            cx.entity().downgrade(),
            self.storage.bridge_path(),
            crate::update::current_version().to_string(),
            cx,
        )?;
        let port = runtime.port();
        self.bridge = Some(runtime);
        self.app_log(
            crate::model::LogLevel::Info,
            "bridge.started",
            i18n::tf("log.bridge.started", &[("port", &port.to_string())]),
        );
        Ok(())
    }

    pub(crate) fn stop_bridge(&mut self) {
        // 未启动过就不记日志，避免开关保存路径的噪音
        if self.bridge.take().is_some() {
            self.app_log(
                crate::model::LogLevel::Info,
                "bridge.stopped",
                i18n::t("log.bridge.stopped").to_string(),
            );
        }
    }

    // ── 引擎事件 ──────────────────────────────────────────────────────────
}

impl Render for MqttXApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 0.7 起 Root 自动渲染 dialog/sheet/notification 层，内容视图无需再手动挂载。
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_titlebar(window, cx))
            .child(if self.sidebar_collapsed {
                // 连接侧栏抽屉收起：只剩窄 rail（Ctrl+B 或 rail 按钮拉回）
                h_flex()
                    .flex_1()
                    .min_h(px(0.))
                    .child(self.render_sidebar_rail(cx).into_any_element())
                    .child(self.render_main(window, cx))
                    .into_any_element()
            } else {
                let width = self.sidebar_width;
                let weak = cx.entity().downgrade();
                let sidebar = self.render_sidebar(window, cx).into_any_element();
                let main = self.render_main(window, cx).into_any_element();
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .min_w(px(0.))
                    .child(
                        h_resizable("app-shell")
                            .with_state(&self.sidebar_resize)
                            .on_resize(move |state, _, cx| {
                                if let Some(size) = state.read(cx).sizes().first() {
                                    let width = size.as_f32();
                                    let _ = weak.update(cx, |app, cx| {
                                        app.set_sidebar_width(width);
                                        cx.notify();
                                    });
                                }
                            })
                            .child(
                                resizable_panel()
                                    .size(px(width))
                                    .size_range(px(SIDEBAR_WIDTH_MIN)..px(SIDEBAR_WIDTH_MAX))
                                    .fixed()
                                    .child(sidebar),
                            )
                            .child(resizable_panel().child(main)),
                    )
                    .into_any_element()
            })
    }
}
