//! 元数据域旧通道实现（14 个）：详情保存/快捷标记/批量标记/使用轨迹/
//! 自由标签/批量标签/批量参数/全库标签重命名与移除/持久化状态/修复/右键菜单。

use std::collections::HashMap;

use serde_json::{json, Map, Value};
use tauri::{AppHandle, Manager, WebviewWindow};

use modelvault_ipc::result::{codes, ApiResult, IpcError};

use crate::business;
use crate::ipc::wrapper;
use crate::state::AppState;

const MAX_TAGS: usize = 20;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn business_err(message: impl Into<String>) -> IpcError {
    IpcError::new(codes::BUSINESS, message)
}

/// 快捷标记增量（与旧 normalizeFlagsPatch 对齐）。
fn normalize_flags_patch(payload: &Map<String, Value>) -> Result<Map<String, Value>, IpcError> {
    let mut patch = Map::new();
    if let Some(value) = payload.get("favorite") {
        let Some(flag) = value.as_bool() else {
            return Err(business_err("无效的收藏状态"));
        };
        patch.insert("favorite".into(), json!(flag));
    }
    if let Some(value) = payload.get("nsfw") {
        let Some(flag) = value.as_bool() else {
            return Err(business_err("无效的 NSFW 状态"));
        };
        patch.insert("nsfw".into(), json!(flag));
    }
    if let Some(value) = payload.get("rating") {
        let valid = value.as_i64().filter(|n| (0..=5).contains(n));
        let Some(rating) = valid else {
            return Err(business_err("评分需为 0-5 的整数"));
        };
        patch.insert("rating".into(), json!(rating));
    }
    if patch.is_empty() {
        return Err(business_err("无有效的更新字段"));
    }
    Ok(patch)
}

fn existing_or_empty(meta: Option<Value>) -> Map<String, Value> {
    meta.and_then(|v| match v {
        Value::Object(map) => Some(map),
        _ => None,
    })
    .unwrap_or_default()
}

/// `models:saveModelData`
#[tauri::command]
pub async fn models_save_model_data(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:saveModelData",
        payload,
        |payload, ctx| async move {
            let id = match business::check_model_id(payload.get("id").and_then(|v| v.as_str())) {
                Ok(id) => id,
                Err(err) => return ApiResult::err(err),
            };
            let state = ctx.app.state::<crate::state::AppState>();
            let mut meta_store = state.meta.lock().await;
            let mut merged = existing_or_empty(meta_store.get_model_meta(&id));
            if let Some(value) = payload.get("alias") {
                if value.is_string() {
                    merged.insert("alias".into(), value.clone());
                }
            }
            if let Some(value) = payload.get("params") {
                merged.insert("params".into(), value.clone());
            }
            if let Some(value) = payload.get("note") {
                if value.is_string() {
                    merged.insert("note".into(), value.clone());
                    merged.insert("noteSource".into(), json!(""));
                }
            }
            if let Some(value) = payload.get("subCategory") {
                if value.is_string() {
                    merged.insert("subCategory".into(), value.clone());
                }
            }
            if let Some(value) = payload.get("triggerWords") {
                if value.is_string() {
                    merged.insert("triggerWords".into(), value.clone());
                    merged.insert("triggerWordsSource".into(), json!(""));
                }
            }
            let Some(meta) = meta_store.set_model_meta(&id, &Value::Object(merged)) else {
                return ApiResult::err(business_err(
                    "模型元数据保存失败（模型需位于当前模型根目录内）",
                ));
            };
            meta_store.save_delta_now().await;
            println!("[ModelVault] 模型元数据已保存: {id}");
            ApiResult::ok(json!({ "meta": meta }))
        },
    )
    .await
}

/// `models:setMetaFlags`
#[tauri::command]
pub async fn models_set_meta_flags(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:setMetaFlags",
        payload,
        |payload, ctx| async move {
            let id = match business::check_model_id(payload.get("id").and_then(|v| v.as_str())) {
                Ok(id) => id,
                Err(err) => return ApiResult::err(err),
            };
            let patch = match normalize_flags_patch(&payload) {
                Ok(patch) => patch,
                Err(err) => return ApiResult::err(err),
            };
            let state = ctx.app.state::<crate::state::AppState>();
            let mut meta_store = state.meta.lock().await;
            let mut merged = existing_or_empty(meta_store.get_model_meta(&id));
            for (key, value) in patch {
                merged.insert(key, value);
            }
            let Some(meta) = meta_store.set_model_meta(&id, &Value::Object(merged)) else {
                return ApiResult::err(business_err("保存失败（模型需位于当前模型根目录内）"));
            };
            meta_store.save_delta_now().await;
            ApiResult::ok(json!({ "meta": meta }))
        },
    )
    .await
}

/// `models:setMetaFlagsBulk`
#[tauri::command]
pub async fn models_set_meta_flags_bulk(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:setMetaFlagsBulk",
        payload,
        |payload, ctx| async move {
            let Some(ids) = payload.get("ids").and_then(|v| v.as_array()) else {
                return ApiResult::err(business_err("缺少待更新的模型"));
            };
            if ids.is_empty() {
                return ApiResult::err(business_err("缺少待更新的模型"));
            }
            let patch = match normalize_flags_patch(&payload) {
                Ok(patch) => patch,
                Err(err) => return ApiResult::err(err),
            };
            let mut seen = std::collections::HashSet::new();
            let mut unique_ids: Vec<String> = Vec::new();
            for item in ids {
                if let Some(id) = item.as_str() {
                    if seen.insert(id.to_string()) {
                        unique_ids.push(id.to_string());
                    }
                }
            }
            let state = ctx.app.state::<crate::state::AppState>();
            let mut meta_store = state.meta.lock().await;
            let entries: Vec<(String, Value)> = unique_ids
                .iter()
                .map(|id| {
                    let mut merged = existing_or_empty(meta_store.get_model_meta(id));
                    for (key, value) in &patch {
                        merged.insert(key.clone(), value.clone());
                    }
                    (id.clone(), Value::Object(merged))
                })
                .collect();
            let (updated, failed) = meta_store.set_model_meta_many(&entries);
            if !updated.is_empty() {
                meta_store.save_delta_now().await;
            }
            let updated_json: Vec<Value> = updated
                .into_iter()
                .map(|(id, meta)| {
                    json!({
                        "id": id,
                        "favorite": meta.get("favorite").and_then(|v| v.as_bool()).unwrap_or(false),
                        "nsfw": meta.get("nsfw").and_then(|v| v.as_bool()) == Some(true),
                        "rating": meta.get("rating").cloned().unwrap_or(json!(0)),
                    })
                })
                .collect();
            let failed_json: Vec<Value> = failed
                .into_iter()
                .map(|(id, error)| json!({"id": id, "error": error}))
                .collect();
            ApiResult::ok(json!({"updated": updated_json, "failed": failed_json}))
        },
    )
    .await
}

/// `models:recordModelOpen`
#[tauri::command]
pub async fn models_record_model_open(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:recordModelOpen",
        payload,
        |payload, ctx| async move {
            let (id, _root) = match business::check_model_id_in_root(
                &ctx.app,
                payload.get("id").and_then(|v| v.as_str()),
            )
            .await
            {
                Ok(value) => value,
                Err(err) => return ApiResult::err(err),
            };
            let state = ctx.app.state::<crate::state::AppState>();
            let mut meta_store = state.meta.lock().await;
            let mut merged = existing_or_empty(meta_store.get_model_meta(&id));
            let prev_count = merged
                .get("openCount")
                .and_then(|v| v.as_i64())
                .filter(|n| *n > 0)
                .unwrap_or(0);
            merged.insert("lastOpenedAt".into(), json!(now_ms()));
            merged.insert("openCount".into(), json!(prev_count + 1));
            let Some(meta) = meta_store.set_model_meta(&id, &Value::Object(merged)) else {
                return ApiResult::err(business_err(
                    "使用记录保存失败（模型需位于当前模型根目录内）",
                ));
            };
            meta_store.save_delta_now().await;
            ApiResult::ok(json!({
                "meta": {
                    "lastOpenedAt": meta.get("lastOpenedAt").cloned().unwrap_or(json!(0)),
                    "openCount": meta.get("openCount").cloned().unwrap_or(json!(0)),
                }
            }))
        },
    )
    .await
}

/// `models:setModelTags`
#[tauri::command]
pub async fn models_set_model_tags(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:setModelTags",
        payload,
        |payload, ctx| async move {
            let (id, _root) = match business::check_model_id_in_root(
                &ctx.app,
                payload.get("id").and_then(|v| v.as_str()),
            )
            .await
            {
                Ok(value) => value,
                Err(err) => return ApiResult::err(err),
            };
            let Some(tags) = payload.get("tags").and_then(|v| v.as_array()) else {
                return ApiResult::err(business_err("无效的标签列表"));
            };
            if tags.len() > MAX_TAGS {
                return ApiResult::err(business_err(format!("标签最多 {MAX_TAGS} 个")));
            }
            let state = ctx.app.state::<crate::state::AppState>();
            let mut meta_store = state.meta.lock().await;
            let mut merged = existing_or_empty(meta_store.get_model_meta(&id));
            merged.insert("tags".into(), Value::Array(tags.clone()));
            let Some(meta) = meta_store.set_model_meta(&id, &Value::Object(merged)) else {
                return ApiResult::err(business_err("标签保存失败（模型需位于当前模型根目录内）"));
            };
            meta_store.save_delta_now().await;
            ApiResult::ok(json!({ "meta": meta }))
        },
    )
    .await
}

/// `models:setModelTagsBulk`
#[tauri::command]
pub async fn models_set_model_tags_bulk(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:setModelTagsBulk",
        payload,
        |payload, ctx| async move {
            let Some(items) = payload.get("items").and_then(|v| v.as_array()) else {
                return ApiResult::err(business_err("缺少待更新的模型"));
            };
            if items.is_empty() {
                return ApiResult::err(business_err("缺少待更新的模型"));
            }
            let root = match ctx.app.state::<crate::state::AppState>().current_root() {
                Some(root) => root,
                None => return ApiResult::err(business_err("模型不在当前根目录内")),
            };
            let mut failed: Vec<Value> = Vec::new();
            let mut tags_by_id: Vec<(String, Value)> = Vec::new();
            let mut order: HashMap<String, usize> = HashMap::new();
            for item in items {
                let Some(obj) = item.as_object() else {
                    continue;
                };
                let raw_id = obj.get("id").and_then(|v| v.as_str());
                let invalid = match raw_id {
                    Some(id) if !id.is_empty() => {
                        if modelvault_core::paths::relative_within(std::path::Path::new(id), &root)
                            .is_none()
                        {
                            Some("模型不在当前根目录内")
                        } else {
                            None
                        }
                    }
                    _ => Some("无效的模型标识"),
                };
                if let Some(message) = invalid {
                    failed.push(json!({
                        "id": raw_id.unwrap_or(""),
                        "error": message,
                    }));
                    continue;
                }
                let id = raw_id.unwrap_or("").to_string();
                let Some(tags) = obj.get("tags").and_then(|v| v.as_array()) else {
                    failed.push(json!({"id": id, "error": "无效的标签列表"}));
                    continue;
                };
                if tags.len() > MAX_TAGS {
                    failed.push(json!({"id": id, "error": format!("标签最多 {MAX_TAGS} 个")}));
                    continue;
                }
                let value = Value::Array(tags.clone());
                match order.get(&id) {
                    Some(idx) => tags_by_id[*idx].1 = value,
                    None => {
                        order.insert(id.clone(), tags_by_id.len());
                        tags_by_id.push((id, value));
                    }
                }
            }
            let state = ctx.app.state::<crate::state::AppState>();
            let mut meta_store = state.meta.lock().await;
            let entries: Vec<(String, Value)> = tags_by_id
                .into_iter()
                .map(|(id, tags)| {
                    let mut merged = existing_or_empty(meta_store.get_model_meta(&id));
                    merged.insert("tags".into(), tags);
                    (id, Value::Object(merged))
                })
                .collect();
            let (updated, store_failed) = meta_store.set_model_meta_many(&entries);
            if !updated.is_empty() {
                meta_store.save_delta_now().await;
            }
            let updated_json: Vec<Value> = updated
                .into_iter()
                .map(|(id, meta)| {
                    json!({
                        "id": id,
                        "tags": meta.get("tags").cloned().unwrap_or_else(|| json!([])),
                    })
                })
                .collect();
            for (id, error) in store_failed {
                failed.push(json!({"id": id, "error": error}));
            }
            ApiResult::ok(json!({"updated": updated_json, "failed": failed}))
        },
    )
    .await
}

/// `models:setModelParamsBulk`
#[tauri::command]
pub async fn models_set_model_params_bulk(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:setModelParamsBulk",
        payload,
        |payload, ctx| async move {
            let Some(items) = payload.get("items").and_then(|v| v.as_array()) else {
                return ApiResult::err(business_err("缺少待更新的模型"));
            };
            if items.is_empty() {
                return ApiResult::err(business_err("缺少待更新的模型"));
            }
            let mut patches: Vec<(String, Map<String, Value>)> = Vec::new();
            let mut index_by_id: HashMap<String, usize> = HashMap::new();
            for item in items {
                let Some(obj) = item.as_object() else {
                    continue;
                };
                let Some(id) = obj
                    .get("id")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let Some(params) = obj.get("params").and_then(|v| v.as_object()) else {
                    continue;
                };
                if params.is_empty() {
                    continue;
                }
                match index_by_id.get(id) {
                    Some(idx) => patches[*idx].1 = params.clone(),
                    None => {
                        index_by_id.insert(id.to_string(), patches.len());
                        patches.push((id.to_string(), params.clone()));
                    }
                }
            }
            if patches.is_empty() {
                return ApiResult::err(business_err("缺少有效的推荐参数"));
            }
            let state = ctx.app.state::<crate::state::AppState>();
            let mut meta_store = state.meta.lock().await;
            let entries: Vec<(String, Value)> = patches
                .into_iter()
                .map(|(id, patch)| {
                    let mut merged = existing_or_empty(meta_store.get_model_meta(&id));
                    let mut current = merged
                        .get("params")
                        .and_then(|v| v.as_object())
                        .cloned()
                        .unwrap_or_default();
                    for (key, value) in patch {
                        current.insert(key, value);
                    }
                    merged.insert("params".into(), Value::Object(current));
                    (id, Value::Object(merged))
                })
                .collect();
            let (updated, store_failed) = meta_store.set_model_meta_many(&entries);
            if !updated.is_empty() {
                meta_store.save_delta_now().await;
            }
            let updated_json: Vec<Value> = updated
                .into_iter()
                .map(|(id, meta)| {
                    json!({
                        "id": id,
                        "params": meta.get("params").cloned().unwrap_or(Value::Null),
                    })
                })
                .collect();
            let failed_json: Vec<Value> = store_failed
                .into_iter()
                .map(|(id, error)| json!({"id": id, "error": error}))
                .collect();
            ApiResult::ok(json!({"updated": updated_json, "failed": failed_json}))
        },
    )
    .await
}

fn check_tag_name(tag: Option<&str>) -> Result<String, IpcError> {
    match tag {
        Some(text) if !text.trim().is_empty() => Ok(text.to_string()),
        _ => Err(business_err("标签名称不能为空")),
    }
}

/// `models:renameTag`
#[tauri::command]
pub async fn models_rename_tag(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:renameTag",
        payload,
        |payload, ctx| async move {
            let from = match check_tag_name(payload.get("from").and_then(|v| v.as_str())) {
                Ok(v) => v,
                Err(err) => return ApiResult::err(err),
            };
            let to = match check_tag_name(payload.get("to").and_then(|v| v.as_str())) {
                Ok(v) => v,
                Err(err) => return ApiResult::err(err),
            };
            if from == to {
                return ApiResult::ok(json!({"changed": 0}));
            }
            let state = ctx.app.state::<crate::state::AppState>();
            let mut meta_store = state.meta.lock().await;
            let map = meta_store.get_meta_map_by_abs_path();
            let mut changed = 0usize;
            for (id, meta) in map {
                let has_from = meta
                    .get("tags")
                    .and_then(|v| v.as_array())
                    .map(|tags| tags.iter().any(|t| t.as_str() == Some(from.as_str())))
                    .unwrap_or(false);
                if !has_from {
                    continue;
                }
                let mut updated = existing_or_empty(Some(meta));
                if let Some(tags) = updated.get("tags").and_then(|v| v.as_array()) {
                    let new_tags: Vec<Value> = tags
                        .iter()
                        .map(|tag| {
                            if tag.as_str() == Some(from.as_str()) {
                                Value::String(to.clone())
                            } else {
                                tag.clone()
                            }
                        })
                        .collect();
                    updated.insert("tags".into(), Value::Array(new_tags));
                }
                if meta_store
                    .set_model_meta(&id, &Value::Object(updated))
                    .is_some()
                {
                    changed += 1;
                }
            }
            if changed > 0 {
                meta_store.flush().await;
                println!("[ModelVault] 全库标签重命名: {from} -> {to}（{changed} 个模型）");
            }
            ApiResult::ok(json!({"changed": changed}))
        },
    )
    .await
}

/// `models:removeTag`
#[tauri::command]
pub async fn models_remove_tag(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:removeTag",
        payload,
        |payload, ctx| async move {
            let tag = match check_tag_name(payload.get("tag").and_then(|v| v.as_str())) {
                Ok(v) => v,
                Err(err) => return ApiResult::err(err),
            };
            let state = ctx.app.state::<crate::state::AppState>();
            let mut meta_store = state.meta.lock().await;
            let map = meta_store.get_meta_map_by_abs_path();
            let mut changed = 0usize;
            for (id, meta) in map {
                let has_tag = meta
                    .get("tags")
                    .and_then(|v| v.as_array())
                    .map(|tags| tags.iter().any(|t| t.as_str() == Some(tag.as_str())))
                    .unwrap_or(false);
                if !has_tag {
                    continue;
                }
                let mut updated = existing_or_empty(Some(meta));
                if let Some(tags) = updated.get("tags").and_then(|v| v.as_array()) {
                    let new_tags: Vec<Value> = tags
                        .iter()
                        .filter(|t| t.as_str() != Some(tag.as_str()))
                        .cloned()
                        .collect();
                    updated.insert("tags".into(), Value::Array(new_tags));
                }
                if meta_store
                    .set_model_meta(&id, &Value::Object(updated))
                    .is_some()
                {
                    changed += 1;
                }
            }
            if changed > 0 {
                meta_store.flush().await;
                println!("[ModelVault] 全库标签移除: {tag}（{changed} 个模型）");
            }
            ApiResult::ok(json!({"changed": changed}))
        },
    )
    .await
}

/// `models:persistenceStatus`
#[tauri::command]
pub async fn models_persistence_status(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:persistenceStatus",
        payload,
        |_payload, ctx| async move {
            let state = ctx.app.state::<crate::state::AppState>();
            let meta = state.meta.lock().await;
            ApiResult::ok(meta.persistence_status().to_json())
        },
    )
    .await
}

/// `models:repairMetaStore`
#[tauri::command]
pub async fn models_repair_meta_store(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:repairMetaStore",
        payload,
        |_payload, ctx| async move {
            let state = ctx.app.state::<crate::state::AppState>();
            let mut meta = state.meta.lock().await;
            match meta.repair().await {
                Ok(value) => ApiResult::ok(value),
                Err(message) => ApiResult::err(business_err(message)),
            }
        },
    )
    .await
}

fn param_summary_from_meta(params: Option<&Value>) -> String {
    let Some(obj) = params.and_then(|v| v.as_object()) else {
        return String::new();
    };
    let mut parts: Vec<String> = Vec::new();
    if let Some(steps) = obj.get("steps").and_then(|v| v.as_f64()) {
        if steps.is_finite() {
            parts.push(format!("Steps: {}", steps as i64));
        }
    }
    let cfg_min = obj.get("cfgMin").and_then(|v| v.as_f64());
    let cfg_max = obj.get("cfgMax").and_then(|v| v.as_f64());
    match (cfg_min, cfg_max) {
        (Some(min), Some(max)) if min != max => parts.push(format!("CFG: {min}~{max}")),
        (Some(min), _) => parts.push(format!("CFG: {min}")),
        (None, Some(max)) => parts.push(format!("CFG: {max}")),
        _ => {}
    }
    if let Some(sampler) = obj
        .get("sampler")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("Sampler: {sampler}"));
    }
    if let Some(scheduler) = obj
        .get("scheduler")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("Scheduler: {scheduler}"));
    }
    if let (Some(res_min), Some(res_max)) = (
        obj.get("resMin").and_then(|v| v.as_f64()),
        obj.get("resMax").and_then(|v| v.as_f64()),
    ) {
        parts.push(format!("Size: {}x{}", res_min as i64, res_max as i64));
    }
    parts.join(", ")
}

/// `models:popupMenu`（原生右键上下文菜单；动作经 `models:menuAction` 回传）
#[tauri::command]
pub async fn models_popup_menu(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    let popup_window = window.clone();
    wrapper::execute(
        app,
        window,
        "models:popupMenu",
        payload,
        |payload, ctx| async move {
            use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};

            let id = payload.get("id").and_then(|v| v.as_str());
            let (id, _root) =
                match business::check_model_id_in_root_real(&ctx.app, id, "模型不在当前根目录内")
                    .await
                {
                    Ok(value) => value,
                    Err(err) => return ApiResult::err(err),
                };
            let meta = {
                let state = ctx.app.state::<AppState>();
                let store = state.meta.lock().await;
                store.get_model_meta(&id).unwrap_or_else(|| json!({}))
            };
            let param_summary = param_summary_from_meta(meta.get("params"));
            let trigger_words = meta
                .get("triggerWords")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let is_favorite = meta.get("favorite").and_then(|v| v.as_bool()) == Some(true);
            let is_disabled = id.to_lowercase().ends_with(".disabled");
            {
                let state = ctx.app.state::<AppState>();
                let mut target = state
                    .popup_target
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                *target = Some(id.clone());
            }
            let build = || -> Result<Menu<tauri::Wry>, String> {
                let menu = Menu::new(&ctx.app).map_err(|err| err.to_string())?;
                let add = |id: &str, label: &str| -> Result<(), String> {
                    let item = MenuItem::with_id(&ctx.app, id, label, true, None::<&str>)
                        .map_err(|err| err.to_string())?;
                    menu.append(&item).map_err(|err| err.to_string())
                };
                add("ctx:openDetail", "打开详情")?;
                add("ctx:reveal", "打开所在文件夹")?;
                add("ctx:copyPath", "复制文件路径")?;
                if !param_summary.is_empty() {
                    add("ctx:copyParams", "复制推荐参数")?;
                }
                if !trigger_words.is_empty() {
                    add("ctx:copyTriggers", "复制触发词")?;
                }
                let sep = PredefinedMenuItem::separator(&ctx.app).map_err(|err| err.to_string())?;
                menu.append(&sep).map_err(|err| err.to_string())?;
                add(
                    "ctx:toggleDisabled",
                    if is_disabled {
                        "启用此模型"
                    } else {
                        "禁用此模型"
                    },
                )?;
                add("ctx:moveModel", "移动到…")?;
                add("ctx:transferToLibrary", "移动/复制到其他库…")?;
                let sep2 =
                    PredefinedMenuItem::separator(&ctx.app).map_err(|err| err.to_string())?;
                menu.append(&sep2).map_err(|err| err.to_string())?;
                add(
                    "ctx:toggleFavorite",
                    if is_favorite {
                        "取消收藏"
                    } else {
                        "收藏"
                    },
                )?;
                add("ctx:deleteModel", "移入回收站")?;
                Ok(menu)
            };
            let menu = match build() {
                Ok(menu) => menu,
                Err(message) => {
                    return ApiResult::err(business_err(format!("打开菜单失败: {message}")));
                }
            };
            match popup_window.popup_menu(&menu) {
                Ok(()) => ApiResult::ok(json!({"ok": true})),
                Err(err) => ApiResult::err(business_err(format!("打开菜单失败: {err}"))),
            }
        },
    )
    .await
}
