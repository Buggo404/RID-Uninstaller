//! Installs a newer version through the package manager that offers it: without a console window, with
//! what the tool prints passed on as it comes, and with an outcome that says more than an exit code.

use std::io::Read;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Globalization::{CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject};
use windows::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};

use crate::inventory::Source;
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
pub fn run(update: &Update, cancel: &AtomicBool, on_output: &mut dyn FnMut(Output)) -> Result<Done, String> {
    let line = updates::upgrade_line(update).ok_or("no upgrade command for this package")?;
    run_for(update.source, &line, &[], cancel, on_output)
}

/// Runs a command line of `source`'s package manager and says how it went.
pub(crate) fn run_for(
    source: Source,
    line: &str,
    env: &[(&str, &Path)],
    cancel: &AtomicBool,
    on_output: &mut dyn FnMut(Output),
) -> Result<Done, String> {
    let mut tail = Tail::default();
    let (exit_code, cancelled) = run_line(line, env, cancel, &mut |output| {
        tail.add(&output.lines);
        on_output(output);
    })?;
    Ok(judge(source, exit_code, cancelled, &tail.0))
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

/// Runs `line` with the command processor (Scoop and npm are `.cmd` files) and returns its exit code and
/// whether it was cancelled. Ends with the tool itself: a program its installer started stays open.
/// Cancelling ends the tool with everything it started.
fn run_line(line: &str, env: &[(&str, &Path)], cancel: &AtomicBool, on_output: &mut dyn FnMut(Output)) -> Result<(u32, bool), String> {
    let err = |e: std::io::Error| e.to_string();
    let mut command = Command::new(crate::ops::system32("cmd.exe"));
    command
        .args(["/d", "/s", "/c"])
        .raw_arg(format!("\"{line}\""))
        .env("NO_COLOR", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW.0 | CREATE_SUSPENDED.0);
    if let Some(dir) = updates::working_dir() {
        command.current_dir(dir);
    }
    let mut child = command.spawn().map_err(err)?;
    // SAFETY: the job handle is owned below; the process handle belongs to `child`, which outlives the call.
    // The process is still suspended, so nothing it starts can escape the job.
    let job = unsafe {
        let job = CreateJobObjectW(None, None).ok().map(Handle);
        job.filter(|j| AssignProcessToJobObject(j.0, HANDLE(child.as_raw_handle())).is_ok())
    };
    if !resume(child.id()) {
        let _ = child.kill();
        return Err("the package manager could not be started".into());
    }

    let (sender, receiver) = mpsc::channel::<(usize, Vec<u8>)>();
    let pipes: [Option<Box<dyn Read + Send>>; 2] =
        [child.stdout.take().map(|p| Box::new(p) as _), child.stderr.take().map(|p| Box::new(p) as _)];
    for (stream, pipe) in pipes.into_iter().enumerate() {
        let (Some(mut pipe), sender) = (pipe, sender.clone()) else { continue };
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

    let mut text = [Splitter::default(), Splitter::default()];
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
            // First, while the processes in the job still tell whose children the others are.
            crate::procs::kill_descendants(child.id());
            match &job {
                // SAFETY: a job handle this function owns.
                Some(job) => unsafe { drop(TerminateJobObject(job.0, 1)) },
                None => drop(child.kill()),
            }
        }
        if ended.is_none()
            && let Some(status) = child.try_wait().map_err(err)?
        {
            ended = Some((status.code().unwrap_or(-1) as u32, Instant::now()));
        }
        if let Some((code, at)) = ended {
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

    fn end(&mut self, last: bool, out: &mut Output) {
        let bytes = std::mem::take(&mut self.bytes);
        if bytes.is_empty() {
            return;
        }
        let text = clean(&decode(&bytes));
        let text = text.trim_end();
        if text.trim().is_empty() || matches!(text.trim(), "-" | "\\" | "|" | "/") {
            return; // a spinner, or the blanks that wipe one
        }
        if let Some(progress) = progress(text) {
            out.progress = Some(progress);
            return;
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
                Some('[') => while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {},
                Some(']') => while chars.next().is_some_and(|c| c != '\u{7}' && c != '\u{1b}') {},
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
    let sizes = text.trim_start().trim_start_matches(['█', '▉', '▊', '▋', '▌', '▍', '▎', '▏', '▒']);
    if sizes.len() == text.trim_start().len() {
        return None;
    }
    let (done, total) = sizes.split_once(" / ")?;
    of(size(done)?, size(total)?)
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
            Some((at, c)) if matches!(c, '?' | '&' | ';') => part.split_at(at),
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
        let (code, cancelled) = run_line("echo one& ping -n 3 127.0.0.1 >nul& echo two 1>&2& exit 7", &[], &AtomicBool::new(false), &mut |o| {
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
        let (code, _) = run_line("start /b ping -n 8 127.0.0.1& exit 0", &[], &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert_eq!(code, 0);
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    }

    #[test]
    fn cancelling_ends_everything_the_tool_started() {
        let cancel = AtomicBool::new(true);
        let started = Instant::now();
        let (_, cancelled) = run_line("ping -n 60 127.0.0.1", &[], &cancel, &mut |_| {}).unwrap();
        assert!(cancelled && started.elapsed() < Duration::from_secs(5));
    }
}
