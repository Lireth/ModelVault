//! 网络层本地 HTTP 集成测试（不触真实外网）：
//! 重定向逐跳白名单、响应体上限/空闲超时、请求头超时与取消、Cookie 共享、
//! 手动代理、Civitai API 退避重试/响应处理与图片下载。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use modelvault_core::net::civitai::throttle::CivitaiThrottle;
use modelvault_core::net::civitai::{
    download_civitai_image_with_allowed, fetch_civitai_video_with_allowed, fetch_model_type_with,
    fetch_version_by_hash_with, is_allowed_civitai_image_url,
};
use modelvault_core::net::client::{HttpClient, MAX_REDIRECTS};
use modelvault_core::net::error::NetErrorKind;
use modelvault_core::net::limit::read_response_bytes_limited;
use modelvault_core::net::proxy::{ProxyConfig, ProxyMode};
use modelvault_core::net::CancelToken;
use reqwest::header::HeaderMap;

#[derive(Clone)]
struct MockResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    delay_ms: u64,
    /// 若设置：先发响应头，再按给定延迟逐段发送 body（测试空闲超时）。
    chunks: Option<Vec<(u64, Vec<u8>)>>,
    omit_content_length: bool,
    close_without_response: bool,
}

impl MockResponse {
    fn new(status: u16, body: &str) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.as_bytes().to_vec(),
            delay_ms: 0,
            chunks: None,
            omit_content_length: false,
            close_without_response: false,
        }
    }

    fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    fn delay(mut self, ms: u64) -> Self {
        self.delay_ms = ms;
        self
    }

    fn bytes(mut self, body: &[u8]) -> Self {
        self.body = body.to_vec();
        self
    }

    fn chunks(mut self, chunks: Vec<(u64, Vec<u8>)>) -> Self {
        self.chunks = Some(chunks);
        self
    }
}

#[derive(Debug, Clone)]
struct RecordedRequest {
    path: String,
    headers: Vec<(String, String)>,
}

impl RecordedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

struct MockServer {
    addr: String,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn read_request(stream: &mut TcpStream) -> Option<RecordedRequest> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
        if buffer.len() > 64 * 1024 {
            return None;
        }
    }
    let text = String::from_utf8_lossy(&buffer);
    let mut lines = text.split("\r\n");
    let request_line = lines.next()?;
    let path = request_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("")
        .to_string();
    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }
    Some(RecordedRequest { path, headers })
}

async fn spawn_server(responses: Vec<MockResponse>) -> MockServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().unwrap();
    let addr_text = format!("127.0.0.1:{}", addr.port());
    let queue = Arc::new(Mutex::new(VecDeque::from(responses)));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let requests_clone = requests.clone();
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let queue = queue.clone();
            let requests = requests_clone.clone();
            tokio::spawn(async move {
                let Some(request) = read_request(&mut stream).await else {
                    return;
                };
                requests.lock().unwrap().push(request);
                let response = queue
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| MockResponse::new(500, "script exhausted"));
                if response.delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(response.delay_ms)).await;
                }
                if response.close_without_response {
                    return;
                }
                let mut head = format!(
                    "HTTP/1.1 {} {}\r\nConnection: close\r\n",
                    response.status,
                    if response.status == 200 {
                        "OK"
                    } else {
                        "Status"
                    }
                );
                let mut has_content_length = false;
                for (name, value) in &response.headers {
                    if name.eq_ignore_ascii_case("content-length") {
                        has_content_length = true;
                    }
                    head.push_str(&format!("{name}: {value}\r\n"));
                }
                if !has_content_length && !response.omit_content_length {
                    let length = match &response.chunks {
                        Some(chunks) => chunks.iter().map(|(_, c)| c.len()).sum::<usize>(),
                        None => response.body.len(),
                    };
                    head.push_str(&format!("Content-Length: {length}\r\n"));
                }
                head.push_str("\r\n");
                if stream.write_all(head.as_bytes()).await.is_err() {
                    return;
                }
                let _ = stream.flush().await;
                match response.chunks {
                    Some(chunks) => {
                        for (delay_ms, bytes) in chunks {
                            if delay_ms > 0 {
                                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                            }
                            if stream.write_all(&bytes).await.is_err() {
                                return;
                            }
                            let _ = stream.flush().await;
                        }
                    }
                    None => {
                        let _ = stream.write_all(&response.body).await;
                        let _ = stream.flush().await;
                    }
                }
                let _ = stream.shutdown().await;
            });
        }
    });
    MockServer {
        addr: addr_text,
        requests,
        handle,
    }
}

fn allow_prefix(prefix: String) -> impl Fn(&str) -> bool + Sync {
    move |url: &str| url.starts_with(&prefix)
}

fn no_redirect_headers() -> HeaderMap {
    HeaderMap::new()
}

#[tokio::test]
async fn validated_redirects_follow_relative_and_reject_outside_or_too_many() {
    let server = spawn_server(vec![
        MockResponse::new(302, "").header("Location", "/next"),
        MockResponse::new(200, "ok"),
    ])
    .await;
    let base = format!("http://{}/", server.addr);
    let allow = allow_prefix(base.clone());
    let client = HttpClient::new(&ProxyConfig::default()).unwrap();
    let response = client
        .fetch_get_validated(
            &format!("http://{}/start", server.addr),
            &no_redirect_headers(),
            &allow,
            "测试请求",
            Duration::from_secs(2),
            None,
        )
        .await
        .expect("follow redirect");
    assert_eq!(response.response.status().as_u16(), 200);
    assert_eq!(response.final_url, format!("http://{}/next", server.addr));
    assert_eq!(response.response.text().await.unwrap(), "ok");
    assert_eq!(server.requests.lock().unwrap().len(), 2);

    // 白名单外重定向拒绝
    let server = spawn_server(vec![
        MockResponse::new(302, "").header("Location", "https://evil.example/x")
    ])
    .await;
    let base = format!("http://{}/", server.addr);
    let allow = allow_prefix(base);
    let client = HttpClient::new(&ProxyConfig::default()).unwrap();
    let denied = client
        .fetch_get_validated(
            &format!("http://{}/start", server.addr),
            &no_redirect_headers(),
            &allow,
            "测试请求",
            Duration::from_secs(2),
            None,
        )
        .await
        .err()
        .expect("must reject");
    assert_eq!(denied.kind, NetErrorKind::Policy);
    assert_eq!(denied.message, "测试请求重定向目标不在白名单内，已拒绝");

    // 初始 URL 未命中白名单立即拒绝
    let rejected = client
        .fetch_get_validated(
            "https://evil.example/x",
            &no_redirect_headers(),
            &allow,
            "测试请求",
            Duration::from_secs(2),
            None,
        )
        .await
        .err()
        .unwrap();
    assert_eq!(rejected.message, "测试请求地址不在白名单内，已拒绝");

    // 超过最大跳数
    let responses: Vec<MockResponse> = (0..=MAX_REDIRECTS)
        .map(|_| MockResponse::new(302, "").header("Location", "/loop"))
        .collect();
    let server = spawn_server(responses).await;
    let allow = allow_prefix(format!("http://{}/", server.addr));
    let too_many = client
        .fetch_get_validated(
            &format!("http://{}/start", server.addr),
            &no_redirect_headers(),
            &allow,
            "测试请求",
            Duration::from_secs(2),
            None,
        )
        .await
        .err()
        .unwrap();
    assert_eq!(too_many.kind, NetErrorKind::Redirect);
    assert_eq!(too_many.message, "测试请求重定向次数过多，已拒绝");
    assert_eq!(server.requests.lock().unwrap().len(), MAX_REDIRECTS + 1);
}

#[tokio::test]
async fn response_body_limit_precheck_and_streaming_guard() {
    let client = HttpClient::new(&ProxyConfig::default()).unwrap();
    let allow = |_: &str| true;

    // Content-Length 提前拒绝
    let server = spawn_server(vec![
        MockResponse::new(200, "").header("Content-Length", &(100 * 1024 * 1024).to_string())
    ])
    .await;
    let fetched = client
        .fetch_get_validated(
            &format!("http://{}/big", server.addr),
            &no_redirect_headers(),
            &allow,
            "测试",
            Duration::from_secs(2),
            None,
        )
        .await
        .unwrap();
    let error = read_response_bytes_limited(fetched.response, 1024, "图片内容", 0, None)
        .await
        .unwrap_err();
    assert_eq!(error.kind, NetErrorKind::TooLarge);
    assert_eq!(error.message, "图片内容过大（上限 1KB）");

    // 无 Content-Length 流式累积超限
    let mut response = MockResponse::new(200, "");
    response.omit_content_length = true;
    response.body = vec![b'x'; 2048];
    let server = spawn_server(vec![response]).await;
    let fetched = client
        .fetch_get_validated(
            &format!("http://{}/stream", server.addr),
            &no_redirect_headers(),
            &allow,
            "测试",
            Duration::from_secs(2),
            None,
        )
        .await
        .unwrap();
    let error = read_response_bytes_limited(fetched.response, 1024, "图片内容", 0, None)
        .await
        .unwrap_err();
    assert_eq!(error.kind, NetErrorKind::TooLarge);
}

#[tokio::test]
async fn header_timeout_idle_timeout_and_cancel() {
    let client = HttpClient::new(&ProxyConfig::default()).unwrap();
    let allow = |_: &str| true;

    // 响应头超时
    let server = spawn_server(vec![MockResponse::new(200, "late").delay(300)]).await;
    let started = Instant::now();
    let error = client
        .fetch_get_validated(
            &format!("http://{}/slow", server.addr),
            &no_redirect_headers(),
            &allow,
            "测试请求",
            Duration::from_millis(50),
            None,
        )
        .await
        .err()
        .unwrap();
    assert_eq!(error.kind, NetErrorKind::Timeout);
    assert!(error.message.contains("请求超时"));
    assert!(started.elapsed() < Duration::from_millis(250));

    // 请求发送阶段取消令牌
    let server = spawn_server(vec![MockResponse::new(200, "late").delay(300)]).await;
    let token = CancelToken::new();
    let cloned = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        cloned.cancel();
    });
    let started = Instant::now();
    let canceled = client
        .fetch_get_validated(
            &format!("http://{}/cancel", server.addr),
            &no_redirect_headers(),
            &allow,
            "测试请求",
            Duration::from_secs(5),
            Some(&token),
        )
        .await
        .err()
        .unwrap();
    assert_eq!(canceled.kind, NetErrorKind::Canceled);
    assert!(started.elapsed() < Duration::from_millis(200));

    // 响应体逐段空闲超时
    let server =
        spawn_server(vec![MockResponse::new(200, "")
            .chunks(vec![(0, b"first".to_vec()), (200, b"second".to_vec())])])
        .await;
    let fetched = client
        .fetch_get_validated(
            &format!("http://{}/idle", server.addr),
            &no_redirect_headers(),
            &allow,
            "测试请求",
            Duration::from_secs(2),
            None,
        )
        .await
        .unwrap();
    let error = read_response_bytes_limited(fetched.response, 64 * 1024, "图片内容", 50, None)
        .await
        .unwrap_err();
    assert_eq!(error.kind, NetErrorKind::Timeout);
    assert!(error.message.contains("停滞超过"));

    // 响应体读取中取消
    let server =
        spawn_server(vec![MockResponse::new(200, "")
            .chunks(vec![(0, b"first".to_vec()), (300, b"second".to_vec())])])
        .await;
    let fetched = client
        .fetch_get_validated(
            &format!("http://{}/cancel-body", server.addr),
            &no_redirect_headers(),
            &allow,
            "测试请求",
            Duration::from_secs(2),
            None,
        )
        .await
        .unwrap();
    let token = CancelToken::new();
    let cloned = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        cloned.cancel();
    });
    let started = Instant::now();
    let error =
        read_response_bytes_limited(fetched.response, 64 * 1024, "图片内容", 0, Some(&token))
            .await
            .unwrap_err();
    assert_eq!(error.kind, NetErrorKind::Canceled);
    assert!(started.elapsed() < Duration::from_millis(200));
}

#[tokio::test]
async fn cookie_jar_persists_between_requests_and_clients() {
    let server = spawn_server(vec![
        MockResponse::new(200, "set").header("Set-Cookie", "sid=abc; Path=/"),
        MockResponse::new(200, "check"),
    ])
    .await;
    let allow = allow_prefix(format!("http://{}/", server.addr));
    let client = HttpClient::new(&ProxyConfig::default()).unwrap();
    let _ = client
        .fetch_get_validated(
            &format!("http://{}/set", server.addr),
            &no_redirect_headers(),
            &allow,
            "测试",
            Duration::from_secs(2),
            None,
        )
        .await
        .unwrap();
    let _ = client
        .fetch_get_validated(
            &format!("http://{}/check", server.addr),
            &no_redirect_headers(),
            &allow,
            "测试",
            Duration::from_secs(2),
            None,
        )
        .await
        .unwrap();
    {
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(requests[1]
            .header("cookie")
            .map(|value| value.contains("sid=abc"))
            .unwrap_or(false));
    }

    // 复用同一 jar 重建客户端（等价代理切换）仍携带会话 Cookie
    let jar = client.jar();
    let rebuilt = HttpClient::with_jar(
        &ProxyConfig {
            mode: ProxyMode::Direct,
            proxy_url: String::new(),
        },
        jar,
    )
    .unwrap();
    // Cookie 作用域按 host 不按端口，重建客户端后仍命中
    let _ = rebuilt
        .fetch_get_validated(
            &format!("http://{}/rebuilt", server.addr),
            &no_redirect_headers(),
            &allow_prefix(format!("http://{}/", server.addr)),
            "测试",
            Duration::from_secs(2),
            None,
        )
        .await
        .expect("rebuilt request failed");
    {
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert!(requests[2]
            .header("cookie")
            .map(|value| value.contains("sid=abc"))
            .unwrap_or(false));
    }
}

#[tokio::test]
async fn manual_proxy_routes_requests_through_proxy_server() {
    let proxy = spawn_server(vec![MockResponse::new(200, "via-proxy")]).await;
    let config = ProxyConfig {
        mode: ProxyMode::Manual,
        proxy_url: format!("http://{}", proxy.addr),
    };
    let client = HttpClient::new(&config).unwrap();
    let allow = |url: &str| url == "http://example.test/path";
    let response = client
        .fetch_get_validated(
            "http://example.test/path",
            &no_redirect_headers(),
            &allow,
            "测试",
            Duration::from_secs(2),
            None,
        )
        .await
        .expect("through proxy");
    assert_eq!(response.response.status().as_u16(), 200);
    assert_eq!(response.response.text().await.unwrap(), "via-proxy");
    {
        let requests = proxy.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].path, "http://example.test/path");
    }
}

#[tokio::test]
async fn civitai_api_retry_redirect_json_limit_and_throttle() {
    let server = spawn_server(vec![
        MockResponse::new(429, "").header("Retry-After", "0.02"),
        MockResponse::new(200, r#"{"id":123,"type":"LORA","tags":["character"," "]}"#),
    ])
    .await;
    let base = format!("http://{}/api/v1", server.addr);
    let allow = allow_prefix(format!("http://{}/", server.addr));
    let http = HttpClient::new(&ProxyConfig::default()).unwrap();
    let throttle = CivitaiThrottle::new();
    throttle.set_api_interval_ms(Some(0));
    throttle.set_transient_retry_delay_ms(Some(0));
    let result = fetch_model_type_with(&http, &throttle, &base, &allow, "123", None)
        .await
        .unwrap();
    assert!(result.found);
    assert_eq!(result.model_type.as_deref(), Some("LORA"));
    assert_eq!(result.tags.as_deref(), Some(&["character".to_string()][..]));
    assert_eq!(server.requests.lock().unwrap().len(), 2);
    drop(server);

    // 404 → 未收录（非错误）
    let server = spawn_server(vec![MockResponse::new(404, "")]).await;
    let base = format!("http://{}/api/v1", server.addr);
    let allow = allow_prefix(format!("http://{}/", server.addr));
    let not_found = fetch_model_type_with(&http, &throttle, &base, &allow, "1", None)
        .await
        .unwrap();
    assert!(!not_found.found);
    assert!(not_found.error.is_none());

    // 500 → HTTP 错误
    let server = spawn_server(vec![MockResponse::new(500, "boom")]).await;
    let base = format!("http://{}/api/v1", server.addr);
    let allow = allow_prefix(format!("http://{}/", server.addr));
    let failed = fetch_model_type_with(&http, &throttle, &base, &allow, "1", None)
        .await
        .unwrap();
    assert!(!failed.found);
    assert!(failed.error.unwrap().contains("HTTP 500"));

    // 响应缺 type → 数据格式异常
    let server = spawn_server(vec![MockResponse::new(200, r#"{"id":1}"#)]).await;
    let base = format!("http://{}/api/v1", server.addr);
    let allow = allow_prefix(format!("http://{}/", server.addr));
    let bad = fetch_model_type_with(&http, &throttle, &base, &allow, "1", None)
        .await
        .unwrap();
    assert!(bad.error.unwrap().contains("格式异常"));

    // JSON 响应超 8MB 上限
    let server = spawn_server(vec![
        MockResponse::new(200, "{}").header("Content-Length", &(9 * 1024 * 1024).to_string())
    ])
    .await;
    let base = format!("http://{}/api/v1", server.addr);
    let allow = allow_prefix(format!("http://{}/", server.addr));
    let too_big = fetch_model_type_with(&http, &throttle, &base, &allow, "1", None)
        .await
        .unwrap();
    assert!(too_big.error.unwrap().contains("过大"));

    // 重定向到白名单外拒绝
    let server = spawn_server(vec![
        MockResponse::new(302, "").header("Location", "https://evil.example/x")
    ])
    .await;
    let base = format!("http://{}/api/v1", server.addr);
    let allow = allow_prefix(format!("http://{}/", server.addr));
    let redirected = fetch_model_type_with(&http, &throttle, &base, &allow, "1", None)
        .await
        .unwrap();
    assert!(redirected.error.unwrap().contains("重定向目标不在白名单"));

    // by-hash 规范化结果
    let server = spawn_server(vec![MockResponse::new(
        200,
        r#"{"id":2,"modelId":9,"name":"v1","baseModel":"SDXL","trainedWords":["a","b"],"description":"<p>hi</p>","model":{"name":"M"},"images":[{"type":"image","url":"https://image.civitai.com/a.png","width":512,"height":768}]}"#,
    )])
    .await;
    let base = format!("http://{}/api/v1", server.addr);
    let allow = allow_prefix(format!("http://{}/", server.addr));
    let version = fetch_version_by_hash_with(&http, &throttle, &base, &allow, "abc", None)
        .await
        .unwrap();
    assert!(version.found);
    let info = version.info.unwrap();
    assert_eq!(info.url, "https://civitai.red/models/9?modelVersionId=2");
    assert_eq!(info.images.len(), 1);
    assert_eq!(info.trained_words, vec!["a", "b"]);

    // 429 等待期间取消即刻返回
    let server = spawn_server(vec![MockResponse::new(429, "").header("Retry-After", "5")]).await;
    let base = format!("http://{}/api/v1", server.addr);
    let allow = allow_prefix(format!("http://{}/", server.addr));
    let token = CancelToken::new();
    let cloned = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        cloned.cancel();
    });
    let started = Instant::now();
    let canceled = fetch_model_type_with(&http, &throttle, &base, &allow, "1", Some(&token))
        .await
        .err()
        .expect("canceled");
    assert_eq!(canceled.kind, NetErrorKind::Canceled);
    assert!(started.elapsed() < Duration::from_millis(500));

    // 并发请求按最小间隔串行（3 个请求至少间隔 2 次）
    throttle.set_api_interval_ms(Some(30));
    let mut responses = Vec::new();
    for _ in 0..3 {
        responses.push(MockResponse::new(200, r#"{"id":1,"type":"LORA"}"#));
    }
    let server = spawn_server(responses).await;
    let base = format!("http://{}/api/v1", server.addr);
    let allow = allow_prefix(format!("http://{}/", server.addr));
    let http = HttpClient::new(&ProxyConfig::default()).unwrap();
    let throttle = std::sync::Arc::new(CivitaiThrottle::new());
    throttle.set_api_interval_ms(Some(30));
    let started = Instant::now();
    let (r1, r2, r3) = tokio::join!(
        fetch_model_type_with(&http, &throttle, &base, &allow, "1", None),
        fetch_model_type_with(&http, &throttle, &base, &allow, "2", None),
        fetch_model_type_with(&http, &throttle, &base, &allow, "3", None),
    );
    assert!(r1.unwrap().found && r2.unwrap().found && r3.unwrap().found);
    assert!(started.elapsed() >= Duration::from_millis(50));
}

#[tokio::test]
async fn civitai_image_and_video_download_rules() {
    let png = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13];
    let server = spawn_server(vec![
        MockResponse::new(302, "").header("Location", "/img.png"),
        MockResponse::new(200, "")
            .header("Content-Type", "image/png")
            .bytes(&png),
        MockResponse::new(200, "").header("Content-Length", &(51 * 1024 * 1024).to_string()),
        MockResponse::new(206, "vid")
            .header("Content-Type", "video/mp4")
            .header("Content-Range", "bytes 10-12/100")
            .header("Content-Length", "3"),
        MockResponse::new(200, "vid2").header("Content-Type", "video/mp4"),
    ])
    .await;
    let http = HttpClient::new(&ProxyConfig::default()).unwrap();
    let allow = allow_prefix(format!("http://{}/", server.addr));

    let downloaded = download_civitai_image_with_allowed(
        &http,
        &format!("http://{}/a.png", server.addr),
        &allow,
        None,
    )
    .await
    .unwrap();
    match downloaded {
        modelvault_core::net::civitai::DownloadOutcome::Ok(image) => {
            assert_eq!(image.bytes, png);
            assert_eq!(image.ext, ".png");
        }
        other => panic!("unexpected: {other:?}"),
    }

    // 响应体超 50MB 上限
    let big = download_civitai_image_with_allowed(
        &http,
        &format!("http://{}/big.png", server.addr),
        &allow,
        None,
    )
    .await
    .unwrap();
    match big {
        modelvault_core::net::civitai::DownloadOutcome::Failed { error } => {
            assert!(error.contains("过大"), "{error}")
        }
        other => panic!("unexpected: {other:?}"),
    }

    // 合法 Range 透传并返回 206
    let video = fetch_civitai_video_with_allowed(
        &http,
        &format!("http://{}/v.mp4", server.addr),
        "bytes=10-",
        &allow,
        "Civitai 视频请求",
        None,
    )
    .await
    .unwrap();
    assert_eq!(video.response.status().as_u16(), 206);
    {
        let requests = server.requests.lock().unwrap();
        assert_eq!(
            requests[requests.len() - 1].header("range"),
            Some("bytes=10-")
        );
    }

    // 非法 Range 丢弃（不向上游传 Range）
    let _ = fetch_civitai_video_with_allowed(
        &http,
        &format!("http://{}/v2.mp4", server.addr),
        "bytes=-",
        &allow,
        "Civitai 视频请求",
        None,
    )
    .await
    .unwrap();
    {
        let requests = server.requests.lock().unwrap();
        assert!(requests[requests.len() - 1].header("range").is_none());
    }

    // 取消的令牌在头部阶段直接返回 Canceled
    let token = CancelToken::new();
    token.cancel();
    let canceled = download_civitai_image_with_allowed(
        &http,
        &format!("http://{}/a.png", server.addr),
        &allow,
        Some(&token),
    )
    .await
    .err()
    .expect("canceled");
    assert_eq!(canceled.kind, NetErrorKind::Canceled);

    // 非白名单图片地址拒绝（不发起请求）
    let before = server.requests.lock().unwrap().len();
    let rejected = download_civitai_image_with_allowed(
        &http,
        "https://evil.com/a.png",
        &is_allowed_civitai_image_url,
        None,
    )
    .await
    .unwrap();
    match rejected {
        modelvault_core::net::civitai::DownloadOutcome::Failed { error } => {
            assert!(error.contains("白名单"))
        }
        other => panic!("unexpected: {other:?}"),
    }
    assert_eq!(server.requests.lock().unwrap().len(), before);
}
