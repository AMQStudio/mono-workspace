//! Workspace-owned versioned artifacts persisted per actor under `.artifacts/<id>.json`.
//!
//! All reads and writes stay confined inside the actor's sandboxed workspace root and
//! honor the per-workspace file-size and disk-quota limits enforced by [`crate::sandbox`].

#![forbid(unsafe_code)]

use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use monoharness_body_sdk::sha256_hex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::OpError;
use crate::required_nonempty_str;
use crate::sandbox::{SandboxError, check_write_limits, resolve_in_sandbox, write_atomic};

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

/// A single immutable revision of an [`Artifact`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactVersion {
    /// 1-based revision number (`1`, `2`, ...); `0` only in legacy files
    /// written before versioning, normalized on load.
    #[serde(default)]
    pub version: u64,
    pub content: String,
    #[serde(default)]
    pub mime_type: Option<String>,
    pub created_at_ms: u64,
}

/// Workspace-owned artifact record persisted under `.artifacts/<id>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    pub id: String,
    pub title: String,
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
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    #[serde(default)]
    pub versions: Vec<ArtifactVersion>,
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
            "created_at_ms": self.created_at_ms,
            "updated_at_ms": self.updated_at_ms,
            "current_version": self.current_version(),
            "versions": self.versions,
        })
    }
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
    art.content = patch.content.clone();
    art.updated_at_ms = now_ms;
    let version = art.next_version();
    art.versions.push(ArtifactVersion {
        version,
        content: patch.content,
        mime_type: patch.mime_type,
        created_at_ms: now_ms,
    });
}

fn save_artifact(
    actor_root: &Path,
    target: &Path,
    art: &Artifact,
    max_file_bytes: u64,
    quota_bytes: u64,
) -> Result<Value, OpError> {
    let out = art.to_json();
    let bytes = serde_json::to_vec_pretty(&out).map_err(|e| {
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
    Ok(out)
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

    let artifacts_dir = resolve_in_sandbox(actor_root, ARTIFACTS_DIR_NAME)?;
    let meta = match fs::symlink_metadata(&artifacts_dir) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Ok(json!({ "artifacts": [], "count": 0 }));
        }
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

    let mut artifacts = Vec::new();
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
        if let Some(ref s) = soul_filter
            && art.soul_id.as_deref() != Some(s.as_str())
        {
            continue;
        }
        if let Some(ref p) = place_filter
            && art.place.as_deref() != Some(p.as_str())
        {
            continue;
        }
        artifacts.push(art);
    }

    artifacts.sort_by(|a, b| {
        b.updated_at_ms
            .cmp(&a.updated_at_ms)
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
    let art = read_existing_artifact(&target, id, max_file_bytes)?
        .ok_or_else(|| SandboxError::NotFound(format!("artifact '{id}' not found")))?;
    Ok(art.to_json())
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

    let content_opt = optional_raw_str(payload, "content")?.map(ToOwned::to_owned);
    let title_opt = optional_nonempty_trimmed(payload, "title")?;
    let mime_opt = optional_nonempty_trimmed(payload, "mime_type")?;
    let kind_opt =
        optional_nonempty_trimmed(payload, "kind")?.or(optional_nonempty_trimmed(payload, "type")?);
    let soul_opt = optional_nonempty_trimmed(payload, "soul_id")?;
    let place_opt = optional_nonempty_trimmed(payload, "place")?
        .or(optional_nonempty_trimmed(payload, "session_place")?);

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

    let art = match read_existing_artifact(&target, &id, max_file_bytes)? {
        Some(mut existing) => {
            let content = content_opt.unwrap_or_else(|| existing.content.clone());
            apply_revision(
                &mut existing,
                RevisionPatch {
                    content,
                    title: title_opt,
                    mime_type: mime_opt,
                    kind: kind_opt,
                    soul_id: soul_opt,
                    place: place_opt,
                },
                now_ms,
            );
            existing
        }
        None => {
            let content = content_opt.unwrap_or_default();
            Artifact {
                id,
                title: title_opt.unwrap_or_else(|| "Untitled".to_owned()),
                content: content.clone(),
                mime_type: mime_opt.clone().unwrap_or_else(default_mime),
                kind: kind_opt.unwrap_or_else(default_kind),
                soul_id: soul_opt,
                place: place_opt,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
                versions: vec![ArtifactVersion {
                    version: 1,
                    content,
                    mime_type: mime_opt,
                    created_at_ms: now_ms,
                }],
            }
        }
    };

    save_artifact(actor_root, &target, &art, max_file_bytes, quota_bytes)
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
    let content = payload
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| OpError::failed("ERR_INVALID_ARGS", "missing string field 'content'"))?
        .to_owned();
    let mime_opt = optional_nonempty_trimmed(payload, "mime_type")?;
    let kind_opt =
        optional_nonempty_trimmed(payload, "kind")?.or(optional_nonempty_trimmed(payload, "type")?);
    let title_opt = optional_nonempty_trimmed(payload, "title")?;

    let target = resolve_artifact_path(actor_root, id)?;
    let mut art = read_existing_artifact(&target, id, max_file_bytes)?
        .ok_or_else(|| SandboxError::NotFound(format!("artifact '{id}' not found")))?;

    apply_revision(
        &mut art,
        RevisionPatch {
            content,
            title: title_opt,
            mime_type: mime_opt,
            kind: kind_opt,
            soul_id: None,
            place: None,
        },
        now_ms,
    );

    save_artifact(actor_root, &target, &art, max_file_bytes, quota_bytes)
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
            created_at_ms: 1,
            updated_at_ms: 2,
            versions: vec![
                ArtifactVersion {
                    version: 0,
                    content: "c1".to_owned(),
                    mime_type: None,
                    created_at_ms: 1,
                },
                ArtifactVersion {
                    version: 0,
                    content: "c2".to_owned(),
                    mime_type: None,
                    created_at_ms: 2,
                },
            ],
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
}
