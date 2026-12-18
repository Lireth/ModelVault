//! 同名 sidecar 文件（对齐旧 `scanner/sidecar.js`）。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use super::rules::DISABLED_SUFFIX;

/// 预览图候选手后缀（按命中优先级排序）。
pub const SIDECAR_PREVIEW_EXTS: &[&str] = &[
    ".png",
    ".preview.png",
    ".jpg",
    ".jpeg",
    ".webp",
    ".gif",
    ".bmp",
];
const SIDECAR_TEXT_MAX_BYTES: u64 = 256 * 1024;
const CIVITAI_INFO_MAX_BYTES: u64 = 1024 * 1024;

/// 模型文件名/路径 → sidecar 基名（剥 `.disabled` 与模型扩展名）。
pub fn sidecar_base_of(file_name: &str) -> String {
    let mut name = file_name.replace('\\', "/");
    if let Some(idx) = name.rfind('/') {
        name = name[idx + 1..].to_string();
    }
    if name.to_lowercase().ends_with(DISABLED_SUFFIX) {
        let cut = name.len() - DISABLED_SUFFIX.len();
        name.truncate(cut);
    }
    let path = Path::new(&name);
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or(name)
}

/// 模型同名 sidecar 文件清单（txt / civitai.info / 预览图候选）。
pub fn sidecar_files_for(abs_model_path: &str) -> Vec<PathBuf> {
    let path = Path::new(abs_model_path);
    let dir = path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let base = sidecar_base_of(abs_model_path);
    let mut files = vec![
        dir.join(format!("{base}.txt")),
        dir.join(format!("{base}.civitai.info")),
    ];
    for ext in SIDECAR_PREVIEW_EXTS {
        files.push(dir.join(format!("{base}{ext}")));
    }
    files
}

/// sidecar 集合一次并行 stat 快照。
pub struct SidecarSnapshot {
    pub files: Vec<PathBuf>,
    pub stats: Vec<Option<std::fs::Metadata>>,
}

/// 并行 stat 全部 sidecar 候选；`dir_names` 为小写目录条目名集合（可剪枝）。
pub async fn stat_sidecar_set(
    model_path: &str,
    dir_names: Option<&HashSet<String>>,
) -> SidecarSnapshot {
    let files = sidecar_files_for(model_path);
    let mut stats = Vec::with_capacity(files.len());
    for file in &files {
        if let Some(names) = dir_names {
            let base = file
                .file_name()
                .map(|n| n.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if !names.contains(&base) {
                stats.push(None);
                continue;
            }
        }
        let meta = tokio::fs::metadata(crate::paths::io_path(file))
            .await
            .ok()
            .filter(|m| m.is_file());
        stats.push(meta);
    }
    SidecarSnapshot { files, stats }
}

/// 查找同名预览图（返回绝对路径，未找到为空串）。
pub async fn find_sidecar_preview(model_path: &str, snapshot: Option<&SidecarSnapshot>) -> String {
    if let Some(snapshot) = snapshot {
        let start = snapshot
            .files
            .len()
            .saturating_sub(SIDECAR_PREVIEW_EXTS.len());
        for idx in start..snapshot.files.len() {
            if snapshot.stats.get(idx).and_then(|s| s.as_ref()).is_some() {
                return snapshot.files[idx].to_string_lossy().into_owned();
            }
        }
        return String::new();
    }
    let dir = Path::new(model_path)
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_default();
    let base = sidecar_base_of(model_path);
    for ext in SIDECAR_PREVIEW_EXTS {
        let candidate = dir.join(format!("{base}{ext}"));
        if tokio::fs::metadata(crate::paths::io_path(&candidate))
            .await
            .map(|m| m.is_file())
            .unwrap_or(false)
        {
            return candidate.to_string_lossy().into_owned();
        }
    }
    String::new()
}

/// 读取同名说明文本（修剪首尾空白；不存在/过大/失败返回空串）。
pub async fn find_sidecar_text(model_path: &str, snapshot: Option<&SidecarSnapshot>) -> String {
    let path = Path::new(model_path);
    let dir = path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let base = sidecar_base_of(model_path);
    let file = dir.join(format!("{base}.txt"));
    let meta = if let Some(snapshot) = snapshot {
        snapshot.stats.first().and_then(|s| s.as_ref()).cloned()
    } else {
        tokio::fs::metadata(crate::paths::io_path(&file)).await.ok()
    };
    let Some(meta) = meta else {
        return String::new();
    };
    if !meta.is_file() || meta.len() == 0 || meta.len() > SIDECAR_TEXT_MAX_BYTES {
        return String::new();
    }
    match tokio::fs::read_to_string(crate::paths::io_path(&file)).await {
        Ok(text) => text.trim().to_string(),
        Err(_) => String::new(),
    }
}

/// 由 sidecar 文本与当前元数据构造自动导入补丁。
pub fn sidecar_import_patch(
    model_type: &str,
    meta: &Map<String, Value>,
    text: &str,
) -> Option<Map<String, Value>> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut patch = Map::new();
    let has_note = meta
        .get("note")
        .and_then(|v| v.as_str())
        .map(|s| !s.is_empty())
        .unwrap_or(false);
    if !has_note {
        patch.insert("note".into(), json!(trimmed));
        patch.insert("noteSource".into(), json!("sidecar"));
    }
    let has_trigger = meta
        .get("triggerWords")
        .and_then(|v| v.as_str())
        .map(|s| !s.is_empty())
        .unwrap_or(false);
    if model_type == "lora" && !has_trigger {
        let first = trimmed.lines().next().unwrap_or("").trim();
        patch.insert("triggerWords".into(), json!(first));
        patch.insert("triggerWordsSource".into(), json!("sidecar"));
    }
    if patch.is_empty() {
        None
    } else {
        Some(patch)
    }
}

/// 读取同名 civitai.info 元数据 JSON。
pub async fn find_sidecar_civitai_info(
    model_path: &str,
    snapshot: Option<&SidecarSnapshot>,
) -> Option<Value> {
    let path = Path::new(model_path);
    let dir = path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let base = sidecar_base_of(model_path);
    let file = dir.join(format!("{base}.civitai.info"));
    let meta = if let Some(snapshot) = snapshot {
        snapshot.stats.get(1).and_then(|s| s.as_ref()).cloned()
    } else {
        tokio::fs::metadata(crate::paths::io_path(&file)).await.ok()
    }?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > CIVITAI_INFO_MAX_BYTES {
        return None;
    }
    let bytes = tokio::fs::read(crate::paths::io_path(&file)).await.ok()?;
    let parsed: Value = serde_json::from_slice(&bytes).ok()?;
    if parsed.is_object() {
        Some(parsed)
    } else {
        None
    }
}

/// 由 civitai.info 内容与当前元数据构造自动导入补丁。
pub fn civitai_import_patch(meta: &Map<String, Value>, info: &Value) -> Option<Map<String, Value>> {
    let info_obj = info.as_object()?;
    let mut patch = Map::new();
    let has_trigger = meta
        .get("triggerWords")
        .and_then(|v| v.as_str())
        .map(|s| !s.is_empty())
        .unwrap_or(false);
    if !has_trigger {
        if let Some(words) = info_obj.get("trainedWords").and_then(|v| v.as_array()) {
            let list: Vec<String> = words
                .iter()
                .filter_map(|w| w.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .take(50)
                .collect();
            if !list.is_empty() {
                patch.insert("triggerWords".into(), json!(list.join(", ")));
                patch.insert("triggerWordsSource".into(), json!("civitai"));
            }
        }
    }
    if !meta.contains_key("nsfw") && info_obj.get("nsfw").and_then(|v| v.as_bool()) == Some(true) {
        patch.insert("nsfw".into(), json!(true));
    }
    if patch.is_empty() {
        None
    } else {
        Some(patch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidecar_base_strips_disabled_suffix_and_extension() {
        assert_eq!(sidecar_base_of(r"D:\m\a.safetensors.disabled"), "a");
        assert_eq!(sidecar_base_of(r"D:\m\b.v1.safetensors"), "b.v1");
    }

    #[test]
    fn import_patches_only_fill_missing_fields() {
        let mut meta = Map::new();
        meta.insert("note".into(), json!(""));
        let patch = sidecar_import_patch("lora", &meta, "  hello\nworld  ").unwrap();
        assert_eq!(patch["note"], "hello\nworld");
        assert_eq!(patch["noteSource"], "sidecar");
        assert_eq!(patch["triggerWords"], "hello");

        let mut filled = Map::new();
        filled.insert("note".into(), json!("keep"));
        filled.insert("triggerWords".into(), json!("keep-word"));
        assert!(sidecar_import_patch("lora", &filled, "new").is_none());
    }

    #[test]
    fn civitai_patch_respects_explicit_nsfw() {
        let mut meta = Map::new();
        meta.insert("triggerWords".into(), json!(""));
        meta.insert("nsfw".into(), json!(false));
        let patch = civitai_import_patch(
            &meta,
            &json!({"trainedWords": ["a", " b ", ""], "nsfw": true}),
        )
        .unwrap();
        assert_eq!(patch["triggerWords"], "a, b");
        assert!(patch.get("nsfw").is_none());
        let mut bare = Map::new();
        bare.insert("triggerWords".into(), json!("x"));
        let patch = civitai_import_patch(&bare, &json!({"nsfw": true})).unwrap();
        assert_eq!(patch["nsfw"], true);
    }
}
