//! The web interface, built into the program.

use std::sync::{Arc, LazyLock};

use axum::Router;
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;

use crate::app::App;
use crate::util::sha256_hex;

struct Asset {
    path: &'static str,
    mime: &'static str,
    text: &'static str,
}

const ASSETS: [Asset; 5] = [
    Asset { path: "/", mime: "text/html; charset=utf-8", text: include_str!("../web/index.html") },
    Asset { path: "/app.js", mime: "text/javascript; charset=utf-8", text: include_str!("../web/app.js") },
    Asset { path: "/app.css", mime: "text/css; charset=utf-8", text: include_str!("../web/app.css") },
    Asset { path: "/icon.svg", mime: "image/svg+xml", text: include_str!("../web/icon.svg") },
    Asset { path: "/manifest.json", mime: "application/manifest+json", text: include_str!("../web/manifest.json") },
];

/// Changes whenever any of the files does.
pub static BUILD: LazyLock<String> = LazyLock::new(|| {
    let all: String = ASSETS.iter().map(|a| a.text).collect();
    sha256_hex(&all)[..12].to_string()
});

/// The start page asks for the other files by the build they belong to. "Ask every time" isn't enough
/// for them: Cloudflare replaces that with "keep it for four hours", and browsers would go on using the
/// old interface after an update.
static START: LazyLock<String> = LazyLock::new(|| {
    let mut page = ASSETS[0].text.to_string();
    for asset in &ASSETS[1..] {
        let file = &asset.path[1..];
        page = page.replace(&format!("\"{file}\""), &format!("\"{file}?v={}\"", *BUILD));
    }
    page
});

pub fn routes() -> Router<Arc<App>> {
    let mut router = Router::new();
    for (index, asset) in ASSETS.iter().enumerate() {
        router = router.route(asset.path, get(move |uri: Uri, headers: HeaderMap| async move { serve(index, &uri, &headers) }));
    }
    router
}

fn serve(index: usize, uri: &Uri, headers: &HeaderMap) -> Response {
    let asset = &ASSETS[index];
    let build = BUILD.as_str();
    let tag = format!("\"{build}\"");
    // An address with this build in it never gets other content. Everything else is checked every time,
    // with a short "not modified" unless Pairr was updated.
    let named = index > 0 && uri.query().and_then(|q| q.strip_prefix("v=")) == Some(build);
    let keep = if named { "public, max-age=31536000, immutable" } else { "no-cache" };
    let caching = [(header::ETAG, tag.as_str()), (header::CACHE_CONTROL, keep)];
    let known = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok());
    if known.is_some_and(|k| k.contains(&tag)) {
        return (StatusCode::NOT_MODIFIED, caching).into_response();
    }
    let text = if index == 0 { START.as_str() } else { asset.text };
    (caching, [(header::CONTENT_TYPE, asset.mime)], text).into_response()
}
