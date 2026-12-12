//! 可见列表的过滤与重建（纯函数）：单行列表的快照构建与单条匹配判断。

use crate::model::{Direction, MessageRing, MqttRecord};

use super::super::DirFilter;
use super::super::util::{contains_ignore_case, topic_matches};

/// 单条记录是否命中当前过滤。`query` 由调用方保证已小写（列表过滤只在
/// 重建/增量判断时小写一次，避免热路径逐条 to_lowercase）。
pub(super) fn record_matches(
    record: &MqttRecord,
    query: &str,
    dir: DirFilter,
    sub_filter: Option<&str>,
) -> bool {
    let dir_ok = match dir {
        DirFilter::All => true,
        DirFilter::Received => record.direction == Direction::Received,
        DirFilter::Published => record.direction == Direction::Published,
    };
    let query_ok = query.is_empty()
        || contains_ignore_case(&record.topic, query)
        || contains_ignore_case(&record.payload, query);
    let sub_ok = sub_filter.is_none_or(|f| topic_matches(f, &record.topic));
    dir_ok && query_ok && sub_ok
}

/// 从环形缓冲构建可见列表（旧 → 新），超过 `cap` 时只保留最新 `cap` 条。
/// 只在过滤变化、暂停恢复、初始打开时调用；增量接收走 `record_matches`。
pub(super) fn build_visible(
    ring: &MessageRing,
    query: &str,
    dir: DirFilter,
    sub_filter: Option<&str>,
    cap: usize,
) -> Vec<MqttRecord> {
    let matched = ring
        .iter()
        .filter(|r| record_matches(r, query, dir, sub_filter))
        .count();
    let skip = matched.saturating_sub(cap);
    ring.iter()
        .filter(|r| record_matches(r, query, dir, sub_filter))
        .skip(skip)
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{build_visible, record_matches};
    use crate::model::{Direction, MessageRing, MqttRecord};
    use std::sync::Arc;

    fn rec(seq: u64, topic: &str, payload: &str, dir: Direction) -> MqttRecord {
        MqttRecord {
            seq,
            connection_id: Arc::from("c"),
            direction: dir,
            topic: Arc::from(topic),
            payload: Arc::from(payload),
            qos: 0,
            retain: false,
            timestamp: seq as i64,
            user_properties: Arc::from(Vec::<(String, String)>::new()),
            content_type: None,
            response_topic: None,
            correlation_data: None,
            message_expiry_interval: None,
            subscription_identifier: None,
            payload_truncated: false,
            raw_bytes: None,
            preview: Arc::from(payload),
        }
    }

    #[test]
    fn keeps_oldest_to_newest_and_caps_latest() {
        let mut ring = MessageRing::new(10);
        for i in 0..6 {
            ring.push(rec(i, "a/b", "x", Direction::Received), 10);
        }
        let records = build_visible(&ring, "", super::super::DirFilter::All, None, 3);
        assert_eq!(
            records.iter().map(|r| r.seq).collect::<Vec<_>>(),
            vec![3, 4, 5]
        );
    }

    #[test]
    fn filters_combine_before_cap() {
        let mut ring = MessageRing::new(10);
        ring.push(rec(1, "a/b", "Hello", Direction::Received), 10);
        ring.push(rec(2, "a/b", "world", Direction::Published), 10);
        ring.push(rec(3, "a/c", "hello", Direction::Received), 10);
        let records = build_visible(
            &ring,
            "hello",
            super::super::DirFilter::Received,
            Some("a/+"),
            1,
        );
        assert_eq!(records.iter().map(|r| r.seq).collect::<Vec<_>>(), vec![3]);
    }

    #[test]
    fn record_matches_direction_query_and_subscription() {
        let r = rec(1, "a/c", "Hello", Direction::Received);
        assert!(record_matches(
            &r,
            "hello",
            super::super::DirFilter::Received,
            Some("a/+")
        ));
        assert!(!record_matches(
            &r,
            "hello",
            super::super::DirFilter::Published,
            Some("a/+")
        ));
        assert!(!record_matches(
            &r,
            "nope",
            super::super::DirFilter::Received,
            Some("a/+")
        ));
        assert!(!record_matches(
            &r,
            "hello",
            super::super::DirFilter::Received,
            Some("b/#")
        ));
    }
}
