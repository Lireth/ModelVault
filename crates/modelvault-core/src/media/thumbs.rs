//! 封面缩略图缓存（对应旧 `src/main/services/thumbs.js` + `thumb-renderer.js`）。
//!
//! Tauri/Rust 侧以 `image` crate 在阻塞线程池内完成解码/缩放/JPEG 编码
//! （替代 Electron 隐藏渲染进程），保留旧缓存结构与失效语义：
//! - 目录：`<root>/.modelvault/thumbs/`
//! - 文件名：`<md5(小写绝对路径)前16位>-<round(源图 mtimeMs)>.jpg`
//! - 目标宽 640、源宽 ≤720 视为 small 不生成、JPEG 质量 82；
//! - 源图 >64MB 视为 oversize 不生成；失败 failed 5 分钟静默期；
//! - 命中缓存 30s TTL / 负缓存 / 延迟生成队列 / 容量并发 4；
//! - 库根离线（offline）不重建目录树、不入负缓存，等待下一轮补生成。

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::fs::atomic_write_file_async;
use crate::media::hash::md5_hex;
use crate::media::http_cache::system_time_to_mtime_ms;
use crate::media::storage::{ensure_library_subdir, library_subdir};

pub const THUMB_WIDTH: u32 = 640;
pub const MIN_SOURCE_WIDTH: u32 = 720;
pub const JPEG_QUALITY: u8 = 82;
pub const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;
pub const THUMB_GEN_CONCURRENCY: usize = 4;
pub const THUMB_HIT_TTL_MS: u64 = 30_000;
pub const THUMB_HIT_CACHE_MAX: usize = 4096;
pub const THUMB_FAIL_TTL_MS: u64 = 5 * 60 * 1000;
pub const THUMB_NEG_MAX: usize = 8192;

/// 缩略图缓存目录名（位于 `.modelvault/` 内）。
pub const THUMBS_DIR: &str = crate::store::THUMBS_DIR;

/// 缩略图文件名：路径哈希（小写）+ 源图 mtime（ms 四舍五入）。
pub fn thumb_file_name(abs_cover: &str, mtime_ms: f64) -> String {
    let hash = md5_hex(abs_cover.to_lowercase().as_bytes());
    let prefix: String = hash.chars().take(16).collect();
    format!("{prefix}-{}.jpg", mtime_ms.round() as i64)
}

/// 源图路径对应的 16 位 MD5 前缀（清理时按前缀匹配）。
pub fn thumb_source_prefix(abs_cover: &str) -> String {
    md5_hex(abs_cover.to_lowercase().as_bytes())
        .chars()
        .take(16)
        .collect()
}

/// 负判定种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThumbVerdict {
    Small,
    Oversize,
    Failed,
}

impl ThumbVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            ThumbVerdict::Small => "small",
            ThumbVerdict::Oversize => "oversize",
            ThumbVerdict::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone)]
struct HitEntry {
    hit: bool,
    verdict: Option<ThumbVerdict>,
    thumb_path: String,
    mtime_ms: f64,
    expires_at: Instant,
}

#[derive(Debug, Clone)]
struct NegativeEntry {
    verdict: ThumbVerdict,
    mtime_ms: f64,
    retry_at: Option<Instant>,
}

#[derive(Debug, Clone)]
struct DeferredJob {
    abs_cover: String,
    mtime_ms: f64,
}

/// 后台 drain 成功生成的缩略图（供调用方推送渲染层）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedThumb {
    pub abs_cover: String,
    pub thumb_path: String,
}

/// 生成结果（内部/测试使用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThumbOutcome {
    Ok { thumb_path: String },
    Verdict(ThumbVerdict),
    Offline,
}

#[derive(Debug, Clone)]
pub struct RenderOptions {
    thumb_width: u32,
    min_source_width: u32,
    quality: u8,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            thumb_width: THUMB_WIDTH,
            min_source_width: MIN_SOURCE_WIDTH,
            quality: JPEG_QUALITY,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderResult {
    Small,
    Jpeg(Vec<u8>),
}

/// 解码/缩放/JPEG 编码（同步实现：在 spawn_blocking 中调用）。
pub fn render_thumbnail_file(path: &Path, options: &RenderOptions) -> Result<RenderResult, String> {
    use image::imageops::FilterType;
    use image::ImageDecoder;
    use image::ImageReader;

    let io = crate::paths::io_path(path);
    let reader = ImageReader::open(&io)
        .map_err(|err| format!("打开源图失败: {err}"))?
        .with_guessed_format()
        .map_err(|err| format!("识别图片格式失败: {err}"))?;
    let mut decoder = reader
        .into_decoder()
        .map_err(|err| format!("初始化解码器失败: {err}"))?;
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut image =
        image::DynamicImage::from_decoder(decoder).map_err(|err| format!("解码图片失败: {err}"))?;
    image.apply_orientation(orientation);
    let (width, height) = (image.width(), image.height());
    if width == 0 || height == 0 {
        return Err("源图尺寸无效".to_string());
    }
    if width <= options.min_source_width {
        return Ok(RenderResult::Small);
    }
    let out_height =
        (((height as f64) * options.thumb_width as f64 / width as f64).round() as u32).max(1);
    let resized = image.resize_exact(options.thumb_width, out_height, FilterType::Triangle);
    let rgb = resized.to_rgb8();
    let mut out = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, options.quality);
    encoder
        .encode_image(&rgb)
        .map_err(|err| format!("JPEG 编码失败: {err}"))?;
    Ok(RenderResult::Jpeg(out))
}

#[derive(Default)]
struct ThumbCacheState {
    hits: HashMap<String, HitEntry>,
    hit_order: VecDeque<String>,
    negatives: HashMap<String, NegativeEntry>,
    neg_order: VecDeque<String>,
    deferred: BTreeMap<String, DeferredJob>,
}

/// 全局缩略图服务（可在 Tauri 运行时与其他业务调用方间共享）。
#[derive(Clone)]
pub struct ThumbService {
    state: Arc<Mutex<ThumbCacheState>>,
    fail_ttl_ms: Arc<AtomicU64>,
}

impl Default for ThumbService {
    fn default() -> Self {
        Self::new()
    }
}

impl ThumbService {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(ThumbCacheState::default())),
            fail_ttl_ms: Arc::new(AtomicU64::new(THUMB_FAIL_TTL_MS)),
        }
    }

    /// 注入渲染失败静默期（测试使用；0/过大恢复默认）。
    pub fn set_fail_ttl_ms(&self, ms: Option<u64>) {
        self.fail_ttl_ms.store(
            ms.filter(|value| *value > 0).unwrap_or(THUMB_FAIL_TTL_MS),
            Ordering::SeqCst,
        );
    }

    fn fail_ttl(&self) -> Duration {
        Duration::from_millis(self.fail_ttl_ms.load(Ordering::SeqCst))
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, ThumbCacheState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn put_hit_cache(
        &self,
        state: &mut ThumbCacheState,
        key: &str,
        entry: HitEntry,
        ttl: Duration,
    ) {
        if !state.hits.contains_key(key) && state.hits.len() >= THUMB_HIT_CACHE_MAX {
            if let Some(old) = state.hit_order.pop_front() {
                state.hits.remove(&old);
            }
        }
        let mut entry = entry;
        entry.expires_at = Instant::now() + ttl;
        if !state.hits.contains_key(key) {
            state.hit_order.push_back(key.to_string());
        }
        state.hits.insert(key.to_string(), entry);
    }

    fn record_negative(
        &self,
        state: &mut ThumbCacheState,
        key: &str,
        verdict: ThumbVerdict,
        mtime_ms: f64,
    ) {
        if !state.negatives.contains_key(key) && state.negatives.len() >= THUMB_NEG_MAX {
            if let Some(old) = state.neg_order.pop_front() {
                state.negatives.remove(&old);
            }
        }
        let retry_at = if verdict == ThumbVerdict::Failed {
            Some(Instant::now() + self.fail_ttl())
        } else {
            None
        };
        if !state.negatives.contains_key(key) {
            state.neg_order.push_back(key.to_string());
        }
        state.negatives.insert(
            key.to_string(),
            NegativeEntry {
                verdict,
                mtime_ms,
                retry_at,
            },
        );
    }

    fn peek_negative(
        &self,
        state: &mut ThumbCacheState,
        key: &str,
        mtime_ms: f64,
    ) -> Option<(ThumbVerdict, Duration)> {
        let entry = state.negatives.get(key)?;
        if entry.mtime_ms != mtime_ms {
            state.negatives.remove(key);
            return None;
        }
        if let Some(retry_at) = entry.retry_at {
            let now = Instant::now();
            if now >= retry_at {
                state.negatives.remove(key);
                return None;
            }
            let remaining = retry_at.saturating_duration_since(now);
            return Some((entry.verdict, remaining));
        }
        Some((entry.verdict, Duration::from_secs(365 * 24 * 3600)))
    }

    /// 源图缩略图延迟获取（对齐旧 `getThumbPathDeferred`）：
    /// 命中返回缩略图路径；否则登记后台任务并返回空串（调用方回退原图）。
    pub async fn get_thumb_path_deferred(&self, root: Option<&Path>, abs_cover: &str) -> String {
        let Some(root) = root else {
            return String::new();
        };
        if abs_cover.is_empty() {
            return String::new();
        }
        let key = abs_cover.to_lowercase();
        let cached = {
            let state = self.lock_state();
            state
                .hits
                .get(&key)
                .filter(|entry| entry.expires_at > Instant::now())
                .cloned()
        };
        if let Some(cached) = cached {
            if cached.hit {
                return cached.thumb_path;
            }
            if cached.verdict.is_some() {
                return String::new();
            }
            let mut state = self.lock_state();
            state.deferred.insert(
                cached.thumb_path.clone(),
                DeferredJob {
                    abs_cover: abs_cover.to_string(),
                    mtime_ms: cached.mtime_ms,
                },
            );
            return String::new();
        }

        let io = crate::paths::io_path(Path::new(abs_cover));
        let metadata = match tokio::fs::metadata(&io).await {
            Ok(meta) => meta,
            Err(err) => {
                eprintln!("[ModelVault] 缩略图预检失败（回退原图）: {err}");
                return String::new();
            }
        };
        let mtime_ms = metadata
            .modified()
            .map(system_time_to_mtime_ms)
            .unwrap_or_else(|_| system_time_to_mtime_ms(SystemTime::now()));
        let thumbs_dir = library_subdir(root, THUMBS_DIR);
        let thumb_path = thumbs_dir
            .join(thumb_file_name(abs_cover, mtime_ms))
            .to_string_lossy()
            .into_owned();
        {
            let mut state = self.lock_state();
            if let Some((verdict, remaining)) = self.peek_negative(&mut state, &key, mtime_ms) {
                let ttl = (Duration::from_millis(THUMB_HIT_TTL_MS)).min(remaining);
                self.put_hit_cache(
                    &mut state,
                    &key,
                    HitEntry {
                        hit: false,
                        verdict: Some(verdict),
                        thumb_path: thumb_path.clone(),
                        mtime_ms,
                        expires_at: Instant::now(),
                    },
                    ttl,
                );
                return String::new();
            }
        }
        let exists = tokio::fs::metadata(crate::paths::io_path(Path::new(&thumb_path)))
            .await
            .map(|meta| meta.is_file())
            .unwrap_or(false);
        {
            let mut state = self.lock_state();
            self.put_hit_cache(
                &mut state,
                &key,
                HitEntry {
                    hit: exists,
                    verdict: None,
                    thumb_path: thumb_path.clone(),
                    mtime_ms,
                    expires_at: Instant::now(),
                },
                Duration::from_millis(THUMB_HIT_TTL_MS),
            );
            if !exists {
                state.deferred.insert(
                    thumb_path.clone(),
                    DeferredJob {
                        abs_cover: abs_cover.to_string(),
                        mtime_ms,
                    },
                );
            }
        }
        if exists {
            thumb_path
        } else {
            String::new()
        }
    }

    /// 清空延迟队列、命中缓存与负缓存（切换模型库根时调用）。
    pub fn clear_deferred_jobs(&self) {
        let mut state = self.lock_state();
        state.deferred.clear();
        state.hits.clear();
        state.hit_order.clear();
        state.negatives.clear();
        state.neg_order.clear();
    }

    /// 读取缩略图目录文件名快照（不存在/失败返回 None）。
    pub async fn read_dir_snapshot(&self, root: Option<&Path>) -> Option<HashSet<String>> {
        let root = root?;
        let dir = library_subdir(root, THUMBS_DIR);
        match tokio::fs::read_dir(crate::paths::io_path(&dir)).await {
            Ok(mut entries) => {
                let mut names = HashSet::new();
                while let Ok(Some(entry)) = entries.next_entry().await {
                    names.insert(entry.file_name().to_string_lossy().into_owned());
                }
                Some(names)
            }
            Err(err) => {
                if err.kind() != std::io::ErrorKind::NotFound {
                    eprintln!("[ModelVault] 缩略图目录枚举失败（回退逐个探测）: {err}");
                }
                None
            }
        }
    }

    /// 处理后台延迟生成队列（固定并发 worker，完成即回调/返回）。
    pub async fn drain_deferred_thumbs(
        &self,
        root: Option<&Path>,
        concurrency: usize,
    ) -> Vec<GeneratedThumb> {
        let Some(root) = root else {
            return Vec::new();
        };
        let jobs: Vec<DeferredJob> = {
            let mut state = self.lock_state();
            let jobs = state.deferred.values().cloned().collect();
            state.deferred.clear();
            jobs
        };
        if jobs.is_empty() {
            return Vec::new();
        }
        let root_owned = root.to_path_buf();
        let thumbs_dir = library_subdir(&root_owned, THUMBS_DIR);
        let semaphore = Arc::new(Semaphore::new(concurrency.max(1)));
        let mut set: JoinSet<Option<GeneratedThumb>> = JoinSet::new();
        for job in jobs {
            let Ok(permit) = semaphore.clone().acquire_owned().await else {
                break;
            };
            let service = self.clone();
            let root_for_job = root_owned.clone();
            let thumbs_dir_for_job = thumbs_dir.clone();
            set.spawn(async move {
                let _permit = permit;
                let thumb_path = thumbs_dir_for_job
                    .join(thumb_file_name(&job.abs_cover, job.mtime_ms))
                    .to_string_lossy()
                    .into_owned();
                match service
                    .generate_thumb(&root_for_job, &job.abs_cover, &thumb_path, job.mtime_ms)
                    .await
                {
                    Ok(ThumbOutcome::Ok { thumb_path }) => Some(GeneratedThumb {
                        abs_cover: job.abs_cover,
                        thumb_path,
                    }),
                    Ok(ThumbOutcome::Verdict(verdict)) => {
                        service.record_verdict(&job.abs_cover, &thumb_path, verdict, job.mtime_ms);
                        None
                    }
                    Ok(ThumbOutcome::Offline) => None,
                    Err(err) => {
                        eprintln!("[ModelVault] 后台缩略图生成失败（回退原图）: {err}");
                        None
                    }
                }
            });
        }
        let mut generated = Vec::new();
        while let Some(result) = set.join_next().await {
            if let Ok(Some(item)) = result {
                generated.push(item);
            }
        }
        generated
    }

    fn record_verdict(
        &self,
        abs_cover: &str,
        thumb_path: &str,
        verdict: ThumbVerdict,
        mtime_ms: f64,
    ) {
        let key = abs_cover.to_lowercase();
        let fail_ttl = self.fail_ttl();
        let mut state = self.lock_state();
        self.record_negative(&mut state, &key, verdict, mtime_ms);
        let ttl = if verdict == ThumbVerdict::Failed {
            Duration::from_millis(THUMB_HIT_TTL_MS).min(fail_ttl)
        } else {
            Duration::from_millis(THUMB_HIT_TTL_MS)
        };
        self.put_hit_cache(
            &mut state,
            &key,
            HitEntry {
                hit: false,
                verdict: Some(verdict),
                thumb_path: thumb_path.to_string(),
                mtime_ms,
                expires_at: Instant::now(),
            },
            ttl,
        );
    }

    async fn generate_thumb(
        &self,
        root: &Path,
        abs_cover: &str,
        thumb_path: &str,
        mtime_ms: f64,
    ) -> Result<ThumbOutcome, String> {
        let cover_path = PathBuf::from(abs_cover);
        let metadata = tokio::fs::metadata(crate::paths::io_path(&cover_path))
            .await
            .map_err(|err| format!("读取源图属性失败: {err}"))?;
        if metadata.len() > MAX_SOURCE_BYTES {
            return Ok(ThumbOutcome::Verdict(ThumbVerdict::Oversize));
        }
        let path_for_render = cover_path.clone();
        let options = RenderOptions::default();
        let rendered =
            tokio::task::spawn_blocking(move || render_thumbnail_file(&path_for_render, &options))
                .await
                .map_err(|err| format!("缩略图渲染任务失败: {err}"))?;
        let jpeg = match rendered {
            Ok(RenderResult::Small) => return Ok(ThumbOutcome::Verdict(ThumbVerdict::Small)),
            Ok(RenderResult::Jpeg(bytes)) => bytes,
            Err(_) => return Ok(ThumbOutcome::Verdict(ThumbVerdict::Failed)),
        };
        if !ensure_library_subdir(root, THUMBS_DIR) {
            return Ok(ThumbOutcome::Offline);
        }
        atomic_write_file_async(Path::new(thumb_path), &jpeg, false)
            .await
            .map_err(|err| format!("写入缩略图失败: {}", err.message))?;
        let key = abs_cover.to_lowercase();
        {
            let mut state = self.lock_state();
            self.put_hit_cache(
                &mut state,
                &key,
                HitEntry {
                    hit: true,
                    verdict: None,
                    thumb_path: thumb_path.to_string(),
                    mtime_ms,
                    expires_at: Instant::now(),
                },
                Duration::from_millis(THUMB_HIT_TTL_MS),
            );
        }
        Ok(ThumbOutcome::Ok {
            thumb_path: thumb_path.to_string(),
        })
    }

    /// 清理缩略图目录中不在保留名单内的旧文件（返回删除数量）。
    pub async fn prune_thumbs(&self, root: Option<&Path>, keep_names: &HashSet<String>) -> usize {
        let Some(root) = root else {
            return 0;
        };
        let dir = library_subdir(root, THUMBS_DIR);
        let mut entries = match tokio::fs::read_dir(crate::paths::io_path(&dir)).await {
            Ok(read_dir) => read_dir,
            Err(err) => {
                if err.kind() != std::io::ErrorKind::NotFound {
                    eprintln!("[ModelVault] 缩略图清理失败: {err}");
                }
                return 0;
            }
        };
        let mut stale = Vec::new();
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !keep_names.contains(&name) {
                stale.push(entry.path());
            }
        }
        let removed = remove_paths_bounded(stale, 16).await;
        if removed > 0 {
            eprintln!("[ModelVault] 已清理 {removed} 个失效缩略图");
        }
        removed
    }

    /// 立即删除指定源图对应的全部缩略图（按路径哈希前缀匹配）。
    pub async fn remove_thumbs_for_sources(
        &self,
        root: Option<&Path>,
        abs_covers: &[String],
    ) -> usize {
        let Some(root) = root else {
            return 0;
        };
        let list: Vec<&String> = abs_covers.iter().filter(|path| !path.is_empty()).collect();
        if list.is_empty() {
            return 0;
        }
        let prefixes: HashSet<String> = list.iter().map(|path| thumb_source_prefix(path)).collect();
        let dir = library_subdir(root, THUMBS_DIR);
        let mut entries = match tokio::fs::read_dir(crate::paths::io_path(&dir)).await {
            Ok(read_dir) => read_dir,
            Err(err) => {
                if err.kind() != std::io::ErrorKind::NotFound {
                    eprintln!("[ModelVault] 缩略图清理失败: {err}");
                }
                return 0;
            }
        };
        let mut stale = Vec::new();
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            let prefix: String = name.chars().take(16).collect();
            if prefixes.contains(&prefix) {
                stale.push(entry.path());
            }
        }
        let removed = remove_paths_bounded(stale, 16).await;
        if removed > 0 {
            eprintln!("[ModelVault] 已清理 {removed} 个移除封面对应的缩略图");
        }
        removed
    }
}

async fn remove_paths_bounded(paths: Vec<PathBuf>, concurrency: usize) -> usize {
    if paths.is_empty() {
        return 0;
    }
    let semaphore = Arc::new(Semaphore::new(concurrency.max(1)));
    let mut set: JoinSet<bool> = JoinSet::new();
    for path in paths {
        let Ok(permit) = semaphore.clone().acquire_owned().await else {
            break;
        };
        set.spawn(async move {
            let _permit = permit;
            tokio::fs::remove_file(path).await.is_ok()
        });
    }
    let mut removed = 0usize;
    while let Some(result) = set.join_next().await {
        if let Ok(true) = result {
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgb};

    fn temp_root() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn write_wide_png(path: &Path, width: u32, height: u32) {
        let image: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_fn(width, height, |x, y| {
            Rgb([(x % 255) as u8, (y % 255) as u8, 128])
        });
        image.save(path).unwrap();
    }

    #[test]
    fn thumb_file_name_matches_electron_format() {
        let name = thumb_file_name(r"D:\Models\Cover.PNG", 1_700_000_000_000.4);
        // md5("d:\models\cover.png") 前 16 位 + mtime 四舍五入
        let expected_hash: String = md5_hex(br"d:\models\cover.png").chars().take(16).collect();
        assert_eq!(name, format!("{expected_hash}-1700000000000.jpg"));
    }

    #[tokio::test]
    async fn wide_image_generates_matching_cache_and_small_is_skipped() {
        let root = temp_root();
        let cover = root.path().join("wide.png");
        write_wide_png(&cover, 1000, 500);
        let service = ThumbService::new();
        assert_eq!(
            service
                .get_thumb_path_deferred(Some(root.path()), cover.to_str().unwrap())
                .await,
            ""
        );
        let generated = service
            .drain_deferred_thumbs(Some(root.path()), THUMB_GEN_CONCURRENCY)
            .await;
        assert_eq!(generated.len(), 1);
        let thumb_path = PathBuf::from(&generated[0].thumb_path);
        assert!(thumb_path.is_file());
        assert!(thumb_path.to_string_lossy().contains(".modelvault"));
        let mtime = system_time_to_mtime_ms(std::fs::metadata(&cover).unwrap().modified().unwrap());
        assert_eq!(
            thumb_path.file_name().unwrap().to_string_lossy(),
            thumb_file_name(cover.to_str().unwrap(), mtime)
        );
        // 解码验证宽度 640 且高度按比例
        let decoded = image::open(&thumb_path).unwrap();
        assert_eq!(decoded.width(), 640);
        assert_eq!(decoded.height(), 320);

        // 缓存命中不再登记
        let second = service
            .get_thumb_path_deferred(Some(root.path()), cover.to_str().unwrap())
            .await;
        assert_eq!(second, thumb_path.to_string_lossy());
        assert!(service
            .drain_deferred_thumbs(Some(root.path()), THUMB_GEN_CONCURRENCY)
            .await
            .is_empty());
    }

    #[tokio::test]
    async fn small_image_is_negatively_cached_and_not_generated() {
        let root = temp_root();
        let cover = root.path().join("small.png");
        write_wide_png(&cover, 400, 300);
        let service = ThumbService::new();
        assert_eq!(
            service
                .get_thumb_path_deferred(Some(root.path()), cover.to_str().unwrap())
                .await,
            ""
        );
        assert!(service
            .drain_deferred_thumbs(Some(root.path()), 2)
            .await
            .is_empty());
        assert!(!root.path().join(".modelvault").join("thumbs").exists());
        // 负缓存：再次请求不登记、不生成
        assert_eq!(
            service
                .get_thumb_path_deferred(Some(root.path()), cover.to_str().unwrap())
                .await,
            ""
        );
        assert!(service
            .drain_deferred_thumbs(Some(root.path()), 2)
            .await
            .is_empty());
    }

    #[tokio::test]
    async fn broken_image_records_failed_verdict_and_ttl_recovers() {
        let root = temp_root();
        let cover = root.path().join("broken.png");
        std::fs::write(&cover, b"not image").unwrap();
        let service = ThumbService::new();
        service.set_fail_ttl_ms(Some(50));
        service
            .get_thumb_path_deferred(Some(root.path()), cover.to_str().unwrap())
            .await;
        assert!(service
            .drain_deferred_thumbs(Some(root.path()), 2)
            .await
            .is_empty());
        // 静默期内不再登记
        assert_eq!(
            service
                .get_thumb_path_deferred(Some(root.path()), cover.to_str().unwrap())
                .await,
            ""
        );
        assert!(service
            .drain_deferred_thumbs(Some(root.path()), 2)
            .await
            .is_empty());
        tokio::time::sleep(Duration::from_millis(80)).await;
        service
            .get_thumb_path_deferred(Some(root.path()), cover.to_str().unwrap())
            .await;
        // 静默期到期后会重新尝试渲染（损坏图仍失败，不产生缩略图）
        assert!(service
            .drain_deferred_thumbs(Some(root.path()), 2)
            .await
            .is_empty());
    }

    #[tokio::test]
    async fn offline_root_is_not_recreated_and_not_negatively_cached() {
        let dir = temp_root();
        let root = dir.path().join("offline");
        let cover = dir.path().join("cover.png");
        write_wide_png(&cover, 1000, 500);
        let service = ThumbService::new();
        let path = service
            .get_thumb_path_deferred(Some(&root), cover.to_str().unwrap())
            .await;
        assert_eq!(path, "");
        assert!(service
            .drain_deferred_thumbs(Some(&root), 2)
            .await
            .is_empty());
        assert!(!root.exists());
    }

    #[tokio::test]
    async fn prune_and_remove_by_source_prefix() {
        let root = temp_root();
        let thumbs = root.path().join(".modelvault").join("thumbs");
        std::fs::create_dir_all(&thumbs).unwrap();
        let cover_a = r"D:\m\a.png";
        let prefix_a = thumb_source_prefix(cover_a);
        let keep = "keep-other.jpg";
        std::fs::write(thumbs.join(format!("{prefix_a}-1.jpg")), b"x").unwrap();
        std::fs::write(thumbs.join(keep), b"y").unwrap();
        let service = ThumbService::new();
        let snapshot = service.read_dir_snapshot(Some(root.path())).await.unwrap();
        assert_eq!(snapshot.len(), 2);

        let removed = service
            .remove_thumbs_for_sources(Some(root.path()), &[cover_a.to_string()])
            .await;
        assert_eq!(removed, 1);
        assert!(thumbs.join(keep).exists());

        let mut keep_names = HashSet::new();
        keep_names.insert("other.jpg".to_string());
        assert_eq!(
            service.prune_thumbs(Some(root.path()), &keep_names).await,
            1
        );
        assert!(!thumbs.join(keep).exists());
    }
}
