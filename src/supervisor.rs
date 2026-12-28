//! Child-process supervisor.
//!
//! Tini reaps orphans. Tokio owns each direct child and its exit status.

use anyhow::Result;
use nix::sys::signal::{kill, Signal};
use nix::unistd::Pid;
use tokio::process::{Child, Command};
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::watch;
use tracing::{error, info, warn};

/// Handle to a running PostgreSQL child process.
pub struct PostgresHandle {
    pub child: Child,
    pub pid: Pid,
}

/// Spawn the PostgreSQL process via the upstream `docker-entrypoint.sh`.
///
/// Arguments are forwarded verbatim — the first element should be `"postgres"`
/// (or a postgres flag like `"-c"`).
///
/// # Errors
/// Returns an error if the subprocess cannot be spawned or lacks a valid PID.
pub async fn spawn_postgres(args: &[String]) -> Result<PostgresHandle> {
    let mut cmd = Command::new("/usr/local/bin/docker-entrypoint.sh");
    crate::config::configure_child(&mut cmd);
    cmd.args(args);

    // Postgres should not inherit our signal handlers.
    // tokio::process::Command already does the right thing.
    let child = cmd
        .spawn()
        .map_err(|e| anyhow::anyhow!("failed to spawn docker-entrypoint.sh: {}", e))?;

    let pid = Pid::from_raw(
        child
            .id()
            .ok_or_else(|| anyhow::anyhow!("child has no PID"))? as i32,
    );

    info!(pid = pid.as_raw(), "PostgreSQL child spawned");
    Ok(PostgresHandle { child, pid })
}

/// For non-postgres commands (`psql`, `pg_dump`, etc.) we do a pure `execv`
/// replacement so the upstream `docker-entrypoint.sh` takes over.
///
/// This function does **not** return on success.
///
/// # Errors
/// Returns an error if the entrypoint path is invalid or the `execv` syscall fails.
pub fn exec_passthrough(args: &[String]) -> Result<std::convert::Infallible> {
    use std::ffi::CString;

    let path = CString::new("/usr/local/bin/docker-entrypoint.sh")
        .map_err(|e| anyhow::anyhow!("invalid entrypoint path: {}", e))?;
    let mut c_args: Vec<CString> = vec![path.clone()];
    for arg in args {
        c_args.push(
            CString::new(arg.as_bytes())
                .map_err(|e| anyhow::anyhow!("arg contains null byte: {}", e))?,
        );
    }

    match nix::unistd::execv(&path, &c_args) {
        Err(e) => Err(anyhow::anyhow!("execv failed: {}", e)),
    }
}

/// Drive the PostgreSQL supervisor loop.
///
/// - Forwards SIGTERM / SIGINT / SIGHUP to the postgres child.
/// - Returns when PostgreSQL exits, with the exit code.
///
/// `shutdown_tx` is a channel that callers can use to trigger a graceful
/// shutdown of background tasks (scheduler, HTTP server) when postgres exits.
///
/// # Errors
/// Returns an error if registering OS signal listeners fails.
pub async fn supervise(
    mut handle: PostgresHandle,
    shutdown_tx: watch::Sender<bool>,
) -> Result<i32> {
    // Set up OS signal listeners.
    let mut sig_term = signal(SignalKind::terminate())?;
    let mut sig_int = signal(SignalKind::interrupt())?;
    let mut sig_hup = signal(SignalKind::hangup())?;

    let pg_pid = handle.pid;
    let mut shutdown_start: Option<tokio::time::Instant> = None;
    let mut escalated_to_fast = false;
    let mut escalated_to_immediate = false;

    loop {
        tokio::select! {
            // ── PostgreSQL process exited ─────────────────────────────────────
            status = handle.child.wait() => {
                let code = match status {
                    Ok(s) => s.code().unwrap_or(1),
                    Err(e) => {
                        error!(error = %e, "wait() on PostgreSQL child failed");
                        1
                    }
                };

                if shutdown_start.is_some() {
                    info!(code, "PostgreSQL exited cleanly after shutdown signal");
                } else if code == 0 {
                    info!(code, "PostgreSQL exited cleanly with code 0");
                } else {
                    error!(code, "PostgreSQL exited unexpectedly — crashing operator");
                }
                let _ = shutdown_tx.send(true);
                return Ok(code);
            }

            // ── SIGTERM ───────────────────────────────────────────────────────
            _ = sig_term.recv() => {
                info!("received SIGTERM — forwarding to PostgreSQL");
                if shutdown_start.is_none() {
                    shutdown_start = Some(tokio::time::Instant::now());
                }
                forward_signal(pg_pid, Signal::SIGTERM);
            }

            // ── SIGINT ────────────────────────────────────────────────────────
            _ = sig_int.recv() => {
                info!("received SIGINT — forwarding to PostgreSQL (fast shutdown)");
                if shutdown_start.is_none() {
                    shutdown_start = Some(tokio::time::Instant::now());
                }
                escalated_to_fast = true;
                forward_signal(pg_pid, Signal::SIGINT);
            }

            // ── SIGHUP ────────────────────────────────────────────────────────
            _ = sig_hup.recv() => {
                info!("received SIGHUP — forwarding to PostgreSQL (config reload)");
                forward_signal(pg_pid, Signal::SIGHUP);
            }

            // ── Periodic supervisor tick: shutdown escalation ───
            _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {
                if let Some(start) = shutdown_start {
                    let elapsed = start.elapsed();
                    if elapsed >= std::time::Duration::from_secs(25) && !escalated_to_fast {
                        warn!(
                            elapsed_secs = elapsed.as_secs(),
                            "PostgreSQL shutdown taking longer than 25s — escalating to FAST shutdown (SIGINT)"
                        );
                        escalated_to_fast = true;
                        forward_signal(pg_pid, Signal::SIGINT);
                    } else if elapsed >= std::time::Duration::from_secs(45) && !escalated_to_immediate {
                        warn!(
                            elapsed_secs = elapsed.as_secs(),
                            "PostgreSQL shutdown taking longer than 45s — escalating to IMMEDIATE shutdown (SIGQUIT)"
                        );
                        escalated_to_immediate = true;
                        forward_signal(pg_pid, Signal::SIGQUIT);
                    }
                }
            }
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────

fn forward_signal(pid: Pid, sig: Signal) {
    if let Err(e) = kill(pid, sig) {
        warn!(pid = pid.as_raw(), signal = ?sig, error = %e, "failed to forward signal to child");
    }
}
