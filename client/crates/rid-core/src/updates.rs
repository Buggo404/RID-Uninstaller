//! Newer versions of what is installed, from the package managers and toolchains.

use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::inventory::{App, Source};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const TIMEOUT: Duration = Duration::from_secs(40);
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

#[derive(Serialize, Default)]
pub struct Updates {
    pub updates: Vec<Update>,
    /// Sources that could not answer, by name; the rest of the list is still usable.
    pub warnings: Vec<String>,
    /// The same sources, for code: nothing is known about their packages.
    #[serde(skip)]
    pub unanswered: Vec<Source>,
}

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

/// Runs a program, returning its standard output whatever its exit code: the package tools
/// exit non-zero when they have something to report. `None` when it cannot run or hangs.
fn capture(program: &str, args: &[&str]) -> Option<String> {
    let mut command = Command::new(program);
    command.args(args);
    capture_from(command)
}

/// The same, for the `.cmd` shims of Scoop and npm, which only run through a command processor.
fn capture_shell(line: &str) -> Option<String> {
    let mut command = Command::new(crate::ops::system32("cmd.exe"));
    // `raw_arg` keeps the quotes as written: `cmd /c "` + line + `"` is the one form that both
    // a plain command and a quoted path survive.
    command.arg("/c").raw_arg(format!("\"{line}\""));
    capture_from(command)
}

fn capture_from(mut command: Command) -> Option<String> {
    if let Some(dir) = working_dir() {
        command.current_dir(dir);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    // Read on another thread: a full pipe would otherwise block a talkative tool forever.
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        bytes
    });
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let bytes = reader.join().ok()?;
    // winget, scoop and npm write UTF-8; anything else is only ever shown, never parsed.
    Some(
        String::from_utf8(bytes.clone())
            .unwrap_or_else(|_| String::from_utf8_lossy(&bytes).into_owned()),
    )
}

/// The first JSON value in `text`, ignoring notices the tools print around it. Those can hold brackets
/// of their own (`[notice]`, `[SSL: ...]`), so each one is tried until something parses.
fn first_json(text: &str) -> Option<serde_json::Value> {
    text.match_indices(['{', '[']).find_map(|(start, _)| {
        serde_json::Deserializer::from_str(&text[start..]).into_iter::<serde_json::Value>().next()?.ok()
    })
}

fn http_json(url: &str) -> Option<serde_json::Value> {
    let mut response = ureq::get(url)
        .header("User-Agent", USER_AGENT)
        .config()
        .timeout_global(Some(Duration::from_secs(10)))
        .http_status_as_error(false)
        .build()
        .call()
        .ok()?;
    if response.status().as_u16() != 200 {
        return None;
    }
    let body = response
        .body_mut()
        .with_config()
        .limit(2 * 1024 * 1024)
        .read_to_string()
        .ok()?;
    serde_json::from_str(&body).ok()
}

fn cargo_exe() -> Option<PathBuf> {
    let cargo = env_dir("USERPROFILE")?
        .join(".cargo")
        .join("bin")
        .join("cargo.exe");
    cargo.is_file().then_some(cargo)
}

/// A path from the environment; variables that exist but are empty count as unset.
fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn scoop_shim() -> Option<PathBuf> {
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

fn scoop() -> Result<Vec<Update>, String> {
    let Some(shim) = to_path(scoop_shim()) else {
        return Ok(Vec::new()); // not installed, so nothing to say
    };
    let text = capture_shell(&format!("\"{shim}\" status")).ok_or("scoop status did not answer")?;
    Ok(parse_scoop(&text))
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

fn chocolatey() -> Result<Vec<Update>, String> {
    let Some(exe) = to_path(choco_exe()) else {
        return Ok(Vec::new());
    };
    let text =
        capture(&exe, &["outdated", "-r", "--no-color"]).ok_or("choco outdated did not answer")?;
    Ok(parse_choco(&text))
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

fn npm() -> Result<Vec<Update>, String> {
    let text = capture_shell("npm outdated -g --json").ok_or("npm did not answer")?;
    Ok(parse_npm(&text))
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

fn pip() -> Result<Vec<Update>, String> {
    let text = capture_shell("pip list --outdated --format=json -v --disable-pip-version-check").ok_or("pip did not answer")?;
    Ok(parse_pip(&text))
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

/// Whether a token is a version, which is what separates a row's data from its name.
fn looks_like_version(token: &str) -> bool {
    token.starts_with(|c: char| c.is_ascii_digit())
        || matches!(token, "未知" | "Unknown" | "—" | "-")
}

fn winget_alias() -> Option<PathBuf> {
    let alias = env_dir("LOCALAPPDATA")?
        .join("Microsoft")
        .join("WindowsApps")
        .join("winget.exe");
    alias.is_file().then_some(alias)
}

fn winget() -> Result<Vec<Update>, String> {
    if winget_alias().is_none() {
        return Ok(Vec::new()); // not installed, so nothing to say
    }
    // Looking for updates agrees to nothing on the user's behalf. A source whose terms were never accepted
    // (the Store, on a new machine) is left out; winget's own source has none.
    let list = "winget upgrade --include-unknown --disable-interactivity";
    let text = capture_shell(list).ok_or("winget did not answer")?;
    let mut found = parse_winget(&text);
    if found.is_empty() {
        found = capture_shell(&format!("{list} --source winget")).map(|t| parse_winget(&t)).unwrap_or_default();
    }
    Ok(found)
}

/// Rows are read from their right end: `… name id version available [source]`. Names contain
/// spaces and can overflow into the next column, so neither splitting on spaces nor slicing
/// at the heading's columns gives the same answer for every row.
fn parse_winget(text: &str) -> Vec<Update> {
    let mut out = Vec::new();
    for line in text.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let Some(last) = tokens.last() else { continue };
        let source = usize::from(matches!(*last, "winget" | "msstore"));
        if tokens.len() < 4 + source {
            continue;
        }
        let at = tokens.len() - 3 - source;
        let (id, installed, available) = (tokens[at], tokens[at + 1], tokens[at + 2]);
        if !is_package(id) || id.len() < 3 || at == 0 || id.eq_ignore_ascii_case("id") {
            continue;
        }
        if !looks_like_version(installed)
            || !looks_like_version(available)
            || installed == available
        {
            continue;
        }
        // An unknown installed version is still updatable; an unknown target is not.
        if matches!(available, "未知" | "Unknown") {
            continue;
        }
        out.push(update(
            Source::Winget,
            id,
            &tokens[..at].join(" "),
            installed,
            available,
        ));
    }
    dedup(out)
}

fn cargo() -> Result<Vec<Update>, String> {
    let Some(exe) = to_path(cargo_exe()) else {
        return Ok(Vec::new());
    };
    let text =
        capture(&exe, &["install", "--list"]).ok_or("cargo install --list did not answer")?;
    Ok(check_crates(&parse_cargo(&text)))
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

/// crates.io is asked about four crates at a time; a crate it does not know is skipped.
fn check_crates(crates: &[(String, String)]) -> Vec<Update> {
    let mut out = Vec::new();
    std::thread::scope(|scope| {
        for chunk in crates.chunks(4) {
            let found = scope.spawn(move || {
                chunk
                    .iter()
                    .filter_map(|(name, installed)| {
                        let value = http_json(&format!("https://crates.io/api/v1/crates/{name}"))?;
                        let available = value["crate"]["max_stable_version"].as_str()?;
                        (available != installed)
                            .then(|| update(Source::Cargo, name, name, installed, available))
                    })
                    .collect::<Vec<_>>()
            });
            out.extend(found.join().unwrap_or_default());
        }
    });
    out
}

fn dotnet() -> Result<Vec<Update>, String> {
    let Some(exe) = to_path(dotnet_exe()) else {
        return Ok(Vec::new());
    };
    let text = capture(&exe, &["tool", "list", "-g"]).ok_or("dotnet tool list did not answer")?;
    let tools = parse_dotnet(&text);
    let mut out = Vec::new();
    std::thread::scope(|scope| {
        for chunk in tools.chunks(4) {
            let found = scope.spawn(move || {
                chunk
                    .iter()
                    .filter_map(|(id, installed)| {
                        let available = nuget_latest(id)?;
                        (available != *installed)
                            .then(|| update(Source::Dotnet, id, id, installed, &available))
                    })
                    .collect::<Vec<_>>()
            });
            out.extend(found.join().unwrap_or_default());
        }
    });
    Ok(out)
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
fn nuget_latest(id: &str) -> Option<String> {
    let value = http_json(&format!(
        "https://api.nuget.org/v3-flatcontainer/{}/index.json",
        id.to_lowercase()
    ))?;
    value["versions"]
        .as_array()?
        .iter()
        .rev()
        .filter_map(|v| v.as_str())
        .find(|v| !v.contains('-'))
        .map(str::to_string)
}

fn vcpkg() -> Result<Vec<Update>, String> {
    let Some(exe) = to_path(vcpkg_exe()) else {
        return Ok(Vec::new());
    };
    let text = capture(&exe, &["update"]).ok_or("vcpkg update did not answer")?;
    Ok(parse_vcpkg(&text))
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

type Check = fn() -> Result<Vec<Update>, String>;

/// Every source, checked side by side. `on_source` hears about each one as it answers,
/// so the window can show WinGet's list while pip is still thinking.
pub fn list_with(on_source: impl FnMut(&str, &Result<Vec<Update>, String>)) -> Updates {
    check(None, on_source)
}

/// The same for `only` some sources, to look again before trying a failed update once more.
pub fn check(only: Option<&[Source]>, mut on_source: impl FnMut(&str, &Result<Vec<Update>, String>)) -> Updates {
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
    let (sender, receiver) = std::sync::mpsc::channel();
    let mut results = Updates::default();
    std::thread::scope(|scope| {
        for (source, name, check) in sources.into_iter().filter(|(source, ..)| only.is_none_or(|o| o.contains(source))) {
            let sender = sender.clone();
            scope.spawn(move || {
                let _ = sender.send((source, name, check()));
            });
        }
        drop(sender);
        for (source, name, result) in receiver {
            let result = result.map(dedup);
            match &result {
                Ok(found) => results.updates.extend(found.iter().cloned()),
                Err(reason) => {
                    results.warnings.push(format!("{name}: {reason}"));
                    results.unanswered.push(source);
                }
            }
            on_source(name, &result);
        }
    });
    results.updates = dedup(results.updates);
    results
        .updates
        .sort_by_cached_key(|u| (u.name.to_lowercase(), u.id.clone()));
    results
}

pub fn list() -> Updates {
    list_with(|_, _| {})
}

/// Marks the programs that have a newer version, for the badge in the program list, and returns
/// which update belongs to which program. Matching is for display only: an update is always
/// installed by its own package manager, from the data the package manager gave.
pub fn attach(apps: &mut [App], updates: &[Update]) -> Vec<(String, Update)> {
    let mut marked = Vec::new();
    for update in updates {
        if let Some(app) = apps.iter_mut().find(|a| a.id == update.id) {
            app.update = Some(update.available.clone());
            marked.push((app.id.clone(), update.clone()));
            continue;
        }
        // Package managers do not share the registry's naming, so a name that is unique in the
        // list is taken as the same program; anything ambiguous is left unmarked.
        let keys = crate::names::name_keys(&update.name);
        if keys.is_empty() {
            continue;
        }
        let mut hits: Vec<&mut App> = apps
            .iter_mut()
            .filter(|a| {
                crate::names::name_keys(&a.name)
                    .iter()
                    .any(|k| keys.contains(k))
            })
            .collect();
        if hits.len() == 1 {
            hits[0].update = Some(update.available.clone());
            marked.push((hits[0].id.clone(), update.clone()));
        }
    }
    marked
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

/// The command line that installs the newer version of this one package. Where the package manager can
/// be told a version it is the one the user was shown.
pub(crate) fn upgrade_line(update: &Update) -> Option<String> {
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
                "winget upgrade --id {package} -e --silent{unknown} --accept-package-agreements --accept-source-agreements --disable-interactivity"
            )
        }
        Source::Scoop => format!("\"{}\" update {package}{}", to_path(scoop_shim())?, if scoop_is_global(package) { " --global" } else { "" }),
        Source::Chocolatey => format!("\"{}\" upgrade {package} -y --no-progress --no-color", to_path(choco_exe())?),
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
    let plan = parse_vcpkg_plan(&capture(&exe, &args).ok_or("vcpkg upgrade did not answer")?);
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
        let found = parse_winget(chinese);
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
        let found = parse_winget(english);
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
        let found = parse_winget(text);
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
        let found = parse_winget(text);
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
        let line = |source, package: &str, available: &str| upgrade_line(&update(source, package, package, "1.0", available));
        assert_eq!(line(Source::Npm, "@scope/pkg", "2.0.0").as_deref(), Some("npm install -g @scope/pkg@2.0.0"));
        assert!(line(Source::Pip, "requests", "2.34.2").unwrap().starts_with("pip install --upgrade requests==2.34.2 --no-user"));
        assert!(line(Source::Pip, "pip", "26.1").unwrap().starts_with("python -m pip install"));
        assert!(!line(Source::Winget, "7zip.7zip", "26.06").unwrap().contains("--include-unknown"));
        assert!(upgrade_line(&update(Source::Winget, "A.B", "A", "Unknown", "2")).unwrap().contains("--include-unknown"));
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
        let mut apps = vec![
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
        attach(&mut apps, &updates);
        assert_eq!(
            apps[0].update.as_deref(),
            Some("3.0.8"),
            "the package manager's own entry is matched by id"
        );
        assert_eq!(
            apps[1].update.as_deref(),
            Some("26.06"),
            "a name that is unique in the list is taken as the program"
        );
        assert_eq!(
            (apps[2].update.as_deref(), apps[3].update.as_deref()),
            (None, None),
            "an ambiguous name marks nothing"
        );
    }
}
