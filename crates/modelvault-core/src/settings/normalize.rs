//! 应用设置纯规范化层（对齐旧 `store-settings-normalize.js`）。
//!
//! 默认值、旧版字段迁移、类型/枚举/长度收口。主进程加载/保存与备份恢复
//! 均经此入口，保证磁盘、内存与导入数据遵循同一套规则。

use std::collections::HashSet;

use serde_json::{json, Map, Value};

use super::BOOTSTRAP_SETTING_KEYS;

/// 支持的模型扩展名全集（与 `src/shared/model-extensions.js` 一致）。
pub const MODEL_EXTENSIONS: &[&str] = &[".safetensors", ".ckpt", ".pt", ".pth", ".bin"];
pub const MAX_TAGS: usize = 20;
pub const MAX_TAG_LEN: usize = 32;
pub const MAX_SAVED_VIEWS: usize = 20;
pub const MAX_SAVED_VIEW_NAME: usize = 30;
pub const MAX_VIEW_TAG_FILTERS: usize = 20;
pub const MAX_LIBRARY_PATH_LENGTH: usize = 1000;
pub const MAX_PROXY_URL_LEN: usize = 200;
pub const MAX_WARMUP_CONCURRENCY: i64 = 4;
pub const AUTO_WARMUP_CONCURRENCY: i64 = 0;

const VALID_THEMES: &[&str] = &["dark", "light", "system"];
const VALID_LANGUAGES: &[&str] = &["zh-CN", "en-US"];
const CARD_SIZE_KEYS: &[&str] = &["compact", "normal", "large"];
const VIEW_MODE_KEYS: &[&str] = &["grid", "list"];
const HASH_WARMUP_KEYS: &[&str] = &["candidates", "full", "off"];
const NSFW_BLUR_KEYS: &[&str] = &["off", "blur", "heavy"];
const PROXY_MODE_KEYS: &[&str] = &["system", "direct", "manual"];
pub const SORT_BY_KEYS: &[&str] = &[
    "name",
    "type",
    "size",
    "mtime",
    "added",
    "lastOpened",
    "openCount",
    "favorite",
    "rating",
];

/// 默认应用设置（键顺序与旧 JS 序列化一致）。
pub fn default_settings() -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("modelsFolder".into(), json!(""));
    map.insert("modelsFolders".into(), json!([]));
    map.insert("autoScan".into(), json!(true));
    map.insert("excludeDirs".into(), json!([]));
    map.insert("theme".into(), json!("system"));
    map.insert("language".into(), json!("zh-CN"));
    map.insert("accentColor".into(), json!("blue"));
    map.insert("cardSize".into(), json!("normal"));
    map.insert("viewMode".into(), json!("grid"));
    map.insert("sortBy".into(), json!("name"));
    map.insert("sortAsc".into(), json!(true));
    map.insert(
        "scanExtensions".into(),
        Value::Array(
            MODEL_EXTENSIONS
                .iter()
                .map(|ext| Value::String((*ext).to_string()))
                .collect(),
        ),
    );
    map.insert("showSize".into(), json!(true));
    map.insert("showMtime".into(), json!(true));
    map.insert("showParams".into(), json!(true));
    map.insert("civitaiEnabled".into(), json!(true));
    map.insert("proxyMode".into(), json!("system"));
    map.insert("proxyUrl".into(), json!(""));
    map.insert("toolDir".into(), json!(""));
    map.insert("nsfwBlur".into(), json!("blur"));
    map.insert("hideNsfwModels".into(), json!(false));
    map.insert("autoRescan".into(), json!(false));
    map.insert("autoCheckUpdate".into(), json!(true));
    map.insert("hashWarmup".into(), json!("candidates"));
    map.insert(
        "hashWarmupConcurrency".into(),
        json!(AUTO_WARMUP_CONCURRENCY),
    );
    map.insert("autoBackup".into(), json!(true));
    map.insert("savedViews".into(), json!([]));
    map.insert("shortcutOverrides".into(), json!({}));
    map
}

/// 默认引导设置。
pub fn default_bootstrap_settings() -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("modelsFolder".into(), json!(""));
    map.insert("modelsFolders".into(), json!([]));
    map.insert("proxyMode".into(), json!("system"));
    map.insert("proxyUrl".into(), json!(""));
    map.insert("toolDir".into(), json!(""));
    map
}

/// 默认库设置（剔除引导字段）。
pub fn default_library_settings() -> Map<String, Value> {
    let mut out = Map::new();
    for (key, value) in default_settings() {
        if !BOOTSTRAP_SETTING_KEYS.contains(&key.as_str()) {
            out.insert(key, value);
        }
    }
    out
}

fn is_known_extension(value: &str) -> bool {
    MODEL_EXTENSIONS.contains(&value)
}

fn normalize_extensions(raw: Option<&Value>) -> Value {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    if let Some(items) = raw.and_then(|v| v.as_array()) {
        for item in items {
            let Some(text) = item.as_str() else { continue };
            let ext = text.trim().to_lowercase();
            if !is_known_extension(&ext) {
                continue;
            }
            if seen.insert(ext.clone()) {
                out.push(Value::String(ext));
            }
        }
    }
    if out.is_empty() {
        out = MODEL_EXTENSIONS
            .iter()
            .map(|ext| Value::String((*ext).to_string()))
            .collect();
    }
    Value::Array(out)
}

fn normalize_accent_color(raw: Option<&Value>) -> String {
    let fallback = "blue".to_string();
    let Some(text) = raw.and_then(|v| v.as_str()) else {
        return fallback;
    };
    let value = text.trim();
    if is_hex_color(value) {
        return value.to_ascii_lowercase();
    }
    if !value.is_empty() && value.chars().count() <= 20 && !value.contains('#') {
        return value.to_string();
    }
    fallback
}

fn is_hex_color(value: &str) -> bool {
    value.len() == 7 && value.starts_with('#') && value[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

fn normalize_hash_concurrency(raw: Option<&Value>, fallback: i64) -> i64 {
    let Some(value) = raw else { return fallback };
    let Some(number) = value.as_f64() else {
        return fallback;
    };
    if !number.is_finite() {
        return fallback;
    }
    let floored = number.floor();
    floored.clamp(
        AUTO_WARMUP_CONCURRENCY as f64,
        MAX_WARMUP_CONCURRENCY as f64,
    ) as i64
}

fn normalize_view_tag_filters(raw: Option<&Value>) -> Value {
    let mut list: Vec<&str> = Vec::new();
    match raw {
        Some(Value::Array(items)) => {
            for item in items {
                if let Some(text) = item.as_str() {
                    list.push(text);
                }
            }
        }
        Some(Value::String(text)) if !text.is_empty() => list.push(text),
        _ => {}
    }
    let mut out: Vec<String> = Vec::new();
    for item in list {
        let tag: String = item.trim().chars().take(MAX_TAG_LEN).collect();
        if tag.is_empty() || out.iter().any(|existing| existing == &tag) {
            continue;
        }
        out.push(tag);
        if out.len() >= MAX_VIEW_TAG_FILTERS {
            break;
        }
    }
    Value::Array(out.into_iter().map(Value::String).collect())
}

fn normalize_saved_views(raw: Option<&Value>) -> Value {
    let Some(items) = raw.and_then(|v| v.as_array()) else {
        return json!([]);
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for view in items {
        let Some(obj) = view.as_object() else {
            continue;
        };
        let id = obj
            .get("id")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        let name = obj
            .get("name")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        if id.is_empty()
            || id.chars().count() > 40
            || name.is_empty()
            || name.chars().count() > MAX_SAVED_VIEW_NAME
            || seen.contains(&id)
        {
            continue;
        }
        seen.insert(id.clone());
        let text = |key: &str, max: usize, fallback: &str| -> String {
            obj.get(key)
                .and_then(|v| v.as_str())
                .map(|s| s.chars().take(max).collect())
                .unwrap_or_else(|| fallback.to_string())
        };
        let sort_by = obj
            .get("sortBy")
            .and_then(|v| v.as_str())
            .filter(|s| SORT_BY_KEYS.contains(s))
            .unwrap_or("name")
            .to_string();
        let sort_asc = obj.get("sortAsc").and_then(|v| v.as_bool()).unwrap_or(true);
        let tag_filters = obj.get("tagFilters").or_else(|| obj.get("tagFilter"));
        let mut view_out = Map::new();
        view_out.insert("id".into(), json!(id));
        view_out.insert("name".into(), json!(name));
        view_out.insert("search".into(), json!(text("search", 100, "")));
        view_out.insert("typeFilter".into(), json!(text("typeFilter", 20, "all")));
        view_out.insert("subFilter".into(), json!(text("subFilter", 50, "")));
        view_out.insert("baseFilter".into(), json!(text("baseFilter", 20, "")));
        view_out.insert("tagFilters".into(), normalize_view_tag_filters(tag_filters));
        view_out.insert(
            "showFavoritesOnly".into(),
            json!(obj.get("showFavoritesOnly").and_then(|v| v.as_bool()) == Some(true)),
        );
        view_out.insert(
            "showDuplicatesOnly".into(),
            json!(obj.get("showDuplicatesOnly").and_then(|v| v.as_bool()) == Some(true)),
        );
        view_out.insert(
            "showSuspectOnly".into(),
            json!(obj.get("showSuspectOnly").and_then(|v| v.as_bool()) == Some(true)),
        );
        view_out.insert("sortBy".into(), json!(sort_by));
        view_out.insert("sortAsc".into(), json!(sort_asc));
        out.push(Value::Object(view_out));
        if out.len() >= MAX_SAVED_VIEWS {
            break;
        }
    }
    Value::Array(out)
}

fn normalize_nsfw_blur(raw: Option<&Value>, fallback: &str) -> String {
    match raw {
        Some(Value::Bool(true)) => "blur".to_string(),
        Some(Value::Bool(false)) => "off".to_string(),
        Some(Value::String(text)) if NSFW_BLUR_KEYS.contains(&text.as_str()) => text.clone(),
        _ => fallback.to_string(),
    }
}

fn normalize_models_folders(raw_folders: Option<&Value>, models_folder: Option<&Value>) -> Value {
    let primary = models_folder
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let mut result: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut candidates: Vec<String> = Vec::new();
    if !primary.is_empty() {
        candidates.push(primary);
    }
    if let Some(items) = raw_folders.and_then(|v| v.as_array()) {
        for item in items {
            if let Some(text) = item.as_str() {
                let trimmed = text.trim();
                if !trimmed.is_empty() && trimmed.chars().count() <= MAX_LIBRARY_PATH_LENGTH {
                    candidates.push(trimmed.to_string());
                }
            }
        }
    }
    for folder in candidates {
        let key = folder.to_lowercase();
        if !seen.insert(key) {
            continue;
        }
        result.push(folder);
        if result.len() >= 20 {
            break;
        }
    }
    Value::Array(result.into_iter().map(Value::String).collect())
}

fn normalize_proxy_url(raw: Option<&Value>) -> String {
    let Some(text) = raw.and_then(|v| v.as_str()) else {
        return String::new();
    };
    let value = text.trim();
    if value.is_empty() {
        return String::new();
    }
    if value.chars().count() > MAX_PROXY_URL_LEN {
        return String::new();
    }
    if is_valid_proxy_url(value) {
        value.to_string()
    } else {
        String::new()
    }
}

fn is_valid_proxy_url(value: &str) -> bool {
    let Some((scheme, rest)) = value.split_once("://") else {
        return false;
    };
    matches!(scheme, "http" | "https" | "socks5")
        && !rest.is_empty()
        && !rest.chars().any(|c| c.is_whitespace())
}

/// 规范化引导字段（`modelsFolder`/`modelsFolders` + 机器级代理 + 工具目录）。
pub fn normalize_bootstrap_settings(raw: &Value) -> Map<String, Value> {
    let obj = raw.as_object();
    let models_folder_raw = obj.and_then(|o| o.get("modelsFolder"));
    let models_folder = models_folder_raw
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && s.chars().count() <= MAX_LIBRARY_PATH_LENGTH)
        .unwrap_or("")
        .to_string();
    let proxy_mode = obj
        .and_then(|o| o.get("proxyMode"))
        .and_then(|v| v.as_str())
        .filter(|s| PROXY_MODE_KEYS.contains(s))
        .unwrap_or("system")
        .to_string();
    let tool_dir = obj
        .and_then(|o| o.get("toolDir"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| s.chars().count() <= MAX_LIBRARY_PATH_LENGTH)
        .unwrap_or("")
        .to_string();
    let mut out = Map::new();
    out.insert("modelsFolder".into(), json!(models_folder));
    out.insert(
        "modelsFolders".into(),
        normalize_models_folders(
            obj.and_then(|o| o.get("modelsFolders")),
            Some(&json!(models_folder)),
        ),
    );
    out.insert("proxyMode".into(), json!(proxy_mode));
    out.insert(
        "proxyUrl".into(),
        json!(normalize_proxy_url(obj.and_then(|o| o.get("proxyUrl")))),
    );
    out.insert("toolDir".into(), json!(tool_dir));
    out
}

/// 规范化库字段：仅接受已知字段并校验类型（引导字段一律剔除）。
pub fn normalize_library_settings(raw: &Value) -> Map<String, Value> {
    let base = default_library_settings();
    let Some(obj) = raw.as_object() else {
        return base;
    };
    let bool_of = |key: &str| -> bool {
        obj.get(key)
            .and_then(|v| v.as_bool())
            .unwrap_or_else(|| base.get(key).and_then(|v| v.as_bool()).unwrap_or(false))
    };
    let mut out = Map::new();

    out.insert("autoScan".into(), json!(bool_of("autoScan")));

    let exclude_dirs = match obj.get("excludeDirs").and_then(|v| v.as_array()) {
        Some(items) => {
            let mut seen = HashSet::new();
            let mut list = Vec::new();
            for item in items {
                let Some(text) = item.as_str() else { continue };
                let lower = text.trim().to_lowercase();
                if lower.is_empty() || lower.chars().count() > 100 {
                    continue;
                }
                if seen.insert(lower.clone()) {
                    list.push(Value::String(lower));
                }
                if list.len() >= 100 {
                    break;
                }
            }
            Value::Array(list)
        }
        None => base.get("excludeDirs").cloned().unwrap_or(json!([])),
    };
    out.insert("excludeDirs".into(), exclude_dirs);

    let theme = obj
        .get("theme")
        .and_then(|v| v.as_str())
        .filter(|s| VALID_THEMES.contains(s))
        .unwrap_or("system")
        .to_string();
    out.insert("theme".into(), json!(theme));
    let language = obj
        .get("language")
        .and_then(|v| v.as_str())
        .filter(|s| VALID_LANGUAGES.contains(s))
        .unwrap_or("zh-CN")
        .to_string();
    out.insert("language".into(), json!(language));
    out.insert(
        "accentColor".into(),
        json!(normalize_accent_color(obj.get("accentColor"))),
    );
    let card_size = obj
        .get("cardSize")
        .and_then(|v| v.as_str())
        .filter(|s| CARD_SIZE_KEYS.contains(s))
        .unwrap_or("normal");
    out.insert("cardSize".into(), json!(card_size));
    let view_mode = obj
        .get("viewMode")
        .and_then(|v| v.as_str())
        .filter(|s| VIEW_MODE_KEYS.contains(s))
        .unwrap_or("grid");
    out.insert("viewMode".into(), json!(view_mode));
    let sort_by = obj
        .get("sortBy")
        .and_then(|v| v.as_str())
        .filter(|s| SORT_BY_KEYS.contains(s))
        .unwrap_or("name");
    out.insert("sortBy".into(), json!(sort_by));
    out.insert("sortAsc".into(), json!(bool_of("sortAsc")));
    out.insert(
        "scanExtensions".into(),
        normalize_extensions(obj.get("scanExtensions")),
    );
    out.insert("showSize".into(), json!(bool_of("showSize")));
    out.insert("showMtime".into(), json!(bool_of("showMtime")));
    out.insert("showParams".into(), json!(bool_of("showParams")));
    out.insert(
        "civitaiEnabled".into(),
        json!(obj
            .get("civitaiEnabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true)),
    );
    out.insert(
        "nsfwBlur".into(),
        json!(normalize_nsfw_blur(
            obj.get("nsfwBlur"),
            base.get("nsfwBlur")
                .and_then(|v| v.as_str())
                .unwrap_or("blur")
        )),
    );
    out.insert(
        "hideNsfwModels".into(),
        json!(obj.get("hideNsfwModels").and_then(|v| v.as_bool()) == Some(true)),
    );
    out.insert(
        "autoRescan".into(),
        json!(obj.get("autoRescan").and_then(|v| v.as_bool()) == Some(true)),
    );
    out.insert(
        "autoCheckUpdate".into(),
        json!(obj.get("autoCheckUpdate").and_then(|v| v.as_bool()) != Some(false)),
    );
    let hash_warmup = obj
        .get("hashWarmup")
        .and_then(|v| v.as_str())
        .filter(|s| HASH_WARMUP_KEYS.contains(s))
        .unwrap_or("candidates");
    out.insert("hashWarmup".into(), json!(hash_warmup));
    out.insert(
        "hashWarmupConcurrency".into(),
        json!(normalize_hash_concurrency(
            obj.get("hashWarmupConcurrency"),
            0
        )),
    );
    out.insert(
        "autoBackup".into(),
        json!(obj.get("autoBackup").and_then(|v| v.as_bool()) != Some(false)),
    );
    out.insert(
        "savedViews".into(),
        normalize_saved_views(obj.get("savedViews")),
    );
    out.insert(
        "shortcutOverrides".into(),
        Value::Object(normalize_shortcut_overrides(obj.get("shortcutOverrides"))),
    );
    out
}

/// 规范化合并设置：库字段 + 引导字段（引导覆盖库）。
pub fn normalize_settings(raw: &Value) -> Map<String, Value> {
    let mut merged = normalize_library_settings(raw);
    for (key, value) in normalize_bootstrap_settings(raw) {
        merged.insert(key, value);
    }
    merged
}

/* ---------------- 快捷键规范化（对齐 src/shared/shortcuts.js） ---------------- */

const SHORTCUT_DEFS: &[(&str, &str)] = &[
    ("focusSearch", "Ctrl+F"),
    ("selectAll", "Ctrl+A"),
    ("toggleFavorite", "Ctrl+D"),
    ("deleteSelected", "Delete"),
];

fn is_main_key(key: &str) -> bool {
    if key.len() == 1 {
        let b = key.as_bytes()[0];
        return b.is_ascii_lowercase() || b.is_ascii_digit();
    }
    if let Some(rest) = key.strip_prefix('f') {
        if let Ok(n) = rest.parse::<u32>() {
            return (1..=12).contains(&n) && rest == n.to_string();
        }
    }
    matches!(
        key,
        "delete" | "insert" | "home" | "end" | "pageup" | "pagedown"
    )
}

fn key_label(key: &str) -> String {
    match key {
        "delete" => "Delete".to_string(),
        "insert" => "Insert".to_string(),
        "home" => "Home".to_string(),
        "end" => "End".to_string(),
        "pageup" => "PageUp".to_string(),
        "pagedown" => "PageDown".to_string(),
        _ => key.to_uppercase(),
    }
}

/// 解析绑定文本，返回规范化展示串；非法返回 None。
pub fn parse_shortcut(text: &str) -> Option<String> {
    let raw = text.trim();
    if raw.is_empty() || raw.chars().count() > 24 {
        return None;
    }
    let parts: Vec<String> = raw
        .split('+')
        .map(|part| part.trim().to_lowercase())
        .collect();
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    let mut iter = parts.into_iter();
    let main_key = iter.next_back()?;
    if !is_main_key(&main_key) {
        return None;
    }
    let (mut has_mod, mut has_shift, mut has_alt) = (false, false, false);
    for part in iter {
        if part.is_empty() {
            return None;
        }
        match part.as_str() {
            "ctrl" | "control" | "cmd" | "command" | "meta" => {
                if has_mod {
                    return None;
                }
                has_mod = true;
            }
            "shift" => {
                if has_shift {
                    return None;
                }
                has_shift = true;
            }
            "alt" | "option" => {
                if has_alt {
                    return None;
                }
                has_alt = true;
            }
            _ => return None,
        }
    }
    if main_key.len() == 1
        && main_key
            .as_bytes()
            .first()
            .map(|b| b.is_ascii_alphanumeric())
            .unwrap_or(false)
        && !has_mod
    {
        return None;
    }
    let mut segments: Vec<String> = Vec::new();
    if has_mod {
        segments.push("Ctrl".to_string());
    }
    if has_shift {
        segments.push("Shift".to_string());
    }
    if has_alt {
        segments.push("Alt".to_string());
    }
    segments.push(key_label(&main_key));
    Some(segments.join("+"))
}

/// 规范化覆盖表（丢弃非法/冲突/等同默认的条目）。
pub fn normalize_shortcut_overrides(raw: Option<&Value>) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(obj) = raw.and_then(|v| v.as_object()) else {
        return out;
    };
    let mut defaults: Vec<(&str, String)> = Vec::new();
    for (key, def) in SHORTCUT_DEFS {
        defaults.push((*key, parse_shortcut(def).unwrap_or_default()));
    }
    let mut used: Vec<(String, &str)> = defaults
        .iter()
        .map(|(key, text)| (text.clone(), *key))
        .collect();
    for (key, default_text) in defaults.iter() {
        let Some(text) = obj.get(*key).and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(parsed) = parse_shortcut(text) else {
            continue;
        };
        if &parsed == default_text {
            continue;
        }
        if let Some((_, owner)) = used.iter().find(|(t, _)| t == &parsed) {
            if owner != key {
                continue;
            }
        }
        used.retain(|(text, _)| text != default_text);
        used.push((parsed.clone(), *key));
        out.insert((*key).to_string(), Value::String(parsed));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_legacy() {
        let defaults = default_settings();
        assert_eq!(defaults["theme"], "system");
        assert_eq!(defaults["language"], "zh-CN");
        assert_eq!(defaults["scanExtensions"].as_array().unwrap().len(), 5);
        assert_eq!(defaults["hashWarmupConcurrency"], 0);
        let lib = default_library_settings();
        assert!(lib.get("modelsFolder").is_none());
        let boot = default_bootstrap_settings();
        assert_eq!(boot["modelsFolder"], "");
    }

    #[test]
    fn normalizes_language_to_supported_locales() {
        let en = normalize_settings(&json!({ "language": "en-US" }));
        assert_eq!(en["language"], "en-US");
        let zh = normalize_settings(&json!({ "language": "zh-CN" }));
        assert_eq!(zh["language"], "zh-CN");
        // 非法/缺失/非字符串统一回退简体中文（默认语言）
        for raw in [
            json!({ "language": "fr-FR" }),
            json!({ "language": 1 }),
            json!({}),
        ] {
            let normalized = normalize_settings(&raw);
            assert_eq!(normalized["language"], "zh-CN");
        }
    }

    #[test]
    fn normalizes_invalid_values_and_types() {
        let raw = json!({
            "modelsFolder": "  D:\\Models  ",
            "modelsFolders": ["D:\\Models", "d:\\models", "E:\\Other"],
            "theme": "neon",
            "cardSize": "huge",
            "sortBy": "size",
            "scanExtensions": [".SAFETENSORS", ".exe", ".safetensors"],
            "nsfwBlur": true,
            "hashWarmupConcurrency": 99,
            "civitaiEnabled": false,
            "autoCheckUpdate": false,
            "proxyMode": "manual",
            "proxyUrl": "socks5://127.0.0.1:1080",
            "toolDir": "  C:\\Tools  ",
        });
        let settings = normalize_settings(&raw);
        assert_eq!(settings["modelsFolder"], "D:\\Models");
        assert_eq!(
            settings["modelsFolders"],
            json!(["D:\\Models", "E:\\Other"])
        );
        assert_eq!(settings["theme"], "system");
        assert_eq!(settings["cardSize"], "normal");
        assert_eq!(settings["sortBy"], "size");
        assert_eq!(settings["scanExtensions"], json!([".safetensors"]));
        assert_eq!(settings["nsfwBlur"], "blur");
        assert_eq!(settings["hashWarmupConcurrency"], 4);
        assert_eq!(settings["civitaiEnabled"], false);
        assert_eq!(settings["autoCheckUpdate"], false);
        assert_eq!(settings["proxyMode"], "manual");
        assert_eq!(settings["proxyUrl"], "socks5://127.0.0.1:1080");
        assert_eq!(settings["toolDir"], "C:\\Tools");
    }

    #[test]
    fn saved_views_and_tag_filters_normalize() {
        let raw = json!({
            "savedViews": [
                {"id": "v1", "name": " 我的视图 ", "tagFilters": ["a", "a", " b "], "showFavoritesOnly": true},
                {"id": "", "name": "bad"},
                {"id": "v2", "name": "old", "tagFilter": "legacy", "sortBy": "unknown"}
            ]
        });
        let settings = normalize_settings(&raw);
        let views = settings["savedViews"].as_array().unwrap();
        assert_eq!(views.len(), 2);
        assert_eq!(views[0]["name"], "我的视图");
        assert_eq!(views[0]["tagFilters"], json!(["a", "b"]));
        assert_eq!(views[0]["showFavoritesOnly"], true);
        assert_eq!(views[1]["tagFilters"], json!(["legacy"]));
        assert_eq!(views[1]["sortBy"], "name");
    }

    #[test]
    fn shortcuts_parse_and_dedupe() {
        assert_eq!(
            parse_shortcut("Ctrl+Shift+K").as_deref(),
            Some("Ctrl+Shift+K")
        );
        assert_eq!(parse_shortcut("Delete").as_deref(), Some("Delete"));
        assert!(parse_shortcut("K").is_none());
        assert!(parse_shortcut("Ctrl+Ctrl+K").is_none());
        let overrides = normalize_shortcut_overrides(Some(&json!({
            "focusSearch": "Ctrl+K",
            "selectAll": "Ctrl+K",
            "deleteSelected": "Delete"
        })));
        assert_eq!(overrides["focusSearch"], "Ctrl+K");
        assert!(overrides.get("selectAll").is_none(), "冲突覆盖应丢弃");
        assert!(overrides.get("deleteSelected").is_none(), "默认值不持久化");
    }
}
