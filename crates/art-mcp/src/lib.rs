//! Dual-mode stdio MCP server:
//! - Mode A (`--space <id> --client <name>`): clean 8-tool v2 surface.
//! - Mode B (`--agent <id>`): exact 6-tool legacy surface for `financial-pa`.

pub mod legacy;
pub mod v2;

use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use art_core::{ArtError, ArtResult};
use rmcp::{Json, ServerHandler, ServiceExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub use legacy::ArtLegacyMcpServer;
pub use v2::ArtV2McpServer;

/// Stable object-shaped MCP result accepted by strict MCP clients.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ToolOutput {
    #[serde(flatten)]
    pub fields: BTreeMap<String, Value>,
}

impl ToolOutput {
    pub fn from_value(value: Value) -> Result<Self, String> {
        let Value::Object(fields) = value else {
            return Err(tool_error(ArtError::Internal(
                "tool output must be a JSON object".into(),
            )));
        };
        Ok(Self {
            fields: fields.into_iter().collect(),
        })
    }
}

pub fn json_ok(value: Value) -> Result<Json<ToolOutput>, String> {
    Ok(Json(ToolOutput::from_value(value)?))
}

#[allow(clippy::needless_pass_by_value)]
pub fn tool_error(error: ArtError) -> String {
    json!({
        "schema": "art.error.v1",
        "code": error.code(),
        "message": error.to_string(),
        "retryable": error.retryable(),
        "details": {}
    })
    .to_string()
}

pub async fn serve_stdio<S>(server: S, shutting_down: Arc<AtomicBool>) -> ArtResult<()>
where
    S: ServerHandler + Send + Sync + 'static,
{
    let service = server
        .serve(rmcp::transport::stdio())
        .await
        .map_err(|e| ArtError::Internal(e.to_string()))?;
    let cancellation = service.cancellation_token();
    let mut waiter = tokio::spawn(async move { service.waiting().await });
    tokio::select! {
        result = &mut waiter => {
            result
                .map_err(|e| ArtError::Internal(e.to_string()))?
                .map_err(|e| ArtError::Internal(e.to_string()))?;
            Ok(())
        }
        sig = shutdown_signal() => {
            sig?;
            shutting_down.store(true, Ordering::Release);
            cancellation.cancel();
            let _ = tokio::time::timeout(std::time::Duration::from_secs(3), &mut waiter).await;
            Err(ArtError::ShuttingDown)
        }
    }
}

#[cfg(unix)]
async fn shutdown_signal() -> ArtResult<()> {
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|e| ArtError::Io(e.to_string()))?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => result.map_err(|e| ArtError::Io(e.to_string())),
        _ = terminate.recv() => Ok(()),
    }
}

#[cfg(not(unix))]
async fn shutdown_signal() -> ArtResult<()> {
    tokio::signal::ctrl_c()
        .await
        .map_err(|e| ArtError::Io(e.to_string()))
}
