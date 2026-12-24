//! Newer versions of what is installed, from the package managers and toolchains.

use std::collections::HashMap;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::inventory::{App, Source};
use crate::proxy::Route;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// A new account's first WinGet call fetches its whole index, and pip asks about every package it has. The
/// list fills in source by source, so a slow one keeps nobody waiting.
const TIMEOUT: Duration = Duration::from_secs(120);
const ONLINE: Duration = Duration::from_secs(10);
const USER_AGENT: &str = "RID-Uninstaller (https://github.com/Buggo404/RID-Uninstaller)";

/// One package that has a newer version.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Update {
    /// `<SOURCE>:<package>`: `SCOOP:xmake`, `WINGET:7zip.7zip`, `PIP:requests`.
    pub id: String,
    pub source: Source,
    /// Name shown to the user (the display name when the source has one).
    pub name: String,
    pub installed: String,
    pub available: String,
    /// pip: installed in the user's own folder rather than Python's.
    #[serde(default)]
    pub per_user: bool,
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SourceState {
    Answered,
    /// Not on this computer, or not for this account.
    Missing,
    Failed,
}

/// How one source took the question. "No updates" is only worth something from a source that answered.
#[derive(Serialize, Clone, Debug)]
pub struct SourceReport {
    pub source: Source,
    pub state: SourceState,
    pub updates: usize,
    /// Why it failed: `timed-out`, or the source's own words.
    pub reason: String,
}

#[derive(Serialize, Default)]
pub struct Updates {
    pub updates: Vec<Update>,
    /// Sources that could not answer, by name; the rest of the list is still usable.
    pub warnings: Vec<String>,
    pub sources: Vec<SourceReport>,
}

impl Updates {
    /// Whether this source said what it has. Without that nothing is known about its packages.
    pub fn answered(&self, source: Source) -> bool {
        self.sources.iter().any(|s| s.source == source && s.state == SourceState::Answered)
    }
}

/// Why a source has no list to give.
#[derive(Debug, PartialEq)]
enum Silent {
    Missing,
    Failed(String),
}

type Answer = Result<Vec<Update>, Silent>;

pub const TIMED_OUT: &str = "timed-out";

/// Package names reach the command line, so only characters packages actually use are allowed.
pub(crate) fn is_package(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._+-/@".contains(c))
}

/// The prefix of an [`Update::id`], which is how a program's entry and its update find each other.
fn prefix(source: Source) -> &'static str {
    match source {
        Source::Winget => "WINGET",
        Source::Scoop => "SCOOP",
        Source::Chocolatey => "CHOCO",
        Source::Npm => "NPM",
        Source::Pip => "PIP",
        Source::Cargo => "CARGO",
        Source::Dotnet => "DOTNET",
        Source::Vcpkg => "VCPKG",
        Source::Registry | Source::Store | Source::Steam => "?",
    }
}

fn update(source: Source, package: &str, name: &str, installed: &str, available: &str) -> Update {
    Update {
        id: format!("{}:{package}", prefix(source)),
        source,
        name: name.to_string(),
        installed: installed.to_string(),
        available: available.to_string(),
        per_user: false,
    }
}

/// Keeps the first entry for each [`Update::id`]: a program registered under both HKCU and HKLM
/// shows up twice in `winget upgrade`, though one `winget upgrade --id` updates it.
fn dedup(items: Vec<Update>) -> Vec<Update> {
    let mut seen = std::collections::HashSet::new();
    items
        .into_iter()
        .filter(|u| seen.insert(u.id.clone()))
        .collect()
}

/// What a tool said, and how it ended.
struct Ran {
    text: String,
    errors: String,
    code: u32,
}

impl Ran {
    /// What was found, unless that is nothing and the tool failed: then nothing is known. Most tools exit
    /// with an error when there *are* updates, so the code only counts when there is no list; `fine` are
    /// the codes that mean "none".
    fn answer(&self, found: Vec<Update>, fine: &[u32]) -> Answer {
        if !found.is_empty() || self.code == 0 || fine.contains(&self.code) { Ok(found) } else { Err(self.failure()) }
    }

    fn failure(&self) -> Silent {
        // Errors end with what matters; WinGet, which writes them to its output, begins with it.
        let says = |line: &&str| line.chars().any(char::is_alphanumeric);
        let line = self.errors.lines().map(str::trim).rfind(says).or_else(|| self.text.lines().map(str::trim).find(says));
        // Codes such as 0x8A150045 are looked up in hexadecimal.
        let code = if self.code > 0xFFFF { format!("0x{:08X}", self.code) } else { self.code.to_string() };
        Silent::Failed(match line {
            Some(line) => format!("{} ({code})", line.chars().take(300).collect::<String>()),
            None => format!("exit code {code}"),
        })
    }
}

/// Runs a program and returns what it wrote, whatever its exit code.
fn capture(program: &str, args: &[&str], route: &Route) -> Result<Ran, Silent> {
    let mut command = Command::new(program);
    command.args(args).envs(route.env());
    capture_from(command)
}

/// What a program prints, when it succeeds.
pub(crate) fn output_of(exe: &std::path::Path, args: &[&str]) -> Result<String, String> {
    match capture(&exe.to_string_lossy(), args, &Route::default()) {
        Ok(ran) if ran.code == 0 => Ok(ran.text),
        Ok(ran) => Err(match ran.failure() {
            Silent::Failed(reason) => reason,
            Silent::Missing => String::new(),
        }),
        Err(Silent::Failed(reason)) => Err(reason),
        Err(Silent::Missing) => Err("it is not installed".into()),
    }
}

/// The same, for the `.cmd` shims of Scoop and npm, which only run through a command processor.
fn capture_shell(line: &str, route: &Route) -> Result<Ran, Silent> {
    let mut command = Command::new(crate::ops::system32("cmd.exe"));
    // `raw_arg` keeps the quotes as written: `cmd /c "` + line + `"` is the one form that both
    // a plain command and a quoted path survive.
    command.arg("/c").raw_arg(format!("\"{line}\"")).envs(route.env());
    capture_from(command)
}

fn capture_from(mut command: Command) -> Result<Ran, Silent> {
    if let Some(dir) = working_dir() {
        command.current_dir(dir);
    }
    let failed = |e: std::io::Error| Silent::Failed(e.to_string());
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(failed)?;
    // Read on other threads: a full pipe would otherwise block a talkative tool forever.
    fn reader(mut pipe: impl Read + Send + 'static) -> std::thread::JoinHandle<String> {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            // winget, scoop and npm write UTF-8; anything else is only ever shown, never parsed.
            String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
        })
    }
    let (stdout, stderr) = (child.stdout.take().map(reader), child.stderr.take().map(reader));
    let deadline = Instant::now() + TIMEOUT;
    let status = loop {
        match child.try_wait().map_err(failed)? {
            Some(status) => break status,
            None if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            None => {
                // Behind a `.cmd` shim it is not the shell that hangs but what it started.
                crate::procs::kill_descendants(child.id());
                let _ = child.kill();
                let _ = child.wait();
                return Err(Silent::Failed(TIMED_OUT.into()));
            }
        }
    };
    let text = |pipe: Option<std::thread::JoinHandle<String>>| pipe.and_then(|p| p.join().ok()).unwrap_or_default();
    Ok(Ran { text: text(stdout), errors: text(stderr), code: status.code().unwrap_or(-1) as u32 })
}

/// Whether a command of this name can be started, the way the command processor looks for it.
fn on_path(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|dir| ["exe", "cmd", "bat"].iter().any(|ext| std::fs::symlink_metadata(dir.join(format!("{name}.{ext}"))).is_ok()))
    })
}

/// The first JSON value in `text`, ignoring notices the tools print around it. Those can hold brackets
/// of their own (`[notice]`, `[SSL: ...]`), so each one is tried until something parses.
fn first_json(text: &str) -> Option<serde_json::Value> {
    text.match_indices(['{', '[']).find_map(|(start, _)| {
        serde_json::Deserializer::from_str(&text[start..]).into_iter::<serde_json::Value>().next()?.ok()
    })
}

/// `None` when there is no such package.
fn http_json(agent: &ureq::Agent, url: &str) -> Result<Option<serde_json::Value>, String> {
    let mut response = agent
        .get(url)
        .header("User-Agent", USER_AGENT)
        .call()
        .map_err(|e| e.to_string())?;
    match response.status().as_u16() {
        200 => {}
        404 => return Ok(None),
        other => return Err(format!("HTTP {other}")),
    }
    let body = response.body_mut().with_config().limit(8 * 1024 * 1024).read_to_string().map_err(|e| e.to_string())?;
    serde_json::from_str(&body).map(Some).map_err(|e| e.to_string())
}

fn cargo_exe() -> Option<PathBuf> {
    let cargo = env_dir("USERPROFILE")?
        .join(".cargo")
        .join("bin")
        .join("cargo.exe");
    cargo.is_file().then_some(cargo)
}

/// A path from the environment; variables that exist but are empty count as unset.
pub(crate) fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

pub(crate) fn scoop_shim() -> Option<PathBuf> {
    let root = env_dir("SCOOP").or_else(|| env_dir("USERPROFILE").map(|p| p.join("scoop")))?;
    let shim = root.join("shims").join("scoop.cmd");
    shim.is_file().then_some(shim)
}

fn choco_exe() -> Option<PathBuf> {
    let root = env_dir("ChocolateyInstall")
        .or_else(|| env_dir("ProgramData").map(|p| p.join("chocolatey")))?;
    let exe = root.join("bin").join("choco.exe");
    exe.is_file().then_some(exe)
}

fn to_path(path: Option<PathBuf>) -> Option<String> {
    path.map(|p| p.to_string_lossy().into_owned())
}

fn scoop(route: &Route) -> Answer {
    let shim = to_path(scoop_shim()).ok_or(Silent::Missing)?;
    let ran = capture_shell(&format!("\"{shim}\" status"), route)?;
    ran.answer(parse_scoop(&ran.text), &[])
}

fn parse_scoop(text: &str) -> Vec<Update> {
    let mut out = Vec::new();
    let mut rows = false;
    for line in text.lines() {
        if line.trim_start().starts_with("Name") && line.contains("Version") {
            rows = true; // the table only starts after its heading
            continue;
        }
        if !rows || line.trim_start().starts_with("----") {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 3 || !is_package(parts[0]) || parts[1] == parts[2] {
            continue;
        }
        out.push(update(
            Source::Scoop,
            parts[0],
            parts[0],
            parts[1],
            parts[2],
        ));
    }
    out
}

fn chocolatey(route: &Route) -> Answer {
    let exe = to_path(choco_exe()).ok_or(Silent::Missing)?;
    let proxy = route.choco_arguments();
    let mut args = vec!["outdated", "-r", "--no-color"];
    args.extend(proxy.split_whitespace());
    let ran = capture(&exe, &args, route)?;
    // 2: "there are outdated packages", also said when all of those are pinned.
    ran.answer(parse_choco(&ran.text), &[2])
}

fn parse_choco(text: &str) -> Vec<Update> {
    let mut out = Vec::new();
    for line in text.lines() {
        // id|current|available|pinned
        let fields: Vec<&str> = line.trim().split('|').collect();
        if fields.len() != 4
            || fields[3].eq_ignore_ascii_case("true")
            || !is_package(fields[0])
            || fields[1] == fields[2]
        {
            continue;
        }
        out.push(update(
            Source::Chocolatey,
            fields[0],
            fields[0],
            fields[1],
            fields[2],
        ));
    }
    out
}

fn npm(route: &Route) -> Answer {
    if !on_path("npm") {
        return Err(Silent::Missing);
    }
    let ran = capture_shell("npm outdated -g --json", route)?;
    // A failure is JSON too, and has no packages in it.
    if let Some(error) = first_json(&ran.text).as_ref().and_then(|v| v.get("error")).filter(|e| e.get("latest").is_none()) {
        let said = error["summary"].as_str().or_else(|| error["code"].as_str()).unwrap_or("npm failed");
        return Err(Silent::Failed(said.trim().chars().take(300).collect()));
    }
    ran.answer(parse_npm(&ran.text), &[])
}

fn parse_npm(text: &str) -> Vec<Update> {
    let Some(value) = first_json(text) else {
        return Vec::new();
    };
    let Some(packages) = value.as_object() else {
        return Vec::new();
    };
    packages
        .iter()
        .filter_map(|(name, info)| {
            let available = info["latest"].as_str()?;
            let installed = info["current"]
                .as_str()
                .or_else(|| info["wanted"].as_str())
                .unwrap_or_default();
            is_package(name).then(|| update(Source::Npm, name, name, installed, available))
        })
        .collect()
}

fn pip(route: &Route) -> Answer {
    if !on_path("pip") {
        return Err(Silent::Missing);
    }
    let ran = capture_shell("pip list --outdated --format=json -v --disable-pip-version-check", route)?;
    ran.answer(parse_pip(&ran.text), &[])
}

fn parse_pip(text: &str) -> Vec<Update> {
    let Some(serde_json::Value::Array(items)) = first_json(text) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let name = item["name"].as_str()?;
            let available = item["latest_version"].as_str()?;
            let installed = item["version"].as_str().unwrap_or_default();
            let location = item["location"].as_str().and_then(|l| crate::safety::norm(std::path::Path::new(l)));
            let profile = env_dir("APPDATA").and_then(|p| crate::safety::norm(&p));
            let per_user = location.zip(profile).is_some_and(|(l, p)| crate::safety::within(&l, &p));
            is_package(name).then(|| Update { per_user, ..update(Source::Pip, name, name, installed, available) })
        })
        .collect()
}

/// "Unknown" as WinGet's translations print it for a version.
const UNKNOWN: [&str; 9] = ["Unknown", "未知", "Unbekannt", "Desconocido", "Desconhecido", "Inconnu", "Sconosciuto", "不明", "Неизвестно"];

/// Whether a token is a version, which is what separates a row's data from its name.
fn looks_like_version(token: &str) -> bool {
    token.contains(|c: char| c.is_ascii_digit()) || UNKNOWN.contains(&token) || matches!(token, "—" | "-")
}

/// Its command is an alias that can be switched off in Windows, and its folder is not always on the search
/// path; the package itself is found all the same.
pub(crate) fn winget_exe() -> Option<PathBuf> {
    let alias = env_dir("LOCALAPPDATA").map(|d| d.join("Microsoft").join("WindowsApps").join("winget.exe"));
    // Not `is_file`: an alias is a link that cannot be opened like a file.
    if let Some(alias) = alias.filter(|a| std::fs::symlink_metadata(a).is_ok()) {
        return Some(alias);
    }
    let packages = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey(r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages")
        .ok()?;
    packages.enum_keys().flatten().filter(|name| name.starts_with("Microsoft.DesktopAppInstaller_")).find_map(|name| {
        let root: String = packages.open_subkey(name).ok()?.get_value("PackageRootFolder").ok()?;
        Some(PathBuf::from(root).join("winget.exe")).filter(|exe| exe.is_file())
    })
}

fn winget(route: &Route) -> Answer {
    /// No installed package matches, or none has an update that fits.
    const NONE: [u32; 2] = [0x8A15_0014, 0x8A15_002B];
    let exe = to_path(winget_exe()).ok_or(Silent::Missing)?;
    // Looking for updates agrees to nothing on the user's behalf. A source whose terms were never accepted
    // (the Store, on a new machine) is left out; winget's own source has none.
    let list = [vec!["upgrade", "--include-unknown", "--disable-interactivity"], route.winget_arguments()].concat();
    let ask = |args: &[&str]| -> Result<(Ran, Vec<Update>, usize), Silent> {
        let ran = capture(&exe, args, route)?;
        let (found, unread) = parse_winget(&ran.text);
        Ok((ran, found, unread))
    };
    let (mut ran, mut found, mut unread) = ask(&list)?;
    if found.is_empty() {
        (ran, found, unread) = ask(&[&list[..], &["--source", "winget"]].concat())?;
    }
    if found.is_empty() && unread > 0 {
        return Err(Silent::Failed(format!("{unread} rows of its list could not be read")));
    }
    ran.answer(found, &NONE).map(settle)
}

/// Programs that update themselves often leave the version of their first installation in Windows' list, which
/// is what WinGet goes by. Their program file knows better: what it shows to be up to date is left out, and
/// what it shows to be newer is shown as that (#13).
fn settle(found: Vec<Update>) -> Vec<Update> {
    if found.is_empty() {
        return found;
    }
    let (apps, _) = crate::inventory::registry_apps();
    let programs = Programs::new(&apps);
    let settled = |mut update: Update| {
        let files = programs.of(&update).map(file_versions).unwrap_or_default();
        for file in files {
            match judge_file(&update.installed, &file, &update.available) {
                Told::Current => return None,
                Told::Newer(version) => {
                    update.installed = version;
                    break;
                }
                Told::Nothing => {}
            }
        }
        Some(update)
    };
    found.into_iter().filter_map(settled).collect()
}

/// The versions in the program file an entry takes its icon from.
fn file_versions(app: &App) -> Vec<String> {
    let icon = crate::startup::expand_env(app.icon.trim());
    let path = match icon.rsplit_once(',') {
        Some((path, index)) if index.trim().parse::<i32>().is_ok() => path,
        _ => &icon,
    };
    let path = path.trim().trim_matches('"');
    if !path.to_ascii_lowercase().ends_with(".exe") || !std::path::Path::new(path).is_file() {
        return Vec::new();
    }
    ["ProductVersion", "FileVersion"].iter().map(|field| crate::startup::version_string(path, field)).filter(|v| !v.is_empty()).collect()
}

#[derive(Debug, PartialEq)]
enum Told {
    Nothing,
    Newer(String),
    Current,
}

/// What a file's version says about an update. Many files are numbered in a way of their own, so it only
/// counts when it is the offered version or lies between the two.
fn judge_file(installed: &str, file: &str, available: &str) -> Told {
    let (Some(of_file), Some(offered)) = (numbers(file), numbers(available)) else { return Told::Nothing };
    if of_file.len() < 2 {
        return Told::Nothing;
    }
    if of_file == offered {
        return Told::Current;
    }
    match numbers(installed) {
        Some(listed) if listed < of_file && of_file < offered => Told::Newer(of_file.iter().map(u64::to_string).collect::<Vec<_>>().join(".")),
        _ => Told::Nothing,
    }
}

/// `5.13.2.0` → 5, 13, 2: zeros at the end say nothing. `None` when there is more than numbers.
fn numbers(version: &str) -> Option<Vec<u64>> {
    let mut parts = version.trim().split('.').map(|p| p.parse().ok()).collect::<Option<Vec<u64>>>()?;
    while parts.len() > 2 && parts.last() == Some(&0) {
        parts.pop();
    }
    Some(parts)
}

/// Rows are read from their right end: `… name id version available [source]`. Names contain
/// spaces and can overflow into the next column, so neither splitting on spaces nor slicing
/// at the heading's columns gives the same answer for every row. Also returns how many rows
/// made no sense: none of those may pass for "no updates".
fn parse_winget(text: &str) -> (Vec<Update>, usize) {
    let (mut out, mut unread, mut rows) = (Vec::new(), 0, false);
    for line in text.lines() {
        if line.trim().len() > 20 && line.trim().chars().all(|c| c == '-') {
            rows = true; // the table starts after the line under its heading; rows that name their source need no such proof
            continue;
        }
        let mut tokens: Vec<&str> = line.split_whitespace().collect();
        let named = tokens.last().is_some_and(|t| matches!(*t, "winget" | "msstore"));
        if named {
            tokens.pop();
        }
        if !(rows || named) || tokens.len() < 4 {
            continue;
        }
        let available = tokens.pop().unwrap_or_default();
        let mut installed = tokens.pop().unwrap_or_default().to_string();
        // `< 3.14.7`: older than that is all WinGet can tell.
        if tokens.last().is_some_and(|t| matches!(*t, "<" | ">")) {
            installed = format!("{} {installed}", tokens.pop().unwrap_or_default());
        }
        let id = tokens.pop().unwrap_or_default();
        let sound = is_package(id) && id.len() >= 3 && !tokens.is_empty() && looks_like_version(&installed) && looks_like_version(available);
        if !sound {
            // Outside the table it is a sentence that happens to end in a source's name.
            unread += usize::from(rows && named);
            continue;
        }
        // An unknown installed version is still updatable; an unknown target is not.
        if installed == available || UNKNOWN.contains(&available) {
            continue;
        }
        out.push(update(Source::Winget, id, &tokens.join(" "), &installed, available));
    }
    (dedup(out), unread)
}

fn cargo(route: &Route) -> Answer {
    let exe = to_path(cargo_exe()).ok_or(Silent::Missing)?;
    let ran = capture(&exe, &["install", "--list"], route)?;
    ran.answer(Vec::new(), &[])?;
    let agent = route.agent(ONLINE);
    compare_online(Source::Cargo, &parse_cargo(&ran.text), "crates.io", |name| {
        let value = http_json(&agent, &format!("https://crates.io/api/v1/crates/{name}"))?;
        Ok(value.and_then(|v| v["crate"]["max_stable_version"].as_str().map(str::to_string)))
    })
}

/// `agent-browser v0.1.0:` followed by the lines of the binaries it installed.
fn parse_cargo(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter(|line| !line.starts_with([' ', '\t']))
        .filter_map(|line| {
            let (name, version) = line.trim_end_matches(':').split_once(" v")?;
            // `(https://...)` or `(C:\\...)` behind the version: not from crates.io, whose versions say nothing about it.
            (is_package(name) && !version.contains('(')).then(|| (name.to_string(), version.trim().to_string()))
        })
        .collect()
}

/// Asks a registry for the newest version of each package, a few at a time. A package it does not know is
/// skipped; when it answers for none of them, nothing is known.
fn compare_online(source: Source, packages: &[(String, String)], registry: &str, latest: impl Fn(&str) -> Result<Option<String>, String> + Sync) -> Answer {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (next, failures) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let found = std::sync::Mutex::new(Vec::new());
    let reason = std::sync::Mutex::new(String::new());
    std::thread::scope(|scope| {
        for _ in 0..packages.len().min(6) {
            scope.spawn(|| {
                while let Some((name, installed)) = packages.get(next.fetch_add(1, Ordering::Relaxed)) {
                    match latest(name) {
                        Ok(Some(available)) if available != *installed => {
                            found.lock().unwrap_or_else(|e| e.into_inner()).push(update(source, name, name, installed, &available));
                        }
                        Ok(_) => {}
                        Err(e) => {
                            failures.fetch_add(1, Ordering::Relaxed);
                            *reason.lock().unwrap_or_else(|e| e.into_inner()) = e;
                        }
                    }
                }
            });
        }
    });
    let failures = failures.into_inner();
    if failures > 0 && failures == packages.len() {
        return Err(Silent::Failed(format!("{registry}: {}", reason.into_inner().unwrap_or_default())));
    }
    Ok(found.into_inner().unwrap_or_default())
}

fn dotnet(route: &Route) -> Answer {
    let exe = to_path(dotnet_exe()).ok_or(Silent::Missing)?;
    let ran = capture(&exe, &["tool", "list", "-g"], route)?;
    ran.answer(Vec::new(), &[])?;
    let agent = route.agent(ONLINE);
    compare_online(Source::Dotnet, &parse_dotnet(&ran.text), "nuget.org", |id| nuget_latest(&agent, id))
}

/// Rows of `dotnet tool list -g`, which start after the dashed line under its heading.
fn parse_dotnet(text: &str) -> Vec<(String, String)> {
    let mut rows = false;
    text.lines()
        .filter_map(|line| {
            if line.trim_start().starts_with("---") {
                rows = true;
                return None;
            }
            let parts: Vec<&str> = line.split_whitespace().collect();
            (rows && parts.len() >= 2 && is_package(parts[0]))
                .then(|| (parts[0].to_string(), parts[1].to_string()))
        })
        .collect()
}

/// The newest stable version on nuget.org.
fn nuget_latest(agent: &ureq::Agent, id: &str) -> Result<Option<String>, String> {
    let value = http_json(agent, &format!("https://api.nuget.org/v3-flatcontainer/{}/index.json", id.to_lowercase()))?;
    Ok(value.and_then(|v| v["versions"].as_array()?.iter().rev().filter_map(|v| v.as_str()).find(|v| !v.contains('-')).map(str::to_string)))
}

fn vcpkg(route: &Route) -> Answer {
    let exe = to_path(vcpkg_exe()).ok_or(Silent::Missing)?;
    let ran = capture(&exe, &["update"], route)?;
    ran.answer(parse_vcpkg(&ran.text), &[])
}

/// `fmt:x64-windows 9.1.0 -> 10.2.1` under the "differ from their port versions" heading.
fn parse_vcpkg(text: &str) -> Vec<Update> {
    let mut out = Vec::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        let Some((name, triplet)) = parts.first().and_then(|p| p.split_once(':')) else {
            continue;
        };
        if parts.len() < 4 || parts[2] != "->" || !is_package(name) || parts[1] == parts[3] {
            continue;
        }
        out.push(update(
            Source::Vcpkg,
            &format!("{name}:{triplet}"),
            &format!("{name} ({triplet})"),
            parts[1],
            parts[3],
        ));
    }
    out
}

type Check = fn(&Route) -> Answer;

/// Every source, checked side by side. `on_source` hears about each one as it answers,
/// so the window can show WinGet's list while pip is still thinking.
pub fn list_with(route: &Route, on_source: impl FnMut(&SourceReport, &[Update])) -> Updates {
    check(None, route, on_source)
}

/// The same for `only` some sources, to look again before trying a failed update once more.
pub fn check(only: Option<&[Source]>, route: &Route, on_source: impl FnMut(&SourceReport, &[Update])) -> Updates {
    let sources: [(Source, &str, Check); 8] = [
        (Source::Winget, "winget", winget),
        (Source::Scoop, "scoop", scoop),
        (Source::Chocolatey, "chocolatey", chocolatey),
        (Source::Npm, "npm", npm),
        (Source::Pip, "pip", pip),
        (Source::Cargo, "cargo", cargo),
        (Source::Dotnet, "dotnet", dotnet),
        (Source::Vcpkg, "vcpkg", vcpkg),
    ];
    let chosen: Vec<_> = sources.into_iter().filter(|(source, ..)| only.is_none_or(|o| o.contains(source))).collect();
    collect(&chosen, route, on_source)
}

fn collect(sources: &[(Source, &str, Check)], route: &Route, mut on_source: impl FnMut(&SourceReport, &[Update])) -> Updates {
    let (sender, receiver) = std::sync::mpsc::channel();
    let mut results = Updates::default();
    std::thread::scope(|scope| {
        for &(source, name, check) in sources {
            let sender = sender.clone();
            scope.spawn(move || {
                let _ = sender.send((source, name, check(route)));
            });
        }
        drop(sender);
        for (source, name, answer) in receiver {
            let (state, found, reason) = match answer {
                Ok(found) => (SourceState::Answered, dedup(found), String::new()),
                Err(Silent::Missing) => (SourceState::Missing, Vec::new(), String::new()),
                Err(Silent::Failed(reason)) => (SourceState::Failed, Vec::new(), reason),
            };
            match state {
                SourceState::Failed => results.warnings.push(format!("{name}: {reason}")),
                // Windows comes with it, and without it nothing in the installed-programs list is checked.
                SourceState::Missing if source == Source::Winget => {
                    results.warnings.push("winget: not available to this account; programs from the installed-programs list were not checked".into());
                }
                _ => {}
            }
            let report = SourceReport { source, state, updates: found.len(), reason };
            on_source(&report, &found);
            results.sources.push(report);
            results.updates.extend(found);
        }
    });
    results.updates = dedup(results.updates);
    results.updates.sort_by_cached_key(|u| (u.name.to_lowercase(), u.id.clone()));
    results
}

pub fn list() -> Updates {
    list_with(&Route::default(), |_, _| {})
}

/// Finds the program an update is for, in a list of any length. For display only: an update is always
/// installed by its own package manager, from the data the package manager gave.
pub struct Programs<'a> {
    apps: &'a [App],
    by_id: HashMap<&'a str, usize>,
    by_name: HashMap<String, Vec<usize>>,
    by_key: HashMap<String, Vec<usize>>,
}

impl<'a> Programs<'a> {
    pub fn new(apps: &'a [App]) -> Programs<'a> {
        let mut out = Programs { apps, by_id: HashMap::new(), by_name: HashMap::new(), by_key: HashMap::new() };
        for (at, app) in apps.iter().enumerate() {
            out.by_id.insert(&app.id, at);
            out.by_name.entry(app.name.trim().to_lowercase()).or_default().push(at);
            for key in crate::names::name_keys(&app.name) {
                let same = out.by_key.entry(key).or_default();
                if same.last() != Some(&at) {
                    same.push(at);
                }
            }
        }
        out
    }

    /// Those that carry the update's name, best first, and whether the first one is it beyond doubt.
    fn matches(&self, update: &Update) -> (Vec<usize>, bool) {
        if let Some(&at) = self.by_id.get(update.id.as_str()) {
            return (vec![at], true);
        }
        // What developers' tools install is no program of the same name.
        if !matches!(update.source, Source::Winget | Source::Scoop | Source::Chocolatey) {
            return (Vec::new(), false);
        }
        // WinGet gives the name from the installed-programs list, so it is there word for word.
        if let Some(same) = self.by_name.get(&update.name.trim().to_lowercase()) {
            let version: Vec<usize> = same.iter().copied().filter(|&at| self.apps[at].version == update.installed).collect();
            return match (same.len(), version.len()) {
                (1, _) => (same.clone(), true),
                (_, 1) => (version, true),
                _ => (same.clone(), false),
            };
        }
        // Other package managers do not share the registry's naming, so a name that is unique in the
        // list is taken as the same program; anything ambiguous is left unmarked.
        let mut hits: Vec<usize> = crate::names::name_keys(&update.name).iter().filter_map(|k| self.by_key.get(k)).flatten().copied().collect();
        hits.sort_unstable();
        hits.dedup();
        let sure = hits.len() == 1;
        (hits, sure)
    }

    /// The program that gets the badge.
    pub fn of(&self, update: &Update) -> Option<&'a App> {
        let (found, sure) = self.matches(update);
        found.first().filter(|_| sure).map(|&at| &self.apps[at])
    }

    /// The program whose icon stands for the update; one of the same name will do.
    pub fn like(&self, update: &Update) -> Option<&'a App> {
        self.matches(update).0.first().map(|&at| &self.apps[at])
    }
}

/// Which update belongs to which program, for the badges in the program list.
pub fn badges(apps: &[App], updates: &[Update]) -> Vec<(String, Update)> {
    let programs = Programs::new(apps);
    updates.iter().filter_map(|u| Some((programs.of(u)?.id.clone(), u.clone()))).collect()
}

/// Versions reach the command line too. winget cuts long ones off with an ellipsis, which is no version.
pub(crate) fn is_version(version: &str) -> bool {
    !version.is_empty() && version.chars().all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c))
}

/// `fmt:x64-windows`, the form vcpkg takes on its command line.
fn is_vcpkg_spec(spec: &str) -> bool {
    let plain = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "_-".contains(c));
    spec.split_once(':').is_some_and(|(name, triplet)| plain(name) && plain(triplet))
}

/// WinGet for a command line, by its full path: the short name depends on the search path.
pub(crate) fn winget_command() -> String {
    winget_exe().map_or("winget".into(), |exe| format!("\"{}\"", exe.display()))
}

/// The command line that installs the newer version of this one package. Where the package manager can
/// be told a version it is the one the user was shown.
pub(crate) fn upgrade_line(update: &Update, route: &Route) -> Option<String> {
    let (_, package) = update.id.split_once(':')?;
    let version = &update.available;
    if update.source == Source::Vcpkg {
        // Named on its own: without a name `vcpkg upgrade` rebuilds everything that is out of date.
        return is_vcpkg_spec(package).then(|| Some(format!("\"{}\" upgrade {package} --no-dry-run", to_path(vcpkg_exe())?)))?;
    }
    if !is_package(package) || package.starts_with('-') {
        return None;
    }
    Some(match update.source {
        Source::Winget => {
            let unknown = if update.installed.starts_with(|c: char| c.is_ascii_digit()) { "" } else { " --include-unknown" };
            format!(
                "{} upgrade --id {package} -e --silent{unknown} --accept-package-agreements --accept-source-agreements --disable-interactivity {}",
                winget_command(),
                route.winget_arguments().join(" ")
            )
        }
        Source::Scoop => format!("\"{}\" update {package}{}", to_path(scoop_shim())?, if scoop_is_global(package) { " --global" } else { "" }),
        Source::Chocolatey => format!("\"{}\" upgrade {package} -y --no-color{}", to_path(choco_exe())?, route.choco_arguments()),
        _ if !is_version(version) => return None,
        Source::Npm => format!("npm install -g {package}@{version}"),
        // Without `--no-user` pip quietly installs a second copy for this user when it may not write to
        // the first; and `pip.exe` cannot replace itself, Python has to do that.
        Source::Pip => {
            let scope = if update.per_user { "--user" } else { "--no-user" };
            let pip = if package.eq_ignore_ascii_case("pip") { "python -m pip" } else { "pip" };
            format!("{pip} install --upgrade {package}=={version} {scope} --progress-bar raw --no-input --disable-pip-version-check")
        }
        Source::Cargo => format!("\"{}\" install {package} --version {version} --force", to_path(cargo_exe())?),
        Source::Dotnet => format!("\"{}\" tool update -g {package} --version {version}", to_path(dotnet_exe())?),
        _ => return None,
    })
}

/// Installed with `--global` and not also for the user: only an administrator can update it.
pub(crate) fn scoop_is_global(package: &str) -> bool {
    let user = scoop_shim().and_then(|s| Some(s.parent()?.parent()?.join("apps").join(package)));
    let global = env_dir("SCOOP_GLOBAL").or_else(|| env_dir("ProgramData").map(|p| p.join("scoop")));
    !user.is_some_and(|p| p.is_dir()) && global.is_some_and(|p| p.join("apps").join(package).is_dir())
}

/// Where package managers run: a folder without project files, which some of them would act on (vcpkg
/// refuses to upgrade beside a `vcpkg.json`, npm and pip read settings from the current folder).
pub(crate) fn working_dir() -> Option<PathBuf> {
    env_dir("SystemRoot").map(|d| d.join("System32")).filter(|d| d.is_dir())
}

/// What vcpkg would remove and rebuild to upgrade `updates`: the packages themselves and everything
/// installed that depends on them. Nothing is changed.
pub fn vcpkg_plan(updates: &[Update]) -> Result<Vec<String>, String> {
    let specs: Vec<&str> = updates.iter().filter(|u| u.source == Source::Vcpkg).filter_map(|u| u.id.split_once(':')).map(|(_, s)| s).collect();
    if specs.is_empty() || !specs.iter().all(|s| is_vcpkg_spec(s)) {
        return Err("no upgrade command for this package".into());
    }
    let exe = to_path(vcpkg_exe()).ok_or("vcpkg was not found")?;
    let mut args = vec!["upgrade"];
    args.extend(&specs);
    let plan = parse_vcpkg_plan(&capture(&exe, &args, &Route::default()).map_err(|_| "vcpkg upgrade did not answer")?.text);
    if plan.is_empty() { Err("vcpkg gave no plan for this upgrade".into()) } else { Ok(plan) }
}

/// `    fmt[core]:x64-windows@10.2.1` and `  * spdlog:x64-windows@1.14.1`, whatever the headings above say.
fn parse_vcpkg_plan(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines().filter(|l| l.starts_with("  ")) {
        let item = line.trim().trim_start_matches("* ");
        let spec = item.split_whitespace().next().unwrap_or_default();
        let (name, rest) = spec.split_once(':').unwrap_or_default();
        let (name, triplet) = (name.split('[').next().unwrap_or_default(), rest.split('@').next().unwrap_or_default());
        let package = format!("{name}:{triplet}");
        // Listed twice when it is removed first and rebuilt after.
        if is_vcpkg_spec(&package) && !out.contains(&package) {
            out.push(package);
        }
    }
    out
}

fn dotnet_exe() -> Option<PathBuf> {
    let exe = env_dir("ProgramFiles")?.join("dotnet").join("dotnet.exe");
    exe.is_file().then_some(exe)
}

fn vcpkg_exe() -> Option<PathBuf> {
    let exe = env_dir("VCPKG_ROOT")?.join("vcpkg.exe");
    exe.is_file().then_some(exe)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCOOP: &str = "WARN  Scoop out of date. Run 'scoop update' to get the latest changes.\n\n\
Name  Installed Version Latest Version Missing Dependencies Info\n\
----  ----------------- -------------- -------------------- ----\n\
xmake 3.0.6             3.0.8                               \n\
zedg  1.0.0             1.1.8                               \n";

    const CHOCO: &str =
        "chocolatey|2.4.3|2.7.5|false\nmaven|3.9.12|3.10.2|false\npinnedtool|1.0|2.0|true\n";

    const NPM: &str = "npm warn Unknown user config \"electron_mirror\".\n{\"agent-browser\":{\"current\":\"0.44.0\",\"wanted\":\"0.44.0\",\"latest\":\"0.45.0\",\"location\":\"C:\\\\npm\"}}\n";

    const PIP: &str = "[{\"name\": \"requests\", \"version\": \"2.33.1\", \"latest_version\": \"2.34.2\", \"latest_filetype\": \"wheel\"}]\n[notice] A new release of pip is available: 26.1.1 -> 26.3\n";

    #[test]
    fn winget_table_is_read_from_its_right_end() {
        // The heading is in Chinese, the way Winget prints it on a Chinese Windows.
        let chinese = "名称                                                         ID                                    版本           可用            源\n\
----------------------------------------------------------------------------------------------------------------------------------------\n\
123云盘                                                      123.123pan                            3.2.7.0        3.3.1.0         winget\n\
7-Zip 26.02 (x64)                                            7zip.7zip                             26.02          26.06           winget\n\
已固定                                                        Pinned.App                            1.0            未知            winget\n\
51 升级可用。\n";
        let found = parse_winget(chinese).0;
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(
            (found[0].id.as_str(), found[0].name.as_str()),
            ("WINGET:123.123pan", "123云盘")
        );
        assert_eq!(
            (found[0].installed.as_str(), found[0].available.as_str()),
            ("3.2.7.0", "3.3.1.0")
        );
        assert_eq!(
            (found[1].id.as_str(), found[1].name.as_str()),
            ("WINGET:7zip.7zip", "7-Zip 26.02 (x64)")
        );

        // Without the source column (`--source winget`) a row has one field fewer.
        let english = "Name                     Id               Version   Available\n\
------------------------------------------------------------\n\
Git                      Git.Git          2.40.0    2.44.0\n";
        let found = parse_winget(english).0;
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(
            (found[0].id.as_str(), found[0].name.as_str()),
            ("WINGET:Git.Git", "Git")
        );
    }

    /// Reported by a real machine: a long name overflows into the Id column, and an Id as wide
    /// as its column is separated from the version by a single space.
    #[test]
    fn winget_rows_survive_overflowing_names_and_wide_ids() {
        let text = "名称                                     ID                                 版本            可用            源\n\
Microsoft Visual C++ 2012 Redistributable (x64) - 11.0.60610 Microsoft.VCRedist.2012.x64           11.0.60610.1   11.0.61030.0    winget\n\
Visual Studio Community 2022                                 Microsoft.VisualStudio.2022.Community 17.14.33       17.14.45        winget\n";
        let found = parse_winget(text).0;
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[0].id, "WINGET:Microsoft.VCRedist.2012.x64");
        assert_eq!(
            found[0].name,
            "Microsoft Visual C++ 2012 Redistributable (x64) - 11.0.60610"
        );
        assert_eq!(
            (found[1].id.as_str(), found[1].name.as_str()),
            (
                "WINGET:Microsoft.VisualStudio.2022.Community",
                "Visual Studio Community 2022"
            )
        );
    }

    /// Issue #4: a program listed twice by `winget upgrade` must not produce duplicate row keys.
    #[test]
    fn winget_duplicate_package_ids_are_collapsed() {
        let text = "名称      ID                    版本    可用     源\n\
CC Switch farion1231.CC-Switch  4.0.27  4.0.35   winget\n\
CC Switch farion1231.CC-Switch  4.0.27  4.0.35   winget\n";
        let found = parse_winget(text).0;
        assert_eq!(found.len(), 1, "{found:?}");
    }

    #[test]
    fn cargo_and_dotnet_lists_are_read() {
        let cargo = "agent-browser v0.44.0:\n    agent-browser.exe\ncargo-edit v0.12.2:\n    cargo-add.exe\n";
        assert_eq!(
            parse_cargo(cargo),
            [
                ("agent-browser".to_string(), "0.44.0".to_string()),
                ("cargo-edit".to_string(), "0.12.2".to_string())
            ]
        );

        let dotnet = "包 ID                    版本              命令             \n\
-------------------------------------------------------\n\
dotnet-dump             9.0.661903      dotnet-dump    \n\
ilspycmd                8.2.0.7535      ilspycmd       \n";
        assert_eq!(parse_dotnet(dotnet).len(), 2);
        assert_eq!(
            parse_dotnet(dotnet)[1],
            ("ilspycmd".to_string(), "8.2.0.7535".to_string())
        );
        assert!(parse_dotnet("没有全局工具").is_empty());
    }

    #[test]
    fn vcpkg_arrows_become_updates() {
        let text = "The following packages are up to date:\n    zlib:x64-windows\n\
The following packages differ from their port versions:\n    fmt:x64-windows 9.1.0 -> 10.2.1\n";
        let found = parse_vcpkg(text);
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].id.as_str(), found[0].available.as_str()),
            ("VCPKG:fmt:x64-windows", "10.2.1")
        );
    }

    #[test]
    fn vcpkg_upgrades_only_what_was_chosen_and_shows_what_that_rebuilds() {
        assert!(is_vcpkg_spec("fmt:x64-windows") && is_vcpkg_spec("boost-asio:x64-windows-static"));
        assert!(!is_vcpkg_spec("fmt") && !is_vcpkg_spec("fmt:") && !is_vcpkg_spec("fmt:x64 --no-dry-run") && !is_vcpkg_spec("a:b:c"));
        let plan = "The following packages will be rebuilt:\n    fmt:x64-windows@10.2.1\n  * spdlog[core,fmt]:x64-windows@1.14.1#1\n\
Additional packages (*) will be modified to complete this operation.\nIf you are sure, run with --no-dry-run.\n";
        assert_eq!(parse_vcpkg_plan(plan), ["fmt:x64-windows", "spdlog:x64-windows"]);
    }

    #[test]
    fn upgrade_lines_name_one_package_and_the_version_shown() {
        let line = |source, package: &str, available: &str| upgrade_line(&update(source, package, package, "1.0", available), &Route::default());
        assert_eq!(line(Source::Npm, "@scope/pkg", "2.0.0").as_deref(), Some("npm install -g @scope/pkg@2.0.0"));
        assert!(line(Source::Pip, "requests", "2.34.2").unwrap().starts_with("pip install --upgrade requests==2.34.2 --no-user"));
        assert!(line(Source::Pip, "pip", "26.1").unwrap().starts_with("python -m pip install"));
        assert!(!line(Source::Winget, "7zip.7zip", "26.06").unwrap().contains("--include-unknown"));
        assert!(upgrade_line(&update(Source::Winget, "A.B", "A", "Unknown", "2"), &Route::default()).unwrap().contains("--include-unknown"));
        for (package, version) in [("a&calc", "1"), ("--index-url", "1"), ("a", "1&calc"), ("a", "1.2\u{2026}"), ("a", "")] {
            assert_eq!(line(Source::Npm, package, version), None, "{package} {version}");
        }
    }

    #[test]
    fn json_is_found_behind_notices_with_brackets() {
        let text = "Could not fetch URL (SSLError(8, '[SSL: EOF]')) - skipping\n[{\"name\": \"a\", \"version\": \"1\", \"latest_version\": \"2\"}]\n[notice] x";
        assert_eq!(parse_pip(text).len(), 1);
        assert!(parse_cargo("tool v1.0.0 (https://github.com/x/tool#abc):\n    tool.exe\n").is_empty());
    }

    #[test]
    fn scoop_status_becomes_updates() {
        let found = parse_scoop(SCOOP);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(
            (
                found[0].id.as_str(),
                found[0].installed.as_str(),
                found[0].available.as_str()
            ),
            ("SCOOP:xmake", "3.0.6", "3.0.8")
        );
        assert_eq!(found[1].source, Source::Scoop);
        // The warning above the table is not a package.
        assert!(!found.iter().any(|u| u.name == "WARN"));
    }

    #[test]
    fn chocolatey_rows_ignore_pinned_packages() {
        let found = parse_choco(CHOCO);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].id, "CHOCO:chocolatey");
        assert!(!found.iter().any(|u| u.name == "pinnedtool"));
    }

    #[test]
    fn npm_json_survives_the_warnings_in_front_of_it() {
        let found = parse_npm(NPM);
        assert_eq!(found.len(), 1);
        assert_eq!(
            (
                found[0].id.as_str(),
                found[0].installed.as_str(),
                found[0].available.as_str()
            ),
            ("NPM:agent-browser", "0.44.0", "0.45.0")
        );
        assert!(parse_npm("{}").is_empty());
    }

    #[test]
    fn pip_json_survives_the_notice_after_it() {
        let found = parse_pip(PIP);
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].name.as_str(), found[0].available.as_str()),
            ("requests", "2.34.2")
        );
        assert!(parse_pip("[]").is_empty());
        assert!(parse_pip("pip is not recognised").is_empty());
    }

    #[test]
    fn names_that_could_reach_the_command_line_are_refused() {
        assert!(
            is_package("putty.portable") && is_package("7zip.7zip") && is_package("@scope/pkg")
        );
        assert!(!is_package("a & calc"));
        assert!(!is_package(""));
    }

    #[test]
    fn only_the_matching_program_is_marked() {
        let item = |id: &str, name: &str| App {
            id: id.into(),
            name: name.into(),
            ..App::default()
        };
        // The last two share a name, so neither can be told from the other.
        let apps = vec![
            item("SCOOP:xmake", "xmake"),
            item("HKLM:64:7zip", "7-Zip 26.02 (x64)"),
            item("HKLM:64:copy1", "Copy"),
            item("HKLM:64:copy2", "COPY"),
        ];
        let updates = vec![
            Update {
                id: "SCOOP:xmake".into(),
                source: Source::Scoop,
                name: "xmake".into(),
                installed: "3.0.6".into(),
                available: "3.0.8".into(),
                per_user: false,
            },
            Update {
                id: "WINGET:7zip.7zip".into(),
                source: Source::Winget,
                name: "7-Zip".into(),
                installed: "26.02".into(),
                available: "26.06".into(),
                per_user: false,
            },
            Update {
                id: "WINGET:copy.copy".into(),
                source: Source::Winget,
                name: "Copy".into(),
                installed: "1".into(),
                available: "2".into(),
                per_user: false,
            },
        ];
        let marked = badges(&apps, &updates);
        let marked: Vec<_> = marked.iter().map(|(app, u)| (app.as_str(), u.id.as_str())).collect();
        // By the package manager's own entry, by a name unique in the list, and not at all by an ambiguous one.
        assert_eq!(marked, [("SCOOP:xmake", "SCOOP:xmake"), ("HKLM:64:7zip", "WINGET:7zip.7zip")]);
        assert_eq!(Programs::new(&apps).like(&updates[2]).unwrap().id, "HKLM:64:copy1", "any of them has the right icon");
    }

    #[test]
    fn programs_that_differ_by_version_only_are_told_apart() {
        let python = |version: &str| App { id: version.into(), name: format!("Python {version} (64-bit)"), version: version.into(), ..App::default() };
        let twin = |id: &str, version: &str| App { id: id.into(), name: "Twin".into(), version: version.into(), ..App::default() };
        let apps = [python("3.13.0"), python("3.14.5"), twin("old", "1.0"), twin("new", "2.0")];
        let of = |u: &Update| badges(&apps, std::slice::from_ref(u)).pop().map(|(id, _)| id);
        assert_eq!(of(&update(Source::Winget, "Python.Python.3.14", "Python 3.14.5 (64-bit)", "3.14.5", "3.14.11")).as_deref(), Some("3.14.5"));
        assert_eq!(of(&update(Source::Winget, "Twin.Twin", "Twin", "2.0", "3.0")).as_deref(), Some("new"));
        assert_eq!(of(&update(Source::Pip, "twin", "Twin", "2.0", "3.0")), None, "a Python package is not the program of that name");
    }

    #[test]
    fn thousands_of_updates_are_matched_at_once() {
        let apps: Vec<App> = (0..5000).map(|i| App { id: format!("A{i}"), name: format!("Program {i}x (x64)"), ..App::default() }).collect();
        let updates: Vec<Update> = (0..5000).map(|i| update(Source::Winget, &format!("P.{i}"), &format!("Program {i}x"), "1", "2")).collect();
        let started = Instant::now();
        assert_eq!(badges(&apps, &updates).len(), 5000);
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    }

    #[test]
    fn winget_rows_with_a_bound_or_a_letter_for_a_version_count() {
        let text = "Name              Id                Version     Available   Source\n\
-----------------------------------------------------------------\n\
Python Launcher   Python.Launcher   < 3.14.7    3.15.3      winget\n\
Some Tool         Some.Tool         v1.2        v1.3        winget\n\
Anderes           An.Deres          Unbekannt   2.0         winget\n\
Cut Off           Cut.Of…           1.0         2.0         winget\n\
4 upgrades available.\n\
1 package(s) have pins that prevent upgrade. Use the 'winget pin' command to view and edit pins. Using the --include-pinned argument may show more results.\n";
        let (found, unread) = parse_winget(text);
        assert_eq!(found.iter().map(|u| (u.id.as_str(), u.installed.as_str())).collect::<Vec<_>>(), [("WINGET:Python.Launcher", "< 3.14.7"), ("WINGET:Some.Tool", "v1.2"), ("WINGET:An.Deres", "Unbekannt")]);
        assert_eq!(unread, 1, "a row that was not understood is not passed over in silence");
        assert_eq!(parse_winget("Did not find any source that matches the given name: winget\n").1, 0);
    }

    #[test]
    fn the_program_file_corrects_a_stale_entry_but_only_where_the_numbers_agree() {
        // WorkBuddy as reported: updated by itself, entered in Windows' list as first installed.
        assert_eq!(judge_file("5.12.3", "5.13.2.0", "5.13.2"), Told::Current);
        assert_eq!(judge_file("4.24.0.8008", "4.48.4", "4.49.0.6162"), Told::Newer("4.48.4".into()));
        assert_eq!(judge_file("Unknown", "2.0", "2.0.0"), Told::Current);
        // Visual Studio numbers its file differently; an old file, a bare number and words say nothing.
        assert_eq!(judge_file("17.14.33", "17.14.37314.3", "17.14.47"), Told::Nothing);
        assert_eq!(judge_file("2.5", "1.0.0.0", "2.6"), Told::Nothing);
        assert_eq!(judge_file("6", "7", "7"), Told::Nothing);
        assert_eq!(judge_file("1.0", "1.1 beta", "1.2"), Told::Nothing);
        assert_eq!(judge_file("Unknown", "1.5", "2.0"), Told::Nothing);
    }

    /// Issue #13: a source that failed used to look like one without updates.
    #[test]
    fn a_source_that_failed_is_not_up_to_date() {
        let ran = |text: &str, errors: &str, code: u32| Ran { text: text.into(), errors: errors.into(), code };
        assert_eq!(ran("", "", 0).answer(Vec::new(), &[]), Ok(Vec::new()));
        assert_eq!(ran("No packages found", "", 0x8A15_0014).answer(Vec::new(), &[0x8A15_0014]), Ok(Vec::new()));
        assert_eq!(ran("\n  - \nFailed to open the source.\nThe configured sources are:\n  msstore\n", "", 0x8A15_0045).answer(Vec::new(), &[]), Err(Silent::Failed("Failed to open the source. (0x8A150045)".into())));
        assert_eq!(ran("x", "broken", 1).answer(Vec::new(), &[]), Err(Silent::Failed("broken (1)".into())));
        // npm exits with 1 because there is something to update.
        assert_eq!(ran("", "", 1).answer(vec![update(Source::Npm, "a", "a", "1", "2")], &[]).unwrap().len(), 1);

        let found = collect(
            &[
                (Source::Winget, "winget", |_| Err(Silent::Missing)),
                (Source::Scoop, "scoop", |_| Err(Silent::Missing)),
                (Source::Pip, "pip", |_| Err(Silent::Failed(TIMED_OUT.into()))),
                (Source::Npm, "npm", |_| Ok(Vec::new())),
            ],
            &Route::default(),
            |_, _| {},
        );
        assert!(found.answered(Source::Npm) && !found.answered(Source::Winget) && !found.answered(Source::Pip));
        // WinGet belongs to Windows; Scoop is only missing where nobody wanted it.
        assert_eq!(found.warnings.len(), 2, "{:?}", found.warnings);
    }

    #[test]
    fn a_registry_out_of_reach_is_a_failure_and_an_unknown_package_is_not() {
        let packages: Vec<(String, String)> = (0..40).map(|i| (format!("p{i}"), "1".to_string())).collect();
        let started = Instant::now();
        let found = compare_online(Source::Cargo, &packages, "crates.io", |name| {
            std::thread::sleep(Duration::from_millis(20));
            Ok((name != "p3").then(|| "2".to_string()))
        });
        assert_eq!(found.unwrap().len(), 39);
        assert!(started.elapsed() < Duration::from_millis(600), "asked side by side: {:?}", started.elapsed());
        assert_eq!(compare_online(Source::Cargo, &packages, "crates.io", |_| Err("no network".into())), Err(Silent::Failed("crates.io: no network".into())));
        assert_eq!(compare_online(Source::Cargo, &[], "crates.io", |_| Err("no network".into())), Ok(Vec::new()));
    }
}
