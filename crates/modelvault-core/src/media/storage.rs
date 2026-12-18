//! 关联存储子目录门禁与路径辅助（对齐旧 `ensureLibrarySubdir` 的离线保护语义）。

use std::path::{Path, PathBuf};

/// 仅在库根可用时创建 `.modelvault/<subdir>`；库根离线返回 false 且不重建目录树。
pub fn ensure_library_subdir(root: &Path, subdir: &str) -> bool {
    if root.as_os_str().is_empty() {
        return false;
    }
    let root_io = crate::paths::io_path(root);
    let is_root_dir = std::fs::metadata(&root_io)
        .map(|meta| meta.is_dir())
        .unwrap_or(false);
    if !is_root_dir {
        return false;
    }
    let data_dir = root.join(crate::store::DATA_DIR);
    if !data_dir.is_dir() {
        match std::fs::create_dir(crate::paths::io_path(&data_dir)) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return false,
        }
    }
    let target = data_dir.join(subdir);
    if !target.is_dir() {
        match std::fs::create_dir(crate::paths::io_path(&target)) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return false,
        }
    }
    target.is_dir()
}

/// 库内关联存储子目录路径。
pub fn library_subdir(root: &Path, subdir: &str) -> PathBuf {
    root.join(crate::store::DATA_DIR).join(subdir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_root_is_not_recreated() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("gone-library");
        assert!(!ensure_library_subdir(&missing, "civcache"));
        assert!(!missing.exists());
    }

    #[test]
    fn creates_subdir_only_under_existing_root() {
        let dir = tempfile::tempdir().unwrap();
        assert!(ensure_library_subdir(dir.path(), "thumbs"));
        assert!(dir.path().join(".modelvault").join("thumbs").is_dir());
        assert!(ensure_library_subdir(dir.path(), "thumbs"));
    }
}
