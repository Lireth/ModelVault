//! 通用操作域命令：`models:cancelOp`（统一取消注册表，与 fs 操作共享）。

use serde_json::{json, Value};
use tauri::{AppHandle, Manager, WebviewWindow};

use modelvault_ipc::result::ApiResult;

use crate::ipc::wrapper;
use crate::state::AppState;

/// `models:cancelOp`
#[tauri::command]
pub async fn models_cancel_op(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app.clone(),
        window,
        "models:cancelOp",
        payload,
        |payload, _ctx| async move {
            let target = payload
                .get("targetOpId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let state = app.state::<AppState>();
            let ok = state.cancel_op(&target);
            ApiResult::ok(json!({ "ok": ok }))
        },
    )
    .await
}
