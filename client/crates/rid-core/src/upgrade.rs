//! Installs a newer version through the package manager that offers it: without a console window, with
//! what the tool prints passed on as it comes, and with an outcome that says more than an exit code.

use std::ffi::OsString;
use std::io::Read;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Globalization::{CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, GetExitCodeProcess, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME, TerminateProcess, WaitForSingleObject,
};

use crate::inventory::Source;
use crate::proxy::Route;
use crate::pty::{self, Console};
use crate::updates::{self, Update};

/// How often output is passed on; in between it is collected.
const TICK: Duration = Duration::from_millis(100);
/// More lines than this in one tick are a flood nobody reads; the newest are kept.
const LINES_PER_TICK: usize = 100;
const LINE_CHARS: usize = 400;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
}

/// What a tool printed since the last time.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Output {
    pub lines: Vec<String>,
    /// The line a tool keeps rewriting, as it stands now.
    pub status: Option<String>,
    /// Bytes of a download. Only from tools that say so; nothing is estimated.
    pub progress: Option<Progress>,
    /// How far the phase is, where the tool gives that and no bytes.
    #[serde(default)]
    pub percent: Option<u8>,
    /// Set when another phase begins.
    #[serde(default)]
    pub phase: Option<Phase>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Preparing,
    Downloading,
    Installing,
    /// Another installation has to finish first.
    Queued,
}

/// What the user can do about a failure.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Advice {
    InUse,
    InstallerBusy,
    Network,
    DiskFull,
    NeedsAdmin,
    /// The download is not what the package's manifest describes.
    Hash,
    Pinned,
    NotApplicable,
    /// The newer version uses another kind of installer: uninstall first, then install.
    OtherInstaller,
    Reboot,
    Declined,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Done {
    pub ok: bool,
    pub exit_code: u32,
    pub cancelled: bool,
    /// Installed, but Windows has to restart to finish.
    pub reboot: bool,
    pub advice: Option<Advice>,
}

/// Installs `update`. `on_output` hears what the tool prints, about ten times a second at most.
pub fn run(update: &Update, route: &Route, cancel: &AtomicBool, on_output: &mut dyn FnMut(Output)) -> Result<Done, String> {
    let line = updates::upgrade_line(update, route).ok_or("no upgrade command for this package")?;
    run_for(update.source, &line, &route.env(), true, cancel, on_output)
}

/// Runs a command line of `source`'s package manager and says how it went. `installs`: not only a download.
pub(crate) fn run_for(
    source: Source,
    line: &str,
    env: &[(String, OsString)],
    installs: bool,
    cancel: &AtomicBool,
    on_output: &mut dyn FnMut(Output),
) -> Result<Done, String> {
    let mut tail = Tail::default();
    let steps = Steps { source, installs, ..Steps::default() };
    let (exit_code, cancelled) = run_line(line, env, source == Source::Winget, steps, cancel, &mut |output| {
        tail.add(&output.lines);
        on_output(output);
    })?;
    Ok(judge(source, exit_code, cancelled, &tail.0))
}

/// Follows which phase a tool is in. WinGet's words come in the user's language, so it is told from their
/// order: an address, an indicator that moves, and then the next line once the file is there.
#[derive(Default, Clone)]
struct Steps {
    source: Source,
    installs: bool,
    phase: Phase,
    /// An indicator moved since the download was announced.
    moved: bool,
}

impl Steps {
    fn line(&mut self, line: &str) -> Option<Phase> {
        let line = line.trim();
        let begins = |words: &[&str]| words.iter().any(|w| line.starts_with(w));
        let next = match self.source {
            Source::Winget => {
                let mut words = line.split_whitespace().rev();
                let address = words.next().is_some_and(|w| w.starts_with("https://") || w.starts_with("http://")) && words.count() <= 2;
                if address {
                    self.moved = false;
                    Phase::Downloading
                } else if self.phase == Phase::Queued || (self.phase == Phase::Downloading && self.moved) || begins(&["Starting package"]) {
                    Phase::Installing
                } else {
                    return None;
                }
            }
            Source::Pip if begins(&["Downloading "]) => Phase::Downloading,
            Source::Pip if begins(&["Installing collected packages", "Building wheel"]) => Phase::Installing,
            Source::Chocolatey if line.contains("Performing other installation steps") || begins(&["Installing "]) => Phase::Installing,
            Source::Chocolatey if begins(&["Downloading "]) => Phase::Downloading,
            Source::Scoop if begins(&["Downloading "]) => Phase::Downloading,
            Source::Scoop if begins(&["Installing ", "Extracting ", "Uninstalling "]) => Phase::Installing,
            Source::Cargo if begins(&["Downloading ", "Downloaded "]) => Phase::Downloading,
            Source::Cargo if begins(&["Compiling ", "Installing ", "Replacing "]) => Phase::Installing,
            Source::Vcpkg if begins(&["Building ", "Installing "]) => Phase::Installing,
            _ => return None,
        };
        self.enter(next)
    }

    fn enter(&mut self, next: Phase) -> Option<Phase> {
        if next == self.phase || (next == Phase::Installing && !self.installs) {
            return None;
        }
        self.phase = next;
        Some(next)
    }
}

/// The last lines of the output, for finding out why something failed.
#[derive(Default)]
struct Tail(String);

impl Tail {
    fn add(&mut self, lines: &[String]) {
        for line in lines {
            self.0.push_str(line);
            self.0.push('\n');
        }
        if self.0.len() > 16 * 1024 {
            let cut = self.0.len() - 8 * 1024;
            let cut = (cut..).find(|&i| self.0.is_char_boundary(i)).unwrap_or(0);
            self.0.drain(..cut);
        }
    }
}

fn judge(source: Source, exit_code: u32, cancelled: bool, tail: &str) -> Done {
    let reboot = match source {
        Source::Winget => exit_code == 0x8A15_0109,
        // Chocolatey hands on what Windows Installer says: done, restart needed (or started).
        Source::Chocolatey => matches!(exit_code, 3010 | 1641),
        _ => false,
    };
    let ok = !cancelled && (exit_code == 0 || reboot);
    let advice = if ok || cancelled { None } else { by_code(source, exit_code).or_else(|| by_text(tail)) };
    Done { ok, exit_code, cancelled, reboot: ok && reboot, advice }
}

fn by_code(source: Source, code: u32) -> Option<Advice> {
    if source != Source::Winget {
        return None;
    }
    Some(match code {
        0x8A15_0101 | 0x8A15_0103 => Advice::InUse,
        0x8A15_0102 => Advice::InstallerBusy,
        0x8A15_0008 | 0x8A15_002E | 0x8A15_0086 | 0x8A15_0107 => Advice::Network,
        0x8A15_0105 => Advice::DiskFull,
        0x8A15_0011 => Advice::Hash,
        0x8A15_0019 => Advice::NeedsAdmin,
        0x8A15_0068 => Advice::Pinned,
        0x8A15_0010 | 0x8A15_002B | 0x8A15_004F => Advice::NotApplicable,
        0x8A15_008E => Advice::OtherInstaller,
        0x8A15_010A => Advice::Reboot,
        0x8A15_010C => Advice::Declined,
        // Windows' own errors, handed on: WinINet's (no connection, name not found, timeout) and the usual ones.
        0x8007_2EE0..=0x8007_2FFF => Advice::Network,
        0x8007_0020 | 0x8007_0021 => Advice::InUse,
        0x8007_0070 => Advice::DiskFull,
        _ => return None,
    })
}

/// Error names the tools print whatever the display language.
fn by_text(tail: &str) -> Option<Advice> {
    let has = |words: &[&str]| words.iter().any(|w| tail.contains(w));
    if has(&["WinError 32", "EBUSY", "os error 32"]) {
        Some(Advice::InUse)
    } else if has(&["ENOSPC", "Errno 28", "os error 112"]) {
        Some(Advice::DiskFull)
    } else if has(&["EPERM", "EACCES", "WinError 5]", "Errno 13", "os error 5)"]) {
        Some(Advice::NeedsAdmin)
    } else if has(&[
        "ENOTFOUND",
        "ETIMEDOUT",
        "ECONNRESET",
        "ECONNREFUSED",
        "NewConnectionError",
        "ConnectTimeout",
        "ReadTimeoutError",
        "ProtocolError",
        "SSLError",
        "NU1301",
    ]) {
        Some(Advice::Network)
    } else {
        None
    }
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle was returned by a successful create or open call and is closed exactly once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// A process at work, with or without a console of its own.
struct Tool {
    process: OwnedHandle,
    pid: u32,
    outputs: Vec<Box<dyn Read + Send>>,
    console: Option<Console>,
    job: Option<Handle>,
}

impl Tool {
    fn handle(&self) -> HANDLE {
        HANDLE(self.process.as_raw_handle())
    }

    fn exit_code(&self) -> Option<u32> {
        let mut code = 0;
        // SAFETY: the process handle is owned by `self` and `code` is valid for writing.
        unsafe { (WaitForSingleObject(self.handle(), 0) == WAIT_OBJECT_0 && GetExitCodeProcess(self.handle(), &mut code).is_ok()).then_some(code) }
    }

    fn end(&self) {
        // First, while the processes in the job still tell whose children the others are.
        crate::procs::kill_descendants(self.pid);
        // SAFETY: handles this object owns.
        unsafe {
            let _ = match &self.job {
                Some(job) => TerminateJobObject(job.0, 1),
                None => TerminateProcess(self.handle(), 1),
            };
        }
    }
}

/// Starts `line` with the command processor (Scoop and npm are `.cmd` files).
fn start(line: &str, env: &[(String, OsString)], console: bool) -> Result<Tool, String> {
    let err = |e: std::io::Error| e.to_string();
    let shell = crate::ops::system32("cmd.exe");
    let dir = updates::working_dir();
    let env: Vec<(String, OsString)> = [("NO_COLOR", "1"), ("PYTHONIOENCODING", "utf-8")].map(|(n, v)| (n.into(), v.into())).into_iter().chain(env.iter().cloned()).collect();
    let in_console = if console { pty::start(&shell, &format!("cmd.exe /d /s /c \"{line}\""), &env, dir.as_deref()) } else { None };
    let (mut tool, thread) = match in_console {
        Some(started) => {
            let s = started.map_err(err)?;
            (Tool { process: s.process, pid: s.pid, outputs: vec![Box::new(s.output)], console: Some(s.console), job: None }, Some(s.thread))
        }
        None => {
            let mut command = Command::new(shell);
            command
                .args(["/d", "/s", "/c"])
                .raw_arg(format!("\"{line}\""))
                .envs(env)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .creation_flags(CREATE_NO_WINDOW.0 | CREATE_SUSPENDED.0);
            if let Some(dir) = dir {
                command.current_dir(dir);
            }
            let mut child = command.spawn().map_err(err)?;
            let outputs = [child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>), child.stderr.take().map(|p| Box::new(p) as _)];
            let pid = child.id();
            (Tool { process: child.into(), pid, outputs: outputs.into_iter().flatten().collect(), console: None, job: None }, None)
        }
    };
    // SAFETY: the job handle is owned by the tool. The process is still suspended, so nothing it starts can
    // escape the job.
    tool.job = unsafe {
        let job = CreateJobObjectW(None, None).ok().map(Handle);
        job.filter(|j| AssignProcessToJobObject(j.0, tool.handle()).is_ok())
    };
    let resumed = match &thread {
        // SAFETY: the handle of the process's first thread, owned here.
        Some(thread) => unsafe { ResumeThread(HANDLE(thread.as_raw_handle())) != u32::MAX },
        None => resume(tool.pid),
    };
    if !resumed {
        tool.end();
        return Err("the package manager could not be started".into());
    }
    Ok(tool)
}

/// Runs `line` and returns its exit code and whether it was cancelled. Ends with the tool itself: a program
/// its installer started stays open. Cancelling ends the tool with everything it started.
fn run_line(line: &str, env: &[(String, OsString)], console: bool, steps: Steps, cancel: &AtomicBool, on_output: &mut dyn FnMut(Output)) -> Result<(u32, bool), String> {
    let mut tool = start(line, env, console)?;
    let (sender, receiver) = mpsc::channel::<(usize, Vec<u8>)>();
    for (stream, mut pipe) in std::mem::take(&mut tool.outputs).into_iter().enumerate() {
        let sender = sender.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = pipe.read(&mut buf) {
                if n == 0 || sender.send((stream, buf[..n].to_vec())).is_err() {
                    break;
                }
            }
        });
    }
    drop(sender);

    let mut text = [Splitter { steps, ..Splitter::default() }, Splitter::default()];
    let mut cancelled = false;
    let mut ended: Option<(u32, Instant)> = None;
    loop {
        let mut output = Output::default();
        let until = Instant::now() + TICK;
        let mut closed = false;
        loop {
            match receiver.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok((stream, bytes)) => text[stream].feed(&bytes, &mut output),
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    closed = true;
                    break;
                }
            }
            if Instant::now() >= until {
                break;
            }
        }
        if closed {
            text.iter_mut().for_each(|t| t.finish(&mut output));
        }
        let skipped = output.lines.len().saturating_sub(LINES_PER_TICK);
        if skipped > 0 {
            output.lines.drain(..skipped);
            output.lines.insert(0, format!("... ({skipped})"));
        }
        if output != Output::default() {
            on_output(output);
        }
        if cancel.load(Ordering::Relaxed) && !cancelled && ended.is_none() {
            cancelled = true;
            tool.end();
        }
        if ended.is_none()
            && let Some(code) = tool.exit_code()
        {
            ended = Some((code, Instant::now()));
        }
        if let Some((code, at)) = ended {
            // A console stays open after its program and has to be closed for the output to end.
            if at.elapsed() > Duration::from_millis(300) {
                tool.console = None;
            }
            // A program left running may hold the pipes open; what the tool itself wrote is here by now.
            if closed || at.elapsed() > Duration::from_secs(1) {
                return Ok((code, cancelled));
            }
        }
        if closed {
            std::thread::sleep(TICK);
        }
    }
}

/// Lets a process created suspended run. The standard library keeps its first thread's handle to itself.
fn resume(pid: u32) -> bool {
    // SAFETY: `entry.dwSize` is set as the API requires; both handles are owned by `Handle`.
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) else { return false };
        let snapshot = Handle(snapshot);
        let mut entry = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
        let mut more = Thread32First(snapshot.0, &mut entry).is_ok();
        let mut resumed = false;
        while more {
            if entry.th32OwnerProcessID == pid
                && let Ok(thread) = OpenThread(THREAD_SUSPEND_RESUME, false, entry.th32ThreadID)
            {
                resumed |= ResumeThread(Handle(thread).0) != u32::MAX;
            }
            more = Thread32Next(snapshot.0, &mut entry).is_ok();
        }
        resumed
    }
}

/// Cuts a byte stream into lines, and into the versions of a line that is rewritten with a carriage return.
#[derive(Default)]
struct Splitter {
    steps: Steps,
    bytes: Vec<u8>,
    /// A carriage return came last: with a newline behind it the line is final, otherwise it is rewritten.
    returned: bool,
}

impl Splitter {
    fn feed(&mut self, bytes: &[u8], out: &mut Output) {
        for &b in bytes {
            match b {
                b'\n' => {
                    self.returned = false;
                    self.end(true, out);
                }
                b'\r' => {
                    if self.returned {
                        self.end(false, out);
                    }
                    self.returned = true;
                }
                _ => {
                    if std::mem::take(&mut self.returned) {
                        self.end(false, out);
                    }
                    // A tool that never ends its line must not fill the memory.
                    if self.bytes.len() < 64 * 1024 {
                        self.bytes.push(b);
                    }
                }
            }
        }
    }

    fn finish(&mut self, out: &mut Output) {
        self.returned = false;
        self.end(true, out);
    }

    fn enter(&mut self, phase: Phase, out: &mut Output) {
        if let Some(phase) = self.steps.enter(phase) {
            Self::begin(phase, out);
        }
    }

    /// How far the last phase was says nothing about this one.
    fn begin(phase: Phase, out: &mut Output) {
        (out.phase, out.progress, out.percent) = (Some(phase), None, None);
    }

    fn end(&mut self, last: bool, out: &mut Output) {
        let bytes = std::mem::take(&mut self.bytes);
        if bytes.is_empty() {
            return;
        }
        let raw = decode(&bytes);
        if let Some((state, percent)) = indicator(&raw) {
            self.steps.moved |= state > 0;
            out.percent = (state == 1).then_some(percent);
        }
        let text = clean(&raw);
        let text = text.trim_end();
        if text.trim().is_empty() || matches!(text.trim(), "-" | "\\" | "|" | "/") {
            return; // a spinner, or the blanks that wipe one
        }
        if let Some(progress) = progress(text) {
            self.steps.moved = true;
            self.enter(Phase::Downloading, out);
            out.progress = Some(progress);
            return;
        }
        if let Some(percent) = percent(self.steps.source, text) {
            self.steps.moved = true;
            if self.steps.phase == Phase::Preparing {
                self.enter(Phase::Downloading, out);
            }
            out.percent = Some(percent);
            return;
        }
        if text.trim_start().starts_with(BAR) {
            return; // a bar that the console has drawn only in part
        }
        let (text, turning) = match text.trim_start().split_once(' ') {
            Some(("-" | "\\" | "|" | "/", rest)) if self.steps.source == Source::Winget => (rest.trim_start(), true),
            _ => (text, false),
        };
        // The one thing WinGet says behind its spinner: that another installation has to finish first.
        if turning && matches!(self.steps.phase, Phase::Installing | Phase::Queued) {
            self.enter(Phase::Queued, out);
        } else if let Some(phase) = self.steps.line(text) {
            Self::begin(phase, out);
        }
        if let (Source::Vcpkg, Some(percent)) = (self.steps.source, nth_of(text)) {
            out.percent = Some(percent);
        }
        let shown: String = redact(text).chars().take(LINE_CHARS).collect();
        if last {
            out.lines.push(shown);
            out.status = None;
        } else {
            out.status = Some(shown);
        }
    }
}

/// UTF-8 where it is valid; otherwise the console's own encoding, which many tools use on a pipe.
fn decode(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_string();
    }
    let mut wide = vec![0u16; bytes.len()];
    // SAFETY: both slices are passed with their lengths; no encoding gives more units than bytes.
    let n = unsafe { MultiByteToWideChar(CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, Some(&mut wide)) };
    if n > 0 { String::from_utf16_lossy(&wide[..n as usize]) } else { String::from_utf8_lossy(bytes).into_owned() }
}

/// Without terminal control sequences.
fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // A console skips cells instead of printing the blanks in them.
                Some('[') if chars.by_ref().find(|c| ('@'..='~').contains(c)) == Some('C') => out.push(' '),
                Some('[') => {}
                Some(']') => {
                    if chars.by_ref().find(|c| matches!(c, '\u{7}' | '\u{1b}')) == Some('\u{1b}') {
                        chars.next_if_eq(&'\\');
                    }
                }
                _ => {}
            },
            '\t' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// winget: `██▒▒  2.00 MB / 23.0 MB`; pip with `--progress-bar raw`: `Progress 262144 of 1812804`.
fn progress(text: &str) -> Option<Progress> {
    let of = |done: u64, total: u64| (total > 0 && done <= total).then_some(Progress { done, total });
    if let Some((done, total)) = text.trim().strip_prefix("Progress ").and_then(|t| t.split_once(" of ")) {
        return of(done.parse().ok()?, total.parse().ok()?);
    }
    let sizes = text.trim_start().trim_start_matches(BAR);
    if sizes.len() == text.trim_start().len() {
        return None;
    }
    let (done, total) = sizes.split_once(" / ")?;
    of(size(done)?, size(total)?)
}

const BAR: [char; 9] = ['█', '▉', '▊', '▋', '▌', '▍', '▎', '▏', '▒'];

/// What a program tells the terminal for its icon in the taskbar, the last one in `text`: 0 nothing, 1 a
/// percentage, 3 busy.
fn indicator(text: &str) -> Option<(u8, u8)> {
    let (_, last) = text.rsplit_once("\u{1b}]9;4;")?;
    let mut parts = last.split(['\u{7}', '\u{1b}']).next()?.split(';');
    let state = parts.next()?.parse().ok()?;
    Some((state, parts.next().and_then(|p| p.parse().ok()).unwrap_or(0).min(100)))
}

/// A bar with only a percentage behind it, or Chocolatey's `Progress: Downloading x 1.0... 42%`.
fn percent(source: Source, text: &str) -> Option<u8> {
    let text = text.trim();
    let told = match source {
        Source::Chocolatey => text.strip_prefix("Progress: ")?.split_whitespace().find_map(|w| w.strip_suffix('%'))?,
        _ if text.starts_with(BAR) => text.trim_start_matches(BAR).trim().strip_suffix('%')?,
        _ => return None,
    };
    told.trim().parse().ok().filter(|p| *p <= 100)
}

/// vcpkg: `Installing 3/12 fmt:x64-windows...`, so two of twelve are done.
fn nth_of(text: &str) -> Option<u8> {
    let (n, all) = text.trim().strip_prefix("Installing ")?.split_whitespace().next()?.split_once('/')?;
    let (n, all): (u32, u32) = (n.parse().ok()?, all.parse().ok()?);
    (n >= 1 && n <= all).then(|| ((n - 1) * 100 / all) as u8)
}

fn size(text: &str) -> Option<u64> {
    let (number, unit) = text.trim().split_once(' ')?;
    let factor = match unit {
        "B" => 1.0,
        "KB" => 1024.0,
        "MB" => 1024.0 * 1024.0,
        "GB" => 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some((number.replace(',', ".").parse::<f64>().ok()? * factor) as u64)
}

const SECRET_NAMES: [&str; 9] = ["token", "password", "passwd", "secret", "apikey", "api_key", "sig", "signature", "_auth"];

/// Hides what should not end up in a screenshot or a bug report: sign-ins in addresses, values named like
/// secrets, and the user's name in paths.
fn redact(text: &str) -> String {
    let words: Vec<String> = text.split(' ').map(redact_word).collect();
    let mut out = words.join(" ");
    if let Some(profile) = std::env::var("USERPROFILE").ok().filter(|p| p.len() > 3) {
        // ASCII case folding keeps every byte position, so an index into one is an index into the other.
        let needle = profile.to_ascii_lowercase();
        while let Some(at) = out.to_ascii_lowercase().find(&needle) {
            out.replace_range(at..at + needle.len(), "%USERPROFILE%");
        }
    }
    out
}

fn redact_word(word: &str) -> String {
    let mut word = word.to_string();
    if let Some(start) = word.find("://").map(|i| i + 3) {
        let end = word[start..].find(['/', '?']).map_or(word.len(), |i| start + i);
        if let Some(at) = word[start..end].rfind('@') {
            word.replace_range(start..start + at, "***");
        }
    }
    let mut out = String::new();
    for (i, part) in word.split_inclusive(['?', '&', ';']).enumerate() {
        let (body, end) = match part.char_indices().next_back() {
            Some((at, '?' | '&' | ';')) => part.split_at(at),
            _ => (part, ""),
        };
        match body.split_once('=') {
            Some((name, value)) if !value.is_empty() && is_secret(name, i > 0) => {
                out.push_str(name);
                out.push_str("=***");
            }
            _ => out.push_str(body),
        }
        out.push_str(end);
    }
    out
}

fn is_secret(name: &str, in_query: bool) -> bool {
    let name = name.to_ascii_lowercase();
    SECRET_NAMES.iter().any(|s| name.ends_with(s) || (in_query && name.contains(s)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(chunks: &[&[u8]]) -> Output {
        let (mut s, mut out) = (Splitter::default(), Output::default());
        chunks.iter().for_each(|c| s.feed(c, &mut out));
        s.finish(&mut out);
        out
    }

    /// The bytes winget 1.21 wrote to a pipe in the test machine.
    #[test]
    fn winget_output_becomes_lines_and_progress() {
        let out = feed(&[
            b"Found 7-Zip [7zip.7zip] Version 26.06\r\nDownloading https://example.com/7z.exe\r",
            "\n\r   - \r   \\ \r                    \r\r  ██████▒▒▒  1024 KB / 1.58 MB".as_bytes(),
            "\r  █████████  1.58 MB / 1.58 MB\r\nSuccessfully verified installer hash\r\n".as_bytes(),
        ]);
        assert_eq!(out.lines, ["Found 7-Zip [7zip.7zip] Version 26.06", "Downloading https://example.com/7z.exe", "Successfully verified installer hash"]);
        assert_eq!(out.progress, Some(Progress { done: 1656750, total: 1656750 }));
        assert_eq!(progress("  ███▒  1024 KB / 2.00 MB"), Some(Progress { done: 1 << 20, total: 2 << 20 }));
        assert_eq!(progress("Progress 262144 of 1812804"), Some(Progress { done: 262144, total: 1812804 }));
        assert_eq!(progress("copied 3 MB / 4 MB"), None);
    }

    #[test]
    fn a_rewritten_line_is_status_until_it_is_final() {
        let (mut s, mut out) = (Splitter::default(), Output::default());
        s.feed(b"first\rsecond\rthi", &mut out);
        assert_eq!((out.lines.len(), out.status.as_deref()), (0, Some("second")));
        s.feed(b"rd\n\x1b[32mgreen\x1b[0m\n", &mut out);
        assert_eq!(out.lines, ["third", "green"]);
        assert_eq!(out.status, None);
    }

    #[test]
    fn secrets_and_the_user_name_are_hidden() {
        assert_eq!(redact("GET https://me:pw@host/x?a=1&token=abc&b=2"), "GET https://***@host/x?a=1&token=***&b=2");
        assert_eq!(redact("//registry.npmjs.org/:_authToken=npm_123"), "//registry.npmjs.org/:_authToken=***");
        assert_eq!(redact("https://host/a@b?v=1.2"), "https://host/a@b?v=1.2");
        let profile = std::env::var("USERPROFILE").unwrap();
        assert_eq!(redact(&format!(r"saved {}\x\y", profile.to_uppercase())), r"saved %USERPROFILE%\x\y");
    }

    #[test]
    fn outcomes_say_what_to_do() {
        let done = |source, code, tail| judge(source, code, false, tail);
        assert!(done(Source::Chocolatey, 3010, "").ok && done(Source::Chocolatey, 3010, "").reboot);
        assert!(!done(Source::Npm, 3010, "").ok);
        assert_eq!(done(Source::Winget, 0x8A15_0101, "").advice, Some(Advice::InUse));
        assert_eq!(done(Source::Winget, 0x8007_2EFD, "").advice, Some(Advice::Network));
        assert_eq!(done(Source::Winget, 0x8007_0020, "").advice, Some(Advice::InUse));
        assert_eq!(done(Source::Npm, 1, "npm error code EPERM").advice, Some(Advice::NeedsAdmin));
        assert_eq!(done(Source::Pip, 2, "urllib3.exceptions.ReadTimeoutError: Read timed out.").advice, Some(Advice::Network));
        assert_eq!(done(Source::Pip, 1, "unknown").advice, None);
        let cancelled = judge(Source::Pip, 1, true, "EPERM");
        assert_eq!((cancelled.ok, cancelled.advice), (false, None));
    }

    #[test]
    fn output_arrives_while_the_tool_runs_and_the_exit_code_is_its_own() {
        let started = Instant::now();
        let mut first = None;
        let mut lines = Vec::new();
        let (code, cancelled) = run_line("echo one& ping -n 3 127.0.0.1 >nul& echo two 1>&2& exit 7", &[], false, Steps::default(), &AtomicBool::new(false), &mut |o| {
            first.get_or_insert(started.elapsed());
            lines.extend(o.lines);
        })
        .unwrap();
        assert_eq!((code, cancelled, lines), (7, false, vec!["one".to_string(), "two".to_string()]));
        assert!(first.unwrap() < Duration::from_millis(1500) && started.elapsed() > Duration::from_millis(1500));
    }

    #[test]
    fn a_program_left_running_does_not_hold_up_the_end() {
        let started = Instant::now();
        let (code, _) = run_line("start /b ping -n 8 127.0.0.1& exit 0", &[], false, Steps::default(), &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert_eq!(code, 0);
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    }

    #[test]
    fn cancelling_ends_everything_the_tool_started() {
        let cancel = AtomicBool::new(true);
        let started = Instant::now();
        let (_, cancelled) = run_line("ping -n 60 127.0.0.1", &[], false, Steps::default(), &cancel, &mut |_| {}).unwrap();
        assert!(cancelled && started.elapsed() < Duration::from_secs(5));
    }

    fn steps(source: Source, chunks: &[&str]) -> Vec<Output> {
        let mut s = Splitter { steps: Steps { source, installs: true, ..Steps::default() }, ..Splitter::default() };
        chunks
            .iter()
            .map(|c| {
                let mut out = Output::default();
                s.feed(c.as_bytes(), &mut out);
                out
            })
            .collect()
    }

    /// What winget 1.30 wrote to a pseudo console, shortened; its words in Chinese, which no rule may rely on.
    #[test]
    fn a_console_shows_the_phases_of_winget() {
        let outs = steps(
            Source::Winget,
            &[
                "\u{1b}[?9001h\u{1b}[?1004h\u{1b}[2J\u{1b}[m\u{1b}]0;C:\\winget.exe\u{7}\u{1b}[?25l\u{1b}[H\u{1b}[?25h已找到 \u{1b}[96m工具 \u{1b}[m[\u{1b}[96mA.B\u{1b}[m] 版本 2.0\r\n许可协议: https://a.example/license\r\n此应用程序由其所有者授权给你。\r\n",
                "正在下载 \u{1b}[94mhttps://a.example/setup.exe\u{1b}[?25l\u{1b}]9;4;3;0\u{1b}\\\u{1b}[m\u{1b}[38;2;0;120;212m\r\n   - \u{1b}[m\r   \\ ",
                "\u{1b}[m\r\u{1b}[K\u{1b}[240C\u{1b}]9;4;0;0\u{1b}\\\u{1b}]9;4;1;14\u{1b}\\\r  \u{1b}[38;2;0;120;212m████\u{1b}[25X\u{1b}[m\u{1b}[25C  1024 KB / 6.86 MB\r  ",
                "\u{1b}[38;2;0;120;212m██████\u{1b}[m  6.86 MB / 6.86 MB\u{1b}]9;4;0;0\u{1b}\\\r\n已成功验证安装程序哈希\r\n正在启动程序包安装...\u{1b}]9;4;3;0\u{1b}\\\r\n   - \r",
                "\r  \u{1b}]9;4;1;45\u{1b}\\\u{1b}[38;2;0;120;212m████\u{1b}[m  45%\r  ",
            ],
        );
        assert_eq!(outs[0].lines[0], "已找到 工具 [A.B] 版本 2.0");
        assert_eq!(outs[0].phase, Some(Phase::Downloading), "an address alone could be one");
        assert_eq!((outs[1].phase, outs[1].lines.last().map(String::as_str)), (None, Some("正在下载 https://a.example/setup.exe")));
        assert_eq!(outs[2].progress, Some(Progress { done: 1 << 20, total: (6.86 * 1048576.0) as u64 }));
        assert_eq!((outs[3].phase, outs[3].progress), (Some(Phase::Installing), None));
        assert_eq!((outs[4].percent, outs[4].progress), (Some(45), None));
        assert!(outs.iter().flat_map(|o| &o.lines).all(|l| !l.contains(['\u{1b}', '\\'])), "{outs:?}");
    }

    /// Two updates at a time: a bar cut in the middle, and the wait for the other one's installer.
    #[test]
    fn half_a_bar_is_no_installation_and_waiting_is_told() {
        let outs = steps(
            Source::Winget,
            &[
                "   - \r   -  Found A [A.B] Version 2.0\r\nDownloading https://a.example/setup.exe\r\n  ████▒▒  8.00 MB / 17.9 MB\r",
                "  ████▋▒  9.00 MB / 17.9 \r  ",
                "  █████▒  12.0 MB / 17.9 MB\r\n",
                "Successfully verified installer hash\r\nStarting package install...\r\n",
                "   - Waiting for another install/uninstall to complete...\r   \\ Waiting for another install/uninstall to complete...\r  ",
                "\r\nThe installer will request to run as administrator.\r\n",
            ],
        );
        assert_eq!(outs[0].lines[0], "Found A [A.B] Version 2.0");
        assert_eq!((outs[1].phase, outs[1].status.as_deref()), (None, None));
        assert_eq!((outs[2].phase, outs[2].progress.is_some()), (None, true));
        assert_eq!(outs[3].phase, Some(Phase::Installing));
        assert_eq!((outs[4].phase, outs[4].status.as_deref()), (Some(Phase::Queued), Some("Waiting for another install/uninstall to complete...")));
        assert_eq!(outs[5].phase, Some(Phase::Installing));
    }

    #[test]
    fn other_tools_tell_their_phases_too() {
        let last = |source, chunks: &[&str]| {
            let outs = steps(source, chunks);
            (outs.iter().filter_map(|o| o.phase).next_back(), outs.last().unwrap().percent)
        };
        assert_eq!(last(Source::Pip, &["Collecting numpy\n  Downloading numpy.whl (12 MB)\nProgress 5 of 10\n"]).0, Some(Phase::Downloading));
        assert_eq!(last(Source::Pip, &["Progress 10 of 10\n", "Installing collected packages: numpy\n"]).0, Some(Phase::Installing));
        assert_eq!(last(Source::Chocolatey, &["Progress: Downloading git 2.1... 42%\r\n"]), (Some(Phase::Downloading), Some(42)));
        assert_eq!(last(Source::Vcpkg, &["Installing 3/12 fmt:x64-windows@10...\n"]), (Some(Phase::Installing), Some(16)));
        assert_eq!(last(Source::Npm, &["added 5 packages\n"]), (None, None));
        let mut saving = Splitter { steps: Steps { source: Source::Winget, ..Steps::default() }, ..Splitter::default() };
        let mut out = Output::default();
        saving.feed(b"Downloading https://a/b\n  \xe2\x96\x88  1.00 MB / 1.00 MB\nSuccessfully verified\n", &mut out);
        assert_eq!(out.phase, Some(Phase::Downloading), "a copy that is only saved is not installed");
    }

    #[test]
    fn a_command_runs_in_a_console_with_its_environment() {
        let mut lines = Vec::new();
        let env = [("RID_TEST_VALUE".to_string(), OsString::from("two words"))];
        let (code, cancelled) = run_line("echo one& echo %RID_TEST_VALUE%& exit 7", &env, true, Steps::default(), &AtomicBool::new(false), &mut |o| lines.extend(o.lines)).unwrap();
        assert_eq!((code, cancelled, lines), (7, false, vec!["one".to_string(), "two words".to_string()]));
        let started = Instant::now();
        let (_, cancelled) = run_line("ping -n 60 127.0.0.1", &[], true, Steps::default(), &AtomicBool::new(true), &mut |_| {}).unwrap();
        assert!(cancelled && started.elapsed() < Duration::from_secs(5));
    }
}
