use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE,
    WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX,
    SECURITY_IDENTIFICATION,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, GetNamedPipeServerProcessId,
    PeekNamedPipe, WaitNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_WAIT,
};
use windows::Win32::System::Threading::{
    CreateEventW, OpenEventW, OpenProcess, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE,
    INFINITE, PROCESS_SYNCHRONIZE,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use crate::config::log_msg;
use crate::winutil::{current_user_sd, same_user_as_current, wide_z};

// The pipe, event, mutex and window class keep the old product name so that a
// Colorway build and an installed older version still find each other.
pub const PIPE_NAME: &str = r"\\.\pipe\MonitorProfileIPC";
pub const OPEN_LAB_EVENT: &str = r"Local\MonitorProfileOpenLab";
/// The dashboard applies a profile itself and tells the daemon that the user chose it.
pub const MANUAL_CHOICE: &str = "manual-choice";
/// Asks for an `actions::Snapshot` as one line of JSON.
pub const SNAPSHOT: &str = "snapshot";

/// The status report without the title of what is playing, for `--mcp`.
pub const STATUS_NEUTRAL: &str = "status-neutral";

/// `MANUAL_CHOICE` with the profile, so the tray knows what the last switch was.
pub fn manual_choice(profile: &str) -> String {
    format!("{MANUAL_CHOICE} {profile}")
}

/// The profile of a `manual_choice` command.
pub fn chosen_profile(cmd: &str) -> Option<&str> {
    let name = cmd.strip_prefix(MANUAL_CHOICE)?.strip_prefix(' ')?.trim();
    (!name.is_empty()).then_some(name)
}

fn wide(name: &str) -> Vec<u16> {
    name.encode_utf16().chain(Some(0)).collect()
}

const BUSY: i32 = 231; // ERROR_PIPE_BUSY
const MISSING: i32 = 2; // ERROR_FILE_NOT_FOUND

/// Connects to the tray. A busy pipe is waited for, and with `wait_for_missing` also one
/// that is not there yet.
fn open_pipe(pipe: &str, wait_for_missing: bool) -> std::io::Result<File> {
    use std::os::windows::io::AsRawHandle;
    let name = wide_z(pipe);
    let mut attempt = 0;
    loop {
        let opened = OpenOptions::new()
            .read(true)
            .write(true)
            // Whoever answers may learn who we are, but not act as us.
            .security_qos_flags(SECURITY_IDENTIFICATION.0)
            .open(pipe);
        let error = match opened {
            Ok(f) => {
                // Reject pipe-squatting servers belonging to another Windows account.
                let mut server_pid = 0u32;
                let ok = unsafe {
                    GetNamedPipeServerProcessId(HANDLE(f.as_raw_handle()), &mut server_pid)
                }
                .is_ok();
                if !ok || !same_user_as_current(server_pid) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "pipe server user could not be verified",
                    ));
                }
                return Ok(f);
            }
            Err(e) => e,
        };
        attempt += 1;
        match error.raw_os_error() {
            Some(BUSY) if attempt < 10 => {
                let _ = unsafe { WaitNamedPipeW(PCWSTR(name.as_ptr()), 500) };
            }
            Some(MISSING) if wait_for_missing && attempt < 5 => {
                thread::sleep(Duration::from_millis(50));
            }
            _ => return Err(error),
        }
    }
}

const MAX_COMMAND_BYTES: usize = 64 * 1024;
const MAX_REPLY_BYTES: usize = 4 * 1024 * 1024;

/// Reads a bounded reply from a synchronous client pipe handle with a hard deadline,
/// so a stalled or flooding peer cannot block or OOM the caller.
fn read_reply_bounded(f: &mut File, limit: Duration) -> Result<Vec<u8>, String> {
    use std::os::windows::io::AsRawHandle;
    const ERROR_BROKEN_PIPE: i32 = 109;
    let handle = HANDLE(f.as_raw_handle());
    let deadline = Instant::now() + limit;
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        if out.len() >= MAX_REPLY_BYTES {
            return Err("The tray reply exceeded the 4 MiB limit.".into());
        }
        let mut avail = 0u32;
        if let Err(e) = unsafe { PeekNamedPipe(handle, None, 0, None, Some(&mut avail), None) } {
            if e.code()
                == windows::Win32::Foundation::WIN32_ERROR(ERROR_BROKEN_PIPE as u32).to_hresult()
                || !out.is_empty()
            {
                return Ok(out);
            }
            return Err(format!("The tray reply failed: {e}"));
        }
        if avail == 0 {
            if Instant::now() >= deadline {
                return Err("The tray reply timed out.".into());
            }
            thread::sleep(Duration::from_millis(10));
            continue;
        }
        let want = (avail as usize)
            .min(buf.len())
            .min(MAX_REPLY_BYTES - out.len());
        match f.read(&mut buf[..want]) {
            Ok(0) => return Ok(out),
            Err(e) if e.raw_os_error() == Some(ERROR_BROKEN_PIPE) => return Ok(out),
            Err(e) => return Err(format!("The tray reply failed: {e}")),
            Ok(n) => out.extend_from_slice(&buf[..n]),
        }
    }
}

/// Sends a single-line command to the running Tray daemon via Named Pipe.
pub fn send_command(cmd: &str) -> Result<String, String> {
    send_at(PIPE_NAME, cmd)
}

fn send_at(pipe: &str, cmd: &str) -> Result<String, String> {
    let line = format!("{cmd}\n");
    if line.len() > MAX_COMMAND_BYTES {
        return Err("The request is too long.".into());
    }
    let mut f = open_pipe(pipe, false).map_err(|e| format!("IPC not reachable: {e}"))?;
    f.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
    let reply = read_reply_bounded(&mut f, CLIENT_LIMIT)?;
    Ok(String::from_utf8_lossy(&reply).into_owned())
}

pub const NOT_RUNNING: &str = "The Colorway tray app is not running. Start Colorway and try again.";

/// A command whose answer matters. Waits for a busy tray and says what went wrong.
pub fn request(cmd: &str) -> Result<String, String> {
    request_at(PIPE_NAME, cmd)
}

fn request_at(pipe: &str, cmd: &str) -> Result<String, String> {
    let line = format!("{cmd}\n");
    if line.len() > MAX_COMMAND_BYTES {
        return Err("The request is too long.".into());
    }
    let mut f = open_pipe(pipe, true).map_err(|e| match e.raw_os_error() {
        Some(MISSING) => NOT_RUNNING.to_string(),
        _ => format!("The tray app cannot be reached: {e}"),
    })?;
    f.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
    let reply = read_reply_bounded(&mut f, CLIENT_LIMIT)?;
    read_reply(String::from_utf8_lossy(&reply).into_owned())
}

fn read_reply(reply: String) -> Result<String, String> {
    if let Some(error) = reply.strip_prefix("error: ") {
        return Err(error.to_string());
    }
    match reply.as_str() {
        "" => Err("The tray app did not answer.".into()),
        "unknown" => Err("The running tray app is older than this program. Restart it.".into()),
        _ => Ok(reply),
    }
}

/// Signals legacy `Local\MonitorProfileOpenLab` event (also wakes up an older C# instance if running).
pub fn signal_open_lab_event() -> bool {
    let name: Vec<u16> = OPEN_LAB_EVENT.encode_utf16().chain(Some(0)).collect();
    unsafe {
        if let Ok(h) = OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(name.as_ptr())) {
            let ok = SetEvent(h).is_ok();
            let _ = CloseHandle(h);
            return ok;
        }
    }
    false
}

/// Spawns both the Named Pipe IPC server and the legacy `OpenLab` event listener.
/// `handler` gets the command and the sender's process id (0 if unknown).
pub fn start_server<F>(stop: Arc<AtomicBool>, handler: F)
where
    F: Fn(&str, u32) -> String + Send + Sync + 'static,
{
    let handler = Arc::new(handler);

    // 1. Legacy Named Event listener (for `Farblabor.lnk` / `--lab`), protected with current-user DACL.
    {
        let stop = Arc::clone(&stop);
        let handler = Arc::clone(&handler);
        thread::Builder::new()
            .name("ipc-openlab-event".into())
            .spawn(move || {
                let Some(sd) = current_user_sd() else {
                    log_msg(
                        "IPC event disabled: could not create current-user security descriptor",
                    );
                    return;
                };
                let sa = sd.as_security_attributes();
                let name = wide_z(OPEN_LAB_EVENT);
                unsafe {
                    let Ok(ev) = CreateEventW(Some(&sa), false, false, PCWSTR(name.as_ptr()))
                    else {
                        return;
                    };
                    while !stop.load(Ordering::Relaxed) {
                        if WaitForSingleObject(ev, 500) == WAIT_OBJECT_0 {
                            if stop.load(Ordering::Relaxed) {
                                break;
                            }
                            let _ = handler("open-lab", 0);
                        }
                    }
                    let _ = CloseHandle(ev);
                }
            })
            .ok();
    }

    // 2. Named Pipe server (CLI sync + Color Lab lifecycle)
    thread::Builder::new()
        .name("ipc-pipe-server".into())
        .spawn(move || serve_pipe(PIPE_NAME, &stop, CLIENT_LIMIT, &*handler))
        .ok();
}

/// How long a client may take to send its command, and to take the answer.
const CLIENT_LIMIT: Duration = Duration::from_secs(2);

struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// A new instance of the pipe, for clients on this computer. With `first` it fails if the
/// name is already offered by anyone.
fn create_pipe(name: &[u16], first: bool) -> windows::core::Result<Owned> {
    let Some(sd) = current_user_sd() else {
        log_msg("IPC pipe refused: could not build current-user DACL");
        return Err(windows::core::Error::from_hresult(
            windows::Win32::Foundation::E_ACCESSDENIED,
        ));
    };
    let sa = sd.as_security_attributes();
    let mut open = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
    if first {
        open |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    let h = unsafe {
        CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            open,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            2,
            4096,
            4096,
            0,
            Some(&sa),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(windows::core::Error::from_win32());
    }
    Ok(Owned(h))
}

/// The first instance. While the name is taken, tries again, ever less often.
fn claim_pipe(name: &[u16], stop: &AtomicBool) -> Option<Owned> {
    let mut wait = Duration::from_millis(250);
    let mut told = false;
    while !stop.load(Ordering::Relaxed) {
        match create_pipe(name, true) {
            Ok(pipe) => {
                if told {
                    log_msg("The command pipe is free again, commands work.");
                }
                return Some(pipe);
            }
            Err(e) if !told => {
                log_msg(&format!(
                    "Another program holds the command pipe, no commands until it is free: {e}"
                ));
                told = true;
            }
            Err(_) => {}
        }
        // Sleep in short slices so shutdown interrupts promptly.
        let mut slept = Duration::ZERO;
        while slept < wait && !stop.load(Ordering::Relaxed) {
            let step = (wait - slept).min(Duration::from_millis(200));
            thread::sleep(step);
            slept += step;
        }
        wait = (wait * 2).min(Duration::from_secs(30));
    }
    None
}

/// Waits for an overlapped call and cancels it after `limit` milliseconds. Returns the
/// number of bytes, or `None` if the call failed or was cancelled.
fn finish(
    pipe: &Owned,
    overlapped: &OVERLAPPED,
    started: windows::core::Result<()>,
    limit: u32,
) -> Option<u32> {
    if let Err(e) = started {
        if e.code() != ERROR_IO_PENDING.to_hresult() {
            return None;
        }
        if unsafe { WaitForSingleObject(overlapped.hEvent, limit) } != WAIT_OBJECT_0 {
            let _ = unsafe { CancelIoEx(pipe.0, Some(overlapped)) };
        }
    }
    let mut done = 0u32;
    // Waits until the system has let go of buffer and `overlapped`, also after a cancel.
    unsafe { GetOverlappedResult(pipe.0, overlapped, &mut done, true) }.ok()?;
    Some(done)
}

/// Serves one client after the other until `stop`; one more connection wakes it then.
fn serve_pipe(
    name: &str,
    stop: &AtomicBool,
    limit: Duration,
    handler: &impl Fn(&str, u32) -> String,
) {
    let name = wide(name);
    let event = match unsafe { CreateEventW(None, true, false, PCWSTR::null()) } {
        Ok(event) => Owned(event),
        Err(e) => return log_msg(&format!("No command pipe: {e}")),
    };
    let overlapped = || OVERLAPPED {
        hEvent: event.0,
        ..Default::default()
    };
    let limit_ms = u32::try_from(limit.as_millis()).unwrap_or(INFINITE);
    let mut next = None;
    while !stop.load(Ordering::Relaxed) {
        let Some(pipe) = next.take().or_else(|| claim_pipe(&name, stop)) else {
            break;
        };

        let mut wait = overlapped();
        let connected = match unsafe { ConnectNamedPipe(pipe.0, Some(&mut wait)) } {
            Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => true,
            started => finish(&pipe, &wait, started, INFINITE).is_some(),
        };
        if stop.load(Ordering::Relaxed) {
            break;
        }
        // Made before this instance closes, so the name is never free for others.
        next = create_pipe(&name, false).ok();
        if !connected {
            continue;
        }

        // Single overall deadline per connection prevents Slowloris stalls on the IPC thread.
        let deadline = Instant::now() + limit;
        let mut acc = Vec::new();
        let mut chunk = [0u8; 2048];
        let mut saw_newline = false;
        while acc.len() < MAX_COMMAND_BYTES {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let rem_ms = u32::try_from(remaining.as_millis())
                .unwrap_or(limit_ms)
                .max(1);
            let mut read = overlapped();
            let started = unsafe { ReadFile(pipe.0, Some(&mut chunk), None, Some(&mut read)) };
            let Some(length) = finish(&pipe, &read, started, rem_ms) else {
                break;
            };
            if length == 0 {
                break;
            }
            let slice = &chunk[..length as usize];
            if let Some(nl) = slice.iter().position(|&b| b == b'\n') {
                acc.extend_from_slice(&slice[..nl]);
                saw_newline = true;
                break;
            }
            acc.extend_from_slice(slice);
        }
        // Only dispatch complete newline-terminated commands (prevents truncated command execution).
        if !saw_newline || acc.is_empty() || acc.len() >= MAX_COMMAND_BYTES {
            continue;
        }
        let request = String::from_utf8_lossy(&acc).trim().to_string();
        let mut client = 0u32;
        if unsafe { GetNamedPipeClientProcessId(pipe.0, &mut client) }.is_err() {
            client = 0;
        }
        let reply = handler(&request, client);
        let rem_write = u32::try_from(
            deadline
                .saturating_duration_since(Instant::now())
                .as_millis(),
        )
        .unwrap_or(limit_ms)
        .max(1000);
        let mut write = overlapped();
        let started = unsafe { WriteFile(pipe.0, Some(reply.as_bytes()), None, Some(&mut write)) };
        finish(&pipe, &write, started, rem_write);
        // `pipe` closes without `DisconnectNamedPipe`, which would drop an answer not yet
        // read, and without `FlushFileBuffers`, which waits for a client that never reads.
    }
}

/// Wakes up the blocking `ConnectNamedPipe` on shutdown by doing a dummy connect.
pub fn wake_server_for_shutdown() {
    let _ = send_command("noop");
    let _ = signal_open_lab_event();
}

/// Processes that have used the Color Lab, and whether they have it open now. The daemon
/// pauses automatic and watchdog (`paused`) while one is open.
#[derive(Default)]
pub struct LabSessions(Mutex<BTreeMap<u32, bool>>);

impl LabSessions {
    fn lock(&self) -> MutexGuard<'_, BTreeMap<u32, bool>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// True for a process not seen before: watch it with `on_process_exit`.
    /// Rejects `pid == 0` so an unidentified client can never freeze automation forever.
    pub fn start(&self, pid: u32, paused: &AtomicBool) -> bool {
        if pid == 0 {
            return false;
        }
        let mut open = self.lock();
        paused.store(true, Ordering::SeqCst);
        open.insert(pid, true).is_none()
    }

    /// Rolls back a `start()` when `on_process_exit` could not attach to `pid`.
    pub fn rollback(&self, pid: u32, paused: &AtomicBool) {
        let mut open = self.lock();
        open.remove(&pid);
        let any = open.values().any(|&o| o);
        paused.store(any, Ordering::SeqCst);
    }

    /// True if no Color Lab is open any more. Keeps the PID mapped to `false` so re-opening
    /// Color Lab in the same process does not register a duplicate exit watcher; `exited()` removes it.
    pub fn end(&self, pid: u32, paused: &AtomicBool) -> bool {
        let mut open = self.lock();
        if let Some(o) = open.get_mut(&pid) {
            *o = false;
        }
        let any = open.values().any(|&o| o);
        paused.store(any, Ordering::SeqCst);
        !any
    }

    /// True if the process had the last open Color Lab, i.e. it died without `lab-end`.
    pub fn exited(&self, pid: u32, paused: &AtomicBool) -> bool {
        let mut open = self.lock();
        if open.remove(&pid) != Some(true) {
            return false;
        }
        let any = open.values().any(|&o| o);
        paused.store(any, Ordering::SeqCst);
        !any
    }
}

/// Runs `on_exit` on its own thread once the process has ended. False if it cannot be watched.
pub fn on_process_exit(pid: u32, on_exit: impl FnOnce() + Send + 'static) -> bool {
    if pid == 0 {
        return false;
    }
    let Ok(handle) = (unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }) else {
        return false;
    };
    let raw = handle.0 as isize;
    let spawned = thread::Builder::new()
        .name("ipc-process-exit".into())
        .spawn(move || {
            let owned = Owned(HANDLE(raw as *mut _));
            let ended = unsafe { WaitForSingleObject(owned.0, INFINITE) } == WAIT_OBJECT_0;
            drop(owned);
            if ended {
                on_exit();
            }
        });
    if spawned.is_err() {
        let _ = unsafe { CloseHandle(handle) };
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;

    /// Never the real pipe here: an installed tray would obey.
    #[test]
    fn without_a_tray_the_request_says_so() {
        let nobody = format!(r"\\.\pipe\mp-test-nobody-{}", std::process::id());
        assert_eq!(request_at(&nobody, SNAPSHOT), Err(NOT_RUNNING.into()));
        assert!(request_at(&nobody, &"x".repeat(MAX_COMMAND_BYTES + 10))
            .unwrap_err()
            .contains("too long"));
    }

    fn test_pipe(name: &str) -> String {
        format!(r"\\.\pipe\mp-test-{name}-{}", std::process::id())
    }

    /// A server that echoes on its own pipe, and what stops it.
    struct Server {
        pipe: String,
        stop: Arc<AtomicBool>,
        thread: Option<thread::JoinHandle<()>>,
    }

    impl Server {
        fn start(name: &str) -> Self {
            let pipe = test_pipe(name);
            let stop = Arc::new(AtomicBool::new(false));
            let (served, stopped) = (pipe.clone(), Arc::clone(&stop));
            let thread = thread::spawn(move || {
                serve_pipe(
                    &served,
                    &stopped,
                    Duration::from_millis(300),
                    &|cmd, _| match cmd {
                        "big" => "x".repeat(100_000),
                        _ => format!("got {cmd}"),
                    },
                );
            });
            Self {
                pipe,
                stop,
                thread: Some(thread),
            }
        }

        /// A client that has only connected so far.
        fn connect(&self) -> File {
            for _ in 0..200 {
                if let Ok(f) = open_pipe(&self.pipe, false) {
                    return f;
                }
                thread::sleep(Duration::from_millis(10));
            }
            panic!("the test pipe did not appear");
        }

        /// The answer to another client, which must not wait for ever.
        fn ask(&self, send: fn(&str, &str) -> Result<String, String>) -> String {
            let pipe = self.pipe.clone();
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || {
                let _ = tx.send(send(&pipe, "hello"));
            });
            rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap()
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            if thread::panicking() {
                return;
            }
            self.stop.store(true, Ordering::SeqCst);
            drop(self.connect());
            let _ = self.thread.take().map(thread::JoinHandle::join);
        }
    }

    #[test]
    fn a_silent_client_does_not_block_the_server() {
        let server = Server::start("silent");
        let _silent = server.connect();
        assert_eq!(server.ask(request_at), "got hello");
    }

    #[test]
    fn a_client_that_never_reads_does_not_block_the_server() {
        let server = Server::start("unread");
        let mut deaf = server.connect();
        deaf.write_all(b"big\n").unwrap();
        assert_eq!(server.ask(request_at), "got hello");
    }

    #[test]
    fn an_answer_stays_readable_after_the_server_moved_on() {
        let server = Server::start("late");
        let mut slow = server.connect();
        slow.write_all(b"slow\n").unwrap();
        assert_eq!(server.ask(request_at), "got hello");
        let mut reply = String::new();
        let _ = slow.read_to_string(&mut reply);
        assert_eq!(reply, "got slow");
    }

    #[test]
    fn a_command_waits_for_a_busy_pipe() {
        let server = Server::start("busy");
        // One is being served and one waits: there is no instance left for a third.
        let _first = server.connect();
        let _second = server.connect();
        assert_eq!(server.ask(send_at), "got hello");
    }

    #[test]
    fn a_taken_pipe_name_is_waited_for() {
        let name = wide(&test_pipe("taken"));
        let other = create_pipe(&name, true).unwrap();
        assert!(create_pipe(&name, true).is_err());
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let claimed = claim_pipe(&name, &AtomicBool::new(false)).is_some();
            let _ = tx.send(claimed);
        });
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
        drop(other);
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)), Ok(true));
    }

    #[test]
    fn a_refusal_of_the_tray_is_an_error() {
        assert_eq!(read_reply("error: no".into()), Err("no".into()));
        assert!(read_reply(String::new()).is_err());
        assert!(read_reply("unknown".into()).unwrap_err().contains("older"));
        assert_eq!(read_reply("ok".into()), Ok("ok".into()));
    }

    #[test]
    fn the_choice_from_the_window_carries_the_profile() {
        let cmd = manual_choice("Movies & HDR games (HDR)");
        assert_eq!(chosen_profile(&cmd), Some("Movies & HDR games (HDR)"));
        for other in [
            MANUAL_CHOICE,
            "manual-choice ",
            "manual-choicex y",
            "reload",
        ] {
            assert_eq!(chosen_profile(other), None, "{other}");
        }
    }

    #[test]
    fn a_dying_color_lab_ends_the_pause() {
        let (labs, paused) = (LabSessions::default(), AtomicBool::new(false));
        assert!(labs.start(1, &paused));
        assert!(paused.load(Ordering::SeqCst));
        assert!(labs.exited(1, &paused));
        assert!(!paused.load(Ordering::SeqCst));
    }

    #[test]
    fn an_exit_after_lab_end_or_beside_another_lab_changes_nothing() {
        let (labs, paused) = (LabSessions::default(), AtomicBool::new(false));
        assert!(labs.start(1, &paused));
        assert!(labs.end(1, &paused));
        // The same process opens the lab again: it is watched already.
        assert!(!labs.start(1, &paused));
        assert!(labs.start(2, &paused));
        assert!(!labs.end(1, &paused));
        assert!(paused.load(Ordering::SeqCst));
        assert!(!labs.exited(1, &paused));
        assert!(paused.load(Ordering::SeqCst));
        assert!(labs.end(2, &paused));
        assert!(!labs.exited(2, &paused));
        assert!(!paused.load(Ordering::SeqCst));
    }

    #[test]
    fn reports_when_a_process_is_killed() {
        let mut child = Command::new("cmd")
            .args(["/C", "pause"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let (tx, rx) = mpsc::channel();
        assert!(on_process_exit(child.id(), move || {
            let _ = tx.send(());
        }));
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        child.kill().unwrap();
        assert!(rx.recv_timeout(Duration::from_secs(10)).is_ok());
        let _ = child.wait();
    }

    #[test]
    fn pid_zero_is_rejected_and_rollback_clears_pause() {
        let (labs, paused) = (LabSessions::default(), AtomicBool::new(false));
        assert!(!labs.start(0, &paused));
        assert!(!paused.load(Ordering::SeqCst));
        assert!(labs.start(42, &paused));
        assert!(paused.load(Ordering::SeqCst));
        labs.rollback(42, &paused);
        assert!(!paused.load(Ordering::SeqCst));
    }
}
