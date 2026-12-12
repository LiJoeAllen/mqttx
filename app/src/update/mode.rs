//! 运行模式判定：区分「已安装版」（Setup 安装，注册表有卸载信息）与「便携版」。
//!
//! Windows 判定顺序：注册表 `InstallLocation` 与当前 exe 目录匹配 →
//! 同目录存在 `unins000.exe` 兜底 → 便携版；非 Windows 平台恒为便携版。
//! 结果用 [`std::sync::OnceLock`] 进程内缓存，后续资产挑选与安装分流据此判定。

use std::path::Path;

use super::InstallMode;

/// 当前进程的运行模式（进程内只判定一次，结果缓存）。
pub fn install_mode() -> InstallMode {
    static MODE: std::sync::OnceLock<InstallMode> = std::sync::OnceLock::new();
    *MODE.get_or_init(detect)
}

/// 判定当前 exe 是否处于「已安装」形态（只有 Windows 有 Setup 安装形态）。
fn detect() -> InstallMode {
    // 非 Windows 平台没有安装形态，恒为便携版。cfg! 展开为运行时布尔：
    // 下方判定代码在所有平台都会被编译（纯函数可跨平台测试），但实际不执行。
    if !cfg!(windows) {
        return InstallMode::Portable;
    }
    let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.to_path_buf()))
    else {
        return InstallMode::Portable;
    };
    // 注册表卸载信息记录的安装目录与当前 exe 目录一致 → 安装版
    if let Some(location) = registry_install_location()
        && install_dir_matches(&exe_dir, &location)
    {
        return InstallMode::Installed;
    }
    // 注册表缺失/被清理时，同目录的卸载器是安装版的兜底信号
    if has_uninstaller_marker(&exe_dir) {
        return InstallMode::Installed;
    }
    InstallMode::Portable
}

/// 判断 exe 所在目录与注册表记录的安装目录是否同一目录：两边小写化、
/// `\` 归一为 `/`、去掉 `\\?\` 前缀与尾部 `/` 后再比较（Inno Setup 写入
/// 的路径风格与进程实际路径不一定一致）。
pub(crate) fn install_dir_matches(exe_dir: &Path, install_location: &str) -> bool {
    fn normalize(s: &str) -> String {
        let mut s = s.to_lowercase().replace('\\', "/");
        if let Some(stripped) = s.strip_prefix("//?/") {
            s = stripped.to_string();
        }
        while s.ends_with('/') {
            s.pop();
        }
        s
    }
    !install_location.is_empty()
        && normalize(&exe_dir.to_string_lossy()) == normalize(install_location)
}

/// 判断目录下是否存在 Inno Setup 卸载器 `unins000.exe`（注册表卸载信息
/// 缺失或被清理时，这是「已安装版」的兜底信号）。
pub(crate) fn has_uninstaller_marker(exe_dir: &Path) -> bool {
    exe_dir.join("unins000.exe").is_file()
}

/// 读注册表卸载信息里的 `InstallLocation`（HKCU 下 Inno Setup 写入的安装目录）。
/// 键不存在、读取失败或值为空一律返回 None，交由调用方兜底判定。
///
/// 便携版常被复制/移动目录，注册表位置与实际目录不一致时会自然落空，
/// 因此本函数的失败绝不致命。
#[cfg(windows)]
fn registry_install_location() -> Option<String> {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::PCWSTR;

    use super::UNINSTALL_SUBKEY;

    // RegGetValueW 的字符串参数要求 NUL 结尾的 UTF-16
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    let subkey = wide(UNINSTALL_SUBKEY);
    let value = wide("InstallLocation");
    // 缓冲给足（安装路径远短于 512 个 UTF-16 码元）；缓冲不足等任何失败
    // 都返回 None 走卸载器兜底，不会误判
    let mut buf = [0u16; 512];
    let mut len = (buf.len() as u32) * 2; // 入参为缓冲区字节数
    let err = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    if err != ERROR_SUCCESS {
        return None;
    }
    // 出参 len 为写入字节数（含结尾 NUL）；空值视为未记录安装位置
    let chars = (len as usize / 2).saturating_sub(1).min(buf.len());
    let location = String::from_utf16_lossy(&buf[..chars]);
    (!location.is_empty()).then_some(location)
}

/// 非 Windows 平台没有注册表，视为查不到安装信息（调用方走兜底/便携分支）。
#[cfg(not(windows))]
fn registry_install_location() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn install_dir_matches_ignores_case_slashes_and_prefix() {
        assert!(install_dir_matches(
            Path::new(r"C:\Progs\MQTTX-GPUI"),
            r"c:/progs/mqttx-gpui/"
        ));
        assert!(install_dir_matches(
            Path::new(r"\\?\C:\Progs\MQTTX-GPUI"),
            r"C:\Progs\MQTTX-GPUI"
        ));
        assert!(!install_dir_matches(
            Path::new(r"C:\Progs\MQTTX-GPUI2"),
            r"C:\Progs\MQTTX-GPUI"
        ));
    }

    #[test]
    fn uninstaller_marker_detected() {
        let d = std::env::temp_dir().join(format!(
            "mqttx-mode-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        assert!(!has_uninstaller_marker(&d));
        std::fs::write(d.join("unins000.exe"), b"").unwrap();
        assert!(has_uninstaller_marker(&d));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn install_mode_is_total() {
        assert!(matches!(
            install_mode(),
            InstallMode::Installed | InstallMode::Portable
        ));
    }
}
