//! 启动冒烟检查（仅 `MODELVAULT_SMOKE=1` 时启用，不影响正常启动）：
//!
//! - 窗口页面加载完成后向渲染层注入检查脚本：验证 `window.api` 兼容层、
//!   首屏挂载、核心 IPC 往返（appInfo / ping / loadStore / getDetail /
//!   settings:update / fs 服务）、自定义 `mvimg` 图片协议与旧版用户数据识别；
//! - 渲染层通过 `internal_smoke_report` 回传结果，Rust 侧合并环境检查
//!   （数据目录、发布模式、窗口可见性、日志与配置文件落盘、旧数据迁移结果）
//!   写入 `MODELVAULT_SMOKE_RESULT`（JSON）后退出；
//! - 超时（90s）视为失败并写出诊断结果，供 CI/发布门禁直接判定。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use crate::logger;
use crate::platform;

const SMOKE_TIMEOUT_MS: u64 = 90_000;

static STARTED: AtomicBool = AtomicBool::new(false);
static REPORTED: AtomicBool = AtomicBool::new(false);

pub fn is_enabled() -> bool {
    std::env::var("MODELVAULT_SMOKE").ok().as_deref() == Some("1")
}

fn result_path() -> Option<PathBuf> {
    std::env::var("MODELVAULT_SMOKE_RESULT")
        .ok()
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn legacy_mode() -> bool {
    std::env::var("MODELVAULT_SMOKE_LEGACY").ok().as_deref() == Some("1")
}

fn expected_root() -> String {
    std::env::var("MODELVAULT_SMOKE_EXPECT_ROOT").unwrap_or_default()
}

fn expected_theme() -> String {
    std::env::var("MODELVAULT_SMOKE_EXPECT_THEME").unwrap_or_else(|_| "light".to_string())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 启动冒烟超时守护（`setup` 阶段调用：即使页面从未加载也能失败退出）。
pub fn schedule_timeout(app: &AppHandle) {
    if !is_enabled() {
        return;
    }
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(SMOKE_TIMEOUT_MS)).await;
        if !REPORTED.swap(true, Ordering::SeqCst) {
            let error = format!("冒烟检查超时（{SMOKE_TIMEOUT_MS}ms）未收到渲染层结果");
            logger::error(&error);
            write_result(&json!({
                "ok": false,
                "mode": mode_name(),
                "appVersion": platform::app_version(),
                "isDev": platform::is_dev(),
                "userDataDir": modelvault_core::paths::user_data_dir().to_string_lossy(),
                "checks": [],
                "error": error,
                "timestampMs": now_ms(),
            }));
            handle.exit(2);
        }
    });
}

/// 页面加载完成回调（由 `window::on_setup` 注册）。
pub fn on_page_loaded(app: &AppHandle) {
    if !is_enabled() || STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        // 给渲染层首帧与异步事件监听留出稳定窗口
        tokio::time::sleep(Duration::from_millis(800)).await;
        if REPORTED.load(Ordering::SeqCst) {
            return;
        }
        let Some(window) = handle.get_webview_window("main") else {
            finish(&handle, Vec::new(), Some("主窗口不存在".to_string()));
            return;
        };
        let script = build_script();
        if let Err(err) = window.eval(&script) {
            finish(
                &handle,
                Vec::new(),
                Some(format!("注入冒烟脚本失败: {err}")),
            );
        }
    });
}

fn mode_name() -> &'static str {
    if legacy_mode() {
        "legacy"
    } else {
        "fresh"
    }
}

fn eval_js_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

fn build_script() -> String {
    let version = eval_js_string(platform::app_version());
    let legacy = if legacy_mode() { "true" } else { "false" };
    let expected_root = eval_js_string(&expected_root());
    let expected_theme = eval_js_string(&expected_theme());
    SCRIPT
        .replace("__EXPECTED_VERSION__", &version)
        .replace("__EXPECT_LEGACY__", legacy)
        .replace("__EXPECTED_ROOT__", &expected_root)
        .replace("__EXPECTED_THEME__", &expected_theme)
}

const SCRIPT: &str = r#"
(async () => {
  const EXPECTED_VERSION = __EXPECTED_VERSION__;
  const EXPECT_LEGACY = __EXPECT_LEGACY__;
  const EXPECTED_ROOT = __EXPECTED_ROOT__;
  const EXPECTED_THEME = __EXPECTED_THEME__;
  const checks = [];
  const add = (name, ok, detail) => {
    checks.push({
      name,
      ok: !!ok,
      detail: detail === undefined || detail === null ? '' : String(detail).slice(0, 400),
    });
  };
  const report = async (extra) => {
    const payload = {
      checks,
      ...(extra || {}),
    };
    try {
      await window.__TAURI_INTERNALS__.invoke('internal_smoke_report', { payload });
    } catch (err) {
      try {
        document.title = 'SMOKE_REPORT_FAILED';
      } catch (_) {
        /* ignore */
      }
    }
  };
  try {
    const started = Date.now();
    while (
      (!window.__MV_TAURI__ ||
        !window.api ||
        !document.querySelector('#app') ||
        document.querySelector('#app').children.length === 0) &&
      Date.now() - started < 25000
    ) {
      await new Promise((resolve) => setTimeout(resolve, 100));
    }
    const appEl = document.querySelector('#app');
    add(
      'renderer_compat_api',
      !!(window.__MV_TAURI__ && window.api),
      'window.api 由 Tauri 兼容层注入',
    );
    add(
      'ui_mounted',
      !!(appEl && appEl.children.length > 0),
      appEl ? 'children=' + appEl.children.length : '缺少 #app',
    );
    const uiText = (document.body && document.body.innerText ? document.body.innerText : '')
      .trim();
    add(
      'ui_rendered_text',
      uiText.length > 0,
      uiText.slice(0, 120).replace(/\s+/g, ' '),
    );

    const info = await window.api.app.getInfo();
    add(
      'app_get_info',
      !!info &&
        !info.error &&
        info.name === 'ModelVault' &&
        info.version === EXPECTED_VERSION &&
        info.tauri === EXPECTED_VERSION,
      JSON.stringify(info),
    );

    const ping = await window.__MV_TAURI__.ping();
    add(
      'ipc_ping',
      !!ping && ping.pong === true && ping.version === EXPECTED_VERSION,
      JSON.stringify(ping),
    );

    const rt = await window.__MV_TAURI__.runtimeInfo();
    add(
      'runtime_release_mode',
      !!rt && rt.isDev === false && rt.buildMode === 'release',
      JSON.stringify(rt),
    );

    if (rt && rt.userDataDir) {
      const stat = await window.api.fs.stat(rt.userDataDir);
      add(
        'fs_service_stat',
        !!stat && !stat.error && stat.isDir === true,
        JSON.stringify(stat),
      );
      if (!EXPECT_LEGACY) {
        const write = await window.api.fs.writeText(
          rt.userDataDir + '\\smoke-write.txt',
          'ok',
        );
        add(
          'fs_service_write',
          !!write && !write.error,
          JSON.stringify(write),
        );
      }
    }

    const store = await window.api.models.loadStore();
    add(
      'load_store_ipc',
      !!store && !store.error && !!store.settings,
      store && store.error ? store.error : 'ok',
    );

    if (EXPECT_LEGACY) {
      const settings = (store && store.settings) || {};
      add(
        'legacy_settings_theme',
        settings.theme === EXPECTED_THEME,
        'theme=' + settings.theme,
      );
      add(
        'legacy_settings_folder',
        (settings.modelsFolder || '').toLowerCase() === EXPECTED_ROOT.toLowerCase(),
        'modelsFolder=' + settings.modelsFolder,
      );
      const cached = (store && store.cachedIndex) || null;
      const models = (cached && cached.models) || [];
      const model = models[0];
      add(
        'legacy_index_loaded',
        models.length === 1 &&
          !!model &&
          model.alias === 'Legacy Hero' &&
          model.favorite === true &&
          Array.isArray(model.tags) &&
          model.tags.indexOf('legacy') >= 0,
        JSON.stringify(model || null),
      );
      if (model) {
        const detail = await window.api.models.getDetail(model.id);
        add(
          'legacy_detail_meta',
          !!detail &&
            !detail.error &&
            !!detail.model &&
            detail.model.alias === 'Legacy Hero' &&
            detail.model.rating === 5,
          JSON.stringify(detail).slice(0, 380),
        );
        if (model.coverUrl) {
          const loaded = await new Promise((resolve) => {
            const img = new Image();
            const timer = setTimeout(() => resolve(false), 6000);
            img.onload = () => {
              clearTimeout(timer);
              resolve(true);
            };
            img.onerror = () => {
              clearTimeout(timer);
              resolve(false);
            };
            img.src = model.coverUrl;
          });
          add('mvimg_protocol_image', loaded, model.coverUrl);
        } else {
          add('mvimg_protocol_image', false, '旧版索引缺少 coverUrl');
        }
      }
    } else {
      const initial = (store && store.settings) || {};
      add(
        'fresh_default_settings',
        initial.modelsFolder === '' && initial.theme === 'system',
        JSON.stringify({ modelsFolder: initial.modelsFolder, theme: initial.theme }),
      );
      const updated = await window.api.settings.update({ theme: 'dark' });
      add(
        'settings_update_ipc',
        !!updated &&
          !updated.error &&
          !!updated.settings &&
          updated.settings.theme === 'dark',
        JSON.stringify(updated && updated.settings ? { theme: updated.settings.theme } : updated),
      );
    }

    await report({});
  } catch (err) {
    const message = err && err.message ? err.message : String(err);
    add('renderer_script_exception', false, message);
    await report({ error: message });
  }
})();
"#;

fn read_json(path: &Path) -> Option<Value> {
    let bytes = std::fs::read(modelvault_core::paths::io_path(path)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn has_nonempty_log(dir: &Path) -> bool {
    let Ok(reader) = std::fs::read_dir(modelvault_core::paths::io_path(dir)) else {
        return false;
    };
    for entry in reader.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("modelvault-") && name.ends_with(".log") {
            if let Ok(meta) = entry.metadata() {
                if meta.len() > 0 {
                    return true;
                }
            }
        }
    }
    false
}

fn rust_checks(app: &AppHandle) -> Vec<Value> {
    let mut checks: Vec<Value> = Vec::new();
    let mut add = |name: &str, ok: bool, detail: String| {
        checks.push(json!({"name": name, "ok": ok, "detail": detail}));
    };

    let user_data = modelvault_core::paths::user_data_dir();
    let apdata_expected = std::env::var("APPDATA")
        .ok()
        .filter(|v| !v.is_empty())
        .map(|base| PathBuf::from(base).join("modelvault"));
    let user_data_ok = match apdata_expected {
        Some(expected) => {
            modelvault_core::paths::path_key(&user_data)
                == modelvault_core::paths::path_key(&expected)
        }
        None => !user_data.to_string_lossy().is_empty(),
    } && !user_data
        .to_string_lossy()
        .to_ascii_lowercase()
        .contains("com.modelvault.app");
    add(
        "user_data_dir_compatible",
        user_data_ok,
        user_data.to_string_lossy().into_owned(),
    );

    add(
        "release_build_mode",
        !platform::is_dev(),
        format!("isDev={}", platform::is_dev()),
    );

    let (window_visible, window_title) = match app.get_webview_window("main") {
        Some(window) => {
            let visible = window.is_visible().unwrap_or(false);
            let title = window.title().unwrap_or_default();
            (visible, title)
        }
        None => (false, String::new()),
    };
    add(
        "main_window_visible",
        window_visible,
        format!("title={window_title}"),
    );

    let log_dir_path = modelvault_core::paths::log_dir();
    add(
        "log_file_written",
        has_nonempty_log(&log_dir_path),
        log_dir_path.to_string_lossy().into_owned(),
    );

    if legacy_mode() {
        let root = PathBuf::from(expected_root());
        let theme_expected = expected_theme();
        let lib_settings = root.join(".modelvault").join("settings.json");
        let lib_json = read_json(&lib_settings);
        let lib_ok = lib_json
            .as_ref()
            .map(|value| {
                value.get("theme").and_then(|v| v.as_str()) == Some(theme_expected.as_str())
                    && value.get("cardSize").and_then(|v| v.as_str()) == Some("large")
            })
            .unwrap_or(false);
        add(
            "legacy_library_settings_migrated",
            lib_ok,
            lib_settings.to_string_lossy().into_owned(),
        );

        let bootstrap = read_json(&modelvault_core::paths::settings_file());
        let bootstrap_ok = bootstrap
            .as_ref()
            .map(|value| {
                value
                    .get("modelsFolder")
                    .and_then(|v| v.as_str())
                    .map(|folder| folder.eq_ignore_ascii_case(&root.to_string_lossy()))
                    .unwrap_or(false)
                    && value.get("theme").is_none()
            })
            .unwrap_or(false);
        add(
            "legacy_bootstrap_settings_slimmed",
            bootstrap_ok,
            modelvault_core::paths::settings_file()
                .to_string_lossy()
                .into_owned(),
        );

        let store_path = root.join(".modelvault").join("store.json");
        let store_bytes = std::fs::read(modelvault_core::paths::io_path(&store_path))
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default();
        add(
            "legacy_meta_store_preserved",
            store_bytes.contains("Legacy Hero"),
            store_path.to_string_lossy().into_owned(),
        );
    } else {
        let settings_path = modelvault_core::paths::settings_file();
        let settings_json = read_json(&settings_path);
        let settings_ok = settings_json
            .as_ref()
            .map(|value| value.get("modelsFolder").is_some())
            .unwrap_or(false);
        add(
            "fresh_settings_file_created",
            settings_ok,
            settings_path.to_string_lossy().into_owned(),
        );
        let write_path = user_data.join("smoke-write.txt");
        let write_ok = std::fs::read_to_string(modelvault_core::paths::io_path(&write_path))
            .map(|text| text == "ok")
            .unwrap_or(false);
        add(
            "fresh_fs_write_persisted",
            write_ok,
            write_path.to_string_lossy().into_owned(),
        );
    }

    checks
}

/// 渲染层回传结果（`internal_smoke_report` 命令入口）。
pub fn handle_report(app: &AppHandle, payload: Value) {
    if !is_enabled() || REPORTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let mut checks: Vec<Value> = payload
        .get("checks")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    checks.extend(rust_checks(app));
    let script_error = payload
        .get("error")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    finish(app, checks, script_error);
}

fn finish(app: &AppHandle, mut checks: Vec<Value>, error: Option<String>) {
    if checks.is_empty() {
        checks.extend(rust_checks(app));
    }
    let all_ok = error.is_none()
        && !checks.is_empty()
        && checks
            .iter()
            .all(|item| item.get("ok").and_then(|v| v.as_bool()) == Some(true));
    let window_title = app
        .get_webview_window("main")
        .and_then(|w| w.title().ok())
        .unwrap_or_default();
    let result = json!({
        "ok": all_ok,
        "mode": mode_name(),
        "appVersion": platform::app_version(),
        "isDev": platform::is_dev(),
        "userDataDir": modelvault_core::paths::user_data_dir().to_string_lossy(),
        "windowTitle": window_title,
        "checks": checks,
        "error": error,
        "timestampMs": now_ms(),
    });
    write_result(&result);
    for check in result["checks"].as_array().cloned().unwrap_or_default() {
        logger::info(format!(
            "[smoke] {} {}: {}",
            if check["ok"].as_bool() == Some(true) {
                "PASS"
            } else {
                "FAIL"
            },
            check["name"].as_str().unwrap_or(""),
            check["detail"].as_str().unwrap_or("")
        ));
    }
    logger::info(format!(
        "[smoke] 完成 mode={} ok={}",
        mode_name(),
        if all_ok { "true" } else { "false" }
    ));
    app.exit(if all_ok { 0 } else { 1 });
}

fn write_result(result: &Value) {
    let Some(path) = result_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let text = serde_json::to_vec_pretty(result).unwrap_or_else(|_| b"{}".to_vec());
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&path, text);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_placeholders_are_replaced_with_valid_values() {
        let script = build_script();
        assert!(!script.contains("__EXPECTED_VERSION__"));
        assert!(!script.contains("__EXPECT_LEGACY__"));
        assert!(!script.contains("__EXPECTED_ROOT__"));
        assert!(!script.contains("__EXPECTED_THEME__"));
        assert!(script.contains("internal_smoke_report"));
    }

    #[test]
    fn js_string_escaper_handles_windows_paths() {
        assert_eq!(eval_js_string(r"C:\Models\库"), "\"C:\\\\Models\\\\库\"");
    }
}
