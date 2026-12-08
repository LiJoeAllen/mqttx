//! 无 GUI 的 MQTT 会话：自有引擎 + 事件泵 + 消息环形缓冲。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use mqttx_core::agent::{
    AgentError, AgentStatus, MessagePage, ReadMessagesRequest, SubscribeRequest,
    WaitMessagesRequest, build_message_page, connection_summary, status_summary,
    subscription_summary,
};
use mqttx_core::model::{
    ConnectionConfig, ConnectionStatus, Direction, MessageRing, MqttRecord, PublishParams,
    SubscribeOptions, Subscription, retained_payload, topic_matches,
};
use mqttx_core::mqtt::{EngineEvent, MqttEngine, TrackResult};
use mqttx_core::store::Storage;

const EVENT_QUEUE_CAPACITY: usize = 1024;
const HANDLE_TIMEOUT: Duration = Duration::from_secs(10);

pub struct HeadlessSession {
    storage: Storage,
    engine: Arc<MqttEngine>,
    stop: Arc<AtomicBool>,
    rings: Arc<Mutex<HashMap<String, MessageRing>>>,
    transient: Arc<Mutex<HashMap<String, Vec<Subscription>>>>,
    auto_subs: Arc<Mutex<HashMap<String, Vec<Subscription>>>>,
    pump: Option<JoinHandle<()>>,
}

impl HeadlessSession {
    pub fn new(storage: Storage) -> Self {
        let max_messages = storage.load_settings().max_messages.max(1);
        let (tx, rx) = smol::channel::bounded(EVENT_QUEUE_CAPACITY);
        let engine = MqttEngine::new(tx);
        let stop = Arc::new(AtomicBool::new(false));
        let rings = Arc::new(Mutex::new(HashMap::<String, MessageRing>::new()));
        let transient = Arc::new(Mutex::new(HashMap::<String, Vec<Subscription>>::new()));
        let auto_subs = Arc::new(Mutex::new(HashMap::<String, Vec<Subscription>>::new()));
        let next_seq = Arc::new(AtomicU64::new(1));

        let pump = {
            let engine = Arc::downgrade(&engine);
            let stop = Arc::clone(&stop);
            let rings = Arc::clone(&rings);
            let transient = Arc::clone(&transient);
            let auto_subs = Arc::clone(&auto_subs);
            let next_seq = Arc::clone(&next_seq);
            thread::Builder::new()
                .name("mqttx-cli-events".into())
                .spawn(move || {
                    pump_events(
                        rx,
                        engine,
                        stop,
                        rings,
                        transient,
                        auto_subs,
                        next_seq,
                        max_messages,
                    );
                })
                .expect("spawn CLI event pump")
        };

        Self {
            storage,
            engine,
            stop,
            rings,
            transient,
            auto_subs,
            pump: Some(pump),
        }
    }

    pub fn storage(&self) -> &Storage {
        &self.storage
    }

    pub fn connections(&self) -> Vec<ConnectionConfig> {
        self.storage.load_connections()
    }

    pub fn list_connections_json(&self) -> Vec<mqttx_core::agent::AgentConnection> {
        self.connections().iter().map(connection_summary).collect()
    }

    pub fn status(&self, id: &str) -> AgentStatus {
        status_summary(id, self.engine.status(id).as_ref())
    }

    /// 建立无头连接；`one_shot` 用于 `pub`/`sub` 单次命令，避免踢掉
    /// GUI 会话或留下孤儿会话。
    pub fn connect(
        &self,
        id: &str,
        timeout: Duration,
        one_shot: bool,
    ) -> Result<AgentStatus, AgentError> {
        let mut cfg = self
            .connections()
            .into_iter()
            .find(|c| c.id == id)
            .ok_or_else(|| AgentError::not_found(format!("connection {id} not found")))?;
        cfg.client_id = format!(
            "{}-cli-{}",
            cfg.client_id,
            &uuid::Uuid::new_v4().simple().to_string()[..6]
        );
        if one_shot {
            cfg.auto_reconnect = false;
            cfg.clean_start = true;
            cfg.session_expiry_interval = 0;
        }

        self.auto_subs.lock().unwrap().remove(id);
        if cfg.auto_resubscribe {
            let subs: Vec<Subscription> = self
                .storage
                .load_subscriptions()
                .into_iter()
                .filter(|s| s.connection_id == id && s.enabled)
                .collect();
            self.auto_subs.lock().unwrap().insert(id.to_string(), subs);
        }

        self.engine.connect(cfg);
        match self.engine.wait_status(id, timeout) {
            Some(snap) if snap.status == ConnectionStatus::Connected => Ok(self.status(id)),
            Some(snap) if snap.status == ConnectionStatus::Error => Err(AgentError::broker_error(
                snap.error.unwrap_or_else(|| "connection failed".into()),
            )),
            Some(_) => Err(AgentError::timeout(format!(
                "connection {id} did not become ready within {}s",
                timeout.as_secs()
            ))),
            None => Err(AgentError::timeout(format!(
                "connection {id} did not start within {}s",
                timeout.as_secs()
            ))),
        }
    }

    pub fn disconnect(&self, id: &str, timeout: Duration) -> Result<AgentStatus, AgentError> {
        if self.engine.status(id).is_none() {
            return Ok(self.status(id));
        }
        self.engine.close(id, true);
        match self.engine.wait_status(id, timeout) {
            Some(snap) if snap.status == ConnectionStatus::Disconnected => Ok(self.status(id)),
            Some(snap) => Err(AgentError::timeout(format!(
                "disconnect did not complete: {:?}",
                snap.status
            ))),
            None => Ok(self.status(id)),
        }
    }

    pub fn subscribe(&self, req: &SubscribeRequest) -> Result<(), AgentError> {
        let sub = req.subscription()?;
        let opts = req.options();
        let rx = self.engine.subscribe_with_options_tracked(
            req.connection_id.clone(),
            sub.clone(),
            opts,
        );
        wait_track(rx, timeout_from(req.timeout_ms))?;
        let mut transient = self.transient.lock().unwrap();
        let list = transient.entry(req.connection_id.clone()).or_default();
        list.retain(|s| s.topic != sub.topic);
        list.push(sub);
        Ok(())
    }

    pub fn unsubscribe(&self, connection_id: &str, topic: &str) -> Result<(), AgentError> {
        let saved = self
            .storage
            .load_subscriptions()
            .into_iter()
            .any(|s| s.connection_id == connection_id && s.topic == topic);
        if !saved {
            wait_track(
                self.engine
                    .unsubscribe_tracked(connection_id.to_string(), topic.to_string()),
                HANDLE_TIMEOUT,
            )?;
        }
        if let Some(list) = self.transient.lock().unwrap().get_mut(connection_id) {
            list.retain(|s| s.topic != topic);
        }
        Ok(())
    }

    pub fn publish_to(
        &self,
        connection_id: &str,
        params: PublishParams,
        timeout: Duration,
    ) -> Result<(), AgentError> {
        wait_track(
            self.engine
                .publish_tracked(connection_id.to_string(), params),
            timeout,
        )
    }

    pub fn list_subscriptions(
        &self,
        connection_id: Option<&str>,
    ) -> Vec<mqttx_core::agent::AgentSubscription> {
        let mut out: Vec<_> = self
            .storage
            .load_subscriptions()
            .into_iter()
            .filter(|s| connection_id.is_none_or(|id| s.connection_id == id))
            .map(|s| subscription_summary(&s, true))
            .collect();
        let transient = self.transient.lock().unwrap();
        for (id, list) in transient.iter() {
            if connection_id.is_some_and(|filter| filter != id) {
                continue;
            }
            for sub in list {
                if out
                    .iter()
                    .any(|s| s.connection_id == sub.connection_id && s.topic == sub.topic)
                {
                    continue;
                }
                out.push(subscription_summary(sub, false));
            }
        }
        out
    }

    pub fn last_seq(&self, connection_id: &str) -> Option<u64> {
        self.rings
            .lock()
            .unwrap()
            .get(connection_id)
            .and_then(MessageRing::last_seq)
    }

    pub fn read_messages(&self, req: &ReadMessagesRequest) -> Result<MessagePage, AgentError> {
        let direction = parse_direction(req.direction.as_deref())?;
        let limit = req.limit.unwrap_or(50).clamp(1, 1000);
        let rings = self.rings.lock().unwrap();
        let Some(ring) = rings.get(&req.connection_id) else {
            return Ok(MessagePage {
                messages: Vec::new(),
                first_seq: None,
                last_seq: None,
                timed_out: false,
            });
        };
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

    pub fn wait_for_message(&self, req: &WaitMessagesRequest) -> Result<MessagePage, AgentError> {
        let timeout = timeout_from(req.timeout_ms);
        let since = req
            .read
            .since_seq
            .or_else(|| self.last_seq(&req.read.connection_id))
            .unwrap_or(0);
        let deadline = Instant::now() + timeout;
        loop {
            let read = ReadMessagesRequest {
                connection_id: req.read.connection_id.clone(),
                since_seq: Some(since),
                limit: req.read.limit,
                direction: req.read.direction.clone(),
                topic_filter: req.read.topic_filter.clone(),
            };
            let mut page = self.read_messages(&read)?;
            if !page.messages.is_empty() {
                return Ok(page);
            }
            if Instant::now() >= deadline {
                page.timed_out = true;
                return Ok(page);
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for HeadlessSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.engine.close_all();
        self.engine.shutdown();
        // 不 join 事件泵：连接事件的发送端可能仍被引擎任务持有，
        // 进程退出会回收线程；MCP 模式在 EOF 后也直接退出。
        self.pump.take();
    }
}

fn pump_events(
    rx: smol::channel::Receiver<EngineEvent>,
    engine: Weak<MqttEngine>,
    stop: Arc<AtomicBool>,
    rings: Arc<Mutex<HashMap<String, MessageRing>>>,
    transient: Arc<Mutex<HashMap<String, Vec<Subscription>>>>,
    auto_subs: Arc<Mutex<HashMap<String, Vec<Subscription>>>>,
    next_seq: Arc<AtomicU64>,
    max_messages: usize,
) {
    while !stop.load(Ordering::SeqCst) {
        let Ok(event) = rx.recv_blocking() else {
            break;
        };
        match event {
            EngineEvent::Message(mut record) => {
                record.seq = next_seq.fetch_add(1, Ordering::Relaxed);
                let mut rings = rings.lock().unwrap();
                rings
                    .entry(record.connection_id.to_string())
                    .or_insert_with(|| MessageRing::new(max_messages))
                    .push(record, max_messages);
            }
            EngineEvent::Published {
                connection_id,
                topic,
                payload,
                qos,
                retain,
                content_type,
                user_properties,
                response_topic,
                correlation_data,
                message_expiry_interval,
            } => {
                let (payload, raw_bytes, payload_truncated) = retained_payload(&payload);
                let record = MqttRecord {
                    seq: next_seq.fetch_add(1, Ordering::Relaxed),
                    connection_id: Arc::from(connection_id.as_str()),
                    direction: Direction::Published,
                    topic: Arc::from(topic.as_str()),
                    payload,
                    qos,
                    retain,
                    timestamp: chrono::Local::now().timestamp_millis(),
                    user_properties: Arc::from(user_properties),
                    content_type,
                    response_topic,
                    correlation_data,
                    message_expiry_interval,
                    subscription_identifier: None,
                    payload_truncated,
                    raw_bytes,
                    preview: Arc::from(""),
                };
                let mut rings = rings.lock().unwrap();
                rings
                    .entry(connection_id)
                    .or_insert_with(|| MessageRing::new(max_messages))
                    .push(record, max_messages);
            }
            EngineEvent::Status {
                connection_id,
                status: ConnectionStatus::Connected,
                ..
            } => {
                let Some(engine) = engine.upgrade() else {
                    break;
                };
                let mut subs = Vec::new();
                if let Some(list) = auto_subs.lock().unwrap().get(&connection_id) {
                    subs.extend(list.iter().cloned());
                }
                if let Some(list) = transient.lock().unwrap().get(&connection_id) {
                    subs.extend(list.iter().cloned());
                }
                for sub in subs {
                    let opts = SubscribeOptions::from(&sub);
                    engine.subscribe_with_options(connection_id.clone(), sub, opts);
                }
            }
            _ => {}
        }
    }
}

fn wait_track(rx: TrackResult, timeout: Duration) -> Result<(), AgentError> {
    match rx.recv_timeout(timeout) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(message)) => Err(AgentError::broker_error(message)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            Err(AgentError::timeout("broker acknowledgement timed out"))
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            Err(AgentError::internal("engine dropped the result channel"))
        }
    }
}

fn timeout_from(timeout_ms: Option<u64>) -> Duration {
    Duration::from_millis(timeout_ms.unwrap_or(30_000).clamp(1_000, 120_000))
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
