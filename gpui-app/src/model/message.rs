//! 消息：方向、载荷格式、消息记录与条数/字节双预算的环形缓冲。

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Received,
    Published,
}

impl Direction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Received => "dir.received",
            Self::Published => "dir.published",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum PayloadFormat {
    #[default]
    Plaintext,
    Json,
    Base64,
    Hex,
}

impl PayloadFormat {
    pub const ALL: [Self; 4] = [Self::Plaintext, Self::Json, Self::Base64, Self::Hex];

    pub fn label(self) -> &'static str {
        match self {
            Self::Plaintext => "Plaintext",
            Self::Json => "JSON",
            Self::Base64 => "Base64",
            Self::Hex => "Hex",
        }
    }

    pub fn encode(self, text: &str) -> Result<Vec<u8>, String> {
        match self {
            Self::Plaintext | Self::Json => Ok(text.as_bytes().to_vec()),
            Self::Base64 => {
                use base64::Engine as _;
                base64::engine::general_purpose::STANDARD
                    .decode(text.trim())
                    .map_err(|e| {
                        crate::ui::i18n::tf("encode.base64_failed", &[("e", &e.to_string())])
                    })
            }
            Self::Hex => {
                let cleaned: String = text.chars().filter(|c| !c.is_whitespace()).collect();
                if !cleaned.len().is_multiple_of(2) {
                    return Err(crate::ui::i18n::t("encode.hex_odd").into());
                }
                // 必须先做全字节校验：长度检查按字节计数，多字节字符（如中文）
                // 可凑成偶数字节，直接按字节索引切片会落在字符边界内而 panic。
                if !cleaned.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(crate::ui::i18n::t("encode.hex_invalid").into());
                }
                (0..cleaned.len())
                    .step_by(2)
                    .map(|i| {
                        u8::from_str_radix(&cleaned[i..i + 2], 16).map_err(|e| {
                            crate::ui::i18n::tf("encode.hex_failed", &[("e", &e.to_string())])
                        })
                    })
                    .collect()
            }
        }
    }
}

/// 一条收到/发出的消息记录。payload 以 UTF-8 文本保存（非文本按 lossy 显示）。
///
/// 内存优化：`connection_id`/`topic` 用 `Arc<str>`——同一连接内主题高度重复，
/// 驻留后数千条记录只保留一份字符串。
#[derive(Debug, Clone)]
pub struct MqttRecord {
    pub seq: u64,
    pub connection_id: Arc<str>,
    pub direction: Direction,
    pub topic: Arc<str>,
    /// Arc 共享：消息列表渲染每帧克隆最多数百条记录，零拷贝
    pub payload: Arc<str>,
    pub qos: u8,
    pub retain: bool,
    /// unix 毫秒
    pub timestamp: i64,
    /// Arc 共享：消息列表每帧克隆数百条记录，Vec<(String,String)> 的深拷贝是
    /// 每帧堆分配的主要来源，改为 Arc 后 clone 只增加引用计数
    pub user_properties: Arc<[(String, String)]>,
    pub content_type: Option<String>,
    pub response_topic: Option<String>,
    pub correlation_data: Option<String>,
    pub message_expiry_interval: Option<u32>,
    pub subscription_identifier: Option<u32>,
    /// payload 超过 [`MAX_PAYLOAD_RETAIN`] 被截断
    pub payload_truncated: bool,
    /// 非文本负载的原始字节（合法 UTF-8 时为 None）。文本化会失真
    /// （非法字节被替换为 U+FFFD），详情面板的 Hex/Base64 需要真实报文。
    pub raw_bytes: Option<Arc<[u8]>>,
    /// 折叠态预览文本（JSON 美化/压平 + 截断），入环形缓冲时计算一次。
    /// 渲染热路径每帧对最多数百条可见行直接取用，避免逐帧重复 JSON 解析。
    pub preview: Arc<str>,
}

impl MqttRecord {
    /// 该记录保留的主要字节数（文本 + 原始字节），用于内存预算驱逐。
    /// 其余字段（主题/属性等）相对小一个数量级，不计入。
    pub fn retained_bytes(&self) -> usize {
        self.payload.len() + self.raw_bytes.as_ref().map_or(0, |b| b.len())
    }

    /// 入环形缓冲前调用：计算并填充折叠态预览（每条消息仅此一次）。
    pub fn compute_preview(&mut self) {
        self.preview = Arc::from(compute_preview(&self.payload));
    }
}

/// 折叠态预览行数与字符上限：JSON 美化后多行完整展示，超大负载兜底截断
const PREVIEW_MAX_LINES: usize = 40;
const PREVIEW_MAX_CHARS: usize = 4000;

/// 计算折叠态预览：JSON 负载按原始数据美化展示（缩进多行），非 JSON
/// 压平换行/制表符截 200 字符；含替换字符（U+FFFD）提示切 Hex。
pub fn compute_preview(payload: &str) -> String {
    let parsed = serde_json::from_str::<serde_json::Value>(payload).ok();
    let mut out = match &parsed {
        Some(value) => {
            let pretty = serde_json::to_string_pretty(value).unwrap_or_default();
            truncate_preview(pretty)
        }
        None => {
            // 单次遍历、截满 200 字符即停：不能为截取 200 字符先把整个
            // payload（上限 128KB）压平复制再全量计数——预览在每条消息
            // 入环形缓冲时计算一次，高频消息流下这是热路径
            let mut s = String::new();
            for (n, c) in payload.chars().enumerate() {
                if n == 200 {
                    s.push('…');
                    break;
                }
                s.push(match c {
                    '\n' | '\r' | '\t' => ' ',
                    other => other,
                });
            }
            s
        }
    };
    if payload.contains('\u{FFFD}') {
        out.push_str(crate::ui::i18n::t("msg.binary_hint"));
    }
    out
}

/// 截断预览文本：最多 [`PREVIEW_MAX_LINES`] 行、[`PREVIEW_MAX_CHARS`] 字符。
/// 单次遍历：达到任一上限即停止，不再对全文做二次 lines/chars 计数。
fn truncate_preview(text: String) -> String {
    let mut out = String::new();
    let mut chars = 0usize;
    let mut more = false;
    for (lines, line) in text.lines().enumerate() {
        let len = line.chars().count();
        if lines >= PREVIEW_MAX_LINES || chars + len > PREVIEW_MAX_CHARS {
            more = true;
            break;
        }
        if lines > 0 {
            out.push('\n');
        }
        out.push_str(line);
        chars += len;
    }
    if more {
        out.push('…');
    }
    out
}

/// 单连接的消息环形缓冲：条数上限 + [`MAX_CONNECTION_MESSAGE_BYTES`]
/// 字节上限双重驱逐（从最旧开始，均摊 O(1)）。
pub struct MessageRing {
    queue: VecDeque<MqttRecord>,
    bytes: usize,
}

impl MessageRing {
    pub fn new(max_count: usize) -> Self {
        Self {
            // 预分配按较小值钳制：设置上限十万条时不一次性分配过大
            queue: VecDeque::with_capacity(max_count.clamp(16, 512)),
            bytes: 0,
        }
    }

    /// `max_count` 每次传入以便运行时调整设置后即时生效。
    /// 设置层已校验 ≥100，这里只防 0 值导致缓冲被清空。
    pub fn push(&mut self, record: MqttRecord, max_count: usize) {
        let max_count = max_count.max(1);
        self.bytes += record.retained_bytes();
        while self.queue.len() >= max_count
            || (self.bytes > MAX_CONNECTION_MESSAGE_BYTES && self.queue.len() > 1)
        {
            let Some(old) = self.queue.pop_front() else {
                break;
            };
            self.bytes -= old.retained_bytes();
        }
        self.queue.push_back(record);
    }

    /// 立即按新的条数/字节上限收敛（设置里调小 max_messages 时调用）。
    ///
    /// 不主动收敛的话，超出的旧记录要等到下一条消息到达才驱逐：
    /// 100000 → 100 会让那一次 push 在事件回调里连做近十万次 pop_front，
    /// UI 线程卡在这一帧上，内存也一直按旧上限占着。返回被丢弃的条数。
    pub fn trim_to(&mut self, max_count: usize) -> usize {
        let max_count = max_count.max(1);
        let before = self.queue.len();
        while self.queue.len() > max_count
            || (self.bytes > MAX_CONNECTION_MESSAGE_BYTES && self.queue.len() > 1)
        {
            let Some(old) = self.queue.pop_front() else {
                break;
            };
            self.bytes -= old.retained_bytes();
        }
        before - self.queue.len()
    }

    pub fn len(&self) -> usize {
        self.queue.len()
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// 当前保留的字节数（payload + 原始字节）。
    pub fn retained_bytes(&self) -> usize {
        self.bytes
    }

    pub fn iter(&self) -> std::collections::vec_deque::Iter<'_, MqttRecord> {
        self.queue.iter()
    }
}

/// 消息历史中单条 payload 的保留上限。超限截断，避免个别大报文
/// 长期占据历史缓冲（MQTTX 亦有类似限制）。
pub const MAX_PAYLOAD_RETAIN: usize = 128 * 1024;

/// 每连接消息历史的字节预算（payload + 原始字节）。条数上限
/// （max_messages）在大报文流下形同虚设（2000 条 × 128KB ≈ 256MB），
/// 超出预算后从最旧开始驱逐，保证单连接消息内存有上界。
pub const MAX_CONNECTION_MESSAGE_BYTES: usize = 32 * 1024 * 1024;

/// 单连接收发统计：累计条数 + 最近 5 秒滑窗速率（压测/联调的基本观测）。
/// 秒级桶按消息时间戳惰性滚动：入桶 O(1)，读速率时按当前时间丢弃过期桶。
#[derive(Debug, Default)]
pub struct MsgStats {
    /// 累计收到的消息数（应用启动以来，清空消息不清零）
    pub rx_total: u64,
    /// 累计发出的消息数
    pub tx_total: u64,
    /// (秒桶起点, 收, 发)，队头最旧；容量有界（见 [`MsgStats::record`]）
    buckets: VecDeque<(i64, u32, u32)>,
}

impl MsgStats {
    /// 速率统计窗口（秒）。
    pub const WINDOW_SECS: i64 = 5;

    /// 记一条消息（时间戳来自引擎，同一连接内单调）。
    pub fn record(&mut self, direction: Direction, ts_ms: i64) {
        let sec = ts_ms.div_euclid(1000);
        let rx = u32::from(direction == Direction::Received);
        match self.buckets.back_mut() {
            Some(bucket) if bucket.0 == sec => {
                bucket.1 += rx;
                bucket.2 += 1 - rx;
            }
            _ => self.buckets.push_back((sec, rx, 1 - rx)),
        }
        // 桶数上界：窗口 5 秒 + 时钟回拨/乱序缓冲，超过即丢最旧
        while self.buckets.len() > 8 {
            self.buckets.pop_front();
        }
        match direction {
            Direction::Received => self.rx_total += 1,
            Direction::Published => self.tx_total += 1,
        }
    }

    /// 最近 [`Self::WINDOW_SECS`] 秒的每秒平均消息数（尾随均值，
    /// 突发流量在窗口滑过后逐渐衰减到 0）。
    pub fn rate_per_sec(&self, now_ms: i64) -> u32 {
        let cutoff = now_ms.div_euclid(1000) - Self::WINDOW_SECS;
        let total: u64 = self
            .buckets
            .iter()
            .filter(|(sec, _, _)| *sec > cutoff)
            .map(|(_, rx, tx)| u64::from(*rx) + u64::from(*tx))
            .sum();
        (total / Self::WINDOW_SECS as u64) as u32
    }
}

#[cfg(test)]
mod stats_tests {
    use super::{Direction, MsgStats};

    #[test]
    fn counts_and_rate_window() {
        let mut s = MsgStats::default();
        // t=0~4s 每秒收 10 条发 5 条：窗口内 75 条 → 15 msg/s
        for sec in 0..5i64 {
            for i in 0..10 {
                s.record(Direction::Received, sec * 1000 + i);
            }
            for i in 0..5 {
                s.record(Direction::Published, sec * 1000 + i);
            }
        }
        assert_eq!(s.rx_total, 50);
        assert_eq!(s.tx_total, 25);
        assert_eq!(s.rate_per_sec(4_999), 15);

        // 5 秒无消息后窗口全部过期：速率归零，累计不清零
        assert_eq!(s.rate_per_sec(11_000), 0);
        assert_eq!(s.rx_total, 50);
    }

    #[test]
    fn empty_stats_are_zero() {
        let s = MsgStats::default();
        assert_eq!(s.rate_per_sec(1_000), 0);
        assert_eq!(s.rx_total + s.tx_total, 0);
    }
}

/// 把原始 payload 字节转成用于历史记录的共享文本，超限截断。
/// 返回 (文本, 非文本时的原始字节, 是否截断)。截断时回退到 UTF-8 字符边界。
///
/// 仅当文本化会失真（非合法 UTF-8，字节被替换为 U+FFFD）时才保留原始
/// 字节（同样受 [`MAX_PAYLOAD_RETAIN`] 限制）；纯文本负载零额外开销。
pub fn retained_payload(raw: &[u8]) -> (Arc<str>, Option<Arc<[u8]>>, bool) {
    let truncated = raw.len() > MAX_PAYLOAD_RETAIN;
    let text_part = if truncated {
        let mut end = MAX_PAYLOAD_RETAIN;
        while end > 0 && (raw[end] & 0xC0) == 0x80 {
            end -= 1;
        }
        &raw[..end]
    } else {
        raw
    };
    let raw_bytes = match std::str::from_utf8(text_part) {
        Ok(_) => None,
        Err(_) => Some(Arc::from(text_part.to_vec())),
    };
    let text: Arc<str> = Arc::from(String::from_utf8_lossy(text_part).as_ref());
    (text, raw_bytes, truncated)
}

// ─── 发布参数 / 发布预设 ──────────────────────────────────────────────────────

#[cfg(test)]
mod preview_tests {
    use super::compute_preview;

    #[test]
    fn preview_json_is_pretty_and_complete_for_typical_payloads() {
        let payload = r#"{"type":"heartbeat","ts":1790751279869,"data":{"version":"0.1.0","lon":117.229,"lat":31.8206,"uptime":1716450,"rssi":-52}}"#;
        let out = compute_preview(payload);
        // JSON 被美化（多行缩进）且常规负载完整展示、不带任何加工注释
        assert!(out.contains('\n'), "JSON 应多行展示: {out}");
        assert!(out.contains("\"rssi\": -52"), "常规负载应完整显示: {out}");
        assert!(!out.contains("//"), "预览不应附加注释: {out}");
        assert!(!out.contains('…'), "常规负载不应截断: {out}");
    }

    #[test]
    fn preview_truncates_very_deep_json() {
        // 50 个元素的数组美化后超过 40 行，应截断并带省略号
        let items: Vec<String> = (0..50).map(|i| i.to_string()).collect();
        let payload = format!("{{\"a\":[{}]}}", items.join(","));
        let deep = compute_preview(&payload);
        assert!(deep.lines().count() <= 41, "超行应截断: {deep}");
        assert!(deep.contains('…'), "截断应有省略号: {deep}");
    }

    #[test]
    fn preview_non_json_still_flat() {
        assert_eq!(compute_preview("hello\nworld"), "hello world");
        assert_eq!(compute_preview("纯文本"), "纯文本");
        assert!(compute_preview("bad\ntext\u{FFFD}").contains("非文本"));
    }
}
