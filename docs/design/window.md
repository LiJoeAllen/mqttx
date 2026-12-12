# 窗口与材质

窗口使用 gpui-kit 的 `TitleBar` 与 Windows 原生窗口管理；自定义了置顶
（`platform::set_topmost`）与材质开关（`platform::set_window_material`）。

## 材质（Mica）

Windows 11 22H2（内部版本 22621）及以上按设置启用 Mica
（`DWMSBT_MAINWINDOW`），其余系统保持纯色背景。判定与 gpui 平台层的
`DWMWA_SYSTEMBACKDROP_TYPE` 版本边界一致，应用侧独立读注册表
`CurrentBuildNumber` 复核——版本读取失败按不支持处理。

**能力全部来自 gpui 0.3.16 原生实现**：`Window::set_background_appearance`
运行时可切换（Opaque 分支会显式清掉 backdrop），Windows 渲染器的合成
交换链本身是 premultiplied alpha，半透明表面无需任何 hack。

### 表面色半透明化

Mica 只在表面有 alpha 的地方可见，因此 `theme::apply_material_tint`
在每次主题应用之后把五项"面"色降为半透明（浅色 0.85 / 深色 0.80）：

- `colors.background` / `colors.sidebar` / `colors.secondary`
- `colors.title_bar` / `colors.status_bar`

**保持实色**：文字、边框、popover / dialog / notification 浮层、badge、
图表底——浮层浮在材质之上必须是实的，否则可读性随壁纸漂移。

接线点（三处，均在主题重载之后调用，颜色重载即回实色，无需"关闭恢复"逻辑）：

1. 启动 `MqttXApp::new`（官方预设与 Linear 分派之后）
2. `save_settings`（含设置对话框的开关，即时生效）
3. 系统外观变化监听器（`observe_window_appearance`）

### 已知取舍

- 非 Opaque 外观下 gpui 关闭子像素（ClearType RGB）文字渲染，改灰阶——
  半透明表面的必然代价，文本清晰度仍达标。
- 半透明表面 + 浮层投影在部分 NVIDIA 环境可能出现亮色光晕（Argus 实测
  RTX 4080 SUPER / HDR off 观察到）；出现时在设置里关掉材质开关即可，
  这是开关存在的主要理由。
- alpha 值是"设置"语义（`Hsla::alpha`），重复应用幂等。

### 设置项

`settings.translucent_window`（默认开）。设置对话框仅在 Windows 显示该
开关；非 Windows 无此项。
