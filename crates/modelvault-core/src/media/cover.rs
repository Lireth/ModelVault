//! 封面文件存储原语（对齐旧 `src/main/services/covers.js` 的图片文件子集）：
//! 扩展名 + 魔数 + 50MB 上限三重校验、关联存储 `.modelvault/covers/` 落盘、
//! 删除与孤儿清理（元数据引用集合由调用方提供，避免与元数据服务重复耦合）。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::fs::atomic_write_file_async;
use crate::media::image::{is_image_bytes, is_image_extension, is_valid_image_file_sync};
use crate::media::storage::{ensure_library_subdir, library_subdir};
use crate::paths::{io_path, relative_within};

pub const COVERS_DIR_NAME: &str = crate::store::COVERS_DIR;
pub const MAX_COVER_BYTES: usize = 50 * 1024 * 1024;
const MAX_BASE_NAME_CHARS: usize = 80;

/// 封面保存结果（成功返回绝对路径，失败返回面向用户的错误文案）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoverOutcome {
    Ok { cover: String },
    Failed { error: String },
}

impl CoverOutcome {
    fn failed(message: impl Into<String>) -> Self {
        Self::Failed {
            error: message.into(),
        }
    }
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0)
}

/// 清理文件名非法字符（`[\\/:*?"<>|]` → `_`，截断 80 字符，空回退 `cover`）。
pub fn sanitize_base_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|ch| {
            if matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                ch
            }
        })
        .take(MAX_BASE_NAME_CHARS)
        .collect();
    if cleaned.is_empty() {
        "cover".to_string()
    } else {
        cleaned
    }
}

/// 扩展名白名单归一（含点小写）；非法返回 None。
pub fn normalize_image_ext(ext: &str) -> Option<String> {
    let lower = ext.to_ascii_lowercase();
    if !lower.starts_with('.') {
        return None;
    }
    if crate::media::image::IMAGE_EXTENSIONS.contains(&lower.as_str()) {
        Some(lower)
    } else {
        None
    }
}

/// 校验并复制外部图片到关联存储封面目录（对齐旧 `importCoverFromPath`）。
pub async fn import_cover_from_path(root: Option<&Path>, source: &str) -> CoverOutcome {
    let Some(root) = root else {
        return CoverOutcome::failed("模型库目录不可用，封面暂无法保存（库恢复后可重试）");
    };
    if source.is_empty() {
        return CoverOutcome::failed("无效的文件路径");
    }
    let source_path = PathBuf::from(source);
    if !is_image_extension(&source_path) {
        return CoverOutcome::failed("不支持的图片格式，请选择 png/jpg/webp/gif/bmp 图片");
    }
    let metadata = match tokio::fs::metadata(io_path(&source_path)).await {
        Ok(metadata) => metadata,
        Err(_) => {
            return CoverOutcome::failed("封面保存失败: 源文件不存在或无法访问");
        }
    };
    if metadata.len() as usize > MAX_COVER_BYTES {
        return CoverOutcome::failed(format!(
            "图片文件过大（上限 {}MB），请压缩后再导入",
            MAX_COVER_BYTES / 1024 / 1024
        ));
    }
    let path_for_check = source_path.clone();
    let valid = tokio::task::spawn_blocking(move || is_valid_image_file_sync(&path_for_check))
        .await
        .unwrap_or(false);
    if !valid {
        return CoverOutcome::failed("文件内容不是有效的图片，已拒绝导入");
    }
    if !ensure_library_subdir(root, COVERS_DIR_NAME) {
        return CoverOutcome::failed("模型库目录不可用，封面暂无法保存（库恢复后可重试）");
    }
    let ext = source_path
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| format!(".{}", value.to_ascii_lowercase()))
        .unwrap_or_default();
    let stem = source_path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("");
    let base = sanitize_base_name(stem);
    let covers_dir = library_subdir(root, COVERS_DIR_NAME);
    let dest = covers_dir.join(format!("{}-{}{}", now_ms(), base, ext));
    match tokio::fs::copy(io_path(&source_path), io_path(&dest)).await {
        Ok(_) => {
            let cover = dest.to_string_lossy().into_owned();
            eprintln!("[ModelVault] 封面已保存: {cover}");
            CoverOutcome::Ok { cover }
        }
        Err(err) => CoverOutcome::failed(format!("封面保存失败: {err}")),
    }
}

/// 将内存图片字节保存到封面目录（Civitai 示例图/剪贴板图片入口）。
pub async fn save_cover_buffer(root: Option<&Path>, bytes: &[u8], ext: &str) -> CoverOutcome {
    let Some(root) = root else {
        return CoverOutcome::failed("模型库目录不可用，封面暂无法保存（库恢复后可重试）");
    };
    if bytes.is_empty() {
        return CoverOutcome::failed("无效的图片内容");
    }
    let Some(normalized_ext) = normalize_image_ext(ext) else {
        return CoverOutcome::failed("不支持的图片格式");
    };
    if bytes.len() > MAX_COVER_BYTES {
        return CoverOutcome::failed(format!(
            "图片文件过大（上限 {}MB）",
            MAX_COVER_BYTES / 1024 / 1024
        ));
    }
    if !is_image_bytes(bytes) {
        return CoverOutcome::failed("文件内容不是有效的图片，已拒绝导入");
    }
    if !ensure_library_subdir(root, COVERS_DIR_NAME) {
        return CoverOutcome::failed("模型库目录不可用，封面暂无法保存（库恢复后可重试）");
    }
    let covers_dir = library_subdir(root, COVERS_DIR_NAME);
    let dest = covers_dir.join(format!("{}-civitai{normalized_ext}", now_ms()));
    match atomic_write_file_async(&dest, bytes, false).await {
        Ok(()) => {
            let cover = dest.to_string_lossy().into_owned();
            eprintln!("[ModelVault] 图片封面已保存: {cover}");
            CoverOutcome::Ok { cover }
        }
        Err(err) => CoverOutcome::failed(format!("示例图保存失败: {}", err.message)),
    }
}

/// 删除封面物理文件（仅允许删除 `covers/` 目录内文件）。
pub async fn delete_cover_file(root: Option<&Path>, abs_cover: &str) -> bool {
    let Some(root) = root else {
        return false;
    };
    if abs_cover.is_empty() {
        return false;
    }
    let covers_dir = library_subdir(root, COVERS_DIR_NAME);
    let target = Path::new(abs_cover);
    if relative_within(target, &covers_dir).is_none() {
        return false;
    }
    tokio::fs::remove_file(io_path(target)).await.is_ok()
}

/// 清理不再被元数据引用的孤儿封面（`referenced` 为 `.modelvault/covers/<name>` 集合）。
pub async fn prune_orphan_covers(root: Option<&Path>, referenced: &HashSet<String>) -> usize {
    let Some(root) = root else {
        return 0;
    };
    let covers_dir = library_subdir(root, COVERS_DIR_NAME);
    let mut entries = match tokio::fs::read_dir(io_path(&covers_dir)).await {
        Ok(read_dir) => read_dir,
        Err(err) => {
            if err.kind() != std::io::ErrorKind::NotFound {
                eprintln!("[ModelVault] 孤儿封面清理失败: {err}");
            }
            return 0;
        }
    };
    let prefix = format!("{}/{}/", crate::store::DATA_DIR, COVERS_DIR_NAME);
    let mut stale = Vec::new();
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !referenced.contains(&format!("{prefix}{name}")) {
            stale.push(entry.path());
        }
    }
    let mut cleaned = 0usize;
    for path in stale {
        if tokio::fs::remove_file(path).await.is_ok() {
            cleaned += 1;
        }
    }
    if cleaned > 0 {
        eprintln!("[ModelVault] 已清理 {cleaned} 个孤儿封面文件");
    }
    cleaned
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13];

    #[test]
    fn sanitize_and_ext_normalization() {
        assert_eq!(
            sanitize_base_name("a:b*c?d\"e<f>g|h/i\\j"),
            "a_b_c_d_e_f_g_h_i_j"
        );
        assert_eq!(sanitize_base_name(""), "cover");
        assert_eq!(sanitize_base_name(&"x".repeat(100)).chars().count(), 80);
        assert_eq!(normalize_image_ext(".PNG"), Some(".png".into()));
        assert_eq!(normalize_image_ext("png"), None);
        assert_eq!(normalize_image_ext(".avif"), None);
    }

    #[tokio::test]
    async fn import_cover_validates_extension_size_and_magic() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let source = dir.path().join("my cover.png");
        std::fs::write(&source, PNG).unwrap();
        match import_cover_from_path(Some(root), source.to_str().unwrap()).await {
            CoverOutcome::Ok { cover } => {
                assert!(cover.contains(".modelvault"));
                assert!(Path::new(&cover).is_file());
                assert!(Path::new(&cover)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .ends_with("-my cover.png"));
            }
            other => panic!("unexpected: {other:?}"),
        }

        let fake = dir.path().join("fake.png");
        std::fs::write(&fake, b"not image").unwrap();
        assert!(matches!(
            import_cover_from_path(Some(root), fake.to_str().unwrap()).await,
            CoverOutcome::Failed { .. }
        ));
        let txt = dir.path().join("a.txt");
        std::fs::write(&txt, PNG).unwrap();
        assert!(matches!(
            import_cover_from_path(Some(root), txt.to_str().unwrap()).await,
            CoverOutcome::Failed { .. }
        ));
        assert!(matches!(
            import_cover_from_path(None, source.to_str().unwrap()).await,
            CoverOutcome::Failed { .. }
        ));
    }

    #[tokio::test]
    async fn save_buffer_checks_magic_and_offline_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        match save_cover_buffer(Some(root), PNG, ".png").await {
            CoverOutcome::Ok { cover } => {
                assert!(cover.ends_with(".png"));
                assert!(cover.contains("civitai"));
            }
            other => panic!("unexpected: {other:?}"),
        }
        assert!(matches!(
            save_cover_buffer(Some(root), b"bad", ".png").await,
            CoverOutcome::Failed { .. }
        ));
        assert!(matches!(
            save_cover_buffer(Some(root), PNG, ".exe").await,
            CoverOutcome::Failed { .. }
        ));
        let gone = dir.path().join("gone-lib");
        assert!(matches!(
            save_cover_buffer(Some(&gone), PNG, ".png").await,
            CoverOutcome::Failed { .. }
        ));
        assert!(!gone.exists());
    }

    #[tokio::test]
    async fn delete_only_within_covers_and_prune_orphans() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let saved = match save_cover_buffer(Some(root), PNG, ".png").await {
            CoverOutcome::Ok { cover } => cover,
            other => panic!("unexpected: {other:?}"),
        };
        let saved_path = PathBuf::from(&saved);
        // 目录外文件不可删除
        let outside = dir.path().join("outside.png");
        std::fs::write(&outside, PNG).unwrap();
        assert!(!delete_cover_file(Some(root), outside.to_str().unwrap()).await);
        assert!(outside.exists());

        // 引用集合命中时不清理
        let name = saved_path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let mut referenced = HashSet::new();
        referenced.insert(format!(".modelvault/covers/{name}"));
        assert_eq!(prune_orphan_covers(Some(root), &referenced).await, 0);
        assert!(saved_path.exists());

        // 无引用时清理并允许按路径删除
        assert_eq!(prune_orphan_covers(Some(root), &HashSet::new()).await, 1);
        assert!(!saved_path.exists());
        assert!(delete_cover_file(Some(root), &saved).await == false);
    }
}
