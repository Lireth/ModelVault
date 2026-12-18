//! Tauri 媒体运行时：组装 core 网络/图片服务与自定义协议适配。
//!
//! - `network`：全局共享 HTTP 客户端（代理 system/direct/manual + Cookie Jar）；
//! - `mvimg` / `civimg`：本地受控图片与 Civitai 远程代理服务（状态常驻）；
//! - `thumbs`：缩略图缓存/延迟队列/生成服务；
//! - `root` / `civitai_enabled`：由合并设置同步（启动、settings:update、loadStore）。

pub mod protocol;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use serde_json::Value;

use modelvault_core::media::{CivimgService, LiveCivitaiFetcher, MvimgService, ThumbService};
use modelvault_core::net::civitai::throttle::CivitaiThrottle;
use modelvault_core::net::NetworkRuntime;
use modelvault_core::paths::{self, path_key};
use modelvault_core::store;

/// 进程级媒体状态（Tauri `State<MediaRuntime>`）。
pub struct MediaRuntime {
    pub network: Arc<NetworkRuntime>,
    pub throttle: Arc<CivitaiThrottle>,
    pub mvimg: Arc<MvimgService>,
    pub civimg: Arc<CivimgService>,
    pub thumbs: ThumbService,
    current_root: RwLock<Option<PathBuf>>,
    civitai_enabled: AtomicBool,
}

impl MediaRuntime {
    pub fn new() -> Self {
        let network = Arc::new(NetworkRuntime::new());
        let fetcher = Arc::new(LiveCivitaiFetcher::new(network.clone()));
        let civimg = Arc::new(CivimgService::new(fetcher));
        let mvimg = Arc::new(MvimgService::new());
        Self {
            network,
            throttle: Arc::new(CivitaiThrottle::new()),
            mvimg,
            civimg,
            thumbs: ThumbService::new(),
            current_root: RwLock::new(None),
            civitai_enabled: AtomicBool::new(true),
        }
    }

    /// 当前激活模型库根目录。
    pub fn current_root(&self) -> Option<PathBuf> {
        self.current_root
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Civitai 开关（默认开启；仅显式 false 时关闭）。
    pub fn civitai_enabled(&self) -> bool {
        self.civitai_enabled.load(Ordering::SeqCst)
    }

    /// 直接同步当前模型库根目录（与业务会话根保持一致；切根清理缩略图队列）。
    pub fn set_current_root(&self, root: Option<PathBuf>) {
        let changed = {
            let current = self
                .current_root
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match (current.as_deref(), root.as_deref()) {
                (Some(a), Some(b)) => path_key(a) != path_key(b),
                (None, None) => false,
                _ => true,
            }
        };
        if changed {
            *self
                .current_root
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = root;
            self.thumbs.clear_deferred_jobs();
        }
    }

    /// 应用合并设置（代理/库根/Civitai 开关同步）。
    pub fn apply_settings(&self, settings: &Value) {
        let mode = self.network.apply_proxy_from_settings(settings);
        let new_root = settings
            .get("modelsFolder")
            .and_then(|v| v.as_str())
            .filter(|folder| !folder.trim().is_empty())
            .map(PathBuf::from);
        let changed = {
            let current = self
                .current_root
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match (current.as_deref(), new_root.as_deref()) {
                (Some(a), Some(b)) => path_key(a) != path_key(b),
                (None, None) => false,
                _ => true,
            }
        };
        if changed {
            if let Some(root) = &new_root {
                eprintln!("[ModelVault] 媒体服务模型库根已切换: {}", root.display());
            }
            *self
                .current_root
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_root;
            // 切库清理缩略图延迟队列与短 TTL 缓存（与旧 clearDeferredJobs 对齐）
            self.thumbs.clear_deferred_jobs();
        }
        let enabled = settings
            .get("civitaiEnabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        self.civitai_enabled.store(enabled, Ordering::SeqCst);
        eprintln!(
            "[ModelVault] 媒体运行时已同步设置: proxy={} civitaiEnabled={}",
            mode.as_str(),
            enabled
        );
    }
}

impl Default for MediaRuntime {
    fn default() -> Self {
        Self::new()
    }
}

/// 同步读取合并设置（应用启动早期协议/媒体运行时初始化使用，避免在 setup
/// 中阻塞异步设置服务；与旧 `{...library, ...bootstrap}` 合并顺序一致）。
pub fn load_settings_sync() -> Value {
    let bootstrap = read_json_object(&paths::settings_file()).unwrap_or_default();
    let folder = bootstrap
        .get("modelsFolder")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let mut merged = if folder.is_empty() {
        serde_json::Map::new()
    } else {
        read_json_object(
            &std::path::Path::new(folder)
                .join(store::DATA_DIR)
                .join(store::LIB_SETTINGS_FILE),
        )
        .unwrap_or_default()
    };
    for (key, value) in bootstrap {
        merged.insert(key, value);
    }
    Value::Object(merged)
}

fn read_json_object(path: &std::path::Path) -> Option<serde_json::Map<String, Value>> {
    let bytes = std::fs::read(paths::io_path(path)).ok()?;
    if bytes.len() > 4 * 1024 * 1024 {
        return None;
    }
    match serde_json::from_slice::<Value>(&bytes).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// 将 core 协议响应转换为 Tauri http 响应（二进制 body，绝不 Base64）。
pub fn to_http_response(
    response: modelvault_core::media::MediaResponse,
) -> tauri::http::Response<Vec<u8>> {
    let mut builder = tauri::http::Response::builder().status(response.status);
    for (name, value) in response.headers {
        if let (Ok(header_name), Ok(header_value)) = (
            tauri::http::header::HeaderName::from_bytes(name.as_bytes()),
            tauri::http::header::HeaderValue::from_str(&value),
        ) {
            builder = builder.header(header_name, header_value);
        }
    }
    builder.body(response.body).unwrap_or_else(|_| {
        tauri::http::Response::builder()
            .status(500)
            .body(Vec::new())
            .expect("empty response body")
    })
}

/// 提取协议请求中的条件请求头（大小写不敏感）。
pub fn conditional_headers_from_request<B>(
    request: &tauri::http::Request<B>,
) -> modelvault_core::media::ConditionalHeaders {
    let pairs: Vec<(String, String)> = request
        .headers()
        .iter()
        .filter_map(|(name, value)| {
            value
                .to_str()
                .ok()
                .map(|text| (name.as_str().to_string(), text.to_string()))
        })
        .collect();
    modelvault_core::media::ConditionalHeaders::from_pairs(&pairs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use modelvault_core::media::MediaResponse;
    use serde_json::json;

    #[test]
    fn apply_settings_updates_proxy_root_and_flag() {
        let runtime = MediaRuntime::new();
        runtime.apply_settings(&json!({
            "proxyMode": "manual",
            "proxyUrl": "http://127.0.0.1:7890",
            "modelsFolder": "D:\\lib-a",
            "civitaiEnabled": false
        }));
        assert_eq!(
            runtime.network.applied_signature(),
            "manual|http://127.0.0.1:7890"
        );
        assert_eq!(runtime.current_root(), Some(PathBuf::from("D:\\lib-a")));
        assert!(!runtime.civitai_enabled());

        runtime.apply_settings(&json!({ "modelsFolder": "D:\\lib-b" }));
        assert_eq!(runtime.current_root(), Some(PathBuf::from("D:\\lib-b")));
        assert!(runtime.civitai_enabled());
        assert_eq!(runtime.network.applied_signature(), "system");
    }

    #[test]
    fn http_response_conversion_preserves_status_headers_and_binary_body() {
        let response = MediaResponse::new(
            206,
            vec![
                ("Content-Type".into(), "image/png".into()),
                ("Content-Range".into(), "bytes 0-2/10".into()),
            ],
            vec![1, 2, 3],
        );
        let converted = to_http_response(response);
        assert_eq!(converted.status().as_u16(), 206);
        assert_eq!(converted.headers()["content-type"], "image/png");
        assert_eq!(converted.headers()["content-range"], "bytes 0-2/10");
        assert_eq!(converted.body(), &vec![1, 2, 3]);
    }
}
