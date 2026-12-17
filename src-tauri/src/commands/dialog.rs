//! 系统对话框相关的旧 IPC 通道实现：
//! - `models:chooseFolder`：目录选择 + 写入库列表（不提前激活）；
//! - `models:chooseToolDir`：目录选择 + 写入绘画工具目录；
//! - `models:exportModelList`：保存对话框 + 原子写入导出内容。
//!
//! 对话框统一经 `platform::dialog`（官方 `tauri-plugin-dialog`，Rust 侧调用），
//! 渲染层不直接持有 dialog 插件权限。

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tauri::{AppHandle, Manager, WebviewWindow};

use modelvault_core::fs::atomic_write_file_async;
use modelvault_core::settings::store::SettingsService;
use modelvault_ipc::result::{codes, ApiResult, IpcError};

use crate::ipc::wrapper;
use crate::platform;

/// 模型清单 / 使用统计导出规格（对应旧 misc.js 的 specs 表）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportSpec {
    pub ext: &'static str,
    pub label: &'static str,
    pub dialog_title: &'static str,
    pub file_base: &'static str,
}

/// 解析导出格式与种类（未知格式返回 None，非法 kind 降级为模型清单）。
pub fn export_spec(format: &str, kind: Option<&str>) -> Option<ExportSpec> {
    let (ext, label) = match format {
        "csv" => ("csv", "CSV 文件"),
        "markdown" => ("md", "Markdown 文件"),
        "json" => ("json", "JSON 文件"),
        _ => return None,
    };
    let is_usage = kind == Some("usage");
    Some(ExportSpec {
        ext,
        label,
        dialog_title: if is_usage {
            "导出使用统计"
        } else {
            "导出模型清单"
        },
        file_base: if is_usage {
            "modelvault-usage"
        } else {
            "modelvault-models"
        },
    })
}

/// 默认导出文件名：`<fileBase>-YYYY-MM-DD.<ext>`（UTC 日期）。
pub fn default_export_file_name(spec: &ExportSpec, date: &str) -> String {
    format!("{}-{}.{}", spec.file_base, date, spec.ext)
}

/// 计算 UTC 日期 `YYYY-MM-DD`（不引入额外日期库）。
pub fn utc_date_string(now: SystemTime) -> String {
    let secs = now
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Howard Hinnant 的 days-from-civil 逆算法（公历，支持 1970 前后）。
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

fn map_settings_error(err: modelvault_core::fs::FsError) -> IpcError {
    IpcError::new(err.code, err.message)
}

/// `models:chooseFolder`
#[tauri::command]
pub async fn models_choose_folder(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:chooseFolder",
        payload,
        |_payload, ctx| async move {
            let parent = ctx.app.get_webview_window("main");
            let picked =
                platform::dialog::pick_folder(&ctx.app, parent.as_ref(), "选择模型文件夹", None)
                    .await;
            let Some(folder) = picked else {
                return ApiResult::ok(Value::Null);
            };
            let folder_text = folder.to_string_lossy().into_owned();
            // 只加入库列表（供随后扫描白名单校验），不提前激活当前库
            let settings = match SettingsService::load_merged().await {
                Ok(value) => value,
                Err(err) => return ApiResult::err(map_settings_error(err)),
            };
            let mut folders: Vec<String> = settings
                .get("modelsFolders")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| item.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let known = folders.iter().any(|f| f.eq_ignore_ascii_case(&folder_text));
            if !known {
                folders.push(folder_text.clone());
                let mut patch = serde_json::Map::new();
                patch.insert("modelsFolders".to_string(), json!(folders));
                if let Err(err) = SettingsService::update(&patch).await {
                    return ApiResult::err(map_settings_error(err));
                }
            }
            println!(
                "[ModelVault] 已选择模型目录（待扫描成功后激活）: {}",
                platform::security::sanitize_log_text(&folder_text)
            );
            ApiResult::ok(json!(folder_text))
        },
    )
    .await
}

/// `models:chooseToolDir`
#[tauri::command]
pub async fn models_choose_tool_dir(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:chooseToolDir",
        payload,
        |_payload, ctx| async move {
            let parent = ctx.app.get_webview_window("main");
            let picked = platform::dialog::pick_folder(
                &ctx.app,
                parent.as_ref(),
                "选择绘画工具模型目录（WebUI / ComfyUI）",
                None,
            )
            .await;
            let Some(tool_dir) = picked else {
                return ApiResult::ok(Value::Null);
            };
            let tool_dir_text = tool_dir.to_string_lossy().into_owned();
            let mut patch = serde_json::Map::new();
            patch.insert("toolDir".to_string(), json!(tool_dir_text));
            if let Err(err) = SettingsService::update(&patch).await {
                return ApiResult::err(map_settings_error(err));
            }
            println!(
                "[ModelVault] 绘画工具目录已设置: {}",
                platform::security::sanitize_log_text(&tool_dir_text)
            );
            ApiResult::ok(json!(tool_dir_text))
        },
    )
    .await
}

/// `models:exportModelList`
#[tauri::command]
pub async fn models_export_model_list(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:exportModelList",
        payload,
        |payload, ctx| async move {
            let format = payload.get("format").and_then(|v| v.as_str()).unwrap_or("");
            let kind = payload.get("kind").and_then(|v| v.as_str());
            let Some(spec) = export_spec(format, kind) else {
                return ApiResult::err(IpcError::validation("不支持的导出格式"));
            };
            let content = payload
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if content.len() > 32 * 1024 * 1024 {
                return ApiResult::err(IpcError::new(codes::LIMIT, "导出内容过大（上限 32MB）"));
            }
            let date = utc_date_string(SystemTime::now());
            let default_name = default_export_file_name(&spec, &date);
            let parent = ctx.app.get_webview_window("main");
            let picked = platform::dialog::save_file(
                &ctx.app,
                parent.as_ref(),
                spec.dialog_title,
                &default_name,
                spec.label,
                &[spec.ext],
            )
            .await;
            let Some(target) = picked else {
                return ApiResult::ok(json!({ "canceled": true }));
            };
            let target_text = target.to_string_lossy().into_owned();
            if let Err(err) = atomic_write_file_async(&target, content.as_bytes(), true).await {
                return ApiResult::err(IpcError::new(
                    codes::IO,
                    format!("模型清单导出失败: {}", err.message),
                ));
            }
            let size_bytes = tokio::fs::metadata(modelvault_core::paths::io_path(&target))
                .await
                .map(|meta| meta.len())
                .unwrap_or(0);
            println!(
                "[ModelVault] {}已导出: {}（{} 字节）",
                if kind == Some("usage") {
                    "使用统计"
                } else {
                    "模型清单"
                },
                platform::security::sanitize_log_text(&target_text),
                size_bytes
            );
            ApiResult::ok(json!({
                "ok": true,
                "path": target_text,
                "sizeBytes": size_bytes,
            }))
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn export_spec_matches_legacy_table() {
        let csv = export_spec("csv", None).expect("csv");
        assert_eq!(csv.ext, "csv");
        assert_eq!(csv.label, "CSV 文件");
        assert_eq!(csv.dialog_title, "导出模型清单");
        assert_eq!(csv.file_base, "modelvault-models");

        let usage = export_spec("markdown", Some("usage")).expect("usage md");
        assert_eq!(usage.ext, "md");
        assert_eq!(usage.label, "Markdown 文件");
        assert_eq!(usage.dialog_title, "导出使用统计");
        assert_eq!(usage.file_base, "modelvault-usage");

        let json_spec = export_spec("json", Some("other")).expect("json");
        assert_eq!(json_spec.ext, "json");
        assert_eq!(json_spec.dialog_title, "导出模型清单");

        assert!(export_spec("exe", None).is_none());
        assert!(export_spec("", None).is_none());
    }

    #[test]
    fn default_filename_uses_utc_date() {
        let spec = export_spec("csv", None).unwrap();
        assert_eq!(
            default_export_file_name(&spec, "2026-12-17"),
            "modelvault-models-2026-12-17.csv"
        );
    }

    #[test]
    fn utc_date_conversion_handles_known_dates() {
        assert_eq!(utc_date_string(UNIX_EPOCH), "1970-01-01");
        assert_eq!(
            utc_date_string(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            "2023-11-14"
        );
        // 闰年 2 月 29 日
        assert_eq!(
            utc_date_string(UNIX_EPOCH + Duration::from_secs(1_709_164_800)),
            "2024-02-29"
        );
    }
}
