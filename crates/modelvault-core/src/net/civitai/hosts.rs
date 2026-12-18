//! Civitai 域名白名单与请求头格式校验（纯函数，无 IO）。

use url::Url;

/// Civitai 站点基域（com 主站 + red 镜像站），API / 示例图共用。
const CIVITAI_BASE_HOSTS: &[&str] = &["civitai.com", "civitai.red"];

fn host_matches_base(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    CIVITAI_BASE_HOSTS
        .iter()
        .any(|base| lower == *base || lower.ends_with(&format!(".{base}")))
}

/// Civitai API 域名白名单（https + 基域或子域；用于逐跳重定向校验）。
pub fn is_allowed_civitai_api_url(url: &str) -> bool {
    let Ok(parsed) = Url::parse(url) else {
        return false;
    };
    if parsed.scheme() != "https" {
        return false;
    }
    parsed.host_str().map(host_matches_base).unwrap_or(false)
}

/// 示例图/视频 URL 白名单（https + Civitai 基域或子域）。
pub fn is_allowed_civitai_image_url(url: &str) -> bool {
    let Ok(parsed) = Url::parse(url) else {
        return false;
    };
    if parsed.scheme() != "https" {
        return false;
    }
    parsed.host_str().map(host_matches_base).unwrap_or(false)
}

/// 合法 Range 头格式（单区间、字节数 ≤16 位；拒绝 `bytes=-` 两侧全空）。
pub fn is_valid_range_header(value: &str) -> bool {
    let Some(rest) = value.trim().strip_prefix("bytes=") else {
        return false;
    };
    let Some((left, right)) = rest.split_once('-') else {
        return false;
    };
    if left.is_empty() && right.is_empty() {
        return false;
    }
    if left.len() > 16 || right.len() > 16 {
        return false;
    }
    if !left.bytes().all(|b| b.is_ascii_digit()) || !right.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    // 形式约束：`\d{1,16}-\d{0,16}` 或 `\d{0,16}-\d{1,16}`（已由非全空保证）
    !(left.is_empty() && right.is_empty())
}

/// 是否为示例视频地址（mp4/webm/mov/m4v，支持查询串/片段后缀）。
pub fn is_civitai_video_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    for ext in [".mp4", ".webm", ".mov", ".m4v"] {
        let mut from = 0;
        while let Some(index) = lower[from..].find(ext) {
            let end = from + index + ext.len();
            let next = lower[end..].chars().next();
            if matches!(next, None | Some('?') | Some('#')) {
                return true;
            }
            from = end;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_and_image_whitelists_match_base_and_subdomains() {
        for url in [
            "https://civitai.com/api/v1/models/1",
            "https://civitai.red/api/v1/model-versions/by-hash/abc",
            "https://image.civitai.com/x/a.png",
            "https://blobs-b2.civitai.com/a.mp4",
            "https://cdn.civitai.red/a.jpeg",
        ] {
            assert!(is_allowed_civitai_api_url(url), "{url}");
            assert!(is_allowed_civitai_image_url(url), "{url}");
        }
        for url in [
            "http://civitai.com/x",
            "https://evil.com/a.jpeg",
            "https://civitai.com.evil.com/a.jpeg",
            "https://notcivitai.com/a",
            "https://civitai.com@evil.com/a",
            "file:///c:/a.png",
            "not-a-url",
            "",
        ] {
            assert!(!is_allowed_civitai_api_url(url), "{url}");
            assert!(!is_allowed_civitai_image_url(url), "{url}");
        }
    }

    #[test]
    fn range_header_validation_matches_legacy_regex() {
        for value in ["bytes=0-200", "bytes=10-", "bytes=-500", "bytes=0-0"] {
            assert!(is_valid_range_header(value), "{value}");
        }
        for value in [
            "bytes=-",
            "bytes=0-1,5-9",
            "bytes=99999999999999999999-",
            "bytes=abc-def",
            "items=0-1",
            "bytes=1-2-3",
            "",
        ] {
            assert!(!is_valid_range_header(value), "{value}");
        }
    }

    #[test]
    fn video_url_detection_handles_extensions_and_query() {
        assert!(is_civitai_video_url("https://image.civitai.com/a/b.mp4"));
        assert!(is_civitai_video_url(
            "https://image.civitai.com/a/b.WEBM?x=1"
        ));
        assert!(is_civitai_video_url(
            "https://image.civitai.com/a/b.mov#t=1"
        ));
        assert!(is_civitai_video_url("https://image.civitai.com/a/b.m4v"));
        assert!(!is_civitai_video_url("https://image.civitai.com/a/b.jpeg"));
        assert!(!is_civitai_video_url(
            "https://image.civitai.com/a/b.mp4.png"
        ));
        assert!(!is_civitai_video_url(""));
    }
}
