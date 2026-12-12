//! 平台专属窗口操作。当前仅 Windows：置顶 / 取消置顶。

/// 窗口置顶 / 取消置顶。返回是否成功（非 Windows 或句柄不可得为 false）。
pub fn set_topmost(window: &gpui_kit::Window, topmost: bool) -> bool {
    // 属性 cfg 分派而非 cfg!() 运行时判断：非 Windows 下 set_topmost_windows
    // 被 cfg 移除，cfg! 分支仍参与编译会报方法不存在（CI Test job 实测暴露）
    #[cfg(target_os = "windows")]
    {
        set_topmost_windows(window, topmost)
    }
    #[cfg(not(target_os = "windows"))]
    {
        set_topmost_windows(window, topmost)
    }
}

#[cfg(target_os = "windows")]
fn set_topmost_windows(window: &gpui_kit::Window, topmost: bool) -> bool {
    use raw_window_handle::RawWindowHandle;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        HWND_NOTOPMOST, HWND_TOPMOST, SET_WINDOW_POS_FLAGS, SetWindowPos,
    };

    // gpui 的 Window 自带同名方法，HasWindowHandle 必须全路径调用
    let handle = match raw_window_handle::HasWindowHandle::window_handle(window) {
        Ok(h) => h,
        Err(_) => return false,
    };
    // WindowHandle::raw 是私有字段；HasWindowHandle 的实现返回自身拷贝，
    // trait 方法在此类型上拿不到 RawWindowHandle，用 deref 后的 as_raw 途径
    let raw = handle.as_raw();
    #[allow(clippy::infallible_destructuring_match)]
    let RawWindowHandle::Win32(w) = raw else {
        return false;
    };
    let hwnd = HWND(w.hwnd.get() as *mut core::ffi::c_void);
    let insert = if topmost {
        HWND_TOPMOST
    } else {
        HWND_NOTOPMOST
    };
    let flags = SET_WINDOW_POS_FLAGS(SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    // windows 0.62 起 SetWindowPos 的插入位置参数改为 Option<HWND>
    unsafe { SetWindowPos(hwnd, Some(insert), 0, 0, 0, 0, flags).is_ok() }
}

#[cfg(not(target_os = "windows"))]
fn set_topmost_windows(_window: &gpui_kit::Window, _topmost: bool) -> bool {
    false
}

// 仅 Windows 采样路径使用；非 Windows 下该路径被 cfg 移除，常量会成为
// dead_code（CI 的 -D warnings 下即错误），按平台放行。
#[cfg(target_os = "windows")]
const SWP_NOSIZE: u32 = 0x0001;
#[cfg(target_os = "windows")]
const SWP_NOMOVE: u32 = 0x0002;
#[cfg(target_os = "windows")]
const SWP_NOACTIVATE: u32 = 0x0010;

// ─── 窗口材质（Mica） ────────────────────────────────────────────────────────

/// Mica 依赖 DWMWA_SYSTEMBACKDROP_TYPE，Windows 11 22H2（内部版本 22621）
/// 起可用。与 gpui 平台层保持同一版本边界（gpui-pre-windows 同样按 22621
/// 短路）：不支持的系统一律保持纯色背景，避免渲染出透出桌面的透明表面。
pub fn supports_mica() -> bool {
    #[cfg(target_os = "windows")]
    {
        windows_build_number() >= 22621
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// 应用 / 撤销 Mica 材质，返回是否生效（平台不支持或句柄不可得为 false）。
/// 运行时可调用：gpui 平台层的 Opaque 分支会显式清掉 backdrop。
pub fn set_window_material(window: &gpui_kit::Window, on: bool) -> bool {
    #[cfg(target_os = "windows")]
    {
        if !supports_mica() {
            return false;
        }
        let appearance = if on {
            gpui_kit::WindowBackgroundAppearance::MicaBackdrop
        } else {
            gpui_kit::WindowBackgroundAppearance::Opaque
        };
        window.set_background_appearance(appearance);
        true
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (window, on);
        false
    }
}

/// Windows 内部版本号（注册表 CurrentBuildNumber），读取失败返回 0。
#[cfg(target_os = "windows")]
fn windows_build_number() -> u32 {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        HKEY_LOCAL_MACHINE, REG_VALUE_TYPE, RRF_RT_REG_SZ, RegGetValueW,
    };
    use windows::core::HSTRING;

    let subkey = HSTRING::from("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
    let value = HSTRING::from("CurrentBuildNumber");
    let mut buf = [0u16; 16];
    let mut size = (buf.len() * 2) as u32;
    let mut ty = REG_VALUE_TYPE::default();
    let err = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            &subkey,
            &value,
            RRF_RT_REG_SZ,
            Some(&mut ty),
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if err != ERROR_SUCCESS {
        return 0;
    }
    let len = (size as usize / 2).min(buf.len());
    String::from_utf16_lossy(&buf[..len])
        .trim_end_matches('\0')
        .trim()
        .parse()
        .unwrap_or(0)
}
