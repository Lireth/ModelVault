//! 图片协议 HTTP 缓存与条件请求工具（对齐旧 `protocol/http-cache.js`）。

use std::time::{SystemTime, UNIX_EPOCH};

/// 判断路径是否为内容不可变资产（`.modelvault/covers|thumbs`）。
pub fn is_immutable_asset_path(real_path: &str) -> bool {
    if real_path.is_empty() {
        return false;
    }
    let normalized = real_path.replace('\\', "/").to_ascii_lowercase();
    normalized.contains("/.modelvault/covers/") || normalized.contains("/.modelvault/thumbs/")
}

/// 缓存策略：不可变资产一年 immutable，其余 no-cache。
pub fn cache_control_value(immutable: bool) -> &'static str {
    if immutable {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    }
}

/// 由 mtime(ms)+size 构造弱 ETag（与旧 `etagForStat` 同格式）。
pub fn etag_for_stat(mtime_ms: f64, size: u64) -> String {
    format!("W/\"{}-{}\"", format_mtime_number(mtime_ms), size)
}

fn format_mtime_number(value: f64) -> String {
    if value.is_finite() && value.fract() == 0.0 {
        format!("{}", value as i64)
    } else if value.is_finite() {
        // 避免长小数，最大 3 位小数（与 Node mtimeMs 常见精度一致的有效比较）
        let text = format!("{value:.3}");
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        "0".to_string()
    }
}

/// SystemTime → 毫秒浮点（等价 Node `stat.mtimeMs`）。
pub fn system_time_to_mtime_ms(time: SystemTime) -> f64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => {
            duration.as_secs() as f64 * 1000.0 + duration.subsec_nanos() as f64 / 1_000_000.0
        }
        Err(error) => {
            let duration = error.duration();
            -(duration.as_secs() as f64 * 1000.0 + duration.subsec_nanos() as f64 / 1_000_000.0)
        }
    }
}

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = if month > 2 { month - 3 } else { month + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + day as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// 生成 HTTP 日期头（`Wed, 21 Oct 2015 07:28:00 GMT`，UTC）。
pub fn http_date(time: SystemTime) -> String {
    let secs = time
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    let weekday = WEEKDAYS[(days + 4).rem_euclid(7) as usize];
    let month_name = MONTHS[(month.saturating_sub(1) as usize).min(11)];
    format!("{weekday}, {day:02} {month_name} {year:04} {hour:02}:{minute:02}:{second:02} GMT")
}

/// 解析 HTTP 日期为 Unix 秒；仅支持标准 IMF-fixdate 形态（浏览器回传 Last-Modified）。
pub fn parse_http_date(value: &str) -> Option<i64> {
    let mut parts = value.split_whitespace();
    let _weekday = parts.next()?;
    let day: u32 = parts.next()?.parse().ok()?;
    let month_text = parts.next()?;
    let month = MONTHS.iter().position(|m| *m == month_text)? as u32 + 1;
    let year: i64 = parts.next()?.parse().ok()?;
    let time = parts.next()?;
    let mut time_parts = time.split(':');
    let hour: i64 = time_parts.next()?.parse().ok()?;
    let minute: i64 = time_parts.next()?.parse().ok()?;
    let second: i64 = time_parts.next()?.parse().ok()?;
    if hour > 23 || minute > 59 || second > 60 || day == 0 || day > 31 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3600 + minute * 60 + second)
}

/// 条件请求命中判定（If-None-Match 优先；未命中不降级 IMS，RFC 7232）。
pub fn is_conditional_hit(
    if_none_match: Option<&str>,
    if_modified_since: Option<&str>,
    mtime_ms: f64,
    size: u64,
) -> bool {
    if let Some(inm) = if_none_match.filter(|value| !value.is_empty()) {
        let etag = etag_for_stat(mtime_ms, size);
        let opaque = etag.strip_prefix("W/").unwrap_or(&etag);
        return inm.split(',').any(|candidate| {
            let value = candidate.trim();
            value == "*" || value.strip_prefix("W/").unwrap_or(value) == opaque
        });
    }
    if let Some(ims) = if_modified_since.filter(|value| !value.is_empty()) {
        if let Some(since_secs) = parse_http_date(ims) {
            let since_ms = since_secs as f64 * 1000.0;
            let truncated = mtime_ms - mtime_ms.rem_euclid(1000.0);
            return truncated <= since_ms;
        }
    }
    false
}

/// 代理响应允许透传的上游头白名单。
pub const PROXY_SAFE_RESPONSE_HEADERS: &[&str] = &[
    "Content-Type",
    "Accept-Ranges",
    "Content-Range",
    "ETag",
    "Last-Modified",
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn immutable_detection_matches_legacy() {
        assert!(is_immutable_asset_path(r"C:\lib\.modelvault\covers\1.png"));
        assert!(is_immutable_asset_path(r"D:/m/.modelvault/thumbs/a.jpg"));
        assert!(!is_immutable_asset_path(r"C:\lib\model.preview.png"));
        assert!(!is_immutable_asset_path(""));
        assert_eq!(
            cache_control_value(true),
            "public, max-age=31536000, immutable"
        );
        assert_eq!(cache_control_value(false), "no-cache");
    }

    #[test]
    fn etag_and_conditional_request_rules() {
        let etag = etag_for_stat(1_700_000_000_123.0, 42);
        assert_eq!(etag, "W/\"1700000000123-42\"");
        assert!(is_conditional_hit(
            Some(&etag),
            None,
            1_700_000_000_123.0,
            42
        ));
        assert!(is_conditional_hit(
            Some(etag.trim_start_matches("W/")),
            None,
            1_700_000_000_123.0,
            42
        ));
        assert!(is_conditional_hit(Some("*"), None, 1_700_000_000_123.0, 42));
        // INM 未命中不降级 IMS
        let ims = http_date(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_001));
        assert!(!is_conditional_hit(
            Some("\"bogus\""),
            Some(ims.as_str()),
            1_700_000_000_123.0,
            42
        ));
        // IMS 命中（秒级截断）
        let ims_hit = http_date(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000));
        assert!(is_conditional_hit(
            None,
            Some(ims_hit.as_str()),
            1_700_000_000_123.0,
            42
        ));
    }

    #[test]
    fn http_date_formats_and_parses_known_dates() {
        let epoch = http_date(UNIX_EPOCH);
        assert_eq!(epoch, "Thu, 01 Jan 1970 00:00:00 GMT");
        let sample = SystemTime::UNIX_EPOCH + Duration::from_secs(1_445_412_480);
        assert_eq!(http_date(sample), "Wed, 21 Oct 2015 07:28:00 GMT");
        assert_eq!(
            parse_http_date("Wed, 21 Oct 2015 07:28:00 GMT"),
            Some(1_445_412_480)
        );
        assert_eq!(parse_http_date("bad date"), None);
    }
}
