use std::net::SocketAddr;
use std::str::FromStr;
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, Multipart};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Serialize;
use tracing::info;

use crate::ble::{self, PrintOptions};
use crate::img::{self, BinarizationAlgo, PRINT_WIDTH};

const INDEX_HTML: &str = include_str!("../static/index.html");
const MAX_UPLOAD_BYTES: usize = 32 * 1024 * 1024; // 32 MiB

#[derive(Serialize)]
struct ErrorBody {
    error: String,
}

#[derive(Serialize)]
struct ScanResponse {
    printers: Vec<ble::DiscoveredPrinter>,
}

fn json_error(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(ErrorBody { error: msg.into() })).into_response()
}

pub fn router() -> Router {
    Router::new()
        .route("/", get(index))
        .route("/api/scan", get(api_scan))
        .route("/api/preview", post(api_preview))
        .route("/api/print", post(api_print))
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

struct ParsedUpload {
    image_bytes: Vec<u8>,
    algo: BinarizationAlgo,
    device: Option<String>,
    density: Option<u8>,
    energy: u16,
    feed: u8,
}

async fn parse_upload(mut multipart: Multipart) -> Result<ParsedUpload, Response> {
    let mut image_bytes: Option<Vec<u8>> = None;
    let mut algo = BinarizationAlgo::FloydSteinberg;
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
                    json_error(StatusCode::BAD_REQUEST, format!("failed reading image: {e}"))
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

    let bin = match img::load_and_binarize_bytes(&upload.image_bytes, PRINT_WIDTH, upload.algo) {
        Ok(b) => b,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
    };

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
    resp
}

async fn api_print(multipart: Multipart) -> Response {
    let upload = match parse_upload(multipart).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };

    let bin = match img::load_and_binarize_bytes(&upload.image_bytes, PRINT_WIDTH, upload.algo) {
        Ok(b) => b,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
    };

    let opts = PrintOptions {
        device: upload.device,
        energy: upload.energy,
        density: upload.density,
        feed: upload.feed,
    };

    match ble::print_image(&bin, &opts).await {
        Ok(report) => Json(report).into_response(),
        Err(e) => json_error(StatusCode::BAD_GATEWAY, e.to_string()),
    }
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
    async fn preview_endpoint_returns_dithered_png() {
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
        body.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"algo\"\r\n\r\natkinson\r\n")
                .as_bytes(),
        );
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
        let out = resp.into_body().collect().await.unwrap().to_bytes();
        assert!(out.starts_with(b"\x89PNG"));
    }
}
