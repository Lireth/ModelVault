//! 安全边界原语（对应旧 `src/main/utils/net.js` 与 `utils/log.js` 的系统级收口）：
//! - 外链域名白名单（`shell.openExternal` 拉起的唯一入口校验）；
//! - 日志文本单行净化（防渲染进程可控字符串伪造日志行）。
//!
//! 敏感信息策略：原 Electron 版本未使用 `safeStorage` / keytar 等密钥存储，
//! 本模块不新增任何明文秘密落盘入口；验签指纹等敏感配置继续仅从环境/构建期读取。

use url::Url;

/// 允许经系统默认浏览器拉起的精确主机白名单（禁止通配与子域放行）。
pub const ALLOWED_EXTERNAL_HOSTS: &[&str] = &["github.com", "civitai.com", "civitai.red"];

/// 校验外部 URL 是否允许拉起：必须为 https 且主机（含默认端口口径）命中白名单。
pub fn is_allowed_external_url(raw: &str) -> bool {
    if raw.trim().is_empty() {
        return false;
    }
    let Ok(parsed) = Url::parse(raw) else {
        return false;
    };
    if parsed.scheme() != "https" {
        return false;
    }
    // 显式非默认端口（如 https://github.com:8443）不命中白名单；
    // JS `URL.host` 会省略默认 443，因此这里统一按已知默认端口判定。
    if parsed.port_or_known_default() != Some(443) {
        return false;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    match parsed.host_str() {
        Some(host) => ALLOWED_EXTERNAL_HOSTS.contains(&host),
        None => false,
    }
}

/// 单行日志净化：`\n`/`\r`/`\t` 转为可见转义，其余 C0/C1 控制字符转为 `\xHH`。
/// 与旧 `sanitizeLogText` 逐码点语义一致。
pub fn sanitize_log_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || (0x7f..=0x9f).contains(&(c as u32)) => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_url_whitelist_matches_electron_contract() {
        assert!(is_allowed_external_url("https://github.com/a/b"));
        assert!(is_allowed_external_url("https://civitai.com/models/1"));
        assert!(is_allowed_external_url("https://civitai.red/models/1"));
        assert!(is_allowed_external_url("https://github.com:443/x"));

        // 非 https、子域、相似域名、userinfo 伪装、非默认端口均拒绝
        assert!(!is_allowed_external_url("http://github.com"));
        assert!(!is_allowed_external_url("https://www.github.com"));
        assert!(!is_allowed_external_url("https://github.com.evil.com"));
        assert!(!is_allowed_external_url("https://github.com@evil.com"));
        assert!(!is_allowed_external_url("https://github.com:8443"));
        assert!(!is_allowed_external_url(
            "file:///C:/Windows/system32/calc.exe"
        ));
        assert!(!is_allowed_external_url("not a url"));
        assert!(!is_allowed_external_url(""));
    }

    #[test]
    fn sanitize_log_text_keeps_single_line() {
        assert_eq!(
            sanitize_log_text("a\nb\r\tc\u{1b}[31m"),
            "a\\nb\\r\\tc\\x1b[31m"
        );
        assert_eq!(sanitize_log_text("正常中文"), "正常中文");
        assert_eq!(sanitize_log_text("\u{85}"), "\\x85");
    }
}
