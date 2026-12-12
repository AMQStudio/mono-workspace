//! PDF configuration for the `[pdf]` section of `workspace.toml` (canonical config for the
//! merged `plugin-workspace` distribution; there is no standalone `pdf-reader.toml`).
//! The embedding endpoint may still be overridden via `MONOHARNESS_EMBED_ENDPOINT`.

use std::env;
use std::path::PathBuf;

use monoharness_body_kit::load_state_dir_from_env;
use serde::{Deserialize, Serialize};

/// Environment variable pointing to the plugin's self-managed TOML config file.
pub const ENV_PLUGIN_CONFIG: &str = "MONOHARNESS_PLUGIN_CONFIG";

/// Environment variable pointing to the plugin's self-managed state directory.
pub const ENV_PLUGIN_STATE_DIR: &str = "MONOHARNESS_PLUGIN_STATE_DIR";

/// Environment variable overriding the optional local embedding HTTP sidecar endpoint.
pub const ENV_EMBED_ENDPOINT: &str = "MONOHARNESS_EMBED_ENDPOINT";

/// Current schema version for the `[pdf]` section.
pub const PDF_READER_CONFIG_VERSION: u32 = 1;

/// Default maximum characters per indexed chunk.
pub const DEFAULT_CHUNK_CHARS: usize = 900;

/// Default character overlap between consecutive chunks on a page.
pub const DEFAULT_CHUNK_OVERLAP_CHARS: usize = 150;

/// Default number of search hits returned when `top_k` is omitted.
pub const DEFAULT_TOP_K: usize = 5;

/// Hard upper bound on `top_k` returned by `pdf.search`.
pub const DEFAULT_MAX_TOP_K: usize = 20;

/// Hard upper bound on pages returned per `pdf.read_page` invocation.
pub const DEFAULT_MAX_PAGES_PER_READ: usize = 5;

/// Default Reciprocal Rank Fusion constant `k`.
pub const DEFAULT_RRF_K: f64 = 60.0;

/// Default BM25 term-frequency saturation parameter `k1`.
pub const DEFAULT_BM25_K1: f64 = 1.5;

/// Default BM25 document-length normalization parameter `b`.
pub const DEFAULT_BM25_B: f64 = 0.75;

/// PDF configuration loaded from the `[pdf]` section of `workspace.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PdfReaderConfig {
    pub version: u32,
    pub chunk_chars: usize,
    pub chunk_overlap_chars: usize,
    pub default_top_k: usize,
    pub max_top_k: usize,
    pub max_pages_per_read: usize,
    pub embed_endpoint: Option<String>,
    pub rrf_k: f64,
    pub bm25_k1: f64,
    pub bm25_b: f64,
}

impl Default for PdfReaderConfig {
    fn default() -> Self {
        Self {
            version: PDF_READER_CONFIG_VERSION,
            chunk_chars: DEFAULT_CHUNK_CHARS,
            chunk_overlap_chars: DEFAULT_CHUNK_OVERLAP_CHARS,
            default_top_k: DEFAULT_TOP_K,
            max_top_k: DEFAULT_MAX_TOP_K,
            max_pages_per_read: DEFAULT_MAX_PAGES_PER_READ,
            embed_endpoint: None,
            rrf_k: DEFAULT_RRF_K,
            bm25_k1: DEFAULT_BM25_K1,
            bm25_b: DEFAULT_BM25_B,
        }
    }
}

impl PdfReaderConfig {
    /// Validates configuration bounds (used for the `[pdf]` section of `workspace.toml`).
    pub fn validate(&self) -> Result<(), String> {
        if self.version == 0 || self.version > PDF_READER_CONFIG_VERSION {
            return Err(format!(
                "unsupported pdf config version {} (expected 1)",
                self.version
            ));
        }
        if self.chunk_chars == 0 {
            return Err("pdf.chunk_chars must be >= 1".to_owned());
        }
        if self.default_top_k == 0 {
            return Err("pdf.default_top_k must be >= 1".to_owned());
        }
        if self.max_top_k == 0 {
            return Err("pdf.max_top_k must be >= 1".to_owned());
        }
        if self.max_pages_per_read == 0 {
            return Err("pdf.max_pages_per_read must be >= 1".to_owned());
        }
        if !self.rrf_k.is_finite() || self.rrf_k <= 0.0 {
            return Err("pdf.rrf_k must be a positive finite number".to_owned());
        }
        if !self.bm25_k1.is_finite() || self.bm25_k1 < 0.0 {
            return Err("pdf.bm25_k1 must be a non-negative finite number".to_owned());
        }
        if !self.bm25_b.is_finite() || !(0.0..=1.0).contains(&self.bm25_b) {
            return Err("pdf.bm25_b must be between 0.0 and 1.0".to_owned());
        }
        Ok(())
    }

    /// Parses a standalone PDF TOML document into [`PdfReaderConfig`] and validates bounds.
    pub fn from_toml_str(input: &str) -> Result<Self, String> {
        let mut cfg: Self =
            toml::from_str(input).map_err(|e| format!("invalid pdf TOML config: {e}"))?;

        cfg.validate()?;

        cfg.embed_endpoint = cfg
            .embed_endpoint
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());

        Ok(cfg)
    }

    /// Returns the effective embedding sidecar endpoint URL, checking `MONOHARNESS_EMBED_ENDPOINT`
    /// first and falling back to `self.embed_endpoint`.
    #[must_use]
    pub fn resolved_embed_endpoint(&self) -> Option<String> {
        load_embed_endpoint_from_env().or_else(|| {
            self.embed_endpoint
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        })
    }
}

/// Reads `MONOHARNESS_EMBED_ENDPOINT` if set and non-empty.
#[must_use]
pub fn load_embed_endpoint_from_env() -> Option<String> {
    env::var_os(ENV_EMBED_ENDPOINT)
        .map(|v| v.to_string_lossy().trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// Resolves the state directory from `MONOHARNESS_PLUGIN_STATE_DIR` first,
/// falling back to `MONOHARNESS_BODY_STATE_DIR`.
#[must_use]
pub fn resolve_state_dir_from_env() -> Option<PathBuf> {
    env::var_os(ENV_PLUGIN_STATE_DIR)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(load_state_dir_from_env)
}

