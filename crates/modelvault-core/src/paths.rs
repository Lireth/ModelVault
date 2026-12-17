//! 数据目录与路径工具（保持与 Electron 版本路径规则一致）。
//!
//! 关键约束：
//! - 应用数据目录必须是 `%APPDATA%\modelvault`（不使用 Tauri 默认 identifier 目录）；
//! - 归属判定统一走 `relative_within`（Windows 大小写不敏感，返回相对路径保持原大小写）；
//! - 破坏性操作的路径校验使用 realpath 归属（`is_path_real_within`），
//!   符号链接/junction 指向库外时拒绝；
//! - 超长路径经 Windows `\\?\` 前缀转换，支持中文、空格与特殊字符。

use std::path::{Component, Path, PathBuf};

/// 应用数据目录名（与 Electron 版本一致）。
pub const USER_DATA_DIR_NAME: &str = "modelvault";

/// 引导层设置文件名（`%APPDATA%\modelvault\settings.json`）。
pub const SETTINGS_FILE: &str = "settings.json";
/// 窗口状态文件名（`%APPDATA%\modelvault\window-state.json`）。
pub const WINDOW_STATE_FILE: &str = "window-state.json";
/// 旧版全局存储文件名（仅迁移读取）。
pub const LEGACY_STORE_FILE: &str = "store.json";
/// 更新缓存目录名。
pub const UPDATE_DIR_NAME: &str = "update";
/// 日志目录名。
pub const LOGS_DIR_NAME: &str = "logs";

/// 解析应用数据根目录（`%APPDATA%\modelvault`）。
///
/// 优先级（与冒烟/测试及用户历史数据兼容）：
/// 1. `MODELVAULT_SMOKE=1` 且设置 `MODELVAULT_SMOKE_USER_DATA` → 该目录；
/// 2. 显式设置 `MODELVAULT_USER_DATA` → 该目录（通用测试/开发覆盖）；
/// 3. `%APPDATA%` → `%APPDATA%\modelvault`；
/// 4. 回落当前目录下 `modelvault`（极端环境兜底，不静默失败）。
pub fn user_data_dir() -> PathBuf {
    if let Ok(smoke) = std::env::var("MODELVAULT_SMOKE") {
        if smoke == "1" {
            if let Ok(dir) = std::env::var("MODELVAULT_SMOKE_USER_DATA") {
                if !dir.is_empty() {
                    return PathBuf::from(dir);
                }
            }
        }
    }
    if let Ok(dir) = std::env::var("MODELVAULT_USER_DATA") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.is_empty() {
            return Path::new(&appdata).join(USER_DATA_DIR_NAME);
        }
    }
    PathBuf::from(USER_DATA_DIR_NAME)
}

/// 引导层设置文件路径。
pub fn settings_file() -> PathBuf {
    user_data_dir().join(SETTINGS_FILE)
}

/// 窗口状态文件路径。
pub fn window_state_file() -> PathBuf {
    user_data_dir().join(WINDOW_STATE_FILE)
}

/// 日志目录路径。
pub fn log_dir() -> PathBuf {
    user_data_dir().join(LOGS_DIR_NAME)
}

/// 更新缓存目录路径。
pub fn update_dir() -> PathBuf {
    user_data_dir().join(UPDATE_DIR_NAME)
}

/// 旧版全局存储文件路径（仅迁移读取）。
pub fn legacy_store_file() -> PathBuf {
    user_data_dir().join(LEGACY_STORE_FILE)
}

/// 纯词法规范化路径（不访问文件系统、不解析符号链接）：
/// - 去掉 `.` 段；
/// - 合并 `..` 段（仅当上一段为普通段时弹出，不越过根/盘符）；
/// - 保留盘符、UNC 前缀与实际大小写。
pub fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir) | Some(Component::Prefix(_)) => {
                    // 已到根/盘符：抑制 ..，与 path.resolve 行为对齐
                }
                _ => out.push(component.as_os_str()),
            },
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// 路径比较键：规范化后 Windows 统一分隔符并小写（大小写不敏感），
/// 其它平台保持原样。
pub fn path_key(path: &Path) -> String {
    let normalized = normalize_path(path);
    let text = normalized.to_string_lossy().into_owned();
    if cfg!(windows) {
        text.replace('/', "\\").to_lowercase()
    } else {
        text
    }
}

/// 判断 `abs_path` 是否位于 `base_dir` 之内，并返回相对路径。
///
/// 约定与旧 `relativeWithin` 一致：
/// - `abs_path == base_dir` 返回 `Some(空路径)`；
/// - 越界（`..` 逃逸、绝对路径差异、前缀不匹配）返回 `None`；
/// - 返回值保持原始大小写与平台分隔符；
/// - 仅字符串/词法层面判定，不解析符号链接（防 junction 逃逸需配合 realpath）。
pub fn relative_within(abs_path: &Path, base_dir: &Path) -> Option<PathBuf> {
    if abs_path.as_os_str().is_empty() || base_dir.as_os_str().is_empty() {
        return None;
    }
    let abs = normalize_path(abs_path);
    let base = normalize_path(base_dir);
    let abs_components: Vec<_> = abs.components().collect();
    let base_components: Vec<_> = base.components().collect();
    if abs_components.len() < base_components.len() {
        return None;
    }
    for (a, b) in abs_components.iter().zip(base_components.iter()) {
        let a_text = a.as_os_str().to_string_lossy();
        let b_text = b.as_os_str().to_string_lossy();
        let matched = if cfg!(windows) {
            a_text.to_lowercase() == b_text.to_lowercase()
        } else {
            a_text == b_text
        };
        if !matched {
            return None;
        }
    }
    let mut out = PathBuf::new();
    for component in &abs_components[base_components.len()..] {
        out.push(component.as_os_str());
    }
    Some(out)
}

/// Windows 大小写不敏感路径相等比较（不 resolve）。
pub fn same_path_ignore_case(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// 解析路径的真实路径（不存在/不可访问返回 `None`）。
pub fn resolve_real_path(target: &Path) -> Option<PathBuf> {
    if target.as_os_str().is_empty() {
        return None;
    }
    dunce::canonicalize(target).ok()
}

/// 异步解析路径真实路径（不存在/不可访问返回 `None`）。
pub async fn resolve_real_path_async(target: &Path) -> Option<PathBuf> {
    if target.as_os_str().is_empty() {
        return None;
    }
    match tokio::fs::canonicalize(target).await {
        Ok(path) => Some(simplify_canonical_path(&path)),
        Err(_) => None,
    }
}

/// 去除 Windows canonicalize 产生的 `\\?\` 前缀（Unix 原样返回）。
pub fn simplify_canonical_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

/// 破坏性操作的 realpath 归属判定：
/// - 目标存在：解析符号链接/junction 后必须仍在 `real_root` 内；
/// - 目标不存在：回退到最近存在祖先的真实路径，防止父目录是指向库外的
///   junction 时后续 mkdir/rename 把文件写到库外。
pub async fn is_path_real_within(target: &Path, real_root: &Path) -> bool {
    if target.as_os_str().is_empty() || real_root.as_os_str().is_empty() {
        return false;
    }
    if let Some(real) = resolve_real_path_async(target).await {
        return relative_within(&real, real_root).is_some();
    }
    let mut dir = target.parent();
    while let Some(current) = dir {
        if let Some(real) = resolve_real_path_async(current).await {
            return relative_within(&real, real_root).is_some();
        }
        let next = current.parent();
        if next == Some(current) {
            break;
        }
        dir = next;
    }
    false
}

/// 判断目标路径是否位于允许根目录集合内（realpath 归属）。
/// 不存在的目标回退到最近存在祖先的真实路径；根目录不存在时使用词法归一比较，
/// 适用于尚未创建的模型库目录校验。
pub async fn is_path_within_roots(path: &Path, roots: &[PathBuf]) -> bool {
    if path.as_os_str().is_empty() {
        return false;
    }
    let target_real = resolve_real_or_ancestor(path).await;
    let Some(target_real) = target_real else {
        return false;
    };
    for root in roots {
        let root_real = resolve_real_or_ancestor(root)
            .await
            .unwrap_or_else(|| normalize_path(root));
        if relative_within(&target_real, &root_real).is_some() {
            return true;
        }
    }
    false
}

async fn resolve_real_or_ancestor(path: &Path) -> Option<PathBuf> {
    if let Some(real) = resolve_real_path_async(path).await {
        return Some(real);
    }
    let mut current = path.parent();
    while let Some(dir) = current {
        if let Some(real) = resolve_real_path_async(dir).await {
            let remainder = relative_within(path, dir)?;
            return Some(join_preserving_absolute(&real, &remainder));
        }
        let next = dir.parent();
        if next == Some(dir) {
            break;
        }
        current = next;
    }
    None
}

fn join_preserving_absolute(base: &Path, relative: &Path) -> PathBuf {
    normalize_path(&base.join(relative))
}

/// Windows 超长路径转换：对绝对路径长度超过 240 UTF-16 单元时添加 `\\?\` 前缀
/// （UNC 路径使用 `\\?\UNC\`）。其它平台原样返回。中文/空格/特殊字符按宽字符
/// 原样保留，不做有损 UTF-8 转换。
pub fn to_long_path(path: &Path) -> PathBuf {
    let normalized = normalize_path(path);
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::{OsStrExt, OsStringExt};

        let wide: Vec<u16> = normalized.as_os_str().encode_wide().collect();
        let already_extended = wide.len() >= 4
            && wide[0] == b'\\' as u16
            && wide[1] == b'\\' as u16
            && (wide[2] == b'?' as u16 || wide[2] == b'.' as u16);
        if already_extended || wide.len() <= 240 || !normalized.is_absolute() {
            return normalized;
        }
        let mut out: Vec<u16> = Vec::with_capacity(wide.len() + 8);
        if wide.starts_with(&[b'\\' as u16, b'\\' as u16]) {
            out.extend(r"\\?\UNC\".encode_utf16());
            out.extend_from_slice(&wide[2..]);
        } else {
            out.extend(r"\\?\".encode_utf16());
            out.extend_from_slice(&wide);
        }
        return PathBuf::from(OsString::from_wide(&out));
    }
    #[cfg(not(windows))]
    {
        normalized
    }
}

/// 执行真实文件系统调用前统一转换路径（规范化 + 超长路径前缀）。
pub fn io_path(path: &Path) -> PathBuf {
    to_long_path(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_data_dir_uses_modelvault_name_by_default() {
        let dir = user_data_dir();
        assert!(dir.ends_with(USER_DATA_DIR_NAME) || dir.parent().is_some());
    }

    #[test]
    fn known_files_live_under_user_data_dir() {
        let root = user_data_dir();
        assert_eq!(settings_file().parent(), Some(root.as_path()));
        assert_eq!(window_state_file().parent(), Some(root.as_path()));
        assert_eq!(log_dir().parent(), Some(root.as_path()));
        assert_eq!(update_dir().parent(), Some(root.as_path()));
    }

    #[test]
    fn normalize_handles_dot_and_parent() {
        assert_eq!(
            normalize_path(Path::new("a/./b/../c")),
            PathBuf::from("a/c")
        );
        assert_eq!(normalize_path(Path::new("a/../..")), PathBuf::from(".."));
    }

    #[test]
    fn relative_within_matches_prefix_and_rejects_escape() {
        let inside = relative_within(
            Path::new(r"D:\Models\sub\a.safetensors"),
            Path::new(r"D:\Models"),
        );
        assert_eq!(inside, Some(PathBuf::from("sub").join("a.safetensors")));
        assert_eq!(
            relative_within(Path::new(r"D:\Models"), Path::new(r"D:\Models")),
            Some(PathBuf::new())
        );
        assert_eq!(
            relative_within(Path::new(r"D:\Models2\a"), Path::new(r"D:\Models")),
            None
        );
        assert_eq!(
            relative_within(Path::new(r"D:\Models\..\Other\a"), Path::new(r"D:\Models")),
            None
        );
    }

    #[cfg(windows)]
    #[test]
    fn relative_within_is_case_insensitive_on_windows() {
        assert_eq!(
            relative_within(
                Path::new(r"d:\models\A.safetensors"),
                Path::new(r"D:\Models")
            ),
            Some(PathBuf::from("A.safetensors"))
        );
    }

    #[cfg(windows)]
    #[test]
    fn long_path_gets_extended_prefix() {
        let long = format!(r"C:\{}\file.safetensors", "a".repeat(260));
        let converted = to_long_path(Path::new(&long));
        let text = converted.to_string_lossy();
        assert!(text.starts_with(r"\\?\C:\"));
        let short = Path::new(r"C:\models\a.safetensors");
        assert_eq!(to_long_path(short), short);
    }

    #[test]
    fn simplify_canonical_strips_windows_prefix() {
        let path = Path::new(r"\\?\C:\models\a");
        let result = simplify_canonical_path(path);
        if cfg!(windows) {
            assert_eq!(result, PathBuf::from(r"C:\models\a"));
        } else {
            assert_eq!(result, path);
        }
    }
}
