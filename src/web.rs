use std::convert::Infallible;
use std::net::SocketAddr;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, Multipart, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::Stream;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, broadcast};
use tracing::info;

use crate::ble::{self, PrintEvent, PrintOptions};
use crate::img::{self, BinarizationAlgo, BinaryImage, ImageOptions, PRINT_WIDTH};

const INDEX_HTML: &str = include_str!("../static/index.html");
const MAX_UPLOAD_BYTES: usize = 32 * 1024 * 1024; // 32 MiB

#[derive(Clone)]
struct AppState {
    events_tx: broadcast::Sender<PrintEvent>,
    printer: Arc<Mutex<()>>,
    active_cancel: Arc<Mutex<Option<Arc<AtomicBool>>>>,
}

impl AppState {
    fn new() -> Self {
        let (events_tx, _) = broadcast::channel(128);
        Self {
            events_tx,
            printer: Arc::new(Mutex::new(())),
            active_cancel: Arc::new(Mutex::new(None)),
        }
    }
}

#[derive(Serialize)]
struct ErrorBody {
    error: String,
}

#[derive(Serialize)]
struct ScanResponse {
    printers: Vec<ble::DiscoveredPrinter>,
}

#[derive(Serialize)]
struct OkResponse {
    ok: bool,
    message: String,
}

#[derive(Deserialize)]
struct QrRequest {
    content: String,
}

#[derive(Deserialize)]
struct BarcodeRequest {
    text: String,
    #[serde(default = "default_barcode_height")]
    height: usize,
}

fn default_barcode_height() -> usize {
    84
}

#[derive(Deserialize)]
struct FeedRequest {
    device: Option<String>,
    #[serde(default = "default_feed_steps")]
    steps: u8,
}

fn default_feed_steps() -> u8 {
    30
}

#[derive(Deserialize)]
struct TestPageRequest {
    device: Option<String>,
    density: Option<u8>,
    #[serde(default = "default_test_energy")]
    energy: u16,
    #[serde(default)]
    feed: u8,
}

fn default_test_energy() -> u16 {
    0xffff
}

fn json_error(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(ErrorBody { error: msg.into() })).into_response()
}

fn printer_busy() -> Response {
    json_error(StatusCode::CONFLICT, "a print job is already running")
}

fn png_response(bin: &BinaryImage) -> Response {
    let png = match bin.to_preview_png() {
        Ok(p) => p,
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let mut resp = Response::new(axum::body::Body::from(png));
    let headers = resp.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
    if let Ok(w) = HeaderValue::from_str(&bin.width.to_string()) {
        headers.insert("X-Image-Width", w);
    }
    if let Ok(h) = HeaderValue::from_str(&bin.height.to_string()) {
        headers.insert("X-Image-Height", h);
    }
    if let Ok(mm) = HeaderValue::from_str(&format!("{:.1}", bin.paper_length_mm())) {
        headers.insert("X-Paper-Mm", mm);
    }
    resp
}

pub fn router() -> Router {
    router_with_state(AppState::new())
}

fn router_with_state(state: AppState) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/api/scan", get(api_scan))
        .route("/api/preview", post(api_preview))
        .route("/api/qr", post(api_qr))
        .route("/api/barcode", post(api_barcode))
        .route("/api/test-pattern", get(api_test_pattern))
        .route("/api/print", post(api_print))
        .route("/api/print/start", post(api_print_start))
        .route("/api/print/cancel", post(api_print_cancel))
        .route("/api/print/events", get(api_print_events))
        .route("/api/feed", post(api_feed))
        .route("/api/test-page", post(api_test_page))
        .with_state(state)
        .layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES))
}

pub async fn serve(host: &str, port: u16) -> Result<(), Box<dyn std::error::Error>> {
    let addr: SocketAddr = format!("{host}:{port}").parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    info!("WebUI listening on http://{addr}");
    axum::serve(listener, router()).await?;
    Ok(())
}

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn api_scan() -> Response {
    match ble::scan_printers(Duration::from_secs(5)).await {
        Ok(printers) => Json(ScanResponse { printers }).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn api_qr(Json(req): Json<QrRequest>) -> Response {
    match img::generate_qr_image(&req.content) {
        Ok(bin) => png_response(&bin),
        Err(e) => json_error(StatusCode::BAD_REQUEST, e.to_string()),
    }
}

async fn api_barcode(Json(req): Json<BarcodeRequest>) -> Response {
    match img::generate_code128_image(&req.text, req.height) {
        Ok(bin) => png_response(&bin),
        Err(e) => json_error(StatusCode::BAD_REQUEST, e.to_string()),
    }
}

async fn api_test_pattern() -> Response {
    let bin = img::generate_test_pattern();
    png_response(&bin)
}

async fn api_feed(State(state): State<AppState>, Json(req): Json<FeedRequest>) -> Response {
    let Ok(_printer) = state.printer.try_lock() else {
        return printer_busy();
    };
    let dev = req
        .device
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match ble::feed_paper(dev, req.steps).await {
        Ok(name) => Json(OkResponse {
            ok: true,
            message: format!("Fed paper ({} steps) on {name}", req.steps.max(1)),
        })
        .into_response(),
        Err(e) => json_error(StatusCode::BAD_GATEWAY, e.to_string()),
    }
}

async fn api_print_events(
    State(state): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let mut rx = state.events_tx.subscribe();
    let stream = async_stream::stream! {
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    if let Ok(json) = serde_json::to_string(&ev) {
                        yield Ok(Event::default().data(json));
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    };
    Sse::new(stream).keep_alive(KeepAlive::default())
}

async fn spawn_print_job(state: AppState, bin: BinaryImage, opts: PrintOptions) -> Response {
    let events = state.events_tx.clone();
    spawn_print_task(state, move |cancel| async move {
        ble::print_image_with_progress(&bin, &opts, Some(events), cancel).await
    })
    .await
}

async fn spawn_print_task<F>(state: AppState, print: impl FnOnce(Arc<AtomicBool>) -> F) -> Response
where
    F: Future<Output = Result<ble::PrintReport, ble::BleError>> + Send + 'static,
{
    let Ok(printer) = state.printer.try_lock_owned() else {
        return printer_busy();
    };
    let cancel = Arc::new(AtomicBool::new(false));
    *state.active_cancel.lock().await = Some(cancel.clone());

    let job = print(cancel);
    let events_tx = state.events_tx;
    tokio::spawn(async move {
        let res = job.await;
        *state.active_cancel.lock().await = None;
        drop(printer);
        match res {
            Ok(report) => {
                let _ = events_tx.send(PrintEvent::Completed { report });
            }
            Err(ble::BleError::Cancelled) => {
                let _ = events_tx.send(PrintEvent::Cancelled {
                    message: "Print cancelled.".into(),
                });
            }
            Err(e) => {
                let _ = events_tx.send(PrintEvent::Error {
                    message: e.to_string(),
                });
            }
        }
    });

    Json(OkResponse {
        ok: true,
        message: "Print job started".into(),
    })
    .into_response()
}

async fn api_print_cancel(State(state): State<AppState>) -> Response {
    let guard = state.active_cancel.lock().await;
    if let Some(flag) = guard.as_ref() {
        flag.store(true, Ordering::Relaxed);
        Json(OkResponse {
            ok: true,
            message: "Cancellation requested".into(),
        })
        .into_response()
    } else {
        Json(OkResponse {
            ok: false,
            message: "No active print job".into(),
        })
        .into_response()
    }
}

async fn api_test_page(
    State(state): State<AppState>,
    Json(req): Json<TestPageRequest>,
) -> Response {
    let bin = img::generate_test_pattern();
    let opts = PrintOptions {
        device: req.device.filter(|s| !s.trim().is_empty()),
        energy: req.energy,
        density: req.density.map(|d| d.min(6)),
        feed: req.feed,
    };
    spawn_print_job(state, bin, opts).await
}

struct ParsedUpload {
    image_bytes: Vec<u8>,
    algo: BinarizationAlgo,
    img_opts: ImageOptions,
    device: Option<String>,
    density: Option<u8>,
    energy: u16,
    feed: u8,
}

fn parse_bool(s: &str) -> bool {
    matches!(
        s.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

async fn parse_upload(mut multipart: Multipart) -> Result<ParsedUpload, Response> {
    let mut image_bytes: Option<Vec<u8>> = None;
    let mut algo = BinarizationAlgo::FloydSteinberg;
    let mut img_opts = ImageOptions::default();
    let mut device: Option<String> = None;
    let mut density: Option<u8> = None;
    let mut energy: u16 = 0xffff;
    let mut feed: u8 = 0;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| json_error(StatusCode::BAD_REQUEST, format!("invalid multipart: {e}")))?
    {
        let name = field.name().unwrap_or_default().to_string();
        match name.as_str() {
            "image" => {
                let bytes = field.bytes().await.map_err(|e| {
                    json_error(
                        StatusCode::BAD_REQUEST,
                        format!("failed reading image: {e}"),
                    )
                })?;
                image_bytes = Some(bytes.to_vec());
            }
            "algo" => {
                let txt = field.text().await.unwrap_or_default();
                if !txt.trim().is_empty() {
                    algo = BinarizationAlgo::from_str(&txt)
                        .map_err(|e| json_error(StatusCode::BAD_REQUEST, e.to_string()))?;
                }
            }
            "brightness" => {
                if let Ok(v) = field.text().await.unwrap_or_default().trim().parse::<i32>() {
                    img_opts.brightness = v.clamp(-100, 100);
                }
            }
            "contrast" => {
                if let Ok(v) = field.text().await.unwrap_or_default().trim().parse::<f32>() {
                    img_opts.contrast = v.clamp(-100.0, 100.0);
                }
            }
            "gamma" => {
                if let Ok(v) = field.text().await.unwrap_or_default().trim().parse::<f32>() {
                    img_opts.gamma = v.clamp(0.2, 3.0);
                }
            }
            "invert" => {
                img_opts.invert = parse_bool(&field.text().await.unwrap_or_default());
            }
            "rotate" => {
                if let Ok(v) = field.text().await.unwrap_or_default().trim().parse::<u16>() {
                    img_opts.rotate = v % 360;
                }
            }
            "crop" => {
                let txt = field.text().await.unwrap_or_default();
                let parts: Vec<f32> = txt
                    .split(',')
                    .filter_map(|p| p.trim().parse::<f32>().ok())
                    .collect();
                if parts.len() == 4 {
                    img_opts.crop = Some([parts[0], parts[1], parts[2], parts[3]]);
                }
            }
            "pad_top" => {
                if let Ok(v) = field
                    .text()
                    .await
                    .unwrap_or_default()
                    .trim()
                    .parse::<usize>()
                {
                    img_opts.pad_top = v.min(400);
                }
            }
            "pad_bottom" => {
                if let Ok(v) = field
                    .text()
                    .await
                    .unwrap_or_default()
                    .trim()
                    .parse::<usize>()
                {
                    img_opts.pad_bottom = v.min(400);
                }
            }
            "cut_line" => {
                img_opts.cut_line = parse_bool(&field.text().await.unwrap_or_default());
            }
            "device" => {
                let txt = field.text().await.unwrap_or_default();
                let trimmed = txt.trim().to_string();
                if !trimmed.is_empty() {
                    device = Some(trimmed);
                }
            }
            "density" => {
                let txt = field.text().await.unwrap_or_default();
                if let Ok(v) = txt.trim().parse::<u8>() {
                    density = Some(v.min(6));
                }
            }
            "energy" => {
                let txt = field.text().await.unwrap_or_default();
                let trimmed = txt.trim();
                let parsed = if let Some(hex) = trimmed
                    .strip_prefix("0x")
                    .or_else(|| trimmed.strip_prefix("0X"))
                {
                    u16::from_str_radix(hex, 16).ok()
                } else {
                    trimmed.parse::<u16>().ok()
                };
                if let Some(v) = parsed {
                    energy = v;
                }
            }
            "feed" => {
                let txt = field.text().await.unwrap_or_default();
                if let Ok(v) = txt.trim().parse::<u8>() {
                    feed = v;
                }
            }
            _ => {}
        }
    }

    let image_bytes =
        image_bytes.ok_or_else(|| json_error(StatusCode::BAD_REQUEST, "missing 'image' field"))?;
    Ok(ParsedUpload {
        image_bytes,
        algo,
        img_opts,
        device,
        density,
        energy,
        feed,
    })
}

async fn api_preview(multipart: Multipart) -> Response {
    let upload = match parse_upload(multipart).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };

    let bin = match img::load_and_binarize_bytes_with_opts(
        &upload.image_bytes,
        PRINT_WIDTH,
        upload.algo,
        &upload.img_opts,
    ) {
        Ok(b) => b,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
    };

    png_response(&bin)
}

async fn api_print(State(state): State<AppState>, multipart: Multipart) -> Response {
    let upload = match parse_upload(multipart).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };

    let bin = match img::load_and_binarize_bytes_with_opts(
        &upload.image_bytes,
        PRINT_WIDTH,
        upload.algo,
        &upload.img_opts,
    ) {
        Ok(b) => b,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
    };

    let opts = PrintOptions {
        device: upload.device,
        energy: upload.energy,
        density: upload.density,
        feed: upload.feed,
    };

    let Ok(_printer) = state.printer.try_lock() else {
        return printer_busy();
    };
    match ble::print_image(&bin, &opts).await {
        Ok(report) => Json(report).into_response(),
        Err(e) => json_error(StatusCode::BAD_GATEWAY, e.to_string()),
    }
}

async fn api_print_start(State(state): State<AppState>, multipart: Multipart) -> Response {
    let upload = match parse_upload(multipart).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };

    let bin = match img::load_and_binarize_bytes_with_opts(
        &upload.image_bytes,
        PRINT_WIDTH,
        upload.algo,
        &upload.img_opts,
    ) {
        Ok(b) => b,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
    };

    let opts = PrintOptions {
        device: upload.device,
        energy: upload.energy,
        density: upload.density,
        feed: upload.feed,
    };

    spawn_print_job(state, bin, opts).await
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use image::{GrayImage, ImageFormat, Luma};
    use tower::ServiceExt;

    use super::*;

    fn print_request(uri: &str) -> Request<Body> {
        let mut body = b"--test\r\nContent-Disposition: form-data; name=\"image\"\r\n\r\n".to_vec();
        body.extend(img::generate_test_pattern().to_preview_png().unwrap());
        body.extend_from_slice(b"\r\n--test--\r\n");
        Request::post(uri)
            .header(header::CONTENT_TYPE, "multipart/form-data; boundary=test")
            .body(Body::from(body))
            .unwrap()
    }

    fn json_request(uri: &str) -> Request<Body> {
        Request::post(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{}"))
            .unwrap()
    }

    async fn assert_busy(app: &Router, req: Request<Body>) {
        let resp = tokio::time::timeout(Duration::from_secs(1), app.clone().oneshot(req))
            .await
            .expect("busy requests must not wait for the printer")
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CONFLICT);
    }

    async fn next_event(events: &mut broadcast::Receiver<PrintEvent>) -> PrintEvent {
        tokio::time::timeout(Duration::from_secs(1), events.recv())
            .await
            .expect("expected a terminal print event")
            .unwrap()
    }

    #[tokio::test]
    async fn background_print_blocks_feed_and_sync_print_until_cancellation_finishes() {
        let state = AppState::new();
        let app = router_with_state(state.clone());
        let mut events = state.events_tx.subscribe();
        let (finish, wait) = tokio::sync::oneshot::channel();
        let resp = spawn_print_task(state.clone(), move |cancel| async move {
            wait.await.unwrap();
            assert!(cancel.load(Ordering::Relaxed));
            Err(ble::BleError::Cancelled)
        })
        .await;
        assert_eq!(resp.status(), StatusCode::OK);

        assert_busy(&app, json_request("/api/feed")).await;
        assert_busy(&app, print_request("/api/print")).await;
        let resp = app
            .clone()
            .oneshot(json_request("/api/print/cancel"))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_busy(&app, json_request("/api/feed")).await;

        finish.send(()).unwrap();
        assert!(matches!(
            next_event(&mut events).await,
            PrintEvent::Cancelled { .. }
        ));
        assert!(state.active_cancel.lock().await.is_none());
        assert!(state.printer.try_lock().is_ok());
    }

    #[tokio::test]
    async fn foreground_operation_blocks_all_printer_routes_without_becoming_cancellable() {
        let state = AppState::new();
        let app = router_with_state(state.clone());
        let _printer = state.printer.try_lock().unwrap();
        assert_busy(&app, json_request("/api/feed")).await;
        assert_busy(&app, print_request("/api/print")).await;
        assert_busy(&app, print_request("/api/print/start")).await;
        assert_busy(&app, json_request("/api/test-page")).await;

        let resp = app
            .oneshot(json_request("/api/print/cancel"))
            .await
            .unwrap();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["ok"], false);
    }

    #[tokio::test]
    async fn failed_background_job_emits_error_and_releases_printer() {
        let state = AppState::new();
        let mut events = state.events_tx.subscribe();
        let resp =
            spawn_print_task(state.clone(), |_| async { Err(ble::BleError::NoAdapter) }).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(matches!(
            next_event(&mut events).await,
            PrintEvent::Error { .. }
        ));
        assert!(state.active_cancel.lock().await.is_none());
        assert!(state.printer.try_lock().is_ok());
    }

    #[tokio::test]
    async fn index_serves_html() {
        let resp = router()
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let body = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(body.contains("miniprinters"));
    }

    #[tokio::test]
    async fn preview_endpoint_returns_dithered_png_with_paper_mm() {
        let mut gray = GrayImage::new(100, 50);
        for y in 0..50 {
            for x in 0..100 {
                gray.put_pixel(x, y, Luma([((x * 2) as u8)]));
            }
        }
        let mut png = Cursor::new(Vec::new());
        gray.write_to(&mut png, ImageFormat::Png).unwrap();
        let png = png.into_inner();

        let boundary = "----miniprintersboundary";
        let mut body = Vec::new();
        for (k, v) in [
            ("algo", "atkinson"),
            ("brightness", "10"),
            ("contrast", "15"),
            ("cut_line", "true"),
        ] {
            body.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n"
                )
                .as_bytes(),
            );
        }
        body.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"image\"; filename=\"test.png\"\r\nContent-Type: image/png\r\n\r\n")
                .as_bytes(),
        );
        body.extend_from_slice(&png);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

        let req = Request::builder()
            .method("POST")
            .uri("/api/preview")
            .header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(Body::from(body))
            .unwrap();

        let resp = router().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers().get("X-Image-Width").unwrap(), "384");
        assert!(resp.headers().get("X-Paper-Mm").is_some());
        let out = resp.into_body().collect().await.unwrap().to_bytes();
        assert!(out.starts_with(b"\x89PNG"));
    }

    #[tokio::test]
    async fn qr_barcode_and_test_pattern_endpoints_work() {
        let qr_req = Request::builder()
            .method("POST")
            .uri("/api/qr")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"content":"https://example.com"}"#))
            .unwrap();
        let qr_resp = router().oneshot(qr_req).await.unwrap();
        assert_eq!(qr_resp.status(), StatusCode::OK);
        assert_eq!(qr_resp.headers().get("X-Image-Width").unwrap(), "384");

        let bc_req = Request::builder()
            .method("POST")
            .uri("/api/barcode")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"text":"TEST-1234","height":80}"#))
            .unwrap();
        let bc_resp = router().oneshot(bc_req).await.unwrap();
        assert_eq!(bc_resp.status(), StatusCode::OK);

        let tp_req = Request::builder()
            .uri("/api/test-pattern")
            .body(Body::empty())
            .unwrap();
        let tp_resp = router().oneshot(tp_req).await.unwrap();
        assert_eq!(tp_resp.status(), StatusCode::OK);
    }
}
