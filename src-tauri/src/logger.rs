//! 轻量日志模块（对齐旧 `src/main/logger.js` 的文件位置与命名）：
//!
//! - 日志目录：`%APPDATA%\modelvault\logs`；
//! - 文件命名：`modelvault-YYYY-MM-DD.log`（本地日期），单文件超过 5MB 滚动为
//!   `.1.log` … `.4.log` 分片（每日最多 5 个文件，超出仅保留标准输出）；
//! - 保留期 14 天，写日志时按天复核清理；
//! - 文件写入失败静默降级，不影响主流程。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use modelvault_core::paths::{io_path, log_dir};

const RETENTION_DAYS: i64 = 14;
const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;
const MAX_LOG_FILES_PER_DAY: u32 = 5;

static WRITE_LOCK: Mutex<()> = Mutex::new(());
static LAST_CLEAN_DATE: Mutex<String> = Mutex::new(String::new());

/// 本地日期与时间（`YYYY-MM-DD`、`HH:MM:SS`）。
fn local_now() -> (String, String) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::SYSTEMTIME;
        use windows_sys::Win32::System::SystemInformation::GetLocalTime;
        let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
        unsafe { GetLocalTime(&mut st) };
        (
            format!("{:04}-{:02}-{:02}", st.wYear, st.wMonth, st.wDay),
            format!("{:02}:{:02}:{:02}", st.wHour, st.wMinute, st.wSecond),
        )
    }
    #[cfg(not(windows))]
    {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let days = secs.div_euclid(86_400);
        let rem = secs.rem_euclid(86_400);
        (
            format_utc_date(days),
            format!("{:02}:{:02}:{:02}", rem / 3600, (rem % 3600) / 60, rem % 60),
        )
    }
}

/// 将 Unix 天数转换为 `YYYY-MM-DD`（Howard Hinnant civil_from_days 算法）。
fn format_utc_date(days_since_epoch: i64) -> String {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}")
}

fn utc_date_offset(days: i64) -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    format_utc_date(secs.div_euclid(86_400) + days)
}

/// 清理超过保留期的旧日志（失败忽略）。
fn clean_expired_logs(dir: &Path) {
    let cutoff = utc_date_offset(-RETENTION_DAYS);
    let Ok(reader) = fs::read_dir(io_path(dir)) else {
        return;
    };
    for entry in reader.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(rest) = name.strip_prefix("modelvault-") else {
            continue;
        };
        let date_part: String = rest.chars().take(10).collect();
        if date_part.len() == 10
            && date_part.as_bytes()[4] == b'-'
            && rest.ends_with(".log")
            && date_part < cutoff
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn log_file_path(dir: &Path, date: &str, index: u32) -> PathBuf {
    if index == 0 {
        dir.join(format!("modelvault-{date}.log"))
    } else {
        dir.join(format!("modelvault-{date}.{index}.log"))
    }
}

/// 写入一条日志（控制台 + 文件；不抛异常）。
pub fn write(level: &str, message: &str) {
    let (date, time) = local_now();
    let sanitized = message
        .replace('\r', "\\r")
        .replace('\n', "\\n")
        .replace('\t', "\\t");
    let line = format!("[{date} {time}] [{level}] {sanitized}\n");
    if level == "ERROR" {
        eprintln!("{line}");
    } else {
        print!("{line}");
    }
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = log_dir();
    if fs::create_dir_all(io_path(&dir)).is_err() {
        return;
    }
    {
        let mut last = LAST_CLEAN_DATE.lock().unwrap_or_else(|p| p.into_inner());
        if last.as_str() != date {
            *last = date.clone();
            clean_expired_logs(&dir);
        }
    }
    let line_bytes = line.as_bytes();
    for index in 0..MAX_LOG_FILES_PER_DAY {
        let path = log_file_path(&dir, &date, index);
        let existing = fs::metadata(io_path(&path)).map(|m| m.len()).unwrap_or(0);
        if existing > 0 && existing + line_bytes.len() as u64 > MAX_LOG_BYTES {
            continue;
        }
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(io_path(&path))
        {
            let _ = file.write_all(line_bytes);
        }
        return;
    }
}

pub fn info(message: impl AsRef<str>) {
    write("INFO", message.as_ref());
}

pub fn warn(message: impl AsRef<str>) {
    write("WARN", message.as_ref());
}

pub fn error(message: impl AsRef<str>) {
    write("ERROR", message.as_ref());
}

/// 安装全局 panic 钩子：未捕获 panic 写入日志（保留默认 stderr 输出）。
pub fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        error(format!("未捕获异常: {info}"));
        default_hook(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_dates_and_log_paths() {
        assert_eq!(format_utc_date(0), "1970-01-01");
        assert_eq!(format_utc_date(20_000), "2024-10-04");
        let dir = PathBuf::from(r"C:\logs");
        assert_eq!(
            log_file_path(&dir, "2026-12-18", 0),
            PathBuf::from(r"C:\logs\modelvault-2026-12-18.log")
        );
        assert_eq!(
            log_file_path(&dir, "2026-12-18", 2),
            PathBuf::from(r"C:\logs\modelvault-2026-12-18.2.log")
        );
    }
}
