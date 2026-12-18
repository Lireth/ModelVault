//! 应用更新旧通道：`app:checkUpdate` / `app:downloadUpdate` /
//! `app:cancelUpdateDownload` / `app:installUpdate`。

use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tauri::{AppHandle, Manager, WebviewWindow};

use modelvault_core::media::hash::sha256_file_hex;
use modelvault_core::net::client::HttpClient;
use modelvault_core::net::limit::read_response_text_limited;
use modelvault_core::net::CancelToken;
use modelvault_core::paths::io_path;
use modelvault_core::update::{
    build_update_check_result, compare_versions, evaluate_update_signature, find_update_assets,
    is_allowed_update_url, is_installable_update_path, is_safe_update_version, parse_checksum_hash,
    release_tag_version, resolve_signer_thumbprint, update_target_path, AuthenticodeInfo,
    DOWNLOAD_IDLE_TIMEOUT_MS, MAX_CHECKSUM_BYTES, MAX_UPDATE_BYTES, MAX_UPDATE_JSON_BYTES,
    PROGRESS_INTERVAL_MS, RELEASES_LATEST_URL, RELEASES_LIST_URL,
};
use modelvault_ipc::result::{codes, ApiResult, IpcError};

use crate::events;
use crate::ipc::wrapper;
use crate::media::MediaRuntime;
use crate::state::AppState;

fn business_err(message: impl Into<String>) -> IpcError {
    IpcError::new(codes::BUSINESS, message)
}

fn http_client(app: &AppHandle) -> HttpClient {
    app.state::<MediaRuntime>().network.client()
}

fn github_headers(current: &str) -> reqwest::header::HeaderMap {
    reqwest::header::HeaderMap::from_iter([
        (
            reqwest::header::USER_AGENT,
            reqwest::header::HeaderValue::from_str(&format!("ModelVault/{current}"))
                .unwrap_or_else(|_| reqwest::header::HeaderValue::from_static("ModelVault")),
        ),
        (
            reqwest::header::ACCEPT,
            reqwest::header::HeaderValue::from_static("application/vnd.github+json"),
        ),
    ])
}

struct ReleaseFetch {
    error: Option<String>,
    status: Option<u16>,
    data: Option<Value>,
}

async fn fetch_release_json(
    http: &HttpClient,
    url: &str,
    current: &str,
) -> Result<ReleaseFetch, String> {
    let headers = github_headers(current);
    let cancel = CancelToken::new();
    let fetched = http
        .fetch_get_validated(
            url,
            &headers,
            &|target: &str| is_allowed_update_url(target),
            "更新检查",
            Duration::from_millis(modelvault_core::net::REQUEST_TIMEOUT_MS),
            Some(&cancel),
        )
        .await
        .map_err(|err| {
            if err.is_timeout() {
                "__TIMEOUT__".to_string()
            } else {
                err.message.clone()
            }
        })?;
    let status = fetched.response.status().as_u16();
    if !(200..300).contains(&status) {
        let remaining = fetched
            .response
            .headers()
            .get("x-ratelimit-remaining")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if (status == 403 || status == 429) && remaining == "0" {
            return Ok(ReleaseFetch {
                error: Some("GitHub API 限流（每小时配额已用尽），请稍后再试".to_string()),
                status: Some(status),
                data: None,
            });
        }
        return Ok(ReleaseFetch {
            error: Some(format!("更新检查失败（HTTP {status}）")),
            status: Some(status),
            data: None,
        });
    }
    let text = match read_response_text_limited(fetched.response, MAX_UPDATE_JSON_BYTES, "更新信息")
        .await
    {
        Ok(text) => text,
        Err(err) => {
            return Ok(ReleaseFetch {
                error: Some(format!("更新信息解析失败: {err}")),
                status: Some(status),
                data: None,
            });
        }
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(value) => Ok(ReleaseFetch {
            error: None,
            status: Some(status),
            data: Some(value),
        }),
        Err(err) => Ok(ReleaseFetch {
            error: Some(format!("更新信息解析失败: {err}")),
            status: Some(status),
            data: None,
        }),
    }
}

/// 检查更新核心（命令与启动自动检查共用）。
pub async fn check_update_inner(app: &AppHandle) -> Value {
    let current = crate::platform::app_version().to_string();
    let http = http_client(app);
    let primary = match fetch_release_json(&http, RELEASES_LATEST_URL, &current).await {
        Ok(fetched) => fetched,
        Err(message) => {
            if message == "__TIMEOUT__" {
                return json!({"error": "更新检查超时，请检查网络后重试", "current": current});
            }
            return json!({"error": format!("更新检查失败: {message}"), "current": current});
        }
    };
    if let Some(error) = primary.error {
        if primary.status == Some(404) {
            return json!({"current": current, "hasUpdate": false});
        }
        return json!({"error": error, "current": current});
    }
    let Some(mut data) = primary.data else {
        return json!({"error": "更新信息格式异常（缺少版本号）", "current": current});
    };
    let mut latest = release_tag_version(&data);
    if latest.is_empty() {
        return json!({"error": "更新信息格式异常（缺少版本号）", "current": current});
    }
    if !is_safe_update_version(&latest) {
        let list_fetch = fetch_release_json(&http, RELEASES_LIST_URL, &current).await;
        let list_fetch = match list_fetch {
            Ok(fetched) => fetched,
            Err(message) => {
                if message == "__TIMEOUT__" {
                    return json!({"error": "更新检查超时，请检查网络后重试", "current": current});
                }
                return json!({"error": format!("更新检查失败: {message}"), "current": current});
            }
        };
        if let Some(error) = list_fetch.error {
            return json!({"error": error, "current": current});
        }
        let list = list_fetch
            .data
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();
        let mut found: Option<(Value, String)> = None;
        for rel in list {
            let tag = release_tag_version(&rel);
            if tag.is_empty() || !is_safe_update_version(&tag) {
                continue;
            }
            found = Some((rel, tag));
            break;
        }
        match found {
            Some((rel, tag)) => {
                data = rel;
                latest = tag;
            }
            None => return json!({"current": current, "hasUpdate": false}),
        }
    }
    let has_update = compare_versions(&latest, &current) > 0;
    let assets = find_update_assets(&data, &latest);
    {
        let state = app.state::<AppState>();
        let mut update = state
            .update
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if update.download_cancel.is_none() {
            update.pending_assets = if has_update { assets } else { None };
            update.pending_latest = Some(latest.clone());
        }
    }
    build_update_check_result(&current, &latest, &data)
}

/// `app:checkUpdate`
#[tauri::command]
pub async fn app_check_update(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "app:checkUpdate",
        payload,
        |_payload, ctx| async move { ApiResult::ok(check_update_inner(&ctx.app).await) },
    )
    .await
}

async fn verify_update_signature(file_path: &str) -> Value {
    let build_thumbprint = option_env!("MODELVAULT_SIGNER_THUMBPRINT").unwrap_or("");
    let env_thumbprint = std::env::var("MODELVAULT_SIGNER_THUMBPRINT").unwrap_or_default();
    let raw_expected = resolve_signer_thumbprint(build_thumbprint, &env_thumbprint);
    if raw_expected.is_empty() {
        return json!({"ok": true, "required": false});
    }
    let expected = modelvault_core::update::normalize_thumbprint(&raw_expected);
    if expected.len() != 40 && expected.len() != 64 {
        return json!({"ok": false, "required": true, "error": "发布者签名指纹配置无效"});
    }
    if !cfg!(windows) {
        return json!({"ok": false, "required": true, "error": "更新包验签仅支持 Windows"});
    }
    if file_path.is_empty() {
        return json!({"ok": false, "required": true, "error": "更新包路径无效"});
    }
    let script = r#"
$ErrorActionPreference = 'Stop'
$sig = Get-AuthenticodeSignature -LiteralPath $env:MODELVAULT_VERIFY_PATH
$cert = $sig.SignerCertificate
$thumb = ''
$subject = ''
if ($cert) {
  $thumb = [string]$cert.Thumbprint
  $subject = [string]$cert.Subject
}
[pscustomobject]@{
  status = [string]$sig.Status
  thumbprint = $thumb
  subject = $subject
} | ConvertTo-Json -Compress
"#;
    let path_owned = file_path.to_string();
    let script_owned = script.to_string();
    let (tx, rx) = std::sync::mpsc::channel::<Option<String>>();
    std::thread::spawn(move || {
        let output = std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                &script_owned,
            ])
            .env("MODELVAULT_VERIFY_PATH", path_owned)
            .output();
        let result = match output {
            Ok(output) if output.status.success() => {
                let text = String::from_utf8_lossy(&output.stdout);
                let cleaned = text.trim_start_matches('\u{feff}').trim().to_string();
                if cleaned.len() <= 256 * 1024 {
                    Some(cleaned)
                } else {
                    None
                }
            }
            _ => None,
        };
        let _ = tx.send(result);
    });
    let info = match rx.recv_timeout(Duration::from_secs(20)) {
        Ok(Some(text)) => serde_json::from_str::<AuthenticodeInfo>(&text).ok(),
        _ => None,
    };
    evaluate_update_signature(info.as_ref(), &expected)
}

/// `app:downloadUpdate`
#[tauri::command]
pub async fn app_download_update(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "app:downloadUpdate",
        payload,
        |_payload, ctx| async move {
            let state = ctx.app.state::<AppState>();
            let (assets, latest) = {
                let mut update = state
                    .update
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if update.download_cancel.is_some() {
                    return ApiResult::err(business_err("更新包正在下载中，请稍候"));
                }
                let Some(assets) = update.pending_assets.clone() else {
                    return ApiResult::err(business_err("没有可用的更新信息，请先检查更新"));
                };
                let Some(latest) = update.pending_latest.clone() else {
                    return ApiResult::err(business_err("没有可用的更新信息，请先检查更新"));
                };
                let cancel = CancelToken::new();
                update.download_cancel = Some(cancel.clone());
                (assets, latest)
            };
            let cancel = {
                let update = state
                    .update
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                update.download_cancel.clone().unwrap()
            };
            let outcome = download_update_inner(&ctx.app, &assets, &latest, &cancel).await;
            {
                let mut update = state
                    .update
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                update.download_cancel = None;
                if let Some((path, checksum)) = outcome.validated.clone() {
                    update.downloaded_file = Some(path);
                    update.downloaded_checksum = checksum;
                }
            }
            match outcome.response {
                Ok(value) => ApiResult::ok(value),
                Err(value) if value.get("canceled").is_some() => ApiResult::ok(value),
                Err(value) => ApiResult::ok(value),
            }
        },
    )
    .await
}

struct DownloadOutcome {
    response: Result<Value, Value>,
    validated: Option<(std::path::PathBuf, String)>,
}

async fn download_update_inner(
    app: &AppHandle,
    assets: &modelvault_core::update::UpdateAssets,
    latest: &str,
    cancel: &CancelToken,
) -> DownloadOutcome {
    if !is_safe_update_version(latest) {
        return DownloadOutcome {
            response: Err(json!({"error": "更新信息格式异常（版本号非法），请前往下载页手动更新"})),
            validated: None,
        };
    }
    let dir = modelvault_core::paths::update_dir();
    let Some(target) = update_target_path(&dir, latest) else {
        return DownloadOutcome {
            response: Err(json!({"error": "更新信息格式异常（版本号非法），请前往下载页手动更新"})),
            validated: None,
        };
    };
    let part_path = std::path::PathBuf::from(format!("{}.download.part", target.to_string_lossy()));
    if let Err(err) = tokio::fs::create_dir_all(io_path(&dir)).await {
        return DownloadOutcome {
            response: Err(json!({"error": format!("创建更新目录失败: {err}")})),
            validated: None,
        };
    }
    let http = http_client(app);

    // 校验和获取
    let expected = {
        let headers = reqwest::header::HeaderMap::from_iter([(
            reqwest::header::USER_AGENT,
            reqwest::header::HeaderValue::from_static("ModelVault"),
        )]);
        let fetched = match http
            .fetch_get_validated(
                &assets.checksum_url,
                &headers,
                &|target: &str| is_allowed_update_url(target),
                "更新下载",
                Duration::from_millis(modelvault_core::net::REQUEST_TIMEOUT_MS),
                Some(cancel),
            )
            .await
        {
            Ok(fetched) => fetched,
            Err(err) => {
                if cancel.is_cancelled() {
                    return DownloadOutcome {
                        response: Err(json!({"canceled": true})),
                        validated: None,
                    };
                }
                if err.is_timeout() {
                    return DownloadOutcome {
                        response: Err(json!({"error": "校验和下载超时，请检查网络后重试"})),
                        validated: None,
                    };
                }
                return DownloadOutcome {
                    response: Err(json!({"error": format!("校验和下载失败: {}", err.message)})),
                    validated: None,
                };
            }
        };
        let status = fetched.response.status().as_u16();
        if !(200..300).contains(&status) {
            return DownloadOutcome {
                response: Err(json!({"error": format!("校验和下载失败（HTTP {status}）")})),
                validated: None,
            };
        }
        let text =
            match read_response_text_limited(fetched.response, MAX_CHECKSUM_BYTES, "校验和文件")
                .await
            {
                Ok(text) => text,
                Err(err) => {
                    if cancel.is_cancelled() {
                        return DownloadOutcome {
                            response: Err(json!({"canceled": true})),
                            validated: None,
                        };
                    }
                    if err.is_timeout() {
                        return DownloadOutcome {
                            response: Err(json!({"error": "校验和下载超时，请检查网络后重试"})),
                            validated: None,
                        };
                    }
                    return DownloadOutcome {
                        response: Err(json!({"error": format!("校验和下载失败: {}", err.message)})),
                        validated: None,
                    };
                }
            };
        let hash = parse_checksum_hash(&text);
        if hash.is_empty() {
            return DownloadOutcome {
                response: Err(json!({"error": "校验和文件格式异常"})),
                validated: None,
            };
        }
        hash
    };

    // 本地完整包复用
    if tokio::fs::metadata(io_path(&target))
        .await
        .map(|m| m.is_file())
        .unwrap_or(false)
    {
        if let Ok(actual) = sha256_file_hex(&target).await {
            if actual == expected {
                let signature = verify_update_signature(&target.to_string_lossy()).await;
                if signature.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                    return DownloadOutcome {
                        response: Ok(json!({
                            "path": target.to_string_lossy(),
                            "size": assets.size,
                            "reused": true,
                        })),
                        validated: Some((target.clone(), expected)),
                    };
                }
                let _ = tokio::fs::remove_file(io_path(&target)).await;
            }
        }
    }

    // 断点续传探测
    let mut resume_from: u64 = 0;
    if let Ok(stat) = tokio::fs::metadata(io_path(&part_path)).await {
        if stat.is_file() && stat.len() > 0 && (assets.size == 0 || stat.len() < assets.size) {
            resume_from = stat.len();
        } else {
            let _ = tokio::fs::remove_file(io_path(&part_path)).await;
        }
    }

    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    let mut received: u64 = 0;
    if resume_from > 0 {
        match tokio::fs::read(io_path(&part_path)).await {
            Ok(existing) => {
                hasher.update(&existing);
                received = existing.len() as u64;
            }
            Err(_) => {
                resume_from = 0;
                let _ = tokio::fs::remove_file(io_path(&part_path)).await;
            }
        }
    }

    let mut headers = reqwest::header::HeaderMap::from_iter([(
        reqwest::header::USER_AGENT,
        reqwest::header::HeaderValue::from_static("ModelVault"),
    )]);
    if resume_from > 0 {
        if let Ok(value) = reqwest::header::HeaderValue::from_str(&format!("bytes={resume_from}-"))
        {
            headers.insert(reqwest::header::RANGE, value);
        }
    }
    let fetched = match http
        .fetch_get_validated(
            &assets.download_url,
            &headers,
            &is_allowed_update_url,
            "更新下载",
            Duration::from_millis(modelvault_core::net::REQUEST_TIMEOUT_MS),
            Some(cancel),
        )
        .await
    {
        Ok(fetched) => fetched,
        Err(err) => {
            if cancel.is_cancelled() {
                return DownloadOutcome {
                    response: Err(json!({"canceled": true})),
                    validated: None,
                };
            }
            if err.is_timeout() {
                return DownloadOutcome {
                    response: Err(json!({"error": "更新包下载失败: 请求超时"})),
                    validated: None,
                };
            }
            return DownloadOutcome {
                response: Err(json!({"error": format!("更新包下载失败: {}", err.message)})),
                validated: None,
            };
        }
    };
    let status = fetched.response.status().as_u16();
    if resume_from > 0 && status == 416 {
        let _ = tokio::fs::remove_file(io_path(&part_path)).await;
        return DownloadOutcome {
            response: Err(json!({"error": "断点续传位置无效，临时文件已清理，请重试下载"})),
            validated: None,
        };
    }
    let mut response = fetched.response;
    if resume_from > 0 && status != 206 {
        println!("[ModelVault] 更新服务端不支持断点续传，改为从头下载");
        resume_from = 0;
        received = 0;
        hasher = Sha256::new();
    }
    if !(200..300).contains(&status) {
        return DownloadOutcome {
            response: Err(json!({"error": format!("更新包下载失败（HTTP {status}）")})),
            validated: None,
        };
    }
    let declared = response.content_length().unwrap_or(0);
    let total = if status == 206 {
        if assets.size > 0 {
            assets.size
        } else {
            resume_from + declared
        }
    } else if declared > 0 {
        declared
    } else {
        assets.size
    };
    if declared > MAX_UPDATE_BYTES || total > MAX_UPDATE_BYTES {
        let _ = tokio::fs::remove_file(io_path(&part_path)).await;
        return DownloadOutcome {
            response: Err(json!({"error": "更新包体积异常（超过 600MB），已中止下载"})),
            validated: None,
        };
    }

    let mut file = match tokio::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .append(resume_from > 0)
        .truncate(resume_from == 0)
        .open(io_path(&part_path))
        .await
    {
        Ok(file) => file,
        Err(err) => {
            return DownloadOutcome {
                response: Err(json!({"error": format!("更新包下载失败: {err}")})),
                validated: None,
            };
        }
    };
    use tokio::io::AsyncWriteExt;
    let mut last_sent = Instant::now() - Duration::from_millis(PROGRESS_INTERVAL_MS + 1);
    let emit_progress = |received: u64, total: u64, app: &AppHandle| {
        let _ = events::emit_to_main(
            app,
            "app:updateProgress",
            json!({"received": received, "total": total}),
        );
    };
    let idle = Duration::from_millis(DOWNLOAD_IDLE_TIMEOUT_MS);
    loop {
        if cancel.is_cancelled() {
            let _ = file.flush().await;
            return DownloadOutcome {
                response: Err(json!({"canceled": true})),
                validated: None,
            };
        }
        let chunk_future = response.chunk();
        let next = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = file.flush().await;
                return DownloadOutcome { response: Err(json!({"canceled": true})), validated: None };
            }
            result = tokio::time::timeout(idle, chunk_future) => result,
        };
        let chunk = match next {
            Ok(Ok(Some(chunk))) => chunk,
            Ok(Ok(None)) => break,
            Ok(Err(err)) => {
                let _ = file.flush().await;
                return DownloadOutcome {
                    response: Err(json!({"error": format!("更新包下载失败: {err}")})),
                    validated: None,
                };
            }
            Err(_) => {
                let _ = file.flush().await;
                return DownloadOutcome {
                    response: Err(json!({
                        "error": format!(
                            "更新包下载停滞超过 {}s 无数据，已中止（已下载部分保留，可续传）",
                            DOWNLOAD_IDLE_TIMEOUT_MS / 1000
                        )
                    })),
                    validated: None,
                };
            }
        };
        received += chunk.len() as u64;
        if received > MAX_UPDATE_BYTES {
            drop(file);
            let _ = tokio::fs::remove_file(io_path(&part_path)).await;
            return DownloadOutcome {
                response: Err(json!({"error": "更新包体积异常，已中止下载"})),
                validated: None,
            };
        }
        hasher.update(&chunk);
        if let Err(err) = file.write_all(&chunk).await {
            return DownloadOutcome {
                response: Err(json!({"error": format!("更新包下载失败: {err}")})),
                validated: None,
            };
        }
        if last_sent.elapsed() >= Duration::from_millis(PROGRESS_INTERVAL_MS) {
            last_sent = Instant::now();
            emit_progress(received, total, app);
        }
    }
    let _ = file.flush().await;
    drop(file);
    emit_progress(received, total, app);

    let digest = hasher.finalize();
    let mut actual = String::with_capacity(64);
    for byte in digest {
        actual.push_str(&format!("{byte:02x}"));
    }
    if actual != expected {
        let _ = tokio::fs::remove_file(io_path(&part_path)).await;
        return DownloadOutcome {
            response: Err(json!({"error": "校验和不匹配，下载可能损坏或被篡改，已放弃本次下载"})),
            validated: None,
        };
    }
    let signature = verify_update_signature(&part_path.to_string_lossy()).await;
    if signature.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        let _ = tokio::fs::remove_file(io_path(&part_path)).await;
        let error = signature
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("更新包验签失败")
            .to_string();
        return DownloadOutcome {
            response: Err(json!({"error": error})),
            validated: None,
        };
    }
    if let Err(err) = modelvault_core::fs::rename_replacing_async(&part_path, &target).await {
        return DownloadOutcome {
            response: Err(json!({"error": format!("更新包准备失败: {err}")})),
            validated: None,
        };
    }
    println!(
        "[ModelVault] 更新包下载完成并通过校验: {}（{received} 字节）",
        target.display()
    );
    DownloadOutcome {
        response: Ok(json!({"path": target.to_string_lossy(), "size": received})),
        validated: Some((target, expected)),
    }
}

/// `app:cancelUpdateDownload`
#[tauri::command]
pub async fn app_cancel_update_download(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "app:cancelUpdateDownload",
        payload,
        |_payload, ctx| async move {
            let state = ctx.app.state::<AppState>();
            let update = state
                .update
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(token) = &update.download_cancel {
                token.cancel();
            }
            ApiResult::ok(json!({"ok": true}))
        },
    )
    .await
}

/// `app:installUpdate`
#[tauri::command]
pub async fn app_install_update(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "app:installUpdate",
        payload,
        |_payload, ctx| async move {
            let state = ctx.app.state::<AppState>();
            let (downloaded_file, expected_checksum) = {
                let update = state
                    .update
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                (
                    update.downloaded_file.clone(),
                    update.downloaded_checksum.clone(),
                )
            };
            let Some(path) = downloaded_file else {
                return ApiResult::err(business_err("尚未下载更新包，请先下载更新"));
            };
            let update_dir = modelvault_core::paths::update_dir();
            if !is_installable_update_path(&update_dir, &path) {
                println!(
                    "[ModelVault] 拒绝启动更新目录之外的更新包: {}",
                    path.display()
                );
                return ApiResult::err(business_err("更新包路径异常，请重新下载更新"));
            }
            let is_file = tokio::fs::metadata(io_path(&path))
                .await
                .map(|m| m.is_file())
                .unwrap_or(false);
            if !is_file {
                return ApiResult::err(business_err("更新包不存在，请重新下载更新"));
            }
            if expected_checksum.is_empty() {
                return ApiResult::err(business_err("更新包缺少完整性基准，请重新下载更新"));
            }
            let actual = match sha256_file_hex(&path).await {
                Ok(hash) => hash,
                Err(_) => {
                    return ApiResult::err(business_err("更新包无法读取，请重新下载更新"));
                }
            };
            if actual != expected_checksum {
                let _ = tokio::fs::remove_file(io_path(&path)).await;
                {
                    let mut update = state
                        .update
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    update.downloaded_file = None;
                    update.downloaded_checksum.clear();
                }
                return ApiResult::err(business_err(
                    "更新包与下载时的校验和不一致（可能已被替换），已拒绝安装并清理，请重新下载更新",
                ));
            }
            let signature = verify_update_signature(&path.to_string_lossy()).await;
            if signature.get("ok").and_then(|v| v.as_bool()) != Some(true) {
                let error = signature
                    .get("error")
                    .and_then(|v| v.as_str())
                    .unwrap_or("更新包验签失败")
                    .to_string();
                return ApiResult::err(business_err(error));
            }
            // 拉起新实例（携带 --wait-for-pid 等待旧实例释放单实例锁）
            let mut command = std::process::Command::new(&path);
            command
                .arg(format!("--wait-for-pid={}", std::process::id()))
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
                command.creation_flags(0x0000_0008 | 0x0000_0200);
            }
            match command.spawn() {
                Ok(child) => {
                    println!(
                        "[ModelVault] 已拉起更新程序（等待当前实例退出）: {} (pid {})",
                        path.display(),
                        child.id()
                    );
                    let app_handle = ctx.app.clone();
                    tauri::async_runtime::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(500)).await;
                        app_handle.exit(0);
                    });
                    ApiResult::ok(json!({"ok": true}))
                }
                Err(err) => {
                    println!("[ModelVault] 更新程序启动失败（旧实例保持运行）: {err}");
                    ApiResult::err(business_err(format!("启动更新程序失败: {err}")))
                }
            }
        },
    )
    .await
}

/// 启动静默自动检查（延迟执行；仅在有更新时经事件通知）。
pub fn schedule_startup_update_check(app: AppHandle) {
    if crate::platform::is_dev() || std::env::var("MODELVAULT_SMOKE").ok().as_deref() == Some("1") {
        return;
    }
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(
            modelvault_core::update::STARTUP_CHECK_DELAY_MS,
        ))
        .await;
        let settings = crate::business::load_settings()
            .await
            .unwrap_or_else(|_| json!({}));
        if settings.get("autoCheckUpdate").and_then(|v| v.as_bool()) != Some(true) {
            return;
        }
        let result = check_update_inner(&app).await;
        if let Some(payload) = build_startup_update_payload(&result) {
            let _ = events::emit_to_main(&app, "app:updateAvailable", payload);
        }
    });
}

/// 组装启动静默检查推送载荷（仅「无错误且有更新」时返回）：
/// 渲染层 `applyUpdateAvailable` 要求 `hasUpdate === true`，因此必须显式携带。
fn build_startup_update_payload(result: &serde_json::Value) -> Option<serde_json::Value> {
    if result.get("error").is_some()
        || result.get("hasUpdate").and_then(|v| v.as_bool()) != Some(true)
    {
        return None;
    }
    Some(json!({
        "hasUpdate": true,
        "current": result.get("current").cloned().unwrap_or(json!("")),
        "latest": result.get("latest").cloned().unwrap_or(json!("")),
        "releaseUrl": result.get("releaseUrl").cloned().unwrap_or(json!("")),
        "releaseNotes": result.get("releaseNotes").cloned().unwrap_or(json!("")),
        "canDownload": result.get("canDownload").and_then(|v| v.as_bool()) == Some(true),
        "downloadSize": result.get("downloadSize").cloned().unwrap_or(json!(0)),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_update_payload_requires_update_and_no_error() {
        assert!(build_startup_update_payload(&json!({"error": "网络失败"})).is_none());
        assert!(build_startup_update_payload(&json!({"hasUpdate": false})).is_none());
        assert!(build_startup_update_payload(&json!({})).is_none());
    }

    #[test]
    fn startup_update_payload_carries_has_update_and_defaults() {
        let payload = build_startup_update_payload(&json!({
            "current": "0.9.0",
            "latest": "1.0.0",
            "releaseUrl": "https://example.invalid/r",
            "releaseNotes": "notes",
            "hasUpdate": true
        }))
        .expect("payload");
        assert_eq!(payload["hasUpdate"], json!(true));
        assert_eq!(payload["current"], json!("0.9.0"));
        assert_eq!(payload["latest"], json!("1.0.0"));
        assert_eq!(payload["canDownload"], json!(false));
        assert_eq!(payload["downloadSize"], json!(0));
    }
}
