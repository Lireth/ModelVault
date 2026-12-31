//! 扫描结果装饰管线（对齐旧 `ipc/models/decorate.js` + `list-payload.js` +
//! `list-view.js` + `meta-display.js`）。

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::fs::{CancelFlag, FsError, FsResult};
use crate::media::image::is_valid_image_file;
use crate::media::ThumbService;
use crate::paths::io_path;
use crate::store::MetaStore;

use super::safetensors::{check_safetensors_healthy, read_safetensors_info};
use super::sidecar::{
    civitai_import_patch, find_sidecar_civitai_info, find_sidecar_preview, find_sidecar_text,
    sidecar_import_patch, stat_sidecar_set,
};

const AUTO_INFO_LIST_KEYS: &[&str] = &["title", "author", "baseModel", "triggerCandidates"];

/// 本地图片 URL（Tauri 运行时形态：Windows/WebView2 映射到 http://mvimg.localhost）。
pub fn to_image_url(file_path: &str) -> String {
    if file_path.is_empty() {
        return String::new();
    }
    format!(
        "http://mvimg.localhost/local/{}",
        percent_encode_component(file_path)
    )
}

/// 与 JS `encodeURIComponent` 一致的百分号编码。
pub fn percent_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        let ch = *byte as char;
        if ch.is_ascii_alphanumeric()
            || matches!(ch, '-' | '_' | '.' | '!' | '~' | '*' | '\'' | '(' | ')')
        {
            out.push(ch);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn json_number(value: f64) -> Value {
    if value.fract() == 0.0 && value >= i64::MIN as f64 && value <= i64::MAX as f64 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

/// meta → 展示字段统一合成（与旧 `metaDisplayFields` 字段完全一致）。
pub fn meta_display_fields(
    model: &Value,
    meta: Option<&Value>,
    base_model_override: &str,
) -> Map<String, Value> {
    let m = meta.and_then(|v| v.as_object());
    let m_str = |key: &str| -> String {
        m.and_then(|obj| obj.get(key))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    let model_str = |key: &str| -> String {
        model
            .get(key)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    let model_type = model_str("type");
    let sub_category = {
        let folder_tag = if model_type == "lora" {
            model_str("folderSubCategory")
        } else {
            String::new()
        };
        if !folder_tag.is_empty() {
            folder_tag
        } else {
            let meta_sub = m_str("subCategory");
            if !meta_sub.is_empty() {
                meta_sub
            } else if model_type == "checkpoint" {
                "base".to_string()
            } else {
                String::new()
            }
        }
    };
    let hash = {
        let meta_hash = m_str("hash");
        if !meta_hash.is_empty() {
            meta_hash
        } else {
            model_str("hash")
        }
    };
    let base_model = {
        if !base_model_override.is_empty() {
            base_model_override.to_string()
        } else {
            let meta_base = m_str("baseModel");
            if !meta_base.is_empty() {
                meta_base
            } else {
                model_str("baseModel")
            }
        }
    };
    let last_opened = m
        .and_then(|obj| obj.get("lastOpenedAt"))
        .and_then(|v| v.as_f64())
        .filter(|n| n.is_finite())
        .map(json_number)
        .or_else(|| {
            model
                .get("lastOpenedAt")
                .and_then(|v| v.as_f64())
                .filter(|n| n.is_finite())
                .map(json_number)
        })
        .unwrap_or(json!(0));
    let open_count = m
        .and_then(|obj| obj.get("openCount"))
        .and_then(|v| v.as_i64())
        .or_else(|| model.get("openCount").and_then(|v| v.as_i64()))
        .unwrap_or(0);
    let mut out = Map::new();
    out.insert("alias".into(), json!(m_str("alias")));
    out.insert("note".into(), json!(m_str("note")));
    out.insert("noteSource".into(), json!(m_str("noteSource")));
    out.insert(
        "favorite".into(),
        json!(m.and_then(|o| o.get("favorite")).and_then(|v| v.as_bool()) == Some(true)),
    );
    out.insert(
        "nsfw".into(),
        json!(m.and_then(|o| o.get("nsfw")).and_then(|v| v.as_bool()) == Some(true)),
    );
    out.insert(
        "rating".into(),
        m.and_then(|o| o.get("rating")).cloned().unwrap_or(json!(0)),
    );
    out.insert(
        "params".into(),
        m.and_then(|o| o.get("params"))
            .cloned()
            .unwrap_or(Value::Null),
    );
    out.insert(
        "tags".into(),
        m.and_then(|o| o.get("tags"))
            .cloned()
            .unwrap_or_else(|| json!([])),
    );
    out.insert("triggerWords".into(), json!(m_str("triggerWords")));
    out.insert(
        "triggerWordsSource".into(),
        json!(m_str("triggerWordsSource")),
    );
    out.insert("subCategory".into(), json!(sub_category));
    out.insert("hash".into(), json!(hash));
    out.insert("civitaiUrl".into(), json!(m_str("civitaiUrl")));
    out.insert("baseModel".into(), json!(base_model));
    out.insert("lastOpenedAt".into(), last_opened);
    out.insert("openCount".into(), json!(open_count));
    out
}

/// 容错解析相对封面路径（失败返回空串）。
pub fn resolve_cover_safe(root: &Path, cover: &str) -> String {
    if cover.is_empty() || root.as_os_str().is_empty() {
        return String::new();
    }
    let path = Path::new(cover);
    if path.is_absolute() {
        cover.to_string()
    } else {
        root.join(path).to_string_lossy().into_owned()
    }
}

/// 列表载荷瘦身（剥离详情字段，保留搜索/筛选/统计消费面）。
pub fn slim_model_for_list(model: &Value) -> Value {
    let Some(obj) = model.as_object() else {
        return model.clone();
    };
    let mut out = Map::new();
    for (key, value) in obj {
        if key == "folderSubCategory" {
            continue;
        }
        if key == "covers" {
            if let Some(covers) = value.as_array() {
                let slim: Vec<Value> = covers
                    .iter()
                    .map(|c| match c.as_object() {
                        Some(cover) => json!({
                            "rel": cover.get("rel").cloned().unwrap_or(Value::Null),
                            "path": cover.get("path").cloned().unwrap_or(Value::Null),
                            "thumbPath": cover.get("thumbPath").cloned().unwrap_or(Value::Null),
                        }),
                        None => c.clone(),
                    })
                    .collect();
                out.insert(key.clone(), Value::Array(slim));
                continue;
            }
        }
        if key == "autoInfo" {
            if let Some(auto) = value.as_object() {
                let mut slim = Map::new();
                for keep in AUTO_INFO_LIST_KEYS {
                    slim.insert(
                        (*keep).to_string(),
                        auto.get(*keep).cloned().unwrap_or(Value::Null),
                    );
                }
                out.insert(key.clone(), Value::Object(slim));
                continue;
            }
        }
        out.insert(key.clone(), value.clone());
    }
    Value::Object(out)
}

/// 批量瘦身（保持顺序）。
pub fn slim_models_for_list(models: &[Value]) -> Vec<Value> {
    models.iter().map(slim_model_for_list).collect()
}

fn omit_list_legacy_fields(model: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(obj) = model.as_object() {
        for (key, value) in obj {
            if key != "folder" {
                out.insert(key.clone(), value.clone());
            }
        }
    }
    out
}

/// 用当前内存元数据覆盖索引快照中的用户标注字段。
pub fn overlay_current_meta(models: &[Value], meta_store: &MetaStore) -> Vec<Value> {
    models
        .iter()
        .map(|model| {
            let mut merged = omit_list_legacy_fields(model);
            let Some(id) = model.get("id").and_then(|v| v.as_str()) else {
                return Value::Object(merged);
            };
            if let Some(meta) = meta_store.get_model_meta(id) {
                let base_model = model
                    .get("baseModel")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                for (key, value) in meta_display_fields(model, Some(&meta), base_model) {
                    merged.insert(key, value);
                }
            }
            Value::Object(merged)
        })
        .collect()
}

/// 组装详情模型（完整装饰对象 + 当前元数据覆盖 + 按当前 meta 重建封面列表）。
pub fn build_detail_model(base: &Value, meta_store: &MetaStore, root: &Path) -> Value {
    let Some(base_obj) = base.as_object() else {
        return base.clone();
    };
    let mut merged = base_obj.clone();
    let Some(id) = base.get("id").and_then(|v| v.as_str()) else {
        return Value::Object(merged);
    };
    let meta = meta_store.get_model_meta(id);
    if let Some(meta) = &meta {
        let base_model = base.get("baseModel").and_then(|v| v.as_str()).unwrap_or("");
        for (key, value) in meta_display_fields(base, Some(meta), base_model) {
            merged.insert(key, value);
        }
        if let Some(meta_covers) = meta.get("covers").and_then(|v| v.as_array()) {
            let meta_rels: Vec<String> = meta_covers
                .iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect();
            let base_covers = merged
                .get("covers")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            let base_rels: Vec<String> = base_covers
                .iter()
                .filter_map(|c| c.get("rel").and_then(|v| v.as_str()).map(|s| s.to_string()))
                .collect();
            if meta_rels != base_rels {
                let covers: Vec<Value> = meta_rels
                    .iter()
                    .map(|rel| {
                        let known = base_covers
                            .iter()
                            .find(|c| c.get("rel").and_then(|v| v.as_str()) == Some(rel.as_str()));
                        let path = known
                            .and_then(|c| c.get("path"))
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string())
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| resolve_cover_safe(root, rel));
                        let thumb_path = known
                            .and_then(|c| c.get("thumbPath"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        json!({
                            "rel": rel,
                            "path": path,
                            "url": if path.is_empty() { String::new() } else { to_image_url(&path) },
                            "thumbPath": thumb_path,
                            "thumbUrl": if thumb_path.is_empty() { String::new() } else { to_image_url(thumb_path) },
                        })
                    })
                    .collect();
                merged.insert("hasManualCover".into(), json!(!covers.is_empty()));
                merged.insert("covers".into(), Value::Array(covers));
            }
            let covers_list = merged
                .get("covers")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            let default_rel = meta.get("cover").and_then(|v| v.as_str()).unwrap_or("");
            let def = covers_list
                .iter()
                .find(|c| c.get("rel").and_then(|v| v.as_str()) == Some(default_rel))
                .or_else(|| covers_list.first());
            if let Some(def) = def {
                if let Some(path) = def
                    .get("path")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                {
                    merged.insert("cover".into(), json!(path));
                    merged.insert("coverUrl".into(), json!(to_image_url(path)));
                }
            }
        }
    }
    Value::Object(merged)
}

/// 装饰单个模型（内部）。
async fn decorate_one(
    model: &Value,
    meta_store: &mut MetaStore,
    root: &Path,
    thumbs: &ThumbService,
) -> (Value, bool) {
    let id = model
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let model_type = model
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let size = model.get("size").and_then(|v| v.as_i64()).unwrap_or(0);
    let ext = model
        .get("ext")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let mut meta_value = meta_store.get_model_meta(&id).unwrap_or_else(|| json!({}));
    let mut meta_changed = false;
    let mut meta_obj = meta_value.as_object().cloned().unwrap_or_default();

    // sidecar 自动导入（仅补空缺字段，绝不覆盖用户已有标注）
    let need_note = meta_obj
        .get("note")
        .and_then(|v| v.as_str())
        .map(|s| s.is_empty())
        .unwrap_or(true);
    let need_txt_triggers = model_type == "lora"
        && meta_obj
            .get("triggerWords")
            .and_then(|v| v.as_str())
            .map(|s| s.is_empty())
            .unwrap_or(true);
    let has_trigger = meta_obj
        .get("triggerWords")
        .and_then(|v| v.as_str())
        .map(|s| !s.is_empty())
        .unwrap_or(false);
    let need_civitai = !has_trigger || !meta_obj.contains_key("nsfw");
    let snapshot = stat_sidecar_set(&id, None).await;
    if need_note || need_txt_triggers || need_civitai {
        let text = if need_note || need_txt_triggers {
            find_sidecar_text(&id, Some(&snapshot)).await
        } else {
            String::new()
        };
        let civitai_info = if need_civitai {
            find_sidecar_civitai_info(&id, Some(&snapshot)).await
        } else {
            None
        };
        let mut patch = Map::new();
        if let Some(txt_patch) = sidecar_import_patch(&model_type, &meta_obj, &text) {
            for (k, v) in txt_patch {
                meta_obj.insert(k.clone(), v.clone());
                patch.insert(k, v);
            }
        }
        if let Some(info) = &civitai_info {
            if let Some(civ_patch) = civitai_import_patch(&meta_obj, info) {
                for (k, v) in civ_patch {
                    meta_obj.insert(k.clone(), v.clone());
                    patch.insert(k, v);
                }
            }
        }
        if !patch.is_empty() {
            meta_value = Value::Object(meta_obj.clone());
            if let Some(updated) = meta_store.set_model_meta(&id, &meta_value) {
                meta_value = updated;
                meta_obj = meta_value.as_object().cloned().unwrap_or_default();
                meta_changed = true;
            }
        }
    }

    // 校验多封面列表（过滤已丢失/非图片文件）
    let mut covers: Vec<Value> = Vec::new();
    if let Some(meta_covers) = meta_obj.get("covers").and_then(|v| v.as_array()) {
        for item in meta_covers {
            let Some(rel) = item.as_str() else {
                continue;
            };
            let resolved = resolve_cover_safe(root, rel);
            if resolved.is_empty() {
                continue;
            }
            if !is_valid_image_file(Path::new(&resolved)).await {
                continue;
            }
            let thumb_path = thumbs.get_thumb_path_deferred(Some(root), &resolved).await;
            let mut entry = Map::new();
            entry.insert("rel".into(), json!(rel));
            entry.insert("path".into(), json!(resolved));
            entry.insert("url".into(), json!(to_image_url(&resolved)));
            if !thumb_path.is_empty() {
                entry.insert("thumbPath".into(), json!(thumb_path));
                entry.insert("thumbUrl".into(), json!(to_image_url(&thumb_path)));
            } else {
                entry.insert("thumbUrl".into(), json!(""));
            }
            covers.push(Value::Object(entry));
        }
    }
    let meta_cover = meta_obj.get("cover").and_then(|v| v.as_str()).unwrap_or("");
    let default_cover_path = covers
        .iter()
        .find(|c| c.get("rel").and_then(|v| v.as_str()) == Some(meta_cover))
        .or_else(|| covers.first())
        .and_then(|c| c.get("path").and_then(|v| v.as_str()))
        .map(|s| s.to_string());
    let mut cover = default_cover_path.unwrap_or_default();
    if cover.is_empty() {
        cover = find_sidecar_preview(&id, Some(&snapshot)).await;
    }
    let mut cover_url = String::new();
    if !cover.is_empty() {
        let thumb_path = thumbs.get_thumb_path_deferred(Some(root), &cover).await;
        if !thumb_path.is_empty() {
            cover_url = to_image_url(&thumb_path);
        } else {
            cover_url = to_image_url(&cover);
        }
    }

    // safetensors 头部自动解析与健康检查
    let mut auto_info = Value::Null;
    let mut suspect = false;
    if size <= 0 {
        suspect = true;
    } else if ext == ".safetensors" {
        let info = read_safetensors_info(Path::new(&id)).await;
        match info {
            Some(info) => {
                let expected = info
                    .get("expectedMinBytes")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0);
                if expected > size as f64 {
                    suspect = true;
                }
                auto_info = info;
            }
            None => {
                suspect = !check_safetensors_healthy(Path::new(&id)).await;
            }
        }
    }
    let base_model_override = auto_info
        .get("baseModel")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let mut decorated = Map::new();
    if let Some(model_obj) = model.as_object() {
        for (key, value) in model_obj {
            decorated.insert(key.clone(), value.clone());
        }
    }
    decorated.insert("cover".into(), json!(cover));
    decorated.insert("coverUrl".into(), json!(cover_url));
    decorated.insert("covers".into(), Value::Array(covers.clone()));
    decorated.insert("hasManualCover".into(), json!(!covers.is_empty()));
    for (key, value) in meta_display_fields(model, Some(&meta_value), base_model_override) {
        decorated.insert(key, value);
    }
    decorated.insert("suspect".into(), json!(suspect));
    decorated.insert("autoInfo".into(), auto_info);
    (Value::Object(decorated), meta_changed)
}

/// 并行装饰管线入口：补齐封面/缩略图/元数据标注/sidecar 导入/头部信息。
pub async fn decorate_models(
    models: &[Value],
    meta_store: &mut MetaStore,
    root: &Path,
    thumbs: &ThumbService,
    cancel: Option<&CancelFlag>,
) -> FsResult<Vec<Value>> {
    let mut result = Vec::with_capacity(models.len());
    let mut meta_changed = false;
    for model in models {
        if let Some(flag) = cancel {
            if flag.is_cancelled() {
                return Err(FsError::canceled("decorate", None));
            }
        }
        let (decorated, changed) = decorate_one(model, meta_store, root, thumbs).await;
        meta_changed = meta_changed || changed;
        result.push(decorated);
    }
    if meta_changed {
        meta_store.save_delta_now().await;
    }
    Ok(result)
}

/// 读取路径所属目录（辅助）。
pub fn parent_dir_of(path: &str) -> PathBuf {
    Path::new(path)
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_default()
}

/// 判断路径存在且为文件（辅助封面校验）。
pub async fn is_file_exists(path: &str) -> bool {
    tokio::fs::metadata(io_path(Path::new(path)))
        .await
        .map(|m| m.is_file())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MetaStore;

    #[test]
    fn meta_display_fields_matches_legacy_priority() {
        let model = json!({
            "type": "lora",
            "folderSubCategory": "role",
            "hash": "scanhash",
            "lastOpenedAt": 100,
            "openCount": 2,
        });
        let meta = json!({
            "alias": "A",
            "note": "N",
            "favorite": true,
            "nsfw": true,
            "rating": 5,
            "tags": ["x"],
            "subCategory": "style",
            "hash": "metahash",
            "civitaiUrl": "https://civitai.com/models/1",
            "baseModel": "meta-base",
        });
        let fields = meta_display_fields(&model, Some(&meta), "auto-base");
        assert_eq!(fields["alias"], "A");
        assert_eq!(fields["favorite"], true);
        assert_eq!(fields["nsfw"], true);
        assert_eq!(fields["subCategory"], "role");
        assert_eq!(fields["hash"], "metahash");
        assert_eq!(fields["baseModel"], "auto-base");
        assert_eq!(fields["lastOpenedAt"], 100);

        let fields = meta_display_fields(&model, None, "");
        assert_eq!(fields["subCategory"], "role");
        assert_eq!(fields["hash"], "scanhash");
        let checkpoint = json!({"type": "checkpoint"});
        assert_eq!(
            meta_display_fields(&checkpoint, None, "")["subCategory"],
            "base"
        );
    }

    #[test]
    fn slim_model_strips_detail_fields_only() {
        let model = json!({
            "id": "a",
            "name": "a",
            "type": "lora",
            "folderSubCategory": "role",
            "note": "keep",
            "covers": [{"rel": "r", "path": "p", "url": "u", "thumbPath": "t", "thumbUrl": "tu"}],
            "autoInfo": {"title": "T", "author": "A", "baseModel": "B", "triggerCandidates": ["x"], "tensorStats": {"a": 1}, "expectedMinBytes": 10},
        });
        let slim = slim_model_for_list(&model);
        assert!(slim.get("folderSubCategory").is_none());
        assert_eq!(slim["note"], "keep");
        assert_eq!(
            slim["covers"][0],
            json!({"rel": "r", "path": "p", "thumbPath": "t"})
        );
        assert_eq!(
            slim["autoInfo"],
            json!({"title": "T", "author": "A", "baseModel": "B", "triggerCandidates": ["x"]})
        );
    }

    #[test]
    fn image_url_uses_tauri_host_and_percent_encoding() {
        assert_eq!(
            to_image_url(r"D:\Models\封面 1.png"),
            "http://mvimg.localhost/local/D%3A%5CModels%5C%E5%B0%81%E9%9D%A2%201.png"
        );
    }

    #[tokio::test]
    async fn decorates_meta_covers_and_suspect_flags() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let covers_dir = root.join(".modelvault").join("covers");
        std::fs::create_dir_all(&covers_dir).unwrap();
        let cover_path = covers_dir.join("c.png");
        std::fs::write(
            &cover_path,
            [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0],
        )
        .unwrap();
        let model_path = root.join("a.safetensors");
        std::fs::write(&model_path, b"").unwrap();
        let model_id = model_path.to_string_lossy().into_owned();
        let mut store = MetaStore::new();
        store.load(Some(root.to_path_buf())).await;
        store
            .set_model_meta(
                &model_id,
                &json!({
                    "alias": "My",
                    "favorite": true,
                    "covers": [".modelvault/covers/c.png"],
                    "cover": ".modelvault/covers/c.png",
                }),
            )
            .unwrap();
        let model = json!({
            "id": model_id,
            "name": "a",
            "ext": ".safetensors",
            "type": "lora",
            "size": 0,
            "mtimeMs": 1.0,
        });
        let thumbs = ThumbService::new();
        let decorated = decorate_models(&[model], &mut store, root, &thumbs, None)
            .await
            .unwrap();
        let d = &decorated[0];
        assert_eq!(d["alias"], "My");
        assert_eq!(d["favorite"], true);
        assert_eq!(d["suspect"], true);
        assert_eq!(d["hasManualCover"], true);
        assert_eq!(d["covers"][0]["rel"], ".modelvault/covers/c.png");
        assert!(d["coverUrl"]
            .as_str()
            .unwrap()
            .starts_with("http://mvimg.localhost/local/"));
    }

    #[tokio::test]
    async fn overlay_and_detail_use_current_meta() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let model_id = root.join("a.safetensors").to_string_lossy().into_owned();
        let mut store = MetaStore::new();
        store.load(Some(root.to_path_buf())).await;
        store
            .set_model_meta(&model_id, &json!({"alias": "New", "favorite": true}))
            .unwrap();
        let index_model = json!({"id": model_id, "name": "a", "type": "lora", "folder": "legacy"});
        let overlaid = overlay_current_meta(std::slice::from_ref(&index_model), &store);
        assert_eq!(overlaid[0]["alias"], "New");
        assert_eq!(overlaid[0]["favorite"], true);
        assert!(overlaid[0].get("folder").is_none());

        let base = json!({"id": model_id, "name": "a", "type": "lora", "baseModel": "SDXL"});
        let detail = build_detail_model(&base, &store, root);
        assert_eq!(detail["alias"], "New");
        assert_eq!(detail["baseModel"], "SDXL");
    }
}
