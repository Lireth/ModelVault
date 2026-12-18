//! 模型扫描、分类、sidecar 与 safetensors 头部解析模块。

pub mod decorate;
pub mod index;
pub mod rules;
pub mod safetensors;
pub mod sidecar;
pub mod walk;

pub use decorate::{
    build_detail_model, decorate_models, meta_display_fields, overlay_current_meta,
    slim_model_for_list, slim_models_for_list, to_image_url,
};

pub use index::{read_library_index, update_library_index, write_library_index, IndexUpdate};
pub use rules::{
    classify_model, classify_sub_category, folder_type_of, is_excluded_scan_entry_name,
    is_excluded_scan_name, is_visible_scan_entry, model_added_ms, type_by_filename,
    IMAGE_EXTENSIONS, MAX_SCAN_DEPTH, MODEL_EXTENSIONS,
};
pub use walk::{scan_models, ScanError, ScanOptions, ScanProgress, ScanResult};
