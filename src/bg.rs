//! Bounded background command execution manager for `plugin-workspace`.
//!
//! Adapted from OpenCode's background shell/wait lifecycle (`packages/core/src/tool/plugin/shell.ts`
//! and `wait.ts`): spawns process-group-isolated shell commands, captures capped stdout/stderr
//! streams, tracks per-actor ownership and exit state, and cleanly terminates process groups on
//! timeout, explicit `workspace.bg_kill`, or `WorkspaceBody` drop/shutdown.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::{OpError, spawn_capped_reader, terminate_child_process_group};

const MAX_ACTIVE_OR_RECENT_BG_JOBS: usize = 64;
const MAX_RUNNING_BG_JOBS: usize = 16;
const MAX_BG_WAIT_MS: u64 = 10_000;

#[derive(Debug, Clone)]
struct BgJobLifecycle {
    status: &'static str,
    exit_code: Option<i32>,
    timed_out: bool,
    duration_ms: Option<u64>,
}

struct BgJobEntry {
    job_id: String,
    actor_key: String,
    command: String,
    cwd: String,
    pid: u32,
    timeout_secs: u64,
    lifecycle: Arc<Mutex<BgJobLifecycle>>,
    stdout: Arc<Mutex<Vec<u8>>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    kill_tx: Mutex<Option<mpsc::Sender<()>>>,
}

#[derive(Default)]
struct BgRegistry {
    order: VecDeque<String>,
    jobs: BTreeMap<String, Arc<BgJobEntry>>,
}

/// Manages bounded per-actor background shell jobs for [`crate::WorkspaceBody`].
#[derive(Default)]
pub(crate) struct BgJobManager {
    next_id: AtomicU64,
    registry: Mutex<BgRegistry>,
}

/// Parameters required to launch a background command inside the actor sandbox.
pub(crate) struct BgSpawnSpec<'a> {
    pub(crate) actor_key: &'a str,
    pub(crate) command: &'a str,
    pub(crate) rel_cwd: &'a str,
    pub(crate) cwd_abs: &'a Path,
    pub(crate) actor_root: &'a Path,
    pub(crate) effective_path: &'a str,
    pub(crate) env_passthrough: &'a [(String, String)],
    pub(crate) timeout: Duration,
    pub(crate) max_output_bytes: usize,
}

impl BgJobManager {
    pub(crate) fn spawn(&self, spec: BgSpawnSpec<'_>) -> Result<Value, OpError> {
        let BgSpawnSpec {
            actor_key,
            command,
            rel_cwd,
            cwd_abs,
            actor_root,
            effective_path,
            env_passthrough,
            timeout,
            max_output_bytes,
        } = spec;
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
            actor_key: actor_key.to_owned(),
            command: command.to_owned(),
            cwd: rel_cwd.to_owned(),
            pid,
            timeout_secs: timeout.as_secs(),
            lifecycle: Arc::clone(&lifecycle),
            stdout: Arc::clone(&stdout_buf),
            stderr: Arc::clone(&stderr_buf),
            kill_tx: Mutex::new(Some(kill_tx)),
        });

        {
            let mut reg = self
                .registry
                .lock()
                .map_err(|_| OpError::failed("ERR_BG_LOCK", "background job registry poisoned"))?;
            reg.order.push_back(job_id.clone());
            reg.jobs.insert(job_id.clone(), Arc::clone(&entry));
            prune_finished_jobs(&mut reg);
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
        });

        Ok(json!({
            "bg": true,
            "job_id": job_id,
            "pid": pid,
            "status": "running",
            "running": true,
            "command": command,
            "cwd": rel_cwd,
            "timeout_secs": timeout.as_secs(),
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
        if let Ok(mut slot) = job.kill_tx.lock()
            && let Some(tx) = slot.take()
        {
            let _ = tx.send(());
        }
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
            if let Ok(mut slot) = job.kill_tx.lock()
                && let Some(tx) = slot.take()
            {
                let _ = tx.send(());
            }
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

fn snapshot_job(job: &BgJobEntry) -> Value {
    let st = job
        .lifecycle
        .lock()
        .map(|g| g.clone())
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
        "pid": job.pid,
        "command": job.command,
        "cwd": job.cwd,
        "timeout_secs": job.timeout_secs,
        "status": st.status,
        "running": st.status == "running",
        "exit_code": st.exit_code,
        "timed_out": st.timed_out,
        "duration_ms": st.duration_ms,
        "stdout": stdout,
        "stderr": stderr,
    })
}
