# OTA 重构：Setup.exe 安装器与已安装版静默升级

日期：2026-12-07
状态：待确认
范围：Windows 发行形态、`gpui-app/src/update/`、Release/Gitee 流水线、README

## 背景与目标

现有 OTA 是「自替换单文件」：下载 7z → sha256 校验 → 解出裸二进制到
`%APPDATA%\MQTTX-GPUI\updates` → 用户同意后把当前 exe 改名 `.old`、新 exe
放回原路径、拉起新进程后退出。

它没有「安装位置」这个概念，也没有卸载登记。用户卸载只能手动删掉那个 exe，
于是 `.old` 备份、暂存更新包、`%APPDATA%\MQTTX-GPUI` 数据目录都留在机器上。
本次重构把 Windows 发行改为 **Setup.exe（Inno Setup）安装**，让升级与卸载都有
统一的入口和完整的清理边界。

目标：

- Windows 产物新增 `Setup.exe`：按用户安装到
  `%LOCALAPPDATA%\Programs\MQTTX-GPUI`，不申请管理员权限，写 HKCU 卸载登记，
  建开始菜单快捷方式。安装身份统一用 **`MQTTX-GPUI`**，与官方 Electron MQTTX
  的 `MQTTX` 明确分开（Windows 路径不区分大小写，共用目录会互相覆盖）。
- 应用内 OTA 对「已安装版」改为下载 Setup.exe、校验 sha256、静默执行安装器并退出；
  安装器负责关闭仍在运行的实例、覆盖文件、拉起新版本。
- 卸载把程序、安装目录、快捷方式、HKCU 卸载登记、OTA 残留一起清掉；
  用户数据（连接/订阅/设置/日志）默认保留，卸载时可选一并删除。
- 便携模式（直接运行 Release 裸 exe）与 macOS/Linux 维持现状：下载 7z 自替换，
  不安装、不写注册表。
- sha256 侧车仍为强制校验，缺失或不匹配一律拒绝安装（fail-closed）。

非目标：

- 不做代码签名（没有证书），Setup.exe 首次运行仍可能触发 SmartScreen 提示；
  后续可单独接入签名，不改变本设计。
- 不做机器级安装（Program Files / HKLM）、不做服务/驱动、不做开机自启。
- 不做桌面快捷方式、文件关联、协议注册。
- 不做差分/增量更新。
- 不改变 macOS/Linux 产物与发现链。
- 不自动迁移便携用户：不把用户下载目录里的旧 exe 悄悄搬走或删除。

## 现状与约束

- `update/mod.rs` 定义资产命名（`mqttx-v<ver>-<triple>-mqttx[.exe]` 与 `.7z`）、
  版本比较、`StagedUpdate` 与暂存名解析。
- `update/check.rs` 四路发现（GitHub API → GitHub 页面 302 → Gitee API →
  Gitee 页面 302），`pick_assets` 优先 7z、回退裸二进制。
- `update/install.rs` 下载（多通道、Range 续传）、sha256 侧车校验、7z 单条目校验与
  解压、安装锁、同意标记、`.old` 备份与启动清理。
- `main.rs` 启动时在 UI 之前完成「已同意」的安装并退出；`ui/app/mod.rs` 与
  `ui/dialogs/settings_dialog.rs` 复用同一套 `install_staged`。
- 数据目录固定为 `%APPDATA%\MQTTX-GPUI`（`store.rs`），与官方 Electron MQTTX 隔离。
- Release：`.github/workflows/release.yml` 在 tag 时三平台构建、打 7z、发 GitHub
  Release；`.workflow/tag-build.yml` 在 Gitee Go 构建 Linux 四件套并发 Gitee Release。
- Windows 字节码为 GUI 子系统、单文件、无外部运行时；安装器只需分发 `mqttx.exe`。

## 方案对比

- **A（选定）Inno Setup**：单文件 Setup.exe；`PrivilegesRequired=lowest` 天然
  按用户安装；内置卸载器与 HKCU 登记；`CloseApplications` 用 Windows Restart
  Manager 处理「升级时程序还开着」；`/VERYSILENT` 静默升级；卸载页与条件删数据
  用 `[Code]` 实现。代价是编译器为 Windows 程序（CI 的 windows job 本就构建
  exe），中文界面需自带社区 `.isl`。
- **B NSIS**：同样单文件、存根更小、中文语言包官方自带；但关闭/等待运行中进程
  要靠 `nsProcess` 插件或 `System::Call` 手写，卸载页与条件删数据也要手拼
  nsDialogs，维护成本高。
- **C WiX / MSI**：标准 Windows Installer、卸载登记自动；但 per-user MSI 的静默
  主版本升级与自定义删数据都要自定义动作，CI 还要引入 WiX/.NET，对 17MB
  单文件程序过重。

选 A 的核心理由：静默升级撞到运行中进程有系统级兜底，卸载定制不需要第三方插件。

## 设计

### 1. 安装形态

- 安装身份：**`MQTTX-GPUI`**（安装目录、开始菜单、「应用和功能」显示名都用它），
  与官方 Electron MQTTX 的 `MQTTX` 明确区分；应用窗口内仍显示 MQTTX。
- 安装目录：`%LOCALAPPDATA%\Programs\MQTTX-GPUI\`，主程序 `mqttx.exe`，
  卸载器 `unins000.exe` 由 Inno 生成。目录固定，安装向导不提供修改
  （`DisableDirPage=yes`），避免卸载误删用户自选目录。
- 注册表：Inno 自动写
  `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\{6F2A9C41-3D7B-4E58-9A1C-B8E4D5F60721}_is1`
  （`AppId` 固定 GUID，`AppId` 在脚本与 Rust 常量中必须一致）。字段包括
  `DisplayName=MQTTX-GPUI`、`DisplayVersion`（取自 Cargo.toml）、`Publisher`、
  `DisplayIcon={app}\mqttx.exe`、`InstallLocation`、`UninstallString`、
  `QuietUninstallString`、`EstimatedSize`、`NoModify=1`、`NoRepair=1`、
  `URLInfoAbout`。不写 HKLM。
- 快捷方式：仅 `%APPDATA%\Microsoft\Windows\Start Menu\Programs\MQTTX-GPUI.lnk`。
- 权限：`PrivilegesRequired=lowest`，安装/升级/卸载全程不弹 UAC。
- 数据目录保持 `%APPDATA%\MQTTX-GPUI` 不变：便携版与安装版共用同一份数据，
  从旧版本装成安装版后连接与设置原样可用。

### 2. 运行模式判定

新增 `update::install_mode()`，返回 `InstallMode::Installed | InstallMode::Portable`：

- Windows：读上述 HKCU 卸载键的 `InstallLocation`，把 `current_exe()` 的父目录与
  之比较（Windows 路径大小写不敏感、忽略尾分隔符）；也接受 `current_exe` 同目录
  存在 `unins000.exe` 的兜底判定。
- 键不存在、读失败、路径不匹配 → `Portable`。
- 非 Windows → `Portable`。
- 结果用 `OnceLock` 缓存（进程内不变）。注册表读取复用现有 `windows` crate，
  `Cargo.toml` 增加 `Win32_System_Registry` feature（不引入新 crate）。

这个判定只决定 OTA 走哪条路，不影响 UI 与数据目录。

### 3. 资产命名、发现与下载

- 新资产（仅 Windows）：
  `mqttx-v<ver>-x86_64-pc-windows-msvc-setup.exe` + `.sha256`。
- 原有便携资产不变：
  `mqttx-v<ver>-<triple>-mqttx[.exe]`、`.7z`、`.7z.sha256`。
- 旧客户端（≤v1.2.5）按 `ends_with("mqttx.exe")` 匹配，不会误选 `setup.exe`；
  它们继续拿到 7z/裸 exe，保持便携。
- `AssetKind` 枚举（`Installer` / `SevenZ` / `RawBinary`）写进 `UpdateInfo` 与
  `StagedUpdate`，避免用文件名后缀反复猜。
- `pick_assets` 按 `install_mode()` 选：
  - Installed（Windows）：**只接受 Setup.exe**。缺 Setup 资产按「没有当前平台
    产物」报错，不回退 7z/裸 exe——安装版不能绕过安装器退回自替换。
  - Portable（Windows）：7z → 裸二进制（永不选 Setup.exe）。
  - 非 Windows：7z → 裸二进制（行为不变）。
- 页面 302 / Gitee 发现路径按同一模式构造下载 URL 与侧车 URL。
- `download_and_stage` 按 kind 处理：
  - `Installer`：下载 → sha256 侧车校验 → 原样落到
    `updates/mqttx-v<ver>-<triple>-setup.exe`（不解压、不校验 7z 条目、不补执行位）。
  - `SevenZ` / `RawBinary`：保持现有流程。
- 暂存名解析改为返回 `(version, kind)`；`load_staged` 只挑与当前模式匹配的 kind
  （Installed 只认 `Installer`，Portable 只认 `SevenZ`/`RawBinary`），
  多版本并存时取最新。
- 启动清理新增：删除版本号 ≤ 当前版本的暂存文件（安装成功后残留的 Setup.exe
  由新版本启动时清掉），不影响尚待安装的新版本。

### 4. 安装与升级执行

`install_staged(staged)` 在 sha256 复核、安装锁、同意标记之后按 kind 分支：

- `Installer`：
  - `Command::new(staged.path)` 参数：
    `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /RELAUNCH=1`
    `/LOG="%APPDATA%\MQTTX-GPUI\updates\setup.log"`。
  - 安装器由 Inno 自己复制到临时目录再运行，暂存文件不需要立刻删除。
  - spawn 成功后清除同意标记、释放安装锁并返回 `Ok`；调用方立即退出进程
    （启动路径 `main.rs` 直接 `exit(0)`，UI 路径 `cx.quit()`）。
  - spawn 失败返回错误，应用保持运行并提示。
- `SevenZ` / `RawBinary`（便携或非 Windows）：保持现有自替换（`.old` 备份、
  跨卷复制回退、拉起新进程、启动清理）。
- 安装器静默模式结束时以 `no-[Run]` 拉起 `{app}\mqttx.exe`；交互安装保留
  「启动 MQTTX」勾选。`/RELAUNCH=1` 由脚本里的 `CmdLineParamExists` 判定，
  避免脚本化静默安装也被拉起。
- Inno 设置 `CloseApplications=yes`、`RestartApplications=no`：静默升级时由
  Restart Manager 关闭占用文件的实例，不再出现「文件被占用」。

### 5. 卸载

- 一律清理：
  - Inno 安装清单内的文件（`mqttx.exe`、`unins000.*` 等）。
  - 显式追加的残留：`{app}\mqttx.exe.old`（若存在），最后 `RemoveDir {app}`
    （`dirifempty`，仅删空目录）。**不再对 `{app}` 做 `filesandordirs`
    整目录删除**——目录已固定且专用，但这样仍不会波及任何非本应用文件。
  - 开始菜单快捷方式与 HKCU 卸载键（Inno 自动）。
  - `%APPDATA%\MQTTX-GPUI\updates`（暂存安装包、同意标记、安装日志）。
  - `%APPDATA%\MQTTX-GPUI\.last-update-check`（自动检查节流戳）。
- 用户数据 `%APPDATA%\MQTTX-GPUI`（连接、订阅、设置、预设、日志）：
  - 交互卸载开始时询问「是否同时删除连接与设置数据？」默认 **否**；
    选是则在卸载完成阶段整目录删除。
  - 静默卸载（`/VERYSILENT`）默认保留；支持额外参数 `/REMOVEDATA` 做彻底清理
    （脚本用 `CmdLineParamExists('/REMOVEDATA')`，`DelTree` 删除数据目录）。
- 卸载时应用仍在运行属于 Windows 常规「文件占用」场景；文档提示先关闭应用，
  不额外实现强制杀进程。

### 6. 安装器脚本（`gpui-app/installer/mqttx.iss`）

- 脚本参数：`MyAppVersion` 由 CI 传入；`BinaryPath` 指向构建出的 `mqttx.exe`。
- `[Setup]` 关键项：`AppId` 固定 GUID、`AppName=MQTTX-GPUI`、
  `AppVersion`、`DefaultDirName={localappdata}\Programs\MQTTX-GPUI`、
  `DefaultGroupName=MQTTX-GPUI`、`DisableDirPage=yes`、
  `DisableProgramGroupPage=yes`、`PrivilegesRequired=lowest`、
  `ArchitecturesAllowed=x64compatible`、`ArchitecturesInstallIn64BitMode=x64compatible`、
  `OutputBaseFilename=mqttx-v{#MyAppVersion}-x86_64-pc-windows-msvc-setup`、
  `Compression=lzma2/ultra64`、`SolidCompression=yes`、`WizardStyle=modern`、
  `SetupIconFile=resources\icon.ico`、`UninstallDisplayIcon={app}\mqttx.exe`、
  `UsePreviousAppDir=yes`、`CloseApplications=yes`、`RestartApplications=no`、
  `LanguageDetectionMethod=uilanguage`、`ShowLanguageDialog=no`。
- `[Languages]`：English 与 `languages/ChineseSimplified.isl`（社区翻译随仓库携带）。
- `[Files]`：仅 `mqttx.exe`（`ignoreversion`）。
- `[Icons]`：开始菜单项 `MQTTX-GPUI`。
- `[Run]`：交互安装的「启动 MQTTX」；`/RELAUNCH=1` 时的静默重启。
- `[UninstallDelete]`：`{app}\mqttx.exe.old`（files）、`{app}`（dirifempty）、
  `updates`、`.last-update-check`。
- `[Code]`：数据删除确认、`/REMOVEDATA` 处理、卸载后目录删除、
  `CmdLineParamExists`。
- 首次安装即覆盖升级：`UsePreviousAppDir=yes` 保证已在
  `%LOCALAPPDATA%\Programs\MQTTX-GPUI` 的旧版就地更新。

### 7. CI 与镜像

GitHub `release.yml`：

- Windows build job 在 `cargo build --release` 之后：
  - `choco install innosetup -y --no-progress`（或使用镜像内的 `ISCC.exe`）。
  - `ISCC.exe /DMyAppVersion=<ver> /DBinaryPath=<abs path> gpui-app/installer/mqttx.iss`。
  - 把 Setup.exe 复制为约定名并生成 `.sha256`；与便携裸 exe、7z 一起上传 artifact。
- publish job：
  - 7z 打包循环跳过 `*setup.exe`（Setup 已自带压缩，不做二次压缩）。
  - 上传全部资产（便携裸 exe + `.sha256` + `.7z` + `.7z.sha256` + setup + `setup.sha256`）。
- 新增 `mirror-gitee` job（`needs: publish`，`GITEE_TOKEN` secret 缺省时跳过）：
  - 把 Windows setup、setup.sha256、便携裸 exe 与 `.sha256`、便携 7z 与
    `.7z.sha256` 同步到 Gitee Release，这样国内用户在 GitHub 不可达时，已安装版
    仍能通过 Gitee 兜底下载 Setup.exe。
  - Release 不存在则创建（`target_commitish` 用 tag，正文用 tag 名）；
    **已存在只读取、不 PATCH 正文**（正文归 Gitee Go 所有）；创建冲突时回读后
    继续上传，保证幂等。

Gitee `.workflow/tag-build.yml`：

- 发布步骤由「删除同 tag Release 再重建」改为 **不存在则创建、存在则 PATCH**，
  正文取 tag message 并归 Gitee Go 所有；继续上传 Linux 四件套。这样无论
  GitHub mirror 先跑还是后跑，都不会删掉对方的资产。
- 上传前若存在同名附件：能删则删后重传，不能删则跳过已存在项；重复附件对客户端
  无害（按文件名取值）。
- Gitee Go 仍只负责 Linux，不尝试在 Linux 上交叉构建 Windows。

### 8. 应用代码改动清单

- `gpui-app/Cargo.toml`：`windows` 依赖加 `Win32_System_Registry`。
- `gpui-app/src/update/mod.rs`：
  `InstallMode`、`AssetKind`、`setup_name_for`、`install_mode()`、解析函数扩展、
  `UpdateInfo`/`StagedUpdate` 增加 kind、AppId/卸载键常量。
- `gpui-app/src/update/check.rs`：模式化 `pick_assets` 与重定向 URL 构造。
- `gpui-app/src/update/install.rs`：Installer 分支下载/安装、模式化 `load_staged`、
  过期暂存清理；便携自替换路径保持不变。
- `gpui-app/src/main.rs`：启动自动安装的注释与行为对齐（逻辑不变）。
- `gpui-app/src/ui/app/mod.rs`、`ui/dialogs/settings_dialog.rs`：安装调用不变，
  文案改为「通过安装程序更新」，失败提示保留。
- `gpui-app/locales/zh-CN.yml`、`en.yml`：`update.*` 文案更新。
- `gpui-app/installer/mqttx.iss`、`gpui-app/installer/languages/ChineseSimplified.isl`（新增）。
- `.github/workflows/release.yml`、`.workflow/tag-build.yml`。
- `README.md`：发行形态（Setup.exe 与便携 exe 并列）、安装位置、权限、
  卸载行为、与官方 Electron MQTTX 的共存关系、Gitee 镜像与 `GITEE_TOKEN` 配置。

### 9. 迁移与兼容

- 新版本同时发 Setup.exe 与便携资产。旧客户端自动更新仍走 7z，保持便携；
  想转为安装版需手动下载一次 Setup.exe（之后由安装器接管升级与卸载）。
- Setup 安装沿用同一数据目录，首次安装不迁移、不删除任何用户数据。
- 便携模式仍有 `.old` 备份与 7 天保留；安装版没有 `.old`，回滚方式是用上一个
  版本的 Setup.exe 覆盖安装（Release 保留历史资产）。
- 安装器只管理自己装进 `%LOCALAPPDATA%\Programs\MQTTX-GPUI` 的文件；用户此前放在
  下载目录的旧便携 exe 需自行删除，README 写明。与官方 Electron MQTTX 可同机
  共存：安装身份、快捷方式、卸载登记均用 `MQTTX-GPUI`，互不覆盖。

### 10. 安全与失败处理

- 下载与安装仍强制 sha256：侧车缺失、下载哈希不符、暂存后被替换都拒绝执行。
- 安装器以当前用户权限运行，不跨提权边界：即使暂存 Setup.exe 被篡改，也无法
  获得管理员权限。
- 静默安装日志写 `updates/setup.log`（不含凭据）；失败可由用户/支持排查。
- Setup.exe 未签名：首次手动运行可能有 SmartScreen 提示；应用内静默升级不经过
  浏览器，交互更少但仍非「已信任发布者」。

### 11. 测试与验收

- 单元测试：
  - 安装模式路径判定（纯函数：注册表路径与 exe 父目录比较、尾分隔符、大小写）。
  - 资产命名与 `pick_assets` 的三种模式优先级（含旧命名兼容、setup 不被便携选中）。
  - 暂存名解析 `(version, kind)`、多版本取最新、模式不匹配不选。
  - 重定向发现按模式构造 setup/7z URL。
  - 过期暂存清理（≤ 当前版本删除）。
- CI：`cargo fmt --all --check`、`cargo clippy --all-targets -- -D warnings`、
  `cargo test -p mqttx-desktop --lib --tests`；Windows job 的 `ISCC` 编译冒烟。
- 手工验收（Windows 干净机器）：
  - 运行 Setup.exe：无 UAC；装到 `%LOCALAPPDATA%\Programs\MQTTX-GPUI`；
    开始菜单与「应用和功能」显示 `MQTTX-GPUI`；HKCU 卸载键字段正确；版本号正确。
  - 与官方 Electron MQTTX 同机安装：两者安装目录、快捷方式、卸载条目互不影响；
    先后卸载其中一个，另一个完好。
  - 旧安装版内点「立即安装」：下载 Setup.exe、静默覆盖、自动重启到新版本；
    全程无文件占用错误。
  - 升级时应用正在运行：Restart Manager 关闭后安装成功。
  - 交互卸载默认保留数据：程序/快捷方式/登记/updates 清理，连接与设置还在。
  - 交互卸载勾选删数据、或静默 `/REMOVEDATA`：`%APPDATA%\MQTTX-GPUI` 整目录消失。
  - 便携 exe 的 OTA 仍走 7z 自替换，不写注册表、不弹安装器。
  - 已安装版的 Release 缺 Setup 资产时，检查更新明确报「没有当前平台产物」，
    不会退回 7z 自替换。
  - 屏蔽 GitHub 后，已安装版能从 Gitee 镜像下载 Setup.exe 并完成升级。

## 交给构建者的决定

- GUID 的最终字面量、`Publisher` 显示名（建议 `LiJoeAllen`）。
- 卸载确认用 Inno 自定义页还是 `MsgBox`：行为固定为默认保留、静默保留、
  `/REMOVEDATA` 全删。
- Gitee 同名附件删除端点的实际可用性；不可用时按「跳过已存在」降级。
- 安装器本地构建脚本/命令的放置方式（CI 已给出 `ISCC` 调用）。
- `setup.log` 的轮转/大小上限（可与现有日志策略一致）。

## 验收结论

当「安装—升级—卸载」三件事都只通过 Setup.exe/卸载器完成，且便携与
macOS/Linux 路径行为不变时，本次重构完成。
