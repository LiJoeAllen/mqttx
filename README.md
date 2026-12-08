# MQTTX — 基于 GPUI 的跨平台 MQTT 桌面客户端

使用 **Rust + [gpui-kit](https://github.com/longbridge/gpui-kit)**（基于 [GPUI](https://github.com/zed-industries/zed)）重写的 MQTT 调试客户端，对标官方 [MQTTX](https://mqttx.app)。
纯 Rust 实现：MQTT 引擎、数据持久化与原生 UI 同属一个轻量二进制，无 Electron/WebView 运行时。

> 早期 Tauri + Vue 实现已归档到 [`tauri-legacy`](../../archive/tauri-legacy.tar.gz) 分支，本项目仅维护 `gpui-app/` 原生实现。

## 功能特性

- **双协议支持** — MQTT 5.0 与 MQTT 3.1.1（[`rumqttc-next`](https://crates.io/crates/rumqttc-v5-next)）
- **多传输方式** — 明文 TCP、TLS、WebSocket(ws)、WebSocket over TLS(wss)，默认 rustls（aws-lc）
- **多连接管理** — 同时管理多个连接，侧边栏实时显示连接状态（未连接/连接中/已连接/错误），多标签页切换；连接分组（分组 chips 过滤 + 表单分组归属）
- **完整 MQTT 5 属性** — 用户属性（可视化键值对编辑器）、Content-Type、消息过期间隔、Response Topic、Correlation Data（连接/遗嘱/发布三处均支持）
- **发布 / 订阅** — QoS 0/1/2、Retain、遗嘱消息（Last Will）、订阅自动恢复（auto resubscribe）、断线自动重连（可配置最大重连次数与连接超时）
- **订阅增强** — 逗号/换行多主题批量订阅、订阅别名、颜色标签（消息按订阅着色）、启用/禁用、点击订阅过滤消息流、MQTT 5 订阅选项（订阅标识符 / No Local / Retain As Published / Retain Handling）
- **订阅树（流量感知）** — 订阅过滤器按 `/` 层级折叠展示；通配符订阅下自动挂载实际收到的具体主题，带条数 / 最近时间 / 约 1s 速率徽标；点击层级前缀、订阅或具体主题都能过滤消息流，重叠订阅按最具体者归属不重复计数
- **消息流** — 底部跟随的虚拟列表（单行 28px：时间/方向/主题/QoS/大小/负载预览），停在底部自动跟随、向上滚动不丢阅读位置、底部居中「回到最新」；点击消息在右侧详情面板查看完整报文（负载格式切换/复制/v5 属性），选中记录不随缓冲驱逐消失；「跟随最新」开关硬冻结列表，暂停期间新消息计数可见；全部/接收/发布过滤、主题/内容搜索、点击订阅过滤消息流、复制主题/负载/详情、清空历史（二次确认）
- **消息导出** — 当前过滤命中的消息一键导出 JSON（结构化留存）或 CSV（UTF-8 BOM，Excel 直开），不受渲染截断上限约束
- **收发统计** — 消息流顶栏实时显示累计收/发条数与最近 5 秒平均速率（msg/s），压测/联调时可直接观测吞吐
- **失败归因** — 连接失败弹出 toast 并在侧栏/工作区给出可操作提示（端口不通/域名解析失败/TLS 握手失败/鉴权被拒等分类），原始错误串完整保留在日志与 tooltip
- **一键体验** — 欢迎页与侧栏空态提供「连接公共 Broker」入口（broker.emqx.io 预设），零配置体验完整收发链路
- **负载预览** — 列表单行压平展示（最多 200 字符截断），JSON 美化只在详情面板按需计算；非文本负载提示切 Hex
- **连接导入 / 导出** — 原生文件对话框（rfd）导出/导入连接 JSON，按 id 去重
- **表单保护** — 编辑连接表单（20+ 字段）有未保存更改时，取消需二次确认、Esc 被拦截提示，关闭图标与点击遮罩两条绕过路径已移除
- **SSL/TLS 证书** — 自定义 CA、客户端证书/私钥（双向认证）、忽略 CA 校验
- **全局变量** — 发布主题与负载中使用 `{{变量名}}`，内置 `{{$ts}}`、`{{$ts_ms}}`、`{{$uuid}}`，用户属性同样参与渲染
- **负载格式** — Plaintext / JSON（发送前校验）/ Base64 / Hex
- **阿里云 IoT** — Token（GroupId@@@DeviceId + HMAC-SHA1 签名）与一机一密两种鉴权方式一键生成连接
- **连接测试** — 表单内握手测试（超时可配置），保存前验证连通性
- **日志面板** — 连接级事件日志（CONNACK/SUBACK/PUBACK/错误/重连等），按日落盘 `mqttx-YYYY-MM-DD.log`，设置内一键打开日志目录
- **快捷键** — `Ctrl+N` 新建连接、`Ctrl+,` 设置、`Ctrl+Shift+E` 导出、`Ctrl+Shift+I` 导入、`Ctrl+Shift+R` 资源监控、`Ctrl+Enter` 发送消息（全局生效）、`Ctrl+B` 收起/展开连接侧栏、`Ctrl+W` 关闭标签页、`Ctrl+Tab` / `Ctrl+Shift+Tab` 切换标签、`Ctrl+F` 聚焦消息过滤、`Enter` 提交订阅、`Esc` 退出编辑/清空输入；全部快捷键可在标题栏菜单「快捷键」速查
- **窗口记忆** — 窗口大小/位置与最大化状态随会话持久化，重启恢复；显示器变更后自动收敛回可见区域
- **抽屉式布局** — 连接侧栏（持久化，Ctrl+B）、订阅面板、底部发布面板均可一键收起为窄条抽屉，最大化消息流空间
- **国际化** — 中文 / English 双语界面，默认跟随系统语言，设置内可切换即时生效
- **无障碍** — 全部图标按钮带可访问名称（屏幕阅读器 / UIA 可识别），完整键盘操作路径
- **性能** — 消息预览（JSON 美化/截断）入缓冲时计算一次并随记录缓存，渲染热路径零重复解析
- **主题** — 默认 Linear 风格配色（近黑/纯白扁平底 + 靛蓝 #5e6ad2 主色，14px 紧凑排版、6px 圆角），另有 38 个 gpui-kit 官方预设可选（自带明暗两套），以及浅色 / 深色 / 跟随系统三档外观模式
- **设置** — 主题预设、外观模式、界面语言、消息缓存条数、时间戳毫秒、数据目录展示与打开、自动检查更新开关、关于页（版本 / 许可 / 检查并安装更新）
- **本地持久化** — 连接、订阅、预设、变量、设置以 JSON 存于系统数据目录

## 技术栈

| 层 | 技术 |
| --- | --- |
| UI | GPUI 0.3 + gpui-kit（gpui-component / gpui-base）0.13 |
| MQTT | rumqttc-v5-next 0.34 / rumqttc-v4-next 0.34（TCP/TLS/WS） |
| 异步 | 引擎跑在独立 tokio runtime，事件经 smol channel 泵回 UI 线程 |
| 持久化 | serde + serde_json，原子写（临时文件 + rename） |
| 其他 | chrono、dirs、uuid、hmac/sha1/base64（阿里云签名） |

## 目录结构

每个文件与目录单一职责；模块门面（`mod.rs`）只做聚合导出与再分派。

```
gpui-app/
├── Cargo.toml
├── src/
│   ├── main.rs              # 入口：Sentry 初始化、创建窗口、挂载 gpui-kit Root
│   ├── lib.rs               # 库导出（模型/引擎/UI 可被集成测试复用）
│   ├── model/               # 数据模型（纯数据层，不依赖 GPUI）
│   │   ├── mod.rs           #   门面：聚合导出 + 模型测试
│   │   ├── connection.rs    #   连接配置：协议/传输/遗嘱/TLS/会话参数
│   │   ├── subscription.rs  #   订阅条目与订阅选项
│   │   ├── message.rs       #   消息记录 + 条数/字节双预算环形缓冲
│   │   ├── publish.rs       #   发布参数与发布预设
│   │   ├── variable.rs      #   全局变量与 {{占位符}} 模板渲染
│   │   ├── log.rs           #   运行日志级别与条目
│   │   └── settings.rs      #   应用设置与主题偏好
│   ├── mqtt/                # MQTT 引擎（独立 tokio runtime）
│   │   ├── mod.rs           #   门面：EngineEvent / MqttEngine 连接生命周期
│   │   ├── tls.rs           #   rustls 配置与跳过校验
│   │   ├── v5.rs            #   MQTT 5.0 客户端构建与事件循环
│   │   └── v4.rs            #   MQTT 3.1.1 客户端构建与事件循环
│   ├── update/              # OTA 自更新（GitHub 主源 + Gitee 镜像兜底）
│   │   ├── mod.rs           #   门面：版本比较、资产命名约定
│   │   ├── check.rs         #   检查最新版本与资产挑选
│   │   ├── mode.rs          #   安装版/便携版运行模式判定
│   │   └── install.rs       #   下载暂存、sha256 校验；安装版 Setup 静默安装 / 便携版自替换
│   ├── store.rs             # JSON 持久化（损坏备份与 fsync）
│   ├── sysmon.rs            # 自身进程资源采样（CPU/内存/线程/句柄）
│   ├── platform.rs          # 平台窗口操作（Windows 置顶）
│   ├── aliyun.rs            # 阿里云 IoT 签名与连接生成
│   └── ui/
│       ├── mod.rs           # 界面层导出
│       ├── app/             # 应用外壳
│       │   ├── mod.rs       #   MqttXApp 状态、初始化与渲染分派
│       │   ├── events.rs    #   引擎事件 → 应用状态（消息/日志缓冲）
│       │   ├── actions.rs   #   连接/订阅/预设/设置等用户动作
│       │   ├── io.rs        #   连接配置导入导出
│       │   ├── theme.rs     #   Linear 风格主题应用
│       │   ├── titlebar.rs  #   标题栏（置顶钉子/主题切换/动作菜单）
│       │   ├── sidebar.rs   #   侧边栏（搜索/分组/连接列表）
│       │   └── main_area.rs #   标签页栏与内容装配
│       ├── connection_view/ # 连接工作区
│       │   ├── mod.rs       #   ConnectionView 状态与渲染分派
│       │   ├── subscribe.rs #   订阅表单/列表
│       │   ├── messages.rs  #   消息流、单条消息行与日志
│       │   ├── publish.rs   #   发布表单与发布预设
│       │   ├── vars.rs      #   模板变量面板
│       │   └── util.rs      #   topic 匹配/格式化纯函数
│       ├── connection_form.rs  # 新建/编辑连接表单
│       ├── dialogs/         # 模态对话框集合（设置/资源监控/发布预设/阿里云/变量/快捷键）
│       ├── widgets/         # 复用小组件（枚举下拉/键值对编辑器/字段行/状态指示）
│       └── logo.rs          # 品牌图标绘制
└── tests/
    └── engine_live.rs       # 真实 broker 端到端测试（默认 ignored）
```

## 构建与运行

前置：Rust（GPUI 0.3 + edition 2024 + let-chains 需要较新的工具链）。
本项目开发默认用 nightly；CI 的 test / lint job 用 GitHub 默认 stable
（1.88+ 即可编译：let-chains 与 edition 2024 均已进入 stable，本机实测
`+stable check --all-targets` 与 `+stable clippy -D warnings` 均通过）。

```bash
# 开发运行
cargo run -p mqttx-desktop

# 优化构建
cargo build --release -p mqttx-desktop
# 产物：target/release/mqttx(.exe)
```

> **Windows 上 release 构建需要 `fxc.exe`**（编译 GPUI 的 HLSL 着色器；debug
> 构建不编译着色器，所以只在 `--release` 才暴露）。gpui 的构建脚本取"版本号
> 最大"的已装 Windows SDK，而最新 SDK（10.0.28000+）已不再随附 fxc，构建会以
> 一句含糊的 `Failed to run fxc for quad_vertex: 系统找不到指定的文件` 失败。
> 本机若同时装了旧 SDK，显式指过去即可：
>
> ```powershell
> $env:GPUI_FXC_PATH = "D:\Windows Kits\10\bin\10.0.26100.0\x64\fxc.exe"
> cargo build --release -p mqttx-desktop
> ```

> 中国大陆网络下若 `index.crates.io` 不可达，仓库已提供仅作用于本工程的
> `.cargo/config.toml`（rsproxy 镜像）。

### 端到端连通性测试

测试默认 `#[ignore]`，需要外网：

```bash
MQTTX_LIVE=1 cargo test -p mqttx-desktop --test engine_live -- --ignored
```

会连接公共服务器 `broker.emqx.io:1883`，验证：

- MQTT 5.0 连接 → 订阅 → 发布 → 回环接收
- MQTT 3.1.1 连接握手

## 发布到 GitHub Releases

推送 `v*` tag 即触发 [.github/workflows/release.yml](.github/workflows/release.yml)：

1. 版本一致性校验：tag 必须等于 `v` + `gpui-app/Cargo.toml` 的版本，否则整条流水线失败
2. 单元测试（`--lib --tests`，集成测试只编译不执行）
3. Linux + Windows + macOS 三平台 release 构建（产物重命名为
   `mqttx-v<ver>-<target>-mqttx[.exe]` 并生成 `.sha256` 侧车；macOS 仅
   Apple Silicon）
4. Windows 额外用 Inno Setup 编译安装包
   `mqttx-v<ver>-x86_64-pc-windows-msvc-setup.exe`，同样生成 `.sha256` 侧车
5. 打包 7z（单条目，内部文件名 = 裸二进制名）并创建 GitHub Release，上传
   7z / 裸二进制 / Setup.exe / 各 `.sha256` 附件

> **应用内 OTA 只认 Release 附件**：便携版与 macOS/Linux 的主通道附件名为
> `mqttx-v<ver>-<triple>-mqttx[.exe].7z`（裸二进制供不识别 7z 的旧客户端 ≤v1.0.3
> 升级）；Windows 已安装版只认
> `mqttx-v<ver>-x86_64-pc-windows-msvc-setup.exe`。
>
> Setup.exe 不二次压缩：publish 打包 7z 时跳过 `*-setup.exe`，安装包按原样上传。
>
> macOS 产物未做签名/公证：浏览器下载后首次打开会被 Gatekeeper 拦截，需
> `xattr -d com.apple.quarantine <binary>`；应用内 OTA 自更新不走浏览器，无此问题。
>
> GitHub 侧发布历史自 v1.0.0 起独立开始；GitHub 侧仅 Windows 资产会镜像到 Gitee（见下节）。

## OTA 更新源与镜像兜底

应用内 OTA 的发现与下载都带多级兜底（`gpui-app/src/update/`）：

- **发现链**：GitHub API → GitHub Releases 页面 302 → Gitee 列表 API（免认证）→
  Gitee Releases 页面 302。GitHub 被限流（60 次/h/IP）或不可达时自动降级。
- **下载链**：发现源优先，随后按命名约定依次尝试 Gitee、GitCode 的
  `/releases/download/<tag>/<asset>`；每通道最多 3 次、断点续传（Range），
  垃圾响应由强制 sha256 校验兜底。
- **安装形态分派**：Windows 已安装版（按注册表卸载信息或 `unins000.exe` 识别）
  只下载 Setup.exe，并以 `/VERYSILENT /RELAUNCH=1` 静默升级；便携版与
  macOS/Linux 仍走 7z 自替换。已安装版找不到 Setup 资产时报
  「没有当前平台（…）的产物」，不回退 7z / 裸二进制，避免绕过安装器的版本簿记
  覆盖安装目录。
- Gitee 镜像 Release 由 [.workflow/tag-build.yml](.workflow/tag-build.yml) 在
  tag 推送时自动发布（需在 Gitee Go 参数设置里配置 `GITEE_TOKEN`）；Windows
  资产由 [.github/workflows/release.yml](.github/workflows/release.yml) 的
  `mirror-gitee` 作业镜像过去，需在 GitHub 仓库 Secrets 中配置 `GITEE_TOKEN`
  （缺省时该作业自动跳过）。GitCode API 强制认证，只作为下载的最后兜底，
  不做发现源。

## 验证与提交约定

- **UI 自动化验证**：gpui 的下拉弹层条目是自定义绘制的，UIA `FindAll(ListItem)`
  取不到文字，只能先用 `AutomationElement.FromPoint` 逐点探测条目矩形再点击。
  另需在同一进程树内启动应用与探测脚本——分离的后台进程会随启动器退出被回收。
- **无障碍**：纯图标按钮一律 `tooltip + accessibility_label` 成对出现；下拉经
  `widgets::named_select` 包一层，开关补 `accessibility_label`。传**已翻译**文案
  而非 key，好让 `ui::i18n` 的语言包覆盖率测试能扫到这些调用点。
- **提交范围**：Windows 上不要用 `git add -A` 兜底——`%SystemDrive%` 一类未展开的
  环境变量名会被当作字面目录名创建，`add -A` 会连带把系统缓存 `.db` 提交进历史。
  按路径 `git add`，提交前核对 `git status --porcelain`。

## 数据目录

| 平台 | 路径 |
| --- | --- |
| Windows | `%APPDATA%\MQTTX-GPUI` |
| macOS | `~/Library/Application Support/MQTTX-GPUI` |
| Linux | `~/.local/share/MQTTX-GPUI` |

刻意与官方 Electron MQTTX 的 `MQTTX/` 目录区分，互不影响。读取时容忍 UTF-8 BOM。

## 安装与卸载（Windows）

Windows 提供 Inno Setup 安装包（`mqttx-v<ver>-x86_64-pc-windows-msvc-setup.exe`）：

- **安装**：以当前用户身份安装到 `%LOCALAPPDATA%\Programs\MQTTX-GPUI`，全程无需
  管理员权限 / UAC；开始菜单新建 `MQTTX-GPUI` 文件夹，其中是 `MQTTX-GPUI.lnk`
  （快捷方式名和文件夹名都不带版本号），「应用和功能」里显示为
  `MQTTX-GPUI <版本>`（取根 `Cargo.toml` 的 `[workspace.package] version`）。
  安装身份独立于官方 Electron MQTTX，二者可并存、互不覆盖；便携版与安装版共用
  数据目录 `%APPDATA%\MQTTX-GPUI`，切换形态不丢连接与设置。
- **迁移提示**：安装器只管理 `%LOCALAPPDATA%\Programs\MQTTX-GPUI` 下的文件。
  此前从「下载」等目录直接运行便携版 exe 的用户需手动删除那个旧文件——它仍会
  自我更新，且与安装版共用 `%APPDATA%\MQTTX-GPUI` 数据目录。
- **升级**：安装版的 OTA 只经应用内下载新版 Setup.exe 静默覆盖安装（见上节）；
  便携版仍为解压 7z 自替换。
- **卸载**：从「应用和功能」卸载会移除程序文件、开始菜单快捷方式、卸载注册表项
  与 OTA 残留（`updates/` 目录、`.last-update-check`），用户数据默认保留。
  交互式卸载会询问是否同时删除数据；静默卸载可加 `/REMOVEDATA`
  （如 `unins000.exe /VERYSILENT /REMOVEDATA`）彻底删除 `%APPDATA%\MQTTX-GPUI`。
- **本地构建安装器**：需 Inno Setup >= 6.5；先
  `cargo build --release -p mqttx-desktop -p mqttx-cli`，再执行
  `ISCC.exe /DMyAppVersion=<ver> /DBinaryPath=<mqttx.exe 绝对路径> /DCliBinaryPath=<mqttx-cli.exe 绝对路径> /DSetupOutputDir=<输出目录> gpui-app\installer\mqttx.iss`。
  `/DMyAppVersion` 要传**不带 `v` 前缀**的裸版本号（如 `1.2.6`，不是 tag `v1.2.6`）：
  脚本的 `OutputBaseFilename` 自带 `mqttx-v` 前缀，多一个 `v` 会得到
  `mqttx-vv1.2.6-...setup.exe`，客户端按约定名找不到该资产。

## 命令行与 MCP

随安装包提供同目录的 `mqttx-cli.exe`（不修改 PATH）；也可从 Release 的
`mqttx-cli-v<ver>-<triple>.zip`（Windows）/ `.tar.gz`（Linux/macOS）单独解压使用。
它复用桌面端的数据目录与已保存连接，密码、CA/证书/私钥路径**不会**出现在 CLI/MCP
输出中。

```bash
mqttx-cli connections                     # 不需要 GUI
mqttx-cli connect "Local Broker"          # 需要 GUI 桥接
mqttx-cli status "Local Broker"
mqttx-cli sub "Local Broker" -t 'sensors/#' --json
mqttx-cli pub "Local Broker" -t sensors/temp -m '{"v":21.5}' --qos 1
```

- `pub`/`sub` 默认优先走运行中的 GUI（共享连接、消息环形缓冲与订阅），GUI 不在时
  自动退回无头会话；`--headless` / `--bridge` 可强制指定。无头会话会在 client id
  后追加 `-cli-<6hex>`，不会踢掉桌面端会话。
- CLI/MCP 的订阅是**会话内**的，不写入 GUI 的订阅列表；需要长期保留请在 GUI 中创建。
  订阅在断线重连后会自动恢复。
- 退出码：`0` 成功、`2` 用法错误、`3` 连接不存在/参数非法、`4` 桥接不可用、
  `5` broker/操作失败（含超时）、`6` 内部错误、`130` Ctrl-C。

### MCP

在 GUI「设置」中打开 **MCP / CLI bridge**（默认关闭）。桥接只监听 `127.0.0.1` 的
随机端口，每次启动生成一次性令牌，写入 `<数据目录>/mcp-bridge.json`（Unix 权限
`0600`）；关闭应用或关闭开关会删除该文件。MCP 客户端示例：

```json
{
  "mcpServers": {
    "mqttx": {
      "command": "C:\\Users\\<user>\\AppData\\Local\\Programs\\MQTTX-GPUI\\mqttx-cli.exe",
      "args": ["mcp"]
    }
  }
}
```

`mqttx-cli mcp` 启动时探测桥接：可用则所有工具走 GUI；不可用则整场会话使用无头
MQTT 会话（`--headless` 强制无头，`--bridge` 强制桥接并在缺失时失败）。工具包括
`list_connections`、`get_connection`、`connect`、`disconnect`、`connection_status`、
`subscribe`、`unsubscribe`、`list_subscriptions`、`publish`、`read_messages`、
`wait_for_message`、`get_app_info`。

注意：GUI 的 OTA 只替换 `mqttx.exe`；`mqttx-cli.exe` 需随 Setup.exe 升级或下载新的
CLI 归档。

## 与 Tauri 版本的差异

- 单一 Rust 二进制（release ~17MB），无需打包 Node/WebView 资源
- MQTT 引擎从 Tauri 命令模型改为独立 tokio runtime + 事件通道，UI 直接订阅
- 数据存储从浏览器 `localStorage` 迁移到系统数据目录下的 JSON 文件
- 新增 TLS/WSS 传输、负载格式（Base64/Hex）、遗嘱消息、连接测试等能力

## 许可

[Apache-2.0](LICENSE)。与 `gpui-app/Cargo.toml` 的 `license` 字段及
应用内「关于」页展示一致。
