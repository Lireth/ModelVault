//! 系统信息与平台检测（对应旧 `process.platform/arch/versions`、`os.release()`、
//! `app.getLocale()` 的非敏感子集）。
//!
//! 仅暴露排障所需的版本/平台/架构/区域信息；不读取环境变量、用户名、主机名
//! 等可能包含敏感数据的内容，避免扩大诊断面风险。

use serde_json::{json, Value};

/// Node 风格架构名（与旧 `process.arch` 对齐）。
pub fn arch_name() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "x86" => "ia32",
        "aarch64" => "arm64",
        other => other,
    }
}

/// 运行平台族（与 Node `os.platform` 取词习惯一致）。
pub fn family_name() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "unix"
    } else {
        "unix"
    }
}

/// 操作系统版本描述（Windows 走 ntdll!RtlGetVersion，避免清单兼容层伪报版本）。
pub fn os_version() -> String {
    #[cfg(windows)]
    {
        windows_os_version().unwrap_or_else(|| "unknown".to_string())
    }
    #[cfg(not(windows))]
    {
        "unknown".to_string()
    }
}

#[cfg(windows)]
fn windows_os_version() -> Option<String> {
    use windows_sys::Win32::Foundation::HMODULE;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

    #[repr(C)]
    struct RtlOsVersionInfoW {
        dw_os_version_info_size: u32,
        dw_major_version: u32,
        dw_minor_version: u32,
        dw_build_number: u32,
        dw_platform_id: u32,
        sz_csd_version: [u16; 128],
    }

    type RtlGetVersionFn = unsafe extern "system" fn(*mut RtlOsVersionInfoW) -> i32;

    let module_name: Vec<u16> = "ntdll.dll\0".encode_utf16().collect();
    let proc_name = b"RtlGetVersion\0";
    unsafe {
        let module: HMODULE = GetModuleHandleW(module_name.as_ptr());
        if module.is_null() {
            return None;
        }
        let proc = GetProcAddress(module, proc_name.as_ptr());
        if proc.is_none() {
            return None;
        }
        let func: RtlGetVersionFn = std::mem::transmute(proc);
        let mut info = RtlOsVersionInfoW {
            dw_os_version_info_size: std::mem::size_of::<RtlOsVersionInfoW>() as u32,
            dw_major_version: 0,
            dw_minor_version: 0,
            dw_build_number: 0,
            dw_platform_id: 0,
            sz_csd_version: [0; 128],
        };
        let status = func(&mut info);
        if status != 0 {
            return None;
        }
        Some(format!(
            "{}.{}.{}",
            info.dw_major_version, info.dw_minor_version, info.dw_build_number
        ))
    }
}

/// 系统区域标识（Windows GetUserDefaultLocaleName，失败回退环境变量/unknown）。
pub fn locale() -> String {
    #[cfg(windows)]
    {
        if let Some(value) = windows_locale() {
            return value;
        }
    }
    for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(value) = std::env::var(key) {
            if !value.is_empty() {
                return value;
            }
        }
    }
    "unknown".to_string()
}

#[cfg(windows)]
fn windows_locale() -> Option<String> {
    use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;

    let mut buffer = [0u16; 85];
    let len = unsafe { GetUserDefaultLocaleName(buffer.as_mut_ptr(), buffer.len() as i32) };
    if len <= 0 {
        return None;
    }
    let end = (len as usize).saturating_sub(1).min(buffer.len());
    let text = String::from_utf16_lossy(&buffer[..end]);
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// 系统信息快照（内部命令 `system_get_info` 使用，与 `app:getInfo` 旧字段兼容）。
pub fn system_info_json() -> Value {
    json!({
        "name": "ModelVault",
        "version": super::app_version(),
        "platform": super::platform_name(),
        "arch": arch_name(),
        "family": family_name(),
        "osVersion": os_version(),
        "locale": locale(),
        "isDev": super::is_dev(),
        "buildMode": super::build_mode(),
        "userDataDir": modelvault_core::paths::user_data_dir().to_string_lossy(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arch_and_family_are_non_empty() {
        assert!(!arch_name().is_empty());
        assert!(!family_name().is_empty());
        assert!(!locale().is_empty());
    }

    #[test]
    fn system_info_exposes_expected_fields_without_secrets() {
        let info = system_info_json();
        assert_eq!(info["name"], "ModelVault");
        assert!(info.get("platform").is_some());
        assert!(info.get("arch").is_some());
        assert!(info.get("locale").is_some());
        assert!(info.get("userDataDir").is_some());
        // 不包含用户名/环境变量等敏感字段
        assert!(info.get("username").is_none());
        assert!(info.get("homeDir").is_none());
    }

    #[cfg(windows)]
    #[test]
    fn windows_version_has_numeric_segments() {
        let version = os_version();
        if version != "unknown" {
            let parts: Vec<_> = version.split('.').collect();
            assert_eq!(parts.len(), 3, "版本应为 major.minor.build: {version}");
            assert!(parts.iter().all(|p| p.parse::<u32>().is_ok()));
        }
    }
}
