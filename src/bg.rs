//! Bounded background command execution manager for `plugin-workspace`.
//!
//! Adapted from OpenCode's background shell/wait lifecycle (`packages/core/src/tool/plugin/shell.ts`
//! and `wait.ts`): spawns process-group-isolated shell commands, captures capped stdout/stderr
//! streams, tracks per-actor ownership and exit state, and cleanly terminates process groups on
//! timeout, explicit `workspace.bg_kill`, or `WorkspaceBody` drop/shutdown.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::{OpError, spawn_capped_reader, terminate_child_process_group};

const MAX_ACTIVE_OR_RECENT_BG_JOBS: usize = 256;
const MAX_RUNNING_BG_JOBS: usize = 128;
const MAX_BG_WAIT_MS: u64 = 10_000;
/// Tail bytes retained in completion/promotion payloads.
const TAIL_BYTES: usize = 4096;

#[derive(Debug, Clone)]
struct BgJobLifecycle {
    status: &'static str,
    exit_code: Option<i32>,
    timed_out: bool,
    duration_ms: Option<u64>,
}

struct BgJobEntry {
    job_id: String,
    origin_action_id: String,
    actor_key: String,
    command: String,
    cwd: String,
    pid: u32,
    timeout_secs: u64,
    /// Waist-2 place that owned the originating action (`cap:workspace`).
    place: String,
    /// Soul that originated the run, when known.
    soul_id: String,
    /// Originating session/conversation place (e.g. `web:<soul>:<session>`), when known.
    /// Completion percepts are retargeted to this place by the gateway so the harness
    /// wakes the LLM in the originating chat.
    session_place: String,
    /// Audience actor ids captured from the originating action (percept audience).
    audience: Vec<String>,
    started_at: Instant,
    /// The caller asked for a background job, so it outlives a cancelled turn. A command that
    /// only moved to the background because it was slow does not.
    asked_for_background: bool,
    /// Whether finishing this job should emit a `bg_job_completed` percept via the
    /// completion hook (`bg: true` jobs and 10s-promoted jobs only).
    notify_on_finish: std::sync::atomic::AtomicBool,
    lifecycle: Arc<Mutex<BgJobLifecycle>>,
    stdout: Arc<Mutex<Vec<u8>>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    kill_tx: Mutex<Option<mpsc::Sender<()>>>,
}

impl BgJobEntry {
    fn is_running(&self) -> bool {
        self.lifecycle.lock().is_ok_and(|st| st.status == "running")
    }

    /// Tells the job's own thread to end the process group. Returns at once.
    fn request_kill(&self) {
        if let Ok(mut slot) = self.kill_tx.lock()
            && let Some(tx) = slot.take()
        {
            let _ = tx.send(());
        }
    }
}

#[derive(Default)]
struct BgRegistry {
    order: VecDeque<String>,
    jobs: BTreeMap<String, Arc<BgJobEntry>>,
}

/// Callback invoked with a finished background job's completion payload.
pub(crate) type CompletionHook = Arc<dyn Fn(Value) + Send + Sync>;

/// Manages bounded per-actor background shell jobs for [`crate::WorkspaceBody`].
#[derive(Default)]
pub(crate) struct BgJobManager {
    next_id: AtomicU64,
    registry: Mutex<BgRegistry>,
    /// Invoked with a `bg_job_completed` payload when a notified job finishes.
    /// Wired by the stdio binary to a Waist-2 `percept/emit` sender; unset in tests.
    completion_hook: Mutex<Option<CompletionHook>>,
    /// Actions cancelled while their request was waiting or running. The entry goes away when
    /// the body answers the `action/cancel` request, which it reads after the action's own.
    cancelled_actions: Mutex<HashSet<String>>,
}

/// Parameters required to launch a background command inside the actor sandbox.
pub(crate) struct BgSpawnSpec<'a> {
    pub(crate) origin_action_id: String,
    pub(crate) actor_key: &'a str,
    pub(crate) command: &'a str,
    pub(crate) rel_cwd: &'a str,
    pub(crate) cwd_abs: &'a Path,
    pub(crate) actor_root: &'a Path,
    pub(crate) effective_path: &'a str,
    pub(crate) env_passthrough: &'a [(String, String)],
    pub(crate) timeout: Duration,
    pub(crate) max_output_bytes: usize,
    pub(crate) place: String,
    pub(crate) soul_id: String,
    pub(crate) session_place: String,
    pub(crate) audience: Vec<String>,
    /// The caller asked for a background job.
    pub(crate) background: bool,
}

impl BgJobManager {
    /// Registers the hook invoked with a `bg_job_completed` payload when a notified
    /// job finishes (wired to Waist-2 `percept/emit` by the stdio binary).
    pub(crate) fn set_completion_hook(&self, hook: CompletionHook) {
        if let Ok(mut slot) = self.completion_hook.lock() {
            *slot = Some(hook);
        }
    }

    fn completion_hook(&self) -> Option<CompletionHook> {
        self.completion_hook.lock().ok().and_then(|g| g.clone())
    }

    /// Ends the command `action_id` started, unless the caller asked for a background job, and
    /// keeps the action from starting one later. Safe to call from another thread while the
    /// action runs; returns without waiting for the processes to end.
    pub(crate) fn cancel_action(&self, action_id: &str) {
        if let Ok(mut cancelled) = self.cancelled_actions.lock() {
            cancelled.insert(action_id.to_owned());
        }
        for job in self.running_jobs_of(action_id) {
            if !job.asked_for_background {
                job.notify_on_finish.store(false, Ordering::SeqCst);
                job.request_kill();
            }
        }
    }

    pub(crate) fn is_cancelled(&self, action_id: &str) -> bool {
        self.cancelled_actions
            .lock()
            .is_ok_and(|cancelled| cancelled.contains(action_id))
    }

    /// Closes the cancel of `action_id`. Returns `true` when a background job it was asked to
    /// start is still running.
    pub(crate) fn finish_cancel(&self, action_id: &str) -> bool {
        if let Ok(mut cancelled) = self.cancelled_actions.lock() {
            cancelled.remove(action_id);
        }
        self.running_jobs_of(action_id)
            .iter()
            .any(|job| job.asked_for_background)
    }

    fn running_jobs_of(&self, action_id: &str) -> Vec<Arc<BgJobEntry>> {
        self.registry.lock().map_or_else(
            |_| Vec::new(),
            |reg| {
                reg.jobs
                    .values()
                    .filter(|job| job.origin_action_id == action_id && job.is_running())
                    .cloned()
                    .collect()
            },
        )
    }

    /// Waits up to `wait` for `job_id` to leave the `running` state, then returns its
    /// snapshot (still `running` when the window elapsed first).
    pub(crate) fn wait_for_completion(
        &self,
        actor_key: &str,
        job_id: &str,
        wait: Duration,
    ) -> Result<Value, OpError> {
        let job = self.lookup_actor_job(actor_key, job_id)?;
        let deadline = Instant::now() + wait;
        loop {
            let running = job
                .lifecycle
                .lock()
                .is_ok_and(|st| st.status == "running");
            if !running || Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        // Grace poll (only when the wait reached the job's own timeout): such a job
        // is terminating right now (kill + reader drain). Give it a brief moment to
        // settle into its terminal state so callers report timed_out/exited instead
        // of a spurious promotion. Genuinely long-running jobs skip the grace and
        // promote immediately at the wait boundary.
        if wait >= Duration::from_secs(job.timeout_secs) {
            let grace_deadline = Instant::now() + Duration::from_millis(500);
            loop {
                let running = job
                    .lifecycle
                    .lock()
                    .is_ok_and(|st| st.status == "running");
                if !running || Instant::now() >= grace_deadline {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
        Ok(snapshot_with_promotion(&job, true))
    }

    pub(crate) fn spawn(&self, spec: BgSpawnSpec<'_>) -> Result<Value, OpError> {
        let BgSpawnSpec {
            origin_action_id,
            actor_key,
            command,
            rel_cwd,
            cwd_abs,
            actor_root,
            effective_path,
            env_passthrough,
            timeout,
            max_output_bytes,
            place,
            soul_id,
            session_place,
            audience,
            background,
        } = spec;
        if self.is_cancelled(&origin_action_id) {
            return Err(OpError::cancelled());
        }
        {
            let reg = self
                .registry
                .lock()
                .map_err(|_| OpError::failed("ERR_BG_LOCK", "background job registry poisoned"))?;
            let running_count = reg
                .jobs
                .values()
                .filter(|job| {
                    job.lifecycle
                        .lock()
                        .is_ok_and(|st| st.status == "running")
                })
                .count();
            if running_count >= MAX_RUNNING_BG_JOBS {
                return Err(OpError::failed(
                    "ERR_TOO_MANY_BG_JOBS",
                    format!("maximum {MAX_RUNNING_BG_JOBS} concurrent background commands reached"),
                ));
            }
        }

        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg(command)
            .current_dir(cwd_abs)
            .env_clear()
            .env("PATH", effective_path)
            .env("HOME", actor_root)
            .env("PWD", cwd_abs)
            .env("TMPDIR", "/tmp")
            .env("XDG_CACHE_HOME", "/tmp/.mono-cache/xdg")
            .env("NPM_CONFIG_CACHE", "/tmp/.mono-cache/npm")
            .env("UV_CACHE_DIR", "/tmp/.mono-cache/uv")
            .env("PIP_CACHE_DIR", "/tmp/.mono-cache/pip")
            .env("LANG", "C.UTF-8")
            .env("TERM", "dumb")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(node_path) = std::env::var_os("NODE_PATH").filter(|v| !v.is_empty()) {
            cmd.env("NODE_PATH", node_path);
        }
        for (k, v) in env_passthrough {
            cmd.env(k, v);
        }

        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }

        let mut child = cmd.spawn().map_err(|e| {
            OpError::failed(
                "ERR_RUN_SPAWN_FAILED",
                format!("failed to spawn background command: {e}"),
            )
        })?;
        let pid = child.id();

        let stdout_buf = Arc::new(Mutex::new(Vec::new()));
        let stderr_buf = Arc::new(Mutex::new(Vec::new()));
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let mut reader_count = 0usize;
        if let Some(out) = child.stdout.take() {
            reader_count += 1;
            spawn_capped_reader(out, Arc::clone(&stdout_buf), max_output_bytes, done_tx.clone());
        }
        if let Some(err) = child.stderr.take() {
            reader_count += 1;
            spawn_capped_reader(err, Arc::clone(&stderr_buf), max_output_bytes, done_tx.clone());
        }
        drop(done_tx);

        let seq = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let job_id = format!("bg-{seq}");
        let (kill_tx, kill_rx) = mpsc::channel::<()>();
        let lifecycle = Arc::new(Mutex::new(BgJobLifecycle {
            status: "running",
            exit_code: None,
            timed_out: false,
            duration_ms: None,
        }));

        let entry = Arc::new(BgJobEntry {
            job_id: job_id.clone(),
            origin_action_id: origin_action_id.clone(),
            actor_key: actor_key.to_owned(),
            command: command.to_owned(),
            cwd: rel_cwd.to_owned(),
            pid,
            timeout_secs: timeout.as_secs(),
            place: place.clone(),
            soul_id: soul_id.clone(),
            session_place: session_place.clone(),
            audience: audience.clone(),
            started_at: Instant::now(),
            asked_for_background: background,
            notify_on_finish: std::sync::atomic::AtomicBool::new(background),
            lifecycle: Arc::clone(&lifecycle),
            stdout: Arc::clone(&stdout_buf),
            stderr: Arc::clone(&stderr_buf),
            kill_tx: Mutex::new(Some(kill_tx)),
        });
        let completion_hook = self.completion_hook();

        {
            let mut reg = self
                .registry
                .lock()
                .map_err(|_| OpError::failed("ERR_BG_LOCK", "background job registry poisoned"))?;
            reg.order.push_back(job_id.clone());
            reg.jobs.insert(job_id.clone(), Arc::clone(&entry));
            prune_finished_jobs(&mut reg);
        }
        // A cancel that arrived while the command was starting found no job to end.
        if !background && self.is_cancelled(&origin_action_id) {
            entry.request_kill();
        }

        thread::spawn(move || {
            let started = Instant::now();
            let deadline = started + timeout;
            let mut timed_out = false;
            let mut killed = false;
            let mut exit_code = None;

            loop {
                if kill_rx.try_recv().is_ok() {
                    killed = true;
                    terminate_child_process_group(&mut child);
                    break;
                }
                match child.try_wait() {
                    Ok(Some(status)) => {
                        exit_code = status.code();
                        break;
                    }
                    Ok(None) => {
                        if Instant::now() >= deadline {
                            timed_out = true;
                            terminate_child_process_group(&mut child);
                            break;
                        }
                        thread::sleep(Duration::from_millis(20));
                    }
                    Err(_) => break,
                }
            }

            let drain_deadline = Instant::now() + Duration::from_millis(200);
            for _ in 0..reader_count {
                let remaining = drain_deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() || done_rx.recv_timeout(remaining).is_err() {
                    break;
                }
            }

            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            if let Ok(mut st) = lifecycle.lock() {
                st.status = if killed {
                    "killed"
                } else if timed_out {
                    "timed_out"
                } else {
                    "exited"
                };
                st.exit_code = exit_code;
                st.timed_out = timed_out;
                st.duration_ms = Some(elapsed_ms);
            }
            if let Ok(mut tx_slot) = entry.kill_tx.lock() {
                *tx_slot = None;
            }
            // Reactive wakeup (Wave 5): notified jobs (bg:true or 10s-promoted) emit a
            // bg_job_completed payload so the stdio binary can forward it as a Waist-2
            // percept to the originating place and the harness wakes the LLM.
            if entry
                .notify_on_finish
                .load(std::sync::atomic::Ordering::SeqCst)
                && let Some(hook) = &completion_hook
            {
                let stdout_tail = tail_text(&entry.stdout);
                let stderr_tail = tail_text(&entry.stderr);
                let (status, exit_code, timed_out, duration_ms) = entry
                    .lifecycle
                    .lock()
                    .map(|st| (st.status, st.exit_code, st.timed_out, st.duration_ms))
                    .unwrap_or(("unknown", None, false, None));
                let message = format!(
                    "Background command {} finished (exit_code={}). stdout tail: {} stderr tail: {}",
                    entry.job_id,
                    exit_code.map_or_else(|| "unknown".to_owned(), |c| c.to_string()),
                    stdout_tail.chars().take(400).collect::<String>(),
                    stderr_tail.chars().take(400).collect::<String>(),
                );
                hook(json!({
                    "kind": "bg_job_completed",
                    "status": "bg_job_completed",
                    "job_id": entry.job_id,
                    "origin_action_id": entry.origin_action_id,
                    "command": entry.command,
                    "cwd": entry.cwd,
                    "place": entry.place,
                    "soul_id": entry.soul_id,
                    "session_place": entry.session_place,
                    "audience": entry.audience,
                    "exit_code": exit_code,
                    "timed_out": timed_out,
                    "job_status": status,
                    "duration_ms": duration_ms,
                    "stdout_tail": stdout_tail,
                    "stderr_tail": stderr_tail,
                    "message": message,
                }));
            }
        });

        Ok(json!({
            "bg": true,
            "job_id": job_id,
            "origin_action_id": origin_action_id,
            "pid": pid,
            "status": "running",
            "running": true,
            "command": command,
            "cwd": rel_cwd,
            "timeout_secs": timeout.as_secs(),
            "place": place,
            "soul_id": soul_id,
            "session_place": session_place,
            "elapsed_ms": 0,
        }))
    }

    pub(crate) fn status(&self, actor_key: &str, payload: &Value) -> Result<Value, OpError> {
        let job_id = payload
            .get("job_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let wait_ms = payload
            .get("wait_ms")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .min(MAX_BG_WAIT_MS);

        if let Some(id) = job_id {
            let job = self.lookup_actor_job(actor_key, id)?;
            if wait_ms > 0 {
                let deadline = Instant::now() + Duration::from_millis(wait_ms);
                while Instant::now() < deadline {
                    let is_running = job
                        .lifecycle
                        .lock()
                        .is_ok_and(|st| st.status == "running");
                    if !is_running {
                        break;
                    }
                    thread::sleep(Duration::from_millis(25));
                }
            }
            return Ok(snapshot_job(&job));
        }

        let jobs: Vec<Value> = {
            let reg = self
                .registry
                .lock()
                .map_err(|_| OpError::failed("ERR_BG_LOCK", "background job registry poisoned"))?;
            reg.order
                .iter()
                .filter_map(|id| reg.jobs.get(id))
                .filter(|job| job.actor_key == actor_key)
                .map(|job| snapshot_job(job))
                .collect()
        };
        Ok(json!({
            "jobs": jobs,
            "count": jobs.len(),
        }))
    }

    pub(crate) fn kill(&self, actor_key: &str, payload: &Value) -> Result<Value, OpError> {
        let id = payload
            .get("job_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                OpError::failed("ERR_INVALID_ARGS", "missing or empty string field 'job_id'")
            })?;
        let job = self.lookup_actor_job(actor_key, id)?;
        job.request_kill();
        let deadline = Instant::now() + Duration::from_millis(300);
        while Instant::now() < deadline {
            let still_running = job
                .lifecycle
                .lock()
                .is_ok_and(|st| st.status == "running");
            if !still_running {
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }
        let mut snap = snapshot_job(&job);
        if let Some(obj) = snap.as_object_mut() {
            obj.insert("ok".to_owned(), Value::Bool(true));
        }
        Ok(snap)
    }

    pub(crate) fn shutdown_all(&self) {
        let jobs: Vec<Arc<BgJobEntry>> = match self.registry.lock() {
            Ok(reg) => reg.jobs.values().cloned().collect(),
            Err(_) => return,
        };
        for job in &jobs {
            job.request_kill();
        }
        let deadline = Instant::now() + Duration::from_millis(300);
        while Instant::now() < deadline {
            let any_running = jobs.iter().any(|job| {
                job.lifecycle
                    .lock()
                    .is_ok_and(|st| st.status == "running")
            });
            if !any_running {
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }
    }

    fn lookup_actor_job(&self, actor_key: &str, job_id: &str) -> Result<Arc<BgJobEntry>, OpError> {
        let reg = self
            .registry
            .lock()
            .map_err(|_| OpError::failed("ERR_BG_LOCK", "background job registry poisoned"))?;
        let Some(job) = reg.jobs.get(job_id) else {
            return Err(OpError::failed(
                "ERR_BG_JOB_NOT_FOUND",
                format!("no background job with id '{job_id}'"),
            ));
        };
        if job.actor_key != actor_key {
            return Err(OpError::refused(
                "ERR_BG_JOB_FORBIDDEN",
                format!("background job '{job_id}' belongs to another actor"),
            ));
        }
        Ok(Arc::clone(job))
    }
}

impl Drop for BgJobManager {
    fn drop(&mut self) {
        self.shutdown_all();
    }
}

fn prune_finished_jobs(reg: &mut BgRegistry) {
    while reg.order.len() > MAX_ACTIVE_OR_RECENT_BG_JOBS {
        let Some(pos) = reg.order.iter().position(|id| {
            reg.jobs
                .get(id)
                .is_some_and(|job| job.lifecycle.lock().is_ok_and(|st| st.status != "running"))
        }) else {
            break;
        };
        if let Some(evicted) = reg.order.remove(pos) {
            reg.jobs.remove(&evicted);
        }
    }
}

fn tail_text(buf: &Mutex<Vec<u8>>) -> String {
    let bytes = buf.lock().map(|b| b.clone()).unwrap_or_default();
    let start = bytes.len().saturating_sub(TAIL_BYTES);
    String::from_utf8_lossy(&bytes[start..]).into_owned()
}

fn snapshot_job(job: &BgJobEntry) -> Value {
    snapshot_with_promotion(job, false)
}

fn snapshot_with_promotion(job: &BgJobEntry, promote: bool) -> Value {
    let st = job
        .lifecycle
        .lock()
        .map(|g| {
            // Arm under the same mutex used to commit terminal state. A command
            // finishing at the deadline must either return its result synchronously
            // or notify the caller once, even if it exits before we copy stdout.
            if promote && g.status == "running" {
                job.notify_on_finish.store(true, Ordering::SeqCst);
            }
            g.clone()
        })
        .unwrap_or(BgJobLifecycle {
            status: "unknown",
            exit_code: None,
            timed_out: false,
            duration_ms: None,
        });
    let stdout = job
        .stdout
        .lock()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    let stderr = job
        .stderr
        .lock()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    json!({
        "job_id": job.job_id,
        "origin_action_id": job.origin_action_id,
        "pid": job.pid,
        "command": job.command,
        "cwd": job.cwd,
        "timeout_secs": job.timeout_secs,
        "place": job.place,
        "soul_id": job.soul_id,
        "session_place": job.session_place,
        "elapsed_ms": u64::try_from(job.started_at.elapsed().as_millis()).unwrap_or(u64::MAX),
        "status": st.status,
        "running": st.status == "running",
        "exit_code": st.exit_code,
        "timed_out": st.timed_out,
        "duration_ms": st.duration_ms,
        "stdout": stdout,
        "stderr": stderr,
    })
}
