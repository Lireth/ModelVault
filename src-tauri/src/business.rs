//! 业务命令公共编排（库根会话切换、设置同步、路径归属校验）。

use std::path::{Path, PathBuf};

use tauri::{AppHandle, Manager};

use modelvault_core::paths::{relative_within, user_data_dir};
use modelvault_core::settings::store::SettingsService;
use modelvault_ipc::result::{codes, IpcError};

use crate::media::MediaRuntime;
use crate::state::AppState;

/// 错误：业务校验失败（与旧 handler 返回 `{ error }` 形状一致）。
pub fn business_error(message: impl Into<String>) -> IpcError {
    IpcError::new(codes::BUSINESS, message)
}

/// 错误：维护操作忙。
pub fn busy_error(message: impl Into<String>) -> IpcError {
    IpcError::new(codes::BUSY, message)
}

/// 校验模型 id 非空（`checkModelId`）。
pub fn check_model_id(id: Option<&str>) -> Result<String, IpcError> {
    match id {
        Some(text) if !text.is_empty() => Ok(text.to_string()),
        _ => Err(business_error("无效的模型标识")),
    }
}

/// 校验模型 id 位于当前根目录内（`checkModelIdInRoot`）。
pub async fn check_model_id_in_root(
    app: &AppHandle,
    id: Option<&str>,
) -> Result<(String, PathBuf), IpcError> {
    let id = check_model_id(id)?;
    let root = app
        .state::<AppState>()
        .current_root()
        .ok_or_else(|| business_error("模型不在当前根目录内"))?;
    if relative_within(Path::new(&id), &root).is_none() {
        return Err(business_error("模型不在当前根目录内"));
    }
    Ok((id, root))
}

/// 读取规范化合并设置。
pub async fn load_settings() -> Result<serde_json::Value, IpcError> {
    SettingsService::load_merged()
        .await
        .map_err(|err| IpcError::new(err.code, err.message))
}

/// 同步媒体运行时根目录与代理/开关（使用实际会话根作为媒体根）。
pub fn sync_media_runtime(app: &AppHandle, settings: &serde_json::Value) {
    let runtime = app.state::<MediaRuntime>();
    runtime.apply_settings(settings);
    let root = app.state::<AppState>().current_root();
    runtime.set_current_root(root);
}

/// 更新 AppState 文件系统允许根目录集合（应用数据目录 + 已登记模型库 + 当前根）。
pub fn sync_fs_roots(app: &AppHandle, settings: &serde_json::Value) {
    let state = app.state::<AppState>();
    let mut roots: Vec<PathBuf> = vec![user_data_dir()];
    for folder in modelvault_core::settings::store::registered_folders(settings) {
        roots.push(PathBuf::from(folder));
    }
    if let Some(current) = state.current_root() {
        if !roots.iter().any(|r| r == &current) {
            roots.push(current);
        }
    }
    state.set_fs_roots(roots);
}

/// 确保指定库根的关联存储已加载（同根大小写不敏感幂等）。
pub async fn ensure_root_store(app: &AppHandle, root: &Path) -> Result<(), IpcError> {
    let state = app.state::<AppState>();
    let current = state.current_root();
    let same = current
        .as_deref()
        .map(|cur| {
            cur.to_string_lossy()
                .eq_ignore_ascii_case(&root.to_string_lossy())
        })
        .unwrap_or(false);
    if same {
        return Ok(());
    }
    {
        let mut meta = state.meta.lock().await;
        // 旧根先落盘静止，再切换并加载新根
        meta.flush().await;
        meta.load(Some(root.to_path_buf())).await;
    }
    state.set_current_root(Some(root.to_path_buf()));
    state
        .thumb_owners
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clear();
    state.warmup.clear_for_library_switch();
    app.state::<MediaRuntime>()
        .set_current_root(Some(root.to_path_buf()));
    Ok(())
}

/// 读当前根目录（未选择/离线时返回业务错误）。
pub fn current_root(app: &AppHandle) -> Result<PathBuf, IpcError> {
    app.state::<AppState>()
        .current_root()
        .ok_or_else(|| business_error("尚未选择模型库"))
}

/// 目录存在且为目录。
pub async fn is_existing_dir(path: &Path) -> bool {
    if path.as_os_str().is_empty() {
        return false;
    }
    tokio::fs::metadata(modelvault_core::paths::io_path(path))
        .await
        .map(|meta| meta.is_dir())
        .unwrap_or(false)
}

/// 破坏性操作 realpath 归属校验（`checkModelIdInRootReal`）。
pub async fn check_model_id_in_root_real(
    app: &AppHandle,
    id: Option<&str>,
    message: &str,
) -> Result<(String, PathBuf), IpcError> {
    let id = check_model_id(id)?;
    let Some(root) = app.state::<AppState>().current_root() else {
        return Err(business_error(message));
    };
    if relative_within(Path::new(&id), &root).is_none() {
        return Err(business_error(message));
    }
    let Some(real_root) = modelvault_core::paths::resolve_real_path_async(&root).await else {
        return Err(business_error(message));
    };
    if !modelvault_core::paths::is_path_real_within(Path::new(&id), &real_root).await {
        return Err(business_error(message));
    }
    Ok((id, root))
}

/// 登记缩略图延迟任务归属（源图路径 → 模型 id）。
pub fn track_thumb_owner(app: &AppHandle, model_id: &str, abs_cover: &str) {
    if abs_cover.is_empty() {
        return;
    }
    let state = app.state::<AppState>();
    let mut guard = state
        .thumb_owners
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard
        .entry(abs_cover.to_lowercase())
        .or_default()
        .insert(model_id.to_string());
}

/// 由装饰结果登记所有尚未生成缩略图的封面归属。
pub fn register_deferred_owners(app: &AppHandle, models: &[serde_json::Value]) {
    for model in models {
        let Some(id) = model.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        if let Some(covers) = model.get("covers").and_then(|v| v.as_array()) {
            for cover in covers {
                let thumb = cover
                    .get("thumbPath")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if thumb.is_empty() {
                    if let Some(path) = cover.get("path").and_then(|v| v.as_str()) {
                        track_thumb_owner(app, id, path);
                    }
                }
            }
        }
        let cover = model.get("cover").and_then(|v| v.as_str()).unwrap_or("");
        if !cover.is_empty() {
            // 仅当默认封面还未命中缩略图时登记
            let cover_url = model.get("coverUrl").and_then(|v| v.as_str()).unwrap_or("");
            let is_thumb = model
                .get("covers")
                .and_then(|v| v.as_array())
                .map(|covers| {
                    covers.iter().any(|c| {
                        c.get("path").and_then(|v| v.as_str()) == Some(cover)
                            && c.get("thumbPath")
                                .and_then(|v| v.as_str())
                                .map(|s| !s.is_empty())
                                .unwrap_or(false)
                    })
                })
                .unwrap_or(false);
            if !is_thumb && !cover_url.is_empty() {
                track_thumb_owner(app, id, cover);
            }
        }
    }
}

/// 后台生成延迟缩略图并通过 `models:thumbsReady` 推送更新。
pub fn spawn_thumb_drain(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let runtime = app.state::<MediaRuntime>();
        let root = runtime.current_root();
        let generated = runtime
            .thumbs
            .drain_deferred_thumbs(root.as_deref(), 4)
            .await;
        if generated.is_empty() {
            return;
        }
        let root_now = app.state::<AppState>().current_root();
        let root_changed = match (root.as_deref(), root_now.as_deref()) {
            (Some(a), Some(b)) => {
                modelvault_core::paths::path_key(a) != modelvault_core::paths::path_key(b)
            }
            (None, None) => false,
            _ => true,
        };
        if root_changed {
            return;
        }
        let state = app.state::<AppState>();
        let mut updates: Vec<serde_json::Value> = Vec::new();
        for item in generated {
            let thumb_url = modelvault_core::scan::to_image_url(&item.thumb_path);
            let owners = {
                let mut guard = state
                    .thumb_owners
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.remove(&item.abs_cover.to_lowercase())
            };
            if let Some(owners) = owners {
                for id in owners {
                    updates.push(serde_json::json!({
                        "id": id,
                        "coverUrl": thumb_url,
                        "coverThumb": {
                            "path": item.abs_cover,
                            "thumbPath": item.thumb_path,
                            "thumbUrl": thumb_url,
                        }
                    }));
                }
            }
        }
        if !updates.is_empty() {
            let _ = crate::events::emit_to_main(
                &app,
                "models:thumbsReady",
                serde_json::json!({ "updates": updates }),
            );
        }
    });
}

/// 封面变更后即时刷新缩略图（已缓存直接推送，否则后台 drain）。
pub async fn refresh_cover_thumbnail(app: &AppHandle, model_id: &str, abs_cover: &str) {
    if abs_cover.is_empty() {
        return;
    }
    track_thumb_owner(app, model_id, abs_cover);
    let runtime = app.state::<MediaRuntime>();
    let root = runtime.current_root();
    let thumb_path = runtime
        .thumbs
        .get_thumb_path_deferred(root.as_deref(), abs_cover)
        .await;
    if !thumb_path.is_empty() {
        let thumb_url = modelvault_core::scan::to_image_url(&thumb_path);
        let _ = crate::events::emit_to_main(
            app,
            "models:thumbsReady",
            serde_json::json!({
                "updates": [{
                    "id": model_id,
                    "coverUrl": thumb_url,
                    "coverThumb": {
                        "path": abs_cover,
                        "thumbPath": thumb_path,
                        "thumbUrl": thumb_url,
                    }
                }]
            }),
        );
    } else {
        spawn_thumb_drain(app.clone());
    }
}

/// 将可取消操作令牌桥接到网络层 `CancelToken`（返回令牌与轮询任务句柄）。
pub fn cancel_bridge(
    flag: Option<&modelvault_core::fs::CancelFlag>,
) -> (
    modelvault_core::net::CancelToken,
    Option<tauri::async_runtime::JoinHandle<()>>,
) {
    use modelvault_core::net::CancelToken;
    let token = CancelToken::new();
    let Some(flag) = flag.cloned() else {
        return (token, None);
    };
    if flag.is_cancelled() {
        token.cancel();
        return (token, None);
    }
    let token_for_task = token.clone();
    let handle = tauri::async_runtime::spawn(async move {
        loop {
            if flag.is_cancelled() {
                token_for_task.cancel();
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    });
    (token, Some(handle))
}

/// 写入引导层 `modelsFolder`（扫描成功/切库成功后的激活库提交）。
pub async fn commit_active_root(root: &Path) -> Result<serde_json::Value, IpcError> {
    let mut patch = serde_json::Map::new();
    patch.insert(
        "modelsFolder".to_string(),
        serde_json::json!(root.to_string_lossy()),
    );
    SettingsService::update(&patch)
        .await
        .map_err(|err| IpcError::new(err.code, err.message))
}
