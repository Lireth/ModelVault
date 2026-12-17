//! 文件系统辅助原语：损坏文件滚动备份与历史文件滚动清理
//! （对应旧 `src/main/utils/fs.js`）。

use std::path::{Path, PathBuf};

use crate::paths::io_path;

use super::error::{FsError, FsResult};

/// 滚动清理：按调用方给定的时间序（字典序即时间序）文件名列表删除超出
/// `keep` 份数的最旧条目。尽力而为——单个删除失败不中断其余清理，
/// 但返回失败明细而不是静默吞掉。
pub async fn prune_oldest_files(
    dir: &Path,
    sorted_names: &[String],
    keep: usize,
) -> FsResult<Vec<(String, FsError)>> {
    let mut failures = Vec::new();
    let remove_count = sorted_names.len().saturating_sub(keep);
    for name in sorted_names.iter().take(remove_count) {
        let target = dir.join(name);
        match tokio::fs::remove_file(io_path(&target)).await {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => failures.push((
                name.clone(),
                FsError::from_io("prune_oldest_files", Some(&target), &err),
            )),
        }
    }
    Ok(failures)
}

/// 损坏数据文件的保底备份（时间戳命名 + 滚动保留）：
/// `${file}.bak-${timestamp}`，同毫秒冲突递增；按字典序保留最近 `keep` 份。
pub async fn preserve_corrupted_file(file: &Path, keep: usize) -> FsResult<PathBuf> {
    let mut stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let base = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut backup = backup_path(file, stamp);
    while tokio::fs::try_exists(io_path(&backup))
        .await
        .unwrap_or(false)
    {
        stamp += 1;
        backup = backup_path(file, stamp);
    }
    tokio::fs::rename(io_path(file), io_path(&backup))
        .await
        .map_err(|err| FsError::from_io("preserve_corrupted_file", Some(file), &err))?;

    if let Some(parent) = file.parent() {
        let mut names: Vec<String> = match tokio::fs::read_dir(io_path(parent)).await {
            Ok(mut reader) => {
                let prefix = format!("{base}.bak-");
                let mut out = Vec::new();
                while let Ok(Some(entry)) = reader.next_entry().await {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if name.starts_with(&prefix) {
                        out.push(name);
                    }
                }
                out
            }
            Err(_) => Vec::new(),
        };
        names.sort();
        let _ = prune_oldest_files(parent, &names, keep).await;
    }
    Ok(backup)
}

fn backup_path(file: &Path, stamp: u64) -> PathBuf {
    let mut os = file.as_os_str().to_os_string();
    os.push(format!(".bak-{stamp}"));
    PathBuf::from(os)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "modelvault-fs-utils-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn preserve_corrupted_file_rolls_backups() {
        let dir = temp_dir("bak");
        let file = dir.join("store.json");
        for i in 0..5 {
            tokio::fs::write(&file, format!("bad-{i}")).await.unwrap();
            preserve_corrupted_file(&file, 3).await.unwrap();
            // 保持时间戳唯一（Windows 计时粒度）
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        let mut bak_files = Vec::new();
        for entry in std::fs::read_dir(&dir).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            if name.starts_with("store.json.bak-") {
                bak_files.push(name);
            }
        }
        assert_eq!(bak_files.len(), 3);
        assert!(!file.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn prune_oldest_files_keeps_latest() {
        let dir = temp_dir("prune");
        let names = vec![
            "a.log".to_string(),
            "b.log".to_string(),
            "c.log".to_string(),
        ];
        for name in &names {
            tokio::fs::write(dir.join(name), "x").await.unwrap();
        }
        let failures = prune_oldest_files(&dir, &names, 2).await.unwrap();
        assert!(failures.is_empty());
        assert!(!dir.join("a.log").exists());
        assert!(dir.join("b.log").exists());
        assert!(dir.join("c.log").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
