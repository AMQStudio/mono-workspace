#![forbid(unsafe_code)]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::symlink;
use std::process::{Command, Stdio};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use monoharness_body_kit::PersistentBodyRuntime;
use monoharness_body_sdk::{
    ActionCancelParams, ActionExecuteParams, ActionExecuteResult, ActionId, ActorId, Audience, BlobGetParams,
    BodyDiscoverParams, BodyHandler, CapabilityId, OpaquePayload, PlaceId, ReceiptOutcome,
    Waist2ErrorCode, Waist2Headers,
};
use plugin_workspace::config::{EnvironmentMode, WorkspaceConfig};
use plugin_workspace::{DEFAULT_PLACE_ID, WorkspaceBody};
use serde_json::{Value, json};
use tempfile::TempDir;

fn exec_cap(
    body: &mut WorkspaceBody,
    action_id: &str,
    cap: &str,
    actor: &str,
    payload: Value,
) -> ActionExecuteResult {
    body.execute(ActionExecuteParams {
        headers: Waist2Headers::new(format!("idem-{action_id}")),
        action_id: ActionId::new(action_id),
        capability_id: CapabilityId::new(cap),
        places: vec![PlaceId::new(DEFAULT_PLACE_ID)],
        audience: Audience::new([ActorId::new(actor)]),
        payload: OpaquePayload::from_bytes(payload.to_string().into_bytes()),
        timeout_ms: Some(10_000),
        h_act: None,
    })
    .expect("execute should not fail with RPC error")
}

fn parse_detail(res: &ActionExecuteResult) -> Value {
    let receipt = res.receipt.as_ref().expect("receipt expected");
    let detail = receipt.detail.as_deref().expect("detail expected");
    serde_json::from_str(detail).expect("detail should be valid JSON")
}

#[test]
fn discover_lists_all_capabilities_sorted_with_hashes() {
    let tmp = TempDir::new().unwrap();
    let mut body = WorkspaceBody::default().with_workspace_root(tmp.path());
    let res = body
        .discover(BodyDiscoverParams {
            headers: Waist2Headers::new("disc-1"),
            body_id: None,
        })
        .unwrap();

    assert_eq!(res.body_id.as_str(), "plugin-workspace");
    assert_eq!(res.places, vec![PlaceId::new("cap:workspace")]);
    let ids: Vec<&str> = res.capabilities.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "artifact.delete",
            "artifact.get",
            "artifact.list",
            "artifact.pin",
            "artifact.preview_info",
            "artifact.rename",
            "artifact.version",
            "artifact.write",
            "workspace.bg_kill",
            "workspace.bg_status",
            "workspace.delete",
            "workspace.edit",
            "workspace.env_info",
            "workspace.export_blob",
            "workspace.glob",
            "workspace.grep",
            "workspace.list_dir",
            "workspace.mkdir",
            "workspace.read",
            "workspace.read_binary",
            "workspace.rename",
            "workspace.run",
            "workspace.stage_blob",
            "workspace.write",
            "workspace.write_binary",
        ]
    );
    let meta = body.discover_meta().expect("discover_meta expected");
    for cap_id in &ids {
        assert!(
            meta["capability_labels"][cap_id].is_string(),
            "missing discover_meta label for {cap_id}"
        );
    }
    for cap in &res.capabilities {
        assert!(cap.capability_schema_hash.as_str().starts_with("sha256:"));
        assert_eq!(cap.places, vec![PlaceId::new("cap:workspace")]);
    }
    for pinned_id in [
        "workspace.read",
        "workspace.write",
        "workspace.list_dir",
        "workspace.env_info",
        "workspace.run",
    ] {
        let cap = res
            .capabilities
            .iter()
            .find(|c| c.id.as_str() == pinned_id)
            .unwrap();
        assert!(
            cap.flags.pin_static_core,
            "expected pin_static_core=true on {pinned_id}"
        );
    }
    let run_cap = res
        .capabilities
        .iter()
        .find(|c| c.id.as_str() == "workspace.run")
        .unwrap();
    assert!(run_cap.flags.irreversible);
    assert!(
        run_cap.description.contains("environment_mode: local"),
        "expected environment_mode in workspace.run description: {}",
        run_cap.description
    );

    let mut disabled_body = WorkspaceBody::with_config(WorkspaceConfig {
        run_enabled: false,
        ..Default::default()
    })
    .with_workspace_root(tmp.path());
    let disabled_disc = disabled_body
        .discover(BodyDiscoverParams {
            headers: Waist2Headers::new("disc-2"),
            body_id: None,
        })
        .unwrap();
    let disabled_run = disabled_disc
        .capabilities
        .iter()
        .find(|c| c.id.as_str() == "workspace.run")
        .unwrap();
    assert!(!disabled_run.flags.pin_static_core);
}

#[test]
fn unknown_capability_and_undeclared_audience_errors() {
    let tmp = TempDir::new().unwrap();
    let mut body = WorkspaceBody::default().with_workspace_root(tmp.path());

    let err = body
        .execute(ActionExecuteParams {
            headers: Waist2Headers::new("unk-1"),
            action_id: ActionId::new("act-unk"),
            capability_id: CapabilityId::new("workspace.nope"),
            places: vec![PlaceId::new(DEFAULT_PLACE_ID)],
            audience: Audience::new([ActorId::new("alice")]),
            payload: OpaquePayload::from_bytes(b"{}".to_vec()),
            timeout_ms: None,
            h_act: None,
        })
        .unwrap_err();
    assert_eq!(err.code, Waist2ErrorCode::UnknownCapability.code());

    let err = body
        .execute(ActionExecuteParams {
            headers: Waist2Headers::new("aud-1"),
            action_id: ActionId::new("act-aud"),
            capability_id: CapabilityId::new("workspace.read"),
            places: vec![PlaceId::new(DEFAULT_PLACE_ID)],
            audience: Audience::empty(),
            payload: OpaquePayload::from_bytes(b"{}".to_vec()),
            timeout_ms: None,
            h_act: None,
        })
        .unwrap_err();
    assert_eq!(err.code, Waist2ErrorCode::UndeclaredAudience.code());
}

#[test]
fn write_read_edit_glob_grep_roundtrip() {
    let tmp = TempDir::new().unwrap();
    let mut body = WorkspaceBody::default().with_workspace_root(tmp.path());

    // Write nested files
    let w1 = exec_cap(
        &mut body,
        "w1",
        "workspace.write",
        "alice",
        json!({ "path": "src/lib.rs", "text": "fn alpha() {}\nfn beta() {}\nfn alpha_two() {}\n" }),
    );
    assert_eq!(w1.receipt.as_ref().unwrap().outcome, ReceiptOutcome::Done);
    assert_eq!(parse_detail(&w1)["path"], "src/lib.rs");

    let w2 = exec_cap(
        &mut body,
        "w2",
        "workspace.write",
        "alice",
        json!({ "path": "README.md", "text": "hello world\nline 2\nline 3\nline 4\n" }),
    );
    assert_eq!(w2.receipt.as_ref().unwrap().outcome, ReceiptOutcome::Done);

    // Read with offset & limit
    let r1 = exec_cap(
        &mut body,
        "r1",
        "workspace.read",
        "alice",
        json!({ "path": "README.md", "offset": 1, "limit": 2 }),
    );
    assert_eq!(r1.receipt.as_ref().unwrap().outcome, ReceiptOutcome::Done);
    let r1_json = parse_detail(&r1);
    assert_eq!(r1_json["total_lines"], 4);
    assert_eq!(r1_json["offset"], 1);
    assert_eq!(r1_json["text"], "line 2\nline 3");

    // Edit non-unique fails without replace_all
    let e_fail = exec_cap(
        &mut body,
        "e-fail",
        "workspace.edit",
        "alice",
        json!({ "path": "src/lib.rs", "old": "alpha", "new": "gamma" }),
    );
    assert_eq!(
        e_fail.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Failed
    );

    // Edit with replace_all succeeds
    let e_all = exec_cap(
        &mut body,
        "e-all",
        "workspace.edit",
        "alice",
        json!({ "path": "src/lib.rs", "old": "alpha", "new": "gamma", "replace_all": true }),
    );
    assert_eq!(
        e_all.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );
    assert_eq!(parse_detail(&e_all)["replacements"], 2);

    // Edit single occurrence without replace_all
    let e_one = exec_cap(
        &mut body,
        "e-one",
        "workspace.edit",
        "alice",
        json!({ "path": "src/lib.rs", "old": "beta", "new": "delta" }),
    );
    assert_eq!(
        e_one.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );
    assert_eq!(parse_detail(&e_one)["replacements"], 1);

    // Glob recursive **/*.rs and ?
    let g1 = exec_cap(
        &mut body,
        "g1",
        "workspace.glob",
        "alice",
        json!({ "pattern": "**/*.rs" }),
    );
    assert_eq!(parse_detail(&g1)["matches"], json!(["src/lib.rs"]));

    let g2 = exec_cap(
        &mut body,
        "g2",
        "workspace.glob",
        "alice",
        json!({ "pattern": "src/???.rs" }),
    );
    assert_eq!(parse_detail(&g2)["matches"], json!(["src/lib.rs"]));

    // Grep matches, count, files
    let gr_matches = exec_cap(
        &mut body,
        "gr1",
        "workspace.grep",
        "alice",
        json!({ "pattern": "gamma", "glob": "*.rs", "mode": "matches" }),
    );
    let gr_m = parse_detail(&gr_matches);
    assert_eq!(gr_m["count"], 2);
    assert_eq!(gr_m["matches"][0]["path"], "src/lib.rs");
    assert_eq!(gr_m["matches"][0]["line"], 1);

    let gr_count = exec_cap(
        &mut body,
        "gr2",
        "workspace.grep",
        "alice",
        json!({ "pattern": "gamma|hello", "mode": "count" }),
    );
    let gr_c = parse_detail(&gr_count);
    assert_eq!(gr_c["total"], 3);
    assert_eq!(gr_c["counts"]["src/lib.rs"], 2);
    assert_eq!(gr_c["counts"]["README.md"], 1);

    let gr_files = exec_cap(
        &mut body,
        "gr3",
        "workspace.grep",
        "alice",
        json!({ "pattern": "delta", "mode": "files" }),
    );
    let gr_f = parse_detail(&gr_files);
    assert_eq!(gr_f["files"], json!(["src/lib.rs"]));
}

#[test]
fn rejects_path_traversal_absolute_paths_and_symlink_escape() {
    let tmp = TempDir::new().unwrap();
    let ws_root = tmp.path().join("workspaces");
    let outside_dir = tmp.path().join("outside");
    fs::create_dir_all(&outside_dir).unwrap();
    let outside_secret = outside_dir.join("secret.txt");
    fs::write(&outside_secret, "TOP_SECRET").unwrap();

    let mut body = WorkspaceBody::default().with_workspace_root(&ws_root);

    // Ensure alice's dir exists first
    let init = exec_cap(
        &mut body,
        "init",
        "workspace.write",
        "alice",
        json!({ "path": "ok.txt", "text": "ok" }),
    );
    assert_eq!(init.receipt.as_ref().unwrap().outcome, ReceiptOutcome::Done);

    // Traversal & absolute paths
    for bad_path in [
        "../etc/passwd",
        "/etc/passwd",
        "sub/../../etc/passwd",
        "..\\etc\\passwd",
        "foo\0bar",
    ] {
        let r = exec_cap(
            &mut body,
            "bad-r",
            "workspace.read",
            "alice",
            json!({ "path": bad_path }),
        );
        assert_eq!(
            r.receipt.as_ref().unwrap().outcome,
            ReceiptOutcome::Refused,
            "expected refusal for read {bad_path:?}"
        );

        let w = exec_cap(
            &mut body,
            "bad-w",
            "workspace.write",
            "alice",
            json!({ "path": bad_path, "text": "pwn" }),
        );
        assert_eq!(
            w.receipt.as_ref().unwrap().outcome,
            ReceiptOutcome::Refused,
            "expected refusal for write {bad_path:?}"
        );
    }

    // Symlink escape (file symlink and directory symlink and dangling symlink)
    let alice_dir = ws_root.join("alice");
    symlink(&outside_secret, alice_dir.join("leak.txt")).unwrap();
    symlink(&outside_dir, alice_dir.join("leak_dir")).unwrap();
    symlink(
        outside_dir.join("new_evil.txt"),
        alice_dir.join("dangling.txt"),
    )
    .unwrap();

    for sym_path in ["leak.txt", "leak_dir/secret.txt", "dangling.txt"] {
        let r = exec_cap(
            &mut body,
            "sym-r",
            "workspace.read",
            "alice",
            json!({ "path": sym_path }),
        );
        assert_eq!(
            r.receipt.as_ref().unwrap().outcome,
            ReceiptOutcome::Refused,
            "expected symlink refusal for read {sym_path}"
        );
        let w = exec_cap(
            &mut body,
            "sym-w",
            "workspace.write",
            "alice",
            json!({ "path": sym_path, "text": "overwrite" }),
        );
        assert_eq!(
            w.receipt.as_ref().unwrap().outcome,
            ReceiptOutcome::Refused,
            "expected symlink refusal for write {sym_path}"
        );
    }
    assert_eq!(fs::read_to_string(&outside_secret).unwrap(), "TOP_SECRET");
    assert!(!outside_dir.join("new_evil.txt").exists());
}

#[test]
fn binary_file_rejected_by_workspace_read() {
    let tmp = TempDir::new().unwrap();
    let ws_root = tmp.path().join("workspaces");
    let mut body = WorkspaceBody::default().with_workspace_root(&ws_root);

    let init = exec_cap(
        &mut body,
        "init",
        "workspace.write",
        "alice",
        json!({ "path": "keep.txt", "text": "hi" }),
    );
    assert_eq!(init.receipt.as_ref().unwrap().outcome, ReceiptOutcome::Done);

    fs::write(ws_root.join("alice").join("bin.dat"), b"ELF\x00\x01\x02").unwrap();
    let r = exec_cap(
        &mut body,
        "bin-r",
        "workspace.read",
        "alice",
        json!({ "path": "bin.dat" }),
    );
    let rcpt = r.receipt.as_ref().unwrap();
    assert_eq!(rcpt.outcome, ReceiptOutcome::Failed);
    assert_eq!(rcpt.detail.as_deref(), Some("file is not UTF-8 text"));
}

#[test]
fn per_actor_isolation_prevents_cross_actor_access() {
    let tmp = TempDir::new().unwrap();
    let mut body = WorkspaceBody::default().with_workspace_root(tmp.path());

    let w_a = exec_cap(
        &mut body,
        "wa",
        "workspace.write",
        "tg:user:100",
        json!({ "path": "diary.txt", "text": "alice private secret" }),
    );
    assert_eq!(w_a.receipt.as_ref().unwrap().outcome, ReceiptOutcome::Done);

    // Actor B cannot read Actor A's file
    let r_b = exec_cap(
        &mut body,
        "rb",
        "workspace.read",
        "tg:user:200",
        json!({ "path": "diary.txt" }),
    );
    assert_eq!(
        r_b.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Failed
    );

    // Actor B glob/grep sees nothing
    let g_b = exec_cap(
        &mut body,
        "gb",
        "workspace.glob",
        "tg:user:200",
        json!({ "pattern": "**/*" }),
    );
    assert_eq!(parse_detail(&g_b)["matches"], json!([]));

    // Attempted actor spoofing with traversal chars in _who is sanitized safely
    let w_spoof = exec_cap(
        &mut body,
        "ws",
        "workspace.write",
        "bob",
        json!({ "_who": "../tg_user_100", "path": "diary.txt", "text": "hijacked" }),
    );
    assert_eq!(
        w_spoof.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );

    // Actor A's file remains intact
    let r_a = exec_cap(
        &mut body,
        "ra",
        "workspace.read",
        "tg:user:100",
        json!({ "path": "diary.txt" }),
    );
    assert_eq!(parse_detail(&r_a)["text"], "alice private secret");
}

#[test]
fn rbac_role_quotas_and_max_file_bytes_enforced() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = WorkspaceConfig {
        max_file_bytes: 50,
        default_quota_bytes: 60,
        ..Default::default()
    };
    cfg.role_quotas.insert("guest".to_owned(), 0);
    cfg.role_quotas.insert("member".to_owned(), 100);

    let mut body = WorkspaceBody::with_config(cfg)
        .with_workspace_root(tmp.path())
        .with_rbac_enabled(true);

    // Guest has quota 0 -> blocked
    let guest_w = exec_cap(
        &mut body,
        "q1",
        "workspace.write",
        "guest_user",
        json!({ "_role": "guest", "path": "a.txt", "text": "hello" }),
    );
    assert_eq!(
        guest_w.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Refused
    );
    assert_eq!(
        guest_w.receipt.as_ref().unwrap().reason_code.as_deref(),
        Some("ERR_QUOTA_EXCEEDED")
    );

    // Member succeeds within 100-byte quota and <= 50-byte max_file_bytes
    let mem_w1 = exec_cap(
        &mut body,
        "q2",
        "workspace.write",
        "member_user",
        json!({ "_role": "member", "path": "a.txt", "text": "1234567890" }),
    );
    assert_eq!(
        mem_w1.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );

    // Exceeding max_file_bytes refused
    let too_big = "x".repeat(51);
    let mem_big = exec_cap(
        &mut body,
        "q3",
        "workspace.write",
        "member_user",
        json!({ "_role": "member", "path": "big.txt", "text": too_big }),
    );
    assert_eq!(
        mem_big.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Refused
    );
    assert_eq!(
        mem_big.receipt.as_ref().unwrap().reason_code.as_deref(),
        Some("ERR_FILE_TOO_LARGE")
    );

    // Exceeding cumulative quota refused (10 + 50 + 50 = 110 > 100)
    let chunk = "a".repeat(50);
    let mem_w2 = exec_cap(
        &mut body,
        "q4",
        "workspace.write",
        "member_user",
        json!({ "_role": "member", "path": "b.txt", "text": chunk }),
    );
    assert_eq!(
        mem_w2.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );

    let mem_w3 = exec_cap(
        &mut body,
        "q5",
        "workspace.write",
        "member_user",
        json!({ "_role": "member", "path": "c.txt", "text": chunk }),
    );
    assert_eq!(
        mem_w3.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Refused
    );
    assert_eq!(
        mem_w3.receipt.as_ref().unwrap().reason_code.as_deref(),
        Some("ERR_QUOTA_EXCEEDED")
    );
}

#[test]
fn workspace_run_executes_in_sandbox_caps_output_and_kills_on_timeout() {
    let tmp = TempDir::new().unwrap();
    let cfg = WorkspaceConfig {
        timeout_secs: 2,
        max_output_bytes: 64,
        ..Default::default()
    };

    let mut body = WorkspaceBody::with_config(cfg).with_workspace_root(tmp.path());

    // Create sub/hello.txt
    exec_cap(
        &mut body,
        "prep",
        "workspace.write",
        "runner",
        json!({ "path": "sub/hello.txt", "text": "world" }),
    );

    // Run inside cwd="sub" with minimal safe env
    let r1 = exec_cap(
        &mut body,
        "run1",
        "workspace.run",
        "runner",
        json!({ "command": "cat hello.txt && printf '|%s' \"$HOME\"", "cwd": "sub" }),
    );
    assert_eq!(r1.receipt.as_ref().unwrap().outcome, ReceiptOutcome::Done);
    let d1 = parse_detail(&r1);
    assert_eq!(d1["exit_code"], 0);
    assert_eq!(d1["timed_out"], false);
    let stdout = d1["stdout"].as_str().unwrap();
    assert!(stdout.starts_with("world|"));
    assert!(stdout.ends_with("runner"));

    // Output capping
    let r_cap = exec_cap(
        &mut body,
        "run-cap",
        "workspace.run",
        "runner",
        json!({ "command": "printf '%0200d' 0" }),
    );
    let d_cap = parse_detail(&r_cap);
    assert_eq!(d_cap["stdout"].as_str().unwrap().len(), 64);

    // Timeout kills process
    let r_to = exec_cap(
        &mut body,
        "run-to",
        "workspace.run",
        "runner",
        json!({ "command": "echo before_sleep; sleep 10", "timeout": 1 }),
    );
    assert_eq!(r_to.receipt.as_ref().unwrap().outcome, ReceiptOutcome::Done);
    let d_to = parse_detail(&r_to);
    assert_eq!(d_to["timed_out"], true);
}

#[test]
fn subprocess_config_auto_init_reload_and_state_dir_precedence() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("cfg").join("workspace.toml");
    let plugin_state = tmp.path().join("plugin_state");
    let body_state = tmp.path().join("body_state");

    let bin = env!("CARGO_BIN_EXE_plugin-workspace");

    // 1. First spawn auto-initializes workspace.toml and uses MONOHARNESS_PLUGIN_STATE_DIR
    let discover_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "body/discover",
        "params": {
            "headers": { "protocol_version": { "major": 1, "minor": 0 }, "idempotency_key": "k1" }
        }
    });
    let write_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "action/execute",
        "params": {
            "headers": { "protocol_version": { "major": 1, "minor": 0 }, "idempotency_key": "k2" },
            "action_id": "act-1",
            "capability_id": "workspace.write",
            "places": ["cap:workspace"],
            "audience": ["per_alice"],
            "payload": serde_json::to_vec(&json!({ "path": "note.txt", "text": "persisted" })).unwrap()
        }
    });

    let mut child = Command::new(bin)
        .env("MONOHARNESS_PLUGIN_CONFIG", &cfg_path)
        .env("MONOHARNESS_PLUGIN_STATE_DIR", &plugin_state)
        .env("MONOHARNESS_BODY_STATE_DIR", &body_state)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "{discover_req}").unwrap();
        writeln!(stdin, "{write_req}").unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert!(
        cfg_path.exists(),
        "workspace.toml should be auto-initialized"
    );
    assert!(
        plugin_state
            .join("workspaces")
            .join("per_alice")
            .join("note.txt")
            .exists(),
        "MONOHARNESS_PLUGIN_STATE_DIR must take precedence over MONOHARNESS_BODY_STATE_DIR"
    );
    assert!(!body_state.exists());

    // 2. Modify workspace.toml to disable workspace.run and verify reload on next spawn
    let toml_text = fs::read_to_string(&cfg_path).unwrap();
    fs::write(
        &cfg_path,
        toml_text.replace("run_enabled = true", "run_enabled = false"),
    )
    .unwrap();

    let run_req = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "action/execute",
        "params": {
            "headers": { "protocol_version": { "major": 1, "minor": 0 }, "idempotency_key": "k3" },
            "action_id": "act-2",
            "capability_id": "workspace.run",
            "places": ["cap:workspace"],
            "audience": ["per_alice"],
            "payload": serde_json::to_vec(&json!({ "command": "echo hi" })).unwrap()
        }
    });

    let mut child2 = Command::new(bin)
        .env("MONOHARNESS_PLUGIN_CONFIG", &cfg_path)
        .env("MONOHARNESS_PLUGIN_STATE_DIR", &plugin_state)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    {
        let mut stdin = child2.stdin.take().unwrap();
        writeln!(stdin, "{run_req}").unwrap();
    }
    let reader = BufReader::new(child2.stdout.take().unwrap());
    let lines: Vec<String> = reader.lines().map(Result::unwrap).collect();
    let status2 = child2.wait().unwrap();
    assert!(status2.success());
    assert_eq!(lines.len(), 1);
    let resp: Value = serde_json::from_str(&lines[0]).unwrap();
    assert_eq!(resp["result"]["receipt"]["outcome"], "refused");
    assert_eq!(resp["result"]["receipt"]["reason_code"], "ERR_RUN_DISABLED");
}

#[test]
fn persistent_runtime_handles_idempotency_and_held_approval() {
    let tmp = TempDir::new().unwrap();
    let mut runtime = PersistentBodyRuntime::new(Some(tmp.path().join("state")));
    let mut body = WorkspaceBody::default().with_workspace_root(tmp.path().join("ws"));

    let req_line = json!({
        "jsonrpc": "2.0",
        "id": 10,
        "method": "action/execute",
        "params": {
            "headers": { "protocol_version": { "major": 1, "minor": 0 }, "idempotency_key": "held-key" },
            "action_id": "act-held",
            "capability_id": "workspace.run",
            "places": ["cap:workspace"],
            "audience": ["per_owner"],
            "payload": b"hold".to_vec(),
            "h_act": "blake3:test"
        }
    })
    .to_string();

    let resp_str = runtime.dispatch_line(&req_line, &mut body).unwrap();
    let resp: Value = serde_json::from_str(&resp_str).unwrap();
    assert_eq!(resp["result"]["receipt"]["outcome"], "held");

    let approve_line = json!({
        "jsonrpc": "2.0",
        "id": 11,
        "method": "approval/resolve",
        "params": {
            "headers": { "protocol_version": { "major": 1, "minor": 0 }, "idempotency_key": "app-1" },
            "action_id": "act-held",
            "h_act": "blake3:test",
            "state_epoch": 1,
            "approved": true,
            "resolver": "per_owner",
            "resolved_at_ms": 1234
        }
    })
    .to_string();
    let app_str = runtime.dispatch_line(&approve_line, &mut body).unwrap();
    let app_resp: Value = serde_json::from_str(&app_str).unwrap();
    assert_eq!(app_resp["result"]["applied"], true);

    // Duplicate approval must return applied: false
    let app_dup = json!({
        "jsonrpc": "2.0",
        "id": 12,
        "method": "approval/resolve",
        "params": {
            "headers": { "protocol_version": { "major": 1, "minor": 0 }, "idempotency_key": "app-2" },
            "action_id": "act-held",
            "h_act": "blake3:test",
            "state_epoch": 1,
            "approved": true,
            "resolver": "per_owner",
            "resolved_at_ms": 1235
        }
    })
    .to_string();
    // Duplicate approval must be rejected with -32003 ERR_INVALID_RECEIPT_TRANSITION
    let dup_str = runtime.dispatch_line(&app_dup, &mut body).unwrap();
    let dup_resp: Value = serde_json::from_str(&dup_str).unwrap();
    assert_eq!(dup_resp["error"]["code"], -32003);
}

#[test]
fn artifact_write_get_list_and_version_roundtrip() {
    let tmp = TempDir::new().unwrap();
    let ws_root = tmp.path().join("workspaces");
    let mut body = WorkspaceBody::default().with_workspace_root(&ws_root);
    body.set_now_ms(1_700_000_000_100);

    // Initially empty list (before .artifacts directory even exists)
    let empty_list = exec_cap(&mut body, "art-list-0", "artifact.list", "alice", json!({}));
    assert_eq!(
        empty_list.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );
    assert_eq!(parse_detail(&empty_list)["artifacts"], json!([]));
    assert_eq!(parse_detail(&empty_list)["count"], json!(0));

    // Create artifact without id -> auto-generates art_<hex>
    let created = exec_cap(
        &mut body,
        "art-w1",
        "artifact.write",
        "alice",
        json!({
            "title": "Design Spec",
            "kind": "markdown",
            "content": "# V1",
            "mime_type": "text/markdown",
            "soul_id": "soul_main",
            "session_place": "web:chat:1"
        }),
    );
    assert_eq!(
        created.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );
    let art1 = parse_detail(&created);
    let aid = art1["id"].as_str().expect("id expected").to_owned();
    assert!(aid.starts_with("art_"), "unexpected id: {aid}");
    assert_eq!(art1["title"], "Design Spec");
    assert_eq!(art1["kind"], "markdown");
    assert_eq!(art1["content"], "# V1");
    assert_eq!(art1["mime_type"], "text/markdown");
    assert_eq!(art1["soul_id"], "soul_main");
    assert_eq!(art1["place"], "web:chat:1");
    assert_eq!(art1["created_at_ms"], 1_700_000_000_100u64);
    assert_eq!(art1["updated_at_ms"], 1_700_000_000_100u64);
    assert_eq!(art1["current_version"], 1);
    assert_eq!(art1["versions"].as_array().unwrap().len(), 1);
    assert_eq!(art1["versions"][0]["version"], 1);
    assert_eq!(art1["versions"][0]["content"], "# V1");
    assert!(
        ws_root
            .join("alice")
            .join(".artifacts")
            .join(format!("{aid}.json"))
            .exists(),
        "artifact must be persisted under .artifacts/<id>.json"
    );

    // Append v2 via artifact.version
    body.set_now_ms(1_700_000_000_200);
    let v2 = exec_cap(
        &mut body,
        "art-v2",
        "artifact.version",
        "alice",
        json!({ "id": aid, "content": "# V2", "mime_type": "text/plain" }),
    );
    assert_eq!(v2.receipt.as_ref().unwrap().outcome, ReceiptOutcome::Done);
    let art_v2 = parse_detail(&v2);
    assert_eq!(art_v2["current_version"], 2);
    assert_eq!(art_v2["content"], "# V2");
    assert_eq!(art_v2["mime_type"], "text/plain");
    assert_eq!(art_v2["created_at_ms"], 1_700_000_000_100u64);
    assert_eq!(art_v2["updated_at_ms"], 1_700_000_000_200u64);
    let versions = art_v2["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0]["version"], 1);
    assert_eq!(versions[1]["version"], 2);
    assert_eq!(versions[1]["content"], "# V2");

    // Create explicit-id artifact and revise it via artifact.write -> appends v2
    body.set_now_ms(1_700_000_000_300);
    let named_v1 = exec_cap(
        &mut body,
        "art-named-1",
        "artifact.write",
        "alice",
        json!({
            "id": "demo-page.v1",
            "title": "Demo Page",
            "type": "html",
            "content": "<h1>1</h1>",
            "soul_id": "soul_other",
            "place": "web:chat:2"
        }),
    );
    assert_eq!(
        named_v1.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );
    assert_eq!(parse_detail(&named_v1)["current_version"], 1);

    body.set_now_ms(1_700_000_000_400);
    let named_v2 = exec_cap(
        &mut body,
        "art-named-2",
        "artifact.write",
        "alice",
        json!({ "id": "demo-page.v1", "content": "<h1>2</h1>" }),
    );
    assert_eq!(
        named_v2.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );
    let named_v2_json = parse_detail(&named_v2);
    assert_eq!(named_v2_json["current_version"], 2);
    assert_eq!(named_v2_json["title"], "Demo Page");
    assert_eq!(named_v2_json["kind"], "html");
    assert_eq!(named_v2_json["versions"].as_array().unwrap().len(), 2);

    // Get returns persisted artifact with full history
    let got = exec_cap(
        &mut body,
        "art-get",
        "artifact.get",
        "alice",
        json!({ "id": aid }),
    );
    assert_eq!(got.receipt.as_ref().unwrap().outcome, ReceiptOutcome::Done);
    assert_eq!(parse_detail(&got)["current_version"], 2);

    // Stray dotfile / non-json inside .artifacts are ignored by list
    let arts_dir = ws_root.join("alice").join(".artifacts");
    fs::write(arts_dir.join(".tmp_partial.tmp"), "ignore").unwrap();
    fs::write(arts_dir.join("notes.txt"), "ignore").unwrap();

    // List all, sorted newest updated_at_ms first, and filtered by soul_id / place
    let all_list = exec_cap(
        &mut body,
        "art-list-all",
        "artifact.list",
        "alice",
        json!({}),
    );
    let all_json = parse_detail(&all_list);
    assert_eq!(all_json["count"], 2);
    assert_eq!(all_json["artifacts"][0]["id"], "demo-page.v1");
    assert_eq!(all_json["artifacts"][1]["id"], aid);

    let filtered = exec_cap(
        &mut body,
        "art-list-soul",
        "artifact.list",
        "alice",
        json!({ "soul_id": "soul_main" }),
    );
    let filtered_json = parse_detail(&filtered);
    assert_eq!(filtered_json["count"], 1);
    assert_eq!(filtered_json["artifacts"][0]["id"], aid);

    // Legacy version == 0 file gets normalized on load
    fs::write(
        arts_dir.join("legacy.json"),
        json!({
            "id": "legacy",
            "title": "Legacy",
            "content": "b",
            "created_at_ms": 10,
            "updated_at_ms": 20,
            "versions": [
                { "version": 0, "content": "a", "created_at_ms": 10 },
                { "version": 0, "content": "b", "created_at_ms": 20 }
            ]
        })
        .to_string(),
    )
    .unwrap();
    let leg_get = exec_cap(
        &mut body,
        "art-leg-get",
        "artifact.get",
        "alice",
        json!({ "id": "legacy" }),
    );
    let leg_json = parse_detail(&leg_get);
    assert_eq!(leg_json["current_version"], 2);
    assert_eq!(leg_json["versions"][0]["version"], 1);
    assert_eq!(leg_json["versions"][1]["version"], 2);

    // Missing artifact returns ERR_NOT_FOUND
    let missing_get = exec_cap(
        &mut body,
        "art-miss-get",
        "artifact.get",
        "alice",
        json!({ "id": "nope" }),
    );
    assert_eq!(
        missing_get.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Failed
    );
    assert_eq!(
        missing_get.receipt.as_ref().unwrap().reason_code.as_deref(),
        Some("ERR_NOT_FOUND")
    );

    let missing_ver = exec_cap(
        &mut body,
        "art-miss-ver",
        "artifact.version",
        "alice",
        json!({ "id": "nope", "content": "x" }),
    );
    assert_eq!(
        missing_ver.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Failed
    );
    assert_eq!(
        missing_ver.receipt.as_ref().unwrap().reason_code.as_deref(),
        Some("ERR_NOT_FOUND")
    );
}

#[test]
fn artifact_rejects_path_traversal_symlink_escape_and_cross_actor_access() {
    let tmp = TempDir::new().unwrap();
    let ws_root = tmp.path().join("workspaces");
    let outside_dir = tmp.path().join("outside");
    fs::create_dir_all(&outside_dir).unwrap();
    let outside_file = outside_dir.join("secret.json");
    fs::write(&outside_file, "{\"secret\":true}").unwrap();

    let mut body = WorkspaceBody::default().with_workspace_root(&ws_root);

    // Seed alice's workspace and artifact
    let init = exec_cap(
        &mut body,
        "art-iso-1",
        "artifact.write",
        "alice",
        json!({ "id": "alice-doc", "title": "Alice", "content": "private" }),
    );
    assert_eq!(init.receipt.as_ref().unwrap().outcome, ReceiptOutcome::Done);

    // Bob cannot see or fetch Alice's artifact
    let bob_list = exec_cap(&mut body, "art-iso-2", "artifact.list", "bob", json!({}));
    assert_eq!(parse_detail(&bob_list)["count"], 0);
    let bob_get = exec_cap(
        &mut body,
        "art-iso-3",
        "artifact.get",
        "bob",
        json!({ "id": "alice-doc" }),
    );
    assert_eq!(
        bob_get.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Failed
    );
    assert_eq!(
        bob_get.receipt.as_ref().unwrap().reason_code.as_deref(),
        Some("ERR_NOT_FOUND")
    );

    // Path traversal & escaping IDs are refused across write, get, and version
    for bad_id in [
        "../secret",
        "..\\secret",
        "/etc/passwd",
        "sub/dir",
        "sub\\dir",
        "..",
        ".",
        ".hidden",
        "foo..bar",
        "foo\0bar",
        "C:evil",
    ] {
        let w = exec_cap(
            &mut body,
            "art-bad-w",
            "artifact.write",
            "alice",
            json!({ "id": bad_id, "content": "pwn" }),
        );
        assert_eq!(
            w.receipt.as_ref().unwrap().outcome,
            ReceiptOutcome::Refused,
            "expected refusal on write for {bad_id:?}"
        );
        assert_eq!(
            w.receipt.as_ref().unwrap().reason_code.as_deref(),
            Some("ERR_PATH_OUTSIDE_SANDBOX"),
            "expected ERR_PATH_OUTSIDE_SANDBOX on write for {bad_id:?}"
        );

        let g = exec_cap(
            &mut body,
            "art-bad-g",
            "artifact.get",
            "alice",
            json!({ "id": bad_id }),
        );
        assert_eq!(
            g.receipt.as_ref().unwrap().outcome,
            ReceiptOutcome::Refused,
            "expected refusal on get for {bad_id:?}"
        );

        let v = exec_cap(
            &mut body,
            "art-bad-v",
            "artifact.version",
            "alice",
            json!({ "id": bad_id, "content": "pwn" }),
        );
        assert_eq!(
            v.receipt.as_ref().unwrap().outcome,
            ReceiptOutcome::Refused,
            "expected refusal on version for {bad_id:?}"
        );
    }

    // Invalid non-traversal chars rejected cleanly
    for invalid_id in ["", "bad id", "bad*id"] {
        let g = exec_cap(
            &mut body,
            "art-inv-g",
            "artifact.get",
            "alice",
            json!({ "id": invalid_id }),
        );
        assert_eq!(
            g.receipt.as_ref().unwrap().outcome,
            ReceiptOutcome::Failed,
            "expected Failed for {invalid_id:?}"
        );
        assert_eq!(
            g.receipt.as_ref().unwrap().reason_code.as_deref(),
            Some("ERR_INVALID_ARGS")
        );
    }

    // Symlink escape inside .artifacts/ refused
    let alice_arts = ws_root.join("alice").join(".artifacts");
    symlink(&outside_file, alice_arts.join("leak.json")).unwrap();
    symlink(
        outside_dir.join("new_evil.json"),
        alice_arts.join("dangling.json"),
    )
    .unwrap();
    for sym_id in ["leak", "dangling"] {
        let g = exec_cap(
            &mut body,
            "art-sym-g",
            "artifact.get",
            "alice",
            json!({ "id": sym_id }),
        );
        assert_eq!(
            g.receipt.as_ref().unwrap().outcome,
            ReceiptOutcome::Refused,
            "expected symlink refusal on get for {sym_id}"
        );
        let w = exec_cap(
            &mut body,
            "art-sym-w",
            "artifact.write",
            "alice",
            json!({ "id": sym_id, "content": "overwrite" }),
        );
        assert_eq!(
            w.receipt.as_ref().unwrap().outcome,
            ReceiptOutcome::Refused,
            "expected symlink refusal on write for {sym_id}"
        );
    }
    assert_eq!(
        fs::read_to_string(&outside_file).unwrap(),
        "{\"secret\":true}"
    );
    assert!(!outside_dir.join("new_evil.json").exists());

    // Symlinked .artifacts directory escaping sandbox refused on write & list
    let mallory_dir = ws_root.join("mallory");
    fs::create_dir_all(&mallory_dir).unwrap();
    symlink(&outside_dir, mallory_dir.join(".artifacts")).unwrap();
    let mal_w = exec_cap(
        &mut body,
        "art-mal-w",
        "artifact.write",
        "mallory",
        json!({ "id": "escape", "content": "evil" }),
    );
    assert_eq!(
        mal_w.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Refused
    );
    let mal_l = exec_cap(
        &mut body,
        "art-mal-l",
        "artifact.list",
        "mallory",
        json!({}),
    );
    assert_eq!(
        mal_l.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Refused
    );
    assert!(!outside_dir.join("escape.json").exists());
}

#[test]
fn artifact_enforces_workspace_disk_quota_and_max_file_bytes() {
    let tmp = TempDir::new().unwrap();
    let ws_root = tmp.path().join("workspaces");
    let mut cfg = WorkspaceConfig {
        max_file_bytes: 2_000,
        default_quota_bytes: 700,
        ..Default::default()
    };
    cfg.role_quotas.insert("guest".to_owned(), 0);
    cfg.role_quotas.insert("member".to_owned(), 700);

    let mut body = WorkspaceBody::with_config(cfg)
        .with_workspace_root(&ws_root)
        .with_rbac_enabled(true);
    body.set_now_ms(1_700_000_001_000);

    // Guest with 0 quota is refused
    let guest_w = exec_cap(
        &mut body,
        "art-q-guest",
        "artifact.write",
        "guest_user",
        json!({ "_role": "guest", "title": "Nope", "content": "hi" }),
    );
    assert_eq!(
        guest_w.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Refused
    );
    assert_eq!(
        guest_w.receipt.as_ref().unwrap().reason_code.as_deref(),
        Some("ERR_QUOTA_EXCEEDED")
    );

    // Member writes a small workspace file (250 bytes) + small artifact (~320 bytes) -> within 700
    let ws_file = exec_cap(
        &mut body,
        "art-q-ws",
        "workspace.write",
        "member_user",
        json!({ "_role": "member", "path": "notes.txt", "text": "x".repeat(250) }),
    );
    assert_eq!(
        ws_file.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );

    let art_ok = exec_cap(
        &mut body,
        "art-q-1",
        "artifact.write",
        "member_user",
        json!({ "_role": "member", "id": "bounded", "title": "Ok", "content": "v1" }),
    );
    assert_eq!(
        art_ok.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );

    // Appending a large version pushes total workspace usage past 700 -> refused, original intact
    let art_over_quota = exec_cap(
        &mut body,
        "art-q-2",
        "artifact.version",
        "member_user",
        json!({ "_role": "member", "id": "bounded", "content": "z".repeat(400) }),
    );
    assert_eq!(
        art_over_quota.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Refused
    );
    assert_eq!(
        art_over_quota
            .receipt
            .as_ref()
            .unwrap()
            .reason_code
            .as_deref(),
        Some("ERR_QUOTA_EXCEEDED")
    );

    // Original artifact must still be intact at v1
    let still_v1 = exec_cap(
        &mut body,
        "art-q-get",
        "artifact.get",
        "member_user",
        json!({ "id": "bounded" }),
    );
    let still_json = parse_detail(&still_v1);
    assert_eq!(still_json["current_version"], 1);
    assert_eq!(still_json["content"], "v1");

    // Exceeding max_file_bytes on artifact.write is refused with ERR_FILE_TOO_LARGE
    let too_large = exec_cap(
        &mut body,
        "art-q-big",
        "artifact.write",
        "member_user",
        json!({ "_role": "member", "title": "Huge", "content": "b".repeat(2_500) }),
    );
    assert_eq!(
        too_large.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Refused
    );
    assert_eq!(
        too_large.receipt.as_ref().unwrap().reason_code.as_deref(),
        Some("ERR_FILE_TOO_LARGE")
    );
}

struct MockBlobResolver {
    bytes: Vec<u8>,
}

impl plugin_workspace::PdfBlobResolver for MockBlobResolver {
    fn fetch_blob(&self, blob_ref: &str) -> Result<Vec<u8>, String> {
        if blob_ref == "att:soul:slide123" {
            Ok(self.bytes.clone())
        } else {
            Err(format!("unknown blob {blob_ref}"))
        }
    }
}

#[test]
fn workspace_stage_blob_and_artifact_lifecycle_via_body() {
    let tmp = TempDir::new().unwrap();
    let cfg = WorkspaceConfig {
        default_quota_bytes: 1024 * 1024,
        ..WorkspaceConfig::default()
    };
    let mut body = WorkspaceBody::with_config(cfg)
        .with_workspace_root(tmp.path())
        .with_blob_resolver(std::sync::Arc::new(MockBlobResolver {
            bytes: b"PK\x03\x04dummy-pptx-bytes".to_vec(),
        }));

    let staged = exec_cap(
        &mut body,
        "stage-1",
        "workspace.stage_blob",
        "alice",
        json!({
            "blob_ref": "att:soul:slide123",
            "filename": "../evil/Deck (1).pptx"
        }),
    );
    assert_eq!(
        staged.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );
    let staged_json = parse_detail(&staged);
    assert_eq!(staged_json["path"], ".uploads/Deck__1_.pptx");
    assert_eq!(staged_json["byte_len"], 20);
    assert!(tmp.path().join("alice/.uploads/Deck__1_.pptx").is_file());

    // Artifact write -> pin -> rename -> delete via Waist-2 body
    let w = exec_cap(
        &mut body,
        "art-w1",
        "artifact.write",
        "alice",
        json!({ "title": "Draft Note", "content": "Hello", "origin": "auto" }),
    );
    let id = parse_detail(&w)["id"].as_str().unwrap().to_owned();

    let p = exec_cap(
        &mut body,
        "art-p1",
        "artifact.pin",
        "alice",
        json!({ "id": id, "pinned": true }),
    );
    assert_eq!(parse_detail(&p)["pinned"], true);

    let r = exec_cap(
        &mut body,
        "art-r1",
        "artifact.rename",
        "alice",
        json!({ "id": id, "title": "Final Note" }),
    );
    assert_eq!(parse_detail(&r)["title"], "Final Note");

    let d = exec_cap(
        &mut body,
        "art-d1",
        "artifact.delete",
        "alice",
        json!({ "id": id }),
    );
    assert_eq!(parse_detail(&d)["ok"], true);
}

#[test]
fn file_manager_list_mkdir_rename_delete_and_security_checks() {
    let tmp = TempDir::new().unwrap();
    let ws_root = tmp.path().join("workspaces");
    let outside_dir = tmp.path().join("outside");
    fs::create_dir_all(&outside_dir).unwrap();
    let outside_file = outside_dir.join("secret.txt");
    fs::write(&outside_file, "top-secret").unwrap();

    let mut body = WorkspaceBody::default().with_workspace_root(&ws_root);

    // 1. mkdir creates nested directory safely
    let mk = exec_cap(
        &mut body,
        "fm-mk-1",
        "workspace.mkdir",
        "alice",
        json!({ "path": "projects/web/assets" }),
    );
    assert_eq!(mk.receipt.as_ref().unwrap().outcome, ReceiptOutcome::Done);
    let mk_json = parse_detail(&mk);
    assert_eq!(mk_json["ok"], true);
    assert_eq!(mk_json["path"], "projects/web/assets");
    assert_eq!(mk_json["created"], true);

    // Idempotent mkdir returns created: false
    let mk2 = exec_cap(
        &mut body,
        "fm-mk-2",
        "workspace.mkdir",
        "alice",
        json!({ "path": "projects/web/assets" }),
    );
    assert_eq!(parse_detail(&mk2)["created"], false);

    // Write files and an internal artifact so we verify .artifacts/ exclusion
    let _ = exec_cap(
        &mut body,
        "fm-w1",
        "workspace.write",
        "alice",
        json!({ "path": "projects/web/index.html", "text": "<h1>Hi</h1>" }),
    );
    let _ = exec_cap(
        &mut body,
        "fm-w2",
        "workspace.write",
        "alice",
        json!({ "path": "notes.md", "text": "# Note" }),
    );
    let _ = exec_cap(
        &mut body,
        "fm-art",
        "artifact.write",
        "alice",
        json!({ "id": "note1", "title": "Note", "content": "hello" }),
    );

    // 2. list_dir at root excludes .artifacts/ by default, sorts dirs before files
    let ls_root = exec_cap(
        &mut body,
        "fm-ls-root",
        "workspace.list_dir",
        "alice",
        json!({}),
    );
    assert_eq!(
        ls_root.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );
    let ls_json = parse_detail(&ls_root);
    assert_eq!(ls_json["path"], "");
    assert_eq!(ls_json["count"], 2);
    let entries = ls_json["entries"].as_array().unwrap();
    assert_eq!(entries[0]["name"], "projects");
    assert_eq!(entries[0]["kind"], "dir");
    assert_eq!(entries[0]["mime"], Value::Null);
    assert_eq!(entries[1]["name"], "notes.md");
    assert_eq!(entries[1]["kind"], "file");
    assert_eq!(entries[1]["mime"], "text/markdown");
    assert_eq!(entries[1]["size_bytes"], 6);
    assert!(entries[1]["modified_ms"].as_u64().unwrap() > 0);

    // list_dir with include_artifacts: true or explicit path: ".artifacts" shows .artifacts/
    let ls_inc = exec_cap(
        &mut body,
        "fm-ls-inc",
        "workspace.list_dir",
        "alice",
        json!({ "include_artifacts": true }),
    );
    assert!(
        parse_detail(&ls_inc)["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["name"] == ".artifacts")
    );
    let ls_arts = exec_cap(
        &mut body,
        "fm-ls-arts",
        "workspace.list_dir",
        "alice",
        json!({ "path": ".artifacts" }),
    );
    assert_eq!(parse_detail(&ls_arts)["count"], 1);
    assert_eq!(parse_detail(&ls_arts)["entries"][0]["name"], "note1.json");

    // 3. rename / move file and directory
    let mv_file = exec_cap(
        &mut body,
        "fm-mv-1",
        "workspace.rename",
        "alice",
        json!({ "from": "notes.md", "to": "projects/notes-renamed.md" }),
    );
    assert_eq!(
        mv_file.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );
    assert_eq!(parse_detail(&mv_file)["to"], "projects/notes-renamed.md");
    assert!(!ws_root.join("alice/notes.md").exists());
    assert!(ws_root.join("alice/projects/notes-renamed.md").is_file());

    // Collision refused unless overwrite: true
    let _ = exec_cap(
        &mut body,
        "fm-w3",
        "workspace.write",
        "alice",
        json!({ "path": "a.txt", "text": "aaa" }),
    );
    let _ = exec_cap(
        &mut body,
        "fm-w4",
        "workspace.write",
        "alice",
        json!({ "path": "b.txt", "text": "bbb" }),
    );
    let mv_collide = exec_cap(
        &mut body,
        "fm-mv-col",
        "workspace.rename",
        "alice",
        json!({ "from": "a.txt", "to": "b.txt" }),
    );
    assert_eq!(
        mv_collide.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Failed
    );
    assert_eq!(
        mv_collide.receipt.as_ref().unwrap().reason_code.as_deref(),
        Some("ERR_ALREADY_EXISTS")
    );

    let mv_over = exec_cap(
        &mut body,
        "fm-mv-over",
        "workspace.rename",
        "alice",
        json!({ "from": "a.txt", "to": "b.txt", "overwrite": true }),
    );
    assert_eq!(
        mv_over.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );
    assert_eq!(
        fs::read_to_string(ws_root.join("alice/b.txt")).unwrap(),
        "aaa"
    );

    // Cannot move directory into itself
    let mv_self = exec_cap(
        &mut body,
        "fm-mv-self",
        "workspace.rename",
        "alice",
        json!({ "from": "projects", "to": "projects/sub" }),
    );
    assert_eq!(
        mv_self.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Failed
    );

    // 4. delete file, empty dir, and non-empty dir
    let del_file = exec_cap(
        &mut body,
        "fm-del-file",
        "workspace.delete",
        "alice",
        json!({ "path": "b.txt" }),
    );
    assert_eq!(
        del_file.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );
    assert!(!ws_root.join("alice/b.txt").exists());

    // Empty dir deletes without recursive: true
    let del_empty = exec_cap(
        &mut body,
        "fm-del-empty",
        "workspace.delete",
        "alice",
        json!({ "path": "projects/web/assets" }),
    );
    assert_eq!(
        del_empty.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );

    // Non-empty dir fails when recursive is omitted/false
    let del_nonempty_fail = exec_cap(
        &mut body,
        "fm-del-ne-fail",
        "workspace.delete",
        "alice",
        json!({ "path": "projects" }),
    );
    assert_eq!(
        del_nonempty_fail.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Failed
    );
    assert_eq!(
        del_nonempty_fail
            .receipt
            .as_ref()
            .unwrap()
            .reason_code
            .as_deref(),
        Some("ERR_DIR_NOT_EMPTY")
    );

    // Non-empty dir succeeds with recursive: true
    let del_rec = exec_cap(
        &mut body,
        "fm-del-rec",
        "workspace.delete",
        "alice",
        json!({ "path": "projects", "recursive": true }),
    );
    assert_eq!(
        del_rec.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );
    assert!(!ws_root.join("alice/projects").exists());

    // 5. Path traversal and symlink escape rejections across all File Manager ops
    symlink(&outside_file, ws_root.join("alice/escape_link.txt")).unwrap();
    symlink(&outside_dir, ws_root.join("alice/escape_dir")).unwrap();

    for bad in ["../outside/secret.txt", "/etc/passwd", "escape_dir"] {
        let ls_bad = exec_cap(
            &mut body,
            "fm-bad-ls",
            "workspace.list_dir",
            "alice",
            json!({ "path": bad }),
        );
        assert_eq!(
            ls_bad.receipt.as_ref().unwrap().outcome,
            ReceiptOutcome::Refused,
            "list_dir should refuse {bad}"
        );

        let mk_bad = exec_cap(
            &mut body,
            "fm-bad-mk",
            "workspace.mkdir",
            "alice",
            json!({ "path": bad }),
        );
        assert_eq!(
            mk_bad.receipt.as_ref().unwrap().outcome,
            ReceiptOutcome::Refused,
            "mkdir should refuse {bad}"
        );

        let del_bad = exec_cap(
            &mut body,
            "fm-bad-del",
            "workspace.delete",
            "alice",
            json!({ "path": bad, "recursive": true }),
        );
        assert_eq!(
            del_bad.receipt.as_ref().unwrap().outcome,
            ReceiptOutcome::Refused,
            "delete should refuse {bad}"
        );
    }

    let rn_bad = exec_cap(
        &mut body,
        "fm-bad-rn",
        "workspace.rename",
        "alice",
        json!({ "from": "escape_link.txt", "to": "../outside/pwn.txt" }),
    );
    assert_eq!(
        rn_bad.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Refused
    );
    // Deleting or renaming workspace root "." is refused
    let del_root = exec_cap(
        &mut body,
        "fm-del-root",
        "workspace.delete",
        "alice",
        json!({ "path": ".", "recursive": true }),
    );
    assert_eq!(
        del_root.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Refused
    );
    assert!(outside_file.exists());
}

#[test]
fn binary_read_and_write_roundtrip_and_limits() {
    let tmp = TempDir::new().unwrap();
    let cfg = WorkspaceConfig {
        max_file_bytes: 128,
        default_quota_bytes: 256,
        ..WorkspaceConfig::default()
    };
    let mut body = WorkspaceBody::with_config(cfg).with_workspace_root(tmp.path());

    let png_bytes: Vec<u8> = vec![
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x01, 0xff,
    ];
    let encoded = BASE64_STANDARD.encode(&png_bytes);

    let wb = exec_cap(
        &mut body,
        "bin-w1",
        "workspace.write_binary",
        "alice",
        json!({ "path": "images/sprite.png", "content_base64": encoded }),
    );
    assert_eq!(wb.receipt.as_ref().unwrap().outcome, ReceiptOutcome::Done);
    let wb_json = parse_detail(&wb);
    assert_eq!(wb_json["path"], "images/sprite.png");
    assert_eq!(wb_json["bytes_written"], png_bytes.len());
    assert_eq!(wb_json["mime"], "image/png");

    let rb = exec_cap(
        &mut body,
        "bin-r1",
        "workspace.read_binary",
        "alice",
        json!({ "path": "images/sprite.png" }),
    );
    assert_eq!(rb.receipt.as_ref().unwrap().outcome, ReceiptOutcome::Done);
    let rb_json = parse_detail(&rb);
    assert_eq!(rb_json["size_bytes"], png_bytes.len());
    assert_eq!(rb_json["mime"], "image/png");
    assert_eq!(rb_json["encoding"], "base64");
    let decoded = BASE64_STANDARD
        .decode(rb_json["content_base64"].as_str().unwrap())
        .unwrap();
    assert_eq!(decoded, png_bytes);

    // Invalid base64 fails cleanly
    let bad_b64 = exec_cap(
        &mut body,
        "bin-bad-b64",
        "workspace.write_binary",
        "alice",
        json!({ "path": "bad.bin", "content_base64": "not!valid!base64!!!" }),
    );
    assert_eq!(
        bad_b64.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Failed
    );
    assert_eq!(
        bad_b64.receipt.as_ref().unwrap().reason_code.as_deref(),
        Some("ERR_INVALID_BASE64")
    );

    // Exceeding max_file_bytes is refused
    let too_big_b64 = BASE64_STANDARD.encode(vec![0xab; 129]);
    let big_res = exec_cap(
        &mut body,
        "bin-big",
        "workspace.write_binary",
        "alice",
        json!({ "path": "huge.zip", "content_base64": too_big_b64 }),
    );
    assert_eq!(
        big_res.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Refused
    );
    assert_eq!(
        big_res.receipt.as_ref().unwrap().reason_code.as_deref(),
        Some("ERR_FILE_TOO_LARGE")
    );

    // Path traversal refused
    let trav = exec_cap(
        &mut body,
        "bin-trav",
        "workspace.read_binary",
        "alice",
        json!({ "path": "../../etc/passwd" }),
    );
    assert_eq!(
        trav.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Refused
    );
}

#[test]
fn project_bundle_artifacts_inline_workspace_dir_and_preview_info() {
    let tmp = TempDir::new().unwrap();
    let ws_root = tmp.path().join("workspaces");
    let mut body = WorkspaceBody::default().with_workspace_root(&ws_root);
    body.set_now_ms(1_700_000_100_000);

    // 1. Inline multi-file project bundle
    let created = exec_cap(
        &mut body,
        "pb-1",
        "artifact.write",
        "alice",
        json!({
            "id": "web-game",
            "bundle_kind": "project",
            "files": [
                { "path": "index.html", "content": "<html><title>Space Dodger</title><body><script src=\"main.js\"></script></body></html>" },
                { "path": "styles.css", "content": "body { margin: 0; }" },
                { "path": "main.js", "content": "console.log('v1');" }
            ]
        }),
    );
    assert_eq!(
        created.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );
    let pb_json = parse_detail(&created);
    assert_eq!(pb_json["bundle_kind"], "project");
    assert_eq!(pb_json["entry_file"], "index.html");
    assert_eq!(pb_json["title"], "Space Dodger");
    assert_eq!(pb_json["kind"], "html");
    assert_eq!(pb_json["files"].as_array().unwrap().len(), 3);
    assert_eq!(pb_json["preview"]["previewable"], true);
    assert_eq!(pb_json["preview"]["preview_kind"], "html");
    assert_eq!(pb_json["preview"]["entry_file"], "index.html");
    assert_eq!(pb_json["preview"]["sandbox_mode"], "iframe");

    // 2. Version the project bundle with updated files
    body.set_now_ms(1_700_000_200_000);
    let v2 = exec_cap(
        &mut body,
        "pb-v2",
        "artifact.version",
        "alice",
        json!({
            "id": "web-game",
            "files": [
                { "path": "index.html", "content": "<html><title>Space Dodger 2</title></html>" },
                { "path": "main.js", "content": "console.log('v2');" }
            ]
        }),
    );
    assert_eq!(v2.receipt.as_ref().unwrap().outcome, ReceiptOutcome::Done);
    assert_eq!(parse_detail(&v2)["current_version"], 2);
    assert_eq!(parse_detail(&v2)["files"].as_array().unwrap().len(), 2);

    // 3. artifact.preview_info resolves latest and specific historical versions
    let prev_latest = exec_cap(
        &mut body,
        "pb-prev-2",
        "artifact.preview_info",
        "alice",
        json!({ "id": "web-game" }),
    );
    let prev2_json = parse_detail(&prev_latest);
    assert_eq!(prev2_json["version"], 2);
    assert_eq!(prev2_json["previewable"], true);
    assert_eq!(prev2_json["preview_kind"], "html");
    assert_eq!(
        prev2_json["entry_content"],
        "<html><title>Space Dodger 2</title></html>"
    );
    assert_eq!(prev2_json["assets"].as_array().unwrap().len(), 1);
    assert_eq!(prev2_json["sandbox"]["mode"], "iframe");

    let prev_v1 = exec_cap(
        &mut body,
        "pb-prev-1",
        "artifact.preview_info",
        "alice",
        json!({ "id": "web-game", "version": 1 }),
    );
    let prev1_json = parse_detail(&prev_v1);
    assert_eq!(prev1_json["version"], 1);
    assert_eq!(prev1_json["assets"].as_array().unwrap().len(), 2);

    // 4. workspace_dir-backed project bundle
    let _ = exec_cap(
        &mut body,
        "pb-ws-1",
        "workspace.write",
        "alice",
        json!({ "path": "apps/demo/index.html", "text": "<html><title>Demo App</title></html>" }),
    );
    let _ = exec_cap(
        &mut body,
        "pb-ws-2",
        "workspace.write_binary",
        "alice",
        json!({ "path": "apps/demo/icon.png", "content_base64": BASE64_STANDARD.encode(b"\x89PNG\r\n\x1a\n") }),
    );

    let ws_bundle = exec_cap(
        &mut body,
        "pb-ws-art",
        "artifact.write",
        "alice",
        json!({
            "id": "demo-app",
            "workspace_dir": "apps/demo"
        }),
    );
    assert_eq!(
        ws_bundle.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );
    let ws_art = parse_detail(&ws_bundle);
    assert_eq!(ws_art["bundle_kind"], "project");
    assert_eq!(ws_art["workspace_dir"], "apps/demo");
    assert_eq!(ws_art["entry_file"], "index.html");
    let bundled_files = ws_art["files"].as_array().unwrap();
    assert_eq!(bundled_files.len(), 2);
    let icon_entry = bundled_files
        .iter()
        .find(|f| f["path"] == "icon.png")
        .unwrap();
    assert_eq!(icon_entry["encoding"], "base64");
    assert_eq!(icon_entry["mime"], "image/png");

    // Edit workspace file and snapshot v2 without passing files or content
    let _ = exec_cap(
        &mut body,
        "pb-ws-edit",
        "workspace.write",
        "alice",
        json!({ "path": "apps/demo/app.js", "text": "export const ready = true;" }),
    );
    let ws_v2 = exec_cap(
        &mut body,
        "pb-ws-v2",
        "artifact.version",
        "alice",
        json!({ "id": "demo-app" }),
    );
    assert_eq!(
        ws_v2.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );
    assert_eq!(parse_detail(&ws_v2)["files"].as_array().unwrap().len(), 3);

    // 5. Path traversal in project bundle fields is refused
    let bad_file = exec_cap(
        &mut body,
        "pb-bad-file",
        "artifact.write",
        "alice",
        json!({
            "bundle_kind": "project",
            "files": [{ "path": "../escape.html", "content": "pwn" }]
        }),
    );
    assert_eq!(
        bad_file.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Refused
    );

    let bad_ws_dir = exec_cap(
        &mut body,
        "pb-bad-dir",
        "artifact.write",
        "alice",
        json!({
            "bundle_kind": "project",
            "workspace_dir": "../outside"
        }),
    );
    assert_eq!(
        bad_ws_dir.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Refused
    );
}

#[cfg(unix)]
fn write_executable_script(dir: &std::path::Path, name: &str, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    let mut perms = fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).unwrap();
}

#[cfg(unix)]
#[test]
fn workspace_env_info_and_dynamic_run_description() {
    let tmp = TempDir::new().unwrap();
    let tools_dir = tmp.path().join("tools");
    fs::create_dir_all(&tools_dir).unwrap();
    write_executable_script(&tools_dir, "node", "echo 'v22.9.9'");
    write_executable_script(
        &tools_dir,
        "ffmpeg",
        "echo 'ffmpeg version 7.0.1-static Copyright (c) 2000-2024 the FFmpeg developers'",
    );
    write_executable_script(&tools_dir, "pandoc", "echo 'pandoc 3.1.9'");

    let cfg = WorkspaceConfig {
        environment_mode: EnvironmentMode::Sandbox,
        timeout_secs: 45,
        max_timeout_secs: 180,
        extra_path: vec![tools_dir.display().to_string()],
        ..Default::default()
    };
    let ws_root = tmp.path().join("workspaces");
    let mut body = WorkspaceBody::with_config(cfg).with_workspace_root(&ws_root);

    let disc = body
        .discover(BodyDiscoverParams {
            headers: Waist2Headers::new("disc-env"),
            body_id: None,
        })
        .unwrap();
    let run_cap = disc
        .capabilities
        .iter()
        .find(|c| c.id.as_str() == "workspace.run")
        .unwrap();
    assert!(run_cap.description.contains("environment_mode: sandbox"));
    assert!(
        run_cap.description.contains("node ("),
        "expected node runtime summary in description: {}",
        run_cap.description
    );
    assert!(
        run_cap.description.contains("ffmpeg ("),
        "expected ffmpeg runtime summary in description: {}",
        run_cap.description
    );
    assert!(
        run_cap.description.contains("pandoc ("),
        "expected pandoc runtime summary in description: {}",
        run_cap.description
    );

    let _ = exec_cap(
        &mut body,
        "env-w",
        "workspace.write",
        "alice",
        json!({ "path": "hello.txt", "text": "12345" }),
    );
    let env_res = exec_cap(&mut body, "env-1", "workspace.env_info", "alice", json!({}));
    assert_eq!(
        env_res.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );
    let info = parse_detail(&env_res);
    assert_eq!(info["environment_mode"], "sandbox");
    assert_eq!(info["os"], std::env::consts::OS);
    assert_eq!(info["arch"], std::env::consts::ARCH);
    assert_eq!(info["run_enabled"], true);
    assert_eq!(info["timeout_secs"], 45);
    assert_eq!(info["max_timeout_secs"], 180);
    assert_eq!(info["quota_bytes"], 104_857_600);
    assert_eq!(info["used_bytes"], 5);
    assert_eq!(info["proxy_configured"], false);

    let runtimes = info["detected_runtimes"].as_array().unwrap();
    for expected_name in ["node", "ffmpeg", "pandoc"] {
        let rt = runtimes
            .iter()
            .find(|r| r["name"] == expected_name)
            .unwrap_or_else(|| panic!("missing detected runtime {expected_name} in {runtimes:?}"));
        assert!(!rt["path"].as_str().unwrap_or_default().is_empty());
        assert!(!rt["version"].as_str().unwrap_or_default().is_empty());
    }
    let ffmpeg_rt = runtimes.iter().find(|r| r["name"] == "ffmpeg").unwrap();
    assert!(!ffmpeg_rt["version"].as_str().unwrap().contains("Copyright"));
}

#[cfg(unix)]
#[test]
fn workspace_run_extra_path_passthrough_env_secret_blocking_and_post_quota() {
    let tmp = TempDir::new().unwrap();
    let extra_bin = tmp.path().join("extra_bin");
    fs::create_dir_all(&extra_bin).unwrap();
    write_executable_script(&extra_bin, "mono-custom-tool", "echo 'tool-ok'");

    // 1. Subprocess test with real env vars: safe passthrough_env + secret blocking + extra_path
    let cfg_path = tmp.path().join("workspace.toml");
    let state_dir = tmp.path().join("state");
    fs::write(
        &cfg_path,
        format!(
            "version = 1\n\
             environment_mode = \"sandbox\"\n\
             timeout_secs = 1\n\
             max_timeout_secs = 5\n\
             extra_path = [\"{}\"]\n\
             passthrough_env = [\"HTTP_PROXY\", \"CUSTOM_SAFE_SETTING\"]\n",
            extra_bin.display()
        ),
    )
    .unwrap();

    let env_info_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "action/execute",
        "params": {
            "headers": { "protocol_version": { "major": 1, "minor": 0 }, "idempotency_key": "k-env" },
            "action_id": "act-env",
            "capability_id": "workspace.env_info",
            "places": ["cap:workspace"],
            "audience": ["per_alice"],
            "payload": serde_json::to_vec(&json!({})).unwrap()
        }
    });
    let run_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "action/execute",
        "params": {
            "headers": { "protocol_version": { "major": 1, "minor": 0 }, "idempotency_key": "k-run" },
            "action_id": "act-run",
            "capability_id": "workspace.run",
            "places": ["cap:workspace"],
            "audience": ["per_alice"],
            "payload": serde_json::to_vec(&json!({
                "command": "mono-custom-tool && printf '%s|%s|%s|%s' \"$HTTP_PROXY\" \"$CUSTOM_SAFE_SETTING\" \"$OPENAI_API_KEY\" \"$DATABASE_URL\"",
                "timeout": 4
            })).unwrap()
        }
    });

    let bin = env!("CARGO_BIN_EXE_plugin-workspace");
    let mut child = Command::new(bin)
        .env("MONOHARNESS_PLUGIN_CONFIG", &cfg_path)
        .env("MONOHARNESS_PLUGIN_STATE_DIR", &state_dir)
        .env("HTTP_PROXY", "http://127.0.0.1:4321")
        .env("CUSTOM_SAFE_SETTING", "enabled")
        .env("OPENAI_API_KEY", "sk-must-not-leak")
        .env("DATABASE_URL", "postgres://must-not-leak")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "{env_info_req}").unwrap();
        writeln!(stdin, "{run_req}").unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let lines: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(ToOwned::to_owned)
        .collect();
    assert_eq!(lines.len(), 2);

    let env_resp: Value = serde_json::from_str(&lines[0]).unwrap();
    let env_detail: Value =
        serde_json::from_str(env_resp["result"]["receipt"]["detail"].as_str().unwrap()).unwrap();
    assert_eq!(env_detail["proxy_configured"], true);
    assert_eq!(env_detail["timeout_secs"], 1);
    assert_eq!(env_detail["max_timeout_secs"], 5);

    let run_resp: Value = serde_json::from_str(&lines[1]).unwrap();
    let run_detail: Value =
        serde_json::from_str(run_resp["result"]["receipt"]["detail"].as_str().unwrap()).unwrap();
    assert_eq!(run_detail["exit_code"], 0);
    assert_eq!(
        run_detail["stdout"],
        "tool-ok\nhttp://127.0.0.1:4321|enabled||"
    );

    // 2. Direct struct construction also blocks secrets and protects HOME/PATH, plus post-run quota check
    let cfg = WorkspaceConfig {
        timeout_secs: 1,
        max_timeout_secs: 4,
        default_quota_bytes: 32,
        passthrough_env: vec![
            "PATH".to_owned(),
            "HOME".to_owned(),
            "OPENAI_API_KEY".to_owned(),
            "JWT_SECRET".to_owned(),
            "GH_TOKEN".to_owned(),
            "DB_PASSWORD".to_owned(),
            "DATABASE_URL".to_owned(),
            "PRIVATE_KEY".to_owned(),
        ],
        ..Default::default()
    };
    let mut body = WorkspaceBody::with_config(cfg).with_workspace_root(tmp.path().join("ws2"));
    let leak_check = exec_cap(
        &mut body,
        "run-leak",
        "workspace.run",
        "alice",
        json!({ "command": "printf '%s|%s' \"$OPENAI_API_KEY\" \"$PATH\"" }),
    );
    assert_eq!(
        leak_check.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );
    let leak_detail = parse_detail(&leak_check);
    let out_str = leak_detail["stdout"].as_str().unwrap();
    assert!(out_str.starts_with('|'));

    let quota_fail = exec_cap(
        &mut body,
        "run-quota",
        "workspace.run",
        "alice",
        json!({ "command": "printf '%064d' 0 > big.txt" }),
    );
    assert_eq!(
        quota_fail.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Refused
    );
    assert_eq!(
        quota_fail.receipt.as_ref().unwrap().reason_code.as_deref(),
        Some("ERR_QUOTA_EXCEEDED")
    );
}

#[test]
fn mime_detection_across_read_binary_and_artifact_preview_info() {
    let tmp = TempDir::new().unwrap();
    let mut body = WorkspaceBody::default().with_workspace_root(tmp.path());
    let sample_b64 = BASE64_STANDARD.encode(b"DATA");

    let cases: &[(&str, &str, &str)] = &[
        ("clip.mp4", "video/mp4", "video"),
        ("clip.webm", "video/webm", "video"),
        ("clip.mov", "video/quicktime", "video"),
        ("clip.m4v", "video/x-m4v", "video"),
        ("audio.mp3", "audio/mpeg", "audio"),
        ("audio.wav", "audio/wav", "audio"),
        ("audio.ogg", "audio/ogg", "audio"),
        ("audio.m4a", "audio/mp4", "audio"),
        ("audio.flac", "audio/flac", "audio"),
        ("img.png", "image/png", "image"),
        ("img.jpg", "image/jpeg", "image"),
        ("img.jpeg", "image/jpeg", "image"),
        ("img.gif", "image/gif", "image"),
        ("img.webp", "image/webp", "image"),
        ("img.avif", "image/avif", "image"),
        ("img.svg", "image/svg+xml", "svg"),
        ("doc.pdf", "application/pdf", "pdf"),
        ("data.csv", "text/csv", "spreadsheet"),
        ("data.tsv", "text/tab-separated-values", "spreadsheet"),
        (
            "sheet.xlsx",
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            "spreadsheet",
        ),
        ("sheet.xls", "application/vnd.ms-excel", "spreadsheet"),
        (
            "sheet.ods",
            "application/vnd.oasis.opendocument.spreadsheet",
            "spreadsheet",
        ),
        (
            "paper.docx",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            "document",
        ),
        (
            "slides.pptx",
            "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            "presentation",
        ),
        ("mesh.obj", "model/obj", "3d"),
        ("mesh.stl", "model/stl", "3d"),
        ("mesh.gltf", "model/gltf+json", "3d"),
        ("mesh.glb", "model/gltf-binary", "3d"),
        ("cfg.json", "application/json", "json"),
        ("cfg.yaml", "application/yaml", "yaml"),
        ("cfg.yml", "application/yaml", "yaml"),
        ("notes.md", "text/markdown", "markdown"),
        ("page.html", "text/html", "html"),
        ("bundle.zip", "application/zip", "none"),
    ];

    for (idx, &(filename, expected_mime, expected_preview_kind)) in cases.iter().enumerate() {
        let wb = exec_cap(
            &mut body,
            &format!("wb-{idx}"),
            "workspace.write_binary",
            "alice",
            json!({ "path": format!("media/{filename}"), "content_base64": sample_b64 }),
        );
        assert_eq!(wb.receipt.as_ref().unwrap().outcome, ReceiptOutcome::Done);
        assert_eq!(
            parse_detail(&wb)["mime"],
            expected_mime,
            "write_binary {filename}"
        );

        let rb = exec_cap(
            &mut body,
            &format!("rb-{idx}"),
            "workspace.read_binary",
            "alice",
            json!({ "path": format!("media/{filename}") }),
        );
        assert_eq!(rb.receipt.as_ref().unwrap().outcome, ReceiptOutcome::Done);
        assert_eq!(
            parse_detail(&rb)["mime"],
            expected_mime,
            "read_binary {filename}"
        );

        let art_id = format!("mime_art_{idx}");
        let aw = exec_cap(
            &mut body,
            &format!("aw-{idx}"),
            "artifact.write",
            "alice",
            json!({
                "id": art_id,
                "bundle_kind": "project",
                "files": [{ "path": filename, "content": sample_b64, "encoding": "base64" }]
            }),
        );
        assert_eq!(aw.receipt.as_ref().unwrap().outcome, ReceiptOutcome::Done);

        let prev = exec_cap(
            &mut body,
            &format!("ap-{idx}"),
            "artifact.preview_info",
            "alice",
            json!({ "id": art_id }),
        );
        assert_eq!(prev.receipt.as_ref().unwrap().outcome, ReceiptOutcome::Done);
        let prev_json = parse_detail(&prev);
        assert_eq!(
            prev_json["entry_mime"], expected_mime,
            "preview_info entry_mime for {filename}"
        );
        assert_eq!(
            prev_json["preview_kind"], expected_preview_kind,
            "preview_info preview_kind for {filename}"
        );
    }
}

#[test]
fn workspace_edit_smart_matching_and_miss_hints() {
    let tmp = TempDir::new().unwrap();
    let mut body = WorkspaceBody::default().with_workspace_root(tmp.path());

    // CRLF file with trailing whitespace and straight quotes
    exec_cap(
        &mut body,
        "w-crlf",
        "workspace.write",
        "alice",
        json!({
            "path": "notes.txt",
            "text": "line one  \r\nquote: \"hello world\"\r\nline three\r\n"
        }),
    );

    // Edit using LF + typographic smart quotes + trimmed trailing space succeeds and preserves CRLF
    let e_smart = exec_cap(
        &mut body,
        "e-smart",
        "workspace.edit",
        "alice",
        json!({
            "path": "notes.txt",
            "old": "line one\nquote: \u{201C}hello world\u{201D}",
            "new": "line one\nquote: \"updated\""
        }),
    );
    assert_eq!(e_smart.receipt.as_ref().unwrap().outcome, ReceiptOutcome::Done);
    let r_after = exec_cap(
        &mut body,
        "r-after",
        "workspace.read",
        "alice",
        json!({ "path": "notes.txt" }),
    );
    let text_after = parse_detail(&r_after)["text"].as_str().unwrap().to_owned();
    assert!(text_after.contains("quote: \"updated\""));

    // Already-applied missHint when repeating same old/new
    let e_repeat = exec_cap(
        &mut body,
        "e-repeat",
        "workspace.edit",
        "alice",
        json!({
            "path": "notes.txt",
            "old": "quote: \"hello world\"",
            "new": "quote: \"updated\""
        }),
    );
    let repeat_receipt = e_repeat.receipt.as_ref().unwrap();
    assert_eq!(repeat_receipt.outcome, ReceiptOutcome::Failed);
    assert_eq!(repeat_receipt.reason_code.as_deref(), Some("ERR_EDIT_FAILED"));
    assert!(
        repeat_receipt
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("already exists"),
        "expected already-applied hint: {:?}",
        repeat_receipt.detail
    );

    // Closest line hint when neither old nor new matches
    let e_miss = exec_cap(
        &mut body,
        "e-miss",
        "workspace.edit",
        "alice",
        json!({
            "path": "notes.txt",
            "old": "quote: \"never existed\"",
            "new": "quote: \"replacement never existed\""
        }),
    );
    let miss_receipt = e_miss.receipt.as_ref().unwrap();
    assert_eq!(miss_receipt.outcome, ReceiptOutcome::Failed);
    assert!(
        miss_receipt
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("closest match near L2"),
        "expected closest line hint: {:?}",
        miss_receipt.detail
    );
}

#[test]
fn workspace_run_bg_status_kill_and_actor_isolation() {
    let tmp = TempDir::new().unwrap();
    let cfg = WorkspaceConfig {
        timeout_secs: 10,
        max_timeout_secs: 30,
        ..Default::default()
    };
    let mut body = WorkspaceBody::with_config(cfg).with_workspace_root(tmp.path());

    // Start fast-completing bg job and wait via bg_status(wait_ms)
    let start_fast = exec_cap(
        &mut body,
        "bg-fast-start",
        "workspace.run",
        "alice",
        json!({ "command": "echo bg_hello", "bg": true }),
    );
    assert_eq!(
        start_fast.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );
    let start_json = parse_detail(&start_fast);
    assert_eq!(start_json["bg"], true);
    assert_eq!(start_json["status"], "running");
    let fast_id = start_json["job_id"].as_str().unwrap().to_owned();

    let status_fast = exec_cap(
        &mut body,
        "bg-fast-wait",
        "workspace.bg_status",
        "alice",
        json!({ "job_id": fast_id, "wait_ms": 2000 }),
    );
    let fast_status = parse_detail(&status_fast);
    assert_eq!(fast_status["status"], "exited");
    assert_eq!(fast_status["exit_code"], 0);
    assert!(
        fast_status["stdout"]
            .as_str()
            .unwrap_or_default()
            .contains("bg_hello")
    );

    // Start long-running bg job, enforce cross-actor refusal, then kill cleanly
    let start_long = exec_cap(
        &mut body,
        "bg-long-start",
        "workspace.run",
        "alice",
        json!({ "command": "echo alive; sleep 30", "background": true }),
    );
    let long_id = parse_detail(&start_long)["job_id"].as_str().unwrap().to_owned();

    let bob_peek = exec_cap(
        &mut body,
        "bg-bob",
        "workspace.bg_status",
        "bob",
        json!({ "job_id": long_id }),
    );
    assert_eq!(
        bob_peek.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Refused
    );
    assert_eq!(
        bob_peek.receipt.as_ref().unwrap().reason_code.as_deref(),
        Some("ERR_BG_JOB_FORBIDDEN")
    );

    let killed = exec_cap(
        &mut body,
        "bg-long-kill",
        "workspace.bg_kill",
        "alice",
        json!({ "job_id": long_id }),
    );
    assert_eq!(killed.receipt.as_ref().unwrap().outcome, ReceiptOutcome::Done);
    let killed_json = parse_detail(&killed);
    assert_eq!(killed_json["ok"], true);
    assert_eq!(killed_json["status"], "killed");
}

#[test]
fn server_returns_resolvable_blob_handles_for_list_dir_and_artifacts() {
    let tmp = TempDir::new().unwrap();
    let mut body = WorkspaceBody::with_config(WorkspaceConfig::default())
        .with_workspace_root(tmp.path())
        .with_rbac_enabled(false);

    let mkdir_res = exec_cap(
        &mut body,
        "bh-mkdir",
        "workspace.mkdir",
        "owner",
        json!({ "path": "docs" }),
    );
    assert_eq!(
        mkdir_res.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );

    let write_res = exec_cap(
        &mut body,
        "bh-write",
        "workspace.write",
        "owner",
        json!({ "path": "docs/hello.txt", "text": "hello blob" }),
    );
    assert_eq!(
        write_res.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );

    // 1. workspace.list_dir root: dir has no blob_handle.
    let root_list = exec_cap(
        &mut body,
        "bh-list-root",
        "workspace.list_dir",
        "owner",
        json!({ "path": "" }),
    );
    assert_eq!(
        root_list.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );
    let root_entries = parse_detail(&root_list)["entries"]
        .as_array()
        .cloned()
        .expect("entries array");
    let docs_entry = root_entries
        .iter()
        .find(|e| e["name"] == "docs")
        .expect("docs dir entry");
    assert_eq!(docs_entry["kind"], "dir");
    assert!(
        docs_entry.get("blob_handle").is_none(),
        "dir entries must not have blob_handle: {docs_entry}"
    );

    // 2. workspace.list_dir docs: file has ws/owner/docs/hello.txt resolvable by handle_blob_get.
    let docs_list = exec_cap(
        &mut body,
        "bh-list-docs",
        "workspace.list_dir",
        "owner",
        json!({ "path": "docs" }),
    );
    assert_eq!(
        docs_list.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );
    let docs_entries = parse_detail(&docs_list)["entries"]
        .as_array()
        .cloned()
        .expect("entries array");
    let file_entry = docs_entries
        .iter()
        .find(|e| e["name"] == "hello.txt")
        .expect("hello.txt entry");
    let file_handle = file_entry["blob_handle"]
        .as_str()
        .expect("file entry must have blob_handle");
    assert_eq!(file_handle, "ws/owner/docs/hello.txt");
    let file_blob = body
        .handle_blob_get(&BlobGetParams {
            headers: Waist2Headers::new("bh-get-file"),
            blob_ref: file_handle.to_owned(),
            expected_sha256: None,
        })
        .expect("handle_blob_get resolves list_dir blob_handle");
    assert_eq!(file_blob.byte_len, "hello blob".len() as u64);

    // 3. artifact.write / artifact.list / artifact.get all carry resolvable blob_handle.
    let art_write = exec_cap(
        &mut body,
        "bh-art-write",
        "artifact.write",
        "owner",
        json!({
            "title": "Notes",
            "content": "# Notes",
            "mime_type": "text/markdown"
        }),
    );
    assert_eq!(
        art_write.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );
    let written = parse_detail(&art_write);
    let art_id = written["id"].as_str().expect("artifact id");
    let written_handle = written["blob_handle"]
        .as_str()
        .expect("artifact.write blob_handle");
    assert_eq!(written_handle, format!("ws/owner/.artifacts/{art_id}.json"));

    let art_list = exec_cap(
        &mut body,
        "bh-art-list",
        "artifact.list",
        "owner",
        json!({}),
    );
    assert_eq!(
        art_list.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );
    let listed_items = parse_detail(&art_list)["artifacts"]
        .as_array()
        .cloned()
        .expect("artifacts array");
    let listed_art = listed_items
        .iter()
        .find(|a| a["id"] == art_id)
        .expect("listed artifact");
    let list_handle = listed_art["blob_handle"]
        .as_str()
        .expect("artifact.list item must have blob_handle");
    assert_eq!(list_handle, written_handle);
    let list_blob = body
        .handle_blob_get(&BlobGetParams {
            headers: Waist2Headers::new("bh-get-art-list"),
            blob_ref: list_handle.to_owned(),
            expected_sha256: None,
        })
        .expect("handle_blob_get resolves artifact.list blob_handle");
    assert!(list_blob.byte_len > 0);

    let art_get = exec_cap(
        &mut body,
        "bh-art-get",
        "artifact.get",
        "owner",
        json!({ "id": art_id }),
    );
    assert_eq!(
        art_get.receipt.as_ref().unwrap().outcome,
        ReceiptOutcome::Done
    );
    let get_handle = parse_detail(&art_get)["blob_handle"]
        .as_str()
        .map(ToOwned::to_owned)
        .expect("artifact.get must have blob_handle");
    assert_eq!(get_handle, written_handle);
    let get_blob = body
        .handle_blob_get(&BlobGetParams {
            headers: Waist2Headers::new("bh-get-art-get"),
            blob_ref: get_handle,
            expected_sha256: None,
        })
        .expect("handle_blob_get resolves artifact.get blob_handle");
    assert!(get_blob.byte_len > 0);
}

/// Lines a test command has written so far.
fn line_count(path: &std::path::Path) -> usize {
    std::fs::read_to_string(path).map_or(0, |text| text.lines().count())
}

fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    for _ in 0..300 {
        if ready() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    panic!("timed out waiting until {what}");
}

/// Fails when `path` still grows once the processes had time to end.
fn assert_stops_growing(path: &std::path::Path) {
    std::thread::sleep(std::time::Duration::from_millis(500));
    let before = line_count(path);
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert_eq!(line_count(path), before, "the command is still running");
}

fn cancel_params(action_id: &str) -> ActionCancelParams {
    ActionCancelParams {
        headers: Waist2Headers::new(format!("cancel-{action_id}")),
        action_id: ActionId::new(action_id),
        reason: Some("turn_cancelled".to_owned()),
    }
}

const TICK: &str = "while :; do echo tick >> ticks.log; sleep 0.05; done";

#[test]
fn cancel_from_another_thread_ends_a_running_command_and_its_children() {
    // The shell exits on the polite signal; its child ignores it.
    for (case, command) in [
        ("plain", format!("({TICK}) & wait")),
        ("stubborn-child", format!("(trap '' TERM; {TICK}) & wait")),
        ("stubborn", format!("trap '' TERM; (trap '' TERM; {TICK}) & wait; wait")),
    ] {
        let tmp = TempDir::new().unwrap();
        let mut body = WorkspaceBody::with_config(WorkspaceConfig::default())
            .with_workspace_root(tmp.path());
        let cancel = body.action_canceller();
        let ticks = tmp.path().join("alice").join("ticks.log");
        let watched = ticks.clone();
        let started = std::time::Instant::now();
        let canceller = std::thread::spawn(move || {
            wait_until("the command runs", || line_count(&watched) > 2);
            cancel("act-1");
        });
        let result = exec_cap(&mut body, "act-1", "workspace.run", "alice", json!({ "command": command }));
        canceller.join().unwrap();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(8),
            "{case}: the action returned only after {:?}",
            started.elapsed()
        );
        let receipt = result.receipt.expect("receipt");
        assert_eq!(receipt.outcome, ReceiptOutcome::Failed, "{case}");
        assert_eq!(receipt.reason_code.as_deref(), Some("canceled_by_core"), "{case}");
        assert_stops_growing(&ticks);
        assert!(body.cancel(cancel_params("act-1")).unwrap().cancelled, "{case}");
    }
}

#[test]
fn cancel_ends_a_promoted_command_and_spares_a_requested_background_job() {
    let tmp = TempDir::new().unwrap();
    let mut body =
        WorkspaceBody::with_config(WorkspaceConfig::default()).with_workspace_root(tmp.path());
    let ticks = |actor: &str| tmp.path().join(actor).join("ticks.log");

    let promoted = exec_cap(
        &mut body,
        "act-slow",
        "workspace.run",
        "alice",
        json!({ "command": TICK, "auto_bg_secs": 1 }),
    );
    assert_eq!(parse_detail(&promoted)["promoted_to_bg"], true);
    exec_cap(
        &mut body,
        "act-job",
        "workspace.run",
        "bob",
        json!({ "command": TICK, "bg": true }),
    );
    wait_until("the job runs", || line_count(&ticks("bob")) > 2);

    assert!(body.cancel(cancel_params("act-slow")).unwrap().cancelled);
    assert_stops_growing(&ticks("alice"));

    let spared = body.cancel(cancel_params("act-job")).unwrap();
    assert!(!spared.cancelled);
    assert!(spared.receipt.is_none());
    let before = line_count(&ticks("bob"));
    wait_until("the job goes on", || line_count(&ticks("bob")) > before);
    body.shutdown_bg_jobs();
}

#[test]
fn cancel_that_arrives_before_the_action_keeps_the_command_from_starting() {
    let tmp = TempDir::new().unwrap();
    let mut body =
        WorkspaceBody::with_config(WorkspaceConfig::default()).with_workspace_root(tmp.path());
    body.action_canceller()("act-queued");
    let result = exec_cap(
        &mut body,
        "act-queued",
        "workspace.run",
        "alice",
        json!({ "command": "touch started", "bg": true }),
    );
    let receipt = result.receipt.expect("receipt");
    assert_eq!(receipt.reason_code.as_deref(), Some("canceled_by_core"));
    assert!(!tmp.path().join("alice").join("started").exists());
}
