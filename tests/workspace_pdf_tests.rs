//! Integration tests for the merged `plugin-workspace` + PDF distribution:
//! one body identity (`plugin-workspace` / `cap:workspace`) serving `workspace.*`
//! and `pdf.*`, canonical `[pdf]` config in `workspace.toml`, preserved
//! audience/place/access checks, and `blob_ref` PDF indexing via a resolver.

#![forbid(unsafe_code)]

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use lopdf::{Document, Object, Stream, dictionary};
use monoharness_body_sdk::{
    ActionExecuteParams, ActionExecuteResult, ActionId, ActorId, Audience, BodyDiscoverParams,
    BodyHandler, CapabilityId, OpaquePayload, PlaceId, ReceiptOutcome, Waist2Headers,
};
use plugin_workspace::{
    DEFAULT_PLACE_ID, PdfBlobResolver, PdfReaderConfig, WorkspaceBody, WorkspaceConfig,
    WorkspacePdfBody,
};
use serde_json::{Value, json};
use tempfile::TempDir;

fn build_real_pdf(title: Option<&str>, page_texts: &[&str]) -> Vec<u8> {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font_id },
    });

    let mut kids: Vec<Object> = Vec::with_capacity(page_texts.len());
    for text in page_texts {
        let escaped = text
            .replace('\\', "\\\\")
            .replace('(', "\\(")
            .replace(')', "\\)");
        let stream_bytes = format!("BT /F1 12 Tf 72 720 Td ({escaped}) Tj ET").into_bytes();
        let content_id = doc.add_object(Stream::new(dictionary! {}, stream_bytes));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
            "Resources" => resources_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        });
        kids.push(page_id.into());
    }

    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => page_texts.len() as i64,
        }),
    );

    if let Some(title_text) = title {
        let info_id = doc.add_object(dictionary! {
            "Title" => Object::string_literal(title_text),
        });
        doc.trailer.set("Info", info_id);
    }

    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);

    let mut buf = Vec::new();
    doc.save_to(&mut buf).expect("save generated PDF");
    buf
}

fn combined_body(root: &std::path::Path, state: &std::path::Path) -> WorkspacePdfBody {
    std::fs::create_dir_all(state).expect("state dir");
    let workspace = WorkspaceBody::default().with_workspace_root(root.to_path_buf());
    WorkspacePdfBody::from_workspace(
        workspace,
        PdfReaderConfig::default(),
        true,
        Some(state.to_path_buf()),
    )
}

fn exec_cap(body: &mut WorkspacePdfBody, seq: u64, cap: &str, payload: Value) -> Value {
    let res = exec_raw(body, seq, cap, payload, DEFAULT_PLACE_ID, true);
    assert!(res.accepted, "{cap} not accepted: {res:?}");
    let receipt = res.receipt.expect("receipt present");
    assert_eq!(
        receipt.outcome,
        ReceiptOutcome::Done,
        "unexpected receipt outcome: {:?} detail={:?}",
        receipt.outcome,
        receipt.detail
    );
    let detail = receipt.detail.expect("receipt detail present");
    serde_json::from_str(&detail).expect("detail is valid JSON")
}

fn exec_raw(
    body: &mut WorkspacePdfBody,
    seq: u64,
    cap: &str,
    payload: Value,
    place: &str,
    audience: bool,
) -> ActionExecuteResult {
    body.execute(ActionExecuteParams {
        headers: Waist2Headers::new(format!("test-idem-{seq}")),
        action_id: ActionId::new(format!("test-act-{seq}")),
        capability_id: CapabilityId::new(cap),
        places: vec![PlaceId::new(place)],
        audience: if audience {
            Audience::new([ActorId::new("per_owner")])
        } else {
            Audience::empty()
        },
        payload: OpaquePayload::from_bytes(payload.to_string().into_bytes()),
        timeout_ms: Some(5_000),
        h_act: None,
    })
    .expect("execute should not fail with RPC error")
}

#[test]
fn discover_merges_workspace_and_pdf_under_one_place() {
    let tmp = TempDir::new().unwrap();
    let mut body = combined_body(tmp.path(), &tmp.path().join("state"));
    let res = body
        .discover(BodyDiscoverParams {
            headers: Waist2Headers::new("disc-merged-1"),
            body_id: None,
        })
        .unwrap();

    assert_eq!(res.body_id.as_str(), "plugin-workspace");
    assert_eq!(res.places, vec![PlaceId::new("cap:workspace")]);
    let ids: Vec<&str> = res.capabilities.iter().map(|c| c.id.as_str()).collect();
    for expected in [
        "artifact.get",
        "artifact.list",
        "artifact.version",
        "artifact.write",
        "workspace.read",
        "workspace.run",
        "pdf.index",
        "pdf.search",
        "pdf.read_page",
        "pdf.list",
        "pdf.delete",
    ] {
        assert!(ids.contains(&expected), "missing {expected} in {ids:?}");
    }
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    assert_eq!(ids, sorted, "capabilities must be deterministically sorted");
    for cap in res
        .capabilities
        .iter()
        .filter(|c| c.id.as_str().starts_with("pdf."))
    {
        assert_eq!(cap.places, vec![PlaceId::new("cap:workspace")]);
    }
}

#[test]
fn pdf_index_search_read_list_delete_through_combined_body() {
    let tmp = TempDir::new().unwrap();
    let mut body = combined_body(tmp.path(), &tmp.path().join("state"));
    let pdf = build_real_pdf(
        Some("Merged Doc"),
        &["The quick brown fox jumps over the lazy dog"],
    );
    let b64 = BASE64_STANDARD.encode(&pdf);

    let indexed = exec_cap(
        &mut body,
        1,
        "pdf.index",
        json!({ "bytes_base64": b64, "title": "Merged Doc" }),
    );
    let doc_id = indexed["doc_id"]
        .as_str()
        .expect("doc_id present")
        .to_owned();

    let listed = exec_cap(&mut body, 2, "pdf.list", json!({}));
    assert!(
        listed.to_string().contains(&doc_id),
        "pdf.list should mention {doc_id}: {listed}"
    );

    let hits = exec_cap(
        &mut body,
        3,
        "pdf.search",
        json!({ "query": "quick brown fox", "doc_id": doc_id }),
    );
    assert_eq!(
        hits["total_hits"], 1,
        "pdf.search should return one hit: {hits}"
    );
    assert!(
        hits["hits"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .contains("quick brown fox"),
        "pdf.search hit text should cite the page text: {hits}"
    );

    let page = exec_cap(
        &mut body,
        4,
        "pdf.read_page",
        json!({ "doc_id": doc_id, "start_page": 1 }),
    );
    assert!(
        page["pages"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .contains("quick brown fox"),
        "pdf.read_page should return page text: {page}"
    );

    let _deleted = exec_cap(&mut body, 5, "pdf.delete", json!({ "doc_id": doc_id }));
    let listed_after = exec_cap(&mut body, 6, "pdf.list", json!({}));
    assert!(
        !listed_after.to_string().contains(&doc_id),
        "pdf.list after delete should not mention {doc_id}: {listed_after}"
    );

    // PDF index persisted inside the workspace state directory.
    assert!(
        tmp.path().join("state/pdf_rag_index.json").exists(),
        "pdf_rag_index.json must live in the workspace state dir"
    );
}

struct StaticBlobResolver(Vec<u8>);

impl PdfBlobResolver for StaticBlobResolver {
    fn fetch_blob(&self, _blob_ref: &str) -> Result<Vec<u8>, String> {
        Ok(self.0.clone())
    }
}

#[test]
fn pdf_index_via_blob_ref_uses_attached_resolver() {
    let tmp = TempDir::new().unwrap();
    let pdf = build_real_pdf(None, &["attachment access check works"]);
    let body = combined_body(tmp.path(), &tmp.path().join("state"))
        .with_blob_resolver(Arc::new(StaticBlobResolver(pdf)));
    let mut body = body;

    let indexed = exec_cap(
        &mut body,
        11,
        "pdf.index",
        json!({ "blob_ref": "blob:gtest-1" }),
    );
    let doc_id = indexed["doc_id"]
        .as_str()
        .expect("doc_id present")
        .to_owned();
    let hits = exec_cap(
        &mut body,
        12,
        "pdf.search",
        json!({ "query": "attachment access", "doc_id": doc_id }),
    );
    assert_eq!(
        hits["total_hits"], 1,
        "pdf.search should return one hit: {hits}"
    );
    assert!(
        hits["hits"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .contains("attachment access"),
        "{hits}"
    );
}

#[test]
fn pdf_enabled_false_still_executes_pdf_capabilities() {
    let tmp = TempDir::new().unwrap();
    std::fs::create_dir_all(tmp.path().join("state")).unwrap();
    let workspace = WorkspaceBody::default().with_workspace_root(tmp.path());
    let mut body = WorkspacePdfBody::from_workspace(
        workspace,
        PdfReaderConfig::default(),
        false,
        Some(tmp.path().join("state")),
    );

    // Legacy `pdf_enabled = false` no longer hides or rejects PDF execution.
    assert!(body.pdf().is_some());
    let detail = exec_cap(&mut body, 42, "pdf.search", json!({ "query": "x" }));
    assert_eq!(detail["total_hits"], json!(0));
}

#[test]
fn pdf_wrong_place_refused_and_empty_audience_error() {
    let tmp = TempDir::new().unwrap();
    let mut body = combined_body(tmp.path(), &tmp.path().join("state"));

    let refused = exec_raw(
        &mut body,
        21,
        "pdf.search",
        json!({ "query": "anything" }),
        "cap:elsewhere",
        true,
    );
    assert!(
        !refused.accepted,
        "wrong-place pdf action must be refused: {refused:?}"
    );

    let err = body
        .execute(ActionExecuteParams {
            headers: Waist2Headers::new("aud-merged-1"),
            action_id: ActionId::new("act-aud-merged-1"),
            capability_id: CapabilityId::new("pdf.search"),
            places: vec![PlaceId::new(DEFAULT_PLACE_ID)],
            audience: Audience::empty(),
            payload: OpaquePayload::from_bytes(b"{\"query\":\"x\"}".to_vec()),
            timeout_ms: None,
            h_act: None,
        })
        .unwrap_err();
    assert_eq!(err.code, -32006, "ERR_UNDECLARED_AUDIENCE");
}

#[test]
fn pdf_capabilities_disclosed_even_when_pdf_enabled_false() {
    let tmp = TempDir::new().unwrap();
    let state = tmp.path().join("state");
    std::fs::create_dir_all(&state).expect("state dir");
    let workspace = WorkspaceBody::default().with_workspace_root(tmp.path().to_path_buf());
    let mut body = WorkspacePdfBody::from_workspace(workspace, PdfReaderConfig::default(), false, Some(state));
    assert!(body.pdf().is_some(), "PDF body must exist regardless of pdf_enabled");
    let res = body
        .discover(BodyDiscoverParams {
            headers: Waist2Headers::new("disc-pdf-always-on"),
            body_id: None,
        })
        .unwrap();
    let ids: Vec<&str> = res.capabilities.iter().map(|c| c.id.as_str()).collect();
    assert!(ids.contains(&"pdf.index"), "pdf.index must be disclosed: {ids:?}");
}

#[test]
fn workspace_toml_pdf_section_parses_validates_and_roundtrips() {
    let cfg = WorkspaceConfig::from_toml_str(
        "version = 1\npdf_enabled = true\n[pdf]\nchunk_chars = 600\nmax_pages_per_read = 2\n",
    )
    .unwrap();
    assert!(cfg.pdf_enabled);
    assert_eq!(cfg.pdf.chunk_chars, 600);
    assert_eq!(cfg.pdf.max_pages_per_read, 2);

    let err = WorkspaceConfig::from_toml_str("version = 1\n[pdf]\nbm25_b = 1.5\n").unwrap_err();
    assert!(
        err.contains("pdf"),
        "validation error should name the pdf section: {err}"
    );

    let original = WorkspaceConfig::default();
    let rendered = original.to_toml_string();
    let parsed = WorkspaceConfig::from_toml_str(&rendered).unwrap();
    assert_eq!(parsed, original);
}
