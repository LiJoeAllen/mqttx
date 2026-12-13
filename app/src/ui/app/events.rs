//! 引擎事件泵：把 MqttEngine 的状态/消息/日志事件写入应用状态。

use std::sync::Arc;

use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::notification::Notification;
use gpui_kit::{Context, SharedString, Window};

use crate::model::{
    ConnectionStatus, Direction, LogEntry, LogLevel, MessageRing, MqttRecord, SubscribeOptions,
    Subscription, render_will_templates, retained_payload,
};
use crate::mqtt::EngineEvent;

use super::*;
use crate::ui::i18n;

impl MqttXApp {
    pub(super) fn on_engine_event(
        &mut self,
        event: EngineEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            EngineEvent::Status {
                connection_id,
                status,
                error,
                ..
            } => {
                // 引擎 close 与事件循环退出之间有窗口，删除连接后其排队
                // 事件仍会送达：为已删除的连接重建状态/消息属于泄漏，
                // 一律丢弃（删除时已主动 close）。
                if !self.connections.iter().any(|c| c.id == connection_id) {
                    return;
                }
                // 仅在「进入错误态」时弹 toast：自动重连期间每次退避重试都会发
                // Error 状态，若每次都弹会刷屏；同一次故障只在首个错误弹一次，
                // 重连成功后再次故障才会再弹。
                let prev = self.statuses.get(&connection_id).copied();
                self.statuses.insert(connection_id.clone(), status);
                // SessionTakenOver = broker 判定 clientId 被其他客户端占用：
                // 引擎的自动重连会与占用者互相踢，形成拉锯（日志可见每秒级
                // 的「重连→被踢」循环）。弹窗语义：**取消后本会话永不再弹；
                // 确认改随机后允许再次提示**（提示时悲观插入已询问集合——
                // 对话框开着期间与取消后的再次被踢都不重复弹；仅确认接受
                // 才移除记录）。任何按状态复位的设计都会让确认框随互踢
                // 循环反复弹出。
                let takeover = status == ConnectionStatus::Error
                    && error
                        .as_deref()
                        .is_some_and(|e| e.contains("SessionTakenOver"))
                    && !self.takeover_declined.contains(&connection_id);
                if takeover {
                    self.takeover_declined.insert(connection_id.clone());
                }
                match error {
                    Some(e) => {
                        if status == ConnectionStatus::Error && prev != Some(status) {
                            let hint = crate::mqtt::error_hint(&e)
                                .map(|k| i18n::t(k).to_string())
                                .unwrap_or_else(|| e.clone());
                            window.push_notification(
                                Notification::error(i18n::tf("conn.failed_toast", &[("e", &hint)])),
                                cx,
                            );
                        }
                        self.errors.insert(connection_id.clone(), e);
                    }
                    None => {
                        self.errors.remove(&connection_id);
                    }
                }
                if status == ConnectionStatus::Connected {
                    self.on_connected(&connection_id);
                }
                if takeover {
                    self.prompt_takeover_random_id(&connection_id, window, cx);
                }
                if let Some(view) = self.views.get(&connection_id) {
                    view.update(cx, |_, cx| cx.notify());
                }
                cx.notify();
            }
            EngineEvent::Message(mut record) => {
                let id = record.connection_id.clone();
                if !self.connections.iter().any(|c| c.id == id.as_ref()) {
                    return;
                }
                record.seq = self.next_seq();
                self.push_message(id.clone(), record);
                self.notify_message_view(&id, cx);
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
                if !self.connections.iter().any(|c| c.id == connection_id) {
                    return;
                }
                let (payload, raw_bytes, payload_truncated) = retained_payload(&payload);
                let record = MqttRecord {
                    seq: self.next_seq(),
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
                self.push_message(Arc::from(connection_id.as_str()), record);
                self.notify_message_view(&connection_id, cx);
            }
            EngineEvent::SubscribeResult {
                connection_id,
                topic,
                qos,
                ok,
                error,
            } => {
                if !self.connections.iter().any(|c| c.id == connection_id) {
                    return;
                }
                if ok {
                    // 乐观更新已在发送前入库；这里只在订阅仍存在时同步 QoS，
                    // 避免 SUBACK 前被删除的订阅被此事件用默认字段复活。
                    // broker 可把请求的 QoS 降级，降级后的值即真实生效值（本会话内的
                    // 自动重连就是拿这个值重订的）。不同步落盘会导致：界面与内存显示
                    // 已授予的 QoS，重启后又回退成请求值，形成反复的降级抖动。
                    let mut granted_diff = false;
                    if let Some(existing) = self
                        .subscriptions
                        .iter_mut()
                        .find(|s| s.connection_id == connection_id && s.topic == topic)
                        && existing.qos != qos
                    {
                        existing.qos = qos;
                        granted_diff = true;
                    }
                    // 仅在真正变化时写盘：避免每次重连的每个 SUBACK 都触发一次 fsync
                    if granted_diff {
                        self.storage.save_subscriptions(&self.subscriptions);
                    }
                } else {
                    if let Some(e) = error {
                        window.push_notification(
                            Notification::error(i18n::tf("sub.failed", &[("e", &e)])),
                            cx,
                        );
                    }
                    // broker 拒绝订阅：移除乐观插入的订阅行，与引擎状态保持一致
                    // （不发 UNSUBSCRIBE——本就未订阅成功）
                    self.subscriptions
                        .retain(|s| !(s.connection_id == connection_id && s.topic == topic));
                    self.storage.save_subscriptions(&self.subscriptions);
                }
                if let Some(view) = self.views.get(&connection_id) {
                    view.update(cx, |_, cx| cx.notify());
                }
            }
            EngineEvent::Log(entry) => {
                // 引擎丢弃计数告警（events_dropped）的 connection_id 是空串
                // （引擎通道满时补发，无归属连接），而日志面板按 connection_id
                // 过滤，空串永不显示——这条告警的用户提醒意图只能走全局通知兑现。
                if entry.connection_id.is_empty() && entry.event == "events_dropped" {
                    window.push_notification(Notification::warning(entry.message.clone()), cx);
                }
                self.push_log(entry);
                // 仅当日志面板可见时才刷新对应视图。每条收到的消息都会伴随一条
                // publish_received 日志：无条件刷新会让消息面板在高频消息流下
                // 因日志事件反复重渲染，也让「暂停滚动」对消息流失效。
                if let Some(id) = self.active_tab.clone()
                    && let Some(view) = self.views.get(&id)
                    && view.read(cx).shows_logs()
                {
                    view.update(cx, |_, cx| cx.notify());
                }
            }
        }
    }

    /// 侧栏/工作区展示的连接错误文案：可归类时给可操作提示，否则显示原文。
    pub(super) fn error_display(&self, id: &str) -> Option<String> {
        self.errors
            .get(id)
            .map(|raw| match crate::mqtt::error_hint(raw) {
                Some(key) => i18n::t(key).to_string(),
                None => raw.clone(),
            })
    }

    fn on_connected(&mut self, connection_id: &str) {
        // 连接成功后自动恢复已保存订阅（auto resubscribe），禁用的订阅跳过。
        let Some(config) = self
            .connections
            .iter()
            .find(|c| c.id == connection_id)
            .cloned()
        else {
            return;
        };
        if config.auto_resubscribe {
            let subs: Vec<Subscription> = self
                .subscriptions
                .iter()
                .filter(|s| s.connection_id == connection_id)
                .filter(|s| s.enabled)
                .cloned()
                .collect();
            for sub in subs {
                let opts = SubscribeOptions::from(&sub);
                self.engine
                    .subscribe_with_options(connection_id.to_string(), sub, opts);
            }
        }
        // CLI/MCP 会话内订阅不落盘，但重连后仍需恢复；否则网络抖动一次
        // 就会让正在等待消息的 agent 静默失联。
        let agent_subs: Vec<Subscription> = self
            .agent_subs
            .iter()
            .filter(|s| s.connection_id == connection_id && s.enabled)
            .cloned()
            .collect();
        for sub in agent_subs {
            let opts = SubscribeOptions::from(&sub);
            self.engine
                .subscribe_with_options(connection_id.to_string(), sub, opts);
        }
    }

    // ── 数据工具 ──────────────────────────────────────────────────────────

    /// 消息到达后刷新对应工作区：跟随中增量追加可见列表；硬冻结只累加
    /// 计数并重绘工具条（列表保持冻结，消息仍照常入环形缓冲）。
    /// 不能在 view 内读 App——本调用发生在 MqttXApp 的 update 闭包内，
    /// 因此由这里取出视图需要的最后一条记录与队首 seq 再传入。
    fn notify_message_view(&self, connection_id: &str, cx: &mut Context<Self>) {
        let Some(view) = self.views.get(connection_id) else {
            return;
        };
        let (last, first_seq) = self
            .messages
            .get(connection_id)
            .map_or((None, None), |ring| {
                (ring.iter().next_back().cloned(), ring.first_seq())
            });
        view.update(cx, |v, cx| v.on_message(last, first_seq, cx));
    }

    fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    fn push_message(&mut self, connection_id: Arc<str>, mut record: MqttRecord) {
        // 折叠态预览在此唯一入口计算一次；渲染热路径逐帧直接取用
        record.compute_preview();
        // 收发统计与消息入缓冲同一入口：累计条数 + 速率滑窗（消息流顶栏展示）
        self.msg_stats
            .entry(connection_id.clone())
            .or_default()
            .record(record.direction, record.timestamp);
        // 订阅树的流量感知：只统计真正收到的主题（发布主题不是订阅覆盖范围）。
        // record 返回是否首次出现；每订阅权威聚合（bump_per_sub）保证节点计数
        // 不随明细 LRU 淘汰失真
        if record.direction == crate::model::Direction::Received {
            let is_new = self
                .topic_stats
                .entry(connection_id.clone())
                .or_default()
                .record(record.topic.as_ref(), record.timestamp);
            crate::model::bump_per_sub(
                &self.subscriptions,
                &connection_id,
                self.sub_traffic.entry(connection_id.clone()).or_default(),
                record.topic.as_ref(),
                record.timestamp,
                is_new,
            );
        }
        let cap = self.settings.max_messages;
        self.messages
            .entry(connection_id)
            .or_insert_with(|| MessageRing::new(cap))
            .push(record, cap);
    }

    /// 清空指定连接的消息（内存缓冲随 drop 释放）。
    pub fn clear_messages(&mut self, id: &str) {
        self.messages.remove(id);
        self.topic_stats.remove(id);
        self.sub_traffic.remove(id);
    }

    fn push_log(&mut self, entry: LogEntry) {
        // 落盘只在事件路径执行（不在 render 热路径），与内存环形缓冲互不影响
        self.write_log_file(&entry);
        if self.logs.len() >= MAX_LOGS {
            self.logs.pop_front();
        }
        self.logs.push_back(Arc::new(entry));
    }

    /// 应用级事件落盘（桥接 / OTA / 预设等非引擎事件）。
    /// `connection_id` 留空，文件行以 `app/` 前缀区分来源（引擎事件为 `连接名/`）。
    pub(crate) fn app_log(&mut self, level: LogLevel, event: &str, message: String) {
        self.log("", level, event, message);
    }

    /// 追加写入按日切分的日志文件 `mqttx-YYYY-MM-DD.log`。
    /// 文件句柄按日期缓存复用，只有跨日或写失败后才重新打开；
    /// 失败只在首次 eprintln 一次后保持静默（成功一次即复位，便于恢复后再次提示），
    /// 且绝不回调 log/push_log（防止递归触发日志）。
    fn write_log_file(&mut self, entry: &LogEntry) {
        use std::sync::atomic::{AtomicBool, Ordering};

        static WRITE_FAILED: AtomicBool = AtomicBool::new(false);

        match self.append_log_line(entry) {
            Ok(()) => WRITE_FAILED.store(false, Ordering::Relaxed),
            Err(e) => {
                // 关句柄置空，下次写入自动重开重试
                self.log_file = None;
                if !WRITE_FAILED.swap(true, Ordering::Relaxed) {
                    eprintln!("[app] 写入日志文件失败（后续静默）: {e}");
                }
            }
        }
    }

    /// 打开（或复用按日缓存的）日志文件并追加一行。
    /// 文件以 append 模式缓存句柄，**每行一次 `write_all`（单次 WriteFile）**：
    /// append 句柄的单次写入在 Windows 上按 FILE_APPEND_DATA 语义相对原子，
    /// 且不经过 BufWriter 的 8KB 批量边界——批量缓冲会把一行劈成多次落盘，
    /// 双实例并行时就会出现「半行 + 他人整行」的交错日志（实测缺陷）。
    /// 消息内的换行一律折为空格，保证行语义恒定。
    fn append_log_line(&mut self, entry: &LogEntry) -> std::io::Result<()> {
        use chrono::TimeZone as _;

        let ts = chrono::Local
            .timestamp_millis_opt(entry.timestamp)
            .single()
            .unwrap_or_else(chrono::Local::now);
        let day = ts.format("%Y-%m-%d").to_string();
        let need_reopen = match &self.log_file {
            Some((cached_day, _)) => *cached_day != day,
            None => true,
        };
        if need_reopen {
            let dir = self.storage.log_dir();
            std::fs::create_dir_all(&dir)?;
            let path = dir.join(format!("mqttx-{day}.log"));
            let file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)?;
            self.log_file = Some((day, file));
        }
        // 连接名查不到时回退为 id，保证行格式恒定；无连接的 app 级事件用 `app/` 前缀
        let source = match self
            .connections
            .iter()
            .find(|c| c.id == entry.connection_id)
            .map(|c| c.name.as_str())
        {
            Some(name) => format!("{name}/"),
            None if entry.connection_id.is_empty() => "app/".to_string(),
            None => format!("{}/", entry.connection_id),
        };
        let file = &mut self.log_file.as_mut().expect("上方已确保日志句柄存在").1;
        let message = entry.message.replace('\n', " ");
        write_all_line(
            file,
            format!(
                "{} [{}] {}{}: {}",
                ts.format("%Y-%m-%d %H:%M:%S%.3f"),
                entry.level.label(),
                source,
                entry.event,
                message
            ),
        )
    }

    pub fn log(&mut self, conn: &str, level: LogLevel, event: &str, message: String) {
        self.push_log(LogEntry {
            timestamp: chrono::Local::now().timestamp_millis(),
            connection_id: conn.to_string(),
            level,
            event: event.to_string(),
            message,
            details: None,
        });
    }

    // ── 连接 CRUD / 生命周期 ──────────────────────────────────────────────

    /// clientId 被占用（SessionTakenOver）时询问是否改用随机 ID 重连。
    /// 确认后：生成新 ID → 持久化连接配置 → `engine.connect` 重连
    /// （connect 内部会关闭旧句柄，连带终止与占用者的重连拉锯）。
    fn prompt_takeover_random_id(
        &mut self,
        connection_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(cfg) = self.connections.iter().find(|c| c.id == connection_id) else {
            return;
        };
        let client_id = cfg.client_id.clone();
        let conn_id = connection_id.to_string();
        let app = cx.entity();
        window.open_alert_dialog(cx, move |alert, _, _| {
            // 构建闭包是 Fn（可多次调用），Entity/String 按次克隆进 on_ok
            let app = app.clone();
            let conn_id = conn_id.clone();
            alert
                .centered()
                .title(i18n::t("conn.takeover_title"))
                .description(SharedString::from(i18n::tf(
                    "conn.takeover_body",
                    &[("cid", &client_id)],
                )))
                .button_props(
                    DialogButtonProps::default()
                        .ok_text(i18n::t("conn.takeover_accept"))
                        .show_cancel(true),
                )
                .on_ok(move |_, _, cx| {
                    app.update(cx, |app, _cx| {
                        let Some(mut cfg) =
                            app.connections.iter().find(|c| c.id == conn_id).cloned()
                        else {
                            return true;
                        };
                        let new_id =
                            format!("mqttx-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
                        cfg.client_id = new_id.clone();
                        // 替换内存列表并落盘，让新 ID 跨会话生效
                        if let Some(c) = app.connections.iter_mut().find(|c| c.id == conn_id) {
                            c.client_id = new_id.clone();
                        }
                        app.storage.save_connections(&app.connections);
                        app.app_log(
                            LogLevel::Info,
                            "conn.takeover.randomized",
                            i18n::tf("conn.takeover_randomized", &[("cid", &new_id)]),
                        );
                        let vars = app.variables.clone();
                        render_will_templates(&mut cfg, &vars);
                        app.engine.connect(cfg);
                        // 确认接受：移除已询问记录，重新允许下一次提示
                        //（改随机后极罕见的再次占用也能再次弹窗）
                        app.takeover_declined.remove(&conn_id);
                        true
                    });
                    true
                })
        });
    }
}

/// 单次 `write_all` 追加一行（含换行）：一次调用 ≈ 一次落盘 syscall，
/// 配合 append 句柄的 FILE_APPEND_DATA 语义把交错概率压到最低。
fn write_all_line(file: &mut std::fs::File, line: String) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut bytes = line.into_bytes();
    bytes.push(b'\n');
    file.write_all(&bytes)
}
