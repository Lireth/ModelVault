//! 关联存储元数据/增量日志/索引模块入口。
//!
//! 目录与文件约定与 Electron 版本保持一致，不得改变用户数据格式：
//! - `<root>/.modelvault/store.json`
//! - `<root>/.modelvault/journal/delta-<seq>.json`
//! - `<root>/.modelvault/index.json`、`index-journal/`

pub mod covers;
pub mod health;
pub mod meta;

pub use covers::{
    append_cover_meta, build_cover_response, clear_all_covers, clear_covers, cover_list_from_meta,
    delete_cover, relativize_cover, resolve_cover, set_default_cover,
};
pub use meta::{
    is_empty_model_meta, is_rel_dir_in_scope, is_rel_key_in_scope, is_unsafe_model_key,
    normalize_model_meta, normalize_snapshot_seq, normalize_store_data, plan_meta_relinks,
    to_rel_key, MetaStore, PersistenceStatus,
};

/// 关联存储目录名。
pub const DATA_DIR: &str = ".modelvault";
/// 元数据快照文件名。
pub const DATA_FILE: &str = "store.json";
/// 库层设置文件名（位于 `.modelvault/` 内）。
pub const LIB_SETTINGS_FILE: &str = "settings.json";
/// 元数据增量日志目录名。
pub const JOURNAL_DIR: &str = "journal";
/// 本地扫描索引文件名。
pub const INDEX_FILE: &str = "index.json";
/// 索引增量日志目录名。
pub const INDEX_JOURNAL_DIR: &str = "index-journal";
/// 封面目录名。
pub const COVERS_DIR: &str = "covers";
/// 缩略图缓存目录名。
pub const THUMBS_DIR: &str = "thumbs";
/// 远程图片缓存目录名。
pub const CIVCACHE_DIR: &str = "civcache";
/// 备份目录名。
pub const BACKUPS_DIR: &str = "backups";
