//! ModelVault Tauri 2 桌面壳入口。
//!
//! 负责命令/事件注册、窗口与全局状态、单实例与退出落盘编排；全部业务能力
//! 由 `modelvault-core` / `modelvault-ipc` 承载，应用不再依赖 Electron 运行时。

pub mod business;
pub mod commands;
pub mod events;
pub mod ipc;
pub mod logger;
pub mod media;
pub mod platform;
pub mod smoke;
pub mod state;
pub mod tasks;
pub mod window;

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tauri::Manager;

use state::AppState;

/// 退出落盘流程只启动一次（防止 prevent_exit 重复触发）。
static EXIT_FLUSH_STARTED: AtomicBool = AtomicBool::new(false);
/// 退出前落盘等待上限（ms，对齐旧 quit.js FLUSH_TIMEOUT_MS）。
const EXIT_FLUSH_TIMEOUT_MS: u64 = 5_000;

/// 启动 Tauri 应用。
pub fn run() {
    logger::install_panic_hook();
    // 更新安装拉起的新实例：先等待上一实例退出（--wait-for-pid，最长 15s），
    // 再申请单实例锁，避免更新后新版本闪退（与旧 index.js 启动编排一致）。
    platform::process::wait_for_previous_instance_if_requested();

    let context = tauri::generate_context!();
    // 自定义图片协议 mvimg/civimg 必须先于 builder 构建注册
    let builder = media::protocol::register(tauri::Builder::default())
        // 单实例插件应最先注册：第二实例启动时聚焦已有主窗口后立即退出
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            logger::info("[ModelVault] 检测到第二实例启动，聚焦已有主窗口");
            window::focus_main_window(app);
        }))
        // 官方对话框/剪贴板插件仅由 Rust 侧调用，未向前端授予任何插件权限
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .manage(AppState::default())
        .manage(media::MediaRuntime::new())
        .invoke_handler(tauri::generate_handler![
            // ---- 旧 IPC 通道（58，全部注册；业务状态见 modelvault_ipc::contract） ----
            // 应用域（9）
            commands::app::app_get_info,
            commands::app::app_report_error,
            commands::update::app_check_update,
            commands::update::app_download_update,
            commands::update::app_cancel_update_download,
            commands::update::app_install_update,
            commands::app::app_open_logs,
            commands::diagnostics::app_export_diagnostics,
            commands::window::window_set_theme,
            // 存储域（6）
            commands::store::models_load_store,
            commands::store::models_open_library,
            commands::store::models_get_detail,
            commands::dialog::models_choose_folder,
            commands::dialog::models_choose_tool_dir,
            commands::library::models_cross_library_overview,
            // 设置域（1）
            commands::store::settings_update,
            // 扫描域（4）
            commands::scan::models_scan,
            commands::scan::models_partial_scan,
            commands::scan::models_cancel_scan,
            commands::files::models_import_models,
            // 元数据域（14）
            commands::meta::models_save_model_data,
            commands::meta::models_set_meta_flags,
            commands::meta::models_set_meta_flags_bulk,
            commands::meta::models_record_model_open,
            commands::meta::models_popup_menu,
            commands::library::models_transfer_to_library,
            commands::library::models_transfer_precheck,
            commands::meta::models_set_model_tags,
            commands::meta::models_set_model_tags_bulk,
            commands::meta::models_set_model_params_bulk,
            commands::meta::models_rename_tag,
            commands::meta::models_remove_tag,
            commands::meta::models_persistence_status,
            commands::meta::models_repair_meta_store,
            // 封面域（9）
            commands::covers::models_upload_cover,
            commands::covers::models_paste_cover,
            commands::covers::models_set_default_cover,
            commands::covers::models_delete_cover,
            commands::covers::models_clear_covers,
            commands::covers::models_clear_all_covers,
            commands::health::models_check_health,
            commands::health::models_repair_health,
            commands::covers::models_import_cover,
            // 文件操作域（7）
            commands::files::models_delete_model,
            commands::shell::models_reveal,
            commands::ops::models_cancel_op,
            commands::files::models_toggle_disabled,
            commands::files::models_move_model_to,
            commands::files::models_send_to_tool_dir,
            commands::files::models_organize_by_tags,
            // 备份与导出域（3）
            commands::backup::models_export_backup,
            commands::backup::models_import_backup,
            commands::dialog::models_export_model_list,
            // Civitai 域（5）
            commands::civitai::models_civitai_identify,
            commands::civitai::models_civitai_category,
            commands::civitai::models_civitai_complete,
            commands::civitai::models_civitai_import_images,
            commands::civitai::models_warmup_hash,
            // ---- 内部基础命令 ----
            commands::internal::ping,
            commands::internal::internal_runtime_info,
            commands::internal::internal_emit_test_event,
            commands::internal::internal_renderer_heartbeat,
            commands::internal::internal_smoke_report,
            // ---- 系统级能力命令（Rust 侧权限最小化，仅主窗口可调用） ----
            commands::window::window_handle_shortcut,
            commands::system::system_get_info,
            commands::system::system_clipboard_write_text,
            commands::system::system_clipboard_read_text,
            commands::system::system_clipboard_read_image,
            commands::system::system_modifier_state,
            commands::system::system_show_context_menu,
            // ---- 媒体/网络服务内部命令（缩略图缓存与 Civitai 查询） ----
            commands::media::media_get_thumb_path,
            commands::media::media_drain_thumbs,
            commands::media::media_clear_thumbs_queue,
            commands::media::media_prune_thumbs,
            commands::media::media_remove_thumbs_for_sources,
            commands::media::media_read_thumb_snapshot,
            commands::media::civitai_fetch_model_type,
            commands::media::civitai_fetch_version_by_hash,
            // ---- 新增文件系统服务命令（11） ----
            commands::fs::fs_stat,
            commands::fs::fs_read_text,
            commands::fs::fs_read_bytes,
            commands::fs::fs_write_text,
            commands::fs::fs_create_dir,
            commands::fs::fs_remove,
            commands::fs::fs_rename,
            commands::fs::fs_copy,
            commands::fs::fs_move,
            commands::fs::fs_walk,
            commands::fs::fs_cancel_op,
        ])
        .setup(|app| {
            let user_data_dir = modelvault_core::paths::user_data_dir();
            let mode = if platform::is_dev() { "dev" } else { "release" };
            logger::info(format!(
                "[ModelVault] Tauri 启动（{mode}），版本 {}，数据目录: {}",
                platform::app_version(),
                user_data_dir.display()
            ));
            // 媒体/网络运行时同步：代理、库根、Civitai 开关（协议首请求前就绪）
            let settings_snapshot = media::load_settings_sync();
            app.state::<media::MediaRuntime>()
                .apply_settings(&settings_snapshot);
            window::on_setup(app)?;
            let handle = app.handle();
            smoke::schedule_timeout(handle);
            // 事件机制基础验证：通知主窗口壳层已就绪（前端可能尚未挂载监听，
            // 兼容层同时通过 ping/runtimeInfo 主动获取状态）。
            let _ = events::emit_to_main(
                handle,
                events::INTERNAL_READY,
                serde_json::json!({
                    "version": platform::app_version(),
                    "isDev": platform::is_dev(),
                }),
            );
            commands::update::schedule_startup_update_check(handle.clone());
            tasks::schedule_auto_backup(handle.clone());
            tasks::schedule_store_error_watch(handle.clone());
            tasks::schedule_renderer_watchdog(handle.clone());
            Ok(())
        })
        .on_menu_event(|app, event| {
            // 原生上下文菜单动作回传：仅转发带 sysmenu: / ctx: 前缀的自定义菜单项
            let id = event.id().as_ref();
            if let Some(action) = id.strip_prefix("sysmenu:") {
                let _ = events::emit_to_main(
                    app,
                    "system:menuAction",
                    serde_json::json!({ "id": action }),
                );
                return;
            }
            if let Some(action) = id.strip_prefix("ctx:") {
                let target = app
                    .state::<AppState>()
                    .popup_target
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                let Some(target) = target else {
                    return;
                };
                match action {
                    "reveal" => {
                        let _ = platform::shell::show_item_in_folder(std::path::Path::new(&target));
                    }
                    "copyPath" => {
                        use tauri_plugin_clipboard_manager::ClipboardExt;
                        let _ = app.clipboard().write_text(target);
                    }
                    "copyParams" | "copyTriggers" => {
                        let app_handle = app.clone();
                        let target_for_task = target.clone();
                        let is_params = action == "copyParams";
                        tauri::async_runtime::spawn(async move {
                            use tauri_plugin_clipboard_manager::ClipboardExt;
                            let meta = {
                                let state = app_handle.state::<AppState>();
                                let store = state.meta.lock().await;
                                store.get_model_meta(&target_for_task)
                            };
                            let text = if is_params {
                                meta.as_ref()
                                    .and_then(|m| m.get("params"))
                                    .and_then(|p| {
                                        let obj = p.as_object()?;
                                        let mut parts = Vec::new();
                                        if let Some(steps) =
                                            obj.get("steps").and_then(|v| v.as_f64())
                                        {
                                            parts.push(format!("Steps: {}", steps as i64));
                                        }
                                        let cfg_min = obj.get("cfgMin").and_then(|v| v.as_f64());
                                        let cfg_max = obj.get("cfgMax").and_then(|v| v.as_f64());
                                        match (cfg_min, cfg_max) {
                                            (Some(a), Some(b)) if a != b => {
                                                parts.push(format!("CFG: {a}~{b}"))
                                            }
                                            (Some(a), _) => parts.push(format!("CFG: {a}")),
                                            (None, Some(b)) => parts.push(format!("CFG: {b}")),
                                            _ => {}
                                        }
                                        if let Some(s) = obj
                                            .get("sampler")
                                            .and_then(|v| v.as_str())
                                            .filter(|s| !s.is_empty())
                                        {
                                            parts.push(format!("Sampler: {s}"));
                                        }
                                        if let Some(s) = obj
                                            .get("scheduler")
                                            .and_then(|v| v.as_str())
                                            .filter(|s| !s.is_empty())
                                        {
                                            parts.push(format!("Scheduler: {s}"));
                                        }
                                        if let (Some(min), Some(max)) = (
                                            obj.get("resMin").and_then(|v| v.as_f64()),
                                            obj.get("resMax").and_then(|v| v.as_f64()),
                                        ) {
                                            parts.push(format!(
                                                "Size: {}x{}",
                                                min as i64, max as i64
                                            ));
                                        }
                                        Some(parts.join(", "))
                                    })
                                    .unwrap_or_default()
                            } else {
                                meta.as_ref()
                                    .and_then(|m| m.get("triggerWords"))
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string()
                            };
                            if !text.is_empty() {
                                let _ = app_handle.clipboard().write_text(text);
                            }
                        });
                    }
                    "openDetail" | "toggleDisabled" | "moveModel" | "transferToLibrary"
                    | "toggleFavorite" | "deleteModel" => {
                        let action_name = match action {
                            "openDetail" => "openDetail",
                            "toggleDisabled" => {
                                if target.to_lowercase().ends_with(".disabled") {
                                    "enableModel"
                                } else {
                                    "disableModel"
                                }
                            }
                            other => other,
                        };
                        let _ = events::emit_to_main(
                            app,
                            "models:menuAction",
                            serde_json::json!({ "id": target, "action": action_name }),
                        );
                    }
                    _ => {}
                }
            }
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { .. } = event {
                logger::info(format!("[ModelVault] 窗口关闭请求: {}", window.label()));
            }
            window::on_window_event(window, event);
        });

    let app = match builder.build(context) {
        Ok(app) => app,
        Err(err) => {
            logger::error(format!("[ModelVault] 应用启动失败: {err}"));
            platform::shell::show_error_box("模匣 启动失败", &err.to_string());
            std::process::exit(1);
        }
    };
    app.run(|app_handle, event| {
        if let tauri::RunEvent::ExitRequested { api, code, .. } = event {
            // 用户关窗/系统退出（code=None）先阻止退出，完成落盘再退出；
            // 落盘流程自身调用的 app.exit(0)（code=Some）直接放行。
            if code.is_none() && !EXIT_FLUSH_STARTED.swap(true, Ordering::SeqCst) {
                api.prevent_exit();
                let handle = app_handle.clone();
                tauri::async_runtime::spawn(async move {
                    let flushed = tokio::time::timeout(
                        Duration::from_millis(EXIT_FLUSH_TIMEOUT_MS),
                        tasks::flush_before_exit(&handle),
                    )
                    .await;
                    if flushed.is_err() {
                        logger::error(format!(
                            "[ModelVault] 退出落盘等待超过 {EXIT_FLUSH_TIMEOUT_MS}ms 仍未完成，强制退出（数据可能未完整保存）"
                        ));
                    }
                    handle.exit(0);
                });
            }
        }
    });
}

/// 获取主窗口（供命令在需要时定位窗口）。
pub fn main_window(app: &tauri::AppHandle) -> Option<tauri::WebviewWindow> {
    app.get_webview_window("main")
}
