//! MCP stdio 服务器：JSON-RPC 2.0，工具层复用桥接或无头会话。

use std::io::{BufRead, BufReader, Write};
use std::time::Duration;

use mqttx_core::agent::{
    AgentConnection, AgentError, AgentMessage, AgentStatus, AgentSubscription, AppInfo,
    BridgeClient, CreatePresetRequest, MessagePage, PresetSummary, PublishRequest,
    ReadMessagesRequest, SubscribeRequest, WaitMessagesRequest, connection_summary,
};
use mqttx_core::model::ConnectionConfig;
use mqttx_core::store::Storage;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::bridge as bridge_util;
use crate::error::{CliError, Result};
use crate::headless::HeadlessSession;

const MCP_MAX_LINE: usize = 1024 * 1024;

pub fn run(
    storage: Storage,
    force_headless: bool,
    force_bridge: bool,
    verbose: bool,
) -> Result<()> {
    let mut backend = choose_backend(storage, force_headless, force_bridge, verbose)?;
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut input = BufReader::new(stdin.lock());
    let mut output = stdout.lock();
    serve(&mut input, &mut output, &mut backend)
}

fn choose_backend(
    storage: Storage,
    force_headless: bool,
    force_bridge: bool,
    verbose: bool,
) -> Result<Backend> {
    if force_headless {
        return Ok(Backend::Headless(HeadlessSession::new(storage)));
    }
    let probe = probe_bridge(&storage);
    if force_bridge {
        probe.map_err(CliError::from_agent)?;
        return Ok(Backend::Bridge { storage });
    }
    match probe {
        Ok(()) => Ok(Backend::Bridge { storage }),
        Err(err) => {
            if verbose {
                eprintln!("[mqttx-cli] MCP bridge unavailable, using headless: {err}");
            }
            Ok(Backend::Headless(HeadlessSession::new(storage)))
        }
    }
}

fn probe_bridge(storage: &Storage) -> std::result::Result<(), AgentError> {
    let mut client = BridgeClient::connect(&storage.bridge_path(), Duration::from_secs(3))?;
    client.call("app.info", json!({}), Duration::from_secs(5))?;
    Ok(())
}

enum Backend {
    Bridge { storage: Storage },
    Headless(HeadlessSession),
}

impl Backend {
    fn with_bridge<T>(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> std::result::Result<T, AgentError>
    where
        T: DeserializeOwned,
    {
        let Self::Bridge { storage } = self else {
            return Err(AgentError::internal("not a bridge backend"));
        };
        let mut client = BridgeClient::connect(&storage.bridge_path(), Duration::from_secs(3))?;
        let value = client.call(method, params, timeout)?;
        serde_json::from_value(value)
            .map_err(|e| AgentError::protocol_error(format!("invalid bridge response: {e}")))
    }

    fn list_connections(&self) -> std::result::Result<Vec<AgentConnection>, AgentError> {
        match self {
            Self::Bridge { .. } => {
                let page: ConnectionsPage =
                    self.with_bridge("connections.list", json!({}), Duration::from_secs(5))?;
                Ok(page.connections)
            }
            Self::Headless(session) => Ok(session.list_connections_json()),
        }
    }

    fn get_connection(&self, id: &str) -> std::result::Result<AgentConnection, AgentError> {
        match self {
            Self::Bridge { .. } => {
                let detail: ConnectionDetail = self.with_bridge(
                    "connections.get",
                    json!({ "id": id }),
                    Duration::from_secs(5),
                )?;
                Ok(detail.connection)
            }
            Self::Headless(session) => {
                let cfg = resolve_headless(session, id)?;
                Ok(connection_summary(&cfg))
            }
        }
    }

    fn connection_status(&self, id: &str) -> std::result::Result<AgentStatus, AgentError> {
        match self {
            Self::Bridge { .. } => {
                // 桥接端按选择器解析后以规范 UUID 回传状态：先解析规范 id 再查，
                // 否则用「连接名」查询会因为 id 不匹配而误报 not_found。
                let detail: ConnectionDetail = self.with_bridge(
                    "connections.get",
                    json!({ "id": id }),
                    Duration::from_secs(5),
                )?;
                self.bridge_status(&detail.connection.id)
            }
            Self::Headless(session) => {
                let cfg = resolve_headless(session, id)?;
                Ok(session.status(&cfg.id))
            }
        }
    }

    /// 按规范 id 查询桥接状态（不做选择器解析）。
    fn bridge_status(&self, canonical_id: &str) -> std::result::Result<AgentStatus, AgentError> {
        let statuses: Statuses = self.with_bridge(
            "connections.status",
            json!({ "id": canonical_id }),
            Duration::from_secs(5),
        )?;
        statuses
            .statuses
            .into_iter()
            .find(|s| s.connection_id == canonical_id)
            .ok_or_else(|| AgentError::not_found(format!("connection {canonical_id} not found")))
    }

    fn all_statuses(&self) -> std::result::Result<Vec<AgentStatus>, AgentError> {
        match self {
            Self::Bridge { .. } => {
                let statuses: Statuses =
                    self.with_bridge("connections.status", json!({}), Duration::from_secs(5))?;
                Ok(statuses.statuses)
            }
            Self::Headless(session) => Ok(session
                .connections()
                .iter()
                .map(|c| session.status(&c.id))
                .collect()),
        }
    }

    fn connect(&self, id: &str, timeout: Duration) -> std::result::Result<AgentStatus, AgentError> {
        match self {
            Self::Bridge { .. } => {
                let status: AgentStatus = self.with_bridge(
                    "connections.connect",
                    json!({ "id": id, "timeout_ms": timeout.as_millis() as u64 }),
                    timeout + Duration::from_secs(5),
                )?;
                if status.status != "connected" {
                    return Err(AgentError::broker_error(
                        status.error.unwrap_or_else(|| "connection failed".into()),
                    ));
                }
                Ok(status)
            }
            Self::Headless(session) => {
                let cfg = resolve_headless(session, id)?;
                session.connect(&cfg.id, timeout, false)
            }
        }
    }

    fn disconnect(
        &self,
        id: &str,
        timeout: Duration,
    ) -> std::result::Result<AgentStatus, AgentError> {
        match self {
            Self::Bridge { .. } => self.with_bridge(
                "connections.disconnect",
                json!({ "id": id, "timeout_ms": timeout.as_millis() as u64 }),
                timeout + Duration::from_secs(5),
            ),
            Self::Headless(session) => {
                let cfg = resolve_headless(session, id)?;
                session.disconnect(&cfg.id, timeout)
            }
        }
    }

    fn subscribe(&self, request: &SubscribeRequest) -> std::result::Result<(), AgentError> {
        match self {
            Self::Bridge { .. } => {
                let _: Value = self.with_bridge(
                    "subscriptions.subscribe",
                    serde_json::to_value(request)
                        .map_err(|e| AgentError::internal(e.to_string()))?,
                    Duration::from_secs(35),
                )?;
                Ok(())
            }
            Self::Headless(session) => {
                let cfg = resolve_headless(session, &request.connection_id)?;
                ensure_connected(session, &cfg.id)?;
                let mut request = request.clone();
                request.connection_id = cfg.id;
                session.subscribe(&request)
            }
        }
    }

    fn unsubscribe(&self, connection_id: &str, topic: &str) -> std::result::Result<(), AgentError> {
        match self {
            Self::Bridge { .. } => {
                let _: Value = self.with_bridge(
                    "subscriptions.unsubscribe",
                    json!({ "connection_id": connection_id, "topic": topic }),
                    Duration::from_secs(10),
                )?;
                Ok(())
            }
            Self::Headless(session) => {
                let cfg = resolve_headless(session, connection_id)?;
                session.unsubscribe(&cfg.id, topic)
            }
        }
    }

    fn list_subscriptions(
        &self,
        connection_id: Option<&str>,
    ) -> std::result::Result<Vec<AgentSubscription>, AgentError> {
        match self {
            Self::Bridge { .. } => {
                let page: SubscriptionsPage = self.with_bridge(
                    "subscriptions.list",
                    json!({ "connection_id": connection_id }),
                    Duration::from_secs(5),
                )?;
                Ok(page.subscriptions)
            }
            Self::Headless(session) => {
                let filter = match connection_id {
                    Some(id) => Some(resolve_headless(session, id)?.id),
                    None => None,
                };
                Ok(session.list_subscriptions(filter.as_deref()))
            }
        }
    }

    fn publish(
        &self,
        request: &PublishRequest,
        timeout: Duration,
    ) -> std::result::Result<(), AgentError> {
        match self {
            Self::Bridge { .. } => {
                let _: Value = self.with_bridge(
                    "messages.publish",
                    serde_json::to_value(request)
                        .map_err(|e| AgentError::internal(e.to_string()))?,
                    timeout + Duration::from_secs(5),
                )?;
                Ok(())
            }
            Self::Headless(session) => {
                let cfg = resolve_headless(session, &request.connection_id)?;
                ensure_connected(session, &cfg.id)?;
                let params = request.clone().into_params()?;
                session.publish_to(&cfg.id, params, timeout)
            }
        }
    }

    fn read_messages(
        &self,
        request: &ReadMessagesRequest,
    ) -> std::result::Result<MessagePage, AgentError> {
        match self {
            Self::Bridge { .. } => self.with_bridge(
                "messages.read",
                serde_json::to_value(request).map_err(|e| AgentError::internal(e.to_string()))?,
                Duration::from_secs(10),
            ),
            Self::Headless(session) => {
                let cfg = resolve_headless(session, &request.connection_id)?;
                let mut request = request.clone();
                request.connection_id = cfg.id;
                session.read_messages(&request)
            }
        }
    }

    fn wait_for_message(
        &self,
        request: &WaitMessagesRequest,
    ) -> std::result::Result<MessagePage, AgentError> {
        match self {
            Self::Bridge { .. } => self.with_bridge(
                "messages.wait",
                serde_json::to_value(request).map_err(|e| AgentError::internal(e.to_string()))?,
                Duration::from_secs(125),
            ),
            Self::Headless(session) => {
                let cfg = resolve_headless(session, &request.read.connection_id)?;
                let mut request = request.clone();
                request.read.connection_id = cfg.id;
                session.wait_for_message(&request)
            }
        }
    }

    fn presets_list(&self) -> std::result::Result<Vec<PresetSummary>, AgentError> {
        match self {
            Self::Bridge { .. } => {
                let page: PresetsPage =
                    self.with_bridge("presets.list", json!({}), Duration::from_secs(5))?;
                Ok(page.presets)
            }
            // 无 GUI 也能只读预设（直接来自磁盘）；创建必须经 GUI 确认，不支持
            Self::Headless(session) => Ok(session.presets_json()),
        }
    }

    fn preset_create(
        &self,
        params: Value,
        timeout: Duration,
    ) -> std::result::Result<PresetSummary, AgentError> {
        match self {
            Self::Bridge { .. } => self.with_bridge("presets.create", params, timeout),
            Self::Headless(_) => Err(AgentError::internal(
                "creating presets requires the MQTTX GUI bridge; the user confirms in the window",
            )),
        }
    }

    fn app_info(&self) -> std::result::Result<AppInfo, AgentError> {
        match self {
            Self::Bridge { .. } => self.with_bridge("app.info", json!({}), Duration::from_secs(5)),
            Self::Headless(session) => Ok(AppInfo {
                backend: "headless".into(),
                app_version: env!("CARGO_PKG_VERSION").into(),
                bridge_protocol: mqttx_core::agent::wire::BRIDGE_PROTOCOL_VERSION,
                pid: Some(std::process::id()),
                port: None,
                connection_count: session.connections().len(),
            }),
        }
    }
}

fn resolve_headless(
    session: &HeadlessSession,
    id: &str,
) -> std::result::Result<ConnectionConfig, AgentError> {
    bridge_util::resolve_connection(session.storage(), id)
        .map_err(|e| AgentError::new(e.code, e.message))
}

fn ensure_connected(session: &HeadlessSession, id: &str) -> std::result::Result<(), AgentError> {
    let status = session.status(id);
    if status.status == "connected" {
        Ok(())
    } else {
        Err(AgentError::not_connected(format!(
            "connection {id} is {}; call connect first",
            status.status
        )))
    }
}

#[derive(serde::Deserialize)]
struct ConnectionsPage {
    connections: Vec<AgentConnection>,
}

#[derive(serde::Deserialize)]
struct PresetsPage {
    presets: Vec<PresetSummary>,
}

#[derive(serde::Deserialize)]
struct ConnectionDetail {
    connection: AgentConnection,
}

#[derive(serde::Deserialize)]
struct Statuses {
    statuses: Vec<AgentStatus>,
}

#[derive(serde::Deserialize)]
struct SubscriptionsPage {
    subscriptions: Vec<AgentSubscription>,
}

// ─── JSON-RPC ────────────────────────────────────────────────────────────────

#[derive(Debug, serde::Deserialize)]
struct RpcRequest {
    #[serde(default)]
    jsonrpc: String,
    #[serde(default)]
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

fn serve<R: BufRead, W: Write>(input: &mut R, output: &mut W, backend: &mut Backend) -> Result<()> {
    loop {
        let mut line = String::new();
        let n = input
            .read_line(&mut line)
            .map_err(|e| CliError::new("internal", format!("read MCP input: {e}")))?;
        if n == 0 {
            return Ok(());
        }
        if line.len() > MCP_MAX_LINE {
            let _ = write_rpc_error(output, Value::Null, -32600, "request exceeds 1 MiB");
            continue;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let request: RpcRequest = match serde_json::from_str(trimmed) {
            Ok(req) => req,
            Err(e) => {
                let _ = write_rpc_error(output, Value::Null, -32700, &format!("parse error: {e}"));
                continue;
            }
        };
        if request.jsonrpc != "2.0" {
            if let Some(id) = &request.id {
                let _ = write_rpc_error(output, id.clone(), -32600, "jsonrpc must be 2.0");
            }
            continue;
        }
        let Some(id) = request.id.clone() else {
            // 通知无需响应；目前只忽略 initialized/cancelled 等。
            continue;
        };
        let response = match request.method.as_str() {
            "initialize" => Ok(initialize_response(&request.params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tool_definitions() })),
            "tools/call" => call_tool(backend, request.params),
            other => Err(RpcFailure::new(
                -32601,
                format!("method not found: {other}"),
            )),
        };
        match response {
            Ok(result) => write_rpc_result(output, id, result)?,
            Err(failure) => {
                write_rpc_error(output, id, failure.code, &failure.message)?;
            }
        }
    }
}

fn initialize_response(params: &Value) -> Value {
    const SUPPORTED: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or("2025-06-18");
    let version = if SUPPORTED.contains(&requested) {
        requested
    } else {
        "2025-06-18"
    };
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": {} },
        "serverInfo": {
            "name": "mqttx",
            "version": env!("CARGO_PKG_VERSION")
        },
        "instructions": "MQTTX MCP server. Enable the local MCP bridge in MQTTX settings for GUI-backed sessions; otherwise a headless MQTT session is used."
    })
}

#[derive(Debug)]
struct RpcFailure {
    code: i64,
    message: String,
}

impl RpcFailure {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

fn write_rpc_result<W: Write>(output: &mut W, id: Value, result: Value) -> Result<()> {
    let response = json!({ "jsonrpc": "2.0", "id": id, "result": result });
    writeln!(output, "{response}")
        .and_then(|_| output.flush())
        .map_err(|e| CliError::new("internal", format!("write MCP output: {e}")))
}

fn write_rpc_error<W: Write>(output: &mut W, id: Value, code: i64, message: &str) -> Result<()> {
    let response = json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    });
    writeln!(output, "{response}")
        .and_then(|_| output.flush())
        .map_err(|e| CliError::new("internal", format!("write MCP output: {e}")))
}

fn call_tool(backend: &mut Backend, params: Value) -> std::result::Result<Value, RpcFailure> {
    #[derive(serde::Deserialize)]
    struct Call {
        name: String,
        #[serde(default)]
        arguments: Value,
    }
    let call: Call = serde_json::from_value(params)
        .map_err(|e| RpcFailure::new(-32602, format!("invalid tools/call params: {e}")))?;
    match dispatch_tool(backend, &call.name, call.arguments) {
        Ok(value) => Ok(json!({
            "content": [{
                "type": "text",
                "text": serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string())
            }],
            "isError": false
        })),
        Err(err) => Ok(json!({
            "content": [{
                "type": "text",
                "text": format!("{}: {}", err.code, err.message)
            }],
            "isError": true
        })),
    }
}

fn dispatch_tool(
    backend: &mut Backend,
    name: &str,
    args: Value,
) -> std::result::Result<Value, AgentError> {
    match name {
        "list_connections" => {
            let connections = backend.list_connections()?;
            let statuses = backend.all_statuses()?;
            Ok(json!({ "connections": connections, "statuses": statuses }))
        }
        "get_connection" => {
            #[derive(serde::Deserialize)]
            struct Args {
                connection_id: String,
            }
            let args: Args = parse_args(args)?;
            let connection = backend.get_connection(&args.connection_id)?;
            // 拿到规范 id 再查状态，避免桥接模式下按名称二次解析。
            let status = backend.connection_status(&connection.id)?;
            Ok(json!({ "connection": connection, "status": status }))
        }
        "connect" => {
            #[derive(serde::Deserialize)]
            struct Args {
                connection_id: String,
                #[serde(default)]
                timeout_seconds: Option<u64>,
            }
            let args: Args = parse_args(args)?;
            let timeout = Duration::from_secs(args.timeout_seconds.unwrap_or(15).clamp(1, 60));
            Ok(json!(backend.connect(&args.connection_id, timeout)?))
        }
        "disconnect" => {
            #[derive(serde::Deserialize)]
            struct Args {
                connection_id: String,
                #[serde(default)]
                timeout_seconds: Option<u64>,
            }
            let args: Args = parse_args(args)?;
            let timeout = Duration::from_secs(args.timeout_seconds.unwrap_or(10).clamp(1, 60));
            Ok(json!(backend.disconnect(&args.connection_id, timeout)?))
        }
        "connection_status" => {
            #[derive(serde::Deserialize)]
            struct Args {
                connection_id: String,
            }
            let args: Args = parse_args(args)?;
            Ok(json!(backend.connection_status(&args.connection_id)?))
        }
        "subscribe" => {
            #[derive(serde::Deserialize)]
            struct Args {
                connection_id: String,
                topic: String,
                #[serde(default)]
                qos: Option<u8>,
                #[serde(default)]
                no_local: Option<bool>,
                #[serde(default)]
                retain_as_published: Option<bool>,
                #[serde(default)]
                retain_handling: Option<u8>,
                #[serde(default)]
                timeout_seconds: Option<u64>,
            }
            let args: Args = parse_args(args)?;
            let request = SubscribeRequest {
                connection_id: args.connection_id,
                topic: args.topic,
                qos: args.qos.unwrap_or(0),
                sub_identifier: None,
                no_local: args.no_local.unwrap_or(false),
                retain_as_published: args.retain_as_published.unwrap_or(false),
                retain_handling: args.retain_handling.unwrap_or(0),
                timeout_ms: Some(args.timeout_seconds.unwrap_or(30).clamp(1, 60) * 1000),
            };
            backend.subscribe(&request)?;
            Ok(json!({
                "subscribed": true,
                "connection_id": request.connection_id,
                "topic": request.topic,
                "qos": request.qos
            }))
        }
        "unsubscribe" => {
            #[derive(serde::Deserialize)]
            struct Args {
                connection_id: String,
                topic: String,
            }
            let args: Args = parse_args(args)?;
            backend.unsubscribe(&args.connection_id, &args.topic)?;
            Ok(json!({ "unsubscribed": true }))
        }
        "list_subscriptions" => {
            #[derive(serde::Deserialize)]
            struct Args {
                #[serde(default)]
                connection_id: Option<String>,
            }
            let args: Args = parse_args(args)?;
            let subscriptions = backend.list_subscriptions(args.connection_id.as_deref())?;
            Ok(json!({ "subscriptions": subscriptions }))
        }
        "publish" => {
            #[derive(serde::Deserialize)]
            struct Args {
                connection_id: String,
                topic: String,
                payload: String,
                #[serde(default)]
                encoding: mqttx_core::agent::PayloadEncoding,
                #[serde(default)]
                qos: u8,
                #[serde(default)]
                retain: bool,
                #[serde(default)]
                content_type: Option<String>,
                #[serde(default)]
                user_properties: Vec<mqttx_core::agent::AgentUserProperty>,
                #[serde(default)]
                response_topic: Option<String>,
                #[serde(default)]
                correlation_data: Option<String>,
                #[serde(default)]
                message_expiry_interval: Option<u32>,
                #[serde(default)]
                timeout_seconds: Option<u64>,
            }
            let args: Args = parse_args(args)?;
            let request = PublishRequest {
                connection_id: args.connection_id,
                topic: args.topic,
                payload: args.payload,
                encoding: args.encoding,
                qos: args.qos,
                retain: args.retain,
                content_type: args.content_type,
                user_properties: args.user_properties,
                response_topic: args.response_topic,
                correlation_data: args.correlation_data,
                message_expiry_interval: args.message_expiry_interval,
                timeout_ms: Some(args.timeout_seconds.unwrap_or(30).clamp(1, 120) * 1000),
            };
            let timeout =
                Duration::from_millis(request.timeout_ms.unwrap_or(30_000).clamp(1_000, 120_000));
            backend.publish(&request, timeout)?;
            Ok(json!({
                "accepted": true,
                "connection_id": request.connection_id,
                "topic": request.topic,
                "qos": request.qos
            }))
        }
        "read_messages" => {
            let request: ReadMessagesRequest = parse_args(args)?;
            Ok(json!(backend.read_messages(&request)?))
        }
        "wait_for_message" => {
            let request: WaitMessagesRequest = parse_args(args)?;
            let page = backend.wait_for_message(&request)?;
            let message: Option<&AgentMessage> = page.messages.first();
            Ok(json!({
                "message": message,
                "timed_out": page.timed_out,
                "last_seq": page.last_seq
            }))
        }
        "preset_list" => Ok(json!({ "presets": backend.presets_list()? })),
        "preset_create" => {
            #[derive(serde::Deserialize)]
            struct Args {
                name: String,
                topic: String,
                payload: String,
                #[serde(default)]
                qos: Option<u8>,
                #[serde(default)]
                retain: Option<bool>,
                #[serde(default)]
                timeout_seconds: Option<u64>,
            }
            let args: Args = parse_args(args)?;
            // 用户确认耗时不可控：默认 120s，上限 300s
            let timeout = Duration::from_secs(args.timeout_seconds.unwrap_or(120).clamp(5, 300));
            let request = CreatePresetRequest {
                name: args.name,
                topic: args.topic,
                payload: args.payload,
                qos: args.qos,
                retain: args.retain,
            };
            let params = json!({
                "name": request.name,
                "topic": request.topic,
                "payload": request.payload,
                "qos": request.qos,
                "retain": request.retain,
            });
            let preset = backend.preset_create(params, timeout)?;
            Ok(json!({ "created": true, "preset": preset }))
        }
        "get_app_info" => Ok(json!(backend.app_info()?)),
        other => Err(AgentError::invalid_params(format!(
            "unknown tool {other:?}; call tools/list"
        ))),
    }
}

fn parse_args<T: DeserializeOwned>(args: Value) -> std::result::Result<T, AgentError> {
    serde_json::from_value(args)
        .map_err(|e| AgentError::invalid_params(format!("invalid tool arguments: {e}")))
}

fn tool_definitions() -> Vec<Value> {
    vec![
        tool(
            "list_connections",
            "List saved MQTTX connections (secrets redacted) and their current status.",
            json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        ),
        tool(
            "get_connection",
            "Get one saved connection by id or unique name, with its current status.",
            json!({
                "type": "object",
                "properties": { "connection_id": { "type": "string" } },
                "required": ["connection_id"],
                "additionalProperties": false
            }),
        ),
        tool(
            "connect",
            "Connect a saved MQTTX connection. Waits until connected or failed.",
            json!({
                "type": "object",
                "properties": {
                    "connection_id": { "type": "string" },
                    "timeout_seconds": { "type": "integer", "minimum": 1, "maximum": 60 }
                },
                "required": ["connection_id"],
                "additionalProperties": false
            }),
        ),
        tool(
            "disconnect",
            "Disconnect a saved MQTTX connection.",
            json!({
                "type": "object",
                "properties": {
                    "connection_id": { "type": "string" },
                    "timeout_seconds": { "type": "integer", "minimum": 1, "maximum": 60 }
                },
                "required": ["connection_id"],
                "additionalProperties": false
            }),
        ),
        tool(
            "connection_status",
            "Return the current status and last error of a connection.",
            json!({
                "type": "object",
                "properties": { "connection_id": { "type": "string" } },
                "required": ["connection_id"],
                "additionalProperties": false
            }),
        ),
        tool(
            "subscribe",
            "Subscribe a connection to a topic filter. Subscriptions are session-scoped for CLI/MCP.",
            json!({
                "type": "object",
                "properties": {
                    "connection_id": { "type": "string" },
                    "topic": { "type": "string" },
                    "qos": { "type": "integer", "minimum": 0, "maximum": 2 },
                    "no_local": { "type": "boolean" },
                    "retain_as_published": { "type": "boolean" },
                    "retain_handling": { "type": "integer", "minimum": 0, "maximum": 2 },
                    "timeout_seconds": { "type": "integer", "minimum": 1, "maximum": 60 }
                },
                "required": ["connection_id", "topic"],
                "additionalProperties": false
            }),
        ),
        tool(
            "unsubscribe",
            "Unsubscribe a session-scoped topic filter. GUI-saved subscriptions are left intact.",
            json!({
                "type": "object",
                "properties": {
                    "connection_id": { "type": "string" },
                    "topic": { "type": "string" }
                },
                "required": ["connection_id", "topic"],
                "additionalProperties": false
            }),
        ),
        tool(
            "list_subscriptions",
            "List saved and session-scoped subscriptions; `persisted` distinguishes them.",
            json!({
                "type": "object",
                "properties": {
                    "connection_id": { "type": "string" }
                },
                "additionalProperties": false
            }),
        ),
        tool(
            "publish",
            "Publish one MQTT message. Waits for broker acknowledgement (QoS 0 = flushed).",
            publish_schema(),
        ),
        tool(
            "read_messages",
            "Read retained recent messages from the session ring buffer.",
            json!({
                "type": "object",
                "properties": {
                    "connection_id": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 1000 },
                    "since_seq": { "type": "integer", "minimum": 0 },
                    "direction": { "type": "string", "enum": ["all", "received", "published"] },
                    "topic_filter": { "type": "string" }
                },
                "required": ["connection_id"],
                "additionalProperties": false
            }),
        ),
        tool(
            "wait_for_message",
            "Wait for a new message matching an optional topic filter.",
            json!({
                "type": "object",
                "properties": {
                    "connection_id": { "type": "string" },
                    "since_seq": { "type": "integer", "minimum": 0 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 1000 },
                    "direction": { "type": "string", "enum": ["all", "received", "published"] },
                    "topic_filter": { "type": "string" },
                    "timeout_seconds": { "type": "integer", "minimum": 1, "maximum": 120 }
                },
                "required": ["connection_id"],
                "additionalProperties": false
            }),
        ),
        tool(
            "preset_list",
            "List saved publish presets (payload truncated to a preview). Read-only.",
            json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        ),
        tool(
            "preset_create",
            "Create a publish preset. Requires the MQTTX GUI app: preset management must be enabled in its settings, and the user must confirm in the window. Blocks until the user answers or the timeout elapses.",
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Unique display name of the preset" },
                    "topic": { "type": "string" },
                    "payload": { "type": "string" },
                    "qos": { "type": "integer", "minimum": 0, "maximum": 2 },
                    "retain": { "type": "boolean" },
                    "timeout_seconds": { "type": "integer", "minimum": 5, "maximum": 300 }
                },
                "required": ["name", "topic", "payload"],
                "additionalProperties": false
            }),
        ),
        tool(
            "get_app_info",
            "Return backend, app version, bridge protocol and connection count.",
            json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        ),
    ]
}

fn tool(name: &str, description: &str, input_schema: Value) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": input_schema
    })
}

fn publish_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "connection_id": { "type": "string" },
            "topic": { "type": "string" },
            "payload": { "type": "string" },
            "encoding": { "type": "string", "enum": ["utf8", "base64"] },
            "qos": { "type": "integer", "minimum": 0, "maximum": 2 },
            "retain": { "type": "boolean" },
            "content_type": { "type": "string" },
            "user_properties": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "key": { "type": "string" },
                        "value": { "type": "string" }
                    },
                    "required": ["key", "value"]
                }
            },
            "response_topic": { "type": "string" },
            "correlation_data": { "type": "string" },
            "message_expiry_interval": { "type": "integer", "minimum": 0 },
            "timeout_seconds": { "type": "integer", "minimum": 1, "maximum": 120 }
        },
        "required": ["connection_id", "topic", "payload"],
        "additionalProperties": false
    })
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::Arc;

    use mqttx_core::agent::{BridgeHandler, BridgeServer};

    use super::*;

    fn full_connection_json(id: &str) -> Value {
        json!({
            "id": id,
            "name": "my-name",
            "host": "broker.example.com",
            "port": 1883,
            "path": "",
            "transport": "tcp",
            "protocol": "mqtt5",
            "client_id": "client-1",
            "username": "alice",
            "has_password": false,
            "clean_start": true,
            "keep_alive": 60,
            "session_expiry_interval": 0,
            "auto_connect": false,
            "auto_reconnect": true,
            "auto_resubscribe": true,
            "group": null,
            "created_at": 0,
            "last_will": false,
            "ssl_ignore_ca": false,
            "has_client_cert": false
        })
    }

    // 通过临时 headless 会话测试无 broker 依赖的工具（app_info / list_connections）。
    fn headless_backend() -> Backend {
        let dir = std::env::temp_dir().join(format!("mqttx-mcp-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Backend::Headless(HeadlessSession::new(Storage::at(dir)))
    }

    #[test]
    fn serve_handles_initialize_and_tools_list() {
        let mut backend = headless_backend();
        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n",
            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n"
        );
        let mut input = Cursor::new(input.as_bytes());
        let mut output = Vec::new();
        serve(&mut input, &mut output, &mut backend).unwrap();
        let lines: Vec<&str> = std::str::from_utf8(&output).unwrap().lines().collect();
        assert_eq!(lines.len(), 2);
        let init: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "mqttx");
        let tools: Value = serde_json::from_str(lines[1]).unwrap();
        assert!(tools["result"]["tools"].as_array().unwrap().len() >= 10);
    }

    #[test]
    fn tools_call_get_app_info_works_headless() {
        let mut backend = headless_backend();
        let req = json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": { "name": "get_app_info", "arguments": {} }
        });
        let mut input =
            Cursor::new(format!("{}\n", serde_json::to_string(&req).unwrap()).into_bytes());
        let mut output = Vec::new();
        serve(&mut input, &mut output, &mut backend).unwrap();
        let response: Value =
            serde_json::from_str(std::str::from_utf8(&output).unwrap().trim()).unwrap();
        assert_eq!(response["result"]["isError"], false);
        let text = response["result"]["content"][0]["text"].as_str().unwrap();
        let info: Value = serde_json::from_str(text).unwrap();
        assert_eq!(info["backend"], "headless");
    }

    #[test]
    fn unknown_tool_is_tool_error() {
        let mut backend = headless_backend();
        let args = json!({ "name": "nope", "arguments": {} });
        let response = call_tool(&mut backend, args).unwrap();
        assert_eq!(response["isError"], true);
    }

    #[test]
    fn invalid_json_rpc_returns_parse_error() {
        let mut backend = headless_backend();
        let mut input = Cursor::new(b"not json\n".to_vec());
        let mut output = Vec::new();
        serve(&mut input, &mut output, &mut backend).unwrap();
        let response: Value =
            serde_json::from_str(std::str::from_utf8(&output).unwrap().trim()).unwrap();
        assert_eq!(response["error"]["code"], -32700);
    }

    // GUI 桥接按选择器解析后以规范 UUID 回传状态；MCP 必须先解析规范 id
    // 再查状态，否则用「连接名」查询会 not_found（headless 模式不受影响）。
    #[test]
    fn bridge_connection_status_resolves_names() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("mcp-bridge.json");
        let handler: Arc<dyn BridgeHandler> =
            Arc::new(|method: &str, _params: Value| match method {
                "connections.get" => Ok(json!({
                    "connection": full_connection_json("uuid-1"),
                    "status": {"connection_id": "uuid-1", "status": "connected", "error": null}
                })),
                "connections.status" => Ok(json!({
                    "statuses": [{"connection_id": "uuid-1", "status": "connected", "error": null}]
                })),
                other => Err(AgentError::not_found(format!("unknown method {other}"))),
            });
        let _server = BridgeServer::start(file, "test".into(), handler).unwrap();
        let storage = Storage::at(dir.path().to_path_buf());
        let backend = Backend::Bridge { storage };

        let status = backend.connection_status("统一台湾").unwrap();
        assert_eq!(status.connection_id, "uuid-1");
        assert_eq!(status.status, "connected");

        let connection = backend.get_connection("统一台湾").unwrap();
        assert_eq!(connection.id, "uuid-1");
        let by_canonical = backend.connection_status(&connection.id).unwrap();
        assert_eq!(by_canonical.status, "connected");
    }
}
