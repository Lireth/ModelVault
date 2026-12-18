//! mvimg:// 本地受控图片协议核心逻辑（对齐旧 `protocol/local-image.js`）。
//!
//! - 仅允许当前模型库根目录（含关联存储）与旧版全局封面目录；
//! - 入参路径先 realpath 解析再按真实路径判定归属（防 junction/符号链接逃逸）；
//! - 不可变资产（covers/thumbs）短 TTL 缓存 realpath/校验结果；
//! - 魔数校验拒绝伪装扩展名的非图片文件；
//! - 条件请求（ETag/Last-Modified → 304 短路，不读文件体）；
//! - 二进制响应 + 确定化媒体头 + 缓存策略头。

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::media::http_cache::{
    cache_control_value, etag_for_stat, http_date, is_conditional_hit, is_immutable_asset_path,
    system_time_to_mtime_ms,
};
use crate::media::image::{image_mime_type, is_valid_image_file};
use crate::media::response::{ConditionalHeaders, MediaResponse};
use crate::net::sanitize_log_text;
use crate::paths::{io_path, relative_within};

const REALPATH_CACHE_MAX: usize = 8;
const IMMUTABLE_ASSET_CACHE_MAX: usize = 512;
const IMMUTABLE_ASSET_TTL_MS: u64 = 30_000;

struct RealpathCache {
    entries: HashMap<String, Option<PathBuf>>,
    order: VecDeque<String>,
}

struct ImmutableAssetEntry {
    real_path: PathBuf,
    expires_at: Instant,
}

struct ImmutableAssetCache {
    entries: HashMap<String, ImmutableAssetEntry>,
    order: VecDeque<String>,
}

struct MvimgState {
    last_seen_root: Option<String>,
    realpaths: RealpathCache,
    immutable: ImmutableAssetCache,
}

/// 本地图片协议服务（caches 挂进程生命周期）。
pub struct MvimgService {
    state: Mutex<MvimgState>,
    legacy_covers_root: PathBuf,
}

/// 严格 percent-decode（对齐 `decodeURIComponent`：畸形 `%` 或非法 UTF-8 返回 None）。
pub fn percent_decode_strict(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// 解析请求 URL 得到目标路径文本：
/// - `mvimg://local/<encoded>`；
/// - Windows Tauri 适配：`http://mvimg.localhost/local/<encoded>`；
/// - wry WebView2 自定义协议还原：`mvimg://localhost/local/<encoded>`
///   （拦截 `http://mvimg.localhost/...` 后按 workaround 前缀规则还原为
///   `mvimg://localhost/...`，处理器实际收到的正是该形态）。
pub fn parse_local_image_url(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw).ok()?;
    let encoded = match parsed.scheme() {
        "mvimg" => {
            let path = parsed.path().trim_start_matches('/');
            match parsed.host_str()? {
                "local" => path.to_string(),
                "localhost" => {
                    if path == "local" {
                        String::new()
                    } else {
                        path.strip_prefix("local/")?.to_string()
                    }
                }
                _ => return None,
            }
        }
        "http" | "https" => {
            if parsed.host_str()? != "mvimg.localhost" {
                return None;
            }
            let path = parsed.path().trim_start_matches('/');
            if path == "local" {
                String::new()
            } else {
                path.strip_prefix("local/")?.to_string()
            }
        }
        _ => return None,
    };
    percent_decode_strict(&encoded)
}

impl MvimgService {
    pub fn new() -> Self {
        Self::with_legacy_covers(crate::paths::user_data_dir().join("covers"))
    }

    /// 指定旧版全局封面目录（测试/定制数据目录使用）。
    pub fn with_legacy_covers(legacy_covers_root: PathBuf) -> Self {
        Self {
            state: Mutex::new(MvimgState {
                last_seen_root: None,
                realpaths: RealpathCache {
                    entries: HashMap::new(),
                    order: VecDeque::new(),
                },
                immutable: ImmutableAssetCache {
                    entries: HashMap::new(),
                    order: VecDeque::new(),
                },
            }),
            legacy_covers_root,
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, MvimgState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn reset_for_root_if_changed(state: &mut MvimgState, root_key: &str) {
        let changed = state
            .last_seen_root
            .as_deref()
            .map(|previous| previous != root_key)
            .unwrap_or(true);
        if changed {
            state.realpaths.entries.clear();
            state.realpaths.order.clear();
            state.immutable.entries.clear();
            state.immutable.order.clear();
            state.last_seen_root = Some(root_key.to_string());
        }
    }

    async fn realpath_cached(&self, dir: &Path) -> Option<PathBuf> {
        let key = dir.to_string_lossy().into_owned();
        {
            let state = self.lock_state();
            if let Some(cached) = state.realpaths.entries.get(&key) {
                return cached.clone();
            }
        }
        let resolved = crate::paths::resolve_real_path_async(dir).await;
        let mut state = self.lock_state();
        if !state.realpaths.entries.contains_key(&key) {
            if state.realpaths.entries.len() >= REALPATH_CACHE_MAX {
                if let Some(old) = state.realpaths.order.pop_front() {
                    state.realpaths.entries.remove(&old);
                }
            }
            state.realpaths.order.push_back(key.clone());
            state.realpaths.entries.insert(key, resolved.clone());
        }
        resolved
    }

    async fn is_allowed_path(&self, real_path: &Path, current_root: Option<&Path>) -> bool {
        let mut allowed: Vec<PathBuf> = Vec::new();
        if let Some(root) = current_root.filter(|root| !root.as_os_str().is_empty()) {
            allowed.push(root.to_path_buf());
        }
        allowed.push(self.legacy_covers_root.clone());
        for dir in allowed {
            let Some(resolved) = self.realpath_cached(&dir).await else {
                continue;
            };
            if relative_within(real_path, &resolved).is_some() {
                return true;
            }
        }
        false
    }

    async fn cached_immutable_realpath(&self, cache_key: &str) -> Option<(PathBuf, bool)> {
        let mut state = self.lock_state();
        let now = Instant::now();
        let entry = state.immutable.entries.get(cache_key)?;
        if entry.expires_at > now {
            return Some((entry.real_path.clone(), true));
        }
        state.immutable.entries.remove(cache_key);
        None
    }

    fn store_immutable_realpath(&self, cache_key: &str, real_path: &Path) {
        let mut state = self.lock_state();
        if !state.immutable.entries.contains_key(cache_key) {
            if state.immutable.entries.len() >= IMMUTABLE_ASSET_CACHE_MAX {
                if let Some(old) = state.immutable.order.pop_front() {
                    state.immutable.entries.remove(&old);
                }
            }
            state.immutable.order.push_back(cache_key.to_string());
        }
        state.immutable.entries.insert(
            cache_key.to_string(),
            ImmutableAssetEntry {
                real_path: real_path.to_path_buf(),
                expires_at: Instant::now() + Duration::from_millis(IMMUTABLE_ASSET_TTL_MS),
            },
        );
    }

    /// 处理一次 mvimg:// 请求。
    pub async fn handle_request(
        &self,
        raw_url: &str,
        headers: &ConditionalHeaders,
        current_root: Option<&Path>,
    ) -> MediaResponse {
        let root_key = current_root
            .map(|root| root.to_string_lossy().into_owned())
            .unwrap_or_default();
        {
            let mut state = self.lock_state();
            Self::reset_for_root_if_changed(&mut state, &root_key);
        }
        let Some(file_path_text) = parse_local_image_url(raw_url) else {
            return MediaResponse::bad_request();
        };
        let file_path = PathBuf::from(&file_path_text);
        let immutable_candidate = is_immutable_asset_path(&file_path_text);
        let cache_key = if immutable_candidate {
            file_path_text.to_ascii_lowercase()
        } else {
            String::new()
        };
        let mut cache_hit = false;
        let mut real_path: Option<PathBuf> = None;
        if !cache_key.is_empty() {
            if let Some((cached, hit)) = self.cached_immutable_realpath(&cache_key).await {
                real_path = Some(cached);
                cache_hit = hit;
            }
        }
        let real_path = match real_path {
            Some(path) => path,
            None => match crate::paths::resolve_real_path_async(&file_path).await {
                Some(path) => path,
                None => return MediaResponse::not_found(),
            },
        };
        if !self.is_allowed_path(&real_path, current_root).await {
            eprintln!(
                "[ModelVault] mvimg 协议拒绝访问路径: {}",
                sanitize_log_text(&file_path_text)
            );
            return MediaResponse::forbidden();
        }
        if !cache_hit && !is_valid_image_file(&real_path).await {
            return MediaResponse::not_found();
        }
        if !cache_key.is_empty() && !cache_hit {
            self.store_immutable_realpath(&cache_key, &real_path);
        }
        let real_path_text = real_path.to_string_lossy().into_owned();
        let immutable = is_immutable_asset_path(&real_path_text);
        let Ok(metadata) = tokio::fs::metadata(io_path(&real_path)).await else {
            return MediaResponse::not_found();
        };
        if !metadata.is_file() {
            return MediaResponse::not_found();
        }
        let mtime_ms = metadata
            .modified()
            .map(system_time_to_mtime_ms)
            .unwrap_or(0.0);
        let size = metadata.len();
        let etag = etag_for_stat(mtime_ms, size);
        let last_modified = metadata
            .modified()
            .map(http_date)
            .unwrap_or_else(|_| http_date(std::time::SystemTime::UNIX_EPOCH));
        if is_conditional_hit(
            headers.if_none_match.as_deref(),
            headers.if_modified_since.as_deref(),
            mtime_ms,
            size,
        ) {
            return MediaResponse::new(
                304,
                vec![
                    (
                        "Cache-Control".to_string(),
                        cache_control_value(immutable).to_string(),
                    ),
                    ("Access-Control-Allow-Origin".to_string(), "*".to_string()),
                    ("ETag".to_string(), etag),
                    ("Last-Modified".to_string(), last_modified),
                ],
                Vec::new(),
            );
        }
        match tokio::fs::read(io_path(&real_path)).await {
            Ok(body) => MediaResponse::new(
                200,
                vec![
                    (
                        "Content-Type".to_string(),
                        image_mime_type(&real_path).to_string(),
                    ),
                    ("Content-Length".to_string(), size.to_string()),
                    ("Last-Modified".to_string(), last_modified),
                    ("ETag".to_string(), etag),
                    (
                        "Cache-Control".to_string(),
                        cache_control_value(immutable).to_string(),
                    ),
                    ("Access-Control-Allow-Origin".to_string(), "*".to_string()),
                ],
                body,
            ),
            Err(err) => {
                eprintln!("[ModelVault] mvimg 协议处理失败: {err}");
                MediaResponse::internal_error()
            }
        }
    }
}

impl Default for MvimgService {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG_MAGIC: &[u8] = &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13];
    const JPEG_MAGIC: &[u8] = &[0xff, 0xd8, 0xff, 0xe0];

    fn local_url(path: &Path) -> String {
        format!(
            "mvimg://local/{}",
            path.to_string_lossy()
                .replace('%', "%25")
                .replace('\\', "%5C")
                .replace(':', "%3A")
                .replace('/', "%2F")
                .replace(' ', "%20")
        )
    }

    fn tauri_url(path: &Path) -> String {
        let encoded: String = path
            .to_string_lossy()
            .bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    (b as char).to_string()
                }
                other => format!("%{other:02X}"),
            })
            .collect();
        format!("http://mvimg.localhost/local/{encoded}")
    }

    fn temp_root() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn strict_percent_decode_rejects_malformed() {
        assert_eq!(percent_decode_strict("a%20b").as_deref(), Some("a b"));
        assert_eq!(percent_decode_strict("C%3A%5Cx").as_deref(), Some(r"C:\x"));
        assert!(percent_decode_strict("%E0%A4%A").is_none());
        assert!(percent_decode_strict("%").is_none());
        assert!(percent_decode_strict("%ZZ").is_none());
        assert_eq!(parse_local_image_url("mvimg://evil/x"), None);
        assert_eq!(
            parse_local_image_url("mvimg://local/C%3A%5Cx.png").as_deref(),
            Some(r"C:\x.png")
        );
        assert_eq!(
            parse_local_image_url("http://mvimg.localhost/local/C%3A%5Cx.png").as_deref(),
            Some(r"C:\x.png")
        );
        // wry WebView2 还原后的自定义协议 URI（host=localhost + local/ 前缀）
        assert_eq!(
            parse_local_image_url("mvimg://localhost/local/C%3A%5Cx.png").as_deref(),
            Some(r"C:\x.png")
        );
        assert_eq!(
            parse_local_image_url("mvimg://localhost/local").as_deref(),
            Some("")
        );
        assert_eq!(parse_local_image_url("mvimg://localhost/evil/x"), None);
    }

    #[tokio::test]
    async fn serves_allowed_image_with_cache_headers_and_304() {
        let root = temp_root();
        let cover = root.path().join("cover.png");
        std::fs::write(&cover, PNG_MAGIC).unwrap();
        let service = MvimgService::with_legacy_covers(root.path().join("legacy-covers"));
        let response = service
            .handle_request(
                &local_url(&cover),
                &ConditionalHeaders::default(),
                Some(root.path()),
            )
            .await;
        assert_eq!(response.status, 200);
        assert_eq!(response.body, PNG_MAGIC);
        assert_eq!(response.header("Content-Type"), Some("image/png"));
        assert_eq!(response.header("Content-Length"), Some("12"));
        assert_eq!(response.header("Cache-Control"), Some("no-cache"));
        assert_eq!(response.header("Access-Control-Allow-Origin"), Some("*"));
        let etag = response.header("ETag").unwrap().to_string();
        assert!(etag.starts_with("W/"));
        assert!(response.header("Last-Modified").is_some());

        let cached = service
            .handle_request(
                &tauri_url(&cover),
                &ConditionalHeaders {
                    if_none_match: Some(etag.clone()),
                    ..Default::default()
                },
                Some(root.path()),
            )
            .await;
        assert_eq!(cached.status, 304);
        assert!(cached.body.is_empty());
        assert_eq!(cached.header("ETag"), Some(etag.as_str()));
    }

    #[tokio::test]
    async fn immutable_assets_get_year_cache_and_ims_precedence() {
        let root = temp_root();
        let covers = root.path().join(".modelvault").join("covers");
        std::fs::create_dir_all(&covers).unwrap();
        let file = covers.join("1728-cover.png");
        std::fs::write(&file, PNG_MAGIC).unwrap();
        let service = MvimgService::with_legacy_covers(root.path().join("legacy"));
        let first = service
            .handle_request(
                &local_url(&file),
                &ConditionalHeaders::default(),
                Some(root.path()),
            )
            .await;
        assert_eq!(first.status, 200);
        assert!(first.header("Cache-Control").unwrap().contains("immutable"));

        let last_modified = first.header("Last-Modified").unwrap().to_string();
        let hit = service
            .handle_request(
                &local_url(&file),
                &ConditionalHeaders {
                    if_modified_since: Some(last_modified.clone()),
                    ..Default::default()
                },
                Some(root.path()),
            )
            .await;
        assert_eq!(hit.status, 304);
        assert!(hit.header("Cache-Control").unwrap().contains("immutable"));

        let miss = service
            .handle_request(
                &local_url(&file),
                &ConditionalHeaders {
                    if_modified_since: Some(last_modified),
                    if_none_match: Some("\"bogus\"".into()),
                    ..Default::default()
                },
                Some(root.path()),
            )
            .await;
        assert_eq!(miss.status, 200);
    }

    #[tokio::test]
    async fn rejects_outside_paths_traversal_and_fake_images() {
        let root = temp_root();
        let outside = temp_root();
        let evil = outside.path().join("evil.png");
        std::fs::write(&evil, PNG_MAGIC).unwrap();
        let service = MvimgService::with_legacy_covers(root.path().join("legacy"));
        let denied = service
            .handle_request(
                &local_url(&evil),
                &ConditionalHeaders::default(),
                Some(root.path()),
            )
            .await;
        assert_eq!(denied.status, 403);

        // 路径穿越 `..` 解析后仍落在库外 → 403
        let crossed = root.path().join("..").join(
            outside
                .path()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .as_ref(),
        );
        let crossed_file = crossed.join("evil.png");
        let denied_cross = service
            .handle_request(
                &local_url(&crossed_file),
                &ConditionalHeaders::default(),
                Some(root.path()),
            )
            .await;
        assert_eq!(denied_cross.status, 403);

        // 库内伪装扩展名非图片 → 404
        let fake = root.path().join("fake.png");
        std::fs::write(&fake, b"not an image").unwrap();
        let fake_res = service
            .handle_request(
                &local_url(&fake),
                &ConditionalHeaders::default(),
                Some(root.path()),
            )
            .await;
        assert_eq!(fake_res.status, 404);

        // 缺失文件 → 404
        let missing = service
            .handle_request(
                &local_url(&root.path().join("missing.png")),
                &ConditionalHeaders::default(),
                Some(root.path()),
            )
            .await;
        assert_eq!(missing.status, 404);

        // 畸形编码 → 400
        let malformed = service
            .handle_request(
                "mvimg://local/%E0%A4%A",
                &ConditionalHeaders::default(),
                Some(root.path()),
            )
            .await;
        assert_eq!(malformed.status, 400);

        // 旧版全局封面目录仍允许访问
        let legacy = root.path().join("legacy-covers");
        std::fs::create_dir_all(&legacy).unwrap();
        let legacy_file = legacy.join("old.png");
        std::fs::write(&legacy_file, PNG_MAGIC).unwrap();
        let legacy_res = service
            .handle_request(
                &local_url(&legacy_file),
                &ConditionalHeaders::default(),
                Some(root.path()),
            )
            .await;
        assert_eq!(legacy_res.status, 200);
    }

    #[tokio::test]
    async fn root_switch_invalidates_caches() {
        let root_a = temp_root();
        let root_b = temp_root();
        let file_a = root_a.path().join("a.png");
        let file_b = root_b.path().join("b.png");
        std::fs::write(&file_a, PNG_MAGIC).unwrap();
        std::fs::write(&file_b, JPEG_MAGIC).unwrap();
        let service = MvimgService::with_legacy_covers(root_a.path().join("legacy"));
        assert_eq!(
            service
                .handle_request(
                    &local_url(&file_a),
                    &ConditionalHeaders::default(),
                    Some(root_a.path())
                )
                .await
                .status,
            200
        );
        // 切根后旧根文件必须被拒绝
        assert_eq!(
            service
                .handle_request(
                    &local_url(&file_a),
                    &ConditionalHeaders::default(),
                    Some(root_b.path())
                )
                .await
                .status,
            403
        );
        assert_eq!(
            service
                .handle_request(
                    &local_url(&file_b),
                    &ConditionalHeaders::default(),
                    Some(root_b.path())
                )
                .await
                .status,
            200
        );
    }

    #[test]
    fn system_time_helpers_used_by_etag_are_stable() {
        use std::time::{Duration, UNIX_EPOCH};
        let t = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let ms = system_time_to_mtime_ms(t);
        assert_eq!(ms, 1_700_000_000_000.0);
    }
}
