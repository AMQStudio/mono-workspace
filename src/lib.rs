//! `plugin-workspace`: Sandboxed per-actor workspace Waist-2 capability plugin, with the
//! PDF RAG capabilities (`pdf.*`) merged in as the same distribution's canonical PDF support.
//!
//! Declares `workspace.read`, `workspace.write`, `workspace.edit`, `workspace.grep`,
//! `workspace.glob`, bounded `workspace.run`, and workspace-owned `artifact.list`,
//! `artifact.get`, `artifact.write`, `artifact.version` under `cap:workspace`, enforcing strict
//! per-actor path containment, symlink escape rejection, binary text guards, file-size
//! limits, and optional RBAC role quotas. It also always serves
//! `pdf.index`, `pdf.search`, `pdf.read_page`, `pdf.list`, and `pdf.delete` under the same
//! place, with PDF state (`pdf_rag_index.json`) in the workspace state directory. There is
//! no standalone `plugin-pdf-reader` body, config file, plugin id, or state path.

#![forbid(unsafe_code)]

pub mod artifacts;
mod bg;
pub mod config;
pub mod pdf_body;
pub mod pdf_config;
pub mod pdf_rag;
pub mod sandbox;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use monoharness_body_kit::{capability_schema_hash, make_refused_receipt, make_terminal_receipt};
use monoharness_body_sdk::{
    ActionCancelParams, ActionCancelResult, ActionExecuteParams, ActionExecuteResult, ActionId,
    ApprovalResolveParams, ApprovalResolveResult, Audience, BodyDiscoverParams, BodyDiscoverResult,
    BodyHandler, BodyId, CURRENT_PROTOCOL_VERSION, CapabilityDescriptor, CapabilityFlags,
    CapabilityId, MetaValue, PerceptEmitParams, PerceptEmitResult, PlaceId, ReceiptOutcome,
    TerminationReason, Time, Waist2Error, sort_capabilities,
};
use regex::Regex;
use serde_json::{Value, json};

pub use artifacts::{Artifact, ArtifactBundleFile, ArtifactVersion};
pub use config::{
    EnvironmentMode, WorkspaceConfig, is_blocked_passthrough_env, is_rbac_enabled_from_env,
    resolve_state_dir_from_env,
};
pub use pdf_body::{PdfBlobResolver, PdfReaderBody};
pub use pdf_config::PdfReaderConfig;
use sandbox::{
    SandboxError, TRANSIENT_CACHE_DIRS, check_write_limits, display_relative,
    effective_quota_bytes, ensure_actor_root, infer_mime_type, metadata_modified_ms,
    recursive_dir_bytes_excluding, resolve_actor_key, resolve_in_sandbox, validate_utf8_text,
    write_atomic,
};

/// Default Waist-2 body identifier for `plugin-workspace`.
pub const DEFAULT_BODY_ID: &str = "plugin-workspace";

/// Default Waist-2 place declared by `plugin-workspace`.
pub const DEFAULT_PLACE_ID: &str = "cap:workspace";

const DEFAULT_READ_OFFSET: usize = 0;
const DEFAULT_READ_LIMIT: usize = 400;
const MAX_READ_LIMIT: usize = 2000;
const DEFAULT_GREP_LIMIT: usize = 100;
const MAX_GREP_LIMIT: usize = 1000;
const MAX_GREP_LINE_CHARS: usize = 400;
const DEFAULT_GLOB_LIMIT: usize = 200;
const MAX_GLOB_LIMIT: usize = 1000;
const SAFE_PATH_ENV: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
const RUNTIME_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a command gets to clean up between the polite and the forced signal.
const TERMINATION_GRACE: Duration = Duration::from_millis(100);

/// Runtime tool discovered on the effective `PATH` during plugin startup.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DetectedRuntime {
    pub name: String,
    pub path: String,
    pub version: String,
}

/// Waist-2 capability body providing isolated per-actor workspaces.
pub struct WorkspaceBody {
    body_id: BodyId,
    place: PlaceId,
    config: WorkspaceConfig,
    workspace_root: PathBuf,
    effective_path: String,
    detected_runtimes: Vec<DetectedRuntime>,
    rbac_enabled: bool,
    held_actions: HashSet<ActionId>,
    clock_now_ms: u64,
    blob_resolver: Option<Arc<dyn PdfBlobResolver>>,
    bg_jobs: Arc<bg::BgJobManager>,
}

impl Default for WorkspaceBody {
    fn default() -> Self {
        Self::with_config(WorkspaceConfig::default())
    }
}

impl WorkspaceBody {
    /// Creates a [`WorkspaceBody`] using `config`, resolving `workspace_root` and `rbac_enabled`
    /// from configuration/environment and probing runtimes on effective `PATH` once at startup.
    #[must_use]
    pub fn with_config(config: WorkspaceConfig) -> Self {
        let workspace_root = config.resolve_workspace_root();
        let effective_path = build_effective_path(&config.extra_path);
        let detected_runtimes = probe_runtimes(&effective_path);
        let rbac_enabled = is_rbac_enabled_from_env();
        Self {
            body_id: BodyId::new(DEFAULT_BODY_ID),
            place: PlaceId::new(DEFAULT_PLACE_ID),
            config,
            workspace_root,
            effective_path,
            detected_runtimes,
            rbac_enabled,
            held_actions: HashSet::new(),
            clock_now_ms: 0,
            blob_resolver: None,
            bg_jobs: Arc::new(bg::BgJobManager::default()),
        }
    }

    /// Returns a function that cancels a running action from another thread, so a cancel takes
    /// effect while the body is still busy with that action.
    pub fn action_canceller(&self) -> impl Fn(&str) + Send + 'static {
        let jobs = Arc::clone(&self.bg_jobs);
        move |action_id| jobs.cancel_action(action_id)
    }

    /// Terminates any running background commands owned by this workspace body.
    pub fn shutdown_bg_jobs(&self) {
        self.bg_jobs.shutdown_all();
    }

    /// Returns the static capability IDs exposed by `WorkspaceBody`.
    #[must_use]
    pub fn capability_ids(&self) -> Vec<&'static str> {
        vec![
            "artifact.list",
            "artifact.get",
            "artifact.write",
            "artifact.version",
            "artifact.rename",
            "artifact.pin",
            "artifact.delete",
            "artifact.preview_info",
            "workspace.stage_blob",
            "workspace.export_blob",
            "workspace.read",
            "workspace.write",
            "workspace.edit",
            "workspace.grep",
            "workspace.glob",
            "workspace.list_dir",
            "workspace.mkdir",
            "workspace.rename",
            "workspace.delete",
            "workspace.read_binary",
            "workspace.write_binary",
            "workspace.env_info",
            "workspace.bg_status",
            "workspace.bg_kill",
            "workspace.run",
        ]
    }

    /// Serves a Waist-2 `blob/get` request for a workspace file or artifact handle.
    ///
    /// Supported handle formats:
    /// - `ws/<actor_key>/<relative_path>`: reads a regular file inside the actor's sandbox.
    /// - `artifact/<actor_key>/<artifact_id>`: reads the artifact's UTF-8 content bytes.
    pub fn handle_blob_get(
        &self,
        params: &monoharness_body_sdk::BlobGetParams,
    ) -> Result<monoharness_body_sdk::BlobGetResult, Waist2Error> {
        self.handle_blob_get_with_mime(params).map(|(res, _)| res)
    }

    /// Serves a Waist-2 `blob/get` request and also returns the inferred MIME type.
    pub fn handle_blob_get_with_mime(
        &self,
        params: &monoharness_body_sdk::BlobGetParams,
    ) -> Result<(monoharness_body_sdk::BlobGetResult, String), Waist2Error> {
        use monoharness_body_sdk::{BlobGetResult, OpaquePayload, sha256_hex};

        let handle = params.blob_ref.trim();
        let (bytes, mime) = if let Some(rest) = handle.strip_prefix("ws/") {
            let (raw_actor, rel_path) = rest.split_once('/').ok_or_else(|| {
                Waist2Error::invalid_receipt_transition(format!(
                    "invalid workspace blob handle '{handle}'"
                ))
            })?;
            let actor_key = sandbox::sanitize_actor_key(raw_actor);
            let actor_root = self.workspace_root.join(&actor_key);
            if !actor_root.is_dir() {
                return Err(Waist2Error::invalid_receipt_transition(format!(
                    "blob '{handle}' not found"
                )));
            }
            let target = resolve_in_sandbox(&actor_root, rel_path).map_err(|e| {
                Waist2Error::invalid_receipt_transition(format!(
                    "invalid blob path '{handle}': {e}"
                ))
            })?;
            let meta = fs::symlink_metadata(&target).map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    Waist2Error::invalid_receipt_transition(format!("blob '{handle}' not found"))
                } else {
                    Waist2Error::invalid_receipt_transition(format!(
                        "failed to stat blob '{handle}': {e}"
                    ))
                }
            })?;
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(Waist2Error::invalid_receipt_transition(format!(
                    "blob '{handle}' is not a regular file"
                )));
            }
            if meta.len() > self.config.max_file_bytes {
                return Err(Waist2Error::invalid_receipt_transition(format!(
                    "blob '{handle}' exceeds max_file_bytes ({} > {})",
                    meta.len(),
                    self.config.max_file_bytes
                )));
            }
            let bytes = fs::read(&target).map_err(|e| {
                Waist2Error::invalid_receipt_transition(format!(
                    "failed to read blob '{handle}': {e}"
                ))
            })?;
            let mime = sandbox::infer_mime_type(rel_path).to_owned();
            (bytes, mime)
        } else if let Some(rest) = handle.strip_prefix("artifact/") {
            let (raw_actor, raw_id) = rest.split_once('/').ok_or_else(|| {
                Waist2Error::invalid_receipt_transition(format!(
                    "invalid artifact blob handle '{handle}'"
                ))
            })?;
            let actor_key = sandbox::sanitize_actor_key(raw_actor);
            let actor_root = self.workspace_root.join(&actor_key);
            if !actor_root.is_dir() {
                return Err(Waist2Error::invalid_receipt_transition(format!(
                    "blob '{handle}' not found"
                )));
            }
            let art_json = artifacts::get_artifact(
                &actor_root,
                &json!({ "id": raw_id }),
                self.config.max_file_bytes,
            )
            .map_err(|e| Waist2Error::invalid_receipt_transition(e.detail))?;
            let content = art_json
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let mime = art_json
                .get("mime_type")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("text/plain")
                .to_owned();
            (content.as_bytes().to_vec(), mime)
        } else {
            return Err(Waist2Error::invalid_receipt_transition(format!(
                "unsupported blob handle '{handle}'"
            )));
        };

        let actual_sha = sha256_hex(&bytes);
        if let Some(expected) = params.expected_sha256.as_deref()
            && !actual_sha.eq_ignore_ascii_case(expected)
        {
            return Err(Waist2Error::hash_mismatch(expected, &actual_sha));
        }

        Ok((
            BlobGetResult {
                blob_ref: handle.to_owned(),
                sha256: actual_sha,
                byte_len: bytes.len() as u64,
                bytes: Some(OpaquePayload::from_bytes(bytes)),
            },
            mime,
        ))
    }

    /// Handles a subscribed host lifecycle event (e.g. `session.deleted`).
    pub fn handle_event(&self, event: &str, payload: &Value) -> Result<Value, String> {
        if event != "session.deleted" {
            return Ok(json!({ "ok": true, "ignored": true, "event": event }));
        }
        let place = payload
            .get("place")
            .or_else(|| payload.get("session_place"))
            .or_else(|| payload.get("session_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                "session.deleted requires non-empty 'place' or 'session_place'".to_owned()
            })?;

        let soul_id_filter = payload
            .get("soul_id")
            .or_else(|| payload.get("actor_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        // Scan all actor directories under workspace_root because artifact.write keys
        // directories by resolved actor/audience, which may differ from `soul_id`.
        let actor_roots: Vec<PathBuf> = if self.workspace_root.is_dir() {
            fs::read_dir(&self.workspace_root)
                .map_err(|e| format!("failed to scan workspace root: {e}"))?
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|p| p.is_dir())
                .collect()
        } else {
            Vec::new()
        };

        let mut deleted_ids = Vec::new();
        for actor_root in actor_roots {
            let ids = artifacts::delete_session_artifacts(
                &actor_root,
                place,
                soul_id_filter,
                self.config.max_file_bytes,
            )
            .map_err(|e| e.detail)?;
            deleted_ids.extend(ids);
        }

        let deleted = deleted_ids.len();
        Ok(json!({
            "ok": true,
            "event": event,
            "place": place,
            "deleted": deleted,
            "deleted_ids": deleted_ids,
        }))
    }

    /// Registers the callback invoked when a background job (`bg: true` or promoted
    /// after the 10s auto-bg window) finishes, with a `bg_job_completed` payload the
    /// caller forwards as a Waist-2 percept to the originating place.
    pub fn set_bg_completion_hook(&self, hook: bg::CompletionHook) {
        self.bg_jobs.set_completion_hook(hook);
    }

    /// Attaches a Gateway `blob/get` resolver so `workspace.stage_blob` can materialize
    /// uploaded non-PDF attachments inside the actor's sandbox directory.
    #[must_use]
    pub fn with_blob_resolver(mut self, resolver: Arc<dyn PdfBlobResolver>) -> Self {
        self.blob_resolver = Some(resolver);
        self
    }

    /// Overrides the body identifier.
    #[must_use]
    pub fn with_body_id(mut self, body_id: BodyId) -> Self {
        self.body_id = body_id;
        self
    }

    /// Overrides the declared place identifier.
    #[must_use]
    pub fn with_place(mut self, place: PlaceId) -> Self {
        self.place = place;
        self
    }

    /// Explicitly overrides the root directory under which actor sandboxes live.
    #[must_use]
    pub fn with_workspace_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.workspace_root = root.into();
        self
    }

    /// Explicitly sets RBAC enforcement mode (useful for deterministic unit tests).
    #[must_use]
    pub fn with_rbac_enabled(mut self, enabled: bool) -> Self {
        self.rbac_enabled = enabled;
        self
    }

    /// Sets the virtual clock timestamp used for receipts.
    pub fn set_now_ms(&mut self, now_ms: u64) {
        self.clock_now_ms = now_ms;
    }

    /// Returns a reference to the active [`WorkspaceConfig`].
    #[must_use]
    pub fn config(&self) -> &WorkspaceConfig {
        &self.config
    }

    /// Returns the declared [`PlaceId`].
    #[must_use]
    pub fn place(&self) -> &PlaceId {
        &self.place
    }

    /// Returns the root directory containing per-actor workspaces.
    #[must_use]
    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    /// Returns the effective `PATH` string used by `workspace.run` and runtime probing.
    #[must_use]
    pub fn effective_path(&self) -> &str {
        &self.effective_path
    }

    /// Returns the runtimes probed on effective `PATH` at startup.
    #[must_use]
    pub fn detected_runtimes(&self) -> &[DetectedRuntime] {
        &self.detected_runtimes
    }

    fn current_timestamp_ms(&self) -> u64 {
        if self.clock_now_ms > 0 {
            self.clock_now_ms
        } else {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        }
    }

    fn capability_descriptors(&self) -> Vec<CapabilityDescriptor> {
        let specs = [
            (
                "artifact.list",
                "List versioned workspace artifacts stored under .artifacts/ in the actor's sandbox workspace. Payload JSON: {\"soul_id\"?: string, \"place\"?: string}",
                json!({
                    "type": "object",
                    "properties": {
                        "soul_id": { "type": "string" },
                        "place": { "type": "string" },
                        "session_place": { "type": "string" }
                    }
                }),
                CapabilityFlags {
                    communicative: false,
                    identity_changing: false,
                    irreversible: false,
                    ..CapabilityFlags::default()
                },
                5u64,
                false,
            ),
            (
                "artifact.get",
                "Fetch a single versioned artifact and its revision history from .artifacts/<id>.json in the actor's sandbox workspace. Payload JSON: {\"id\": string}",
                json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" }
                    },
                    "required": ["id"]
                }),
                CapabilityFlags {
                    communicative: false,
                    identity_changing: false,
                    irreversible: false,
                    ..CapabilityFlags::default()
                },
                5u64,
                false,
            ),
            (
                "artifact.write",
                "Create or update a single-file or multi-file project bundle artifact under .artifacts/<id>.json in the actor's sandbox workspace (enforces path confinement and disk quota). Payload JSON: {\"id\"?: string, \"title\"?: string, \"kind\"?: string, \"content\"?: string, \"mime_type\"?: string, \"bundle_kind\"?: \"single\"|\"project\", \"entry_file\"?: string, \"files\"?: [{\"path\": string, \"content\": string, \"mime\"?: string, \"encoding\"?: \"utf8\"|\"base64\"}], \"workspace_dir\"?: string, \"soul_id\"?: string, \"place\"?: string}",
                json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "title": { "type": "string" },
                        "kind": { "type": "string" },
                        "type": { "type": "string" },
                        "content": { "type": "string" },
                        "mime_type": { "type": "string" },
                        "bundle_kind": { "type": "string", "enum": ["single", "project"] },
                        "entry_file": { "type": "string" },
                        "files": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "path": { "type": "string" },
                                    "content": { "type": "string" },
                                    "mime": { "type": "string" },
                                    "encoding": { "type": "string", "enum": ["utf8", "base64"] }
                                },
                                "required": ["path", "content"]
                            }
                        },
                        "workspace_dir": { "type": "string" },
                        "soul_id": { "type": "string" },
                        "place": { "type": "string" },
                        "session_place": { "type": "string" },
                        "pinned": { "type": "boolean" },
                        "origin": { "type": "string", "enum": ["auto", "manual"] }
                    }
                }),
                CapabilityFlags {
                    communicative: false,
                    identity_changing: false,
                    irreversible: false,
                    ..CapabilityFlags::default()
                },
                10u64,
                false,
            ),
            (
                "artifact.preview_info",
                "Resolve previewable entrypoint, mime, and bundled assets for sandboxed iframe rendering of an artifact (supports single files and multi-file project bundles). Payload JSON: {\"id\": string, \"version\"?: int}",
                json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "version": { "type": "integer", "minimum": 1 }
                    },
                    "required": ["id"]
                }),
                CapabilityFlags {
                    communicative: false,
                    identity_changing: false,
                    irreversible: false,
                    ..CapabilityFlags::default()
                },
                5u64,
                false,
            ),
            (
                "artifact.rename",
                "Rename an existing workspace artifact under .artifacts/<id>.json. Payload JSON: {\"id\": string, \"title\": string}",
                json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "title": { "type": "string" }
                    },
                    "required": ["id", "title"]
                }),
                CapabilityFlags {
                    communicative: false,
                    identity_changing: false,
                    irreversible: false,
                    ..CapabilityFlags::default()
                },
                5u64,
                false,
            ),
            (
                "artifact.pin",
                "Pin or unpin an artifact so pinned items appear first in the archive. Payload JSON: {\"id\": string, \"pinned\"?: bool}",
                json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "pinned": { "type": "boolean" }
                    },
                    "required": ["id"]
                }),
                CapabilityFlags {
                    communicative: false,
                    identity_changing: false,
                    irreversible: false,
                    ..CapabilityFlags::default()
                },
                5u64,
                false,
            ),
            (
                "artifact.delete",
                "Delete a workspace artifact JSON record under .artifacts/<id>.json inside the actor's sandbox workspace. Payload JSON: {\"id\": string}",
                json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" }
                    },
                    "required": ["id"]
                }),
                CapabilityFlags {
                    communicative: false,
                    identity_changing: false,
                    irreversible: true,
                    ..CapabilityFlags::default()
                },
                10u64,
                false,
            ),
            (
                "workspace.stage_blob",
                "Materialize a Gateway attachment blob (by blob_ref) into the actor's isolated .uploads/ sandbox folder so Python or workspace tools can inspect non-PDF files safely. Payload JSON: {\"blob_ref\": string, \"filename\"?: string, \"path\"?: string}",
                json!({
                    "type": "object",
                    "properties": {
                        "blob_ref": { "type": "string" },
                        "filename": { "type": "string" },
                        "path": { "type": "string" }
                    },
                    "required": ["blob_ref"]
                }),
                CapabilityFlags {
                    communicative: false,
                    identity_changing: false,
                    irreversible: false,
                    ..CapabilityFlags::default()
                },
                20u64,
                false,
            ),
            (
                "workspace.export_blob",
                "Export an existing sandbox file into Gateway attachment staging (blob/put), enforcing size limits and returning {blob_ref, path, filename, mime, size_bytes}. Payload JSON: {\"path\": string, \"mime\"?: string}",
                json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "mime": { "type": "string" }
                    },
                    "required": ["path"]
                }),
                CapabilityFlags {
                    communicative: false,
                    identity_changing: false,
                    irreversible: false,
                    ..CapabilityFlags::default()
                },
                20u64,
                false,
            ),
            (
                "artifact.version",
                "Append a new 1-based revision to an existing single-file or multi-file project bundle artifact in .artifacts/<id>.json inside the actor's sandbox workspace. Payload JSON: {\"id\": string, \"content\"?: string, \"files\"?: [...], \"workspace_dir\"?: string, \"entry_file\"?: string, \"mime_type\"?: string, \"kind\"?: string, \"title\"?: string}",
                json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "content": { "type": "string" },
                        "mime_type": { "type": "string" },
                        "kind": { "type": "string" },
                        "type": { "type": "string" },
                        "title": { "type": "string" },
                        "bundle_kind": { "type": "string", "enum": ["single", "project"] },
                        "entry_file": { "type": "string" },
                        "files": { "type": "array" },
                        "workspace_dir": { "type": "string" }
                    },
                    "required": ["id"]
                }),
                CapabilityFlags {
                    communicative: false,
                    identity_changing: false,
                    irreversible: false,
                    ..CapabilityFlags::default()
                },
                10u64,
                false,
            ),
            (
                "workspace.read",
                "Read lines of a UTF-8 text file inside the actor's sandbox workspace. Payload JSON: {\"path\": string, \"offset\"?: int, \"limit\"?: int}",
                json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "offset": { "type": "integer", "minimum": 0, "default": 0 },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 2000, "default": 400 }
                    },
                    "required": ["path"]
                }),
                CapabilityFlags {
                    communicative: false,
                    identity_changing: false,
                    irreversible: false,
                    pin_static_core: true,
                    ..CapabilityFlags::default()
                },
                5u64,
                false,
            ),
            (
                "workspace.write",
                "Write a UTF-8 text file atomically inside the actor's sandbox workspace. Payload JSON: {\"path\": string, \"text\": string}",
                json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "text": { "type": "string" }
                    },
                    "required": ["path", "text"]
                }),
                CapabilityFlags {
                    communicative: false,
                    identity_changing: false,
                    irreversible: false,
                    pin_static_core: true,
                    ..CapabilityFlags::default()
                },
                10u64,
                false,
            ),
            (
                "workspace.edit",
                "Replace exact text inside an existing file in the actor's sandbox workspace. Payload JSON: {\"path\": string, \"old\": string, \"new\": string, \"replace_all\"?: bool}",
                json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "old": { "type": "string" },
                        "new": { "type": "string" },
                        "replace_all": { "type": "boolean", "default": false }
                    },
                    "required": ["path", "old", "new"]
                }),
                CapabilityFlags {
                    communicative: false,
                    identity_changing: false,
                    irreversible: false,
                    ..CapabilityFlags::default()
                },
                10u64,
                false,
            ),
            (
                "workspace.grep",
                "Search UTF-8 text files inside the actor's sandbox workspace using a regular expression. Payload JSON: {\"pattern\": string, \"path\"?: string, \"glob\"?: string, \"mode\"?: \"matches\"|\"count\"|\"files\", \"limit\"?: int}",
                json!({
                    "type": "object",
                    "properties": {
                        "pattern": { "type": "string" },
                        "path": { "type": "string" },
                        "glob": { "type": "string" },
                        "mode": { "type": "string", "enum": ["matches", "count", "files"], "default": "matches" },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 1000, "default": 100 }
                    },
                    "required": ["pattern"]
                }),
                CapabilityFlags {
                    communicative: false,
                    identity_changing: false,
                    irreversible: false,
                    ..CapabilityFlags::default()
                },
                25u64,
                false,
            ),
            (
                "workspace.glob",
                "Recursively list paths matching a glob pattern inside the actor's sandbox workspace. Payload JSON: {\"pattern\": string, \"limit\"?: int}",
                json!({
                    "type": "object",
                    "properties": {
                        "pattern": { "type": "string" },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 1000, "default": 200 }
                    },
                    "required": ["pattern"]
                }),
                CapabilityFlags {
                    communicative: false,
                    identity_changing: false,
                    irreversible: false,
                    ..CapabilityFlags::default()
                },
                15u64,
                false,
            ),
            (
                "workspace.list_dir",
                "List files and directories under a relative path inside the actor's sandbox workspace (excludes internal .artifacts/ unless explicitly requested). Payload JSON: {\"path\"?: string, \"include_artifacts\"?: bool}",
                json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "default": "" },
                        "include_artifacts": { "type": "boolean", "default": false }
                    }
                }),
                CapabilityFlags {
                    communicative: false,
                    identity_changing: false,
                    irreversible: false,
                    pin_static_core: true,
                    ..CapabilityFlags::default()
                },
                10u64,
                false,
            ),
            (
                "workspace.mkdir",
                "Create a directory recursively inside the actor's sandbox workspace. Payload JSON: {\"path\": string}",
                json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" }
                    },
                    "required": ["path"]
                }),
                CapabilityFlags {
                    communicative: false,
                    identity_changing: false,
                    irreversible: false,
                    ..CapabilityFlags::default()
                },
                5u64,
                false,
            ),
            (
                "workspace.rename",
                "Rename or move a file or directory safely inside the actor's sandbox workspace. Payload JSON: {\"from\": string, \"to\": string, \"overwrite\"?: bool}",
                json!({
                    "type": "object",
                    "properties": {
                        "from": { "type": "string" },
                        "to": { "type": "string" },
                        "overwrite": { "type": "boolean", "default": false }
                    },
                    "required": ["from", "to"]
                }),
                CapabilityFlags {
                    communicative: false,
                    identity_changing: false,
                    irreversible: false,
                    ..CapabilityFlags::default()
                },
                10u64,
                false,
            ),
            (
                "workspace.delete",
                "Delete a file or directory safely inside the actor's sandbox workspace (non-empty directories require recursive: true). Payload JSON: {\"path\": string, \"recursive\"?: bool}",
                json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "recursive": { "type": "boolean", "default": false }
                    },
                    "required": ["path"]
                }),
                CapabilityFlags {
                    communicative: false,
                    identity_changing: false,
                    irreversible: true,
                    ..CapabilityFlags::default()
                },
                10u64,
                false,
            ),
            (
                "workspace.read_binary",
                "Read a binary or text file inside the actor's sandbox workspace as base64 (capped by max_file_bytes). Payload JSON: {\"path\": string}",
                json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" }
                    },
                    "required": ["path"]
                }),
                CapabilityFlags {
                    communicative: false,
                    identity_changing: false,
                    irreversible: false,
                    ..CapabilityFlags::default()
                },
                15u64,
                false,
            ),
            (
                "workspace.write_binary",
                "Write a base64-encoded binary file atomically inside the actor's sandbox workspace (enforces max_file_bytes and disk quota). Payload JSON: {\"path\": string, \"content_base64\": string}",
                json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "content_base64": { "type": "string" }
                    },
                    "required": ["path", "content_base64"]
                }),
                CapabilityFlags {
                    communicative: false,
                    identity_changing: false,
                    irreversible: false,
                    ..CapabilityFlags::default()
                },
                15u64,
                false,
            ),
            (
                "workspace.env_info",
                "Inspect workspace environment_mode, OS/arch, execution limits, disk quota usage, proxy availability, and detected runtimes on effective PATH. Payload JSON: {}",
                json!({
                    "type": "object",
                    "properties": {}
                }),
                CapabilityFlags {
                    communicative: false,
                    identity_changing: false,
                    irreversible: false,
                    pin_static_core: true,
                    ..CapabilityFlags::default()
                },
                5u64,
                false,
            ),
            (
                "workspace.bg_status",
                "Inspect status and captured stdout/stderr for a background command started with workspace.run (bg: true), or list all background jobs for this actor when job_id is omitted. Payload JSON: {\"job_id\"?: string, \"wait_ms\"?: int}",
                json!({
                    "type": "object",
                    "properties": {
                        "job_id": { "type": "string" },
                        "wait_ms": { "type": "integer", "minimum": 0, "maximum": 10000 }
                    }
                }),
                CapabilityFlags {
                    communicative: false,
                    identity_changing: false,
                    irreversible: false,
                    ..CapabilityFlags::default()
                },
                10u64,
                false,
            ),
            (
                "workspace.bg_kill",
                "Terminate a running background command started with workspace.run (bg: true) and its process group. Payload JSON: {\"job_id\": string}",
                json!({
                    "type": "object",
                    "properties": {
                        "job_id": { "type": "string" }
                    },
                    "required": ["job_id"]
                }),
                CapabilityFlags {
                    communicative: false,
                    identity_changing: false,
                    irreversible: true,
                    ..CapabilityFlags::default()
                },
                15u64,
                false,
            ),
        ];

        let mut descriptors: Vec<CapabilityDescriptor> = specs
            .into_iter()
            .map(
                |(id, desc, input_schema, flags, latency_ms, long_running)| {
                    let schema = json!({
                        "capability": id,
                        "input": input_schema,
                        "place": self.place.as_str(),
                        "long_running": long_running,
                        "irreversible": flags.irreversible,
                    });
                    CapabilityDescriptor {
                        id: CapabilityId::new(id),
                        description: desc.to_owned(),
                        places: vec![self.place.clone()],
                        flags,
                        typical_latency_ms: latency_ms,
                        capability_schema_hash: capability_schema_hash(&schema),
                        sensed_effect: None,
                    }
                },
            )
            .collect();

        let default_timeout = self.config.timeout_secs.max(1);
        let max_timeout = self.config.max_timeout_secs.max(default_timeout);
        let run_description = format!(
            "Execute a bounded shell command inside the actor's sandbox workspace (environment_mode: {}, timeout: {}s default / {}s max; available runtimes: {}). Commands still running after ~10s automatically move to the background (promoted_to_bg) and return control immediately; pass bg: true to background from the start. You will be notified automatically when a background command finishes — do not poll; use workspace.bg_status only when you need the result before continuing. Payload JSON: {{\"command\": string, \"timeout\"?: int, \"cwd\"?: string, \"bg\"?: bool, \"auto_bg_secs\"?: int}}",
            self.config.environment_mode,
            default_timeout,
            max_timeout,
            format_concise_runtime_summary(&self.detected_runtimes),
        );
        let run_input_schema = json!({
            "type": "object",
            "properties": {
                "command": { "type": "string" },
                "timeout": { "type": "integer", "minimum": 1 },
                "cwd": { "type": "string" },
                "bg": { "type": "boolean" },
                "background": { "type": "boolean" },
                "auto_bg_secs": { "type": "integer", "minimum": 0 }
            },
            "required": ["command"]
        });
        let run_flags = CapabilityFlags {
            communicative: false,
            identity_changing: false,
            irreversible: true,
            pin_static_core: self.config.run_enabled,
            ..CapabilityFlags::default()
        };
        let run_schema = json!({
            "capability": "workspace.run",
            "input": run_input_schema,
            "place": self.place.as_str(),
            "long_running": true,
            "irreversible": run_flags.irreversible,
        });
        descriptors.push(CapabilityDescriptor {
            id: CapabilityId::new("workspace.run"),
            description: run_description,
            places: vec![self.place.clone()],
            flags: run_flags,
            typical_latency_ms: 1_000u64,
            capability_schema_hash: capability_schema_hash(&run_schema),
            sensed_effect: None,
        });
        sort_capabilities(&mut descriptors);
        descriptors
    }

    fn execute_capability(
        &self,
        cap: &str,
        payload: &Value,
        audience: &Audience,
    ) -> Result<Value, OpError> {
        let actor_key = resolve_actor_key(payload, audience, self.body_id.as_str());
        let actor_root = ensure_actor_root(&self.workspace_root, &actor_key)?;
        let quota_bytes = effective_quota_bytes(&self.config, payload, self.rbac_enabled);

        match cap {
            "artifact.list" => {
                artifacts::list_artifacts(&actor_root, payload, self.config.max_file_bytes)
                    .map(|val| attach_artifact_list_blob_handles(val, &actor_key))
            }
            "artifact.get" => {
                artifacts::get_artifact(&actor_root, payload, self.config.max_file_bytes)
                    .map(|val| attach_artifact_blob_handle(val, &actor_key))
            }
            "artifact.write" => artifacts::write_artifact(
                &actor_root,
                payload,
                self.config.max_file_bytes,
                quota_bytes,
                self.current_timestamp_ms(),
            )
            .map(|val| attach_artifact_ui_parts(val, &actor_key)),
            "artifact.version" => artifacts::version_artifact(
                &actor_root,
                payload,
                self.config.max_file_bytes,
                quota_bytes,
                self.current_timestamp_ms(),
            )
            .map(|val| attach_artifact_ui_parts(val, &actor_key)),
            "artifact.rename" => artifacts::rename_artifact(
                &actor_root,
                payload,
                self.config.max_file_bytes,
                quota_bytes,
                self.current_timestamp_ms(),
            )
            .map(|val| attach_artifact_ui_parts(val, &actor_key)),
            "artifact.pin" => artifacts::pin_artifact(
                &actor_root,
                payload,
                self.config.max_file_bytes,
                quota_bytes,
                self.current_timestamp_ms(),
            )
            .map(|val| attach_artifact_ui_parts(val, &actor_key)),
            "artifact.delete" => artifacts::delete_artifact(&actor_root, payload),
            "artifact.preview_info" => {
                artifacts::preview_artifact(&actor_root, payload, self.config.max_file_bytes)
            }
            "workspace.stage_blob" => self.cap_stage_blob(&actor_root, payload, quota_bytes),
            "workspace.export_blob" => self.cap_export_blob(&actor_root, payload),
            "workspace.list_dir" => self.cap_list_dir(&actor_key, &actor_root, payload),
            "workspace.mkdir" => self.cap_mkdir(&actor_root, payload),
            "workspace.rename" => self.cap_rename(&actor_root, payload),
            "workspace.delete" => self.cap_delete(&actor_root, payload),
            "workspace.read_binary" => self.cap_read_binary(&actor_root, payload),
            "workspace.write_binary" => self.cap_write_binary(&actor_root, payload, quota_bytes),
            "workspace.read" => self.cap_read(&actor_root, payload),
            "workspace.write" => self.cap_write(&actor_root, payload, quota_bytes),
            "workspace.edit" => self.cap_edit(&actor_root, payload, quota_bytes),
            "workspace.grep" => self.cap_grep(&actor_root, payload),
            "workspace.glob" => self.cap_glob(&actor_root, payload),
            "workspace.env_info" => self.cap_env_info(&actor_root, quota_bytes),
            "workspace.run" => {
                self.cap_run(&actor_key, &actor_root, payload, quota_bytes, audience)
            }
            "workspace.bg_status" => self.bg_jobs.status(&actor_key, payload),
            "workspace.bg_kill" => self.bg_jobs.kill(&actor_key, payload),
            _ => Err(OpError::failed(
                "ERR_UNKNOWN_CAPABILITY",
                format!("unknown capability: {cap}"),
            )),
        }
    }

    fn cap_read(&self, actor_root: &Path, payload: &Value) -> Result<Value, OpError> {
        let raw_path = required_nonempty_str(payload, "path")?;
        let target = resolve_in_sandbox(actor_root, raw_path)?;
        let meta = fs::symlink_metadata(&target).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                SandboxError::NotFound(format!("no such file: {raw_path}"))
            } else {
                SandboxError::Io(format!("failed to stat '{raw_path}': {e}"))
            }
        })?;
        if meta.is_dir() {
            return Err(
                SandboxError::IsDirectory(format!("path '{raw_path}' is a directory")).into(),
            );
        }
        if meta.len() > self.config.max_file_bytes {
            return Err(SandboxError::FileTooLarge {
                size: meta.len(),
                max: self.config.max_file_bytes,
            }
            .into());
        }

        let bytes = fs::read(&target)
            .map_err(|e| SandboxError::Io(format!("failed to read '{raw_path}': {e}")))?;
        let text = validate_utf8_text(&bytes)?;

        let offset = payload
            .get("offset")
            .and_then(Value::as_u64)
            .map_or(DEFAULT_READ_OFFSET, |v| v as usize);
        let limit = payload
            .get("limit")
            .and_then(Value::as_u64)
            .map_or(DEFAULT_READ_LIMIT, |v| {
                (v as usize).clamp(1, MAX_READ_LIMIT)
            });

        let lines: Vec<&str> = text.lines().collect();
        let total_lines = lines.len();
        let start = offset.min(total_lines);
        let end = start.saturating_add(limit).min(total_lines);
        let window = lines[start..end].join("\n");

        Ok(json!({
            "path": display_relative(actor_root, &target),
            "offset": offset,
            "total_lines": total_lines,
            "text": window,
        }))
    }

    fn cap_write(
        &self,
        actor_root: &Path,
        payload: &Value,
        quota_bytes: u64,
    ) -> Result<Value, OpError> {
        let raw_path = required_nonempty_str(payload, "path")?;
        let text = payload
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| OpError::failed("ERR_INVALID_ARGS", "missing string field 'text'"))?;

        let target = resolve_in_sandbox(actor_root, raw_path)?;
        if target == actor_root {
            return Err(SandboxError::IsDirectory(
                "cannot overwrite workspace root directory".to_owned(),
            )
            .into());
        }
        if let Ok(meta) = fs::symlink_metadata(&target)
            && meta.is_dir()
        {
            return Err(
                SandboxError::IsDirectory(format!("path '{raw_path}' is a directory")).into(),
            );
        }

        let bytes = text.as_bytes();
        check_write_limits(
            actor_root,
            &target,
            bytes.len() as u64,
            self.config.max_file_bytes,
            quota_bytes,
        )?;
        write_atomic(&target, bytes)?;

        Ok(json!({
            "path": display_relative(actor_root, &target),
            "abs_path": target.display().to_string(),
            "bytes_written": bytes.len(),
        }))
    }

    fn cap_edit(
        &self,
        actor_root: &Path,
        payload: &Value,
        quota_bytes: u64,
    ) -> Result<Value, OpError> {
        let raw_path = required_nonempty_str(payload, "path")?;
        let old = payload
            .get("old")
            .and_then(Value::as_str)
            .ok_or_else(|| OpError::failed("ERR_INVALID_ARGS", "missing string field 'old'"))?;
        let new = payload
            .get("new")
            .and_then(Value::as_str)
            .ok_or_else(|| OpError::failed("ERR_INVALID_ARGS", "missing string field 'new'"))?;
        if old.is_empty() {
            return Err(OpError::failed(
                "ERR_INVALID_ARGS",
                "field 'old' must not be empty",
            ));
        }
        let replace_all = payload
            .get("replace_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let target = resolve_in_sandbox(actor_root, raw_path)?;
        let meta = fs::symlink_metadata(&target).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                SandboxError::NotFound(format!("no such file: {raw_path}"))
            } else {
                SandboxError::Io(format!("failed to stat '{raw_path}': {e}"))
            }
        })?;
        if meta.is_dir() {
            return Err(
                SandboxError::IsDirectory(format!("path '{raw_path}' is a directory")).into(),
            );
        }
        if meta.len() > self.config.max_file_bytes {
            return Err(SandboxError::FileTooLarge {
                size: meta.len(),
                max: self.config.max_file_bytes,
            }
            .into());
        }

        let bytes = fs::read(&target)
            .map_err(|e| SandboxError::Io(format!("failed to read '{raw_path}': {e}")))?;
        let text = validate_utf8_text(&bytes)?;

        let (updated, replacements) = apply_smart_edit(text, old, new, replace_all)?;

        let out_bytes = updated.as_bytes();
        check_write_limits(
            actor_root,
            &target,
            out_bytes.len() as u64,
            self.config.max_file_bytes,
            quota_bytes,
        )?;
        write_atomic(&target, out_bytes)?;

        Ok(json!({
            "path": display_relative(actor_root, &target),
            "replacements": replacements,
        }))
    }

    fn cap_grep(&self, actor_root: &Path, payload: &Value) -> Result<Value, OpError> {
        let pattern = required_nonempty_str(payload, "pattern")?;
        let compiled = Regex::new(pattern)
            .map_err(|e| OpError::failed("ERR_INVALID_REGEX", format!("invalid regex: {e}")))?;

        let raw_path = payload
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let base = if raw_path.is_empty() {
            actor_root.to_path_buf()
        } else {
            resolve_in_sandbox(actor_root, raw_path)?
        };
        if !base.exists() {
            return Err(SandboxError::NotFound(format!("no such path: {raw_path}")).into());
        }

        let mode = payload
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("matches");
        if !matches!(mode, "matches" | "count" | "files") {
            return Err(OpError::failed(
                "ERR_INVALID_ARGS",
                format!("invalid grep mode '{mode}', expected 'matches', 'count', or 'files'"),
            ));
        }

        let glob_regex = match payload
            .get("glob")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(g) => {
                validate_glob_pattern(g)?;
                let normalized_glob = g.replace('\\', "/");
                let effective_glob = if normalized_glob.contains('/') {
                    normalized_glob
                } else {
                    format!("**/{normalized_glob}")
                };
                Some(compile_glob(&effective_glob)?)
            }
            None => None,
        };

        let limit = payload
            .get("limit")
            .and_then(Value::as_u64)
            .map_or(DEFAULT_GREP_LIMIT, |v| {
                (v as usize).clamp(1, MAX_GREP_LIMIT)
            });

        let files = collect_sandbox_files(actor_root, &base)?;
        let mut match_rows = Vec::new();
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();

        for file_path in files {
            let rel = display_relative(actor_root, &file_path);
            if let Some(ref filter) = glob_regex
                && !filter.is_match(&rel)
            {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&file_path) else {
                continue;
            };
            if !meta.is_file() || meta.len() > self.config.max_file_bytes {
                continue;
            }
            let Ok(bytes) = fs::read(&file_path) else {
                continue;
            };
            let Ok(text) = validate_utf8_text(&bytes) else {
                continue;
            };

            for (idx, line) in text.lines().enumerate() {
                if compiled.is_match(line) {
                    *counts.entry(rel.clone()).or_insert(0) += 1;
                    if mode == "matches" && match_rows.len() < limit {
                        let snippet: String = line.chars().take(MAX_GREP_LINE_CHARS).collect();
                        match_rows.push(json!({
                            "path": rel,
                            "line": idx + 1,
                            "text": snippet,
                        }));
                    }
                    if mode == "matches" && match_rows.len() >= limit {
                        break;
                    }
                }
            }
            if mode == "matches" && match_rows.len() >= limit {
                break;
            }
        }

        match mode {
            "files" => {
                let files_list: Vec<String> = counts.keys().take(limit).cloned().collect();
                let count = files_list.len();
                Ok(json!({
                    "files": files_list,
                    "count": count,
                }))
            }
            "count" => {
                let limited: BTreeMap<String, usize> = counts.into_iter().take(limit).collect();
                let total: usize = limited.values().sum();
                Ok(json!({
                    "counts": limited,
                    "total": total,
                }))
            }
            _ => {
                let count = match_rows.len();
                Ok(json!({
                    "matches": match_rows,
                    "count": count,
                }))
            }
        }
    }

    fn cap_glob(&self, actor_root: &Path, payload: &Value) -> Result<Value, OpError> {
        let pattern = required_nonempty_str(payload, "pattern")?;
        validate_glob_pattern(pattern)?;
        let matcher = compile_glob(pattern)?;

        let limit = payload
            .get("limit")
            .and_then(Value::as_u64)
            .map_or(DEFAULT_GLOB_LIMIT, |v| {
                (v as usize).clamp(1, MAX_GLOB_LIMIT)
            });

        let files = collect_sandbox_files(actor_root, actor_root)?;
        let mut matches = Vec::new();
        for file_path in files {
            let rel = display_relative(actor_root, &file_path);
            if matcher.is_match(&rel) {
                matches.push(rel);
                if matches.len() >= limit {
                    break;
                }
            }
        }

        Ok(json!({ "matches": matches }))
    }

    fn cap_env_info(&self, actor_root: &Path, quota_bytes: u64) -> Result<Value, OpError> {
        let used_bytes = recursive_dir_bytes_excluding(actor_root, TRANSIENT_CACHE_DIRS)?;
        let default_timeout = self.config.timeout_secs.max(1);
        let max_timeout = self.config.max_timeout_secs.max(default_timeout);
        let proxy_configured = self.config.passthrough_env.iter().any(|name| {
            let trimmed = name.trim();
            !is_blocked_passthrough_env(trimmed)
                && matches!(
                    trimmed.to_ascii_uppercase().as_str(),
                    "HTTP_PROXY" | "HTTPS_PROXY" | "ALL_PROXY"
                )
                && std::env::var_os(trimmed).is_some_and(|v| !v.is_empty())
        });
        let read_env = |key: &str| {
            std::env::var(key)
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        };
        let node_path = read_env("NODE_PATH");
        let cache_env = json!({
            "PNPM_STORE_DIR": read_env("PNPM_STORE_DIR"),
            "NPM_CONFIG_CACHE": read_env("NPM_CONFIG_CACHE"),
            "UV_CACHE_DIR": read_env("UV_CACHE_DIR"),
            "NODE_PATH": node_path,
        });
        Ok(json!({
            "environment_mode": self.config.environment_mode.as_str(),
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "run_enabled": self.config.run_enabled,
            "timeout_secs": default_timeout,
            "max_timeout_secs": max_timeout,
            "quota_bytes": quota_bytes,
            "used_bytes": used_bytes,
            "proxy_configured": proxy_configured,
            "node_path": node_path,
            "cache_env": cache_env,
            "detected_runtimes": self.detected_runtimes,
        }))
    }

    fn cap_run(
        &self,
        actor_key: &str,
        actor_root: &Path,
        payload: &Value,
        quota_bytes: u64,
        audience: &Audience,
    ) -> Result<Value, OpError> {
        if !self.config.run_enabled {
            return Err(OpError::refused(
                "ERR_RUN_DISABLED",
                "workspace.run is disabled by configuration (enable run_enabled in workspace.toml or sandbox runtime policy)",
            ));
        }

        let (run_cwd, is_tmp_cwd) = match payload
            .get("cwd")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw_cwd) if raw_cwd == "/tmp" || raw_cwd.starts_with("/tmp/") => {
                if raw_cwd.split('/').any(|seg| seg == "..") {
                    return Err(SandboxError::PathOutsideSandbox(raw_cwd.to_owned()).into());
                }
                let tmp_canon = fs::canonicalize("/tmp")
                    .map_err(|e| SandboxError::Io(format!("failed to resolve /tmp: {e}")))?;
                let resolved = fs::canonicalize(raw_cwd).map_err(|e| {
                    if e.kind() == std::io::ErrorKind::NotFound {
                        SandboxError::NotFound(format!("no such directory: {raw_cwd}"))
                    } else {
                        SandboxError::Io(format!("failed to resolve cwd '{raw_cwd}': {e}"))
                    }
                })?;
                if !resolved.starts_with(&tmp_canon) {
                    return Err(SandboxError::PathOutsideSandbox(raw_cwd.to_owned()).into());
                }
                if !resolved.is_dir() {
                    return Err(SandboxError::NotDirectory(format!(
                        "cwd '{raw_cwd}' is not a directory"
                    ))
                    .into());
                }
                (resolved, true)
            }
            Some(raw_cwd) => {
                let resolved = resolve_in_sandbox(actor_root, raw_cwd)?;
                let meta = fs::symlink_metadata(&resolved).map_err(|e| {
                    if e.kind() == std::io::ErrorKind::NotFound {
                        SandboxError::NotFound(format!("no such directory: {raw_cwd}"))
                    } else {
                        SandboxError::Io(format!("failed to stat cwd '{raw_cwd}': {e}"))
                    }
                })?;
                if !meta.is_dir() {
                    return Err(SandboxError::NotDirectory(format!(
                        "cwd '{raw_cwd}' is not a directory"
                    ))
                    .into());
                }
                (resolved, false)
            }
            None => (actor_root.to_path_buf(), false),
        };

        let command = required_nonempty_str(payload, "command")?.to_owned();
        let used = recursive_dir_bytes_excluding(actor_root, TRANSIENT_CACHE_DIRS)?;
        // Cleanup must remain possible while over quota (a bloated node_modules
        // must never deadlock the agent out of removing it), so rm-like commands
        // bypass the pre-flight quota gate; workspace.delete is always allowed.
        let cleanup_like = command_looks_like_cleanup(&command);
        if ((self.rbac_enabled && quota_bytes == 0) || (!is_tmp_cwd && used > quota_bytes))
            && !cleanup_like
        {
            return Err(SandboxError::QuotaExceeded {
                used,
                quota: quota_bytes,
            }
            .into());
        }

        let bg = payload
            .get("bg")
            .or_else(|| payload.get("background"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let default_secs = self.config.timeout_secs.max(1);
        let max_secs = self.config.max_timeout_secs.max(default_secs);
        let timeout_secs = payload
            .get("timeout")
            .and_then(Value::as_u64)
            .map_or(default_secs, |v| v.clamp(1, max_secs));
        // Wave 5 auto-background: sync runs wait at most this many seconds before the
        // job is promoted to background and control returns to the model immediately.
        let auto_bg_secs = payload
            .get("auto_bg_secs")
            .or_else(|| payload.get("auto_bg_seconds"))
            .and_then(Value::as_u64)
            .unwrap_or(10)
            .min(timeout_secs);

        let mut env_passthrough = Vec::new();
        for var_name in &self.config.passthrough_env {
            let trimmed = var_name.trim();
            if is_blocked_passthrough_env(trimmed)
                || matches!(
                    trimmed.to_ascii_uppercase().as_str(),
                    "PATH" | "HOME" | "PWD" | "LANG" | "TERM"
                )
            {
                continue;
            }
            if let Some(val) = std::env::var_os(trimmed) {
                env_passthrough.push((trimmed.to_owned(), val.to_string_lossy().into_owned()));
            }
        }

        let cap = self.config.max_output_bytes.max(1);
        let (soul_id, session_place) = bg_run_origin(payload);
        let audience_ids: Vec<String> = audience
            .members
            .iter()
            .map(|a| a.as_str().to_owned())
            .collect();
        let rel_cwd = run_cwd.display().to_string();
        let origin_action_id = payload
            .get("_origin_action_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let spawned = self.bg_jobs.spawn(bg::BgSpawnSpec {
            origin_action_id: origin_action_id.to_owned(),
            actor_key,
            command: &command,
            rel_cwd: &rel_cwd,
            cwd_abs: &run_cwd,
            actor_root,
            effective_path: &self.effective_path,
            env_passthrough: &env_passthrough,
            timeout: Duration::from_secs(timeout_secs),
            max_output_bytes: cap,
            place: self.place.as_str().to_owned(),
            soul_id: soul_id.clone(),
            session_place: session_place.clone(),
            audience: audience_ids,
            background: bg,
        })?;
        let job_id = spawned
            .get("job_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if bg {
            return Ok(spawned);
        }

        let snapshot = self.bg_jobs.wait_for_completion(
            actor_key,
            &job_id,
            Duration::from_secs(auto_bg_secs),
        )?;
        if self.bg_jobs.is_cancelled(origin_action_id) {
            return Err(OpError::cancelled());
        }
        if snapshot
            .get("running")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            let stdout_s = snapshot.get("stdout").and_then(Value::as_str).unwrap_or("");
            let stderr_s = snapshot.get("stderr").and_then(Value::as_str).unwrap_or("");
            return Ok(json!({
                "status": "running_in_background",
                "promoted_to_bg": true,
                "origin_action_id": spawned["origin_action_id"],
                "running": true,
                "bg": true,
                "job_id": job_id,
                "command": command,
                "cwd": rel_cwd,
                "elapsed_ms": snapshot.get("elapsed_ms").cloned().unwrap_or_else(|| json!(auto_bg_secs * 1000)),
                "stdout_tail": tail_str(stdout_s),
                "stderr_tail": tail_str(stderr_s),
                "place": self.place.as_str(),
                "soul_id": soul_id,
                "session_place": session_place,
                "hint": "Command is still running in the background. Keep the task open. Continue independent work or wait for bg_job_completed without polling. Verify the result before delivery.",
            }));
        }

        let post_used = recursive_dir_bytes_excluding(actor_root, TRANSIENT_CACHE_DIRS)?;
        if ((self.rbac_enabled && quota_bytes == 0) || (!is_tmp_cwd && post_used > quota_bytes))
            && !cleanup_like
        {
            return Err(SandboxError::QuotaExceeded {
                used: post_used,
                quota: quota_bytes,
            }
            .into());
        }

        Ok(json!({
            "exit_code": snapshot.get("exit_code").cloned().unwrap_or(Value::Null),
            "timed_out": snapshot.get("timed_out").and_then(Value::as_bool).unwrap_or(false),
            "cwd": rel_cwd,
            "stdout": snapshot.get("stdout").cloned().unwrap_or_else(|| json!("")),
            "stderr": snapshot.get("stderr").cloned().unwrap_or_else(|| json!("")),
        }))
    }

    fn cap_stage_blob(
        &self,
        actor_root: &Path,
        payload: &Value,
        quota_bytes: u64,
    ) -> Result<Value, OpError> {
        let blob_ref = required_nonempty_str(payload, "blob_ref")?;
        let resolver = self.blob_resolver.as_ref().ok_or_else(|| {
            OpError::failed(
                "ERR_BLOB_UNAVAILABLE",
                "Gateway blob/get resolver is not wired in this workspace body",
            )
        })?;
        let bytes = resolver
            .fetch_blob(blob_ref)
            .map_err(|detail| OpError::failed("ERR_BLOB_FETCH", detail))?;

        let rel_path = match payload
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(p) => p.to_owned(),
            None => {
                let raw_name = payload
                    .get("filename")
                    .and_then(Value::as_str)
                    .unwrap_or("attachment.bin");
                format!(".uploads/{}", sanitize_upload_filename(raw_name))
            }
        };

        let target = resolve_in_sandbox(actor_root, &rel_path)?;
        if target == actor_root {
            return Err(SandboxError::IsDirectory(
                "stage target cannot be workspace root".to_owned(),
            )
            .into());
        }
        check_write_limits(
            actor_root,
            &target,
            bytes.len() as u64,
            self.config.max_file_bytes,
            quota_bytes,
        )?;
        write_atomic(&target, &bytes)?;

        Ok(json!({
            "path": display_relative(actor_root, &target),
            "byte_len": bytes.len(),
            "sha256": monoharness_body_sdk::sha256_hex(&bytes),
        }))
    }

    fn cap_export_blob(&self, actor_root: &Path, payload: &Value) -> Result<Value, OpError> {
        const MAX_EXPORT_BLOB_BYTES: u64 = 50 * 1024 * 1024;
        let raw_path = required_nonempty_str(payload, "path")?;
        let target = resolve_in_sandbox(actor_root, raw_path)?;
        let meta = fs::symlink_metadata(&target).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                SandboxError::NotFound(format!("no such file: {raw_path}"))
            } else {
                SandboxError::Io(format!("failed to stat '{raw_path}': {e}"))
            }
        })?;
        if meta.is_dir() {
            return Err(
                SandboxError::IsDirectory(format!("path '{raw_path}' is a directory")).into(),
            );
        }
        let max_bytes = MAX_EXPORT_BLOB_BYTES.min(self.config.max_file_bytes.max(1));
        if meta.len() > max_bytes {
            return Err(SandboxError::FileTooLarge {
                size: meta.len(),
                max: max_bytes,
            }
            .into());
        }
        let resolver = self.blob_resolver.as_ref().ok_or_else(|| {
            OpError::failed(
                "ERR_BLOB_UNAVAILABLE",
                "Gateway blob/put resolver is not wired in this workspace body",
            )
        })?;
        let bytes = fs::read(&target)
            .map_err(|e| SandboxError::Io(format!("failed to read '{raw_path}': {e}")))?;
        let rel_path = display_relative(actor_root, &target);
        let mime = payload
            .get("mime")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| infer_mime_type(&rel_path).to_owned());
        let blob_ref = resolver
            .put_blob(&bytes, Some(&mime))
            .map_err(|detail| OpError::failed("ERR_BLOB_EXPORT", detail))?;
        let filename = target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
            .to_owned();
        Ok(json!({
            "blob_ref": blob_ref,
            "path": rel_path,
            "filename": filename,
            "mime": mime,
            "size_bytes": bytes.len(),
        }))
    }

    fn cap_list_dir(
        &self,
        actor_key: &str,
        actor_root: &Path,
        payload: &Value,
    ) -> Result<Value, OpError> {
        let raw_path = payload
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let include_artifacts = payload
            .get("include_artifacts")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let target = if raw_path.is_empty() || raw_path == "." {
            actor_root.to_path_buf()
        } else {
            resolve_in_sandbox(actor_root, raw_path)?
        };

        let meta = fs::symlink_metadata(&target).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                SandboxError::NotFound(format!("no such directory: {raw_path}"))
            } else {
                SandboxError::Io(format!("failed to stat '{raw_path}': {e}"))
            }
        })?;
        if !meta.is_dir() {
            return Err(SandboxError::NotDirectory(format!(
                "path '{raw_path}' is not a directory"
            ))
            .into());
        }

        let rel_dir = display_relative(actor_root, &target);
        let show_artifacts = include_artifacts
            || rel_dir == artifacts::ARTIFACTS_DIR_NAME
            || rel_dir.starts_with(&format!("{}/", artifacts::ARTIFACTS_DIR_NAME));

        let dir_entries = fs::read_dir(&target)
            .map_err(|e| SandboxError::Io(format!("failed to read directory '{rel_dir}': {e}")))?;

        let mut rows: Vec<(bool, String, Value)> = Vec::new();
        for entry in dir_entries {
            let entry = entry.map_err(|e| {
                SandboxError::Io(format!("failed to iterate directory '{rel_dir}': {e}"))
            })?;
            let entry_path = entry.path();
            let Some(name) = entry_path
                .file_name()
                .and_then(|n| n.to_str())
                .map(ToOwned::to_owned)
            else {
                continue;
            };
            if !show_artifacts && name == artifacts::ARTIFACTS_DIR_NAME {
                continue;
            }
            let Ok(entry_meta) = fs::symlink_metadata(&entry_path) else {
                continue;
            };
            if entry_meta.file_type().is_symlink() {
                continue;
            }
            let (is_dir, kind, size_bytes, mime) = if entry_meta.is_dir() {
                (true, "dir", 0u64, Value::Null)
            } else if entry_meta.is_file() {
                (
                    false,
                    "file",
                    entry_meta.len(),
                    Value::String(infer_mime_type(&name).to_owned()),
                )
            } else {
                continue;
            };
            let rel_path = display_relative(actor_root, &entry_path);
            let mut row = json!({
                "name": name,
                "path": rel_path,
                "kind": kind,
                "size_bytes": size_bytes,
                "modified_ms": metadata_modified_ms(&entry_meta),
                "mime": mime,
            });
            if !is_dir
                && let Some(obj) = row.as_object_mut()
            {
                obj.insert(
                    "blob_handle".to_owned(),
                    Value::String(format!("ws/{actor_key}/{rel_path}")),
                );
            }
            rows.push((!is_dir, name, row));
        }

        rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let entries: Vec<Value> = rows.into_iter().map(|(_, _, v)| v).collect();
        let count = entries.len();
        Ok(json!({
            "path": rel_dir,
            "entries": entries,
            "count": count,
        }))
    }

    fn cap_mkdir(&self, actor_root: &Path, payload: &Value) -> Result<Value, OpError> {
        let raw_path = required_nonempty_str(payload, "path")?;
        let target = resolve_in_sandbox(actor_root, raw_path)?;
        if target == actor_root {
            return Ok(json!({
                "ok": true,
                "path": "",
                "created": false,
            }));
        }
        let created = match fs::symlink_metadata(&target) {
            Ok(meta) => {
                if !meta.is_dir() {
                    return Err(SandboxError::NotDirectory(format!(
                        "path '{raw_path}' already exists and is not a directory"
                    ))
                    .into());
                }
                false
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir_all(&target).map_err(|err| {
                    SandboxError::Io(format!("failed to create directory '{raw_path}': {err}"))
                })?;
                true
            }
            Err(e) => {
                return Err(SandboxError::Io(format!("failed to stat '{raw_path}': {e}")).into());
            }
        };

        Ok(json!({
            "ok": true,
            "path": display_relative(actor_root, &target),
            "created": created,
        }))
    }

    fn cap_rename(&self, actor_root: &Path, payload: &Value) -> Result<Value, OpError> {
        let raw_from = required_str_any(payload, &["from", "old_path", "source"])?;
        let raw_to = required_str_any(payload, &["to", "new_path", "destination"])?;
        let overwrite = payload
            .get("overwrite")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let from_target = resolve_in_sandbox(actor_root, raw_from)?;
        let to_target = resolve_in_sandbox(actor_root, raw_to)?;
        if from_target == actor_root || to_target == actor_root {
            return Err(SandboxError::PathOutsideSandbox(
                "cannot rename or overwrite workspace root".to_owned(),
            )
            .into());
        }

        let from_meta = fs::symlink_metadata(&from_target).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                SandboxError::NotFound(format!("no such path: {raw_from}"))
            } else {
                SandboxError::Io(format!("failed to stat '{raw_from}': {e}"))
            }
        })?;

        if from_target == to_target {
            return Ok(json!({
                "ok": true,
                "from": display_relative(actor_root, &from_target),
                "to": display_relative(actor_root, &to_target),
            }));
        }

        if from_meta.is_dir() && to_target.starts_with(&from_target) {
            return Err(OpError::failed(
                "ERR_INVALID_ARGS",
                "cannot move a directory into itself",
            ));
        }

        if fs::symlink_metadata(&to_target).is_ok() && !overwrite {
            return Err(OpError::failed(
                "ERR_ALREADY_EXISTS",
                format!("destination '{raw_to}' already exists"),
            ));
        }

        if let Some(parent) = to_target.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                SandboxError::Io(format!(
                    "failed to create parent directory for '{raw_to}': {e}"
                ))
            })?;
        }

        fs::rename(&from_target, &to_target).map_err(|e| {
            SandboxError::Io(format!("failed to rename '{raw_from}' to '{raw_to}': {e}"))
        })?;

        Ok(json!({
            "ok": true,
            "from": display_relative(actor_root, &from_target),
            "to": display_relative(actor_root, &to_target),
        }))
    }

    fn cap_delete(&self, actor_root: &Path, payload: &Value) -> Result<Value, OpError> {
        let raw_path = required_nonempty_str(payload, "path")?;
        let recursive = payload
            .get("recursive")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let target = resolve_in_sandbox(actor_root, raw_path)?;
        if target == actor_root {
            return Err(SandboxError::PathOutsideSandbox(
                "cannot delete workspace root".to_owned(),
            )
            .into());
        }

        let meta = fs::symlink_metadata(&target).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                SandboxError::NotFound(format!("no such path: {raw_path}"))
            } else {
                SandboxError::Io(format!("failed to stat '{raw_path}': {e}"))
            }
        })?;

        if meta.is_dir() {
            let is_empty = fs::read_dir(&target)
                .map_err(|e| SandboxError::Io(format!("failed to inspect '{raw_path}': {e}")))?
                .next()
                .is_none();
            if !is_empty && !recursive {
                return Err(OpError::failed(
                    "ERR_DIR_NOT_EMPTY",
                    format!("directory '{raw_path}' is not empty (pass recursive: true to delete)"),
                ));
            }
            if is_empty {
                fs::remove_dir(&target).map_err(|e| {
                    SandboxError::Io(format!("failed to remove directory '{raw_path}': {e}"))
                })?;
            } else {
                fs::remove_dir_all(&target).map_err(|e| {
                    SandboxError::Io(format!("failed to remove directory tree '{raw_path}': {e}"))
                })?;
            }
        } else {
            fs::remove_file(&target).map_err(|e| {
                SandboxError::Io(format!("failed to delete file '{raw_path}': {e}"))
            })?;
        }

        Ok(json!({
            "ok": true,
            "path": display_relative(actor_root, &target),
            "deleted": true,
        }))
    }

    fn cap_read_binary(&self, actor_root: &Path, payload: &Value) -> Result<Value, OpError> {
        let raw_path = required_nonempty_str(payload, "path")?;
        let target = resolve_in_sandbox(actor_root, raw_path)?;
        let meta = fs::symlink_metadata(&target).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                SandboxError::NotFound(format!("no such file: {raw_path}"))
            } else {
                SandboxError::Io(format!("failed to stat '{raw_path}': {e}"))
            }
        })?;
        if meta.is_dir() {
            return Err(
                SandboxError::IsDirectory(format!("path '{raw_path}' is a directory")).into(),
            );
        }
        if meta.len() > self.config.max_file_bytes {
            return Err(SandboxError::FileTooLarge {
                size: meta.len(),
                max: self.config.max_file_bytes,
            }
            .into());
        }

        let bytes = fs::read(&target)
            .map_err(|e| SandboxError::Io(format!("failed to read '{raw_path}': {e}")))?;
        let rel = display_relative(actor_root, &target);
        Ok(json!({
            "path": rel,
            "size_bytes": bytes.len(),
            "mime": infer_mime_type(&rel),
            "encoding": "base64",
            "content_base64": BASE64_STANDARD.encode(&bytes),
        }))
    }

    fn cap_write_binary(
        &self,
        actor_root: &Path,
        payload: &Value,
        quota_bytes: u64,
    ) -> Result<Value, OpError> {
        let raw_path = required_nonempty_str(payload, "path")?;
        let b64_raw = payload
            .get("content_base64")
            .or_else(|| payload.get("bytes_base64"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                OpError::failed("ERR_INVALID_ARGS", "missing string field 'content_base64'")
            })?;

        let target = resolve_in_sandbox(actor_root, raw_path)?;
        if target == actor_root {
            return Err(SandboxError::IsDirectory(
                "cannot overwrite workspace root directory".to_owned(),
            )
            .into());
        }
        if let Ok(meta) = fs::symlink_metadata(&target)
            && meta.is_dir()
        {
            return Err(
                SandboxError::IsDirectory(format!("path '{raw_path}' is a directory")).into(),
            );
        }

        let trimmed = b64_raw.trim();
        let max_encoded_len = self
            .config
            .max_file_bytes
            .saturating_mul(2)
            .saturating_add(16);
        if (trimmed.len() as u64) > max_encoded_len {
            return Err(SandboxError::FileTooLarge {
                size: (trimmed.len() as u64 * 3) / 4,
                max: self.config.max_file_bytes,
            }
            .into());
        }

        let bytes = BASE64_STANDARD
            .decode(trimmed)
            .map_err(|e| OpError::failed("ERR_INVALID_BASE64", format!("invalid base64: {e}")))?;

        check_write_limits(
            actor_root,
            &target,
            bytes.len() as u64,
            self.config.max_file_bytes,
            quota_bytes,
        )?;
        write_atomic(&target, &bytes)?;

        let rel = display_relative(actor_root, &target);
        Ok(json!({
            "path": rel,
            "abs_path": target.display().to_string(),
            "bytes_written": bytes.len(),
            "mime": infer_mime_type(&rel),
            "sha256": monoharness_body_sdk::sha256_hex(&bytes),
        }))
    }
}

fn sanitize_upload_filename(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw).trim();
    let mut cleaned: String = base
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '.' || ch == '_' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    while cleaned.starts_with('.') {
        cleaned.remove(0);
    }
    if cleaned.is_empty() || cleaned == ".." {
        return "attachment.bin".to_owned();
    }
    if cleaned.len() > 128 {
        if let Some(dot) = cleaned.rfind('.')
            && cleaned.len() - dot <= 16
        {
            let ext = cleaned[dot..].to_owned();
            let prefix_len = 128 - ext.len();
            return format!("{}{}", &cleaned[..prefix_len], ext);
        }
        cleaned.truncate(128);
    }
    cleaned
}

fn normalize_typographic_line(line: &str) -> String {
    line.trim_end()
        .chars()
        .map(|ch| match ch {
            '\u{2018}' | '\u{2019}' => '\'',
            '\u{201C}' | '\u{201D}' => '"',
            '\u{2013}' | '\u{2014}' | '\u{2212}' => '-',
            '\u{00A0}' => ' ',
            other => other,
        })
        .collect()
}

fn file_uses_crlf_only(text: &str) -> bool {
    let crlf_count = text.matches("\r\n").count();
    let lf_count = text.matches('\n').count();
    crlf_count > 0 && crlf_count == lf_count
}

fn split_line_spans(text: &str) -> Vec<(usize, usize, &str)> {
    let mut spans = Vec::new();
    let mut start = 0usize;
    let bytes = text.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        if bytes[idx] == b'\n' {
            let line_end = if idx > start && bytes[idx - 1] == b'\r' {
                idx - 1
            } else {
                idx
            };
            spans.push((start, line_end, &text[start..line_end]));
            start = idx + 1;
        }
        idx += 1;
    }
    if start < bytes.len() || text.ends_with('\n') {
        spans.push((start, bytes.len(), &text[start..]));
    }
    spans
}

fn splice_byte_ranges(text: &str, ranges: &[(usize, usize)], replacement: &str) -> String {
    let mut out = String::with_capacity(text.len() + replacement.len() * ranges.len());
    let mut cursor = 0usize;
    for &(start, end) in ranges {
        out.push_str(&text[cursor..start]);
        out.push_str(replacement);
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    out
}

fn apply_smart_edit(
    text: &str,
    old: &str,
    new: &str,
    replace_all: bool,
) -> Result<(String, usize), OpError> {
    let exact_matches = text.matches(old).count();
    if exact_matches > 0 {
        if !replace_all && exact_matches != 1 {
            return Err(OpError::failed(
                "ERR_EDIT_FAILED",
                format!("old text is not unique ({exact_matches} matches)"),
            ));
        }
        return Ok(if replace_all {
            (text.replace(old, new), exact_matches)
        } else {
            (text.replacen(old, new, 1), 1)
        });
    }

    let crlf_only = file_uses_crlf_only(text);
    let norm_text = text.replace("\r\n", "\n");
    let norm_old = old.replace("\r\n", "\n");
    let norm_new = new.replace("\r\n", "\n");
    let eol_matches = norm_text.matches(&norm_old).count();
    if eol_matches > 0 {
        if !replace_all && eol_matches != 1 {
            return Err(OpError::failed(
                "ERR_EDIT_FAILED",
                format!("old text is not unique ({eol_matches} matches)"),
            ));
        }
        let replaced = if replace_all {
            norm_text.replace(&norm_old, &norm_new)
        } else {
            norm_text.replacen(&norm_old, &norm_new, 1)
        };
        let restored = if crlf_only {
            replaced.replace('\n', "\r\n")
        } else {
            replaced
        };
        return Ok((restored, eol_matches));
    }

    // Line-trimmed & typographic-quote/dash fallback (inspired by OpenCode matchView).
    let old_lines: Vec<String> = norm_old
        .split('\n')
        .map(normalize_typographic_line)
        .collect();
    if !old_lines.is_empty() && !(old_lines.len() == 1 && old_lines[0].is_empty()) {
        let file_lines = split_line_spans(text);
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        let mut i = 0usize;
        while i + old_lines.len() <= file_lines.len() {
            let matches_window = old_lines
                .iter()
                .enumerate()
                .all(|(off, needle)| normalize_typographic_line(file_lines[i + off].2) == *needle);
            if matches_window {
                let start = file_lines[i].0;
                let end = file_lines[i + old_lines.len() - 1].1;
                ranges.push((start, end));
                i += old_lines.len();
            } else {
                i += 1;
            }
        }
        if !ranges.is_empty() {
            if !replace_all && ranges.len() != 1 {
                return Err(OpError::failed(
                    "ERR_EDIT_FAILED",
                    format!("old text is not unique ({} matches)", ranges.len()),
                ));
            }
            let effective_new = if crlf_only {
                norm_new.replace('\n', "\r\n")
            } else {
                norm_new.clone()
            };
            let count = ranges.len();
            return Ok((splice_byte_ranges(text, &ranges, &effective_new), count));
        }
    }

    Err(OpError::failed(
        "ERR_EDIT_FAILED",
        build_edit_miss_hint(text, old, new),
    ))
}

fn build_edit_miss_hint(text: &str, old: &str, new: &str) -> String {
    let trimmed_new = new.trim();
    if !trimmed_new.is_empty() && text.contains(trimmed_new) && trimmed_new != old.trim() {
        return "old text not found in file; hint: replacement 'new' text already exists in the file (edit may already be applied)".to_owned();
    }

    let first_old = old
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or(old.trim());
    let needle_tokens: HashSet<String> = first_old
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|tok| tok.len() >= 2)
        .map(|tok| tok.to_ascii_lowercase())
        .collect();

    let mut best: Option<(usize, usize, &str)> = None;
    if !needle_tokens.is_empty() {
        for (idx, line) in text.lines().enumerate() {
            let lower = line.to_ascii_lowercase();
            let score = needle_tokens
                .iter()
                .filter(|tok| lower.contains(tok.as_str()))
                .count();
            if score > 0 && best.is_none_or(|(_, best_score, _)| score > best_score) {
                best = Some((idx + 1, score, line.trim()));
            }
        }
    }

    if let Some((line_no, _, preview)) = best {
        let clipped: String = preview.chars().take(120).collect();
        return format!("old text not found in file; closest match near L{line_no}: {clipped}");
    }

    "old text not found in file".to_owned()
}

impl BodyHandler for WorkspaceBody {
    fn discover(&mut self, params: BodyDiscoverParams) -> Result<BodyDiscoverResult, Waist2Error> {
        let capabilities = self.capability_descriptors();
        Ok(BodyDiscoverResult {
            body_id: params.body_id.unwrap_or_else(|| self.body_id.clone()),
            protocol_version: CURRENT_PROTOCOL_VERSION,
            capabilities,
            places: vec![self.place.clone()],
        })
    }

    fn discover_meta(&self) -> Option<serde_json::Value> {
        monoharness_body_kit::discover_meta_from_plugin_metadata(include_str!(
            "../plugin-metadata.json"
        ))
    }

    fn execute(&mut self, params: ActionExecuteParams) -> Result<ActionExecuteResult, Waist2Error> {
        if params.audience.is_empty() {
            return Err(Waist2Error::undeclared_audience());
        }

        let cap_str = params.capability_id.as_str();
        if !matches!(
            cap_str,
            "artifact.list"
                | "artifact.get"
                | "artifact.write"
                | "artifact.version"
                | "artifact.rename"
                | "artifact.pin"
                | "artifact.delete"
                | "artifact.preview_info"
                | "workspace.read"
                | "workspace.write"
                | "workspace.edit"
                | "workspace.grep"
                | "workspace.glob"
                | "workspace.env_info"
                | "workspace.run"
                | "workspace.bg_status"
                | "workspace.bg_kill"
                | "workspace.stage_blob"
                | "workspace.export_blob"
                | "workspace.list_dir"
                | "workspace.mkdir"
                | "workspace.rename"
                | "workspace.delete"
                | "workspace.read_binary"
                | "workspace.write_binary"
        ) {
            return Err(Waist2Error::unknown_capability(&params.capability_id));
        }

        let place_ok = !params.places.is_empty() && params.places.iter().all(|p| p == &self.place);
        if !place_ok {
            let receipt = make_refused_receipt(
                params.action_id,
                params.capability_id,
                "ERR_UNKNOWN_PLACE",
                "action targets a place not owned by plugin-workspace",
                params.h_act,
                Time::from_millis(self.clock_now_ms),
            );
            return Ok(ActionExecuteResult {
                accepted: false,
                receipt: Some(receipt),
            });
        }

        if params.h_act.is_some() && params.payload.as_bytes() == b"hold" {
            self.held_actions.insert(params.action_id.clone());
            let receipt = make_terminal_receipt(
                params.action_id,
                params.capability_id,
                ReceiptOutcome::Held,
                Some("PendingApproval".to_owned()),
                Some("awaiting owner approval before workspace execution".to_owned()),
                Some(TerminationReason::Normal),
                Some(0.0),
                Some(0),
                params.h_act,
                Time::from_millis(self.clock_now_ms),
            );
            return Ok(ActionExecuteResult {
                accepted: true,
                receipt: Some(receipt),
            });
        }

        let is_delivery_probe = params.payload.as_bytes() == b"delivery-timing-probe"
            || params.headers.meta.get("org.monoharness.delivery_probe")
                == Some(&MetaValue::Bool(true));
        if is_delivery_probe {
            let receipt = make_terminal_receipt(
                params.action_id,
                params.capability_id,
                ReceiptOutcome::Done,
                None,
                Some(
                    json!({
                        "d_art_ms": 0,
                        "working_cue_ms": 1_000,
                        "progress_note_ms": 10_000,
                    })
                    .to_string(),
                ),
                Some(TerminationReason::Normal),
                Some(1.0),
                Some(1),
                params.h_act,
                Time::from_millis(self.clock_now_ms),
            );
            return Ok(ActionExecuteResult {
                accepted: true,
                receipt: Some(receipt),
            });
        }

        let payload_bytes = params.payload.as_bytes();
        let payload_empty = payload_bytes.iter().all(u8::is_ascii_whitespace);
        let mut payload_val: Value = if payload_empty {
            // Tolerate an empty payload for capabilities whose arguments are optional.
            Value::Object(serde_json::Map::new())
        } else {
            match serde_json::from_slice::<Value>(payload_bytes) {
                Ok(Value::Object(map)) => Value::Object(map),
                _ => {
                    let receipt = make_terminal_receipt(
                        params.action_id,
                        params.capability_id,
                        ReceiptOutcome::Failed,
                        Some("ERR_INVALID_PAYLOAD".to_owned()),
                        Some("payload must be a JSON object".to_owned()),
                        Some(TerminationReason::Normal),
                        Some(0.0),
                        Some(0),
                        params.h_act,
                        Time::from_millis(self.clock_now_ms),
                    );
                    return Ok(ActionExecuteResult {
                        accepted: true,
                        receipt: Some(receipt),
                    });
                }
            }
        };

        if cap_str == "workspace.run" {
            // Correlation comes from the dispatch envelope, never model arguments.
            payload_val["_origin_action_id"] = json!(params.action_id.as_str());
        }
        let receipt = match self.execute_capability(cap_str, &payload_val, &params.audience) {
            Ok(result_json) => make_terminal_receipt(
                params.action_id,
                params.capability_id,
                ReceiptOutcome::Done,
                None,
                Some(result_json.to_string()),
                Some(TerminationReason::Normal),
                Some(1.0),
                Some(1),
                params.h_act,
                Time::from_millis(self.clock_now_ms),
            ),
            Err(op_err) if op_err.refused => make_refused_receipt(
                params.action_id,
                params.capability_id,
                op_err.reason_code,
                op_err.detail,
                params.h_act,
                Time::from_millis(self.clock_now_ms),
            ),
            Err(op_err) => make_terminal_receipt(
                params.action_id,
                params.capability_id,
                ReceiptOutcome::Failed,
                Some(op_err.reason_code.to_owned()),
                Some(op_err.detail),
                Some(TerminationReason::Normal),
                Some(0.0),
                Some(0),
                params.h_act,
                Time::from_millis(self.clock_now_ms),
            ),
        };

        Ok(ActionExecuteResult {
            accepted: true,
            receipt: Some(receipt),
        })
    }

    fn cancel(&mut self, params: ActionCancelParams) -> Result<ActionCancelResult, Waist2Error> {
        self.held_actions.remove(&params.action_id);
        let action_id = params.action_id.as_str();
        self.bg_jobs.cancel_action(action_id);
        if self.bg_jobs.finish_cancel(action_id) {
            return Ok(ActionCancelResult {
                cancelled: false,
                receipt: None,
            });
        }
        let receipt = make_terminal_receipt(
            params.action_id,
            CapabilityId::new("workspace.run"),
            ReceiptOutcome::Failed,
            Some("canceled_by_core".to_owned()),
            params.reason,
            Some(TerminationReason::CanceledByCore),
            Some(0.0),
            Some(0),
            None,
            Time::from_millis(self.clock_now_ms),
        );
        Ok(ActionCancelResult {
            cancelled: true,
            receipt: Some(receipt),
        })
    }

    fn resolve_approval(
        &mut self,
        params: ApprovalResolveParams,
    ) -> Result<ApprovalResolveResult, Waist2Error> {
        if self.held_actions.remove(&params.action_id) {
            return Ok(ApprovalResolveResult { applied: true });
        }
        Ok(ApprovalResolveResult { applied: false })
    }

    fn on_percept(&mut self, params: PerceptEmitParams) -> Result<PerceptEmitResult, Waist2Error> {
        if params.audience.as_ref().is_none_or(Audience::is_empty) {
            return Err(Waist2Error::undeclared_audience());
        }
        if params.place != self.place {
            return Err(Waist2Error::invalid_receipt_transition(format!(
                "percept place '{}' is not owned by plugin-workspace",
                params.place
            )));
        }
        Ok(PerceptEmitResult { accepted: true })
    }
}

#[derive(Debug)]
pub(crate) struct OpError {
    reason_code: &'static str,
    detail: String,
    refused: bool,
}

impl OpError {
    pub(crate) fn failed(reason_code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            reason_code,
            detail: detail.into(),
            refused: false,
        }
    }

    pub(crate) fn cancelled() -> Self {
        Self::failed("canceled_by_core", "the command was cancelled")
    }

    pub(crate) fn refused(reason_code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            reason_code,
            detail: detail.into(),
            refused: true,
        }
    }
}

impl From<SandboxError> for OpError {
    fn from(err: SandboxError) -> Self {
        Self {
            reason_code: err.reason_code(),
            refused: err.is_refusal(),
            detail: err.to_string(),
        }
    }
}

/// Heuristic: shell commands whose purpose is deleting files (`rm`, `shred`,
/// `truncate`, `find ... -delete`, `unlink`). Cleanup runs stay allowed over quota.
fn command_looks_like_cleanup(command: &str) -> bool {
    command.split_whitespace().any(|tok| {
        matches!(
            tok.trim_matches(|c| matches!(c, ';' | '&' | '|' | '(' | ')')),
            "rm" | "shred" | "truncate" | "unlink" | "-delete"
        )
    })
}

/// Derives `(soul_id, session_place)` for a background run from payload fields the
/// gateway/model may set (`soul_id`, `session_place`, `place`), falling back to the
/// soul segment of a `web:<soul>:<session>` place.
fn bg_run_origin(payload: &Value) -> (String, String) {
    let session_place = payload
        .get("session_place")
        .or_else(|| payload.get("place"))
        .or_else(|| payload.get("_place"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_default()
        .to_owned();
    let mut soul_id = payload
        .get("soul_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_default()
        .to_owned();
    if soul_id.is_empty()
        && session_place.starts_with("web:")
        && let Some(seg) = session_place.split(':').nth(1)
    {
        soul_id = seg.to_owned();
    }
    (soul_id, session_place)
}

fn tail_str(text: &str) -> String {
    const TAIL_CHARS: usize = 4096;
    if text.chars().count() <= TAIL_CHARS {
        return text.to_owned();
    }
    text.chars()
        .skip(text.chars().count() - TAIL_CHARS)
        .collect()
}

fn artifact_blob_handle(obj: &serde_json::Map<String, Value>, actor_key: &str) -> String {
    let artifact_id = obj.get("id").and_then(Value::as_str).unwrap_or("");
    let source_path = obj
        .get("source_path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let rel_path = source_path
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!(".artifacts/{artifact_id}.json"));
    format!("ws/{actor_key}/{rel_path}")
}

fn attach_artifact_blob_handle(mut val: Value, actor_key: &str) -> Value {
    if let Some(obj) = val.as_object_mut() {
        let blob_handle = artifact_blob_handle(obj, actor_key);
        obj.insert("blob_handle".to_owned(), Value::String(blob_handle));
    }
    val
}

fn attach_artifact_list_blob_handles(mut val: Value, actor_key: &str) -> Value {
    if let Some(list) = val.get_mut("artifacts").and_then(Value::as_array_mut) {
        for item in list {
            if let Some(obj) = item.as_object_mut() {
                let blob_handle = artifact_blob_handle(obj, actor_key);
                obj.insert("blob_handle".to_owned(), Value::String(blob_handle));
            }
        }
    }
    val
}

fn attach_artifact_ui_parts(mut val: Value, actor_key: &str) -> Value {
    let Some(obj) = val.as_object_mut() else {
        return val;
    };
    let artifact_id = obj
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let title = obj
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or(&artifact_id)
        .to_owned();
    let source_path = obj
        .get("source_path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let name = source_path
        .as_deref()
        .and_then(|p| Path::new(p).file_name().and_then(|n| n.to_str()))
        .unwrap_or(&title)
        .to_owned();
    let mime = obj
        .get("mime_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("application/octet-stream")
        .to_owned();
    let version = obj
        .get("current_version")
        .and_then(Value::as_u64)
        .unwrap_or(1);
    let blob_handle = artifact_blob_handle(obj, actor_key);

    obj.insert("blob_handle".to_owned(), Value::String(blob_handle.clone()));
    obj.insert(
        "ui_parts".to_owned(),
        json!([{
            "kind": "artifact",
            "data": {
                "artifact_id": artifact_id,
                "title": title,
                "name": name,
                "mime": mime,
                "version": version,
                "blob_handle": blob_handle,
            }
        }]),
    );
    val
}

pub(crate) fn required_nonempty_str<'a>(
    payload: &'a Value,
    field: &str,
) -> Result<&'a str, OpError> {
    let val = payload
        .get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            OpError::failed(
                "ERR_INVALID_ARGS",
                format!("missing or empty string field '{field}'"),
            )
        })?;
    Ok(val)
}

fn required_str_any<'a>(payload: &'a Value, fields: &[&str]) -> Result<&'a str, OpError> {
    for field in fields {
        if let Some(val) = payload
            .get(*field)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Ok(val);
        }
    }
    let primary = fields.first().copied().unwrap_or("value");
    Err(OpError::failed(
        "ERR_INVALID_ARGS",
        format!("missing or empty string field '{primary}'"),
    ))
}

fn validate_glob_pattern(pattern: &str) -> Result<(), OpError> {
    if pattern.contains('\0') {
        return Err(OpError::refused(
            "ERR_PATH_OUTSIDE_SANDBOX",
            "null byte is not allowed in glob pattern",
        ));
    }
    let normalized = pattern.trim().replace('\\', "/");
    if normalized.starts_with('/') {
        return Err(OpError::refused(
            "ERR_PATH_OUTSIDE_SANDBOX",
            format!("{pattern} is outside your workspace"),
        ));
    }
    let bytes = normalized.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(OpError::refused(
            "ERR_PATH_OUTSIDE_SANDBOX",
            format!("{pattern} is outside your workspace"),
        ));
    }
    if normalized.split('/').any(|seg| seg == "..") {
        return Err(OpError::refused(
            "ERR_PATH_OUTSIDE_SANDBOX",
            format!("{pattern} is outside your workspace"),
        ));
    }
    Ok(())
}

fn compile_glob(pattern: &str) -> Result<Regex, OpError> {
    let normalized = pattern.trim().replace('\\', "/");
    let chars: Vec<char> = normalized.chars().collect();
    let mut regex_str = String::from("^");
    let mut i = 0usize;

    while i < chars.len() {
        if chars[i] == '*' && chars.get(i + 1) == Some(&'*') {
            if chars.get(i + 2) == Some(&'/') {
                regex_str.push_str("(?:.*/)?");
                i += 3;
            } else {
                regex_str.push_str(".*");
                i += 2;
            }
        } else if chars[i] == '*' {
            regex_str.push_str("[^/]*");
            i += 1;
        } else if chars[i] == '?' {
            regex_str.push_str("[^/]");
            i += 1;
        } else {
            let ch = chars[i];
            if matches!(
                ch,
                '.' | '+' | '(' | ')' | '[' | ']' | '{' | '}' | '^' | '$' | '|' | '\\'
            ) {
                regex_str.push('\\');
            }
            regex_str.push(ch);
            i += 1;
        }
    }
    regex_str.push('$');

    Regex::new(&regex_str)
        .map_err(|e| OpError::failed("ERR_INVALID_ARGS", format!("invalid glob pattern: {e}")))
}

fn collect_sandbox_files(canonical_root: &Path, start: &Path) -> Result<Vec<PathBuf>, OpError> {
    if start.is_file() {
        let canon = fs::canonicalize(start).map_err(|e| {
            SandboxError::Io(format!("failed to canonicalize '{}': {e}", start.display()))
        })?;
        if !canon.starts_with(canonical_root) {
            return Err(SandboxError::PathOutsideSandbox(
                "file escapes workspace sandbox".to_owned(),
            )
            .into());
        }
        return Ok(vec![canon]);
    }

    let mut visited_dirs = BTreeSet::new();
    let mut stack = vec![start.to_path_buf()];
    let mut files = Vec::new();

    while let Some(dir) = stack.pop() {
        let Ok(canon_dir) = fs::canonicalize(&dir) else {
            continue;
        };
        if !canon_dir.starts_with(canonical_root) || !visited_dirs.insert(canon_dir.clone()) {
            continue;
        }

        let Ok(entries) = fs::read_dir(&canon_dir) else {
            continue;
        };
        let mut child_paths: Vec<PathBuf> =
            entries.filter_map(Result::ok).map(|e| e.path()).collect();
        child_paths.sort();

        for path in child_paths {
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                files.push(path);
            }
        }
    }

    files.sort();
    Ok(files)
}

fn build_effective_path(extra_path: &[String]) -> String {
    let mut dirs: Vec<String> = Vec::new();
    for raw in SAFE_PATH_ENV
        .split(':')
        .chain(extra_path.iter().map(String::as_str))
    {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !dirs.iter().any(|existing| existing == trimmed) {
            dirs.push(trimmed.to_owned());
        }
    }
    dirs.join(":")
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn find_on_path(bin_name: &str, effective_path: &str) -> Option<PathBuf> {
    for dir in effective_path.split(':').filter(|s| !s.is_empty()) {
        let candidate = Path::new(dir).join(bin_name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn probe_runtime_version(bin_path: &Path, args: &[&str], effective_path: &str) -> Option<String> {
    let mut cmd = Command::new(bin_path);
    cmd.args(args)
        .env_clear()
        .env("PATH", effective_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(node_path) = std::env::var_os("NODE_PATH").filter(|v| !v.is_empty()) {
        cmd.env("NODE_PATH", node_path);
    }
    let mut child = cmd.spawn().ok()?;

    let stdout_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let stderr_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let (done_tx, done_rx) = mpsc::channel::<()>();
    if let Some(stdout) = child.stdout.take() {
        spawn_capped_reader(stdout, Arc::clone(&stdout_buf), 4096, done_tx.clone());
    } else {
        let _ = done_tx.send(());
    }
    if let Some(stderr) = child.stderr.take() {
        spawn_capped_reader(stderr, Arc::clone(&stderr_buf), 4096, done_tx);
    } else {
        let _ = done_tx.send(());
    }

    let deadline = Instant::now() + RUNTIME_PROBE_TIMEOUT;
    let success = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    terminate_child_process_group(&mut child);
                    return None;
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(_) => {
                terminate_child_process_group(&mut child);
                return None;
            }
        }
    };

    let drain_deadline = Instant::now() + Duration::from_millis(100);
    for _ in 0..2 {
        let rem = drain_deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() || done_rx.recv_timeout(rem).is_err() {
            break;
        }
    }

    if !success {
        return None;
    }

    let stdout_str = stdout_buf
        .lock()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    let stderr_str = stderr_buf
        .lock()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    let first_line = stdout_str
        .lines()
        .chain(stderr_str.lines())
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("installed");

    let cleaned = first_line
        .split(" Copyright")
        .next()
        .unwrap_or(first_line)
        .trim();
    let capped: String = cleaned.chars().take(96).collect();
    Some(capped)
}

fn probe_runtimes(effective_path: &str) -> Vec<DetectedRuntime> {
    const SPECS: &[(&[&str], &[&str])] = &[
        (&["node"], &["--version"]),
        (&["npm"], &["--version"]),
        (&["npx"], &["--version"]),
        (&["pnpm"], &["--version"]),
        (&["python3"], &["--version"]),
        (&["uv"], &["--version"]),
        (&["uvx"], &["--version"]),
        (&["ffmpeg"], &["-version"]),
        (&["ffprobe"], &["-version"]),
        (&["pandoc"], &["--version"]),
        (&["chromium", "google-chrome"], &["--version"]),
        (&["git"], &["--version"]),
        (&["cargo"], &["--version"]),
        (&["go"], &["version"]),
    ];

    let mut runtimes = Vec::new();
    for (candidates, args) in SPECS {
        for &bin_name in *candidates {
            if let Some(bin_path) = find_on_path(bin_name, effective_path)
                && let Some(version) = probe_runtime_version(&bin_path, args, effective_path)
            {
                runtimes.push(DetectedRuntime {
                    name: bin_name.to_owned(),
                    path: bin_path.display().to_string(),
                    version,
                });
                break;
            }
        }
    }
    runtimes
}

fn concise_version(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("Python ")
        .or_else(|| trimmed.strip_prefix("git version "))
        .or_else(|| trimmed.strip_prefix("ffmpeg version "))
        .or_else(|| trimmed.strip_prefix("go version "))
        .or_else(|| trimmed.strip_prefix("pandoc "))
        .unwrap_or(trimmed);
    let first_token = stripped.split_whitespace().next().unwrap_or(stripped);
    first_token.chars().take(32).collect()
}

fn format_concise_runtime_summary(runtimes: &[DetectedRuntime]) -> String {
    if runtimes.is_empty() {
        return "none detected on PATH".to_owned();
    }
    runtimes
        .iter()
        .map(|rt| format!("{} ({})", rt.name, concise_version(&rt.version)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Ends every process in the child's group: a polite signal first, then a forced one for
/// whatever is left, even when the shell itself is already gone.
fn terminate_child_process_group(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        // The child is not reaped before the last signal, so its group id cannot be reused.
        signal_process_group(child.id(), "-TERM");
        thread::sleep(TERMINATION_GRACE);
        signal_process_group(child.id(), "-KILL");
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(unix)]
fn signal_process_group(pgid: u32, signal: &str) {
    let _ = Command::new("sh")
        .args(["-c", "kill \"$1\" -\"$2\" 2>/dev/null || true", "_", signal])
        .arg(pgid.to_string())
        .env_clear()
        .env("PATH", SAFE_PATH_ENV)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn spawn_capped_reader<R: Read + Send + 'static>(
    mut stream: R,
    target: Arc<Mutex<Vec<u8>>>,
    cap: usize,
    done_tx: mpsc::Sender<()>,
) {
    thread::spawn(move || {
        let mut chunk = [0u8; 4096];
        loop {
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if let Ok(mut buf) = target.lock()
                        && buf.len() < cap
                    {
                        let room = cap - buf.len();
                        buf.extend_from_slice(&chunk[..n.min(room)]);
                    }
                }
            }
        }
        let _ = done_tx.send(());
    });
}

/// Combined workspace + PDF body serving one Waist-2 identity (`plugin-workspace` /
/// `cap:workspace`). Workspace capabilities route to [`WorkspaceBody`]; `pdf.*` capabilities
/// route to [`PdfReaderBody`], preserving each inner body's audience, place-ownership,
/// held-action, and attachment-access checks. The PDF surface is core: it is always
/// disclosed, so tenant configs carrying a legacy `pdf_enabled = false` still serve `pdf.*`
/// (the key is accepted for compatibility and has no disabling effect).
pub struct WorkspacePdfBody {
    workspace: WorkspaceBody,
    pdf: Option<PdfReaderBody>,
}

impl WorkspacePdfBody {
    /// Builds the combined body from canonical `workspace.toml` configuration. The `[pdf]`
    /// section and `MONOHARNESS_EMBED_ENDPOINT` override feed the PDF body; PDF state lives in
    /// `state_dir` alongside workspace state.
    #[must_use]
    pub fn new(config: WorkspaceConfig, state_dir: Option<PathBuf>) -> Self {
        let pdf_enabled = config.pdf_enabled;
        let mut pdf_config = config.pdf.clone();
        if let Some(ep) = crate::pdf_config::load_embed_endpoint_from_env() {
            pdf_config.embed_endpoint = Some(ep);
        }
        let workspace = WorkspaceBody::with_config(config);
        Self::from_workspace(workspace, pdf_config, pdf_enabled, state_dir)
    }

    /// Builds the combined body around a preconfigured workspace body (e.g. CLI `--root` /
    /// `--body-id` / `--place` overrides), aligning the PDF body's identity to it.
    #[must_use]
    pub fn from_workspace(
        workspace: WorkspaceBody,
        mut pdf_config: PdfReaderConfig,
        _pdf_enabled: bool,
        state_dir: Option<PathBuf>,
    ) -> Self {
        if let Some(ep) = crate::pdf_config::load_embed_endpoint_from_env() {
            pdf_config.embed_endpoint = Some(ep);
        }
        // PDF is a core capability surface and is always disclosed; the legacy
        // `pdf_enabled` config key no longer disables it.
        let pdf = PdfReaderBody::new(pdf_config, state_dir)
            .with_body_id(workspace.body_id.clone())
            .with_place(workspace.place.clone());
        Self {
            workspace,
            pdf: Some(pdf),
        }
    }

    /// Attaches the Gateway `blob/get` resolver used by `pdf.index` and `workspace.stage_blob`.
    #[must_use]
    pub fn with_blob_resolver(mut self, resolver: Arc<dyn PdfBlobResolver>) -> Self {
        self.workspace = self.workspace.with_blob_resolver(Arc::clone(&resolver));
        if let Some(pdf) = self.pdf.take() {
            self.pdf = Some(pdf.with_blob_resolver(resolver));
        }
        self
    }

    /// Returns the inner workspace body.
    #[must_use]
    pub fn workspace(&self) -> &WorkspaceBody {
        &self.workspace
    }

    /// Serves a Waist-2 `blob/get` request against the inner workspace body.
    pub fn handle_blob_get(
        &self,
        params: &monoharness_body_sdk::BlobGetParams,
    ) -> Result<monoharness_body_sdk::BlobGetResult, Waist2Error> {
        self.workspace.handle_blob_get(params)
    }

    /// Serves a Waist-2 `blob/get` request and returns the inferred MIME type.
    pub fn handle_blob_get_with_mime(
        &self,
        params: &monoharness_body_sdk::BlobGetParams,
    ) -> Result<(monoharness_body_sdk::BlobGetResult, String), Waist2Error> {
        self.workspace.handle_blob_get_with_mime(params)
    }

    /// Handles a subscribed host lifecycle event against the inner workspace body.
    pub fn handle_event(&self, event: &str, payload: &Value) -> Result<Value, String> {
        self.workspace.handle_event(event, payload)
    }

    /// Returns the inner PDF body (always present; PDF capabilities are core).
    #[must_use]
    pub fn pdf(&self) -> Option<&PdfReaderBody> {
        self.pdf.as_ref()
    }

    /// Advances the virtual clock on both inner bodies.
    pub fn set_now_ms(&mut self, now_ms: u64) {
        self.workspace.set_now_ms(now_ms);
        if let Some(pdf) = &mut self.pdf {
            pdf.set_now_ms(now_ms);
        }
    }

    fn is_pdf_capability(capability_id: &str) -> bool {
        matches!(
            capability_id,
            "pdf.index" | "pdf.search" | "pdf.read_page" | "pdf.list" | "pdf.delete"
        )
    }
}

impl BodyHandler for WorkspacePdfBody {
    fn discover(&mut self, params: BodyDiscoverParams) -> Result<BodyDiscoverResult, Waist2Error> {
        let mut result = self.workspace.discover(params)?;
        if let Some(pdf) = &self.pdf {
            let mut capabilities = result.capabilities;
            capabilities.extend(pdf.descriptors());
            sort_capabilities(&mut capabilities);
            result.capabilities = capabilities;
            if !result.places.contains(pdf.place()) {
                result.places.push(pdf.place().clone());
            }
            result.places.sort_by(|a, b| a.as_str().cmp(b.as_str()));
            result.places.dedup();
        }
        Ok(result)
    }

    fn discover_meta(&self) -> Option<Value> {
        let mut meta = self.workspace.discover_meta()?;
        if let Some(pdf) = &self.pdf
            && let Some(pdf_labels) = pdf
                .discover_meta()
                .and_then(|m| m.get("capability_labels").cloned())
                .and_then(|v| v.as_object().cloned())
            && let Some(labels) = meta
                .get_mut("capability_labels")
                .and_then(Value::as_object_mut)
        {
            for (key, value) in pdf_labels {
                labels.insert(key, value);
            }
        }
        Some(meta)
    }

    fn execute(&mut self, params: ActionExecuteParams) -> Result<ActionExecuteResult, Waist2Error> {
        if Self::is_pdf_capability(params.capability_id.as_str()) {
            return match &mut self.pdf {
                Some(pdf) => pdf.execute(params),
                None => Err(Waist2Error::unknown_capability(&params.capability_id)),
            };
        }
        self.workspace.execute(params)
    }

    fn cancel(&mut self, params: ActionCancelParams) -> Result<ActionCancelResult, Waist2Error> {
        let pdf_owned = self
            .pdf
            .as_ref()
            .is_some_and(|pdf| pdf.holds_action(&params.action_id));
        if pdf_owned {
            return self.pdf.as_mut().expect("pdf present").cancel(params);
        }
        self.workspace.cancel(params)
    }

    fn resolve_approval(
        &mut self,
        params: ApprovalResolveParams,
    ) -> Result<ApprovalResolveResult, Waist2Error> {
        let pdf_owned = self
            .pdf
            .as_ref()
            .is_some_and(|pdf| pdf.holds_action(&params.action_id));
        if pdf_owned {
            return self
                .pdf
                .as_mut()
                .expect("pdf present")
                .resolve_approval(params);
        }
        self.workspace.resolve_approval(params)
    }

    fn on_percept(&mut self, params: PerceptEmitParams) -> Result<PerceptEmitResult, Waist2Error> {
        self.workspace.on_percept(params)
    }
}

#[cfg(test)]
mod wave3_tests {
    use super::*;
    use std::sync::Arc;
    use tempfile::tempdir;

    struct DummyBlobBridge;
    impl PdfBlobResolver for DummyBlobBridge {
        fn fetch_blob(&self, _blob_ref: &str) -> Result<Vec<u8>, String> {
            Err("not used".to_owned())
        }
        fn put_blob(&self, bytes: &[u8], mime_type: Option<&str>) -> Result<String, String> {
            Ok(format!(
                "blob:{}:{}",
                bytes.len(),
                mime_type.unwrap_or("bin")
            ))
        }
    }

    #[test]
    fn probe_runtimes_has_no_hardcoded_npm_package_names() {
        let probed = probe_runtimes("");
        assert!(
            probed.iter().all(|r| r.name != "remotion"),
            "probe_runtimes must only inspect generic toolchains: {probed:?}"
        );
    }

    #[test]
    fn workspace_run_auto_promotes_to_background_after_window() {
        let dir = tempdir().unwrap();
        let cfg = WorkspaceConfig {
            root: Some(dir.path().display().to_string()),
            run_enabled: true,
            ..Default::default()
        };
        let body = WorkspaceBody::with_config(cfg);
        let (tx, rx) = std::sync::mpsc::channel();
        body.set_bg_completion_hook(Arc::new(move |payload| {
            let _ = tx.send(payload);
        }));
        let actor_root = dir.path().join("per_owner");
        fs::create_dir_all(&actor_root).unwrap();
        let res = body
            .cap_run(
                "per_owner",
                &actor_root,
                &json!({
                    "command": "sleep 2; echo done",
                    "_origin_action_id": "act-promotion",
                    "auto_bg_secs": 1,
                    "timeout": 30,
                    "session_place": "web:soul:test"
                }),
                1_000_000,
                &Audience::empty(),
            )
            .expect("long run must promote to background instead of blocking");
        assert_eq!(
            res["promoted_to_bg"], true,
            "expected promotion payload: {res}"
        );
        assert_eq!(res["status"], "running_in_background");
        assert_eq!(res["origin_action_id"], "act-promotion");
        assert_eq!(res["running"], true);
        let job_id = res["job_id"].as_str().expect("job_id string");
        assert!(job_id.starts_with("bg-"));
        assert!(res["elapsed_ms"].as_u64().is_some());
        let completed = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("bg_job_completed hook must fire when promoted command finishes");
        assert_eq!(completed["kind"], "bg_job_completed");
        assert_eq!(completed["job_id"], job_id);
        assert_eq!(completed["origin_action_id"], res["origin_action_id"]);
        assert_eq!(completed["exit_code"], 0);
        assert_eq!(completed["session_place"], "web:soul:test");
        assert!(rx.try_recv().is_err());
        body.shutdown_bg_jobs();
    }

    #[test]
    fn workspace_run_cleanup_allowed_over_quota() {
        let dir = tempdir().unwrap();
        let cfg = WorkspaceConfig {
            root: Some(dir.path().display().to_string()),
            run_enabled: true,
            default_quota_bytes: 256,
            ..Default::default()
        };
        let body = WorkspaceBody::with_config(cfg);
        let actor_root = dir.path().join("per_owner");
        fs::create_dir_all(&actor_root).unwrap();
        fs::write(actor_root.join("big.bin"), vec![b'x'; 4096]).unwrap();
        let res = body
            .cap_run(
                "per_owner",
                &actor_root,
                &json!({ "command": "rm -f big.bin" }),
                256,
                &Audience::empty(),
            )
            .expect("rm cleanup must be allowed even while over quota");
        assert_eq!(res["exit_code"], 0);
        assert!(!actor_root.join("big.bin").exists());
    }

    #[test]
    fn workspace_run_excludes_transient_cache_dirs_and_supports_export_blob() {
        let dir = tempdir().unwrap();
        let cfg = WorkspaceConfig {
            root: Some(dir.path().display().to_string()),
            run_enabled: true,
            default_quota_bytes: 256,
            ..Default::default()
        };

        let body = WorkspaceBody::with_config(cfg).with_blob_resolver(Arc::new(DummyBlobBridge));
        let actor_root = dir.path().join("per_owner");
        let nm = actor_root.join("node_modules").join("pkg");
        fs::create_dir_all(&nm).unwrap();
        // Exceed workspace quota strictly inside transient `node_modules/` cache.
        fs::write(nm.join("bundle.js"), vec![b'x'; 2048]).unwrap();

        let res = body
            .cap_run(
                "per_owner",
                &actor_root,
                &json!({ "command": "echo ok" }),
                256,
                &Audience::empty(),
            )
            .expect("transient node_modules must not fail workspace.run quota pre-flight");
        assert_eq!(res["exit_code"], 0);

        // Deliverable inside workspace exports cleanly via workspace.export_blob.
        let pdf_path = actor_root.join("deliverable.pdf");
        fs::write(&pdf_path, b"%PDF-1.4\nhello").unwrap();
        let exported = body
            .cap_export_blob(&actor_root, &json!({ "path": "deliverable.pdf" }))
            .expect("export_blob");
        assert_eq!(exported["mime"], "application/pdf");
        assert_eq!(exported["filename"], "deliverable.pdf");
        assert_eq!(exported["blob_ref"], "blob:14:application/pdf");
    }
}
