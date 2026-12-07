# OTA Setup.exe 安装器 实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Windows 新增 Inno Setup 安装器（`Setup.exe`），已安装版 OTA 改为静默运行 Setup.exe，卸载可完整清理；便携版与 macOS/Linux 行为不变。

**Architecture:** `update` 模块新增运行模式判定（HKCU 卸载键）与资产类型；`pick_assets`/下载/安装按模式分派；`install_staged` 对 Installer 分支直接拉起 Setup.exe（静默参数）后退出，由安装器完成覆盖与重启；CI 用 ISCC 编译 Setup.exe 并镜像 Windows 资产到 Gitee。

**Tech Stack:** Rust（现有 `windows` crate 加 Registry feature）、Inno Setup 6（ISCC）、GitHub Actions、Gitee Go。

**Spec:** `docs/superpowers/specs/2026-12-07-ota-setup-installer-design.md`

## Global Constraints

- 安装身份 `MQTTX-GPUI`；安装目录 `%LOCALAPPDATA%\Programs\MQTTX-GPUI`；`DisableDirPage=yes`。
- `AppId` 固定 GUID：`{6F2A9C41-3D7B-4E58-9A1C-B8E4D5F60721}`；注册表卸载键
  `Software\Microsoft\Windows\CurrentVersion\Uninstall\{6F2A9C41-3D7B-4E58-9A1C-B8E4D5F60721}_is1`（脚本与 Rust 常量必须一致）。
- Setup 资产名：`mqttx-v<ver>-x86_64-pc-windows-msvc-setup.exe` + 同名 `.sha256`。
- 已安装版只认 Setup.exe（缺资产报 `update.err_no_asset`，不回退）；便携版 7z → 裸 exe，永不选 setup；旧客户端（≤v1.2.5）按 `ends_with("mqttx.exe")` 匹配，天然不会选 setup。
- sha256 侧车 fail-closed 逻辑不变；发现链四路兜底不变。
- 全程无 UAC：`PrivilegesRequired=lowest`，只写 HKCU。
- 卸载默认保留 `%APPDATA%\MQTTX-GPUI`；`/REMOVEDATA` 全删；`updates/` 与 `.last-update-check` 恒删；不对 `{app}` 做 `filesandordirs` 整删。
- 便携自替换（`.old` 7 天保留）、mac/Linux、发现链行为不变。
- i18n：新文案 zh/en 两份都要加，传已翻译文案。
- 提交按路径 `git add`，禁用 `git add -A`；每任务过 `cargo fmt --all --check`、
  `cargo clippy --all-targets -- -D warnings`、`cargo test -p mqttx-desktop --lib --tests`（下称「三项检查」）。

## Review Focus

1. Release 只有 7z/裸 exe 时，已安装客户端必须报「没有当前平台产物」，绝不能静默退回自替换 → Task 3 `pick_assets_installed_requires_setup_only`。
2. 便携客户端永不选中 `-setup.exe` → Task 3 `pick_assets_portable_never_setup`。
3. 安装目录比较因大小写、`\`/`/`、`\\?\` 前缀误判为便携，导致安装版退回自替换 → Task 2 `install_dir_matches_*`。
4. 升级成功后 Setup 残留暂存被再次安装（版本 ≤ 当前也要清掉）→ Task 5 `select_staged_*`、`staged_obsolete_*`。
5. 静默安装参数拼错（`/RELAUNCH` 漏 `=1`、`/LOG` 含空格路径）导致装完不重启或无日志 → Task 6 `installer_args_pin_silent_contract`。

---

### Task 1: 资产类型与命名（mod.rs）

**Files:**
- Modify: `gpui-app/src/update/mod.rs`
- Modify: `gpui-app/src/update/check.rs`（仅 `UpdateInfo` 构造点补 `kind` 字段）
- Modify: `gpui-app/src/update/install.rs`（仅 `StagedUpdate` 构造点补 `kind` 字段）

**Interfaces:**
- Produces:
  - `pub enum InstallMode { Installed, Portable }`
  - `pub enum AssetKind { Installer, SevenZ, RawBinary }`
  - `pub fn setup_name_for(version: &str) -> String` → `mqttx-v{v}-{triple}-setup.exe`
  - `pub fn kind_from_asset_name(name: &str) -> AssetKind`（`-setup.exe` → Installer；`.7z` → SevenZ；其余 → RawBinary）
  - `pub fn parse_staged_name(name: &str) -> Option<(String, AssetKind)>`（替换现有 `Option<String>`）
  - `pub const INSTALL_APP_ID: &str = "{6F2A9C41-3D7B-4E58-9A1C-B8E4D5F60721}";`
  - `pub const UNINSTALL_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{6F2A9C41-3D7B-4E58-9A1C-B8E4D5F60721}_is1";`
  - `UpdateInfo` / `StagedUpdate` 新增 `pub kind: AssetKind`

- [ ] **Step 1: 写失败测试**（mod.rs `tests` 模块，替换/新增）

```rust
#[test]
fn setup_name_matches_ci_convention() {
    assert_eq!(
        setup_name_for("1.2.6"),
        format!("mqttx-v1.2.6-{}-setup.exe", platform_triple())
    );
}

#[test]
fn kind_from_asset_name_maps_by_suffix() {
    assert_eq!(kind_from_asset_name(&setup_name_for("1.0")), AssetKind::Installer);
    assert_eq!(kind_from_asset_name(&asset_name_for("1.0")), AssetKind::SevenZ);
    assert_eq!(kind_from_asset_name(&binary_name_for("1.0")), AssetKind::RawBinary);
}
```

并更新现有 `staged_name_parsing_keeps_prerelease_suffix`（`#[cfg(windows)]`）：断言
`parse_staged_name(&setup_name_for("1.0.3-beta.1")) == Some(("1.0.3-beta.1".into(), AssetKind::Installer))`、
`parse_staged_name(&binary_name_for("1.0.3")) == Some(("1.0.3".into(), AssetKind::RawBinary))`、
tmp 名与陌生名仍为 `None`。

- [ ] **Step 2: 运行确认失败**：`cargo test -p mqttx-desktop --lib setup_name kind_from_asset_name staged_name` → 编译失败（函数未定义）
- [ ] **Step 3: 实现**：按 Interfaces 增加类型/常量/函数与两个结构体字段；`parse_staged_name` 先匹配 `-{triple}-setup.exe` 后缀（仅 Windows 生效），再走原 `-{triple}-mqttx{ext}` 后缀；构造点（check.rs 3 处、install.rs 2 处）补 `kind`。
- [ ] **Step 4: 三项检查通过**
- [ ] **Step 5: Commit**：`git add gpui-app/src/update/mod.rs gpui-app/src/update/check.rs gpui-app/src/update/install.rs`；`git commit -m "feat(update): 资产类型与 Setup 命名约定"`

### Task 2: 运行模式判定（新文件 mode.rs）

**Files:**
- Create: `gpui-app/src/update/mode.rs`
- Modify: `gpui-app/src/update/mod.rs`（`mod mode; pub use mode::install_mode;`）
- Modify: `gpui-app/Cargo.toml`（`windows` features 加 `"Win32_System_Registry"`）

**Interfaces:**
- Consumes: `InstallMode`、`UNINSTALL_SUBKEY`（Task 1）
- Produces:
  - `pub fn install_mode() -> InstallMode`（`OnceLock` 缓存；非 Windows 恒 `Portable`）
  - `pub(crate) fn install_dir_matches(exe_dir: &Path, install_location: &str) -> bool`（小写化、`\`→`/`、去 `//?/` 前缀、去尾 `/` 后比较）
  - `pub(crate) fn has_uninstaller_marker(exe_dir: &Path) -> bool`（同目录存在 `unins000.exe`）
  - `#[cfg(windows)] fn registry_install_location() -> Option<String>`（`RegGetValueW` 读 `HKCU\{UNINSTALL_SUBKEY}` 的 `InstallLocation`，REG_SZ；失败返回 None）

- [ ] **Step 1: 写失败测试**（mode.rs 内 `#[cfg(test)]`；测试文件命名沿用仓库风格，用 `std::env::temp_dir()` 造临时目录，勿引入 tempfile 依赖）

```rust
#[test]
fn install_dir_matches_ignores_case_slashes_and_prefix() {
    assert!(install_dir_matches(Path::new(r"C:\Progs\MQTTX-GPUI"), r"c:/progs/mqttx-gpui/"));
    assert!(install_dir_matches(Path::new(r"\\?\C:\Progs\MQTTX-GPUI"), r"C:\Progs\MQTTX-GPUI"));
    assert!(!install_dir_matches(Path::new(r"C:\Progs\MQTTX-GPUI2"), r"C:\Progs\MQTTX-GPUI"));
}

#[test]
fn uninstaller_marker_detected() {
    let d = std::env::temp_dir().join(format!("mqttx-mode-{}-{}", std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    std::fs::create_dir_all(&d).unwrap();
    assert!(!has_uninstaller_marker(&d));
    std::fs::write(d.join("unins000.exe"), b"").unwrap();
    assert!(has_uninstaller_marker(&d));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn install_mode_is_total() {
    assert!(matches!(install_mode(), InstallMode::Installed | InstallMode::Portable));
}
```

- [ ] **Step 2: 运行确认失败**：`cargo test -p mqttx-desktop --lib mode` → 编译失败
- [ ] **Step 3: 实现**：Windows 判定顺序 = 注册表 `InstallLocation` 匹配 → `unins000.exe` 兜底 → `Portable`；注册表读取用 `windows::Win32::System::Registry::{RegGetValueW, RRF_RT_REG_SZ}` + `HKEY_CURRENT_USER`（实现细节可按 windows 0.62 签名调整）。
- [ ] **Step 4: 三项检查通过**
- [ ] **Step 5: Commit**：`git add gpui-app/src/update/mode.rs gpui-app/src/update/mod.rs gpui-app/Cargo.toml Cargo.lock`；`git commit -m "feat(update): 安装版/便携版运行模式判定"`

### Task 3: pick_assets 与重定向 URL 模式化（check.rs）

**Files:**
- Modify: `gpui-app/src/update/check.rs`

**Interfaces:**
- Consumes: `InstallMode`、`setup_name_for`、`kind_from_asset_name`（Task 1）；`install_mode()`（Task 2）
- Produces:
  - `pub fn pick_assets(rel) -> Option<(String, String, u64, Option<String>)>`（签名不变，内部 = `pick_assets_with_mode(rel, install_mode())`）
  - `pub(crate) fn pick_assets_with_mode(rel, mode: InstallMode) -> Option<(String, String, u64, Option<String>)>`
    - Installed（且 Windows）：**只匹配** `mqttx-v{tag 去 v}-{triple}-setup.exe`；否则 None
    - 其他：现有 7z → 裸二进制两轮
  - `fn update_info_from_tag(tag, source, page)`：内部 = `update_info_from_tag_with_mode(tag, source, page, install_mode())`
  - `fn update_info_from_tag_with_mode(tag, source, page, mode) -> UpdateInfo`：Installed 选 `setup_name_for(version)`，否则 `asset_name_for(version)`；`kind = kind_from_asset_name(&asset)`
  - `check_latest_via_api` / `check_latest_via_gitee_api` 构造 `UpdateInfo` 时 `kind: kind_from_asset_name(&name)`

- [ ] **Step 1: 写失败测试**（check.rs tests；现有 4 个 `pick_assets_*` 测试改为显式传 `InstallMode::Portable`）

```rust
#[test]
fn pick_assets_installed_requires_setup_only() {
    let triple = platform_triple();
    let bin = if cfg!(windows) { "mqttx.exe" } else { "mqttx" };
    let base = format!("mqttx-v1.0.1-{triple}-{bin}");
    let rel = serde_json::json!({
        "tag_name": "v1.0.1",
        "assets": [
            {"name": format!("{base}.7z"), "size": 1, "browser_download_url": "https://x/7z"},
            {"name": base, "size": 1, "browser_download_url": "https://x/raw"}
        ]
    });
    assert!(pick_assets_with_mode(&rel, InstallMode::Installed).is_none());
}

#[test]
fn pick_assets_portable_never_setup() {
    let triple = platform_triple();
    let bin = if cfg!(windows) { "mqttx.exe" } else { "mqttx" };
    let base = format!("mqttx-v1.0.1-{triple}-{bin}");
    let setup = format!("mqttx-v1.0.1-{triple}-setup.exe");
    let rel = serde_json::json!({
        "tag_name": "v1.0.1",
        "assets": [
            {"name": setup, "size": 1, "browser_download_url": "https://x/setup"},
            {"name": format!("{base}.7z"), "size": 1, "browser_download_url": "https://x/7z"}
        ]
    });
    let (name, ..) = pick_assets_with_mode(&rel, InstallMode::Portable).unwrap();
    assert!(name.ends_with(".7z"));
}

#[test]
fn update_info_from_tag_installed_builds_setup_url() {
    let info = update_info_from_tag_with_mode("v1.2.2", SourceKind::GitHubRedirect,
        RELEASES_PAGE, InstallMode::Installed);
    assert_eq!(info.asset_name,
        format!("mqttx-v1.2.2-{}-setup.exe", platform_triple()));
    assert_eq!(info.kind, AssetKind::Installer);
    assert!(info.asset_url.ends_with("-setup.exe"));
}
```

- [ ] **Step 2: 运行确认失败**：`cargo test -p mqttx-desktop --lib pick_assets update_info_from_tag` → 编译失败
- [ ] **Step 3: 实现**：按 Interfaces；匹配 setup 时必须整名相等且不含 `.sha256`。
- [ ] **Step 4: 三项检查通过**
- [ ] **Step 5: Commit**：`git add gpui-app/src/update/check.rs`；`git commit -m "feat(update): 资产挑选与发现按安装模式分派"`

### Task 4: 下载暂存 Installer 分支（install.rs）

**Files:**
- Modify: `gpui-app/src/update/install.rs`（`download_and_stage`）

**Interfaces:**
- Consumes: `UpdateInfo.kind`、`AssetKind`（Task 1）
- Produces: `download_and_stage` 对 `Installer`：不解压、不校验 7z 条目、暂存名 = `info.asset_name`，返回 `StagedUpdate { kind: AssetKind::Installer, .. }`；`SevenZ`/`RawBinary` 行为不变（7z 解出后仍记 `RawBinary`）

- [ ] **Step 1: 写失败测试**（install.rs tests；不联网，只测纯函数）

```rust
#[test]
fn installer_stage_target_uses_asset_name() {
    let mut info = info_with_asset_url("https://x/setup");
    info.asset_name = setup_name_for("1.2.2");
    info.kind = AssetKind::Installer;
    // stage_final_name 对三类资产统一返回附件名
    assert_eq!(stage_final_name(&info), info.asset_name);
}

// setup 暂存名只在 Windows 产生/解析（见 parse_staged_name 的 cfg! 门控）
#[cfg(windows)]
#[test]
fn staged_kind_round_trips_through_parse() {
    let name = setup_name_for("1.2.2");
    let (v, k) = parse_staged_name(&name).unwrap();
    assert_eq!((v.as_str(), k), ("1.2.2", AssetKind::Installer));
}
```

- [ ] **Step 2: 运行确认失败**
- [ ] **Step 3: 实现**：抽 `fn stage_final_name(info: &UpdateInfo) -> String { info.asset_name.clone() }` 并在 `download_and_stage` 中用 `info.kind` 分派：`SevenZ` 走原 7z 路径（记 `RawBinary`），`Installer`/`RawBinary` 走「校验后 rename 到 dst」路径（Installer 不做 7z 条目校验）。
- [ ] **Step 4: 三项检查通过**
- [ ] **Step 5: Commit**：`git add gpui-app/src/update/install.rs`；`git commit -m "feat(update): 暂存安装器资产（不解压）"`

### Task 5: load_staged 模式过滤 + 过期暂存清理（install.rs）

**Files:**
- Modify: `gpui-app/src/update/install.rs`

**Interfaces:**
- Consumes: `parse_staged_name -> (String, AssetKind)`、`install_mode()`、`is_newer`
- Produces:
  - `fn kind_allowed(kind: AssetKind, mode: InstallMode) -> bool`：Installed ⇔ `Installer`；Portable ⇔ `RawBinary`（`SevenZ` 恒 false）
  - `fn select_staged(cands: Vec<(String, AssetKind, PathBuf)>, current: &str, mode: InstallMode) -> Option<(String, PathBuf)>`：过滤 kind + `is_newer(v, current)`，取最新版本
  - `fn is_staged_obsolete(version: &str, current: &str) -> bool`：`!is_newer(version, current)`
  - `pub fn remove_obsolete_staged()`：扫暂存目录，`parse_staged_name` 成功且 `is_staged_obsolete` → 删文件；在 `cleanup_old()` 开头调用
  - `load_staged()` 改为收集候选 → `select_staged(.., current_version(), install_mode())` → 对选中文件算 sha，返回带 kind 的 `StagedUpdate`

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn staged_obsolete_includes_equal_version() {
    assert!(is_staged_obsolete("1.2.5", "1.2.5"));
    assert!(is_staged_obsolete("1.2.4", "1.2.5"));
    assert!(!is_staged_obsolete("1.2.6", "1.2.5"));
}

#[test]
fn select_staged_filters_by_mode_and_picks_newest() {
    let p = |n: &str| std::path::PathBuf::from(n);
    let cands = vec![
        ("1.0.0".to_string(), AssetKind::RawBinary, p("a")),
        ("1.1.0".to_string(), AssetKind::Installer, p("b")),
        ("1.2.0".to_string(), AssetKind::RawBinary, p("c")),
    ];
    assert_eq!(select_staged(cands.clone(), "1.0.0", InstallMode::Installed),
        Some(("1.1.0".to_string(), p("b"))));
    assert_eq!(select_staged(cands, "1.0.0", InstallMode::Portable),
        Some(("1.2.0".to_string(), p("c"))));
    assert_eq!(select_staged(vec![("1.0.0".to_string(), AssetKind::Installer, p("x"))],
        "1.0.0", InstallMode::Installed), None);
}
```

- [ ] **Step 2: 运行确认失败**
- [ ] **Step 3: 实现**（注意：`load_staged` 现逻辑「重新算哈希」保留在选中之后）
- [ ] **Step 4: 三项检查通过**
- [ ] **Step 5: Commit**：`git add gpui-app/src/update/install.rs`；`git commit -m "feat(update): 暂存包按模式选取并清理过期档"`

### Task 6: install_staged Installer 分支 + 文案（install.rs、main.rs、locales）

**Files:**
- Modify: `gpui-app/src/update/install.rs`
- Modify: `gpui-app/src/main.rs`（注释：安装版启动安装 = 拉起 Setup.exe 静默安装）
- Modify: `gpui-app/locales/zh-CN.yml`、`gpui-app/locales/en.yml`

**Interfaces:**
- Consumes: `StagedUpdate.kind`（Task 1/4）、`stage_dir()`（现有）
- Produces:
  - `fn installer_args(log_path: &Path) -> Vec<String>` =
    `["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/RELAUNCH=1", "/LOG=<log_path>"]`
  - `install_staged`：Installer 分支 = 复核 sha → 拿锁 → `Command::new(&staged.path).args(installer_args(&stage_dir()?.join("setup.log"))).spawn()` → 失败返回 `Err`（新 i18n key `update.err_spawn_installer`）→ 成功则 `clear_install_consent()`、释放锁、`Ok(())`（调用方退出；安装器负责重启）。非 Installer 分支保持现有自替换。
  - i18n 新增：`update.err_spawn_installer`；`update.found` 文案更新

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn installer_args_pin_silent_contract() {
    let args = installer_args(Path::new(r"C:\a b\setup.log"));
    assert_eq!(&args[..4],
        &["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/RELAUNCH=1"]);
    assert_eq!(args.last().unwrap(), r"/LOG=C:\a b\setup.log");
}
```

- [ ] **Step 2: 运行确认失败**
- [ ] **Step 3: 实现** installer 分支与 `installer_args`；locales：
  - zh `"update.err_spawn_installer": "启动安装程序失败: {e}"`
  - en `"update.err_spawn_installer": "Failed to launch the installer: {e}"`
  - zh `"update.found": "发现新版本 v{v}，下载后将自动完成更新"`
  - en `"update.found": "New version v{v} found; it will update automatically after download"`
- [ ] **Step 4: 三项检查通过**（语言包覆盖率测试会扫到新 key）
- [ ] **Step 5: Commit**：`git add gpui-app/src/update/install.rs gpui-app/src/main.rs gpui-app/locales/zh-CN.yml gpui-app/locales/en.yml`；`git commit -m "feat(update): 安装版经 Setup.exe 静默升级"`

### Task 7: Inno 安装器脚本

**Files:**
- Create: `gpui-app/installer/mqttx.iss`
- Create: `gpui-app/installer/languages/ChineseSimplified.isl`（自 jrsoftware 翻译页下载提交；不可达时先只保留 english 并在提交说明注明）

**Interfaces:**
- Consumes: Task 1 的 GUID 常量
- Produces: 编译产物 `mqttx-v{ver}-x86_64-pc-windows-msvc-setup.exe`（Task 8 CI 调用）

- [ ] **Step 1: 写 `mqttx.iss`**（全文如下，`MyAppVersion`/`BinaryPath`/`SetupOutputDir` 由 ISCC `/D` 覆盖）

```iss
#define MyAppName "MQTTX-GPUI"
#ifndef MyAppVersion
#define MyAppVersion "0.0.0"
#endif
#ifndef BinaryPath
#define BinaryPath "..\target\release\mqttx.exe"
#endif
#ifndef SetupOutputDir
#define SetupOutputDir "dist-setup"
#endif

[Setup]
AppId={{6F2A9C41-3D7B-4E58-9A1C-B8E4D5F60721}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher=LiJoeAllen
AppPublisherURL=https://github.com/LiJoeAllen/mqttx
DefaultDirName={localappdata}\Programs\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableDirPage=yes
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#SetupOutputDir}
OutputBaseFilename=mqttx-v{#MyAppVersion}-x86_64-pc-windows-msvc-setup
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
SetupIconFile=..\resources\icon.ico
UninstallDisplayIcon={app}\mqttx.exe
UsePreviousAppDir=yes
CloseApplications=yes
RestartApplications=no
LanguageDetectionMethod=uilanguage
ShowLanguageDialog=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "chinesesimplified"; MessagesFile: "languages\ChineseSimplified.isl"

[CustomMessages]
DeleteDataPrompt=Also delete connections and settings data?
chinesesimplified.DeleteDataPrompt=是否同时删除连接与设置数据？

[Files]
Source: "{#BinaryPath}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\mqttx.exe"

[Run]
Filename: "{app}\mqttx.exe"; Description: "{cm:LaunchProgram,MQTTX}"; Flags: nowait postinstall skipifsilent
Filename: "{app}\mqttx.exe"; Flags: nowait; Check: RelaunchAfterSilent

[UninstallDelete]
Type: files; Name: "{app}\mqttx.exe.old"
Type: dirifempty; Name: "{app}"
Type: filesandordirs; Name: "{userappdata}\MQTTX-GPUI\updates"
Type: files; Name: "{userappdata}\MQTTX-GPUI\.last-update-check"

[Code]
function CmdLineParamExists(const Value: string): Boolean;
var
  I: Integer;
begin
  Result := False;
  for I := 1 to ParamCount do
    if CompareText(ParamStr(I), Value) = 0 then
    begin
      Result := True;
      Exit;
    end;
end;

function RelaunchAfterSilent: Boolean;
begin
  Result := WizardSilent and CmdLineParamExists('/RELAUNCH=1');
end;

var
  RemoveData: Boolean;

function InitializeUninstall(): Boolean;
begin
  RemoveData := CmdLineParamExists('/REMOVEDATA');
  if (not UninstallSilent) and (not RemoveData) then
    RemoveData := SuppressibleMsgBox(CustomMessage('DeleteDataPrompt'),
      'MQTTX-GPUI', mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES;
  Result := True;
end;

procedure CurUninstallStepChanged(CurStep: TUninstallStep);
begin
  if (CurStep = usPostUninstall) and RemoveData then
    DelTree(ExpandConstant('{userappdata}\MQTTX-GPUI'), True, True, True);
end;
```

- [ ] **Step 2: 获取中文语言包**：从 jrsoftware 翻译页（https://www.jrsoftware.org/istrans.php）下载与 Inno 6 兼容的 Unicode 版 `ChineseSimplified.isl`，存 `gpui-app/installer/languages/`；不可达则删掉 `[Languages]` 的 chinesesimplified 行与 CustomMessages 的中文行，英文先行。
- [ ] **Step 3: 本地编译冒烟（可选）**：本机装有 Inno 时
  `ISCC.exe /DMyAppVersion=9.9.9 gpui-app\installer\mqttx.iss` 应产出 setup exe；没有则跳过（Task 8 CI 兜底）。
- [ ] **Step 4: Commit**：`git add gpui-app/installer`；`git commit -m "build: Inno Setup 安装器脚本（MQTTX-GPUI per-user）"`

### Task 8: release.yml Windows 打包 Setup.exe

**Files:**
- Modify: `.github/workflows/release.yml`

**Interfaces:**
- Consumes: `gpui-app/installer/mqttx.iss`（Task 7）、`needs.meta.outputs.version`
- Produces: Release 资产含 `mqttx-v<ver>-x86_64-pc-windows-msvc-setup.exe(.sha256)`；publish 的 7z 打包跳过 setup

- [ ] **Step 1: build job Windows 增加步骤**（放在 `Build` 之后、`Stage artifact` 之前）

```yaml
      - name: Install Inno Setup
        if: matrix.os == 'windows-latest'
        run: choco install innosetup --no-progress -y

      - name: Compile Setup.exe
        if: matrix.os == 'windows-latest'
        run: |
          $iscc = "C:\Program Files (x86)\Inno Setup 6\ISCC.exe"
          & $iscc /DMyAppVersion=${{ needs.meta.outputs.version }} `
            /DBinaryPath="$env:GITHUB_WORKSPACE\target\${{ matrix.target }}\release\mqttx.exe" `
            /DSetupOutputDir="$env:GITHUB_WORKSPACE\dist-setup" `
            "$env:GITHUB_WORKSPACE\gpui-app\installer\mqttx.iss"

      - name: Stage Setup.exe (Windows)
        if: matrix.os == 'windows-latest'
        shell: bash
        run: |
          ver="${{ needs.meta.outputs.version }}"
          out="dist-${{ matrix.target }}"
          cp "dist-setup/mqttx-${ver}-x86_64-pc-windows-msvc-setup.exe" "$out/"
          (cd "$out" && sha256sum "mqttx-${ver}-x86_64-pc-windows-msvc-setup.exe" \
            > "mqttx-${ver}-x86_64-pc-windows-msvc-setup.exe.sha256")
```

- [ ] **Step 2: publish job 的 7z 打包循环跳过 setup**：`case "$name" in` 行改为 `*.sha256|*-setup.exe) continue ;;`
- [ ] **Step 3: 验证**：`python3 -c "import yaml;yaml.safe_load(open('.github/workflows/release.yml'))"`（无 python3 时用 `ruby -ryaml -e "YAML.load_file('.github/workflows/release.yml')"`）；并 `grep -n "setup.exe) continue" .github/workflows/release.yml` 确认跳过规则存在
- [ ] **Step 4: Commit**：`git add .github/workflows/release.yml`；`git commit -m "ci: Windows 产物新增 Setup.exe 与侧车"`

### Task 9: release.yml 镜像 Gitee job

**Files:**
- Modify: `.github/workflows/release.yml`

**Interfaces:**
- Consumes: Task 8 的资产命名
- Produces: `mirror-gitee` job：Release 缺失则创建（正文=tag 名），存在只读不 PATCH；上传全部 `*windows-msvc*` 资产

- [ ] **Step 1: 顶层加 env，末尾加 job**

```yaml
env:
  GITEE_TOKEN: ${{ secrets.GITEE_TOKEN }}
```

```yaml
  mirror-gitee:
    name: Mirror Windows assets to Gitee
    needs: [meta, publish]
    runs-on: ubuntu-latest
    if: env.GITEE_TOKEN != ''
    steps:
      - name: Download Windows assets
        env: { GH_TOKEN: ${{ github.token }}, VER: ${{ needs.meta.outputs.version }} }
        run: gh release download "$VER" -R "$GITHUB_REPOSITORY" -D gitee-assets -p '*windows-msvc*'

      - name: Upload to Gitee release
        env:
          VER: ${{ needs.meta.outputs.version }}
        run: |
          set -euo pipefail
          api="https://gitee.com/api/v5/repos/LiJoeAllen/mqttx/releases"
          tag="$VER"
          rid="$(curl -sS "$api/tag/$tag?access_token=$GITEE_TOKEN" | jq -r '.id? // empty')"
          if [ -z "$rid" ]; then
            payload="$(jq -n --arg tag "$tag" \
              '{tag_name:$tag, name:$tag, body:$tag, target_commitish:"master",
                draft:false, prerelease:false}')"
            rid="$(curl -sS -X POST "$api?access_token=$GITEE_TOKEN" \
              -H 'Content-Type: application/json' -d "$payload" | jq -r '.id? // empty')"
          fi
          if [ -z "$rid" ]; then echo "创建 Gitee Release 失败" >&2; exit 1; fi
          for f in gitee-assets/*; do
            name="$(basename "$f")"
            aid="$(curl -sS "$api/$rid?access_token=$GITEE_TOKEN" \
              | jq -r --arg n "$name" '.assets[]? | select(.name==$n) | .id' | head -n1)"
            if [ -n "$aid" ]; then
              curl -sS -X DELETE "$api/$rid/attach_files/$aid?access_token=$GITEE_TOKEN" || true
            fi
            curl -sS -X POST "$api/$rid/attach_files?access_token=$GITEE_TOKEN" \
              -F "file=@$f" || echo "上传失败（可能同名附件已存在）: $name"
          done
          echo "已镜像 $(ls gitee-assets | wc -l) 个 Windows 资产到 Gitee $tag"
```

- [ ] **Step 2: 验证**：YAML 解析同 Task 8 Step 3
- [ ] **Step 3: Commit**：`git add .github/workflows/release.yml`；`git commit -m "ci: Windows 资产镜像到 Gitee Release"`

### Task 10: tag-build.yml 创建或 PATCH（不再整删 Release）

**Files:**
- Modify: `.workflow/tag-build.yml`

**Interfaces:**
- Produces: Gitee Go 发布 = 不存在则创建（正文取 tag message，归 Gitee Go 所有）、存在则 PATCH（带全 `tag_name/name/body`）；上传前按名删同名附件（best-effort）

- [ ] **Step 1: 替换 publish_release 步骤中「先删同 tag 旧 Release」块**为：

```bash
              payload="$(jq -n --arg tag "$tag" \
                --arg body "${GITEE_COMMIT_MESSAGE:-$tag}" \
                '{tag_name:$tag, name:$tag, body:$body,
                  target_commitish:"master", draft:false, prerelease:false}')"
              rid="$(curl -sS "$api/tag/$tag?access_token=$GITEE_TOKEN" | jq -r '.id? // empty')"
              if [ -n "$rid" ]; then
                curl -sS -X PATCH "$api/$rid?access_token=$GITEE_TOKEN" \
                  -H 'Content-Type: application/json' -d "$payload" >/dev/null
                echo "已更新既有 Release(id=$rid)，保留其他渠道附件"
              else
                rid="$(curl -sS -X POST "$api?access_token=$GITEE_TOKEN" \
                  -H 'Content-Type: application/json' -d "$payload" | jq -r '.id? // empty')"
                if [ -z "$rid" ]; then
                  echo "创建 Gitee Release 失败" >&2
                  exit 1
                fi
              fi
```

- [ ] **Step 2: 上传循环加同名附件 best-effort 清理**（每个文件上传前）：

```bash
                name="$(basename "$f")"
                aid="$(curl -sS "$api/$rid?access_token=$GITEE_TOKEN" \
                  | jq -r --arg n "$name" '.assets[]? | select(.name==$n) | .id' | head -n1)"
                if [ -n "$aid" ]; then
                  curl -sS -X DELETE "$api/$rid/attach_files/$aid?access_token=$GITEE_TOKEN" || true
                fi
```

- [ ] **Step 3: 同步更新文件头注释**（「产物四件套」说明、删除重建的坑位注释改为 create-or-PATCH 语义）
- [ ] **Step 4: 验证**：YAML 解析（同前）；`grep -n "PATCH\|attach_files" .workflow/tag-build.yml`
- [ ] **Step 5: Commit**：`git add .workflow/tag-build.yml`；`git commit -m "ci(gitee): Release 改为创建或更新，避免抹掉 Windows 镜像资产"`

### Task 11: README 更新

**Files:**
- Modify: `README.md`

**Interfaces:** 无代码接口；文档与 spec §1/§5/§7/§9 一致

- [ ] **Step 1: 更新以下段落**（保持现有中文行文风格）：
  - 「发布到 GitHub Releases」资产清单加 `mqttx-v<ver>-x86_64-pc-windows-msvc-setup.exe` + `.sha256`，说明 setup 不二次压缩；
  - 「OTA 更新源与镜像兜底」补充：已安装版只认 Setup.exe、便携版走 7z、Gitee 镜像含 Windows 资产、GitHub 侧需配置 `GITEE_TOKEN` secret（缺省时 mirror job 跳过）；
  - 新增「安装与卸载（Windows）」小节：安装位置 `%LOCALAPPDATA%\Programs\MQTTX-GPUI`、无 UAC、开始菜单 `MQTTX-GPUI`、与官方 Electron MQTTX 共存互不影响；卸载默认保留 `%APPDATA%\MQTTX-GPUI`，交互卸载可选删除数据，静默 `/REMOVEDATA` 全删；本地构建安装器命令（ISCC `/DMyAppVersion=...`）。
- [ ] **Step 2: Commit**：`git add README.md`；`git commit -m "docs: Windows 安装器与卸载说明"`

---

## 手工验收（Windows 真机，无法自动化；发布 v1.2.6+ 后执行）

按 spec「测试与验收」一节逐项过：

1. Setup.exe 全新安装：无 UAC；装到 `%LOCALAPPDATA%\Programs\MQTTX-GPUI`；开始菜单/「应用和功能」显示 `MQTTX-GPUI`；HKCU 卸载键字段正确。
2. 已安装版点「立即安装」：下载 Setup.exe → 静默覆盖 → 自动重启到新版本；应用开着时升级由 Restart Manager 收尾。
3. 交互卸载默认保留数据；勾选删除或 `/REMOVEDATA` 时 `%APPDATA%\MQTTX-GPUI` 整目录消失；`updates/` 与 `.last-update-check` 恒清。
4. 便携 exe OTA 仍走 7z 自替换，不写注册表。
5. 与官方 Electron MQTTX 同机互不影响；已安装版在 Release 缺 setup 资产时报「没有当前平台产物」而不退回 7z。
6. 屏蔽 GitHub 后能从 Gitee 镜像下载 Setup.exe 完成升级。
