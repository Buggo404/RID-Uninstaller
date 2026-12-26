//! Removal with undo. Nothing is destroyed here: files are moved into a quarantine folder on
//! their own volume, registry data is exported first, and `restore` puts a batch back.

use std::fs;
use std::io;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use windows::Win32::Storage::FileSystem::{MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW};
use windows::core::{HSTRING, PCWSTR};
use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_ALL_ACCESS, KEY_READ, KEY_WOW64_64KEY};
use winreg::{RegKey, RegValue};

use crate::paths::Scope;
use crate::safety::{self, Roots, norm, within};
use crate::scan::Target;
use crate::{elevation, paths, tasks, usage};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const QUARANTINE: &str = "RidQuarantine";

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Stored {
    Path { original: String, stored: String },
    /// `file` is a `reg export` of the key, kept next to the manifest.
    RegKey { key: String, file: String },
    RegValue { key: String, name: String, vtype: u32, data: Vec<u8> },
    Service { name: String, file: String },
    /// `file` is the task's XML export, kept next to the manifest.
    Task { path: String, file: String },
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct Manifest {
    label: String,
    created: u64,
    items: Vec<Stored>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct LogEntry {
    pub target: Target,
    pub ok: bool,
    pub message: String,
}

#[derive(Serialize, Deserialize, Debug, Default)]
pub struct Report {
    /// `None` when nothing was removed, so there is nothing to undo.
    pub batch: Option<String>,
    pub log: Vec<LogEntry>,
    /// Files in use. Windows moves them into quarantine at the next restart (and removes the
    /// folders they leave empty), so they can be restored after that restart.
    pub pending_reboot: Vec<String>,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct BatchInfo {
    pub id: String,
    pub label: String,
    pub created: u64,
    pub items: usize,
    pub size_kb: u64,
    /// Which store holds it; `legacy` is a portable copy's record from 0.2 or earlier (see `legacy`).
    pub store: Store,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Store {
    User,
    Machine,
    Legacy,
}

impl Store {
    /// Batch ids say where they are kept: `u…` the user's store, `l…` a legacy record, digits the machine store
    /// (as every batch of 0.2 and earlier was).
    pub fn of(id: &str) -> Option<Store> {
        let (store, rest) = match id.as_bytes().first()? {
            b'u' => (Store::User, &id[1..]),
            b'l' => (Store::Legacy, &id[1..]),
            _ => (Store::Machine, id),
        };
        let plain = !rest.is_empty() && rest.len() <= 40 && rest.bytes().all(|b| b.is_ascii_digit() || b == b'-');
        plain.then_some(store)
    }

    /// Whether working on it needs administrator rights.
    pub fn needs_admin(self) -> bool {
        self != Store::User
    }
}

/// Which store a removal of `target` is recorded in: the user's own folders and `HKEY_CURRENT_USER` are the
/// user's to change; everything else needs an administrator.
pub fn scope_of(target: &Target, roots: &Roots) -> Scope {
    let in_profile = |path: &str| {
        let p = norm(Path::new(path));
        let profile = norm(&roots.profile);
        matches!((p, profile), (Some(p), Some(profile)) if within(&p, &profile))
    };
    match target {
        Target::Dir { path } | Target::File { path } if in_profile(path) => Scope::User,
        Target::RegKey { key } | Target::RegValue { key, .. } if hive_of(key) == Some(Scope::User) => Scope::User,
        _ => Scope::Machine,
    }
}

fn hive_of(key: &str) -> Option<Scope> {
    match key.split_once('\\')?.0.to_ascii_uppercase().as_str() {
        "HKCU" | "HKEY_CURRENT_USER" => Some(Scope::User),
        "HKLM" | "HKEY_LOCAL_MACHINE" => Some(Scope::Machine),
        _ => None,
    }
}

pub(crate) fn system32(exe: &str) -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into())).join("System32").join(exe)
}

fn run(exe: &str, args: &[&str]) -> io::Result<()> {
    let out = Command::new(system32(exe)).args(args).creation_flags(CREATE_NO_WINDOW).output()?;
    if out.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{exe} failed: {}", String::from_utf8_lossy(&out.stderr).trim())))
    }
}

fn run_output(exe: &str, args: &[&str]) -> io::Result<Vec<u8>> {
    let out = Command::new(system32(exe)).args(args).creation_flags(CREATE_NO_WINDOW).output()?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(io::Error::other(format!("{exe} failed: {}", String::from_utf8_lossy(&out.stderr).trim())))
    }
}

/// The records of one store. Reading the machine store needs no administrator; writing does.
fn batches_dir(store: Store) -> io::Result<PathBuf> {
    match store {
        Store::User => Ok(paths::user_store()?.join("quarantine")),
        Store::Machine => Ok(paths::machine_store(false)?.join("quarantine")),
        Store::Legacy => paths::legacy_portable_store().map(|d| d.join("quarantine")).ok_or_else(|| io::Error::other("no earlier records here")),
    }
}

/// Where removed files of the volume `drive` (`C:`) wait. On the same volume as the
/// originals, so quarantining is a rename: instant, and no second copy on disk.
fn payload_base(drive: &str) -> io::Result<PathBuf> {
    #[cfg(test)]
    if let Some(base) = paths::TEST_STORE.with(|b| b.borrow().clone()) {
        fs::create_dir_all(base.join("payload"))?;
        return Ok(base.join("payload"));
    }
    let base = PathBuf::from(format!(r"{drive}\{QUARANTINE}"));
    fs::create_dir_all(&base)?;
    // Drive roots let ordinary users write. Only the folder itself is locked: the files that
    // wait inside are the user's and keep their own owner and permissions for the way back.
    paths::lock_down(&base, false)?;
    Ok(base)
}

/// Where the user's own removed files wait: in their local profile, which is where those files come
/// from, so the move stays on one volume. Nothing there needs an administrator to put back.
fn user_payload_base() -> io::Result<PathBuf> {
    #[cfg(test)]
    if let Some(base) = paths::TEST_STORE.with(|b| b.borrow().clone()) {
        fs::create_dir_all(base.join("user-payload"))?;
        return Ok(base.join("user-payload"));
    }
    let local = elevation::acting_for()
        .map(|u| u.local.clone())
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from))
        .ok_or_else(|| io::Error::other("LOCALAPPDATA is not set"))?;
    let base = local.join("Rid Uninstaller").join("payload");
    fs::create_dir_all(&base)?;
    Ok(base)
}

/// Whether `stored` is the folder batch `id` keeps its files in, or lies inside it. Anything else a manifest
/// names is refused, another batch's folder included.
fn payload_allowed(store: Store, id: &str, stored: &Path) -> bool {
    let Some(p) = norm(stored) else { return false };
    let batch = stored_name(id).to_lowercase();
    let base = match store {
        Store::User => user_payload_base().ok().and_then(|b| norm(&b)),
        Store::Machine | Store::Legacy => {
            #[cfg(test)]
            if let Some(base) = paths::TEST_STORE.with(|b| b.borrow().clone()) {
                return norm(&base.join("payload").join(&batch)).is_some_and(|b| within(&p, &b));
            }
            return machine_payload(&p, &batch);
        }
    };
    base.is_some_and(|b| within(&p, &format!(r"{b}\{batch}")))
}

/// `X:\RidQuarantine\<batch>` on any drive, or something inside it. `p` is in `norm` form.
fn machine_payload(p: &str, batch: &str) -> bool {
    let parts: Vec<&str> = p.split('\\').collect();
    parts.len() >= 3 && parts[1] == QUARANTINE.to_lowercase() && parts[2] == batch
}

fn reg_type(id: u32) -> winreg::enums::RegType {
    use winreg::enums::RegType::*;
    match id {
        2 => REG_EXPAND_SZ,
        3 => REG_BINARY,
        4 => REG_DWORD,
        7 => REG_MULTI_SZ,
        11 => REG_QWORD,
        _ => REG_SZ,
    }
}

/// The hive root and the path below it. `HKCU` is the hive of the user this process works for, which
/// in an elevated helper working for someone else is `HKEY_USERS\<their SID>`.
fn split_key(key: &str) -> io::Result<(RegKey, String)> {
    let (hive, path) = key.split_once('\\').ok_or_else(|| io::Error::other("not a registry key"))?;
    match hive.to_ascii_uppercase().as_str() {
        "HKLM" | "HKEY_LOCAL_MACHINE" => Ok((RegKey::predef(HKEY_LOCAL_MACHINE), path.to_string())),
        "HKCU" | "HKEY_CURRENT_USER" => {
            let (root, prefix) = elevation::current_user_hive();
            Ok((root, format!("{prefix}{path}")))
        }
        _ => Err(io::Error::other("not a registry key under HKLM or HKCU")),
    }
}

/// `reg.exe` wants the short hive name; `HKCU` of a user worked for from another account is under `HKU`.
fn reg_exe_name(key: &str) -> String {
    let Some((hive, rest)) = key.split_once('\\') else { return key.to_string() };
    match hive.to_ascii_uppercase().as_str() {
        "HKEY_LOCAL_MACHINE" | "HKLM" => format!("HKLM\\{rest}"),
        "HKEY_CURRENT_USER" | "HKCU" => match elevation::acting_for() {
            Some(user) => format!("HKU\\{}\\{rest}", user.sid),
            None => format!("HKCU\\{rest}"),
        },
        _ => key.to_string(),
    }
}

/// Reads a `reg export` file and checks that every section is under `allowed` (`HKEY_CURRENT_USER` for the
/// user's store). Returns the text, with `HKEY_CURRENT_USER` pointed at the hive of the user worked for.
fn checked_reg_file(file: &Path, allowed: &[&str]) -> io::Result<String> {
    let bytes = fs::read(file)?;
    // `reg export` writes UTF-16 with a byte order mark.
    let text = match bytes.strip_prefix(&[0xFF, 0xFE]) {
        Some(utf16) => String::from_utf16_lossy(&utf16.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()),
        None => String::from_utf8_lossy(&bytes).into_owned(),
    };
    for line in text.lines().map(str::trim) {
        if let Some(section) = line.strip_prefix('[') {
            let section = section.strip_prefix('-').unwrap_or(section).to_ascii_uppercase();
            if !allowed.iter().any(|a| section.starts_with(&format!("{a}\\")) || section.trim_end_matches(']') == *a) {
                return Err(io::Error::other("the saved registry data names keys outside its store"));
            }
        }
    }
    Ok(match elevation::acting_for() {
        Some(user) => text.replace("[HKEY_CURRENT_USER\\", &format!("[HKEY_USERS\\{}\\", user.sid)),
        None => text,
    })
}

/// Imports registry data checked by `checked_reg_file`, through a temporary copy in the same store.
fn import_reg(text: &str, dir: &Path) -> io::Result<()> {
    let temp = dir.join(format!("import-{}.reg", std::process::id()));
    let mut bytes = vec![0xFF, 0xFE];
    bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
    fs::write(&temp, bytes)?;
    let result = run("reg.exe", &["import", &temp.to_string_lossy(), "/reg:64"]);
    let _ = fs::remove_file(&temp);
    result
}

fn delete_on_reboot(path: &Path) -> bool {
    // SAFETY: the HSTRING is a valid NUL-terminated string for the duration of the call.
    unsafe { MoveFileExW(&HSTRING::from(path.as_os_str()), PCWSTR::null(), MOVEFILE_DELAY_UNTIL_REBOOT) }.is_ok()
}

/// Moves `from` to `to`. When a folder cannot be moved whole because something inside is in
/// use, everything movable is moved and the rest is queued for deletion at restart.
fn move_tree(from: &Path, to: &Path, pending: &mut Vec<String>) -> io::Result<()> {
    let whole = fs::rename(from, to);
    let is_real_dir = fs::symlink_metadata(from).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink());
    let Err(error) = whole else { return Ok(()) };
    if !is_real_dir {
        // In use: Windows carries out the same move at the next restart, so the file ends
        // up in quarantine like everything else and stays restorable.
        // SAFETY: both HSTRINGs are valid NUL-terminated strings for the duration of the call.
        let queued = unsafe { MoveFileExW(&HSTRING::from(from.as_os_str()), &HSTRING::from(to.as_os_str()), MOVEFILE_DELAY_UNTIL_REBOOT) };
        return if queued.is_ok() {
            pending.push(from.to_string_lossy().into_owned());
            Ok(())
        } else {
            Err(error)
        };
    }
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)?.flatten() {
        move_tree(&entry.path(), &to.join(entry.file_name()), pending)?;
    }
    // Empty now unless files are waiting for the restart; then the folder waits with them.
    if fs::remove_dir(from).is_err() && delete_on_reboot(from) {
        pending.push(from.to_string_lossy().into_owned());
    }
    Ok(())
}

/// Removes folders left empty by a removal (an empty vendor folder, an empty Start Menu group).
fn prune_empty_parents(path: &Path, roots: &Roots, others: &[PathBuf]) {
    let mut dir = path.parent();
    while let Some(d) = dir {
        // remove_dir only succeeds on an empty folder; the safety check keeps system folders.
        if safety::check_path(d, roots, others).is_err() || fs::remove_dir(d).is_err() {
            break;
        }
        dir = d.parent();
    }
}

struct Removal<'a> {
    id: String,
    scope: Scope,
    dir: PathBuf,
    roots: &'a Roots,
    others: &'a [PathBuf],
    /// Keys an install recording proved the program created; checked with the wider traced rules.
    traced_keys: &'a [String],
    items: Vec<Stored>,
    pending: Vec<String>,
    /// Per-volume quarantine folders this removal created.
    batch_dirs: Vec<PathBuf>,
}

impl Removal<'_> {
    fn path(&mut self, raw: &str) -> io::Result<String> {
        // Checked before resolving: resolving would quietly complete a relative path from the current folder.
        norm(Path::new(raw)).ok_or_else(|| io::Error::other(safety::Denied::Malformed))?;
        let path = safety::resolve(Path::new(raw));
        safety::check_path(&path, self.roots, self.others).map_err(io::Error::other)?;
        if fs::symlink_metadata(&path).is_err() {
            return Ok("already gone".into());
        }
        let text = path.to_string_lossy().into_owned();
        // Same volume as the original, so the move is a rename and needs no extra space. The user's own
        // files wait in their own profile, where putting them back needs no administrator.
        let in_profile = norm(&path).zip(norm(&self.roots.profile)).is_some_and(|(p, profile)| within(&p, &profile));
        let base = if self.scope == Scope::User && in_profile { user_payload_base()? } else { payload_base(&text[..2])? };
        let batch = base.join(&self.id);
        if !self.batch_dirs.contains(&batch) {
            // Must be new: a folder someone else put there first could be theirs to write to.
            fs::create_dir(&batch)?;
            self.batch_dirs.push(batch.clone());
        }
        let stored = batch
            .join(self.items.len().to_string())
            .join(path.file_name().unwrap_or_default());
        fs::create_dir_all(stored.parent().unwrap_or(Path::new("")))?;
        move_tree(&path, &stored, &mut self.pending)?;
        self.items.push(Stored::Path { original: text, stored: stored.to_string_lossy().into_owned() });
        prune_empty_parents(&path, self.roots, self.others);
        Ok("moved to quarantine".into())
    }

    fn export(&self, key: &str) -> io::Result<String> {
        let file = format!("{}.reg", self.items.len());
        let dest = self.dir.join(&file);
        run("reg.exe", &["export", &reg_exe_name(key), &dest.to_string_lossy(), "/y", "/reg:64"])?;
        Ok(file)
    }

    fn reg_key(&mut self, key: &str) -> io::Result<String> {
        if self.traced_keys.iter().any(|t| t.eq_ignore_ascii_case(key)) {
            safety::check_key_traced(key).map_err(io::Error::other)?;
        } else {
            safety::check_key(key).or_else(|denied| usage::check_key(key).map_err(|_| denied)).map_err(io::Error::other)?;
        }
        let (root, path) = split_key(key)?;
        if root.open_subkey_with_flags(&path, KEY_READ | KEY_WOW64_64KEY).is_err() {
            return Ok("already gone".into());
        }
        let file = self.export(key)?;
        let (parent, name) = path.rsplit_once('\\').ok_or_else(|| io::Error::other("key has no parent"))?;
        root.open_subkey_with_flags(parent, KEY_ALL_ACCESS | KEY_WOW64_64KEY)?.delete_subkey_all(name)?;
        self.items.push(Stored::RegKey { key: key.into(), file });
        Ok("exported and deleted".into())
    }

    fn reg_value(&mut self, key: &str, name: &str) -> io::Result<String> {
        safety::check_value(key).or_else(|denied| usage::check_value(key, name).map_err(|_| denied)).map_err(io::Error::other)?;
        let (root, path) = split_key(key)?;
        let k = root.open_subkey_with_flags(&path, KEY_ALL_ACCESS | KEY_WOW64_64KEY)?;
        let Ok(value) = k.get_raw_value(name) else { return Ok("already gone".into()) };
        k.delete_value(name)?;
        self.items.push(Stored::RegValue {
            key: key.into(),
            name: name.into(),
            vtype: value.vtype.clone() as u32,
            data: value.bytes.to_vec(),
        });
        Ok("saved and deleted".into())
    }

    fn service(&mut self, name: &str) -> io::Result<String> {
        if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || " ._-".contains(c)) {
            return Err(io::Error::other("not a service name"));
        }
        let key = format!(r"HKLM\SYSTEM\CurrentControlSet\Services\{name}");
        let (root, path) = split_key(&key)?;
        let Ok(k) = root.open_subkey_with_flags(&path, KEY_READ | KEY_WOW64_64KEY) else {
            return Ok("already gone".into());
        };
        // Services hosted by Windows itself (svchost, drivers in System32) are never a program's leftovers.
        let image: String = k.get_value("ImagePath").unwrap_or_default();
        let image = image.trim().trim_start_matches('"').trim_start_matches(r"\??\").to_lowercase();
        let windows = norm(&self.roots.windows).unwrap_or_default();
        if !image.as_bytes().get(1).is_some_and(|b| *b == b':') || within(&image, &windows) {
            return Err(io::Error::other(safety::Denied::Protected));
        }
        let file = self.export(&key)?;
        let _ = run("sc.exe", &["stop", name]); // not running is fine
        run("sc.exe", &["delete", name])?;
        self.items.push(Stored::Service { name: name.into(), file });
        Ok("stopped and deleted".into())
    }

    /// Backs up the task's XML and unregisters it. The XML lives under the Windows Tasks folder,
    /// which only an elevated process can read; `schtasks` is the fallback.
    fn task(&mut self, path: &str) -> io::Result<String> {
        safety::check_task(path).map_err(io::Error::other)?;
        let relative = path.trim_start_matches('\\');
        let xml = self.roots.windows.join("System32").join("Tasks").join(relative);
        let file = format!("{}.xml", self.items.len());
        let dest = self.dir.join(&file);
        let bytes = fs::read(&xml).or_else(|_| run_output("schtasks.exe", &["/Query", "/TN", relative, "/XML"]))?;
        fs::write(&dest, bytes)?;
        if let Err(e) = tasks::delete(path) {
            let _ = fs::remove_file(&dest);
            return Err(e);
        }
        self.items.push(Stored::Task { path: path.into(), file });
        Ok("exported and deleted".into())
    }
}

/// Removes `targets`, each re-checked against the safety rules. `other_programs` are the
/// folders of every installed program that is not being removed. `traced_keys` are registry
/// keys that an install recording of the program being removed shows it created.
///
/// Recorded in the machine store, which needs administrator rights; see `remove_in` for the user's own.
pub fn remove(label: &str, targets: &[Target], roots: &Roots, other_programs: &[PathBuf], traced_keys: &[String]) -> io::Result<Report> {
    remove_in(Scope::Machine, label, targets, roots, other_programs, traced_keys)
}

/// `remove`, recorded in the store of `scope`. A user-scope removal refuses targets outside the user's
/// own folders and `HKEY_CURRENT_USER`: those are an administrator's to change and record.
pub fn remove_in(scope: Scope, label: &str, targets: &[Target], roots: &Roots, other_programs: &[PathBuf], traced_keys: &[String]) -> io::Result<Report> {
    let created = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let id = match scope {
        Scope::User => format!("u{created}-{}", std::process::id()),
        Scope::Machine => format!("{created}-{}", std::process::id()),
    };
    let store = if scope == Scope::User { Store::User } else { Store::Machine };
    if scope == Scope::Machine {
        // Creates and locks the store before anything is written into it.
        paths::machine_store(true)?;
    }
    let dir = batches_dir(store)?.join(&id);
    fs::create_dir_all(&dir)?;
    let mut removal = Removal {
        id: id.clone(),
        scope,
        dir: dir.clone(),
        roots,
        others: other_programs,
        traced_keys,
        items: Vec::new(),
        pending: Vec::new(),
        batch_dirs: Vec::new(),
    };

    let mut log = Vec::new();
    for target in targets {
        let result = if scope == Scope::User && scope_of(target, roots) != Scope::User {
            Err(io::Error::other("needs administrator rights"))
        } else {
            match target {
                Target::Dir { path } | Target::File { path } => removal.path(path),
                Target::RegKey { key } => removal.reg_key(key),
                Target::RegValue { key, name } => removal.reg_value(key, name),
                Target::Service { name } => removal.service(name),
                Target::Task { path } => removal.task(path),
            }
        };
        let (ok, message) = match result {
            Ok(m) => (true, m),
            Err(e) => (false, e.to_string()),
        };
        log.push(LogEntry { target: target.clone(), ok, message });
        // The manifest is rewritten after every item so a crash mid-way still leaves an undo record.
        let manifest = Manifest { label: label.into(), created, items: removal.items.clone() };
        fs::write(dir.join("manifest.json"), serde_json::to_vec_pretty(&manifest)?)?;
    }

    let batch = if removal.items.is_empty() {
        let _ = fs::remove_dir_all(&dir);
        None
    } else {
        Some(id)
    };
    Ok(Report { batch, log, pending_reboot: removal.pending })
}

/// Splits `targets` by the store their removal belongs in, keeping their order within each.
pub fn split_by_scope(targets: &[Target], roots: &Roots) -> (Vec<Target>, Vec<Target>) {
    targets.iter().cloned().partition(|t| scope_of(t, roots) == Scope::User)
}

/// One report for removals recorded in two stores: the logs in the order of `targets`.
pub fn merge_reports(targets: &[Target], user: Option<Report>, machine: Option<Report>) -> (Report, Vec<String>) {
    let mut batches = Vec::new();
    let mut entries = Vec::new();
    let mut pending = Vec::new();
    for report in [user, machine].into_iter().flatten() {
        batches.extend(report.batch);
        entries.extend(report.log);
        pending.extend(report.pending_reboot);
    }
    let mut log = Vec::with_capacity(entries.len());
    for target in targets {
        if let Some(at) = entries.iter().position(|e| &e.target == target) {
            log.push(entries.remove(at));
        }
    }
    log.extend(entries);
    (Report { batch: batches.first().cloned(), log, pending_reboot: pending }, batches)
}

fn read_manifest(id: &str) -> io::Result<(Store, Manifest)> {
    let store = Store::of(id).ok_or_else(|| io::Error::other("invalid batch id"))?;
    let manifest: Manifest = serde_json::from_slice(&fs::read(batches_dir(store)?.join(stored_name(id)).join("manifest.json"))?)?;
    Ok((store, manifest))
}

/// The folder name of a batch in its store: legacy records are listed with an `l` before their own id.
fn stored_name(id: &str) -> &str {
    if Store::of(id) == Some(Store::Legacy) { &id[1..] } else { id }
}

/// Quarantine folders (one per volume) that hold this batch's files.
fn payload_dirs(manifest: &Manifest) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = manifest
        .items
        .iter()
        .filter_map(|i| match i {
            // stored = <base>\<batch id>\<item number>\<name>
            Stored::Path { stored, .. } => Some(Path::new(stored).parent()?.parent()?.to_path_buf()),
            _ => None,
        })
        .collect();
    dirs.sort();
    dirs.dedup();
    dirs
}

fn list_store(store: Store) -> Vec<BatchInfo> {
    batches_dir(store)
        .and_then(fs::read_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let id = if store == Store::Legacy { format!("l{name}") } else { name };
            if Store::of(&id) != Some(store) {
                return None;
            }
            let (_, m) = read_manifest(&id).ok()?;
            let size_kb = payload_dirs(&m).iter().filter(|d| payload_allowed(store, &id, d)).map(|d| paths::dir_size_kb(d)).sum();
            Some(BatchInfo { id, label: m.label, created: m.created, items: m.items.len(), size_kb, store })
        })
        .collect()
}

/// Every batch this user can see: their own, the machine's (readable without an administrator) and a
/// portable copy's records from 0.2 or earlier.
pub fn list() -> Vec<BatchInfo> {
    let mut out: Vec<BatchInfo> = [Store::User, Store::Machine, Store::Legacy].into_iter().flat_map(list_store).collect();
    out.sort_by_key(|b| std::cmp::Reverse(b.created));
    out
}

/// Puts a batch back. Existing files and folders are never overwritten; items that could
/// not be restored stay in quarantine and are named in the returned messages.
///
/// A store only gives back what belongs in it: the user's store only files of the user's profile and
/// `HKEY_CURRENT_USER`, every store only files from its own quarantine folders. A legacy record, which
/// anyone could have edited, gives back files only, and only from Rid's quarantine folders.
pub fn restore(id: &str) -> io::Result<Vec<String>> {
    let (store, manifest) = read_manifest(id)?;
    let dir = batches_dir(store)?.join(stored_name(id));
    #[cfg(test)]
    let roots = tests::ROOTS.with(|r| r.borrow().clone()).unwrap_or_else(Roots::for_acting_user);
    #[cfg(not(test))]
    let roots = Roots::for_acting_user();
    let mut problems = Vec::new();
    let mut remaining = Vec::new();
    for item in &manifest.items {
        let result = match item {
            Stored::Path { original, stored } => {
                if !payload_allowed(store, id, Path::new(stored)) {
                    Err(io::Error::other("the record names a file outside the quarantine"))
                } else if store == Store::User && scope_of(&Target::File { path: original.clone() }, &roots) != Scope::User {
                    Err(io::Error::other("the record names a place outside your profile"))
                } else if norm(Path::new(original)).is_none() {
                    Err(io::Error::other(safety::Denied::Malformed))
                } else if fs::symlink_metadata(original).is_ok() {
                    Err(io::Error::other("something already exists at the original location"))
                } else {
                    fs::create_dir_all(Path::new(original).parent().unwrap_or(Path::new("")))
                        .and_then(|()| fs::rename(stored, original))
                }
            }
            _ if store == Store::Legacy => Err(io::Error::other(
                "saved by an earlier version in a folder others could change; restore this item by hand if you trust it",
            )),
            Stored::RegKey { file, .. } | Stored::Service { file, .. } => {
                let allowed: &[&str] = if store == Store::User { &["HKEY_CURRENT_USER"] } else { &["HKEY_LOCAL_MACHINE", "HKEY_CURRENT_USER"] };
                plain_file(file).and_then(|()| checked_reg_file(&dir.join(file), allowed)).and_then(|text| import_reg(&text, &dir))
            }
            Stored::Task { path, file } if store == Store::Machine => plain_file(file).and_then(|()| {
                safety::check_task(path).map_err(io::Error::other)?;
                run("schtasks.exe", &["/Create", "/TN", path.trim_start_matches('\\'), "/XML", &dir.join(file).to_string_lossy(), "/F"])
            }),
            Stored::Task { .. } => Err(io::Error::other("scheduled tasks are restored with administrator rights")),
            Stored::RegValue { key, name, vtype, data } => {
                if store == Store::User && hive_of(key) != Some(Scope::User) {
                    Err(io::Error::other("the record names a key outside your registry"))
                } else {
                    split_key(key).and_then(|(root, path)| {
                        let (k, _) = root.create_subkey_with_flags(&path, KEY_ALL_ACCESS | KEY_WOW64_64KEY)?;
                        k.set_raw_value(name, &RegValue { vtype: reg_type(*vtype), bytes: data.as_slice().into() })
                    })
                }
            }
        };
        if let Err(e) = result {
            let what = match item {
                Stored::Path { original, .. } => original.clone(),
                Stored::RegKey { key, .. } => key.clone(),
                Stored::RegValue { key, name, .. } => format!("{key} -> {name}"),
                Stored::Service { name, .. } => format!("service {name}"),
                Stored::Task { path, .. } => format!("task {path}"),
            };
            problems.push(format!("{what}: {e}"));
            remaining.push(item.clone());
        }
    }
    if remaining.is_empty() {
        purge(id)?;
    } else {
        let left = Manifest { items: remaining, ..manifest };
        fs::write(dir.join("manifest.json"), serde_json::to_vec_pretty(&left)?)?;
    }
    Ok(problems)
}

/// A file name of the batch's own folder, as `export` writes them: nothing that could lead elsewhere.
fn plain_file(name: &str) -> io::Result<()> {
    let plain = !name.is_empty() && name.len() < 40 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.') && !name.contains("..");
    if plain { Ok(()) } else { Err(io::Error::other("invalid file name in the record")) }
}

/// Deletes everything under `path` that lets itself be deleted and returns what is left,
/// children before the folders that hold them. A file some program has loaded is the usual reason.
fn delete_what_can_go(path: &Path, left: &mut Vec<PathBuf>) {
    let is_dir = fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink());
    if is_dir {
        for entry in fs::read_dir(path).into_iter().flatten().flatten() {
            delete_what_can_go(&entry.path(), left);
        }
    }
    let gone = if is_dir { fs::remove_dir(path) } else { fs::remove_file(path).or_else(|_| fs::remove_dir(path)) };
    if gone.is_err_and(|e| e.kind() != io::ErrorKind::NotFound) {
        left.push(path.to_path_buf());
    }
}

/// Deletes a batch for good. Files a running program still has loaded cannot be deleted now;
/// Windows deletes those at the next restart, and they are returned. Only files inside the store's own
/// quarantine folders are deleted, whatever the record says.
pub fn purge(id: &str) -> io::Result<Vec<String>> {
    let (store, manifest) = read_manifest(id)?;
    let mut left = Vec::new();
    let payloads: Vec<PathBuf> = payload_dirs(&manifest).into_iter().filter(|d| payload_allowed(store, id, d)).collect();
    for payload in &payloads {
        delete_what_can_go(payload, &mut left);
        // The per-volume quarantine folder itself goes once its last batch is gone.
        let _ = payload.parent().map(fs::remove_dir);
    }
    // The batch's record is only dropped once everything is gone or will be: otherwise
    // nothing would remember the files that stayed.
    if let Some(stuck) = left.iter().find(|path| !delete_on_reboot(path)) {
        return Err(io::Error::other(format!("in use and could not be scheduled for deletion: {}", stuck.display())));
    }
    // Asked for after the batch folders, so the per-volume folder goes too if this was its last
    // batch; Windows leaves a folder that is not empty by then.
    for quarantine in left.iter().filter_map(|p| payloads.iter().find(|d| *d == p)?.parent().map(Path::to_path_buf)) {
        delete_on_reboot(&quarantine);
    }
    fs::remove_dir_all(batches_dir(store)?.join(stored_name(id)))?;
    Ok(left.iter().filter(|p| !p.is_dir()).map(|p| p.to_string_lossy().into_owned()).collect())
}

/// For a removal the user asked to make permanent: empties its batch straight away. Removal always goes
/// through quarantine, which is where the safety checks and the handling of files in use live. Not when
/// files wait for a restart: they arrive in quarantine after it, and without their batch nothing would
/// clear them. Files still loaded by a running program go at the next restart and are listed as such.
pub fn make_permanent(report: &mut Report) {
    if !report.pending_reboot.is_empty() {
        return;
    }
    if let Some(batch) = report.batch.take() {
        match purge(&batch) {
            Ok(at_restart) => report.pending_reboot = at_restart,
            Err(_) => report.batch = Some(batch),
        }
    }
}

/// Drops batches older than `days` from the stores this process may change: the user's own, and the
/// machine's when elevated. Legacy records are never dropped unasked. Returns how many were removed.
pub fn purge_older_than(days: u64) -> usize {
    let cutoff = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0).saturating_sub(days * 86_400);
    let admin = elevation::is_elevated();
    list()
        .iter()
        .filter(|b| b.created < cutoff && (b.store == Store::User || (admin && b.store == Store::Machine)) && purge(&b.id).is_ok())
        .count()
}

/// Machine batches older than `days`: what an elevated helper should drop, when one runs anyway.
pub fn expired_machine_batches(days: u64) -> Vec<String> {
    let cutoff = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0).saturating_sub(days * 86_400);
    list_store(Store::Machine).into_iter().filter(|b| b.created < cutoff).map(|b| b.id).collect()
}

#[cfg(test)]
mod tests;
