#![forbid(unsafe_code)]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::symlink;
use std::process::{Command, Stdio};

use monoharness_body_kit::PersistentBodyRuntime;
use monoharness_body_sdk::{
    ActionExecuteParams, ActionExecuteResult, ActionId, ActorId, Audience, BodyDiscoverParams,
    BodyHandler, CapabilityId, OpaquePayload, PlaceId, ReceiptOutcome, Waist2ErrorCode,
    Waist2Headers,
};
use plugin_workspace::config::WorkspaceConfig;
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
            "artifact.rename",
            "artifact.version",
            "artifact.write",
            "workspace.edit",
            "workspace.glob",
            "workspace.grep",
            "workspace.read",
            "workspace.run",
            "workspace.stage_blob",
            "workspace.write",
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
    let run_cap = res
        .capabilities
        .iter()
        .find(|c| c.id.as_str() == "workspace.run")
        .unwrap();
    assert!(run_cap.flags.irreversible);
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
    assert_eq!(staged.receipt.as_ref().unwrap().outcome, ReceiptOutcome::Done);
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
