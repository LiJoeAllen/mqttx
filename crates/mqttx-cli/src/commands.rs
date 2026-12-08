//! CLI 子命令实现。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use base64::Engine as _;
use chrono::TimeZone as _;
use mqttx_core::agent::{
    AgentMessage, AgentStatus, MessagePage, PayloadEncoding, PublishRequest, ReadMessagesRequest,
    SubscribeRequest, WaitMessagesRequest,
};
use mqttx_core::model::ConnectionConfig;
use mqttx_core::store::Storage;
use serde::Serialize;
use serde_json::json;

use crate::bridge;
use crate::cli::EncodingArg;
use crate::error::{CliError, Result};
use crate::headless::HeadlessSession;

static VERBOSE: AtomicBool = AtomicBool::new(false);
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

pub fn set_verbose(value: bool) {
    VERBOSE.store(value, Ordering::Relaxed);
}

fn verbose_log(message: impl AsRef<str>) {
    if VERBOSE.load(Ordering::Relaxed) {
        eprintln!("[mqttx-cli] {}", message.as_ref());
    }
}

fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::Relaxed)
}

fn install_interrupt_handler() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        let _ = ctrlc::set_handler(|| {
            INTERRUPTED.store(true, Ordering::SeqCst);
        });
    });
}

pub fn list_connections(storage: &Storage, json: bool) -> Result<()> {
    let connections = storage.load_connections();
    let summaries: Vec<_> = connections
        .iter()
        .map(mqttx_core::agent::connection_summary)
        .collect();
    if json {
        print_json(&json!({ "connections": summaries }))?;
    } else {
        for c in &summaries {
            println!(
                "{}\t{}\t{}:{} ({}, {})",
                c.id, c.name, c.host, c.port, c.transport, c.protocol
            );
        }
    }
    Ok(())
}

pub fn connect(storage: &Storage, selector: &str, timeout: u64, json: bool) -> Result<()> {
    let cfg = bridge::resolve_connection(storage, selector)?;
    let mut client = bridge::open(storage)?;
    let status: AgentStatus = bridge::from_value(bridge::call(
        &mut client,
        "connections.connect",
        json!({ "id": cfg.id, "timeout_ms": timeout.saturating_mul(1000) }),
        Duration::from_secs(timeout.saturating_add(5)),
    )?)?;
    ensure_connected(&cfg, status, json)
}

pub fn disconnect(storage: &Storage, selector: &str, timeout: u64, json: bool) -> Result<()> {
    let cfg = bridge::resolve_connection(storage, selector)?;
    let mut client = bridge::open(storage)?;
    let status: AgentStatus = bridge::from_value(bridge::call(
        &mut client,
        "connections.disconnect",
        json!({ "id": cfg.id, "timeout_ms": timeout.saturating_mul(1000) }),
        Duration::from_secs(timeout.saturating_add(5)),
    )?)?;
    if json {
        print_json(&status)?;
    } else {
        println!("{} {}", status.connection_id, status.status);
    }
    Ok(())
}

pub fn status(storage: &Storage, selector: Option<&str>, json: bool) -> Result<()> {
    let mut client = bridge::open(storage)?;
    let params = match selector {
        Some(selector) => {
            let cfg = bridge::resolve_connection(storage, selector)?;
            json!({ "id": cfg.id })
        }
        None => json!({}),
    };
    let statuses = bridge::status_list(bridge::call(
        &mut client,
        "connections.status",
        params,
        Duration::from_secs(5),
    )?)?;
    if json {
        print_json(&json!({ "statuses": statuses }))?;
    } else {
        for s in statuses {
            match s.error {
                Some(error) => println!("{} {}\t{}", s.connection_id, s.status, error),
                None => println!("{} {}", s.connection_id, s.status),
            }
        }
    }
    Ok(())
}

fn ensure_connected(cfg: &ConnectionConfig, status: AgentStatus, json: bool) -> Result<()> {
    if status.status != "connected" {
        return Err(CliError::new(
            "broker_error",
            status
                .error
                .unwrap_or_else(|| format!("connection {} is {}", cfg.id, status.status)),
        ));
    }
    if json {
        print_json(&status)?;
    } else {
        println!("connected {} ({})", cfg.name, cfg.id);
    }
    Ok(())
}

pub struct PubArgs {
    pub connection: String,
    pub topic: String,
    pub message: Option<String>,
    pub file: Option<PathBuf>,
    pub encoding: EncodingArg,
    pub qos: u8,
    pub retain: bool,
    pub content_type: Option<String>,
    pub user_properties: Vec<String>,
    pub timeout: u64,
    pub headless: bool,
    pub bridge: bool,
}

pub fn pub_message(storage: &Storage, args: PubArgs, json: bool) -> Result<()> {
    if args.topic.is_empty() {
        return Err(CliError::new("invalid_params", "topic must not be empty"));
    }
    if args.qos > 2 {
        return Err(CliError::new("invalid_params", "qos must be 0, 1 or 2"));
    }
    let cfg = bridge::resolve_connection(storage, &args.connection)?;
    let (payload, encoding) = payload_from_args(&args)?;
    let user_properties = parse_user_properties(&args.user_properties)?;
    let request = PublishRequest {
        connection_id: cfg.id.clone(),
        topic: args.topic.clone(),
        payload,
        encoding,
        qos: args.qos,
        retain: args.retain,
        content_type: args.content_type.clone(),
        user_properties,
        response_topic: None,
        correlation_data: None,
        message_expiry_interval: None,
        timeout_ms: Some(args.timeout.saturating_mul(1000)),
    };

    let use_bridge = !args.headless && (args.bridge || storage.bridge_path().exists());
    if use_bridge {
        match bridge::open(storage) {
            Ok(mut client) => {
                verbose_log("publishing through GUI bridge");
                let result = bridge::call(
                    &mut client,
                    "messages.publish",
                    serde_json::to_value(&request).map_err(|e| {
                        CliError::new("internal", format!("serialize publish request: {e}"))
                    })?,
                    Duration::from_secs(args.timeout.saturating_add(5)),
                )?;
                if json {
                    print_json(&json!({ "accepted": true, "result": result }))?;
                } else {
                    println!("published to {}", args.topic);
                }
                return Ok(());
            }
            Err(err) if args.bridge => return Err(err),
            Err(err) => verbose_log(format!("bridge unavailable, using headless: {err}")),
        }
    }

    let session = HeadlessSession::new(storage.clone());
    session
        .connect(&cfg.id, Duration::from_secs(15), true)
        .map_err(CliError::from_agent)?;
    let params = request.into_params().map_err(CliError::from_agent)?;
    session
        .publish_to(&cfg.id, params, Duration::from_secs(args.timeout.max(1)))
        .map_err(CliError::from_agent)?;
    if json {
        print_json(&json!({ "accepted": true, "topic": args.topic }))?;
    } else {
        println!("published to {}", args.topic);
    }
    Ok(())
}

fn payload_from_args(args: &PubArgs) -> Result<(String, PayloadEncoding)> {
    if let Some(text) = &args.message {
        return Ok((text.clone(), args.encoding.into()));
    }
    if let Some(path) = &args.file {
        let bytes = std::fs::read(path).map_err(|e| {
            CliError::new(
                "invalid_params",
                format!("read payload file {} failed: {e}", path.display()),
            )
        })?;
        if bytes.len() > 512 * 1024 {
            return Err(CliError::new(
                "invalid_params",
                "payload exceeds the 512 KiB MCP/CLI limit",
            ));
        }
        return Ok((
            base64::engine::general_purpose::STANDARD.encode(bytes),
            PayloadEncoding::Base64,
        ));
    }
    Err(CliError::new(
        "invalid_params",
        "provide --message or --file",
    ))
}

fn parse_user_properties(values: &[String]) -> Result<Vec<mqttx_core::agent::AgentUserProperty>> {
    values
        .iter()
        .map(|raw| {
            let (key, value) = raw.split_once('=').ok_or_else(|| {
                CliError::new(
                    "invalid_params",
                    format!("user property {raw:?} must be key=value"),
                )
            })?;
            if key.is_empty() {
                return Err(CliError::new(
                    "invalid_params",
                    "user property key must not be empty",
                ));
            }
            Ok(mqttx_core::agent::AgentUserProperty {
                key: key.to_string(),
                value: value.to_string(),
            })
        })
        .collect()
}

pub struct SubArgs {
    pub connection: String,
    pub topic: String,
    pub qos: u8,
    pub count: Option<usize>,
    pub timeout: u64,
    pub direction: String,
    pub headless: bool,
    pub bridge: bool,
}

pub fn subscribe(storage: &Storage, args: SubArgs, json: bool) -> Result<()> {
    install_interrupt_handler();
    let cfg = bridge::resolve_connection(storage, &args.connection)?;
    let use_bridge = !args.headless && (args.bridge || storage.bridge_path().exists());
    let deadline = if args.timeout == 0 {
        None
    } else {
        Some(Instant::now() + Duration::from_secs(args.timeout))
    };
    let limit = args.count.unwrap_or(usize::MAX);

    if use_bridge {
        match bridge::open(storage) {
            Ok(mut client) => {
                verbose_log("subscribing through GUI bridge");
                let req = SubscribeRequest {
                    connection_id: cfg.id.clone(),
                    topic: args.topic.clone(),
                    qos: args.qos,
                    sub_identifier: None,
                    no_local: false,
                    retain_as_published: false,
                    retain_handling: 0,
                    timeout_ms: Some(30_000),
                };
                bridge::call(
                    &mut client,
                    "subscriptions.subscribe",
                    serde_json::to_value(&req).map_err(|e| {
                        CliError::new("internal", format!("serialize subscribe: {e}"))
                    })?,
                    Duration::from_secs(35),
                )?;
                let mut since: Option<u64> = None;
                let mut printed = 0usize;
                while printed < limit {
                    if interrupted() || deadline.is_some_and(|d| Instant::now() >= d) {
                        break;
                    }
                    let wait = WaitMessagesRequest {
                        read: ReadMessagesRequest {
                            connection_id: cfg.id.clone(),
                            since_seq: since,
                            limit: Some(100),
                            direction: Some(args.direction.clone()),
                            topic_filter: Some(args.topic.clone()),
                        },
                        timeout_ms: Some(25_000),
                    };
                    let page: MessagePage = bridge::from_value(bridge::call(
                        &mut client,
                        "messages.wait",
                        serde_json::to_value(&wait).map_err(|e| {
                            CliError::new("internal", format!("serialize wait: {e}"))
                        })?,
                        Duration::from_secs(30),
                    )?)?;
                    for msg in &page.messages {
                        print_message(msg, json)?;
                        since = Some(msg.seq);
                        printed += 1;
                        if printed >= limit {
                            break;
                        }
                    }
                    if page.messages.is_empty() && page.timed_out {
                        continue;
                    }
                }
                let _ = bridge::call(
                    &mut client,
                    "subscriptions.unsubscribe",
                    json!({ "connection_id": cfg.id, "topic": args.topic }),
                    Duration::from_secs(5),
                );
                return finish_sub(printed, interrupted(), json);
            }
            Err(err) if args.bridge => return Err(err),
            Err(err) => verbose_log(format!("bridge unavailable, using headless: {err}")),
        }
    }

    let session = HeadlessSession::new(storage.clone());
    session
        .connect(&cfg.id, Duration::from_secs(15), true)
        .map_err(CliError::from_agent)?;
    let mut since = session.last_seq(&cfg.id);
    let req = SubscribeRequest {
        connection_id: cfg.id.clone(),
        topic: args.topic.clone(),
        qos: args.qos,
        sub_identifier: None,
        no_local: false,
        retain_as_published: false,
        retain_handling: 0,
        timeout_ms: Some(30_000),
    };
    session.subscribe(&req).map_err(CliError::from_agent)?;
    let mut printed = 0usize;
    while printed < limit {
        if interrupted() || deadline.is_some_and(|d| Instant::now() >= d) {
            break;
        }
        let wait = WaitMessagesRequest {
            read: ReadMessagesRequest {
                connection_id: cfg.id.clone(),
                since_seq: since,
                limit: Some(100),
                direction: Some(args.direction.clone()),
                topic_filter: Some(args.topic.clone()),
            },
            timeout_ms: Some(25_000),
        };
        let page = session
            .wait_for_message(&wait)
            .map_err(CliError::from_agent)?;
        for msg in &page.messages {
            print_message(msg, json)?;
            since = Some(msg.seq);
            printed += 1;
            if printed >= limit {
                break;
            }
        }
    }
    finish_sub(printed, interrupted(), json)
}

fn finish_sub(printed: usize, interrupted: bool, json: bool) -> Result<()> {
    if interrupted {
        if json {
            print_json(&json!({ "interrupted": true, "messages": printed }))?;
        } else {
            eprintln!("interrupted after {printed} messages");
        }
        return Err(CliError {
            code: "interrupted".into(),
            message: String::new(),
            exit: 130,
        });
    }
    if json {
        print_json(&json!({ "messages": printed }))?;
    } else if printed > 0 {
        eprintln!("{printed} messages received");
    }
    Ok(())
}

fn print_message(msg: &AgentMessage, json: bool) -> Result<()> {
    if json {
        println!(
            "{}",
            serde_json::to_string(msg)
                .map_err(|e| CliError::new("internal", format!("serialize message: {e}")))?
        );
        return Ok(());
    }
    let ts = chrono::Local
        .timestamp_millis_opt(msg.timestamp)
        .single()
        .map(|t| t.format("%H:%M:%S%.3f").to_string())
        .unwrap_or_else(|| msg.timestamp.to_string());
    let payload = match msg.payload_encoding {
        PayloadEncoding::Utf8 => msg.payload.clone(),
        PayloadEncoding::Base64 => format!("<binary {} bytes>", msg.payload.len()),
    };
    println!("[{ts}] {}: {payload}", msg.topic);
    Ok(())
}

pub fn print_json<T: Serialize>(value: &T) -> Result<()> {
    let line = serde_json::to_string(value)
        .map_err(|e| CliError::new("internal", format!("serialize JSON: {e}")))?;
    println!("{line}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_properties_parse_key_value() {
        let props = parse_user_properties(&["a=1".into(), "b=x=y".into()]).unwrap();
        assert_eq!(props[0].key, "a");
        assert_eq!(props[0].value, "1");
        assert_eq!(props[1].value, "x=y");
        assert!(parse_user_properties(&["bad".into()]).is_err());
        assert!(parse_user_properties(&["=v".into()]).is_err());
    }

    #[test]
    fn file_payload_is_base64() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("payload.bin");
        std::fs::write(&path, [0u8, 159, 146, 150]).unwrap();
        let args = PubArgs {
            connection: "c".into(),
            topic: "t".into(),
            message: None,
            file: Some(path),
            encoding: EncodingArg::Utf8,
            qos: 0,
            retain: false,
            content_type: None,
            user_properties: vec![],
            timeout: 5,
            headless: true,
            bridge: false,
        };
        let (payload, encoding) = payload_from_args(&args).unwrap();
        assert_eq!(encoding, PayloadEncoding::Base64);
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(payload)
            .unwrap();
        assert_eq!(decoded, vec![0u8, 159, 146, 150]);
    }
}
