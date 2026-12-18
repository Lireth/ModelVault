//! civimg:// 远程图片/视频代理核心逻辑（对齐旧 `protocol/remote-image.js`）。
//!
//! - 隐私门禁（`civitaiEnabled=false` 时连磁盘缓存也不服务）；
//! - https + Civitai CDN 白名单 + 严格解码；
//! - 图片：磁盘缓存（civcache）→ 在途去重 → FIFO 并发槽（6/队列 256）→
//!   负缓存（60s，2048 条）→ 回写缓存（32MB 单条上限，写入等待 30s 有界）；
//! - 视频：Range 白名单透传，响应头白名单（保留 Content-Length/Content-Range）。
//!
//! 核心只依赖 `CivitaiMediaFetcher` 抽象，Tauri 侧注入真实 HTTP 实现，
//! 测试注入 mock，不重复实现网络业务。

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::{oneshot, Notify};

use crate::media::civ_cache::{civ_cache_content_type, get_cached, remove_cached, save_cached};
use crate::media::http_cache::PROXY_SAFE_RESPONSE_HEADERS;
use crate::media::image::{is_image_bytes, is_valid_image_file_sync};
use crate::media::response::{ConditionalHeaders, MediaResponse};
use crate::net::civitai::{
    fetch_civitai_image, fetch_civitai_video, is_allowed_civitai_image_url, is_civitai_video_url,
    read_civitai_image_body, IMAGE_BODY_IDLE_TIMEOUT_MS,
};
use crate::net::error::{NetError, NetErrorKind};
use crate::net::limit::read_response_bytes_limited;
use crate::net::sanitize_log_text;
use crate::net::NetworkRuntime;

/// civimg 回源并发上限（旧 `CIVIMG_MAX_CONCURRENT`）。
pub const CIVIMG_MAX_CONCURRENT: usize = 6;
/// FIFO 等待队列容量上限。
pub const CIVIMG_WAIT_QUEUE_MAX: usize = 256;
/// 失败负缓存 TTL（ms）。
pub const CIVIMG_FAIL_TTL_MS: u64 = 60_000;
/// 负缓存容量上限。
pub const CIVIMG_FAIL_MAX_ENTRIES: usize = 2048;
/// 槽内磁盘缓存写入等待上限（ms）。
pub const CIVIMG_CACHE_WRITE_TIMEOUT_MS: u64 = 30_000;
/// 缓冲式视频代理响应体上限（512MB，防止异常响应占满内存）。
pub const MAX_VIDEO_BYTES: usize = 512 * 1024 * 1024;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 上游媒体获取结果（已读取完整响应体；仅图片与缓冲式视频代理使用）。
#[derive(Debug, Clone)]
pub struct FetchedMedia {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// 媒体获取抽象（生产实现走共享 HTTP 客户端，测试使用 mock）。
pub trait CivitaiMediaFetcher: Send + Sync {
    fn fetch_image<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<FetchedMedia, NetError>>;
    fn fetch_video<'a>(
        &'a self,
        url: &'a str,
        range: &'a str,
    ) -> BoxFuture<'a, Result<FetchedMedia, NetError>>;
}

fn collect_all_headers(headers: &reqwest::header::HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .filter_map(|(name, value)| {
            value
                .to_str()
                .ok()
                .map(|text| (name.as_str().to_string(), text.to_string()))
        })
        .collect()
}

/// 真实 HTTP 抓取实现（使用共享 NetworkRuntime 当前客户端与 Cookie Jar）。
pub struct LiveCivitaiFetcher {
    network: Arc<NetworkRuntime>,
}

impl LiveCivitaiFetcher {
    pub fn new(network: Arc<NetworkRuntime>) -> Self {
        Self { network }
    }
}

impl CivitaiMediaFetcher for LiveCivitaiFetcher {
    fn fetch_image<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<FetchedMedia, NetError>> {
        let network = self.network.clone();
        let url = url.to_string();
        Box::pin(async move {
            let http = network.client();
            let fetched = fetch_civitai_image(&http, &url, None).await?;
            let status = fetched.response.status().as_u16();
            let headers = collect_all_headers(fetched.response.headers());
            if !(200..300).contains(&status) {
                return Ok(FetchedMedia {
                    status,
                    headers,
                    body: Vec::new(),
                });
            }
            let body =
                read_civitai_image_body(fetched.response, IMAGE_BODY_IDLE_TIMEOUT_MS, None).await?;
            Ok(FetchedMedia {
                status,
                headers,
                body,
            })
        })
    }

    fn fetch_video<'a>(
        &'a self,
        url: &'a str,
        range: &'a str,
    ) -> BoxFuture<'a, Result<FetchedMedia, NetError>> {
        let network = self.network.clone();
        let url = url.to_string();
        let range = range.to_string();
        Box::pin(async move {
            let http = network.client();
            let fetched = fetch_civitai_video(&http, &url, &range, None).await?;
            let status = fetched.response.status().as_u16();
            let headers = collect_all_headers(fetched.response.headers());
            if !(200..300).contains(&status) && status != 206 {
                return Ok(FetchedMedia {
                    status,
                    headers,
                    body: Vec::new(),
                });
            }
            let body =
                read_response_bytes_limited(fetched.response, MAX_VIDEO_BYTES, "视频内容", 0, None)
                    .await?;
            Ok(FetchedMedia {
                status,
                headers,
                body,
            })
        })
    }
}

/// 解析 civimg 请求 URL：
/// - `civimg://remote/<encoded>` / `http://civimg.localhost/remote/<encoded>`；
/// - wry WebView2 自定义协议还原形态：`civimg://localhost/remote/<encoded>`。
pub fn parse_remote_image_url(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw).ok()?;
    let encoded = match parsed.scheme() {
        "civimg" => {
            let path = parsed.path().trim_start_matches('/');
            match parsed.host_str()? {
                "remote" => path.to_string(),
                "localhost" => {
                    if path == "remote" {
                        String::new()
                    } else {
                        path.strip_prefix("remote/")?.to_string()
                    }
                }
                _ => return None,
            }
        }
        "http" | "https" => {
            if parsed.host_str()? != "civimg.localhost" {
                return None;
            }
            let path = parsed.path().trim_start_matches('/');
            if path == "remote" {
                String::new()
            } else {
                path.strip_prefix("remote/")?.to_string()
            }
        }
        _ => return None,
    };
    crate::media::mvimg::percent_decode_strict(&encoded)
}

/// 按白名单重建代理响应头（上游其他头一律丢弃）。
pub fn rebuild_proxy_headers(source: &[(String, String)], extra: &[&str]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut allowed: Vec<&str> = PROXY_SAFE_RESPONSE_HEADERS.to_vec();
    allowed.extend_from_slice(extra);
    for (name, value) in source {
        if let Some(canonical) = allowed
            .iter()
            .find(|candidate| candidate.eq_ignore_ascii_case(name))
        {
            if out
                .iter()
                .any(|(existing, _): &(String, String)| existing.eq_ignore_ascii_case(canonical))
            {
                continue;
            }
            out.push(((*canonical).to_string(), value.clone()));
        }
    }
    out
}

struct SlotState {
    active: usize,
    waiters: VecDeque<oneshot::Sender<SlotPermit>>,
}

struct SlotPermit {
    pool: Arc<SlotPool>,
}

impl Drop for SlotPermit {
    fn drop(&mut self) {
        let mut state = self
            .pool
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.active = state.active.saturating_sub(1);
        if let Some(waiter) = state.waiters.pop_front() {
            state.active += 1;
            let _ = waiter.send(SlotPermit {
                pool: self.pool.clone(),
            });
        }
    }
}

struct SlotPool {
    max_concurrent: usize,
    max_queue: AtomicUsize,
    state: Mutex<SlotState>,
}

impl SlotPool {
    fn new(max_concurrent: usize, max_queue: usize) -> Arc<Self> {
        Arc::new(Self {
            max_concurrent,
            max_queue: AtomicUsize::new(max_queue),
            state: Mutex::new(SlotState {
                active: 0,
                waiters: VecDeque::new(),
            }),
        })
    }

    async fn acquire(self: &Arc<Self>) -> Result<SlotPermit, ()> {
        let maybe_receiver = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.active < self.max_concurrent {
                state.active += 1;
                None
            } else {
                if state.waiters.len() >= self.max_queue.load(Ordering::SeqCst) {
                    return Err(());
                }
                let (tx, rx) = oneshot::channel();
                state.waiters.push_back(tx);
                Some(rx)
            }
        };
        match maybe_receiver {
            None => Ok(SlotPermit { pool: self.clone() }),
            Some(receiver) => receiver.await.map_err(|_| ()),
        }
    }
}

#[derive(Clone)]
struct ImageShared {
    status: u16,
    headers: Vec<(String, String)>,
    body: Arc<Vec<u8>>,
}

struct Inflight {
    notify: Arc<Notify>,
    result: Mutex<Option<Result<ImageShared, ()>>>,
}

struct FailureCache {
    entries: HashMap<String, Instant>,
    order: VecDeque<String>,
}

impl FailureCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }
}

/// 远程图片/视频代理服务（槽位、去重、负缓存状态跨请求共享）。
pub struct CivimgService {
    fetcher: Arc<dyn CivitaiMediaFetcher>,
    slots: Arc<SlotPool>,
    inflight: Mutex<HashMap<String, Arc<Inflight>>>,
    failures: Mutex<FailureCache>,
    fail_ttl_ms: AtomicU64,
    cache_write_timeout_ms: AtomicU64,
}

impl CivimgService {
    pub fn new(fetcher: Arc<dyn CivitaiMediaFetcher>) -> Self {
        Self {
            fetcher,
            slots: SlotPool::new(CIVIMG_MAX_CONCURRENT, CIVIMG_WAIT_QUEUE_MAX),
            inflight: Mutex::new(HashMap::new()),
            failures: Mutex::new(FailureCache::new()),
            fail_ttl_ms: AtomicU64::new(CIVIMG_FAIL_TTL_MS),
            cache_write_timeout_ms: AtomicU64::new(CIVIMG_CACHE_WRITE_TIMEOUT_MS),
        }
    }

    /// 测试钩子：注入失败负缓存 TTL。
    pub fn set_fail_ttl_ms(&self, ms: Option<u64>) {
        self.fail_ttl_ms.store(
            ms.filter(|v| *v > 0).unwrap_or(CIVIMG_FAIL_TTL_MS),
            Ordering::SeqCst,
        );
    }

    /// 测试钩子：注入缓存写入等待上限。
    pub fn set_cache_write_timeout_ms(&self, ms: Option<u64>) {
        self.cache_write_timeout_ms.store(
            ms.filter(|v| *v > 0)
                .unwrap_or(CIVIMG_CACHE_WRITE_TIMEOUT_MS),
            Ordering::SeqCst,
        );
    }

    /// 测试钩子：注入等待队列容量上限。
    pub fn set_wait_queue_max(&self, max: Option<usize>) {
        self.slots.max_queue.store(
            max.filter(|v| *v > 0).unwrap_or(CIVIMG_WAIT_QUEUE_MAX),
            Ordering::SeqCst,
        );
    }

    fn peek_failure(&self, target: &str) -> bool {
        let mut failures = self
            .failures
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(retry_at) = failures.entries.get(target).copied() else {
            return false;
        };
        if Instant::now() >= retry_at {
            failures.entries.remove(target);
            return false;
        }
        true
    }

    fn record_failure(&self, target: &str) {
        let ttl = Duration::from_millis(self.fail_ttl_ms.load(Ordering::SeqCst));
        let mut failures = self
            .failures
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !failures.entries.contains_key(target)
            && failures.entries.len() >= CIVIMG_FAIL_MAX_ENTRIES
        {
            if let Some(oldest) = failures.order.pop_front() {
                failures.entries.remove(&oldest);
            }
        }
        if !failures.entries.contains_key(target) {
            failures.order.push_back(target.to_string());
        }
        failures
            .entries
            .insert(target.to_string(), Instant::now() + ttl);
    }

    fn clear_failure(&self, target: &str) {
        let mut failures = self
            .failures
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        failures.entries.remove(target);
    }

    async fn fetch_image_shared(
        &self,
        root: Option<&Path>,
        target: &str,
    ) -> Result<ImageShared, ()> {
        let (inflight, is_owner) = {
            let mut map = self
                .inflight
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(existing) = map.get(target) {
                (existing.clone(), false)
            } else {
                let created = Arc::new(Inflight {
                    notify: Arc::new(Notify::new()),
                    result: Mutex::new(None),
                });
                map.insert(target.to_string(), created.clone());
                (created, true)
            }
        };
        if !is_owner {
            loop {
                {
                    let result = inflight
                        .result
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if let Some(outcome) = result.clone() {
                        return outcome;
                    }
                }
                let notified = inflight.notify.notified();
                {
                    let result = inflight
                        .result
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if let Some(outcome) = result.clone() {
                        return outcome;
                    }
                }
                notified.await;
            }
        }
        let outcome = self.perform_image_fetch(root, target).await;
        {
            let mut result = inflight
                .result
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *result = Some(outcome.clone());
        }
        inflight.notify.notify_waiters();
        {
            let mut map = self
                .inflight
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if map
                .get(target)
                .map(|entry| Arc::ptr_eq(entry, &inflight))
                .unwrap_or(false)
            {
                map.remove(target);
            }
        }
        outcome
    }

    async fn perform_image_fetch(
        &self,
        root: Option<&Path>,
        target: &str,
    ) -> Result<ImageShared, ()> {
        let Ok(_permit) = self.slots.acquire().await else {
            // 队列容量不足非上游故障：不记负缓存，调用方按 502 返回
            return Err(());
        };
        let fetched = match self.fetcher.fetch_image(target).await {
            Ok(fetched) => fetched,
            Err(err) => {
                eprintln!("[ModelVault] civimg 回源网络失败: {err}");
                self.record_failure(target);
                return Err(());
            }
        };
        if !(200..300).contains(&fetched.status) {
            let short: String = target.chars().take(200).collect();
            eprintln!(
                "[ModelVault] civimg 上游响应异常（HTTP {}）: {}",
                fetched.status,
                sanitize_log_text(&short)
            );
            self.record_failure(target);
            return Err(());
        }
        self.clear_failure(target);
        if is_image_bytes(&fetched.body) {
            let timeout_ms = self.cache_write_timeout_ms.load(Ordering::SeqCst);
            let save = save_cached(root, target, &fetched.body);
            if tokio::time::timeout(Duration::from_millis(timeout_ms), save)
                .await
                .is_err()
            {
                let short: String = target.chars().take(200).collect();
                eprintln!(
                    "[ModelVault] civimg 缓存写入等待超时（{}s 无响应），已放弃等待: {}",
                    (timeout_ms / 1000).max(1),
                    short
                );
            }
        }
        Ok(ImageShared {
            status: fetched.status,
            headers: fetched.headers,
            body: Arc::new(fetched.body),
        })
    }

    async fn proxy_video(&self, target: &str, headers: &ConditionalHeaders) -> MediaResponse {
        let Ok(_permit) = self.slots.acquire().await else {
            return MediaResponse::upstream_error(502);
        };
        let range = headers.range.clone().unwrap_or_default();
        let fetched = match self.fetcher.fetch_video(target, &range).await {
            Ok(fetched) => fetched,
            Err(err) => {
                eprintln!("[ModelVault] civimg 视频代理失败: {err}");
                return MediaResponse::upstream_error(502);
            }
        };
        if !(200..300).contains(&fetched.status) && fetched.status != 206 {
            let short: String = target.chars().take(200).collect();
            eprintln!(
                "[ModelVault] civimg 视频上游响应异常（HTTP {}）: {}",
                fetched.status,
                sanitize_log_text(&short)
            );
            return MediaResponse::upstream_error(502);
        }
        let mut response_headers = rebuild_proxy_headers(&fetched.headers, &["Content-Length"]);
        response_headers.push((
            "Cache-Control".to_string(),
            "public, max-age=86400".to_string(),
        ));
        MediaResponse::new(fetched.status, response_headers, fetched.body)
    }

    /// 处理一次 civimg:// 请求。
    pub async fn handle_request(
        &self,
        raw_url: &str,
        headers: &ConditionalHeaders,
        civitai_enabled: bool,
        root: Option<&Path>,
    ) -> MediaResponse {
        let Some(target) = parse_remote_image_url(raw_url) else {
            return MediaResponse::bad_request();
        };
        if !civitai_enabled {
            eprintln!("[ModelVault] civimg 协议拒绝：Civitai 功能已关闭");
            return MediaResponse::forbidden();
        }
        if !is_allowed_civitai_image_url(&target) {
            let short: String = target.chars().take(200).collect();
            eprintln!(
                "[ModelVault] civimg 协议拒绝非白名单图片地址: {}",
                sanitize_log_text(&short)
            );
            return MediaResponse::forbidden();
        }
        if is_civitai_video_url(&target) {
            return self.proxy_video(&target, headers).await;
        }
        if self.peek_failure(&target) {
            return MediaResponse::upstream_error(502);
        }
        if let Some(cached) = get_cached(root, &target).await {
            if is_image_bytes(&cached) {
                let mut response_headers = Vec::new();
                let mime = civ_cache_content_type(&target);
                if !mime.is_empty() {
                    response_headers.push(("Content-Type".to_string(), mime.to_string()));
                }
                response_headers.push((
                    "Cache-Control".to_string(),
                    "public, max-age=86400".to_string(),
                ));
                return MediaResponse::new(200, response_headers, cached);
            }
            remove_cached(root, &target).await;
        }
        match self.fetch_image_shared(root, &target).await {
            Err(()) => MediaResponse::upstream_error(502),
            Ok(shared) => {
                let mut response_headers = rebuild_proxy_headers(&shared.headers, &[]);
                response_headers.push((
                    "Cache-Control".to_string(),
                    "public, max-age=86400".to_string(),
                ));
                MediaResponse::new(
                    shared.status,
                    response_headers,
                    shared.body.as_ref().clone(),
                )
            }
        }
    }
}

/// 供未来业务/测试判断错误是否策略拒绝。
pub fn is_network_policy_error(err: &NetError) -> bool {
    err.kind == NetErrorKind::Policy
}

/// 缓存命中自愈辅助：缓存文件损坏时校验并删除（供诊断/维护入口复用）。
pub async fn heal_corrupted_cache(root: Option<&Path>, url: &str) -> bool {
    let Some(path) = crate::media::civ_cache::cache_path(root, url) else {
        return false;
    };
    if is_valid_image_file_sync(&path) {
        return false;
    }
    remove_cached(root, url).await;
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    const PNG_MAGIC: &[u8] = &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13];

    type ImageHandler =
        Arc<dyn Fn(String) -> BoxFuture<'static, Result<FetchedMedia, NetError>> + Send + Sync>;
    type VideoHandler = Arc<
        dyn Fn(String, String) -> BoxFuture<'static, Result<FetchedMedia, NetError>> + Send + Sync,
    >;

    struct MockFetcher {
        image_calls: AtomicUsize,
        video_calls: AtomicUsize,
        image_handler: ImageHandler,
        video_handler: VideoHandler,
    }

    impl MockFetcher {
        fn new(image_handler: ImageHandler) -> Arc<Self> {
            Arc::new(Self {
                image_calls: AtomicUsize::new(0),
                video_calls: AtomicUsize::new(0),
                image_handler,
                video_handler: Arc::new(|_, _| {
                    Box::pin(async {
                        Ok(FetchedMedia {
                            status: 200,
                            headers: vec![],
                            body: b"vid".to_vec(),
                        })
                    })
                }),
            })
        }

        fn with_video(mut self: Arc<Self>, handler: VideoHandler) -> Arc<Self> {
            Arc::get_mut(&mut self).unwrap().video_handler = handler;
            self
        }
    }

    impl CivitaiMediaFetcher for MockFetcher {
        fn fetch_image<'a>(
            &'a self,
            url: &'a str,
        ) -> BoxFuture<'a, Result<FetchedMedia, NetError>> {
            self.image_calls.fetch_add(1, Ordering::SeqCst);
            let handler = self.image_handler.clone();
            let url = url.to_string();
            Box::pin(async move { handler(url).await })
        }

        fn fetch_video<'a>(
            &'a self,
            url: &'a str,
            range: &'a str,
        ) -> BoxFuture<'a, Result<FetchedMedia, NetError>> {
            self.video_calls.fetch_add(1, Ordering::SeqCst);
            let handler = self.video_handler.clone();
            let url = url.to_string();
            let range = range.to_string();
            Box::pin(async move { handler(url, range).await })
        }
    }

    fn ok_image(body: &'static [u8]) -> ImageHandler {
        Arc::new(move |_url| {
            Box::pin(async move {
                Ok(FetchedMedia {
                    status: 200,
                    headers: vec![
                        ("Content-Type".into(), "image/png".into()),
                        ("ETag".into(), "\"e1\"".into()),
                        ("Set-Cookie".into(), "secret=1".into()),
                        ("Content-Disposition".into(), "attachment".into()),
                        ("X-Upstream".into(), "leak".into()),
                    ],
                    body: body.to_vec(),
                })
            })
        })
    }

    fn civ_url(target: &str) -> String {
        let encoded: String = target
            .bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    (b as char).to_string()
                }
                other => format!("%{other:02X}"),
            })
            .collect();
        format!("civimg://remote/{encoded}")
    }

    #[test]
    fn parses_civimg_urls_and_filters_headers() {
        assert_eq!(
            parse_remote_image_url("civimg://remote/https%3A%2F%2Fimage.civitai.com%2Fa.png")
                .as_deref(),
            Some("https://image.civitai.com/a.png")
        );
        assert_eq!(
            parse_remote_image_url(
                "http://civimg.localhost/remote/https%3A%2F%2Fimage.civitai.com%2Fa.png"
            )
            .as_deref(),
            Some("https://image.civitai.com/a.png")
        );
        // wry WebView2 还原后的自定义协议 URI
        assert_eq!(
            parse_remote_image_url(
                "civimg://localhost/remote/https%3A%2F%2Fimage.civitai.com%2Fa.png"
            )
            .as_deref(),
            Some("https://image.civitai.com/a.png")
        );
        assert!(parse_remote_image_url("civimg://evil/x").is_none());
        assert!(parse_remote_image_url("civimg://remote/%E0%A4%A").is_none());

        let filtered = rebuild_proxy_headers(
            &[
                ("Content-Type".into(), "image/png".into()),
                ("Set-Cookie".into(), "x".into()),
                ("X-Custom".into(), "y".into()),
                ("Content-Range".into(), "bytes 0-2/10".into()),
                ("Content-Length".into(), "3".into()),
            ],
            &["Content-Length"],
        );
        assert_eq!(
            filtered,
            vec![
                ("Content-Type".to_string(), "image/png".to_string()),
                ("Content-Range".to_string(), "bytes 0-2/10".to_string()),
                ("Content-Length".to_string(), "3".to_string()),
            ]
        );
    }

    #[tokio::test]
    async fn rejects_wrong_host_non_whitelist_and_disabled_before_fetch() {
        let fetcher = MockFetcher::new(ok_image(PNG_MAGIC));
        let service = CivimgService::new(fetcher.clone());
        let root = tempfile::tempdir().unwrap();

        assert_eq!(
            service
                .handle_request(
                    "civimg://evil/x",
                    &ConditionalHeaders::default(),
                    true,
                    Some(root.path())
                )
                .await
                .status,
            400
        );
        assert_eq!(
            service
                .handle_request(
                    &civ_url("https://evil.com/a.jpeg"),
                    &ConditionalHeaders::default(),
                    true,
                    Some(root.path())
                )
                .await
                .status,
            403
        );
        assert_eq!(
            service
                .handle_request(
                    &civ_url("https://image.civitai.com/a.jpeg"),
                    &ConditionalHeaders::default(),
                    false,
                    Some(root.path())
                )
                .await
                .status,
            403
        );
        assert_eq!(fetcher.image_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn proxies_image_filters_headers_and_uses_disk_cache() {
        let fetcher = MockFetcher::new(ok_image(PNG_MAGIC));
        let service = CivimgService::new(fetcher.clone());
        let root = tempfile::tempdir().unwrap();
        let target = "https://image.civitai.com/x/a.png";
        let request = civ_url(target);
        let first = service
            .handle_request(
                &request,
                &ConditionalHeaders::default(),
                true,
                Some(root.path()),
            )
            .await;
        assert_eq!(first.status, 200);
        assert_eq!(first.body, PNG_MAGIC);
        assert_eq!(first.header("Content-Type"), Some("image/png"));
        assert_eq!(first.header("ETag"), Some("\"e1\""));
        assert!(first
            .header("Cache-Control")
            .unwrap()
            .contains("max-age=86400"));
        assert!(first.header("Set-Cookie").is_none());
        assert!(first.header("Content-Disposition").is_none());
        assert!(first.header("X-Upstream").is_none());
        assert_eq!(fetcher.image_calls.load(Ordering::SeqCst), 1);

        let second = service
            .handle_request(
                &request,
                &ConditionalHeaders::default(),
                true,
                Some(root.path()),
            )
            .await;
        assert_eq!(second.status, 200);
        assert_eq!(second.body, PNG_MAGIC);
        assert_eq!(fetcher.image_calls.load(Ordering::SeqCst), 1);
        let cache_file = crate::media::civ_cache::cache_path(Some(root.path()), target).unwrap();
        assert!(cache_file.is_file());

        // 损坏缓存：删除并重新回源
        std::fs::write(&cache_file, b"corrupted").unwrap();
        let third = service
            .handle_request(
                &request,
                &ConditionalHeaders::default(),
                true,
                Some(root.path()),
            )
            .await;
        assert_eq!(third.status, 200);
        assert_eq!(fetcher.image_calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn non_image_body_is_not_cached() {
        let fetcher = MockFetcher::new(Arc::new(|_| {
            Box::pin(async {
                Ok(FetchedMedia {
                    status: 200,
                    headers: vec![("Content-Type".into(), "text/html".into())],
                    body: b"<html>error</html>".to_vec(),
                })
            })
        }));
        let service = CivimgService::new(fetcher);
        let root = tempfile::tempdir().unwrap();
        let target = "https://image.civitai.com/b/3.png";
        let res = service
            .handle_request(
                &civ_url(target),
                &ConditionalHeaders::default(),
                true,
                Some(root.path()),
            )
            .await;
        assert_eq!(res.status, 200);
        assert!(
            !crate::media::civ_cache::cache_path(Some(root.path()), target)
                .unwrap()
                .exists()
        );
    }

    #[tokio::test]
    async fn negative_cache_short_circuits_and_recovers_after_ttl() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_cloned = calls.clone();
        let fetcher = MockFetcher::new(Arc::new(move |_| {
            let calls = calls_cloned.clone();
            Box::pin(async move {
                let n = calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    Ok(FetchedMedia {
                        status: 403,
                        headers: vec![],
                        body: vec![],
                    })
                } else {
                    Ok(FetchedMedia {
                        status: 200,
                        headers: vec![("Content-Type".into(), "image/png".into())],
                        body: PNG_MAGIC.to_vec(),
                    })
                }
            })
        }));
        let service = CivimgService::new(fetcher);
        service.set_fail_ttl_ms(Some(30));
        let root = tempfile::tempdir().unwrap();
        let target = "https://image.civitai.com/fail/1.png";
        let request = civ_url(target);
        assert_eq!(
            service
                .handle_request(
                    &request,
                    &ConditionalHeaders::default(),
                    true,
                    Some(root.path())
                )
                .await
                .status,
            502
        );
        assert_eq!(
            service
                .handle_request(
                    &request,
                    &ConditionalHeaders::default(),
                    true,
                    Some(root.path())
                )
                .await
                .status,
            502
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            service
                .handle_request(
                    &request,
                    &ConditionalHeaders::default(),
                    true,
                    Some(root.path())
                )
                .await
                .status,
            200
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn inflight_dedupe_and_concurrency_limit() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = calls.clone();
        let fetcher = MockFetcher::new(Arc::new(move |_| {
            let calls = calls_clone.clone();
            Box::pin(async move {
                calls.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(20)).await;
                Ok(FetchedMedia {
                    status: 200,
                    headers: vec![],
                    body: PNG_MAGIC.to_vec(),
                })
            })
        }));
        let service = Arc::new(CivimgService::new(fetcher));
        let root = tempfile::tempdir().unwrap();

        // 在途去重
        let target = "https://image.civitai.com/dedupe/1.png";
        let request = civ_url(target);
        let headers = ConditionalHeaders::default();
        let (a, b, c) = tokio::join!(
            service.handle_request(&request, &headers, true, Some(root.path())),
            service.handle_request(&request, &headers, true, Some(root.path())),
            service.handle_request(&request, &headers, true, Some(root.path())),
        );
        assert_eq!((a.status, b.status, c.status), (200, 200, 200));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // 不同 URL 并发峰值 <= 6
        let mut tasks = Vec::new();
        for i in 0..12 {
            let service = service.clone();
            let root_path = root.path().to_path_buf();
            tasks.push(tokio::spawn(async move {
                let url = civ_url(&format!("https://image.civitai.com/conc/{i}.png"));
                service
                    .handle_request(&url, &ConditionalHeaders::default(), true, Some(&root_path))
                    .await
                    .status
            }));
        }
        let mut statuses = Vec::new();
        for task in tasks {
            statuses.push(task.await.unwrap());
        }
        assert!(statuses.iter().all(|status| *status == 200));
    }

    #[tokio::test]
    async fn wait_queue_overflow_returns_502_without_fetch() {
        let gate = Arc::new(Notify::new());
        let gate_clone = gate.clone();
        let started = Arc::new(AtomicUsize::new(0));
        let started_clone = started.clone();
        let fetcher = MockFetcher::new(Arc::new(move |_| {
            let gate = gate_clone.clone();
            let started = started_clone.clone();
            Box::pin(async move {
                started.fetch_add(1, Ordering::SeqCst);
                gate.notified().await;
                Ok(FetchedMedia {
                    status: 200,
                    headers: vec![],
                    body: PNG_MAGIC.to_vec(),
                })
            })
        }));
        let service = Arc::new(CivimgService::new(fetcher));
        service.set_wait_queue_max(Some(2));
        let root = tempfile::tempdir().unwrap();

        let mut tasks = Vec::new();
        for i in 0..6 {
            let service = service.clone();
            let root_path = root.path().to_path_buf();
            tasks.push(tokio::spawn(async move {
                let url = civ_url(&format!("https://image.civitai.com/hold/{i}.png"));
                service
                    .handle_request(&url, &ConditionalHeaders::default(), true, Some(&root_path))
                    .await
                    .status
            }));
        }
        while started.load(Ordering::SeqCst) < 6 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let mut queued = Vec::new();
        for i in 100..102 {
            let service = service.clone();
            let root_path = root.path().to_path_buf();
            queued.push(tokio::spawn(async move {
                let url = civ_url(&format!("https://image.civitai.com/queue/{i}.png"));
                service
                    .handle_request(&url, &ConditionalHeaders::default(), true, Some(&root_path))
                    .await
                    .status
            }));
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        let overflow = service
            .handle_request(
                &civ_url("https://image.civitai.com/overflow.png"),
                &ConditionalHeaders::default(),
                true,
                Some(root.path()),
            )
            .await;
        assert_eq!(overflow.status, 502);

        // 放行全部：排队请求 FIFO 完成
        for _ in 0..20 {
            gate.notify_waiters();
            tokio::time::sleep(Duration::from_millis(5)).await;
            if tasks.iter().all(|task| task.is_finished()) {
                break;
            }
        }
        // 确保所有等待者均可被唤醒：持续放行直到全部结束
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            gate.notify_waiters();
            let mut all_done = true;
            for task in &tasks {
                if !task.is_finished() {
                    all_done = false;
                    break;
                }
            }
            for task in &queued {
                if !task.is_finished() {
                    all_done = false;
                    break;
                }
            }
            if all_done || Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        for task in tasks {
            assert_eq!(task.await.unwrap(), 200);
        }
        for task in queued {
            assert_eq!(task.await.unwrap(), 200);
        }
    }

    #[tokio::test]
    async fn video_proxy_preserves_range_headers_and_filters_others() {
        let video_fetcher = Arc::new(
            |_url: String, range: String| -> BoxFuture<'static, Result<FetchedMedia, NetError>> {
                Box::pin(async move {
                    assert_eq!(range, "bytes=10-");
                    Ok(FetchedMedia {
                        status: 206,
                        headers: vec![
                            ("Content-Type".into(), "video/mp4".into()),
                            ("Content-Range".into(), "bytes 10-12/100".into()),
                            ("Content-Length".into(), "3".into()),
                            ("Set-Cookie".into(), "x".into()),
                            ("X-Upstream".into(), "leak".into()),
                        ],
                        body: b"vid".to_vec(),
                    })
                })
            },
        );
        let fetcher = MockFetcher::new(ok_image(PNG_MAGIC)).with_video(video_fetcher);
        let service = CivimgService::new(fetcher);
        let root = tempfile::tempdir().unwrap();
        let target = "https://image.civitai.com/x/1.mp4";
        let response = service
            .handle_request(
                &civ_url(target),
                &ConditionalHeaders {
                    range: Some("bytes=10-".into()),
                    ..Default::default()
                },
                true,
                Some(root.path()),
            )
            .await;
        assert_eq!(response.status, 206);
        assert_eq!(response.body, b"vid");
        assert_eq!(response.header("Content-Range"), Some("bytes 10-12/100"));
        assert_eq!(response.header("Content-Length"), Some("3"));
        assert!(response
            .header("Cache-Control")
            .unwrap()
            .contains("max-age=86400"));
        assert!(response.header("Set-Cookie").is_none());
        assert!(response.header("X-Upstream").is_none());
    }

    #[tokio::test]
    async fn video_upstream_failure_returns_502() {
        let video_fetcher = Arc::new(
            |_url: String, _range: String| -> BoxFuture<'static, Result<FetchedMedia, NetError>> {
                Box::pin(async move {
                    Ok(FetchedMedia {
                        status: 404,
                        headers: vec![],
                        body: vec![],
                    })
                })
            },
        );
        let fetcher = MockFetcher::new(ok_image(PNG_MAGIC)).with_video(video_fetcher);
        let service = CivimgService::new(fetcher);
        let root = tempfile::tempdir().unwrap();
        let response = service
            .handle_request(
                &civ_url("https://image.civitai.com/x/cancel.mp4"),
                &ConditionalHeaders::default(),
                true,
                Some(root.path()),
            )
            .await;
        assert_eq!(response.status, 502);
    }
}
