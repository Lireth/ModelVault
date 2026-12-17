//! 文件过滤与扩展名识别（对齐 `shared/model-extensions.js` 与 `scanner/rules.js`）。

use std::collections::HashSet;
use std::path::Path;

/// 支持的模型扩展名（与 `src/shared/model-extensions.js` 一致）。
pub const MODEL_EXTENSIONS: &[&str] = &[".safetensors", ".ckpt", ".pt", ".pth", ".bin"];

/// 支持的图片扩展名（与旧 `IMAGE_EXTENSIONS` 一致）。
pub const IMAGE_EXTENSIONS: &[&str] = &[".png", ".jpg", ".jpeg", ".webp", ".gif", ".bmp"];

/// 内置排除目录（小写，与旧 scanner/watcher 共享清单一致）。
pub const BUILTIN_EXCLUDED_DIRS: &[&str] = &[
    "node_modules",
    ".git",
    ".modelvault",
    "$recycle.bin",
    "system volume information",
];

/// 提取小写扩展名（含点）；无扩展名返回空串。
pub fn extension_lower(path: &Path) -> String {
    path.extension()
        .map(|ext| format!(".{}", ext.to_string_lossy().to_lowercase()))
        .unwrap_or_default()
}

/// 是否为隐藏项或 `put_` 临时项（与旧正则 `/^(put_|\.)/i` 一致）。
pub fn is_hidden_or_temp_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.starts_with('.') || lower.starts_with("put_")
}

/// 目录名是否属于内置排除目录。
pub fn is_builtin_excluded_dir(name: &str) -> bool {
    let lower = name.to_lowercase();
    BUILTIN_EXCLUDED_DIRS.contains(&lower.as_str())
}

/// 目录名是否应排除（内置排除 + 用户排除，大小写不敏感）。
pub fn is_excluded_dir_name(name: &str, user_excludes_lower: &HashSet<String>) -> bool {
    let lower = name.to_lowercase();
    BUILTIN_EXCLUDED_DIRS.contains(&lower.as_str()) || user_excludes_lower.contains(&lower)
}

/// 规范化扩展名列表：小写并确保带前导点；去重保序。
pub fn normalize_extensions(raw: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in raw {
        let trimmed = item.trim().to_lowercase();
        if trimmed.is_empty() {
            continue;
        }
        let ext = if trimmed.starts_with('.') {
            trimmed
        } else {
            format!(".{trimmed}")
        };
        if seen.insert(ext.clone()) {
            out.push(ext);
        }
    }
    out
}

/// 判断文件是否命中扩展名过滤集合。
/// 与旧导入/扫描兼容：`.disabled` 双重后缀按去掉后的有效扩展名参与匹配。
pub fn matches_extensions(path: &Path, extensions_lower: &HashSet<String>) -> bool {
    if extensions_lower.is_empty() {
        return true;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let lower_name = name.to_lowercase();
    if let Some(stripped) = lower_name.strip_suffix(".disabled") {
        if let Some(dot) = stripped.rfind('.') {
            let ext = &stripped[dot..];
            if extensions_lower.contains(ext) {
                return true;
            }
        }
    }
    let ext = extension_lower(path);
    !ext.is_empty() && extensions_lower.contains(&ext)
}

/// 模型文件名有效扩展名（剥去 `.disabled` 后判断）。
pub fn model_extension(path: &Path) -> Option<String> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let lower = name.to_lowercase();
    let effective = lower.strip_suffix(".disabled").unwrap_or(&lower);
    let dot = effective.rfind('.')?;
    let ext = &effective[dot..];
    if MODEL_EXTENSIONS.contains(&ext) {
        Some(ext.to_string())
    } else {
        None
    }
}

/// 是否为受支持的模型文件（含 `.disabled`）。
pub fn is_model_file_name(name: &str) -> bool {
    model_extension(Path::new(name)).is_some()
}

/// 图片扩展名（小写含点）。
pub fn image_extension(path: &Path) -> Option<String> {
    let ext = extension_lower(path);
    if IMAGE_EXTENSIONS.contains(&ext.as_str()) {
        Some(ext)
    } else {
        None
    }
}

/// 是否为受支持的图片文件。
pub fn is_image_file_name(name: &str) -> bool {
    image_extension(Path::new(name)).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_model_extensions_including_disabled() {
        assert_eq!(
            model_extension(Path::new("a.safetensors")),
            Some(".safetensors".into())
        );
        assert_eq!(
            model_extension(Path::new("中文 模型.CKPT.disabled")),
            Some(".ckpt".into())
        );
        assert_eq!(model_extension(Path::new("a.txt")), None);
        assert!(!is_model_file_name("preview.png"));
    }

    #[test]
    fn recognizes_image_extensions() {
        assert_eq!(image_extension(Path::new("A.JPG")), Some(".jpg".into()));
        assert_eq!(image_extension(Path::new("video.mp4")), None);
    }

    #[test]
    fn hidden_and_excluded_rules_match_scanner() {
        assert!(is_hidden_or_temp_name(".modelvault"));
        assert!(is_hidden_or_temp_name("PUT_tmp"));
        assert!(is_hidden_or_temp_name("put_file"));
        assert!(!is_hidden_or_temp_name("model.safetensors"));
        assert!(is_builtin_excluded_dir("$Recycle.Bin"));
        assert!(is_builtin_excluded_dir("node_modules"));
        let mut user = HashSet::new();
        user.insert("draft".to_string());
        assert!(is_excluded_dir_name("Draft", &user));
        assert!(!is_excluded_dir_name("loras", &user));
    }

    #[test]
    fn extensions_filter_normalizes_and_matches_disabled() {
        let exts = normalize_extensions(&[".SAFETENSORS".into(), "ckpt".into()]);
        assert_eq!(exts, vec![".safetensors", ".ckpt"]);
        let set: HashSet<String> = exts.into_iter().collect();
        assert!(matches_extensions(Path::new("a.safetensors"), &set));
        assert!(matches_extensions(Path::new("b.CKPT.disabled"), &set));
        assert!(!matches_extensions(Path::new("c.png"), &set));
        assert!(matches_extensions(Path::new("c.png"), &HashSet::new()));
    }
}
