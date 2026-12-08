// 发布构建不创建控制台窗口（GUI 子系统）；debug 构建保留控制台，
// 便于直接查看 eprintln / tracing 日志输出。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use gpui_kit::component::TitleBar;
use gpui_kit::*;

use mqttx_desktop::ui;
use mqttx_desktop::update;

/// 自建 Sentry（rustrak）：panic 与关键错误上报。
const SENTRY_DSN: &str =
    "https://9853b05c2a3a4fce921c650587168f49@api.rustrak.sentry.heavenlybook.cn/8";

/// 返回的 guard 必须在程序整个生命周期内存活，drop 即停用上报。
fn init_sentry() -> sentry::ClientInitGuard {
    sentry::init(
        sentry::ClientOptions::new()
            .dsn(SENTRY_DSN)
            // 与更新检查用同一版本来源（尊重 MQTTX_VERSION_OVERRIDE），保持一致
            .release(format!("mqttx@{}", update::current_version())),
    )
}

fn main() {
    // [debug] 栈溢出排查：捕获库内 tracing（registry observer 的 Reload 日志）
    tracing_subscriber::fmt()
        .with_max_level(tracing_subscriber::filter::LevelFilter::INFO)
        .with_writer(std::io::stderr)
        .init();
    // 资源监控的运行时长基准
    mqttx_desktop::sysmon::init();
    // OTA 收尾：清理遗留文件；若暂存区有待安装的新版本且用户已同意
    // （「下次启动安装」），在进入 UI 前完成安装。安装版把暂存的 Setup.exe
    // 交给静默安装器（安装器负责替换并重启）；便携版保持自替换重启。
    update::cleanup_old();
    if let Some(staged) = update::load_staged() {
        if update::install_consent_matches(&staged) {
            match update::install_staged(&staged) {
                Ok(()) => {
                    // 安装器/新进程已拉起，当前进程立即退出
                    std::process::exit(0);
                }
                Err(_) => {
                    // 安装失败：清除同意标记，继续正常启动，
                    // 由应用内的更新检查重新弹窗询问。
                    update::clear_install_consent();
                }
            }
        } else {
            // 暂存包存在但用户未同意安装（例如跳过了确认对话框）：
            // 不做任何替换，等待应用内更新流程再次询问。
        }
    }

    let _sentry_guard = init_sentry();
    // 核心库不直接依赖 Sentry：存储层通过钩子上报持久化错误。
    mqttx_desktop::store::set_error_reporter(|msg| {
        sentry::capture_message(msg, sentry::Level::Error);
    });
    // sentry 的 panic 钩子只捕获不等待传输；再包一层在钩子末尾 flush，
    // 保证 panic=abort 立即终止进程前事件已送出。
    let chained_panic_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        chained_panic_hook(info);
        if let Some(client) = sentry::Hub::current().client() {
            client.flush(Some(std::time::Duration::from_secs(5)));
        }
    }));

    application()
        // AllAssets 嵌入全量 Lucide 图标；Assets 只含 default-icons.txt 的 101 个，
        // 其余 IconName（MailOpen/SlidersHorizontal 等）运行时会渲染空白
        .with_assets(gpui_kit::assets::AllAssets)
        .run(|cx: &mut App| {
            // gpui-kit 组件内置文案（按钮/日历/空态等）并入当前语言包
            mqttx_desktop::init_i18n();
            gpui_kit::init(cx);
            // 官方捆绑主题预设注册（bootstrap 阶段，窗口创建前）
            mqttx_desktop::init_themes(cx);

            // 窗口大小/位置记忆：优先恢复上次窗口帧（含最大化状态），
            // 无记录或字段异常时回退默认 1440×900 居中
            let saved_frame = mqttx_desktop::store::Storage::new().load_ui_state().window;
            let restored = saved_frame.map(|f| {
                (
                    Bounds {
                        origin: point(px(f.x), px(f.y)),
                        size: size(px(f.width.max(320.)), px(f.height.max(240.))),
                    },
                    f.maximized,
                )
            });
            let bounds = match restored {
                Some((mut b, maximized)) => {
                    // 恢复目标显示器：优先选保存矩形的中心落在的显示器（多显示器
                    // 场景完整保留原位置）；找不到（显示器已断开/坐标漂移）才回退
                    // 主屏。两种情况都按目标屏可见区域收敛，防跑出屏外
                    let center = point(
                        b.origin.x + b.size.width / 2.,
                        b.origin.y + b.size.height / 2.,
                    );
                    let display = cx
                        .displays()
                        .into_iter()
                        .find(|d| d.bounds().contains(&center))
                        .or_else(|| cx.primary_display());
                    if let Some(display) = display {
                        let visible = display.visible_bounds();
                        b.size = size(
                            b.size.width.max(px(320.)).min(visible.size.width),
                            b.size.height.max(px(240.)).min(visible.size.height),
                        );
                        // Pixels 只实现 PartialOrd，用 max/min 组合替代 clamp
                        b.origin.x = b
                            .origin
                            .x
                            .max(visible.origin.x)
                            .min(visible.origin.x + visible.size.width - b.size.width);
                        b.origin.y = b
                            .origin
                            .y
                            .max(visible.origin.y)
                            .min(visible.origin.y + visible.size.height - b.size.height);
                    }
                    if maximized {
                        WindowBounds::Maximized(b)
                    } else {
                        WindowBounds::Windowed(b)
                    }
                }
                _ => WindowBounds::Windowed(Bounds::centered(None, size(px(1440.), px(900.)), cx)),
            };

            let options = WindowOptions {
                window_bounds: Some(bounds),
                ..TitleBar::window_options()
            };

            // 0.7 起 gpui_kit::open_window 自动挂载 Root（承载 dialog/sheet/notification 层）；
            // 0.13 起返回 Task，需 detach 才会执行，失败在任务里记录而不是 panic。
            let open = gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| ui::app::MqttXApp::new(window, cx))
            });
            cx.spawn(async move |_| {
                if let Err(e) = open.await {
                    eprintln!("[app] 打开主窗口失败: {e:?}");
                }
            })
            .detach();
        });
}
