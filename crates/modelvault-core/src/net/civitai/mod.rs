//! Civitai 在线服务（对应旧 `src/main/services/civitai/*`）：
//! - `hosts`     域名白名单、Range 头与视频地址识别（纯函数）；
//! - `throttle`  API 节流、429 / 瞬时错误退避重试、可取消等待；
//! - `api`       by-hash 反查与模型类型查询、响应规范化；
//! - `media`     示例图片/视频请求与大小/空闲超时受限的响应体读取；
//! - `meta`      描述纯文本化与「一键补全」补丁（纯函数）。

pub mod api;
pub mod hosts;
pub mod media;
pub mod meta;
pub mod throttle;

pub use api::{
    fetch_civitai_model_type, fetch_civitai_version_by_hash, fetch_model_type_with,
    fetch_version_by_hash_with, normalize_version_info, parse_civitai_model_id, CivitaiImageInfo,
    CivitaiVersionInfo, CivitaiVideoInfo, ModelTypeLookup, VersionLookup,
};
pub use hosts::{
    is_allowed_civitai_api_url, is_allowed_civitai_image_url, is_civitai_video_url,
    is_valid_range_header,
};
pub use media::{
    download_civitai_image, download_civitai_image_with_allowed, fetch_civitai_image,
    fetch_civitai_image_with_allowed, fetch_civitai_video, fetch_civitai_video_with_allowed,
    read_civitai_image_body, DownloadOutcome, DownloadedImage, IMAGE_BODY_IDLE_TIMEOUT_MS,
    IMAGE_HEADER_TIMEOUT_MS, MAX_IMAGE_BYTES,
};
pub use meta::{civitai_complete_patch, strip_html, CivitaiCompletePatch};
pub use throttle::{
    CivitaiThrottle, CIVITAI_429_FALLBACK_WAIT_S, CIVITAI_429_MAX_RETRIES, CIVITAI_429_MAX_WAIT_S,
    CIVITAI_API_MIN_INTERVAL_MS, CIVITAI_DISABLED_ERROR, CIVITAI_TRANSIENT_MAX_RETRIES,
};
