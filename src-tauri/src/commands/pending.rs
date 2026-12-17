//! 尚未迁移业务后端的旧 IPC 通道命令。
//!
//! 这些通道已完成通信层映射：命令注册、来源校验、payload schema 校验、
//! opId 取消令牌登记与统一错误结构均与已迁移通道一致；handler 显式返回
//! `E_NOT_IMPLEMENTED`（不伪造成功响应）。Electron 构建仍使用原 IPC 实现。

use serde_json::Value;
use tauri::{AppHandle, WebviewWindow};

use modelvault_ipc::result::{ApiResult, IpcError};

use crate::ipc::wrapper;

async fn execute_pending(
    app: AppHandle,
    window: WebviewWindow,
    channel: &'static str,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        channel,
        payload,
        move |_payload, _ctx| async move {
            let reason = modelvault_ipc::contract::legacy_contract()
                .into_iter()
                .find(|item| item.channel == channel)
                .and_then(|item| item.reason)
                .unwrap_or("业务后端尚未迁移到 Rust");
            ApiResult::err(IpcError::not_implemented(channel, reason))
        },
    )
    .await
}

macro_rules! pending_commands {
    ($(($fn_name:ident, $channel:literal)),* $(,)?) => {
        $(
            #[tauri::command]
            pub async fn $fn_name(
                app: AppHandle,
                window: WebviewWindow,
                payload: Option<Value>,
            ) -> ApiResult<Value> {
                execute_pending(app, window, $channel, payload).await
            }
        )*
    };
}

pending_commands! {
    // 应用域（5）
    (app_check_update, "app:checkUpdate"),
    (app_download_update, "app:downloadUpdate"),
    (app_cancel_update_download, "app:cancelUpdateDownload"),
    (app_install_update, "app:installUpdate"),
    (app_export_diagnostics, "app:exportDiagnostics"),
    // 存储域（5）
    (models_open_library, "models:openLibrary"),
    (models_get_detail, "models:getDetail"),
    (models_choose_folder, "models:chooseFolder"),
    (models_choose_tool_dir, "models:chooseToolDir"),
    (models_cross_library_overview, "models:crossLibraryOverview"),
    // 扫描域（4）
    (models_scan, "models:scan"),
    (models_partial_scan, "models:partialScan"),
    (models_cancel_scan, "models:cancelScan"),
    (models_import_models, "models:importModels"),
    // 元数据域（14）
    (models_save_model_data, "models:saveModelData"),
    (models_set_meta_flags, "models:setMetaFlags"),
    (models_set_meta_flags_bulk, "models:setMetaFlagsBulk"),
    (models_record_model_open, "models:recordModelOpen"),
    (models_popup_menu, "models:popupMenu"),
    (models_transfer_to_library, "models:transferToLibrary"),
    (models_transfer_precheck, "models:transferPrecheck"),
    (models_set_model_tags, "models:setModelTags"),
    (models_set_model_tags_bulk, "models:setModelTagsBulk"),
    (models_set_model_params_bulk, "models:setModelParamsBulk"),
    (models_rename_tag, "models:renameTag"),
    (models_remove_tag, "models:removeTag"),
    (models_persistence_status, "models:persistenceStatus"),
    (models_repair_meta_store, "models:repairMetaStore"),
    // 封面域（9）
    (models_upload_cover, "models:uploadCover"),
    (models_paste_cover, "models:pasteCover"),
    (models_set_default_cover, "models:setDefaultCover"),
    (models_delete_cover, "models:deleteCover"),
    (models_clear_covers, "models:clearCovers"),
    (models_clear_all_covers, "models:clearAllCovers"),
    (models_check_health, "models:checkHealth"),
    (models_repair_health, "models:repairHealth"),
    (models_import_cover, "models:importCover"),
    // 文件操作域（6；cancelOp 已实现）
    (models_delete_model, "models:deleteModel"),
    (models_reveal, "models:reveal"),
    (models_toggle_disabled, "models:toggleDisabled"),
    (models_move_model_to, "models:moveModelTo"),
    (models_send_to_tool_dir, "models:sendToToolDir"),
    (models_organize_by_tags, "models:organizeByTags"),
    // 备份与导出域（3）
    (models_export_backup, "models:exportBackup"),
    (models_import_backup, "models:importBackup"),
    (models_export_model_list, "models:exportModelList"),
    // Civitai 域（5）
    (models_civitai_identify, "models:civitaiIdentify"),
    (models_civitai_category, "models:civitaiCategory"),
    (models_civitai_complete, "models:civitaiComplete"),
    (models_civitai_import_images, "models:civitaiImportImages"),
    (models_warmup_hash, "models:warmupHash"),
}
