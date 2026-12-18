//! 文件系统服务集成测试：覆盖读写、原子写、复制/移动、取消/进度、
//! 目录遍历/过滤、中文/空格/特殊字符/超长路径、错误码与路径范围校验。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use modelvault_core::fs::{
    atomic_write_file, CancelFlag, CopyOptions, FileSystemService, FsError, FsErrorKind,
    MoveOptions, RemoveOptions, RenameOptions, WalkOptions, WriteOptions,
};
use modelvault_core::paths::{
    is_path_within_roots, normalize_path, path_key, relative_within, to_long_path,
};

static DIR_SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_root(tag: &str) -> PathBuf {
    let seq = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "modelvault-fs-it-{tag}-{}-{seq}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create test temp dir");
    dir
}

async fn cleanup_async(dir: &Path) {
    let _ = FileSystemService::new()
        .remove_path(
            dir,
            &RemoveOptions {
                recursive: true,
                missing_ok: true,
            },
        )
        .await;
}

fn make_bytes(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| seed.wrapping_add((i % 251) as u8))
        .collect()
}

#[tokio::test]
async fn read_write_and_atomic_write_roundtrip() {
    let root = temp_root("read-write");
    let svc = FileSystemService::new();
    let nested = root.join("中文 目录 (测试) [#]").join("配置 文件.json");
    svc.write_text(&nested, "{\"hello\":\"世界\"}", &WriteOptions::default())
        .await
        .expect("atomic write text");
    let read = svc.read_text(&nested).await.expect("read text");
    assert_eq!(read.content, "{\"hello\":\"世界\"}");
    assert_eq!(read.size, "{\"hello\":\"世界\"}".len() as u64);

    let stat = svc.stat(&nested).await.expect("stat file");
    assert!(stat.is_file);
    assert!(!stat.is_dir);
    assert_eq!(stat.name, "配置 文件.json");
    assert_eq!(stat.extension, ".json");
    assert_eq!(stat.size, read.size);

    // 非原子写 + 覆盖
    svc.write_text(
        &nested,
        "updated",
        &WriteOptions {
            atomic: false,
            create_dirs: true,
        },
    )
    .await
    .expect("non-atomic write");
    assert_eq!(svc.read_text(&nested).await.unwrap().content, "updated");

    // atomic 且 create_dirs=false：父目录不存在必须报错，不静默创建
    let missing_parent = root.join("not-created").join("a.txt");
    let err = svc
        .write_text(
            &missing_parent,
            "x",
            &WriteOptions {
                atomic: true,
                create_dirs: false,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "E_NOT_FOUND");
    assert!(!missing_parent.exists());

    // 二进制读写
    let bin = root.join("blob.bin");
    let payload = make_bytes(4096, 7);
    svc.write_bytes(&bin, &payload, &WriteOptions::default())
        .await
        .unwrap();
    assert_eq!(svc.read_bytes(&bin).await.unwrap(), payload);

    // 同步原子写函数（底层兼容入口）
    let sync_target = root.join("sync.json");
    atomic_write_file(&sync_target, b"sync").expect("sync atomic write");
    assert_eq!(fs::read(&sync_target).unwrap(), b"sync");

    cleanup_async(&root).await;
}

#[tokio::test]
async fn copy_exclusive_overwrite_progress_and_cancel() {
    let root = temp_root("copy");
    let svc = FileSystemService::new();
    let src = root.join("source.safetensors");
    let dst = root.join("dest.safetensors");
    let src_bytes = make_bytes(512 * 1024, 3);
    fs::write(&src, &src_bytes).unwrap();

    // 不覆盖 + 进度（64KB 分块）
    let progress: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&progress);
    let cancel = CancelFlag::new();
    let outcome = svc
        .copy_file_with_progress(
            &src,
            &dst,
            &CopyOptions {
                chunk_size: 64 * 1024,
                overwrite: false,
                create_dirs: false,
            },
            &cancel,
            move |p| sink.lock().unwrap().push(p.bytes_copied),
        )
        .await
        .expect("copy exclusive");
    assert_eq!(outcome.bytes, src_bytes.len() as u64);
    assert!(!outcome.overwritten);
    assert_eq!(fs::read(&dst).unwrap(), src_bytes);
    let recorded = progress.lock().unwrap().clone();
    assert!(recorded.len() >= 8, "应产生分块进度: {recorded:?}");
    assert_eq!(*recorded.last().unwrap(), src_bytes.len() as u64);
    assert!(recorded.windows(2).all(|w| w[0] < w[1]));

    // 目标已存在：不覆盖模式必须冲突且不破坏目标
    let err = svc
        .copy_file(
            &src,
            &dst,
            &CopyOptions {
                overwrite: false,
                ..CopyOptions::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::AlreadyExists);
    assert_eq!(err.code, "E_CONFLICT");

    // 覆盖模式：替换目标
    let new_src = root.join("new.safetensors");
    let new_bytes = make_bytes(128 * 1024, 9);
    fs::write(&new_src, &new_bytes).unwrap();
    let outcome = svc
        .copy_file(
            &new_src,
            &dst,
            &CopyOptions {
                chunk_size: 32 * 1024,
                overwrite: true,
                create_dirs: false,
            },
        )
        .await
        .expect("copy overwrite");
    assert!(outcome.overwritten);
    assert_eq!(fs::read(&dst).unwrap(), new_bytes);

    // 取消（独占目标）：不得留下半成品
    let big = root.join("big.bin");
    fs::write(&big, make_bytes(2 * 1024 * 1024, 1)).unwrap();
    let cancelled_dst = root.join("cancelled.bin");
    let cancel = CancelFlag::new();
    let token = cancel.clone();
    let err = svc
        .copy_file_with_progress(
            &big,
            &cancelled_dst,
            &CopyOptions {
                chunk_size: 64 * 1024,
                overwrite: false,
                create_dirs: false,
            },
            &cancel,
            move |p| {
                if p.bytes_copied >= 64 * 1024 {
                    token.cancel();
                }
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::Canceled);
    assert_eq!(err.code, "E_CANCELED");
    assert!(!cancelled_dst.exists(), "取消后应清理本次创建的目标");

    // 取消（覆盖已有目标）：旧目标必须保持不变，且不残留临时文件
    let old_content = b"old-content";
    fs::write(&dst, old_content).unwrap();
    let cancel = CancelFlag::new();
    let token = cancel.clone();
    let err = svc
        .copy_file_with_progress(
            &big,
            &dst,
            &CopyOptions {
                chunk_size: 64 * 1024,
                overwrite: true,
                create_dirs: false,
            },
            &cancel,
            move |p| {
                if p.bytes_copied >= 64 * 1024 {
                    token.cancel();
                }
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::Canceled);
    assert_eq!(fs::read(&dst).unwrap(), old_content);
    let tmp_left: Vec<_> = fs::read_dir(&root)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(tmp_left.is_empty(), "不应残留复制临时文件");

    cleanup_async(&root).await;
}

#[tokio::test]
async fn move_file_preserves_no_overwrite_and_source_removal() {
    let root = temp_root("move");
    let svc = FileSystemService::new();
    let src = root.join("a.txt");
    let dst = root.join("b.txt");
    fs::write(&src, "move-me").unwrap();

    // 不覆盖移动：源移除、目标生成
    let outcome = svc
        .move_file(&src, &dst, &MoveOptions::default())
        .await
        .expect("move file");
    assert!(outcome.source_removed);
    assert!(!outcome.cross_device_fallback);
    assert!(!src.exists());
    assert_eq!(fs::read_to_string(&dst).unwrap(), "move-me");

    // 目标已存在：拒绝覆盖，源保留
    let src2 = root.join("c.txt");
    fs::write(&src2, "c").unwrap();
    let err = svc
        .move_file(&src2, &dst, &MoveOptions::default())
        .await
        .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::AlreadyExists);
    assert_eq!(err.code, "E_CONFLICT");
    assert!(src2.exists());
    assert_eq!(fs::read_to_string(&dst).unwrap(), "move-me");

    // 覆盖移动
    let outcome = svc
        .move_file(
            &src2,
            &dst,
            &MoveOptions {
                overwrite: true,
                ..MoveOptions::default()
            },
        )
        .await
        .expect("move overwrite");
    assert!(outcome.source_removed);
    assert!(!src2.exists());
    assert_eq!(fs::read_to_string(&dst).unwrap(), "c");

    cleanup_async(&root).await;
}

#[tokio::test]
async fn directory_create_copy_move_rename_and_remove() {
    let root = temp_root("dir-ops");
    let svc = FileSystemService::new();
    let src_dir = root.join("库 源");
    let nested = src_dir.join("子 目录").join("a.safetensors");
    svc.create_dir(&nested.parent().unwrap(), true)
        .await
        .unwrap();
    fs::write(&nested, make_bytes(128 * 1024, 5)).unwrap();
    fs::write(src_dir.join("readme.txt"), "说明").unwrap();

    // 递归复制目录
    let copied = root.join("库 副本");
    let bytes = svc
        .copy_path(
            &src_dir,
            &copied,
            &CopyOptions {
                overwrite: false,
                create_dirs: false,
                chunk_size: 32 * 1024,
            },
            &CancelFlag::new(),
            |_| {},
        )
        .await
        .expect("copy dir");
    assert_eq!(bytes, 128 * 1024 + "说明".len() as u64);
    assert_eq!(
        fs::read(copied.join("子 目录").join("a.safetensors")).unwrap(),
        fs::read(&nested).unwrap()
    );
    assert_eq!(
        fs::read_to_string(copied.join("readme.txt")).unwrap(),
        "说明"
    );

    // 不覆盖复制目录：目标已存在冲突
    let err = svc
        .copy_file(
            &src_dir.join("readme.txt"),
            &copied.join("readme.txt"),
            &CopyOptions::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "E_CONFLICT");

    // 目录重命名
    let renamed = root.join("库 重命名");
    svc.rename_path(&copied, &renamed, &RenameOptions::default())
        .await
        .expect("rename dir");
    assert!(!copied.exists());
    assert!(renamed.join("readme.txt").exists());

    // 重命名不覆盖冲突
    let other = root.join("other");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("x.txt"), "x").unwrap();
    let err = svc
        .rename_path(
            &renamed.join("readme.txt"),
            &other.join("x.txt"),
            &RenameOptions::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "E_CONFLICT");
    assert_eq!(fs::read_to_string(other.join("x.txt")).unwrap(), "x");

    // 重命名覆盖
    svc.rename_path(
        &renamed.join("readme.txt"),
        &other.join("x.txt"),
        &RenameOptions { overwrite: true },
    )
    .await
    .expect("rename overwrite");
    assert_eq!(fs::read_to_string(other.join("x.txt")).unwrap(), "说明");

    // 移动目录（同卷 rename）
    let moved = root.join("库 移动后");
    let outcome = svc
        .move_path(
            &renamed,
            &moved,
            &MoveOptions::default(),
            &CancelFlag::new(),
            |_| {},
        )
        .await
        .expect("move dir");
    assert!(outcome.source_removed);
    assert!(!renamed.exists());
    assert!(moved.join("子 目录").join("a.safetensors").exists());

    // 删除：目录未 recursive 必须报错
    let err = svc
        .remove_path(&moved, &RemoveOptions::default())
        .await
        .unwrap_err();
    assert_eq!(err.code, "E_VALIDATION");
    assert!(moved.exists());

    // missing 不存在：默认报错，missing_ok 允许
    let missing = root.join("not-exist.txt");
    let err = svc
        .remove_path(&missing, &RemoveOptions::default())
        .await
        .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::NotFound);
    svc.remove_path(
        &missing,
        &RemoveOptions {
            recursive: false,
            missing_ok: true,
        },
    )
    .await
    .expect("missing_ok remove");

    // 递归删除
    svc.remove_path(
        &moved,
        &RemoveOptions {
            recursive: true,
            missing_ok: false,
        },
    )
    .await
    .expect("remove recursive");
    assert!(!moved.exists());

    cleanup_async(&root).await;
}

#[tokio::test]
async fn walk_filters_extensions_hidden_depth_and_excluded_dirs() {
    let root = temp_root("walk");
    let svc = FileSystemService::new();

    fs::create_dir_all(root.join("loras").join("deep")).unwrap();
    fs::create_dir_all(root.join("node_modules")).unwrap();
    fs::create_dir_all(root.join(".modelvault")).unwrap();
    fs::create_dir_all(root.join("Draft")).unwrap();
    fs::create_dir_all(root.join("中文 目录")).unwrap();

    fs::write(root.join("a.safetensors"), "a").unwrap();
    fs::write(root.join("b.CKPT.disabled"), "b").unwrap();
    fs::write(root.join("c.txt"), "c").unwrap();
    fs::write(root.join("preview.png"), "png").unwrap();
    fs::write(root.join(".hidden.safetensors"), "hidden").unwrap();
    fs::write(root.join("put_tmp.bin"), "tmp").unwrap();
    fs::write(root.join("loras").join("l1.safetensors"), "l1").unwrap();
    fs::write(
        root.join("loras").join("deep").join("too-deep.safetensors"),
        "deep",
    )
    .unwrap();
    fs::write(root.join("node_modules").join("x.safetensors"), "x").unwrap();
    fs::write(root.join(".modelvault").join("y.safetensors"), "y").unwrap();
    fs::write(root.join("Draft").join("z.safetensors"), "z").unwrap();
    fs::write(root.join("中文 目录").join("中文 模型.safetensors"), "cn").unwrap();

    // 尝试创建符号链接（Windows 无权限时跳过该子断言）
    #[cfg(windows)]
    {
        let _ = std::os::windows::fs::symlink_file(
            root.join("a.safetensors"),
            root.join("link.safetensors"),
        );
    }
    #[cfg(unix)]
    {
        let _ =
            std::os::unix::fs::symlink(root.join("a.safetensors"), root.join("link.safetensors"));
    }

    let options = WalkOptions {
        max_depth: 1,
        exclude_dirs: vec!["Draft".into()],
        extensions: vec![".SAFETENSORS".into(), "ckpt".into()],
        include_hidden: false,
        follow_symlinks: false,
        concurrency: 4,
    };
    let progress_count = Arc::new(Mutex::new(0usize));
    let sink = Arc::clone(&progress_count);
    let result = svc
        .walk_with_progress(&root, &options, &CancelFlag::new(), move |_p| {
            *sink.lock().unwrap() += 1;
        })
        .await
        .expect("walk");
    assert!(result.errors.is_empty(), "遍历错误: {:?}", result.errors);
    assert!(*progress_count.lock().unwrap() > 0);

    let names: HashSet<String> = result.files.iter().map(|f| f.name.clone()).collect();
    assert!(names.contains("a.safetensors"));
    assert!(names.contains("b.CKPT.disabled"));
    assert!(names.contains("l1.safetensors"));
    assert!(names.contains("中文 模型.safetensors"));
    assert!(!names.contains("c.txt"));
    assert!(!names.contains("preview.png"));
    assert!(!names.contains(".hidden.safetensors"));
    assert!(!names.contains("put_tmp.bin"));
    assert!(
        !names.contains("too-deep.safetensors"),
        "超过 maxDepth 不应进入"
    );
    assert!(!names.contains("x.safetensors"), "node_modules 应排除");
    assert!(!names.contains("y.safetensors"), ".modelvault 应排除");
    assert!(!names.contains("z.safetensors"), "用户排除目录应排除");
    assert!(!names.contains("link.safetensors"), "符号链接不应跟随");
    assert_eq!(names.len(), 4);

    // 取消遍历：应返回取消错误
    let cancel = CancelFlag::new();
    cancel.cancel();
    let err = svc.walk(&root, &options, &cancel).await.unwrap_err();
    assert_eq!(err.kind, FsErrorKind::Canceled);

    // 非目录根路径
    let err = svc
        .walk(
            &root.join("a.safetensors"),
            &WalkOptions::default(),
            &CancelFlag::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "E_VALIDATION");

    cleanup_async(&root).await;
}

#[tokio::test]
async fn supports_unicode_spaces_special_chars_and_long_paths() {
    let root = temp_root("unicode-long");
    let svc = FileSystemService::new();

    let special_dir = root.join("中文 文件夹 (测试) [#@!]");
    svc.create_dir(&special_dir, true).await.unwrap();
    let special_file = special_dir.join("模型 名称 [v1.0] (final) + 特殊.safetensors");
    fs::write(&special_file, make_bytes(1024, 2)).unwrap();
    let stat = svc.stat(&special_file).await.unwrap();
    assert_eq!(stat.name, "模型 名称 [v1.0] (final) + 特殊.safetensors");
    assert_eq!(stat.extension, ".safetensors");

    // 超长路径（嵌套多级长目录 + 长文件名；服务层经 io_path 添加 \\?\ 前缀）
    let long_dir = root
        .join("a".repeat(70))
        .join("b".repeat(70))
        .join("c".repeat(70))
        .join("d".repeat(40));
    let long_file = long_dir.join(format!("{}.safetensors", "长".repeat(40)));
    svc.write_text(&long_file, "long-path-ok", &WriteOptions::default())
        .await
        .expect("long path write");
    assert_eq!(
        svc.read_text(&long_file).await.unwrap().content,
        "long-path-ok"
    );
    let stat = svc.stat(&long_file).await.unwrap();
    assert!(stat.is_file);
    assert!(state_has_long_file(&long_file));

    // 清理长路径（服务层递归删除）
    svc.remove_path(
        &root,
        &RemoveOptions {
            recursive: true,
            missing_ok: true,
        },
    )
    .await
    .expect("cleanup long path");
    assert!(!root.exists());
}

fn state_has_long_file(path: &Path) -> bool {
    fs::metadata(to_long_path(path))
        .map(|m| m.is_file())
        .unwrap_or(false)
}

#[tokio::test]
async fn error_codes_and_path_rules_are_stable() {
    let root = temp_root("errors");
    let svc = FileSystemService::new();

    // 不存在路径
    let err = svc
        .stat(&root.join("missing.safetensors"))
        .await
        .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::NotFound);
    assert_eq!(err.code, "E_NOT_FOUND");
    assert!(err.message.contains("不存在"));

    // 读取非 UTF-8 文本
    let bad = root.join("bad.txt");
    fs::write(&bad, [0xff, 0xfe, 0x00]).unwrap();
    let err = svc.read_text(&bad).await.unwrap_err();
    assert_eq!(err.code, "E_VALIDATION");

    // 权限/占用/跨卷/路径过长错误分类
    let perm = FsError::from_io(
        "test",
        Some(&bad),
        &std::io::Error::from(std::io::ErrorKind::PermissionDenied),
    );
    assert_eq!(perm.kind, FsErrorKind::PermissionDenied);
    assert_eq!(perm.code, "E_PERMISSION");
    let busy = FsError::from_io("test", Some(&bad), &std::io::Error::from_raw_os_error(32));
    assert_eq!(busy.code, "E_BUSY");
    let cross = FsError::from_io("test", Some(&bad), &std::io::Error::from_raw_os_error(17));
    assert_eq!(cross.kind, FsErrorKind::CrossDevice);
    assert!(cross.is_cross_device());
    let too_long = FsError::from_io("test", Some(&bad), &std::io::Error::from_raw_os_error(206));
    assert_eq!(too_long.kind, FsErrorKind::PathTooLong);
    assert_eq!(too_long.code, "E_LIMIT");

    // 范围校验：根内存在路径 / 根内不存在但祖先在根内 / 根外 / .. 逃逸
    let inside_file = root.join("inside.txt");
    fs::write(&inside_file, "in").unwrap();
    let roots = vec![root.clone()];
    assert!(is_path_within_roots(&inside_file, &roots).await);
    assert!(is_path_within_roots(&root.join("new-dir").join("new.txt"), &roots).await);
    assert!(is_path_within_roots(&root, &roots).await);
    assert!(!is_path_within_roots(&root.join("..").join("outside.txt"), &roots).await);
    let outside = root
        .parent()
        .unwrap_or(&std::env::temp_dir())
        .join(format!("mv-outside-{}.txt", std::process::id()));
    assert!(!is_path_within_roots(&outside, &roots).await);

    // 路径工具：中文/大小写/超长前缀
    let norm = normalize_path(Path::new("a/./b/../c"));
    assert_eq!(norm, PathBuf::from("a").join("c"));
    let key_a = path_key(Path::new(r"D:\Models\中文 模型"));
    let key_b = path_key(Path::new(r"d:/models/中文 模型"));
    assert_eq!(key_a, key_b.to_lowercase());
    assert_eq!(
        relative_within(
            Path::new(r"D:\Models\中文 目录\a.safetensors"),
            Path::new(r"D:\Models")
        ),
        Some(PathBuf::from("中文 目录").join("a.safetensors"))
    );

    cleanup_async(&root).await;
}

#[tokio::test]
async fn copy_missing_source_returns_structured_error() {
    let root = temp_root("missing-src");
    let svc = FileSystemService::new();
    let err: FsError = svc
        .copy_file(
            &root.join("nope.safetensors"),
            &root.join("dst.safetensors"),
            &CopyOptions::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "E_NOT_FOUND");
    assert_eq!(err.operation, "copy_file_stat_source");

    // 删除目录未显式递归必须返回结构化错误，不静默忽略
    let dst_dir = root.join("as-dir");
    fs::create_dir_all(&dst_dir).unwrap();
    let err = svc
        .remove_path(&dst_dir, &RemoveOptions::default())
        .await
        .unwrap_err();
    assert_eq!(err.code, "E_VALIDATION");
    assert!(dst_dir.exists());

    cleanup_async(&root).await;
}
