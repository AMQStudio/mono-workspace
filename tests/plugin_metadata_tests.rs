//! Lightweight contract validation for `plugin-metadata.json`.
//! Deterministic fallback: requested locale -> `en` -> `canonical_name`.

#![forbid(unsafe_code)]

use serde_json::Value;
use std::path::PathBuf;

fn metadata() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugin-metadata.json");
    let text = std::fs::read_to_string(&path).expect("plugin-metadata.json present");
    serde_json::from_str(&text).expect("plugin-metadata.json parses")
}

#[test]
fn metadata_contract_en_and_id_present() {
    let m = metadata();
    assert_eq!(m["schema"], 2);
    assert_eq!(m["id"], "workspace");
    assert_eq!(m["assistant_scope"], "all_assistants");
    let svg = m["icon_svg"].as_str().expect("icon_svg string");
    monoharness_body_kit::validate_icon_svg(svg).expect("valid icon_svg");
    let visual: monoharness_body_kit::PluginVisualMetadata =
        serde_json::from_value(m.clone()).expect("PluginVisualMetadata parses");
    assert!(!visual.config_schema.is_empty(), "config_schema non-empty");
    assert_eq!(
        m["fallback"],
        serde_json::json!(["requested", "en", "canonical_name"])
    );
    for locale in ["en", "id"] {
        let loc = &m["locales"][locale];
        for field in [
            "display_name",
            "summary",
            "description",
            "setup_guidance",
            "permissions",
        ] {
            let v = loc[field].as_str().unwrap_or_default();
            assert!(!v.trim().is_empty(), "{locale}.{field} must be non-empty");
        }
        assert!(
            !loc["display_name"].as_str().unwrap().starts_with("Mono"),
            "{locale}.display_name must not carry the repo Mono prefix"
        );
    }

    let caps = m["technical"]["capabilities"]
        .as_array()
        .expect("technical.capabilities array");
    for required in [
        "artifact.list",
        "artifact.get",
        "artifact.write",
        "artifact.version",
        "artifact.preview_info",
        "workspace.list_dir",
        "workspace.mkdir",
        "workspace.rename",
        "workspace.delete",
        "workspace.read_binary",
        "workspace.write_binary",
    ] {
        assert!(
            caps.iter().any(|c| c.as_str() == Some(required)),
            "technical.capabilities missing {required}"
        );
    }
    for cap in caps {
        let cap_id = cap.as_str().expect("capability string");
        for locale in ["en", "id"] {
            let label = m["locales"][locale]["labels"][cap_id]
                .as_str()
                .unwrap_or_default();
            assert!(
                !label.trim().is_empty(),
                "locales.{locale}.labels missing non-empty label for {cap_id}"
            );
        }
    }
}

#[test]
fn mono_plugin_manifest_covers_all_capabilities_and_ui_entries() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let manifest_text =
        std::fs::read_to_string(root.join("mono.plugin.toml")).expect("mono.plugin.toml present");
    let doc: toml::Value = toml::from_str(&manifest_text).expect("mono.plugin.toml parses");

    let activation = doc["activation_events"]
        .as_array()
        .expect("activation_events array");
    assert!(
        activation.iter().any(|v| v.as_str() == Some("on_startup")),
        "activation_events should include on_startup"
    );

    let contributes = &doc["contributes"];
    let ui = &contributes["ui"];
    let chat_panels = ui["chat_panels"].as_array().expect("chat_panels array");
    for id in ["artifacts", "files"] {
        assert!(
            chat_panels.iter().any(|p| p["id"].as_str() == Some(id)),
            "chat_panels missing {id}"
        );
    }
    let message_parts = ui["message_parts"].as_array().expect("message_parts array");
    assert!(
        message_parts
            .iter()
            .any(|p| p["id"].as_str() == Some("artifact")),
        "message_parts missing artifact"
    );
    let composer_actions = ui["composer_actions"]
        .as_array()
        .expect("composer_actions array");
    assert!(
        composer_actions
            .iter()
            .any(|p| p["id"].as_str() == Some("attach_artifact")),
        "composer_actions missing attach_artifact"
    );

    for list in [chat_panels, message_parts, composer_actions] {
        for item in list {
            let entry = item["entry"].as_str().expect("UI contribution entry");
            assert!(
                !entry.starts_with('/') && !entry.contains("..") && !entry.contains('\\'),
                "unsafe UI entry path: {entry}"
            );
            let entry_path = root.join("ui").join(entry);
            assert!(
                entry_path.is_file(),
                "declared UI entry missing on disk: {}",
                entry_path.display()
            );
        }
    }

    let observe = contributes["events"]["observe"]
        .as_array()
        .expect("events.observe array");
    assert!(
        observe
            .iter()
            .any(|v| v.as_str() == Some("session.deleted")),
        "events.observe must include session.deleted"
    );

    let manifest_caps = contributes["capabilities"]
        .as_table()
        .expect("contributes.capabilities table");

    // Cross-check against every capability descriptor emitted at runtime (src/lib.rs + src/pdf_body.rs).
    let tmp = tempfile::tempdir().expect("tempdir");
    let body = plugin_workspace::WorkspaceBody::default()
        .with_workspace_root(tmp.path().join("ws"))
        .with_rbac_enabled(false);
    let pdf_body = plugin_workspace::WorkspacePdfBody::from_workspace(
        body,
        plugin_workspace::PdfReaderConfig::default(),
        true,
        Some(tmp.path().to_path_buf()),
    );
    let mut all_caps: Vec<String> = pdf_body
        .workspace()
        .capability_ids()
        .into_iter()
        .map(str::to_owned)
        .collect();
    if let Some(m) = metadata()["technical"]["capabilities"].as_array() {
        for cap in m {
            if let Some(s) = cap.as_str()
                && !all_caps.iter().any(|c| c == s)
            {
                all_caps.push(s.to_owned());
            }
        }
    }
    for cap_id in &all_caps {
        let entry = manifest_caps
            .get(cap_id)
            .unwrap_or_else(|| panic!("mono.plugin.toml missing capability metadata for {cap_id}"));
        let kind = entry
            .get("kind")
            .and_then(toml::Value::as_str)
            .unwrap_or("");
        assert!(
            matches!(kind, "read" | "write" | "exec" | "network"),
            "invalid kind '{kind}' for {cap_id}"
        );
        assert!(
            entry.get("spill").and_then(toml::Value::as_bool).is_some(),
            "missing boolean spill for {cap_id}"
        );
        let label = entry
            .get("label")
            .and_then(toml::Value::as_str)
            .unwrap_or("");
        assert!(!label.trim().is_empty(), "empty label for {cap_id}");
    }
}

#[test]
fn extension_blob_get_and_session_deleted_event() {
    use monoharness_body_sdk::{BlobGetParams, Waist2Headers, sha256_hex};

    let tmp = tempfile::tempdir().expect("tempdir");
    let ws_root = tmp.path().join("ws");
    let actor_root = ws_root.join("alice");
    std::fs::create_dir_all(&actor_root).expect("mkdir alice");
    std::fs::write(actor_root.join("hello.txt"), b"hello world").expect("write file");

    let body = plugin_workspace::WorkspaceBody::default()
        .with_workspace_root(&ws_root)
        .with_rbac_enabled(false);

    // 1. blob/get for workspace file
    let ok = body
        .handle_blob_get(&BlobGetParams {
            headers: Waist2Headers::new("blob-1"),
            blob_ref: "ws/alice/hello.txt".to_owned(),
            expected_sha256: Some(sha256_hex(b"hello world")),
        })
        .expect("blob/get ok");
    assert_eq!(ok.byte_len, 11);
    assert_eq!(ok.bytes.expect("inline bytes").0, b"hello world");

    // 2. blob/get rejects traversal
    assert!(
        body.handle_blob_get(&BlobGetParams {
            headers: Waist2Headers::new("blob-2"),
            blob_ref: "ws/alice/../secret.txt".to_owned(),
            expected_sha256: None,
        })
        .is_err()
    );

    // 3. blob/get rejects hash mismatch
    assert!(
        body.handle_blob_get(&BlobGetParams {
            headers: Waist2Headers::new("blob-3"),
            blob_ref: "ws/alice/hello.txt".to_owned(),
            expected_sha256: Some("0".repeat(64)),
        })
        .is_err()
    );

    // 4. Write two artifacts in different sessions, emit session.deleted for sess-1
    let art_dir = actor_root.join(".artifacts");
    std::fs::create_dir_all(&art_dir).expect("mkdir .artifacts");
    std::fs::write(
        art_dir.join("a1.json"),
        serde_json::json!({
            "id": "a1",
            "title": "One",
            "content": "body-1",
            "mime_type": "text/plain",
            "kind": "text",
            "soul_id": "alice",
            "place": "sess-1",
            "created_at_ms": 1,
            "updated_at_ms": 1,
            "versions": []
        })
        .to_string(),
    )
    .expect("write a1");
    std::fs::write(
        art_dir.join("a2.json"),
        serde_json::json!({
            "id": "a2",
            "title": "Two",
            "content": "body-2",
            "mime_type": "text/plain",
            "kind": "text",
            "soul_id": "alice",
            "place": "sess-2",
            "created_at_ms": 2,
            "updated_at_ms": 2,
            "versions": []
        })
        .to_string(),
    )
    .expect("write a2");

    // blob/get for artifact
    let art_blob = body
        .handle_blob_get(&BlobGetParams {
            headers: Waist2Headers::new("blob-4"),
            blob_ref: "artifact/alice/a1".to_owned(),
            expected_sha256: None,
        })
        .expect("artifact blob ok");
    assert_eq!(art_blob.bytes.expect("bytes").0, b"body-1");

    // session.deleted removes only sess-1's artifact
    let ev = body
        .handle_event("session.deleted", &serde_json::json!({ "place": "sess-1" }))
        .expect("handle_event ok");
    assert_eq!(ev["deleted"], 1);
    assert!(!art_dir.join("a1.json").exists());
    assert!(art_dir.join("a2.json").exists());
}

#[test]
fn ui_html_has_no_inline_scripts_or_styles() {
    let ui_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("ui");
    let entries = std::fs::read_dir(&ui_dir).expect("read ui/");
    let mut html_count = 0;
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("html") {
            continue;
        }
        html_count += 1;
        let html = std::fs::read_to_string(&path).expect("read html");
        let lower = html.to_ascii_lowercase();
        assert!(
            !lower.contains("<style"),
            "{} must not contain inline <style>",
            path.display()
        );
        assert!(
            !lower.contains("style=\""),
            "{} must not contain inline style= attribute",
            path.display()
        );
        assert!(
            !lower.contains("style='"),
            "{} must not contain inline style= attribute",
            path.display()
        );

        let mut rest = lower.as_str();
        while let Some(pos) = rest.find("<script") {
            let after = &rest[pos..];
            let end = after.find('>').expect("closing > for <script>");
            let tag = &after[..=end];
            assert!(
                tag.contains("src=\""),
                "{} contains inline <script> without src=: {tag}",
                path.display()
            );
            rest = &after[end + 1..];
        }
    }
    assert!(html_count >= 4, "expected at least 4 ui/*.html files");
}

#[test]
fn ui_js_has_no_modal_dialogs() {
    let ui_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("ui");
    let entries = std::fs::read_dir(&ui_dir).expect("read ui/");
    let mut js_count = 0;
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("js") {
            continue;
        }
        js_count += 1;
        let js = std::fs::read_to_string(&path).expect("read js");
        for forbidden in ["window.prompt(", "window.confirm(", "window.alert("] {
            assert!(
                !js.contains(forbidden),
                "{} must not call {forbidden} (blocked in sandbox without allow-modals)",
                path.display()
            );
        }
    }
    assert!(js_count >= 4, "expected at least 4 ui/*.js files");
}

#[test]
fn session_deleted_exact_payload_matches_across_actor_dir() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ws_root = tmp.path().join("ws");
    // Actor directory name intentionally differs from soul_id.
    let art_dir = ws_root.join("web-ui").join(".artifacts");
    std::fs::create_dir_all(&art_dir).expect("mkdir .artifacts");
    std::fs::write(
        art_dir.join("art_1.json"),
        serde_json::json!({
            "id": "art_1",
            "title": "Session 1 Artifact",
            "content": "one",
            "mime_type": "text/markdown",
            "kind": "markdown",
            "soul_id": "soul-1",
            "place": "web:soul:77b3ea04",
            "created_at_ms": 1,
            "updated_at_ms": 1,
            "versions": []
        })
        .to_string(),
    )
    .expect("write art_1");
    std::fs::write(
        art_dir.join("art_2.json"),
        serde_json::json!({
            "id": "art_2",
            "title": "Session 2 Artifact",
            "content": "two",
            "mime_type": "text/markdown",
            "kind": "markdown",
            "soul_id": "soul-1",
            "place": "web:soul:ad37cb05",
            "created_at_ms": 2,
            "updated_at_ms": 2,
            "versions": []
        })
        .to_string(),
    )
    .expect("write art_2");

    let body = plugin_workspace::WorkspaceBody::default()
        .with_workspace_root(&ws_root)
        .with_rbac_enabled(false);

    let ev = body
        .handle_event(
            "session.deleted",
            &serde_json::json!({
                "place": "web:soul:77b3ea04",
                "soul_id": "soul-1",
                "delete_files": true
            }),
        )
        .expect("handle_event ok");
    assert_eq!(ev["deleted"], 1);
    assert!(!art_dir.join("art_1.json").exists());
    assert!(art_dir.join("art_2.json").exists());
}

#[test]
fn artifact_write_emits_ui_parts_and_blob_get_returns_mime() {
    use monoharness_body_sdk::{
        ActionExecuteParams, ActionId, ActorId, Audience, BlobGetParams, BodyHandler,
        CapabilityId, OpaquePayload, PlaceId, Waist2Headers,
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let ws_root = tmp.path().join("ws");
    let mut body = plugin_workspace::WorkspaceBody::default()
        .with_workspace_root(&ws_root)
        .with_rbac_enabled(false);

    let payload = serde_json::json!({
        "title": "Summary",
        "content": "# Hello",
        "mime_type": "text/markdown",
        "place": "web:soul:77b3ea04"
    });
    let out = body
        .execute(ActionExecuteParams {
            headers: Waist2Headers::new("exec-1"),
            action_id: ActionId::new("act-art-1"),
            capability_id: CapabilityId::new("artifact.write"),
            places: vec![PlaceId::new(plugin_workspace::DEFAULT_PLACE_ID)],
            audience: Audience::new([ActorId::new("alice")]),
            payload: OpaquePayload::from_bytes(payload.to_string().into_bytes()),
            timeout_ms: Some(10_000),
            h_act: None,
        })
        .expect("artifact.write execute ok");
    let receipt = out.receipt.expect("receipt expected");
    let detail_str = receipt.detail.as_deref().expect("detail expected");
    let result: Value = serde_json::from_str(detail_str)
        .unwrap_or_else(|e| panic!("receipt detail not JSON ({e}): {detail_str:?}"));
    let parts = result["ui_parts"].as_array().expect("ui_parts array");
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0]["kind"], "artifact");
    let data = &parts[0]["data"];
    assert_eq!(data["title"], "Summary");
    assert_eq!(data["mime"], "text/markdown");
    assert_eq!(data["version"], 1);
    let handle = data["blob_handle"].as_str().expect("blob_handle string");
    assert!(
        handle.starts_with("ws/alice/"),
        "expected ws/alice/... handle, got {handle}"
    );

    let (blob, mime) = body
        .handle_blob_get_with_mime(&BlobGetParams {
            headers: Waist2Headers::new("blob-art-1"),
            blob_ref: handle.to_owned(),
            expected_sha256: None,
        })
        .expect("blob/get resolves artifact blob_handle");
    assert!(blob.byte_len > 0);
    assert_eq!(mime, "application/json");

    // Also verify artifact/<actor>/<id> handle returns the artifact's own mime.
    let art_id = data["artifact_id"].as_str().expect("artifact_id");
    let (_art_blob, art_mime) = body
        .handle_blob_get_with_mime(&BlobGetParams {
            headers: Waist2Headers::new("blob-art-2"),
            blob_ref: format!("artifact/alice/{art_id}"),
            expected_sha256: None,
        })
        .expect("blob/get resolves artifact/... handle");
    assert_eq!(art_mime, "text/markdown");
}

#[test]
fn ui_js_does_not_build_ws_blob_handles_client_side() {
    let ui_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
    let mut checked = 0usize;
    for entry in std::fs::read_dir(&ui_dir).expect("read ui dir") {
        let path = entry.expect("ui entry").path();
        if path.extension().and_then(|s| s.to_str()) != Some("js") {
            continue;
        }
        let content = std::fs::read_to_string(&path).expect("read js file");
        assert!(
            !content.contains("\"ws/\" +"),
            "{} must not build ws/ blob handles client-side",
            path.display()
        );
        assert!(
            !content.contains("actorKey"),
            "{} must not reference actorKey",
            path.display()
        );
        checked += 1;
    }
    assert!(checked > 0, "expected at least one ui/*.js file");
}
