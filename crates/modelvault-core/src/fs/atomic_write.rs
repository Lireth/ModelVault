//! 原子写入基础实现（对应旧 `src/main/services/atomic-write.js`）。
//!
//! 语义：同目录临时文件 → 写入并 sync_all → 覆盖目标（Windows 上
//! `std::fs::rename` 使用替换语义；若失败则清理临时文件并返回错误）。
//! 当前为基础版本，后续补齐重命名占用重试与目录生命周期细节。

use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// 以原子替换方式写入文件内容。
pub fn atomic_write_file(path: &Path, content: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp_name = format!(".{file_name}.{}.{}.tmp", std::process::id(), seq);
    let tmp_path = path.with_file_name(format!("{tmp_name}-{stamp}"));
    let tmp_path = if tmp_path.exists() {
        tmp_path.with_file_name(format!("{tmp_name}-{stamp}-{seq}"))
    } else {
        tmp_path
    };

    let result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&tmp_path)?;
        file.write_all(content)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_replaces_atomically() {
        let dir = std::env::temp_dir().join(format!(
            "modelvault-atomic-write-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let target = dir.join("settings.json");
        atomic_write_file(&target, b"{\"a\":1}").expect("first write");
        assert_eq!(fs::read(&target).unwrap(), b"{\"a\":1}");
        atomic_write_file(&target, b"{\"a\":2}").expect("replace write");
        assert_eq!(fs::read(&target).unwrap(), b"{\"a\":2}");
        let left_tmp: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(left_tmp.is_empty(), "不应残留临时文件");
        let _ = fs::remove_dir_all(&dir);
    }
}
