//! 应用域命令：`app:getInfo` / `app:reportError` / `app:openLogs`。

use serde_json::{json, Value};
use tauri::{AppHandle, WebviewWindow};

use modelvault_core::paths::log_dir;
use modelvault_ipc::dto::AppInfo;
use modelvault_ipc::result::{codes, ApiResult, IpcError};

use crate::ipc::wrapper;
use crate::platform;

fn build_app_info() -> AppInfo {
    AppInfo {
        name: "ModelVault".to_string(),
        version: platform::app_version().to_string(),
        electron: String::new(),
        chrome: String::new(),
        node: String::new(),
        platform: platform::platform_name().to_string(),
        tauri: platform::app_version().to_string(),
    }
}

/// `app:getInfo`
#[tauri::command]
pub async fn app_get_info(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<AppInfo> {
    wrapper::execute(
        app,
        window,
        "app:getInfo",
        payload,
        |_payload, _ctx| async { ApiResult::ok(build_app_info()) },
    )
    .await
}

/// `app:reportError`
#[tauri::command]
pub async fn app_report_error(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "app:reportError",
        payload,
        |payload, _ctx| async move {
            let message = payload
                .get("message")
                .and_then(|v| v.as_str())
                .map(|s| s.chars().take(2000).collect::<String>())
                .unwrap_or_else(|| "未知渲染进程错误".to_string());
            let stack = payload
                .get("stack")
                .and_then(|v| v.as_str())
                .map(|s| s.chars().take(4000).collect::<String>())
                .unwrap_or_default();
            if stack.is_empty() {
                eprintln!("[ModelVault][renderer] {message}");
            } else {
                eprintln!("[ModelVault][renderer] {message}\n{stack}");
            }
            ApiResult::ok(json!({ "ok": true }))
        },
    )
    .await
}

/// `app:openLogs`
#[tauri::command]
pub async fn app_open_logs(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "app:openLogs",
        payload,
        |_payload, _ctx| async {
            let dir = log_dir();
            if let Err(err) = tokio::fs::create_dir_all(modelvault_core::paths::io_path(&dir)).await
            {
                return ApiResult::err(IpcError::new(
                    codes::IO,
                    format!("创建日志目录失败: {err}"),
                ));
            }
            match open_directory(&dir) {
                Ok(()) => ApiResult::ok(json!({ "ok": true, "path": dir.to_string_lossy() })),
                Err(err) => {
                    ApiResult::err(IpcError::new(codes::IO, format!("打开日志目录失败: {err}")))
                }
            }
        },
    )
    .await
}

fn open_directory(dir: &std::path::Path) -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer").arg(dir).spawn()?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(dir).spawn()?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open").arg(dir).spawn()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_info_keeps_legacy_fields() {
        let info = build_app_info();
        assert_eq!(info.name, "ModelVault");
        assert_eq!(info.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(info.platform, std::env::consts::OS);
        assert!(!info.tauri.is_empty());
    }
}
