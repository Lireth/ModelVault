//! 尚未迁移业务后端的旧 IPC 通道命令。
//!
//! 这些通道已完成通信层映射：命令注册、来源校验、payload schema 校验、
//! opId 取消令牌登记与统一错误结构均与已迁移通道一致；handler 显式返回
//! `E_NOT_IMPLEMENTED`（不伪造成功响应）。Electron 构建仍使用原 IPC 实现。

use serde_json::Value;
use tauri::{AppHandle, WebviewWindow};

use modelvault_ipc::result::{ApiResult, IpcError};

use crate::ipc::wrapper;

#[allow(dead_code)]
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
    // 全部 58 个旧通道均已迁移至真实业务实现；保留空清单便于后续回归登记。
}
