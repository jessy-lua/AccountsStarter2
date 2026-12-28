//! Console + file logging.
//!
//! Both outputs are opt-in (see the argument parsing in `main.rs`):
//!
//! * `-console` shows a console window — the log then goes to **the console
//!   only** (the parent's console when the program was started from a
//!   terminal, otherwise a new window).
//! * `-log` opens `accounts_starter.log` next to the executable — the log
//!   then goes to **the file only**.
//! * Without either argument there is **no logging at all**: the program is
//!   a windows-subsystem app and shows nothing by default.
//!
//! Everything happens in-process — no helper programs are spawned.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, SYSTEMTIME};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Console::{
    AllocConsole, AttachConsole, GetConsoleWindow, SetStdHandle, STD_ERROR_HANDLE,
    STD_OUTPUT_HANDLE,
};
use windows::Win32::System::SystemInformation::GetLocalTime;

/// The log file handle (opened next to the executable with `-log`).
static LOG_FILE: Mutex<Option<File>> = Mutex::new(None);

/// Whether log lines go to the console — set when a console was asked for
/// (`-console`) or attached. Without it nothing is written to stdout, not
/// even when the process inherited the console of a terminal it was started
/// from.
static LOG_TO_CONSOLE: AtomicBool = AtomicBool::new(false);

/// Whether debug messages are printed.
static DEBUG_ENABLED: AtomicBool = AtomicBool::new(false);

/// `ATTACH_PARENT_PROCESS` — attach to the console of the parent process.
const ATTACH_PARENT_PROCESS: u32 = 0xFFFFFFFF;

/// Re-binds stdout/stderr to the console we are attached to (Rust cached the
/// old handles at startup).
fn rebind_stdio() {
    unsafe {
        let conout: &[u16] = &[
            'C' as u16, 'O' as u16, 'N' as u16, 'O' as u16, 'U' as u16, 'T' as u16, '$' as u16, 0,
        ];
        let out = CreateFileW(
            PCWSTR::from_raw(conout.as_ptr()),
            (GENERIC_WRITE | GENERIC_READ).0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        );
        if let Ok(handle) = out {
            let _ = SetStdHandle(STD_OUTPUT_HANDLE, handle);
            let _ = SetStdHandle(STD_ERROR_HANDLE, handle);
        }
    }
}

/// Attaches to the console of the parent process, when there is one.
///
/// Returns `true` when a console is available afterwards. The diagnostic
/// modes only attach — they never open a window, because the product starts
/// the `--protect`/`--harvest` helpers without one on purpose.
pub fn attach_parent_console() -> bool {
    // If we already have a console window, nothing to do.
    if unsafe { GetConsoleWindow() }.is_invalid()
        && unsafe { AttachConsole(ATTACH_PARENT_PROCESS) }.is_err()
    {
        return false;
    }
    rebind_stdio();
    LOG_TO_CONSOLE.store(true, Ordering::Relaxed);
    true
}

/// Makes sure we have a console to write to: the parent's console when the
/// program was started from a terminal, otherwise a new console window (the
/// `-console` argument).
pub fn init_console() {
    if !attach_parent_console() {
        // Otherwise create our own console window.
        let _ = unsafe { AllocConsole() };
        rebind_stdio();
        LOG_TO_CONSOLE.store(true, Ordering::Relaxed);
    }
}

/// Opens the log file next to the executable — called only for `-log`, the
/// file is otherwise never created. Failures are ignored — logging to the
/// console still works.
pub fn init_log_file() {
    let Some(path) = log_file_path() else {
        return;
    };
    let file = OpenOptions::new().create(true).append(true).open(path);
    if let Ok(file) = file {
        if let Ok(mut slot) = LOG_FILE.lock() {
            *slot = Some(file);
        }
    }
}

/// Path of the log file (`accounts_starter.log` next to the executable).
pub fn log_file_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    Some(dir.join("accounts_starter.log"))
}

/// Enables/disables debug logging.
pub fn set_debug(enabled: bool) {
    DEBUG_ENABLED.store(enabled, Ordering::Relaxed);
}

/// Returns the last Win32 error code.
pub fn last_error() -> u32 {
    unsafe { windows::Win32::Foundation::GetLastError() }.0
}

/// Formats the current local time as `HH:MM:SS.mmm`.
fn timestamp() -> String {
    let st: SYSTEMTIME = unsafe { GetLocalTime() };
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        st.wHour, st.wMinute, st.wSecond, st.wMilliseconds
    )
}

/// Writes a log line to the console and the log file — each of the two only
/// when it was asked for (`-console` / `-log`); with neither argument the
/// line goes nowhere.
pub fn log(level: &str, message: &str) {
    let line = format!("[{}] [{}] {}\n", timestamp(), level, message);

    // Console.
    if LOG_TO_CONSOLE.load(Ordering::Relaxed) {
        let mut stdout = std::io::stdout();
        let _ = stdout.write_all(line.as_bytes());
        let _ = stdout.flush();
    }

    // File.
    // A panic in another thread while it held the lock must not silence the
    // log for good — the poisoned lock is taken over.
    let mut slot = LOG_FILE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(file) = slot.as_mut() {
        let _ = file.write_all(line.as_bytes());
        let _ = file.flush();
    }
}

/// Makes panics go through the log (`-console` / `-log`).
///
/// Without either argument a panic leaves no trace anywhere — there is no
/// console and no file. What Rust prints by default is kept.
pub fn install_panic_hook() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let payload = info.payload();
        let message = payload
            .downcast_ref::<&str>()
            .map(|text| (*text).to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "panic of an unknown kind".to_string());
        let location = info
            .location()
            .map(|location| location.to_string())
            .unwrap_or_else(|| "an unknown location".to_string());
        let thread = std::thread::current();
        let thread = thread.name().unwrap_or("an unnamed thread").to_string();
        log("PANIC", &format!("{message} in '{thread}' at {location}"));
        default(info);
    }));
}

/// Logs an informational message.
pub fn info(message: impl AsRef<str>) {
    log("INFO", message.as_ref());
}

/// Logs a debug message (only shown when debug logging is enabled).
pub fn debug(message: impl AsRef<str>) {
    if DEBUG_ENABLED.load(Ordering::Relaxed) {
        log("DEBUG", message.as_ref());
    }
}

/// Logs a warning.
pub fn warn(message: impl AsRef<str>) {
    log("WARN", message.as_ref());
}

/// Logs an error.
pub fn error(message: impl AsRef<str>) {
    log("ERR ", message.as_ref());
}

/// Milliseconds since the process started.
pub fn elapsed_ms() -> u128 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let start = START.get_or_init(std::time::Instant::now);
    start.elapsed().as_millis()
}

/// Formats a duration as `250ms` / `1.5s`.
pub fn format_duration(ms: u128) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else {
        format!("{:.1}s", ms as f64 / 1000.0)
    }
}
