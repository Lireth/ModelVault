//! 设置双层文件读写与 loadStore 基础读取测试。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use modelvault_core::settings::store::{
    collect_root_statuses, read_index_snapshot, registered_folders, SettingsService,
};
use serde_json::{json, Map, Value};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_root(tag: &str) -> PathBuf {
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "modelvault-settings-it-{tag}-{}-{seq}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => panic!("expected object"),
    }
}

#[tokio::test]
async fn settings_update_splits_bootstrap_and_library_layers() {
    let user_data = temp_root("split");
    let library = temp_root("library");
    fs::create_dir_all(library.join(".modelvault")).unwrap();

    // 第一次写入：引导键落 bootstrap，库键落 library
    let patch = object(json!({
        "modelsFolder": library.to_string_lossy(),
        "modelsFolders": [library.to_string_lossy()],
        "proxyMode": "direct",
        "theme": "light",
        "cardSize": "large",
        "autoScan": true,
    }));
    let merged = SettingsService::update_at(&user_data, &patch)
        .await
        .expect("settings update");
    assert_eq!(merged["theme"], "light");
    assert_eq!(merged["proxyMode"], "direct");
    assert_eq!(merged["cardSize"], "large");
    assert_eq!(merged["autoScan"], true);

    let bootstrap_path = user_data.join("settings.json");
    let bootstrap: Value = serde_json::from_slice(&fs::read(&bootstrap_path).unwrap()).unwrap();
    assert_eq!(bootstrap["proxyMode"], "direct");
    assert_eq!(
        bootstrap["modelsFolder"],
        library.to_string_lossy().as_ref()
    );
    assert!(bootstrap.get("theme").is_none(), "库键不得写入引导层");
    assert!(bootstrap.get("cardSize").is_none());

    let library_path = library.join(".modelvault").join("settings.json");
    let lib: Value = serde_json::from_slice(&fs::read(&library_path).unwrap()).unwrap();
    assert_eq!(lib["theme"], "light");
    assert_eq!(lib["cardSize"], "large");
    assert_eq!(lib["autoScan"], true);
    assert!(lib.get("proxyMode").is_none(), "引导键不得写入库层");
    assert!(lib.get("modelsFolder").is_none());

    // 第二次写入：仅更新库键，引导层文件不应被改动内容（字段保持不变）
    let patch = object(json!({ "theme": "dark" }));
    let merged = SettingsService::update_at(&user_data, &patch)
        .await
        .expect("settings update second");
    assert_eq!(merged["theme"], "dark");
    assert_eq!(merged["proxyMode"], "direct");
    let lib: Value = serde_json::from_slice(&fs::read(&library_path).unwrap()).unwrap();
    assert_eq!(lib["theme"], "dark");
    assert_eq!(lib["cardSize"], "large");

    // 读取合并视图：库层 + 引导层覆盖，顺序正确
    let loaded = SettingsService::load_merged_at(&user_data)
        .await
        .expect("load merged");
    assert_eq!(loaded["theme"], "dark");
    assert_eq!(loaded["proxyMode"], "direct");
    assert_eq!(loaded["modelsFolder"], library.to_string_lossy().as_ref());

    let _ = fs::remove_dir_all(&user_data);
    let _ = fs::remove_dir_all(&library);
}

#[tokio::test]
async fn library_patch_without_existing_root_is_memory_only() {
    let user_data = temp_root("noroot");
    let missing_library = user_data.join("not-mounted-library");
    let patch = object(json!({
        "modelsFolder": missing_library.to_string_lossy(),
        "theme": "light",
    }));
    let merged = SettingsService::update_at(&user_data, &patch)
        .await
        .expect("update offline root");
    assert_eq!(merged["theme"], "light");
    // 引导层仍然写入（保留离线库路径）
    assert!(user_data.join("settings.json").exists());
    // 离线库目录不得被自动创建/写入（不重建离线目录树）
    assert!(!missing_library.exists());
    let _ = fs::remove_dir_all(&user_data);
}

#[tokio::test]
async fn load_store_helpers_read_index_snapshot_and_root_statuses() {
    let library = temp_root("index");
    let data_dir = library.join(".modelvault");
    fs::create_dir_all(&data_dir).unwrap();
    let index = json!({
        "version": 1,
        "root": library.to_string_lossy(),
        "savedAt": 1730000000000.0,
        "durationMs": 12.5,
        "models": [{ "id": "a.safetensors", "name": "a", "type": "lora" }],
    });
    fs::write(
        data_dir.join("index.json"),
        serde_json::to_vec_pretty(&index).unwrap(),
    )
    .unwrap();

    let snapshot = read_index_snapshot(&library)
        .await
        .expect("read index")
        .expect("snapshot present");
    assert_eq!(snapshot["root"], library.to_string_lossy().as_ref());
    assert_eq!(snapshot["savedAt"], 1730000000000.0);
    assert_eq!(snapshot["models"].as_array().unwrap().len(), 1);

    // 版本不匹配返回 None（不返回错误数据）
    let bad = json!({ "version": 2, "root": library.to_string_lossy(), "models": [] });
    fs::write(
        data_dir.join("index.json"),
        serde_json::to_vec(&bad).unwrap(),
    )
    .unwrap();
    assert!(read_index_snapshot(&library).await.unwrap().is_none());

    // 损坏 JSON 返回 None（由调用方回退扫描）
    fs::write(data_dir.join("index.json"), b"{broken").unwrap();
    assert!(read_index_snapshot(&library).await.unwrap().is_none());

    // 不存在索引返回 None
    let empty = temp_root("empty");
    assert!(read_index_snapshot(&empty).await.unwrap().is_none());

    // 已登记目录列表与存在性快照
    let settings = json!({
        "modelsFolder": library.to_string_lossy(),
        "modelsFolders": [library.to_string_lossy(), empty.join("offline").to_string_lossy()],
    });
    let folders = registered_folders(&settings);
    assert_eq!(folders.len(), 2);
    let statuses = collect_root_statuses(&folders).await;
    assert_eq!(statuses[0]["exists"], true);
    assert_eq!(statuses[1]["exists"], false);

    let _ = fs::remove_dir_all(&library);
    let _ = fs::remove_dir_all(&empty);
}

#[tokio::test]
async fn load_store_helpers_handle_empty_root() {
    let snapshot = read_index_snapshot(Path::new("")).await.unwrap();
    assert!(snapshot.is_none());
    let settings = Value::Object(Map::new());
    assert!(registered_folders(&settings).is_empty());
}
