//! OTA 自更新：以 GitHub Release 为主源、Gitee 镜像兜底。
//!
//! - [`check`] 检查最新版本与资产挑选（GitHub API → GitHub 页面 302 →
//!   Gitee 列表 API → Gitee 页面 302，逐级兜底）
//! - [`install`] 下载暂存（多通道重试+断点续传）、校验安装、同意标记与清理
//! - [`mode`] 判定运行模式（安装版/便携版），决定资产挑选与安装分流
//!
//! 本模块只暴露版本比较/资产命名等纯工具与二级模块的公开 API。

use std::path::PathBuf;

mod check;
mod install;
mod mode;

pub use check::{check_and_download, check_latest, is_offline_failure, pick_assets};
pub use install::{
    cleanup_old, clear_install_consent, discard_staged, download_and_stage,
    install_consent_matches, install_staged, load_staged, mark_install_consent,
};
pub use mode::install_mode;

/// 主更新源（GitHub Releases；仓库公开，API 与附件下载均无需认证）。
///
/// - api.github.com 未认证配额为 60 次/小时/IP：共享出口 IP 打满时检查会失败，
///   按「错误仅记录、不打扰用户」静默降级，下次成功检查自动追上；
///   附件下载走 github.com CDN，不受 API 配额限制。
pub const RELEASES_API: &str = "https://api.github.com/repos/LiJoeAllen/mqttx/releases";
/// Releases 页面（github.com，非 API、无配额限制）：api.github.com 被限流时
/// 兜底发现最新 tag —— 跟踪 `{RELEASES_PAGE}/latest` 的 302，从最终 URL 取 tag，
/// 下载与校验按命名约定构造 URL，完整性（sha256）不受影响。
pub const RELEASES_PAGE: &str = "https://github.com/LiJoeAllen/mqttx/releases";
/// 镜像兜底源（Gitee）：检查链的最后一级。公开仓库的列表 API 免认证可用
/// （注意 Gitee v5 没有 /releases/latest API 端点，只能列出来再筛），
/// `/releases/latest` **页面** 会 302 到 `/releases/tag/<tag>`，与 GitHub 同构。
/// 附件与 `.sha256` 侧车下载免认证，URL 模式与 GitHub 一致
/// （`/releases/download/<tag>/<asset>`）。产物四件套由 .workflow/tag-build.yml
/// 在 tag 时发布（未配置 GITEE_TOKEN 参数时只暂存制品、不发 Release）。
pub const GITEE_RELEASES_API: &str = "https://gitee.com/api/v5/repos/LiJoeAllen/mqttx/releases";
/// Gitee Releases 页面（302 重定向发现 + 按命名约定构造下载 URL）。
pub const GITEE_RELEASES_PAGE: &str = "https://gitee.com/LiJoeAllen/mqttx/releases";
/// 最后一搏的下载镜像（GitCode）：API 强制 token、`/releases/latest` 页面是 SPA
/// 无重定向，因此**不能用于发现**；但 Release 附件若已由人工/后续流水线发布，
/// 其下载 URL 与 GitHub/Gitee 同构。仅在其它通道全部失败时按命名约定尝试，
/// 垃圾响应由 sha256 校验兜底，不会误装。
pub const GITCODE_RELEASES_PAGE: &str = "https://gitcode.com/JoeAllen/mqttx/releases";
/// 更新源展示名（设置对话框「关于」）。
pub const UPDATE_SOURCE: &str = "GitHub + Gitee";

/// Windows Setup 安装包的 Inno Setup AppId（打包端 .iss 脚本与此一致）。
/// 后续安装路径用它识别本应用的安装实例（注册表卸载信息、安装目录）。
pub const INSTALL_APP_ID: &str = "{6F2A9C41-3D7B-4E58-9A1C-B8E4D5F60721}";
/// Windows 卸载注册表子键（Inno Setup 默认命名：`{AppId}_is1`）。
/// 据此判断当前是否为「已安装」（Setup）版本，决定更新走静默安装还是自替换。
pub const UNINSTALL_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{6F2A9C41-3D7B-4E58-9A1C-B8E4D5F60721}_is1";

const HTTP_TIMEOUT_SECS: u64 = 30;

/// 更新成功的来源渠道（展示与错误提示用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    /// GitHub API（信息最全）
    GitHubApi,
    /// GitHub Releases 页面 302 重定向发现
    GitHubRedirect,
    /// Gitee 列表 API（免认证）
    GiteeApi,
    /// Gitee Releases 页面 302 重定向发现
    GiteeRedirect,
}

impl SourceKind {
    /// 展示名（技术词不翻译）。
    pub fn label(self) -> &'static str {
        match self {
            SourceKind::GitHubApi | SourceKind::GitHubRedirect => "GitHub",
            SourceKind::GiteeApi | SourceKind::GiteeRedirect => "Gitee",
        }
    }
}

/// 更新交付形态：决定安装路径走 Setup 静默安装还是自替换。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallMode {
    /// 已安装版（Setup 安装，注册表有卸载信息）→ 静默安装新 Setup。
    Installed,
    /// 便携版（裸二进制 / 7z 解压运行）→ 沿用自替换安装。
    Portable,
}

/// 附件（及暂存物）的类型，由命名约定判定（见 [`kind_from_asset_name`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetKind {
    /// Windows Setup 安装包（`-{triple}-setup.exe`）。
    Installer,
    /// 7z 压缩包（下载后解压出裸二进制暂存）。
    SevenZ,
    /// 裸二进制（旧发布方式的回退路径）。
    RawBinary,
}

/// 发现的可用更新。
#[derive(Debug, Clone)]
pub struct UpdateInfo {
    /// 新版本号（不含 v 前缀），记录发现渠道
    pub version: String,
    /// Release 说明（Markdown 原文）
    pub notes: String,
    /// 附件名（判断 7z 压缩包 / 裸二进制）
    pub asset_name: String,
    /// 附件类型（Setup 安装包 / 7z / 裸二进制），由附件名按命名约定判定
    pub kind: AssetKind,
    /// 平台对应产物下载地址
    pub asset_url: String,
    /// sha256 校验文件地址（若 Release 提供了 `.sha256` 侧车）
    pub sha256_url: Option<String>,
    /// 产物字节数（API 提供，用于下载进度）；镜像源可能缺 size 字段 → 0（进度未知、大小对账跳过）
    pub size: u64,
    /// 发现渠道
    pub source: SourceKind,
}

/// 当前版本。测试可用环境变量 `MQTTX_VERSION_OVERRIDE` 伪装旧版本，
/// 验证"发现新版本"路径。
pub fn current_version() -> &'static str {
    static VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    VERSION.get_or_init(|| {
        std::env::var("MQTTX_VERSION_OVERRIDE")
            .unwrap_or_else(|_| env!("CARGO_PKG_VERSION").to_string())
    })
}

/// 构建目标的平台三元组，需与 release.yml / publish 脚本的产物命名一致。
///
/// 架构取自 `std::env::consts::ARCH` 而非写死：写死 x86_64 会让 Apple Silicon /
/// ARM Linux 客户端永远挑不到自己的产物（发布脚本能产出 aarch64 资产，但无人下载），
/// 甚至在只有 x86_64 资产时把错误架构的二进制装上去。
pub fn platform_triple() -> String {
    let arch = std::env::consts::ARCH;
    if cfg!(windows) {
        format!("{arch}-pc-windows-msvc")
    } else if cfg!(target_os = "macos") {
        format!("{arch}-apple-darwin")
    } else {
        format!("{arch}-unknown-linux-gnu")
    }
}

/// 某版本解压后二进制的暂存名（与 CI 的命名约定 `mqttx-v<ver>-<triple>-mqttx[.exe]` 一致）。
pub fn binary_name_for(version: &str) -> String {
    let ext = if cfg!(windows) { ".exe" } else { "" };
    format!("mqttx-v{}-{}-mqttx{}", version, platform_triple(), ext)
}

/// 某版本的 7z 压缩附件名（打包端与此约定一致；内部为 [`binary_name_for`]）。
pub fn asset_name_for(version: &str) -> String {
    format!("{}.7z", binary_name_for(version))
}

/// 某版本的 Windows Setup 安装包附件名（与 CI 的命名约定
/// `mqttx-v<ver>-<triple>-setup.exe` 一致；仅 Windows 平台会发布该产物）。
pub fn setup_name_for(version: &str) -> String {
    format!("mqttx-v{version}-{}-setup.exe", platform_triple())
}

/// 按命名约定从附件名判定其类型：`-setup.exe` 后缀 → Installer，
/// `.7z` 后缀 → SevenZ，其余 → RawBinary。
pub fn kind_from_asset_name(name: &str) -> AssetKind {
    if name.ends_with("-setup.exe") {
        AssetKind::Installer
    } else if name.ends_with(".7z") {
        AssetKind::SevenZ
    } else {
        AssetKind::RawBinary
    }
}

/// 去掉 v 前缀与预发布后缀（`-` 及之后），返回数字主体。
fn release_part(v: &str) -> &str {
    let v = v.trim().trim_start_matches(['v', 'V']);
    match v.find('-') {
        Some(i) => &v[..i],
        None => v,
    }
}

/// 从版本字符串提取数字段（容忍 v 前缀；预发布后缀（`-` 之后）不参与比较）。
pub fn parse_version(v: &str) -> Vec<u32> {
    release_part(v)
        .split('.')
        .filter_map(|s| s.parse::<u32>().ok())
        .collect()
}

/// a 是否比 b 新（按数字段逐位比较，缺失段视为 0）。
/// 预发布版本（含 `-` 后缀）不会比同数字段的正式版新（semver 语义）。
pub fn is_newer(a: &str, b: &str) -> bool {
    let (a, b) = (parse_version(a), parse_version(b));
    let len = a.len().max(b.len());
    for i in 0..len {
        let (x, y) = (
            a.get(i).copied().unwrap_or(0),
            b.get(i).copied().unwrap_or(0),
        );
        if x != y {
            return x > y;
        }
    }
    false
}

/// 从 Release JSON 里挑选当前平台的产物与 sha256 侧车。
/// 优先 7z 压缩包（体积小、下载快）；Release 未提供 7z 时回退裸二进制
/// （兼容旧发布方式）。

#[derive(Debug, Clone)]
pub struct StagedUpdate {
    pub version: String,
    pub path: PathBuf,
    /// 暂存二进制的 sha256（小写 hex）。
    ///
    /// 注意它与 Release 附件的 `.sha256` 侧车不是同一个东西：侧车校验的是**下载到的
    /// 压缩包**，这里是**解压/落盘后的最终二进制**。安装同意标记绑定该哈希，安装前
    /// 也会用它复核，防止"下载校验通过"到"下次启动安装"之间文件被替换。
    pub sha256: String,
    /// 暂存物的类型（从暂存文件名按命名约定解析）
    pub kind: AssetKind,
}

/// 从暂存文件名解析「版本号 + 类型」，预发布后缀原样保留。
///
/// 与 [`setup_name_for`] / [`binary_name_for`] 的命名约定互逆：
/// `-setup.exe` 后缀（仅 Windows 会下载）→ Installer；`-{triple}-mqttx{ext}`
/// 后缀 → RawBinary；`.tmp` 中间产物与陌生命名一律返回 None。
pub fn parse_staged_name(name: &str) -> Option<(String, AssetKind)> {
    if name.contains(".tmp") {
        return None;
    }
    let body = name.strip_prefix("mqttx-v")?;
    if cfg!(windows) {
        let setup_suffix = format!("-{}-setup.exe", platform_triple());
        if let Some(v) = body.strip_suffix(&setup_suffix) {
            return Some((v.to_string(), AssetKind::Installer));
        }
    }
    let ext = if cfg!(windows) { ".exe" } else { "" };
    let suffix = format!("-{}-mqttx{ext}", platform_triple());
    body.strip_suffix(&suffix)
        .map(|v| (v.to_string(), AssetKind::RawBinary))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_compare() {
        assert!(is_newer("1.0.1", "1.0.0"));
        assert!(is_newer("v1.1.0", "1.0.9"));
        assert!(is_newer("2.0", "1.9.9"));
        // 预发布版本不比同数字段的正式版新（semver 语义）
        assert!(!is_newer("1.0.0-beta", "1.0.0"));
        assert!(!is_newer("1.0.0-beta.2", "1.0.0"));
        assert!(!is_newer("1.0.0", "1.0.0"));
        assert!(!is_newer("0.9", "1.0.0"));
        // 更高版本号的预发布仍是更新（1.0.1-beta > 1.0.0）
        assert!(is_newer("1.0.1-beta", "1.0.0"));
        assert_eq!(parse_version("v1.2.3-beta"), vec![1, 2, 3]);
        assert_eq!(parse_version("v1.2.3"), vec![1, 2, 3]);
    }

    #[test]
    fn setup_name_matches_ci_convention() {
        assert_eq!(
            setup_name_for("1.2.6"),
            format!("mqttx-v1.2.6-{}-setup.exe", platform_triple())
        );
    }

    #[test]
    fn kind_from_asset_name_maps_by_suffix() {
        assert_eq!(
            kind_from_asset_name(&setup_name_for("1.0")),
            AssetKind::Installer
        );
        assert_eq!(
            kind_from_asset_name(&asset_name_for("1.0")),
            AssetKind::SevenZ
        );
        assert_eq!(
            kind_from_asset_name(&binary_name_for("1.0")),
            AssetKind::RawBinary
        );
    }

    #[cfg(windows)]
    #[test]
    fn staged_name_parsing_keeps_prerelease_suffix() {
        assert_eq!(
            parse_staged_name(&setup_name_for("1.0.3-beta.1")),
            Some(("1.0.3-beta.1".into(), AssetKind::Installer))
        );
        assert_eq!(
            parse_staged_name(&binary_name_for("1.0.3")),
            Some(("1.0.3".into(), AssetKind::RawBinary))
        );
        assert_eq!(
            parse_staged_name(&binary_name_for("1.0.3-beta.1")),
            Some(("1.0.3-beta.1".into(), AssetKind::RawBinary))
        );
        assert_eq!(
            parse_staged_name(&format!("{}.1234.56.tmp", binary_name_for("1.0.3"))),
            None
        );
        assert_eq!(parse_staged_name("其他文件.exe"), None);
    }

    #[test]
    fn asset_naming_matches_ci_convention() {
        let ext = if cfg!(windows) { ".exe" } else { "" };
        // 附件为 7z 压缩包；解压出的二进制保留原命名
        assert_eq!(
            asset_name_for("1.0.1"),
            format!(
                "mqttx-v1.0.1-{triple}-mqttx{ext}.7z",
                triple = platform_triple()
            )
        );
        assert_eq!(
            binary_name_for("1.0.1"),
            format!(
                "mqttx-v1.0.1-{triple}-mqttx{ext}",
                triple = platform_triple()
            )
        );
    }

    #[test]
    fn pick_assets_prefers_7z_over_raw_binary() {
        // 附件名按**当前平台**三元组构造：写死 x86_64-pc-windows-msvc 会让本测试
        // 只在 Windows 上通过，Linux CI 必红
        let triple = platform_triple();
        let bin = if cfg!(windows) { "mqttx.exe" } else { "mqttx" };
        let base = format!("mqttx-v1.0.1-{triple}-{bin}");
        let (n_bin, n_bin_sha, n_7z, n_7z_sha) = (
            base.clone(),
            format!("{base}.sha256"),
            format!("{base}.7z"),
            format!("{base}.7z.sha256"),
        );
        let rel: serde_json::Value = serde_json::json!({
            "tag_name": "v1.0.1",
            "assets": [
                {"name": n_bin, "size": 21000000, "browser_download_url": "https://x/bin"},
                {"name": n_bin_sha, "size": 65, "browser_download_url": "https://x/bin.sha256"},
                {"name": n_7z, "size": 9000000, "browser_download_url": "https://x/bin.7z"},
                {"name": n_7z_sha, "size": 65, "browser_download_url": "https://x/bin.7z.sha256"}
            ]
        });
        let (name, url, size, sha) =
            check::pick_assets_with_mode(&rel, InstallMode::Portable).expect("应选中 7z");
        assert!(name.ends_with(".7z"), "应优先 7z 压缩包，实际 {name}");
        assert_eq!(url, "https://x/bin.7z");
        assert_eq!(size, 9000000);
        assert_eq!(sha.as_deref(), Some("https://x/bin.7z.sha256"));
    }

    #[test]
    fn pick_assets_falls_back_to_raw_binary() {
        // 旧发布方式只有裸二进制：仍可被选中
        let triple = platform_triple();
        let bin = if cfg!(windows) { "mqttx.exe" } else { "mqttx" };
        let base = format!("mqttx-v1.0.1-{triple}-{bin}");
        let (n_bin, n_sha) = (base.clone(), format!("{base}.sha256"));
        let rel: serde_json::Value = serde_json::json!({
            "tag_name": "v1.0.1",
            "assets": [
                {"name": n_bin, "size": 19132928, "browser_download_url": "https://x/bin"},
                {"name": n_sha, "size": 65, "browser_download_url": "https://x/bin.sha256"}
            ]
        });
        let (name, url, _size, sha) =
            check::pick_assets_with_mode(&rel, InstallMode::Portable).expect("应回退裸二进制");
        assert!(name.ends_with(bin), "实际 {name}");
        assert_eq!(url, "https://x/bin");
        assert_eq!(sha.as_deref(), Some("https://x/bin.sha256"));
    }

    // 非约定命名的附件不得被选中：非 Windows 下旧实现的 ends_with("") 恒真，
    // 会把 .tar.gz / .deb 这类附件当成可执行文件下载并替换自身
    #[test]
    fn pick_assets_rejects_non_convention_assets() {
        let triple = platform_triple();
        let rel: serde_json::Value = serde_json::json!({
            "tag_name": "v1.0.1",
            "assets": [
                {"name": format!("mqttx-v1.0.1-{triple}.tar.gz"), "size": 1024,
                 "browser_download_url": "https://x/pkg.tar.gz"},
                {"name": format!("mqttx-v1.0.1-{triple}-debug"), "size": 1024,
                 "browser_download_url": "https://x/dbg"}
            ]
        });
        assert!(
            check::pick_assets_with_mode(&rel, InstallMode::Portable).is_none(),
            "非约定命名的附件不应被选中"
        );
    }

    #[test]
    fn pick_assets_skips_sidecars_and_other_platforms() {
        let rel: serde_json::Value = serde_json::json!({
            "tag_name": "v1.0.1",
            "assets": [
                {"name": "mqttx-v1.0.1-x86_64-pc-windows-msvc-mqttx.exe.sha256", "size": 65,
                 "browser_download_url": "https://x/side"},
            ]
        });
        if cfg!(windows) {
            // 只有侧车、没有主体 → 不应选中侧车
            assert!(check::pick_assets_with_mode(&rel, InstallMode::Portable).is_none());
        }
    }
}
