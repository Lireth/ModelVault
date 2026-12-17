//! ModelVault Tauri 2 桌面壳入口。
//!
//! 当前阶段目标：建立命令/事件注册机制、窗口与状态基础、与 Electron 并存的
//! 启动与打包链路；业务命令按后续迁移计划逐步接入 `modelvault-core`。

pub mod commands;
pub mod events;
pub mod ipc;
pub mod platform;
pub mod state;
pub mod window;

use tauri::Manager;

use state::AppState;

/// 启动 Tauri 应用。
pub fn run() {
    let context = tauri::generate_context!();
    let builder = tauri::Builder::default()
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            // ---- 旧 IPC 通道（58，全部注册；业务状态见 modelvault_ipc::contract） ----
            // 应用域（9）
            commands::app::app_get_info,
            commands::app::app_report_error,
            commands::pending::app_check_update,
            commands::pending::app_download_update,
            commands::pending::app_cancel_update_download,
            commands::pending::app_install_update,
            commands::app::app_open_logs,
            commands::pending::app_export_diagnostics,
            commands::window::window_set_theme,
            // 存储域（6）
            commands::store::models_load_store,
            commands::pending::models_open_library,
            commands::pending::models_get_detail,
            commands::pending::models_choose_folder,
            commands::pending::models_choose_tool_dir,
            commands::pending::models_cross_library_overview,
            // 设置域（1）
            commands::store::settings_update,
            // 扫描域（4）
            commands::pending::models_scan,
            commands::pending::models_partial_scan,
            commands::pending::models_cancel_scan,
            commands::pending::models_import_models,
            // 元数据域（14）
            commands::pending::models_save_model_data,
            commands::pending::models_set_meta_flags,
            commands::pending::models_set_meta_flags_bulk,
            commands::pending::models_record_model_open,
            commands::pending::models_popup_menu,
            commands::pending::models_transfer_to_library,
            commands::pending::models_transfer_precheck,
            commands::pending::models_set_model_tags,
            commands::pending::models_set_model_tags_bulk,
            commands::pending::models_set_model_params_bulk,
            commands::pending::models_rename_tag,
            commands::pending::models_remove_tag,
            commands::pending::models_persistence_status,
            commands::pending::models_repair_meta_store,
            // 封面域（9）
            commands::pending::models_upload_cover,
            commands::pending::models_paste_cover,
            commands::pending::models_set_default_cover,
            commands::pending::models_delete_cover,
            commands::pending::models_clear_covers,
            commands::pending::models_clear_all_covers,
            commands::pending::models_check_health,
            commands::pending::models_repair_health,
            commands::pending::models_import_cover,
            // 文件操作域（7）
            commands::pending::models_delete_model,
            commands::pending::models_reveal,
            commands::ops::models_cancel_op,
            commands::pending::models_toggle_disabled,
            commands::pending::models_move_model_to,
            commands::pending::models_send_to_tool_dir,
            commands::pending::models_organize_by_tags,
            // 备份与导出域（3）
            commands::pending::models_export_backup,
            commands::pending::models_import_backup,
            commands::pending::models_export_model_list,
            // Civitai 域（5）
            commands::pending::models_civitai_identify,
            commands::pending::models_civitai_category,
            commands::pending::models_civitai_complete,
            commands::pending::models_civitai_import_images,
            commands::pending::models_warmup_hash,
            // ---- 内部基础命令 ----
            commands::internal::ping,
            commands::internal::internal_runtime_info,
            commands::internal::internal_emit_test_event,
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
            let handle = app.handle();
            let user_data_dir = modelvault_core::paths::user_data_dir();
            let mode = if platform::is_dev() { "dev" } else { "release" };
            println!(
                "[ModelVault] Tauri 启动（{mode}），数据目录: {}",
                user_data_dir.display()
            );
            window::on_setup(handle)?;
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
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { .. } = event {
                println!("[ModelVault] 窗口关闭请求: {}", window.label());
            }
        });

    builder
        .run(context)
        .expect("error while running ModelVault Tauri application");
}

/// 获取主窗口（供命令在需要时定位窗口）。
pub fn main_window(app: &tauri::AppHandle) -> Option<tauri::WebviewWindow> {
    app.get_webview_window("main")
}
