//! IPC payload 入口结构校验（迁移自 `src/shared/ipc-schema/`）。
//!
//! 语义与旧 JS 校验器逐项对齐：
//! - 未登记通道 fail-closed；
//! - 无参通道传参即拒绝；
//! - `undefined`/缺失字段：required 才报错；显式 `null` 仅 nullable 放行；
//! - 字符串长度按 UTF-16 单元计数（与 JS `.length` 一致）；
//! - 对象/数组默认上限（64 键 / 1024 项 / 深度 5）与显式 max 优先；
//! - loose=false 拒绝未知字段；loose 对象未知键按默认上限兜底校验；
//! - 错误文案保持旧中文句式（便于错误码归类与前端提示一致）。

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use serde_json::Value;

pub const DEFAULT_MAX_OBJECT_KEYS: usize = 64;
pub const DEFAULT_MAX_ARRAY_ITEMS: usize = 1024;
pub const DEFAULT_MAX_DEPTH: usize = 5;

pub const MAX_BATCH_META_IDS: usize = 5000;
pub const MAX_IMPORT_PATHS: usize = 500;
pub const MAX_IMPORT_IMAGES: usize = 20;
pub const MAX_TRANSFER_IDS: usize = 500;
pub const MAX_ORGANIZE_MOVES: usize = 10000;
pub const MAX_PARTIAL_SCAN_DIRS_INPUT: usize = 1000;
pub const MAX_LIBRARY_PATH_LENGTH: usize = 1000;
pub const MAX_PROXY_URL_LEN: usize = 200;
pub const MAX_SAVED_VIEWS: usize = 20;
pub const MAX_VIEW_TAG_FILTERS: usize = 20;
pub const AUTO_WARMUP_CONCURRENCY: i64 = 0;
pub const MAX_WARMUP_CONCURRENCY: i64 = 4;
pub const MAX_EXPORT_LIST_CONTENT: usize = 10 * 1024 * 1024;

#[derive(Debug, Clone)]
pub enum Rule {
    Void,
    Str {
        required: bool,
        max: Option<usize>,
    },
    Bool {
        required: bool,
    },
    Int {
        required: bool,
        min: Option<i64>,
        max: Option<i64>,
    },
    Arr {
        required: bool,
        max: Option<usize>,
        items: Option<Box<Rule>>,
    },
    Obj {
        required: bool,
        max: Option<usize>,
        fields: Option<Vec<(&'static str, Rule)>>,
        loose: bool,
        nullable: bool,
    },
}

impl Rule {
    fn nullable(&self) -> bool {
        matches!(self, Rule::Obj { nullable: true, .. } | Rule::Void)
    }

    fn required(&self) -> bool {
        match self {
            Rule::Void => false,
            Rule::Str { required, .. }
            | Rule::Bool { required }
            | Rule::Int { required, .. }
            | Rule::Arr { required, .. }
            | Rule::Obj { required, .. } => *required,
        }
    }
}

fn s(max: usize) -> Rule {
    Rule::Str {
        required: false,
        max: Some(max),
    }
}

fn req_s(max: usize) -> Rule {
    Rule::Str {
        required: true,
        max: Some(max),
    }
}

fn b() -> Rule {
    Rule::Bool { required: false }
}

fn i() -> Rule {
    Rule::Int {
        required: false,
        min: None,
        max: None,
    }
}

fn i_range(min: i64, max: i64) -> Rule {
    Rule::Int {
        required: false,
        min: Some(min),
        max: Some(max),
    }
}

fn arr(max: usize, items: Option<Rule>) -> Rule {
    Rule::Arr {
        required: false,
        max: Some(max),
        items: items.map(Box::new),
    }
}

fn req_arr(max: usize, items: Option<Rule>) -> Rule {
    Rule::Arr {
        required: true,
        max: Some(max),
        items: items.map(Box::new),
    }
}

fn s_arr(max_items: usize, max_len: usize) -> Rule {
    arr(max_items, Some(s(max_len)))
}

fn obj(fields: Vec<(&'static str, Rule)>) -> Rule {
    Rule::Obj {
        required: false,
        max: None,
        fields: Some(fields),
        loose: true,
        nullable: false,
    }
}

fn obj_max(fields: Vec<(&'static str, Rule)>, max: usize) -> Rule {
    Rule::Obj {
        required: false,
        max: Some(max),
        fields: Some(fields),
        loose: true,
        nullable: false,
    }
}

fn strict_obj_max(fields: Vec<(&'static str, Rule)>, max: usize) -> Rule {
    Rule::Obj {
        required: false,
        max: Some(max),
        fields: Some(fields),
        loose: false,
        nullable: false,
    }
}

fn id() -> Rule {
    req_s(2000)
}

fn void() -> Rule {
    Rule::Void
}

fn build_registry() -> HashMap<&'static str, Rule> {
    let mut m = HashMap::new();
    let mut add = |channel: &'static str, rule: Rule| {
        m.insert(channel, rule);
    };

    // ---- 应用域（9） ----
    add("app:getInfo", void());
    add(
        "app:reportError",
        obj(vec![("message", s(4000)), ("stack", s(8000))]),
    );
    add("app:checkUpdate", void());
    add("app:downloadUpdate", void());
    add("app:cancelUpdateDownload", void());
    add("app:installUpdate", void());
    add("app:openLogs", void());
    add("app:exportDiagnostics", void());
    add("window:setTheme", obj(vec![("theme", req_s(32))]));

    // ---- 存储域（6） ----
    add("models:loadStore", void());
    add("models:openLibrary", obj(vec![("folder", req_s(1000))]));
    add("models:getDetail", obj(vec![("id", id())]));
    add("models:chooseFolder", void());
    add("models:chooseToolDir", void());
    add("models:crossLibraryOverview", void());

    // ---- 设置域（1） ----
    add(
        "settings:update",
        strict_obj_max(
            vec![
                ("modelsFolder", s(MAX_LIBRARY_PATH_LENGTH)),
                ("modelsFolders", s_arr(20, MAX_LIBRARY_PATH_LENGTH)),
                ("autoScan", b()),
                ("excludeDirs", s_arr(100, 100)),
                ("proxyMode", s(16)),
                ("proxyUrl", s(MAX_PROXY_URL_LEN)),
                ("toolDir", s(MAX_LIBRARY_PATH_LENGTH)),
                ("theme", s(16)),
                ("language", s(16)),
                ("accentColor", s(32)),
                ("cardSize", s(16)),
                ("viewMode", s(16)),
                ("sortBy", s(16)),
                ("sortAsc", b()),
                ("scanExtensions", s_arr(20, 16)),
                (
                    "shortcutOverrides",
                    strict_obj_max(
                        vec![
                            ("focusSearch", s(24)),
                            ("selectAll", s(24)),
                            ("toggleFavorite", s(24)),
                            ("deleteSelected", s(24)),
                        ],
                        8,
                    ),
                ),
                ("showSize", b()),
                ("showMtime", b()),
                ("showParams", b()),
                ("civitaiEnabled", b()),
                ("nsfwBlur", s(16)),
                ("hideNsfwModels", b()),
                ("autoRescan", b()),
                ("autoCheckUpdate", b()),
                ("hashWarmup", s(16)),
                (
                    "hashWarmupConcurrency",
                    i_range(AUTO_WARMUP_CONCURRENCY, MAX_WARMUP_CONCURRENCY),
                ),
                ("autoBackup", b()),
                (
                    "savedViews",
                    arr(
                        MAX_SAVED_VIEWS,
                        Some(strict_obj_max(
                            vec![
                                ("id", s(40)),
                                ("name", s(30)),
                                ("search", s(1000)),
                                ("typeFilter", s(64)),
                                ("subFilter", s(128)),
                                ("baseFilter", s(64)),
                                ("tagFilters", s_arr(MAX_VIEW_TAG_FILTERS, 32)),
                                ("tagFilter", s(32)),
                                ("showFavoritesOnly", b()),
                                ("showDuplicatesOnly", b()),
                                ("showSuspectOnly", b()),
                                ("sortBy", s(16)),
                                ("sortAsc", b()),
                            ],
                            16,
                        )),
                    ),
                ),
            ],
            40,
        ),
    );

    // ---- 扫描域（4） ----
    add(
        "models:scan",
        obj(vec![
            ("folder", s(1000)),
            (
                "snapshot",
                obj(vec![
                    ("root", s(1000)),
                    (
                        "gen",
                        Rule::Int {
                            required: true,
                            min: Some(0),
                            max: None,
                        },
                    ),
                ]),
            ),
        ]),
    );
    add(
        "models:partialScan",
        obj(vec![
            ("folder", s(1000)),
            ("dirs", s_arr(MAX_PARTIAL_SCAN_DIRS_INPUT, 1000)),
        ]),
    );
    add("models:cancelScan", void());
    add(
        "models:importModels",
        obj(vec![
            ("mode", req_s(16)),
            ("paths", s_arr(MAX_IMPORT_PATHS, 4096)),
        ]),
    );

    // ---- 元数据域（14） ----
    add(
        "models:saveModelData",
        obj(vec![
            ("id", id()),
            ("alias", s(200)),
            ("note", s(20000)),
            ("subCategory", s(64)),
            ("triggerWords", s(4000)),
            (
                "params",
                Rule::Obj {
                    required: false,
                    max: Some(30),
                    fields: None,
                    loose: true,
                    nullable: true,
                },
            ),
        ]),
    );
    add(
        "models:setMetaFlags",
        obj(vec![
            ("id", id()),
            ("favorite", b()),
            ("nsfw", b()),
            ("rating", i()),
        ]),
    );
    add(
        "models:setMetaFlagsBulk",
        obj_max(
            vec![
                ("ids", req_arr(MAX_BATCH_META_IDS, Some(s(2000)))),
                ("favorite", b()),
                ("nsfw", b()),
                ("rating", i()),
            ],
            8,
        ),
    );
    add("models:recordModelOpen", obj(vec![("id", id())]));
    add("models:popupMenu", obj(vec![("id", id())]));
    add(
        "models:transferToLibrary",
        obj_max(
            vec![
                ("ids", req_arr(MAX_TRANSFER_IDS, Some(s(1000)))),
                ("targetRoot", req_s(1000)),
                ("mode", req_s(8)),
            ],
            20,
        ),
    );
    add(
        "models:transferPrecheck",
        obj_max(
            vec![
                ("ids", req_arr(MAX_TRANSFER_IDS, Some(s(1000)))),
                ("targetRoot", req_s(1000)),
                ("mode", req_s(8)),
            ],
            20,
        ),
    );
    add(
        "models:setModelTags",
        obj(vec![("id", id()), ("tags", req_arr(20, Some(s(32))))]),
    );
    add(
        "models:setModelTagsBulk",
        obj_max(
            vec![(
                "items",
                req_arr(
                    MAX_BATCH_META_IDS,
                    Some(obj_max(
                        vec![("id", id()), ("tags", req_arr(20, Some(s(32))))],
                        4,
                    )),
                ),
            )],
            4,
        ),
    );
    add(
        "models:setModelParamsBulk",
        obj_max(
            vec![(
                "items",
                req_arr(
                    MAX_BATCH_META_IDS,
                    Some(obj_max(
                        vec![
                            ("id", id()),
                            (
                                "params",
                                Rule::Obj {
                                    required: false,
                                    max: Some(30),
                                    fields: None,
                                    loose: true,
                                    nullable: false,
                                },
                            ),
                        ],
                        4,
                    )),
                ),
            )],
            4,
        ),
    );
    add(
        "models:renameTag",
        obj(vec![("from", req_s(32)), ("to", req_s(32))]),
    );
    add("models:removeTag", obj(vec![("tag", req_s(32))]));
    add("models:persistenceStatus", void());
    add("models:repairMetaStore", void());

    // ---- 封面域（9） ----
    add("models:uploadCover", obj(vec![("id", id())]));
    add("models:pasteCover", obj(vec![("id", id())]));
    add(
        "models:setDefaultCover",
        obj(vec![("id", id()), ("cover", s(1000))]),
    );
    add(
        "models:deleteCover",
        obj(vec![("id", id()), ("cover", s(1000))]),
    );
    add("models:clearCovers", obj(vec![("id", id())]));
    add("models:clearAllCovers", void());
    add("models:checkHealth", void());
    add("models:repairHealth", void());
    add(
        "models:importCover",
        obj(vec![("id", id()), ("path", s(2000))]),
    );

    // ---- 文件操作域（7） ----
    add("models:deleteModel", obj(vec![("id", id())]));
    add("models:reveal", obj(vec![("path", s(2000))]));
    add("models:cancelOp", obj(vec![("targetOpId", req_s(128))]));
    add(
        "models:toggleDisabled",
        obj(vec![("id", id()), ("disabled", b())]),
    );
    add("models:moveModelTo", obj(vec![("id", id())]));
    add(
        "models:sendToToolDir",
        obj(vec![("ids", req_arr(MAX_ORGANIZE_MOVES, Some(s(2000))))]),
    );
    add(
        "models:organizeByTags",
        obj(vec![(
            "moves",
            arr(
                MAX_ORGANIZE_MOVES,
                Some(obj_max(vec![("id", s(2000)), ("subCategory", s(64))], 8)),
            ),
        )]),
    );

    // ---- 备份与导出域（3） ----
    add(
        "models:exportBackup",
        obj(vec![("mode", s(16)), ("ids", s_arr(20000, 2000))]),
    );
    add("models:importBackup", void());
    add(
        "models:exportModelList",
        obj(vec![
            ("format", req_s(16)),
            ("content", req_s(MAX_EXPORT_LIST_CONTENT)),
            ("kind", s(16)),
        ]),
    );

    // ---- Civitai 域（5） ----
    add(
        "models:civitaiIdentify",
        obj(vec![("id", id()), ("fillMissing", b()), ("force", b())]),
    );
    add("models:civitaiCategory", obj(vec![("id", id())]));
    add("models:civitaiComplete", obj(vec![("id", id())]));
    add(
        "models:civitaiImportImages",
        obj(vec![
            ("id", id()),
            (
                "images",
                arr(MAX_IMPORT_IMAGES, Some(obj_max(vec![("url", s(2000))], 4))),
            ),
        ]),
    );
    add("models:warmupHash", obj(vec![("id", id())]));

    m
}

fn registry() -> &'static HashMap<&'static str, Rule> {
    static REGISTRY: LazyLock<HashMap<&'static str, Rule>> = LazyLock::new(build_registry);
    &REGISTRY
}

/// 全部已登记 schema 的通道列表（用于契约测试对账）。
pub fn registered_channels() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = registry().keys().copied().collect();
    names.sort_unstable();
    names
}

/// 校验顶层 payload（对应旧 `validateIpcPayload`）。
pub fn validate_payload(channel: &str, payload: Option<&Value>) -> Result<(), String> {
    let rule = registry()
        .get(channel)
        .ok_or_else(|| format!("通道未登记入参 schema: {channel}"))?;
    if matches!(rule, Rule::Void) {
        return match payload {
            None | Some(Value::Null) => Ok(()),
            _ => Err("该通道不接受参数".to_string()),
        };
    }
    // 缺省 payload 交由 handler 的解构默认值兜底
    let Some(value) = payload else {
        return Ok(());
    };
    if value.is_null() {
        return Ok(());
    }
    if !value.is_object() {
        return Err("参数无效: payload 须为对象".to_string());
    }
    validate_value(Some(value), rule, "", 1)
}

fn val_label(label: &str, field: &str) -> String {
    if label.is_empty() {
        field.to_string()
    } else {
        format!("{label}.{field}")
    }
}

fn validate_value(
    value: Option<&Value>,
    rule: &Rule,
    label: &str,
    depth: usize,
) -> Result<(), String> {
    match value {
        None => {
            if rule.required() {
                Err(format!("{label} 缺失"))
            } else {
                Ok(())
            }
        }
        Some(Value::Null) => {
            if rule.nullable() {
                Ok(())
            } else {
                Err(format!("{label} 不能为 null"))
            }
        }
        Some(value) => validate_present(value, rule, label, depth),
    }
}

fn validate_present(value: &Value, rule: &Rule, label: &str, depth: usize) -> Result<(), String> {
    match rule {
        Rule::Void => Err(format!("{label} 不接受参数")),
        Rule::Str { max, .. } => {
            let Some(text) = value.as_str() else {
                return Err(format!("{label} 须为字符串"));
            };
            if let Some(max) = max {
                if text.encode_utf16().count() > *max {
                    return Err(format!("{label} 长度超限（≤{max}）"));
                }
            }
            Ok(())
        }
        Rule::Bool { .. } => {
            if value.is_boolean() {
                Ok(())
            } else {
                Err(format!("{label} 须为布尔值"))
            }
        }
        Rule::Int { min, max, .. } => {
            let Some(number) = value.as_i64() else {
                return Err(format!("{label} 须为整数"));
            };
            let range = match (min, max) {
                (Some(lo), Some(hi)) => format!("（允许 {lo}–{hi}）"),
                (Some(lo), None) => format!("（≥{lo}）"),
                (None, Some(hi)) => format!("（≤{hi}）"),
                (None, None) => String::new(),
            };
            if let Some(lo) = min {
                if number < *lo {
                    return Err(format!("{label} 超出允许范围{range}"));
                }
            }
            if let Some(hi) = max {
                if number > *hi {
                    return Err(format!("{label} 超出允许范围{range}"));
                }
            }
            Ok(())
        }
        Rule::Arr { max, items, .. } => {
            let Some(array) = value.as_array() else {
                return Err(format!("{label} 须为数组"));
            };
            if depth > DEFAULT_MAX_DEPTH {
                return Err(format!("{label} 嵌套层级超限（≤{DEFAULT_MAX_DEPTH}）"));
            }
            let max_items = max.unwrap_or(DEFAULT_MAX_ARRAY_ITEMS);
            if array.len() > max_items {
                return Err(format!("{label} 数量超限（≤{max_items}）"));
            }
            for (index, item) in array.iter().enumerate() {
                let item_label = format!("{label}[{index}]");
                match items {
                    Some(child) => validate_value(Some(item), child, &item_label, depth + 1)?,
                    None => validate_opaque(item, &item_label, depth + 1)?,
                }
            }
            Ok(())
        }
        Rule::Obj {
            max, fields, loose, ..
        } => {
            let Some(map) = value.as_object() else {
                return Err(format!("{label} 须为对象"));
            };
            if depth > DEFAULT_MAX_DEPTH {
                return Err(format!("{label} 嵌套层级超限（≤{DEFAULT_MAX_DEPTH}）"));
            }
            let max_keys = max.unwrap_or(DEFAULT_MAX_OBJECT_KEYS);
            if map.len() > max_keys {
                return Err(format!("{label} 字段数超限（≤{max_keys}）"));
            }
            let Some(fields) = fields else {
                for (key, child) in map {
                    validate_opaque(child, &val_label(label, key), depth + 1)?;
                }
                return Ok(());
            };
            let field_names: HashSet<&str> = fields.iter().map(|(name, _)| *name).collect();
            for (name, child) in fields {
                validate_value(map.get(*name), child, &val_label(label, name), depth + 1)?;
            }
            if !*loose {
                let mut unknown = Vec::new();
                for key in map.keys() {
                    if !field_names.contains(key.as_str()) {
                        unknown.push(key.clone());
                        if unknown.len() >= 5 {
                            break;
                        }
                    }
                }
                if !unknown.is_empty() {
                    return Err(format!(
                        "{} 包含未知字段: {}",
                        if label.is_empty() { "参数" } else { label },
                        unknown.join(", ")
                    ));
                }
                return Ok(());
            }
            for (key, child) in map {
                if field_names.contains(key.as_str()) {
                    continue;
                }
                validate_opaque(child, &val_label(label, key), depth + 1)?;
            }
            Ok(())
        }
    }
}

fn validate_opaque(value: &Value, label: &str, depth: usize) -> Result<(), String> {
    if depth > DEFAULT_MAX_DEPTH {
        return Err(format!("{label} 嵌套层级超限（≤{DEFAULT_MAX_DEPTH}）"));
    }
    match value {
        Value::Array(items) => {
            if items.len() > DEFAULT_MAX_ARRAY_ITEMS {
                return Err(format!("{label} 数量超限（≤{DEFAULT_MAX_ARRAY_ITEMS}）"));
            }
            for (index, item) in items.iter().enumerate() {
                validate_opaque(item, &format!("{label}[{index}]"), depth + 1)?;
            }
            Ok(())
        }
        Value::Object(map) => {
            if map.len() > DEFAULT_MAX_OBJECT_KEYS {
                return Err(format!("{label} 字段数超限（≤{DEFAULT_MAX_OBJECT_KEYS}）"));
            }
            for (key, child) in map {
                validate_opaque(child, &val_label(label, key), depth + 1)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::CHANNEL_COMMANDS;
    use serde_json::json;

    #[test]
    fn schema_registry_covers_all_58_legacy_channels() {
        let registered = registered_channels();
        assert_eq!(registered.len(), 58);
        for (channel, _) in CHANNEL_COMMANDS {
            assert!(
                registry().contains_key(channel),
                "缺少通道 schema: {channel}"
            );
        }
    }

    #[test]
    fn void_channels_reject_payload() {
        assert!(validate_payload("app:getInfo", None).is_ok());
        assert!(validate_payload("app:getInfo", Some(&Value::Null)).is_ok());
        let err = validate_payload("app:getInfo", Some(&json!({}))).unwrap_err();
        assert_eq!(err, "该通道不接受参数");
    }

    #[test]
    fn validates_types_lengths_and_required_fields() {
        assert!(validate_payload("window:setTheme", Some(&json!({ "theme": "dark" }))).is_ok());
        let err = validate_payload("window:setTheme", Some(&json!({}))).unwrap_err();
        assert_eq!(err, "theme 缺失");
        let err = validate_payload("models:getDetail", Some(&json!({ "id": 1 }))).unwrap_err();
        assert_eq!(err, "id 须为字符串");
        let err = validate_payload("models:getDetail", Some(&json!({ "id": "x".repeat(2001) })))
            .unwrap_err();
        assert_eq!(err, "id 长度超限（≤2000）");
        let err = validate_payload(
            "models:setMetaFlags",
            Some(&json!({ "id": "a", "rating": 1.5 })),
        )
        .unwrap_err();
        assert_eq!(err, "rating 须为整数");
        assert!(validate_payload(
            "settings:update",
            Some(&json!({ "hashWarmupConcurrency": 4 }))
        )
        .is_ok());
        let err = validate_payload(
            "settings:update",
            Some(&json!({ "hashWarmupConcurrency": 5 })),
        )
        .unwrap_err();
        assert_eq!(err, "hashWarmupConcurrency 超出允许范围（允许 0–4）");
    }

    #[test]
    fn strict_objects_reject_unknown_fields_loose_allow() {
        let err =
            validate_payload("settings:update", Some(&json!({ "unknownKey": 1 }))).unwrap_err();
        assert_eq!(err, "参数 包含未知字段: unknownKey");
        assert!(validate_payload(
            "models:scan",
            Some(&json!({ "folder": "D:\\models", "extra": true }))
        )
        .is_ok());
    }

    #[test]
    fn array_limits_and_nullable_params() {
        let many = vec!["a"; MAX_BATCH_META_IDS + 1];
        let err = validate_payload(
            "models:setMetaFlagsBulk",
            Some(&json!({ "ids": many, "favorite": true })),
        )
        .unwrap_err();
        assert!(err.contains("数量超限"), "{err}");
        assert!(validate_payload(
            "models:saveModelData",
            Some(&json!({ "id": "D:\\m\\a.safetensors", "params": null }))
        )
        .is_ok());
        let err = validate_payload(
            "models:saveModelData",
            Some(&json!({ "id": "D:\\m\\a.safetensors", "params": { "steps": "x" } })),
        );
        // params 为宽松对象：未知/任意值只做规模兜底，不校验字段类型
        assert!(err.is_ok());
    }

    #[test]
    fn utf16_length_matches_js() {
        // emoji 在 JS 中长度为 2
        let emoji = "😀".repeat(5); // utf16 length 10
        assert!(validate_payload("window:setTheme", Some(&json!({ "theme": emoji }))).is_ok());
        let too_long = "😀".repeat(17); // utf16 length 34 > 32
        let err =
            validate_payload("window:setTheme", Some(&json!({ "theme": too_long }))).unwrap_err();
        assert_eq!(err, "theme 长度超限（≤32）");
    }
}
