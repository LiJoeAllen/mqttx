# 颜色规范（骨架）

配色全部来自主题 JSON（`linear-theme.json` + `themes/*.json` 官方预设），
代码只引用语义 token，不硬编码颜色。

## 现状盘点（已存在于主题）

| 语义 | Token | 当前用法 |
|---|---|---|
| 品牌主色 | `primary` | 主按钮、接收方向强调 |
| 成功 | `success` | Connected 状态、发送方向 |
| 警告 | `warning` | Connecting、截断负载、retain |
| 危险 | `danger` | Error、断开按钮、删除确认 |
| 静音 | `muted` / `muted_foreground` | 次级文字、hover 底、空态 |
| 图表序列 | `chart.1`–`chart.5` | 曲线图 |
| 基础色板 | `base.red/green/blue/yellow/magenta/cyan`（+ light 变体） | 订阅色、QoS 色等编程取色 |

状态色唯一出口：`widgets::status_color` / `status_dot`（Disconnected→muted,
Connecting→warning, Connected→success, Error→danger）。新状态先扩这个函数。

## 待定规则（写新界面前先补这里）

- [ ] 图表序列（chart.1–5）与状态色是否需要区分语义（当前 chart 色板与状态色无关联规则）

## 已定规则（2026-12-12 补全）

### 订阅色（身份色，不随主题变）

订阅色是**消息的身份标识**，用独立 HSL 生成（`util.rs::hue_color`），
刻意不走主题 token——切主题后同一订阅必须仍是同一个颜色。

- **色环**：`PRESET_HUES` 10 色、30° 步进（0/30/60/120/160/200/240/270/300/330），
  跳过 90°/150°（黄绿/纯绿与背景融入度高）。手动选色 + 随机（uuid 取模 360°）。
- **明度分段**：固定 S=0.72；黄黄绿区（30–90°）L=0.44 防刺眼，蓝靛区
  （200–280°）L=0.60 防发黑，其余 L=0.52——保证浅/深主题下都可辨识。
- **取色优先级**（`pick_subscription_color`）：精确匹配的非通配订阅 >
  通配匹配的订阅；只考虑已启用且已设色的。无命中返回 None（消息不着色）。
- **着色范围**：消息行左侧 3px 色条、消息列表 topic 文字、订阅树色点。
  不污染负载预览、时间戳等元数据。

### 透明度约定

- **彩色 tint 底**：状态/强调的填充底一律 `色.alpha(0.12)`（状态徽标、
  选中消息行、元信息 chips、订阅过滤 chip）；warning 强调（retain、
  编辑态提示）用 `0.15`——警示需要比普通强调多一档存在感。
- **悬停**：实色 `muted`，不用 alpha（悬停要稳定可预期）。
- **选中态**：列表选中 `secondary`（实色）或 `accent.alpha(0.12)`（消息行）。
- **文字永远不直接压在 <30% alpha 的底上**；0.12 tint + 同色文字是
  唯一许可组合（tint 底 + 彩色文字 + 无边框 = 徽标样式）。

### 官方预设下的 `base.*`

`base.red/green/blue/yellow/magenta/cyan`（+ light 变体）按预设与明暗
映射到不同色阶（Linear 浅色=600 系，深色=400 系）。**不可假设具体色相
一致**——36 个官方预设各自定义。编程取色一律经语义键（`base.*` /
`status_color`），不写死色值。

### 对比度

- 次级文字只用 `muted_foreground`，两套主题下与背景的对比度由主题
  JSON 保证；新增预设若对比度不足属于预设问题，不在代码侧补偿。
- 彩色文字（状态、订阅色）依赖"实底或 0.12 tint"两种许可底；禁止
  彩色文字压彩色文字。
