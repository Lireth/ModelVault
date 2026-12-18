//! Tauri 自定义 URI Scheme：`mvimg`（本地受控图片）与 `civimg`（Civitai 远程代理）。
//!
//! Windows/WebView2 上 Tauri 将自定义协议映射为
//! `http://<scheme>.localhost/<path>`（其余平台为 `<scheme>://localhost/<path>`），
//! 核心解析器同时兼容两种形态；不暴露 Tauri asset/fs 协议，不授予任何
//! 文件系统或 http 插件权限，路径安全由 core `MvimgService` 独立校验。

use tauri::Manager;

use crate::media::{conditional_headers_from_request, to_http_response, MediaRuntime};

fn forbidden_response() -> tauri::http::Response<Vec<u8>> {
    to_http_response(modelvault_core::media::MediaResponse::forbidden())
}

/// 注册 mvimg / civimg 异步协议处理器。
pub fn register(builder: tauri::Builder<tauri::Wry>) -> tauri::Builder<tauri::Wry> {
    builder
        .register_asynchronous_uri_scheme_protocol("mvimg", |ctx, request, responder| {
            // 仅主窗口可请求本地受控图片（纵深防御）
            if ctx.webview_label() != "main" {
                responder.respond(forbidden_response());
                return;
            }
            let app = ctx.app_handle().clone();
            let url = request.uri().to_string();
            let headers = conditional_headers_from_request(&request);
            tauri::async_runtime::spawn(async move {
                let runtime = app.state::<MediaRuntime>();
                let root = runtime.current_root();
                let response = runtime
                    .mvimg
                    .handle_request(&url, &headers, root.as_deref())
                    .await;
                responder.respond(to_http_response(response));
            });
        })
        .register_asynchronous_uri_scheme_protocol("civimg", |ctx, request, responder| {
            if ctx.webview_label() != "main" {
                responder.respond(forbidden_response());
                return;
            }
            let app = ctx.app_handle().clone();
            let url = request.uri().to_string();
            let headers = conditional_headers_from_request(&request);
            tauri::async_runtime::spawn(async move {
                let runtime = app.state::<MediaRuntime>();
                let root = runtime.current_root();
                let enabled = runtime.civitai_enabled();
                let response = runtime
                    .civimg
                    .handle_request(&url, &headers, enabled, root.as_deref())
                    .await;
                responder.respond(to_http_response(response));
            });
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forbidden_response_is_403_without_body_leak() {
        let response = forbidden_response();
        assert_eq!(response.status().as_u16(), 403);
        assert_eq!(response.body(), &"Forbidden".as_bytes().to_vec());
    }
}
