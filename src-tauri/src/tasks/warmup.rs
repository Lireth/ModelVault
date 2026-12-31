//! 后台哈希预热运行时：优先级队列、两阶段快筛、失败退避与磁盘画像。
//!
//! 公开入口：`spawn_hash_warmup*` / `request_priority_warmup` / `WarmupRuntime`。

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use tokio::sync::Notify;

use modelvault_core::media::hash::sha256_file_hex;
use modelvault_core::paths::io_path;

use crate::state::AppState;

use super::now_ms;

/// 失败负缓存基础静默期（对齐旧 `HASH_FAIL_RETRY_BASE_MS`）。
pub const HASH_FAIL_RETRY_BASE_MS: u64 = 5 * 60 * 1000;
const HASH_FAIL_RETRY_MAX_MS: u64 = 24 * 60 * 60 * 1000;
const HASH_FAIL_BACKOFF_FACTOR: u64 = 4;
const HASH_FAIL_MAX_ENTRIES: usize = 10_000;
/// 普通后台入队延迟（避开扫描/缩略图 I/O 高峰）。
const WARMUP_DELAY_MS: u64 = 3_000;
const WARMUP_SCAN_PAUSE_POLL_MS: u64 = 500;
/// 快指纹采样大小（头尾各 1MB，对齐旧 quick-fingerprint.js）。
const QUICK_SAMPLE_BYTES: u64 = 1024 * 1024;
const DISK_PROBE_CHUNK_BYTES: u64 = 64 * 1024;
const DISK_PROBE_MIN_FILE_BYTES: u64 = 16 * 1024 * 1024;
const SSD_FAST_MEDIAN_MS: f64 = 2.0;
const SSD_SLOW_MEDIAN_MS: f64 = 8.0;

#[derive(Debug, Clone)]
struct WarmupTask {
    id: String,
    force: bool,
    mode: String,
}

#[derive(Debug, Clone)]
struct HashFailure {
    mtime_ms: f64,
    retry_at_ms: u64,
    attempts: u32,
}

#[derive(Debug, Clone)]
struct GroupSweep {
    members: Vec<String>,
    fps: HashMap<String, Option<String>>,
    buckets: HashMap<String, Vec<String>>,
}

#[derive(Default)]
struct WarmupInner {
    queue: VecDeque<WarmupTask>,
    queued: HashSet<String>,
    inflight: HashSet<String>,
    failures: HashMap<String, HashFailure>,
    known_info: HashMap<String, (u64, f64)>,
    size_index: HashMap<u64, HashSet<String>>,
    group_sweeps: HashMap<u64, GroupSweep>,
    disk_profiles: HashMap<String, usize>,
    draining: bool,
    concurrency: i64,
    done: usize,
}

/// 后台哈希预热运行时。
pub struct WarmupRuntime {
    inner: Mutex<WarmupInner>,
    wake: Arc<Notify>,
}

impl Default for WarmupRuntime {
    fn default() -> Self {
        Self {
            inner: Mutex::new(WarmupInner::default()),
            wake: Arc::new(Notify::new()),
        }
    }
}

impl WarmupRuntime {
    /// 切库/换根时作废旧根派生态：清空队列、体积索引、快筛缓存与失败负缓存
    /// （在途任务完成后写入元数据时会被当前根校验拒绝，不会污染新库）。
    pub fn clear_for_library_switch(&self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.queue.clear();
        inner.queued.clear();
        inner.failures.clear();
        inner.known_info.clear();
        inner.size_index.clear();
        inner.group_sweeps.clear();
        inner.done = 0;
    }
}

fn mtime_ms_of(meta: &std::fs::Metadata) -> f64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

fn normalize_warmup_mode(mode: &str) -> &'static str {
    match mode {
        "candidates" => "candidates",
        "off" => "off",
        _ => "full",
    }
}

fn hash_cache_valid(meta: Option<&Value>, mtime_ms: f64) -> bool {
    let Some(meta) = meta else {
        return false;
    };
    let hash = meta.get("hash").and_then(|v| v.as_str()).unwrap_or("");
    if hash.is_empty() || mtime_ms <= 0.0 {
        return false;
    }
    let hash_mtime = meta
        .get("hashMtime")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    (hash_mtime - mtime_ms).abs() < 0.001
}

fn warmup_backoff_ms(attempts: u32) -> u64 {
    let mut delay = HASH_FAIL_RETRY_BASE_MS;
    for _ in 1..attempts.max(1) {
        delay = delay.saturating_mul(HASH_FAIL_BACKOFF_FACTOR);
        if delay >= HASH_FAIL_RETRY_MAX_MS {
            return HASH_FAIL_RETRY_MAX_MS;
        }
    }
    delay.min(HASH_FAIL_RETRY_MAX_MS)
}

fn is_hash_fail_suppressed(
    inner: &mut WarmupInner,
    id: &str,
    mtime_ms: Option<f64>,
    now_ms: u64,
) -> bool {
    let Some(record) = inner.failures.get(id).cloned() else {
        return false;
    };
    if let Some(current) = mtime_ms {
        if record.mtime_ms > 0.0 && (record.mtime_ms - current).abs() >= 0.001 {
            inner.failures.remove(id);
            return false;
        }
    }
    now_ms < record.retry_at_ms
}

fn record_hash_failure(inner: &mut WarmupInner, id: &str, mtime_ms: Option<f64>, error: &str) {
    let mtime = mtime_ms.filter(|value| *value > 0.0).unwrap_or(0.0);
    let prev = inner.failures.get(id).cloned();
    let same_version = prev
        .as_ref()
        .map(|record| (record.mtime_ms - mtime).abs() < 0.001)
        .unwrap_or(false);
    let attempts = if same_version {
        prev.as_ref().map(|record| record.attempts + 1).unwrap_or(1)
    } else {
        1
    };
    let backoff = warmup_backoff_ms(attempts);
    if inner.failures.len() >= HASH_FAIL_MAX_ENTRIES && prev.is_none() {
        if let Some(oldest) = inner.failures.keys().next().cloned() {
            inner.failures.remove(&oldest);
        }
    }
    inner.failures.insert(
        id.to_string(),
        HashFailure {
            mtime_ms: mtime,
            retry_at_ms: now_ms() + backoff,
            attempts,
        },
    );
    eprintln!(
        "[ModelVault] 后台哈希预热失败，已记入负缓存（第 {attempts} 次，{}s 内批量预热跳过）: {id} {error}",
        backoff / 1000
    );
}

fn remember_info(inner: &mut WarmupInner, id: &str, size: u64, mtime_ms: f64) {
    let prev = inner.known_info.get(id).copied();
    let next_size = if size > 0 {
        size
    } else {
        prev.map(|(value, _)| value).unwrap_or(0)
    };
    let next_mtime = if mtime_ms > 0.0 {
        mtime_ms
    } else {
        prev.map(|(_, value)| value).unwrap_or(0.0)
    };
    match prev {
        Some((old_size, _)) => {
            if old_size != next_size {
                if old_size > 0 {
                    let mut remove_key = false;
                    if let Some(set) = inner.size_index.get_mut(&old_size) {
                        set.remove(id);
                        remove_key = set.is_empty();
                    }
                    if remove_key {
                        inner.size_index.remove(&old_size);
                    }
                    inner.group_sweeps.remove(&old_size);
                }
                inner.group_sweeps.remove(&next_size);
            }
            inner
                .known_info
                .insert(id.to_string(), (next_size, next_mtime));
            if next_size > 0 {
                inner
                    .size_index
                    .entry(next_size)
                    .or_default()
                    .insert(id.to_string());
            }
        }
        None => {
            inner
                .known_info
                .insert(id.to_string(), (next_size, next_mtime));
            if next_size > 0 {
                inner
                    .size_index
                    .entry(next_size)
                    .or_default()
                    .insert(id.to_string());
                inner.group_sweeps.remove(&next_size);
            }
        }
    }
}

fn hex_digest(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// 文件快指纹：头尾各 1MB 的 SHA256（小文件退化为整读一次）。
async fn compute_quick_fingerprint(path: &str, size: u64) -> std::io::Result<String> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let mut file = tokio::fs::File::open(io_path(Path::new(path))).await?;
    let file_size = if size > 0 {
        size
    } else {
        file.metadata().await?.len()
    };
    let head_len = QUICK_SAMPLE_BYTES.min(file_size);
    let tail_start = file_size.saturating_sub(QUICK_SAMPLE_BYTES).max(head_len);
    let tail_len = file_size - tail_start;
    let mut hasher = Sha256::new();
    if head_len > 0 {
        let mut buffer = vec![0u8; head_len as usize];
        file.read_exact(&mut buffer).await?;
        hasher.update(&buffer);
    }
    if tail_len > 0 {
        file.seek(std::io::SeekFrom::Start(tail_start)).await?;
        let mut buffer = vec![0u8; tail_len as usize];
        file.read_exact(&mut buffer).await?;
        hasher.update(&buffer);
    }
    Ok(hex_digest(&hasher.finalize()))
}

fn drive_key(id: &str) -> String {
    let path = Path::new(id);
    #[cfg(windows)]
    {
        if let Some(first) = path.components().next() {
            return first.as_os_str().to_string_lossy().to_lowercase();
        }
    }
    path.parent()
        .map(|parent| parent.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

fn classify_random_read_latency(median_ms: f64) -> usize {
    if !median_ms.is_finite() || median_ms < 0.0 {
        return 1;
    }
    if median_ms < SSD_FAST_MEDIAN_MS {
        4
    } else if median_ms < SSD_SLOW_MEDIAN_MS {
        2
    } else {
        1
    }
}

async fn probe_disk_concurrency(path: &str, size: u64) -> usize {
    if size < DISK_PROBE_MIN_FILE_BYTES || size <= DISK_PROBE_CHUNK_BYTES {
        return 1;
    }
    let path_owned = path.to_string();
    let probe = tokio::time::timeout(
        Duration::from_millis(5000),
        tokio::task::spawn_blocking(move || -> Option<f64> {
            use std::io::{Read, Seek, SeekFrom};
            let mut file = std::fs::File::open(io_path(Path::new(&path_owned))).ok()?;
            let max_offset = size - DISK_PROBE_CHUNK_BYTES;
            let mut buffer = vec![0u8; DISK_PROBE_CHUNK_BYTES as usize];
            let ratios = [0.02_f64, 0.25, 0.5, 0.75, 0.98];
            let mut samples: Vec<f64> = Vec::with_capacity(ratios.len());
            for (index, ratio) in ratios.iter().enumerate() {
                let jitter =
                    ((index as u64 * 7919 + now_ms()) % DISK_PROBE_CHUNK_BYTES).min(max_offset);
                let offset = ((ratio * max_offset as f64) as u64 + jitter).min(max_offset);
                file.seek(SeekFrom::Start(offset)).ok()?;
                let started = Instant::now();
                let read = file.read(&mut buffer).ok()?;
                if read == 0 {
                    return None;
                }
                samples.push(started.elapsed().as_secs_f64() * 1000.0);
            }
            samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            samples.get(samples.len() / 2).copied()
        }),
    )
    .await;
    match probe {
        Ok(Ok(Some(median))) => classify_random_read_latency(median),
        _ => 1,
    }
}

async fn load_meta_value(app: &AppHandle, id: &str) -> Value {
    let state = app.state::<AppState>();
    let meta = state.meta.lock().await;
    meta.get_model_meta(id).unwrap_or_else(|| json!({}))
}

/// 快指纹缓存（mtime 键控）；返回 `(指纹, 是否写回了新的缓存字段)`。
async fn ensure_quick_fingerprint(
    app: &AppHandle,
    id: &str,
    size: u64,
    mtime_ms: f64,
) -> Option<(String, bool)> {
    let current = load_meta_value(app, id).await;
    if let Some(fp) = current
        .get("quickHash")
        .and_then(|v| v.as_str())
        .filter(|value| !value.is_empty())
    {
        let fp_mtime = current
            .get("quickHashMtime")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        if mtime_ms > 0.0 && (fp_mtime - mtime_ms).abs() < 0.001 {
            return Some((fp.to_string(), false));
        }
    }
    let fp = compute_quick_fingerprint(id, size).await.ok()?;
    let state = app.state::<AppState>();
    let mut meta = state.meta.lock().await;
    let mut latest = meta
        .get_model_meta(id)
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    latest.insert("quickHash".into(), json!(fp));
    latest.insert("quickHashMtime".into(), json!(mtime_ms));
    meta.set_model_meta(id, &Value::Object(latest));
    Some((fp, true))
}

fn same_member_set(a: &[String], b: &[String]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let members: HashSet<&String> = a.iter().collect();
    b.iter().all(|item| members.contains(item))
}

/// 同尺寸组的快指纹分组（按组成员集合缓存；成员变化自动重建）。
async fn ensure_group_sweep(
    app: &AppHandle,
    size: u64,
    members: Vec<String>,
) -> Option<GroupSweep> {
    {
        let state = app.state::<AppState>();
        let inner = state
            .warmup
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(cached) = inner.group_sweeps.get(&size) {
            if same_member_set(&cached.members, &members) {
                return Some(cached.clone());
            }
        }
    }
    let mut sorted = members;
    sorted.sort();
    let mut fps: HashMap<String, Option<String>> = HashMap::new();
    let mut buckets: HashMap<String, Vec<String>> = HashMap::new();
    let mut any_changed = false;
    for member in &sorted {
        let Ok(stat) = tokio::fs::metadata(io_path(Path::new(member))).await else {
            fps.insert(member.clone(), None);
            continue;
        };
        if !stat.is_file() {
            fps.insert(member.clone(), None);
            continue;
        }
        let sz = stat.len();
        let mtime = mtime_ms_of(&stat);
        {
            let state = app.state::<AppState>();
            let mut inner = state
                .warmup
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            remember_info(&mut inner, member, sz, mtime);
        }
        match ensure_quick_fingerprint(app, member, sz, mtime).await {
            Some((value, changed)) => {
                if changed {
                    any_changed = true;
                }
                buckets
                    .entry(value.clone())
                    .or_default()
                    .push(member.clone());
                fps.insert(member.clone(), Some(value));
            }
            None => {
                fps.insert(member.clone(), None);
            }
        }
    }
    if any_changed {
        let state = app.state::<AppState>();
        let mut meta = state.meta.lock().await;
        meta.save_delta_now().await;
    }
    let sweep = GroupSweep {
        members: sorted,
        fps,
        buckets,
    };
    {
        let state = app.state::<AppState>();
        let mut inner = state
            .warmup
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.group_sweeps.insert(size, sweep.clone());
    }
    Some(sweep)
}

enum WarmupOutcome {
    Completed {
        id: String,
        hash: String,
    },
    Failed {
        id: String,
        mtime_ms: Option<f64>,
        error: String,
    },
    Skipped {
        id: String,
    },
}

/// 执行单个预热任务：stat → 候选两阶段筛选（快指纹）→ 缓存/负缓存复核 →
/// 全量 SHA256 → 版本竞态复核 → 写回元数据。
async fn execute_warmup_task(app: &AppHandle, task: &WarmupTask) -> WarmupOutcome {
    let id = task.id.clone();
    let stat = match tokio::fs::metadata(io_path(Path::new(&id))).await {
        Ok(meta) if meta.is_file() => meta,
        _ => return WarmupOutcome::Skipped { id },
    };
    let size = stat.len();
    let mtime_ms = mtime_ms_of(&stat);
    {
        let state = app.state::<AppState>();
        let mut inner = state
            .warmup
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        remember_info(&mut inner, &id, size, mtime_ms);
    }
    // 缓存有效直接跳过（含按需任务）：既避免重复读盘，也阻止重复副本组
    // 在进程内互相补入队形成循环。
    let current_meta = load_meta_value(app, &id).await;
    if hash_cache_valid(Some(&current_meta), mtime_ms) {
        return WarmupOutcome::Skipped { id };
    }
    if !task.force {
        if task.mode == "off" {
            return WarmupOutcome::Skipped { id };
        }
        if task.mode == "candidates" {
            let members = {
                let state = app.state::<AppState>();
                let inner = state
                    .warmup
                    .inner
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                inner
                    .size_index
                    .get(&size)
                    .map(|set| set.iter().cloned().collect::<Vec<String>>())
                    .unwrap_or_default()
            };
            if members.len() < 2 {
                return WarmupOutcome::Skipped { id };
            }
            let Some(sweep) = ensure_group_sweep(app, size, members).await else {
                return WarmupOutcome::Skipped { id };
            };
            if let Some(Some(fp)) = sweep.fps.get(&id) {
                let bucket = sweep.buckets.get(fp).cloned().unwrap_or_default();
                if bucket.len() < 2 {
                    return WarmupOutcome::Skipped { id };
                }
                let pending_peers: Vec<String> = {
                    let state = app.state::<AppState>();
                    let inner = state
                        .warmup
                        .inner
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    bucket
                        .into_iter()
                        .filter(|peer| {
                            *peer != id
                                && !inner.queued.contains(peer)
                                && !inner.inflight.contains(peer)
                        })
                        .collect()
                };
                // 同伴已有有效全量哈希缓存则不再补入队（防重复副本组循环）
                let mut eligible: Vec<String> = Vec::new();
                for peer in pending_peers {
                    let peer_mtime = {
                        let state = app.state::<AppState>();
                        let inner = state
                            .warmup
                            .inner
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        inner
                            .known_info
                            .get(&peer)
                            .map(|(_, mtime)| *mtime)
                            .unwrap_or(0.0)
                    };
                    let peer_meta = load_meta_value(app, &peer).await;
                    if hash_cache_valid(Some(&peer_meta), peer_mtime) {
                        continue;
                    }
                    eligible.push(peer);
                }
                if !eligible.is_empty() {
                    let now = now_ms();
                    let state = app.state::<AppState>();
                    let mut inner = state
                        .warmup
                        .inner
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    for peer in eligible {
                        if inner.queued.contains(&peer) || inner.inflight.contains(&peer) {
                            continue;
                        }
                        let peer_mtime = inner
                            .known_info
                            .get(&peer)
                            .map(|(_, mtime)| *mtime)
                            .filter(|value| *value > 0.0);
                        if is_hash_fail_suppressed(&mut inner, &peer, peer_mtime, now) {
                            continue;
                        }
                        inner.queued.insert(peer.clone());
                        inner.queue.push_back(WarmupTask {
                            id: peer,
                            force: false,
                            mode: "candidates".to_string(),
                        });
                    }
                }
            }
        }
    }
    if !task.force {
        let suppressed = {
            let state = app.state::<AppState>();
            let mut inner = state
                .warmup
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            is_hash_fail_suppressed(
                &mut inner,
                &id,
                if mtime_ms > 0.0 { Some(mtime_ms) } else { None },
                now_ms(),
            )
        };
        if suppressed {
            return WarmupOutcome::Skipped { id };
        }
    }
    let hash = match sha256_file_hex(Path::new(&id)).await {
        Ok(hash) => hash,
        Err(err) => {
            return WarmupOutcome::Failed {
                id,
                mtime_ms: Some(mtime_ms),
                error: err.to_string(),
            }
        }
    };
    // 版本竞态防护：计算期间文件被覆盖/删除则丢弃本次结果
    let after = match tokio::fs::metadata(io_path(Path::new(&id))).await {
        Ok(meta) if meta.is_file() => meta,
        _ => return WarmupOutcome::Skipped { id },
    };
    let after_mtime = mtime_ms_of(&after);
    if mtime_ms > 0.0 && (after_mtime - mtime_ms).abs() >= 0.001 {
        return WarmupOutcome::Skipped { id };
    }
    {
        let state = app.state::<AppState>();
        let mut meta = state.meta.lock().await;
        let mut latest = meta
            .get_model_meta(&id)
            .and_then(|value| value.as_object().cloned())
            .unwrap_or_default();
        latest.insert("hash".into(), json!(hash));
        latest.insert("hashMtime".into(), json!(mtime_ms));
        if meta.set_model_meta(&id, &Value::Object(latest)).is_none() {
            return WarmupOutcome::Skipped { id };
        }
        meta.save_delta_now().await;
    }
    {
        let state = app.state::<AppState>();
        let mut inner = state
            .warmup
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.failures.remove(&id);
    }
    WarmupOutcome::Completed { id, hash }
}

async fn handle_warmup_outcome(app: &AppHandle, outcome: WarmupOutcome) {
    let state = app.state::<AppState>();
    match outcome {
        WarmupOutcome::Completed { id, hash } => {
            let (done, remaining) = {
                let mut inner = state
                    .warmup
                    .inner
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                inner.inflight.remove(&id);
                inner.done += 1;
                (inner.done, inner.queue.len() + inner.inflight.len())
            };
            let _ = crate::events::emit_to_main(
                app,
                "models:warmupProgress",
                json!({
                    "active": false,
                    "id": id,
                    "percent": 0,
                    "hashedBytes": 0,
                    "totalBytes": 0,
                    "done": done,
                    "remaining": remaining,
                    "hash": hash,
                    "completions": [{"id": id, "hash": hash}],
                }),
            );
            println!("[ModelVault] 后台哈希预热完成: {id}");
        }
        WarmupOutcome::Failed {
            id,
            mtime_ms,
            error,
        } => {
            let mut inner = state
                .warmup
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.inflight.remove(&id);
            record_hash_failure(&mut inner, &id, mtime_ms, &error);
        }
        WarmupOutcome::Skipped { id } => {
            let mut inner = state
                .warmup
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.inflight.remove(&id);
        }
    }
}

async fn spawn_warmup_lane(
    app: &AppHandle,
    set: &mut tokio::task::JoinSet<(WarmupTask, WarmupOutcome)>,
) -> bool {
    let task = {
        let state = app.state::<AppState>();
        let mut inner = state
            .warmup
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut found = None;
        while let Some(task) = inner.queue.pop_front() {
            inner.queued.remove(&task.id);
            if inner.inflight.contains(&task.id) {
                continue;
            }
            inner.inflight.insert(task.id.clone());
            found = Some(task);
            break;
        }
        found
    };
    let Some(task) = task else {
        return false;
    };
    let app_clone = app.clone();
    set.spawn(async move {
        let outcome = execute_warmup_task(&app_clone, &task).await;
        (task, outcome)
    });
    true
}

async fn resolve_warmup_limit(app: &AppHandle) -> usize {
    let (concurrency, head, head_size, cached_profile) = {
        let state = app.state::<AppState>();
        let inner = state
            .warmup
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let head = inner.queue.front().cloned();
        let head_size = head
            .as_ref()
            .and_then(|task| inner.known_info.get(&task.id).map(|(size, _)| *size))
            .unwrap_or(0);
        let cached_profile = head
            .as_ref()
            .and_then(|task| inner.disk_profiles.get(&drive_key(&task.id)).copied());
        (inner.concurrency, head, head_size, cached_profile)
    };
    if concurrency > 0 {
        return concurrency.clamp(1, 4) as usize;
    }
    let Some(head) = head else {
        return 1;
    };
    if let Some(profile) = cached_profile {
        return profile.clamp(1, 4);
    }
    let mut probe_size = head_size;
    if probe_size == 0 {
        if let Ok(stat) = tokio::fs::metadata(io_path(Path::new(&head.id))).await {
            probe_size = stat.len();
        }
    }
    if probe_size < DISK_PROBE_MIN_FILE_BYTES {
        return 1;
    }
    let key = drive_key(&head.id);
    let probed = probe_disk_concurrency(&head.id, probe_size)
        .await
        .clamp(1, 4);
    {
        let state = app.state::<AppState>();
        let mut inner = state
            .warmup
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.disk_profiles.insert(key, probed);
    }
    probed
}

fn ensure_warmup_drain(app: &AppHandle) {
    let started = {
        let state = app.state::<AppState>();
        let mut inner = state
            .warmup
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.draining || inner.queue.is_empty() {
            false
        } else {
            inner.draining = true;
            inner.done = 0;
            true
        }
    };
    if started {
        let app_clone = app.clone();
        tauri::async_runtime::spawn(async move {
            warmup_drain_loop(app_clone).await;
        });
    }
}

async fn warmup_drain_loop(app: AppHandle) {
    let wake = app.state::<AppState>().warmup.wake.clone();
    let mut first_round = true;
    loop {
        let (has_queue, has_force) = {
            let state = app.state::<AppState>();
            let inner = state
                .warmup
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (
                !inner.queue.is_empty(),
                inner.queue.iter().any(|task| task.force),
            )
        };
        if !has_queue {
            break;
        }
        if first_round && !has_force {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(WARMUP_DELAY_MS)) => {}
                _ = wake.notified() => { continue; }
            }
        }
        first_round = false;
        let busy_scan = matches!(
            app.state::<AppState>().maintenance.current_kind(),
            Some("scan") | Some("partial-scan")
        );
        if busy_scan {
            tokio::time::sleep(Duration::from_millis(WARMUP_SCAN_PAUSE_POLL_MS)).await;
            continue;
        }
        let limit = resolve_warmup_limit(&app).await.max(1);
        let mut set: tokio::task::JoinSet<(WarmupTask, WarmupOutcome)> =
            tokio::task::JoinSet::new();
        while set.len() < limit {
            if !spawn_warmup_lane(&app, &mut set).await {
                break;
            }
        }
        if set.is_empty() {
            continue;
        }
        while let Some(joined) = set.join_next().await {
            if let Ok((_task, outcome)) = joined {
                handle_warmup_outcome(&app, outcome).await;
            }
            let busy_scan = matches!(
                app.state::<AppState>().maintenance.current_kind(),
                Some("scan") | Some("partial-scan")
            );
            if !busy_scan {
                while set.len() < limit {
                    if !spawn_warmup_lane(&app, &mut set).await {
                        break;
                    }
                }
            }
        }
    }
    let restart = {
        let state = app.state::<AppState>();
        let mut inner = state
            .warmup
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.draining = false;
        inner.done = 0;
        !inner.queue.is_empty()
    };
    if restart {
        ensure_warmup_drain(&app);
    }
}

/// 请求后台哈希预热（去重入队；支持全量快照/局部快照/按需优先任务）。
async fn request_hash_warmup(
    app: &AppHandle,
    models: Vec<Value>,
    mode: &str,
    concurrency: Option<i64>,
    full_snapshot: bool,
    priority: bool,
) {
    if models.is_empty() && !full_snapshot {
        return;
    }
    let mode = if priority {
        "full"
    } else {
        normalize_warmup_mode(mode)
    };
    let mut entries: Vec<(String, f64, u64, bool)> = Vec::new();
    {
        let state = app.state::<AppState>();
        let meta = state.meta.lock().await;
        for model in &models {
            let Some(id) = model
                .get("id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let mtime = model.get("mtimeMs").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let size = model.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
            let cached = hash_cache_valid(meta.get_model_meta(id).as_ref(), mtime);
            entries.push((id.to_string(), mtime, size, cached));
        }
    }
    let now = now_ms();
    let added;
    let mut removed_any = false;
    let mut wake_needed = false;
    {
        let state = app.state::<AppState>();
        let mut inner = state
            .warmup
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(value) = concurrency {
            inner.concurrency = if value <= 0 { 0 } else { value.clamp(1, 4) };
        }
        if full_snapshot {
            let before = inner.queue.len();
            inner.queue.retain(|task| task.force);
            inner.queued = inner.queue.iter().map(|task| task.id.clone()).collect();
            removed_any = before != inner.queue.len();
            inner.known_info.clear();
            inner.size_index.clear();
            inner.group_sweeps.clear();
        }
        // 先登记全部模型体积/时间，确保 candidates 的同尺寸组统计完整
        for (id, mtime, size, _) in &entries {
            if *size > 0 || *mtime > 0.0 {
                remember_info(&mut inner, id, *size, *mtime);
            }
        }
        let mut added_count = 0usize;
        for (id, mtime, size, cached) in &entries {
            if *cached && !priority {
                continue;
            }
            if priority {
                // 已在队任务升级为 force 并移至队首；在途任务不重复入队
                if inner.queued.contains(id) {
                    if let Some(pos) = inner.queue.iter().position(|task| &task.id == id) {
                        if let Some(mut task) = inner.queue.remove(pos) {
                            task.force = true;
                            task.mode = "full".to_string();
                            inner.queue.push_front(task);
                            added_count += 1;
                        }
                    }
                    continue;
                }
                if inner.inflight.contains(id) {
                    continue;
                }
                inner.queued.insert(id.clone());
                inner.queue.push_front(WarmupTask {
                    id: id.clone(),
                    force: true,
                    mode: "full".to_string(),
                });
                added_count += 1;
                continue;
            }
            if mode == "off" {
                continue;
            }
            if inner.queued.contains(id) || inner.inflight.contains(id) {
                continue;
            }
            let suppressed = is_hash_fail_suppressed(
                &mut inner,
                id,
                if *mtime > 0.0 { Some(*mtime) } else { None },
                now,
            );
            if suppressed {
                continue;
            }
            if mode == "candidates" && *size > 0 {
                let group_len = inner.size_index.get(size).map(|set| set.len()).unwrap_or(0);
                if group_len < 2 {
                    continue;
                }
            }
            inner.queued.insert(id.clone());
            inner.queue.push_back(WarmupTask {
                id: id.clone(),
                force: false,
                mode: mode.to_string(),
            });
            added_count += 1;
        }
        // candidates 闭环：后续请求发现同尺寸新同伴时，为体积索引中此前被
        // 跳过/未入队且尚无有效哈希缓存的成员补入队（对齐旧 enqueueCollisionPeers）。
        if mode == "candidates" && !priority {
            let cache_map: HashMap<&str, bool> = entries
                .iter()
                .map(|(id, _, _, cached)| (id.as_str(), *cached))
                .collect();
            let mut touched_sizes: HashSet<u64> = HashSet::new();
            for (_, _, size, _) in &entries {
                if *size > 0 {
                    touched_sizes.insert(*size);
                }
            }
            for size in touched_sizes {
                let members: Vec<String> = match inner.size_index.get(&size) {
                    Some(set) if set.len() >= 2 => set.iter().cloned().collect(),
                    _ => continue,
                };
                for member in members {
                    if inner.queued.contains(&member) || inner.inflight.contains(&member) {
                        continue;
                    }
                    if cache_map.get(member.as_str()).copied().unwrap_or(false) {
                        continue;
                    }
                    let member_mtime = inner
                        .known_info
                        .get(&member)
                        .map(|(_, mtime)| *mtime)
                        .filter(|value| *value > 0.0);
                    if is_hash_fail_suppressed(&mut inner, &member, member_mtime, now) {
                        continue;
                    }
                    inner.queued.insert(member.clone());
                    inner.queue.push_back(WarmupTask {
                        id: member,
                        force: false,
                        mode: "candidates".to_string(),
                    });
                    added_count += 1;
                }
            }
        }
        added = added_count > 0;
        if added && priority {
            wake_needed = inner.draining;
        }
        let remaining = inner.queue.len();
        drop(inner);
        if added || (full_snapshot && removed_any) {
            let _ = crate::events::emit_to_main(
                app,
                "models:warmupProgress",
                json!({
                    "active": false,
                    "id": "",
                    "percent": 0,
                    "hashedBytes": 0,
                    "totalBytes": 0,
                    "done": 0,
                    "remaining": remaining,
                }),
            );
        }
    }
    if wake_needed {
        let state = app.state::<AppState>();
        state.warmup.wake.notify_one();
    }
    let _ = added;
    ensure_warmup_drain(app);
}

/// 启动后台哈希预热（全量快照：candidates/full/off；按设置并发计算并回写缓存）。
pub fn spawn_hash_warmup(app: AppHandle, models: Vec<Value>, mode: &str, concurrency: i64) {
    spawn_hash_warmup_range(app, models, mode, concurrency, true);
}

/// 局部扫描后的预热请求（非完整快照：不清空既有队列/体积索引）。
pub fn spawn_hash_warmup_partial(app: AppHandle, models: Vec<Value>, mode: &str, concurrency: i64) {
    spawn_hash_warmup_range(app, models, mode, concurrency, false);
}

fn spawn_hash_warmup_range(
    app: AppHandle,
    models: Vec<Value>,
    mode: &str,
    concurrency: i64,
    full_snapshot: bool,
) {
    if models.is_empty() && mode == "off" {
        return;
    }
    let mode = mode.to_string();
    tauri::async_runtime::spawn(async move {
        request_hash_warmup(&app, models, &mode, Some(concurrency), full_snapshot, false).await;
    });
}

/// 按需优先预热（详情页/识别链路，`models:warmupHash`）：插队并立即调度。
pub fn request_priority_warmup(app: AppHandle, id: String) {
    tauri::async_runtime::spawn(async move {
        request_hash_warmup(&app, vec![json!({"id": id})], "full", None, false, true).await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warmup_backoff_grows_and_caps() {
        assert_eq!(warmup_backoff_ms(1), HASH_FAIL_RETRY_BASE_MS);
        assert_eq!(warmup_backoff_ms(2), HASH_FAIL_RETRY_BASE_MS * 4);
        assert_eq!(warmup_backoff_ms(3), HASH_FAIL_RETRY_BASE_MS * 16);
        assert_eq!(warmup_backoff_ms(20), HASH_FAIL_RETRY_MAX_MS);
        let mut inner = WarmupInner::default();
        record_hash_failure(&mut inner, "a", Some(10.0), "io");
        assert_eq!(inner.failures.get("a").unwrap().attempts, 1);
        record_hash_failure(&mut inner, "a", Some(10.0), "io");
        assert_eq!(inner.failures.get("a").unwrap().attempts, 2);
        assert!(is_hash_fail_suppressed(&mut inner, "a", Some(10.0), 0));
        assert!(!is_hash_fail_suppressed(
            &mut inner,
            "a",
            Some(10.0),
            u64::MAX
        ));
        // 文件版本变化（mtime 不同）立即失效负缓存
        assert!(!is_hash_fail_suppressed(&mut inner, "a", Some(11.0), 0));
        assert!(!inner.failures.contains_key("a"));
    }

    #[test]
    fn disk_latency_classification_matches_legacy_thresholds() {
        assert_eq!(classify_random_read_latency(1.9), 4);
        assert_eq!(classify_random_read_latency(2.0), 2);
        assert_eq!(classify_random_read_latency(7.9), 2);
        assert_eq!(classify_random_read_latency(8.0), 1);
        assert_eq!(classify_random_read_latency(f64::NAN), 1);
        assert_eq!(classify_random_read_latency(-1.0), 1);
    }

    #[test]
    fn warmup_queue_priority_and_dedupe_helpers() {
        let mut inner = WarmupInner::default();
        remember_info(&mut inner, r"D:\m\a.safetensors", 100, 1.0);
        remember_info(&mut inner, r"D:\m\b.safetensors", 100, 2.0);
        assert_eq!(inner.size_index.get(&100).map(|set| set.len()), Some(2));
        // 同尺寸组三成员 => 缓存失效
        remember_info(&mut inner, r"D:\m\c.safetensors", 100, 3.0);
        assert!(inner.group_sweeps.is_empty());
        // 尺寸变化：旧组移除、新组成立
        remember_info(&mut inner, r"D:\m\a.safetensors", 200, 4.0);
        assert_eq!(inner.size_index.get(&100).map(|set| set.len()), Some(2));
        assert_eq!(inner.size_index.get(&200).map(|set| set.len()), Some(1));
        assert_eq!(
            inner.known_info.get(r"D:\m\a.safetensors").copied(),
            Some((200, 4.0))
        );
    }

    #[tokio::test]
    async fn quick_fingerprint_matches_head_tail_sha256() {
        let dir = std::env::temp_dir().join(format!(
            "modelvault-quick-fp-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let small = dir.join("small.bin");
        std::fs::write(&small, b"hello quick fingerprint").unwrap();
        let fp = compute_quick_fingerprint(&small.to_string_lossy(), 0)
            .await
            .unwrap();
        let expected = hex_digest(&Sha256::digest(b"hello quick fingerprint"));
        assert_eq!(fp, expected);
        // 大于 2MB 的文件：头 1MB + 尾 1MB（中段被跳过）
        let large = dir.join("large.bin");
        let mut bytes = vec![0u8; 2 * 1024 * 1024 + 4096];
        let total_len = bytes.len();
        bytes[0] = 1;
        bytes[total_len - 1] = 2;
        std::fs::write(&large, &bytes).unwrap();
        let fp = compute_quick_fingerprint(&large.to_string_lossy(), total_len as u64)
            .await
            .unwrap();
        let mut hasher = Sha256::new();
        hasher.update(&bytes[..1024 * 1024]);
        hasher.update(&bytes[total_len - 1024 * 1024..]);
        assert_eq!(fp, hex_digest(&hasher.finalize()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
