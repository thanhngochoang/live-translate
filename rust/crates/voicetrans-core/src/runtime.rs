//! Once-per-process ONNX Runtime environment, loaded from a dynamic library.

use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use ort::environment::Environment;

use crate::error::CoreError;

static ENV: OnceLock<Arc<Environment>> = OnceLock::new();
static INIT_LOCK: Mutex<()> = Mutex::new(());

/// Loads ONNX Runtime from `ort_lib` and returns the shared environment.
///
/// The first successful call wins; later calls return the same environment and
/// ignore their path. A failed call can be retried with another path.
pub fn init(ort_lib: &Path) -> Result<Arc<Environment>, CoreError> {
    if let Some(env) = ENV.get() {
        return Ok(env.clone());
    }
    let _guard = INIT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(env) = ENV.get() {
        return Ok(env.clone());
    }
    let env = ort::init_from(ort_lib)
        .map_err(|e| CoreError::Runtime(format!("load {}: {e}", ort_lib.display())))?
        .with_name("voicetrans")
        .build()
        .map_err(|e| CoreError::Runtime(e.to_string()))?;
    Ok(ENV.get_or_init(|| Arc::new(env)).clone())
}
