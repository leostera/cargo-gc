//! Runs a Cargo command as if it were run directly, and reads which units it consulted.
//!
//! The command gets cargo-gc's stdin and stdout, and a stderr that cargo-gc reads through a
//! [`LogFilter`]. `CARGO_LOG` asks Cargo to log each unit's fingerprint path, and the filter
//! removes those lines. How stderr is captured so that Cargo still behaves as in a terminal,
//! and how interrupts are outlived, depends on the platform: see `unix.rs` and `windows.rs`.
//! Ctrl-C reaches Cargo from the terminal as usual; cargo-gc waits for it to exit and exits
//! the same way.

use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::process::{Child, Command, ExitStatus};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, SystemTime};

use crate::cargo_log::{self, Echo, LogFilter, LoggedUnit};

#[cfg(unix)]
mod pty;
#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as os;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as os;

/// A spawned Cargo, and the reader its stderr reaches cargo-gc through.
pub struct Spawned {
    pub child: Child,
    pub stderr: Box<dyn Read + Send>,
}

/// How to run Cargo with `CARGO_LOG`.
#[derive(Debug, PartialEq, Eq)]
struct LogSetting {
    /// Whether the log's lines reach the terminal.
    echo: Echo,
    cargo_log: OsString,
}

/// How Cargo exited, and the fingerprint paths it logged.
struct Forwarded {
    status: ExitStatus,
    units: Vec<LoggedUnit>,
}

/// What a wrapped Cargo command did.
pub struct CargoRun {
    pub status: ExitStatus,
    /// Every fingerprint path Cargo logged, fresh units included.
    pub units: Vec<LoggedUnit>,
    pub started_at: SystemTime,
}

impl CargoRun {
    /// Whether the command was stopped by an interrupt, like Ctrl-C, rather than finishing.
    pub fn was_interrupted(&self) -> bool {
        os::was_interrupted(self.status)
    }
}

/// Runs `cargo <args>`.
pub fn run(args: &[OsString]) -> io::Result<CargoRun> {
    let started_at = crate::state::fs_now();
    let LogSetting { echo, cargo_log } = cargo_log_setting(std::env::var_os("CARGO_LOG"));
    let mut command = Command::new(cargo_program(args));
    command.args(args).env("CARGO_LOG", cargo_log);

    let Spawned { mut child, stderr } = os::spawn_capturing_stderr(command)?;
    os::outlive_interrupts(child.id());
    let chunks = read_in_background(stderr);
    let Forwarded { status, units } = forward_stderr(&mut child, &chunks, echo)?;
    Ok(CargoRun { status, units, started_at })
}

/// Exits the way `status` says the command exited: with its code, or by its signal.
pub use os::exit_like;

/// The `CARGO_LOG` to run Cargo with, and whether its lines reach the terminal: if the
/// person set `CARGO_LOG`, they see everything it asks for, and cargo-gc's lines too.
fn cargo_log_setting(existing: Option<OsString>) -> LogSetting {
    match existing.filter(|value| !value.is_empty()) {
        Some(mut value) => {
            value.push(",");
            value.push(cargo_log::DIRECTIVE);
            LogSetting { echo: Echo::Keep, cargo_log: value }
        }
        None => LogSetting { echo: Echo::Strip, cargo_log: OsString::from(cargo_log::DIRECTIVE) },
    }
}

/// The Cargo to run: the one that ran `cargo gc`, unless the command picks a toolchain with
/// `+toolchain`, which only rustup's `cargo` understands.
fn cargo_program(args: &[OsString]) -> OsString {
    let picks_toolchain = args.first().is_some_and(|arg| arg.as_encoded_bytes().starts_with(b"+"));
    std::env::var_os("CARGO").filter(|_| !picks_toolchain).unwrap_or_else(|| OsStr::new("cargo").to_owned())
}

/// Reads `reader` on a thread of its own, sending each chunk as it arrives. The channel
/// closes when the reader ends: every writer closed it, or it failed.
fn read_in_background(mut reader: Box<dyn Read + Send>) -> Receiver<Vec<u8>> {
    let (chunks, received) = mpsc::channel();
    thread::spawn(move || {
        let mut buffer = vec![0u8; 16 * 1024];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => {
                    if chunks.send(buffer[..read].to_vec()).is_err() {
                        break;
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                // A pseudo-terminal reports an error, not the end, once every writer closed it.
                Err(_) => break,
            }
        }
    });
    received
}

/// Forwards Cargo's stderr through the filter until it closes, or until Cargo exited and
/// nothing more arrives, which a background process that inherited stderr would otherwise
/// delay forever.
fn forward_stderr(child: &mut Child, chunks: &Receiver<Vec<u8>>, echo: Echo) -> io::Result<Forwarded> {
    const QUIET_AFTER_EXIT: Duration = Duration::from_millis(100);
    let mut filter = LogFilter::new(echo);
    let mut out = Vec::new();
    let mut terminal = io::stderr();
    let mut exited = None;
    loop {
        match chunks.recv_timeout(QUIET_AFTER_EXIT) {
            Ok(chunk) => {
                out.clear();
                filter.feed(&chunk, &mut out);
                // Our stderr going away must not stop Cargo, so keep reading regardless.
                let _ = terminal.write_all(&out);
            }
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) if exited.is_some() => break,
            Err(RecvTimeoutError::Timeout) => exited = child.try_wait()?,
        }
    }
    out.clear();
    filter.finish(&mut out);
    let _ = terminal.write_all(&out);
    let status = match exited {
        Some(status) => status,
        None => child.wait()?,
    };
    Ok(Forwarded { status, units: filter.units().to_vec() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cargo_log_the_person_set_is_kept_and_shown() {
        let LogSetting { echo, cargo_log } = cargo_log_setting(Some("cargo::ops=trace".into()));
        assert_eq!(echo, Echo::Keep);
        assert_eq!(cargo_log, OsString::from(format!("cargo::ops=trace,{}", cargo_log::DIRECTIVE)));
        assert_eq!(cargo_log_setting(Some("".into())).echo, Echo::Strip);
        assert_eq!(
            cargo_log_setting(None),
            LogSetting { echo: Echo::Strip, cargo_log: OsString::from(cargo_log::DIRECTIVE) }
        );
    }

    #[test]
    fn toolchain_overrides_go_through_rustup() {
        assert_eq!(cargo_program(&["+nightly".into(), "build".into()]), OsString::from("cargo"));
    }
}
