//! Error type shared by the offline translation core.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    /// A model file is missing, unreadable or malformed.
    #[error("model files: {0}")]
    ModelFiles(String),
    /// ONNX Runtime could not be loaded or a session could not be created.
    #[error("runtime: {0}")]
    Runtime(String),
    /// A model run failed.
    #[error("inference: {0}")]
    Inference(String),
    /// The engine or its worker was closed.
    #[error("closed")]
    Closed,
    /// A bug or a caught panic.
    #[error("internal: {0}")]
    Internal(String),
}
