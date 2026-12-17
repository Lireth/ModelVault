//! 系统 Shell 能力（对应旧 `shell.openPath` / `shell.showItemInFolder` /
//! `shell.openExternal`）：
//! - 外链仅允许白名单主机（`security::is_allowed_external_url`）；
//! - 路径一律以参数数组传给系统文件管理器，不经过 `cmd /c start` 等命令拼接；
//! - Windows 下使用 `ShellExecuteW` / `explorer /select`，其它平台回退系统命令。

use std::io;
use std::path::Path;

/// 用系统默认程序打开目录（`app:openLogs`）。
pub fn open_directory(dir: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("explorer")
            .arg(dir)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(dir).spawn()?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open").arg(dir).spawn()?;
        Ok(())
    }
}

/// 在系统资源管理器中选中文件（`models:reveal` 与右键菜单「打开所在文件夹」）。
pub fn show_item_in_folder(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // Explorer 参数形式：/select,"<path>"；Command 参数数组不做 shell 解析，
        // 路径中的空格/中文/特殊字符按 Windows 参数引用规则整体传递。
        // Explorer 要求 `/select,"<path>"` 形态；Windows 路径不允许双引号，
        // 使用 raw_arg 避免 Rust 对整段参数再包一层引号导致 /select 失效。
        std::process::Command::new("explorer")
            .raw_arg(format!("/select,\"{}\"", path.display()))
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn()?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let parent = path.parent().unwrap_or(path);
        std::process::Command::new("xdg-open").arg(parent).spawn()?;
        Ok(())
    }
}

/// 仅拉起白名单 https 外链（渲染层 `window.open` / `<a target="_blank">` 收口）。
pub fn open_external_url(raw: &str) -> Result<(), String> {
    if !super::security::is_allowed_external_url(raw) {
        return Err("已拦截非白名单外链打开请求".to_string());
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        let verb: Vec<u16> = "open\0".encode_utf16().collect();
        let target: Vec<u16> = raw.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let result = ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            );
            // ShellExecuteW 返回值 > 32 表示成功（HINSTANCE 强转 usize）
            if result as usize <= 32 {
                return Err("无法调用系统默认浏览器".to_string());
            }
        }
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(raw)
            .spawn()
            .map(|_| ())
            .map_err(|err| err.to_string())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(raw)
            .spawn()
            .map(|_| ())
            .map_err(|err| err.to_string())
    }
}

/// 启动阶段/致命错误原生错误框（不依赖插件状态，可在 Tauri 初始化前调用）。
pub fn show_error_box(title: &str, message: &str) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};

        let title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        let body: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                body.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONERROR,
            );
        }
    }
    #[cfg(not(windows))]
    {
        eprintln!("[ModelVault] {title}: {message}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_external_url_rejects_non_whitelisted_targets() {
        assert!(open_external_url("https://evil.example/x").is_err());
        assert!(open_external_url("file:///C:/Windows/system32/calc.exe").is_err());
        assert!(open_external_url("javascript:alert(1)").is_err());
    }
}
