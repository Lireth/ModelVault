//! 数据备份与恢复（对齐旧 `backup-format.js` / `backup-export.js` /
//! `backup-restore.js` / `backup-zip.js` 的业务语义）。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

use crate::archive::{read_zip_all, read_zip_entries, read_zip_entry, ZipWriter};
use crate::fs::{atomic_write_file_async, rename_replacing_async};
use crate::paths::{io_path, relative_within};
use crate::settings::normalize::normalize_library_settings;
use crate::store::meta::{data_file_path, is_unsafe_model_key, normalize_store_data, MetaStore};
use crate::store::{BACKUPS_DIR, COVERS_DIR, DATA_DIR, DATA_FILE, LIB_SETTINGS_FILE};

pub const BACKUP_FORMAT: &str = "modelvault-backup";
pub const BACKUP_VERSION: u64 = 1;
pub const PARTIAL_BACKUP_VERSION: u64 = 2;
pub const LIB_PREFIX: &str = "library/";
pub const LIB_COVERS_PREFIX: &str = "library/covers/";

const MAX_COVERS_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_BACKUP_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_MANIFEST_BYTES: u64 = 256 * 1024;
const MAX_SETTINGS_BYTES: u64 = 8 * 1024 * 1024;
const MAX_STORE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_COVER_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
const MAX_UNZIP_BYTES: u64 =
    MAX_COVERS_BYTES + MAX_STORE_BYTES + MAX_SETTINGS_BYTES + MAX_MANIFEST_BYTES;
const MAX_HEALTH_BACKUPS: usize = 10;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

fn iso_now() -> String {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = duration.as_secs() as i64;
    let millis = duration.subsec_millis();
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Windows 保留设备名校验。
fn is_windows_reserved(name: &str) -> bool {
    let lower = name.to_lowercase();
    let stem = lower.split('.').next().unwrap_or("");
    matches!(
        stem,
        "con"
            | "prn"
            | "aux"
            | "nul"
            | "com0"
            | "com1"
            | "com2"
            | "com3"
            | "com4"
            | "com5"
            | "com6"
            | "com7"
            | "com8"
            | "com9"
            | "lpt0"
            | "lpt1"
            | "lpt2"
            | "lpt3"
            | "lpt4"
            | "lpt5"
            | "lpt6"
            | "lpt7"
            | "lpt8"
            | "lpt9"
    )
}

/// 校验封面条目名安全性（返回文件名；非法返回空串）。
pub fn safe_cover_name(entry_name: &str) -> String {
    let Some(base) = entry_name.strip_prefix(LIB_COVERS_PREFIX) else {
        return String::new();
    };
    if base.is_empty() || base == "." || base == ".." {
        return String::new();
    }
    if base.contains('/') || base.contains('\\') || base.contains(':') {
        return String::new();
    }
    if is_windows_reserved(base) {
        return String::new();
    }
    base.to_string()
}

/// 校验并解析备份清单。
pub fn parse_backup_manifest(bytes: &[u8]) -> Result<Value, String> {
    if bytes.is_empty() {
        return Err("备份文件缺少 manifest.json".to_string());
    }
    let manifest: Value =
        serde_json::from_slice(bytes).map_err(|_| "备份文件的 manifest.json 损坏".to_string())?;
    if manifest.get("app").and_then(|v| v.as_str()) != Some(BACKUP_FORMAT) {
        return Err("不是有效的 ModelVault 备份文件".to_string());
    }
    let version = manifest.get("version").and_then(|v| v.as_f64());
    match version {
        Some(v) if v.is_finite() && v <= PARTIAL_BACKUP_VERSION as f64 => Ok(manifest),
        _ => Err("备份文件版本过新，请升级应用后重试".to_string()),
    }
}

/// 备份部件（导出前组装结果）。
pub struct BackupParts {
    pub settings_text: String,
    pub store_text: String,
    pub manifest_text: String,
    pub manifest: Value,
    pub covers: Vec<(String, PathBuf)>,
    pub models: usize,
    pub covers_count: usize,
    pub mode: String,
    pub partial: bool,
}

fn serialize_pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".to_string())
}

/// 组装导出备份部件（full / selected / metadata）。
pub async fn build_backup_parts(
    root: Option<&Path>,
    meta: &mut MetaStore,
    settings: &Value,
    mode: &str,
    ids: &[String],
    app_version: &str,
) -> Result<BackupParts, String> {
    meta.flush().await;
    let library_settings = Value::Object(normalize_library_settings(settings));
    let settings_text = serialize_pretty(&library_settings);
    let mode = match mode {
        "selected" | "metadata" => mode,
        _ => "full",
    };
    let partial = mode != "full";
    let mut manifest = Map::new();
    manifest.insert("app".into(), json!(BACKUP_FORMAT));
    manifest.insert(
        "version".into(),
        json!(if partial {
            PARTIAL_BACKUP_VERSION
        } else {
            BACKUP_VERSION
        }),
    );
    manifest.insert("createdAt".into(), json!(iso_now()));
    manifest.insert("appVersion".into(), json!(app_version));
    manifest.insert("settings".into(), json!(true));
    manifest.insert("mode".into(), json!(mode));
    manifest.insert("partial".into(), json!(partial));

    let mut models = 0usize;
    let mut covers_count = 0usize;
    let mut store_text = String::new();
    let mut cover_files: Vec<(String, PathBuf)> = Vec::new();
    if let Some(root) = root {
        let store_file = data_file_path(root);
        let covers_dir = root.join(DATA_DIR).join(COVERS_DIR);
        let mut parsed_store: Option<Value> = None;
        match tokio::fs::read(io_path(&store_file)).await {
            Ok(bytes) => {
                let parsed: Value = serde_json::from_slice(&bytes)
                    .map_err(|err| format!("读取关联存储失败: {err}"))?;
                models = parsed
                    .get("models")
                    .and_then(|v| v.as_object())
                    .map(|m| m.len())
                    .unwrap_or(0);
                parsed_store = Some(parsed);
                store_text = String::from_utf8(bytes)
                    .map_err(|_| "读取关联存储失败: 编码无效".to_string())?;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("读取关联存储失败: {err}")),
        }
        if mode != "full" && store_text.is_empty() {
            return Err("当前模型库没有可备份的模型标注".to_string());
        }
        let mut keep_models: Option<Vec<String>> = None;
        if !store_text.is_empty() && mode != "full" {
            let model_map = parsed_store
                .as_ref()
                .and_then(|p| p.get("models"))
                .and_then(|v| v.as_object())
                .cloned()
                .unwrap_or_default();
            if mode == "selected" {
                let wanted: HashSet<String> = ids
                    .iter()
                    .filter_map(|id| crate::store::to_rel_key(root, id))
                    .collect();
                let keep: Vec<String> = model_map
                    .keys()
                    .filter(|key| wanted.contains(*key))
                    .cloned()
                    .collect();
                if keep.is_empty() {
                    return Err("当前筛选结果没有可备份的模型标注".to_string());
                }
                keep_models = Some(keep);
            } else {
                keep_models = Some(model_map.keys().cloned().collect());
            }
            let mut filtered = Map::new();
            for key in keep_models.as_ref().unwrap() {
                if let Some(value) = model_map.get(key) {
                    filtered.insert(key.clone(), value.clone());
                }
            }
            let mut next = parsed_store.clone().unwrap_or_else(|| json!({}));
            if let Some(obj) = next.as_object_mut() {
                obj.insert("models".into(), Value::Object(filtered));
            }
            store_text = serde_json::to_string(&next).map_err(|err| err.to_string())?;
            models = keep_models.as_ref().unwrap().len();
        }
        if !store_text.is_empty() {
            let mut cover_names: Vec<String> = Vec::new();
            if mode != "metadata" {
                match tokio::fs::read_dir(io_path(&covers_dir)).await {
                    Ok(mut reader) => {
                        while let Ok(Some(entry)) = reader.next_entry().await {
                            if entry
                                .file_type()
                                .await
                                .map(|t| t.is_file())
                                .unwrap_or(false)
                            {
                                cover_names.push(entry.file_name().to_string_lossy().into_owned());
                            }
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => return Err(format!("读取封面目录失败: {err}")),
                }
            }
            if mode == "selected" {
                let referenced: HashSet<String> = keep_models
                    .as_ref()
                    .map(|keys| {
                        let map = parsed_store
                            .as_ref()
                            .and_then(|p| p.get("models"))
                            .and_then(|v| v.as_object());
                        let mut refs = HashSet::new();
                        for key in keys {
                            let Some(meta_value) = map.and_then(|m| m.get(key)) else {
                                continue;
                            };
                            if let Some(covers) =
                                meta_value.get("covers").and_then(|v| v.as_array())
                            {
                                for rel in covers {
                                    if let Some(text) = rel.as_str().filter(|s| !s.is_empty()) {
                                        refs.insert(
                                            Path::new(text)
                                                .file_name()
                                                .map(|n| n.to_string_lossy().into_owned())
                                                .unwrap_or_default(),
                                        );
                                    }
                                }
                            }
                            if let Some(cover) = meta_value
                                .get("cover")
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.is_empty())
                            {
                                refs.insert(
                                    Path::new(cover)
                                        .file_name()
                                        .map(|n| n.to_string_lossy().into_owned())
                                        .unwrap_or_default(),
                                );
                            }
                        }
                        refs
                    })
                    .unwrap_or_default();
                cover_names.retain(|name| referenced.contains(name));
            }
            cover_names.sort();
            let mut total_bytes: u64 = 0;
            for name in cover_names {
                let path = covers_dir.join(&name);
                let Ok(stat) = tokio::fs::metadata(io_path(&path)).await else {
                    continue;
                };
                if !stat.is_file() {
                    continue;
                }
                total_bytes += stat.len();
                cover_files.push((name, path));
            }
            if total_bytes > MAX_COVERS_BYTES {
                return Err(format!(
                    "封面数据总量超过 {}MB，为避免内存占用过高已停止备份；请手动复制 .modelvault 文件夹",
                    MAX_COVERS_BYTES / 1024 / 1024
                ));
            }
            covers_count = cover_files.len();
            manifest.insert(
                "library".into(),
                json!({
                    "root": root.to_string_lossy(),
                    "models": models,
                    "covers": covers_count,
                }),
            );
        }
    }
    let manifest_value = Value::Object(manifest);
    Ok(BackupParts {
        settings_text,
        store_text,
        manifest_text: serialize_pretty(&manifest_value),
        manifest: manifest_value,
        covers: cover_files,
        models,
        covers_count,
        mode: mode.to_string(),
        partial,
    })
}

/// 将备份部件写入 zip（先写临时文件再原子替换目标）。
pub async fn write_backup_zip(target: &Path, parts: &BackupParts) -> Result<u64, String> {
    write_backup_zip_with_progress(target, parts, |_, _| {}).await
}

/// 写入备份 zip 并逐条目回报进度（对齐旧 `writeBackupZipToFile({ onProgress })`：
/// total = 设置 + store（存在时）+ 封面数 + manifest）。
pub async fn write_backup_zip_with_progress<F>(
    target: &Path,
    parts: &BackupParts,
    mut on_progress: F,
) -> Result<u64, String>
where
    F: FnMut(usize, usize),
{
    let total = 2 + usize::from(!parts.store_text.is_empty()) + parts.covers.len();
    let mut done = 0usize;
    let tmp = PathBuf::from(format!(
        "{}.{}.{}.tmp",
        target.to_string_lossy(),
        std::process::id(),
        now_ms()
    ));
    let result = (|| -> Result<(), String> {
        let mut writer = ZipWriter::new(&tmp)?;
        writer.add_bytes("settings.json", parts.settings_text.as_bytes(), true)?;
        done += 1;
        on_progress(done, total);
        if !parts.store_text.is_empty() {
            writer.add_bytes(
                &format!("{LIB_PREFIX}{DATA_FILE}"),
                parts.store_text.as_bytes(),
                true,
            )?;
            done += 1;
            on_progress(done, total);
        }
        for (name, path) in &parts.covers {
            writer.add_file(&format!("{LIB_COVERS_PREFIX}{name}"), path, false)?;
            done += 1;
            on_progress(done, total);
        }
        writer.add_bytes("manifest.json", parts.manifest_text.as_bytes(), true)?;
        done += 1;
        on_progress(done, total);
        writer.finish()?;
        Ok(())
    })();
    if let Err(err) = result {
        let _ = tokio::fs::remove_file(io_path(&tmp)).await;
        return Err(err);
    }
    if let Ok(file) = std::fs::OpenOptions::new().read(true).open(io_path(&tmp)) {
        let _ = file.sync_all();
    }
    if let Err(err) = rename_replacing_async(&tmp, target).await {
        let _ = tokio::fs::remove_file(io_path(&tmp)).await;
        return Err(format!("备份写入失败: {err}"));
    }
    let size = tokio::fs::metadata(io_path(target))
        .await
        .map(|m| m.len())
        .unwrap_or(0);
    Ok(size)
}

fn backup_error(err: impl std::fmt::Display) -> String {
    err.to_string()
}

/// 读取并校验备份清单（用于导入第一遍校验）。
pub fn read_manifest_from_zip(path: &Path) -> Result<Value, String> {
    let entries = read_zip_entries(path).map_err(backup_error)?;
    let entry = entries
        .iter()
        .find(|e| e.name == "manifest.json")
        .ok_or_else(|| "备份文件缺少 manifest.json".to_string())?;
    if entry.uncomp_size > MAX_MANIFEST_BYTES {
        return Err("备份文件的 manifest.json 损坏".to_string());
    }
    let bytes = read_zip_entry(path, entry, MAX_MANIFEST_BYTES).map_err(backup_error)?;
    parse_backup_manifest(&bytes)
}

fn snapshot_selective_store(root: &Path, stamp: u64) -> String {
    let source = data_file_path(root);
    if !source.is_file() {
        return String::new();
    }
    let dir = root.join(DATA_DIR).join(BACKUPS_DIR);
    if std::fs::create_dir_all(&dir).is_err() {
        return String::new();
    }
    let dest = dir.join(format!("store-selective-{stamp}.json"));
    let Ok(bytes) = std::fs::read(&source) else {
        return String::new();
    };
    if std::fs::write(&dest, bytes).is_err() {
        return String::new();
    }
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .ok()
        .map(|reader| {
            reader
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with("store-selective-"))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    let remove = names.len().saturating_sub(MAX_HEALTH_BACKUPS);
    for name in names.into_iter().take(remove) {
        let _ = std::fs::remove_file(dir.join(name));
    }
    dest.to_string_lossy().into_owned()
}

/// 选择性/元数据备份的合并恢复（仅当前激活库）。
pub async fn restore_partial_library(
    root: &Path,
    file_path: &Path,
    manifest: &Value,
    meta: &mut MetaStore,
) -> Result<Value, String> {
    meta.flush().await;
    let covers_dir = root.join(DATA_DIR).join(COVERS_DIR);
    tokio::fs::create_dir_all(io_path(&covers_dir))
        .await
        .map_err(|err| format!("创建封面目录失败: {err}"))?;
    let entries = read_zip_entries(file_path).map_err(backup_error)?;
    let mut covers_written = 0usize;
    let mut written_cover_paths: Vec<PathBuf> = Vec::new();
    let mut store_bytes: Option<Vec<u8>> = None;
    let mut unzip_total: u64 = 0;
    let result = (|| -> Result<(usize, usize, usize, String), String> {
        for entry in &entries {
            unzip_total += entry.uncomp_size;
            if unzip_total > MAX_UNZIP_BYTES {
                return Err("压缩包解压总量超限".to_string());
            }
            if entry.name == format!("{LIB_PREFIX}{DATA_FILE}") {
                if entry.uncomp_size > MAX_STORE_BYTES {
                    return Err("备份中的库元数据过大".to_string());
                }
                store_bytes = Some(read_zip_entry(file_path, entry, MAX_STORE_BYTES)?);
                continue;
            }
            if let Some(_) = entry.name.strip_prefix(LIB_COVERS_PREFIX) {
                let safe = safe_cover_name(&entry.name);
                if safe.is_empty() {
                    continue;
                }
                let data = read_zip_entry(file_path, entry, MAX_COVER_ENTRY_BYTES)?;
                let dest = covers_dir.join(&safe);
                match std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&dest)
                {
                    Ok(mut file) => {
                        use std::io::Write;
                        file.write_all(&data)
                            .map_err(|err| format!("写入封面失败: {err}"))?;
                        written_cover_paths.push(dest);
                        covers_written += 1;
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(err) => return Err(format!("写入封面失败: {err}")),
                }
            }
        }
        let store_bytes = store_bytes.ok_or_else(|| "备份缺少库元数据".to_string())?;
        let parsed: Value = serde_json::from_slice(&store_bytes)
            .map_err(|err| format!("备份库元数据损坏: {err}"))?;
        let sanitized = normalize_store_data(&parsed, Some(root));
        let stamp = now_ms();
        let backup_path = snapshot_selective_store(root, stamp);
        let metadata_only = manifest.get("mode").and_then(|v| v.as_str()) == Some("metadata");
        let mut added = 0usize;
        let mut updated = 0usize;
        let mut skipped = 0usize;
        if let Some(models) = sanitized.get("models").and_then(|v| v.as_object()) {
            for (rel_key, meta_value) in models {
                if is_unsafe_model_key(rel_key) {
                    skipped += 1;
                    continue;
                }
                let mut abs = root.to_path_buf();
                for seg in rel_key.split(['/', '\\']).filter(|s| !s.is_empty()) {
                    abs.push(seg);
                }
                let abs_text = abs.to_string_lossy().into_owned();
                let existed = meta.get_model_meta(&abs_text).is_some();
                let incoming = if metadata_only {
                    let mut obj = meta_value.as_object().cloned().unwrap_or_default();
                    obj.insert("covers".into(), json!([]));
                    obj.insert("cover".into(), json!(""));
                    Value::Object(obj)
                } else {
                    meta_value.clone()
                };
                if meta.set_model_meta(&abs_text, &incoming).is_none() {
                    skipped += 1;
                    continue;
                }
                if existed {
                    updated += 1;
                } else {
                    added += 1;
                }
            }
        }
        Ok((added, updated, skipped, backup_path))
    })();
    match result {
        Ok((added, updated, skipped, backup_path)) => {
            meta.flush().await;
            Ok(json!({
            "root": root.to_string_lossy(),
            "models": added + updated,
            "covers": covers_written,
            "skipped": skipped,
            "settingsRestored": false,
            "partial": true,
            "mode": manifest.get("mode").and_then(|v| v.as_str()).unwrap_or("selected"),
            "added": added,
            "updated": updated,
            "backupPath": backup_path,
            }))
        }
        Err(err) => {
            for path in written_cover_paths {
                let _ = tokio::fs::remove_file(io_path(&path)).await;
            }
            Err(err)
        }
    }
}

/// 全量恢复库数据（目录交换；旧数据留存 `.modelvault.bak-<stamp>`）。
pub async fn restore_library(
    root: &Path,
    file_path: &Path,
    restore_settings: bool,
    meta: &mut MetaStore,
) -> Result<Value, String> {
    meta.flush().await;
    let entries = read_zip_entries(file_path).map_err(backup_error)?;
    let stamp = now_ms();
    let data_dir = root.join(DATA_DIR);
    let tmp_dir = root.join(format!("{DATA_DIR}.restore-{stamp}"));
    let tmp_covers = tmp_dir.join(COVERS_DIR);
    if tmp_dir.exists() {
        let _ = tokio::fs::remove_dir_all(io_path(&tmp_dir)).await;
    }
    std::fs::create_dir_all(&tmp_covers).map_err(|err| format!("创建恢复临时目录失败: {err}"))?;

    let result = (|| -> Result<(usize, usize, usize, bool), String> {
        // JS 所有读取的是未合并 journal 之后的 final logical store（已 flush）→ 磁盘 store.json
        let mut store_bytes: Option<Vec<u8>> = None;
        let mut settings_bytes: Option<Vec<u8>> = None;
        let mut covers = 0usize;
        let mut skipped = 0usize;
        let mut total: u64 = 0;
        for entry in &entries {
            total += entry.uncomp_size;
            if total > MAX_UNZIP_BYTES {
                return Err("压缩包解压总量超限".to_string());
            }
            if entry.name == format!("{LIB_PREFIX}{DATA_FILE}") {
                if entry.uncomp_size > MAX_STORE_BYTES {
                    return Err("备份中的库元数据过大".to_string());
                }
                store_bytes = Some(read_zip_entry(file_path, entry, MAX_STORE_BYTES)?);
                continue;
            }
            if entry.name == "settings.json" {
                if entry.uncomp_size > MAX_SETTINGS_BYTES {
                    continue;
                }
                settings_bytes = Some(read_zip_entry(file_path, entry, MAX_SETTINGS_BYTES)?);
                continue;
            }
            if entry.name.starts_with(LIB_COVERS_PREFIX) {
                let safe = safe_cover_name(&entry.name);
                if safe.is_empty() {
                    skipped += 1;
                    continue;
                }
                if entry.uncomp_size > MAX_COVER_ENTRY_BYTES {
                    skipped += 1;
                    continue;
                }
                let data = read_zip_entry(file_path, entry, MAX_COVER_ENTRY_BYTES)?;
                std::fs::write(tmp_covers.join(&safe), &data)
                    .map_err(|err| format!("写入封面失败: {err}"))?;
                covers += 1;
            }
        }
        let store_bytes = store_bytes.ok_or_else(|| "备份缺少库元数据".to_string())?;
        let parsed: Value = serde_json::from_slice(&store_bytes)
            .map_err(|err| format!("备份库元数据损坏: {err}"))?;
        let sanitized = normalize_store_data(&parsed, Some(root));
        let model_count = sanitized
            .get("models")
            .and_then(|v| v.as_object())
            .map(|m| m.len())
            .unwrap_or(0);
        std::fs::write(
            tmp_dir.join(DATA_FILE),
            serde_json::to_vec(&sanitized).map_err(|err| err.to_string())?,
        )
        .map_err(|err| format!("写入恢复元数据失败: {err}"))?;
        let mut settings_restored = false;
        if restore_settings {
            if let Some(settings_bytes) = settings_bytes {
                let parsed_settings: Value = serde_json::from_slice(&settings_bytes)
                    .map_err(|err| format!("备份中的设置数据损坏: {err}"))?;
                let normalized = Value::Object(normalize_library_settings(&parsed_settings));
                std::fs::write(
                    tmp_dir.join(LIB_SETTINGS_FILE),
                    serde_json::to_vec(&normalized).map_err(|err| err.to_string())?,
                )
                .map_err(|err| format!("写入恢复设置失败: {err}"))?;
                settings_restored = true;
            }
        }
        // 目录交换
        let mut bak_name = String::new();
        if data_dir.exists() {
            let bak_dir = root.join(format!("{DATA_DIR}.bak-{stamp}"));
            std::fs::rename(&data_dir, &bak_dir)
                .map_err(|err| format!("备份旧关联存储失败: {err}"))?;
            bak_name = bak_dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if let Err(err) = std::fs::rename(&tmp_dir, &data_dir) {
                let _ = std::fs::rename(&bak_dir, &data_dir);
                return Err(format!("切换恢复目录失败: {err}"));
            }
        } else {
            std::fs::rename(&tmp_dir, &data_dir)
                .map_err(|err| format!("切换恢复目录失败: {err}"))?;
        }
        // 清理残留（.restore-* 与除本次外的旧 .bak-*）
        if let Ok(reader) = std::fs::read_dir(root) {
            for entry in reader.filter_map(|e| e.ok()) {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with(&format!("{DATA_DIR}.restore-")) {
                    let _ = std::fs::remove_dir_all(entry.path());
                } else if !bak_name.is_empty()
                    && name.starts_with(&format!("{DATA_DIR}.bak-"))
                    && name != bak_name
                {
                    let _ = std::fs::remove_dir_all(entry.path());
                }
            }
        }
        Ok((model_count, covers, skipped, settings_restored))
    })();

    match result {
        Ok((models, covers, skipped, settings_restored)) => {
            // 重新加载元数据，确保内存与磁盘交换后的新目录一致
            meta.load(Some(root.to_path_buf())).await;
            Ok(json!({
                "root": root.to_string_lossy(),
                "models": models,
                "covers": covers,
                "skipped": skipped,
                "settingsRestored": settings_restored,
            }))
        }
        Err(err) => {
            let _ = tokio::fs::remove_dir_all(io_path(&tmp_dir)).await;
            Err(err)
        }
    }
}

/// 仅恢复设置（无库数据备份）。
pub async fn restore_settings_only(
    root: Option<&Path>,
    file_path: &Path,
    manifest: &Value,
    meta: &mut MetaStore,
) -> Result<Value, String> {
    let entries = read_zip_entries(file_path).map_err(backup_error)?;
    let mut settings_payload: Option<Value> = None;
    if manifest.get("settings").and_then(|v| v.as_bool()) == Some(true) {
        if let Some(entry) = entries.iter().find(|e| e.name == "settings.json") {
            let bytes = read_zip_entry(file_path, entry, MAX_SETTINGS_BYTES)?;
            let parsed: Value = serde_json::from_slice(&bytes)
                .map_err(|err| format!("备份中的设置数据损坏: {err}"))?;
            settings_payload = Some(Value::Object(normalize_library_settings(&parsed)));
        }
    }
    let Some(settings_payload) = settings_payload else {
        return Ok(json!({"settingsRestored": false}));
    };
    let Some(root) = root else {
        return Ok(json!({"settingsRestored": false}));
    };
    let _ = meta;
    crate::settings::store::SettingsService::save_library_settings(root, &settings_payload)
        .await
        .map_err(|err| format!("库设置恢复失败: {}", err.message))?;
    Ok(json!({"settingsRestored": true}))
}

/// 读取备份包内全部条目（设置-only 旧格式兼容，带解压限制）。
pub fn read_backup_entries_limited(
    path: &Path,
    skip_covers: bool,
) -> Result<Vec<(String, Vec<u8>)>, String> {
    let entries = read_zip_entries(path).map_err(backup_error)?;
    let mut out = Vec::new();
    let mut total: u64 = 0;
    for entry in &entries {
        if skip_covers && entry.name.starts_with(LIB_COVERS_PREFIX) {
            continue;
        }
        let limit = if entry.name == "settings.json" {
            MAX_SETTINGS_BYTES
        } else if entry.name == "manifest.json" {
            MAX_MANIFEST_BYTES
        } else if entry.name == format!("{LIB_PREFIX}{DATA_FILE}") {
            MAX_STORE_BYTES
        } else if entry.name.starts_with(LIB_COVERS_PREFIX) {
            MAX_COVER_ENTRY_BYTES
        } else {
            continue;
        };
        total += entry.uncomp_size;
        if total > MAX_UNZIP_BYTES {
            return Err("压缩包解压总量超限".to_string());
        }
        let data = read_zip_entry(path, entry, limit)?;
        out.push((entry.name.clone(), data));
    }
    Ok(out)
}

/// 文件大小预检（>2GB 拒绝）。
pub async fn check_backup_file_size(path: &Path) -> Result<(), String> {
    let meta = tokio::fs::metadata(io_path(path))
        .await
        .map_err(|err| format!("备份文件读取失败: {err}"))?;
    if meta.len() > MAX_BACKUP_BYTES {
        return Err(format!(
            "备份文件超过 {}GB，为避免内存占用过高已停止恢复；请手动复制 .modelvault 文件夹",
            MAX_BACKUP_BYTES / 1024 / 1024 / 1024
        ));
    }
    Ok(())
}

/// 判断路径是否位于根内的 `.modelvault` 关联数据目录（覆盖确认提示用）。
pub fn has_library_data(root: &Path) -> bool {
    root.join(DATA_DIR).exists()
}

/// 导出设置文本的紧凑格式（测试/辅助）。
pub fn compact_json(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "{}".to_string())
}

/// 读取 zip 全部条目（诊断包/测试便捷入口）。
pub fn read_zip_all_limited(
    path: &Path,
    max_total: u64,
    max_entry: u64,
) -> Result<std::collections::HashMap<String, Vec<u8>>, String> {
    read_zip_all(path, max_total, max_entry)
}

/// 计算相对根路径（避免未使用导入警告）。
pub fn is_within_root(root: &Path, path: &Path) -> bool {
    relative_within(path, root).is_some()
}

/// 用于测试的固定时间 ISO（校验格式）。
pub fn iso_timestamp_now() -> String {
    iso_now()
}

/// 构造引导层剥离后的库设置快照（供自动备份等复用）。
pub fn library_settings_for_backup(settings: &Value) -> Value {
    Value::Object(normalize_library_settings(settings))
}

/// 写设置与元数据快照到目录（辅助诊断用）。
pub async fn write_text_atomic(path: &Path, text: &str) -> Result<(), String> {
    atomic_write_file_async(path, text.as_bytes(), true)
        .await
        .map_err(|err| err.message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::normalize::normalize_settings;

    fn temp_root() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[tokio::test]
    async fn export_and_full_restore_roundtrip() {
        let dir = temp_root();
        let source_root = dir.path().join("source");
        let target_root = dir.path().join("target");
        std::fs::create_dir_all(source_root.join(".modelvault").join("covers")).unwrap();
        std::fs::create_dir_all(&target_root).unwrap();
        let model = source_root.join("a.safetensors");
        std::fs::write(&model, b"x").unwrap();
        let cover = source_root.join(".modelvault").join("covers").join("c.png");
        std::fs::write(&cover, b"png").unwrap();
        let mut meta = MetaStore::new();
        meta.load(Some(source_root.clone())).await;
        meta.set_model_meta(
            &model.to_string_lossy(),
            &json!({"alias": "My", "covers": [".modelvault/covers/c.png"], "cover": ".modelvault/covers/c.png"}),
        )
        .unwrap();
        meta.flush().await;

        let settings = Value::Object(normalize_settings(
            &json!({"theme": "light", "modelsFolder": "D:\\x"}),
        ));
        let parts = build_backup_parts(
            Some(&source_root),
            &mut meta,
            &settings,
            "full",
            &[],
            "0.9.0",
        )
        .await
        .unwrap();
        assert_eq!(parts.models, 1);
        assert_eq!(parts.covers_count, 1);
        assert_eq!(parts.manifest["app"], BACKUP_FORMAT);
        assert_eq!(parts.manifest["version"], 1);

        let zip_path = dir.path().join("backup.zip");
        let size = write_backup_zip(&zip_path, &parts).await.unwrap();
        assert!(size > 0);
        let manifest = read_manifest_from_zip(&zip_path).unwrap();
        assert_eq!(manifest["mode"], "full");

        let mut target_meta = MetaStore::new();
        target_meta.load(Some(target_root.clone())).await;
        let result = restore_library(&target_root, &zip_path, true, &mut target_meta)
            .await
            .unwrap();
        assert_eq!(result["models"], 1);
        assert_eq!(result["covers"], 1);
        assert_eq!(result["settingsRestored"], true);
        assert!(target_root.join(".modelvault").join("store.json").is_file());
        assert!(target_root
            .join(".modelvault")
            .join("covers")
            .join("c.png")
            .is_file());
        assert_eq!(
            target_meta
                .get_model_meta(&target_root.join("a.safetensors").to_string_lossy())
                .unwrap()["alias"],
            "My"
        );
        let restored_settings: Value = serde_json::from_slice(
            &std::fs::read(target_root.join(".modelvault").join("settings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(restored_settings["theme"], "light");
        assert!(restored_settings.get("modelsFolder").is_none());
    }

    #[tokio::test]
    async fn partial_restore_merges_metadata_without_replacing_covers() {
        let dir = temp_root();
        let root = dir.path().join("lib");
        std::fs::create_dir_all(root.join(".modelvault").join("covers")).unwrap();
        let model = root.join("a.safetensors");
        std::fs::write(&model, b"x").unwrap();
        let mut meta = MetaStore::new();
        meta.load(Some(root.clone())).await;
        meta.set_model_meta(
            &model.to_string_lossy(),
            &json!({"alias": "Old", "covers": [".modelvault/covers/existing.png"]}),
        )
        .unwrap();
        meta.flush().await;

        // 修改后导出 selected
        meta.set_model_meta(
            &model.to_string_lossy(),
            &json!({"alias": "New", "tags": ["t"]}),
        )
        .unwrap();
        meta.flush().await;
        let settings = Value::Object(normalize_settings(&json!({})));
        let ids = vec![model.to_string_lossy().into_owned()];
        let parts =
            build_backup_parts(Some(&root), &mut meta, &settings, "selected", &ids, "0.9.0")
                .await
                .unwrap();
        assert!(parts.partial);
        let zip_path = dir.path().join("partial.zip");
        write_backup_zip(&zip_path, &parts).await.unwrap();
        let manifest = read_manifest_from_zip(&zip_path).unwrap();
        assert_eq!(manifest["partial"], true);

        // 恢复前把当前标注改为其它值
        meta.set_model_meta(&model.to_string_lossy(), &json!({"alias": "Other"}))
            .unwrap();
        meta.flush().await;
        let result = restore_partial_library(&root, &zip_path, &manifest, &mut meta)
            .await
            .unwrap();
        assert_eq!(result["partial"], true);
        assert_eq!(result["updated"], 1);
        let restored = meta.get_model_meta(&model.to_string_lossy()).unwrap();
        assert_eq!(restored["alias"], "New");
        assert_eq!(restored["tags"], json!(["t"]));
        assert!(!result["backupPath"].as_str().unwrap().is_empty());
    }

    #[test]
    fn manifest_validation_and_safe_cover_names() {
        assert_eq!(
            parse_backup_manifest(b"{}").unwrap_err(),
            "不是有效的 ModelVault 备份文件"
        );
        assert_eq!(
            parse_backup_manifest(br#"{"app":"modelvault-backup","version":99}"#).unwrap_err(),
            "备份文件版本过新，请升级应用后重试"
        );
        assert!(parse_backup_manifest(br#"{"app":"modelvault-backup","version":2}"#).is_ok());
        assert_eq!(safe_cover_name("library/covers/a.png"), "a.png");
        assert_eq!(safe_cover_name("library/covers/../evil.png"), "");
        assert_eq!(safe_cover_name("library/covers/a/b.png"), "");
        assert_eq!(safe_cover_name("library/covers/CON.png"), "");
        assert_eq!(safe_cover_name("library/covers/a:b.png"), "");
        assert_eq!(safe_cover_name("other/a.png"), "");
    }
}
