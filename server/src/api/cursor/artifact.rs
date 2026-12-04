//! Serves native Cursor screenshots for BYOK conversations using the artifact RPC.

use std::{net::SocketAddr, path::Path};

use axum::{
    body::Body,
    extract::{ConnectInfo, Extension, State},
    http::{header, Request, Response},
};
use prost::Message;
use tokio::io::AsyncReadExt;

use crate::{
    cursor::{protocol::connect, transport::TransportRegistry},
    store::RouteKind,
    Error, Result,
};

use super::{handlers, proxy};

pub(super) const BYTES_PATH: &str =
    "/aiserver.v1.BackgroundComposerService/GetBackgroundComposerArtifactBytes";
const MAX_REQUEST_BYTES: usize = 16 * 1024;
const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, PartialEq, Message)]
struct ArtifactRequest {
    #[prost(string, tag = "1")]
    conversation_id: String,
    #[prost(string, tag = "2")]
    absolute_path: String,
}

#[derive(Clone, PartialEq, Message)]
struct ArtifactBytes {
    #[prost(bytes, tag = "1")]
    content: Vec<u8>,
    #[prost(string, tag = "2")]
    content_type: String,
}

pub(super) async fn get_bytes(
    State(registry): State<TransportRegistry>,
    Extension(proxy): Extension<proxy::CursorProxy>,
    mut request: Request<Body>,
) -> Result<Response<Body>> {
    proxy::capture_request_deadline(&mut request);
    let (parts, body) = handlers::buffered(request, MAX_REQUEST_BYTES).await?;
    let artifact: ArtifactRequest = connect::decode_unary(&body)?;
    let route = registry
        .store()
        .conversation_route(&artifact.conversation_id)
        .await?;
    if !route.is_some_and(|route| route.route == RouteKind::Local) {
        return handlers::forward_unregistered(
            Extension(proxy),
            Request::from_parts(parts, Body::from(body)),
        )
        .await;
    }

    let local = parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|peer| peer.0.ip().is_loopback());
    if !local
        || parts.headers.contains_key(header::ORIGIN)
        || parts.headers.contains_key("sec-fetch-site")
    {
        return Err(Error::Protocol(
            "local Cursor screenshots require a native loopback request".into(),
        ));
    }
    let screenshot_root = std::env::temp_dir().join("cursor").join("screenshots");
    let artifact = read_screenshot(&screenshot_root, Path::new(&artifact.absolute_path)).await?;
    let mut response = connect::proto_response(&artifact);
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}

async fn read_screenshot(root: &Path, path: &Path) -> Result<ArtifactBytes> {
    let unavailable =
        || Error::Protocol("local Cursor screenshot is unavailable or unsupported".into());
    if !path.is_absolute() {
        return Err(unavailable());
    }
    let root = tokio::fs::canonicalize(root)
        .await
        .map_err(|_| unavailable())?;
    let path = tokio::fs::canonicalize(path)
        .await
        .map_err(|_| unavailable())?;
    if !path.starts_with(&root) {
        return Err(unavailable());
    }

    let mut options = tokio::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = options.open(&path).await.map_err(|_| unavailable())?;
    let metadata = file.metadata().await.map_err(|_| unavailable())?;
    if !metadata.is_file() || metadata.len() > MAX_IMAGE_BYTES {
        return Err(unavailable());
    }
    let mut content = Vec::new();
    file.take(MAX_IMAGE_BYTES + 1)
        .read_to_end(&mut content)
        .await
        .map_err(|_| unavailable())?;
    if content.len() as u64 > MAX_IMAGE_BYTES {
        return Err(unavailable());
    }
    let format = match image::guess_format(&content) {
        Ok(
            format @ (image::ImageFormat::Png
            | image::ImageFormat::Jpeg
            | image::ImageFormat::WebP
            | image::ImageFormat::Gif),
        ) => format,
        _ => return Err(unavailable()),
    };
    Ok(ArtifactBytes {
        content,
        content_type: format.to_mime_type().into(),
    })
}

#[cfg(test)]
#[path = "../../tests/unit/api/cursor/artifact.rs"]
mod tests;
