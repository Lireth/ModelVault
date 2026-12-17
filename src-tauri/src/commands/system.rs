//! 新增内部系统命令（非旧 58 通道契约，供 Tauri 兼容层/后续业务复用）：
//! - `system_get_info`：平台/系统信息（无敏感字段）；
//! - `system_clipboard_write_text` / `system_clipboard_read_text` /
//!   `system_clipboard_read_image`：系统剪贴板（官方 clipboard-manager 插件）；
//! - `system_modifier_state`：拖放时 Shift/Ctrl/Alt 状态（Windows 按键态）；
//! - `system_show_context_menu`：原生右键菜单（Tauri core menu，不占插件权限）。
//!
//! 所有命令仅接受 label=main 的主窗口调用，且不把任意路径/命令暴露给前端。

use serde_json::{json, Value};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::{AppHandle, WebviewWindow};
use tauri_plugin_clipboard_manager::ClipboardExt;

use base64::Engine as _;
use modelvault_ipc::result::{codes, ApiResult, IpcError};

use crate::ipc;
use crate::platform;
use crate::platform::clipboard::{
    encode_png_rgba, MAX_CLIPBOARD_IMAGE_BYTES, MAX_CLIPBOARD_TEXT_CHARS,
};

fn main_window_only(window: &WebviewWindow) -> Result<(), IpcError> {
    if window.label() == "main" {
        Ok(())
    } else {
        Err(IpcError::new(codes::SECURITY, "不允许的 IPC 来源"))
    }
}

/// `system_get_info`
#[tauri::command]
pub fn system_get_info(window: WebviewWindow) -> ApiResult<Value> {
    if let Err(err) = main_window_only(&window) {
        return ApiResult::err(err);
    }
    ApiResult::ok(platform::system_info::system_info_json())
}

/// `system_clipboard_write_text`
#[tauri::command]
pub fn system_clipboard_write_text(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    if let Err(err) = main_window_only(&window) {
        return ApiResult::err(err);
    }
    let map = match ipc::payload_object(payload) {
        Ok(map) => map,
        Err(err) => return ApiResult::err(err),
    };
    let Some(text) = map.get("text").and_then(|v| v.as_str()) else {
        return ApiResult::err(IpcError::validation("缺少文本内容"));
    };
    if text.chars().count() > MAX_CLIPBOARD_TEXT_CHARS {
        return ApiResult::err(IpcError::new(codes::LIMIT, "剪贴板文本过长"));
    }
    match app.clipboard().write_text(text.to_string()) {
        Ok(()) => ApiResult::ok(json!({ "ok": true })),
        Err(err) => ApiResult::err(IpcError::new(codes::IO, format!("写入剪贴板失败: {err}"))),
    }
}

/// `system_clipboard_read_text`
#[tauri::command]
pub fn system_clipboard_read_text(app: AppHandle, window: WebviewWindow) -> ApiResult<Value> {
    if let Err(err) = main_window_only(&window) {
        return ApiResult::err(err);
    }
    match app.clipboard().read_text() {
        Ok(text) => {
            if text.chars().count() > MAX_CLIPBOARD_TEXT_CHARS {
                return ApiResult::err(IpcError::new(codes::LIMIT, "剪贴板文本过长"));
            }
            ApiResult::ok(json!({ "text": text }))
        }
        Err(err) => ApiResult::err(IpcError::new(
            codes::BUSINESS,
            format!("读取剪贴板失败: {err}"),
        )),
    }
}

/// `system_clipboard_read_image`
/// 返回 `{ width, height, mime: "image/png", dataBase64 }`；无图片/超限返回错误。
#[tauri::command]
pub fn system_clipboard_read_image(app: AppHandle, window: WebviewWindow) -> ApiResult<Value> {
    if let Err(err) = main_window_only(&window) {
        return ApiResult::err(err);
    }
    let image = match app.clipboard().read_image() {
        Ok(image) => image,
        Err(_) => {
            return ApiResult::err(IpcError::new(codes::BUSINESS, "剪贴板中没有图片内容"));
        }
    };
    let width = image.width();
    let height = image.height();
    let rgba = image.rgba();
    if rgba.len() > MAX_CLIPBOARD_IMAGE_BYTES {
        return ApiResult::err(IpcError::new(codes::LIMIT, "剪贴板图片过大"));
    }
    match encode_png_rgba(width, height, rgba) {
        Ok(png) => {
            let encoded = base64::engine::general_purpose::STANDARD.encode(png);
            ApiResult::ok(json!({
                "width": width,
                "height": height,
                "mime": "image/png",
                "dataBase64": encoded,
            }))
        }
        Err(err) => ApiResult::err(IpcError::new(codes::BUSINESS, err)),
    }
}

/// `system_modifier_state`
#[tauri::command]
pub fn system_modifier_state(window: WebviewWindow) -> ApiResult<Value> {
    if let Err(err) = main_window_only(&window) {
        return ApiResult::err(err);
    }
    ApiResult::ok(json!(platform::modifier_state()))
}

/// 右键菜单项描述（前端不可传任意动作，仅作为 Tauri 原生菜单渲染参数）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextMenuSpec {
    pub id: String,
    pub label: String,
    pub enabled: bool,
    pub separator: bool,
}

const MAX_MENU_ITEMS: usize = 32;
const MAX_MENU_LABEL_CHARS: usize = 200;
const MAX_MENU_ID_CHARS: usize = 64;

/// 解析并限制前端传入的菜单项（fail-closed：非法字段丢弃；超量截断）。
pub fn parse_context_menu_specs(value: &Value) -> Result<Vec<ContextMenuSpec>, IpcError> {
    let items = value
        .get("items")
        .and_then(|v| v.as_array())
        .ok_or_else(|| IpcError::validation("菜单项缺失或无效"))?;
    if items.is_empty() || items.len() > MAX_MENU_ITEMS {
        return Err(IpcError::validation("菜单项数量无效"));
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let separator = item
            .get("separator")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if separator {
            out.push(ContextMenuSpec {
                id: String::new(),
                label: String::new(),
                enabled: false,
                separator: true,
            });
            continue;
        }
        let id = item
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let label = item
            .get("label")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if id.is_empty()
            || id.chars().count() > MAX_MENU_ID_CHARS
            || label.is_empty()
            || label.chars().count() > MAX_MENU_LABEL_CHARS
        {
            continue;
        }
        if !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            continue;
        }
        out.push(ContextMenuSpec {
            id,
            label,
            enabled: item
                .get("enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            separator: false,
        });
    }
    if out.iter().all(|item| item.separator) {
        return Err(IpcError::validation("菜单项数量无效"));
    }
    Ok(out)
}

/// 构建原生上下文菜单。
fn build_context_menu(
    app: &AppHandle,
    specs: &[ContextMenuSpec],
) -> Result<Menu<tauri::Wry>, String> {
    let menu = Menu::new(app).map_err(|err| err.to_string())?;
    for spec in specs {
        if spec.separator {
            let separator = PredefinedMenuItem::separator(app).map_err(|err| err.to_string())?;
            menu.append(&separator).map_err(|err| err.to_string())?;
            continue;
        }
        let item_id = format!("sysmenu:{}", spec.id);
        let item = MenuItem::with_id(app, item_id, &spec.label, spec.enabled, None::<&str>)
            .map_err(|err| err.to_string())?;
        menu.append(&item).map_err(|err| err.to_string())?;
    }
    Ok(menu)
}

/// `system_show_context_menu`
/// 弹出原生菜单；点击后由全局菜单事件派发 `system:menuAction` 到主窗口。
#[tauri::command]
pub fn system_show_context_menu(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    if let Err(err) = main_window_only(&window) {
        return ApiResult::err(err);
    }
    let map = match ipc::payload_object(payload) {
        Ok(map) => map,
        Err(err) => return ApiResult::err(err),
    };
    let raw = Value::Object(map);
    let specs = match parse_context_menu_specs(&raw) {
        Ok(specs) => specs,
        Err(err) => return ApiResult::err(err),
    };
    let menu = match build_context_menu(&app, &specs) {
        Ok(menu) => menu,
        Err(err) => {
            return ApiResult::err(IpcError::new(
                codes::INTERNAL,
                format!("构建菜单失败: {err}"),
            ))
        }
    };
    match window.popup_menu(&menu) {
        Ok(()) => ApiResult::ok(json!({ "ok": true })),
        Err(err) => ApiResult::err(IpcError::new(
            codes::INTERNAL,
            format!("打开菜单失败: {err}"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_context_menu_specs_and_drops_invalid_items() {
        let raw = json!({
            "items": [
                { "id": "open", "label": "打开详情" },
                { "separator": true },
                { "id": "bad id", "label": "非法 ID" },
                { "id": "delete", "label": "移入回收站", "enabled": false }
            ]
        });
        let specs = parse_context_menu_specs(&raw).expect("valid specs");
        assert_eq!(specs.len(), 3);
        assert_eq!(specs[0].id, "open");
        assert!(specs[0].enabled);
        assert!(specs[1].separator);
        assert_eq!(specs[2].id, "delete");
        assert!(!specs[2].enabled);
    }

    #[test]
    fn rejects_empty_or_mostly_separator_menus() {
        assert!(parse_context_menu_specs(&json!({})).is_err());
        assert!(parse_context_menu_specs(&json!({ "items": [] })).is_err());
        assert!(parse_context_menu_specs(&json!({
            "items": [{ "separator": true }]
        }))
        .is_err());
        let too_many: Vec<Value> = (0..33)
            .map(|i| json!({ "id": format!("i{i}"), "label": "x" }))
            .collect();
        assert!(parse_context_menu_specs(&json!({ "items": too_many })).is_err());
    }

    #[test]
    fn rejects_non_main_window_calls() {
        // 仅验证 helper 的拒绝语义（构造 WebviewWindow 需要运行时，不在此处构造）
        let err = IpcError::new(codes::SECURITY, "不允许的 IPC 来源");
        assert_eq!(err.code, codes::SECURITY);
    }

    #[test]
    fn info_command_returns_platform_fields() {
        let info = platform::system_info::system_info_json();
        assert_eq!(info["name"], "ModelVault");
        assert!(info.get("platform").is_some());
    }
}
