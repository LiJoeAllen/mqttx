//! JSON 文件持久化。数据存放在系统应用数据目录的 `MQTTX-GPUI/` 下：
//! Windows: %APPDATA%\MQTTX-GPUI，macOS: ~/Library/Application Support/MQTTX-GPUI，
//! Linux: ~/.local/share/MQTTX-GPUI。
//!
//! 刻意与官方 Electron MQTTX 的 `MQTTX/` 目录区分，避免互相覆盖数据。

/// 可选的错误上报钩子。桌面端在 Sentry 初始化后安装；CLI 不安装，
/// 仅保留 stderr 诊断。
pub type ErrorReporter = fn(&str);

static ERROR_REPORTER: std::sync::OnceLock<ErrorReporter> = std::sync::OnceLock::new();

/// 安装错误上报钩子；重复调用不覆盖首个安装者。
pub fn set_error_reporter(reporter: ErrorReporter) {
    let _ = ERROR_REPORTER.set(reporter);
}

fn report_error(msg: &str) {
    if let Some(reporter) = ERROR_REPORTER.get() {
        reporter(msg);
    }
}

/// 存储层诊断输出到 stderr（避免仅为文件持久化引入日志框架），
/// 并同步交给可选的上报钩子（未安装时为空操作）。
macro_rules! elog {
    ($($arg:tt)*) => {{
        let msg = format!($($arg)*);
        eprintln!("[store][{}] {}",
            chrono::Local::now().format("%H:%M:%S"),
            msg);
        report_error(&msg);
    }};
}

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};

use crate::{
    aliyun::AliyunPreset,
    model::{AppSettings, ConnectionConfig, GlobalVariable, PublishPreset, Subscription},
};

#[derive(Debug, Clone)]
pub struct Storage {
    dir: PathBuf,
    /// 本次会话中加载失败的文件名。下次保存前先把原文件备份为
    /// `<name>.corrupt-<时间戳>`，避免损坏文件被空数据直接覆盖。
    corrupt: std::sync::Arc<Mutex<HashSet<String>>>,
}

impl Storage {
    pub fn new() -> Self {
        // MQTTX_DATA_DIR 供 CLI 集成测试与便携场景隔离数据目录；
        // 未设置时沿用系统应用数据目录。
        let dir = std::env::var_os("MQTTX_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                dirs::data_dir()
                    .unwrap_or_else(std::env::temp_dir)
                    .join("MQTTX-GPUI")
            });
        Self::at(dir)
    }

    /// 在指定目录打开存储（目录不存在时创建）。
    pub fn at(dir: PathBuf) -> Self {
        if let Err(e) = std::fs::create_dir_all(&dir) {
            elog!("创建数据目录 {} 失败: {e}", dir.display());
        }
        Self {
            dir,
            corrupt: std::sync::Arc::new(Mutex::new(HashSet::new())),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// 本机 CLI/MCP 桥接文件的固定路径（GUI 启动桥接时写入）。
    pub fn bridge_path(&self) -> PathBuf {
        self.path("mcp-bridge.json")
    }

    fn read_json<T: for<'de> serde::Deserialize<'de>>(&self, name: &str) -> Result<Option<T>> {
        let p = self.path(name);
        if !p.exists() {
            return Ok(None);
        }
        let result = self.read_json_inner(&p);
        if let Err(e) = &result {
            // 读取/解析失败不能静默：否则「连接全部消失」无任何线索，
            // 且下一次保存会用空数据覆盖本可抢救的原文件。
            // `{e:#}` 展开 anyhow 链：顶层只有「解析 <path> 失败」，
            // 真正原因（如 invalid type: map, expected a sequence）在其 source 里。
            elog!("加载 {} 失败，本次会话将以空数据继续: {e:#}", p.display());
            if let Ok(mut set) = self.corrupt.lock() {
                set.insert(name.to_string());
            }
        }
        result
    }

    fn read_json_inner<T: for<'de> serde::Deserialize<'de>>(&self, p: &Path) -> Result<Option<T>> {
        let mut text = std::fs::read_to_string(p)
            .with_context(|| crate::i18n::tf("io.err_read", &[("p", &p.display().to_string())]))?;
        // 容忍 Windows 编辑器/PowerShell 写入的 UTF-8 BOM（BOM 只有 1 个字符，逐字符剥离）
        if let Some(rest) = text.strip_prefix('\u{feff}') {
            text = rest.to_string();
        }
        if text.trim().is_empty() {
            return Ok(None);
        }
        let value = serde_json::from_str(&text).with_context(|| {
            crate::i18n::tf("io.err_parse_json_path", &[("p", &p.display().to_string())])
        })?;
        Ok(Some(value))
    }

    fn write_json<T: serde::Serialize + ?Sized>(&self, name: &str, value: &T) -> Result<()> {
        // 曾加载失败过的文件：覆盖前先备份原文件，把数据丢失降为可恢复
        let was_corrupt = self
            .corrupt
            .lock()
            .map(|mut s| s.remove(name))
            .unwrap_or(false);
        let target = self.path(name);
        if was_corrupt && target.exists() {
            let ts = chrono::Local::now().format("%Y%m%d-%H%M%S");
            let backup = self.path(&format!("{name}.corrupt-{ts}"));
            match std::fs::rename(&target, &backup) {
                Ok(()) => elog!(
                    "{} 加载失败过，原文件已备份为 {} 后重新写入",
                    name,
                    backup.display()
                ),
                Err(e) => elog!("备份损坏文件 {} 失败: {e}", target.display()),
            }
        }

        // tmp 名拼入 pid，避免并发调用同名互踩；写完 fsync 再 rename，
        // 保证掉电后 rename 提交的目标内容完整。
        let tmp = self.path(&format!("{name}.{}.tmp", std::process::id()));
        let result = (|| -> Result<()> {
            let text = serde_json::to_string_pretty(value)?;
            let mut f = std::fs::File::create(&tmp)
                .with_context(|| format!("写入 {} 失败", tmp.display()))?;
            std::io::Write::write_all(&mut f, text.as_bytes())?;
            f.sync_all()
                .with_context(|| format!("刷盘 {} 失败", tmp.display()))?;
            drop(f);
            std::fs::rename(&tmp, &target)
                .with_context(|| format!("替换 {} 失败", target.display()))?;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn log_dir(&self) -> PathBuf {
        self.dir.join("logs")
    }

    // ── connections ──
    pub fn load_connections(&self) -> Vec<ConnectionConfig> {
        self.read_json("connections.json")
            .ok()
            .flatten()
            .unwrap_or_default()
    }
    pub fn save_connections(&self, conns: &[ConnectionConfig]) {
        if let Err(e) = self.write_json("connections.json", conns) {
            elog!("保存连接失败: {e}");
        }
    }

    // ── subscriptions ──
    pub fn load_subscriptions(&self) -> Vec<Subscription> {
        self.read_json("subscriptions.json")
            .ok()
            .flatten()
            .unwrap_or_default()
    }
    pub fn save_subscriptions(&self, subs: &[Subscription]) {
        if let Err(e) = self.write_json("subscriptions.json", subs) {
            elog!("保存订阅失败: {e}");
        }
    }

    // ── presets ──
    pub fn load_presets(&self) -> Vec<PublishPreset> {
        self.read_json("presets.json")
            .ok()
            .flatten()
            .unwrap_or_default()
    }
    pub fn save_presets(&self, presets: &[PublishPreset]) {
        if let Err(e) = self.write_json("presets.json", presets) {
            elog!("保存预设失败: {e}");
        }
    }

    // ── variables ──
    pub fn load_variables(&self) -> Vec<GlobalVariable> {
        self.read_json("variables.json")
            .ok()
            .flatten()
            .unwrap_or_default()
    }
    pub fn save_variables(&self, vars: &[GlobalVariable]) {
        if let Err(e) = self.write_json("variables.json", vars) {
            elog!("保存全局变量失败: {e}");
        }
    }

    // ── aliyun presets ──
    pub fn load_aliyun(&self) -> Vec<AliyunPreset> {
        self.read_json("aliyun.json")
            .ok()
            .flatten()
            .unwrap_or_default()
    }
    pub fn save_aliyun(&self, presets: &[AliyunPreset]) {
        if let Err(e) = self.write_json("aliyun.json", presets) {
            elog!("保存阿里云预设失败: {e}");
        }
    }

    // ── settings ──
    pub fn load_settings(&self) -> AppSettings {
        self.read_json("settings.json")
            .ok()
            .flatten()
            .unwrap_or_default()
    }
    pub fn save_settings(&self, settings: &AppSettings) {
        if let Err(e) = self.write_json("settings.json", settings) {
            elog!("保存设置失败: {e}");
        }
    }

    // ── ui state（标签页会话恢复） ──
    pub fn load_ui_state(&self) -> UiState {
        self.read_json("ui-state.json")
            .ok()
            .flatten()
            .unwrap_or_default()
    }
    pub fn save_ui_state(&self, state: &UiState) {
        if let Err(e) = self.write_json("ui-state.json", state) {
            elog!("保存界面状态失败: {e}");
        }
    }
}

/// 会话 UI 状态：打开的标签页与活动标签，用于重启后恢复工作区。
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct UiState {
    #[serde(default)]
    pub open_tabs: Vec<String>,
    #[serde(default)]
    pub active_tab: Option<String>,
    /// 连接侧栏抽屉是否收起（抽屉式折叠，Ctrl+B 切换）
    #[serde(default)]
    pub sidebar_collapsed: bool,
    /// 上次的窗口大小/位置与最大化状态，重启后恢复
    #[serde(default)]
    pub window: Option<WindowFrame>,
    /// 可拖动分栏宽度（逻辑像素，None = 使用各面板默认值）
    #[serde(default)]
    pub sidebar_width: Option<f32>,
    #[serde(default)]
    pub subs_width: Option<f32>,
    #[serde(default)]
    pub detail_width: Option<f32>,
    #[serde(default)]
    pub presets_list_width: Option<f32>,
    #[serde(default)]
    pub aliyun_list_width: Option<f32>,
    /// 消息流列宽：时间/方向/主题/QoS/大小/负载（逻辑像素，None = 默认）
    #[serde(default)]
    pub message_column_widths: Option<Vec<f32>>,
}

/// 窗口帧：原点 + 大小（逻辑像素）+ 是否最大化。
/// 恢复时按主屏可见区域收敛，避免换了显示器后窗口跑出屏外。
#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct WindowFrame {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    #[serde(default)]
    pub maximized: bool,
}

impl Default for Storage {
    fn default() -> Self {
        Self::new()
    }
}

// ── 连接导入 / 导出（Phase 2 UI 调用） ──────────────────────────────────────

/// 导出连接为 JSON 数组（与 connections.json 同构：缩进格式化、UTF-8 无 BOM）。
pub fn export_connections_to(path: &Path, conns: &[ConnectionConfig]) -> Result<(), String> {
    let text = serde_json::to_string_pretty(conns)
        .map_err(|e| crate::i18n::tf("io.err_serialize", &[("e", &e.to_string())]))?;
    std::fs::write(path, text).map_err(|e| {
        crate::i18n::tf(
            "io.err_write",
            &[("p", &path.display().to_string()), ("e", &e.to_string())],
        )
    })
}

/// 从 JSON 文件导入连接。
///
/// 容错规则：容忍 UTF-8 BOM；顶层允许是数组，也可能是 `{ "connections": [...] }` 对象；
/// 任一项不是合法连接配置、或 `id` 为空白时，返回带序号的错误信息。
pub fn import_connections_from(path: &Path) -> Result<Vec<ConnectionConfig>, String> {
    let bytes = std::fs::read(path).map_err(|e| {
        crate::i18n::tf(
            "io.err_read",
            &[("p", &path.display().to_string()), ("e", &e.to_string())],
        )
    })?;
    let mut text = String::from_utf8(bytes)
        .map_err(|_| crate::i18n::tf("io.err_utf8", &[("p", &path.display().to_string())]))?;
    if let Some(rest) = text.strip_prefix('\u{feff}') {
        text = rest.to_string();
    }
    let value: serde_json::Value = serde_json::from_str(text.trim())
        .map_err(|e| crate::i18n::tf("io.err_parse_json", &[("e", &e.to_string())]))?;
    let items = match value {
        serde_json::Value::Array(items) => items,
        serde_json::Value::Object(mut map) => match map.remove("connections") {
            Some(serde_json::Value::Array(items)) => items,
            _ => {
                return Err(crate::i18n::t("io.err_missing_field").to_string());
            }
        },
        _ => return Err(crate::i18n::t("io.err_top_level").to_string()),
    };
    let mut conns = Vec::with_capacity(items.len());
    for (i, item) in items.into_iter().enumerate() {
        match serde_json::from_value::<ConnectionConfig>(item) {
            Ok(c) => {
                // 空 id 会在去重/订阅关联时产生悬空引用，导入层直接拒绝
                if c.id.trim().is_empty() {
                    return Err(crate::i18n::tf("io.err_item_id", &[("n", &(i + 1))]));
                }
                conns.push(c);
            }
            Err(e) => {
                return Err(crate::i18n::tf(
                    "io.err_item_invalid",
                    &[("n", &(i + 1)), ("e", &e.to_string())],
                ));
            }
        }
    }
    Ok(conns)
}

// ── 消息导出（JSON / CSV） ───────────────────────────────────────────────────

/// 消息导出格式：JSON 结构化留存，CSV 供表格/Excel 分析。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageExportFormat {
    Json,
    Csv,
}

impl MessageExportFormat {
    /// 保存对话框的默认文件名、过滤器标签与扩展名。
    pub fn file_spec(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Json => ("messages-export.json", "JSON", "json"),
            Self::Csv => ("messages-export.csv", "CSV", "csv"),
        }
    }
}

/// 导出的时间格式：本地时区完整日期 + 毫秒，与日志面板一致，排序即时间序。
fn export_time(ts_ms: i64) -> String {
    use chrono::TimeZone as _;
    chrono::Local
        .timestamp_millis_opt(ts_ms)
        .single()
        .map(|t| t.format("%Y-%m-%d %H:%M:%S%.3f").to_string())
        .unwrap_or_default()
}

/// JSON 导出用的可序列化视图（MqttRecord 本身不实现 Serialize）。
#[derive(serde::Serialize)]
struct ExportedMessage {
    time: String,
    timestamp_ms: i64,
    /// "received" / "published"，语言中性，便于脚本处理
    direction: &'static str,
    qos: u8,
    retain: bool,
    /// 超过 [`crate::model::MAX_PAYLOAD_RETAIN`] 被截断时为 true：
    /// 此时的 payload 不是完整消息，消费方必须知晓
    payload_truncated: bool,
    topic: String,
    payload: String,
    /// 非文本负载的原始字节（base64）。payload 文本化时非法字节已被替换为
    /// U+FFFD，只有这份才是线上真实报文
    #[serde(skip_serializing_if = "Option::is_none")]
    payload_raw_base64: Option<String>,
}

fn export_row(record: &crate::model::MqttRecord) -> ExportedMessage {
    use base64::Engine as _;
    ExportedMessage {
        time: export_time(record.timestamp),
        timestamp_ms: record.timestamp,
        direction: match record.direction {
            crate::model::Direction::Received => "received",
            crate::model::Direction::Published => "published",
        },
        qos: record.qos,
        retain: record.retain,
        payload_truncated: record.payload_truncated,
        topic: record.topic.to_string(),
        payload: record.payload.to_string(),
        payload_raw_base64: record
            .raw_bytes
            .as_ref()
            .map(|b| base64::engine::general_purpose::STANDARD.encode(b)),
    }
}

/// 导出消息为 JSON 数组（UTF-8 无 BOM，缩进格式化）。
pub fn export_messages_to(path: &Path, records: &[crate::model::MqttRecord]) -> Result<(), String> {
    let rows: Vec<ExportedMessage> = records.iter().map(export_row).collect();
    let text = serde_json::to_string_pretty(&rows)
        .map_err(|e| crate::i18n::tf("io.err_export", &[("e", &e.to_string())]))?;
    std::fs::write(path, text).map_err(|e| {
        crate::i18n::tf(
            "io.err_write",
            &[("p", &path.display().to_string()), ("e", &e.to_string())],
        )
    })
}

/// RFC 4180 字段转义 + 电子表格公式中和：
/// - 含逗号/引号/换行时加引号并把内部引号翻倍；
/// - 以 `=`/`+`/`-`/`@`/Tab/CR 开头的不可信文本会被 Excel 当公式执行
///   （OWASP CSV Injection），前置单引号使其按纯文本显示。
fn csv_field(s: &str) -> String {
    let formula_lead = matches!(
        s.as_bytes().first(),
        Some(b'=') | Some(b'+') | Some(b'-') | Some(b'@') | Some(b'\t') | Some(b'\r')
    );
    let quoted = s.contains(',') || s.contains('"') || s.contains('\n') || s.contains('\r');
    let mut out = String::new();
    if formula_lead {
        out.push('\'');
    }
    if quoted {
        out.push('"');
        out.push_str(&s.replace('"', "\"\""));
        out.push('"');
    } else {
        out.push_str(s);
    }
    out
}

/// 导出消息为 CSV（UTF-8 带 BOM，Excel 直接打开中文不乱码）。
/// 负载按文本写入（非文本负载入库时已是 lossy 文本），内嵌换行由引号包裹；
/// truncated 列标记负载被截断（超过 128KiB 保留上限）的记录。
pub fn export_messages_csv_to(
    path: &Path,
    records: &[crate::model::MqttRecord],
) -> Result<(), String> {
    let mut out = String::from("\u{feff}time,direction,qos,retain,truncated,topic,payload\n");
    for r in records {
        let row = export_row(r);
        out.push_str(&format!(
            "{},{},{},{},{},{},{}\n",
            csv_field(&row.time),
            csv_field(row.direction),
            row.qos,
            row.retain,
            row.payload_truncated,
            csv_field(&row.topic),
            csv_field(&row.payload),
        ));
    }
    std::fs::write(path, out).map_err(|e| {
        crate::i18n::tf(
            "io.err_write",
            &[("p", &path.display().to_string()), ("e", &e.to_string())],
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "mqttx-store-test-{}-{name}",
            uuid::Uuid::new_v4().simple()
        ))
    }

    #[test]
    fn export_import_roundtrip() {
        let path = temp_path("roundtrip.json");
        let mut c = ConnectionConfig::new();
        c.group = Some("测试组".into());
        c.connection_timeout_secs = 25;
        c.max_reconnect_times = 5;
        export_connections_to(&path, std::slice::from_ref(&c)).expect("导出应成功");
        let back = import_connections_from(&path).expect("导入应成功");
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].id, c.id);
        assert_eq!(back[0].group.as_deref(), Some("测试组"));
        assert_eq!(back[0].connection_timeout_secs, 25);
        assert_eq!(back[0].max_reconnect_times, 5);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn import_tolerates_bom_and_object_form() {
        let path = temp_path("bom-object.json");
        let c = ConnectionConfig::new();
        let body = serde_json::to_string(&serde_json::json!({
            "connections": [serde_json::to_value(&c).unwrap()]
        }))
        .unwrap();
        // 写入 BOM 前缀，验证容错
        std::fs::write(&path, format!("\u{feff}{body}")).expect("写入测试文件");
        let back = import_connections_from(&path).expect("BOM + 对象形式应可导入");
        assert_eq!(back.len(), 1);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn import_reports_invalid_item_index() {
        let path = temp_path("invalid.json");
        let good = serde_json::to_value(ConnectionConfig::new()).unwrap();
        let body = serde_json::json!([good, {"id": "bad"}]).to_string();
        std::fs::write(&path, body).expect("写入测试文件");
        let err = import_connections_from(&path).expect_err("非法项应报错");
        assert!(err.contains("第 2 项"), "错误应定位到序号: {err}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn import_rejects_empty_id() {
        let path = temp_path("empty-id.json");
        let mut c = ConnectionConfig::new();
        c.id = "   ".into();
        let good = serde_json::to_value(ConnectionConfig::new()).unwrap();
        let body = serde_json::json!([good, serde_json::to_value(&c).unwrap()]).to_string();
        std::fs::write(&path, body).expect("写入测试文件");
        let err = import_connections_from(&path).expect_err("空 id 应报错");
        assert!(err.contains("第 2 项"), "错误应定位到序号: {err}");
        assert!(err.contains("id"), "错误应说明 id 为空: {err}");
        let _ = std::fs::remove_file(&path);
    }

    /// 构造一条测试消息记录。
    fn sample_record(topic: &str, payload: &str) -> crate::model::MqttRecord {
        crate::model::MqttRecord {
            seq: 1,
            connection_id: std::sync::Arc::from("conn-1"),
            direction: crate::model::Direction::Received,
            topic: std::sync::Arc::from(topic),
            payload: std::sync::Arc::from(payload),
            qos: 1,
            retain: false,
            timestamp: 1_700_000_000_000,
            user_properties: Default::default(),
            content_type: None,
            response_topic: None,
            correlation_data: None,
            message_expiry_interval: None,
            subscription_identifier: None,
            payload_truncated: false,
            raw_bytes: None,
            preview: std::sync::Arc::from(""),
        }
    }

    #[test]
    fn export_messages_json_rows() {
        let path = temp_path("messages.json");
        let mut binary = sample_record("bin/1", "ok\u{fffd}");
        binary.payload_truncated = true;
        binary.raw_bytes = Some(std::sync::Arc::from(vec![0xde, 0xad, 0xbe, 0xef]));
        let records = [sample_record("a/b", "hello"), binary];
        export_messages_to(&path, &records).expect("JSON 导出应成功");
        let text = std::fs::read_to_string(&path).expect("读回导出文件");
        assert!(!text.starts_with('\u{feff}'), "JSON 不应带 BOM");
        let rows: serde_json::Value = serde_json::from_str(&text).expect("应为合法 JSON");
        assert_eq!(rows.as_array().unwrap().len(), 2);
        assert_eq!(rows[0]["direction"], "received");
        assert_eq!(rows[0]["topic"], "a/b");
        assert_eq!(rows[0]["payload"], "hello");
        assert_eq!(rows[0]["qos"], 1);
        assert_eq!(rows[0]["timestamp_ms"], 1_700_000_000_000i64);
        // 文本负载：无截断标记、无原始字节字段
        assert_eq!(rows[0]["payload_truncated"], false);
        assert!(rows[0].get("payload_raw_base64").is_none());
        // 非文本负载：保留截断标记与 base64 原始字节
        assert_eq!(rows[1]["payload_truncated"], true);
        assert_eq!(rows[1]["payload_raw_base64"], "3q2+7w==");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn export_messages_csv_escapes_and_has_bom() {
        let path = temp_path("messages.csv");
        let records = [
            sample_record("t,1", "plain"),
            sample_record("t\"2", "line1\nline2"),
            // 公式注入样本：broker 下发的不可信文本不能被 Excel 当公式执行
            sample_record("=cmd", "=1+1"),
            sample_record("+sum", "@echo"),
        ];
        export_messages_csv_to(&path, &records).expect("CSV 导出应成功");
        let text = std::fs::read_to_string(&path).expect("读回导出文件");
        assert!(
            text.starts_with('\u{feff}'),
            "CSV 应带 BOM（Excel 中文兼容）"
        );
        assert!(text.contains("time,direction,qos,retain,truncated,topic,payload\n"));
        // 逗号主题加引号、内部引号翻倍、内嵌换行保留在引号字段里
        assert!(text.contains("\"t,1\""), "含逗号主题应加引号: {text}");
        assert!(text.contains("\"t\"\"2\""), "引号应翻倍: {text}");
        assert!(text.contains("\"line1\nline2\""), "内嵌换行应包裹: {text}");
        // 公式前缀被单引号中和，单元格按文本显示
        assert!(text.contains("'=cmd"), "公式前缀主题应中和: {text}");
        assert!(text.contains("'=1+1"), "公式前缀负载应中和: {text}");
        assert!(text.contains("'+sum"), "加号前缀应中和: {text}");
        assert!(text.contains("'@echo"), "at 前缀应中和: {text}");
        let _ = std::fs::remove_file(&path);
    }

    // 损坏文件：加载失败要被感知，且重新保存前原文件必须被备份，
    // 防止「连接全部消失后被空数据覆盖」的不可恢复丢失
    #[test]
    fn corrupted_file_is_logged_and_backed_up_before_overwrite() {
        let dir = std::env::temp_dir().join(format!(
            "mqttx-store-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).expect("创建测试目录");
        let storage = Storage {
            dir: dir.clone(),
            corrupt: std::sync::Arc::new(Mutex::new(HashSet::new())),
        };
        std::fs::write(dir.join("connections.json"), "{ 这不是 JSON").expect("写入损坏文件");

        assert!(
            storage.load_connections().is_empty(),
            "损坏文件按空数据处理"
        );

        storage.save_connections(&[ConnectionConfig::new()]);

        let names: Vec<String> = std::fs::read_dir(&dir)
            .expect("列出测试目录")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert!(
            names
                .iter()
                .any(|n| n.starts_with("connections.json.corrupt-")),
            "覆盖前应备份损坏文件，实际文件: {names:?}"
        );
        assert!(
            names.iter().any(|n| n == "connections.json"),
            "新文件应已写入"
        );
        // 备份内容仍是损坏原文，可人工抢救
        let backup = names
            .iter()
            .find(|n| n.starts_with("connections.json.corrupt-"))
            .expect("备份存在");
        assert_eq!(
            std::fs::read_to_string(dir.join(backup)).expect("读备份"),
            "{ 这不是 JSON"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ui_state_layout_widths_roundtrip_and_old_state_defaults() {
        let old: UiState = serde_json::from_str("{}").unwrap();
        assert_eq!(old.sidebar_width, None);
        assert_eq!(old.subs_width, None);
        assert_eq!(old.detail_width, None);
        assert_eq!(old.presets_list_width, None);
        assert_eq!(old.aliyun_list_width, None);
        assert_eq!(old.message_column_widths, None);

        let state = UiState {
            sidebar_width: Some(300.0),
            subs_width: Some(320.0),
            detail_width: Some(360.0),
            presets_list_width: Some(240.0),
            aliyun_list_width: Some(200.0),
            message_column_widths: Some(vec![90.0, 24.0, 200.0, 38.0, 60.0, 250.0]),
            ..Default::default()
        };
        let json = serde_json::to_string(&state).unwrap();
        let back: UiState = serde_json::from_str(&json).unwrap();
        assert_eq!(back.sidebar_width, Some(300.0));
        assert_eq!(back.subs_width, Some(320.0));
        assert_eq!(back.detail_width, Some(360.0));
        assert_eq!(back.presets_list_width, Some(240.0));
        assert_eq!(back.aliyun_list_width, Some(200.0));
        assert_eq!(
            back.message_column_widths,
            Some(vec![90.0, 24.0, 200.0, 38.0, 60.0, 250.0])
        );
    }
}
