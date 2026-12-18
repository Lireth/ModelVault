//! 扫描规则（纯函数与常量，无 IO，对齐旧 `scanner/rules.js`）。

use std::collections::HashSet;

/// 支持的模型扩展名（与 `src/shared/model-extensions.js` 一致）。
pub const MODEL_EXTENSIONS: &[&str] = &[".safetensors", ".ckpt", ".pt", ".pth", ".bin"];
/// 支持的图片扩展名。
pub const IMAGE_EXTENSIONS: &[&str] = &[".png", ".jpg", ".jpeg", ".webp", ".gif", ".bmp"];
/// 禁用后缀。
pub const DISABLED_SUFFIX: &str = ".disabled";
/// 最大递归深度。
pub const MAX_SCAN_DEPTH: usize = 8;

const SCAN_EXCLUDED_DIRS: &[&str] = &[
    "node_modules",
    ".git",
    ".modelvault",
    "$recycle.bin",
    "system volume information",
];

fn is_excluded_dir_name(name: &str) -> bool {
    SCAN_EXCLUDED_DIRS
        .iter()
        .any(|excluded| excluded.eq_ignore_ascii_case(name))
}

/// 是否属于扫描/监控都应忽略的条目名（隐藏项与 put_ 临时项）。
pub fn is_excluded_scan_entry_name(name: &str) -> bool {
    name.starts_with('.') || name.to_ascii_lowercase().starts_with("put_")
}

/// 扫描/监控共享的目录名排除策略（小写用户排除集合）。
pub fn is_excluded_scan_name(name: &str, user_exclude: &HashSet<String>) -> bool {
    if is_excluded_scan_entry_name(name) || is_excluded_dir_name(name) {
        return true;
    }
    user_exclude.contains(&name.to_lowercase())
}

/// 条目可见性策略（隐藏/put_/符号链接/排除目录）。
pub fn is_visible_scan_entry(
    name: &str,
    is_symlink: bool,
    is_dir: bool,
    user_exclude: &HashSet<String>,
) -> bool {
    if is_excluded_scan_entry_name(name) || is_symlink {
        return false;
    }
    if is_dir && is_excluded_scan_name(name, user_exclude) {
        return false;
    }
    true
}

const FOLDER_RULES: &[(&str, &[&str])] = &[
    ("lora", &["lora", "loras"]),
    ("vae", &["vae", "vae_models"]),
    ("text_encoder", &["text_encoders", "text_encoder", "clip"]),
    (
        "checkpoint",
        &[
            "stable-diffusion",
            "stable_diffusion",
            "checkpoints",
            "checkpoint",
            "diffusion_models",
            "diffusers",
            "unet",
        ],
    ),
];

/// 按文件夹段匹配模型类型（仅文件夹规则，未命中返回空串）。
pub fn folder_type_of(lower_segments: &[String]) -> String {
    for (model_type, folders) in FOLDER_RULES {
        for seg in lower_segments {
            if folders.iter().any(|f| f == seg) {
                return (*model_type).to_string();
            }
        }
    }
    String::new()
}

fn find_word_boundary_pattern(lower: &str, needle: &str) -> bool {
    let mut start = 0usize;
    while let Some(idx) = lower[start..].find(needle) {
        let abs = start + idx;
        let before_ok = abs == 0
            || lower[..abs]
                .chars()
                .next_back()
                .map(|c| !c.is_ascii_alphanumeric() && c != '_')
                .unwrap_or(true);
        let after = abs + needle.len();
        let after_ok = after >= lower.len()
            || lower[after..]
                .chars()
                .next()
                .map(|c| !c.is_ascii_alphanumeric() && c != '_')
                .unwrap_or(true);
        if before_ok && after_ok {
            return true;
        }
        start = abs + needle.len();
    }
    false
}

fn has_sep_before(lower: &str, needle: &str, sep_ok: bool) -> bool {
    let mut start = 0usize;
    while let Some(idx) = lower[start..].find(needle) {
        let abs = start + idx;
        let before_ok = if abs == 0 {
            false
        } else {
            let prev = lower[..abs].chars().next_back().unwrap_or(' ');
            if sep_ok {
                matches!(prev, '-' | '_' | '.' | ' ')
            } else {
                !prev.is_ascii_alphanumeric()
            }
        };
        if before_ok {
            return true;
        }
        start = abs + needle.len();
    }
    false
}

fn has_word_then_sep(lower: &str, needle: &str) -> bool {
    let mut start = 0usize;
    while let Some(idx) = lower[start..].find(needle) {
        let abs = start + idx;
        let before_ok = abs == 0
            || lower[..abs]
                .chars()
                .next_back()
                .map(|c| !c.is_ascii_alphanumeric())
                .unwrap_or(true);
        let after = abs + needle.len();
        let after_ok = match lower[after..].chars().next() {
            Some(c) => matches!(c, '-' | '_' | '.' | ' '),
            None => false,
        };
        if before_ok && after_ok {
            return true;
        }
        start = abs + needle.len();
    }
    false
}

fn matches_lora_keyword(lower: &str) -> bool {
    let mut start = 0usize;
    while let Some(idx) = lower[start..].find("lora") {
        let abs = start + idx;
        let before_ok = abs > 0
            && lower[..abs]
                .chars()
                .next_back()
                .map(|c| matches!(c, '-' | '_' | '.' | ' '))
                .unwrap_or(false);
        let after = abs + 4;
        let after_ok = match lower[after..].chars().next() {
            None => true,
            Some(c) => matches!(c, '-' | '.' | '_' | ' ') || c.is_ascii_digit(),
        };
        if before_ok && after_ok {
            return true;
        }
        start = abs + 4;
    }
    false
}

/// 按文件名关键词兜底分类。
pub fn type_by_filename(file_name: &str) -> String {
    let lower = file_name.to_lowercase();
    if matches_lora_keyword(&lower) {
        return "lora".to_string();
    }
    if has_sep_before(&lower, "vae", true) {
        return "vae".to_string();
    }
    if lower.contains("text-encoder")
        || lower.contains("text_encoder")
        || lower.contains("text encoder")
        || has_word_then_sep(&lower, "t5")
        || has_word_then_sep(&lower, "clip")
    {
        return "text_encoder".to_string();
    }
    if [
        "checkpoint",
        "sd15",
        "sdxl",
        "sd3",
        "flux",
        "pony",
        "illustrious",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
    {
        return "checkpoint".to_string();
    }
    "other".to_string()
}

/// 根据相对路径文件夹段与文件名推断模型类型。
pub fn classify_model(rel_segments: &[String], file_name: &str) -> String {
    let lower: Vec<String> = rel_segments.iter().map(|s| s.to_lowercase()).collect();
    let folder_type = folder_type_of(&lower);
    if !folder_type.is_empty() {
        folder_type
    } else {
        type_by_filename(file_name)
    }
}

fn folder_name_to_tag(name: &str) -> &'static str {
    let lower = name.trim().to_lowercase();
    match lower.as_str() {
        "角色" | "role" => "role",
        "风格" | "style" => "style",
        "概念" | "concept" => "concept",
        "服饰" | "outfit" => "outfit",
        "背景" | "background" => "background",
        "姿势" | "pose" => "pose",
        "工具" | "tool" => "tool",
        _ => "",
    }
}

/// 按文件夹名推断自动分类标签（从直接父目录向根查找）。
pub fn classify_sub_category(rel_segments: &[String]) -> String {
    for seg in rel_segments.iter().rev() {
        let tag = folder_name_to_tag(seg);
        if !tag.is_empty() {
            return tag.to_string();
        }
    }
    String::new()
}

/// 由 birthtime/mtime 计算添加时间（毫秒）。
pub fn model_added_ms(birthtime_ms: f64, mtime_ms: f64) -> f64 {
    if birthtime_ms.is_finite() && birthtime_ms > 0.0 {
        birthtime_ms
    } else {
        mtime_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_rule_has_priority_and_filename_fallback() {
        let segs = vec!["MyModels".to_string(), "LoRA".to_string()];
        assert_eq!(classify_model(&segs, "anything.bin"), "lora");
        assert_eq!(
            classify_model(&[String::from("misc")], "flux-dev.safetensors"),
            "checkpoint"
        );
        assert_eq!(
            classify_model(&[String::from("misc")], "detail-tweaker.safetensors"),
            "other"
        );
        assert_eq!(classify_model(&[], "my_lora_v2.safetensors"), "lora");
        assert_eq!(classify_model(&[], "clip_l.safetensors"), "text_encoder");
    }

    #[test]
    fn sub_category_matches_chinese_and_english_folders() {
        let segs = vec!["loras".into(), "角色".into(), "sub".into()];
        assert_eq!(classify_sub_category(&segs), "role");
        let segs = vec!["x".into(), "Style".into()];
        assert_eq!(classify_sub_category(&segs), "style");
        assert_eq!(classify_sub_category(&["misc".to_string()]), "");
    }

    #[test]
    fn exclusions_match_legacy() {
        assert!(is_excluded_scan_entry_name(".hidden"));
        assert!(is_excluded_scan_entry_name("PUT_tmp"));
        let mut user = HashSet::new();
        user.insert("cache".to_string());
        assert!(is_excluded_scan_name("Cache", &user));
        assert!(is_excluded_scan_name(".modelvault", &user));
        assert!(!is_excluded_scan_name("LoRA", &user));
    }
}
