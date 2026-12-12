//! 跨进程 DTO：连接摘要（已脱敏）、订阅、消息与发布参数。
//!
//! 所有结构都只使用 serde 可序列化类型，桌面桥接与 CLI/MCP 共用。

use base64::Engine as _;
use serde::{Deserialize, Serialize};

use super::AgentError;
use crate::model::{
    ConnectionConfig, ConnectionStatus, Direction, MessageRing, MqttRecord, PayloadFormat,
    ProtocolVersion, PublishParams, PublishPreset, Subscription, TransportKind, topic_matches,
};
use crate::mqtt::StatusSnapshot;

/// 发布负载编码；MCP / CLI 的 `payload` 字段按此解释。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PayloadEncoding {
    #[default]
    Utf8,
    Base64,
}

/// 脱敏后的连接摘要：绝不包含密码、CA/证书/私钥路径。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentConnection {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub path: String,
    pub transport: String,
    pub protocol: String,
    pub client_id: String,
    pub username: String,
    pub has_password: bool,
    pub clean_start: bool,
    pub keep_alive: u16,
    pub session_expiry_interval: u32,
    pub auto_connect: bool,
    pub auto_reconnect: bool,
    pub auto_resubscribe: bool,
    pub group: Option<String>,
    pub created_at: i64,
    pub last_will: bool,
    pub ssl_ignore_ca: bool,
    pub has_client_cert: bool,
}

pub fn connection_summary(cfg: &ConnectionConfig) -> AgentConnection {
    AgentConnection {
        id: cfg.id.clone(),
        name: cfg.name.clone(),
        host: cfg.host.clone(),
        port: cfg.port,
        path: cfg.path.clone(),
        transport: transport_name(cfg.transport).to_string(),
        protocol: protocol_name(cfg.protocol).to_string(),
        client_id: cfg.client_id.clone(),
        username: cfg.username.clone(),
        has_password: !cfg.password.is_empty(),
        clean_start: cfg.clean_start,
        keep_alive: cfg.keep_alive,
        session_expiry_interval: cfg.session_expiry_interval,
        auto_connect: cfg.auto_connect,
        auto_reconnect: cfg.auto_reconnect,
        auto_resubscribe: cfg.auto_resubscribe,
        group: cfg.group.clone(),
        created_at: cfg.created_at,
        last_will: cfg.last_will.is_some(),
        ssl_ignore_ca: cfg.ssl.ignore_ca,
        has_client_cert: !cfg.ssl.client_cert_file.is_empty(),
    }
}

fn protocol_name(v: ProtocolVersion) -> &'static str {
    match v {
        ProtocolVersion::V311 => "mqtt3.1.1",
        ProtocolVersion::V5 => "mqtt5",
    }
}

fn transport_name(v: TransportKind) -> &'static str {
    match v {
        TransportKind::Tcp => "tcp",
        TransportKind::Tls => "tls",
        TransportKind::Ws => "ws",
        TransportKind::Wss => "wss",
    }
}

pub fn status_name(v: ConnectionStatus) -> &'static str {
    match v {
        ConnectionStatus::Disconnected => "disconnected",
        ConnectionStatus::Connecting => "connecting",
        ConnectionStatus::Connected => "connected",
        ConnectionStatus::Error => "error",
    }
}

fn direction_name(v: Direction) -> &'static str {
    match v {
        Direction::Received => "received",
        Direction::Published => "published",
    }
}

/// 订阅摘要；`persisted` 区分 GUI 保存的订阅与 CLI/MCP 会话内订阅。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentSubscription {
    pub id: String,
    pub connection_id: String,
    pub topic: String,
    pub qos: u8,
    pub enabled: bool,
    pub alias: Option<String>,
    pub color: Option<f32>,
    pub sub_identifier: Option<u32>,
    pub no_local: bool,
    pub retain_as_published: bool,
    pub retain_handling: u8,
    pub persisted: bool,
}

pub fn subscription_summary(sub: &Subscription, persisted: bool) -> AgentSubscription {
    AgentSubscription {
        id: sub.id.clone(),
        connection_id: sub.connection_id.clone(),
        topic: sub.topic.clone(),
        qos: sub.qos,
        enabled: sub.enabled,
        alias: sub.alias.clone(),
        color: sub.color,
        sub_identifier: sub.sub_identifier,
        no_local: sub.no_local,
        retain_as_published: sub.retain_as_published,
        retain_handling: sub.retain_handling,
        persisted,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentStatus {
    pub connection_id: String,
    pub status: String,
    pub error: Option<String>,
}

pub fn status_summary(connection_id: &str, snap: Option<&StatusSnapshot>) -> AgentStatus {
    AgentStatus {
        connection_id: connection_id.to_string(),
        status: snap
            .map(|s| status_name(s.status).to_string())
            .unwrap_or_else(|| "disconnected".to_string()),
        error: snap.and_then(|s| s.error.clone()),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentUserProperty {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentMessage {
    pub seq: u64,
    pub connection_id: String,
    pub direction: String,
    pub topic: String,
    pub payload: String,
    pub payload_encoding: PayloadEncoding,
    pub qos: u8,
    pub retain: bool,
    pub timestamp: i64,
    pub content_type: Option<String>,
    pub response_topic: Option<String>,
    pub correlation_data: Option<String>,
    pub message_expiry_interval: Option<u32>,
    pub subscription_identifier: Option<u32>,
    pub user_properties: Vec<AgentUserProperty>,
    pub payload_truncated: bool,
}

pub fn message_summary(record: &MqttRecord) -> AgentMessage {
    let (payload, payload_encoding) = match &record.raw_bytes {
        Some(raw) => (
            base64::engine::general_purpose::STANDARD.encode(raw),
            PayloadEncoding::Base64,
        ),
        None => (record.payload.to_string(), PayloadEncoding::Utf8),
    };
    AgentMessage {
        seq: record.seq,
        connection_id: record.connection_id.to_string(),
        direction: direction_name(record.direction).to_string(),
        topic: record.topic.to_string(),
        payload,
        payload_encoding,
        qos: record.qos,
        retain: record.retain,
        timestamp: record.timestamp,
        content_type: record.content_type.clone(),
        response_topic: record.response_topic.clone(),
        correlation_data: record.correlation_data.clone(),
        message_expiry_interval: record.message_expiry_interval,
        subscription_identifier: record.subscription_identifier,
        user_properties: record
            .user_properties
            .iter()
            .map(|(key, value)| AgentUserProperty {
                key: key.clone(),
                value: value.clone(),
            })
            .collect(),
        payload_truncated: record.payload_truncated,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessagePage {
    pub messages: Vec<AgentMessage>,
    pub first_seq: Option<u64>,
    pub last_seq: Option<u64>,
    pub timed_out: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppInfo {
    pub backend: String,
    pub app_version: String,
    pub bridge_protocol: u32,
    pub pid: Option<u32>,
    pub port: Option<u16>,
    pub connection_count: usize,
}

/// 发布请求（桥接 RPC / MCP `publish` 的共享参数）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishRequest {
    pub connection_id: String,
    pub topic: String,
    pub payload: String,
    #[serde(default)]
    pub encoding: PayloadEncoding,
    #[serde(default)]
    pub qos: u8,
    #[serde(default)]
    pub retain: bool,
    #[serde(default)]
    pub content_type: Option<String>,
    #[serde(default)]
    pub user_properties: Vec<AgentUserProperty>,
    #[serde(default)]
    pub response_topic: Option<String>,
    #[serde(default)]
    pub correlation_data: Option<String>,
    #[serde(default)]
    pub message_expiry_interval: Option<u32>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

impl PublishRequest {
    pub fn into_params(self) -> Result<PublishParams, AgentError> {
        if self.topic.is_empty() {
            return Err(AgentError::invalid_params("topic must not be empty"));
        }
        if self.qos > 2 {
            return Err(AgentError::invalid_params("qos must be 0, 1 or 2"));
        }
        let raw_bytes = match self.encoding {
            PayloadEncoding::Utf8 => None,
            PayloadEncoding::Base64 => {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(self.payload.as_bytes())
                    .map_err(|e| {
                        AgentError::invalid_params(format!("invalid base64 payload: {e}"))
                    })?;
                if bytes.len() > 512 * 1024 {
                    return Err(AgentError::invalid_params(
                        "payload exceeds the 512 KiB MCP/CLI limit",
                    ));
                }
                Some(bytes)
            }
        };
        let display = match &raw_bytes {
            Some(bytes) => String::from_utf8_lossy(bytes).into_owned(),
            None => self.payload.clone(),
        };
        Ok(PublishParams {
            topic: self.topic,
            payload: display,
            payload_format: if raw_bytes.is_some() {
                PayloadFormat::Base64
            } else {
                PayloadFormat::Plaintext
            },
            qos: self.qos,
            retain: self.retain,
            user_properties: self
                .user_properties
                .into_iter()
                .map(|p| (p.key, p.value))
                .collect(),
            content_type: self.content_type,
            message_expiry_interval: self.message_expiry_interval,
            response_topic: self.response_topic,
            correlation_data: self.correlation_data,
            raw_bytes,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubscribeRequest {
    pub connection_id: String,
    pub topic: String,
    #[serde(default)]
    pub qos: u8,
    #[serde(default)]
    pub sub_identifier: Option<u32>,
    #[serde(default)]
    pub no_local: bool,
    #[serde(default)]
    pub retain_as_published: bool,
    #[serde(default)]
    pub retain_handling: u8,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

impl SubscribeRequest {
    pub fn subscription(&self) -> Result<Subscription, AgentError> {
        if self.topic.is_empty() {
            return Err(AgentError::invalid_params("topic must not be empty"));
        }
        if self.qos > 2 {
            return Err(AgentError::invalid_params("qos must be 0, 1 or 2"));
        }
        if self.retain_handling > 2 {
            return Err(AgentError::invalid_params(
                "retain_handling must be 0, 1 or 2",
            ));
        }
        let mut sub = Subscription::new(self.connection_id.clone(), self.topic.clone(), self.qos);
        sub.sub_identifier = self.sub_identifier;
        sub.no_local = self.no_local;
        sub.retain_as_published = self.retain_as_published;
        sub.retain_handling = self.retain_handling;
        Ok(sub)
    }

    pub fn options(&self) -> crate::model::SubscribeOptions {
        crate::model::SubscribeOptions {
            sub_identifier: self.sub_identifier,
            no_local: self.no_local,
            retain_as_published: self.retain_as_published,
            retain_handling: self.retain_handling,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadMessagesRequest {
    pub connection_id: String,
    #[serde(default)]
    pub since_seq: Option<u64>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub direction: Option<String>,
    #[serde(default)]
    pub topic_filter: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaitMessagesRequest {
    #[serde(flatten)]
    pub read: ReadMessagesRequest,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

pub fn build_message_page(
    records: &[&MqttRecord],
    first_seq: Option<u64>,
    last_seq: Option<u64>,
    timed_out: bool,
) -> MessagePage {
    MessagePage {
        messages: records.iter().map(|r| message_summary(r)).collect(),
        first_seq,
        last_seq,
        timed_out,
    }
}

/// CLI / GUI 共用的连接选择器：id 优先，其次精确名称，再次唯一大小写不敏感匹配。
pub fn resolve_connection(
    connections: &[ConnectionConfig],
    selector: &str,
) -> Result<ConnectionConfig, AgentError> {
    if let Some(cfg) = connections.iter().find(|c| c.id == selector) {
        return Ok(cfg.clone());
    }
    let exact: Vec<&ConnectionConfig> = connections.iter().filter(|c| c.name == selector).collect();
    if exact.len() == 1 {
        return Ok(exact[0].clone());
    }
    if exact.len() > 1 {
        return Err(AgentError::invalid_params(format!(
            "connection name {selector:?} is ambiguous; use one of the ids: {}",
            exact
                .iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    let folded = selector.to_lowercase();
    let ci: Vec<&ConnectionConfig> = connections
        .iter()
        .filter(|c| c.name.to_lowercase() == folded)
        .collect();
    if ci.len() == 1 {
        return Ok(ci[0].clone());
    }
    if ci.len() > 1 {
        return Err(AgentError::invalid_params(format!(
            "connection name {selector:?} is ambiguous; use one of the ids: {}",
            ci.iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    Err(AgentError::not_found(format!(
        "connection {selector:?} not found"
    )))
}

/// 从消息环形缓冲读取一页；`since_seq` 为空时返回最近 `limit` 条。
pub fn read_messages_from_ring(
    ring: &MessageRing,
    req: &ReadMessagesRequest,
) -> Result<MessagePage, AgentError> {
    let direction = parse_direction(req.direction.as_deref())?;
    let limit = req.limit.unwrap_or(50).clamp(1, 1000);
    let mut selected: Vec<&MqttRecord> = ring
        .iter()
        .filter(|r| match req.since_seq {
            Some(seq) => r.seq > seq,
            None => true,
        })
        .filter(|r| direction.is_none_or(|d| r.direction == d))
        .filter(|r| {
            req.topic_filter
                .as_deref()
                .is_none_or(|f| topic_matches(f, &r.topic))
        })
        .collect();
    if req.since_seq.is_none() && selected.len() > limit {
        selected = selected.split_off(selected.len() - limit);
    } else if selected.len() > limit {
        selected.truncate(limit);
    }
    Ok(build_message_page(
        &selected,
        ring.first_seq(),
        ring.last_seq(),
        false,
    ))
}

fn parse_direction(value: Option<&str>) -> Result<Option<Direction>, AgentError> {
    match value.unwrap_or("all") {
        "all" => Ok(None),
        "received" => Ok(Some(Direction::Received)),
        "published" => Ok(Some(Direction::Published)),
        other => Err(AgentError::invalid_params(format!(
            "direction must be all, received or published (got {other})"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn sample_config() -> ConnectionConfig {
        let mut cfg = ConnectionConfig::new();
        cfg.name = "prod".into();
        cfg.host = "broker.example.com".into();
        cfg.port = 8883;
        cfg.transport = TransportKind::Tls;
        cfg.client_id = "client-1".into();
        cfg.username = "alice".into();
        cfg.password = "hunter2".into();
        cfg.ssl.ca_file = "C:/secret/ca.pem".into();
        cfg.ssl.client_cert_file = "C:/secret/client.pem".into();
        cfg.ssl.client_key_file = "C:/secret/client-key.pem".into();
        cfg
    }

    #[test]
    fn connection_summary_redacts_secrets() {
        let json = serde_json::to_string(&connection_summary(&sample_config())).unwrap();
        assert!(!json.contains("hunter2"), "password leaked: {json}");
        assert!(!json.contains("ca.pem"), "cert path leaked: {json}");
        assert!(!json.contains("client-key"), "key path leaked: {json}");
        assert!(json.contains("\"has_password\":true"));
        assert!(json.contains("\"has_client_cert\":true"));
        assert!(json.contains("\"ssl_ignore_ca\":false"));
    }

    #[test]
    fn binary_message_is_base64_encoded() {
        let raw = Arc::<[u8]>::from(vec![0, 159, 146, 150]);
        let record = MqttRecord {
            seq: 7,
            connection_id: Arc::from("c1"),
            direction: Direction::Received,
            topic: Arc::from("bin"),
            payload: Arc::from(String::from_utf8_lossy(&raw).as_ref()),
            qos: 1,
            retain: false,
            timestamp: 1,
            user_properties: Arc::from(vec![("k".to_string(), "v".to_string())]),
            content_type: None,
            response_topic: None,
            correlation_data: None,
            message_expiry_interval: None,
            subscription_identifier: None,
            payload_truncated: false,
            raw_bytes: Some(raw),
            preview: Arc::from(""),
        };
        let msg = message_summary(&record);
        assert_eq!(msg.payload_encoding, PayloadEncoding::Base64);
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&msg.payload)
            .unwrap();
        assert_eq!(decoded, vec![0, 159, 146, 150]);
        assert_eq!(msg.user_properties[0].key, "k");
    }

    #[test]
    fn text_message_stays_utf8() {
        let record = MqttRecord {
            seq: 1,
            connection_id: Arc::from("c1"),
            direction: Direction::Published,
            topic: Arc::from("t"),
            payload: Arc::from("hello"),
            qos: 0,
            retain: true,
            timestamp: 2,
            user_properties: Arc::from(Vec::<(String, String)>::new()),
            content_type: Some("text/plain".into()),
            response_topic: None,
            correlation_data: None,
            message_expiry_interval: None,
            subscription_identifier: Some(3),
            payload_truncated: false,
            raw_bytes: None,
            preview: Arc::from(""),
        };
        let msg = message_summary(&record);
        assert_eq!(msg.payload_encoding, PayloadEncoding::Utf8);
        assert_eq!(msg.payload, "hello");
        assert_eq!(msg.direction, "published");
        assert_eq!(msg.subscription_identifier, Some(3));
    }

    #[test]
    fn publish_request_decodes_base64_and_rejects_bad_qos() {
        let req = PublishRequest {
            connection_id: "c1".into(),
            topic: "t".into(),
            payload: "aGVsbG8=".into(),
            encoding: PayloadEncoding::Base64,
            qos: 1,
            retain: false,
            content_type: None,
            user_properties: vec![],
            response_topic: None,
            correlation_data: None,
            message_expiry_interval: None,
            timeout_ms: None,
        };
        let params = req.into_params().unwrap();
        assert_eq!(params.raw_bytes.as_deref(), Some(b"hello".as_slice()));
        assert_eq!(params.qos, 1);

        let bad = PublishRequest {
            connection_id: "c1".into(),
            topic: "t".into(),
            payload: "x".into(),
            encoding: PayloadEncoding::Utf8,
            qos: 3,
            retain: false,
            content_type: None,
            user_properties: vec![],
            response_topic: None,
            correlation_data: None,
            message_expiry_interval: None,
            timeout_ms: None,
        };
        assert!(bad.into_params().is_err());
    }

    #[test]
    fn status_falls_back_to_disconnected() {
        let s = status_summary("c1", None);
        assert_eq!(s.status, "disconnected");
        assert_eq!(s.error, None);
    }

    #[test]
    fn resolve_connection_prefers_id_and_rejects_ambiguous_names() {
        let mut a = ConnectionConfig::new();
        a.id = "a".into();
        a.name = "dup".into();
        let mut b = ConnectionConfig::new();
        b.id = "b".into();
        b.name = "dup".into();
        let connections = vec![a.clone(), b.clone()];
        assert_eq!(resolve_connection(&connections, "a").unwrap().id, "a");
        assert!(resolve_connection(&connections, "dup").is_err());
        assert!(resolve_connection(&connections, "missing").is_err());
    }
}

// ─── 发布预设（桥接/MCP） ─────────────────────────────────────────────────────

/// CLI/MCP 创建预设请求。GUI 侧需过两道门：设置开关（默认关）+ 窗口内用户确认。
#[derive(Debug, Clone, Deserialize)]
pub struct CreatePresetRequest {
    pub name: String,
    pub topic: String,
    pub payload: String,
    #[serde(default)]
    pub qos: Option<u8>,
    #[serde(default)]
    pub retain: Option<bool>,
}

impl CreatePresetRequest {
    pub fn into_preset(self) -> Result<PublishPreset, AgentError> {
        let name = self.name.trim().to_string();
        if name.is_empty() {
            return Err(AgentError::invalid_params("name must not be empty"));
        }
        let topic = self.topic.trim().to_string();
        if topic.is_empty() {
            return Err(AgentError::invalid_params("topic must not be empty"));
        }
        let qos = self.qos.unwrap_or(0);
        if qos > 2 {
            return Err(AgentError::invalid_params("qos must be 0, 1 or 2"));
        }
        let params = PublishParams {
            topic,
            payload: self.payload,
            qos,
            retain: self.retain.unwrap_or(false),
            ..Default::default()
        };
        Ok(PublishPreset::new(name, params))
    }
}

/// 预设摘要（桥接/MCP 视角）：负载只回截断预览，避免大文本挤爆协议层。
/// `payload_format` 是界面语义键（`preset.format.*`），保持稳定标识。
/// GUI 侧序列化、CLI 侧反序列化，双侧同型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresetSummary {
    pub id: String,
    pub name: String,
    pub topic: String,
    pub qos: u8,
    pub retain: bool,
    pub payload_format: String,
    pub payload_preview: String,
}

/// 负载预览按字符截断（防多字节截半）。
const PRESET_PREVIEW_CHARS: usize = 120;

impl PresetSummary {
    pub fn from_preset(preset: &PublishPreset) -> Self {
        Self {
            id: preset.id.clone(),
            name: preset.name.clone(),
            topic: preset.params.topic.clone(),
            qos: preset.params.qos,
            retain: preset.params.retain,
            payload_format: preset.params.payload_format.label().to_string(),
            payload_preview: preset
                .params
                .payload
                .chars()
                .take(PRESET_PREVIEW_CHARS)
                .collect(),
        }
    }
}

#[cfg(test)]
mod preset_tests {
    use super::*;

    #[test]
    fn into_preset_validates_and_normalizes() {
        let request = CreatePresetRequest {
            name: "  sensor  ".into(),
            topic: " a/b ".into(),
            payload: "1".into(),
            qos: Some(2),
            retain: Some(true),
        };
        let preset = request.into_preset().unwrap();
        assert_eq!(preset.name, "sensor");
        assert_eq!(preset.params.topic, "a/b");
        assert_eq!(preset.params.qos, 2);
        assert!(preset.params.retain);
        assert!(preset.params.payload_format == PayloadFormat::default());
    }

    #[test]
    fn into_preset_rejects_empty_and_bad_qos() {
        let request = CreatePresetRequest {
            name: "  ".into(),
            topic: "a".into(),
            payload: String::new(),
            qos: None,
            retain: None,
        };
        assert!(request.into_preset().is_err());
        let request = CreatePresetRequest {
            name: "n".into(),
            topic: String::new(),
            payload: String::new(),
            qos: None,
            retain: None,
        };
        assert!(request.into_preset().is_err());
        let request = CreatePresetRequest {
            name: "n".into(),
            topic: "t".into(),
            payload: String::new(),
            qos: Some(3),
            retain: None,
        };
        assert!(request.into_preset().is_err());
    }

    #[test]
    fn summary_truncates_payload_by_chars() {
        let preset = PublishPreset::new(
            "n",
            PublishParams {
                topic: "t".into(),
                payload: "字".repeat(PRESET_PREVIEW_CHARS + 10),
                ..Default::default()
            },
        );
        let summary = PresetSummary::from_preset(&preset);
        assert_eq!(
            summary.payload_preview.chars().count(),
            PRESET_PREVIEW_CHARS
        );
        assert_eq!(summary.payload_format, PayloadFormat::default().label());
    }
}
