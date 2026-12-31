//! 文件业务操作（对齐旧 `files-import.js` / `files-organize.js` /
//! `files-rename.js` / `tool-dir.js` / `misc.js` 删除与整理逻辑）。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::fs::{CancelFlag, CopyOptions, FileSystemService};
use crate::paths::io_path;
use crate::scan::sidecar::{sidecar_base_of, sidecar_files_for, stat_sidecar_set};
use crate::scan::MODEL_EXTENSIONS;

/// 导入时随模型一并搬运的 sidecar 后缀。
pub const IMPORT_SIDECAR_SUFFIXES: &[&str] = &[
    ".txt",
    ".civitai.info",
    ".png",
    ".preview.png",
    ".jpg",
    ".jpeg",
    ".webp",
    ".gif",
    ".bmp",
];

pub const LORA_DIR: &str = "LoRA";
const LORA_TAG_FOLDERS: &[(&str, &str)] = &[
    ("role", "角色"),
    ("style", "风格"),
    ("concept", "概念"),
    ("outfit", "服饰"),
    ("background", "背景"),
    ("pose", "姿势"),
    ("tool", "工具"),
];
pub const MAX_TOOL_SEND_IDS: usize = 200;

/// 拆分模型文件名（兼容 `.disabled` 双重后缀）。
pub fn split_model_file_name(file_name: &str) -> (String, String, bool) {
    let mut name = file_name.to_string();
    let disabled = name.to_lowercase().ends_with(".disabled");
    if disabled {
        let cut = name.len() - ".disabled".len();
        name.truncate(cut);
    }
    let path = Path::new(&name);
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    (sidecar_base_of(&name), ext, disabled)
}

/// 是否为可导入的模型文件（扩展名白名单，支持 `.disabled`）。
pub fn is_importable_model_file(file_name: &str) -> bool {
    let (_, ext, _) = split_model_file_name(file_name);
    MODEL_EXTENSIONS
        .iter()
        .any(|known| known.eq_ignore_ascii_case(&ext))
}

/// 目标候选名是否与已有模型/同名 sidecar 冲突。
async fn is_import_target_free(target_dir: &Path, file_name: &str) -> bool {
    let model_path = target_dir.join(file_name);
    if tokio::fs::try_exists(io_path(&model_path))
        .await
        .unwrap_or(false)
    {
        return false;
    }
    let (base, _, _) = split_model_file_name(file_name);
    for suffix in IMPORT_SIDECAR_SUFFIXES {
        let candidate = target_dir.join(format!("{base}{suffix}"));
        if tokio::fs::try_exists(io_path(&candidate))
            .await
            .unwrap_or(false)
        {
            return false;
        }
    }
    true
}

/// 为导入模型选择目标文件名（同名冲突时追加 ` (n)`，同时保证 sidecar 不覆盖）。
pub async fn plan_import_target(
    target_dir: &Path,
    source_name: &str,
) -> Result<(String, String, String, bool), String> {
    let (base, ext, disabled) = split_model_file_name(source_name);
    for n in 0..1000 {
        let candidate_base = if n == 0 {
            base.clone()
        } else {
            format!("{base} ({n})")
        };
        let file_name = format!(
            "{}{}{}",
            candidate_base,
            ext,
            if disabled { ".disabled" } else { "" }
        );
        if is_import_target_free(target_dir, &file_name).await {
            return Ok((file_name, candidate_base, ext, disabled));
        }
    }
    Err(format!("目标名称冲突过多，无法导入: {source_name}"))
}

/// 复制/移动单个文件（独占不覆盖；跨卷移动退化为复制后删源）。
pub async fn transfer_file(
    src: &Path,
    dst: &Path,
    mode: &str,
    cancel: &CancelFlag,
    warnings: &mut Vec<String>,
    mut on_progress: impl FnMut(u64),
) -> Result<(), String> {
    let service = FileSystemService::new();
    if mode == "move" {
        // 同卷：硬链接 + 删除源（排他，目标已存在失败 EEXIST）
        match tokio::fs::hard_link(io_path(src), io_path(dst)).await {
            Ok(()) => {
                if let Ok(meta) = tokio::fs::metadata(io_path(src)).await {
                    on_progress(meta.len());
                }
                if let Err(err) = tokio::fs::remove_file(io_path(src)).await {
                    warnings.push(format!(
                        "{}: 删除源文件失败: {err}",
                        Path::new(src)
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default()
                    ));
                }
                return Ok(());
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err("目标已存在，已拒绝覆盖".to_string());
            }
            Err(_) => {
                // 跨卷或不支持硬链接：复制回退
            }
        }
    }
    let options = CopyOptions {
        chunk_size: 4 * 1024 * 1024,
        overwrite: false,
        create_dirs: false,
    };
    service
        .copy_file_with_progress(src, dst, &options, cancel, |progress| {
            on_progress(progress.chunk_bytes);
        })
        .await
        .map_err(|err| err.message)?;
    if mode == "move" {
        if let Err(err) = tokio::fs::remove_file(io_path(src)).await {
            warnings.push(format!(
                "{}: 删除源文件失败: {err}",
                Path::new(src)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            ));
        }
    }
    Ok(())
}

/// 单条导入结果。
#[derive(Debug, Default)]
pub struct ImportOneResult {
    pub imported: bool,
    pub renamed: bool,
    pub canceled: bool,
    pub failed_error: Option<String>,
    pub warnings: Vec<String>,
}

/// 搬运单个来源（模型 + 同名 sidecar）。
pub async fn import_one_source(
    source: &str,
    mode: &str,
    root: &Path,
    target_dir: &Path,
    cancel: &CancelFlag,
    mut on_bytes: impl FnMut(u64),
) -> ImportOneResult {
    let source_path = Path::new(source);
    let source_name = source_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut result = ImportOneResult::default();
    if !is_importable_model_file(&source_name) {
        result.failed_error = Some("不支持的模型文件类型".to_string());
        return result;
    }
    if crate::paths::relative_within(source_path, root).is_some() {
        result.failed_error = Some("源文件已在当前模型库内，请使用库内移动".to_string());
        return result;
    }
    let source_meta = match tokio::fs::symlink_metadata(io_path(source_path)).await {
        Ok(meta) => meta,
        Err(err) => {
            result.failed_error = Some(format!("无法读取源文件: {err}"));
            return result;
        }
    };
    if !source_meta.is_file() || source_meta.file_type().is_symlink() {
        result.failed_error = Some("仅支持导入普通文件".to_string());
        return result;
    }
    let (file_name, base, _, _) = match plan_import_target(target_dir, &source_name).await {
        Ok(plan) => plan,
        Err(message) => {
            result.failed_error = Some(message);
            return result;
        }
    };
    let target_model = target_dir.join(&file_name);
    let mut warnings: Vec<String> = Vec::new();
    if let Err(err) = transfer_file(
        source_path,
        &target_model,
        mode,
        cancel,
        &mut warnings,
        &mut on_bytes,
    )
    .await
    {
        if cancel.is_cancelled() {
            result.canceled = true;
            return result;
        }
        result.failed_error = Some(format!("导入失败: {err}"));
        result.warnings = warnings;
        return result;
    }
    result.renamed = file_name != source_name;
    let source_base = split_model_file_name(&source_name).0;
    let source_dir = source_path.parent().unwrap_or_else(|| Path::new(""));
    for suffix in IMPORT_SIDECAR_SUFFIXES {
        if cancel.is_cancelled() {
            result.imported = true;
            result.canceled = true;
            result.warnings = warnings;
            return result;
        }
        let sidecar_source = source_dir.join(format!("{source_base}{suffix}"));
        let meta = match tokio::fs::symlink_metadata(io_path(&sidecar_source)).await {
            Ok(meta) if meta.is_file() => meta,
            _ => continue,
        };
        let _ = meta;
        let sidecar_target = target_dir.join(format!("{base}{suffix}"));
        if let Err(err) = transfer_file(
            &sidecar_source,
            &sidecar_target,
            mode,
            cancel,
            &mut warnings,
            &mut on_bytes,
        )
        .await
        {
            if cancel.is_cancelled() {
                result.imported = true;
                result.canceled = true;
                result.warnings = warnings;
                return result;
            }
            warnings.push(format!(
                "{}: {err}",
                sidecar_source
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            ));
        }
    }
    result.imported = true;
    result.warnings = warnings;
    result
}

/// 核对命名导入来源：仅绝对路径 + 词法规范化（对齐旧 `path.resolve`）+ 去重。
pub fn normalize_import_sources(source_paths: &[String]) -> Option<Vec<String>> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in source_paths {
        let path = Path::new(raw);
        if !path.is_absolute() {
            continue;
        }
        let resolved = crate::paths::normalize_path(path);
        let key = crate::paths::path_key(&resolved);
        if seen.insert(key) {
            out.push(resolved.to_string_lossy().into_owned());
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// 一键整理结果：`(planned, skipped)`；计划项为 `(模型 id, 目标相对路径)`，
/// 跳过项为 `(模型 id, 跳过原因)`。
pub type OrganizeMovePlan = (Vec<(String, String)>, Vec<(String, String)>);

/// 一键整理计划（纯函数）。
pub fn plan_organize_moves(moves: &[Value], root: &Path) -> OrganizeMovePlan {
    let mut planned = Vec::new();
    let mut skipped = Vec::new();
    for item in moves {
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
        let sub_category = obj
            .get("subCategory")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let mut target_dir = PathBuf::from(LORA_DIR);
        if !sub_category.is_empty() {
            let Some((_, label)) = LORA_TAG_FOLDERS
                .iter()
                .find(|(key, _)| *key == sub_category)
            else {
                skipped.push((id.to_string(), "invalid-tag".to_string()));
                continue;
            };
            target_dir = PathBuf::from(LORA_DIR).join(label);
        }
        let base = Path::new(id)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let new_path = root.join(&target_dir).join(base);
        if crate::paths::path_key(&new_path) == crate::paths::path_key(Path::new(id)) {
            skipped.push((id.to_string(), "same-dir".to_string()));
            continue;
        }
        planned.push((id.to_string(), new_path.to_string_lossy().into_owned()));
    }
    (planned, skipped)
}

/// 取 LORA 标签子文件夹名列表（建目录用）。
pub fn lora_tag_folder_names() -> Vec<&'static str> {
    LORA_TAG_FOLDERS.iter().map(|(_, label)| *label).collect()
}

/// 移动模型 + 同名 sidecar（目标同名 sidecar 跳过并告警）。
pub async fn move_model_with_sidecars(
    old_id: &str,
    new_path: &str,
) -> Result<Vec<String>, (String, bool)> {
    let src = Path::new(old_id);
    let dst = Path::new(new_path);
    if let Err(err) = tokio::fs::rename(io_path(src), io_path(dst)).await {
        let cross_device =
            crate::fs::error::classify_io_error(&err) == crate::fs::FsErrorKind::CrossDevice;
        return Err((err.to_string(), cross_device));
    }
    let _ = src;
    let mut warnings = Vec::new();
    let target_dir = dst.parent().unwrap_or_else(|| Path::new(""));
    for sidecar in sidecar_files_for(old_id) {
        let Some(name) = sidecar.file_name() else {
            continue;
        };
        let sidecar_target = target_dir.join(name);
        if tokio::fs::try_exists(io_path(&sidecar_target))
            .await
            .unwrap_or(false)
        {
            warnings.push(format!("{} 的目标已存在，已跳过", name.to_string_lossy()));
            continue;
        }
        match tokio::fs::rename(io_path(&sidecar), io_path(&sidecar_target)).await {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => warnings.push(format!("{}: {err}", name.to_string_lossy())),
        }
    }
    Ok(warnings)
}

/// 禁用/启用目标路径（`id` 加/去 `.disabled`）。
pub fn toggle_disabled_path(id: &str, disabled: bool) -> String {
    let lower = id.to_lowercase();
    let is_currently = lower.ends_with(".disabled");
    if is_currently == disabled {
        return id.to_string();
    }
    if disabled {
        format!("{id}.disabled")
    } else {
        id[..id.len() - ".disabled".len()].to_string()
    }
}

/// 发送模型到工具目录（只复制不移动，扁平落点，同名不覆盖）。
pub async fn send_models_to_tool_dir(ids: &[String], root: &Path, tool_dir: &str) -> Value {
    if tool_dir.trim().is_empty() {
        return json!({"error": "尚未配置绘画工具目录，请先在设置页选择"});
    }
    let tool_dir = tool_dir.trim().to_string();
    if crate::paths::path_key(Path::new(&tool_dir)) == crate::paths::path_key(root) {
        return json!({"error": "绘画工具目录就是当前模型库，无需发送"});
    }
    let Some(source_real) = crate::paths::resolve_real_path_async(root).await else {
        return json!({"error": "当前模型库目录不可访问"});
    };
    match tokio::fs::metadata(io_path(Path::new(&tool_dir))).await {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return json!({"error": "绘画工具目录不是有效文件夹"}),
        Err(_) => return json!({"error": "绘画工具目录不存在或不可访问，请在设置页重新选择"}),
    }
    let mut skipped: Vec<Value> = Vec::new();
    let mut failed: Vec<Value> = Vec::new();
    let mut copied = 0usize;
    for id in ids {
        let Some(rel_key) = crate::store::to_rel_key(root, id) else {
            failed.push(json!({"id": id, "error": "模型不在当前库内"}));
            continue;
        };
        let _ = rel_key;
        if !crate::paths::is_path_real_within(Path::new(id), &source_real).await {
            failed.push(json!({"id": id, "error": "模型不在当前库内"}));
            continue;
        }
        let Some(file_name) = Path::new(id).file_name() else {
            failed.push(json!({"id": id, "error": "模型不在当前库内"}));
            continue;
        };
        let target = Path::new(&tool_dir).join(file_name);
        if tokio::fs::try_exists(io_path(&target))
            .await
            .unwrap_or(false)
        {
            skipped.push(json!({"id": id, "reason": "目标目录已存在同名文件"}));
            continue;
        }
        match tokio::fs::copy(io_path(Path::new(id)), io_path(&target)).await {
            Ok(_) => {
                copied += 1;
                for sidecar in sidecar_files_for(id) {
                    if let Some(name) = sidecar.file_name() {
                        let dest = Path::new(&tool_dir).join(name);
                        let _ = tokio::fs::copy(io_path(&sidecar), io_path(&dest)).await;
                    }
                }
            }
            Err(err) => {
                failed.push(json!({"id": id, "error": format!("复制失败: {err}")}));
            }
        }
    }
    if copied > 0 {
        eprintln!("[ModelVault] 已发送 {copied} 个模型到绘画工具目录: {tool_dir}");
    }
    json!({
        "copied": copied,
        "toolDir": tool_dir,
        "skipped": skipped,
        "failed": failed,
    })
}

/// 删除模型同名 sidecar 候选 stat 裁剪（回收站清理使用）。
pub async fn existing_sidecar_files(model_id: &str) -> Vec<String> {
    let snapshot = stat_sidecar_set(model_id, None).await;
    snapshot
        .files
        .iter()
        .zip(snapshot.stats.iter())
        .filter(|(_, meta)| meta.is_some())
        .map(|(file, _)| file.to_string_lossy().into_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::CancelFlag;

    fn temp_root() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn filename_split_and_importable_detection() {
        let (base, ext, disabled) = split_model_file_name("a.v1.safetensors.disabled");
        assert_eq!(base, "a.v1");
        assert_eq!(ext, ".safetensors");
        assert!(disabled);
        assert!(!is_importable_model_file("a.DISABLED")); // 无主扩展名不在白名单
    }

    #[test]
    fn toggle_disabled_path_adds_and_removes_suffix() {
        assert_eq!(
            toggle_disabled_path(r"D:\m\a.safetensors", true),
            r"D:\m\a.safetensors.disabled"
        );
        assert_eq!(
            toggle_disabled_path(r"D:\m\a.safetensors.disabled", false),
            r"D:\m\a.safetensors"
        );
        assert_eq!(
            toggle_disabled_path(r"D:\m\a.safetensors", false),
            r"D:\m\a.safetensors"
        );
    }

    #[test]
    fn organize_plan_uses_tag_folder_labels() {
        let root = Path::new(r"D:\Models");
        let moves = vec![
            json!({"id": r"D:\Models\misc\a.safetensors", "subCategory": "role"}),
            json!({"id": r"D:\Models\misc\b.safetensors", "subCategory": ""}),
            json!({"id": r"D:\Models\LoRA\c.safetensors", "subCategory": ""}),
            json!({"id": r"D:\Models\misc\d.safetensors", "subCategory": "bad"}),
        ];
        let (planned, skipped) = plan_organize_moves(&moves, root);
        assert_eq!(planned.len(), 2);
        assert!(planned[0].1.ends_with(r"LoRA\角色\a.safetensors"));
        assert!(planned[1].1.ends_with(r"LoRA\b.safetensors"));
        assert_eq!(skipped.len(), 2);
        assert_eq!(skipped[0].1, "same-dir");
        assert_eq!(skipped[1].1, "invalid-tag");
    }

    #[tokio::test]
    async fn import_copies_model_and_sidecars_with_conflict_rename() {
        let dir = temp_root();
        let root = dir.path().join("lib");
        let target = root.join("LoRA");
        std::fs::create_dir_all(&target).unwrap();
        let source_dir = dir.path().join("incoming");
        std::fs::create_dir_all(&source_dir).unwrap();
        let source = source_dir.join("a.safetensors");
        std::fs::write(&source, b"model-bytes").unwrap();
        std::fs::write(source_dir.join("a.txt"), b"desc").unwrap();

        let cancel = CancelFlag::new();
        let result = import_one_source(
            &source.to_string_lossy(),
            "copy",
            &root,
            &target,
            &cancel,
            |_| {},
        )
        .await;
        assert!(result.imported);
        assert!(!result.renamed);
        assert!(target.join("a.safetensors").is_file());
        assert!(target.join("a.txt").is_file());

        // 同名冲突自动追加 (1) 且不覆盖
        let result = import_one_source(
            &source.to_string_lossy(),
            "copy",
            &root,
            &target,
            &cancel,
            |_| {},
        )
        .await;
        assert!(result.imported);
        assert!(result.renamed);
        assert!(target.join("a (1).safetensors").is_file());
        assert!(target.join("a (1).txt").is_file());
    }

    #[tokio::test]
    async fn move_model_moves_sidecars_and_warns_on_conflict() {
        let dir = temp_root();
        let src_dir = dir.path().join("a");
        let dst_dir = dir.path().join("b");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();
        let model = src_dir.join("m.safetensors");
        std::fs::write(&model, b"x").unwrap();
        std::fs::write(src_dir.join("m.txt"), b"note").unwrap();
        std::fs::write(dst_dir.join("m.png"), b"existing").unwrap();
        std::fs::write(src_dir.join("m.png"), b"new").unwrap();
        let new_path = dst_dir.join("m.safetensors");
        let warnings =
            move_model_with_sidecars(&model.to_string_lossy(), &new_path.to_string_lossy())
                .await
                .unwrap();
        assert!(new_path.is_file());
        assert!(!model.exists());
        assert!(dst_dir.join("m.txt").is_file());
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("已存在"));
    }

    #[tokio::test]
    async fn send_to_tool_dir_copies_flat_without_overwrite() {
        let dir = temp_root();
        let root = dir.path().join("lib");
        let tool = dir.path().join("tool");
        std::fs::create_dir_all(root.join("LoRA")).unwrap();
        std::fs::create_dir_all(&tool).unwrap();
        let model = root.join("LoRA").join("a.safetensors");
        std::fs::write(&model, b"x").unwrap();
        std::fs::write(root.join("LoRA").join("a.txt"), b"note").unwrap();
        let result = send_models_to_tool_dir(
            &[model.to_string_lossy().into_owned()],
            &root,
            &tool.to_string_lossy(),
        )
        .await;
        assert_eq!(result["copied"], 1);
        assert!(tool.join("a.safetensors").is_file());
        assert!(tool.join("a.txt").is_file());
        // 目标已存在同名 → skipped
        let result = send_models_to_tool_dir(
            &[model.to_string_lossy().into_owned()],
            &root,
            &tool.to_string_lossy(),
        )
        .await;
        assert_eq!(result["copied"], 0);
        assert_eq!(result["skipped"].as_array().unwrap().len(), 1);
    }
}
