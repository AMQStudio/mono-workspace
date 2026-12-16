//! Self-managed plugin configuration and state directory resolution for `plugin-workspace`.
//!
//! Reads `MONOHARNESS_PLUGIN_CONFIG` (auto-generating a commented default `workspace.toml`
//! on first run only when the env var is set and non-empty) and resolves persistent state
//! via `MONOHARNESS_PLUGIN_STATE_DIR` with fallback to `MONOHARNESS_BODY_STATE_DIR`.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use monoharness_body_kit::load_state_dir_from_env;
use serde::{Deserialize, Serialize};

use crate::pdf_config::PdfReaderConfig;

/// Environment variable pointing to the plugin's self-managed TOML config file.
pub const ENV_PLUGIN_CONFIG: &str = "MONOHARNESS_PLUGIN_CONFIG";

/// Environment variable pointing to the plugin's self-managed state directory.
pub const ENV_PLUGIN_STATE_DIR: &str = "MONOHARNESS_PLUGIN_STATE_DIR";

/// Environment variable toggled by Gateway when RBAC enforcement is active (`"1"`).
pub const ENV_RBAC_ENABLED: &str = "MONOHARNESS_RBAC_ENABLED";

/// Current schema version for `workspace.toml`.
pub const WORKSPACE_CONFIG_VERSION: u32 = 1;

/// Default maximum readable/writable file size in bytes (50 MiB).
pub const DEFAULT_MAX_FILE_BYTES: u64 = 52_428_800;

/// Default maximum `workspace.run` timeout in seconds.
pub const DEFAULT_TIMEOUT_SECS: u64 = 60;

/// Default hard upper bound (seconds) on per-call `timeout` in `workspace.run`.
pub const DEFAULT_MAX_TIMEOUT_SECS: u64 = 300;

/// Execution environment mode reported by `workspace.env_info` and capability descriptions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EnvironmentMode {
    #[default]
    Local,
    Sandbox,
}

impl EnvironmentMode {
    /// Returns the canonical lowercase string (`"local"` or `"sandbox"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Sandbox => "sandbox",
        }
    }
}

impl std::fmt::Display for EnvironmentMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Returns `true` if `name` matches a secret environment variable pattern or is
/// invalid as an environment variable name for `passthrough_env`.
#[must_use]
pub fn is_blocked_passthrough_env(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.contains('=')
        || trimmed.chars().any(|c| c.is_whitespace() || c == '\0')
    {
        return true;
    }
    let upper = trimmed.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "DATABASE_URL" | "PRIVATE_KEY" | "KEY" | "SECRET" | "TOKEN" | "PASSWORD"
    ) {
        return true;
    }
    for marker in ["_KEY", "_SECRET", "_TOKEN", "_PASSWORD"] {
        if upper.ends_with(marker) || upper.contains(&format!("{marker}_")) {
            return true;
        }
    }
    upper.contains("DATABASE_URL") || upper.contains("PRIVATE_KEY")
}

/// Default maximum stdout/stderr capture size per stream in bytes (64 KiB).
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 65_536;

/// Default per-actor disk quota in bytes (100 MiB).
pub const DEFAULT_QUOTA_BYTES: u64 = 104_857_600;

/// Returns the default per-role disk quota mapping in bytes.
#[must_use]
pub fn default_role_quotas() -> BTreeMap<String, u64> {
    BTreeMap::from([
        ("guest".to_owned(), 0),
        ("member".to_owned(), 1_073_741_824),
        ("trusted".to_owned(), 5_368_709_120),
        ("admin".to_owned(), 10_737_418_240),
    ])
}

/// Self-managed configuration loaded from `workspace.toml` (`MONOHARNESS_PLUGIN_CONFIG`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceConfig {
    pub version: u32,
    pub root: Option<String>,
    pub max_file_bytes: u64,
    pub timeout_secs: u64,
    pub max_timeout_secs: u64,
    pub max_output_bytes: usize,
    pub default_quota_bytes: u64,
    pub role_quotas: BTreeMap<String, u64>,
    pub run_enabled: bool,
    pub environment_mode: EnvironmentMode,
    pub extra_path: Vec<String>,
    pub passthrough_env: Vec<String>,
    /// Legacy toggle for the merged PDF capabilities (`pdf.*`). Accepted when
    /// parsing existing configs but no longer disables the PDF surface, which
    /// is always disclosed; the default remains `true`.
    pub pdf_enabled: bool,
    /// PDF RAG settings from the `[pdf]` section of `workspace.toml`.
    pub pdf: PdfReaderConfig,
}

impl Default for WorkspaceConfig {
    fn default() -> Self {
        Self {
            version: WORKSPACE_CONFIG_VERSION,
            root: None,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            max_timeout_secs: DEFAULT_MAX_TIMEOUT_SECS,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            default_quota_bytes: DEFAULT_QUOTA_BYTES,
            role_quotas: default_role_quotas(),
            run_enabled: true,
            environment_mode: EnvironmentMode::Local,
            extra_path: Vec::new(),
            passthrough_env: Vec::new(),
            pdf_enabled: true,
            pdf: PdfReaderConfig::default(),
        }
    }
}

impl WorkspaceConfig {
    /// Loads configuration from `MONOHARNESS_PLUGIN_CONFIG` if set and non-empty.
    ///
    /// - When `MONOHARNESS_PLUGIN_CONFIG` is unset or empty, returns [`Self::default()`] without
    ///   creating any files on disk (safe for offline conformance runs).
    /// - When set to a non-existent path, creates parent directories, writes a commented
    ///   default `workspace.toml`, and returns [`Self::default()`].
    /// - When the file exists, parses and returns the configured settings.
    pub fn load_or_init_from_env() -> Result<Self, String> {
        let Some(raw) = env::var_os(ENV_PLUGIN_CONFIG) else {
            return Ok(Self::default());
        };
        let path_str = raw.to_string_lossy();
        let trimmed = path_str.trim();
        if trimmed.is_empty() {
            return Ok(Self::default());
        }
        Self::load_or_init_from_path(Path::new(trimmed))
    }

    /// Loads configuration from `path`, creating a commented default file if it does not exist.
    pub fn load_or_init_from_path(path: &Path) -> Result<Self, String> {
        if !path.exists() {
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent).map_err(|e| {
                    format!(
                        "failed to create plugin config parent directory '{}': {e}",
                        parent.display()
                    )
                })?;
            }
            let defaults = Self::default();
            fs::write(path, defaults.to_toml_string()).map_err(|e| {
                format!(
                    "failed to write default workspace plugin config '{}': {e}",
                    path.display()
                )
            })?;
            return Ok(defaults);
        }

        let content = fs::read_to_string(path).map_err(|e| {
            format!(
                "failed to read workspace plugin config '{}': {e}",
                path.display()
            )
        })?;
        Self::from_toml_str(&content).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Parses a `workspace.toml` document into [`WorkspaceConfig`].
    pub fn from_toml_str(input: &str) -> Result<Self, String> {
        let mut cfg: Self =
            toml::from_str(input).map_err(|e| format!("invalid TOML config: {e}"))?;
        if cfg.version == 0 || cfg.version > WORKSPACE_CONFIG_VERSION {
            return Err(format!(
                "unsupported config version {} (expected 1)",
                cfg.version
            ));
        }
        if let Some(ref root) = cfg.root
            && root.trim().is_empty()
        {
            cfg.root = None;
        }
        if cfg.timeout_secs == 0 {
            cfg.timeout_secs = 1;
        }
        if cfg.max_timeout_secs < cfg.timeout_secs {
            cfg.max_timeout_secs = cfg.timeout_secs;
        }
        if cfg.max_output_bytes == 0 {
            cfg.max_output_bytes = DEFAULT_MAX_OUTPUT_BYTES;
        }
        cfg.extra_path = cfg
            .extra_path
            .into_iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        let mut cleaned_passthrough = Vec::with_capacity(cfg.passthrough_env.len());
        for raw_name in cfg.passthrough_env {
            let trimmed = raw_name.trim();
            if trimmed.is_empty() {
                continue;
            }
            if is_blocked_passthrough_env(trimmed) {
                return Err(format!(
                    "passthrough_env rejects secret or invalid env var '{trimmed}'"
                ));
            }
            if !cleaned_passthrough
                .iter()
                .any(|existing| existing == trimmed)
            {
                cleaned_passthrough.push(trimmed.to_owned());
            }
        }
        cfg.passthrough_env = cleaned_passthrough;
        cfg.pdf
            .validate()
            .map_err(|e| format!("invalid [pdf] section: {e}"))?;
        cfg.pdf.embed_endpoint = cfg
            .pdf
            .embed_endpoint
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        Ok(cfg)
    }

    /// Renders a clean, well-commented TOML representation of this config.
    #[must_use]
    pub fn to_toml_string(&self) -> String {
        let root_line = match self.root.as_deref() {
            Some(r) if !r.trim().is_empty() => format!("root = {}", format_toml_string(r)),
            _ => "# root = \"/var/lib/monoharness/workspaces\"".to_owned(),
        };
        let mut role_lines = String::new();
        for (role, quota) in &self.role_quotas {
            role_lines.push_str(&format!("{role} = {quota}\n"));
        }
        let extra_path_toml = format_toml_string_array(&self.extra_path);
        let passthrough_env_toml = format_toml_string_array(&self.passthrough_env);
        format!(
            "# MonoHarness Workspace plugin configuration (self-managed)\n\
             version = {}\n\n\
             # Optional override for the workspace root directory\n\
             # (defaults to <MONOHARNESS_PLUGIN_STATE_DIR>/workspaces or temp dir)\n\
             {}\n\n\
             # Execution environment mode (\"local\" or \"sandbox\")\n\
             environment_mode = {}\n\n\
             # Maximum file size allowed for workspace.read / write / edit / grep (bytes)\n\
             max_file_bytes = {}\n\n\
             # Default command timeout for workspace.run (seconds)\n\
             timeout_secs = {}\n\n\
             # Maximum per-call timeout allowed for workspace.run (seconds)\n\
             max_timeout_secs = {}\n\n\
             # Maximum captured stdout/stderr bytes per stream for workspace.run\n\
             max_output_bytes = {}\n\n\
             # Default per-actor recursive directory disk quota when RBAC is inactive (bytes)\n\
             default_quota_bytes = {}\n\n\
             # Enable or disable workspace.run command execution\n\
             run_enabled = {}\n\n\
             # Additional directories appended to PATH in workspace.run\n\
             extra_path = {}\n\n\
             # Explicit allowlist of non-secret env vars forwarded into workspace.run\n\
             passthrough_env = {}\n\n\
             # Enable or disable the merged PDF capabilities (pdf.*)\n\
             pdf_enabled = {}\n\n\
             # Per-role disk quotas enforced when MONOHARNESS_RBAC_ENABLED=1 (bytes)\n\
             [role_quotas]\n\
             {}\n\n\
             # PDF RAG settings (merged distribution; canonical config is this file)\n\
             [pdf]\n\
             version = {}\n\
             chunk_chars = {}\n\
             chunk_overlap_chars = {}\n\
             default_top_k = {}\n\
             max_top_k = {}\n\
             max_pages_per_read = {}\n\
             embed_endpoint = {}\n\
             rrf_k = {}\n\
             bm25_k1 = {}\n\
             bm25_b = {}\n",
            self.version,
            root_line,
            format_toml_string(self.environment_mode.as_str()),
            self.max_file_bytes,
            self.timeout_secs,
            self.max_timeout_secs,
            self.max_output_bytes,
            self.default_quota_bytes,
            self.run_enabled,
            extra_path_toml,
            passthrough_env_toml,
            self.pdf_enabled,
            role_lines,
            self.pdf.version,
            self.pdf.chunk_chars,
            self.pdf.chunk_overlap_chars,
            self.pdf.default_top_k,
            self.pdf.max_top_k,
            self.pdf.max_pages_per_read,
            match self.pdf.embed_endpoint.as_deref() {
                Some(ep) if !ep.trim().is_empty() => format_toml_string(ep),
                _ => "\"\"".to_owned(),
            },
            self.pdf.rrf_k,
            self.pdf.bm25_k1,
            self.pdf.bm25_b,
        )
    }

    /// Resolves the root directory under which per-actor sandboxes live.
    #[must_use]
    pub fn resolve_workspace_root(&self) -> PathBuf {
        if let Some(ref custom) = self.root {
            let trimmed = custom.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        }
        if let Some(state_dir) = resolve_state_dir_from_env() {
            return state_dir.join("workspaces");
        }
        env::temp_dir().join("monoharness-workspaces")
    }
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

/// Returns `true` if `MONOHARNESS_RBAC_ENABLED` is `"1"`.
#[must_use]
pub fn is_rbac_enabled_from_env() -> bool {
    env::var(ENV_RBAC_ENABLED).ok().as_deref() == Some("1")
}

fn format_toml_string_array(items: &[String]) -> String {
    if items.is_empty() {
        return "[]".to_owned();
    }
    let inner: Vec<String> = items.iter().map(|s| format_toml_string(s)).collect();
    format!("[{}]", inner.join(", "))
}

fn format_toml_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn toml_roundtrip_with_comments_and_role_quotas() {
        let mut cfg = WorkspaceConfig {
            version: 1,
            root: Some("/tmp/ws-test".to_owned()),
            max_file_bytes: 512_000,
            timeout_secs: 30,
            max_timeout_secs: 240,
            max_output_bytes: 16_384,
            default_quota_bytes: 2_000_000,
            role_quotas: default_role_quotas(),
            run_enabled: false,
            environment_mode: EnvironmentMode::Sandbox,
            extra_path: vec![
                "/opt/tools/bin".to_owned(),
                "/usr/local/custom/bin".to_owned(),
            ],
            passthrough_env: vec!["HTTP_PROXY".to_owned(), "HTTPS_PROXY".to_owned()],
            pdf_enabled: false,
            pdf: PdfReaderConfig::default(),
        };
        cfg.role_quotas.insert("vip".to_owned(), 99_999);
        let rendered = cfg.to_toml_string();
        let parsed = WorkspaceConfig::from_toml_str(&rendered).unwrap();
        assert_eq!(parsed, cfg);
    }

    #[test]
    fn environment_mode_and_timeout_clamping() {
        let defaults = WorkspaceConfig::from_toml_str("").unwrap();
        assert_eq!(defaults.environment_mode, EnvironmentMode::Local);
        assert_eq!(defaults.max_timeout_secs, DEFAULT_MAX_TIMEOUT_SECS);
        assert!(defaults.extra_path.is_empty());
        assert!(defaults.passthrough_env.is_empty());

        let sandbox_cfg = WorkspaceConfig::from_toml_str(
            "environment_mode = \"sandbox\"\ntimeout_secs = 0\nmax_timeout_secs = 0\n",
        )
        .unwrap();
        assert_eq!(sandbox_cfg.environment_mode, EnvironmentMode::Sandbox);
        assert_eq!(sandbox_cfg.timeout_secs, 1);
        assert_eq!(sandbox_cfg.max_timeout_secs, 1);

        let clamped_to_timeout =
            WorkspaceConfig::from_toml_str("timeout_secs = 420\nmax_timeout_secs = 120\n").unwrap();
        assert_eq!(clamped_to_timeout.timeout_secs, 420);
        assert_eq!(clamped_to_timeout.max_timeout_secs, 420);
    }

    #[test]
    fn passthrough_env_allows_safe_vars_and_blocks_secrets() {
        let safe_cfg = WorkspaceConfig::from_toml_str(
            "extra_path = [\" /opt/bin \", \"\"]\n\
             passthrough_env = [\"HTTP_PROXY\", \"HTTPS_PROXY\", \"NO_PROXY\", \"REMOTION_CHROME_EXECUTABLE\", \"PUPPETEER_SKIP_DOWNLOAD\"]\n",
        )
        .unwrap();
        assert_eq!(safe_cfg.extra_path, vec!["/opt/bin"]);
        assert_eq!(
            safe_cfg.passthrough_env,
            vec![
                "HTTP_PROXY",
                "HTTPS_PROXY",
                "NO_PROXY",
                "REMOTION_CHROME_EXECUTABLE",
                "PUPPETEER_SKIP_DOWNLOAD",
            ]
        );

        for secret in [
            "OPENAI_API_KEY",
            "API_KEY",
            "JWT_SECRET",
            "GITHUB_TOKEN",
            "DB_PASSWORD",
            "DATABASE_URL",
            "PRIVATE_KEY",
            "SSH_PRIVATE_KEY",
            "openrouter_api_key",
            "KEY",
            "SECRET",
            "TOKEN",
            "PASSWORD",
            "BAD=VAR",
        ] {
            assert!(
                is_blocked_passthrough_env(secret),
                "expected {secret} to be blocked"
            );
            let toml = format!("passthrough_env = [\"{secret}\"]\n");
            let err = WorkspaceConfig::from_toml_str(&toml).unwrap_err();
            assert!(
                err.contains("passthrough_env rejects"),
                "unexpected error for {secret}: {err}"
            );
        }
    }

    #[test]
    fn toml_rejects_unsupported_version() {
        let err = WorkspaceConfig::from_toml_str("version = 99\n").unwrap_err();
        assert!(err.contains("unsupported config version 99"));
    }

    #[test]
    fn load_or_init_from_path_creates_default_then_reloads_edits() {
        let tmp = TempDir::new().unwrap();
        let cfg_path = tmp.path().join("nested").join("workspace.toml");
        assert!(!cfg_path.exists());

        let initial = WorkspaceConfig::load_or_init_from_path(&cfg_path).unwrap();
        assert_eq!(initial, WorkspaceConfig::default());
        assert!(cfg_path.exists());

        let custom = "version = 1\nmax_file_bytes = 4096\nrun_enabled = false\n[role_quotas]\nguest = 0\nmember = 8192\n";
        fs::write(&cfg_path, custom).unwrap();

        let reloaded = WorkspaceConfig::load_or_init_from_path(&cfg_path).unwrap();
        assert_eq!(reloaded.max_file_bytes, 4096);
        assert!(!reloaded.run_enabled);
        assert_eq!(reloaded.role_quotas.get("guest"), Some(&0));
        assert_eq!(reloaded.role_quotas.get("member"), Some(&8192));
    }
}
