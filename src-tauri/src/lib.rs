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
            commands::app::app_get_info,
            commands::app::app_report_error,
            commands::window::window_set_theme,
            commands::store::models_load_store,
            commands::store::models_choose_folder,
            commands::store::settings_update,
            commands::internal::ping,
            commands::internal::internal_runtime_info,
            commands::internal::internal_emit_test_event,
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
