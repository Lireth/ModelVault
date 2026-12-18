//! 旧 IPC 通道统一命令包装器（迁移自 `src/main/ipc/handler.js` 的 wrapHandler）。
//!
//! 所有 58 个旧通道（无论业务后端是否已迁移）统一经本模块执行：
//! 1. 来源窗口校验（仅允许 `main` 窗口，拒绝其他 WebView）；
//! 2. 顶层 `opId` 剥离与取消令牌登记（1..=128 字符；注册表满时降级为不可取消）；
//! 3. payload 结构校验（`modelvault_ipc::schema`，逐项对齐旧 shared/ipc-schema）；
//! 4. 执行 handler（返回保持旧 `{ error, code }` / `{ canceled, code }` 形状）；
//! 5. 操作结束注销取消令牌、失败/慢调用日志（携带通道名与耗时）。

use std::future::Future;
use std::time::Instant;

use serde::Serialize;
use serde_json::{Map, Value};
use tauri::{AppHandle, Manager, WebviewWindow};

use modelvault_core::fs::CancelFlag;
use modelvault_ipc::result::{codes, ApiResult, IpcError};
use modelvault_ipc::schema;

use crate::state::AppState;

/// 单次命令的上下文（后续迁移业务可读取取消令牌与 AppHandle）。
pub struct CommandContext {
    pub app: AppHandle,
    pub op_id: Option<String>,
    pub cancel: Option<CancelFlag>,
}

/// 慢调用告警阈值（ms，与旧 IPC_PERF_WARN_MS 一致）。
const SLOW_COMMAND_THRESHOLD_MS: u128 = 1000;

/// 提取并剥离顶层 `opId`；条件与旧 `extractOpSignal` 一致：
/// 仅对象载荷、非空字符串且长度 ≤128 时生效，其余字段保留交给 schema 校验。
fn extract_op_id(payload: Value) -> (Value, Option<String>) {
    let mut value = payload;
    let mut op_id = None;
    if let Value::Object(map) = &mut value {
        let valid = map
            .get("opId")
            .and_then(|v| v.as_str())
            .map(|id| !id.is_empty() && id.chars().count() <= 128)
            .unwrap_or(false);
        if valid {
            if let Some(Value::String(id)) = map.remove("opId") {
                op_id = Some(id);
            }
        }
    }
    (value, op_id)
}

/// 统一执行旧通道命令。
pub async fn execute<F, Fut, T>(
    app: AppHandle,
    caller: WebviewWindow,
    channel: &'static str,
    payload: Option<Value>,
    handler: F,
) -> ApiResult<T>
where
    F: FnOnce(Map<String, Value>, CommandContext) -> Fut,
    Fut: Future<Output = ApiResult<T>>,
    T: Serialize,
{
    let started = Instant::now();
    if caller.label() != "main" {
        eprintln!("[ModelVault][ipc] 拒绝来自非主窗口的 IPC 调用 [{channel}]");
        return ApiResult::err(IpcError::new(codes::SECURITY, "不允许的 IPC 来源"));
    }

    let raw = payload.unwrap_or(Value::Null);
    let (payload_value, op_id) = extract_op_id(raw);

    if let Err(message) = schema::validate_payload(channel, Some(&payload_value)) {
        eprintln!("[ModelVault][ipc] {channel} 入参校验失败: {message}");
        return ApiResult::err(IpcError::validation(message));
    }

    let state = app.state::<AppState>();
    let mut registered_op: Option<String> = None;
    let mut cancel: Option<CancelFlag> = None;
    if let Some(id) = op_id {
        match state.register_op(&id) {
            Some(token) => {
                registered_op = Some(id.clone());
                cancel = Some(token);
            }
            None => {
                eprintln!(
                    "[ModelVault][ipc] 可取消操作注册表已满或令牌无效，{} 本次调用不可取消",
                    channel
                );
            }
        }
    }

    let ctx = CommandContext {
        app: app.clone(),
        op_id: registered_op.clone(),
        cancel,
    };
    let map_payload = match payload_value {
        Value::Object(map) => map,
        _ => Map::new(),
    };

    let result = handler(map_payload, ctx).await;

    if let Some(id) = registered_op {
        state.finish_op(&id);
    }
    let elapsed = started.elapsed().as_millis();
    if elapsed >= SLOW_COMMAND_THRESHOLD_MS {
        crate::logger::warn(format!("[ModelVault][ipc] {channel} 慢调用（{elapsed}ms）"));
    }
    if let ApiResult::Err(err) = &result {
        crate::logger::error(format!(
            "[ModelVault][ipc] {channel} 处理失败 [{}]（耗时 {elapsed}ms）: {}",
            err.code, err.error
        ));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn extract_op_id_strips_valid_token_only() {
        let (value, op_id) = extract_op_id(json!({ "id": "a", "opId": "abc" }));
        assert_eq!(op_id.as_deref(), Some("abc"));
        assert_eq!(value, json!({ "id": "a" }));

        let (value, op_id) = extract_op_id(json!({ "id": "a", "opId": "" }));
        assert!(op_id.is_none());
        assert_eq!(value, json!({ "id": "a", "opId": "" }));

        let too_long = "x".repeat(129);
        let (value, op_id) = extract_op_id(json!({ "opId": too_long }));
        assert!(op_id.is_none());
        assert!(value.get("opId").is_some());
    }
}
