//! Civitai 示例图片/视频获取（对应旧 `civitai/media.js`）。
//!
//! 图片/视频头部阶段 30s 超时，响应体由调用方按上限/空闲超时读取；
//! 逐跳校验 Civitai CDN 白名单；Range 头仅透传白名单格式。

use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderValue};

use crate::net::cancel::CancelToken;
use crate::net::client::{FetchedResponse, HttpClient};
use crate::net::error::{NetError, NetErrorKind};
use crate::net::limit::{content_type_of, read_response_bytes_limited};
use crate::net::sanitize_log_text;

use super::hosts::{is_allowed_civitai_image_url, is_valid_range_header};

/// 图片头部阶段超时（ms）。
pub const IMAGE_HEADER_TIMEOUT_MS: u64 = 30_000;
/// 图片响应体逐段空闲超时（ms）。
pub const IMAGE_BODY_IDLE_TIMEOUT_MS: u64 = 30_000;
/// 视频头部阶段超时（ms）。
pub const VIDEO_HEADER_TIMEOUT_MS: u64 = 30_000;
/// 示例图下载大小上限（50MB）。
pub const MAX_IMAGE_BYTES: usize = 50 * 1024 * 1024;

/// 媒体请求默认 UA：贴近旧 Electron Chromium 默认 UA，避免 CDN 反爬对空 UA 的拦截。
/// API 请求仍由调用方显式传 `User-Agent: ModelVault`（请求头覆盖客户端默认）。
pub const MEDIA_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";

const MIME_EXT: &[(&str, &str)] = &[
    ("image/jpeg", ".jpg"),
    ("image/png", ".png"),
    ("image/webp", ".webp"),
    ("image/gif", ".gif"),
    ("image/bmp", ".bmp"),
];

/// 发起 Civitai 图片请求（白名单标准校验；头部 30s 超时）。
pub async fn fetch_civitai_image(
    http: &HttpClient,
    url: &str,
    cancel: Option<&CancelToken>,
) -> Result<FetchedResponse, NetError> {
    fetch_civitai_image_with_allowed(
        http,
        url,
        &is_allowed_civitai_image_url,
        "Civitai 图片请求",
        cancel,
    )
    .await
}

/// 可注入白名单的图片请求入口（供测试本地 mock 服务使用）。
pub async fn fetch_civitai_image_with_allowed(
    http: &HttpClient,
    url: &str,
    is_allowed: &(dyn Fn(&str) -> bool + Sync),
    label: &str,
    cancel: Option<&CancelToken>,
) -> Result<FetchedResponse, NetError> {
    let mut headers = HeaderMap::new();
    headers.insert(
        reqwest::header::ACCEPT,
        HeaderValue::from_static("image/avif,image/webp,image/apng,image/*,*/*;q=0.8"),
    );
    headers.insert(
        reqwest::header::REFERER,
        HeaderValue::from_static("https://civitai.red/"),
    );
    headers.insert(
        reqwest::header::USER_AGENT,
        HeaderValue::from_static(MEDIA_USER_AGENT),
    );
    let result = http
        .fetch_get_validated(
            url,
            &headers,
            is_allowed,
            label,
            Duration::from_millis(IMAGE_HEADER_TIMEOUT_MS),
            cancel,
        )
        .await;
    match result {
        Ok(response) => Ok(response),
        Err(err) => {
            if cancel.map(|token| token.is_cancelled()).unwrap_or(false) && err.is_canceled() {
                return Err(NetError::canceled());
            }
            if err.is_timeout() {
                return Err(NetError::timeout(format!(
                    "图片上游 {}s 内未响应（连接挂起），已中止",
                    IMAGE_HEADER_TIMEOUT_MS / 1000
                )));
            }
            Err(err)
        }
    }
}

/// 发起 Civitai 示例视频请求（透传合法 Range；仅头部阶段 30s 超时）。
pub async fn fetch_civitai_video(
    http: &HttpClient,
    url: &str,
    range: &str,
    cancel: Option<&CancelToken>,
) -> Result<FetchedResponse, NetError> {
    fetch_civitai_video_with_allowed(
        http,
        url,
        range,
        &is_allowed_civitai_image_url,
        "Civitai 视频请求",
        cancel,
    )
    .await
}

/// 可注入白名单的视频请求入口（供测试使用）。
pub async fn fetch_civitai_video_with_allowed(
    http: &HttpClient,
    url: &str,
    range: &str,
    is_allowed: &(dyn Fn(&str) -> bool + Sync),
    label: &str,
    cancel: Option<&CancelToken>,
) -> Result<FetchedResponse, NetError> {
    let mut headers = HeaderMap::new();
    headers.insert(
        reqwest::header::ACCEPT,
        HeaderValue::from_static("video/mp4,video/webm,video/*;q=0.9,*/*;q=0.5"),
    );
    headers.insert(
        reqwest::header::REFERER,
        HeaderValue::from_static("https://civitai.red/"),
    );
    headers.insert(
        reqwest::header::USER_AGENT,
        HeaderValue::from_static(MEDIA_USER_AGENT),
    );
    let trimmed = range.trim();
    if !trimmed.is_empty() {
        if is_valid_range_header(trimmed) {
            if let Ok(value) = HeaderValue::from_str(trimmed) {
                headers.insert(reqwest::header::RANGE, value);
            }
        } else {
            eprintln!(
                "[ModelVault] 已丢弃非法 Range 请求头（按无 Range 回源）: {}",
                sanitize_log_text(&trimmed.chars().take(60).collect::<String>())
            );
        }
    }
    let result = http
        .fetch_get_validated(
            url,
            &headers,
            is_allowed,
            label,
            Duration::from_millis(VIDEO_HEADER_TIMEOUT_MS),
            cancel,
        )
        .await;
    match result {
        Ok(response) => Ok(response),
        Err(err) => {
            if err.is_timeout() {
                return Err(NetError::timeout(format!(
                    "视频上游 {}s 内未响应（连接挂起），已中止",
                    VIDEO_HEADER_TIMEOUT_MS / 1000
                )));
            }
            Err(err)
        }
    }
}

/// 读取 Civitai 图片响应体（50MB 上限，可选逐段空闲超时）。
pub async fn read_civitai_image_body(
    response: reqwest::Response,
    idle_timeout_ms: u64,
    cancel: Option<&CancelToken>,
) -> Result<Vec<u8>, NetError> {
    read_response_bytes_limited(
        response,
        MAX_IMAGE_BYTES,
        "图片内容",
        idle_timeout_ms,
        cancel,
    )
    .await
}

/// 下载结果（成功字节与扩展名，或业务失败文案）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadOutcome {
    Ok(DownloadedImage),
    Failed { error: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadedImage {
    pub bytes: Vec<u8>,
    pub ext: String,
}

/// 由 Content-Type 与 URL 路径推断封面扩展名（与旧 `downloadCivitaiImage` 一致）。
pub fn infer_image_ext(content_type: &str, url: &str) -> String {
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if let Some((_, ext)) = MIME_EXT.iter().find(|(m, _)| *m == mime) {
        return (*ext).to_string();
    }
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let lower = path.to_ascii_lowercase();
    for (suffix, ext) in [
        (".jpeg", ".jpg"),
        (".jpg", ".jpg"),
        (".png", ".png"),
        (".webp", ".webp"),
        (".gif", ".gif"),
        (".bmp", ".bmp"),
    ] {
        if lower.ends_with(suffix) {
            return ext.to_string();
        }
    }
    ".jpg".to_string()
}

/// 下载 Civitai 示例图（白名单标准校验）；用户取消返回 `Err(Canceled)`。
pub async fn download_civitai_image(
    http: &HttpClient,
    url: &str,
    cancel: Option<&CancelToken>,
) -> Result<DownloadOutcome, NetError> {
    download_civitai_image_with_allowed(http, url, &is_allowed_civitai_image_url, cancel).await
}

/// 可注入白名单的图片下载入口（供测试使用）。
pub async fn download_civitai_image_with_allowed(
    http: &HttpClient,
    url: &str,
    is_allowed: &(dyn Fn(&str) -> bool + Sync),
    cancel: Option<&CancelToken>,
) -> Result<DownloadOutcome, NetError> {
    if !is_allowed(url) {
        return Ok(DownloadOutcome::Failed {
            error: "图片地址不在 Civitai CDN 白名单内，已拒绝下载".to_string(),
        });
    }
    let fetched =
        match fetch_civitai_image_with_allowed(http, url, is_allowed, "Civitai 图片请求", cancel)
            .await
        {
            Ok(response) => response,
            Err(err) => {
                if cancel.map(|token| token.is_cancelled()).unwrap_or(false) {
                    return Err(NetError::canceled());
                }
                if err.is_timeout() {
                    return Ok(DownloadOutcome::Failed {
                        error: "图片下载超时".to_string(),
                    });
                }
                return Ok(DownloadOutcome::Failed {
                    error: format!("图片下载失败: {err}"),
                });
            }
        };
    let status = fetched.response.status().as_u16();
    if !(200..300).contains(&status) {
        return Ok(DownloadOutcome::Failed {
            error: format!("图片下载失败（HTTP {status}）"),
        });
    }
    let content_type = content_type_of(fetched.response.headers());
    let bytes =
        match read_civitai_image_body(fetched.response, IMAGE_BODY_IDLE_TIMEOUT_MS, cancel).await {
            Ok(bytes) => bytes,
            Err(err) => {
                if cancel.map(|token| token.is_cancelled()).unwrap_or(false) {
                    return Err(NetError::canceled());
                }
                return Ok(DownloadOutcome::Failed {
                    error: format!("图片内容读取失败: {err}"),
                });
            }
        };
    if bytes.is_empty() {
        return Ok(DownloadOutcome::Failed {
            error: "图片内容为空".to_string(),
        });
    }
    let ext = infer_image_ext(&content_type, url);
    Ok(DownloadOutcome::Ok(DownloadedImage { bytes, ext }))
}

/// 保留错误类别辅助：判断是否为策略拒绝。
pub fn is_policy_rejection(err: &NetError) -> bool {
    err.kind == NetErrorKind::Policy
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infers_extension_from_content_type_then_url() {
        assert_eq!(infer_image_ext("image/png", "https://x/a.jpg"), ".png");
        assert_eq!(
            infer_image_ext("image/jpeg; charset=binary", "https://x/a"),
            ".jpg"
        );
        assert_eq!(infer_image_ext("", "https://x/a.PNG?w=1"), ".png");
        assert_eq!(infer_image_ext("", "https://x/a.jpeg#frag"), ".jpg");
        assert_eq!(infer_image_ext("", "https://x/noext"), ".jpg");
    }

    #[test]
    fn invalid_range_is_not_forwarded() {
        assert!(is_valid_range_header("bytes=10-"));
        assert!(!is_valid_range_header("bytes=-"));
    }
}
