//! 订阅树：把订阅过滤器按 `/` 分层，并把实际收到的具体主题挂到
//! 最能解释它的订阅节点下，形成「订阅结构 + 流量感知」的树。
//!
//! - [`TopicStats`]：每连接实际收到的主题统计（条数、最近时间、约 1s 速率），
//!   固定上限 + LRU 淘汰，防止主题爆炸。
//! - [`build_topic_tree`]：纯函数，输入订阅与统计，输出可渲染的树。
//!
//! 归属规则：一个具体主题只会挂到**最具体**的匹配订阅下（启用优先、精确优先、
//! 层数多优先、字面层多优先），因此重叠订阅不会重复计数。

use std::collections::{BTreeMap, HashMap};

use super::Subscription;

/// 每连接最多记录多少个具体主题；超出后按 LRU 淘汰明细。
/// 注意：被淘汰明细的**计数不丢**——`SubAgg` 是每订阅的权威聚合，
/// 树上的节点计数以它为准，明细列表只负责展示。
pub const MAX_OBSERVED_TOPICS: usize = 5000;

/// 单个具体主题的流量统计。
#[derive(Debug, Clone, PartialEq)]
pub struct ObservedTopic {
    pub topic: String,
    pub count: u64,
    pub last_seen_ms: i64,
    /// 约 1 秒粒度的速率（msg/s），只在最近有流量时展示。
    pub rate: f32,
    bucket_start_ms: i64,
    bucket_count: u32,
    last_touch: u64,
}

/// 每订阅的权威流量聚合：计数/主题数/最近时间不随明细 LRU 淘汰失真。
/// 洪峰下明细可能被淘汰，但订阅节点的计数永远精确。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubAgg {
    pub count: u64,
    /// 见过的不同主题数（含已被 LRU 淘汰的明细）。
    pub topics: u32,
    pub last_seen_ms: i64,
}

/// 每连接实际主题统计。
#[derive(Debug, Clone, Default)]
pub struct TopicStats {
    topics: HashMap<String, ObservedTopic>,
    tick: u64,
}

impl TopicStats {
    /// 记录一条收到的消息。通配符不是具体主题，直接忽略。
    /// 返回该主题是否为首次出现（调用方据此维护每订阅的 topics 计数）。
    pub fn record(&mut self, topic: &str, ts_ms: i64) -> bool {
        if topic.is_empty() || topic.contains('+') || topic.contains('#') {
            return false;
        }
        let is_new = !self.topics.contains_key(topic);
        self.tick += 1;
        if is_new
            && self.topics.len() >= MAX_OBSERVED_TOPICS
            && let Some(oldest) = self
                .topics
                .iter()
                .min_by_key(|(_, v)| v.last_touch)
                .map(|(k, _)| k.clone())
        {
            self.topics.remove(&oldest);
        }
        let touch = self.tick;
        let entry = self
            .topics
            .entry(topic.to_string())
            .or_insert_with(|| ObservedTopic {
                topic: topic.to_string(),
                count: 0,
                last_seen_ms: ts_ms,
                rate: 0.0,
                bucket_start_ms: ts_ms,
                bucket_count: 0,
                last_touch: touch,
            });
        entry.count += 1;
        entry.last_seen_ms = ts_ms;
        entry.last_touch = touch;
        let elapsed = ts_ms.saturating_sub(entry.bucket_start_ms);
        if elapsed >= 1000 {
            entry.rate = entry.bucket_count as f32 * 1000.0 / elapsed as f32;
            entry.bucket_start_ms = ts_ms;
            entry.bucket_count = 0;
        }
        entry.bucket_count += 1;
        is_new
    }

    pub fn get(&self, topic: &str) -> Option<&ObservedTopic> {
        self.topics.get(topic)
    }

    pub fn len(&self) -> usize {
        self.topics.len()
    }

    pub fn is_empty(&self) -> bool {
        self.topics.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &ObservedTopic> {
        self.topics.values()
    }

    pub fn clear(&mut self) {
        self.topics.clear();
        self.tick = 0;
    }
}

/// 渲染用的树节点。`subscription` 有值表示该节点本身是一条订阅过滤器；
/// 没有值的中间节点只是层级前缀。
#[derive(Debug, Clone)]
pub struct TopicTreeNode {
    pub segment: String,
    /// 从根到本节点的完整路径（订阅过滤器路径或主题前缀）。
    pub path: String,
    pub subscription: Option<Subscription>,
    /// 与订阅过滤器完全相同的具体主题统计（无通配符的精确订阅）。
    pub observed_self: Option<ObservedTopic>,
    /// 归属于本订阅的具体主题（过滤器含通配符时）。
    pub observed_children: Vec<ObservedTopic>,
    pub children: Vec<TopicTreeNode>,
    /// 本节点及其下所有流量的总条数。
    pub count: u64,
    /// 本节点及其下所有流量的速率合计。
    pub rate: f32,
    /// 本节点及其下最近一次流量时间。
    pub last_seen_ms: Option<i64>,
}

impl TopicTreeNode {
    /// 渲染用名称。空段只可能来自首尾的 `/`（根节点或 `/topic/` 这类订阅），
    /// 直接渲染空串会出现只有操作按钮、没有标签的“幽灵行”；统一显示为 `/`。
    pub fn display_segment(&self) -> &str {
        if self.segment.is_empty() {
            "/"
        } else {
            &self.segment
        }
    }
}

/// 收到消息时把流量归给最能解释它的订阅（启用优先 → 精确 → 层数多 → 字面层多）。
/// 无匹配订阅返回 false。`per_sub` 由调用方按 (连接, 订阅主题) 维护，
/// 是订阅节点计数的**权威来源**——主题明细有 LRU 上限，淘汰不会让计数失真。
pub fn bump_per_sub(
    subs: &[Subscription],
    connection_id: &str,
    per_sub: &mut HashMap<String, SubAgg>,
    topic: &str,
    ts_ms: i64,
    is_new: bool,
) -> bool {
    let Some(sub) = subs
        .iter()
        .filter(|s| s.connection_id == connection_id && s.enabled && topic_matches(&s.topic, topic))
        .max_by(|a, b| specificity(a, topic).cmp(&specificity(b, topic)))
    else {
        return false;
    };
    let agg = per_sub.entry(sub.topic.clone()).or_default();
    agg.count += 1;
    if is_new {
        agg.topics += 1;
    }
    agg.last_seen_ms = agg.last_seen_ms.max(ts_ms);
    true
}

/// 构建某连接的订阅树。`subs` 是该连接的订阅；`stats` 是该连接的实际主题统计；
/// `per_sub` 是每订阅的权威聚合（见 [`bump_per_sub`]），缺失时退回明细聚合。
pub fn build_topic_tree(
    subs: &[Subscription],
    stats: Option<&TopicStats>,
    per_sub: Option<&HashMap<String, SubAgg>>,
) -> Vec<TopicTreeNode> {
    let mut root = Builder::default();
    for sub in subs {
        if sub.topic.is_empty() {
            continue;
        }
        root.insert(sub);
    }

    let mut attached: HashMap<String, Attach> = HashMap::new();
    if let Some(stats) = stats {
        for observed in stats.iter() {
            let Some(sub) = best_subscription(subs, &observed.topic) else {
                continue;
            };
            let entry = attached.entry(sub.topic.clone()).or_default();
            if sub.topic == observed.topic {
                entry.self_topic = Some(observed.clone());
            } else {
                entry.children.push(observed.clone());
            }
        }
    }
    if let Some(per) = per_sub {
        for sub in subs {
            if let Some(agg) = per.get(&sub.topic) {
                let entry = attached.entry(sub.topic.clone()).or_default();
                entry.auth_count = Some(entry.auth_count.unwrap_or(0).max(agg.count));
                entry.auth_last_seen = Some(match entry.auth_last_seen {
                    Some(t) => t.max(agg.last_seen_ms),
                    None => agg.last_seen_ms,
                });
            }
        }
    }

    let mut roots: Vec<TopicTreeNode> = root
        .children
        .into_values()
        .map(|child| child.into_node(None, &mut attached))
        .collect();
    sort_nodes(&mut roots);
    roots
}

/// 一个具体主题只归给最能解释它的订阅：启用优先 → 精确匹配 → 层数多 → 字面层多。
fn best_subscription<'a>(subs: &'a [Subscription], topic: &str) -> Option<&'a Subscription> {
    subs.iter()
        .filter(|s| s.enabled && topic_matches(&s.topic, topic))
        .max_by(|a, b| specificity(a, topic).cmp(&specificity(b, topic)))
}

fn specificity(sub: &Subscription, topic: &str) -> (u8, usize, usize) {
    let exact = (sub.topic == topic) as u8;
    let segs = sub.topic.split('/').count();
    let literals = sub
        .topic
        .split('/')
        .filter(|s| *s != "+" && *s != "#")
        .count();
    (exact, segs, literals)
}

#[derive(Default)]
struct Builder {
    segment: String,
    subscription: Option<Subscription>,
    children: BTreeMap<String, Builder>,
}

impl Builder {
    fn insert(&mut self, sub: &Subscription) {
        let mut node = self;
        for segment in sub.topic.split('/') {
            node = node
                .children
                .entry(segment.to_string())
                .or_insert_with(|| Builder {
                    segment: segment.to_string(),
                    ..Default::default()
                });
        }
        node.subscription = Some(sub.clone());
    }

    fn into_node(
        self,
        parent_path: Option<String>,
        attached: &mut HashMap<String, Attach>,
    ) -> TopicTreeNode {
        // 顶层节点没有父路径；其余节点必须连父路径一起拼接，即使父路径是
        // 空串（以 '/' 开头的主题首段为空），否则 "/charging" 会被拼成
        // "charging"，前缀过滤与统计归属都会失配。
        let path = match parent_path {
            None => self.segment.clone(),
            Some(parent) => format!("{parent}/{}", self.segment),
        };
        let mut attach = attached.remove(&path).unwrap_or_default();
        attach
            .children
            .sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.topic.cmp(&b.topic)));
        let mut children: Vec<TopicTreeNode> = self
            .children
            .into_values()
            .map(|child| child.into_node(Some(path.clone()), attached))
            .collect();
        sort_nodes(&mut children);

        let mut count = attach.self_topic.as_ref().map_or(0, |o| o.count);
        let mut rate = attach.self_topic.as_ref().map_or(0.0, |o| o.rate);
        let mut last_seen = attach.self_topic.as_ref().map(|o| o.last_seen_ms);
        for o in &attach.children {
            count += o.count;
            rate += o.rate;
            last_seen = Some(last_seen.map_or(o.last_seen_ms, |t| t.max(o.last_seen_ms)));
        }
        for child in &children {
            count += child.count;
            rate += child.rate;
            if let Some(t) = child.last_seen_ms {
                last_seen = Some(last_seen.map_or(t, |cur| cur.max(t)));
            }
        }
        // 权威聚合优先：明细被 LRU 淘汰后，节点计数与最近时间仍保持精确
        if let Some(c) = attach.auth_count {
            count = count.max(c);
        }
        if let Some(t) = attach.auth_last_seen {
            last_seen = Some(last_seen.map_or(t, |cur| cur.max(t)));
        }

        TopicTreeNode {
            segment: self.segment,
            path,
            subscription: self.subscription,
            observed_self: attach.self_topic,
            observed_children: attach.children,
            children,
            count,
            rate,
            last_seen_ms: last_seen,
        }
    }
}

#[derive(Default)]
struct Attach {
    self_topic: Option<ObservedTopic>,
    children: Vec<ObservedTopic>,
    /// 每订阅权威聚合（per_sub 注入）：计数不随明细 LRU 淘汰失真。
    auth_count: Option<u64>,
    auth_last_seen: Option<i64>,
}

fn sort_nodes(nodes: &mut [TopicTreeNode]) {
    nodes.sort_by(|a, b| {
        let rank = |s: &str| match s {
            "+" => 1u8,
            "#" => 2,
            _ => 0,
        };
        (rank(&a.segment), &a.segment).cmp(&(rank(&b.segment), &b.segment))
    });
}

/// MQTT 主题过滤器匹配：`+` 匹配单层，`#` 匹配本层及以下（可匹配父级本身）。
pub fn topic_matches(filter: &str, topic: &str) -> bool {
    let mut t = topic.split('/');
    for f in filter.split('/') {
        if f == "#" {
            return true;
        }
        match t.next() {
            Some(tp) if f == "+" || f == tp => {}
            _ => return false,
        }
    }
    t.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sub(topic: &str) -> Subscription {
        Subscription::new("c1", topic, 0)
    }

    #[test]
    fn tree_groups_segments_and_aggregates_traffic() {
        let subs = vec![sub("factory/+/status")];
        let mut stats = TopicStats::default();
        stats.record("factory/a/status", 1_000);
        stats.record("factory/a/status", 1_100);
        stats.record("factory/b/status", 1_200);

        let roots = build_topic_tree(&subs, Some(&stats), None);
        assert_eq!(roots.len(), 1);
        let factory = &roots[0];
        assert_eq!(factory.segment, "factory");
        assert_eq!(factory.count, 3, "前缀节点应聚合子树流量");
        let plus = &factory.children[0];
        assert_eq!(plus.segment, "+");
        let status = &plus.children[0];
        assert_eq!(status.segment, "status");
        assert!(status.subscription.is_some());
        assert_eq!(status.count, 3);
        assert_eq!(status.observed_children.len(), 2);
        assert_eq!(status.observed_children[0].topic, "factory/a/status");
        assert_eq!(status.observed_children[0].count, 2);
    }

    #[test]
    fn most_specific_subscription_owns_topic() {
        let subs = vec![sub("a/#"), sub("a/b")];
        let mut stats = TopicStats::default();
        stats.record("a/b", 1_000);
        stats.record("a/b/c", 1_000);

        let roots = build_topic_tree(&subs, Some(&stats), None);
        let a = &roots[0];
        let hash = a
            .children
            .iter()
            .find(|n| n.segment == "#")
            .expect("# 节点");
        let b = a
            .children
            .iter()
            .find(|n| n.segment == "b")
            .expect("b 节点");
        assert_eq!(b.observed_self.as_ref().map(|o| o.count), Some(1));
        assert!(
            hash.observed_children.iter().all(|o| o.topic != "a/b"),
            "精确订阅拥有的主题不应再挂到 a/# 下"
        );
        assert_eq!(hash.observed_children.len(), 1);
        assert_eq!(hash.observed_children[0].topic, "a/b/c");
        assert_eq!(a.count, 2);
    }

    #[test]
    fn unmatched_topic_is_ignored() {
        let subs = vec![sub("a/+")];
        let mut stats = TopicStats::default();
        stats.record("b/c", 1_000);
        let roots = build_topic_tree(&subs, Some(&stats), None);
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].count, 0);
        assert!(roots[0].children[0].observed_children.is_empty());
    }

    #[test]
    fn disabled_subscription_does_not_own_traffic() {
        let mut disabled = sub("a/#");
        disabled.enabled = false;
        let subs = vec![disabled];
        let mut stats = TopicStats::default();
        stats.record("a/b", 1_000);
        let roots = build_topic_tree(&subs, Some(&stats), None);
        assert_eq!(roots[0].count, 0);
    }

    #[test]
    fn stats_counts_rate_and_evicts_least_recent() {
        let mut stats = TopicStats::default();
        stats.record("a/1", 1_000);
        stats.record("a/1", 1_500);
        let first = stats.get("a/1").unwrap();
        assert_eq!(first.count, 2);
        assert_eq!(first.last_seen_ms, 1_500);

        for i in 0..(MAX_OBSERVED_TOPICS + 10) {
            stats.record(&format!("t/{i}"), 2_000 + i as i64);
        }
        assert_eq!(stats.len(), MAX_OBSERVED_TOPICS);
        assert!(stats.get("a/1").is_none(), "最久未出现的主题应被淘汰");
        assert!(
            stats
                .get(&format!("t/{}", MAX_OBSERVED_TOPICS + 9))
                .is_some()
        );
    }

    #[test]
    fn wildcard_segments_sort_after_literals() {
        let subs = vec![sub("a/+/c"), sub("a/b/c"), sub("a/#")];
        let roots = build_topic_tree(&subs, None, None);
        let names: Vec<&str> = roots[0]
            .children
            .iter()
            .map(|n| n.segment.as_str())
            .collect();
        assert_eq!(names, vec!["b", "+", "#"]);
    }

    // 以 '/' 开头的主题在按层级拆分时首段是空字符串。路径拼接若把空首段
    // 丢掉，前缀行会生成 `charging/#` 这类过滤器——点击后过滤不到任何
    // `/charging/...` 消息，消息流表现为「没有匹配的消息」。
    #[test]
    fn leading_slash_topics_keep_root_segment_in_paths() {
        let subs = vec![sub("/charging/c2s/"), sub("/charging/s2c/")];
        let roots = build_topic_tree(&subs, None, None);
        let root = roots
            .iter()
            .find(|n| n.segment.is_empty())
            .expect("以 '/' 开头的订阅应有空首段根节点");
        assert_eq!(root.path, "");
        let charging = root
            .children
            .iter()
            .find(|n| n.segment == "charging")
            .expect("charging 前缀节点");
        assert_eq!(charging.path, "/charging");
        assert!(topic_matches(
            &format!("{}/#", charging.path),
            "/charging/c2s/867591089250377"
        ));
    }

    #[test]
    fn trailing_slash_subscription_path_equals_topic() {
        let subs = vec![sub("/charging/c2s/")];
        let roots = build_topic_tree(&subs, None, None);
        let mut node = &roots[0];
        while let Some(child) = node.children.first() {
            node = child;
        }
        assert_eq!(node.path, "/charging/c2s/");
        assert_eq!(node.subscription.as_ref().unwrap().topic, "/charging/c2s/");
    }

    // 空段只在首尾斜杠处出现：根节点与 `/topic/` 订阅的尾节点。渲染层若直接
    // 用 segment 作标签，会得到一行只有颜色/启停/编辑/退订按钮、没有文字的
    // “幽灵行”。统一显示为 `/`。
    #[test]
    fn empty_segments_display_as_slash() {
        let subs = vec![sub("/charging/c2s/")];
        let roots = build_topic_tree(&subs, None, None);
        let root = &roots[0];
        assert!(root.segment.is_empty());
        assert_eq!(root.display_segment(), "/");
        let mut node = root;
        while let Some(child) = node.children.first() {
            node = child;
        }
        assert!(node.segment.is_empty());
        assert_eq!(node.display_segment(), "/");
        assert_eq!(node.path, "/charging/c2s/");

        let normal = build_topic_tree(&[sub("/charging/c2s")], None, None);
        assert_eq!(normal[0].display_segment(), "/");
        assert_eq!(normal[0].children[0].display_segment(), "charging");
    }

    // `/#` 的订阅节点路径必须等于订阅过滤器，否则统计归属按 topic 找不到
    // 对应节点，实际主题不会挂到 `#` 下（流量徽标与计数丢失）。
    #[test]
    fn hash_subscription_attaches_observed_topics() {
        let subs = vec![sub("/#")];
        let mut stats = TopicStats::default();
        stats.record("/locker/c2s/heartbeat", 1_000);
        let roots = build_topic_tree(&subs, Some(&stats), None);
        let root = roots.iter().find(|n| n.segment.is_empty()).unwrap();
        let hash = root.children.iter().find(|n| n.segment == "#").unwrap();
        assert_eq!(hash.path, "/#");
        assert_eq!(hash.observed_children.len(), 1);
        assert_eq!(hash.count, 1);
    }
}

#[cfg(test)]
mod takeover_flood_tests {
    use super::*;

    fn sub(topic: &str) -> Subscription {
        Subscription::new("c1", topic, 0)
    }

    /// 用户实测场景复现：订阅 /#，洪峰推送数百个带前导斜杠的具体主题。
    /// 权威聚合保证：明细被 LRU 淘汰后计数仍精确（修复前 count=500 < 600）。
    #[test]
    fn hash_subscription_with_leading_slash_flood() {
        let subs = vec![sub("/#")];
        let mut stats = TopicStats::default();
        let mut per_sub = HashMap::new();
        // 5100 个不同主题（超过 MAX_OBSERVED_TOPICS=5000），模拟洪峰触发 LRU
        for i in 0..5100 {
            let topic = format!("/locker/s2c/sync/face/f_x{i}");
            let ts = 1_000 + i as i64;
            let is_new = stats.record(&topic, ts);
            assert!(bump_per_sub(&subs, "c1", &mut per_sub, &topic, ts, is_new));
        }
        let roots = build_topic_tree(&subs, Some(&stats), Some(&per_sub));
        let root = roots.iter().find(|n| n.segment.is_empty()).expect("根节点");
        let hash = root
            .children
            .iter()
            .find(|n| n.segment == "#")
            .expect("# 节点");
        assert_eq!(hash.path, "/#");
        assert_eq!(hash.observed_children.len(), 5_000, "明细 LRU 上限 5000");
        assert_eq!(hash.count, 5_100, "权威聚合：计数不随明细淘汰失真");
        assert_eq!(hash.count, root.count);
        assert_eq!(per_sub["/#"].topics, 5_100, "不同主题数含已淘汰明细");
        assert!(hash.observed_children[0].count >= hash.observed_children[1].count);
    }

    /// /# 与 /locker/# 重叠订阅：主题应归给更具体的 /locker/#，
    /// /# 只保留其他顶层流量；两边的权威聚合互不串账。
    #[test]
    fn overlapping_hash_subscription_specificity() {
        let subs = vec![sub("/#"), sub("/locker/#")];
        let mut stats = TopicStats::default();
        let mut per_sub = HashMap::new();
        for (topic, ts) in [("/locker/s2c/x", 1_000), ("/other/y", 1_100)] {
            let is_new = stats.record(topic, ts);
            assert!(bump_per_sub(&subs, "c1", &mut per_sub, topic, ts, is_new));
        }
        let roots = build_topic_tree(&subs, Some(&stats), Some(&per_sub));
        let root = roots.iter().find(|n| n.segment.is_empty()).unwrap();
        let hash = root.children.iter().find(|n| n.segment == "#").unwrap();
        let locker = root
            .children
            .iter()
            .find(|n| n.segment == "locker")
            .unwrap();
        assert_eq!(hash.observed_children.len(), 1, "/other/y 归 /#");
        assert!(hash.observed_children[0].topic == "/other/y");
        let locker_hash = locker.children.iter().find(|n| n.segment == "#").unwrap();
        assert_eq!(
            locker_hash.observed_children.len(),
            1,
            "/locker/s2c/x 归 /locker/#"
        );
        assert_eq!(per_sub["/#"].count, 1);
        assert_eq!(per_sub["/locker/#"].count, 1);
    }
}
