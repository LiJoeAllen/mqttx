//! MQTT 引擎：在独立 tokio runtime 上管理多个连接的生命周期，
//! 通过 smol 无界通道把状态/消息/日志事件送回 GPUI 线程。
//!
//! - [`tls`] TLS/rustls 配置与跳过校验
//! - [`v5`] MQTT 5.0 客户端构建与事件循环
//! - [`v4`] MQTT 3.1.1 客户端构建与事件循环
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use rumqttc::mqttbytes::v5::PublishProperties as V5PublishProperties;
use rumqttc::{
    AsyncClient as V5AsyncClient, EventLoop as V5EventLoop, PublishOptions as V5PublishOptions,
    RetainForwardRule, SubscribeFilterInput, SubscribeProperties as V5SubscribeProperties,
};
use rumqttc_v4 as rv4;
use tokio::sync::watch;

use crate::i18n;
use crate::model::{
    ConnectionConfig, ConnectionStatus, LogEntry, LogLevel, MqttRecord, PublishParams,
    SubscribeOptions, Subscription,
}; // ─── 引擎事件 ────────────────────────────────────────────────────────────────

mod tls;
mod v4;
mod v5;

use tls::*;
use v4::*;
use v5::*;

pub enum EngineEvent {
    /// 连接状态变化
    Status {
        connection_id: String,
        status: ConnectionStatus,
        error: Option<String>,
        reason_code: Option<u8>,
        session_present: Option<bool>,
    },
    /// 收到消息
    Message(MqttRecord),
    /// 一条本地发出的消息（已成功交给客户端）。payload 为实际发送的字节。
    /// 属性与接收记录对齐，本地发送记录可完整回显。
    Published {
        connection_id: String,
        topic: String,
        payload: Vec<u8>,
        qos: u8,
        retain: bool,
        content_type: Option<String>,
        user_properties: Vec<(String, String)>,
        response_topic: Option<String>,
        correlation_data: Option<String>,
        message_expiry_interval: Option<u32>,
    },
    /// 订阅请求结果（tracked，等待 SUBACK）
    SubscribeResult {
        connection_id: String,
        topic: String,
        qos: u8,
        ok: bool,
        error: Option<String>,
    },
    /// 日志
    Log(LogEntry),
}

pub type EventSender = smol::channel::Sender<EngineEvent>;

/// 操作结果接收端：CLI / 桥接线程用 `recv_timeout` 等待 broker 回执。
pub type TrackResult = std::sync::mpsc::Receiver<Result<(), String>>;

/// 连接状态快照（含最近一次错误原文，供 CLI / MCP 展示）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusSnapshot {
    pub status: ConnectionStatus,
    pub error: Option<String>,
}

// ─── 句柄 ────────────────────────────────────────────────────────────────────

enum ClientKind {
    V5(V5AsyncClient),
    V4(rv4::AsyncClient),
}

struct ConnHandle {
    /// `None` 表示仍在建立中（占位）。建连完成后由 connect 的任务升级为 Some。
    client: Option<ClientKind>,
    cancel_tx: watch::Sender<bool>,
    connected: Arc<AtomicBool>,
    /// 连接代数：同一 id 的第几次 connect。事件循环退出清理时只在
    /// map 中仍是自己这一代时才移除，避免误删重连后的新句柄。
    generation: u64,
}

pub struct MqttEngine {
    /// CLI 退出时可显式 shutdown；GUI 进程存活期间保持 Some。
    runtime: Mutex<Option<tokio::runtime::Runtime>>,
    conns: Mutex<HashMap<String, ConnHandle>>,
    /// 下一次 connect 使用的代数
    next_generation: AtomicU64,
    /// 主题/连接 ID 驻留缓存：同一连接内主题高度重复，驻留让消息记录共享字符串
    topics: Mutex<HashMap<String, Arc<str>>>,
    tx: EventSender,
    seq: Arc<AtomicU64>,
    /// 因 UI 队列满而被丢弃的高频事件数（消息/日志），仅在丢弃时递增
    dropped: AtomicU64,
    /// 各连接最近一次状态（由 [`MqttEngine::emit`] 集中更新，CLI / 桥接查询）
    statuses: Mutex<HashMap<String, StatusSnapshot>>,
    status_cv: Condvar,
    /// 订阅/退订操作串行门：同一时刻只向 broker 发送一个订阅变更，避免
    /// “停用后立刻启用”两个并发任务乱序落地，UI 眼标与真实订阅状态不一致
    sub_gate: Arc<tokio::sync::Mutex<()>>,
    /// 每个 (连接, 主题) 最新一次订阅操作的序号：被更新操作覆盖的旧任务直接跳过
    sub_epochs: Mutex<HashMap<(String, String), u64>>,
    next_sub_epoch: AtomicU64,
}

fn now_ms() -> i64 {
    chrono::Local::now().timestamp_millis()
}

/// 把引擎/底层错误串归类为「可操作提示」的 i18n key（`err.*`）。
///
/// UI 展示与失败 toast 用归类文案引导用户排查；原始错误串仍完整保留在
/// 日志面板与 tooltip 里供定位问题。未命中返回 `None`，调用方回退原文。
///
/// 匹配对象包括三类原始串：
/// - rumqttc `ConnectionError` 的 Display（"I/O: …"、"TLS: …"、"Connection
///   timeout"、"Connection refused, return code: `Xxx`" 等）；
/// - 底层 io::Error 文本（Windows/Unix 的 os error 数字与系统描述）；
/// - CONNACK 拒绝码的 Debug 串（`BadUserNamePassword` 等，见 v4/v5 事件循环）。
pub fn error_hint(raw: &str) -> Option<&'static str> {
    let s = raw.to_lowercase();
    let has = |needle: &str| s.contains(needle);
    // 顺序即优先级：CONNACK 拒绝码串同样含 "refused"（ConnectionRefused
    // 的 Display 前缀），必须先按更具体的鉴权/限流类归因
    if has("badusernamepassword")
        || has("notauthorized")
        || has("badauthenticationmethod")
        || has("auth processing")
        || has("banned")
    {
        return Some("err.auth");
    }
    if has("badclientid") || has("clientidentifiernotvalid") {
        return Some("err.client_id");
    }
    if has("serverbusy") || has("connectionrateexceeded") {
        return Some("err.busy");
    }
    if has("serviceunavailable")
        || has("serverunavailable")
        || has("useanotherserver")
        || has("servermoved")
    {
        return Some("err.unavailable");
    }
    if has("packettoolarge") {
        return Some("err.packet_too_large");
    }
    if has("refusedprotocolversion")
        || has("unsupportedprotocolversion")
        || has("malformedpacket")
        || has("protocolerror")
        || has("payloadformatinvalid")
        || has("notconnack")
        || has("expected connack")
        || has("brokertransportmismatch")
    {
        return Some("err.protocol");
    }
    // TLS：rumqttc 前缀、rustls/ring 串与本工程 tls.rs 的 init 失败文案
    if has("tls") || has("ssl") || has("certificate") || has("handshake") {
        return Some("err.tls");
    }
    // DNS 解析失败（Unix getaddrinfo 与 Windows WSAHOST_NOT_FOUND）
    if has("no such host")
        || has("getaddrinfo")
        || has("name or service not known")
        || has("nodename nor servname")
        || has("temporary failure in name resolution")
        || has("failed to lookup")
        || has("os error 11001")
        || has("os error 11003")
    {
        return Some("err.dns");
    }
    if has("refused") || has("os error 111") || has("os error 10061") {
        return Some("err.refused");
    }
    if has("timed out") || has("timeout") || has("os error 10060") {
        return Some("err.timeout");
    }
    if has("unreachable") || has("os error 10051") || has("os error 10065") || has("os error 113") {
        return Some("err.unreachable");
    }
    None
}

impl MqttEngine {
    pub fn new(tx: EventSender) -> Arc<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("mqtt-engine")
            .build()
            .expect("创建 tokio runtime 失败");
        Arc::new(Self {
            runtime: Mutex::new(Some(runtime)),
            conns: Mutex::new(HashMap::new()),
            next_generation: AtomicU64::new(1),
            topics: Mutex::new(HashMap::new()),
            tx,
            seq: Arc::new(AtomicU64::new(1)),
            dropped: AtomicU64::new(0),
            statuses: Mutex::new(HashMap::new()),
            status_cv: Condvar::new(),
            sub_gate: Arc::new(tokio::sync::Mutex::new(())),
            sub_epochs: Mutex::new(HashMap::new()),
            next_sub_epoch: AtomicU64::new(1),
        })
    }

    /// 登记一次订阅/退订操作并返回其序号；同 (连接, 主题) 的较新操作会覆盖旧序号。
    fn register_sub_op(&self, connection_id: &str, topic: &str) -> u64 {
        let epoch = self.next_sub_epoch.fetch_add(1, Ordering::Relaxed) + 1;
        if let Ok(mut map) = self.sub_epochs.lock() {
            map.insert((connection_id.to_string(), topic.to_string()), epoch);
        }
        epoch
    }

    /// 该操作序号是否仍是同 (连接, 主题) 的最新请求。
    fn is_latest_sub_op(&self, connection_id: &str, topic: &str, epoch: u64) -> bool {
        self.sub_epochs.lock().ok().and_then(|map| {
            map.get(&(connection_id.to_string(), topic.to_string()))
                .copied()
        }) == Some(epoch)
    }

    /// 当前连接状态；未知连接返回 `None`。
    pub fn status(&self, id: &str) -> Option<StatusSnapshot> {
        self.statuses.lock().unwrap().get(id).cloned()
    }

    /// 等待连接进入非 `Connecting` 状态（Connected / Error / Disconnected）。
    /// 超时返回当时快照；连接从未出现则返回 `None`。
    pub fn wait_status(&self, id: &str, timeout: Duration) -> Option<StatusSnapshot> {
        let deadline = Instant::now() + timeout;
        let mut map = self.statuses.lock().unwrap();
        loop {
            if let Some(snap) = map.get(id)
                && snap.status != ConnectionStatus::Connecting
            {
                return Some(snap.clone());
            }
            let now = Instant::now();
            if now >= deadline {
                return map.get(id).cloned();
            }
            let (guard, _) = self.status_cv.wait_timeout(map, deadline - now).unwrap();
            map = guard;
        }
    }

    /// 关闭全部连接（CLI 无头会话退出时使用）。
    pub fn close_all(&self) {
        let ids: Vec<String> = self.conns.lock().unwrap().keys().cloned().collect();
        for id in ids {
            self.close(&id, true);
        }
    }

    fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::Relaxed)
    }

    /// 在引擎 runtime 上调度任务；runtime 已 shutdown 时静默丢弃。
    fn spawn<F>(&self, future: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let rt = self.runtime.lock().unwrap();
        if let Some(rt) = rt.as_ref() {
            rt.spawn(future);
        }
    }

    /// 事件循环需要的 runtime handle（仅在 runtime 存活期间调用）。
    pub(crate) fn runtime_handle(&self) -> tokio::runtime::Handle {
        self.runtime
            .lock()
            .unwrap()
            .as_ref()
            .expect("engine runtime is shut down")
            .handle()
            .clone()
    }

    /// 显式关闭 runtime。CLI 无头会话在退出前调用，避免 runtime 被
    /// 异步任务在 worker 线程里 drop（tokio 会 panic）。
    pub fn shutdown(&self) {
        let runtime = self.runtime.lock().unwrap().take();
        if let Some(runtime) = runtime {
            runtime.shutdown_timeout(Duration::from_millis(500));
        }
    }

    /// 投递事件到 UI 线程。
    ///
    /// 通道是**有界**的（容量由 UI 侧创建时决定）。UI 处理不过来时：
    /// - 高频事件（收到的消息、日志）直接丢弃并累计计数——它们本身就受消息环形缓冲
    ///   与日志上限约束，丢掉最多是"少看几条"，但内存有了上界；
    /// - 低频且影响正确性的事件（状态变化、订阅结果、发布回执）改为异步补投，
    ///   既不阻塞引擎事件循环，也不会丢。
    ///
    /// 修复前用的是无界通道：到达速率持续超过消费速率时队列无界增长，单条消息最长
    /// 可携带 128KB payload，内存没有上界。
    fn emit(&self, event: EngineEvent) {
        // 状态变化先落到引擎侧快照再投递 UI：CLI / 桥接线程等待状态时
        // 不依赖 UI 是否及时消费事件。
        if let EngineEvent::Status {
            connection_id,
            status,
            error,
            ..
        } = &event
        {
            self.statuses.lock().unwrap().insert(
                connection_id.clone(),
                StatusSnapshot {
                    status: *status,
                    error: error.clone(),
                },
            );
            self.status_cv.notify_all();
        }
        let droppable = matches!(event, EngineEvent::Message(_) | EngineEvent::Log(_));
        match self.tx.try_send(event) {
            Ok(()) => {}
            Err(smol::channel::TrySendError::Full(ev)) => {
                if droppable {
                    let dropped = self.dropped.fetch_add(1, Ordering::Relaxed) + 1;
                    // 每丢弃 1000 条提示一次，避免用户误以为"消息不来了"
                    if dropped.is_multiple_of(1000) {
                        let _ = self.tx.try_send(EngineEvent::Log(LogEntry {
                            timestamp: now_ms(),
                            connection_id: String::new(),
                            level: LogLevel::Warn,
                            event: "events_dropped".into(),
                            message: i18n::tf("engine.events_dropped", &[("n", &dropped)]),
                            details: None,
                        }));
                    }
                } else {
                    let tx = self.tx.clone();
                    self.spawn(async move {
                        let _ = tx.send(ev).await;
                    });
                }
            }
            Err(smol::channel::TrySendError::Closed(_)) => {}
        }
    }

    fn log(
        &self,
        conn_id: &str,
        level: LogLevel,
        event: &str,
        message: String,
        details: Option<String>,
    ) {
        self.emit(EngineEvent::Log(LogEntry {
            timestamp: now_ms(),
            connection_id: conn_id.to_string(),
            level,
            event: event.to_string(),
            message,
            details,
        }));
    }

    pub fn is_connected(&self, id: &str) -> bool {
        let Ok(map) = self.conns.lock() else {
            return false;
        };
        map.get(id)
            .map(|h| h.connected.load(Ordering::SeqCst))
            .unwrap_or(false)
    }

    // ── 连接 ──────────────────────────────────────────────────────────────

    pub fn connect(self: &Arc<Self>, cfg: ConnectionConfig) {
        // 关闭同名旧连接
        self.close(&cfg.id, false);

        let id = cfg.id.clone();
        let generation = self.next_generation.fetch_add(1, Ordering::Relaxed) + 1;
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let connected = Arc::new(AtomicBool::new(false));
        // 同步占位（client=None）：建连期间 close() 也能取消本次连接，
        // 且 is_connected() 在建连完成前保持 false。
        self.conns.lock().unwrap().insert(
            id.clone(),
            ConnHandle {
                client: None,
                cancel_tx,
                connected: connected.clone(),
                generation,
            },
        );

        self.emit(EngineEvent::Status {
            connection_id: id.clone(),
            status: ConnectionStatus::Connecting,
            error: None,
            reason_code: None,
            session_present: None,
        });
        self.log(
            &id,
            LogLevel::Info,
            "connect",
            i18n::tf(
                "engine.connecting",
                &[
                    ("host", &cfg.host),
                    ("port", &cfg.port),
                    ("protocol", &cfg.protocol.label()),
                    ("transport", &cfg.transport.label()),
                ],
            ),
            None,
        );

        let engine = Arc::clone(self);
        self.spawn(async move {
            let auto_reconnect = cfg.auto_reconnect;
            let max_reconnect_times = cfg.max_reconnect_times;
            // build 含证书/CA 文件读取等阻塞 IO，放 spawn_blocking，
            // 避免慢盘上卡住 2 线程 runtime 里其他连接的调度
            let build = tokio::task::spawn_blocking(move || {
                if cfg.protocol.is_v5() {
                    build_v5(&cfg).map(|(client, el)| {
                        (ClientKind::V5(client), EventLoopKind::V5(Box::new(el)))
                    })
                } else {
                    build_v4(&cfg).map(|(client, el)| {
                        (ClientKind::V4(client), EventLoopKind::V4(Box::new(el)))
                    })
                }
            })
            .await;

            let build_error = |engine: &Arc<MqttEngine>, id: &str, generation: u64, e: String| {
                engine.remove_handle_if(id, generation);
                engine.emit(EngineEvent::Status {
                    connection_id: id.to_string(),
                    status: ConnectionStatus::Error,
                    error: Some(e.clone()),
                    reason_code: None,
                    session_present: None,
                });
                engine.log(
                    id,
                    LogLevel::Error,
                    "connect_error",
                    i18n::tf("engine.connect_failed", &[("e", &e)]),
                    None,
                );
            };
            let (client, eventloop) = match build {
                Ok(Ok(pair)) => pair,
                Ok(Err(e)) => {
                    build_error(&engine, &id, generation, e);
                    return;
                }
                Err(j) => {
                    build_error(
                        &engine,
                        &id,
                        generation,
                        i18n::tf("engine.internal_task_failed", &[("e", &j)]),
                    );
                    return;
                }
            };

            // 建连期间该连接可能已被 close 或更新的 connect 顶掉：
            // 仅当占位句柄仍是本代时才升级为可用客户端，否则丢弃本次建连。
            {
                let mut map = match engine.conns.lock() {
                    Ok(m) => m,
                    Err(_) => return,
                };
                match map.get_mut(&id) {
                    Some(h) if h.generation == generation => h.client = Some(client),
                    _ => return,
                }
            }

            match eventloop {
                EventLoopKind::V5(el) => {
                    spawn_v5_loop(
                        engine.clone(),
                        id,
                        *el,
                        cancel_rx,
                        connected,
                        generation,
                        auto_reconnect,
                        max_reconnect_times,
                    );
                }
                EventLoopKind::V4(el) => {
                    spawn_v4_loop(
                        engine.clone(),
                        id,
                        *el,
                        cancel_rx,
                        connected,
                        generation,
                        auto_reconnect,
                        max_reconnect_times,
                    );
                }
            }
        });
    }

    /// 主动断开。`notify` 为 true 时发出 Disconnected 状态（用户操作）。
    pub fn close(&self, id: &str, user_initiated: bool) {
        let handle = self.conns.lock().unwrap().remove(id);
        if let Ok(mut map) = self.sub_epochs.lock() {
            map.retain(|(conn, _), _| conn != id);
        }
        if let Some(h) = handle {
            let _ = h.cancel_tx.send(true);
            let connected = h.connected.clone();
            // 发送 MQTT DISCONNECT 报文后丢弃客户端（建连未完成时无需发送）
            self.spawn(async move {
                match h.client {
                    Some(ClientKind::V5(c)) => {
                        let _ = c.disconnect().await;
                    }
                    Some(ClientKind::V4(c)) => {
                        let _ = c.disconnect().await;
                    }
                    None => {}
                }
                connected.store(false, Ordering::SeqCst);
            });
            if user_initiated {
                self.log(
                    id,
                    LogLevel::Info,
                    "disconnect",
                    i18n::t("engine.user_disconnect").into(),
                    None,
                );
                self.emit(EngineEvent::Status {
                    connection_id: id.to_string(),
                    status: ConnectionStatus::Disconnected,
                    error: None,
                    reason_code: None,
                    session_present: None,
                });
            }
        }
    }

    // ── 发布 ──────────────────────────────────────────────────────────────

    pub fn publish(self: &Arc<Self>, connection_id: String, params: PublishParams) {
        let engine = Arc::clone(self);
        self.spawn(async move {
            let _ = engine.publish_inner(connection_id, params, false).await;
        });
    }

    /// 发布并等待 broker 回执（QoS 0 为写盘完成，QoS 1/2 为 PUBACK/PUBCOMP）。
    pub fn publish_tracked(
        self: &Arc<Self>,
        connection_id: String,
        params: PublishParams,
    ) -> TrackResult {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let engine = Arc::clone(self);
        self.spawn(async move {
            let _ = tx.send(engine.publish_inner(connection_id, params, true).await);
        });
        rx
    }

    async fn publish_inner(
        self: Arc<Self>,
        connection_id: String,
        params: PublishParams,
        tracked: bool,
    ) -> Result<(), String> {
        let Some(client) = self.client_of(&connection_id) else {
            self.log(
                &connection_id,
                LogLevel::Error,
                "publish_error",
                i18n::t("engine.publish_no_connection").into(),
                None,
            );
            return Err("connection not found".into());
        };
        let payload = params
            .raw_bytes
            .clone()
            .unwrap_or_else(|| params.payload.as_bytes().to_vec());
        // 实际发送的字节留给 Published 事件（记录需要真实内容）
        let sent_payload = payload.clone();
        // v5 与 v4 两个 crate 各自定义 ClientError，统一归一化为 String。
        let result: Result<(), String> = match &client {
            ClientKind::V5(client) => {
                let props = V5PublishProperties {
                    user_properties: params.user_properties.clone(),
                    content_type: params.content_type.clone(),
                    message_expiry_interval: params.message_expiry_interval,
                    response_topic: params.response_topic.clone(),
                    correlation_data: params
                        .correlation_data
                        .clone()
                        .map(|s| s.into_bytes().into()),
                    ..Default::default()
                };
                let options = V5PublishOptions::new(v5_qos(params.qos))
                    .retain(params.retain)
                    .properties(props);
                if tracked {
                    match client
                        .publish_tracked(params.topic.clone(), payload, options)
                        .await
                    {
                        Ok(notice) => notice
                            .wait_completion_async()
                            .await
                            .map_err(|e| e.to_string()),
                        Err(e) => Err(e.to_string()),
                    }
                } else {
                    client
                        .publish(params.topic.clone(), payload, options)
                        .await
                        .map_err(|e| e.to_string())
                }
            }
            ClientKind::V4(client) => {
                let options = rv4::PublishOptions::new(v4_qos(params.qos)).retain(params.retain);
                if tracked {
                    match client
                        .publish_tracked(params.topic.clone(), payload, options)
                        .await
                    {
                        Ok(notice) => notice
                            .wait_completion_async()
                            .await
                            .map_err(|e| e.to_string()),
                        Err(e) => Err(e.to_string()),
                    }
                } else {
                    client
                        .publish(params.topic.clone(), payload, options)
                        .await
                        .map_err(|e| e.to_string())
                }
            }
        };
        match &result {
            Ok(()) => {
                self.log(
                    &connection_id,
                    LogLevel::Info,
                    "publish_sent",
                    i18n::tf(
                        "engine.publish_sent",
                        &[
                            ("topic", &params.topic),
                            ("qos", &params.qos),
                            ("retain", &params.retain),
                        ],
                    ),
                    None,
                );
                self.emit(EngineEvent::Published {
                    connection_id,
                    topic: params.topic,
                    payload: sent_payload,
                    qos: params.qos,
                    retain: params.retain,
                    content_type: params.content_type,
                    user_properties: params.user_properties,
                    response_topic: params.response_topic,
                    correlation_data: params.correlation_data,
                    message_expiry_interval: params.message_expiry_interval,
                });
            }
            Err(e) => {
                self.log(
                    &connection_id,
                    LogLevel::Error,
                    "publish_error",
                    i18n::tf("engine.publish_failed", &[("e", e)]),
                    None,
                );
            }
        }
        result
    }

    // ── 订阅 / 取消订阅 ─────────────────────────────────────────────────────

    /// 旧签名薄封装：不携带 v5 订阅选项（连接视图等现有调用点继续可用）。
    pub fn subscribe(self: &Arc<Self>, connection_id: String, sub: Subscription) {
        self.subscribe_with_options(connection_id, sub, SubscribeOptions::default());
    }

    /// 带 MQTT 5 订阅选项的订阅（sub_identifier / NL / RAP / Retain Handling）；
    /// v4 连接会忽略这些选项。
    pub fn subscribe_with_options(
        self: &Arc<Self>,
        connection_id: String,
        sub: Subscription,
        opts: SubscribeOptions,
    ) {
        let engine = Arc::clone(self);
        let epoch = self.register_sub_op(&connection_id, &sub.topic);
        let gate = Arc::clone(&self.sub_gate);
        self.spawn(async move {
            let _gate = gate.lock().await;
            if !engine.is_latest_sub_op(&connection_id, &sub.topic, epoch) {
                return;
            }
            let _ = engine
                .subscribe_with_options_inner(connection_id, sub, opts, None, epoch)
                .await;
        });
    }

    /// 订阅并等待 SUBACK；接收端得到 broker 原文错误，UI 事件仍用本地化文案。
    pub fn subscribe_with_options_tracked(
        self: &Arc<Self>,
        connection_id: String,
        sub: Subscription,
        opts: SubscribeOptions,
    ) -> TrackResult {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let engine = Arc::clone(self);
        let epoch = self.register_sub_op(&connection_id, &sub.topic);
        let gate = Arc::clone(&self.sub_gate);
        self.spawn(async move {
            let _gate = gate.lock().await;
            if !engine.is_latest_sub_op(&connection_id, &sub.topic, epoch) {
                let _ = tx.send(Err("superseded by a newer subscription operation".into()));
                return;
            }
            let _ = engine
                .subscribe_with_options_inner(connection_id, sub, opts, Some(tx), epoch)
                .await;
        });
        rx
    }

    async fn subscribe_with_options_inner(
        self: Arc<Self>,
        connection_id: String,
        sub: Subscription,
        opts: SubscribeOptions,
        result_tx: Option<std::sync::mpsc::SyncSender<Result<(), String>>>,
        epoch: u64,
    ) -> Result<(), String> {
        let Some(client) = self.client_of(&connection_id) else {
            let ui_error = i18n::t("engine.connection_not_found").to_string();
            if let Some(tx) = result_tx {
                let _ = tx.send(Err("connection not found".into()));
            }
            if self.is_latest_sub_op(&connection_id, &sub.topic, epoch) {
                self.emit(EngineEvent::SubscribeResult {
                    connection_id,
                    topic: sub.topic,
                    qos: sub.qos,
                    ok: false,
                    error: Some(ui_error.clone()),
                });
            }
            return Err(ui_error);
        };
        self.log(
            &connection_id,
            LogLevel::Info,
            "subscribe",
            i18n::tf(
                "engine.subscribe_topic",
                &[("topic", &sub.topic), ("qos", &sub.qos)],
            ),
            None,
        );
        // 原始错误与 UI 错误分开：CLI / MCP 需要稳定的英文原文，
        // 界面事件继续使用本地化提示。
        let result: Result<(), (String, String)> = match &client {
            ClientKind::V5(client) => {
                // NL/RAP/Retain Handling 是「按主题过滤器」的订阅选项，
                // 订阅标识符则在订阅报文属性里，分别写入两处。
                let filter = SubscribeFilterInput::new(sub.topic.clone(), v5_qos(sub.qos))
                    .no_local(opts.no_local)
                    .preserve_retain(opts.retain_as_published)
                    .retain_forward_rule(match opts.retain_handling {
                        1 => RetainForwardRule::OnNewSubscribe,
                        2 => RetainForwardRule::Never,
                        _ => RetainForwardRule::OnEverySubscribe,
                    });
                let properties = V5SubscribeProperties {
                    // 0 不是合法的订阅标识符，按未设置处理
                    id: opts.sub_identifier.filter(|v| *v > 0).map(|v| v as usize),
                    user_properties: Vec::new(),
                };
                match client
                    .subscribe_many_with_properties_tracked(std::iter::once(filter), properties)
                    .await
                {
                    Ok(notice) => notice.wait_completion_async().await.map_err(|e| {
                        (
                            e.to_string(),
                            i18n::tf("engine.subscribe_rejected", &[("e", &e)]),
                        )
                    }),
                    Err(e) => Err((
                        e.to_string(),
                        i18n::tf("engine.subscribe_request_failed", &[("e", &e)]),
                    )),
                }
            }
            ClientKind::V4(client) => {
                match client
                    .subscribe_tracked(sub.topic.clone(), v4_qos(sub.qos))
                    .await
                {
                    Ok(notice) => notice.wait_completion_async().await.map_err(|e| {
                        (
                            e.to_string(),
                            i18n::tf("engine.subscribe_rejected", &[("e", &e)]),
                        )
                    }),
                    Err(e) => Err((
                        e.to_string(),
                        i18n::tf("engine.subscribe_request_failed", &[("e", &e)]),
                    )),
                }
            }
        };
        let (ok, receiver_error, ui_error) = match result {
            Ok(()) => (true, Ok(()), None),
            Err((raw, ui)) => {
                self.log(
                    &connection_id,
                    LogLevel::Error,
                    "subscribe_error",
                    ui.clone(),
                    None,
                );
                (false, Err(raw), Some(ui))
            }
        };
        if let Some(tx) = result_tx {
            let _ = tx.send(receiver_error.clone());
        }
        // 已被更新操作覆盖（例如快速点两次小眼睛）：旧结果不再回传 UI，
        // 避免过期失败把刚恢复的订阅从列表里删掉
        if self.is_latest_sub_op(&connection_id, &sub.topic, epoch) {
            self.emit(EngineEvent::SubscribeResult {
                connection_id,
                topic: sub.topic,
                qos: sub.qos,
                ok,
                error: ui_error,
            });
        }
        receiver_error
    }

    pub fn unsubscribe(self: &Arc<Self>, connection_id: String, topic: String) {
        let engine = Arc::clone(self);
        let epoch = self.register_sub_op(&connection_id, &topic);
        let gate = Arc::clone(&self.sub_gate);
        self.spawn(async move {
            let _gate = gate.lock().await;
            if !engine.is_latest_sub_op(&connection_id, &topic, epoch) {
                return;
            }
            let _ = engine
                .unsubscribe_inner(connection_id, topic, false, epoch)
                .await;
        });
    }

    /// 取消订阅并等待 UNSUBACK。
    pub fn unsubscribe_tracked(
        self: &Arc<Self>,
        connection_id: String,
        topic: String,
    ) -> TrackResult {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let engine = Arc::clone(self);
        let epoch = self.register_sub_op(&connection_id, &topic);
        let gate = Arc::clone(&self.sub_gate);
        self.spawn(async move {
            let _gate = gate.lock().await;
            if !engine.is_latest_sub_op(&connection_id, &topic, epoch) {
                let _ = tx.send(Err("superseded by a newer subscription operation".into()));
                return;
            }
            let _ = tx.send(
                engine
                    .unsubscribe_inner(connection_id, topic, true, epoch)
                    .await,
            );
        });
        rx
    }

    async fn unsubscribe_inner(
        self: Arc<Self>,
        connection_id: String,
        topic: String,
        tracked: bool,
        _epoch: u64,
    ) -> Result<(), String> {
        let Some(client) = self.client_of(&connection_id) else {
            return Err("connection not found".into());
        };
        let result: Result<(), String> = match &client {
            ClientKind::V5(client) => {
                if tracked {
                    match client.unsubscribe_tracked(topic.clone()).await {
                        Ok(notice) => notice
                            .wait_completion_async()
                            .await
                            .map_err(|e| e.to_string()),
                        Err(e) => Err(e.to_string()),
                    }
                } else {
                    client
                        .unsubscribe(topic.clone())
                        .await
                        .map_err(|e| e.to_string())
                }
            }
            ClientKind::V4(client) => {
                if tracked {
                    match client.unsubscribe_tracked(topic.clone()).await {
                        Ok(notice) => notice
                            .wait_completion_async()
                            .await
                            .map_err(|e| e.to_string()),
                        Err(e) => Err(e.to_string()),
                    }
                } else {
                    client
                        .unsubscribe(topic.clone())
                        .await
                        .map_err(|e| e.to_string())
                }
            }
        };
        match &result {
            Ok(()) => {
                self.log(
                    &connection_id,
                    LogLevel::Info,
                    "unsubscribe",
                    i18n::tf("engine.unsubscribe_ok", &[("topic", &topic)]),
                    None,
                );
            }
            Err(e) => {
                self.log(
                    &connection_id,
                    LogLevel::Error,
                    "unsubscribe_error",
                    i18n::tf("engine.unsubscribe_failed", &[("e", e)]),
                    None,
                );
            }
        }
        result
    }

    /// 在引擎的 tokio runtime 上调度阻塞任务（OTA 下载等），
    /// 结果经 smol 通道送回 GPUI 执行器；任务 panic 时接收端以空错误结束。
    pub fn run_blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce() -> T + Send + 'static,
    ) -> smol::channel::Receiver<T> {
        let (tx, rx) = smol::channel::bounded(1);
        self.spawn(async move {
            if let Ok(value) = tokio::task::spawn_blocking(f).await {
                let _ = tx.send(value).await;
            }
        });
        rx
    }

    /// 延迟 `delay` 后向 `tx` 发一个防抖触发。连续调用会 spawn 多个定时器，
    /// 但通道容量为 1 时未消费的触发会合并（try_send 满 → 静默丢弃），
    /// 接收方以自身的 dirty 标志判断是否还有待写数据。
    pub fn schedule_debounced(&self, delay: Duration, tx: smol::channel::Sender<()>) {
        self.spawn(async move {
            tokio::time::sleep(delay).await;
            let _ = tx.try_send(());
        });
    }

    /// 驻留字符串（主题/连接 ID）：同一内容全进程只保留一份 `Arc<str>`。
    /// 缓存有上限，异常流量下整体清空重建，避免无限增长。
    pub(crate) fn intern(&self, s: &str) -> Arc<str> {
        const INTERN_CAP: usize = 10_000;
        let mut cache = self.topics.lock().unwrap();
        if let Some(arc) = cache.get(s) {
            return arc.clone();
        }
        if cache.len() >= INTERN_CAP {
            cache.clear();
        }
        let arc: Arc<str> = Arc::from(s);
        cache.insert(s.to_string(), arc.clone());
        arc
    }

    /// 测试连接：使用配置的连接超时（上限 30 秒，防止误填过大值长时间挂起），
    /// 结果通过 channel 返回。
    pub fn test_connection(
        self: &Arc<Self>,
        cfg: ConnectionConfig,
    ) -> smol::channel::Receiver<Result<(), String>> {
        let (tx, rx) = smol::channel::bounded(1);
        let secs = u64::from(cfg.connection_timeout_secs.clamp(1, 30));
        self.spawn(async move {
            let result = tokio::time::timeout(Duration::from_secs(secs), async {
                test_handshake(&cfg).await
            })
            .await;
            let reply = match result {
                Ok(inner) => inner,
                Err(_) => Err(i18n::tf("engine.test_timeout", &[("secs", &secs)])),
            };
            let _ = tx.try_send(reply);
        });
        rx
    }

    // ── 内部工具 ───────────────────────────────────────────────────────────

    /// 克隆一个连接的异步客户端用于发命令。
    /// 不持有 std Mutex 守卫跨 await，避免与 tokio runtime 的 Send 要求冲突。
    /// 占位句柄（建连未完成）视为不存在。
    fn client_of(&self, id: &str) -> Option<ClientKind> {
        let map = self.conns.lock().ok()?;
        let client = map.get(id)?.client.as_ref()?;
        Some(match client {
            ClientKind::V5(c) => ClientKind::V5(c.clone()),
            ClientKind::V4(c) => ClientKind::V4(c.clone()),
        })
    }

    /// 仅当 map 中该 id 的句柄仍是 `generation` 这一代时才移除。
    /// 事件循环退出清理必须走这里：无条件按 id 删除会把重连后的
    /// 新句柄误删，导致连接无法再从 UI 断开。
    fn remove_handle_if(&self, id: &str, generation: u64) {
        if let Ok(mut map) = self.conns.lock()
            && map.get(id).map(|h| h.generation) == Some(generation)
        {
            map.remove(id);
        }
    }
}

enum EventLoopKind {
    // 两个事件循环都在 KB 级，装箱让枚举本身只有指针大小
    V5(Box<V5EventLoop>),
    V4(Box<rv4::EventLoop>),
}

// ─── 选项构建 ────────────────────────────────────────────────────────────────

/// 连接超时秒数：至少 1 秒，避免误填 0 导致立刻超时。
fn connection_timeout_secs(cfg: &ConnectionConfig) -> u64 {
    u64::from(cfg.connection_timeout_secs.max(1))
}

/// 重连退避：指数增长（1s、2s、4s…，封顶 30 秒）并叠加 0~500ms 抖动。
///
/// 原来固定 2 秒：broker 长时间不可用时会以固定频率持续冲击，多连接还会在同一时刻
/// 齐步重连（惊群）；抖动让各连接的退避点错开。
fn reconnect_delay(attempt: u32) -> Duration {
    let exp = attempt.saturating_sub(1).min(5);
    let secs = (1u64 << exp).min(30);
    let jitter_ms = (uuid::Uuid::new_v4().as_u128() % 500) as u64;
    Duration::from_millis(secs * 1000 + jitter_ms)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use super::error_hint;
    use super::{ConnectionStatus, EngineEvent, MqttEngine, SubscribeOptions};
    use crate::model::{ConnectionConfig, PublishParams, Subscription};

    fn test_engine() -> (Arc<MqttEngine>, smol::channel::Receiver<EngineEvent>) {
        let (tx, rx) = smol::channel::unbounded();
        (MqttEngine::new(tx), rx)
    }

    fn status_event(id: &str, status: ConnectionStatus) -> EngineEvent {
        EngineEvent::Status {
            connection_id: id.to_string(),
            status,
            error: None,
            reason_code: None,
            session_present: None,
        }
    }

    #[test]
    fn later_subscription_op_supersedes_earlier_for_same_topic() {
        let (engine, _rx) = test_engine();
        let first = engine.register_sub_op("c1", "/charging/c2s/");
        let second = engine.register_sub_op("c1", "/charging/c2s/");
        assert!(!engine.is_latest_sub_op("c1", "/charging/c2s/", first));
        assert!(engine.is_latest_sub_op("c1", "/charging/c2s/", second));
        // 不同主题 / 不同连接互不影响
        let other = engine.register_sub_op("c1", "/other/#");
        assert!(engine.is_latest_sub_op("c1", "/other/#", other));
        assert!(engine.is_latest_sub_op("c1", "/charging/c2s/", second));
        let other_conn = engine.register_sub_op("c2", "/charging/c2s/");
        assert!(engine.is_latest_sub_op("c1", "/charging/c2s/", second));
        assert!(engine.is_latest_sub_op("c2", "/charging/c2s/", other_conn));
    }

    #[test]
    fn wait_status_wakes_on_emitted_status() {
        let (engine, _rx) = test_engine();
        let waiter = {
            let engine = Arc::clone(&engine);
            std::thread::spawn(move || engine.wait_status("c1", Duration::from_secs(2)))
        };
        std::thread::sleep(Duration::from_millis(20));
        engine.emit(status_event("c1", ConnectionStatus::Connected));
        let snap = waiter
            .join()
            .expect("waiter thread")
            .expect("status snapshot");
        assert_eq!(snap.status, ConnectionStatus::Connected);
    }

    #[test]
    fn wait_status_times_out_without_event() {
        let (engine, _rx) = test_engine();
        let started = Instant::now();
        assert!(
            engine
                .wait_status("missing", Duration::from_millis(20))
                .is_none()
        );
        assert!(started.elapsed() >= Duration::from_millis(20));
    }

    #[test]
    fn connect_sets_connecting_synchronously() {
        let (engine, _rx) = test_engine();
        let mut cfg = ConnectionConfig::new();
        cfg.id = "c-connect".into();
        cfg.host = "127.0.0.1".into();
        cfg.port = 1;
        cfg.auto_reconnect = false;
        engine.connect(cfg);
        assert_eq!(
            engine.status("c-connect").map(|s| s.status),
            Some(ConnectionStatus::Connecting)
        );
        engine.close_all();
        engine.shutdown();
    }

    #[test]
    fn close_all_clears_handles() {
        let (engine, _rx) = test_engine();
        let mut cfg = ConnectionConfig::new();
        cfg.id = "c-close".into();
        cfg.host = "127.0.0.1".into();
        cfg.port = 1;
        cfg.auto_reconnect = false;
        engine.connect(cfg);
        assert!(!engine.conns.lock().unwrap().is_empty());
        engine.close_all();
        assert!(engine.conns.lock().unwrap().is_empty());
        engine.shutdown();
    }

    #[test]
    fn tracked_ops_report_missing_connection() {
        let (engine, _rx) = test_engine();
        let publish = engine.publish_tracked(
            "missing".into(),
            PublishParams {
                topic: "t".into(),
                payload: "x".into(),
                ..Default::default()
            },
        );
        assert!(
            publish
                .recv_timeout(Duration::from_secs(2))
                .expect("publish result")
                .is_err()
        );

        let subscribe = engine.subscribe_with_options_tracked(
            "missing".into(),
            Subscription::new("missing", "t", 0),
            SubscribeOptions::default(),
        );
        assert!(
            subscribe
                .recv_timeout(Duration::from_secs(2))
                .expect("subscribe result")
                .is_err()
        );

        let unsubscribe = engine.unsubscribe_tracked("missing".into(), "t".into());
        assert!(
            unsubscribe
                .recv_timeout(Duration::from_secs(2))
                .expect("unsubscribe result")
                .is_err()
        );
    }

    #[test]
    fn connack_codes_classify_before_generic_refused() {
        // v5 ConnectionRefused 的 Display 带 "refused" 前缀，必须先命中更具体的类
        assert_eq!(
            error_hint("Connection refused, return code: `BadUserNamePassword`"),
            Some("err.auth")
        );
        assert_eq!(
            error_hint("Connection refused, return code: `ClientIdentifierNotValid`"),
            Some("err.client_id")
        );
        assert_eq!(
            error_hint("Connection refused, return code: `ServerBusy`"),
            Some("err.busy")
        );
        assert_eq!(
            error_hint("Connection refused, return code: `ServerUnavailable`"),
            Some("err.unavailable")
        );
        // CodeRabbit 复审修正回归：PacketTooLarge 的小写是 packettoolarge
        // （此前误写 packettoomlarge 导致该分类永不命中）
        assert_eq!(
            error_hint("Connection refused, return code: `PacketTooLarge`"),
            Some("err.packet_too_large")
        );
        // v4 CONNACK 事件循环直接上报 Debug 串
        assert_eq!(error_hint("NotAuthorized"), Some("err.auth"));
    }

    #[test]
    fn io_errors_classify_per_platform() {
        assert_eq!(
            error_hint("I/O: Connection refused (os error 111)"),
            Some("err.refused")
        );
        assert_eq!(
            error_hint("I/O: No such host is known. (os error 11001)"),
            Some("err.dns")
        );
        assert_eq!(
            error_hint("I/O:Os { code: 10061, kind: ConnectionRefused }"),
            Some("err.refused")
        );
        assert_eq!(error_hint("Connection timeout"), Some("err.timeout"));
        assert_eq!(
            error_hint("I/O: network unreachable (os error 101)"),
            Some("err.unreachable")
        );
    }

    #[test]
    fn tls_and_protocol_and_unknown() {
        assert_eq!(error_hint("TLS: invalid peer certificate"), Some("err.tls"));
        assert_eq!(
            error_hint("Expected ConnAck packet, received: PingResp"),
            Some("err.protocol")
        );
        // 无法归类时回退 None，UI 显示原文
        assert_eq!(error_hint("some totally novel failure"), None);
    }
}
