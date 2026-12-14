//! 订阅树：订阅过滤器与实际收到的主题共用一棵按 `/` 分层的树。
//!
//! - [`TopicStats`]：每连接实际收到的主题，按层级存成 trie。每个层级节点的
//!   条数是子树合计；明细超限时把最久未活跃的明细折叠进其父层级——
//!   只并计数、不丢数。
//! - [`build_topic_tree`]：纯函数，把订阅过滤器插进同一棵层级树，输出可渲染的树。
//!
//! 过滤器的字面段与主题的同名段共用节点（订阅 `/dmg` 与主题 `/dmg/ota/x`
//! 汇合在 `dmg`），`+`/`#` 是独立的段。订阅 `/#` 收到的主题因此按自身层级
//! 长在树里，而不是堆在 `#` 下面；订阅与它没覆盖到的流量在树上并列，
//! 「`/locker/s2c/` 只匹配它自己」这类层级语义一眼可见。
//!
//! 订阅的条数按**匹配**计数：一条消息对所有启用的匹配订阅各记一次
//! （见 [`bump_per_sub`]），重叠订阅互不挤占，也不参与上级层级的合计。

use std::collections::{BTreeMap, HashMap};
use std::str::Split;

use super::Subscription;

/// 每连接最多保留多少个主题明细；超出后把最久未活跃的明细折叠进其父层级。
pub const MAX_OBSERVED_TOPICS: usize = 5000;

/// 层级节点数上限：随机主题洪峰会不断造出新前缀。超过后先把最久的折叠节点
/// 并入上级，再不够就折掉一半明细，仍不够则整棵树折回根——内存有界、条数不丢。
/// 取值保证 5000 个明细在约 12 层以内不会被这条上限误伤。
pub const MAX_TOPIC_NODES: usize = 60_000;

/// 参与建树的最大层级数；更深的主题只把条数记在根上（递归下行有栈深度上限）。
pub const MAX_TOPIC_DEPTH: usize = 128;

/// 流量合计：订阅的匹配数，或折叠进某层级的明细。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubAgg {
    pub count: u64,
    /// 不同主题数。明细折叠后同一主题再出现会再计一次，属近似值。
    pub topics: u32,
    pub last_seen_ms: i64,
}

impl SubAgg {
    fn absorb(&mut self, other: &SubAgg) {
        self.count += other.count;
        self.topics += other.topics;
        self.last_seen_ms = self.last_seen_ms.max(other.last_seen_ms);
    }
}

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

impl ObservedTopic {
    fn new(topic: &str, ts_ms: i64, touch: u64) -> Self {
        Self {
            topic: topic.to_string(),
            count: 0,
            last_seen_ms: ts_ms,
            rate: 0.0,
            bucket_start_ms: ts_ms,
            bucket_count: 0,
            last_touch: touch,
        }
    }

    /// 记一条到达：累加条数并滚动约 1 秒的速率桶，返回速率的增量。
    fn tick(&mut self, ts_ms: i64, touch: u64) -> f32 {
        let before = self.rate;
        self.count += 1;
        self.last_seen_ms = ts_ms;
        self.last_touch = touch;
        let elapsed = ts_ms.saturating_sub(self.bucket_start_ms);
        if elapsed >= 1000 {
            self.rate = self.bucket_count as f32 * 1000.0 / elapsed as f32;
            self.bucket_start_ms = ts_ms;
            self.bucket_count = 0;
        }
        self.bucket_count += 1;
        self.rate - before
    }
}

/// 主题层级 trie 的一个节点，代表一个主题前缀。
#[derive(Debug, Clone, Default)]
struct StatNode {
    /// 恰好以本节点路径为完整主题收到的消息明细。
    own: Option<ObservedTopic>,
    /// 折叠进本节点的后代明细合计（淘汰产物，不可再展开）。
    folded: Option<SubAgg>,
    /// 子层级；有序表让构建树时不必再排序。
    children: BTreeMap<Box<str>, StatNode>,
    /// 子树合计（明细 + 折叠），不随明细折叠失真。
    total: u64,
    /// 子树速率合计。
    rate: f32,
    last_seen_ms: i64,
    /// 最近一次活跃的内部序号，折叠时据此挑最旧的明细。
    last_touch: u64,
}

impl StatNode {
    /// 只剩折叠合计的节点：可以并入上级。
    fn is_folded_only(&self) -> bool {
        self.own.is_none() && self.children.is_empty() && self.folded.is_some()
    }

    fn is_empty(&self) -> bool {
        self.own.is_none() && self.folded.is_none() && self.children.is_empty()
    }
}

/// 每连接实际收到的主题，按层级存放。
#[derive(Debug, Clone, Default)]
pub struct TopicStats {
    root: StatNode,
    tick: u64,
    /// 仍保留明细的主题数。
    leaves: usize,
    /// trie 节点数（不含根）。
    nodes: usize,
}

impl TopicStats {
    /// 记录一条收到的消息。通配符不是具体主题，直接忽略。
    /// 返回该主题是否首次出现（调用方据此维护每订阅的主题数）。
    pub fn record(&mut self, topic: &str, ts_ms: i64) -> bool {
        if topic.is_empty() || topic.contains('+') || topic.contains('#') {
            return false;
        }
        self.tick += 1;
        let touch = self.tick;
        // 层级过深的主题不建节点，条数记在根的折叠合计里，总数不丢
        if topic.matches('/').count() >= MAX_TOPIC_DEPTH {
            self.root.total += 1;
            self.root.last_seen_ms = ts_ms;
            self.root.last_touch = touch;
            let agg = self.root.folded.get_or_insert_with(SubAgg::default);
            agg.count += 1;
            agg.last_seen_ms = agg.last_seen_ms.max(ts_ms);
            return false;
        }
        let (is_new, _) = Self::record_in(
            &mut self.root,
            &mut topic.split('/'),
            topic,
            ts_ms,
            touch,
            &mut self.nodes,
        );
        if is_new {
            self.leaves += 1;
            if self.leaves > MAX_OBSERVED_TOPICS {
                self.fold_to(MAX_OBSERVED_TOPICS / 4 * 3);
            }
            if self.nodes > MAX_TOPIC_NODES {
                self.collapse_folded();
                if self.nodes > MAX_TOPIC_NODES {
                    self.fold_to(self.leaves / 2);
                }
                if self.nodes > MAX_TOPIC_NODES {
                    self.fold_everything();
                }
            }
        }
        is_new
    }

    pub fn get(&self, topic: &str) -> Option<&ObservedTopic> {
        let mut node = &self.root;
        for seg in topic.split('/') {
            node = node.children.get(seg)?;
        }
        node.own.as_ref()
    }

    /// 仍保留明细的主题数。
    pub fn len(&self) -> usize {
        self.leaves
    }

    pub fn is_empty(&self) -> bool {
        self.root.total == 0
    }

    /// 收到的消息总数（含已折叠的明细）。
    pub fn total(&self) -> u64 {
        self.root.total
    }

    /// 直接记在根上、不属于任何层级的流量：超深主题，或前缀碎到极点时
    /// 整棵树折回根的产物。条数不丢，但只能作为一条提示展示。
    pub fn root_folded(&self) -> Option<&SubAgg> {
        self.root.folded.as_ref().filter(|f| f.count > 0)
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// 沿路径下行，逐层累加合计；返回（是否首次出现，子树速率合计的增量）。
    fn record_in(
        node: &mut StatNode,
        segs: &mut Split<'_, char>,
        topic: &str,
        ts_ms: i64,
        touch: u64,
        nodes: &mut usize,
    ) -> (bool, f32) {
        node.total += 1;
        node.last_seen_ms = ts_ms;
        node.last_touch = touch;
        let Some(seg) = segs.next() else {
            let is_new = node.own.is_none();
            let delta = node
                .own
                .get_or_insert_with(|| ObservedTopic::new(topic, ts_ms, touch))
                .tick(ts_ms, touch);
            node.rate += delta;
            return (is_new, delta);
        };
        let child = match node.children.get_mut(seg) {
            Some(child) => child,
            None => {
                *nodes += 1;
                node.children.entry(Box::from(seg)).or_default()
            }
        };
        let result = Self::record_in(child, segs, topic, ts_ms, touch, nodes);
        node.rate += result.1;
        result
    }

    /// 把最久未活跃的明细折叠进其父层级，直到明细数不超过 `keep`。
    /// 折叠只把条数并进父节点的 `folded`，各级合计不变。
    fn fold_to(&mut self, keep: usize) {
        let excess = self.leaves.saturating_sub(keep);
        if excess == 0 {
            return;
        }
        let mut touches = Vec::with_capacity(self.leaves);
        Self::collect_touches(&self.root, &mut touches);
        touches.sort_unstable();
        let Some(&cutoff) = touches.get(excess - 1) else {
            return;
        };
        let (folded, _) = Self::fold_up_to(&mut self.root, cutoff, &mut self.nodes);
        self.leaves -= folded;
    }

    fn collect_touches(node: &StatNode, out: &mut Vec<u64>) {
        if let Some(own) = &node.own {
            out.push(own.last_touch);
        }
        for child in node.children.values() {
            Self::collect_touches(child, out);
        }
    }

    /// 把活跃序号不超过 `cutoff` 的子节点明细折叠进本节点；
    /// 返回（折叠的明细数，随之移出速率合计的量）。
    fn fold_up_to(node: &mut StatNode, cutoff: u64, nodes: &mut usize) -> (usize, f32) {
        let mut folded = 0;
        let mut removed = 0.0;
        for child in node.children.values_mut() {
            let (inner, stale) = Self::fold_up_to(child, cutoff, nodes);
            folded += inner;
            removed += stale;
            if child.own.as_ref().is_some_and(|o| o.last_touch <= cutoff) {
                let own = child.own.take().expect("上面已判断存在");
                let agg = node.folded.get_or_insert_with(SubAgg::default);
                agg.count += own.count;
                agg.topics += 1;
                agg.last_seen_ms = agg.last_seen_ms.max(own.last_seen_ms);
                child.total -= own.count;
                child.rate -= own.rate;
                removed += own.rate;
                folded += 1;
            }
        }
        if folded > 0 {
            node.rate -= removed;
            // 折空的子层级一并摘掉
            let before = node.children.len();
            node.children.retain(|_, c| !c.is_empty());
            *nodes -= before - node.children.len();
        }
        (folded, removed)
    }

    /// 节点超限：把最久的纯折叠节点并入其上级（一级前缀随之丢失，条数不动）。
    fn collapse_folded(&mut self) {
        let excess = self.nodes.saturating_sub(MAX_TOPIC_NODES / 4 * 3);
        let mut touches = Vec::new();
        Self::collect_folded_touches(&self.root, &mut touches);
        touches.sort_unstable();
        // 纯折叠节点不够时就全部并入，避免留下注定无效的下一轮
        let cutoff = touches.get(excess - 1).copied().unwrap_or(u64::MAX);
        self.nodes -= Self::merge_folded_up_to(&mut self.root, cutoff);
    }

    fn collect_folded_touches(node: &StatNode, out: &mut Vec<u64>) {
        for child in node.children.values() {
            if child.is_folded_only() {
                out.push(child.last_touch);
            } else {
                Self::collect_folded_touches(child, out);
            }
        }
    }

    /// 把活跃序号不超过 `cutoff` 的纯折叠子节点并入本节点，返回并入的节点数。
    fn merge_folded_up_to(node: &mut StatNode, cutoff: u64) -> usize {
        let mut merged = 0;
        let mut gained = SubAgg::default();
        let mut mine = 0;
        for child in node.children.values_mut() {
            if child.is_folded_only() {
                if child.last_touch <= cutoff {
                    let agg = child.folded.take().expect("纯折叠节点");
                    child.total -= agg.count;
                    gained.absorb(&agg);
                    mine += 1;
                }
            } else {
                merged += Self::merge_folded_up_to(child, cutoff);
            }
        }
        if mine > 0 {
            node.folded
                .get_or_insert_with(SubAgg::default)
                .absorb(&gained);
            let before = node.children.len();
            node.children.retain(|_, c| !c.is_empty());
            mine = before - node.children.len();
        }
        merged + mine
    }

    /// 兜底：前缀碎到折叠节点也压不下去时，把整棵树折回根——
    /// 总数不丢，之后从空树重新积累。
    fn fold_everything(&mut self) {
        let kept = self.root.own.as_ref().map_or(0, |o| o.count);
        let folded_topics = self.leaves - self.root.own.is_some() as usize;
        let agg = self.root.folded.get_or_insert_with(SubAgg::default);
        // 折叠合计仍在根的子树内，根的 total 不变
        agg.count += self.root.total - kept;
        agg.topics += folded_topics as u32;
        agg.last_seen_ms = agg.last_seen_ms.max(self.root.last_seen_ms);
        self.root.children.clear();
        self.root.rate = self.root.own.as_ref().map_or(0.0, |o| o.rate);
        self.leaves = self.root.own.is_some() as usize;
        self.nodes = 0;
    }
}

/// 渲染用的树节点。`subscription` 有值表示该节点是一条订阅过滤器的终点；
/// 其余节点是主题层级（或恰好收到过的具体主题）。
#[derive(Debug, Clone)]
pub struct TopicTreeNode {
    pub segment: String,
    /// 从根到本节点的完整路径（订阅过滤器路径或主题前缀）。
    pub path: String,
    pub subscription: Option<Subscription>,
    /// 该订阅过滤器匹配到的消息合计。
    pub matched: Option<SubAgg>,
    /// 恰好以此路径为完整主题的明细。
    pub observed: Option<ObservedTopic>,
    /// 折叠进本节点的后代明细合计。
    pub folded: Option<SubAgg>,
    pub children: Vec<TopicTreeNode>,
    /// 子树内的总条数（明细 + 折叠）；订阅的匹配数不计入。
    pub total: u64,
    /// 子树速率合计。
    pub rate: f32,
    pub last_seen_ms: Option<i64>,
    /// 下方是否还有内容（子层级、折叠明细或更深的订阅）。
    pub has_children: bool,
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

/// 收到消息时给每个启用的匹配订阅各记一次（重叠订阅互不挤占）。
/// 无匹配订阅返回 false。`per_sub` 由调用方按 (连接, 订阅主题) 维护，
/// 是订阅节点条数的权威来源。
pub fn bump_per_sub(
    subs: &[Subscription],
    connection_id: &str,
    per_sub: &mut HashMap<String, SubAgg>,
    topic: &str,
    ts_ms: i64,
    is_new: bool,
) -> bool {
    let mut matched = false;
    for sub in subs
        .iter()
        .filter(|s| s.connection_id == connection_id && s.enabled && topic_matches(&s.topic, topic))
    {
        let agg = per_sub.entry(sub.topic.clone()).or_default();
        agg.count += 1;
        if is_new {
            agg.topics += 1;
        }
        agg.last_seen_ms = agg.last_seen_ms.max(ts_ms);
        matched = true;
    }
    matched
}

/// 匹配 `topic` 的启用订阅里最具体的一个（精确 → 层数多 → 字面层多），
/// 只用于给主题行着色；无匹配返回 None。
pub fn most_specific_subscription<'a>(
    subs: &'a [Subscription],
    topic: &str,
) -> Option<&'a Subscription> {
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

/// 构建某连接的订阅树。`subs` 是该连接的订阅；`stats` 是该连接的主题层级；
/// `per_sub` 是每订阅的匹配合计（见 [`bump_per_sub`]）。
/// `collapsed(path)` 为真的节点只带合计、不展开下级，构建开销与可见行数成正比。
pub fn build_topic_tree(
    subs: &[Subscription],
    stats: Option<&TopicStats>,
    per_sub: Option<&HashMap<String, SubAgg>>,
    collapsed: impl Fn(&str) -> bool,
) -> Vec<TopicTreeNode> {
    let mut root = Builder::default();
    if let Some(stats) = stats {
        root.absorb_children(&stats.root, None, &collapsed);
    }
    for sub in subs {
        if sub.topic.is_empty() {
            continue;
        }
        root.insert(sub);
    }
    let mut roots: Vec<TopicTreeNode> = root
        .children
        .into_values()
        .map(|child| child.into_node(None, per_sub))
        .collect();
    sort_nodes(&mut roots);
    roots
}

#[derive(Default)]
struct Builder {
    segment: String,
    subscription: Option<Subscription>,
    observed: Option<ObservedTopic>,
    folded: Option<SubAgg>,
    /// 感知子树合计（明细 + 折叠）。
    total: u64,
    rate: f32,
    last_seen_ms: Option<i64>,
    /// 下方还有感知到的内容（子层级或折叠明细）。
    more: bool,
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

    fn absorb_children(
        &mut self,
        stat: &StatNode,
        path: Option<&str>,
        collapsed: &impl Fn(&str) -> bool,
    ) {
        for (seg, child) in &stat.children {
            let child_path = match path {
                None => seg.to_string(),
                Some(parent) => format!("{parent}/{seg}"),
            };
            self.children
                .entry(seg.to_string())
                .or_insert_with(|| Builder {
                    segment: seg.to_string(),
                    ..Default::default()
                })
                .absorb(child, child_path, collapsed);
        }
    }

    /// 并入感知 trie 的一层；`collapsed(path)` 为真的节点只带合计、不展开下级。
    fn absorb(&mut self, stat: &StatNode, path: String, collapsed: &impl Fn(&str) -> bool) {
        self.observed = stat.own.clone();
        self.folded = stat.folded.clone();
        self.total = stat.total;
        self.rate = stat.rate;
        self.last_seen_ms = (stat.total > 0).then_some(stat.last_seen_ms);
        self.more = !stat.children.is_empty() || stat.folded.as_ref().is_some_and(|f| f.count > 0);
        if collapsed(&path) {
            return;
        }
        self.absorb_children(stat, Some(&path), collapsed);
    }

    fn into_node(
        self,
        parent_path: Option<&str>,
        per_sub: Option<&HashMap<String, SubAgg>>,
    ) -> TopicTreeNode {
        // 顶层节点没有父路径；其余节点必须连父路径一起拼接，即使父路径是
        // 空串（以 '/' 开头的主题首段为空），否则 "/charging" 会被拼成
        // "charging"，前缀过滤与统计归属都会失配。
        let path = match parent_path {
            None => self.segment.clone(),
            Some(parent) => format!("{parent}/{}", self.segment),
        };
        let mut children: Vec<TopicTreeNode> = self
            .children
            .into_values()
            .map(|child| child.into_node(Some(&path), per_sub))
            .collect();
        sort_nodes(&mut children);
        TopicTreeNode {
            segment: self.segment,
            path,
            matched: self
                .subscription
                .as_ref()
                .and_then(|s| per_sub.and_then(|p| p.get(&s.topic)))
                .cloned(),
            subscription: self.subscription,
            observed: self.observed,
            folded: self.folded,
            has_children: self.more || !children.is_empty(),
            children,
            total: self.total,
            rate: self.rate,
            last_seen_ms: self.last_seen_ms,
        }
    }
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

    /// 按路径在树里下钻，找不到直接 panic 并报出路径。
    fn at<'a>(roots: &'a [TopicTreeNode], path: &str) -> &'a TopicTreeNode {
        let mut segs = path.split('/');
        let first = segs.next().unwrap();
        let mut node = roots
            .iter()
            .find(|c| c.segment == first)
            .unwrap_or_else(|| panic!("树里没有 {path}"));
        for seg in segs {
            node = node
                .children
                .iter()
                .find(|c| c.segment == seg)
                .unwrap_or_else(|| panic!("树里没有 {path}"));
        }
        node
    }

    fn names(node: &TopicTreeNode) -> Vec<&str> {
        node.children.iter().map(|c| c.segment.as_str()).collect()
    }

    fn names_of(roots: &[TopicTreeNode]) -> Vec<&str> {
        roots.iter().map(|c| c.segment.as_str()).collect()
    }

    /// 树上所有存活明细的条数。
    fn live_count(roots: &[TopicTreeNode]) -> u64 {
        fn walk(node: &TopicTreeNode) -> u64 {
            node.observed.as_ref().map_or(0, |o| o.count)
                + node.children.iter().map(walk).sum::<u64>()
        }
        roots.iter().map(walk).sum()
    }

    /// 挂在树内各层级上的折叠合计。
    fn folded_in_tree(roots: &[TopicTreeNode]) -> u64 {
        fn walk(node: &TopicTreeNode) -> u64 {
            node.folded.as_ref().map_or(0, |f| f.count)
                + node.children.iter().map(walk).sum::<u64>()
        }
        roots.iter().map(walk).sum()
    }

    fn tree(subs: &[Subscription], stats: Option<&TopicStats>) -> Vec<TopicTreeNode> {
        build_topic_tree(subs, stats, None, |_| false)
    }

    /// 记一条消息并把流量记给匹配的订阅。
    fn hit(
        subs: &[Subscription],
        stats: &mut TopicStats,
        per_sub: &mut HashMap<String, SubAgg>,
        topic: &str,
        ts_ms: i64,
    ) {
        let is_new = stats.record(topic, ts_ms);
        bump_per_sub(subs, "c1", per_sub, topic, ts_ms, is_new);
    }

    #[test]
    fn tree_groups_segments_and_aggregates_traffic() {
        let subs = vec![sub("factory/+/status")];
        let mut stats = TopicStats::default();
        stats.record("factory/a/status", 1_000);
        stats.record("factory/a/status", 1_100);
        stats.record("factory/b/status", 1_200);

        let roots = tree(&subs, Some(&stats));
        assert_eq!(roots.len(), 1);
        let factory = &roots[0];
        assert_eq!(factory.segment, "factory");
        assert_eq!(factory.total, 3, "前缀节点应聚合子树流量");
        assert_eq!(names(factory), vec!["a", "b", "+"]);
        let status = at(&roots, "factory/a/status");
        assert_eq!(status.observed.as_ref().map(|o| o.count), Some(2));
        assert_eq!(status.children.len(), 0);
        // 通配订阅的节点仍在，明细长在字面层级里而不是挂在它下面
        let filter = at(&roots, "factory/+/status");
        assert!(filter.subscription.is_some());
        assert!(filter.observed.is_none());
        assert!(filter.children.is_empty());
    }

    #[test]
    fn exact_subscription_shows_own_count_and_keeps_deeper_traffic_separate() {
        let subs = vec![sub("a/#"), sub("a/b")];
        let mut stats = TopicStats::default();
        stats.record("a/b", 1_000);
        for i in 0..5 {
            stats.record("a/b/c", 1_100 + i);
        }

        let roots = tree(&subs, Some(&stats));
        let b = at(&roots, "a/b");
        assert!(b.subscription.is_some());
        assert_eq!(b.observed.as_ref().map(|o| o.count), Some(1));
        assert_eq!(names(b), vec!["c"], "更深的主题是它的下级，不算进 a/b 自己");
        assert_eq!(at(&roots, "a/b/c").total, 5);
        assert!(at(&roots, "a/#").children.is_empty());
        assert_eq!(at(&roots, "a").total, 6);
    }

    // 没有订阅覆盖的流量（CLI/MCP 会话订阅、刚退订的残留）同样是该连接
    // 收到的主题，照样长在树里。
    #[test]
    fn topic_without_matching_subscription_still_grows_tree() {
        let subs = vec![sub("a/+")];
        let mut stats = TopicStats::default();
        stats.record("b/c", 1_000);
        let roots = tree(&subs, Some(&stats));
        assert_eq!(
            at(&roots, "b/c").observed.as_ref().map(|o| o.count),
            Some(1)
        );
        assert!(at(&roots, "a/+").children.is_empty());
    }

    #[test]
    fn disabled_subscription_does_not_count_traffic() {
        let mut disabled = sub("a/#");
        disabled.enabled = false;
        let subs = vec![disabled];
        let mut stats = TopicStats::default();
        let mut per_sub = HashMap::new();
        hit(&subs, &mut stats, &mut per_sub, "a/b", 1_000);

        assert!(!per_sub.contains_key("a/#"), "停用的订阅不计流量");
        let roots = build_topic_tree(&subs, Some(&stats), Some(&per_sub), |_| false);
        assert!(at(&roots, "a/#").matched.is_none());
        assert_eq!(at(&roots, "a/b").total, 1);
    }

    #[test]
    fn stats_counts_rate_and_folds_oldest() {
        let mut stats = TopicStats::default();
        stats.record("a/1", 1_000);
        stats.record("a/1", 1_500);
        let first = stats.get("a/1").unwrap();
        assert_eq!(first.count, 2);
        assert_eq!(first.last_seen_ms, 1_500);

        let extra = MAX_OBSERVED_TOPICS + 10;
        for i in 0..extra {
            stats.record(&format!("t/{i}"), 2_000 + i as i64);
        }
        let keep = MAX_OBSERVED_TOPICS / 4 * 3;
        assert!(
            (keep..=MAX_OBSERVED_TOPICS).contains(&stats.len()),
            "明细数应回到水位与上限之间，实际 {}",
            stats.len()
        );
        assert!(stats.get("a/1").is_none(), "最久未出现的主题应被折叠");
        assert!(stats.get(&format!("t/{}", extra - 1)).is_some());
        assert_eq!(stats.total(), 2 + extra as u64, "折叠不丢条数");
    }

    #[test]
    fn wildcard_segments_sort_after_literals() {
        let subs = vec![sub("a/+/c"), sub("a/b/c"), sub("a/#")];
        let roots = tree(&subs, None);
        assert_eq!(names(&roots[0]), vec!["b", "+", "#"]);
    }

    // 以 '/' 开头的主题在按层级拆分时首段是空字符串。路径拼接若把空首段
    // 丢掉，前缀行会生成 `charging/#` 这类过滤器——点击后过滤不到任何
    // `/charging/...` 消息，消息流表现为「没有匹配的消息」。
    #[test]
    fn leading_slash_topics_keep_root_segment_in_paths() {
        let subs = vec![sub("/charging/c2s/"), sub("/charging/s2c/")];
        let roots = tree(&subs, None);
        let root = roots
            .iter()
            .find(|n| n.segment.is_empty())
            .expect("以 '/' 开头的订阅应有空首段根节点");
        assert_eq!(root.path, "");
        let charging = at(&roots, "/charging");
        assert_eq!(charging.path, "/charging");
        assert!(topic_matches(
            &format!("{}/#", charging.path),
            "/charging/c2s/867591089250377"
        ));
    }

    #[test]
    fn trailing_slash_subscription_path_equals_topic() {
        let subs = vec![sub("/charging/c2s/")];
        let roots = tree(&subs, None);
        let node = at(&roots, "/charging/c2s/");
        assert_eq!(node.path, "/charging/c2s/");
        assert_eq!(node.subscription.as_ref().unwrap().topic, "/charging/c2s/");
    }

    // 空段只在首尾斜杠处出现：根节点与 `/topic/` 订阅的尾节点。渲染层若直接
    // 用 segment 作标签，会得到一行只有颜色/启停/编辑/退订按钮、没有文字的
    // “幽灵行”。统一显示为 `/`。
    #[test]
    fn empty_segments_display_as_slash() {
        let subs = vec![sub("/charging/c2s/")];
        let roots = tree(&subs, None);
        let root = &roots[0];
        assert!(root.segment.is_empty());
        assert_eq!(root.display_segment(), "/");
        let node = at(&roots, "/charging/c2s/");
        assert!(node.segment.is_empty());
        assert_eq!(node.display_segment(), "/");
        assert_eq!(node.path, "/charging/c2s/");

        let normal = tree(&[sub("/charging/c2s")], None);
        assert_eq!(normal[0].display_segment(), "/");
        assert_eq!(normal[0].children[0].display_segment(), "charging");
    }

    // `/#` 的订阅节点路径必须等于订阅过滤器，否则点击订阅行过滤不到消息。
    #[test]
    fn hash_subscription_node_keeps_filter_path() {
        let subs = vec![sub("/#")];
        let mut stats = TopicStats::default();
        stats.record("/locker/c2s/heartbeat", 1_000);
        let roots = tree(&subs, Some(&stats));
        assert_eq!(at(&roots, "/#").path, "/#");
    }

    // 用户实测场景：订阅 /# 后收到一批带前导斜杠的主题。它们应按自身层级
    // 长成树（/ → locker → s2c → sync → face → f_002），而不是整串堆在
    // `#` 下面——后者在窄面板里每行都被截断成同一个前缀，根本分不清。
    #[test]
    fn hash_subscription_grows_real_topic_hierarchy() {
        let subs = vec![sub("/#")];
        let mut stats = TopicStats::default();
        let mut per_sub = HashMap::new();
        for (topic, ts) in [
            ("/locker/s2c/sync/face/f_002", 1_000),
            ("/locker/s2c/sync/face/f_003", 1_100),
            ("/dmg/ota/c2s/863742075583867", 1_200),
        ] {
            hit(&subs, &mut stats, &mut per_sub, topic, ts);
        }

        let roots = build_topic_tree(&subs, Some(&stats), Some(&per_sub), |_| false);
        assert_eq!(names(at(&roots, "")), vec!["dmg", "locker", "#"]);
        let face = at(&roots, "/locker/s2c/sync/face");
        assert_eq!(names(face), vec!["f_002", "f_003"]);
        assert_eq!(
            at(&roots, "/locker/s2c/sync/face/f_002")
                .observed
                .as_ref()
                .map(|o| o.count),
            Some(1)
        );
        assert_eq!(face.total, 2);
        assert_eq!(at(&roots, "").total, 3);
        let hash = at(&roots, "/#");
        assert!(hash.children.is_empty(), "明细不再挂在 # 下");
        assert_eq!(hash.matched.as_ref().map(|m| m.count), Some(3));
    }

    // 末尾的 `/` 是一层空段：`/locker/s2c/` 只匹配主题 /locker/s2c/ 本身。
    // 树把它和同级的 sync 层级并列画出来，用户不必懂协议也能看出
    // “这条订阅没盖住 /locker/s2c/sync/…”。
    #[test]
    fn trailing_slash_subscription_sits_beside_child_traffic() {
        let subs = vec![sub("/#"), sub("/locker/s2c/")];
        let mut stats = TopicStats::default();
        let mut per_sub = HashMap::new();
        hit(
            &subs,
            &mut stats,
            &mut per_sub,
            "/locker/s2c/sync/face/f_002",
            1_000,
        );

        let roots = build_topic_tree(&subs, Some(&stats), Some(&per_sub), |_| false);
        let s2c = at(&roots, "/locker/s2c");
        assert_eq!(names(s2c), vec!["", "sync"], "订阅的空段与 sync 层级并列");
        assert!(at(&roots, "/locker/s2c/").subscription.is_some());
        assert!(
            !per_sub.contains_key("/locker/s2c/"),
            "从未匹配到消息的订阅不产生条目"
        );
        assert_eq!(per_sub["/#"].count, 1);
        assert_eq!(s2c.total, 1);
    }

    // 重叠订阅各记各的匹配数，谁也不挤占谁；上级层级只算流量本身，不重复。
    #[test]
    fn overlapping_subscriptions_count_matches_independently() {
        let subs = vec![sub("/#"), sub("/locker/#")];
        let mut stats = TopicStats::default();
        let mut per_sub = HashMap::new();
        for (topic, ts) in [
            ("/locker/s2c/x", 1_000),
            ("/locker/s2c/y", 1_100),
            ("/other/z", 1_200),
        ] {
            hit(&subs, &mut stats, &mut per_sub, topic, ts);
        }

        let roots = build_topic_tree(&subs, Some(&stats), Some(&per_sub), |_| false);
        assert_eq!(per_sub["/#"].count, 3);
        assert_eq!(per_sub["/locker/#"].count, 2);
        assert_eq!(at(&roots, "").total, 3, "层级合计不因重叠订阅翻倍");
        assert_eq!(at(&roots, "/locker").total, 2);
        assert_eq!(
            at(&roots, "/locker/#").matched.as_ref().map(|m| m.count),
            Some(2)
        );
    }

    // 洪峰：5100 个不同主题超过明细上限。最旧的一批折叠进 face 层级，
    // face 与根的条数仍是精确的 5100。
    #[test]
    fn flood_keeps_totals_exact_after_folding() {
        let subs = vec![sub("/#")];
        let mut stats = TopicStats::default();
        let mut per_sub = HashMap::new();
        let n: u64 = 5_100;
        for i in 0..n {
            let topic = format!("/locker/s2c/sync/face/f_x{i}");
            let is_new = stats.record(&topic, 1_000 + i as i64);
            assert!(bump_per_sub(
                &subs,
                "c1",
                &mut per_sub,
                &topic,
                1_000 + i as i64,
                is_new
            ));
        }
        assert!((stats.len() as u64) < n, "超出上限的明细应被折叠");
        assert_eq!(stats.total(), n);

        let roots = build_topic_tree(&subs, Some(&stats), Some(&per_sub), |_| false);
        let face = at(&roots, "/locker/s2c/sync/face");
        let live: u64 = face
            .children
            .iter()
            .map(|c| c.observed.as_ref().map_or(0, |o| o.count))
            .sum();
        let folded = face.folded.as_ref().map_or(0, |f| f.count);
        assert!(folded > 0, "最旧的明细应折叠进 face 层级");
        assert_eq!(live + folded, n, "存活明细 + 折叠合计 = 总条数");
        assert_eq!(face.total, n);
        assert_eq!(at(&roots, "").total, n);
        assert_eq!(at(&roots, "/#").matched.as_ref().map(|m| m.count), Some(n));
        assert_eq!(per_sub["/#"].topics, n as u32);
    }

    // 折叠后同一主题再来消息：作为新明细重新长回来，条数接着涨、不回退。
    #[test]
    fn folded_topic_comes_back_and_keeps_counting() {
        let mut stats = TopicStats::default();
        for i in 0..(MAX_OBSERVED_TOPICS + 10) {
            stats.record(&format!("t/{i}"), 1_000 + i as i64);
        }
        assert!(stats.get("t/0").is_none());
        stats.record("t/0", 9_000);
        assert_eq!(stats.get("t/0").unwrap().count, 1);
        assert_eq!(stats.total(), (MAX_OBSERVED_TOPICS + 11) as u64);
        let roots = tree(&[], Some(&stats));
        assert_eq!(at(&roots, "t").total, (MAX_OBSERVED_TOPICS + 11) as u64);
    }

    // 随机前缀洪峰：节点数被压在上限内，条数一条不丢。
    #[test]
    fn random_topics_keep_node_count_bounded() {
        let mut stats = TopicStats::default();
        // 线性同余生成互不重复的 6 层主题，每个都是全新的前缀
        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
        let n: u64 = 40_000;
        for i in 0..n {
            let mut topic = String::new();
            for _ in 0..6 {
                seed = seed
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                topic.push_str(&format!("/s{}", (seed >> 33) % 1000));
            }
            stats.record(&topic, 1_000 + i as i64);
        }
        assert!(stats.nodes <= MAX_TOPIC_NODES, "节点数 {}", stats.nodes);
        assert!(stats.leaves <= MAX_OBSERVED_TOPICS);
        assert_eq!(stats.total(), n);

        let roots = tree(&[], Some(&stats));
        let sum: u64 = roots.iter().map(|r| r.total).sum();
        assert_eq!(sum, n, "根下各分支合计应等于总条数");
    }

    // 收起的节点只带合计、不展开下级：每帧构建的开销与可见行数成正比。
    #[test]
    fn collapsed_branch_keeps_total_without_descendants() {
        let mut stats = TopicStats::default();
        for i in 0..50 {
            stats.record(&format!("/locker/s2c/{i}"), 1_000 + i);
        }
        let folded = |path: &str| path == "/locker/s2c";
        let roots = build_topic_tree(&[], Some(&stats), None, folded);
        let s2c = at(&roots, "/locker/s2c");
        assert!(s2c.children.is_empty());
        assert!(s2c.has_children);
        assert_eq!(s2c.total, 50);
        assert_eq!(at(&roots, "/locker").children.len(), 1);
    }

    // 层级过深的主题不建节点（递归下行有栈上限），条数记在根上不丢，
    // 由 `root_folded` 单独对外展示。
    #[test]
    fn overly_deep_topic_counts_on_root_without_nodes() {
        let deep = format!("/x{}", "/y".repeat(MAX_TOPIC_DEPTH));
        let mut stats = TopicStats::default();
        stats.record(&deep, 1_000);
        stats.record("/normal/topic", 1_100);
        assert_eq!(stats.total(), 2);
        assert_eq!(stats.len(), 1);
        assert_eq!(stats.root_folded().map(|f| f.count), Some(1));
        let roots = tree(&[], Some(&stats));
        assert_eq!(names_of(&roots), vec![""]);
        assert_eq!(at(&roots, "/normal/topic").total, 1, "正常主题照常建树");
    }

    // 每个主题独占 16 层前缀：节点数远超上限。逐级降级只折叠最旧的明细，
    // 层级结构保留，条数一条不丢。
    #[test]
    fn deep_unique_prefixes_stay_bounded_and_keep_structure() {
        let mut stats = TopicStats::default();
        let n = MAX_OBSERVED_TOPICS + 20;
        for i in 0..n {
            let topic = format!("/p{i}{}", "/q".repeat(15));
            stats.record(&topic, 1_000 + i as i64);
        }
        let n = n as u64;
        assert!(stats.nodes <= MAX_TOPIC_NODES, "节点数 {}", stats.nodes);
        assert_eq!(stats.total(), n);

        let roots = tree(&[], Some(&stats));
        assert!(
            folded_in_tree(&roots) > 0,
            "超限后最旧的明细应折叠进其父层级"
        );
        assert_eq!(stats.root_folded(), None, "没到压不下去的地步，不该折回根");
        assert!(
            live_count(&roots) + folded_in_tree(&roots) == n,
            "存活明细 + 树内折叠 = 总条数"
        );
        let top = at(&roots, "");
        assert!(
            top.children.len() > 100,
            "一级前缀应保留在树上，实际 {} 个",
            top.children.len()
        );
        assert_eq!(top.total, n);
    }

    // 兜底路径：整棵树折回根，条数全部落到根的折叠合计上，树从空重新积累。
    #[test]
    fn folding_everything_keeps_count_and_empties_tree() {
        let mut stats = TopicStats::default();
        for i in 0..100 {
            stats.record(&format!("/a/b/{i}"), 1_000 + i);
            stats.record(&format!("/c/d/{i}"), 2_000 + i);
        }
        stats.fold_everything();
        assert_eq!(stats.total(), 200);
        assert_eq!(stats.len(), 0);
        assert_eq!(stats.nodes, 0);
        assert_eq!(stats.root_folded().map(|f| f.count), Some(200));
        assert!(!stats.is_empty(), "根仍有流量");
        assert!(tree(&[], Some(&stats)).is_empty(), "层级全部折掉");

        // 之后照常从空树积累
        stats.record("/new/topic", 9_000);
        assert_eq!(stats.total(), 201);
        assert_eq!(stats.len(), 1);
        assert_eq!(
            at(&tree(&[], Some(&stats)), "/new/topic")
                .observed
                .as_ref()
                .map(|o| o.count),
            Some(1)
        );
    }

    #[test]
    fn topic_matches_follows_mqtt_rules() {
        assert!(topic_matches("/#", "/a/b"));
        assert!(topic_matches("a/#", "a"));
        assert!(topic_matches("a/+/c", "a/b/c"));
        assert!(!topic_matches("a/+/c", "a/b/d"));
        assert!(!topic_matches("a/+", "a/b/c"));
        // 末尾斜杠是一层空段
        assert!(!topic_matches("/locker/s2c/", "/locker/s2c/sync"));
        assert!(topic_matches("/locker/s2c/", "/locker/s2c/"));
    }

    #[test]
    fn most_specific_subscription_picks_best_color_owner() {
        let subs = vec![sub("/#"), sub("/locker/#")];
        assert_eq!(
            most_specific_subscription(&subs, "/locker/s2c/x").map(|s| s.topic.as_str()),
            Some("/locker/#")
        );
        assert_eq!(
            most_specific_subscription(&subs, "/other/x").map(|s| s.topic.as_str()),
            Some("/#")
        );
        assert!(most_specific_subscription(&[], "/x").is_none());
    }
}
