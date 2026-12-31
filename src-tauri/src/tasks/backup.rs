//! 自动定期元数据备份：按日检查、滚动保留最近 N 份完整备份。

use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use modelvault_core::backup::{build_backup_parts, write_backup_zip};
use modelvault_core::paths::io_path;
use modelvault_core::store::{BACKUPS_DIR, DATA_DIR};

use crate::state::AppState;

use super::now_ms;

const AUTO_BACKUP_KEEP: usize = 5;
const AUTO_BACKUP_INTERVAL_MS: u64 = 24 * 60 * 60 * 1000;

fn check_zip_complete(path: &Path) -> Option<bool> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(io_path(path)).ok()?;
    let len = file.metadata().ok()?.len();
    if len < 22 {
        return Some(false);
    }
    file.seek(SeekFrom::Start(len - 22)).ok()?;
    let mut tail = [0u8; 22];
    file.read_exact(&mut tail).ok()?;
    Some(&tail[0..4] == b"PK\x05\x06")
}

async fn last_auto_backup_at(dir: &Path, now: u64) -> u64 {
    let Ok(mut reader) = tokio::fs::read_dir(io_path(dir)).await else {
        return 0;
    };
    let mut latest = 0u64;
    while let Ok(Some(entry)) = reader.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(raw) = name
            .strip_prefix("auto-")
            .and_then(|rest| rest.strip_suffix(".zip"))
        else {
            continue;
        };
        if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(stamp) = raw.parse::<u64>() else {
            continue;
        };
        if stamp <= latest || stamp > now {
            continue;
        }
        let path = dir.join(&name);
        if check_zip_complete(&path) == Some(true) {
            latest = stamp;
        }
    }
    latest
}

async fn prune_auto_backups(dir: &Path) {
    let Ok(mut reader) = tokio::fs::read_dir(io_path(dir)).await else {
        return;
    };
    let mut names: Vec<String> = Vec::new();
    while let Ok(Some(entry)) = reader.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("auto-") && name.ends_with(".zip") {
            names.push(name);
        }
    }
    names.sort();
    let mut intact: Vec<String> = Vec::new();
    for name in names {
        let path = dir.join(&name);
        if check_zip_complete(&path) == Some(false) {
            let _ = tokio::fs::remove_file(io_path(&path)).await;
            continue;
        }
        intact.push(name);
    }
    let remove_count = intact.len().saturating_sub(AUTO_BACKUP_KEEP);
    for name in intact.into_iter().take(remove_count) {
        let _ = tokio::fs::remove_file(io_path(&dir.join(name))).await;
    }
}

async fn sweep_stale_tmp(dir: &Path) {
    let Ok(mut reader) = tokio::fs::read_dir(io_path(dir)).await else {
        return;
    };
    while let Ok(Some(entry)) = reader.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("auto-") && name.ends_with(".tmp") {
            let _ = tokio::fs::remove_file(entry.path()).await;
        }
    }
}

/// 执行一次到期判定与自动备份（返回跳过/结果原因，供测试/调度）。
pub async fn run_auto_backup_if_due(app: &AppHandle) -> Value {
    let settings = crate::business::load_settings()
        .await
        .unwrap_or_else(|_| json!({}));
    if settings.get("autoBackup").and_then(|v| v.as_bool()) != Some(true) {
        return json!({"skipped": "disabled"});
    }
    let state = app.state::<AppState>();
    let Some(root) = state.current_root() else {
        return json!({"skipped": "no-root"});
    };
    let root_text = root.to_string_lossy().into_owned();
    let Some(_guard) = state.maintenance.try_acquire("backup", Some(&root_text)) else {
        return json!({"skipped": "maintenance"});
    };
    let dir = root.join(DATA_DIR).join(BACKUPS_DIR);
    let now = now_ms();
    let last = last_auto_backup_at(&dir, now).await;
    if now.saturating_sub(last) < AUTO_BACKUP_INTERVAL_MS {
        return json!({"skipped": "recent", "last": last});
    }
    let app_version = crate::platform::app_version();
    let parts = {
        let mut meta = state.meta.lock().await;
        match build_backup_parts(
            Some(&root),
            &mut meta,
            &settings,
            "metadata",
            &[],
            app_version,
        )
        .await
        {
            Ok(parts) => parts,
            Err(reason) => {
                println!("[ModelVault] 自动备份跳过: {reason}");
                return json!({"skipped": "empty", "reason": reason});
            }
        }
    };
    let current_after = state.current_root();
    let same_root = current_after
        .as_deref()
        .map(|cur| cur.to_string_lossy().eq_ignore_ascii_case(&root_text))
        .unwrap_or(false);
    if !same_root {
        return json!({"skipped": "root-switched"});
    }
    if let Err(err) = tokio::fs::create_dir_all(io_path(&dir)).await {
        return json!({"error": format!("自动备份写入失败: {err}")});
    }
    let target = dir.join(format!("auto-{now}.zip"));
    sweep_stale_tmp(&dir).await;
    let models = parts.models;
    match write_backup_zip(&target, &parts).await {
        Ok(_) => {
            prune_auto_backups(&dir).await;
            println!(
                "[ModelVault] 自动元数据备份完成: {}（{models} 模型）",
                target.display()
            );
            json!({"path": target.to_string_lossy(), "models": models})
        }
        Err(err) => json!({"error": format!("自动备份写入失败: {err}")}),
    }
}

/// 启动自动备份调度（延迟 60s 首次检查，此后每 6h 检查一次）。
pub fn schedule_auto_backup(app: AppHandle) {
    if crate::platform::is_dev() || std::env::var("MODELVAULT_SMOKE").ok().as_deref() == Some("1") {
        return;
    }
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(60_000)).await;
        loop {
            let _ = run_auto_backup_if_due(&app).await;
            tokio::time::sleep(Duration::from_millis(6 * 60 * 60 * 1000)).await;
        }
    });
}
