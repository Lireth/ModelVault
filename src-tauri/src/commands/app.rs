//! 应用域命令：`app:getInfo` / `app:reportError`。

use serde_json::{json, Value};

use modelvault_ipc::dto::AppInfo;
use modelvault_ipc::result::ApiResult;

use crate::platform;

/// `app:getInfo`
#[tauri::command]
pub fn app_get_info() -> ApiResult<AppInfo> {
    ApiResult::ok(AppInfo {
        name: "ModelVault".to_string(),
        version: platform::app_version().to_string(),
        // 旧字段保持存在；Tauri 版本暂以空串占位，后续统一调整“关于”页展示
        electron: String::new(),
        chrome: String::new(),
        node: String::new(),
        platform: platform::platform_name().to_string(),
        tauri: platform::app_version().to_string(),
    })
}

/// `app:reportError`
#[tauri::command]
pub fn app_report_error(payload: Option<Value>) -> ApiResult<Value> {
    let message = payload
        .as_ref()
        .and_then(|v| v.get("message"))
        .and_then(|v| v.as_str())
        .map(|s| s.chars().take(2000).collect::<String>())
        .unwrap_or_else(|| "未知渲染进程错误".to_string());
    let stack = payload
        .as_ref()
        .and_then(|v| v.get("stack"))
        .and_then(|v| v.as_str())
        .map(|s| s.chars().take(4000).collect::<String>())
        .unwrap_or_default();
    if stack.is_empty() {
        eprintln!("[ModelVault][renderer] {message}");
    } else {
        eprintln!("[ModelVault][renderer] {message}\n{stack}");
    }
    ApiResult::ok(json!({ "ok": true }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use modelvault_ipc::result::ApiResult;

    #[test]
    fn app_get_info_keeps_legacy_fields() {
        match app_get_info() {
            ApiResult::Ok(info) => {
                assert_eq!(info.name, "ModelVault");
                assert_eq!(info.version, env!("CARGO_PKG_VERSION"));
                assert_eq!(info.platform, std::env::consts::OS);
                assert!(!info.tauri.is_empty());
            }
            _ => panic!("app_get_info 应返回成功响应"),
        }
    }

    #[test]
    fn report_error_returns_ok() {
        match app_report_error(Some(json!({ "message": "unit-test", "stack": "at test" }))) {
            ApiResult::Ok(value) => assert_eq!(value.get("ok"), Some(&json!(true))),
            _ => panic!("app_report_error 应返回 ok"),
        }
    }
}
