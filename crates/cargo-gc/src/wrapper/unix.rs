//! Capturing Cargo's stderr on macOS and Linux, and outliving signals.
//!
//! When cargo-gc's stderr is a terminal, Cargo's is the secondary side of a pseudo-terminal
//! of the same size, so Cargo, rustc and the programs `cargo run` and `cargo test` start all
//! still see a terminal. Otherwise, it is a pipe.

use std::fs::File;
use std::io::{self, IsTerminal};
use std::os::fd::AsFd;
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};

use super::{Spawned, pty};

/// Spawns `command` with a stderr cargo-gc reads from the returned reader.
pub fn spawn_capturing_stderr(mut command: Command) -> io::Result<Spawned> {
    let stderr = io::stderr();
    if stderr.is_terminal() {
        let pty = pty::open_like(stderr.as_fd())?;
        command.stderr(Stdio::from(pty.secondary));
        let child = command.spawn()?;
        // The command holds our copy of the secondary side: close it, so reading ends when
        // Cargo and its children close theirs.
        drop(command);
        return Ok(Spawned { child, stderr: Box::new(File::from(pty.primary)) });
    }
    command.stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let pipe = child.stderr.take().expect("stderr is piped");
    Ok(Spawned { child, stderr: Box::new(pipe) })
}

pub fn was_interrupted(status: ExitStatus) -> bool {
    status.signal().is_some()
}

/// Exits with the child's code, or dies by its signal, as it did.
pub fn exit_like(status: ExitStatus) -> ! {
    if let Some(signal) = status.signal() {
        // SAFETY: restoring the default action and raising are always allowed.
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
            libc::raise(signal);
        }
        std::process::exit(128 + signal);
    }
    std::process::exit(status.code().unwrap_or(1))
}

// While Cargo runs, Ctrl-C and Ctrl-\ reach it from the terminal directly, so cargo-gc only
// outlives them, to report and exit like Cargo did. A termination or hangup sent to cargo-gc
// alone is passed on to Cargo.

static CHILD: AtomicI32 = AtomicI32::new(0);

extern "C" fn outlive(_: libc::c_int) {}

extern "C" fn pass_on(signal: libc::c_int) {
    let child = CHILD.load(Ordering::SeqCst);
    if child > 0 {
        // SAFETY: kill is async-signal-safe.
        unsafe { libc::kill(child, signal) };
    }
}

pub fn outlive_interrupts(child: u32) {
    CHILD.store(child as i32, Ordering::SeqCst);
    for (signal, handler) in [
        (libc::SIGINT, outlive as extern "C" fn(libc::c_int)),
        (libc::SIGQUIT, outlive),
        (libc::SIGTERM, pass_on),
        (libc::SIGHUP, pass_on),
    ] {
        // SAFETY: both handlers are async-signal-safe. Handlers, unlike ignored signals, are
        // reset when a child execs, so nothing Cargo starts inherits them.
        unsafe { libc::signal(signal, handler as libc::sighandler_t) };
    }
}
