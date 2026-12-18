//! 诊断包导出旧通道：`app:exportDiagnostics`（隐私脱敏 + zip）。

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tauri::{AppHandle, Manager, WebviewWindow};

use modelvault_core::archive::ZipWriter;
use modelvault_core::fs::rename_replacing_async;
use modelvault_core::paths::{io_path, log_dir};
use modelvault_ipc::result::ApiResult;

use crate::business;
use crate::ipc::wrapper;
use crate::platform;
use crate::platform::dialog::MessageButtons;
use crate::state::AppState;

const DIAGNOSTICS_FORMAT: &str = "modelvault-diagnostics";
const DIAGNOSTICS_VERSION: u32 = 2;
const MAX_LOG_FILES: usize = 3;
const MAX_LOG_TAIL_BYTES: u64 = 1024 * 1024;
const MAX_CACHE_FILES: usize = 20_000;
const MAX_CACHE_DEPTH: usize = 6;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn iso_now() -> String {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = duration.as_secs() as i64;
    let millis = duration.subsec_millis();
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!(
        "{year:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn utc_date() -> String {
    iso_now().chars().take(10).collect()
}

async fn file_info(path: &Path) -> Value {
    match tokio::fs::metadata(io_path(path)).await {
        Ok(meta) => {
            let updated = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            json!({
                "exists": true,
                "sizeBytes": meta.len(),
                "updatedAt": updated,
            })
        }
        Err(_) => json!({"exists": false}),
    }
}

async fn collect_library_info(root: &str) -> Value {
    let root_path = Path::new(root);
    let exists = tokio::fs::metadata(io_path(root_path))
        .await
        .map(|m| m.is_dir())
        .unwrap_or(false);
    let data_dir = root_path.join(modelvault_core::store::DATA_DIR);
    json!({
        "root": root,
        "exists": exists,
        "index": file_info(&data_dir.join(modelvault_core::store::INDEX_FILE)).await,
        "store": file_info(&data_dir.join(modelvault_core::store::DATA_FILE)).await,
    })
}

async fn measure_dir(dir: &Path) -> Value {
    let exists = tokio::fs::metadata(io_path(dir))
        .await
        .map(|m| m.is_dir())
        .unwrap_or(false);
    if !exists {
        return json!({"exists": false, "files": 0, "bytes": 0, "truncated": false});
    }
    let mut files: Vec<PathBuf> = Vec::new();
    let mut queue: Vec<(PathBuf, usize)> = vec![(dir.to_path_buf(), 0)];
    let mut truncated = false;
    while let Some((current, depth)) = queue.pop() {
        if files.len() >= MAX_CACHE_FILES {
            truncated = true;
            break;
        }
        let Ok(mut reader) = tokio::fs::read_dir(io_path(&current)).await else {
            continue;
        };
        while let Ok(Some(entry)) = reader.next_entry().await {
            if files.len() >= MAX_CACHE_FILES {
                truncated = true;
                break;
            }
            let Ok(file_type) = entry.file_type().await else {
                continue;
            };
            if file_type.is_dir() {
                if depth < MAX_CACHE_DEPTH {
                    queue.push((entry.path(), depth + 1));
                }
            } else if file_type.is_file() {
                files.push(entry.path());
            }
        }
    }
    let mut bytes = 0u64;
    for file in &files {
        if let Ok(meta) = tokio::fs::metadata(io_path(file)).await {
            if meta.is_file() {
                bytes += meta.len();
            }
        }
    }
    json!({
        "exists": true,
        "files": files.len(),
        "bytes": bytes,
        "truncated": truncated,
    })
}

fn summarize_metadata(meta_map: &serde_json::Map<String, Value>) -> Value {
    let mut models = 0usize;
    let mut with_covers = 0usize;
    let mut with_tags = 0usize;
    let mut with_params = 0usize;
    let mut with_note = 0usize;
    let mut with_hash = 0usize;
    for meta in meta_map.values() {
        let Some(obj) = meta.as_object() else {
            continue;
        };
        models += 1;
        if obj
            .get("covers")
            .and_then(|v| v.as_array())
            .map(|a| !a.is_empty())
            .unwrap_or(false)
        {
            with_covers += 1;
        }
        if obj
            .get("tags")
            .and_then(|v| v.as_array())
            .map(|a| !a.is_empty())
            .unwrap_or(false)
        {
            with_tags += 1;
        }
        if obj
            .get("params")
            .and_then(|v| v.as_object())
            .map(|p| !p.is_empty())
            .unwrap_or(false)
        {
            with_params += 1;
        }
        if obj
            .get("note")
            .and_then(|v| v.as_str())
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
        {
            with_note += 1;
        }
        if obj
            .get("hash")
            .and_then(|v| v.as_str())
            .map(|s| !s.is_empty())
            .unwrap_or(false)
        {
            with_hash += 1;
        }
    }
    json!({
        "models": models,
        "withCovers": with_covers,
        "withTags": with_tags,
        "withParams": with_params,
        "withNote": with_note,
        "withHash": with_hash,
    })
}

struct LogEntry {
    name: String,
    text: String,
}

async fn read_tail(path: &Path, max_bytes: u64) -> Option<(String, u64, bool)> {
    let bytes = tokio::fs::read(io_path(path)).await.ok()?;
    let total = bytes.len() as u64;
    let start = bytes.len().saturating_sub(max_bytes as usize);
    let text = String::from_utf8_lossy(&bytes[start..]).into_owned();
    Some((text, total, total > max_bytes))
}

async fn collect_logs() -> Vec<LogEntry> {
    let dir = log_dir();
    let Ok(mut reader) = tokio::fs::read_dir(io_path(&dir)).await else {
        return Vec::new();
    };
    let mut names: Vec<String> = Vec::new();
    while let Ok(Some(entry)) = reader.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        let valid = name.starts_with("modelvault-")
            && name.ends_with(".log")
            && name.len() == "modelvault-YYYY-MM-DD.log".len()
            && name.as_bytes()[11..15].iter().all(|b| b.is_ascii_digit());
        if valid {
            names.push(name);
        }
    }
    names.sort();
    names.reverse();
    let mut logs = Vec::new();
    for name in names.into_iter().take(MAX_LOG_FILES) {
        let path = dir.join(&name);
        if let Some((text, _total, _truncated)) = read_tail(&path, MAX_LOG_TAIL_BYTES).await {
            logs.push(LogEntry { name, text });
        }
    }
    logs
}

async fn collect_report(app: &AppHandle) -> Value {
    let settings = business::load_settings()
        .await
        .unwrap_or_else(|_| json!({}));
    let active_root = app
        .state::<AppState>()
        .current_root()
        .map(|r| r.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut roots: Vec<String> = settings
        .get("modelsFolders")
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    if !active_root.is_empty() {
        roots.push(active_root.clone());
    }
    let roots = modelvault_core::overview::normalize_library_roots(&roots);
    let mut libraries: Vec<Value> = Vec::new();
    for root in &roots {
        libraries.push(collect_library_info(root).await);
    }
    let meta_summary = {
        let state = app.state::<AppState>();
        let meta = state.meta.lock().await;
        summarize_metadata(&meta.get_meta_map_by_abs_path())
    };
    let mut caches = serde_json::Map::new();
    if !active_root.is_empty() {
        let data_dir = Path::new(&active_root).join(modelvault_core::store::DATA_DIR);
        caches.insert(
            "covers".into(),
            measure_dir(&data_dir.join(modelvault_core::store::COVERS_DIR)).await,
        );
        caches.insert(
            "thumbs".into(),
            measure_dir(&data_dir.join(modelvault_core::store::THUMBS_DIR)).await,
        );
        caches.insert(
            "civcache".into(),
            measure_dir(&data_dir.join(modelvault_core::store::CIVCACHE_DIR)).await,
        );
        caches.insert(
            "journal".into(),
            measure_dir(&data_dir.join(modelvault_core::store::JOURNAL_DIR)).await,
        );
        caches.insert(
            "storeFile".into(),
            file_info(&data_dir.join(modelvault_core::store::DATA_FILE)).await,
        );
        caches.insert(
            "indexFile".into(),
            file_info(&data_dir.join(modelvault_core::store::INDEX_FILE)).await,
        );
    }
    let maintenance_state = app
        .state::<AppState>()
        .maintenance
        .current_kind()
        .map(|kind| {
            json!({
                "kind": kind,
                "root": Value::Null,
                "startedAt": now_ms(),
            })
        });
    let mut settings_for_report = settings;
    // 诊断报告包含完整合并设置（与旧实现一致；脱敏在导出时执行）
    if let Some(obj) = settings_for_report.as_object_mut() {
        obj.entry("modelsFolder".to_string()).or_insert(json!(""));
    }
    json!({
        "format": DIAGNOSTICS_FORMAT,
        "version": DIAGNOSTICS_VERSION,
        "createdAt": iso_now(),
        "app": {
            "name": "ModelVault",
            "version": platform::app_version(),
            "electron": "",
            "chrome": "",
            "node": "",
            "platform": platform::platform_name(),
            "arch": platform::system_info::arch_name(),
            "osRelease": platform::system_info::os_version(),
            "locale": platform::system_info::locale(),
        },
        "activeLibrary": active_root,
        "libraries": libraries,
        "settings": settings_for_report,
        "metadata": meta_summary,
        "caches": Value::Object(caches),
        "maintenance": maintenance_state,
        "privacy": {
            "note": "诊断包含版本环境、设置摘要、模型数量/体积与最近日志。导出时可选「脱敏导出」：模型库路径、用户目录与用户名会被替换为占位符。不包含模型文件内容与封面图片。",
        },
    })
}

fn collect_sensitive_paths(report: &Value) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    let mut push = |p: &str| {
        if !p.is_empty() && !paths.iter().any(|x| x == p) {
            paths.push(p.to_string());
        }
    };
    if let Some(active) = report.get("activeLibrary").and_then(|v| v.as_str()) {
        push(active);
    }
    if let Some(libs) = report.get("libraries").and_then(|v| v.as_array()) {
        for lib in libs {
            if let Some(root) = lib.get("root").and_then(|v| v.as_str()) {
                push(root);
            }
        }
    }
    if let Some(settings) = report.get("settings") {
        if let Some(folder) = settings.get("modelsFolder").and_then(|v| v.as_str()) {
            push(folder);
        }
        if let Some(folders) = settings.get("modelsFolders").and_then(|v| v.as_array()) {
            for folder in folders {
                if let Some(text) = folder.as_str() {
                    push(text);
                }
            }
        }
    }
    paths
}

fn replace_case_insensitive(text: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return text.to_string();
    }
    let lower_text = text.to_lowercase();
    let lower_needle = needle.to_lowercase();
    if !lower_text.contains(&lower_needle) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    // 按字节匹配（needle 为路径文本，ASCII/UTF-8 均按小写字符串的字节边界推进需谨慎；
    // 用字符向量实现大小写不敏感替换，避免 UTF-8 边界问题）
    let text_chars: Vec<(usize, char)> = text.char_indices().collect();
    let needle_lower_chars: Vec<char> = needle.to_lowercase().chars().collect();
    if needle_lower_chars.is_empty() {
        return text.to_string();
    }
    let mut i = 0usize;
    while i < text_chars.len() {
        let mut matched = true;
        if i + needle_lower_chars.len() <= text_chars.len() {
            for (offset, expected) in needle_lower_chars.iter().enumerate() {
                let (_, ch) = text_chars[i + offset];
                let lower: Vec<char> = ch.to_lowercase().collect();
                if lower.len() != 1 || lower[0] != *expected {
                    matched = false;
                    break;
                }
            }
        } else {
            matched = false;
        }
        if matched {
            out.push_str(replacement);
            i += needle_lower_chars.len();
            cursor = i;
        } else {
            out.push(text_chars[i].1);
            i += 1;
            cursor = i;
        }
    }
    let _ = cursor;
    out
}

fn redact_text(text: &str, report: &Value, home_dir: &str) -> String {
    let mut out = text.to_string();
    for path in collect_sensitive_paths(report) {
        out = replace_case_insensitive(&out, &path, "<library>");
    }
    if !home_dir.is_empty() {
        out = replace_case_insensitive(&out, home_dir, "<home>");
    }
    // 兜底：/Users/<name> 或 \Users\<name>
    let chars: Vec<char> = out.chars().collect();
    let mut result = String::with_capacity(out.len());
    let mut i = 0usize;
    while i < chars.len() {
        if (chars[i] == '/' || chars[i] == '\\') && i + 6 < chars.len() {
            let slice: String = chars[i + 1..(i + 6).min(chars.len())]
                .iter()
                .collect::<String>()
                .to_lowercase();
            if slice == "users"
                && i + 7 < chars.len()
                && (chars[i + 6] == '/' || chars[i + 6] == '\\')
            {
                result.push(chars[i]);
                result.push_str("Users\\");
                result.push_str("<user>");
                let mut j = i + 7;
                while j < chars.len()
                    && !matches!(
                        chars[j],
                        '\\' | '/' | '"' | '\'' | ':' | '|' | '<' | '>' | '?' | '*'
                    )
                    && !chars[j].is_whitespace()
                {
                    j += 1;
                }
                i = j;
                continue;
            }
        }
        result.push(chars[i]);
        i += 1;
    }
    result
}

fn redact_report(report: &Value) -> Value {
    let mut clone = report.clone();
    if let Some(obj) = clone.as_object_mut() {
        if obj
            .get("activeLibrary")
            .and_then(|v| v.as_str())
            .map(|s| !s.is_empty())
            .unwrap_or(false)
        {
            obj.insert("activeLibrary".into(), json!("<library>"));
        }
        if let Some(libs) = obj.get_mut("libraries").and_then(|v| v.as_array_mut()) {
            for lib in libs {
                if let Some(lib_obj) = lib.as_object_mut() {
                    if lib_obj
                        .get("root")
                        .and_then(|v| v.as_str())
                        .map(|s| !s.is_empty())
                        .unwrap_or(false)
                    {
                        lib_obj.insert("root".into(), json!("<library>"));
                    }
                }
            }
        }
        if let Some(settings) = obj.get_mut("settings").and_then(|v| v.as_object_mut()) {
            if settings
                .get("modelsFolder")
                .and_then(|v| v.as_str())
                .map(|s| !s.is_empty())
                .unwrap_or(false)
            {
                settings.insert("modelsFolder".into(), json!("<library>"));
            }
            if let Some(folders) = settings
                .get_mut("modelsFolders")
                .and_then(|v| v.as_array_mut())
            {
                for folder in folders {
                    *folder = json!("<library>");
                }
            }
        }
        if let Some(maintenance) = obj.get_mut("maintenance").and_then(|v| v.as_object_mut()) {
            if maintenance
                .get("root")
                .and_then(|v| v.as_str())
                .map(|s| !s.is_empty())
                .unwrap_or(false)
            {
                maintenance.insert("root".into(), json!("<library>"));
            }
        }
    }
    clone
}

/// `app:exportDiagnostics`
#[tauri::command]
pub async fn app_export_diagnostics(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "app:exportDiagnostics",
        payload,
        |_payload, ctx| async move {
            let report = collect_report(&ctx.app).await;
            let logs = collect_logs().await;
            let parent = ctx.app.get_webview_window("main");
            let choice = platform::dialog::show_message(
                &ctx.app,
                parent.as_ref(),
                "导出诊断包",
                "选择诊断包的隐私级别",
                Some(
                    "诊断包包含版本环境、设置摘要、库状态与最近日志。\n「脱敏导出」会隐藏模型库路径、用户目录与用户名（报告与日志一并处理），排障通常只需脱敏版本。",
                ),
                tauri_plugin_dialog::MessageDialogKind::Info,
                MessageButtons::Triple {
                    yes: "脱敏导出".to_string(),
                    no: "完整导出".to_string(),
                    cancel: "取消".to_string(),
                },
            )
            .await;
            if choice == 2 {
                return ApiResult::ok(json!({"canceled": true}));
            }
            let redacted = choice == 0;
            let home_dir = std::env::var("USERPROFILE")
                .or_else(|_| std::env::var("HOME"))
                .unwrap_or_default();
            let final_report = if redacted {
                redact_report(&report)
            } else {
                report.clone()
            };
            let final_logs: Vec<LogEntry> = if redacted {
                logs.iter()
                    .map(|log| LogEntry {
                        name: log.name.clone(),
                        text: redact_text(&log.text, &report, &home_dir),
                    })
                    .collect()
            } else {
                logs.iter()
                    .map(|log| LogEntry {
                        name: log.name.clone(),
                        text: log.text.clone(),
                    })
                    .collect()
            };
            let default_name = format!("modelvault-diagnostics-{}.zip", utc_date());
            let picked = platform::dialog::save_file(
                &ctx.app,
                parent.as_ref(),
                "导出诊断包",
                &default_name,
                "诊断包",
                &["zip"],
            )
            .await;
            let Some(target) = picked else {
                return ApiResult::ok(json!({"canceled": true}));
            };
            let tmp = PathBuf::from(format!(
                "{}.tmp-{}-{}",
                target.to_string_lossy(),
                std::process::id(),
                now_ms()
            ));
            let report_text = serde_json::to_string_pretty(&final_report)
                .unwrap_or_else(|_| "{}".to_string());
            let write_result = (|| -> Result<(), String> {
                let mut writer = ZipWriter::new(&tmp)?;
                writer.add_bytes("diagnostics.json", report_text.as_bytes(), true)?;
                for log in &final_logs {
                    writer.add_bytes(&format!("logs/{}", log.name), log.text.as_bytes(), true)?;
                }
                writer.finish()?;
                Ok(())
            })();
            if let Err(message) = write_result {
                let _ = tokio::fs::remove_file(io_path(&tmp)).await;
                return ApiResult::err(business::business_error(format!(
                    "诊断包导出失败: {message}"
                )));
            }
            if let Ok(file) = std::fs::OpenOptions::new().read(true).open(io_path(&tmp)) {
                let _ = file.sync_all();
            }
            if let Err(err) = rename_replacing_async(&tmp, &target).await {
                let _ = tokio::fs::remove_file(io_path(&tmp)).await;
                return ApiResult::err(business::business_error(format!(
                    "诊断包导出失败: {err}"
                )));
            }
            let size_bytes = tokio::fs::metadata(io_path(&target))
                .await
                .map(|m| m.len())
                .unwrap_or(0);
            println!(
                "[ModelVault] 诊断包已导出（{}）: {}（{} 个日志 / {} 字节）",
                if redacted { "脱敏" } else { "完整" },
                target.display(),
                logs.len(),
                size_bytes
            );
            let mut out = json!({
                "ok": true,
                "path": target.to_string_lossy(),
                "sizeBytes": size_bytes,
                "logs": logs.len(),
            });
            if redacted {
                out["redacted"] = json!(true);
            }
            ApiResult::ok(out)
        },
    )
    .await
}
