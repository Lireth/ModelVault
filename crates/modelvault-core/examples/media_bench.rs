//! 媒体/网络服务性能基准（真实本地文件 + 本地 mock 上游，不触外网）。
//!
//! 运行：`cargo run --release -p modelvault-core --example media_bench`

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use image::{ImageBuffer, Rgb};
use serde_json::json;

use modelvault_core::media::civimg::{BoxFuture, CivitaiMediaFetcher};
use modelvault_core::media::thumbs::{THUMBS_DIR, THUMB_GEN_CONCURRENCY};
use modelvault_core::media::{
    CivimgService, ConditionalHeaders, FetchedMedia, MvimgService, ThumbService,
};
use modelvault_core::net::NetError;

fn percent_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

fn local_url(path: &Path) -> String {
    format!("mvimg://local/{}", percent_encode(&path.to_string_lossy()))
}

fn civ_url(target: &str) -> String {
    format!("civimg://remote/{}", percent_encode(target))
}

fn make_images(dir: &Path, count: usize) -> Vec<(PathBuf, u64)> {
    let mut out = Vec::new();
    for i in 0..count {
        let (width, height) = if i % 3 == 0 {
            (2400u32, 1600u32)
        } else {
            (1600, 1200)
        };
        let image: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_fn(width, height, |x, y| {
            let seed = i as u32 * 17;
            Rgb([
                ((x * 7 + y * 3 + seed) % 256) as u8,
                ((y * 5 + (x / 2) + seed * 2) % 256) as u8,
                (((x ^ y) / 3 + seed * 3) % 256) as u8,
            ])
        });
        let path = dir.join(format!("cover-{i}.jpg"));
        let file = std::fs::File::create(&path).unwrap();
        let mut writer = std::io::BufWriter::new(file);
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut writer, 88);
        encoder.encode_image(&image).unwrap();
        drop(writer);
        let size = std::fs::metadata(&path).unwrap().len();
        out.push((path, size));
    }
    out
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mid = values.len() / 2;
    if values.len().is_multiple_of(2) {
        (values[mid - 1] + values[mid]) / 2.0
    } else {
        values[mid]
    }
}

struct BenchFetcher {
    calls: AtomicUsize,
    delay: Duration,
    body: Vec<u8>,
}

impl CivitaiMediaFetcher for BenchFetcher {
    fn fetch_image<'a>(&'a self, _url: &'a str) -> BoxFuture<'a, Result<FetchedMedia, NetError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let delay = self.delay;
        let body = self.body.clone();
        Box::pin(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            Ok(FetchedMedia {
                status: 200,
                headers: vec![("Content-Type".into(), "image/png".into())],
                body,
            })
        })
    }

    fn fetch_video<'a>(
        &'a self,
        _url: &'a str,
        _range: &'a str,
    ) -> BoxFuture<'a, Result<FetchedMedia, NetError>> {
        Box::pin(async {
            Ok(FetchedMedia {
                status: 206,
                headers: vec![],
                body: Vec::new(),
            })
        })
    }
}

async fn run_drain_bench(
    base_dir: &Path,
    concurrency: usize,
    tag: &str,
) -> (f64, u64, f64, Vec<(PathBuf, u64)>, PathBuf) {
    let root = base_dir.join(format!("thumb-{tag}"));
    std::fs::create_dir_all(&root).unwrap();
    let more = make_images(&root, 12);
    let service = ThumbService::new();
    let started = Instant::now();
    for (path, _) in &more {
        let _ = service
            .get_thumb_path_deferred(Some(&root), &path.to_string_lossy())
            .await;
    }
    let generated = service
        .drain_deferred_thumbs(Some(&root), concurrency)
        .await;
    let elapsed = started.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(generated.len(), 12);
    let mut thumb_total = 0u64;
    for item in &generated {
        thumb_total += std::fs::metadata(&item.thumb_path).unwrap().len();
    }
    let hit_started = Instant::now();
    for (path, _) in &more {
        let hit = service
            .get_thumb_path_deferred(Some(&root), &path.to_string_lossy())
            .await;
        assert!(!hit.is_empty());
    }
    let hit_ms = hit_started.elapsed().as_secs_f64() * 1000.0;
    (elapsed, thumb_total, hit_ms, more, root)
}

async fn bench_civimg(root: &Path) {
    let mut body = vec![0u8; 512 * 1024];
    body[..12].copy_from_slice(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13]);
    let fetcher = Arc::new(BenchFetcher {
        calls: AtomicUsize::new(0),
        delay: Duration::from_millis(10),
        body,
    });
    let service = Arc::new(CivimgService::new(fetcher.clone()));

    // 冷启动：10 个 URL 各 6 个并发（60 请求），验证在途去重与 6 并发槽
    let started = Instant::now();
    let mut tasks = Vec::new();
    for i in 0..10 {
        let target = format!("https://image.civitai.com/bench/{i}.png");
        for _ in 0..6 {
            let service = service.clone();
            let root = root.to_path_buf();
            let request = civ_url(&target);
            tasks.push(tokio::spawn(async move {
                service
                    .handle_request(&request, &ConditionalHeaders::default(), true, Some(&root))
                    .await
                    .status
            }));
        }
    }
    for task in tasks {
        assert_eq!(task.await.unwrap(), 200);
    }
    let cold_ms = started.elapsed().as_secs_f64() * 1000.0;
    let cold_calls = fetcher.calls.load(Ordering::SeqCst);

    // 命中磁盘缓存：200 次请求
    let warm_started = Instant::now();
    let mut warm_tasks = Vec::new();
    for round in 0..20 {
        for i in 0..10 {
            let target = format!("https://image.civitai.com/bench/{i}.png");
            let service = service.clone();
            let root = root.to_path_buf();
            let request = civ_url(&target);
            let _ = round;
            warm_tasks.push(tokio::spawn(async move {
                let status = service
                    .handle_request(&request, &ConditionalHeaders::default(), true, Some(&root))
                    .await
                    .status;
                (status, false)
            }));
        }
    }
    let mut warm_ok = 0usize;
    for task in warm_tasks {
        let (status, _) = task.await.unwrap();
        if status == 200 {
            warm_ok += 1;
        }
    }
    assert_eq!(warm_ok, 200);
    let warm_ms = warm_started.elapsed().as_secs_f64() * 1000.0;

    println!(
        "{}",
        json!({
            "scenario": "civimg 去重+缓存",
            "coldRequests": 60,
            "coldUniqueUrls": 10,
            "coldUpstreamFetches": cold_calls,
            "coldElapsedMs": round2(cold_ms),
            "coldRequestsPerSec": round2(60_000.0 / cold_ms),
            "warmCacheRequests": 200,
            "warmElapsedMs": round2(warm_ms),
            "warmRequestsPerSec": round2(200_000.0 / warm_ms),
            "warmAvgMs": round3(warm_ms / 200.0),
        })
    );
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

#[tokio::main]
async fn main() {
    let keep_dir = std::env::var("MODELVAULT_BENCH_DIR")
        .ok()
        .filter(|dir| !dir.is_empty());
    let dir = match &keep_dir {
        Some(dir) => PathBuf::from(dir),
        None => std::env::temp_dir().join(format!("modelvault-media-bench-{}", std::process::id())),
    };
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let images = make_images(&dir, 12);
    let total_source: u64 = images.iter().map(|(_, size)| *size).sum();

    // ---- 1) mvimg 协议：200 全量 / 304 条件请求 / 并发吞吐 ----
    let service = Arc::new(MvimgService::with_legacy_covers(dir.join("legacy-covers")));
    let sample = &images[0].0;
    let sample_url = local_url(sample);
    let first = service
        .handle_request(&sample_url, &ConditionalHeaders::default(), Some(&dir))
        .await;
    assert_eq!(first.status, 200);
    let etag = first.header("ETag").unwrap().to_string();
    let body_len = first.body.len();

    let iterations = 200usize;
    let mut full_samples = Vec::with_capacity(iterations);
    let mut total_full = Duration::ZERO;
    for _ in 0..iterations {
        let started = Instant::now();
        let response = service
            .handle_request(&sample_url, &ConditionalHeaders::default(), Some(&dir))
            .await;
        total_full += started.elapsed();
        assert_eq!(response.status, 200);
        full_samples.push(started.elapsed().as_secs_f64() * 1000.0);
        std::hint::black_box(response.body.len());
    }
    let mut not_modified_samples = Vec::with_capacity(iterations);
    let mut total_304 = Duration::ZERO;
    for _ in 0..iterations {
        let started = Instant::now();
        let response = service
            .handle_request(
                &sample_url,
                &ConditionalHeaders {
                    if_none_match: Some(etag.clone()),
                    ..Default::default()
                },
                Some(&dir),
            )
            .await;
        total_304 += started.elapsed();
        assert_eq!(response.status, 304);
        not_modified_samples.push(started.elapsed().as_secs_f64() * 1000.0);
    }

    let concurrency_started = Instant::now();
    let mut handle_tasks = Vec::new();
    for _ in 0..8 {
        let service = service.clone();
        let url = sample_url.clone();
        let root = dir.clone();
        handle_tasks.push(tokio::spawn(async move {
            for _ in 0..50 {
                let response = service
                    .handle_request(&url, &ConditionalHeaders::default(), Some(&root))
                    .await;
                assert_eq!(response.status, 200);
            }
        }));
    }
    for task in handle_tasks {
        task.await.unwrap();
    }
    let concurrent_ms = concurrency_started.elapsed().as_secs_f64() * 1000.0;

    println!(
        "{}",
        json!({
            "scenario": "mvimg 协议",
            "imageBytes": body_len,
            "full200": {
                "requests": iterations,
                "elapsedMs": round2(total_full.as_secs_f64() * 1000.0),
                "avgMs": round3(total_full.as_secs_f64() * 1000.0 / iterations as f64),
                "medianMs": round3(median(full_samples)),
                "throughputMBps": round2((body_len as f64 * iterations as f64 / 1_048_576.0) / total_full.as_secs_f64()),
            },
            "conditional304": {
                "requests": iterations,
                "elapsedMs": round2(total_304.as_secs_f64() * 1000.0),
                "avgMs": round3(total_304.as_secs_f64() * 1000.0 / iterations as f64),
                "medianMs": round3(median(not_modified_samples)),
                "speedupVs200": round2(total_full.as_secs_f64() / total_304.as_secs_f64()),
            },
            "concurrent": {
                "tasks": 8,
                "requestsPerTask": 50,
                "totalRequests": 400,
                "elapsedMs": round2(concurrent_ms),
                "requestsPerSec": round2(400_000.0 / concurrent_ms),
            }
        })
    );

    // ---- 2) 缩略图：并发 1 vs 并发 4 与缓存命中 ----
    let (serial_ms, serial_thumb_bytes, _serial_hit_ms, more, _root_a) =
        run_drain_bench(&dir, 1, "serial").await;
    let (parallel_ms, parallel_thumb_bytes, parallel_hit_ms, _more, root_b) =
        run_drain_bench(&dir, THUMB_GEN_CONCURRENCY, "parallel").await;

    println!(
        "{}",
        json!({
            "scenario": "缩略图生成（12 张大图 → 640px JPEG q82）",
            "count": 12,
            "sourceTotalBytes": total_source,
            "thumbTotalBytes": parallel_thumb_bytes,
            "compressionRatio": round2(total_source as f64 / parallel_thumb_bytes as f64),
            "serial": {
                "concurrency": 1,
                "elapsedMs": round2(serial_ms),
                "avgMsPerImage": round3(serial_ms / 12.0),
                "imagesPerSec": round2(12_000.0 / serial_ms),
            },
            "parallel": {
                "concurrency": THUMB_GEN_CONCURRENCY,
                "elapsedMs": round2(parallel_ms),
                "avgMsPerImage": round3(parallel_ms / 12.0),
                "imagesPerSec": round2(12_000.0 / parallel_ms),
                "speedupVsSerial": round2(serial_ms / parallel_ms),
            },
            "cacheHit12": {
                "elapsedMs": round3(parallel_hit_ms),
                "avgMsPerLookup": round3(parallel_hit_ms / 12.0),
            },
            "thumbsDirPresent": root_b.join(".modelvault").join(THUMBS_DIR).is_dir(),
            "serialThumbBytes": serial_thumb_bytes,
            "sampleInputCount": more.len(),
        })
    );

    // ---- 3) civimg 去重/并发/缓存 ----
    let civ_root = dir.join("civimg-root");
    std::fs::create_dir_all(&civ_root).unwrap();
    bench_civimg(&civ_root).await;

    if keep_dir.is_none() {
        let _ = std::fs::remove_dir_all(&dir);
    }
}
