//! Workspace-owned versioned artifacts persisted per actor under `.artifacts/<id>.json`.
//!
//! All reads and writes stay confined inside the actor's sandboxed workspace root and
//! honor the per-workspace file-size and disk-quota limits enforced by [`crate::sandbox`].

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use monoharness_body_sdk::sha256_hex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::OpError;
use crate::required_nonempty_str;
use crate::sandbox::{
    SandboxError, check_write_limits, display_relative, infer_mime_type, resolve_in_sandbox,
    validate_utf8_text, write_atomic,
};

/// Subdirectory inside each actor's sandbox root holding artifact JSON files.
pub const ARTIFACTS_DIR_NAME: &str = ".artifacts";

/// Maximum allowed length in bytes for an artifact identifier.
pub const MAX_ARTIFACT_ID_LEN: usize = 128;

static ARTIFACT_ID_SEQ: AtomicU64 = AtomicU64::new(1);

fn default_mime() -> String {
    "text/plain".to_owned()
}

fn default_kind() -> String {
    "markdown".to_owned()
}

fn default_origin() -> String {
    "manual".to_owned()
}

fn default_bundle_kind() -> String {
    "single".to_owned()
}

fn is_single_bundle(kind: &str) -> bool {
    kind == "single"
}

fn default_file_encoding() -> String {
    "utf8".to_owned()
}

fn is_generic_title(title: &str) -> bool {
    let normalized = title.trim().to_ascii_lowercase();
    normalized.is_empty()
        || matches!(
            normalized.as_str(),
            "untitled" | "artifact" | "mono — markdown" | "mono - markdown" | "new artifact"
        )
}

fn truncate_title_clean(raw: &str, max_chars: usize) -> String {
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let mut out: String = collapsed
        .chars()
        .take(max_chars.saturating_sub(1))
        .collect();
    if let Some(last_space) = out.rfind(' ')
        && last_space >= max_chars / 2
    {
        out.truncate(last_space);
    }
    out.push('…');
    out
}

/// Derives a meaningful fallback title from artifact content when the caller
/// omits `title` or passes a generic placeholder such as `"Mono — markdown"`.
fn infer_title_from_content(content: &str, kind: &str) -> String {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return if kind.eq_ignore_ascii_case("html") {
            "HTML Preview".to_owned()
        } else {
            "Note".to_owned()
        };
    }
    if kind.eq_ignore_ascii_case("html") {
        let lower = trimmed.to_ascii_lowercase();
        if let Some(start) = lower.find("<title>")
            && let Some(end) = lower[start + 7..].find("</title>")
        {
            let candidate = trimmed[start + 7..start + 7 + end].trim();
            if !is_generic_title(candidate) {
                return truncate_title_clean(candidate, 64);
            }
        }
        if let Some(start) = lower.find("<h1")
            && let Some(gt) = lower[start..].find('>')
            && let Some(end) = lower[start + gt + 1..].find("</h1>")
        {
            let candidate = trimmed[start + gt + 1..start + gt + 1 + end].trim();
            if !is_generic_title(candidate) {
                return truncate_title_clean(candidate, 64);
            }
        }
    }
    for line in trimmed.lines() {
        let clean = line.trim();
        if clean.is_empty() || clean.starts_with("```") {
            continue;
        }
        let heading = clean.trim_start_matches('#').trim();
        if clean.starts_with('#') && !heading.is_empty() {
            return truncate_title_clean(heading, 64);
        }
        let plain = clean.trim_start_matches(['-', '*', '>', ' ']).trim();
        if !plain.is_empty() && !is_generic_title(plain) {
            return truncate_title_clean(plain, 64);
        }
    }
    "Note".to_owned()
}

/// A single file entry inside a multi-file `"project"` artifact bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactBundleFile {
    pub path: String,
    pub content: String,
    #[serde(default = "default_mime")]
    pub mime: String,
    #[serde(default = "default_file_encoding")]
    pub encoding: String,
}

/// A single immutable revision of an [`Artifact`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactVersion {
    /// 1-based revision number (`1`, `2`, ...); `0` only in legacy files
    /// written before versioning, normalized on load.
    #[serde(default)]
    pub version: u64,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub mime_type: Option<String>,
    pub created_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_file: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<ArtifactBundleFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_dir: Option<String>,
}

/// Workspace-owned artifact record persisted under `.artifacts/<id>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub content: String,
    #[serde(default = "default_mime")]
    pub mime_type: String,
    /// UI-facing artifact kind (`markdown`, `code`, `html`, `svg`, ...).
    #[serde(default = "default_kind")]
    pub kind: String,
    #[serde(default)]
    pub soul_id: Option<String>,
    #[serde(default)]
    pub place: Option<String>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default = "default_origin")]
    pub origin: String,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    #[serde(default)]
    pub versions: Vec<ArtifactVersion>,
    #[serde(
        default = "default_bundle_kind",
        skip_serializing_if = "is_single_bundle"
    )]
    pub bundle_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_file: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<ArtifactBundleFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
}

impl Artifact {
    /// Highest 1-based revision number present (`0` for a versionless legacy record).
    #[must_use]
    pub fn current_version(&self) -> u64 {
        self.versions.iter().map(|v| v.version).max().unwrap_or(0)
    }

    /// Next revision number (`current_version + 1`), never duplicating an existing version.
    #[must_use]
    pub fn next_version(&self) -> u64 {
        self.current_version() + 1
    }

    /// Assigns sequential 1-based numbers to any legacy entries with `version == 0`.
    pub fn normalize_versions(&mut self) {
        let mut prev = 0u64;
        for v in &mut self.versions {
            if v.version == 0 {
                prev = prev.saturating_add(1);
                v.version = prev;
            } else {
                prev = prev.max(v.version);
            }
        }
    }

    /// Resolves lightweight preview metadata for sandboxed iframe / rich rendering.
    #[must_use]
    pub fn preview_summary(&self) -> Value {
        resolve_preview_metadata(
            &self.bundle_kind,
            &self.kind,
            &self.mime_type,
            self.entry_file.as_deref(),
            &self.files,
        )
    }

    /// Serializes the artifact into the canonical JSON object expected by MonoHarness web/UI.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "title": self.title,
            "kind": self.kind,
            "content": self.content,
            "mime_type": self.mime_type,
            "soul_id": self.soul_id,
            "place": self.place,
            "pinned": self.pinned,
            "origin": self.origin,
            "created_at_ms": self.created_at_ms,
            "updated_at_ms": self.updated_at_ms,
            "current_version": self.current_version(),
            "versions": self.versions,
            "bundle_kind": self.bundle_kind,
            "entry_file": self.entry_file,
            "files": self.files,
            "workspace_dir": self.workspace_dir,
            "source_path": self.source_path,
            "preview": self.preview_summary(),
        })
    }
}

fn classify_preview_kind(entry_or_kind: &str, mime: &str) -> &'static str {
    let lower_name = entry_or_kind.trim().to_ascii_lowercase();
    let lower_mime = mime.trim().to_ascii_lowercase();
    if lower_name == "html"
        || lower_name.ends_with(".html")
        || lower_name.ends_with(".htm")
        || lower_mime == "text/html"
    {
        "html"
    } else if lower_name == "svg" || lower_name.ends_with(".svg") || lower_mime == "image/svg+xml" {
        "svg"
    } else if lower_name == "mermaid"
        || lower_name.ends_with(".mmd")
        || lower_name.ends_with(".mermaid")
        || lower_mime == "text/vnd.mermaid"
    {
        "mermaid"
    } else if lower_name == "markdown"
        || lower_name.ends_with(".md")
        || lower_name.ends_with(".markdown")
        || lower_mime == "text/markdown"
    {
        "markdown"
    } else if lower_name.ends_with(".mp4")
        || lower_name.ends_with(".webm")
        || lower_name.ends_with(".mov")
        || lower_name.ends_with(".m4v")
        || lower_mime.starts_with("video/")
    {
        "video"
    } else if lower_name.ends_with(".mp3")
        || lower_name.ends_with(".wav")
        || lower_name.ends_with(".ogg")
        || lower_name.ends_with(".m4a")
        || lower_name.ends_with(".flac")
        || lower_name.ends_with(".aac")
        || lower_mime.starts_with("audio/")
    {
        "audio"
    } else if lower_name.ends_with(".png")
        || lower_name.ends_with(".jpg")
        || lower_name.ends_with(".jpeg")
        || lower_name.ends_with(".gif")
        || lower_name.ends_with(".webp")
        || lower_name.ends_with(".avif")
        || lower_name.ends_with(".bmp")
        || lower_name.ends_with(".ico")
        || (lower_mime.starts_with("image/") && lower_mime != "image/svg+xml")
    {
        "image"
    } else if lower_name.ends_with(".pdf") || lower_mime == "application/pdf" {
        "pdf"
    } else if lower_name.ends_with(".csv")
        || lower_name.ends_with(".tsv")
        || lower_name.ends_with(".xlsx")
        || lower_name.ends_with(".xls")
        || lower_name.ends_with(".ods")
        || matches!(
            lower_mime.as_str(),
            "text/csv"
                | "text/tab-separated-values"
                | "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
                | "application/vnd.ms-excel"
                | "application/vnd.oasis.opendocument.spreadsheet"
        )
    {
        "spreadsheet"
    } else if lower_name.ends_with(".docx")
        || lower_mime == "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
    {
        "document"
    } else if lower_name.ends_with(".pptx")
        || lower_mime == "application/vnd.openxmlformats-officedocument.presentationml.presentation"
    {
        "presentation"
    } else if lower_name.ends_with(".obj")
        || lower_name.ends_with(".stl")
        || lower_name.ends_with(".gltf")
        || lower_name.ends_with(".glb")
        || matches!(
            lower_mime.as_str(),
            "model/obj" | "model/stl" | "model/gltf+json" | "model/gltf-binary"
        )
    {
        "3d"
    } else if lower_name.ends_with(".json") || lower_mime == "application/json" {
        "json"
    } else if lower_name.ends_with(".yaml")
        || lower_name.ends_with(".yml")
        || lower_mime == "application/yaml"
    {
        "yaml"
    } else {
        "none"
    }
}

fn infer_entry_file(files: &[ArtifactBundleFile]) -> Option<String> {
    if files.is_empty() {
        return None;
    }
    if let Some(exact) = files
        .iter()
        .find(|f| f.path.eq_ignore_ascii_case("index.html"))
    {
        return Some(exact.path.clone());
    }
    if let Some(nested_index) = files
        .iter()
        .filter(|f| f.path.to_ascii_lowercase().ends_with("/index.html"))
        .min_by_key(|f| f.path.len())
    {
        return Some(nested_index.path.clone());
    }
    for ext in [".html", ".htm", ".svg", ".mmd", ".mermaid", ".md"] {
        if let Some(found) = files
            .iter()
            .find(|f| f.path.to_ascii_lowercase().ends_with(ext))
        {
            return Some(found.path.clone());
        }
    }
    files.first().map(|f| f.path.clone())
}

fn resolve_preview_metadata(
    bundle_kind: &str,
    kind: &str,
    mime_type: &str,
    entry_file: Option<&str>,
    files: &[ArtifactBundleFile],
) -> Value {
    if bundle_kind == "project" {
        let resolved_entry = entry_file
            .map(ToOwned::to_owned)
            .or_else(|| infer_entry_file(files));
        let entry_record = resolved_entry
            .as_deref()
            .and_then(|p| files.iter().find(|f| f.path == p));
        let entry_mime = entry_record
            .map(|f| f.mime.clone())
            .or_else(|| {
                resolved_entry
                    .as_deref()
                    .map(|p| infer_mime_type(p).to_owned())
            })
            .unwrap_or_else(|| mime_type.to_owned());
        let preview_kind = resolved_entry
            .as_deref()
            .map(|p| classify_preview_kind(p, &entry_mime))
            .unwrap_or_else(|| classify_preview_kind(kind, mime_type));
        let previewable = preview_kind != "none" && (!files.is_empty() || resolved_entry.is_some());
        let asset_paths: Vec<&str> = files
            .iter()
            .filter(|f| resolved_entry.as_deref() != Some(f.path.as_str()))
            .map(|f| f.path.as_str())
            .collect();
        return json!({
            "previewable": previewable,
            "preview_kind": preview_kind,
            "entry_file": resolved_entry,
            "entry_mime": entry_mime,
            "asset_paths": asset_paths,
            "sandbox_mode": "iframe",
        });
    }

    let base_mime = if (mime_type == "text/plain" || mime_type == "application/octet-stream")
        && let Some(ef) = entry_file
    {
        let inferred = infer_mime_type(ef);
        if inferred == "application/octet-stream" {
            mime_type
        } else {
            inferred
        }
    } else {
        mime_type
    };
    let preview_kind = match entry_file {
        Some(ef) if kind == "markdown" || base_mime != "text/plain" => {
            classify_preview_kind(ef, base_mime)
        }
        _ => classify_preview_kind(kind, base_mime),
    };
    let entry_mime = if base_mime == "text/plain" && preview_kind != "none" {
        match preview_kind {
            "html" => "text/html",
            "svg" => "image/svg+xml",
            "mermaid" => "text/vnd.mermaid",
            "markdown" => "text/markdown",
            _ => base_mime,
        }
    } else {
        base_mime
    };
    json!({
        "previewable": preview_kind != "none",
        "preview_kind": preview_kind,
        "entry_file": entry_file,
        "entry_mime": entry_mime,
        "asset_paths": [],
        "sandbox_mode": "iframe",
    })
}

/// Validates an artifact ID against path traversal, separators, null bytes, and invalid chars.
pub(crate) fn validate_artifact_id(raw: &str) -> Result<&str, OpError> {
    if raw.contains('\0') {
        return Err(SandboxError::PathOutsideSandbox(
            "null byte is not allowed in artifact id".to_owned(),
        )
        .into());
    }
    let id = raw.trim();
    if id.is_empty() {
        return Err(OpError::failed(
            "ERR_INVALID_ARGS",
            "missing or empty string field 'id'",
        ));
    }
    let bytes = id.as_bytes();
    let is_drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if id == "."
        || id == ".."
        || id.starts_with('.')
        || id.contains('/')
        || id.contains('\\')
        || id.contains("..")
        || is_drive
    {
        return Err(SandboxError::PathOutsideSandbox(format!(
            "artifact id '{id}' is outside your workspace"
        ))
        .into());
    }
    if id.len() > MAX_ARTIFACT_ID_LEN {
        return Err(OpError::failed(
            "ERR_INVALID_ARGS",
            format!("artifact id exceeds {MAX_ARTIFACT_ID_LEN} bytes"),
        ));
    }
    if id.ends_with('.')
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-' || *b == b'.')
    {
        return Err(OpError::failed(
            "ERR_INVALID_ARGS",
            format!("artifact id '{id}' may only contain [A-Za-z0-9._-]"),
        ));
    }
    Ok(id)
}

fn generate_artifact_id() -> String {
    let seq = ARTIFACT_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = u64::from(std::process::id());
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));

    let mut seed = Vec::with_capacity(32);
    seed.extend_from_slice(&seq.to_le_bytes());
    seed.extend_from_slice(&pid.to_le_bytes());
    seed.extend_from_slice(&nanos.to_le_bytes());
    if let Ok(mut file) = fs::File::open("/dev/urandom") {
        let mut rand_bytes = [0u8; 8];
        if file.read_exact(&mut rand_bytes).is_ok() {
            seed.extend_from_slice(&rand_bytes);
        }
    }
    let hex = sha256_hex(&seed);
    format!("art_{}", &hex[..16])
}

fn resolve_artifact_path(actor_root: &Path, id: &str) -> Result<PathBuf, SandboxError> {
    let rel = format!("{ARTIFACTS_DIR_NAME}/{id}.json");
    let target = resolve_in_sandbox(actor_root, &rel)?;
    if target == actor_root {
        return Err(SandboxError::PathOutsideSandbox(
            "artifact path cannot refer to workspace root".to_owned(),
        ));
    }
    Ok(target)
}

fn optional_raw_str<'a>(payload: &'a Value, field: &str) -> Result<Option<&'a str>, OpError> {
    match payload.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(OpError::failed(
            "ERR_INVALID_ARGS",
            format!("field '{field}' must be a string"),
        )),
    }
}

fn optional_nonempty_trimmed(payload: &Value, field: &str) -> Result<Option<String>, OpError> {
    Ok(optional_raw_str(payload, field)?
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned))
}

fn read_existing_artifact(
    target: &Path,
    id: &str,
    max_file_bytes: u64,
) -> Result<Option<Artifact>, OpError> {
    let meta = match fs::symlink_metadata(target) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(SandboxError::Io(format!("failed to stat artifact '{id}': {e}")).into());
        }
    };
    if meta.is_dir() {
        return Err(
            SandboxError::IsDirectory(format!("artifact path for '{id}' is a directory")).into(),
        );
    }
    if meta.len() > max_file_bytes {
        return Err(SandboxError::FileTooLarge {
            size: meta.len(),
            max: max_file_bytes,
        }
        .into());
    }
    let bytes = fs::read(target)
        .map_err(|e| SandboxError::Io(format!("failed to read artifact '{id}': {e}")))?;
    let mut art: Artifact = serde_json::from_slice(&bytes).map_err(|e| {
        OpError::failed(
            "ERR_ARTIFACT_CORRUPT",
            format!("failed to parse artifact '{id}': {e}"),
        )
    })?;
    art.normalize_versions();
    Ok(Some(art))
}

struct RevisionPatch {
    content: String,
    title: Option<String>,
    mime_type: Option<String>,
    kind: Option<String>,
    soul_id: Option<String>,
    place: Option<String>,
    pinned: Option<bool>,
    origin: Option<String>,
    bundle_kind: Option<String>,
    entry_file: Option<String>,
    files: Option<Vec<ArtifactBundleFile>>,
    workspace_dir: Option<String>,
}

fn apply_revision(art: &mut Artifact, patch: RevisionPatch, now_ms: u64) {
    if let Some(title) = patch.title {
        art.title = title;
    }
    if let Some(ref mime) = patch.mime_type {
        art.mime_type = mime.clone();
    }
    if let Some(kind) = patch.kind {
        art.kind = kind;
    }
    if let Some(soul_id) = patch.soul_id {
        art.soul_id = Some(soul_id);
    }
    if let Some(place) = patch.place {
        art.place = Some(place);
    }
    if let Some(pinned) = patch.pinned {
        art.pinned = pinned;
    }
    if let Some(origin) = patch.origin {
        art.origin = origin;
    }
    if let Some(bundle_kind) = patch.bundle_kind {
        art.bundle_kind = bundle_kind;
    }
    if let Some(entry_file) = patch.entry_file {
        art.entry_file = Some(entry_file);
    }
    if let Some(files) = patch.files {
        art.files = files;
    }
    if let Some(workspace_dir) = patch.workspace_dir {
        art.workspace_dir = Some(workspace_dir);
    }
    art.content = patch.content.clone();
    art.updated_at_ms = now_ms;
    let version = art.next_version();
    art.versions.push(ArtifactVersion {
        version,
        content: patch.content,
        mime_type: patch.mime_type,
        created_at_ms: now_ms,
        entry_file: art.entry_file.clone(),
        files: art.files.clone(),
        workspace_dir: art.workspace_dir.clone(),
    });
}

fn optional_bool(payload: &Value, field: &str) -> Result<Option<bool>, OpError> {
    match payload.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(OpError::failed(
            "ERR_INVALID_ARGS",
            format!("field '{field}' must be a boolean"),
        )),
    }
}

fn optional_origin(payload: &Value) -> Result<Option<String>, OpError> {
    match optional_nonempty_trimmed(payload, "origin")? {
        None => Ok(None),
        Some(v) if matches!(v.as_str(), "auto" | "manual" | "saved") => Ok(Some(v)),
        Some(other) => Err(OpError::failed(
            "ERR_INVALID_ARGS",
            format!("invalid artifact origin '{other}' (expected auto|manual|saved)"),
        )),
    }
}

fn infer_kind_from_path_or_mime(path: &str, mime: &str) -> &'static str {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "md" | "markdown" => "markdown",
        "html" | "htm" => "html",
        "svg" => "svg",
        "mmd" | "mermaid" => "mermaid",
        "pdf" => "pdf",
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "avif" | "bmp" => "image",
        "mp3" | "wav" | "ogg" | "m4a" | "flac" | "aac" => "audio",
        "mp4" | "webm" | "mov" | "m4v" => "video",
        "docx" | "pptx" | "xlsx" | "xls" | "ods" | "csv" => "document",
        _ if mime.starts_with("image/") => "image",
        _ if mime.starts_with("audio/") => "audio",
        _ if mime.starts_with("video/") => "video",
        _ if mime == "application/pdf" => "pdf",
        _ if mime.starts_with("text/") => "code",
        _ => "file",
    }
}

fn optional_bundle_kind(payload: &Value) -> Result<Option<String>, OpError> {
    match optional_nonempty_trimmed(payload, "bundle_kind")? {
        None => Ok(None),
        Some(v) if v == "single" || v == "project" => Ok(Some(v)),
        Some(other) => Err(OpError::failed(
            "ERR_INVALID_ARGS",
            format!("invalid bundle_kind '{other}' (expected single|project)"),
        )),
    }
}

/// Normalizes a relative file path inside an artifact bundle, rejecting traversal or absolute paths.
fn normalize_bundle_file_path(raw: &str) -> Result<String, OpError> {
    if raw.contains('\0') {
        return Err(SandboxError::PathOutsideSandbox(
            "null byte is not allowed in bundle file path".to_owned(),
        )
        .into());
    }
    let normalized = raw.trim().replace('\\', "/");
    if normalized.starts_with('/') {
        return Err(
            SandboxError::PathOutsideSandbox(format!("{raw} is outside bundle root")).into(),
        );
    }
    let bytes = normalized.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(
            SandboxError::PathOutsideSandbox(format!("{raw} is outside bundle root")).into(),
        );
    }

    let mut segments = Vec::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_str().ok_or_else(|| {
                    OpError::failed("ERR_INVALID_ARGS", "bundle file path must be valid UTF-8")
                })?;
                segments.push(s.to_owned());
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(SandboxError::PathOutsideSandbox(format!(
                    "{raw} is outside bundle root"
                ))
                .into());
            }
        }
    }
    if segments.is_empty() {
        return Err(OpError::failed(
            "ERR_INVALID_ARGS",
            "bundle file path must not be empty",
        ));
    }
    Ok(segments.join("/"))
}

fn resolve_sandbox_subdir(actor_root: &Path, raw_dir: &str) -> Result<(String, PathBuf), OpError> {
    let resolved = resolve_in_sandbox(actor_root, raw_dir)?;
    let rel = display_relative(actor_root, &resolved);
    if resolved == actor_root
        || rel.is_empty()
        || rel == ARTIFACTS_DIR_NAME
        || rel.starts_with(&format!("{ARTIFACTS_DIR_NAME}/"))
    {
        return Err(OpError::failed(
            "ERR_INVALID_ARGS",
            "workspace_dir must point to a non-internal workspace subdirectory",
        ));
    }
    Ok((rel, resolved))
}

fn parse_bundle_files(payload: &Value) -> Result<Option<Vec<ArtifactBundleFile>>, OpError> {
    let raw_files = match payload.get("files") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(items)) => items,
        Some(_) => {
            return Err(OpError::failed(
                "ERR_INVALID_ARGS",
                "field 'files' must be an array",
            ));
        }
    };

    let mut parsed = Vec::with_capacity(raw_files.len());
    let mut seen_paths: Vec<String> = Vec::new();
    for item in raw_files {
        let obj = item.as_object().ok_or_else(|| {
            OpError::failed(
                "ERR_INVALID_ARGS",
                "each entry in 'files' must be an object",
            )
        })?;
        let raw_path = obj
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                OpError::failed(
                    "ERR_INVALID_ARGS",
                    "bundle file entry missing non-empty string field 'path'",
                )
            })?;
        let path = normalize_bundle_file_path(raw_path)?;
        let content = obj
            .get("content")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                OpError::failed(
                    "ERR_INVALID_ARGS",
                    format!("bundle file '{path}' missing string field 'content'"),
                )
            })?
            .to_owned();
        let encoding = match obj.get("encoding") {
            None | Some(Value::Null) => default_file_encoding(),
            Some(Value::String(s)) => {
                let enc = s.trim().to_ascii_lowercase();
                if enc != "utf8" && enc != "base64" {
                    return Err(OpError::failed(
                        "ERR_INVALID_ARGS",
                        format!("invalid encoding '{enc}' for '{path}' (expected utf8|base64)"),
                    ));
                }
                enc
            }
            Some(_) => {
                return Err(OpError::failed(
                    "ERR_INVALID_ARGS",
                    format!("field 'encoding' for '{path}' must be a string"),
                ));
            }
        };
        if encoding == "base64" {
            BASE64_STANDARD.decode(content.trim()).map_err(|e| {
                OpError::failed(
                    "ERR_INVALID_BASE64",
                    format!("invalid base64 content for bundle file '{path}': {e}"),
                )
            })?;
        }
        let mime = match obj.get("mime").or_else(|| obj.get("mime_type")) {
            None | Some(Value::Null) => infer_mime_type(&path).to_owned(),
            Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_owned(),
            Some(Value::String(_)) => infer_mime_type(&path).to_owned(),
            Some(_) => {
                return Err(OpError::failed(
                    "ERR_INVALID_ARGS",
                    format!("field 'mime' for '{path}' must be a string"),
                ));
            }
        };
        let entry = ArtifactBundleFile {
            path: path.clone(),
            content,
            mime,
            encoding,
        };
        if let Some(pos) = seen_paths.iter().position(|p| p == &path) {
            parsed[pos] = entry;
        } else {
            seen_paths.push(path);
            parsed.push(entry);
        }
    }
    Ok(Some(parsed))
}

fn collect_bundle_files_from_dir(
    actor_root: &Path,
    dir_path: &Path,
    max_file_bytes: u64,
) -> Result<Vec<ArtifactBundleFile>, OpError> {
    let dir_meta = fs::symlink_metadata(dir_path).map_err(|e| {
        if e.kind() == ErrorKind::NotFound {
            SandboxError::NotFound(format!(
                "workspace_dir '{}' not found",
                display_relative(actor_root, dir_path)
            ))
        } else {
            SandboxError::Io(format!("failed to stat workspace_dir: {e}"))
        }
    })?;
    if !dir_meta.is_dir() {
        return Err(SandboxError::NotDirectory(format!(
            "workspace_dir '{}' is not a directory",
            display_relative(actor_root, dir_path)
        ))
        .into());
    }
    let canon_base = fs::canonicalize(dir_path)
        .map_err(|e| SandboxError::Io(format!("failed to canonicalize workspace_dir: {e}")))?;
    if !canon_base.starts_with(actor_root) {
        return Err(SandboxError::PathOutsideSandbox(
            "workspace_dir escapes workspace sandbox".to_owned(),
        )
        .into());
    }

    let mut visited = BTreeSet::new();
    let mut stack = vec![canon_base.clone()];
    let mut files = Vec::new();

    while let Some(dir) = stack.pop() {
        let Ok(canon_dir) = fs::canonicalize(&dir) else {
            continue;
        };
        if !canon_dir.starts_with(&canon_base) || !visited.insert(canon_dir.clone()) {
            continue;
        }
        let entries = fs::read_dir(&canon_dir).map_err(|e| {
            SandboxError::Io(format!(
                "failed to read directory '{}': {e}",
                canon_dir.display()
            ))
        })?;
        let mut child_paths: Vec<PathBuf> =
            entries.filter_map(Result::ok).map(|e| e.path()).collect();
        child_paths.sort();

        for path in child_paths {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name == ARTIFACTS_DIR_NAME || name == ".git" || name.ends_with(".tmp") {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                if meta.len() > max_file_bytes {
                    return Err(SandboxError::FileTooLarge {
                        size: meta.len(),
                        max: max_file_bytes,
                    }
                    .into());
                }
                let bytes = fs::read(&path).map_err(|e| {
                    SandboxError::Io(format!("failed to read '{}': {e}", path.display()))
                })?;
                let rel = display_relative(&canon_base, &path);
                let mime = infer_mime_type(&rel).to_owned();
                let (encoding, content) = match validate_utf8_text(&bytes) {
                    Ok(text) => ("utf8".to_owned(), text.to_owned()),
                    Err(_) => ("base64".to_owned(), BASE64_STANDARD.encode(&bytes)),
                };
                files.push(ArtifactBundleFile {
                    path: rel,
                    content,
                    mime,
                    encoding,
                });
            }
        }
    }

    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

fn write_bundle_files_to_dir(
    actor_root: &Path,
    dir_path: &Path,
    files: &[ArtifactBundleFile],
    max_file_bytes: u64,
    quota_bytes: u64,
) -> Result<(), OpError> {
    fs::create_dir_all(dir_path).map_err(|e| {
        SandboxError::Io(format!(
            "failed to create workspace_dir '{}': {e}",
            dir_path.display()
        ))
    })?;
    let canon_dir = fs::canonicalize(dir_path)
        .map_err(|e| SandboxError::Io(format!("failed to canonicalize workspace_dir: {e}")))?;
    if !canon_dir.starts_with(actor_root) {
        return Err(SandboxError::PathOutsideSandbox(
            "workspace_dir escapes workspace sandbox".to_owned(),
        )
        .into());
    }

    for file in files {
        let target = resolve_in_sandbox(&canon_dir, &file.path)?;
        if target == canon_dir || !target.starts_with(&canon_dir) {
            return Err(SandboxError::PathOutsideSandbox(format!(
                "bundle file '{}' escapes workspace_dir",
                file.path
            ))
            .into());
        }
        let bytes = if file.encoding == "base64" {
            BASE64_STANDARD.decode(file.content.trim()).map_err(|e| {
                OpError::failed(
                    "ERR_INVALID_BASE64",
                    format!("invalid base64 in '{}': {e}", file.path),
                )
            })?
        } else {
            file.content.as_bytes().to_vec()
        };
        check_write_limits(
            actor_root,
            &target,
            bytes.len() as u64,
            max_file_bytes,
            quota_bytes,
        )?;
        write_atomic(&target, &bytes)?;
    }
    Ok(())
}

fn entry_content_from_files(
    entry_file: Option<&str>,
    files: &[ArtifactBundleFile],
) -> Option<String> {
    let entry_path = entry_file?;
    files
        .iter()
        .find(|f| f.path == entry_path && f.encoding == "utf8")
        .map(|f| f.content.clone())
}

fn infer_kind_from_entry(entry_file: Option<&str>) -> Option<&'static str> {
    let entry = entry_file?.to_ascii_lowercase();
    if entry.ends_with(".html") || entry.ends_with(".htm") {
        Some("html")
    } else if entry.ends_with(".svg") {
        Some("svg")
    } else if entry.ends_with(".mmd") || entry.ends_with(".mermaid") {
        Some("mermaid")
    } else if entry.ends_with(".md") || entry.ends_with(".markdown") {
        Some("markdown")
    } else {
        None
    }
}

fn hydrate_workspace_dir_files(
    actor_root: &Path,
    art: &mut Artifact,
    max_file_bytes: u64,
) -> Result<(), OpError> {
    if art.files.is_empty()
        && let Some(ref ws_dir) = art.workspace_dir
    {
        let (_, resolved_dir) = resolve_sandbox_subdir(actor_root, ws_dir)?;
        if resolved_dir.is_dir() {
            art.files = collect_bundle_files_from_dir(actor_root, &resolved_dir, max_file_bytes)?;
            if art.entry_file.is_none() {
                art.entry_file = infer_entry_file(&art.files);
            }
            if art.content.is_empty()
                && let Some(c) = entry_content_from_files(art.entry_file.as_deref(), &art.files)
            {
                art.content = c;
            }
        }
    }
    Ok(())
}

fn load_artifacts_in_dir(
    actor_root: &Path,
    max_file_bytes: u64,
) -> Result<Vec<(PathBuf, Artifact)>, OpError> {
    let artifacts_dir = resolve_in_sandbox(actor_root, ARTIFACTS_DIR_NAME)?;
    let meta = match fs::symlink_metadata(&artifacts_dir) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(
                SandboxError::Io(format!("failed to inspect '{ARTIFACTS_DIR_NAME}': {e}")).into(),
            );
        }
    };
    if !meta.is_dir() {
        return Err(SandboxError::NotDirectory(format!(
            "'{ARTIFACTS_DIR_NAME}' is not a directory"
        ))
        .into());
    }
    let entries = fs::read_dir(&artifacts_dir)
        .map_err(|e| SandboxError::Io(format!("failed to read '{ARTIFACTS_DIR_NAME}': {e}")))?;
    let mut out = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        let Ok(file_meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if file_meta.file_type().is_symlink()
            || !file_meta.is_file()
            || file_meta.len() > max_file_bytes
        {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if file_name.starts_with('.') || !file_name.ends_with(".json") {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else { continue };
        let Ok(mut art) = serde_json::from_slice::<Artifact>(&bytes) else {
            continue;
        };
        art.normalize_versions();
        out.push((path, art));
    }
    Ok(out)
}

fn save_artifact(
    actor_root: &Path,
    target: &Path,
    art: &Artifact,
    max_file_bytes: u64,
    quota_bytes: u64,
) -> Result<Value, OpError> {
    let bytes = serde_json::to_vec_pretty(art).map_err(|e| {
        OpError::failed(
            "ERR_ARTIFACT_ENCODE",
            format!("failed to serialize artifact '{}': {e}", art.id),
        )
    })?;
    check_write_limits(
        actor_root,
        target,
        bytes.len() as u64,
        max_file_bytes,
        quota_bytes,
    )?;
    write_atomic(target, &bytes)?;
    Ok(art.to_json())
}

/// Implements `artifact.list`: lists artifacts under `.artifacts/` inside `actor_root`.
pub(crate) fn list_artifacts(
    actor_root: &Path,
    payload: &Value,
    max_file_bytes: u64,
) -> Result<Value, OpError> {
    let soul_filter = optional_nonempty_trimmed(payload, "soul_id")?;
    let place_filter = optional_nonempty_trimmed(payload, "place")?
        .or(optional_nonempty_trimmed(payload, "session_place")?);

    let mut artifacts: Vec<Artifact> = load_artifacts_in_dir(actor_root, max_file_bytes)?
        .into_iter()
        .map(|(_, art)| art)
        .filter(|art| {
            soul_filter
                .as_ref()
                .is_none_or(|s| art.soul_id.as_deref() == Some(s.as_str()))
                && place_filter
                    .as_ref()
                    .is_none_or(|p| art.place.as_deref() == Some(p.as_str()))
        })
        .collect();

    artifacts.sort_by(|a, b| {
        b.pinned
            .cmp(&a.pinned)
            .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
            .then_with(|| b.created_at_ms.cmp(&a.created_at_ms))
            .then_with(|| a.id.cmp(&b.id))
    });

    let list: Vec<Value> = artifacts.iter().map(Artifact::to_json).collect();
    let count = list.len();
    Ok(json!({
        "artifacts": list,
        "count": count,
    }))
}

/// Implements `artifact.get`: fetches a single artifact JSON record by `id`.
pub(crate) fn get_artifact(
    actor_root: &Path,
    payload: &Value,
    max_file_bytes: u64,
) -> Result<Value, OpError> {
    let raw_id = required_nonempty_str(payload, "id")?;
    let id = validate_artifact_id(raw_id)?;
    let target = resolve_artifact_path(actor_root, id)?;
    let mut art = read_existing_artifact(&target, id, max_file_bytes)?
        .ok_or_else(|| SandboxError::NotFound(format!("artifact '{id}' not found")))?;
    hydrate_workspace_dir_files(actor_root, &mut art, max_file_bytes)?;
    Ok(art.to_json())
}

struct BundleInputs {
    bundle_kind: String,
    entry_file: Option<String>,
    files: Vec<ArtifactBundleFile>,
    workspace_dir: Option<String>,
}

fn resolve_bundle_inputs(
    actor_root: &Path,
    payload: &Value,
    existing: Option<&Artifact>,
    max_file_bytes: u64,
    quota_bytes: u64,
) -> Result<BundleInputs, OpError> {
    let bundle_kind_opt = optional_bundle_kind(payload)?;
    let entry_opt = optional_nonempty_trimmed(payload, "entry_file")?
        .map(|s| normalize_bundle_file_path(&s))
        .transpose()?;
    let files_opt = parse_bundle_files(payload)?;
    let ws_dir_opt = optional_nonempty_trimmed(payload, "workspace_dir")?
        .map(|s| resolve_sandbox_subdir(actor_root, &s))
        .transpose()?;

    let workspace_dir = ws_dir_opt
        .as_ref()
        .map(|(rel, _)| rel.clone())
        .or_else(|| existing.and_then(|e| e.workspace_dir.clone()));

    let files = match (files_opt, ws_dir_opt) {
        (Some(explicit_files), Some((_, dir_path))) => {
            write_bundle_files_to_dir(
                actor_root,
                &dir_path,
                &explicit_files,
                max_file_bytes,
                quota_bytes,
            )?;
            explicit_files
        }
        (Some(explicit_files), None) => explicit_files,
        (None, Some((_, dir_path))) => {
            collect_bundle_files_from_dir(actor_root, &dir_path, max_file_bytes)?
        }
        (None, None) => {
            if let Some(prev) = existing {
                if payload.get("content").is_none()
                    && let Some(ref prev_ws) = prev.workspace_dir
                {
                    let (_, dir_path) = resolve_sandbox_subdir(actor_root, prev_ws)?;
                    collect_bundle_files_from_dir(actor_root, &dir_path, max_file_bytes)?
                } else {
                    prev.files.clone()
                }
            } else {
                Vec::new()
            }
        }
    };

    let bundle_kind = bundle_kind_opt.unwrap_or_else(|| {
        if !files.is_empty() || workspace_dir.is_some() {
            "project".to_owned()
        } else if let Some(prev) = existing {
            prev.bundle_kind.clone()
        } else {
            default_bundle_kind()
        }
    });

    let entry_file = entry_opt.or_else(|| {
        if bundle_kind == "project" {
            let prev_entry = existing.and_then(|e| e.entry_file.as_ref());
            if let Some(pe) = prev_entry
                && (files.is_empty() || files.iter().any(|f| f.path == *pe))
            {
                return Some(pe.clone());
            }
            infer_entry_file(&files)
        } else {
            existing.and_then(|e| e.entry_file.clone())
        }
    });

    Ok(BundleInputs {
        bundle_kind,
        entry_file,
        files,
        workspace_dir,
    })
}

/// Implements `artifact.write`: creates a new artifact (`v1`) or appends a revision if `id` exists.
pub(crate) fn write_artifact(
    actor_root: &Path,
    payload: &Value,
    max_file_bytes: u64,
    quota_bytes: u64,
    now_ms: u64,
) -> Result<Value, OpError> {
    let explicit_id = match payload.get("id") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => Some(validate_artifact_id(raw)?.to_owned()),
        Some(_) => {
            return Err(OpError::failed(
                "ERR_INVALID_ARGS",
                "field 'id' must be a string",
            ));
        }
    };

    let mut content_opt = optional_raw_str(payload, "content")?.map(ToOwned::to_owned);
    let title_opt = optional_nonempty_trimmed(payload, "title")?;
    let mut mime_opt = optional_nonempty_trimmed(payload, "mime_type")?;
    let mut kind_opt =
        optional_nonempty_trimmed(payload, "kind")?.or(optional_nonempty_trimmed(payload, "type")?);
    let soul_opt = optional_nonempty_trimmed(payload, "soul_id")?;
    let place_opt = optional_nonempty_trimmed(payload, "place")?
        .or(optional_nonempty_trimmed(payload, "session_place")?);
    let pinned_opt = optional_bool(payload, "pinned")?;
    let origin_opt = optional_origin(payload)?;
    let raw_source_path = optional_nonempty_trimmed(payload, "source_path")?
        .or(optional_nonempty_trimmed(payload, "path")?);
    let mut source_path_opt: Option<String> = None;
    let mut source_binary_bundle: Option<(String, ArtifactBundleFile, String)> = None;

    if content_opt.is_none()
        && payload.get("files").is_none_or(Value::is_null)
        && payload.get("workspace_dir").is_none_or(Value::is_null)
        && let Some(ref raw_src) = raw_source_path
    {
        let resolved_src = resolve_in_sandbox(actor_root, raw_src)?;
        let meta = fs::metadata(&resolved_src).map_err(|e| {
            if e.kind() == ErrorKind::NotFound {
                SandboxError::NotFound(format!("no such file: {raw_src}"))
            } else {
                SandboxError::Io(format!("failed to stat '{raw_src}': {e}"))
            }
        })?;
        if meta.len() > max_file_bytes {
            return Err(SandboxError::FileTooLarge {
                size: meta.len(),
                max: max_file_bytes,
            }
            .into());
        }
        let bytes = fs::read(&resolved_src)
            .map_err(|e| SandboxError::Io(format!("failed to read '{raw_src}': {e}")))?;
        let rel = display_relative(actor_root, &resolved_src);
        let fname = resolved_src
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("deliverable")
            .to_owned();
        let inferred_mime = infer_mime_type(&rel).to_owned();
        if mime_opt.is_none() {
            mime_opt = Some(inferred_mime.clone());
        }
        if kind_opt.is_none() {
            kind_opt = Some(infer_kind_from_path_or_mime(&rel, &inferred_mime).to_owned());
        }
        source_path_opt = Some(rel.clone());
        match validate_utf8_text(&bytes) {
            Ok(txt) => {
                content_opt = Some(txt.to_owned());
            }
            Err(_) => {
                let b64 = BASE64_STANDARD.encode(&bytes);
                let summary = format!(
                    "[deliverable: {rel} ({} bytes, {inferred_mime})]",
                    bytes.len()
                );
                let file_entry = ArtifactBundleFile {
                    path: fname.clone(),
                    content: b64,
                    mime: inferred_mime,
                    encoding: "base64".to_owned(),
                };
                source_binary_bundle = Some((fname, file_entry, summary));
            }
        }
    }

    let (id, target) = match explicit_id {
        Some(id) => {
            let target = resolve_artifact_path(actor_root, &id)?;
            (id, target)
        }
        None => {
            let mut chosen = None;
            for _ in 0..8 {
                let candidate = generate_artifact_id();
                let target = resolve_artifact_path(actor_root, &candidate)?;
                if fs::symlink_metadata(&target).is_err() {
                    chosen = Some((candidate, target));
                    break;
                }
            }
            chosen.ok_or_else(|| {
                OpError::failed(
                    "ERR_ARTIFACT_ID",
                    "failed to allocate unique artifact identifier",
                )
            })?
        }
    };

    let existing_opt = read_existing_artifact(&target, &id, max_file_bytes)?;
    let mut bundle = resolve_bundle_inputs(
        actor_root,
        payload,
        existing_opt.as_ref(),
        max_file_bytes,
        quota_bytes,
    )?;
    if let Some((fname, file_entry, ref summary)) = source_binary_bundle {
        bundle.bundle_kind = "project".to_owned();
        bundle.entry_file = Some(fname);
        bundle.files = vec![file_entry];
        if content_opt.is_none() {
            content_opt = Some(summary.clone());
        }
    }

    let inferred_entry_kind = if bundle.bundle_kind == "project" {
        infer_kind_from_entry(bundle.entry_file.as_deref()).map(ToOwned::to_owned)
    } else {
        None
    };
    let resolved_kind = kind_opt
        .clone()
        .or(inferred_entry_kind)
        .unwrap_or_else(default_kind);
    let effective_content = content_opt.clone().unwrap_or_else(|| {
        entry_content_from_files(bundle.entry_file.as_deref(), &bundle.files).unwrap_or_default()
    });
    let resolved_title_for_new = title_opt
        .as_deref()
        .filter(|t| !is_generic_title(t))
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| infer_title_from_content(&effective_content, &resolved_kind));

    if existing_opt.is_none()
        && payload.get("id").is_none_or(Value::is_null)
        && bundle.bundle_kind == "single"
        && origin_opt.as_deref() == Some("auto")
        && let Some(content) = content_opt.as_deref()
    {
        let mut existing = load_artifacts_in_dir(actor_root, max_file_bytes)?;
        existing.sort_by_key(|(_, a)| std::cmp::Reverse(a.updated_at_ms));
        if let Some((path, mut same_content)) = existing
            .iter()
            .find(|&(_, art)| {
                art.bundle_kind == "single"
                    && art.place == place_opt
                    && art.kind == resolved_kind
                    && art.content == content
                    && (soul_opt.is_none() || art.soul_id == soul_opt)
            })
            .cloned()
        {
            if let Some(p) = pinned_opt
                && same_content.pinned != p
            {
                same_content.pinned = p;
                same_content.updated_at_ms = now_ms;
                return save_artifact(
                    actor_root,
                    &path,
                    &same_content,
                    max_file_bytes,
                    quota_bytes,
                );
            }
            return Ok(same_content.to_json());
        }
        if let Some((path, mut same_auto_topic)) = existing.into_iter().find(|(_, art)| {
            art.bundle_kind == "single"
                && art.origin == "auto"
                && art.place == place_opt
                && art.kind == resolved_kind
                && art.title == resolved_title_for_new
                && (soul_opt.is_none() || art.soul_id == soul_opt)
        }) {
            apply_revision(
                &mut same_auto_topic,
                RevisionPatch {
                    content: content.to_owned(),
                    title: Some(resolved_title_for_new),
                    mime_type: mime_opt,
                    kind: kind_opt,
                    soul_id: soul_opt,
                    place: place_opt,
                    pinned: pinned_opt,
                    origin: origin_opt,
                    bundle_kind: None,
                    entry_file: None,
                    files: None,
                    workspace_dir: None,
                },
                now_ms,
            );
            return save_artifact(
                actor_root,
                &path,
                &same_auto_topic,
                max_file_bytes,
                quota_bytes,
            );
        }
    }

    let metadata_only_update = existing_opt.is_some()
        && content_opt.is_none()
        && payload.get("files").is_none_or(Value::is_null)
        && payload.get("workspace_dir").is_none_or(Value::is_null)
        && source_path_opt.is_none();

    let art = match existing_opt {
        Some(mut existing) if metadata_only_update => {
            if let Some(title) = title_opt {
                existing.title = title;
            }
            if let Some(mime) = mime_opt {
                existing.mime_type = mime;
            }
            if let Some(kind) = kind_opt {
                existing.kind = kind;
            }
            if let Some(sid) = soul_opt {
                existing.soul_id = Some(sid);
            }
            if let Some(pl) = place_opt {
                existing.place = Some(pl);
            }
            if let Some(p) = pinned_opt {
                existing.pinned = p;
            }
            if let Some(orig) = origin_opt {
                existing.origin = orig;
            }
            existing.updated_at_ms = now_ms;
            existing
        }
        Some(mut existing) => {
            if source_path_opt.is_some() {
                existing.source_path = source_path_opt.clone();
            }
            let mut updated_files = bundle.files;
            let content = match content_opt {
                Some(c) => {
                    if bundle.bundle_kind == "project"
                        && payload.get("files").is_none()
                        && let Some(ref ef) = bundle.entry_file
                        && let Some(entry_item) = updated_files
                            .iter_mut()
                            .find(|f| f.path == *ef && f.encoding == "utf8")
                    {
                        entry_item.content.clone_from(&c);
                    }
                    c
                }
                None => entry_content_from_files(bundle.entry_file.as_deref(), &updated_files)
                    .unwrap_or_else(|| existing.content.clone()),
            };
            apply_revision(
                &mut existing,
                RevisionPatch {
                    content,
                    title: title_opt,
                    mime_type: mime_opt,
                    kind: kind_opt,
                    soul_id: soul_opt,
                    place: place_opt,
                    pinned: pinned_opt,
                    origin: origin_opt,
                    bundle_kind: Some(bundle.bundle_kind),
                    entry_file: bundle.entry_file,
                    files: Some(updated_files),
                    workspace_dir: bundle.workspace_dir,
                },
                now_ms,
            );
            existing
        }
        None => {
            let resolved_mime = mime_opt.clone().unwrap_or_else(|| {
                if let Some(ref ef) = bundle.entry_file {
                    let inferred = infer_mime_type(ef);
                    if bundle.bundle_kind == "project" || inferred != "application/octet-stream" {
                        return inferred.to_owned();
                    }
                }
                default_mime()
            });
            Artifact {
                id,
                title: resolved_title_for_new,
                content: effective_content.clone(),
                mime_type: resolved_mime,
                kind: resolved_kind,
                soul_id: soul_opt,
                place: place_opt,
                pinned: pinned_opt.unwrap_or(false),
                origin: origin_opt.unwrap_or_else(default_origin),
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
                versions: vec![ArtifactVersion {
                    version: 1,
                    content: effective_content,
                    mime_type: mime_opt,
                    created_at_ms: now_ms,
                    entry_file: bundle.entry_file.clone(),
                    files: bundle.files.clone(),
                    workspace_dir: bundle.workspace_dir.clone(),
                }],
                bundle_kind: bundle.bundle_kind,
                entry_file: bundle.entry_file,
                files: bundle.files,
                workspace_dir: bundle.workspace_dir,
                source_path: source_path_opt,
            }
        }
    };

    save_artifact(actor_root, &target, &art, max_file_bytes, quota_bytes)
}

/// Implements `artifact.rename`: updates an existing artifact's title.
pub(crate) fn rename_artifact(
    actor_root: &Path,
    payload: &Value,
    max_file_bytes: u64,
    quota_bytes: u64,
    now_ms: u64,
) -> Result<Value, OpError> {
    let raw_id = required_nonempty_str(payload, "id")?;
    let id = validate_artifact_id(raw_id)?;
    let title = required_nonempty_str(payload, "title")?.to_owned();
    let target = resolve_artifact_path(actor_root, id)?;
    let mut art = read_existing_artifact(&target, id, max_file_bytes)?
        .ok_or_else(|| SandboxError::NotFound(format!("artifact '{id}' not found")))?;
    art.title = title;
    art.updated_at_ms = now_ms;
    save_artifact(actor_root, &target, &art, max_file_bytes, quota_bytes)
}

/// Implements `artifact.pin`: pins or unpins an artifact so pinned items sort first.
pub(crate) fn pin_artifact(
    actor_root: &Path,
    payload: &Value,
    max_file_bytes: u64,
    quota_bytes: u64,
    now_ms: u64,
) -> Result<Value, OpError> {
    let raw_id = required_nonempty_str(payload, "id")?;
    let id = validate_artifact_id(raw_id)?;
    let pinned_opt = optional_bool(payload, "pinned")?;
    let target = resolve_artifact_path(actor_root, id)?;
    let mut art = read_existing_artifact(&target, id, max_file_bytes)?
        .ok_or_else(|| SandboxError::NotFound(format!("artifact '{id}' not found")))?;
    art.pinned = pinned_opt.unwrap_or(!art.pinned);
    art.updated_at_ms = now_ms;
    save_artifact(actor_root, &target, &art, max_file_bytes, quota_bytes)
}

/// Implements `artifact.delete`: deletes an existing artifact JSON record inside `actor_root`.
pub(crate) fn delete_artifact(actor_root: &Path, payload: &Value) -> Result<Value, OpError> {
    let raw_id = required_nonempty_str(payload, "id")?;
    let id = validate_artifact_id(raw_id)?;
    let target = resolve_artifact_path(actor_root, id)?;
    let meta = match fs::symlink_metadata(&target) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Err(SandboxError::NotFound(format!("artifact '{id}' not found")).into());
        }
        Err(e) => {
            return Err(SandboxError::Io(format!("failed to stat artifact '{id}': {e}")).into());
        }
    };
    if meta.file_type().is_symlink() {
        return Err(SandboxError::PathOutsideSandbox(format!(
            "artifact '{id}' cannot be a symlink"
        ))
        .into());
    }
    if meta.is_dir() {
        return Err(
            SandboxError::IsDirectory(format!("artifact path for '{id}' is a directory")).into(),
        );
    }
    fs::remove_file(&target)
        .map_err(|e| SandboxError::Io(format!("failed to delete artifact '{id}': {e}")))?;
    Ok(json!({ "ok": true, "id": id }))
}

/// Deletes every artifact belonging to `place` (session) inside `actor_root`.
/// When `soul_id_filter` is `Some(sid)`, artifacts that carry a different explicit
/// `soul_id` are preserved; artifacts without a `soul_id` still match by `place`.
/// Returns the deleted artifact IDs.
pub(crate) fn delete_session_artifacts(
    actor_root: &Path,
    place: &str,
    soul_id_filter: Option<&str>,
    max_file_bytes: u64,
) -> Result<Vec<String>, OpError> {
    let place = place.trim();
    if place.is_empty() {
        return Ok(Vec::new());
    }
    let mut deleted = Vec::new();
    for (path, art) in load_artifacts_in_dir(actor_root, max_file_bytes)? {
        if art.place.as_deref() != Some(place) {
            continue;
        }
        if let (Some(filter), Some(art_soul)) = (soul_id_filter, art.soul_id.as_deref())
            && art_soul != filter
        {
            continue;
        }
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(
                    SandboxError::Io(format!("failed to stat artifact '{}': {e}", art.id)).into(),
                );
            }
        };
        if meta.file_type().is_symlink() || meta.is_dir() {
            continue;
        }
        fs::remove_file(&path).map_err(|e| {
            SandboxError::Io(format!("failed to delete artifact '{}': {e}", art.id))
        })?;
        deleted.push(art.id);
    }
    Ok(deleted)
}

/// Implements `artifact.version`: appends a 1-based revision to an existing artifact.
pub(crate) fn version_artifact(
    actor_root: &Path,
    payload: &Value,
    max_file_bytes: u64,
    quota_bytes: u64,
    now_ms: u64,
) -> Result<Value, OpError> {
    let raw_id = required_nonempty_str(payload, "id")?;
    let id = validate_artifact_id(raw_id)?;
    let content_opt = optional_raw_str(payload, "content")?.map(ToOwned::to_owned);
    let mime_opt = optional_nonempty_trimmed(payload, "mime_type")?;
    let kind_opt =
        optional_nonempty_trimmed(payload, "kind")?.or(optional_nonempty_trimmed(payload, "type")?);
    let title_opt = optional_nonempty_trimmed(payload, "title")?;

    let target = resolve_artifact_path(actor_root, id)?;
    let mut art = read_existing_artifact(&target, id, max_file_bytes)?
        .ok_or_else(|| SandboxError::NotFound(format!("artifact '{id}' not found")))?;

    let has_bundle_input = payload.get("files").is_some_and(|v| !v.is_null())
        || payload.get("workspace_dir").is_some_and(|v| !v.is_null())
        || (art.bundle_kind == "project" && art.workspace_dir.is_some());

    if content_opt.is_none() && !has_bundle_input {
        return Err(OpError::failed(
            "ERR_INVALID_ARGS",
            "missing string field 'content'",
        ));
    }

    let bundle =
        resolve_bundle_inputs(actor_root, payload, Some(&art), max_file_bytes, quota_bytes)?;

    let mut updated_files = bundle.files;
    let content = match content_opt {
        Some(c) => {
            if bundle.bundle_kind == "project"
                && payload.get("files").is_none()
                && let Some(ref ef) = bundle.entry_file
                && let Some(entry_item) = updated_files
                    .iter_mut()
                    .find(|f| f.path == *ef && f.encoding == "utf8")
            {
                entry_item.content.clone_from(&c);
            }
            c
        }
        None => entry_content_from_files(bundle.entry_file.as_deref(), &updated_files)
            .unwrap_or_else(|| art.content.clone()),
    };

    apply_revision(
        &mut art,
        RevisionPatch {
            content,
            title: title_opt,
            mime_type: mime_opt,
            kind: kind_opt,
            soul_id: None,
            place: None,
            pinned: None,
            origin: None,
            bundle_kind: Some(bundle.bundle_kind),
            entry_file: bundle.entry_file,
            files: Some(updated_files),
            workspace_dir: bundle.workspace_dir,
        },
        now_ms,
    );

    save_artifact(actor_root, &target, &art, max_file_bytes, quota_bytes)
}

/// Implements `artifact.preview_info`: resolves previewable entrypoint and bundled assets for iframe rendering.
pub(crate) fn preview_artifact(
    actor_root: &Path,
    payload: &Value,
    max_file_bytes: u64,
) -> Result<Value, OpError> {
    let raw_id = required_nonempty_str(payload, "id")?;
    let id = validate_artifact_id(raw_id)?;
    let version_opt = match payload.get("version") {
        None | Some(Value::Null) => None,
        Some(Value::Number(n)) => Some(n.as_u64().ok_or_else(|| {
            OpError::failed(
                "ERR_INVALID_ARGS",
                "field 'version' must be a positive integer",
            )
        })?),
        Some(_) => {
            return Err(OpError::failed(
                "ERR_INVALID_ARGS",
                "field 'version' must be a positive integer",
            ));
        }
    };

    let target = resolve_artifact_path(actor_root, id)?;
    let mut art = read_existing_artifact(&target, id, max_file_bytes)?
        .ok_or_else(|| SandboxError::NotFound(format!("artifact '{id}' not found")))?;
    hydrate_workspace_dir_files(actor_root, &mut art, max_file_bytes)?;

    let (resolved_version, content, mime_type, entry_file, mut files, workspace_dir) =
        if let Some(req_ver) = version_opt {
            let ver = art
                .versions
                .iter()
                .find(|v| v.version == req_ver)
                .ok_or_else(|| {
                    SandboxError::NotFound(format!("artifact '{id}' version {req_ver} not found"))
                })?;
            (
                ver.version,
                ver.content.clone(),
                ver.mime_type
                    .clone()
                    .unwrap_or_else(|| art.mime_type.clone()),
                ver.entry_file.clone().or_else(|| art.entry_file.clone()),
                ver.files.clone(),
                ver.workspace_dir
                    .clone()
                    .or_else(|| art.workspace_dir.clone()),
            )
        } else {
            (
                art.current_version(),
                art.content.clone(),
                art.mime_type.clone(),
                art.entry_file.clone(),
                art.files.clone(),
                art.workspace_dir.clone(),
            )
        };

    if files.is_empty()
        && let Some(ref ws_dir) = workspace_dir
    {
        let (_, dir_path) = resolve_sandbox_subdir(actor_root, ws_dir)?;
        if dir_path.is_dir() {
            files = collect_bundle_files_from_dir(actor_root, &dir_path, max_file_bytes)?;
        }
    }

    let summary = resolve_preview_metadata(
        &art.bundle_kind,
        &art.kind,
        &mime_type,
        entry_file.as_deref(),
        &files,
    );
    let resolved_entry = summary["entry_file"].as_str().map(ToOwned::to_owned);
    let entry_content = if art.bundle_kind == "project" {
        entry_content_from_files(resolved_entry.as_deref(), &files)
            .or_else(|| (!content.is_empty()).then_some(content.clone()))
    } else {
        Some(content)
    };
    let assets: Vec<Value> = files
        .iter()
        .filter(|f| resolved_entry.as_deref() != Some(f.path.as_str()))
        .map(|f| {
            json!({
                "path": f.path,
                "mime": f.mime,
                "encoding": f.encoding,
            })
        })
        .collect();

    Ok(json!({
        "id": art.id,
        "title": art.title,
        "version": resolved_version,
        "bundle_kind": art.bundle_kind,
        "previewable": summary["previewable"],
        "preview_kind": summary["preview_kind"],
        "entry_file": summary["entry_file"],
        "entry_mime": summary["entry_mime"],
        "entry_content": entry_content,
        "workspace_dir": workspace_dir,
        "files": files,
        "assets": assets,
        "sandbox": {
            "mode": "iframe",
            "allow_scripts": true,
            "allow_same_origin": false,
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_artifact_id_allows_safe_ids_and_rejects_traversal() {
        assert_eq!(
            validate_artifact_id("art_deadbeef12345678").unwrap(),
            "art_deadbeef12345678"
        );
        assert_eq!(
            validate_artifact_id("design-doc.v1").unwrap(),
            "design-doc.v1"
        );

        for escaping in [
            "../x",
            "..\\x",
            "/etc/passwd",
            "a/b",
            "a\\b",
            ".",
            "..",
            ".dot",
            "a..b",
            "a\0b",
            "C:foo",
        ] {
            let err = validate_artifact_id(escaping).unwrap_err();
            assert_eq!(
                err.reason_code, "ERR_PATH_OUTSIDE_SANDBOX",
                "for {escaping:?}"
            );
            assert!(err.refused, "expected refusal for {escaping:?}");
        }

        for invalid in [
            "",
            "   ",
            "has space",
            "trailing.",
            &"a".repeat(MAX_ARTIFACT_ID_LEN + 1),
        ] {
            let err = validate_artifact_id(invalid).unwrap_err();
            assert_eq!(err.reason_code, "ERR_INVALID_ARGS", "for {invalid:?}");
            assert!(!err.refused);
        }
    }

    #[test]
    fn normalize_versions_handles_legacy_zeroes_without_duplicates() {
        let mut art = Artifact {
            id: "art_1".to_owned(),
            title: "T".to_owned(),
            content: "c2".to_owned(),
            mime_type: default_mime(),
            kind: default_kind(),
            soul_id: None,
            place: None,
            pinned: false,
            origin: default_origin(),
            created_at_ms: 1,
            updated_at_ms: 2,
            versions: vec![
                ArtifactVersion {
                    version: 0,
                    content: "c1".to_owned(),
                    mime_type: None,
                    created_at_ms: 1,
                    entry_file: None,
                    files: Vec::new(),
                    workspace_dir: None,
                },
                ArtifactVersion {
                    version: 0,
                    content: "c2".to_owned(),
                    mime_type: None,
                    created_at_ms: 2,
                    entry_file: None,
                    files: Vec::new(),
                    workspace_dir: None,
                },
            ],
            bundle_kind: default_bundle_kind(),
            entry_file: None,
            files: Vec::new(),
            workspace_dir: None,
            source_path: None,
        };
        art.normalize_versions();
        assert_eq!(art.versions[0].version, 1);
        assert_eq!(art.versions[1].version, 2);
        assert_eq!(art.current_version(), 2);
        assert_eq!(art.next_version(), 3);
    }

    #[test]
    fn generated_ids_are_unique_and_hex_prefixed() {
        let a = generate_artifact_id();
        let b = generate_artifact_id();
        assert_ne!(a, b);
        assert!(a.starts_with("art_"));
        assert_eq!(a.len(), 20);
        assert!(a[4..].bytes().all(|ch| ch.is_ascii_hexdigit()));
    }

    #[test]
    fn infer_title_and_auto_save_dedup_pin_rename_delete_work() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        let max_file = 50 * 1024 * 1024;
        let quota = 100 * 1024 * 1024;

        // 1. Auto-save with generic "Mono — markdown" derives meaningful heading title.
        let first = write_artifact(
            root,
            &json!({
                "title": "Mono — markdown",
                "kind": "markdown",
                "origin": "auto",
                "place": "web:soul:chat1",
                "content": "# Keuangan Pribadi\n\nRingkasan anggaran bulanan."
            }),
            max_file,
            quota,
            100,
        )
        .unwrap();
        assert_eq!(first["title"], "Keuangan Pribadi");
        assert_eq!(first["origin"], "auto");
        assert_eq!(first["pinned"], false);
        assert_eq!(first["current_version"], 1);
        let first_id = first["id"].as_str().unwrap().to_owned();

        // 2. Re-saving exact identical auto content returns existing without duplicate.
        let dup = write_artifact(
            root,
            &json!({
                "title": "Mono — markdown",
                "kind": "markdown",
                "origin": "auto",
                "place": "web:soul:chat1",
                "content": "# Keuangan Pribadi\n\nRingkasan anggaran bulanan."
            }),
            max_file,
            quota,
            150,
        )
        .unwrap();
        assert_eq!(dup["id"], first_id);
        assert_eq!(dup["current_version"], 1);

        // 3. Updating content for same auto-saved topic bumps version v1 -> v2 on same artifact.
        let updated = write_artifact(
            root,
            &json!({
                "title": "Keuangan Pribadi",
                "kind": "markdown",
                "origin": "auto",
                "place": "web:soul:chat1",
                "content": "# Keuangan Pribadi\n\nAnggaran terbaru."
            }),
            max_file,
            quota,
            200,
        )
        .unwrap();
        assert_eq!(updated["id"], first_id);
        assert_eq!(updated["current_version"], 2);

        // 4. Newer unpinned artifact vs pinned older artifact -> pinned sorts first.
        let newer = write_artifact(
            root,
            &json!({
                "title": "Catatan Baru",
                "kind": "markdown",
                "origin": "manual",
                "place": "web:soul:chat1",
                "content": "Isi baru"
            }),
            max_file,
            quota,
            300,
        )
        .unwrap();
        let newer_id = newer["id"].as_str().unwrap().to_owned();

        let pinned = pin_artifact(
            root,
            &json!({ "id": first_id, "pinned": true }),
            max_file,
            quota,
            310,
        )
        .unwrap();
        assert_eq!(pinned["pinned"], true);

        let renamed = rename_artifact(
            root,
            &json!({ "id": first_id, "title": "Anggaran Q1" }),
            max_file,
            quota,
            320,
        )
        .unwrap();
        assert_eq!(renamed["title"], "Anggaran Q1");

        let listed = list_artifacts(root, &json!({}), max_file).unwrap();
        let arr = listed["artifacts"].as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["id"], first_id, "pinned artifact must sort first");
        assert_eq!(arr[0]["title"], "Anggaran Q1");
        assert_eq!(arr[1]["id"], newer_id);

        // 5. Delete works and subsequent get fails with ERR_NOT_FOUND.
        let del = delete_artifact(root, &json!({ "id": newer_id })).unwrap();
        assert_eq!(del["ok"], true);
        let err = get_artifact(root, &json!({ "id": newer_id }), max_file).unwrap_err();
        assert_eq!(err.reason_code, "ERR_NOT_FOUND");
    }

    #[test]
    fn legacy_single_file_and_preview_kinds_resolve_cleanly() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        let max_file = 10 * 1024 * 1024;
        let quota = 50 * 1024 * 1024;

        let arts_dir = root.join(ARTIFACTS_DIR_NAME);
        fs::create_dir_all(&arts_dir).unwrap();
        fs::write(
            arts_dir.join("legacy_svg.json"),
            json!({
                "id": "legacy_svg",
                "title": "Diagram",
                "kind": "svg",
                "content": "<svg></svg>",
                "created_at_ms": 1,
                "updated_at_ms": 1,
                "versions": [{ "version": 1, "content": "<svg></svg>", "created_at_ms": 1 }]
            })
            .to_string(),
        )
        .unwrap();

        let got = get_artifact(root, &json!({ "id": "legacy_svg" }), max_file).unwrap();
        assert_eq!(got["bundle_kind"], "single");
        assert_eq!(got["preview"]["previewable"], true);
        assert_eq!(got["preview"]["preview_kind"], "svg");
        assert_eq!(got["preview"]["entry_mime"], "image/svg+xml");

        let mmd = write_artifact(
            root,
            &json!({
                "id": "flow",
                "kind": "mermaid",
                "content": "graph TD; A-->B;"
            }),
            max_file,
            quota,
            10,
        )
        .unwrap();
        assert_eq!(mmd["preview"]["previewable"], true);
        assert_eq!(mmd["preview"]["preview_kind"], "mermaid");

        let code = write_artifact(
            root,
            &json!({
                "id": "snippet",
                "kind": "code",
                "content": "fn main() {}"
            }),
            max_file,
            quota,
            20,
        )
        .unwrap();
        assert_eq!(code["preview"]["previewable"], false);
        assert_eq!(code["preview"]["preview_kind"], "none");

        let prev = preview_artifact(root, &json!({ "id": "flow" }), max_file).unwrap();
        assert_eq!(prev["preview_kind"], "mermaid");
        assert_eq!(prev["entry_content"], "graph TD; A-->B;");
    }

    #[test]
    fn saved_origin_binary_source_path_and_inplace_edit_do_not_duplicate() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let max_file = 2 * 1024 * 1024;
        let quota = 50 * 1024 * 1024;

        let png_bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x01];
        fs::write(root.join("chart.png"), &png_bytes).unwrap();

        let created = write_artifact(
            root,
            &json!({
                "title": "Revenue Chart",
                "source_path": "chart.png",
                "origin": "auto",
                "place": "web:soul"
            }),
            max_file,
            quota,
            100,
        )
        .unwrap();
        let id = created["id"].as_str().unwrap().to_owned();
        assert_eq!(created["origin"], "auto");
        assert_eq!(created["kind"], "image");
        assert_eq!(created["mime_type"], "image/png");
        assert_eq!(created["source_path"], "chart.png");
        assert_eq!(created["files"][0]["encoding"], "base64");

        // Promote auto -> saved without creating a spurious duplicate version or artifact.
        let promoted = write_artifact(
            root,
            &json!({ "id": id, "origin": "saved" }),
            max_file,
            quota,
            200,
        )
        .unwrap();
        assert_eq!(promoted["id"], id);
        assert_eq!(promoted["origin"], "saved");
        assert_eq!(promoted["current_version"], 1);

        // In-place content edit increments version cleanly.
        let edited = write_artifact(
            root,
            &json!({ "id": id, "content": "# Updated Chart Note", "kind": "markdown", "origin": "saved" }),
            max_file,
            quota,
            300,
        )
        .unwrap();
        assert_eq!(edited["id"], id);
        assert_eq!(edited["current_version"], 2);
        let listed = list_artifacts(root, &json!({}), max_file).unwrap();
        assert_eq!(listed["artifacts"].as_array().unwrap().len(), 1);
    }
}
