//! 应用内更新模块（对齐旧 `updater.js` / `update-download.js` /
//! `update-verify.js` / `update-install.js` 的纯逻辑与安全校验）。

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 更新检查仓库（与旧 `updater.js` 一致）。
pub const UPDATE_REPO: &str = "Lireth/ModelVault";
/// 更新包体积上限（600MB，与旧 `update-download.js` 一致）。
pub const MAX_UPDATE_BYTES: u64 = 600 * 1024 * 1024;
/// 校验和文件上限。
pub const MAX_CHECKSUM_BYTES: usize = 64 * 1024;
/// GitHub Release JSON 上限。
pub const MAX_UPDATE_JSON_BYTES: usize = 2 * 1024 * 1024;
/// 更新下载缓存目录名。
pub const UPDATE_DIR_NAME: &str = "update";
/// 下载进度推送节流间隔（ms）。
pub const PROGRESS_INTERVAL_MS: u64 = 200;
/// 下载流空闲超时（ms）。
pub const DOWNLOAD_IDLE_TIMEOUT_MS: u64 = 60_000;
/// 启动自动检查延迟（ms）。
pub const STARTUP_CHECK_DELAY_MS: u64 = 15_000;

/// 更新相关请求允许的主机（https 逐跳白名单）。
pub const ALLOWED_UPDATE_HOSTS: &[&str] = &[
    "api.github.com",
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "github-releases.githubusercontent.com",
];

/// 外链白名单主机（含端口比较，与旧 utils/net.js 一致）。
pub const ALLOWED_EXTERNAL_HOSTS: &[&str] = &["github.com", "civitai.com", "civitai.red"];

pub const RELEASES_LATEST_URL: &str =
    "https://api.github.com/repos/Lireth/ModelVault/releases/latest";
pub const RELEASES_LIST_URL: &str =
    "https://api.github.com/repos/Lireth/ModelVault/releases?per_page=10";

fn host_matches(url: &str, hosts: &[&str]) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    if parsed.scheme() != "https" {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    hosts.iter().any(|allowed| *allowed == host)
}

/// 更新链路 URL 白名单（https + GitHub 页面/API/Release 资产 CDN）。
pub fn is_allowed_update_url(url: &str) -> bool {
    host_matches(url, ALLOWED_UPDATE_HOSTS)
}

/// 渲染层外链白名单（https + 精确主机，禁止通配/子域）。
pub fn is_allowed_external_url(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    if parsed.scheme() != "https" {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host_with_port = match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    };
    ALLOWED_EXTERNAL_HOSTS
        .iter()
        .any(|allowed| *allowed == host_with_port)
}

/// 版本号是否可用于拼接文件名（纯数字三段，每段 1-5 位）。
pub fn is_safe_update_version(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    if parts.len() != 3 {
        return false;
    }
    parts
        .iter()
        .all(|part| !part.is_empty() && part.len() <= 5 && part.bytes().all(|b| b.is_ascii_digit()))
}

/// 比较 semver 风格版本号：a > b 返回 1，a < b 返回 -1，相等 0。
pub fn compare_versions(a: &str, b: &str) -> i32 {
    let parse = |text: &str| -> Vec<i64> {
        text.split('.')
            .map(|part| part.trim().parse::<i64>().unwrap_or(0))
            .collect()
    };
    let pa = parse(a);
    let pb = parse(b);
    let len = pa.len().max(pb.len());
    for i in 0..len {
        let va = pa.get(i).copied().unwrap_or(0);
        let vb = pb.get(i).copied().unwrap_or(0);
        if va > vb {
            return 1;
        }
        if va < vb {
            return -1;
        }
    }
    0
}

/// 校验和文本 → 64 位十六进制哈希（取首个 64 位 hex token）。
pub fn parse_checksum_hash(text: &str) -> String {
    for line in text.lines() {
        let trimmed = line.trim_start();
        let token: String = trimmed
            .chars()
            .take_while(|c| c.is_ascii_hexdigit())
            .collect();
        if token.len() == 64 {
            return token.to_ascii_lowercase();
        }
        // 匹配任意行首的 hex token
        if let Some(idx) = trimmed.find(|c: char| c.is_ascii_hexdigit()) {
            let token: String = trimmed[idx..]
                .chars()
                .take_while(|c| c.is_ascii_hexdigit())
                .collect();
            if token.len() == 64 {
                return token.to_ascii_lowercase();
            }
        }
    }
    String::new()
}

/// 证书指纹规范化（去分隔符并大写）。
pub fn normalize_thumbprint(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .collect::<String>()
        .to_ascii_uppercase()
}

/// 指纹取值解析：构建期注入优先，运行期环境变量仅兜底。
pub fn resolve_signer_thumbprint(build_thumbprint: &str, env_thumbprint: &str) -> String {
    let build = build_thumbprint.trim();
    if !build.is_empty() {
        build.to_string()
    } else {
        env_thumbprint.trim().to_string()
    }
}

/// Authenticode 查询结果。
#[derive(Debug, Clone, Deserialize)]
pub struct AuthenticodeInfo {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub thumbprint: String,
    #[serde(default)]
    pub subject: String,
}

/// 评估 Authenticode 查询结果（配置了预期指纹时强制 Valid + 指纹一致）。
pub fn evaluate_update_signature(info: Option<&AuthenticodeInfo>, expected: &str) -> Value {
    let Some(info) = info else {
        return serde_json::json!({
            "ok": false,
            "required": true,
            "error": "无法读取更新包数字签名（PowerShell 不可用或超时）",
        });
    };
    let status = if info.status.is_empty() {
        "Unknown"
    } else {
        &info.status
    };
    if status != "Valid" {
        return serde_json::json!({
            "ok": false,
            "required": true,
            "error": format!("更新包数字签名无效（{status}）"),
        });
    }
    let thumbprint = normalize_thumbprint(&info.thumbprint);
    if thumbprint.is_empty() || thumbprint != expected {
        return serde_json::json!({
            "ok": false,
            "required": true,
            "error": "更新包签名者与预期发布者不一致",
        });
    }
    serde_json::json!({
        "ok": true,
        "required": true,
        "thumbprint": thumbprint,
        "subject": info.subject,
    })
}

/// 更新包资产信息。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UpdateAssets {
    pub download_url: String,
    pub checksum_url: String,
    pub size: u64,
}

/// 从 Release 响应提取更新包资产（命名约定精确匹配 + 白名单校验）。
pub fn find_update_assets(data: &Value, latest: &str) -> Option<UpdateAssets> {
    if !is_safe_update_version(latest) {
        return None;
    }
    let assets = data.get("assets").and_then(|v| v.as_array())?;
    let exe_name = format!("ModelVault-{latest}.exe");
    let sum_name = format!("{exe_name}.sha256");
    let exe = assets
        .iter()
        .find(|a| a.get("name").and_then(|n| n.as_str()) == Some(exe_name.as_str()))?;
    let sum = assets
        .iter()
        .find(|a| a.get("name").and_then(|n| n.as_str()) == Some(sum_name.as_str()))?;
    let download_url = exe
        .get("browser_download_url")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let checksum_url = sum
        .get("browser_download_url")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if !is_allowed_external_url(download_url) || !is_allowed_external_url(checksum_url) {
        return None;
    }
    let size = exe
        .get("size")
        .and_then(|v| v.as_f64())
        .filter(|n| n.is_finite() && *n > 0.0)
        .map(|n| n as u64)
        .unwrap_or(0);
    Some(UpdateAssets {
        download_url: download_url.to_string(),
        checksum_url: checksum_url.to_string(),
        size,
    })
}

/// 解析发布标签（去掉 v 前缀）。
pub fn release_tag_version(data: &Value) -> String {
    data.get("tag_name")
        .and_then(|v| v.as_str())
        .map(|tag| tag.trim_start_matches('v').to_string())
        .unwrap_or_default()
}

/// 判定检查结果是否构成可用更新。
pub fn build_update_check_result(current: &str, latest: &str, data: &Value) -> Value {
    let release_url = data
        .get("html_url")
        .and_then(|v| v.as_str())
        .filter(|url| is_allowed_external_url(url))
        .unwrap_or("")
        .to_string();
    let release_notes: String = data
        .get("body")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .chars()
        .take(500)
        .collect();
    let has_update = compare_versions(latest, current) > 0;
    let assets = find_update_assets(data, latest);
    serde_json::json!({
        "current": current,
        "latest": latest,
        "hasUpdate": has_update,
        "releaseUrl": release_url,
        "releaseNotes": release_notes,
        "canDownload": has_update && assets.is_some(),
        "downloadSize": assets.as_ref().map(|a| a.size).unwrap_or(0),
    })
}

/// 本地更新包缓存路径（文件名遵循版本白名单）。
pub fn update_target_path(
    update_dir: &std::path::Path,
    latest: &str,
) -> Option<std::path::PathBuf> {
    if !is_safe_update_version(latest) {
        return None;
    }
    Some(update_dir.join(format!("ModelVault-{latest}.exe")))
}

/// 检查更新包路径是否位于更新目录且文件名合法。
pub fn is_installable_update_path(update_dir: &std::path::Path, path: &std::path::Path) -> bool {
    let dir_key = crate::paths::path_key(update_dir);
    let resolved = std::fs::canonicalize(crate::paths::io_path(path))
        .unwrap_or_else(|_| crate::paths::normalize_path(path));
    let resolved_key = crate::paths::path_key(&resolved);
    if !resolved_key.starts_with(&format!("{dir_key}{}", std::path::MAIN_SEPARATOR)) {
        return false;
    }
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let Some(rest) = name.strip_prefix("ModelVault-") else {
        return false;
    };
    let Some(version) = rest.strip_suffix(".exe") else {
        return false;
    };
    is_safe_update_version(version)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn versions_compare_and_validate() {
        assert_eq!(compare_versions("0.2.0", "0.1.9"), 1);
        assert_eq!(compare_versions("0.1.0", "0.1.0"), 0);
        assert_eq!(compare_versions("0.9.0", "1.0.0"), -1);
        assert!(is_safe_update_version("0.1.2"));
        assert!(is_safe_update_version("12345.1.99999"));
        for bad in [
            "",
            "v0.1.2",
            "0.1",
            "0.1.2.3",
            "../0.1.2",
            "0.1.x",
            "123456.0.1",
        ] {
            assert!(!is_safe_update_version(bad), "{bad}");
        }
    }

    #[test]
    fn checksum_and_thumbprint_parse() {
        let hash = "A".repeat(64);
        assert_eq!(
            parse_checksum_hash(&format!("{hash}  ModelVault-1.2.3.exe")),
            hash.to_lowercase()
        );
        assert_eq!(parse_checksum_hash("garbage"), "");
        assert_eq!(normalize_thumbprint("ab cd:ef-01"), "ABCDEF01");
        assert_eq!(resolve_signer_thumbprint("build", "env"), "build");
        assert_eq!(resolve_signer_thumbprint("", "env"), "env");
    }

    #[test]
    fn assets_require_exact_names_whitelisted_urls_and_versions() {
        let data = json!({
            "tag_name": "v1.2.3",
            "html_url": "https://github.com/Lireth/ModelVault/releases/tag/v1.2.3",
            "body": "notes",
            "assets": [
                {"name": "ModelVault-1.2.3.exe", "browser_download_url": "https://github.com/Lireth/ModelVault/releases/download/v1.2.3/ModelVault-1.2.3.exe", "size": 1024},
                {"name": "ModelVault-1.2.3.exe.sha256", "browser_download_url": "https://github.com/Lireth/ModelVault/releases/download/v1.2.3/ModelVault-1.2.3.exe.sha256"}
            ]
        });
        let assets = find_update_assets(&data, "1.2.3").unwrap();
        assert_eq!(assets.size, 1024);
        assert!(find_update_assets(&data, "../1.2.3").is_none());
        let bad = json!({
            "assets": [
                {"name": "ModelVault-1.2.3.exe", "browser_download_url": "https://evil.com/x.exe"},
                {"name": "ModelVault-1.2.3.exe.sha256", "browser_download_url": "https://github.com/x"}
            ]
        });
        assert!(find_update_assets(&bad, "1.2.3").is_none());
        let result = build_update_check_result("0.9.0", "1.2.3", &data);
        assert_eq!(result["hasUpdate"], true);
        assert_eq!(result["canDownload"], true);
        assert_eq!(result["releaseNotes"], "notes");
        assert!(is_allowed_update_url("https://api.github.com/repos/x/y"));
        assert!(!is_allowed_update_url("http://api.github.com/x"));
        assert!(!is_allowed_update_url("https://api.github.com.evil.com/x"));
    }

    #[test]
    fn signature_evaluation_fails_closed() {
        let err = evaluate_update_signature(None, "ABCD");
        assert_eq!(err["ok"], false);
        let invalid = AuthenticodeInfo {
            status: "HashMismatch".into(),
            thumbprint: "ABCD".into(),
            subject: String::new(),
        };
        assert_eq!(
            evaluate_update_signature(Some(&invalid), "ABCD")["ok"],
            false
        );
        let wrong = AuthenticodeInfo {
            status: "Valid".into(),
            thumbprint: "FFFF".into(),
            subject: String::new(),
        };
        assert_eq!(evaluate_update_signature(Some(&wrong), "ABCD")["ok"], false);
        let ok = AuthenticodeInfo {
            status: "Valid".into(),
            thumbprint: "ab cd".into(),
            subject: "Publisher".into(),
        };
        let result = evaluate_update_signature(Some(&ok), "ABCD");
        assert_eq!(result["ok"], true);
        assert_eq!(result["thumbprint"], "ABCD");
    }
}
