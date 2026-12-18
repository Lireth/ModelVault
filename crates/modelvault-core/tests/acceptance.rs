//! 核心业务流程验收测试（真实临时目录，不 mock 业务逻辑）：
//! 扫描/识别/装饰 → 元数据增量日志与损坏恢复 → 导入/移动/删除/重连/查重 →
//! 多库总览/跨库传输 → 备份/恢复 → 设置旧版迁移与损坏保护。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use modelvault_core::backup::{
    build_backup_parts, read_manifest_from_zip, restore_library, restore_partial_library,
    restore_settings_only, write_backup_zip, write_backup_zip_with_progress, BackupParts,
};
use modelvault_core::files::{
    import_one_source, move_model_with_sidecars, normalize_import_sources, plan_import_target,
    toggle_disabled_path,
};
use modelvault_core::fs::CancelFlag;
use modelvault_core::media::hash::sha256_file_hex;
use modelvault_core::media::ThumbService;
use modelvault_core::overview::collect_library_overview;
use modelvault_core::scan::{
    decorate_models, read_library_index, scan_models, write_library_index, ScanOptions,
};
use modelvault_core::settings::normalize::normalize_settings;
use modelvault_core::settings::store::{is_registered_library, SettingsService};
use modelvault_core::store::health::{collect_health, repair_health};
use modelvault_core::store::MetaStore;
use modelvault_core::transfer::{precheck_transfer, transfer_models_to_library};
use serde_json::{json, Value};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "modelvault-acceptance-{tag}-{}-{seq}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_safetensors(path: &Path, metadata: Value, data_len: usize, offset_end: u64) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let header = json!({
        "__metadata__": metadata,
        "model.diffusion_model.x": {
            "dtype": "F16",
            "shape": [2],
            "data_offsets": [0, offset_end]
        },
        "conditioner.embedders.1.y": {
            "dtype": "F16",
            "shape": [2],
            "data_offsets": [0, offset_end]
        }
    });
    let bytes = serde_json::to_vec(&header).unwrap();
    let mut file = fs::File::create(path).unwrap();
    file.write_all(&(bytes.len() as u64).to_le_bytes()).unwrap();
    file.write_all(&bytes).unwrap();
    file.write_all(&vec![0u8; data_len]).unwrap();
}

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
}

const PNG_MAGIC: &[u8] = &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0];

#[tokio::test]
async fn acceptance_scan_decorate_meta_journal_index_and_recovery() {
    let dir = temp_dir("scan-meta");
    let root = dir.join("library");
    let lora = root.join("LoRA").join("角色").join("a.safetensors");
    write_safetensors(
        &lora,
        json!({
            "modelspec.title": "My LoRA",
            "ss_base_model_version": "SDXL 1.0",
            "ss_tag_frequency": "{\"ds\":{\"hero\": 3, \"detail\": 1}}"
        }),
        4,
        4,
    );
    write_file(
        &root.join("LoRA").join("角色").join("a.txt"),
        b"sidecar note\nsecond line",
    );
    write_file(&root.join("LoRA").join("角色").join("a.png"), PNG_MAGIC);
    let truncated = root.join("checkpoints").join("flux-dev.safetensors");
    write_safetensors(
        &truncated,
        json!({"ss_base_model_version": "Flux.1 D"}),
        4,
        999,
    );
    let disabled = root.join("misc").join("off-model.ckpt.disabled");
    write_file(&disabled, b"disabled-model");
    write_file(&root.join("misc").join("readme.txt"), b"ignore");
    write_file(&root.join(".hidden").join("hidden.safetensors"), b"hidden");
    write_file(&root.join("node_modules").join("dep.safetensors"), b"skip");
    write_file(&root.join("excluded").join("x.safetensors"), b"skip");

    // 1. 扫描：识别分类/禁用/排除目录/进度/错误收集
    let options = ScanOptions {
        exclude_dirs: vec!["excluded".to_string()],
        extensions: Vec::new(),
        cancel: None,
        sub_dirs: None,
    };
    let mut progress_calls = 0usize;
    let scan = scan_models(&root, &options, |_| progress_calls += 1)
        .await
        .expect("scan");
    assert_eq!(scan.models.len(), 3);
    assert!(progress_calls > 0);
    assert!(scan.errors.is_empty());
    let a = scan
        .models
        .iter()
        .find(|m| m["name"] == "a")
        .expect("lora model");
    assert_eq!(a["type"], "lora");
    assert_eq!(a["folderSubCategory"], "role");
    assert_eq!(a["relDir"], "LoRA/角色");
    let off = scan
        .models
        .iter()
        .find(|m| m["name"] == "off-model")
        .expect("disabled model");
    assert_eq!(off["disabled"], true);
    let flux = scan
        .models
        .iter()
        .find(|m| m["name"] == "flux-dev")
        .expect("checkpoint");
    assert_eq!(flux["type"], "checkpoint");

    // 2. 装饰：sidecar 导入 / safetensors 头解析 / 截断识别 / 预览图回退
    let mut meta = MetaStore::new();
    meta.load(Some(root.clone())).await;
    let thumbs = ThumbService::new();
    let decorated = decorate_models(&scan.models, &mut meta, &root, &thumbs, None)
        .await
        .expect("decorate");
    assert_eq!(decorated.len(), 3);
    let a_id = a["id"].as_str().unwrap().to_string();
    let a_dec = decorated.iter().find(|m| m["id"] == a_id).unwrap();
    assert_eq!(a_dec["alias"], "");
    assert_eq!(a_dec["note"], "sidecar note\nsecond line");
    assert_eq!(a_dec["noteSource"], "sidecar");
    assert_eq!(a_dec["triggerWords"], "sidecar note");
    assert_eq!(a_dec["autoInfo"]["baseModel"], "SDXL 1.0");
    assert_eq!(a_dec["autoInfo"]["tensorStats"]["architecture"], "SDXL");
    assert_eq!(a_dec["suspect"], false);
    assert!(a_dec["coverUrl"]
        .as_str()
        .unwrap()
        .starts_with("http://mvimg.localhost/local/"));
    let flux_id = flux["id"].as_str().unwrap().to_string();
    let flux_dec = decorated.iter().find(|m| m["id"] == flux_id).unwrap();
    assert_eq!(flux_dec["suspect"], true, "数据区越界应判定为截断");
    // 装饰期间 sidecar 自动导入已落盘到增量日志或快照
    let mut reloaded = MetaStore::new();
    reloaded.load(Some(root.clone())).await;
    let saved = reloaded.get_model_meta(&a_id).expect("sidecar meta saved");
    assert_eq!(saved["note"], "sidecar note\nsecond line");

    // 3. 本地索引写入/读取 + 详情覆盖
    assert!(write_library_index(&root, &decorated, 12.5).await);
    let index = read_library_index(&root).await.unwrap().unwrap();
    assert_eq!(index["models"].as_array().unwrap().len(), 3);
    assert!(index["root"]
        .as_str()
        .unwrap()
        .eq_ignore_ascii_case(&root.to_string_lossy()));

    // 4. 元数据修改 + 增量日志回放（不 flush 快照，模拟崩溃恢复）
    reloaded.save_now().await;
    let updated = reloaded
        .set_model_meta(
            &a_id,
            &json!({"alias": "Hero", "favorite": true, "rating": 5, "nsfw": false, "tags": [" cyber ", "cyber", "风格"]}),
        )
        .unwrap();
    assert_eq!(updated["alias"], "Hero");
    assert_eq!(updated["tags"], json!(["cyber", "风格"]));
    reloaded.save_delta_now().await;
    assert!(modelvault_core::store::meta::journal_dir(&root).is_dir());
    let mut crash_reload = MetaStore::new();
    crash_reload.load(Some(root.clone())).await;
    let persisted = crash_reload.get_model_meta(&a_id).unwrap();
    assert_eq!(persisted["alias"], "Hero");
    assert_eq!(persisted["rating"], 5);
    assert_eq!(persisted["nsfw"], false);
    assert_eq!(persisted["favorite"], true);

    // 5. 快照损坏：滚动备份后重置（不删除损坏现场）
    crash_reload.flush().await;
    write_file(&root.join(".modelvault").join("store.json"), b"{broken");
    let mut corrupt_reload = MetaStore::new();
    corrupt_reload.load(Some(root.to_path_buf())).await;
    assert!(corrupt_reload.was_data_reset());
    let backups: Vec<String> = fs::read_dir(root.join(".modelvault"))
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("store.json.bak-"))
        .collect();
    assert_eq!(backups.len(), 1);

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn acceptance_import_move_relink_delete_dedupe_and_health() {
    let dir = temp_dir("files");
    let root = dir.join("library");
    fs::create_dir_all(root.join("LoRA")).unwrap();
    let incoming = dir.join("incoming");
    let source_model = incoming.join("m.safetensors");
    write_file(&source_model, b"same-model-content");
    write_file(&incoming.join("m.txt"), b"note");
    write_file(&incoming.join("m.png"), PNG_MAGIC);

    // 导入 copy + 同名冲突自动重命名 + sidecar 一并复制
    let cancel = CancelFlag::new();
    let first = import_one_source(
        &source_model.to_string_lossy(),
        "copy",
        &root,
        &root.join("LoRA"),
        &cancel,
        |_| {},
    )
    .await;
    assert!(first.imported && !first.renamed);
    let second = import_one_source(
        &source_model.to_string_lossy(),
        "copy",
        &root,
        &root.join("LoRA"),
        &cancel,
        |_| {},
    )
    .await;
    assert!(second.imported && second.renamed);
    assert!(root.join("LoRA").join("m.safetensors").is_file());
    assert!(root.join("LoRA").join("m (1).safetensors").is_file());
    assert!(root.join("LoRA").join("m.txt").is_file());
    assert!(root.join("LoRA").join("m (1).txt").is_file());
    assert!(root.join("LoRA").join("m.png").is_file());
    assert!(root.join("LoRA").join("m (1).png").is_file());
    let planned = plan_import_target(&root.join("LoRA"), "m.safetensors")
        .await
        .unwrap();
    assert_eq!(planned.0, "m (2).safetensors");

    // 元数据关联 + 移动（含 sidecar 冲突告警）+ 重关联
    let mut meta = MetaStore::new();
    meta.load(Some(root.clone())).await;
    let model_id = root
        .join("LoRA")
        .join("m.safetensors")
        .to_string_lossy()
        .into_owned();
    meta.set_model_meta(
        &model_id,
        &json!({"alias": "RelinkMe", "favorite": true, "hash": "a".repeat(64), "hashMtime": 1.0}),
    )
    .unwrap();
    meta.flush().await;
    let moved_id = root
        .join("archive")
        .join("moved.safetensors")
        .to_string_lossy()
        .into_owned();
    // 目标 sidecar 冲突：应先创建冲突文件以验证警告
    write_file(&root.join("archive").join("m.txt"), b"existing");
    let warnings = move_model_with_sidecars(&model_id, &moved_id)
        .await
        .unwrap();
    assert!(!Path::new(&model_id).exists());
    assert!(Path::new(&moved_id).is_file());
    assert_eq!(warnings.len(), 1);
    // 模拟扫描结果指向新路径，触发元数据重关联（只匹配 1 对 1）
    let scanned = vec![json!({"id": moved_id, "mtimeMs": 1.0, "name": "moved", "type": "other"})];
    let (relinked, pruned, retained) = meta.relink_scanned_meta(&scanned, None, None);
    assert_eq!(relinked, 1);
    assert_eq!(pruned, 0);
    assert_eq!(retained, 0);
    assert_eq!(meta.get_model_meta(&moved_id).unwrap()["alias"], "RelinkMe");
    assert!(meta.get_model_meta(&model_id).is_none());

    // 禁用路径规划 + 查重（真实 SHA256）与体检修复
    assert_eq!(
        toggle_disabled_path(&moved_id, true),
        format!("{moved_id}.disabled")
    );
    let copy_id = root
        .join("LoRA")
        .join("m (1).safetensors")
        .to_string_lossy()
        .into_owned();
    let hash1 = sha256_file_hex(Path::new(&moved_id)).await.unwrap();
    let hash2 = sha256_file_hex(Path::new(&copy_id)).await.unwrap();
    assert_eq!(hash1, hash2);
    // 给两份模型写入同一哈希；再写入一条缺失文件的元数据用于体检修复
    let existing = meta.get_model_meta(&moved_id).unwrap();
    let mut next = existing.as_object().cloned().unwrap_or_default();
    next.insert("hash".into(), json!(hash1));
    next.insert("hashMtime".into(), json!(0));
    meta.set_model_meta(&moved_id, &Value::Object(next))
        .unwrap();
    meta.set_model_meta(
        &copy_id,
        &json!({"alias": "Copy", "hash": hash1, "hashMtime": 0}),
    )
    .unwrap();
    let missing_id = root
        .join("LoRA")
        .join("ghost.safetensors")
        .to_string_lossy()
        .into_owned();
    meta.set_model_meta(&missing_id, &json!({"alias": "Ghost"}))
        .unwrap();
    meta.flush().await;
    let report = collect_health(&root, &meta).await;
    assert_eq!(report["summary"]["duplicateHashes"], 1);
    assert_eq!(report["summary"]["missingFiles"], 1);
    let repaired = repair_health(&root, &mut meta).await;
    assert_eq!(repaired["repaired"]["removedMetadata"], 1);
    assert!(meta.get_model_meta(&missing_id).is_none());

    // 删除：物理文件与元数据移除
    fs::remove_file(root.join("LoRA").join("m (1).safetensors")).unwrap();
    assert!(meta.remove_model_meta(&copy_id));
    meta.flush().await;
    assert!(meta.get_model_meta(&copy_id).is_none());

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn acceptance_multi_library_transfer_overview_backup_restore() {
    let dir = temp_dir("multi");
    let root_a = dir.join("lib-a");
    let root_b = dir.join("lib-b");
    fs::create_dir_all(root_a.join("LoRA")).unwrap();
    fs::create_dir_all(&root_b).unwrap();
    let model_a = root_a.join("LoRA").join("a.safetensors");
    write_file(&model_a, b"duplicated-content");
    write_file(&root_a.join("LoRA").join("a.txt"), b"note-a");
    write_file(
        &root_a.join(".modelvault").join("covers").join("c.png"),
        PNG_MAGIC,
    );
    // 目标库已有同名同内容模型（用于跨库重复总览），但不同相对路径避免传输冲突
    write_file(
        &root_b.join("other").join("dup.safetensors"),
        b"duplicated-content",
    );

    let mut meta_a = MetaStore::new();
    meta_a.load(Some(root_a.clone())).await;
    let id_a = model_a.to_string_lossy().into_owned();
    let hash = sha256_file_hex(&model_a).await.unwrap();
    meta_a
        .set_model_meta(
            &id_a,
            &json!({
                "alias": "A",
                "hash": hash,
                "covers": [".modelvault/covers/c.png"],
                "cover": ".modelvault/covers/c.png"
            }),
        )
        .unwrap();
    meta_a.flush().await;
    // 写入两库索引供总览/备份口径使用
    let models_a = vec![json!({"id": id_a, "name": "a", "type": "lora", "size": 18, "hash": hash})];
    let models_b = vec![json!({
        "id": root_b.join("other").join("dup.safetensors").to_string_lossy(),
        "name": "dup",
        "type": "lora",
        "size": 18,
        "hash": hash
    })];
    assert!(write_library_index(&root_a, &models_a, 1.0).await);
    assert!(write_library_index(&root_b, &models_b, 1.0).await);

    let settings = Value::Object(normalize_settings(&json!({
        "modelsFolder": root_a.to_string_lossy(),
        "modelsFolders": [root_a.to_string_lossy(), root_b.to_string_lossy()],
    })));
    // 1. 跨库总览识别重复
    let overview = collect_library_overview(&settings, Some(&root_a.to_string_lossy())).await;
    assert_eq!(overview["overview"]["totals"]["crossGroups"], 1);
    assert_eq!(overview["overview"]["totals"]["redundantCopies"], 1);
    assert_eq!(overview["overview"]["totals"]["wastedBytes"], 18.0);
    assert_eq!(
        overview["overview"]["libraries"].as_array().unwrap().len(),
        2
    );

    // 2. 跨库预检 + 复制（文件/sidecar/封面/元数据）
    let ids = vec![id_a.clone()];
    let precheck = precheck_transfer(
        &settings,
        Some(&root_a),
        &ids,
        &root_b.to_string_lossy(),
        "copy",
        None,
    )
    .await;
    assert_eq!(precheck["transferable"], 1);
    assert_eq!(precheck["conflicts"].as_array().unwrap().len(), 0);
    let transferred = transfer_models_to_library(
        &settings,
        Some(&root_a),
        &mut meta_a,
        &ids,
        &root_b.to_string_lossy(),
        "copy",
        None,
        |_| {},
    )
    .await;
    assert_eq!(transferred["transferred"], 1);
    assert!(root_b.join("LoRA").join("a.safetensors").is_file());
    assert!(root_b.join("LoRA").join("a.txt").is_file());
    assert!(root_b
        .join(".modelvault")
        .join("covers")
        .join("c.png")
        .is_file());
    let target_store: Value =
        serde_json::from_slice(&fs::read(root_b.join(".modelvault").join("store.json")).unwrap())
            .unwrap();
    assert_eq!(target_store["models"]["LoRA/a.safetensors"]["alias"], "A");
    // 源库保持（copy）
    assert!(model_a.is_file());
    // 已存在的目标路径再预检应报告冲突
    let precheck_again = precheck_transfer(
        &settings,
        Some(&root_a),
        &ids,
        &root_b.to_string_lossy(),
        "copy",
        None,
    )
    .await;
    assert_eq!(precheck_again["conflicts"].as_array().unwrap().len(), 1);

    // 3. 备份导出（full）→ 清单校验 → 全量恢复到新库
    let parts = build_backup_parts(Some(&root_a), &mut meta_a, &settings, "full", &[], "0.9.0")
        .await
        .unwrap();
    assert_eq!(parts.models, 1);
    assert_eq!(parts.covers_count, 1);
    let zip_path = dir.join("full-backup.zip");
    let mut progress: Vec<(usize, usize)> = Vec::new();
    write_backup_zip_with_progress(&zip_path, &parts, |done, total| {
        progress.push((done, total));
    })
    .await
    .unwrap();
    assert!(!progress.is_empty());
    let (last_done, total) = *progress.last().unwrap();
    assert_eq!(last_done, total);
    assert_eq!(total, 2 + 1 + parts.covers.len());
    assert!(progress.windows(2).all(|pair| pair[0].0 <= pair[1].0));
    let manifest = read_manifest_from_zip(&zip_path).unwrap();
    assert_eq!(manifest["mode"], "full");
    assert_eq!(manifest["partial"], false);

    let restore_root = dir.join("restored");
    fs::create_dir_all(&restore_root).unwrap();
    let mut restore_meta = MetaStore::new();
    restore_meta.load(Some(restore_root.clone())).await;
    let restored = restore_library(&restore_root, &zip_path, true, &mut restore_meta)
        .await
        .unwrap();
    assert_eq!(restored["models"], 1);
    assert_eq!(restored["covers"], 1);
    assert_eq!(restored["settingsRestored"], true);
    let restored_id = restore_root
        .join("LoRA")
        .join("a.safetensors")
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        restore_meta.get_model_meta(&restored_id).unwrap()["alias"],
        "A"
    );
    assert!(restore_root
        .join(".modelvault")
        .join("covers")
        .join("c.png")
        .is_file());
    assert!(restore_root
        .join(".modelvault")
        .join("settings.json")
        .is_file());

    // 4. 选择性备份合并恢复保留既有封面，仅覆盖标注
    let meta_after_restore = restore_meta.get_model_meta(&restored_id).unwrap();
    let parts_partial = build_backup_parts(
        Some(&restore_root),
        &mut restore_meta,
        &settings,
        "metadata",
        &[],
        "0.9.0",
    )
    .await
    .unwrap();
    assert!(parts_partial.partial);
    let partial_zip = dir.join("metadata-backup.zip");
    write_backup_zip(&partial_zip, &parts_partial)
        .await
        .unwrap();
    let partial_manifest = read_manifest_from_zip(&partial_zip).unwrap();
    // 先改动当前标注后恢复 metadata 备份
    let mut changed = meta_after_restore.as_object().cloned().unwrap_or_default();
    changed.insert("alias".into(), json!("Changed"));
    restore_meta
        .set_model_meta(&restored_id, &Value::Object(changed))
        .unwrap();
    restore_meta.flush().await;
    let partial_result = restore_partial_library(
        &restore_root,
        &partial_zip,
        &partial_manifest,
        &mut restore_meta,
    )
    .await
    .unwrap();
    assert_eq!(partial_result["partial"], true);
    assert_eq!(partial_result["updated"], 1);
    let final_meta = restore_meta.get_model_meta(&restored_id).unwrap();
    assert_eq!(final_meta["alias"], "A");
    // metadata 模式清空封面引用且不覆盖既有封面文件
    assert!(restore_root
        .join(".modelvault")
        .join("covers")
        .join("c.png")
        .is_file());

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn acceptance_settings_legacy_migration_and_corruption_recovery() {
    let dir = temp_dir("settings");
    let user_data = dir.join("user-data");
    let library = dir.join("library");
    fs::create_dir_all(&user_data).unwrap();
    fs::create_dir_all(&library).unwrap();
    // 旧版全局 store.json 内嵌设置：首次加载应迁移到库层并精简引导层
    fs::write(
        user_data.join("store.json"),
        serde_json::to_vec(&json!({
            "settings": {
                "modelsFolder": library.to_string_lossy(),
                "theme": "light",
                "sortBy": "size",
                "proxyMode": "manual",
                "proxyUrl": "http://127.0.0.1:7890"
            },
            "models": {}
        }))
        .unwrap(),
    )
    .unwrap();
    let merged = SettingsService::load_merged_at(&user_data).await.unwrap();
    assert_eq!(merged["theme"], "light");
    assert_eq!(merged["sortBy"], "size");
    assert_eq!(merged["modelsFolder"], library.to_string_lossy().as_ref());
    assert_eq!(merged["proxyMode"], "manual");
    let library_settings: Value = serde_json::from_slice(
        &fs::read(library.join(".modelvault").join("settings.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(library_settings["theme"], "light");
    assert!(library_settings.get("modelsFolder").is_none());
    let bootstrap: Value =
        serde_json::from_slice(&fs::read(user_data.join("settings.json")).unwrap()).unwrap();
    assert!(
        bootstrap.get("theme").is_none(),
        "旧版全局文件应精简为引导字段"
    );

    // 引导设置损坏：滚动备份并回退默认值（不阻断启动）
    fs::write(user_data.join("settings.json"), b"{broken").unwrap();
    let recovered = SettingsService::load_merged_at(&user_data).await.unwrap();
    assert_eq!(recovered["theme"], "system");
    assert!(fs::read_dir(&user_data)
        .unwrap()
        .filter_map(|e| e.ok())
        .any(|e| e
            .file_name()
            .to_string_lossy()
            .starts_with("settings.json.bak-")));

    // 库设置损坏：同样备份后回退默认
    fs::write(
        library.join(".modelvault").join("settings.json"),
        b"{broken",
    )
    .unwrap();
    let patch = serde_json::Map::from_iter([(
        "modelsFolder".to_string(),
        json!(library.to_string_lossy()),
    )]);
    let _ = SettingsService::update_at(&user_data, &patch).await;
    let lib_dir = library.join(".modelvault");
    let lib_backups = fs::read_dir(&lib_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with("settings.json.bak-")
        })
        .count();
    assert!(lib_backups >= 1, "库设置损坏应保留备份文件");

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn acceptance_path_normalization_and_settings_backup_error() {
    // 1. 导入来源词法规范化（对齐 path.resolve）与去重
    let normalized = normalize_import_sources(&[
        r"D:\Models\LoRA\..\LoRA\a.safetensors".to_string(),
        r"D:\Models\LoRA\.\a.safetensors".to_string(),
        r"relative\b.safetensors".to_string(),
        String::new(),
    ])
    .expect("sources");
    assert_eq!(
        normalized,
        vec![r"D:\Models\LoRA\a.safetensors".to_string()]
    );

    // 2. 模型库登记路径比较：大小写/分隔符/词法点段归一后一致
    let settings = json!({
        "modelsFolders": [r"D:\Models\MyLib"],
    });
    assert!(is_registered_library(&settings, r"D:\Models\MyLib"));
    assert!(is_registered_library(&settings, r"d:/models/mylib/"));
    assert!(is_registered_library(
        &settings,
        r"D:\Models\Other\..\MyLib"
    ));
    assert!(!is_registered_library(&settings, r"D:\Models\Other"));
    assert!(!is_registered_library(&settings, ""));

    // 3. 仅设置备份中设置数据损坏：返回明确错误而非静默未恢复
    let dir = temp_dir("settings-backup-corrupt");
    let root = dir.join("library");
    fs::create_dir_all(root.join(".modelvault")).unwrap();
    let zip_path = dir.join("corrupt-settings.zip");
    let parts = BackupParts {
        settings_text: "{broken".to_string(),
        store_text: String::new(),
        manifest_text: json!({"app": "modelvault-backup", "version": 1, "settings": true})
            .to_string(),
        manifest: json!({"app": "modelvault-backup", "version": 1, "settings": true}),
        covers: Vec::new(),
        models: 0,
        covers_count: 0,
        mode: "full".to_string(),
        partial: false,
    };
    write_backup_zip(&zip_path, &parts).await.unwrap();
    let manifest = json!({"app": "modelvault-backup", "version": 1, "settings": true});
    let mut meta = MetaStore::new();
    let error = restore_settings_only(Some(&root), &zip_path, &manifest, &mut meta)
        .await
        .expect_err("损坏设置必须报错");
    assert!(
        error.contains("备份中的设置数据损坏"),
        "unexpected error: {error}"
    );

    let _ = fs::remove_dir_all(&dir);
}
