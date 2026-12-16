//! Static UI hosting: the TS shell's build output, from disk.
//!
//! Hand-rolled rather than tower-http: ~50 lines, no extra dependency, and
//! the Phase-1 surface (one directory of built assets) does not need more.
//! A directory traversal is prevented by normalising and requiring the
//! resolved path to stay under the root.

use axum::body::Body;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};

pub fn serve_from(web_dir: &std::path::Path, url_path: &str) -> Response {
    // Strip the query, decode nothing (TS build output is plain ASCII names),
    // refuse traversal attempts outright.
    let path = url_path.split('?').next().unwrap_or("");
    if path.contains("..") || path.contains('\\') {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let rel = path.trim_start_matches('/');
    let rel = if rel.is_empty() { "index.html" } else { rel };

    let file = web_dir.join(rel);
    let Some(file) = file.canonicalize().ok().filter(|f| f.starts_with(web_dir)) else {
        // SPA fallback: unknown paths get the shell, so a hard refresh on a
        // deep link still boots the app.
        let index = web_dir.join("index.html");
        match std::fs::read(&index) {
            Ok(data) => return html(data).into_response(),
            Err(_) => return StatusCode::NOT_FOUND.into_response(),
        }
    };
    match std::fs::read(&file) {
        Ok(data) => {
            let mime = mime_of(&file);
            ([(header::CONTENT_TYPE, mime)], data).into_response()
        }
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

fn html(data: Vec<u8>) -> Body {
    Body::from(data)
}

fn mime_of(file: &std::path::Path) -> &'static str {
    match file.extension().and_then(|e| e.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") | Some("mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("wasm") => "application/wasm",
        Some("map") => "application/json",
        _ => "application/octet-stream",
    }
}
