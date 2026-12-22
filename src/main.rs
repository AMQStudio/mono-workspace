//! Standalone `plugin-workspace` Waist-2 (`monoharness.body.v1`) NDJSON `stdio` binary.
//!
//! Serves the merged distribution: `workspace.*` capabilities plus `pdf.*` capabilities
//! under the same `plugin-workspace` / `cap:workspace` identity, with bidirectional
//! `blob/get` resolution for Gateway-staged PDF attachments. Canonical config is
//! `workspace.toml` (including its `[pdf]` section); there is no standalone PDF config.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::env;
use std::io::{self, BufRead, Write};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use monoharness_body_kit::PersistentBodyRuntime;
use monoharness_body_sdk::{
    ActorId, Audience, BlobGetResult, BlobPutResult, BodyId, InboundFrame, OpaquePayload,
    OutboundBuilder, PlaceId, RpcId, Time, Waist2Method, Waist2Response, parse_inbound_line,
    verify_blob_get,
};
use plugin_workspace::{
    PdfBlobResolver, WorkspaceBody, WorkspaceConfig, WorkspacePdfBody, resolve_state_dir_from_env,
};
use serde_json::Value;

type PendingMap = Arc<Mutex<HashMap<String, mpsc::SyncSender<Waist2Response<Value>>>>>;

struct StdioBlobBridge {
    stdout: Arc<Mutex<io::Stdout>>,
    builder: Mutex<OutboundBuilder>,
    pending: PendingMap,
}

impl StdioBlobBridge {
    fn new(stdout: Arc<Mutex<io::Stdout>>, pending: PendingMap) -> Self {
        Self {
            stdout,
            builder: Mutex::new(OutboundBuilder::new("plugin-workspace")),
            pending,
        }
    }
}

fn rpc_id_key(id: &RpcId) -> String {
    match id {
        RpcId::Int(n) => format!("i:{n}"),
        RpcId::Str(s) => format!("s:{s}"),
    }
}

impl PdfBlobResolver for StdioBlobBridge {
    fn fetch_blob(&self, blob_ref: &str) -> Result<Vec<u8>, String> {
        let req = {
            let mut b = self
                .builder
                .lock()
                .map_err(|_| "outbound builder lock poisoned".to_owned())?;
            b.blob_get(blob_ref.to_owned(), None)
        };
        let id = req
            .id
            .as_ref()
            .ok_or_else(|| "outbound blob/get missing request id".to_owned())?;
        let key = rpc_id_key(id);
        let (tx, rx) = mpsc::sync_channel(1);
        {
            let mut map = self
                .pending
                .lock()
                .map_err(|_| "pending RPC map lock poisoned".to_owned())?;
            map.insert(key.clone(), tx);
        }

        let wire =
            serde_json::to_string(&req).map_err(|e| format!("failed to encode blob/get: {e}"))?;
        {
            let mut out = self
                .stdout
                .lock()
                .map_err(|_| "stdout lock poisoned".to_owned())?;
            if let Err(err) = writeln!(out, "{wire}").and_then(|()| out.flush()) {
                if let Ok(mut map) = self.pending.lock() {
                    map.remove(&key);
                }
                return Err(format!("failed to write blob/get to stdout: {err}"));
            }
        }

        let resp = rx
            .recv()
            .map_err(|_| "Gateway closed before replying to blob/get".to_owned())?;
        if let Some(err) = resp.error {
            return Err(format!(
                "Gateway blob/get error [{}]: {}",
                err.code, err.message
            ));
        }
        let val = resp
            .result
            .ok_or_else(|| "Gateway blob/get response missing result".to_owned())?;
        let res: BlobGetResult =
            serde_json::from_value(val).map_err(|e| format!("invalid blob/get result: {e}"))?;
        verify_blob_get(&res, None).map_err(|e| {
            format!(
                "blob/get SHA-256 verification failed [{}]: {}",
                e.code, e.message
            )
        })?;
        res.bytes
            .map(|p| p.0)
            .ok_or_else(|| "blob/get returned no inline bytes".to_owned())
    }

    fn put_blob(&self, bytes: &[u8], content_type: Option<&str>) -> Result<String, String> {
        let req = {
            let mut b = self
                .builder
                .lock()
                .map_err(|_| "outbound builder lock poisoned".to_owned())?;
            b.blob_put(bytes, content_type, None)
        };
        let id = req
            .id
            .as_ref()
            .ok_or_else(|| "outbound blob/put missing request id".to_owned())?;
        let key = rpc_id_key(id);
        let (tx, rx) = mpsc::sync_channel(1);
        {
            let mut map = self
                .pending
                .lock()
                .map_err(|_| "pending RPC map lock poisoned".to_owned())?;
            map.insert(key.clone(), tx);
        }

        let wire =
            serde_json::to_string(&req).map_err(|e| format!("failed to encode blob/put: {e}"))?;
        {
            let mut out = self
                .stdout
                .lock()
                .map_err(|_| "stdout lock poisoned".to_owned())?;
            if let Err(err) = writeln!(out, "{wire}").and_then(|()| out.flush()) {
                if let Ok(mut map) = self.pending.lock() {
                    map.remove(&key);
                }
                return Err(format!("failed to write blob/put to stdout: {err}"));
            }
        }

        let resp = rx
            .recv()
            .map_err(|_| "Gateway closed before replying to blob/put".to_owned())?;
        if let Some(err) = resp.error {
            return Err(format!(
                "Gateway blob/put error [{}]: {}",
                err.code, err.message
            ));
        }
        let val = resp
            .result
            .ok_or_else(|| "Gateway blob/put response missing result".to_owned())?;
        let res: BlobPutResult =
            serde_json::from_value(val).map_err(|e| format!("invalid blob/put result: {e}"))?;
        Ok(res.blob_ref)
    }
}

const BUNDLED_SKILLS: &[(&str, &str)] = &[
    ("docx", include_str!("../skills/docx/SKILL.md")),
    ("pptx", include_str!("../skills/pptx/SKILL.md")),
    ("xlsx", include_str!("../skills/xlsx/SKILL.md")),
    ("pdf", include_str!("../skills/pdf/SKILL.md")),
    (
        "frontend-interactive",
        include_str!("../skills/frontend-interactive/SKILL.md"),
    ),
    (
        "diagrams-and-charts",
        include_str!("../skills/diagrams-and-charts/SKILL.md"),
    ),
    (
        "audio-video-media",
        include_str!("../skills/audio-video-media/SKILL.md"),
    ),
];

fn sync_bundled_skills(state_dir: &std::path::Path) {
    let skills_root = state_dir.join("skills");
    for &(slug, body) in BUNDLED_SKILLS {
        let dir = skills_root.join(slug);
        if std::fs::create_dir_all(&dir).is_err() {
            continue;
        }
        let target = dir.join("SKILL.md");
        if std::fs::read_to_string(&target).is_ok_and(|existing| existing == body) {
            continue;
        }
        let _ = std::fs::write(&target, body);
    }
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut body_id_override: Option<String> = None;
    let mut place_override: Option<String> = None;
    let mut root_override: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--body-id" => {
                if let Some(val) = args.get(i + 1) {
                    body_id_override = Some(val.clone());
                    i += 1;
                }
            }
            "--place" => {
                if let Some(val) = args.get(i + 1) {
                    place_override = Some(val.clone());
                    i += 1;
                }
            }
            "--root" => {
                if let Some(val) = args.get(i + 1) {
                    root_override = Some(val.clone());
                    i += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }

    let mut config = match WorkspaceConfig::load_or_init_from_env() {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("plugin-workspace config error: {err}");
            std::process::exit(1);
        }
    };
    if let Some(root) = root_override {
        config.root = Some(root);
    }
    let pdf_enabled = config.pdf_enabled;
    let pdf_config = config.pdf.clone();
    let state_dir = resolve_state_dir_from_env();
    if let Some(dir) = state_dir.as_deref() {
        sync_bundled_skills(dir);
    }

    let workspace = WorkspaceBody::with_config(config)
        .with_body_id(BodyId::new(
            body_id_override
                .as_deref()
                .unwrap_or(plugin_workspace::DEFAULT_BODY_ID),
        ))
        .with_place(PlaceId::new(
            place_override
                .as_deref()
                .unwrap_or(plugin_workspace::DEFAULT_PLACE_ID),
        ));

    let stdout = Arc::new(Mutex::new(io::stdout()));
    let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
    let bridge = Arc::new(StdioBlobBridge::new(
        Arc::clone(&stdout),
        Arc::clone(&pending),
    ));
    // Wave 5 reactive wakeup: when a background job (bg:true or 10s-promoted) finishes,
    // forward a Waist-2 percept/emit to the originating session place so the harness
    // wakes the LLM in that chat (the gateway retargets via `session_place`).
    {
        let emitter_stdout = Arc::clone(&stdout);
        let emitter_builder = Arc::new(Mutex::new(OutboundBuilder::new("plugin-workspace")));
        workspace.set_bg_completion_hook(Arc::new(move |payload: Value| {
            let session_place = payload
                .get("session_place")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            let place = if session_place.is_empty() {
                payload
                    .get("place")
                    .and_then(Value::as_str)
                    .unwrap_or(plugin_workspace::DEFAULT_PLACE_ID)
                    .to_owned()
            } else {
                session_place
            };
            let mut audience_members: Vec<ActorId> = payload
                .get("audience")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ActorId::new)
                        .collect()
                })
                .unwrap_or_default();
            if audience_members.is_empty()
                && let Some(soul_id) = payload
                    .get("soul_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                audience_members.push(ActorId::new(soul_id));
            }
            if audience_members.is_empty() {
                audience_members.push(ActorId::new("plugin-workspace"));
            }
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64);
            let mut builder = match emitter_builder.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            let Ok(req) = builder.percept_emit(
                ActorId::new("plugin-workspace"),
                PlaceId::new(&place),
                Audience::new(audience_members),
                Time::from_millis(now_ms),
                OpaquePayload::from_bytes(payload.to_string().as_bytes()),
            ) else {
                return;
            };
            let Ok(wire) = serde_json::to_string(&req) else {
                return;
            };
            if let Ok(mut out) = emitter_stdout.lock() {
                let _ = writeln!(out, "{wire}");
                let _ = out.flush();
            }
        }));
    }
    let cancel_running_action = workspace.action_canceller();
    let mut body = WorkspacePdfBody::from_workspace(workspace, pdf_config, pdf_enabled, state_dir)
        .with_blob_resolver(bridge);
    let mut runtime = PersistentBodyRuntime::new(resolve_state_dir_from_env());

    let (req_tx, req_rx) = mpsc::channel::<String>();
    let pending_reader = Arc::clone(&pending);
    let reader_handle = thread::spawn(move || {
        let stdin = io::stdin();
        let mut reader = stdin.lock();
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    match parse_inbound_line(trimmed) {
                        Ok(InboundFrame::Response(resp)) => {
                            if let Some(id) = resp.id.as_ref() {
                                let key = rpc_id_key(id);
                                if let Ok(mut map) = pending_reader.lock()
                                    && let Some(tx) = map.remove(&key)
                                {
                                    let _ = tx.send(resp);
                                }
                            }
                        }
                        frame => {
                            // The main loop is busy while a command runs, so the cancel takes
                            // effect here; the loop answers the request in its turn.
                            if let Ok(InboundFrame::Request(req)) = &frame
                                && req.method == Waist2Method::ActionCancel
                                && let Some(id) =
                                    req.params.get("action_id").and_then(Value::as_str)
                            {
                                cancel_running_action(id);
                            }
                            if req_tx.send(trimmed.to_owned()).is_err() {
                                break;
                            }
                        }
                    }
                }
                Err(_) => break,
            }
        }
    });

    while let Ok(line) = req_rx.recv() {
        let reply = try_handle_extension_rpc(&line, &body)
            .or_else(|| runtime.dispatch_line(&line, &mut body));
        if let Some(reply) = reply {
            let Ok(mut out) = stdout.lock() else {
                break;
            };
            if writeln!(out, "{reply}").and_then(|()| out.flush()).is_err() {
                break;
            }
        }
    }

    body.workspace().shutdown_bg_jobs();
    let _ = reader_handle.join();
}

/// Intercepts extension-API JSON-RPC requests (`blob/get` and subscribed `event/notify`
/// frames) before falling back to the standard Waist-2 `PersistentBodyRuntime` dispatch.
fn try_handle_extension_rpc(line: &str, body: &WorkspacePdfBody) -> Option<String> {
    let frame: Value = serde_json::from_str(line).ok()?;
    let method = frame.get("method")?.as_str()?;
    let id = frame
        .get("id")
        .and_then(|v| serde_json::from_value::<RpcId>(v.clone()).ok());
    let params = frame.get("params").cloned().unwrap_or(Value::Null);

    match method {
        "blob/get" => {
            let id = id?;
            let resp: Waist2Response<Value> =
                match serde_json::from_value::<monoharness_body_sdk::BlobGetParams>(params) {
                    Ok(p) => match body.handle_blob_get_with_mime(&p) {
                        Ok((res, mime)) => match serde_json::to_value(res) {
                            Ok(mut val) => {
                                if let Some(obj) = val.as_object_mut() {
                                    obj.insert("content_type".to_owned(), Value::String(mime.clone()));
                                    obj.insert("mime".to_owned(), Value::String(mime));
                                }
                                Waist2Response::ok(Some(id), val)
                            }
                            Err(e) => Waist2Response::err(
                                Some(id),
                                monoharness_body_sdk::Waist2Error::invalid_receipt_transition(
                                    format!("failed to encode blob/get result: {e}"),
                                ),
                            ),
                        },
                        Err(err) => Waist2Response::err(Some(id), err),
                    },
                    Err(e) => Waist2Response::err(
                        Some(id),
                        monoharness_body_sdk::Waist2Error::invalid_receipt_transition(format!(
                            "invalid blob/get params: {e}"
                        )),
                    ),
                };
            serde_json::to_string(&resp).ok()
        }
        "event/notify" | "event/deliver" | "plugin/event" => {
            let event = params
                .get("event")
                .or_else(|| params.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let payload = params.get("payload").unwrap_or(&params);
            let result = body.handle_event(event, payload);
            let id = id?;
            let resp: Waist2Response<Value> = match result {
                Ok(val) => Waist2Response::ok(Some(id), val),
                Err(msg) => Waist2Response::err(
                    Some(id),
                    monoharness_body_sdk::Waist2Error::invalid_receipt_transition(msg),
                ),
            };
            serde_json::to_string(&resp).ok()
        }
        _ => None,
    }
}
