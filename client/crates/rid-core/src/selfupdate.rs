//! RID's own updates: a download that can be interrupted and continued, and for the portable edition the
//! replacement of the program by itself.
//!
//! The installed edition hands the verified installer to the updater plugin. The portable edition prepares
//! everything while its window is still open (the new files, a backup, a copy of itself) and then quits; the
//! copy only renames files, so there is a program to start at every moment, whatever goes wrong. It waits
//! until the new version says that its window works, and puts the old one back if it ends without that.
//! Nothing but the program's own files is replaced; `data` is never touched.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONWARNING, MB_OK, MessageBoxW};
use windows::core::{HSTRING, w};

use crate::paths;

/// Starts the copy that replaces the program: `--rid-replace <process id of the window>`.
pub const SWITCH: &str = "--rid-replace";

pub const CANCELLED: &str = "the download was stopped";
pub const NETWORK: &str = "the update could not be downloaded";
pub const MISMATCH: &str = "the downloaded update is not the published file";
const CONTENTS: &str = "the portable archive does not have the expected contents";
const NOT_WRITABLE: &str = "the program's folder cannot be written to";

const PROGRAM: &str = "Rid Uninstaller.exe";
const COMMAND_LINE: &str = "rid.exe";
const MARKER: &str = "portable";
const MAX_SIZE: u64 = 300 * 1024 * 1024;
const TRIES: u32 = 5;

/// A file of a release, as the server describes it. Only the signature says whether to trust it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Remote {
    pub version: String,
    pub url: String,
    pub signature: String,
    pub sha256: Option<String>,
    pub size: Option<u64>,
}

/// The installer, or the portable archive, of the release in the server's answer. `None` for the archive
/// where the server does not offer one: that release can only be fetched by hand.
pub fn remote(answer: &Value, portable: bool) -> Option<Remote> {
    let file = if portable { answer.get("portable")? } else { answer };
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).map(str::to_string);
    let found = Remote {
        version: text(answer, "version")?,
        url: text(file, "url")?,
        signature: text(file, "signature")?,
        sha256: text(file, "sha256").map(|s| s.to_lowercase()),
        size: file.get("size").and_then(Value::as_u64),
    };
    // The version becomes part of file names.
    let plain = found.version.split('.').count() == 3 && found.version.chars().all(|c| c.is_ascii_digit() || c == '.');
    let complete = !portable || (found.sha256.is_some() && found.size.is_some());
    (plain && complete && transport_ok(&found.url)).then_some(found)
}

/// Encrypted only, except in a build made for a test server that is not.
fn transport_ok(url: &str) -> bool {
    url.starts_with("https://") || ((cfg!(test) || crate::SERVER.starts_with("http://")) && url.starts_with("http://"))
}

/// Where an update is prepared. Beside a portable program, so that its files are moved within one volume.
pub fn folder() -> io::Result<PathBuf> {
    let dir = if paths::is_portable() { program_dir()?.join(".rid-update") } else { paths::user_store()?.join("update") };
    fs::create_dir_all(&dir)?;
    if fs::symlink_metadata(&dir)?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(io::Error::other(NOT_WRITABLE));
    }
    Ok(dir)
}

fn program_dir() -> io::Result<PathBuf> {
    std::env::current_exe()?.parent().map(Path::to_path_buf).ok_or_else(|| io::Error::other(NOT_WRITABLE))
}

/// Written beside the file, flushed and moved over it: after a power cut it is the old one or the new one.
fn write_whole(file: &Path, bytes: &[u8]) -> io::Result<()> {
    let partial = file.with_extension("partial");
    let mut out = File::create(&partial)?;
    out.write_all(bytes)?;
    out.sync_all()?;
    drop(out);
    fs::rename(&partial, file)
}

fn read_json<T: for<'a> Deserialize<'a>>(file: &Path) -> Option<T> {
    serde_json::from_slice(&fs::read(file).ok()?).ok()
}

/// What a partial download is of. Bytes of another file are never continued.
#[derive(Serialize, Deserialize, PartialEq)]
struct Part {
    remote: Remote,
    /// The server's name for exactly these bytes, when it gives one.
    etag: Option<String>,
}

enum Fault {
    /// Worth another try.
    Network,
    /// These bytes are of no use; begin again.
    StartOver,
    Final(String),
}

/// Downloads `remote` into `dir`, going on where an earlier attempt stopped, and returns its bytes. Size and
/// digest are checked here; the signature is for the caller to check, on exactly these bytes.
pub fn download(remote: &Remote, dir: &Path, cancel: &AtomicBool, on_progress: &mut dyn FnMut(u64, Option<u64>)) -> Result<Vec<u8>, String> {
    let (part, about) = (dir.join("download.part"), dir.join("download.json"));
    if !transport_ok(&remote.url) || remote.size.is_some_and(|s| s > MAX_SIZE) {
        return Err(MISMATCH.into());
    }
    if read_json::<Part>(&about).is_none_or(|p| p.remote != *remote) {
        let _ = fs::remove_file(&part);
    }
    let mut failures = 0;
    let mut started_over = 0;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        let before = fs::metadata(&part).map_or(0, |m| m.len());
        match fetch(remote, &part, &about, cancel, on_progress) {
            Ok(()) => {
                let bytes = fs::read(&part).map_err(|e| e.to_string())?;
                let digest: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
                if remote.size.is_none_or(|s| s == bytes.len() as u64) && remote.sha256.as_ref().is_none_or(|s| *s == digest) {
                    return Ok(bytes);
                }
                discard(dir);
                // Pieces of two versions of a file, perhaps; a second mismatch is the file itself.
                started_over += 1;
                if started_over > 1 || before == 0 {
                    return Err(MISMATCH.into());
                }
            }
            Err(Fault::StartOver) => {
                discard(dir);
                started_over += 1;
                if started_over > 2 {
                    return Err(NETWORK.into());
                }
            }
            Err(Fault::Final(reason)) => return Err(reason),
            Err(Fault::Network) => {
                // An attempt that got further does not count against the next.
                failures = if fs::metadata(&part).map_or(0, |m| m.len()) > before { 1 } else { failures + 1 };
                if failures >= TRIES {
                    return Err(NETWORK.into());
                }
                let until = Instant::now() + if cfg!(test) { Duration::from_millis(10) } else { Duration::from_secs(1 << failures) };
                while Instant::now() < until && !cancel.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }
}

/// Forgets a download, finished or not.
pub fn discard(dir: &Path) {
    for name in ["download.part", "download.json"] {
        let _ = fs::remove_file(dir.join(name));
    }
}

/// One request, for all of the file or for the rest of it.
fn fetch(remote: &Remote, part: &Path, about: &Path, cancel: &AtomicBool, on_progress: &mut dyn FnMut(u64, Option<u64>)) -> Result<(), Fault> {
    let disk = |e: io::Error| Fault::Final(e.to_string());
    let mut have = fs::metadata(part).map_or(0, |m| m.len());
    let known: Option<Part> = read_json(about);
    if remote.size == Some(have) && have > 0 {
        return Ok(());
    }
    if remote.size.is_some_and(|s| have > s) {
        return Err(Fault::StartOver);
    }
    let agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .https_only(remote.url.starts_with("https://"))
        .proxy(proxy())
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_per_read(Some(Duration::from_secs(20)))
        .build()
        .new_agent();
    let mut request = agent.get(&remote.url).header("Accept-Encoding", "identity").header("User-Agent", "RID-Uninstaller");
    if have > 0 {
        request = request.header("Range", format!("bytes={have}-"));
        if let Some(etag) = known.and_then(|k| k.etag) {
            request = request.header("If-Range", etag);
        }
    }
    let mut response = request.call().map_err(|_| Fault::Network)?;
    let header = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
    let total = match response.status().as_u16() {
        // The whole file, because it was asked for or because the server does not do parts.
        200 => {
            have = 0;
            header("Content-Length").and_then(|l| l.parse().ok())
        }
        206 => {
            let (from, total) = header("Content-Range").as_deref().and_then(content_range).ok_or(Fault::StartOver)?;
            if have == 0 || from != have {
                return Err(Fault::StartOver);
            }
            Some(total)
        }
        416 => return Err(Fault::StartOver),
        408 | 429 | 500..=599 => return Err(Fault::Network),
        _ => return Err(Fault::Final(NETWORK.into())),
    };
    if let (Some(expected), Some(total)) = (remote.size, total)
        && expected != total
    {
        return Err(if have > 0 { Fault::StartOver } else { Fault::Final(MISMATCH.into()) });
    }
    let total = total.or(remote.size);
    if total.is_some_and(|t| t > MAX_SIZE) {
        return Err(Fault::Final(MISMATCH.into()));
    }
    // A weak ETag does not promise the same bytes.
    let etag = header("ETag").filter(|e| e.starts_with('"'));
    let mut file = OpenOptions::new().create(true).write(true).truncate(have == 0).append(have > 0).open(part).map_err(disk)?;
    if have == 0 {
        write_whole(about, &serde_json::to_vec(&Part { remote: remote.clone(), etag }).unwrap_or_default()).map_err(disk)?;
    }
    on_progress(have, total);
    let mut body = response.body_mut().with_config().limit(MAX_SIZE).reader();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Fault::Final(CANCELLED.into()));
        }
        let n = body.read(&mut buf).map_err(|_| Fault::Network)?;
        if n == 0 {
            break;
        }
        have += n as u64;
        if have > total.unwrap_or(MAX_SIZE) {
            return Err(Fault::StartOver);
        }
        file.write_all(&buf[..n]).map_err(disk)?;
        on_progress(have, total);
    }
    file.sync_all().map_err(disk)?;
    if total.is_some_and(|t| have < t) { Err(Fault::Network) } else { Ok(()) }
}

/// `bytes 100-299/300` → (100, 300), when it goes on to the end of the file.
fn content_range(value: &str) -> Option<(u64, u64)> {
    let (range, total) = value.trim().strip_prefix("bytes ")?.split_once('/')?;
    let (from, to) = range.split_once('-')?;
    let (from, to, total): (u64, u64, u64) = (from.parse().ok()?, to.parse().ok()?, total.parse().ok()?);
    (from <= to && to + 1 == total).then_some((from, total))
}

/// The proxy of the environment, or the one set in Windows, which the check for updates uses as well.
pub(crate) fn proxy() -> Option<ureq::Proxy> {
    if cfg!(test) {
        return None;
    }
    ureq::Proxy::try_from_env().or_else(|| {
        let settings = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
            .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings")
            .ok()?;
        let on: u32 = settings.get_value("ProxyEnable").ok()?;
        let servers: String = settings.get_value("ProxyServer").ok()?;
        ureq::Proxy::new(&https_proxy(&servers).filter(|_| on == 1)?).ok()
    })
}

/// `127.0.0.1:7890`, or one per protocol: `http=127.0.0.1:7890;https=127.0.0.1:7890`.
fn https_proxy(servers: &str) -> Option<String> {
    let server = if servers.contains('=') { servers.split(';').find_map(|s| s.trim().strip_prefix("https="))? } else { servers.trim() };
    (!server.is_empty()).then(|| if server.contains("://") { server.to_string() } else { format!("http://{server}") })
}

/// How far a replacement got.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Stage {
    /// All is prepared; files are being exchanged.
    Replacing,
    /// The new version was started and has not said yet that it works.
    Starting,
    Updated,
    /// The old files are being put back; kept apart, so that an interruption never mixes both versions.
    RollingBack,
    /// The old version is back.
    RolledBack,
    /// Some files are new and some old, and neither way worked.
    Stuck,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct Journal {
    stage: Stage,
    from: String,
    version: String,
    /// The files to exchange, by the names they have here: the user may have renamed the program. The first
    /// one is the program itself.
    files: Vec<String>,
    /// Shown when it ends stuck, in the user's language; by then there may be no window to say it.
    stuck_text: String,
}

/// What `begin` and its copy work on: the folder `folder()` gives and the program's own above it.
struct Workshop {
    update: PathBuf,
    program: PathBuf,
}

impl Workshop {
    fn journal(&self) -> Option<Journal> {
        read_json::<Journal>(&self.update.join("journal.json")).filter(|j| {
            // Names only: nothing in the journal can point anywhere else.
            !j.files.is_empty() && j.files.iter().all(|f| Path::new(f).file_name().is_some_and(|n| n == f.as_str()))
        })
    }

    fn save(&self, journal: &Journal) -> io::Result<()> {
        write_whole(&self.update.join("journal.json"), &serde_json::to_vec(journal)?)
    }

    /// Prepares the exchange: new files, backups and the copy that does the work. Nothing is replaced yet.
    fn prepare(&self, archive: &[u8], exe: &Path, version: &str, stuck_text: &str) -> Result<(), String> {
        let text = |e: io::Error| e.to_string();
        let name = exe.file_name().and_then(|n| n.to_str()).ok_or(NOT_WRITABLE)?.to_string();
        let (new, old) = (self.update.join("new"), self.update.join("old"));
        self.clear();
        let probe = self.program.join(format!(".rid-{}", std::process::id()));
        File::create_new(&probe).map_err(|_| NOT_WRITABLE)?;
        let _ = fs::remove_file(&probe);
        let mut files = vec![name.clone()];
        if self.program.join(COMMAND_LINE).is_file() && !name.eq_ignore_ascii_case(COMMAND_LINE) {
            files.push(COMMAND_LINE.into());
        }
        for dir in [&new, &old] {
            fs::create_dir_all(dir).map_err(text)?;
        }
        for (file, bytes) in unpack(archive)? {
            let here = if file == PROGRAM { name.as_str() } else { file };
            if files.iter().any(|f| f == here) {
                write_whole(&new.join(here), &bytes).map_err(text)?;
            }
        }
        for file in &files {
            write_whole(&old.join(file), &fs::read(self.program.join(file)).map_err(text)?).map_err(text)?;
        }
        write_whole(&self.update.join("rid-update.exe"), &fs::read(exe).map_err(text)?).map_err(text)?;
        let from = env!("CARGO_PKG_VERSION").into();
        self.save(&Journal { stage: Stage::Replacing, from, version: version.into(), files, stuck_text: stuck_text.into() }).map_err(text)
    }

    /// Moves the files of `from` over the program's. What has been moved already is no longer there, so this
    /// can be repeated after an interruption.
    fn exchange(&self, journal: &Journal, from: &str) -> io::Result<()> {
        for file in &journal.files {
            let source = self.update.join(from).join(file);
            let target = self.program.join(file);
            // The same bytes already: a file in use that was never replaced needs no bringing back.
            let same = || fs::read(&source).ok().zip(fs::read(&target).ok()).is_some_and(|(a, b)| a == b);
            if source.is_file() && !same() {
                patiently(|| fs::rename(&source, &target))?;
            }
        }
        Ok(())
    }

    fn roll_back(&self, journal: &mut Journal) {
        journal.stage = Stage::RollingBack;
        let _ = self.save(journal);
        journal.stage = if self.exchange(journal, "old").is_ok() { Stage::RolledBack } else { Stage::Stuck };
        let _ = self.save(journal);
    }

    /// Exchanges the files, starts the new version with `start` and waits for its word; without it the old
    /// version comes back. Returns whether the program has to be started again.
    fn replace(&self, mut journal: Journal, start: impl Fn(&Path) -> io::Result<Child>) -> (Journal, bool) {
        let program = self.program.join(&journal.files[0]);
        if journal.stage == Stage::RollingBack || self.exchange(&journal, "new").is_err() {
            self.roll_back(&mut journal);
            let again = journal.stage == Stage::RolledBack;
            return (journal, again);
        }
        journal.stage = Stage::Starting;
        let _ = fs::remove_file(self.update.join("confirmed"));
        let started = self.save(&journal).and_then(|()| start(&program));
        if let Ok(mut child) = started {
            loop {
                if self.update.join("confirmed").is_file() {
                    journal.stage = Stage::Updated;
                    let _ = self.save(&journal);
                    return (journal, false);
                }
                // However long it takes: a slow start is no failure, an end without a word is one.
                if !matches!(child.try_wait(), Ok(None)) && !self.update.join("confirmed").is_file() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
        self.roll_back(&mut journal);
        let again = journal.stage == Stage::RolledBack;
        (journal, again)
    }

    /// Held by the copy while it works; ends with its process, however that ends.
    fn lock(&self) -> io::Result<File> {
        OpenOptions::new().create(true).truncate(false).write(true).share_mode(0).open(self.update.join("lock"))
    }

    /// Removes what this module put here, and the folder if nothing else is in it.
    fn clear(&self) {
        discard(&self.update);
        for dir in ["new", "old"] {
            for file in fs::read_dir(self.update.join(dir)).into_iter().flatten().flatten() {
                let _ = fs::remove_file(file.path());
            }
            let _ = fs::remove_dir(self.update.join(dir));
        }
        for file in ["rid-update.exe", "confirmed", "lock", "journal.json"] {
            let _ = fs::remove_file(self.update.join(file));
        }
    }
}

/// A virus scanner may hold a new file for a moment.
fn patiently(mut work: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    let until = Instant::now() + if cfg!(test) { Duration::from_millis(300) } else { Duration::from_secs(20) };
    loop {
        match work() {
            Err(_) if Instant::now() < until => std::thread::sleep(Duration::from_millis(250)),
            result => return result,
        }
    }
}

/// The files of the portable archive: exactly the two programs and the marker.
fn unpack(archive: &[u8]) -> Result<Vec<(&'static str, Vec<u8>)>, String> {
    let mut zip = zip::ZipArchive::new(io::Cursor::new(archive)).map_err(|_| CONTENTS)?;
    let mut out: Vec<(&'static str, Vec<u8>)> = Vec::new();
    for i in 0..zip.len() {
        let entry = zip.by_index(i).map_err(|_| CONTENTS)?;
        let name = [PROGRAM, COMMAND_LINE, MARKER].into_iter().find(|n| entry.name().is_ok_and(|e| e == *n)).ok_or(CONTENTS)?;
        let mut bytes = Vec::new();
        entry.take(MAX_SIZE).read_to_end(&mut bytes).map_err(|_| CONTENTS)?;
        // Programs begin with "MZ".
        if (name != MARKER && !bytes.starts_with(b"MZ")) || out.iter().any(|(n, _)| *n == name) {
            return Err(CONTENTS.into());
        }
        out.push((name, bytes));
    }
    if out.len() == 3 { Ok(out) } else { Err(CONTENTS.into()) }
}

fn workshop() -> io::Result<Workshop> {
    Ok(Workshop { update: folder()?, program: program_dir()? })
}

/// Prepares the replacement of this portable program with the one in `archive`, whose signature the caller
/// has checked, and starts the copy that does it as soon as this process has ended.
pub fn replace_with(archive: &[u8], version: &str, stuck_text: &str) -> Result<(), String> {
    let shop = workshop().map_err(|_| NOT_WRITABLE)?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let started = shop.prepare(archive, &exe, version, stuck_text).and_then(|()| start_copy(&shop).map_err(|e| e.to_string()));
    if started.is_err() {
        shop.clear();
    }
    started
}

fn start_copy(shop: &Workshop) -> io::Result<()> {
    Command::new(shop.update.join("rid-update.exe")).args([SWITCH, &std::process::id().to_string()]).current_dir(&shop.program).spawn().map(drop)
}

/// The copy's whole life. It knows its place: the folder it lies in is the update's, the one above the program's.
pub fn serve(args: &[String]) -> i32 {
    let Some(update) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) else { return 1 };
    let Some(program) = update.parent().map(Path::to_path_buf) else { return 1 };
    let shop = Workshop { update, program };
    let Ok(_lock) = shop.lock() else { return 1 };
    if let Some(pid) = args.first().and_then(|a| a.parse().ok()) {
        // SAFETY: the handle is closed below and used only in between.
        unsafe {
            if let Ok(window) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                WaitForSingleObject(window, 60_000);
                let _ = CloseHandle(window);
            }
        }
    }
    let Some(journal) = shop.journal().filter(|j| matches!(j.stage, Stage::Replacing | Stage::RollingBack)) else { return 1 };
    let start = |program: &Path| Command::new(program).current_dir(&shop.program).spawn();
    let (journal, again) = shop.replace(journal, start);
    if again {
        let _ = start(&shop.program.join(&journal.files[0]));
    }
    if journal.stage == Stage::Stuck {
        let text = HSTRING::from(format!("{}\n\n{}", journal.stuck_text, shop.update.join("old").display()));
        // SAFETY: both strings are valid for the duration of the call.
        unsafe { MessageBoxW(None, &text, w!("RID Uninstaller"), MB_OK | MB_ICONWARNING) };
        return 1;
    }
    0
}

/// To be asked before the window is made: whether this process should end at once, because the program is
/// being replaced right now, or because a replacement was cut off and its copy now finishes it.
pub fn must_give_way() -> bool {
    if !paths::is_portable() {
        return false;
    }
    let Ok(program) = program_dir() else { return false };
    let shop = Workshop { update: program.join(".rid-update"), program };
    match shop.journal() {
        Some(j) if matches!(j.stage, Stage::Replacing | Stage::RollingBack) => match shop.lock() {
            Ok(free) => {
                drop(free);
                start_copy(&shop).is_ok()
            }
            Err(_) => true,
        },
        _ => false,
    }
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Updated,
    RolledBack,
    /// The installer was started, and this is still the old version.
    NotInstalled,
}

#[derive(Serialize, Deserialize)]
struct Pending {
    version: String,
}

/// Notes that the installer is about to run: that it was started does not mean that it succeeds.
pub fn installer_starts(version: &str) -> io::Result<()> {
    write_whole(&folder()?.join("pending.json"), &serde_json::to_vec(&Pending { version: version.into() })?)
}

pub fn installer_did_not_start() {
    if let Ok(dir) = folder() {
        let _ = fs::remove_file(dir.join("pending.json"));
    }
}

/// The version whose installation did not work out; it is not tried again unasked.
pub fn failed_version() -> Option<String> {
    let file = folder().ok()?.join("failed.json");
    read_json::<Pending>(&file).map(|p| p.version)
}

/// For the window once it works: what became of an update, told once, with its version. This is also the
/// word the copy waits for.
pub fn outcome() -> Option<(Outcome, String)> {
    let own = env!("CARGO_PKG_VERSION");
    let dir = if paths::is_portable() { program_dir().ok()?.join(".rid-update") } else { paths::user_store().ok()?.join("update") };
    if !dir.is_dir() {
        return None;
    }
    let (outcome, version) = if paths::is_portable() {
        let shop = Workshop { update: dir.clone(), program: program_dir().ok()? };
        let journal = shop.journal()?;
        let outcome = match journal.stage {
            Stage::Starting | Stage::Updated if journal.version == own => Outcome::Updated,
            Stage::RolledBack => Outcome::RolledBack,
            _ => return None,
        };
        if journal.stage == Stage::Starting {
            write_whole(&dir.join("confirmed"), own.as_bytes()).ok()?;
        }
        // The copy ends by itself in a moment; only then can its file go.
        std::thread::spawn(move || {
            for _ in 0..60 {
                std::thread::sleep(Duration::from_millis(500));
                if shop.lock().is_ok() {
                    shop.clear();
                    let _ = fs::remove_dir(&shop.update);
                    break;
                }
            }
        });
        (outcome, journal.version)
    } else {
        let pending: Pending = read_json(&dir.join("pending.json"))?;
        let _ = fs::remove_file(dir.join("pending.json"));
        (if pending.version == own { Outcome::Updated } else { Outcome::NotInstalled }, pending.version)
    };
    if outcome == Outcome::Updated {
        discard(&dir);
        let _ = fs::remove_file(dir.join("failed.json"));
    } else {
        let _ = write_whole(&dir.join("failed.json"), &serde_json::to_vec(&Pending { version: version.clone() }).unwrap_or_default());
    }
    Some((outcome, version))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Sandbox;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    /// What the test server does with one request.
    #[derive(Clone, Copy)]
    enum Reply {
        /// Honours a range, and stops after this many bytes.
        Part(usize),
        /// The whole file whatever was asked for.
        Whole,
        Status(u16),
        /// Claims to continue elsewhere than asked.
        WrongRange,
    }

    fn serve_file(body: Vec<u8>, replies: Vec<Reply>) -> (String, Arc<Mutex<Vec<Option<usize>>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/file", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        std::thread::spawn(move || {
            for reply in replies {
                let (mut stream, _) = listener.accept().unwrap();
                let mut from = None;
                for line in BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok).take_while(|l| !l.is_empty()) {
                    if let Some(range) = line.to_lowercase().strip_prefix("range: bytes=") {
                        from = range.trim_end_matches('-').parse::<usize>().ok();
                    }
                }
                log.lock().unwrap().push(from);
                let total = body.len();
                let (head, rest) = match (reply, from) {
                    (Reply::Status(code), _) => (format!("HTTP/1.1 {code} X\r\nContent-Length: 0\r\n"), &body[..0]),
                    (Reply::WrongRange, _) => (format!("HTTP/1.1 206 X\r\nContent-Range: bytes 1-{}/{total}\r\nContent-Length: {}\r\n", total - 1, total - 1), &body[1..]),
                    (Reply::Part(n), Some(from)) => {
                        let head = format!("HTTP/1.1 206 X\r\nContent-Range: bytes {from}-{}/{total}\r\nContent-Length: {}\r\n", total - 1, total - from);
                        (head, &body[from..(from + n).min(total)])
                    }
                    (Reply::Part(n), None) => (format!("HTTP/1.1 200 X\r\nContent-Length: {total}\r\n"), &body[..n.min(total)]),
                    (Reply::Whole, _) => (format!("HTTP/1.1 200 X\r\nContent-Length: {total}\r\n"), &body[..]),
                };
                let _ = stream.write_all(format!("{head}ETag: \"a\"\r\nConnection: close\r\n\r\n").as_bytes()).and_then(|()| stream.write_all(rest));
            }
        });
        (url, asked)
    }

    fn describe(url: &str, body: &[u8]) -> Remote {
        let digest: String = Sha256::digest(body).iter().map(|b| format!("{b:02x}")).collect();
        Remote { version: "9.9.9".into(), url: url.into(), signature: "s".into(), sha256: Some(digest), size: Some(body.len() as u64) }
    }

    fn get(remote: &Remote, dir: &Path) -> Result<Vec<u8>, String> {
        download(remote, dir, &AtomicBool::new(false), &mut |_, _| {})
    }

    #[test]
    fn an_interrupted_download_goes_on_where_it_stopped() {
        let dir = Sandbox::new("update-resume");
        let body: Vec<u8> = (0..200_000u32).map(|i| i as u8).collect();
        let (url, asked) = serve_file(body.clone(), vec![Reply::Part(90_000), Reply::Status(503), Reply::Part(50_000), Reply::Part(usize::MAX / 2)]);
        let mut seen = Vec::new();
        let got = download(&describe(&url, &body), &dir.0, &AtomicBool::new(false), &mut |done, total| seen.push((done, total))).unwrap();
        assert!(got == body);
        assert_eq!(*asked.lock().unwrap(), [None, Some(90_000), Some(90_000), Some(140_000)]);
        assert!(seen.windows(2).all(|w| w[0].0 <= w[1].0) && seen.last() == Some(&(200_000, Some(200_000))));
    }

    #[test]
    fn a_server_without_parts_or_with_wrong_ones_makes_it_begin_again() {
        let dir = Sandbox::new("update-restart");
        let body = vec![7u8; 50_000];
        let (url, _) = serve_file(body.clone(), vec![Reply::Part(10_000), Reply::Whole]);
        assert!(get(&describe(&url, &body), &dir.0).unwrap() == body);
        discard(&dir.0);
        let (url, asked) = serve_file(body.clone(), vec![Reply::Part(10_000), Reply::WrongRange, Reply::Whole]);
        assert!(get(&describe(&url, &body), &dir.0).unwrap() == body);
        assert_eq!(asked.lock().unwrap()[2], None);
    }

    #[test]
    fn another_file_or_a_stopped_download_is_never_taken_for_this_one() {
        let dir = Sandbox::new("update-mismatch");
        let body = vec![1u8; 30_000];
        let (url, _) = serve_file(vec![2u8; 30_000], vec![Reply::Whole]);
        assert_eq!(get(&describe(&url, &body), &dir.0), Err(MISMATCH.into()));
        assert!(!dir.0.join("download.part").exists());
        // Left from another release: not continued.
        let (url, asked) = serve_file(body.clone(), vec![Reply::Whole]);
        fs::write(dir.0.join("download.part"), "old bytes").unwrap();
        assert!(get(&describe(&url, &body), &dir.0).unwrap() == body);
        assert_eq!(*asked.lock().unwrap(), [None]);
        assert_eq!(download(&describe(&url, &body), &dir.0, &AtomicBool::new(true), &mut |_, _| {}), Err(CANCELLED.into()));
        let (url, _) = serve_file(body.clone(), vec![Reply::Status(404)]);
        assert_eq!(get(&describe(&url, &body), &dir.0), Err(NETWORK.into()));
    }

    #[test]
    fn the_answer_is_read_for_both_editions() {
        let mut answer = serde_json::json!({ "version": "1.2.3", "url": "https://h/s.exe", "signature": "x" });
        assert_eq!(remote(&answer, false).unwrap().size, None);
        assert!(remote(&answer, true).is_none(), "an older server: by hand only");
        answer["portable"] = serde_json::json!({ "url": "https://h/p.zip", "signature": "y", "sha256": "AB", "size": 5 });
        assert_eq!(remote(&answer, true).unwrap().sha256.as_deref(), Some("ab"));
        answer["version"] = "1.2/../3".into();
        assert!(remote(&answer, false).is_none());
        assert_eq!(https_proxy("http=a:1;https=b:2").as_deref(), Some("http://b:2"));
        assert_eq!(https_proxy("127.0.0.1:7890").as_deref(), Some("http://127.0.0.1:7890"));
        assert_eq!((content_range("bytes 5-9/10"), content_range("bytes 5-8/10"), content_range("bytes */10")), (Some((5, 10)), None, None));
    }

    fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        for (name, bytes) in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    /// A portable folder whose program the user has renamed, prepared for an update.
    fn shop(name: &str) -> (Sandbox, Workshop) {
        let dir = Sandbox::new(&format!("update-{name}"));
        for (file, text) in [("My RID.exe", "MZ old"), ("rid.exe", "MZ old cli"), ("portable", ""), ("notes.txt", "mine")] {
            fs::write(dir.0.join(file), text).unwrap();
        }
        fs::write(dir.dir("data").join("preferences.json"), "{}").unwrap();
        let shop = Workshop { update: dir.dir(".rid-update"), program: dir.0.clone() };
        let zip = archive(&[(PROGRAM, b"MZ new"), (COMMAND_LINE, b"MZ new cli"), (MARKER, b"")]);
        shop.prepare(&zip, &dir.0.join("My RID.exe"), "9.9.9", "stuck").unwrap();
        (dir, shop)
    }

    fn read(shop: &Workshop, file: &str) -> String {
        fs::read_to_string(shop.program.join(file)).unwrap()
    }

    fn cmd(line: &str) -> io::Result<Child> {
        Command::new(crate::ops::system32("cmd.exe")).args(["/d", "/c", line]).spawn()
    }

    #[test]
    fn the_new_version_stays_once_it_says_it_works() {
        let (_dir, shop) = shop("works");
        assert_eq!(read(&shop, "My RID.exe"), "MZ old", "nothing is replaced while preparing");
        let confirmed = shop.update.join("confirmed");
        let (journal, again) = shop.replace(shop.journal().unwrap(), |_| {
            fs::write(&confirmed, "").unwrap();
            cmd("exit 0")
        });
        assert_eq!((journal.stage, again), (Stage::Updated, false));
        assert_eq!((read(&shop, "My RID.exe"), read(&shop, "rid.exe")), ("MZ new".into(), "MZ new cli".into()));
        assert_eq!((read(&shop, "notes.txt"), read(&shop, r"data\preferences.json")), ("mine".into(), "{}".into()));
        assert!(!shop.program.join(PROGRAM).exists());
        shop.clear();
        assert_eq!(fs::read_dir(&shop.update).unwrap().count(), 0);
    }

    #[test]
    fn a_version_that_ends_without_a_word_or_does_not_start_is_taken_back() {
        for broken in [true, false] {
            let (_dir, shop) = shop("back");
            let (journal, again) = shop.replace(shop.journal().unwrap(), |_| if broken { cmd("exit 1") } else { Err(io::Error::other("no")) });
            assert_eq!((journal.stage, again), (Stage::RolledBack, true));
            assert_eq!((read(&shop, "My RID.exe"), read(&shop, "rid.exe")), ("MZ old".into(), "MZ old cli".into()));
            assert_eq!(shop.journal().unwrap().stage, Stage::RolledBack);
        }
    }

    #[test]
    fn a_file_in_use_brings_everything_back_and_a_cut_off_exchange_is_finished() {
        let (_dir, shop) = shop("cut");
        let held = OpenOptions::new().read(true).share_mode(1).open(shop.program.join("rid.exe")).unwrap();
        let (journal, again) = shop.replace(shop.journal().unwrap(), |_| panic!("must not start"));
        assert_eq!((journal.stage, again, read(&shop, "My RID.exe").as_str()), (Stage::RolledBack, true, "MZ old"));
        drop(held);

        // Power lost while going back: the new version's files are not touched again.
        let (_dir, shop) = self::shop("back-cut");
        let mut journal = shop.journal().unwrap();
        journal.stage = Stage::RollingBack;
        let (journal, _) = shop.replace(journal, |_| panic!("must not start"));
        assert_eq!((journal.stage, read(&shop, "My RID.exe").as_str(), read(&shop, "rid.exe").as_str()), (Stage::RolledBack, "MZ old", "MZ old cli"));

        let (_dir, shop) = self::shop("power");
        let journal = shop.journal().unwrap();
        fs::rename(shop.update.join("new").join("My RID.exe"), shop.program.join("My RID.exe")).unwrap();
        shop.exchange(&journal, "new").unwrap();
        assert_eq!((read(&shop, "My RID.exe"), read(&shop, "rid.exe")), ("MZ new".into(), "MZ new cli".into()));
    }

    #[test]
    fn only_the_expected_archive_is_unpacked() {
        let good: [(&str, &[u8]); 3] = [(PROGRAM, b"MZ"), (COMMAND_LINE, b"MZ"), (MARKER, b"")];
        assert_eq!(unpack(&archive(&good)).unwrap().len(), 3);
        for extra in ["data/preferences.json", "../evil.exe", "version.dll"] {
            let mut files = good.to_vec();
            files.push((extra, b"MZ"));
            assert!(unpack(&archive(&files)).is_err(), "{extra}");
        }
        assert!(unpack(&archive(&good[..2])).is_err());
        assert!(unpack(&archive(&[(PROGRAM, b"text"), good[1], good[2]])).is_err());
        assert!(unpack(b"no archive").is_err());
    }
}
