//! 封面元数据操作（对齐旧 `ipc/models/covers.js` 的元数据与响应构造部分）。

use std::path::Path;

use serde_json::{json, Map, Value};

use crate::paths::relative_within;
use crate::scan::to_image_url;

use super::{MetaStore, COVERS_DIR, DATA_DIR};

/// 绝对封面路径 → 相对封面路径（仅限 `.modelvault/covers/` 内文件）。
pub fn relativize_cover(root: &Path, abs_cover: &str) -> String {
    if root.as_os_str().is_empty() || abs_cover.is_empty() {
        return String::new();
    }
    let covers_dir = root.join(DATA_DIR).join(COVERS_DIR);
    let Some(rel) = relative_within(Path::new(abs_cover), &covers_dir) else {
        return String::new();
    };
    if rel.as_os_str().is_empty() {
        return String::new();
    }
    format!(
        "{DATA_DIR}/{COVERS_DIR}/{}",
        rel.to_string_lossy().replace('\\', "/")
    )
}

/// 相对封面路径 → 绝对路径（失败返回空串）。
pub fn resolve_cover(root: &Path, cover_rel: &str) -> String {
    if cover_rel.is_empty() || root.as_os_str().is_empty() {
        return String::new();
    }
    let path = Path::new(cover_rel);
    if path.is_absolute() {
        return cover_rel.to_string();
    }
    let mut full = root.to_path_buf();
    for segment in cover_rel.split(['/', '\\']).filter(|s| !s.is_empty()) {
        full.push(segment);
    }
    full.to_string_lossy().into_owned()
}

/// 由元数据构造封面列表 `{rel, path, url}`。
pub fn cover_list_from_meta(root: &Path, meta: &Value) -> Vec<Value> {
    let covers = meta
        .get("covers")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    covers
        .iter()
        .filter_map(|item| item.as_str())
        .map(|rel| {
            let abs = resolve_cover(root, rel);
            json!({
                "rel": rel,
                "path": abs,
                "url": if abs.is_empty() { String::new() } else { to_image_url(&abs) },
            })
        })
        .collect()
}

/// 构造封面操作标准响应 `{cover, coverUrl, covers, meta}`。
pub fn build_cover_response(root: &Path, abs_cover: &str, meta: &Value) -> Value {
    json!({
        "cover": abs_cover,
        "coverUrl": if abs_cover.is_empty() { String::new() } else { to_image_url(abs_cover) },
        "covers": cover_list_from_meta(root, meta),
        "meta": meta,
    })
}

fn meta_map(meta: Option<Value>) -> Map<String, Value> {
    match meta {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

/// 追加封面并写入元数据（若尚无默认封面则设为默认）。
pub fn append_cover_meta(
    meta_store: &mut MetaStore,
    root: &Path,
    id: &str,
    abs_cover: &str,
) -> Result<(String, Value), String> {
    let cover_rel = relativize_cover(root, abs_cover);
    if cover_rel.is_empty() {
        return Err("封面保存位置异常，无法关联到当前模型文件夹".to_string());
    }
    let existing = meta_map(meta_store.get_model_meta(id));
    let mut covers: Vec<Value> = existing
        .get("covers")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|c| c.as_str() != Some(cover_rel.as_str()))
        .collect();
    covers.push(Value::String(cover_rel.clone()));
    let mut next = existing;
    next.insert("covers".into(), Value::Array(covers));
    let current_cover = next
        .get("cover")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    if current_cover.is_none() {
        next.insert("cover".into(), json!(cover_rel));
    }
    let Some(meta) = meta_store.set_model_meta(id, &Value::Object(next)) else {
        return Err("封面关联失败（模型需位于当前模型根目录内）".to_string());
    };
    Ok((cover_rel, meta))
}

/// 设置默认封面。
pub fn set_default_cover(
    meta_store: &mut MetaStore,
    root: &Path,
    id: &str,
    cover_rel: &str,
) -> Result<(String, Value), String> {
    let existing = meta_map(meta_store.get_model_meta(id));
    let covers = existing
        .get("covers")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if !covers.iter().any(|c| c.as_str() == Some(cover_rel)) {
        return Err("封面不存在，无法设为默认".to_string());
    }
    let mut next = existing;
    next.insert("cover".into(), json!(cover_rel));
    let Some(meta) = meta_store.set_model_meta(id, &Value::Object(next)) else {
        return Err("默认封面设置失败".to_string());
    };
    let abs = resolve_cover(root, cover_rel);
    Ok((abs, meta))
}

/// 删除单张封面（回退默认封面到下一张）。
pub fn delete_cover(
    meta_store: &mut MetaStore,
    root: &Path,
    id: &str,
    cover_rel: &str,
) -> Result<(String, Value, String), String> {
    let existing = meta_map(meta_store.get_model_meta(id));
    let covers = existing
        .get("covers")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if !covers.iter().any(|c| c.as_str() == Some(cover_rel)) {
        return Err("封面不存在，无法删除".to_string());
    }
    let abs = resolve_cover(root, cover_rel);
    let was_default = existing.get("cover").and_then(|v| v.as_str()) == Some(cover_rel);
    let new_covers: Vec<Value> = covers
        .into_iter()
        .filter(|c| c.as_str() != Some(cover_rel))
        .collect();
    let next_cover = if was_default {
        new_covers
            .first()
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    } else {
        existing
            .get("cover")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    let mut next = existing;
    next.insert("covers".into(), Value::Array(new_covers));
    next.insert("cover".into(), json!(next_cover));
    let Some(meta) = meta_store.set_model_meta(id, &Value::Object(next)) else {
        return Err("封面删除失败".to_string());
    };
    let default_abs = resolve_cover(root, &next_cover);
    Ok((default_abs, meta, abs))
}

/// 清空单模型封面（返回响应与需物理删除的绝对路径列表）。
pub fn clear_covers(
    meta_store: &mut MetaStore,
    root: &Path,
    id: &str,
) -> Result<(Value, Vec<String>), String> {
    let existing = meta_map(meta_store.get_model_meta(id));
    let covers = existing
        .get("covers")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let deletions: Vec<String> = covers
        .iter()
        .filter_map(|c| c.as_str())
        .map(|rel| resolve_cover(root, rel))
        .filter(|p| !p.is_empty())
        .collect();
    let mut next = existing;
    next.insert("covers".into(), json!([]));
    next.insert("cover".into(), json!(""));
    let Some(meta) = meta_store.set_model_meta(id, &Value::Object(next)) else {
        return Err("封面移除失败".to_string());
    };
    Ok((build_cover_response(root, "", &meta), deletions))
}

/// 清空当前库全部模型封面（返回清理模型数、图片数与物理删除路径）。
pub fn clear_all_covers(meta_store: &mut MetaStore, root: &Path) -> (usize, usize, Vec<String>) {
    let map = meta_store.get_meta_map_by_abs_path();
    let mut cleared_models = 0usize;
    let mut cleared_images = 0usize;
    let mut deletions: Vec<String> = Vec::new();
    for (id, meta) in map {
        let covers = meta
            .get("covers")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        if covers.is_empty() {
            continue;
        }
        let mut next = meta_map(Some(meta));
        next.insert("covers".into(), json!([]));
        next.insert("cover".into(), json!(""));
        if meta_store
            .set_model_meta(&id, &Value::Object(next))
            .is_some()
        {
            cleared_models += 1;
            cleared_images += covers.len();
            for rel in covers.iter().filter_map(|c| c.as_str()) {
                let abs = resolve_cover(root, rel);
                if !abs.is_empty() {
                    deletions.push(abs);
                }
            }
        }
    }
    (cleared_models, cleared_images, deletions)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn relativize_and_resolve_cover_paths() {
        let dir = temp_root();
        let root = dir.path();
        let covers_dir = root.join(".modelvault").join("covers");
        let abs = covers_dir.join("a.png").to_string_lossy().into_owned();
        assert_eq!(relativize_cover(root, &abs), ".modelvault/covers/a.png");
        let outside = dir
            .path()
            .join("outside.png")
            .to_string_lossy()
            .into_owned();
        assert_eq!(relativize_cover(root, &outside), "");
        assert_eq!(resolve_cover(root, ".modelvault/covers/a.png"), abs);
    }

    #[tokio::test]
    async fn append_set_delete_and_clear_cover_metadata() {
        let dir = temp_root();
        let root = dir.path();
        let model = root.join("a.safetensors");
        std::fs::write(&model, b"x").unwrap();
        let id = model.to_string_lossy().into_owned();
        let covers_dir = root.join(".modelvault").join("covers");
        std::fs::create_dir_all(&covers_dir).unwrap();
        let c1 = covers_dir.join("1.png").to_string_lossy().into_owned();
        let c2 = covers_dir.join("2.png").to_string_lossy().into_owned();
        let mut store = MetaStore::new();
        store.load(Some(root.to_path_buf())).await;

        let (rel, meta) = append_cover_meta(&mut store, root, &id, &c1).unwrap();
        assert_eq!(rel, ".modelvault/covers/1.png");
        assert_eq!(meta["cover"], rel);
        let response = build_cover_response(root, &c1, &meta);
        assert_eq!(response["covers"][0]["rel"], rel);
        assert!(response["coverUrl"]
            .as_str()
            .unwrap()
            .starts_with("http://mvimg.localhost/local/"));

        let (_rel2, meta) = append_cover_meta(&mut store, root, &id, &c2).unwrap();
        assert_eq!(meta["covers"].as_array().unwrap().len(), 2);
        let (abs, meta) =
            set_default_cover(&mut store, root, &id, ".modelvault/covers/2.png").unwrap();
        assert_eq!(abs, c2);
        assert_eq!(meta["cover"], ".modelvault/covers/2.png");

        let (default_abs, meta, _deleted) =
            delete_cover(&mut store, root, &id, ".modelvault/covers/2.png").unwrap();
        assert_eq!(default_abs, c1);
        assert_eq!(meta["cover"], ".modelvault/covers/1.png");

        let (response, deletions) = clear_covers(&mut store, root, &id).unwrap();
        assert_eq!(response["covers"], json!([]));
        assert_eq!(deletions, vec![c1]);
    }
}
