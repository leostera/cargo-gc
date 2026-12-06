//! Capturing Cargo's stderr on Windows, and outliving Ctrl-C.
//!
//! Windows has no pseudo-terminal for one stream alone: a pseudo-console would take over the
//! child's whole console, stdin and stdout included. So Cargo's stderr is always a pipe, and
//! when cargo-gc's own stderr is a console, cargo-gc tells Cargo what a console would have:
//! colors, a progress bar, and its width. Cargo writes colors as ANSI sequences then, so
//! cargo-gc turns on their processing in its console. Programs that `cargo run` and
//! `cargo test` start see a pipe for stderr.

use std::env;
use std::io::{self, IsTerminal};
use std::os::windows::io::AsRawHandle;
use std::process::{Command, ExitStatus, Stdio};

use windows_sys::Win32::System::Console::{
    CONSOLE_MODE, CONSOLE_SCREEN_BUFFER_INFO, CTRL_BREAK_EVENT, CTRL_C_EVENT, ENABLE_VIRTUAL_TERMINAL_PROCESSING,
    GetConsoleMode, GetConsoleScreenBufferInfo, SetConsoleCtrlHandler, SetConsoleMode,
};

use super::Spawned;

/// The exit status of a process ended by Ctrl-C or Ctrl-Break: `STATUS_CONTROL_C_EXIT`.
const CONTROL_C_EXIT: i32 = 0xC000_013Au32 as i32;

/// Spawns `command` with a stderr cargo-gc reads from the returned reader.
pub fn spawn_capturing_stderr(mut command: Command) -> io::Result<Spawned> {
    if io::stderr().is_terminal() && forwards_colors() {
        set_unless_configured(&mut command, "CARGO_TERM_COLOR", "always".into());
        if let Some(width) = console_width() {
            set_unless_configured(&mut command, "CARGO_TERM_PROGRESS_WHEN", "always".into());
            set_unless_configured(&mut command, "CARGO_TERM_PROGRESS_WIDTH", width.to_string());
        }
    }
    command.stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let pipe = child.stderr.take().expect("stderr is piped");
    Ok(Spawned { child, stderr: Box::new(pipe) })
}

/// Sets `key` for Cargo, unless the person already chose a value.
fn set_unless_configured(command: &mut Command, key: &str, value: String) {
    if env::var_os(key).is_none() {
        command.env(key, value);
    }
}

/// Turns on ANSI sequences in cargo-gc's console, and says whether they work there.
fn forwards_colors() -> bool {
    let handle = io::stderr().as_raw_handle();
    let mut mode: CONSOLE_MODE = 0;
    // SAFETY: the handle is our stderr, a console; the pointer is valid.
    unsafe {
        GetConsoleMode(handle, &mut mode) != 0
            && (mode & ENABLE_VIRTUAL_TERMINAL_PROCESSING != 0
                || SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) != 0)
    }
}

/// The width of cargo-gc's console window, in columns.
fn console_width() -> Option<u16> {
    // SAFETY: the struct is plain data, filled in before it is read.
    let mut info: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: the handle is our stderr; the pointer is valid.
    if unsafe { GetConsoleScreenBufferInfo(io::stderr().as_raw_handle(), &mut info) } == 0 {
        return None;
    }
    let width = i32::from(info.srWindow.Right) - i32::from(info.srWindow.Left) + 1;
    u16::try_from(width).ok().filter(|width| *width > 0)
}

pub fn was_interrupted(status: ExitStatus) -> bool {
    status.code() == Some(CONTROL_C_EXIT)
}

pub fn exit_like(status: ExitStatus) -> ! {
    std::process::exit(status.code().unwrap_or(1))
}

/// Ctrl-C and Ctrl-Break reach Cargo from the console directly, so cargo-gc only outlives
/// them, to report and exit like Cargo did.
unsafe extern "system" fn outlive(event: u32) -> windows_sys::core::BOOL {
    i32::from(event == CTRL_C_EVENT || event == CTRL_BREAK_EVENT)
}

pub fn outlive_interrupts(_child: u32) {
    // A handler routine, unlike ignoring Ctrl-C, is not inherited by child processes.
    // SAFETY: the handler only compares its argument.
    unsafe { SetConsoleCtrlHandler(Some(outlive), 1) };
}
