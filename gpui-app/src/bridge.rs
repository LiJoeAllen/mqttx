//! GUI 侧 MCP/CLI 桥接：主线程命令分发 + 引擎等待。

use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use gpui_kit::{AppContext as _, AsyncApp, Context, WeakEntity};
use mqttx_core::agent::{
    AgentError, AgentStatus, AgentSubscription, BridgeHandler, BridgeServer, CreatePresetRequest,
    MessagePage, PresetSummary, PublishRequest, ReadMessagesRequest, SubscribeRequest,
    WaitMessagesRequest, connection_summary, read_messages_from_ring, resolve_connection,
    status_name, subscription_summary,
};
use mqttx_core::model::{
    ConnectionStatus, PublishParams, PublishPreset, SubscribeOptions, Subscription,
    render_template, render_will_templates,
};
use mqttx_core::mqtt::MqttEngine;
use serde_json::{Value, json};

use crate::ui::app::MqttXApp;

type Reply<T> = mpsc::SyncSender<Result<T, AgentError>>;

/// 等待窗口确认的桥接建预设请求：preset 备妥，reply 由确认对话框两端
/// 触发（保存 → 放行 RPC，取消 → 回绝）。字段 pub(crate)：确认对话框
/// （`ui/dialogs/bridge_preset_dialog`）负责消费。
pub(crate) struct PendingPreset {
    pub(crate) preset: PublishPreset,
    pub(crate) reply: mpsc::SyncSender<Result<Value, AgentError>>,
}

impl PendingPreset {
    /// 成功路径回给 MCP 的载荷（PresetSummary 形状）。
    pub(crate) fn summary_json(&self) -> Value {
        serde_json::to_value(PresetSummary::from_preset(&self.preset)).unwrap_or(Value::Null)
    }

    /// 用户在窗口内回绝时的协议错误。
    pub(crate) fn deny_error() -> AgentError {
        AgentError::unauthorized("preset creation was denied in the MQTTX window")
    }
}

pub struct BridgeRuntime {
    _server: BridgeServer,
    _dispatcher: gpui_kit::Task<()>,
}

impl BridgeRuntime {
    /// 桥接监听端口（写入持久化日志用）。
    pub(crate) fn port(&self) -> u16 {
        self._server.port()
    }
}

pub fn start(
    weak: WeakEntity<MqttXApp>,
    bridge_path: std::path::PathBuf,
    app_version: String,
    cx: &mut Context<MqttXApp>,
) -> Result<BridgeRuntime, String> {
    let (command_tx, command_rx) = smol::channel::unbounded::<BridgeCommand>();
    let dispatcher = cx.spawn(async move |_this, cx| {
        while let Ok(command) = command_rx.recv().await {
            command.dispatch(&weak, cx);
        }
    });
    let port = Arc::new(AtomicU16::new(0));
    let handler: Arc<dyn BridgeHandler> = Arc::new(Handler {
        commands: command_tx,
        app_version: app_version.clone(),
        port: Arc::clone(&port),
    });
    let server = BridgeServer::start(bridge_path, app_version, handler)?;
    port.store(server.port(), Ordering::SeqCst);
    Ok(BridgeRuntime {
        _server: server,
        _dispatcher: dispatcher,
    })
}

struct Handler {
    commands: smol::channel::Sender<BridgeCommand>,
    app_version: String,
    port: Arc<AtomicU16>,
}

impl Handler {
    fn dispatch<T>(
        &self,
        build: impl FnOnce(Reply<T>) -> BridgeCommand,
        timeout: Duration,
    ) -> Result<T, AgentError> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.commands
            .send_blocking(build(tx))
            .map_err(|_| AgentError::internal("MQTTX bridge dispatcher is not running"))?;
        match rx.recv_timeout(timeout) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(AgentError::timeout(
                "MQTTX did not answer the bridge request in time",
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(AgentError::internal("MQTTX bridge dispatcher stopped"))
            }
        }
    }

    fn quick<T>(&self, build: impl FnOnce(Reply<T>) -> BridgeCommand) -> Result<T, AgentError> {
        self.dispatch(build, Duration::from_secs(5))
    }

    fn status(&self, id: Option<&str>) -> Result<Value, AgentError> {
        let id = id.map(str::to_string);
        self.quick(move |reply| BridgeCommand::Status { id, reply })
    }

    fn wait_status(&self, plan: ConnectPlan, timeout: Duration) -> Result<AgentStatus, AgentError> {
        match plan.engine.wait_status(&plan.id, timeout) {
            Some(snap) => Ok(AgentStatus {
                connection_id: plan.id,
                status: status_name(snap.status).to_string(),
                error: snap.error,
            }),
            None => Err(AgentError::timeout(format!(
                "connection {} did not start within {}s",
                plan.id,
                timeout.as_secs()
            ))),
        }
    }
}

impl BridgeHandler for Handler {
    fn handle(&self, method: &str, params: Value) -> Result<Value, AgentError> {
        match method {
            "app.info" => {
                let count: usize = self.quick(|reply| BridgeCommand::Info { reply })?;
                Ok(json!({
                    "backend": "gui",
                    "app_version": self.app_version,
                    "bridge_protocol": mqttx_core::agent::wire::BRIDGE_PROTOCOL_VERSION,
                    "pid": std::process::id(),
                    "port": self.port.load(Ordering::Relaxed),
                    "connection_count": count
                }))
            }
            "connections.list" => self.quick(BridgeCommand::ListConnections),
            "connections.get" => {
                let id = param_id(&params)?;
                self.quick(move |reply| BridgeCommand::GetConnection { id, reply })
            }
            "connections.status" => {
                let id = params.get("id").and_then(Value::as_str).map(str::to_string);
                self.status(id.as_deref())
            }
            "connections.connect" => {
                let id = param_id(&params)?;
                let timeout = param_timeout(&params, 15);
                let plan: ConnectPlan =
                    self.quick(move |reply| BridgeCommand::Connect { id, reply })?;
                self.wait_status(plan, timeout)
                    .map(|status| serde_json::to_value(status).unwrap_or(Value::Null))
            }
            "connections.disconnect" => {
                let id = param_id(&params)?;
                let timeout = param_timeout(&params, 10);
                let plan: ConnectPlan =
                    self.quick(move |reply| BridgeCommand::Disconnect { id, reply })?;
                match plan.engine.wait_status(&plan.id, timeout) {
                    Some(snap) => Ok(json!(AgentStatus {
                        connection_id: plan.id,
                        status: status_name(snap.status).to_string(),
                        error: snap.error,
                    })),
                    // 从未连接过：close 不产生事件，按已断开成功返回。
                    None => Ok(json!(AgentStatus {
                        connection_id: plan.id,
                        status: "disconnected".into(),
                        error: None,
                    })),
                }
            }
            "subscriptions.list" => {
                let connection_id = params
                    .get("connection_id")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                self.quick(move |reply| BridgeCommand::ListSubscriptions {
                    connection_id,
                    reply,
                })
            }
            "subscriptions.subscribe" => {
                let request: SubscribeRequest = serde_json::from_value(params).map_err(|e| {
                    AgentError::invalid_params(format!("invalid subscribe params: {e}"))
                })?;
                let plan: SubscribePlan =
                    self.quick(move |reply| BridgeCommand::Subscribe { request, reply })?;
                let rx = plan.engine.subscribe_with_options_tracked(
                    plan.sub.connection_id.clone(),
                    plan.sub.clone(),
                    plan.opts,
                );
                wait_track(rx, Duration::from_secs(30))?;
                let _: () = self.quick(move |reply| BridgeCommand::CommitSubscribe {
                    sub: plan.sub,
                    reply,
                })?;
                Ok(json!({ "subscribed": true }))
            }
            "subscriptions.unsubscribe" => {
                let connection_id = param_id(&params)?;
                let topic = param_str(&params, "topic")?;
                let plan: UnsubscribePlan =
                    self.quick(move |reply| BridgeCommand::Unsubscribe {
                        connection_id,
                        topic,
                        reply,
                    })?;
                if !plan.skip_engine {
                    wait_track(
                        plan.engine
                            .unsubscribe_tracked(plan.connection_id.clone(), plan.topic.clone()),
                        Duration::from_secs(30),
                    )?;
                }
                let connection_id = plan.connection_id;
                let topic = plan.topic;
                let _: () = self.quick(move |reply| BridgeCommand::CommitUnsubscribe {
                    connection_id,
                    topic,
                    reply,
                })?;
                Ok(json!({ "unsubscribed": true }))
            }
            "messages.publish" => {
                let request: PublishRequest = serde_json::from_value(params).map_err(|e| {
                    AgentError::invalid_params(format!("invalid publish params: {e}"))
                })?;
                let timeout = Duration::from_millis(
                    request.timeout_ms.unwrap_or(30_000).clamp(1_000, 120_000),
                );
                let plan: PublishPlan =
                    self.quick(move |reply| BridgeCommand::Publish { request, reply })?;
                wait_track(
                    plan.engine.publish_tracked(plan.connection_id, plan.params),
                    timeout,
                )?;
                Ok(json!({ "accepted": true }))
            }
            "messages.read" => {
                let request: ReadMessagesRequest = serde_json::from_value(params)
                    .map_err(|e| AgentError::invalid_params(format!("invalid read params: {e}")))?;
                self.quick(move |reply| BridgeCommand::ReadMessages { request, reply })
                    .map(|page: MessagePage| serde_json::to_value(page).unwrap_or(Value::Null))
            }
            "messages.wait" => {
                let request: WaitMessagesRequest = serde_json::from_value(params)
                    .map_err(|e| AgentError::invalid_params(format!("invalid wait params: {e}")))?;
                let timeout = Duration::from_millis(
                    request.timeout_ms.unwrap_or(30_000).clamp(1_000, 120_000),
                );
                let since = match request.read.since_seq {
                    Some(seq) => seq,
                    None => {
                        let id = request.read.connection_id.clone();
                        let last: Option<u64> =
                            self.quick(move |reply| BridgeCommand::LastSeq { id, reply })?;
                        last.unwrap_or(0)
                    }
                };
                let deadline = Instant::now() + timeout;
                loop {
                    let read = ReadMessagesRequest {
                        connection_id: request.read.connection_id.clone(),
                        since_seq: Some(since),
                        limit: request.read.limit,
                        direction: request.read.direction.clone(),
                        topic_filter: request.read.topic_filter.clone(),
                    };
                    let mut page: MessagePage =
                        self.quick(|reply| BridgeCommand::ReadMessages {
                            request: read,
                            reply,
                        })?;
                    if !page.messages.is_empty() {
                        return Ok(serde_json::to_value(page).unwrap_or(Value::Null));
                    }
                    if Instant::now() >= deadline {
                        page.timed_out = true;
                        return Ok(serde_json::to_value(page).unwrap_or(Value::Null));
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            "presets.list" => self.quick(BridgeCommand::ListPresets),
            "presets.create" => {
                // 超时先取（params 随后整体 move 进反序列化）
                let timeout = Duration::from_secs(
                    params
                        .get("timeout_seconds")
                        .and_then(Value::as_u64)
                        .unwrap_or(120)
                        .clamp(5, 300),
                );
                let request: CreatePresetRequest = serde_json::from_value(params).map_err(|e| {
                    AgentError::invalid_params(format!("invalid preset params: {e}"))
                })?;
                let (tx, rx) = mpsc::sync_channel(1);
                self.commands
                    .send_blocking(BridgeCommand::CreatePreset { request, reply: tx })
                    .map_err(|_| AgentError::internal("MQTTX bridge dispatcher is not running"))?;
                match rx.recv_timeout(timeout) {
                    Ok(result) => result,
                    Err(mpsc::RecvTimeoutError::Timeout) => Err(AgentError::timeout(
                        "preset confirmation was not answered in time; MQTTX may still show the dialog",
                    )),
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        Err(AgentError::internal("MQTTX bridge dispatcher stopped"))
                    }
                }
            }
            other => Err(AgentError::not_found(format!(
                "unknown bridge method {other}"
            ))),
        }
    }
}

fn param_id(params: &Value) -> Result<String, AgentError> {
    params
        .get("id")
        .and_then(Value::as_str)
        .or_else(|| params.get("connection_id").and_then(Value::as_str))
        .map(str::to_string)
        .ok_or_else(|| AgentError::invalid_params("missing connection id"))
}

fn param_str(params: &Value, key: &str) -> Result<String, AgentError> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| AgentError::invalid_params(format!("missing {key}")))
}

fn param_timeout(params: &Value, default_secs: u64) -> Duration {
    let secs = params
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .map(|ms| ms / 1000)
        .unwrap_or(default_secs)
        .clamp(1, 60);
    Duration::from_secs(secs)
}

fn wait_track(rx: mqttx_core::mqtt::TrackResult, timeout: Duration) -> Result<(), AgentError> {
    match rx.recv_timeout(timeout) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(message)) => Err(AgentError::broker_error(message)),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            Err(AgentError::timeout("broker acknowledgement timed out"))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(AgentError::internal("engine dropped the result channel"))
        }
    }
}

struct ConnectPlan {
    engine: Arc<MqttEngine>,
    id: String,
}

struct SubscribePlan {
    engine: Arc<MqttEngine>,
    sub: Subscription,
    opts: SubscribeOptions,
}

struct UnsubscribePlan {
    engine: Arc<MqttEngine>,
    connection_id: String,
    topic: String,
    skip_engine: bool,
}

struct PublishPlan {
    engine: Arc<MqttEngine>,
    connection_id: String,
    params: PublishParams,
}

enum BridgeCommand {
    ListConnections(Reply<Value>),
    GetConnection {
        id: String,
        reply: Reply<Value>,
    },
    Status {
        id: Option<String>,
        reply: Reply<Value>,
    },
    Connect {
        id: String,
        reply: Reply<ConnectPlan>,
    },
    Disconnect {
        id: String,
        reply: Reply<ConnectPlan>,
    },
    Subscribe {
        request: SubscribeRequest,
        reply: Reply<SubscribePlan>,
    },
    CommitSubscribe {
        sub: Subscription,
        reply: Reply<()>,
    },
    Unsubscribe {
        connection_id: String,
        topic: String,
        reply: Reply<UnsubscribePlan>,
    },
    CommitUnsubscribe {
        connection_id: String,
        topic: String,
        reply: Reply<()>,
    },
    Publish {
        request: PublishRequest,
        reply: Reply<PublishPlan>,
    },
    ReadMessages {
        request: ReadMessagesRequest,
        reply: Reply<MessagePage>,
    },
    LastSeq {
        id: String,
        reply: Reply<Option<u64>>,
    },
    Info {
        reply: Reply<usize>,
    },
    ListSubscriptions {
        connection_id: Option<String>,
        reply: Reply<Value>,
    },
    ListPresets(Reply<Value>),
    CreatePreset {
        request: CreatePresetRequest,
        reply: Reply<Value>,
    },
}

impl BridgeCommand {
    fn dispatch(self, weak: &WeakEntity<MqttXApp>, cx: &mut AsyncApp) {
        match self {
            BridgeCommand::ListConnections(reply) => send(
                reply,
                update(weak, cx, |app, _cx| {
                    let connections = app
                        .connections
                        .iter()
                        .map(connection_summary)
                        .collect::<Vec<_>>();
                    let statuses = app
                        .connections
                        .iter()
                        .map(|c| agent_status(app, &c.id))
                        .collect::<Vec<_>>();
                    Ok(json!({ "connections": connections, "statuses": statuses }))
                }),
            ),
            BridgeCommand::GetConnection { id, reply } => send(
                reply,
                update(weak, cx, move |app, _cx| {
                    let cfg = resolve_connection(&app.connections, &id)?;
                    Ok(json!({
                        "connection": connection_summary(&cfg),
                        "status": agent_status(app, &cfg.id)
                    }))
                }),
            ),
            BridgeCommand::Status { id, reply } => send(
                reply,
                update(weak, cx, move |app, _cx| {
                    let statuses = match id.as_deref() {
                        Some(selector) => {
                            let cfg = resolve_connection(&app.connections, selector)?;
                            vec![agent_status(app, &cfg.id)]
                        }
                        None => app
                            .connections
                            .iter()
                            .map(|c| agent_status(app, &c.id))
                            .collect(),
                    };
                    Ok(json!({ "statuses": statuses }))
                }),
            ),
            BridgeCommand::Connect { id, reply } => send(
                reply,
                update(weak, cx, move |app, _cx| {
                    let mut cfg = resolve_connection(&app.connections, &id)?;
                    let connection_id = cfg.id.clone();
                    // 幂等：已连接/正在连接时不重复 connect，避免踢掉 broker 会话。
                    let status = app.statuses.get(&connection_id).copied();
                    let already_active = app.engine.is_connected(&connection_id)
                        || status == Some(ConnectionStatus::Connecting)
                        || status == Some(ConnectionStatus::Connected);
                    if !already_active {
                        render_will_templates(&mut cfg, &app.variables);
                        app.engine.connect(cfg);
                    }
                    Ok(ConnectPlan {
                        engine: app.engine.clone(),
                        id: connection_id,
                    })
                }),
            ),
            BridgeCommand::Disconnect { id, reply } => send(
                reply,
                update(weak, cx, move |app, _cx| {
                    let cfg = resolve_connection(&app.connections, &id)?;
                    app.engine.close(&cfg.id, true);
                    Ok(ConnectPlan {
                        engine: app.engine.clone(),
                        id: cfg.id,
                    })
                }),
            ),
            BridgeCommand::Subscribe { request, reply } => send(
                reply,
                update(weak, cx, move |app, _cx| {
                    let cfg = resolve_connection(&app.connections, &request.connection_id)?;
                    let mut request = request;
                    request.connection_id = cfg.id;
                    let sub = request.subscription()?;
                    let opts = request.options();
                    Ok(SubscribePlan {
                        engine: app.engine.clone(),
                        sub,
                        opts,
                    })
                }),
            ),
            BridgeCommand::CommitSubscribe { sub, reply } => send(
                reply,
                update(weak, cx, move |app, _cx| {
                    if !app
                        .agent_subs
                        .iter()
                        .any(|s| s.connection_id == sub.connection_id && s.topic == sub.topic)
                    {
                        app.agent_subs.push(sub);
                    }
                    Ok(())
                }),
            ),
            BridgeCommand::Unsubscribe {
                connection_id,
                topic,
                reply,
            } => send(
                reply,
                update(weak, cx, move |app, _cx| {
                    let cfg = resolve_connection(&app.connections, &connection_id)?;
                    let saved = app
                        .subscriptions
                        .iter()
                        .any(|s| s.connection_id == cfg.id && s.topic == topic);
                    let transient = app
                        .agent_subs
                        .iter()
                        .any(|s| s.connection_id == cfg.id && s.topic == topic);
                    if !saved && !transient {
                        return Err(AgentError::not_found(format!(
                            "subscription {topic} is not active on {}",
                            cfg.id
                        )));
                    }
                    Ok(UnsubscribePlan {
                        engine: app.engine.clone(),
                        connection_id: cfg.id,
                        topic,
                        skip_engine: saved,
                    })
                }),
            ),
            BridgeCommand::CommitUnsubscribe {
                connection_id,
                topic,
                reply,
            } => send(
                reply,
                update(weak, cx, move |app, _cx| {
                    app.agent_subs
                        .retain(|s| !(s.connection_id == connection_id && s.topic == topic));
                    Ok(())
                }),
            ),
            BridgeCommand::Publish { request, reply } => send(
                reply,
                update(weak, cx, move |app, _cx| {
                    let cfg = resolve_connection(&app.connections, &request.connection_id)?;
                    let mut params = request.into_params()?;
                    if params.raw_bytes.is_none() {
                        params.payload = render_template(&params.payload, &app.variables);
                    }
                    params.topic = render_template(&params.topic, &app.variables);
                    params.content_type = params
                        .content_type
                        .as_ref()
                        .map(|v| render_template(v, &app.variables));
                    params.response_topic = params
                        .response_topic
                        .as_ref()
                        .map(|v| render_template(v, &app.variables));
                    params.correlation_data = params
                        .correlation_data
                        .as_ref()
                        .map(|v| render_template(v, &app.variables));
                    params.user_properties = params
                        .user_properties
                        .iter()
                        .map(|(k, v)| {
                            (
                                render_template(k, &app.variables),
                                render_template(v, &app.variables),
                            )
                        })
                        .collect();
                    Ok(PublishPlan {
                        engine: app.engine.clone(),
                        connection_id: cfg.id,
                        params,
                    })
                }),
            ),
            BridgeCommand::ReadMessages { request, reply } => send(
                reply,
                update(weak, cx, move |app, _cx| {
                    let cfg = resolve_connection(&app.connections, &request.connection_id)?;
                    let mut request = request;
                    request.connection_id = cfg.id.clone();
                    let Some(ring) = app.messages.get(cfg.id.as_str()) else {
                        return Ok(MessagePage {
                            messages: Vec::new(),
                            first_seq: None,
                            last_seq: None,
                            timed_out: false,
                        });
                    };
                    read_messages_from_ring(ring, &request)
                }),
            ),
            BridgeCommand::LastSeq { id, reply } => send(
                reply,
                update(weak, cx, move |app, _cx| {
                    let cfg = resolve_connection(&app.connections, &id)?;
                    Ok(app
                        .messages
                        .get(cfg.id.as_str())
                        .and_then(|ring| ring.last_seq()))
                }),
            ),
            BridgeCommand::Info { reply } => send(
                reply,
                update(weak, cx, |app, _cx| Ok(app.connections.len())),
            ),
            BridgeCommand::ListSubscriptions {
                connection_id,
                reply,
            } => send(
                reply,
                update(weak, cx, move |app, _cx| {
                    let filter = match connection_id.as_deref() {
                        Some(selector) => Some(resolve_connection(&app.connections, selector)?.id),
                        None => None,
                    };
                    let mut out: Vec<AgentSubscription> = app
                        .subscriptions
                        .iter()
                        .filter(|s| filter.as_ref().is_none_or(|id| &s.connection_id == id))
                        .map(|s| subscription_summary(s, true))
                        .collect();
                    for sub in &app.agent_subs {
                        if filter.as_ref().is_some_and(|id| &sub.connection_id != id) {
                            continue;
                        }
                        if out
                            .iter()
                            .any(|s| s.connection_id == sub.connection_id && s.topic == sub.topic)
                        {
                            continue;
                        }
                        out.push(subscription_summary(sub, false));
                    }
                    Ok(json!({ "subscriptions": out }))
                }),
            ),
            BridgeCommand::ListPresets(reply) => send(
                reply,
                update(weak, cx, |app, _cx| {
                    Ok(json!({
                        "presets": app
                            .presets
                            .iter()
                            .map(PresetSummary::from_preset)
                            .collect::<Vec<_>>()
                    }))
                }),
            ),
            BridgeCommand::CreatePreset { request, reply } => {
                // 两道门：先在 app 上下文校验设置开关与暂存位（失败直送错误），
                // 通过后暂存 pending 并用主窗口句柄弹确认框——reply 随 pending
                // 暂存，由对话框两端触发，这里不 send。
                let weak = weak.clone();
                let mut reply_slot = Some(reply);
                let outcome = weak.update(cx, move |app, cx| {
                    let staged: Result<gpui_kit::AnyWindowHandle, AgentError> = (|| {
                        if !app.settings.allow_cli_preset_management {
                            return Err(AgentError::unauthorized(
                                "preset management from CLI/MCP is disabled in MQTTX settings",
                            ));
                        }
                        if app.pending_preset.is_some() {
                            return Err(AgentError::internal(
                                "another preset confirmation is already pending in the MQTTX window",
                            ));
                        }
                        let preset = request.into_preset()?;
                        let Some(reply) = reply_slot.take() else {
                            return Err(AgentError::internal(
                                "bridge preset reply already consumed",
                            ));
                        };
                        app.pending_preset = Some(PendingPreset { preset, reply });
                        cx.notify();
                        Ok(app.window_handle)
                    })();
                    (staged, reply_slot)
                });
                let (staged, mut reply_slot) = match outcome {
                    Ok(pair) => pair,
                    // app 已不可用：链路本身在消亡，交给 handler 线程的超时兜底
                    Err(_) => return,
                };
                match staged {
                    Ok(handle) => {
                        let _ = cx.update_window(handle, |_view, window, cx| {
                            crate::ui::dialogs::bridge_preset_dialog::open_confirm(
                                &weak, window, cx,
                            );
                        });
                    }
                    Err(e) => {
                        if let Some(reply) = reply_slot.take() {
                            let _ = reply.send(Err(e));
                        }
                    }
                }
            }
        }
    }
}

fn agent_status(app: &MqttXApp, id: &str) -> AgentStatus {
    let status = app
        .statuses
        .get(id)
        .copied()
        .unwrap_or(ConnectionStatus::Disconnected);
    AgentStatus {
        connection_id: id.to_string(),
        status: status_name(status).to_string(),
        error: app.errors.get(id).cloned(),
    }
}

fn update<T>(
    weak: &WeakEntity<MqttXApp>,
    cx: &mut AsyncApp,
    f: impl FnOnce(&mut MqttXApp, &mut Context<MqttXApp>) -> Result<T, AgentError>,
) -> Result<T, AgentError> {
    match weak.update(cx, f) {
        Ok(result) => result,
        Err(_) => Err(AgentError::internal("MQTTX app is not available")),
    }
}

fn send<T>(reply: Reply<T>, result: Result<T, AgentError>) {
    let _ = reply.send(result);
}
