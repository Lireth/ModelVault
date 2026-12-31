//! 关联存储元数据（对齐旧 `store-meta.js` / `store-meta-normalize.js` /
//! `store-meta-journal.js` / `store-meta-persist.js` / `meta-relink.js`）。
//!
//! 存储位置与格式与 Electron 完全一致：
//! - `<root>/.modelvault/store.json`：`{ version: 1, models: { relKey: meta }, journalSeq }`
//! - `<root>/.modelvault/journal/delta-<seq>.json`：增量批次 `{ seq, entries }`
//! - 键为相对模型根目录的 POSIX 路径（`/` 分隔）。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::fs::atomic_write_file_async;
use crate::fs::utils::preserve_corrupted_file;
use crate::paths::{io_path, relative_within};

use super::{COVERS_DIR, DATA_DIR, DATA_FILE, JOURNAL_DIR};

pub const MAX_JOURNAL_SEQ: u64 = 1_000_000_000;
const MAX_TAG_LEN: usize = 32;
const MAX_TAGS: usize = 20;
const SAVE_RETRY_MAX_FAILURES: u32 = 6;

/// 批量写标注结果：`(updated, failed)`，失败项为 `(模型 id, 原因)`。
pub type SetModelMetaManyResult = (Vec<(String, Value)>, Vec<(String, String)>);

const VALID_SUB_CATEGORIES: &[&str] = &[
    "embedding",
    "controlnet",
    "upscale",
    "hypernetwork",
    "other",
    "role",
    "style",
    "concept",
    "outfit",
    "background",
    "pose",
    "tool",
    "base",
];

const IMAGE_EXTENSIONS: &[&str] = &[".png", ".jpg", ".jpeg", ".webp", ".gif", ".bmp"];

/// 模型键是否不可用于元数据表（空键、原型污染键、库外穿越形态）。
pub fn is_unsafe_model_key(key: &str) -> bool {
    if key.is_empty() || matches!(key, "__proto__" | "constructor" | "prototype") {
        return true;
    }
    if key.contains('\\') || key.starts_with('/') {
        return true;
    }
    let bytes = key.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return true;
    }
    key.split('/').any(|seg| seg == "..")
}

/// UTF-16 截断（与 JS String.prototype.slice 长度口径一致）。
pub fn truncate_utf16(text: &str, max_units: usize) -> String {
    let mut out = String::new();
    let mut units = 0usize;
    for ch in text.chars() {
        let add = ch.len_utf16();
        if units + add > max_units {
            break;
        }
        out.push(ch);
        units += add;
    }
    out
}

/// 截断后 trim（部分字段口径为 trim 再截断，由调用方选择顺序）。
fn trim_truncate(text: &str, max_units: usize) -> String {
    truncate_utf16(text.trim(), max_units)
}

fn slice_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn finite_number(value: Option<&Value>) -> Option<Value> {
    let value = value?;
    match value {
        Value::Number(n) => {
            if let Some(f) = n.as_f64() {
                f.is_finite().then(|| Value::Number(n.clone()))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn finite_f64(value: Option<&Value>) -> Option<f64> {
    value.and_then(|v| v.as_f64()).filter(|n| n.is_finite())
}

fn pick_legacy_res(value: Option<&Value>, legacy: &[Option<&Value>]) -> Value {
    if let Some(v) = finite_number(value) {
        return v;
    }
    let values: Vec<f64> = legacy.iter().filter_map(|item| finite_f64(*item)).collect();
    if values.is_empty() {
        Value::Null
    } else {
        f64_to_value(values.into_iter().fold(f64::INFINITY, f64::min))
    }
}

fn f64_to_value(value: f64) -> Value {
    if value.fract() == 0.0 && value >= i64::MIN as f64 && value <= i64::MAX as f64 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

fn is_hash64(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_civitai_url(value: &str) -> bool {
    let rest = if let Some(stripped) = value.strip_prefix("https://civitai.com/models/") {
        stripped
    } else if let Some(stripped) = value.strip_prefix("https://civitai.red/models/") {
        stripped
    } else {
        return false;
    };
    rest.chars()
        .next()
        .map(|c| c.is_ascii_digit())
        .unwrap_or(false)
}

fn normalize_cover_ref(value: &str, root: Option<&Path>) -> String {
    if value.is_empty() {
        return String::new();
    }
    let path = Path::new(value);
    if !path.is_absolute() {
        return value.to_string();
    }
    let Some(root) = root else {
        return String::new();
    };
    let Some(rel) = relative_within(path, root) else {
        return String::new();
    };
    rel.to_string_lossy().replace('\\', "/")
}

fn normalize_tags(raw: Option<&Value>) -> Value {
    let Some(items) = raw.and_then(|v| v.as_array()) else {
        return json!([]);
    };
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        let Some(text) = item.as_str() else { continue };
        let tag = truncate_utf16(text.trim(), MAX_TAG_LEN);
        if tag.is_empty() {
            continue;
        }
        let lower = tag.to_lowercase();
        if !seen.insert(lower) {
            continue;
        }
        out.push(Value::String(tag));
        if out.len() >= MAX_TAGS {
            break;
        }
    }
    Value::Array(out)
}

/// 规范化单条模型元数据（不可信输入容错，未知字段剔除）。
pub fn normalize_model_meta(raw: &Value, root: Option<&Path>) -> Option<Value> {
    let obj = raw.as_object()?;
    let str_of = |key: &str| obj.get(key).and_then(|v| v.as_str());

    let covers_raw = obj.get("covers").and_then(|v| v.as_array());
    let mut covers: Vec<Value> = Vec::new();
    if let Some(items) = covers_raw {
        for item in items {
            let Some(text) = item.as_str() else { continue };
            let healed = normalize_cover_ref(text, root);
            if !healed.is_empty() && healed.len() <= 500 {
                covers.push(Value::String(healed));
            }
            if covers.len() >= 50 {
                break;
            }
        }
    }
    if covers.is_empty() {
        if let Some(single) = str_of("cover").filter(|s| !s.is_empty()) {
            let healed = normalize_cover_ref(single, root);
            if !healed.is_empty() {
                covers.push(Value::String(healed));
            }
        }
    }
    let mut cover = str_of("cover")
        .map(|s| normalize_cover_ref(s, root))
        .unwrap_or_default();
    if cover.is_empty() {
        if let Some(Value::String(first)) = covers.first() {
            cover = first.clone();
        }
    }

    let mut out = Map::new();
    out.insert("cover".into(), json!(cover));
    out.insert("covers".into(), Value::Array(covers));
    out.insert(
        "alias".into(),
        json!(str_of("alias")
            .map(|s| trim_truncate(s, 100))
            .unwrap_or_default()),
    );
    out.insert(
        "note".into(),
        json!(str_of("note")
            .map(|s| truncate_utf16(s, 2000))
            .unwrap_or_default()),
    );
    out.insert(
        "noteSource".into(),
        json!(if str_of("noteSource") == Some("sidecar") {
            "sidecar"
        } else {
            ""
        }),
    );
    out.insert(
        "subCategory".into(),
        json!(str_of("subCategory")
            .filter(|s| VALID_SUB_CATEGORIES.contains(s))
            .unwrap_or("")),
    );
    out.insert(
        "triggerWords".into(),
        json!(str_of("triggerWords")
            .map(|s| trim_truncate(s, 1000))
            .unwrap_or_default()),
    );
    out.insert(
        "triggerWordsSource".into(),
        json!(match str_of("triggerWordsSource") {
            Some("sidecar") => "sidecar",
            Some("civitai") => "civitai",
            _ => "",
        }),
    );
    out.insert(
        "favorite".into(),
        json!(obj.get("favorite").and_then(|v| v.as_bool()) == Some(true)),
    );
    if let Some(value) = obj.get("nsfw").and_then(|v| v.as_bool()) {
        out.insert("nsfw".into(), json!(value));
    }
    let rating = obj
        .get("rating")
        .and_then(|v| v.as_i64())
        .filter(|n| (0..=5).contains(n))
        .unwrap_or(0);
    out.insert("rating".into(), json!(rating));
    out.insert(
        "hash".into(),
        json!(str_of("hash")
            .filter(|s| is_hash64(s))
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default()),
    );
    out.insert(
        "hashMtime".into(),
        finite_number(obj.get("hashMtime")).unwrap_or(json!(0)),
    );
    out.insert(
        "quickHash".into(),
        json!(str_of("quickHash")
            .filter(|s| is_hash64(s))
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default()),
    );
    out.insert(
        "quickHashMtime".into(),
        finite_number(obj.get("quickHashMtime")).unwrap_or(json!(0)),
    );
    let last_opened = finite_f64(obj.get("lastOpenedAt"))
        .filter(|n| *n > 0.0)
        .map(|n| n.round() as i64)
        .unwrap_or(0);
    out.insert("lastOpenedAt".into(), json!(last_opened));
    let open_count = obj
        .get("openCount")
        .and_then(|v| v.as_i64())
        .filter(|n| *n > 0)
        .map(|n| n.min(1_000_000_000))
        .unwrap_or(0);
    out.insert("openCount".into(), json!(open_count));
    out.insert(
        "civitaiUrl".into(),
        json!(str_of("civitaiUrl")
            .filter(|s| is_civitai_url(s))
            .unwrap_or("")),
    );
    out.insert(
        "baseModel".into(),
        json!(str_of("baseModel")
            .map(|s| trim_truncate(s, 100))
            .unwrap_or_default()),
    );
    out.insert(
        "civitaiMissHash".into(),
        json!(str_of("civitaiMissHash")
            .filter(|s| is_hash64(s))
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default()),
    );
    out.insert(
        "civitaiMissAt".into(),
        finite_f64(obj.get("civitaiMissAt"))
            .filter(|n| *n > 0.0)
            .map(|n| json!(n.round() as i64))
            .unwrap_or(json!(0)),
    );
    out.insert("tags".into(), normalize_tags(obj.get("tags")));
    let params = obj
        .get("params")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    let mut params_out = Map::new();
    params_out.insert(
        "steps".into(),
        finite_number(params.get("steps")).unwrap_or(Value::Null),
    );
    params_out.insert(
        "cfgMin".into(),
        pick_legacy_res(params.get("cfgMin"), &[params.get("cfg")]),
    );
    params_out.insert(
        "cfgMax".into(),
        pick_legacy_res(params.get("cfgMax"), &[params.get("cfg")]),
    );
    params_out.insert(
        "sampler".into(),
        json!(params
            .get("sampler")
            .and_then(|v| v.as_str())
            .map(|s| slice_chars(s, 100))
            .unwrap_or_default()),
    );
    params_out.insert(
        "scheduler".into(),
        json!(params
            .get("scheduler")
            .and_then(|v| v.as_str())
            .map(|s| slice_chars(s, 100))
            .unwrap_or_default()),
    );
    params_out.insert(
        "precision".into(),
        json!(params
            .get("precision")
            .and_then(|v| v.as_str())
            .map(|s| slice_chars(s, 20))
            .unwrap_or_default()),
    );
    params_out.insert(
        "resMin".into(),
        pick_legacy_res(
            params.get("resMin"),
            &[params.get("resMinW"), params.get("resMinH")],
        ),
    );
    params_out.insert(
        "resMax".into(),
        pick_legacy_res(
            params.get("resMax"),
            &[params.get("resMaxW"), params.get("resMaxH")],
        ),
    );
    out.insert("params".into(), Value::Object(params_out));
    Some(Value::Object(out))
}

/// 规范化整份 store.json 结构。
pub fn normalize_store_data(parsed: &Value, root: Option<&Path>) -> Value {
    let mut models = Map::new();
    if let Some(source) = parsed.get("models").and_then(|v| v.as_object()) {
        for (key, meta) in source {
            if is_unsafe_model_key(key) {
                continue;
            }
            if let Some(normalized) = normalize_model_meta(meta, root) {
                models.insert(key.clone(), normalized);
            }
        }
    }
    let mut out = Map::new();
    out.insert("version".into(), json!(1));
    out.insert("models".into(), Value::Object(models));
    Value::Object(out)
}

/// 规范化快照日志代际（不可信输入越界回退 0）。
pub fn normalize_snapshot_seq(value: Option<&Value>) -> u64 {
    value
        .and_then(|v| v.as_u64())
        .filter(|n| *n <= MAX_JOURNAL_SEQ)
        .unwrap_or(0)
}

/// 元数据是否不含任何用户价值数据（孤儿清理判定）。
pub fn is_empty_model_meta(meta: &Value) -> bool {
    let Some(obj) = meta.as_object() else {
        return true;
    };
    let p = obj.get("params").and_then(|v| v.as_object());
    let has_params = p
        .map(|params| {
            finite_f64(params.get("steps")).is_some()
                || finite_f64(params.get("cfgMin")).is_some()
                || finite_f64(params.get("cfgMax")).is_some()
                || finite_f64(params.get("resMin")).is_some()
                || finite_f64(params.get("resMax")).is_some()
                || params
                    .get("sampler")
                    .and_then(|v| v.as_str())
                    .map(|s| !s.is_empty())
                    .unwrap_or(false)
                || params
                    .get("scheduler")
                    .and_then(|v| v.as_str())
                    .map(|s| !s.is_empty())
                    .unwrap_or(false)
                || params
                    .get("precision")
                    .and_then(|v| v.as_str())
                    .map(|s| !s.is_empty())
                    .unwrap_or(false)
        })
        .unwrap_or(false);
    let non_empty_str = |key: &str| {
        obj.get(key)
            .and_then(|v| v.as_str())
            .map(|s| !s.is_empty())
            .unwrap_or(false)
    };
    let has_tags = obj
        .get("tags")
        .and_then(|v| v.as_array())
        .map(|arr| !arr.is_empty())
        .unwrap_or(false);
    let has_covers = obj
        .get("covers")
        .and_then(|v| v.as_array())
        .map(|arr| !arr.is_empty())
        .unwrap_or(false);
    let has_nsfw = obj.contains_key("nsfw");
    let positive = |key: &str| finite_f64(obj.get(key)).map(|n| n > 0.0).unwrap_or(false);
    !(non_empty_str("cover")
        || has_covers
        || non_empty_str("alias")
        || non_empty_str("note")
        || non_empty_str("subCategory")
        || non_empty_str("triggerWords")
        || has_tags
        || non_empty_str("civitaiUrl")
        || non_empty_str("baseModel")
        || obj.get("favorite").and_then(|v| v.as_bool()) == Some(true)
        || has_nsfw
        || positive("rating")
        || positive("lastOpenedAt")
        || positive("openCount")
        || non_empty_str("hash")
        || non_empty_str("quickHash")
        || non_empty_str("noteSource")
        || non_empty_str("triggerWordsSource")
        || has_params)
}

/* ---------------- 元数据重关联规划 ---------------- */

#[derive(Debug, Clone)]
struct RelinkOrphan {
    key: String,
    name: String,
    ext: String,
    dir: String,
    hash: String,
    hash_mtime: f64,
}

#[derive(Debug, Clone)]
struct RelinkNewcomer {
    key: String,
    name: String,
    ext: String,
    dir: String,
    mtime_ms: f64,
}

fn split_rel_key(key: &str) -> (String, String, String) {
    let slash = key.rfind('/');
    let (dir, file) = match slash {
        Some(idx) => (&key[..idx], &key[idx + 1..]),
        None => ("", key),
    };
    let dot = file.rfind('.');
    match dot {
        Some(idx) if idx > 0 => (
            dir.to_string(),
            file[..idx].to_string(),
            file[idx..].to_lowercase(),
        ),
        _ => (dir.to_string(), file.to_string(), String::new()),
    }
}

fn match_one_to_one<F, G, T>(
    orphans: &[RelinkOrphan],
    newcomers: &[RelinkNewcomer],
    used_orphans: &mut HashSet<String>,
    used_newcomers: &mut HashSet<String>,
    relinks: &mut Vec<(String, String)>,
    orphan_key_of: F,
    new_key_of: G,
) where
    F: Fn(&RelinkOrphan) -> Option<T>,
    G: Fn(&RelinkNewcomer) -> T,
    T: Eq + std::hash::Hash,
{
    let mut orphan_groups: HashMap<T, Vec<&RelinkOrphan>> = HashMap::new();
    for orphan in orphans {
        if used_orphans.contains(&orphan.key) {
            continue;
        }
        if let Some(group) = orphan_key_of(orphan) {
            orphan_groups.entry(group).or_default().push(orphan);
        }
    }
    let mut new_groups: HashMap<T, Vec<&RelinkNewcomer>> = HashMap::new();
    for newcomer in newcomers {
        if used_newcomers.contains(&newcomer.key) {
            continue;
        }
        new_groups
            .entry(new_key_of(newcomer))
            .or_default()
            .push(newcomer);
    }
    for (group, os) in orphan_groups {
        if os.len() != 1 {
            continue;
        }
        let Some(ns) = new_groups.get(&group) else {
            continue;
        };
        if ns.len() != 1 {
            continue;
        }
        let old_key = os[0].key.clone();
        let new_key = ns[0].key.clone();
        used_orphans.insert(old_key.clone());
        used_newcomers.insert(new_key.clone());
        relinks.push((old_key, new_key));
    }
}

/// 规划元数据重关联（R1 同名移动 / R2 同目录改名 / R3 哈希履历 mtime）。
pub fn plan_meta_relinks(
    orphans: &[(String, String, String, String, String, f64)],
    newcomers: &[(String, String, String, String, f64)],
) -> (Vec<(String, String)>, Vec<String>) {
    let orphans: Vec<RelinkOrphan> = orphans
        .iter()
        .map(|(key, name, ext, dir, hash, hash_mtime)| RelinkOrphan {
            key: key.clone(),
            name: name.clone(),
            ext: ext.clone(),
            dir: dir.clone(),
            hash: hash.clone(),
            hash_mtime: *hash_mtime,
        })
        .collect();
    let newcomers: Vec<RelinkNewcomer> = newcomers
        .iter()
        .map(|(key, name, ext, dir, mtime)| RelinkNewcomer {
            key: key.clone(),
            name: name.clone(),
            ext: ext.clone(),
            dir: dir.clone(),
            mtime_ms: *mtime,
        })
        .collect();
    let mut used_orphans = HashSet::new();
    let mut used_newcomers = HashSet::new();
    let mut relinks = Vec::new();
    match_one_to_one(
        &orphans,
        &newcomers,
        &mut used_orphans,
        &mut used_newcomers,
        &mut relinks,
        |o| Some(format!("{}|{}", o.ext, o.name)),
        |n| format!("{}|{}", n.ext, n.name),
    );
    match_one_to_one(
        &orphans,
        &newcomers,
        &mut used_orphans,
        &mut used_newcomers,
        &mut relinks,
        |o| Some(format!("{}|{}", o.ext, o.dir)),
        |n| format!("{}|{}", n.ext, n.dir),
    );
    match_one_to_one(
        &orphans,
        &newcomers,
        &mut used_orphans,
        &mut used_newcomers,
        &mut relinks,
        |o| {
            if !o.hash.is_empty() && o.hash_mtime > 0.0 {
                Some(format!("mtime:{}", o.hash_mtime as i64))
            } else {
                None
            }
        },
        |n| format!("mtime:{}", n.mtime_ms as i64),
    );
    let unmatched = orphans
        .iter()
        .filter(|o| !used_orphans.contains(&o.key))
        .map(|o| o.key.clone())
        .collect();
    (relinks, unmatched)
}

/// 相对目录是否落在子树集合内（`''` 仅根直属）。
pub fn is_rel_dir_in_scope(rel_dir: &str, dirs: &[String]) -> bool {
    dirs.iter().any(|d| {
        if d.is_empty() {
            rel_dir.is_empty()
        } else {
            rel_dir == d || rel_dir.starts_with(&format!("{d}/"))
        }
    })
}

/// 相对路径键是否落在子树集合内。
pub fn is_rel_key_in_scope(key: &str, dirs: &[String]) -> bool {
    let rel_dir = key.rfind('/').map(|idx| &key[..idx]).unwrap_or("");
    is_rel_dir_in_scope(rel_dir, dirs)
}

/* ---------------- 元数据存储运行时 ---------------- */

/// 持久化状态快照（`models:persistenceStatus` 响应形状）。
#[derive(Debug, Clone)]
pub struct PersistenceStatus {
    pub dirty_keys: usize,
    pub journal_entries: usize,
    pub load_unavailable: bool,
    pub save_retry_failures: u32,
    pub disk_full: bool,
    pub journal_quarantined: usize,
    pub last_error_at: u64,
    pub last_error_message: String,
}

impl PersistenceStatus {
    pub fn to_json(&self) -> Value {
        json!({
            "dirtyKeys": self.dirty_keys,
            "journalEntries": self.journal_entries,
            "loadUnavailable": self.load_unavailable,
            "saveRetryFailures": self.save_retry_failures,
            "retryPaused": self.save_retry_failures > SAVE_RETRY_MAX_FAILURES,
            "diskFull": self.disk_full,
            "journalQuarantined": self.journal_quarantined,
            "lastErrorAt": self.last_error_at,
            "lastErrorMessage": self.last_error_message,
        })
    }
}

#[derive(Debug, Clone)]
struct PendingReloadWrite {
    rel_key: String,
    normalized: Option<Value>,
    root: String,
}

/// 元数据存储（单库会话）。
#[derive(Debug, Default)]
pub struct MetaStore {
    root: Option<PathBuf>,
    data: Option<Value>,
    dirty_keys: BTreeSet<String>,
    journal_seq: u64,
    journal_entry_count: usize,
    snapshot_bytes: usize,
    has_snapshot: bool,
    mutation_version: u64,
    data_reset: bool,
    load_unavailable: bool,
    disk_full: bool,
    journal_quarantined: Vec<String>,
    save_retry_failures: u32,
    last_error_at: u64,
    last_error_message: String,
    reload_window: Option<Vec<PendingReloadWrite>>,
}

impl MetaStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    pub fn was_data_reset(&self) -> bool {
        self.data_reset
    }

    pub fn is_load_unavailable(&self) -> bool {
        self.load_unavailable
    }

    fn models(&self) -> Option<&Map<String, Value>> {
        self.data
            .as_ref()
            .and_then(|d| d.get("models"))
            .and_then(|v| v.as_object())
    }

    fn models_mut(&mut self) -> Option<&mut Map<String, Value>> {
        self.data
            .as_mut()
            .and_then(|d| d.get_mut("models"))
            .and_then(|v| v.as_object_mut())
    }

    /// 加载指定根目录的元数据（快照 + 增量日志回放 + 旧版迁移）。
    pub async fn load(&mut self, root: Option<PathBuf>) {
        self.root = root.clone();
        self.data_reset = false;
        self.load_unavailable = false;
        self.dirty_keys.clear();
        self.journal_seq = 0;
        self.journal_entry_count = 0;
        self.snapshot_bytes = 0;
        self.has_snapshot = false;
        self.mutation_version = 0;
        self.journal_quarantined.clear();
        self.disk_full = false;
        self.save_retry_failures = 0;
        self.last_error_at = 0;
        self.last_error_message.clear();
        self.data = Some(json!({"version": 1, "models": {}}));
        let Some(root) = root else {
            return;
        };
        let file = data_file_path(&root);
        let mut snapshot_seq = 0u64;
        match tokio::fs::read(io_path(&file)).await {
            Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                Ok(parsed) => {
                    self.data = Some(normalize_store_data(&parsed, Some(&root)));
                    self.has_snapshot = true;
                    self.snapshot_bytes = bytes.len();
                    snapshot_seq = normalize_snapshot_seq(parsed.get("journalSeq"));
                    self.journal_seq = snapshot_seq;
                }
                Err(_) => {
                    self.data_reset = true;
                    let _ = preserve_corrupted_file(&file, 3).await;
                    eprintln!(
                        "[ModelVault] 关联存储文件损坏，已备份后重置: {}",
                        file.display()
                    );
                    remove_journal_dir(&root).await;
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                self.load_journal(&root, 0).await;
                self.migrate_legacy(&root).await;
            }
            Err(err) => {
                self.data_reset = true;
                self.load_unavailable = true;
                eprintln!("[ModelVault] 关联存储暂不可读（非损坏，已保留文件与增量日志）: {err}");
            }
        }
        if !self.data_reset && self.has_snapshot {
            self.load_journal(&root, snapshot_seq).await;
        }
    }

    async fn load_journal(&mut self, root: &Path, snapshot_seq: u64) {
        let dir = journal_dir(root);
        let mut batches: Vec<(u64, String)> = Vec::new();
        let mut reader = match tokio::fs::read_dir(io_path(&dir)).await {
            Ok(reader) => reader,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
            Err(err) => {
                eprintln!("[ModelVault] 增量日志读取失败: {err}");
                return;
            }
        };
        while let Ok(Some(entry)) = reader.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(seq) = parse_delta_batch_name(&name) {
                batches.push((seq, name));
            }
        }
        batches.sort_by_key(|(seq, _)| *seq);
        let mut read_blocked = false;
        let mut loaded: Vec<(u64, Vec<Value>)> = Vec::new();
        for (file_seq, name) in batches {
            let file = dir.join(&name);
            let bytes = match tokio::fs::read(io_path(&file)).await {
                Ok(bytes) => bytes,
                Err(err) => {
                    read_blocked = true;
                    eprintln!(
                        "[ModelVault] 增量日志批次读取失败（非损坏，已中止回放）: {} {err}",
                        name
                    );
                    break;
                }
            };
            let parsed: Value = match serde_json::from_slice(&bytes) {
                Ok(value) => value,
                Err(err) => {
                    eprintln!("[ModelVault] 增量日志批次损坏，已隔离（{name}）: {err}");
                    self.journal_quarantined.push(name.clone());
                    let _ = tokio::fs::remove_file(io_path(&file)).await;
                    continue;
                }
            };
            let seq_ok = parsed.get("seq").and_then(|v| v.as_u64()) == Some(file_seq)
                && (1..=MAX_JOURNAL_SEQ).contains(&file_seq);
            let entries = parsed.get("entries").and_then(|v| v.as_array()).cloned();
            if !seq_ok || entries.is_none() {
                eprintln!(
                    "[ModelVault] 增量日志批次格式异常（seq 越界或与文件名不一致），已隔离（{name}）"
                );
                self.journal_quarantined.push(name.clone());
                let _ = tokio::fs::remove_file(io_path(&file)).await;
                continue;
            }
            loaded.push((file_seq, entries.unwrap()));
        }
        if read_blocked {
            self.data_reset = true;
            self.load_unavailable = true;
            return;
        }
        let root_opt = self.root.clone();
        for (file_seq, entries) in loaded {
            if file_seq <= snapshot_seq {
                continue;
            }
            let mut updates: Vec<(String, Option<Value>)> = Vec::new();
            for entry in &entries {
                let Some(key) = entry.get("key").and_then(|v| v.as_str()) else {
                    continue;
                };
                if is_unsafe_model_key(key) {
                    continue;
                }
                match entry.get("op").and_then(|v| v.as_str()) {
                    Some("set") => {
                        if let Some(meta) = entry.get("meta") {
                            if let Some(normalized) =
                                normalize_model_meta(meta, root_opt.as_deref())
                            {
                                updates.push((key.to_string(), Some(normalized)));
                            }
                        }
                    }
                    Some("del") => updates.push((key.to_string(), None)),
                    _ => {}
                }
            }
            if let Some(models) = self.models_mut() {
                for (key, meta) in updates {
                    match meta {
                        Some(meta) => {
                            models.insert(key, meta);
                        }
                        None => {
                            models.remove(&key);
                        }
                    }
                }
            }
            self.journal_seq = self.journal_seq.max(file_seq);
            self.journal_entry_count += entries.len();
        }
    }

    async fn migrate_legacy(&mut self, root: &Path) {
        let legacy_file = crate::paths::legacy_store_file();
        let Ok(bytes) = tokio::fs::read(io_path(&legacy_file)).await else {
            return;
        };
        let Ok(parsed) = serde_json::from_slice::<Value>(&bytes) else {
            return;
        };
        let Some(legacy_models) = parsed.get("models").and_then(|v| v.as_object()) else {
            return;
        };
        let covers_dir = root.join(DATA_DIR).join(COVERS_DIR);
        let mut imported = 0usize;
        for (abs_id, meta) in legacy_models {
            let Some(rel_key) = to_rel_key(root, abs_id) else {
                continue;
            };
            if is_unsafe_model_key(&rel_key) {
                continue;
            }
            let legacy_cover = meta
                .get("cover")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    meta.get("covers")
                        .and_then(|v| v.as_array())
                        .and_then(|arr| arr.first())
                        .and_then(|v| v.as_str())
                })
                .unwrap_or("")
                .to_string();
            let Some(mut normalized) = normalize_model_meta(meta, Some(root)) else {
                continue;
            };
            if !legacy_cover.is_empty() {
                let source = Path::new(&legacy_cover);
                if tokio::fs::try_exists(io_path(source))
                    .await
                    .unwrap_or(false)
                    && ensure_data_subdir(root, COVERS_DIR)
                {
                    let ext = source
                        .extension()
                        .map(|e| format!(".{}", e.to_string_lossy()))
                        .unwrap_or_default();
                    let dest_name = format!(
                        "{}{}",
                        crate::media::hash::md5_hex(legacy_cover.to_lowercase().as_bytes())
                            .chars()
                            .take(32)
                            .collect::<String>(),
                        ext
                    );
                    let dest = covers_dir.join(&dest_name);
                    if tokio::fs::copy(io_path(source), io_path(&dest))
                        .await
                        .is_ok()
                    {
                        let new_rel = format!("{DATA_DIR}/{COVERS_DIR}/{dest_name}");
                        if let Some(obj) = normalized.as_object_mut() {
                            obj.insert("cover".into(), json!(new_rel));
                            let mut covers = vec![json!(new_rel)];
                            if let Some(existing) = obj.get("covers").and_then(|v| v.as_array()) {
                                for item in existing {
                                    if item.as_str() != Some(new_rel.as_str()) {
                                        covers.push(item.clone());
                                    }
                                }
                            }
                            obj.insert("covers".into(), Value::Array(covers));
                        }
                    } else if let Some(obj) = normalized.as_object_mut() {
                        obj.insert("cover".into(), json!(""));
                    }
                } else if let Some(obj) = normalized.as_object_mut() {
                    obj.insert("cover".into(), json!(""));
                }
            }
            if let Some(models) = self.models_mut() {
                models.insert(rel_key, normalized);
            }
            imported += 1;
        }
        if imported > 0 {
            mark_dirty_internal(
                &mut self.dirty_keys,
                &mut self.mutation_version,
                "__migrated__",
            );
            self.dirty_keys.clear();
            let _ = self.save_now().await;
            eprintln!("[ModelVault] 已从旧版存储迁移 {imported} 条记录");
        }
    }

    /// 读取单条元数据（键为模型绝对路径）。
    pub fn get_model_meta(&self, model_id: &str) -> Option<Value> {
        let root = self.root.as_deref()?;
        let rel = to_rel_key(root, model_id)?;
        self.models()?.get(&rel).cloned()
    }

    pub fn get_meta_map_by_abs_path(&self) -> Map<String, Value> {
        let mut out = Map::new();
        let Some(root) = self.root.as_deref() else {
            return out;
        };
        let Some(models) = self.models() else {
            return out;
        };
        for (rel_key, meta) in models {
            let abs = root.join(rel_key);
            let abs_text = abs.to_string_lossy().into_owned();
            if to_rel_key(root, &abs_text).as_deref() != Some(rel_key.as_str()) {
                continue;
            }
            out.insert(abs_text, meta.clone());
        }
        out
    }

    pub fn model_ids_by_abs_path(&self) -> Vec<String> {
        let mut ids = Vec::new();
        let Some(root) = self.root.as_deref() else {
            return ids;
        };
        let Some(models) = self.models() else {
            return ids;
        };
        for rel_key in models.keys() {
            let abs = root.join(rel_key);
            let abs_text = abs.to_string_lossy().into_owned();
            if to_rel_key(root, &abs_text).as_deref() == Some(rel_key.as_str()) {
                ids.push(abs_text);
            }
        }
        ids
    }

    fn write_meta_entry(&mut self, model_id: &str, meta: &Value) -> Option<Value> {
        let root = self.root.clone()?;
        let rel_key = to_rel_key(&root, model_id)?;
        if is_unsafe_model_key(&rel_key) {
            return None;
        }
        let normalized = normalize_model_meta(meta, Some(&root))?;
        if let Some(models) = self.models_mut() {
            models.insert(rel_key.clone(), normalized.clone());
        }
        mark_dirty_internal(&mut self.dirty_keys, &mut self.mutation_version, &rel_key);
        if let Some(pending) = self.reload_window.as_mut() {
            pending.push(PendingReloadWrite {
                rel_key,
                normalized: Some(normalized.clone()),
                root: root.to_string_lossy().into_owned(),
            });
        }
        Some(normalized)
    }

    /// 写入单条模型元数据（整体覆写语义）。
    pub fn set_model_meta(&mut self, model_id: &str, meta: &Value) -> Option<Value> {
        if self.data.is_none() || model_id.is_empty() {
            return None;
        }
        self.write_meta_entry(model_id, meta)
    }

    /// 批量写入（单次调度；返回 updated/failed）。
    pub fn set_model_meta_many(&mut self, entries: &[(String, Value)]) -> SetModelMetaManyResult {
        let mut updated = Vec::new();
        let mut failed = Vec::new();
        if self.data.is_none() {
            return (updated, failed);
        }
        for (id, meta) in entries {
            if id.is_empty() {
                failed.push((id.clone(), "无效的模型标识".to_string()));
                continue;
            }
            match self.write_meta_entry(id, meta) {
                Some(normalized) => updated.push((id.clone(), normalized)),
                None => failed.push((
                    id.clone(),
                    "模型不在当前模型根目录内或元数据无效".to_string(),
                )),
            }
        }
        (updated, failed)
    }

    /// 删除单条元数据（模型移入回收站时调用）。
    pub fn remove_model_meta(&mut self, model_id: &str) -> bool {
        let Some(root) = self.root.clone() else {
            return false;
        };
        let Some(rel_key) = to_rel_key(&root, model_id) else {
            return false;
        };
        let existed = self
            .models_mut()
            .map(|models| models.remove(&rel_key).is_some())
            .unwrap_or(false);
        if !existed {
            return false;
        }
        mark_dirty_internal(&mut self.dirty_keys, &mut self.mutation_version, &rel_key);
        if let Some(pending) = self.reload_window.as_mut() {
            pending.push(PendingReloadWrite {
                rel_key,
                normalized: None,
                root: root.to_string_lossy().into_owned(),
            });
        }
        true
    }

    /// 移动/改名后迁移元数据键（整体覆盖目标幽灵标注）。
    pub fn rename_model_meta(&mut self, old_id: &str, new_id: &str) -> bool {
        let Some(root) = self.root.clone() else {
            return false;
        };
        let Some(old_key) = to_rel_key(&root, old_id) else {
            return false;
        };
        let Some(new_key) = to_rel_key(&root, new_id) else {
            return false;
        };
        if old_key == new_key || is_unsafe_model_key(&old_key) || is_unsafe_model_key(&new_key) {
            return false;
        }
        let Some(meta) = self.models().and_then(|m| m.get(&old_key)).cloned() else {
            return false;
        };
        if let Some(models) = self.models_mut() {
            models.insert(new_key.clone(), meta);
            models.remove(&old_key);
        }
        mark_dirty_internal(&mut self.dirty_keys, &mut self.mutation_version, &old_key);
        mark_dirty_internal(&mut self.dirty_keys, &mut self.mutation_version, &new_key);
        true
    }

    /// 扫描后重关联：迁移可确定配对的孤儿标注，清理空孤儿，保守保留含数据孤儿。
    pub fn relink_scanned_meta(
        &mut self,
        scanned: &[Value],
        affected_dirs: Option<&[String]>,
        exclude_dirs: Option<&[String]>,
    ) -> (usize, usize, usize) {
        let Some(root) = self.root.clone() else {
            return (0, 0, 0);
        };
        let Some(models_snapshot) = self.models().cloned() else {
            return (0, 0, 0);
        };
        let in_scope = |key: &str| -> bool {
            let affected_ok = affected_dirs
                .map(|dirs| is_rel_key_in_scope(key, dirs))
                .unwrap_or(true);
            let excluded = exclude_dirs
                .map(|dirs| is_rel_key_in_scope(key, dirs))
                .unwrap_or(false);
            affected_ok && !excluded
        };
        let mut current_keys: HashSet<String> = HashSet::new();
        let mut newcomers: Vec<(String, String, String, String, f64)> = Vec::new();
        for model in scanned {
            let Some(id) = model.get("id").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(key) = to_rel_key(&root, id) else {
                continue;
            };
            current_keys.insert(key.clone());
            if !models_snapshot.contains_key(&key) {
                let (dir, name, ext) = split_rel_key(&key);
                let mtime = finite_f64(model.get("mtimeMs")).unwrap_or(0.0);
                newcomers.push((key, name, ext, dir, mtime));
            }
        }
        let mut orphans = Vec::new();
        for (key, meta) in &models_snapshot {
            if current_keys.contains(key) {
                continue;
            }
            if !in_scope(key) {
                continue;
            }
            let (dir, name, ext) = split_rel_key(key);
            let hash = meta
                .get("hash")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let hash_mtime = finite_f64(meta.get("hashMtime")).unwrap_or(0.0);
            orphans.push((key.clone(), name, ext, dir, hash, hash_mtime));
        }
        if orphans.is_empty() {
            return (0, 0, 0);
        }
        let (relinks, unmatched) = plan_meta_relinks(&orphans, &newcomers);
        for (old_key, new_key) in &relinks {
            if let Some(models) = self.models_mut() {
                if let Some(meta) = models.get(old_key).cloned() {
                    models.insert(new_key.clone(), meta);
                    models.remove(old_key);
                }
            }
            mark_dirty_internal(&mut self.dirty_keys, &mut self.mutation_version, old_key);
            mark_dirty_internal(&mut self.dirty_keys, &mut self.mutation_version, new_key);
        }
        let mut pruned_empty = 0usize;
        for key in &unmatched {
            let is_empty = self
                .models()
                .and_then(|m| m.get(key))
                .map(is_empty_model_meta)
                .unwrap_or(false);
            if is_empty {
                if let Some(models) = self.models_mut() {
                    models.remove(key);
                }
                mark_dirty_internal(&mut self.dirty_keys, &mut self.mutation_version, key);
                pruned_empty += 1;
            }
        }
        let retained = unmatched.len().saturating_sub(pruned_empty);
        (relinks.len(), pruned_empty, retained)
    }

    /// 元数据引用的全部封面相对路径（孤儿封面清理保留名单）。
    pub fn referenced_covers(&self) -> HashSet<String> {
        let mut refs = HashSet::new();
        let Some(models) = self.models() else {
            return refs;
        };
        for meta in models.values() {
            if let Some(cover) = meta.get("cover").and_then(|v| v.as_str()) {
                if !cover.is_empty() {
                    refs.insert(cover.to_string());
                }
            }
            if let Some(covers) = meta.get("covers").and_then(|v| v.as_array()) {
                for item in covers {
                    if let Some(text) = item.as_str() {
                        refs.insert(text.to_string());
                    }
                }
            }
        }
        refs
    }

    /* ---------------- 持久化 ---------------- */

    fn record_error(&mut self, message: String) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        self.last_error_at = now;
        self.last_error_message = message;
    }

    /// 立即写全量快照（原子写 + 清理增量日志）。
    pub async fn save_now(&mut self) {
        self.run_save(true).await;
    }

    /// 增量落盘（脏键写日志；达到合并阈值自动快照）。
    pub async fn save_delta_now(&mut self) {
        self.run_save(false).await;
    }

    /// 等待写盘完成（本实现保存为同步串行，flush 等价于按脏状态落盘）。
    pub async fn flush(&mut self) {
        if !self.dirty_keys.is_empty() || self.journal_entry_count > 0 {
            self.save_now().await;
        }
    }

    async fn run_save(&mut self, force_snapshot: bool) {
        let Some(root) = self.root.clone() else {
            return;
        };
        if self.data.is_none() || self.load_unavailable {
            return;
        }
        if self.is_root_suppressed(&root) {
            return;
        }
        if !is_root_available(&root).await {
            return;
        }
        let keys: Vec<String> = self.dirty_keys.iter().cloned().collect();
        let threshold = compute_journal_compact_threshold(self.snapshot_bytes);
        let should_snapshot = force_snapshot
            || !self.has_snapshot
            || self.journal_entry_count + keys.len() >= threshold;
        if should_snapshot {
            self.write_snapshot(&root).await;
        } else if !keys.is_empty() {
            self.write_delta_journal(&root, &keys).await;
        }
    }

    async fn write_snapshot(&mut self, root: &Path) -> bool {
        let Some(data) = self.data.clone() else {
            return false;
        };
        if !ensure_data_dir(root).await {
            return false;
        }
        let version_at_write = self.mutation_version;
        let models = data.get("models").cloned().unwrap_or_else(|| json!({}));
        let mut payload = Map::new();
        payload.insert("version".into(), json!(1));
        payload.insert("models".into(), models);
        payload.insert("journalSeq".into(), json!(self.journal_seq));
        let text = match serde_json::to_vec(&Value::Object(payload)) {
            Ok(text) => text,
            Err(err) => {
                self.record_error(format!("快照序列化失败: {err}"));
                return false;
            }
        };
        let file = data_file_path(root);
        if let Err(err) = atomic_write_file_async(&file, &text, false).await {
            self.record_error(format!("快照写入失败: {}", err.message));
            self.save_retry_failures = self.save_retry_failures.saturating_add(1);
            return false;
        }
        self.has_snapshot = true;
        self.journal_entry_count = 0;
        self.snapshot_bytes = text.len();
        if self.mutation_version == version_at_write {
            self.dirty_keys.clear();
        }
        self.disk_full = false;
        self.save_retry_failures = 0;
        remove_journal_dir(root).await;
        true
    }

    async fn write_delta_journal(&mut self, root: &Path, keys: &[String]) -> bool {
        if !ensure_data_dir(root).await {
            return false;
        }
        let version_at_write = self.mutation_version;
        let seq = self.journal_seq + 1;
        let mut entries = Vec::new();
        let mut written: Vec<(String, Option<Value>)> = Vec::new();
        let models = self.models().cloned().unwrap_or_default();
        for key in keys {
            if is_unsafe_model_key(key) {
                continue;
            }
            let meta = models.get(key).cloned();
            written.push((key.clone(), meta.clone()));
            match meta {
                Some(meta) => entries.push(json!({"op": "set", "key": key, "meta": meta})),
                None => entries.push(json!({"op": "del", "key": key})),
            }
        }
        if entries.is_empty() {
            if self.mutation_version == version_at_write {
                self.dirty_keys.clear();
            }
            return true;
        }
        let journal_dir = journal_dir(root);
        if let Err(err) = tokio::fs::create_dir(io_path(&journal_dir)).await {
            if err.kind() != std::io::ErrorKind::AlreadyExists {
                self.record_error(format!("增量日志目录不可用: {err}"));
                return false;
            }
        }
        let file = journal_dir.join(format!("delta-{seq:012}.json"));
        let payload = json!({"seq": seq, "entries": entries});
        let text = match serde_json::to_vec(&payload) {
            Ok(text) => text,
            Err(err) => {
                self.record_error(format!("增量日志序列化失败: {err}"));
                return false;
            }
        };
        if let Err(err) = atomic_write_file_async(&file, &text, false).await {
            self.record_error(format!("增量日志写入失败: {}", err.message));
            self.save_retry_failures = self.save_retry_failures.saturating_add(1);
            return false;
        }
        self.journal_seq = seq;
        self.journal_entry_count += entries.len();
        self.disk_full = false;
        self.save_retry_failures = 0;
        let current = self.models().cloned().unwrap_or_default();
        for (key, meta_at_write) in written {
            let unchanged = match meta_at_write {
                None => !current.contains_key(&key),
                Some(meta) => current.get(&key) == Some(&meta),
            };
            if unchanged {
                self.dirty_keys.remove(&key);
            }
        }
        true
    }

    /* ---------------- 恢复屏障窗口 ---------------- */

    pub fn begin_root_reload_window(&mut self, root: &str) -> bool {
        if self.reload_window.is_some() {
            return true;
        }
        let Some(current) = self.root.as_deref() else {
            return false;
        };
        if root.is_empty() || !same_path_ignore_case(root, &current.to_string_lossy()) {
            return false;
        }
        self.reload_window = Some(Vec::new());
        true
    }

    pub fn end_root_reload_window(&mut self) -> bool {
        let Some(pending) = self.reload_window.take() else {
            return false;
        };
        let current = self
            .root
            .as_ref()
            .map(|r| r.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut replayed = false;
        for item in pending {
            if current.is_empty() || !same_path_ignore_case(&item.root, &current) {
                continue;
            }
            if let Some(models) = self.models_mut() {
                match item.normalized {
                    Some(meta) => {
                        models.insert(item.rel_key.clone(), meta);
                    }
                    None => {
                        models.remove(&item.rel_key);
                    }
                }
            }
            mark_dirty_internal(
                &mut self.dirty_keys,
                &mut self.mutation_version,
                &item.rel_key,
            );
            replayed = true;
        }
        let _ = replayed;
        true
    }

    fn is_root_suppressed(&self, root: &Path) -> bool {
        if self.reload_window.is_none() {
            return false;
        }
        self.root
            .as_ref()
            .map(|r| same_path_ignore_case(&r.to_string_lossy(), &root.to_string_lossy()))
            .unwrap_or(false)
    }

    pub async fn repair(&mut self) -> Result<Value, String> {
        let Some(root) = self.root.clone() else {
            return Err("尚未选择模型库".to_string());
        };
        let _ = root;
        if self.load_unavailable {
            return Err(
                "关联存储暂不可读，修复会用内存数据覆盖磁盘内容，已取消；请修复磁盘后重新打开模型库"
                    .to_string(),
            );
        }
        let cleared = self.journal_quarantined.len();
        if cleared == 0 && self.dirty_keys.is_empty() && self.journal_entry_count == 0 {
            return Ok(json!({"repaired": true, "clearedBatches": 0}));
        }
        self.save_now().await;
        let status = self.persistence_status();
        if status.dirty_keys > 0 {
            let msg = if status.last_error_message.is_empty() {
                "数据尚未写入模型库，请稍后重试"
            } else {
                &status.last_error_message
            };
            return Err(format!("修复未能完成：{msg}"));
        }
        self.journal_quarantined.clear();
        Ok(json!({"repaired": true, "clearedBatches": cleared}))
    }

    pub fn persistence_status(&self) -> PersistenceStatus {
        PersistenceStatus {
            dirty_keys: self.dirty_keys.len(),
            journal_entries: self.journal_entry_count,
            load_unavailable: self.load_unavailable,
            save_retry_failures: self.save_retry_failures,
            disk_full: self.disk_full,
            journal_quarantined: self.journal_quarantined.len(),
            last_error_at: self.last_error_at,
            last_error_message: self.last_error_message.clone(),
        }
    }
}

pub fn same_path_ignore_case(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn mark_dirty_internal(keys: &mut BTreeSet<String>, version: &mut u64, key: &str) {
    keys.insert(key.to_string());
    *version += 1;
}

fn compute_journal_compact_threshold(snapshot_bytes: usize) -> usize {
    let bytes = snapshot_bytes as f64;
    let entries = (bytes / (8.0 * 1024.0)).ceil() as usize;
    entries.clamp(200, 1000)
}

fn parse_delta_batch_name(name: &str) -> Option<u64> {
    let rest = name.strip_prefix("delta-")?;
    let seq = rest.strip_suffix(".json")?;
    if seq.is_empty() || !seq.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    seq.parse().ok()
}

/// 绝对路径 → 相对键（POSIX '/' 分隔）；不在根内返回 None。
pub fn to_rel_key(root: &Path, abs_path: &str) -> Option<String> {
    if root.as_os_str().is_empty() || abs_path.is_empty() {
        return None;
    }
    let rel = relative_within(Path::new(abs_path), root)?;
    if rel.as_os_str().is_empty() {
        return None;
    }
    Some(rel.to_string_lossy().replace('\\', "/"))
}

pub fn data_file_path(root: &Path) -> PathBuf {
    root.join(DATA_DIR).join(DATA_FILE)
}

pub fn journal_dir(root: &Path) -> PathBuf {
    root.join(DATA_DIR).join(JOURNAL_DIR)
}

async fn remove_journal_dir(root: &Path) {
    let dir = journal_dir(root);
    let _ = tokio::fs::remove_dir_all(io_path(&dir)).await;
}

async fn is_root_available(root: &Path) -> bool {
    tokio::fs::metadata(io_path(root))
        .await
        .map(|meta| meta.is_dir())
        .unwrap_or(false)
}

async fn ensure_data_dir(root: &Path) -> bool {
    let data_dir = root.join(DATA_DIR);
    match tokio::fs::create_dir(io_path(&data_dir)).await {
        Ok(()) => true,
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => true,
        Err(err) => {
            eprintln!("[ModelVault] 关联存储目录不可用: {err}");
            false
        }
    }
}

pub fn ensure_data_subdir(root: &Path, subdir: &str) -> bool {
    crate::media::storage::ensure_library_subdir(root, subdir)
}

/// 封面图片扩展名判断（用于封面校验/清理）。
pub fn is_image_extension(ext: &str) -> bool {
    IMAGE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn normalizes_model_meta_like_legacy() {
        let root = Path::new(r"D:\Models");
        let raw = json!({
            "alias": "  My Model  ",
            "note": "hello",
            "favorite": true,
            "nsfw": false,
            "rating": 4,
            "hash": "A".repeat(64),
            "quickHash": "not-a-hash",
            "tags": ["A", "a", "b", "  c  "],
            "covers": ["D:\\Models\\.modelvault\\covers\\a.png", "relative.png", "C:\\outside.png"],
            "cover": "D:\\Models\\.modelvault\\covers\\a.png",
            "params": {"steps": 20, "cfg": 7, "sampler": "Euler", "resMinW": 512, "resMinH": 768},
            "civitaiUrl": "https://civitai.com/models/12345",
            "subCategory": "role",
            "unknown": "drop",
        });
        let meta = normalize_model_meta(&raw, Some(root)).unwrap();
        assert_eq!(meta["alias"], "My Model");
        assert_eq!(meta["favorite"], true);
        assert_eq!(meta["nsfw"], false);
        assert_eq!(meta["rating"], 4);
        assert_eq!(meta["hash"], "a".repeat(64));
        assert_eq!(meta["quickHash"], "");
        assert_eq!(meta["tags"], json!(["A", "b", "c"]));
        assert_eq!(
            meta["covers"],
            json!([".modelvault/covers/a.png", "relative.png"])
        );
        assert_eq!(meta["cover"], ".modelvault/covers/a.png");
        assert_eq!(meta["params"]["cfgMin"], 7);
        assert_eq!(meta["params"]["cfgMax"], 7);
        assert_eq!(meta["params"]["resMin"], 512);
        assert_eq!(meta["params"]["resMax"], Value::Null);
        assert_eq!(meta["civitaiUrl"], "https://civitai.com/models/12345");
        assert!(meta.get("unknown").is_none());
    }

    #[test]
    fn nsfw_tristate_omitted_when_unset() {
        let meta = normalize_model_meta(&json!({"alias": "x"}), None).unwrap();
        assert!(meta.get("nsfw").is_none());
        let meta = normalize_model_meta(&json!({"nsfw": true}), None).unwrap();
        assert_eq!(meta["nsfw"], true);
        let meta = normalize_model_meta(&json!({"nsfw": false}), None).unwrap();
        assert_eq!(meta["nsfw"], false);
    }

    #[test]
    fn unsafe_keys_are_rejected() {
        assert!(is_unsafe_model_key("__proto__"));
        assert!(is_unsafe_model_key("a\\b"));
        assert!(is_unsafe_model_key("../x"));
        assert!(is_unsafe_model_key("C:/x"));
        assert!(!is_unsafe_model_key("LoRA/a.safetensors"));
    }

    #[test]
    fn relink_matches_move_rename_and_hash_mtime() {
        let orphans = vec![
            (
                "LoRA/a.safetensors".to_string(),
                "a".to_string(),
                ".safetensors".to_string(),
                "LoRA".to_string(),
                "".to_string(),
                0.0,
            ),
            (
                "LoRA/old.safetensors".to_string(),
                "old".to_string(),
                ".safetensors".to_string(),
                "LoRA".to_string(),
                "h".to_string(),
                0.0,
            ),
            (
                "base/z.safetensors".to_string(),
                "z".to_string(),
                ".safetensors".to_string(),
                "base".to_string(),
                "h".to_string(),
                1234.0,
            ),
        ];
        let newcomers = vec![
            (
                "Other/a.safetensors".to_string(),
                "a".to_string(),
                ".safetensors".to_string(),
                "Other".to_string(),
                10.0,
            ),
            (
                "LoRA/x.safetensors".to_string(),
                "x".to_string(),
                ".safetensors".to_string(),
                "LoRA".to_string(),
                20.0,
            ),
            (
                "moved/renamed.safetensors".to_string(),
                "renamed".to_string(),
                ".safetensors".to_string(),
                "moved".to_string(),
                1234.0,
            ),
        ];
        let (relinks, unmatched) = plan_meta_relinks(&orphans, &newcomers);
        assert_eq!(relinks.len(), 3);
        assert!(relinks.contains(&(
            "LoRA/a.safetensors".to_string(),
            "Other/a.safetensors".to_string()
        )));
        assert!(relinks.contains(&(
            "LoRA/old.safetensors".to_string(),
            "LoRA/x.safetensors".to_string()
        )));
        assert!(relinks.contains(&(
            "base/z.safetensors".to_string(),
            "moved/renamed.safetensors".to_string()
        )));
        assert!(unmatched.is_empty());
    }

    #[tokio::test]
    async fn meta_store_persists_snapshot_deltas_and_replays_journal() {
        let dir = temp_root();
        let root = dir.path();
        let mut store = MetaStore::new();
        store.load(Some(root.to_path_buf())).await;
        assert_eq!(store.models().unwrap().len(), 0);

        let id = root.join("LoRA").join("a.safetensors");
        let id_text = id.to_string_lossy().into_owned();
        let saved = store
            .set_model_meta(&id_text, &json!({"alias": "A", "favorite": true}))
            .expect("saved");
        assert_eq!(saved["alias"], "A");
        store.save_now().await;
        assert!(data_file_path(root).is_file());
        assert!(!journal_dir(root).exists());

        // 增量写入
        store
            .set_model_meta(&id_text, &json!({"alias": "B", "rating": 5}))
            .unwrap();
        store.save_delta_now().await;
        assert!(journal_dir(root).is_dir());
        assert!(data_file_path(root).metadata().unwrap().len() > 0);

        // 重新加载：快照 + 增量日志回放
        let mut reloaded = MetaStore::new();
        reloaded.load(Some(root.to_path_buf())).await;
        let meta = reloaded.get_model_meta(&id_text).expect("meta");
        assert_eq!(meta["alias"], "B");
        assert_eq!(meta["rating"], 5);

        // 删除增量回放
        assert!(reloaded.remove_model_meta(&id_text));
        reloaded.save_delta_now().await;
        let mut third = MetaStore::new();
        third.load(Some(root.to_path_buf())).await;
        assert!(third.get_model_meta(&id_text).is_none());
    }

    #[tokio::test]
    async fn corrupt_snapshot_is_backed_up_and_reset() {
        let dir = temp_root();
        let root = dir.path();
        let data_dir = root.join(DATA_DIR);
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::write(data_dir.join(DATA_FILE), b"{broken").unwrap();
        let mut store = MetaStore::new();
        store.load(Some(root.to_path_buf())).await;
        assert!(store.was_data_reset());
        let backups: Vec<_> = std::fs::read_dir(&data_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("store.json.bak-")
            })
            .collect();
        assert_eq!(backups.len(), 1);
        assert!(!data_file_path(root).exists());
    }

    #[tokio::test]
    async fn relink_scanned_meta_moves_metadata_and_prunes_empty() {
        let dir = temp_root();
        let root = dir.path();
        std::fs::create_dir_all(root.join("LoRA")).unwrap();
        let mut store = MetaStore::new();
        store.load(Some(root.to_path_buf())).await;
        let old_id = root.join("LoRA").join("a.safetensors");
        let new_id = root.join("Other").join("a.safetensors");
        store
            .set_model_meta(&old_id.to_string_lossy(), &json!({"alias": "Moved"}))
            .unwrap();
        store
            .set_model_meta(
                &root
                    .join("LoRA")
                    .join("empty.safetensors")
                    .to_string_lossy(),
                &json!({}),
            )
            .unwrap();
        let scanned = vec![json!({"id": new_id.to_string_lossy(), "mtimeMs": 123.0})];
        let (relinked, pruned, retained) = store.relink_scanned_meta(&scanned, None, None);
        assert_eq!(relinked, 1);
        assert_eq!(pruned, 1);
        assert_eq!(retained, 0);
        assert_eq!(
            store.get_model_meta(&new_id.to_string_lossy()).unwrap()["alias"],
            "Moved"
        );
        assert!(store.get_model_meta(&old_id.to_string_lossy()).is_none());
    }
}
