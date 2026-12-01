#![allow(dead_code)]
//! Shared helpers for integration tests.

use std::path::PathBuf;

/// Repo root (the directory holding `app/`), two levels above the workspace.
pub fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .expect("repo root")
}

/// `$VOICETRANS_MODELS_DIR`, else `<repo root>/build/models`.
pub fn models_dir() -> PathBuf {
    std::env::var_os("VOICETRANS_MODELS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root().join("build/models"))
}

/// `$VOICETRANS_ORT_LIB`, if set.
pub fn ort_lib() -> Option<PathBuf> {
    std::env::var_os("VOICETRANS_ORT_LIB").map(PathBuf::from)
}

/// Reads a model file or fails naming the fetch script.
pub fn read_model(rel: &str) -> Vec<u8> {
    let p = models_dir().join(rel);
    std::fs::read(&p).unwrap_or_else(|e| {
        panic!("missing model file {} ({e}); run scripts/fetch-models.sh", p.display())
    })
}
