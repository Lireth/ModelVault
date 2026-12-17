//! 文件系统 Commands：对接 `modelvault_core::fs::FileSystemService`，
//! 提供前端调用入口、进度事件与取消机制，并强制执行允许根目录范围校验。

use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use modelvault_core::fs::{
    CancelFlag, CopyOptions, CopyProgress, FileSystemService, FsError, FsResult, MoveOptions,
    RemoveOptions, RenameOptions, WalkOptions, WriteOptions,
};
use modelvault_core::paths::is_path_within_roots;
use modelvault_ipc::result::{ApiResult, Canceled, IpcError};

use crate::events;
use crate::ipc;
use crate::state::AppState;

/// 文本读取体积上限（防止超大响应撑爆 IPC/内存）。
const MAX_TEXT_READ_BYTES: u64 = 32 * 1024 * 1024;
/// 二进制读取体积上限（JSON 数组序列化成本较高，大文件后续走流式媒体通道）。
const MAX_BINARY_READ_BYTES: u64 = 8 * 1024 * 1024;
/// 复制/移动进度事件最小间隔（ms）。
const PROGRESS_THROTTLE_MS: u64 = 120;

fn to_ipc_error(err: FsError) -> IpcError {
    IpcError::new(err.code, err.message)
}

fn map_fs<T>(result: FsResult<T>) -> ApiResult<T> {
    match result {
        Ok(value) => ApiResult::ok(value),
        Err(err) => ApiResult::err(to_ipc_error(err)),
    }
}

fn required_string(map: &serde_json::Map<String, Value>, key: &str) -> Result<String, IpcError> {
    match map.get(key).and_then(|v| v.as_str()) {
        Some(value) if !value.is_empty() => Ok(value.to_string()),
        _ => Err(IpcError::validation(format!("{key} 缺失或无效"))),
    }
}

fn optional_string(map: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    map.get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

fn optional_bool(map: &serde_json::Map<String, Value>, key: &str, default: bool) -> bool {
    map.get(key).and_then(|v| v.as_bool()).unwrap_or(default)
}

fn optional_usize(map: &serde_json::Map<String, Value>, key: &str) -> Option<usize> {
    map.get(key).and_then(|v| v.as_u64()).map(|n| n as usize)
}

fn optional_string_vec(map: &serde_json::Map<String, Value>, key: &str) -> Vec<String> {
    map.get(key)
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.as_str())
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// 安全校验：目标路径必须落在允许根目录集合内（realpath 归属，含父级链接解析）。
async fn guard_path(state: &AppState, path: &Path, operation: &str) -> Result<(), IpcError> {
    let roots = state.allowed_fs_roots();
    if is_path_within_roots(path, &roots).await {
        Ok(())
    } else {
        Err(IpcError::new(
            "E_NOT_IN_ROOT",
            format!(
                "{operation} 已拒绝：路径不在允许的文件系统范围内（{}）",
                path.display()
            ),
        ))
    }
}

fn progress_event_payload(
    operation: &str,
    op_id: &str,
    src: &str,
    dst: &str,
    progress: &CopyProgress,
    done: bool,
) -> Value {
    json!({
        "operation": operation,
        "opId": op_id,
        "src": src,
        "dst": dst,
        "bytesCopied": progress.bytes_copied,
        "totalBytes": progress.total_bytes,
        "chunkBytes": progress.chunk_bytes,
        "done": done,
    })
}

fn emit_progress(
    app: &AppHandle,
    operation: &str,
    op_id: &str,
    src: &str,
    dst: &str,
    progress: &CopyProgress,
    done: bool,
) {
    let _ = events::emit_to_main(
        app,
        events::FS_COPY_PROGRESS,
        progress_event_payload(operation, op_id, src, dst, progress, done),
    );
}

/// `fs:stat` —— 读取文件/目录属性。
#[tauri::command]
pub async fn fs_stat(
    app: AppHandle,
    payload: Option<Value>,
) -> ApiResult<modelvault_core::fs::FileInfo> {
    let state = app.state::<AppState>();
    let map = match ipc::payload_object(payload) {
        Ok(map) => map,
        Err(err) => return ApiResult::err(err),
    };
    let path = match required_string(&map, "path") {
        Ok(path) => path,
        Err(err) => return ApiResult::err(err),
    };
    let path = Path::new(&path);
    if let Err(err) = guard_path(state.inner(), path, "fs_stat").await {
        return ApiResult::err(err);
    }
    map_fs(FileSystemService::new().stat(path).await)
}

/// `fs:readText` —— 读取 UTF-8 文本文件（带体积上限）。
#[tauri::command]
pub async fn fs_read_text(
    app: AppHandle,
    payload: Option<Value>,
) -> ApiResult<modelvault_core::fs::ReadTextResult> {
    let state = app.state::<AppState>();
    let map = match ipc::payload_object(payload) {
        Ok(map) => map,
        Err(err) => return ApiResult::err(err),
    };
    let path = match required_string(&map, "path") {
        Ok(path) => path,
        Err(err) => return ApiResult::err(err),
    };
    let path = Path::new(&path);
    if let Err(err) = guard_path(state.inner(), path, "fs_read_text").await {
        return ApiResult::err(err);
    }
    let service = FileSystemService::new();
    match service.stat(path).await {
        Ok(info) => {
            if info.size > MAX_TEXT_READ_BYTES {
                return ApiResult::err(IpcError::new(
                    "E_LIMIT",
                    format!(
                        "文本文件过大（{} 字节，上限 {} 字节）",
                        info.size, MAX_TEXT_READ_BYTES
                    ),
                ));
            }
        }
        Err(err) => return ApiResult::err(to_ipc_error(err)),
    }
    map_fs(service.read_text(path).await)
}

/// `fs:readBytes` —— 读取二进制文件（小文件场景；大文件后续走流式通道）。
#[tauri::command]
pub async fn fs_read_bytes(app: AppHandle, payload: Option<Value>) -> ApiResult<Value> {
    let state = app.state::<AppState>();
    let map = match ipc::payload_object(payload) {
        Ok(map) => map,
        Err(err) => return ApiResult::err(err),
    };
    let path = match required_string(&map, "path") {
        Ok(path) => path,
        Err(err) => return ApiResult::err(err),
    };
    let path = Path::new(&path);
    if let Err(err) = guard_path(state.inner(), path, "fs_read_bytes").await {
        return ApiResult::err(err);
    }
    let service = FileSystemService::new();
    match service.stat(path).await {
        Ok(info) => {
            if info.size > MAX_BINARY_READ_BYTES {
                return ApiResult::err(IpcError::new(
                    "E_LIMIT",
                    format!(
                        "二进制文件过大（{} 字节，上限 {} 字节）",
                        info.size, MAX_BINARY_READ_BYTES
                    ),
                ));
            }
        }
        Err(err) => return ApiResult::err(to_ipc_error(err)),
    }
    match service.read_bytes(path).await {
        Ok(bytes) => ApiResult::ok(json!({ "path": path, "size": bytes.len(), "bytes": bytes })),
        Err(err) => ApiResult::err(to_ipc_error(err)),
    }
}

/// `fs:writeText` —— 写入文本（默认原子写，支持 createDirs 开关）。
#[tauri::command]
pub async fn fs_write_text(
    app: AppHandle,
    payload: Option<Value>,
) -> ApiResult<modelvault_core::fs::FileInfo> {
    let state = app.state::<AppState>();
    let map = match ipc::payload_object(payload) {
        Ok(map) => map,
        Err(err) => return ApiResult::err(err),
    };
    let path = match required_string(&map, "path") {
        Ok(path) => path,
        Err(err) => return ApiResult::err(err),
    };
    let content = match map.get("content").and_then(|v| v.as_str()) {
        Some(content) => content.to_string(),
        None => return ApiResult::err(IpcError::validation("content 缺失或无效")),
    };
    let options = WriteOptions {
        atomic: optional_bool(&map, "atomic", true),
        create_dirs: optional_bool(&map, "createDirs", true),
    };
    let path = Path::new(&path);
    if let Err(err) = guard_path(state.inner(), path, "fs_write_text").await {
        return ApiResult::err(err);
    }
    let service = FileSystemService::new();
    if let Err(err) = service.write_text(path, &content, &options).await {
        return ApiResult::err(to_ipc_error(err));
    }
    map_fs(service.stat(path).await)
}

/// `fs:createDir` —— 创建目录（recursive 默认 true）。
#[tauri::command]
pub async fn fs_create_dir(
    app: AppHandle,
    payload: Option<Value>,
) -> ApiResult<modelvault_core::fs::FileInfo> {
    let state = app.state::<AppState>();
    let map = match ipc::payload_object(payload) {
        Ok(map) => map,
        Err(err) => return ApiResult::err(err),
    };
    let path = match required_string(&map, "path") {
        Ok(path) => path,
        Err(err) => return ApiResult::err(err),
    };
    let recursive = optional_bool(&map, "recursive", true);
    let path = Path::new(&path);
    if let Err(err) = guard_path(state.inner(), path, "fs_create_dir").await {
        return ApiResult::err(err);
    }
    let service = FileSystemService::new();
    if let Err(err) = service.create_dir(path, recursive).await {
        return ApiResult::err(to_ipc_error(err));
    }
    map_fs(service.stat(path).await)
}

/// `fs:remove` —— 删除文件/目录（目录需显式 recursive）。
#[tauri::command]
pub async fn fs_remove(app: AppHandle, payload: Option<Value>) -> ApiResult<Value> {
    let state = app.state::<AppState>();
    let map = match ipc::payload_object(payload) {
        Ok(map) => map,
        Err(err) => return ApiResult::err(err),
    };
    let path = match required_string(&map, "path") {
        Ok(path) => path,
        Err(err) => return ApiResult::err(err),
    };
    let options = RemoveOptions {
        recursive: optional_bool(&map, "recursive", false),
        missing_ok: optional_bool(&map, "missingOk", false),
    };
    let path = Path::new(&path);
    if let Err(err) = guard_path(state.inner(), path, "fs_remove").await {
        return ApiResult::err(err);
    }
    match FileSystemService::new().remove_path(path, &options).await {
        Ok(()) => ApiResult::ok(json!({ "ok": true })),
        Err(err) => ApiResult::err(to_ipc_error(err)),
    }
}

/// `fs:rename` —— 重命名/移动（overwrite 默认 false）。
#[tauri::command]
pub async fn fs_rename(
    app: AppHandle,
    payload: Option<Value>,
) -> ApiResult<modelvault_core::fs::FileInfo> {
    let state = app.state::<AppState>();
    let map = match ipc::payload_object(payload) {
        Ok(map) => map,
        Err(err) => return ApiResult::err(err),
    };
    let src = match required_string(&map, "src") {
        Ok(src) => src,
        Err(err) => return ApiResult::err(err),
    };
    let dst = match required_string(&map, "dst") {
        Ok(dst) => dst,
        Err(err) => return ApiResult::err(err),
    };
    let options = RenameOptions {
        overwrite: optional_bool(&map, "overwrite", false),
    };
    let src_path = Path::new(&src);
    let dst_path = Path::new(&dst);
    if let Err(err) = guard_path(state.inner(), src_path, "fs_rename").await {
        return ApiResult::err(err);
    }
    if let Err(err) = guard_path(state.inner(), dst_path, "fs_rename").await {
        return ApiResult::err(err);
    }
    let service = FileSystemService::new();
    if let Err(err) = service.rename_path(src_path, dst_path, &options).await {
        return ApiResult::err(to_ipc_error(err));
    }
    map_fs(service.stat(dst_path).await)
}

/// `fs:copy` —— 分块复制文件/目录，支持进度事件与 opId 取消。
#[tauri::command]
pub async fn fs_copy(app: AppHandle, payload: Option<Value>) -> ApiResult<Value> {
    let state = app.state::<AppState>();
    let map = match ipc::payload_object(payload) {
        Ok(map) => map,
        Err(err) => return ApiResult::err(err),
    };
    let src = match required_string(&map, "src") {
        Ok(src) => src,
        Err(err) => return ApiResult::err(err),
    };
    let dst = match required_string(&map, "dst") {
        Ok(dst) => dst,
        Err(err) => return ApiResult::err(err),
    };
    let options = CopyOptions {
        chunk_size: optional_usize(&map, "chunkSize").unwrap_or(CopyOptions::default().chunk_size),
        overwrite: optional_bool(&map, "overwrite", false),
        create_dirs: optional_bool(&map, "createDirs", false),
    };
    let src_path = Path::new(&src);
    let dst_path = Path::new(&dst);
    if let Err(err) = guard_path(state.inner(), src_path, "fs_copy").await {
        return ApiResult::err(err);
    }
    if let Err(err) = guard_path(state.inner(), dst_path, "fs_copy").await {
        return ApiResult::err(err);
    }
    let op_id = optional_string(&map, "opId")
        .unwrap_or_else(|| format!("fs-copy-{}", state.next_fs_op_seq()));
    let cancel = match map.get("opId").is_some() {
        true => match state.register_fs_op(&op_id) {
            Some(token) => token,
            None => {
                return ApiResult::err(IpcError::new(
                    "E_BUSY",
                    "操作令牌无效或并发文件操作已达上限",
                ))
            }
        },
        false => CancelFlag::new(),
    };

    let mut last_emit = Instant::now() - Duration::from_millis(PROGRESS_THROTTLE_MS);
    let service = FileSystemService::new();
    let result = service
        .copy_path(
            src_path,
            dst_path,
            &options,
            &cancel,
            |progress: CopyProgress| {
                let finished =
                    progress.total_bytes > 0 && progress.bytes_copied >= progress.total_bytes;
                if finished || last_emit.elapsed() >= Duration::from_millis(PROGRESS_THROTTLE_MS) {
                    last_emit = Instant::now();
                    emit_progress(&app, "copy", &op_id, &src, &dst, &progress, finished);
                }
            },
        )
        .await;

    if map.get("opId").is_some() {
        state.finish_fs_op(&op_id);
    }

    match result {
        Ok(bytes) => ApiResult::ok(json!({
            "ok": true,
            "opId": op_id,
            "src": src,
            "dst": dst,
            "bytes": bytes,
        })),
        Err(err) if err.kind == modelvault_core::fs::FsErrorKind::Canceled => {
            ApiResult::Canceled(Canceled::default())
        }
        Err(err) => ApiResult::err(to_ipc_error(err)),
    }
}

/// `fs:move` —— 移动文件/目录（同卷 rename / 不覆盖硬链接 / 跨卷复制后删源）。
#[tauri::command]
pub async fn fs_move(
    app: AppHandle,
    payload: Option<Value>,
) -> ApiResult<modelvault_core::fs::MoveOutcome> {
    let state = app.state::<AppState>();
    let map = match ipc::payload_object(payload) {
        Ok(map) => map,
        Err(err) => return ApiResult::err(err),
    };
    let src = match required_string(&map, "src") {
        Ok(src) => src,
        Err(err) => return ApiResult::err(err),
    };
    let dst = match required_string(&map, "dst") {
        Ok(dst) => dst,
        Err(err) => return ApiResult::err(err),
    };
    let options = MoveOptions {
        overwrite: optional_bool(&map, "overwrite", false),
        chunk_size: optional_usize(&map, "chunkSize").unwrap_or(MoveOptions::default().chunk_size),
        create_dirs: optional_bool(&map, "createDirs", false),
    };
    let src_path = Path::new(&src);
    let dst_path = Path::new(&dst);
    if let Err(err) = guard_path(state.inner(), src_path, "fs_move").await {
        return ApiResult::err(err);
    }
    if let Err(err) = guard_path(state.inner(), dst_path, "fs_move").await {
        return ApiResult::err(err);
    }
    let op_id = optional_string(&map, "opId")
        .unwrap_or_else(|| format!("fs-move-{}", state.next_fs_op_seq()));
    let cancel = match map.get("opId").is_some() {
        true => match state.register_fs_op(&op_id) {
            Some(token) => token,
            None => {
                return ApiResult::err(IpcError::new(
                    "E_BUSY",
                    "操作令牌无效或并发文件操作已达上限",
                ))
            }
        },
        false => CancelFlag::new(),
    };

    let mut last_emit = Instant::now() - Duration::from_millis(PROGRESS_THROTTLE_MS);
    let service = FileSystemService::new();
    let result = service
        .move_path(
            src_path,
            dst_path,
            &options,
            &cancel,
            |progress: CopyProgress| {
                let finished =
                    progress.total_bytes > 0 && progress.bytes_copied >= progress.total_bytes;
                if finished || last_emit.elapsed() >= Duration::from_millis(PROGRESS_THROTTLE_MS) {
                    last_emit = Instant::now();
                    emit_progress(&app, "move", &op_id, &src, &dst, &progress, finished);
                }
            },
        )
        .await;

    if map.get("opId").is_some() {
        state.finish_fs_op(&op_id);
    }

    match result {
        Ok(outcome) => ApiResult::ok(outcome),
        Err(err) if err.kind == modelvault_core::fs::FsErrorKind::Canceled => {
            ApiResult::Canceled(Canceled::default())
        }
        Err(err) => ApiResult::err(to_ipc_error(err)),
    }
}

/// `fs:walk` —— 有界并发目录遍历（过滤/扩展名/进度/取消）。
#[tauri::command]
pub async fn fs_walk(
    app: AppHandle,
    payload: Option<Value>,
) -> ApiResult<modelvault_core::fs::WalkResult> {
    let state = app.state::<AppState>();
    let map = match ipc::payload_object(payload) {
        Ok(map) => map,
        Err(err) => return ApiResult::err(err),
    };
    let root = match required_string(&map, "root") {
        Ok(root) => root,
        Err(err) => return ApiResult::err(err),
    };
    let defaults = WalkOptions::default();
    let options = WalkOptions {
        max_depth: optional_usize(&map, "maxDepth").unwrap_or(defaults.max_depth),
        exclude_dirs: optional_string_vec(&map, "excludeDirs"),
        extensions: optional_string_vec(&map, "extensions"),
        include_hidden: optional_bool(&map, "includeHidden", defaults.include_hidden),
        follow_symlinks: optional_bool(&map, "followSymlinks", defaults.follow_symlinks),
        concurrency: optional_usize(&map, "concurrency").unwrap_or(defaults.concurrency),
    };
    let root_path = Path::new(&root);
    if let Err(err) = guard_path(state.inner(), root_path, "fs_walk").await {
        return ApiResult::err(err);
    }
    let op_id = optional_string(&map, "opId")
        .unwrap_or_else(|| format!("fs-walk-{}", state.next_fs_op_seq()));
    let cancel = match map.get("opId").is_some() {
        true => match state.register_fs_op(&op_id) {
            Some(token) => token,
            None => {
                return ApiResult::err(IpcError::new(
                    "E_BUSY",
                    "操作令牌无效或并发文件操作已达上限",
                ))
            }
        },
        false => CancelFlag::new(),
    };
    let mut last_emit = Instant::now() - Duration::from_millis(PROGRESS_THROTTLE_MS);
    let service = FileSystemService::new();
    let result = service
        .walk_with_progress(
            root_path,
            &options,
            &cancel,
            |progress: modelvault_core::fs::WalkProgress| {
                if last_emit.elapsed() >= Duration::from_millis(PROGRESS_THROTTLE_MS) {
                    last_emit = Instant::now();
                    let _ = events::emit_to_main(
                        &app,
                        events::FS_WALK_PROGRESS,
                        json!({
                            "opId": op_id,
                            "dirsScanned": progress.dirs_scanned,
                            "filesFound": progress.files_found,
                            "currentDir": progress.current_dir,
                        }),
                    );
                }
            },
        )
        .await;
    if map.get("opId").is_some() {
        state.finish_fs_op(&op_id);
    }
    match result {
        Ok(result) => ApiResult::ok(result),
        Err(err) if err.kind == modelvault_core::fs::FsErrorKind::Canceled => {
            ApiResult::Canceled(Canceled::default())
        }
        Err(err) => ApiResult::err(to_ipc_error(err)),
    }
}

/// `fs:cancelOp` —— 取消在途文件操作（按 opId）。
#[tauri::command]
pub fn fs_cancel_op(app: AppHandle, payload: Option<Value>) -> ApiResult<Value> {
    let state = app.state::<AppState>();
    let map = match ipc::payload_object(payload) {
        Ok(map) => map,
        Err(err) => return ApiResult::err(err),
    };
    let target = match required_string(&map, "targetOpId") {
        Ok(target) => target,
        Err(err) => return ApiResult::err(err),
    };
    ApiResult::ok(json!({ "ok": state.cancel_fs_op(&target) }))
}
