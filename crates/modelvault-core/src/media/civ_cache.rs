//! civimg:// 远程图片磁盘缓存（对齐旧 `src/main/services/civ-cache.js`）。
//!
//! 缓存结构保持不变，保证升级后已有缓存继续命中：
//! - 位置：`<root>/.modelvault/civcache/<sha256(url)>.<url 推断扩展名|img>`
//! - 单条目上限 32MB；总容量水位 256MB，FIFO 按 mtime 清理至 192MB；
//! - 临时文件 + rename 原子替换；库根离线不重建目录树；
//! - 全部 best-effort，失败不影响图片返回。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::hash::sha256_hex;
use super::storage::ensure_library_subdir;

pub const CACHE_DIR_NAME: &str = crate::store::CIVCACHE_DIR;
pub const MAX_CACHE_BYTES: u64 = 256 * 1024 * 1024;
pub const EVICT_TARGET_BYTES: u64 = 192 * 1024 * 1024;
pub const MAX_ENTRY_BYTES: usize = 32 * 1024 * 1024;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
static PRUNING: AtomicBool = AtomicBool::new(false);

fn next_seq() -> u64 {
    TMP_SEQ.fetch_add(1, Ordering::Relaxed) + 1
}

/// 按旧正则 `\.([a-z0-9]{2,5})(?:$|[?#])` 语义提取 URL 扩展名（小写）。
pub fn url_extension(url: &str) -> Option<String> {
    let bytes = url.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] != b'.' {
            continue;
        }
        let start = i + 1;
        let mut end = start;
        while end < bytes.len() && bytes[end].is_ascii_alphanumeric() {
            end += 1;
        }
        let len = end - start;
        if (2..=5).contains(&len)
            && (end == bytes.len() || bytes[end] == b'?' || bytes[end] == b'#')
        {
            return Some(url[start..end].to_ascii_lowercase());
        }
    }
    None
}

/// 缓存文件名：URL SHA-256 + 扩展名（无扩展名落 `.img`）。
pub fn cache_file_name(url: &str) -> String {
    let hash = sha256_hex(url.as_bytes());
    match url_extension(url) {
        Some(ext) => format!("{hash}.{ext}"),
        None => format!("{hash}.img"),
    }
}

const EXT_MIME: &[(&str, &str)] = &[
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("png", "image/png"),
    ("webp", "image/webp"),
    ("gif", "image/gif"),
    ("bmp", "image/bmp"),
    ("avif", "image/avif"),
];

/// 由缓存文件扩展名映射 Content-Type（未知返回空串交由浏览器嗅探）。
pub fn civ_cache_content_type(url: &str) -> &'static str {
    let name = cache_file_name(url);
    let ext = name.rsplit('.').next().unwrap_or("");
    EXT_MIME
        .iter()
        .find(|(candidate, _)| *candidate == ext)
        .map(|(_, mime)| *mime)
        .unwrap_or("")
}

/// 缓存文件路径（未选库返回 None）。
pub fn cache_path(root: Option<&Path>, url: &str) -> Option<PathBuf> {
    let root = root?;
    Some(
        root.join(crate::store::DATA_DIR)
            .join(CACHE_DIR_NAME)
            .join(cache_file_name(url)),
    )
}

/// 读取缓存条目；不存在/读取失败返回 None。
pub async fn get_cached(root: Option<&Path>, url: &str) -> Option<Vec<u8>> {
    let path = cache_path(root, url)?;
    tokio::fs::read(crate::paths::io_path(&path)).await.ok()
}

/// 删除缓存条目（命中校验失败时自愈入口）。
pub async fn remove_cached(root: Option<&Path>, url: &str) {
    if let Some(path) = cache_path(root, url) {
        let _ = tokio::fs::remove_file(crate::paths::io_path(&path)).await;
    }
}

/// 写入缓存条目（原子替换）并异步触发容量清理。
pub async fn save_cached(root: Option<&Path>, url: &str, bytes: &[u8]) {
    if bytes.is_empty() || bytes.len() > MAX_ENTRY_BYTES {
        return;
    }
    let Some(root) = root else {
        return;
    };
    if !ensure_library_subdir(root, CACHE_DIR_NAME) {
        return;
    }
    let Some(file) = cache_path(Some(root), url) else {
        return;
    };
    let tmp = PathBuf::from(format!(
        "{}.{}.{}.tmp",
        file.to_string_lossy(),
        std::process::id(),
        next_seq()
    ));
    let write_result = tokio::fs::write(crate::paths::io_path(&tmp), bytes).await;
    if write_result.is_err() {
        let _ = tokio::fs::remove_file(crate::paths::io_path(&tmp)).await;
        return;
    }
    if tokio::fs::rename(crate::paths::io_path(&tmp), crate::paths::io_path(&file))
        .await
        .is_err()
    {
        // Windows 并发替换竞争：放弃本次写入（下次请求重新拉取）
        let _ = tokio::fs::remove_file(crate::paths::io_path(&tmp)).await;
        return;
    }
    trigger_prune(root.to_path_buf());
}

fn trigger_prune(root: PathBuf) {
    if PRUNING.swap(true, Ordering::SeqCst) {
        return;
    }
    tauri_free_spawn(async move {
        let removed =
            prune_cache_with_limits(Some(&root), MAX_CACHE_BYTES, EVICT_TARGET_BYTES).await;
        if removed > 0 {
            eprintln!(
                "[ModelVault] civimg 缓存清理完成：删除 {removed} 个最旧条目（超 {}MB 水位）",
                MAX_CACHE_BYTES / 1024 / 1024
            );
        }
        PRUNING.store(false, Ordering::SeqCst);
    });
}

/// 在现有 tokio 运行时（或临时运行时）中派生后台任务。
fn tauri_free_spawn<F>(future: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(future);
    } else {
        // 极端情况下（同步上下文调用）退化为阻塞执行，避免静默丢失清理
        let _ = futures_lite_block_on(future);
    }
}

fn futures_lite_block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("temporary runtime")
        .block_on(future)
}

/// 按容量水位清理（FIFO：按 mtime 从旧到新删除）。
pub async fn prune_cache(root: Option<&Path>) -> usize {
    prune_cache_with_limits(root, MAX_CACHE_BYTES, EVICT_TARGET_BYTES).await
}

/// 可注入水位的清理实现（测试使用小水位验证 FIFO）。
pub async fn prune_cache_with_limits(
    root: Option<&Path>,
    max_bytes: u64,
    target_bytes: u64,
) -> usize {
    let Some(root) = root else {
        return 0;
    };
    let dir = root.join(crate::store::DATA_DIR).join(CACHE_DIR_NAME);
    let mut entries = match tokio::fs::read_dir(crate::paths::io_path(&dir)).await {
        Ok(read_dir) => read_dir,
        Err(_) => return 0,
    };
    let mut files: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
    let mut total: u64 = 0;
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        let Ok(meta) = entry.metadata().await else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        total = total.saturating_add(meta.len());
        files.push((path, meta.len(), modified));
    }
    if total <= max_bytes {
        return 0;
    }
    files.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.0.cmp(&b.0)));
    let mut removed = 0usize;
    for (path, size, _) in files {
        if total <= target_bytes {
            break;
        }
        if tokio::fs::remove_file(&path).await.is_ok() {
            total = total.saturating_sub(size);
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn extension_inference_matches_legacy_regex() {
        assert_eq!(
            url_extension("https://x/y.PNG?width=512"),
            Some("png".into())
        );
        assert_eq!(url_extension("https://x/noext"), None);
        assert_eq!(url_extension("https://x/a.webp#frag"), Some("webp".into()));
        assert_eq!(
            url_extension("https://x/a.jpeg?x=.png"),
            Some("jpeg".into())
        );
        assert_eq!(url_extension("https://x/a.toolongext"), None);
        assert!(cache_file_name("https://x/noext").ends_with(".img"));
        assert_eq!(
            cache_file_name("https://x/abc.jpeg"),
            format!("{}.jpeg", sha256_hex(b"https://x/abc.jpeg"))
        );
    }

    #[test]
    fn content_type_lookup_matches_legacy_table() {
        assert_eq!(
            civ_cache_content_type("https://x/y.PNG?width=512"),
            "image/png"
        );
        assert_eq!(civ_cache_content_type("https://x/a.webp"), "image/webp");
        assert_eq!(civ_cache_content_type("https://x/a.avif"), "image/avif");
        assert_eq!(civ_cache_content_type("https://x/a.bmp"), "image/bmp");
        assert_eq!(civ_cache_content_type("https://x/noext"), "");
    }

    #[tokio::test]
    async fn save_get_remove_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let url = "https://image.civitai.com/abc.jpeg";
        save_cached(Some(root), url, b"image-bytes").await;
        assert_eq!(
            get_cached(Some(root), url).await.as_deref(),
            Some(&b"image-bytes"[..])
        );
        let path = cache_path(Some(root), url).unwrap();
        assert!(path.exists());
        remove_cached(Some(root), url).await;
        assert!(get_cached(Some(root), url).await.is_none());
    }

    #[tokio::test]
    async fn rejects_invalid_payload_and_no_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        save_cached(Some(root), "https://x/empty.png", b"").await;
        assert!(get_cached(Some(root), "https://x/empty.png")
            .await
            .is_none());
        let oversized = vec![0u8; MAX_ENTRY_BYTES + 1];
        save_cached(Some(root), "https://x/big.png", &oversized).await;
        assert!(get_cached(Some(root), "https://x/big.png").await.is_none());

        assert!(cache_path(None, "https://x/a.png").is_none());
        assert!(get_cached(None, "https://x/a.png").await.is_none());
        save_cached(None, "https://x/a.png", b"x").await;
        remove_cached(None, "https://x/a.png").await;
    }

    #[tokio::test]
    async fn offline_root_is_not_recreated() {
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("gone-library");
        save_cached(Some(&gone), "https://x/offline.png", b"x").await;
        assert!(!gone.exists());
    }

    #[tokio::test]
    async fn prune_is_fifo_by_mtime_and_respects_target() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let cache_dir = root.join(".modelvault").join("civcache");
        std::fs::create_dir_all(&cache_dir).unwrap();
        for (index, name) in ["old.bin", "mid.bin", "new.bin"].iter().enumerate() {
            let file_path = cache_dir.join(name);
            std::fs::write(&file_path, vec![0u8; 100]).unwrap();
            let mtime = UNIX_EPOCH + Duration::from_secs(1_700_000_000 + index as u64 * 10);
            let file = std::fs::OpenOptions::new()
                .write(true)
                .open(&file_path)
                .unwrap();
            file.set_modified(mtime).unwrap();
        }
        // 总 300 字节 > 250 水位；清理到 <= 150（至少删 old 与 mid）
        let removed = prune_cache_with_limits(Some(root), 250, 150).await;
        assert_eq!(removed, 2);
        assert!(!cache_dir.join("old.bin").exists());
        assert!(!cache_dir.join("mid.bin").exists());
        assert!(cache_dir.join("new.bin").exists());
        // 水位以下 no-op
        assert_eq!(prune_cache(Some(root)).await, 0);
    }
}
