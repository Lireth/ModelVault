//! 重定向逐跳白名单辅助（对齐旧 `net-fetch.js` 的跳转语义）。

use url::Url;

use super::error::{NetError, NetErrorKind};

/// 需要跟随的 HTTP 重定向状态码。
pub fn is_redirect_status(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

/// 无实体体状态（fetch 规范要求 null body）。
pub fn is_null_body_status(status: u16) -> bool {
    matches!(status, 204 | 205 | 304)
}

/// 解析相对/绝对 Location 为下一跳绝对 URL。
pub fn resolve_redirect_url(current: &str, location: &str) -> Result<Url, NetError> {
    let base = Url::parse(current)
        .map_err(|err| NetError::new(NetErrorKind::InvalidUrl, format!("URL 无效: {err}")))?;
    base.join(location.trim())
        .map_err(|err| NetError::new(NetErrorKind::InvalidUrl, format!("重定向地址无效: {err}")))
}

/// 校验 URL 是否命中调用方白名单，未命中返回与旧实现一致文案。
pub fn ensure_allowed(
    url: &str,
    is_allowed: &(dyn Fn(&str) -> bool + Sync),
    label: &str,
    is_redirect_target: bool,
) -> Result<(), NetError> {
    if is_allowed(url) {
        return Ok(());
    }
    let message = if is_redirect_target {
        format!("{label}重定向目标不在白名单内，已拒绝")
    } else {
        format!("{label}地址不在白名单内，已拒绝")
    };
    Err(NetError::policy(message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_redirect_and_null_body_statuses() {
        for status in [301, 302, 303, 307, 308] {
            assert!(is_redirect_status(status));
        }
        for status in [200, 204, 304, 404, 500] {
            assert!(!is_redirect_status(status));
        }
        assert!(is_null_body_status(204));
        assert!(is_null_body_status(304));
        assert!(!is_null_body_status(200));
    }

    #[test]
    fn resolves_relative_and_absolute_locations() {
        let relative = resolve_redirect_url("https://a.civitai.com/x/y", "/z").unwrap();
        assert_eq!(relative.as_str(), "https://a.civitai.com/z");
        let absolute =
            resolve_redirect_url("https://a.civitai.com/x", "https://b.civitai.com/q").unwrap();
        assert_eq!(absolute.as_str(), "https://b.civitai.com/q");
        assert!(resolve_redirect_url("not a url", "/x").is_err());
    }

    #[test]
    fn policy_error_messages_match_legacy_wording() {
        let deny = |_: &str| false;
        let initial = ensure_allowed("https://evil.net", &deny, "测试请求", false).unwrap_err();
        assert_eq!(initial.message, "测试请求地址不在白名单内，已拒绝");
        assert_eq!(initial.kind, NetErrorKind::Policy);
        let redirect = ensure_allowed("https://evil.net", &deny, "测试请求", true).unwrap_err();
        assert_eq!(redirect.message, "测试请求重定向目标不在白名单内，已拒绝");
    }
}
