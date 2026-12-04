//! Exposes Cursor services outside the Agent loop.

pub mod account;
pub mod analytics;
pub mod commit_message;
pub mod compatibility;
pub mod knowledge;
pub mod model_catalog;
pub mod official_error;
pub mod server_config;
pub mod tab;

const LOCAL_REQUEST_LIMIT: usize = 1024 * 1024;

async fn consume_local_request_body(request: axum::extract::Request) -> crate::Result<()> {
    axum::body::to_bytes(request.into_body(), LOCAL_REQUEST_LIMIT)
        .await
        .map_err(|error| crate::Error::Protocol(format!("cannot read request body: {error}")))?;
    Ok(())
}
