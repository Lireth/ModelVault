//! Civitai API 反查与查询（对应旧 `civitai/api.js`）。

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::net::cancel::CancelToken;
use crate::net::client::HttpClient;
use crate::net::error::{NetError, NetErrorKind};
use crate::net::limit::read_response_text_limited;

use super::throttle::CivitaiThrottle;

pub const CIVITAI_API_BASE: &str = "https://civitai.red/api/v1";
/// 识别结果携带的示例图/视频总条目上限。
pub const MAX_IMAGES: usize = 30;
/// API JSON 响应上限（8MB）。
pub const MAX_API_JSON_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CivitaiImageInfo {
    pub url: String,
    pub width: f64,
    pub height: f64,
    pub nsfw: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CivitaiVideoInfo {
    pub url: String,
    pub thumbnail_url: String,
    pub width: f64,
    pub height: f64,
    pub nsfw: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CivitaiVersionInfo {
    pub url: String,
    pub model_name: String,
    pub version_name: String,
    pub base_model: String,
    pub trained_words: Vec<String>,
    pub description: String,
    pub images: Vec<CivitaiImageInfo>,
    pub videos: Vec<CivitaiVideoInfo>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionLookup {
    pub found: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub info: Option<CivitaiVersionInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl VersionLookup {
    fn not_found() -> Self {
        Self {
            found: false,
            info: None,
            error: None,
        }
    }

    fn failed(error: impl Into<String>) -> Self {
        Self {
            found: false,
            info: None,
            error: Some(error.into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelTypeLookup {
    pub found: bool,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub model_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ModelTypeLookup {
    fn not_found() -> Self {
        Self {
            found: false,
            model_type: None,
            tags: None,
            error: None,
        }
    }

    fn failed(error: impl Into<String>) -> Self {
        Self {
            found: false,
            model_type: None,
            tags: None,
            error: Some(error.into()),
        }
    }
}

fn format_number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 9e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

fn number_field(value: Option<&Value>) -> Option<f64> {
    value.and_then(|v| v.as_f64()).filter(|v| v.is_finite())
}

/// 由 by-hash 响应构造规范化信息（逐字段校验，不可信输入）。
pub fn normalize_version_info(raw: &Value) -> Option<CivitaiVersionInfo> {
    let object = raw.as_object()?;
    let model_id = number_field(object.get("modelId"))
        .or_else(|| number_field(object.get("model").and_then(|m| m.get("id"))))?;
    let version_id = number_field(object.get("id"))?;

    let trained_words = raw
        .get("trainedWords")
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str())
                .map(str::trim)
                .filter(|word| !word.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let media_items: Vec<&Value> = raw
        .get("images")
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter(|item| {
                    let Some(entry) = item.as_object() else {
                        return false;
                    };
                    let kind_ok = matches!(
                        entry.get("type").and_then(|v| v.as_str()),
                        Some("image") | Some("video")
                    );
                    let url_ok = entry
                        .get("url")
                        .and_then(|v| v.as_str())
                        .map(|url| url.starts_with("https://"))
                        .unwrap_or(false);
                    kind_ok && url_ok
                })
                .take(MAX_IMAGES)
                .collect()
        })
        .unwrap_or_default();

    let is_nsfw = |entry: &Value| -> bool {
        entry.get("nsfw").and_then(|v| v.as_bool()).unwrap_or(false)
            || entry
                .get("nsfwLevel")
                .and_then(|v| v.as_array())
                .map(|levels| !levels.is_empty())
                .unwrap_or(false)
    };

    let images = media_items
        .iter()
        .filter(|item| item.get("type").and_then(|v| v.as_str()) == Some("image"))
        .map(|item| CivitaiImageInfo {
            url: item
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            width: number_field(item.get("width")).unwrap_or(0.0),
            height: number_field(item.get("height")).unwrap_or(0.0),
            nsfw: is_nsfw(item),
        })
        .collect();

    let videos = media_items
        .iter()
        .filter(|item| item.get("type").and_then(|v| v.as_str()) == Some("video"))
        .map(|item| {
            let thumbnail = item
                .get("thumbnailUrl")
                .and_then(|v| v.as_str())
                .filter(|url| url.starts_with("https://"))
                .unwrap_or("")
                .to_string();
            CivitaiVideoInfo {
                url: item
                    .get("url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                thumbnail_url: thumbnail,
                width: number_field(item.get("width")).unwrap_or(0.0),
                height: number_field(item.get("height")).unwrap_or(0.0),
                nsfw: is_nsfw(item),
            }
        })
        .collect();

    Some(CivitaiVersionInfo {
        url: format!(
            "https://civitai.red/models/{}?modelVersionId={}",
            format_number(model_id),
            format_number(version_id)
        ),
        model_name: raw
            .get("model")
            .and_then(|m| m.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        version_name: raw
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        base_model: raw
            .get("baseModel")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        trained_words,
        description: raw
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        images,
        videos,
    })
}

/// 从 Civitai 模型页 URL 提取数字 id（仅 accept https://civitai.{com|red}/models/{id}）。
pub fn parse_civitai_model_id(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://civitai.com/models/")
        .or_else(|| url.strip_prefix("https://civitai.red/models/"))?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    let tail = &rest[digits.len()..];
    if tail.is_empty() || tail.starts_with('/') || tail.starts_with('?') || tail.starts_with('#') {
        Some(digits)
    } else {
        None
    }
}

fn map_api_network_error(err: NetError) -> Result<(), String> {
    match err.kind {
        NetErrorKind::Timeout => Err("请求超时，请检查网络后重试".to_string()),
        _ => Err(format!("网络请求失败: {err}")),
    }
}

async fn fetch_api_json(
    http: &HttpClient,
    throttle: &CivitaiThrottle,
    api_base: &str,
    path: &str,
    is_allowed: &(dyn Fn(&str) -> bool + Sync),
    cancel: Option<&CancelToken>,
) -> Result<Result<Value, String>, NetError> {
    let url = format!("{api_base}{path}");
    let headers = reqwest::header::HeaderMap::from_iter([
        (
            reqwest::header::USER_AGENT,
            reqwest::header::HeaderValue::from_static("ModelVault"),
        ),
        (
            reqwest::header::ACCEPT,
            reqwest::header::HeaderValue::from_static("application/json"),
        ),
    ]);
    let fetched = match throttle
        .fetch_api_get_with_allowed(http, &url, &headers, is_allowed, cancel)
        .await
    {
        Ok(response) => response,
        Err(err) => {
            if err.is_canceled() {
                return Err(NetError::canceled());
            }
            // 超时/普通网络错误映射为业务错误结果（与旧 api.js 返回形状一致）
            return Ok(Err(map_api_network_error(err).unwrap_err()));
        }
    };
    let status = fetched.response.status().as_u16();
    if status == 404 {
        return Ok(Err("__NOT_FOUND__".to_string()));
    }
    if !(200..300).contains(&status) {
        return Ok(Err(format!("Civitai 查询失败（HTTP {status}）")));
    }
    let text = match read_response_text_limited(
        fetched.response,
        MAX_API_JSON_BYTES,
        "Civitai 响应",
    )
    .await
    {
        Ok(text) => text,
        Err(err) => {
            return Ok(Err(format!("响应解析失败: {err}")));
        }
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(value) => Ok(Ok(value)),
        Err(err) => Ok(Err(format!("响应解析失败: {err}"))),
    }
}

/// 按文件 SHA256 查询 Civitai 模型版本信息（生产 API 基址）。
pub async fn fetch_civitai_version_by_hash(
    http: &HttpClient,
    throttle: &CivitaiThrottle,
    hash: &str,
    cancel: Option<&CancelToken>,
) -> Result<VersionLookup, NetError> {
    fetch_version_by_hash_with(
        http,
        throttle,
        CIVITAI_API_BASE,
        &super::hosts::is_allowed_civitai_api_url,
        hash,
        cancel,
    )
    .await
}

/// 可注入 API 基址与白名单的版本查询（供测试与定制部署使用）。
pub async fn fetch_version_by_hash_with(
    http: &HttpClient,
    throttle: &CivitaiThrottle,
    api_base: &str,
    is_allowed: &(dyn Fn(&str) -> bool + Sync),
    hash: &str,
    cancel: Option<&CancelToken>,
) -> Result<VersionLookup, NetError> {
    let result = fetch_api_json(
        http,
        throttle,
        api_base,
        &format!("/model-versions/by-hash/{hash}"),
        is_allowed,
        cancel,
    )
    .await?;
    match result {
        Err(marker) if marker == "__NOT_FOUND__" => Ok(VersionLookup::not_found()),
        Err(err) => Ok(VersionLookup::failed(err)),
        Ok(raw) => match normalize_version_info(&raw) {
            Some(info) => Ok(VersionLookup {
                found: true,
                info: Some(info),
                error: None,
            }),
            None => Ok(VersionLookup::failed("响应数据格式异常")),
        },
    }
}

/// 按 Civitai 模型 id 查询模型信息（生产 API 基址）。
pub async fn fetch_civitai_model_type(
    http: &HttpClient,
    throttle: &CivitaiThrottle,
    model_id: &str,
    cancel: Option<&CancelToken>,
) -> Result<ModelTypeLookup, NetError> {
    fetch_model_type_with(
        http,
        throttle,
        CIVITAI_API_BASE,
        &super::hosts::is_allowed_civitai_api_url,
        model_id,
        cancel,
    )
    .await
}

/// 可注入 API 基址与白名单的模型类型查询（供测试使用）。
pub async fn fetch_model_type_with(
    http: &HttpClient,
    throttle: &CivitaiThrottle,
    api_base: &str,
    is_allowed: &(dyn Fn(&str) -> bool + Sync),
    model_id: &str,
    cancel: Option<&CancelToken>,
) -> Result<ModelTypeLookup, NetError> {
    let result = fetch_api_json(
        http,
        throttle,
        api_base,
        &format!("/models/{model_id}"),
        is_allowed,
        cancel,
    )
    .await?;
    match result {
        Err(marker) if marker == "__NOT_FOUND__" => Ok(ModelTypeLookup::not_found()),
        Err(err) => Ok(ModelTypeLookup::failed(err)),
        Ok(raw) => {
            let Some(object) = raw.as_object() else {
                return Ok(ModelTypeLookup::failed("响应数据格式异常"));
            };
            let Some(model_type) = object
                .get("type")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|text| !text.is_empty())
            else {
                return Ok(ModelTypeLookup::failed("响应数据格式异常"));
            };
            let tags = object
                .get("tags")
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str())
                        .map(str::trim)
                        .filter(|text| !text.is_empty())
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            Ok(ModelTypeLookup {
                found: true,
                model_type: Some(model_type.to_string()),
                tags: Some(tags),
                error: None,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalizes_version_info_like_legacy() {
        let raw = json!({
            "id": 100,
            "modelId": 42,
            "name": "v1.0",
            "baseModel": "SDXL 1.0",
            "trainedWords": ["  hero ", "", "style"],
            "description": "<p>hi</p>",
            "model": { "name": "My Model" },
            "images": [
                { "type": "image", "url": "https://image.civitai.com/a.png", "width": 512, "height": 768, "nsfw": false },
                { "type": "video", "url": "https://image.civitai.com/v.mp4", "thumbnailUrl": "https://image.civitai.com/t.jpg", "nsfwLevel": [1] },
                { "type": "image", "url": "http://insecure/a.png" },
                { "type": "other", "url": "https://image.civitai.com/x.png" },
                { "type": "image", "url": "https://image.civitai.com/bad", "width": "x" }
            ]
        });
        let info = normalize_version_info(&raw).expect("valid");
        assert_eq!(info.url, "https://civitai.red/models/42?modelVersionId=100");
        assert_eq!(info.model_name, "My Model");
        assert_eq!(info.version_name, "v1.0");
        assert_eq!(info.base_model, "SDXL 1.0");
        assert_eq!(info.trained_words, vec!["hero", "style"]);
        assert_eq!(info.images.len(), 2);
        assert_eq!(info.images[0].width, 512.0);
        assert_eq!(info.images[1].width, 0.0);
        assert_eq!(info.videos.len(), 1);
        assert_eq!(info.videos[0].nsfw, true);
        assert_eq!(
            info.videos[0].thumbnail_url,
            "https://image.civitai.com/t.jpg"
        );
    }

    #[test]
    fn normalize_rejects_missing_ids_or_bad_shape() {
        assert!(normalize_version_info(&json!({})).is_none());
        assert!(normalize_version_info(&json!({ "id": 1 })).is_none());
        assert!(normalize_version_info(&json!({ "modelId": 1 })).is_none());
        assert!(normalize_version_info(&json!("x")).is_none());
        // 回退 model.id
        let info = normalize_version_info(&json!({ "id": 2, "model": { "id": 9 } })).unwrap();
        assert_eq!(info.url, "https://civitai.red/models/9?modelVersionId=2");
    }

    #[test]
    fn normalizes_at_most_30_media_items_by_combined_order() {
        let images: Vec<Value> = (0..40)
            .map(|i| {
                json!({
                    "type": if i % 5 == 0 { "video" } else { "image" },
                    "url": format!("https://image.civitai.com/{i}.bin")
                })
            })
            .collect();
        let info =
            normalize_version_info(&json!({ "id": 1, "modelId": 2, "images": images })).unwrap();
        assert_eq!(info.images.len() + info.videos.len(), 30);
        assert_eq!(info.videos.len(), 6);
    }

    #[test]
    fn parses_civitai_model_ids() {
        assert_eq!(
            parse_civitai_model_id("https://civitai.com/models/12345"),
            Some("12345".into())
        );
        assert_eq!(
            parse_civitai_model_id("https://civitai.red/models/12345/slug?x=1"),
            Some("12345".into())
        );
        assert_eq!(
            parse_civitai_model_id("https://civitai.com/models/12345?modelVersionId=678"),
            Some("12345".into())
        );
        for bad in [
            "https://civitai.com/models/abc",
            "https://civitai.com.evil.com/models/123",
            "https://evil.com/models/123",
            "not-a-url",
            "",
            "https://CIVITAI.com/models/1",
        ] {
            assert_eq!(parse_civitai_model_id(bad), None, "{bad}");
        }
    }

    #[test]
    fn model_type_lookup_serializes_legacy_shape() {
        let found = ModelTypeLookup {
            found: true,
            model_type: Some("LORA".into()),
            tags: Some(vec!["character".into()]),
            error: None,
        };
        let value = serde_json::to_value(&found).unwrap();
        assert_eq!(value["type"], "LORA");
        assert_eq!(value["tags"][0], "character");
        assert!(value.get("error").is_none());
    }
}
