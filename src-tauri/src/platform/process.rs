//! 进程生命周期原语（对应旧 `src/main/utils/process.js`）：
//! - 解析更新安装自等待参数 `--wait-for-pid=<pid>`；
//! - 等待上一实例退出（最长 15s，200ms 轮询）；
//! - 进程存活探测（Windows OpenProcess/GetExitCodeProcess，EPERM 语义视为存活）。

use std::time::{Duration, Instant};

/// 从启动参数解析 `--wait-for-pid=<pid>`。
/// 合法 pid（1..=10 位数字、>0、不等于当前进程）返回 `Some(pid)`，否则 `None`。
pub fn parse_wait_for_pid<I, S>(args: I) -> Option<u32>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let current = std::process::id();
    for arg in args {
        let text = arg.as_ref();
        let Some(rest) = text.strip_prefix("--wait-for-pid=") else {
            continue;
        };
        if rest.is_empty() || rest.len() > 10 || !rest.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(pid) = rest.parse::<u32>() else {
            continue;
        };
        if pid > 0 && pid != current {
            return Some(pid);
        }
    }
    None
}

/// 进程是否仍存活。
#[cfg(windows)]
pub fn is_process_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_INVALID_PARAMETER};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    if pid == 0 {
        return false;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            // 参数无效 = 进程不存在；拒绝访问等其它失败按存活处理（与 Node EPERM 语义一致）
            return GetLastError() != ERROR_INVALID_PARAMETER;
        }
        let mut code: u32 = 0;
        let ok = GetExitCodeProcess(handle, &mut code);
        CloseHandle(handle);
        if ok == 0 {
            return true;
        }
        // STILL_ACTIVE = 259
        code == 259
    }
}

/// 进程是否仍存活（非 Windows 回退：无进程查询能力时视为已退出，避免阻塞启动）。
#[cfg(not(windows))]
pub fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}

/// 等待指定进程退出。
/// 已退出返回 `true`；超时仍存活返回 `false`。
pub fn wait_for_process_exit(pid: u32, timeout_ms: u64, interval_ms: u64) -> bool {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let interval = Duration::from_millis(interval_ms.max(10));
    loop {
        if !is_process_alive(pid) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(interval);
    }
}

/// 启动前按参数等待上一实例退出（仅更新安装场景会带该参数）。
pub fn wait_for_previous_instance_if_requested() {
    if let Some(pid) = parse_wait_for_pid(std::env::args().skip(1)) {
        eprintln!("[ModelVault] 更新启动：等待上一实例退出（pid={pid}）");
        let exited = wait_for_process_exit(pid, 15_000, 200);
        if !exited {
            eprintln!("[ModelVault] 等待上一实例超时，继续尝试启动（pid={pid}）");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_wait_for_pid_arguments() {
        let pid = std::process::id();
        let other = if pid == 1 { 2 } else { pid + 1 };
        assert_eq!(
            parse_wait_for_pid(["--wait-for-pid=123".to_string()]),
            Some(123)
        );
        assert_eq!(
            parse_wait_for_pid(["--other".to_string(), format!("--wait-for-pid={other}")]),
            Some(other)
        );
        // 当前进程 pid 不接受
        assert_eq!(parse_wait_for_pid([format!("--wait-for-pid={pid}")]), None);
    }

    #[test]
    fn rejects_invalid_wait_for_pid_arguments() {
        assert_eq!(parse_wait_for_pid(["--wait-for-pid=0"]), None);
        assert_eq!(parse_wait_for_pid(["--wait-for-pid=-1"]), None);
        assert_eq!(parse_wait_for_pid(["--wait-for-pid=abc"]), None);
        assert_eq!(parse_wait_for_pid(["--wait-for-pid=12345678901"]), None);
        assert_eq!(parse_wait_for_pid(Vec::<String>::new()), None);
    }

    #[test]
    fn current_process_is_alive() {
        assert!(is_process_alive(std::process::id()));
        assert!(!is_process_alive(0));
    }

    #[test]
    fn already_exited_process_returns_immediately() {
        let mut born = std::process::Command::new(if cfg!(windows) { "cmd" } else { "true" })
            .args(if cfg!(windows) {
                &["/C", "exit 0"][..]
            } else {
                &[][..]
            })
            .spawn()
            .expect("spawn short-lived command");
        let pid = born.id();
        let start = Instant::now();
        let result = wait_for_process_exit(pid, 3_000, 20);
        assert!(result, "短命进程应在超时前退出");
        assert!(start.elapsed() < Duration::from_secs(3));
        let _ = born.wait();
    }
}
