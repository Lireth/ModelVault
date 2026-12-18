//! ModelVault Tauri 2 桌面壳入口。
//!
//! 当前阶段目标：建立命令/事件注册机制、窗口与状态基础、与 Electron 并存的
//! 启动与打包链路；业务命令按后续迁移计划逐步接入 `modelvault-core`。

pub mod commands;
pub mod events;
pub mod ipc;
pub mod media;
pub mod platform;
pub mod state;
pub mod window;

use tauri::Manager;

use state::AppState;

/// 启动 Tauri 应用。
pub fn run() {
    // 更新安装拉起的新实例：先等待上一实例退出（--wait-for-pid，最长 15s），
    // 再申请单实例锁，避免更新后新版本闪退（与旧 index.js 启动编排一致）。
    platform::process::wait_for_previous_instance_if_requested();

    let context = tauri::generate_context!();
    // 自定义图片协议 mvimg/civimg 必须先于 builder 构建注册
    let builder = media::protocol::register(tauri::Builder::default())
        // 单实例插件应最先注册：第二实例启动时聚焦已有主窗口后立即退出
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            println!("[ModelVault] 检测到第二实例启动，聚焦已有主窗口");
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
            commands::dialog::models_choose_folder,
            commands::dialog::models_choose_tool_dir,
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
            commands::shell::models_reveal,
            commands::ops::models_cancel_op,
            commands::pending::models_toggle_disabled,
            commands::pending::models_move_model_to,
            commands::pending::models_send_to_tool_dir,
            commands::pending::models_organize_by_tags,
            // 备份与导出域（3）
            commands::pending::models_export_backup,
            commands::pending::models_import_backup,
            commands::dialog::models_export_model_list,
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
            println!(
                "[ModelVault] Tauri 启动（{mode}），数据目录: {}",
                user_data_dir.display()
            );
            // 媒体/网络运行时同步：代理、库根、Civitai 开关（协议首请求前就绪）
            let settings_snapshot = media::load_settings_sync();
            app.state::<media::MediaRuntime>()
                .apply_settings(&settings_snapshot);
            window::on_setup(app)?;
            let handle = app.handle();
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
        .on_menu_event(|app, event| {
            // 原生上下文菜单动作回传：仅转发带 sysmenu: 前缀的自定义菜单项
            let id = event.id().as_ref();
            if let Some(action) = id.strip_prefix("sysmenu:") {
                let _ = events::emit_to_main(
                    app,
                    "system:menuAction",
                    serde_json::json!({ "id": action }),
                );
            }
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { .. } = event {
                println!("[ModelVault] 窗口关闭请求: {}", window.label());
            }
            window::on_window_event(window, event);
        });

    if let Err(err) = builder.run(context) {
        eprintln!("[ModelVault] 应用启动失败: {err}");
        platform::shell::show_error_box("模匣 启动失败", &err.to_string());
        std::process::exit(1);
    }
}

/// 获取主窗口（供命令在需要时定位窗口）。
pub fn main_window(app: &tauri::AppHandle) -> Option<tauri::WebviewWindow> {
    app.get_webview_window("main")
}
