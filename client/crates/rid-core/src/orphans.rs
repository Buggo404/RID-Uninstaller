//! Global leftover scan: finds remnants of programs that are no longer installed.
//!
//! Unlike the per-program scan in scan, there is no single program to anchor on. The scan
//! therefore builds an inventory of what is alive (installed programs, Store packages, running
//! processes, existing shortcuts, startup entries, scheduled tasks, services and Windows'
//! execution history), and only offers what nothing alive claims. Evidence is deliberately
//! conservative: only broken references are preselected; folders, registry keys, Store data,
//! Steam folders, installer cache and developer tool caches are review-only. Every item still
//! goes through the same safety checks and quarantine when removed.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::core::PCWSTR;
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY};

use crate::inventory::{App, date_from_unix};
use crate::safety::{self, Roots, norm, within};
use crate::scan::{self, Target};
use crate::{cmdline, links, msi, names, procs, sources, startup, tasks};

const RECENT_SECS: u64 = 30 * 86_400;
const STALE_SECS: u64 = 90 * 86_400;
const VERY_STALE_SECS: u64 = 180 * 86_400;
const MAX_ROOT_CHILDREN: usize = 4000;
const MAX_VENDOR_CHILDREN: usize = 400;
const MAX_FILES_PER_FOLDER: u64 = 200_000;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

const DOCUMENTS: [&str; 13] =
    ["doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "psd", "dwg", "kdbx", "pst"];
const EXECUTABLES: [&str; 12] = ["exe", "dll", "com", "bat", "cmd", "msi", "sys", "scr", "ps1", "ocx", "cpl", "drv"];

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Shortcut,
    Startup,
    Task,
    Service,
    UninstallEntry,
    Folder,
    Registry,
    StoreData,
    Steam,
    MsiCache,
    DevCache,
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    BrokenShortcut,
    StartupTargetMissing,
    TaskTargetMissing,
    ServiceBinaryMissing,
    UninstallEntryBroken,
    FolderEmpty,
    FolderNoOwner,
    FolderPreviousProgram,
    RegistryNoOwner,
    StoreDataUnregistered,
    SteamFolderUnowned,
    MsiCacheOrphan,
    DevCache,
}

#[derive(Serialize, Clone, Debug)]
pub struct Orphan {
    /// Stable within a scan; used by the window to remember which rows are ticked.
    pub id: String,
    pub target: Target,
    pub label: String,
    pub category: Category,
    pub reason: Reason,
    /// Selected by default: only structurally broken references qualify.
    pub certain: bool,
    /// 0..=100 confidence that nothing installed or alive owns the item.
    pub score: u8,
    pub size_kb: u64,
    pub documents: u32,
    /// Newest change under a folder/file, as YYYY-MM-DD.
    pub last_modified: Option<String>,
    /// Missing executable or related identifier the evidence refers to.
    pub related: Option<String>,
    /// The folder contains executables/libraries; a review hint, never a reason to preselect.
    pub contains_executable: bool,
}

#[derive(Serialize, Debug, Default)]
pub struct Report {
    pub items: Vec<Orphan>,
    pub warnings: Vec<String>,
    pub scanned_roots: usize,
    pub duration_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FolderKind {
    General,
    StoreData,
    Steam,
    MsiCache,
    DevCache,
}

struct FolderCandidate {
    path: PathBuf,
    label: String,
    kind: FolderKind,
}

struct Structural {
    target: Target,
    label: String,
    category: Category,
    reason: Reason,
    related: Option<String>,
    score: u8,
}

#[derive(Default)]
struct FolderStats {
    bytes: u64,
    documents: u32,
    newest: Option<u64>,
    contains_executable: bool,
    entries: u64,
    files: u64,
    readable: bool,
}

#[derive(Clone, Debug)]
struct MissingExe {
    stem: String,
    path: String,
}

#[derive(Default)]
struct Index {
    product_names: HashSet<String>,
    product_tokens: HashSet<String>,
    publisher_names: HashSet<String>,
    publisher_tokens: HashSet<String>,
    /// Whole names of installed and running programs, with and without their version.
    program_names: HashSet<String>,
    /// Existing folders that belong to something alive; nothing at or below these is offered.
    owned: Vec<String>,
    msi_products: HashSet<String>,
    registered_families: HashSet<String>,
}

impl Index {
    fn new(apps: &[App]) -> Index {
        let mut index = Index::default();
        for app in apps {
            index.add_product(&app.name);
            index.add_publisher(&app.publisher);
            if let Some(p) = norm(Path::new(&app.install_location))
                && Path::new(&app.install_location).is_dir()
            {
                index.push_owned(p);
                if let Some(leaf) = Path::new(&app.install_location).file_name().and_then(|n| n.to_str()) {
                    index.add_product(leaf);
                }
            }
            if let Some(exe) = cmdline::exe_of(&app.uninstall_string) {
                index.add_exe_path(Path::new(exe));
            }
            if let Some(icon) = icon_path(&app.icon) {
                index.add_file_location(&icon);
            }
            if let Some(full) = app.id.strip_prefix("APPX:") {
                if let Some(family) = package_family(full) {
                    index.registered_families.insert(family.to_ascii_lowercase());
                    if let Some(name) = family.split('_').next() {
                        index.add_product(name);
                        if let Some(product) = name.rsplit('.').next() {
                            index.add_product(product);
                        }
                    }
                }
                index.add_product(full.split('_').next().unwrap_or(full));
            }
            if app.is_msi
                && let Some(code) = app.id.rsplit(':').next()
            {
                index.msi_products.insert(code.to_ascii_lowercase());
            }
        }
        // The package repository also lists frameworks and packages the public inventory filters out.
        if let Ok(root) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(
            r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages",
            KEY_READ | KEY_WOW64_64KEY,
        ) {
            for full in root.enum_keys().flatten().take(4000) {
                if let Some(family) = package_family(&full) {
                    index.registered_families.insert(family.to_ascii_lowercase());
                }
            }
        }
        index
    }

    fn push_owned(&mut self, p: String) {
        if !self.owned.contains(&p) {
            self.owned.push(p);
        }
    }

    fn add_owned(&mut self, path: &Path) {
        if let Some(p) = norm(path) {
            self.push_owned(p);
        }
    }

    /// Claims the existing folder of a live executable, and its name so an unrelated folder with
    /// the same name (for example its data folder) is not mistaken for an orphan.
    fn add_exe_path(&mut self, path: &Path) {
        if !path.is_absolute() {
            return;
        }
        if let Some(parent) = path.parent()
            && parent.is_dir()
        {
            self.add_owned(parent);
        }
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            self.add_product(stem);
        }
        if let Some(leaf) = path.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()) {
            self.add_product(leaf);
        }
    }

    fn add_file_location(&mut self, path: &Path) {
        if path.is_file() {
            self.add_exe_path(path);
        } else if let Some(parent) = path.parent()
            && parent.is_dir()
        {
            self.add_owned(parent);
        }
    }

    fn add_product(&mut self, text: &str) {
        let compact = names::key(text);
        let tokens = words(text);
        if compact.is_empty() || tokens.is_empty() {
            return;
        }
        self.program_names.extend(names::name_keys(text));
        self.program_names.insert(compact.clone());
        self.product_names.insert(compact);
        self.product_tokens.extend(tokens);
    }

    fn add_publisher(&mut self, text: &str) {
        let compact = names::key(text);
        let tokens = words(text);
        if compact.is_empty() || tokens.is_empty() {
            return;
        }
        self.publisher_names.insert(compact);
        self.publisher_tokens.extend(tokens);
    }

    fn is_owned(&self, p: &str) -> bool {
        self.owned.iter().any(|o| within(p, o))
    }

    fn contains_owned(&self, p: &str) -> bool {
        self.owned.iter().any(|o| within(o, p))
    }

    fn path_inside_owned(&self, path: &Path) -> bool {
        norm(path).is_some_and(|p| self.owned.iter().any(|o| within(&p, o)))
    }

    fn claims_product(&self, name: &str) -> bool {
        claim_matches(name, &self.product_names, &self.product_tokens)
    }

    fn claims_publisher(&self, name: &str) -> bool {
        claim_matches(name, &self.publisher_names, &self.publisher_tokens)
    }

    /// Is a folder called `name` one program's own, rather than a company's that holds several?
    fn is_program_folder(&self, name: &str) -> bool {
        self.program_names.contains(&names::key(name))
    }

    fn claims(&self, name: &str) -> bool {
        self.claims_product(name) || self.claims_publisher(name)
    }
}

fn claim_matches(name: &str, names: &HashSet<String>, tokens: &HashSet<String>) -> bool {
    let compact = names::key(name);
    if !compact.is_empty() && names.contains(&compact) {
        return true;
    }
    let candidate = words(name);
    !candidate.is_empty() && candidate.iter().any(|t| tokens.contains(t))
}

fn icon_path(raw: &str) -> Option<PathBuf> {
    let s = raw.trim().trim_matches('"');
    let s = if let Some((head, tail)) = s.rsplit_once(',')
        && !head.is_empty()
        && tail.trim().chars().all(|c| c.is_ascii_digit() || c == '-' || c == ' ')
    {
        head.trim().trim_matches('"')
    } else {
        s
    };
    let expanded = startup::expand_env(s);
    let p = Path::new(&expanded);
    p.is_absolute().then(|| p.to_path_buf())
}

fn package_family(full: &str) -> Option<String> {
    let mut parts = full.split('_');
    let first = parts.next()?;
    let last = parts.next_back()?;
    (parts.next().is_some() && !first.is_empty() && !last.is_empty()).then(|| format!("{first}_{last}"))
}

fn clean_exe(raw: &str, roots: &Roots) -> Option<String> {
    let s = raw.trim();
    let s = s.strip_prefix(r"\??\").unwrap_or(s).trim();
    let expanded = startup::expand_env(s);
    let expanded = if expanded.get(..11).is_some_and(|p| p.eq_ignore_ascii_case(r"\SystemRoot")) {
        format!("{}{}", roots.windows.display(), &expanded[11..])
    } else {
        expanded
    };
    let exe = cmdline::exe_of(&expanded)?.trim().trim_matches('"').to_string();
    let exe = exe.strip_prefix(r"\??\").unwrap_or(&exe).to_string();
    if norm(Path::new(&exe)).is_none() {
        return None;
    }
    Some(exe)
}

fn under_windows(path: &Path, roots: &Roots) -> bool {
    norm(path).zip(norm(&roots.windows)).is_some_and(|(p, w)| within(&p, &w))
}

fn fixed_drive_present(path: &Path) -> bool {
    let Some(p) = norm(path) else { return false };
    let bytes = p.as_bytes();
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'\\' {
        return false;
    }
    let root = format!("{}:\\", (bytes[0] as char).to_ascii_uppercase());
    let wide: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: the string is NUL-terminated and stays alive for the call.
    unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) == 3 } // DRIVE_FIXED
}

fn probe_missing(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
}

fn is_reparse(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn modified_secs(meta: &fs::Metadata) -> Option<u64> {
    meta.modified().ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
}

fn target_id(target: &Target) -> String {
    match target {
        Target::Dir { path } => format!("dir|{}", norm(Path::new(path)).unwrap_or_else(|| path.to_ascii_lowercase())),
        Target::File { path } => format!("file|{}", norm(Path::new(path)).unwrap_or_else(|| path.to_ascii_lowercase())),
        Target::RegKey { key } => format!("reg_key|{}", key.to_ascii_lowercase()),
        Target::RegValue { key, name } => format!("reg_value|{}|{}", key.to_ascii_lowercase(), name.to_ascii_lowercase()),
        Target::Service { name } => format!("service|{}", name.to_ascii_lowercase()),
        Target::Task { path } => format!("task|{}", path.to_ascii_lowercase()),
    }
}

fn leaf_label(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn stem_label(path: &Path) -> String {
    path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| leaf_label(path))
}

/// Tokens too generic to identify a product on their own.
const GENERIC_WORDS: &[&str] = &[
    "the", "and", "for", "with", "pro", "plus", "premium", "free", "trial", "demo", "beta", "alpha", "setup",
    "install", "installer", "uninstall", "uninstaller", "update", "updater", "updates", "app", "apps", "application",
    "applications", "program", "programs", "software", "windows", "microsoft", "edition", "portable", "suite", "manager",
    "client", "server", "tool", "tools", "utility", "utilities", "driver", "drivers", "runtime", "redistributable",
    "redistributables", "framework", "sdk", "desktop", "browser", "game", "games", "studio", "studios", "labs", "lab",
    "technology", "technologies", "systems", "system", "digital", "media", "network", "networks", "security", "antivirus",
    "cleaner", "editor", "viewer", "player", "service", "services", "host", "helper", "agent", "launcher", "common",
    "shared", "data", "config", "configs", "cache", "caches", "temp", "tmp", "logs", "log", "user", "users", "default",
    "release", "dev", "debug", "test", "version", "x64", "x86", "win32", "win64", "files", "file", "folder", "folders",
    "inc", "ltd", "llc", "corp", "corporation", "gmbh", "limited", "company", "sa", "ag", "srl", "pbc", "bv", "co",
];

fn token_usable(s: &str) -> bool {
    let n = s.chars().count();
    n >= 3 || (n >= 2 && s.chars().any(|c| !c.is_ascii()))
}

fn words(text: &str) -> HashSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .map(|s| s.to_lowercase())
        .filter(|s| token_usable(s) && !GENERIC_WORDS.contains(&s.as_str()))
        .collect()
}

fn has_distinctive_name(name: &str) -> bool {
    !words(name).is_empty()
}

fn is_opaque_name(name: &str) -> bool {
    let trimmed = name.trim().trim_matches(['{', '}']);
    let lower = trimmed.to_ascii_lowercase();
    let hex: String = lower.chars().filter(|c| *c != '-').collect();
    (hex.len() == 32 && hex.chars().all(|c| c.is_ascii_hexdigit()))
        || (name.len() >= 16 && name.chars().all(|c| c.is_ascii_hexdigit() || c == '-'))
}

const EXCLUDED_FOLDERS: &[&str] = &[
    "common files", "windowsapps", "modifiablewindowsapps", "packages", "package cache", "temp", "tmp", "programs",
    "connecteddevicesplatform", "comms", "publishers", "placeholdertilelogofolder", "d3dscache", "virtualstore",
    "crashdumps", "history", "isolatedstorage", "temporary internet files", "squirreltemp", "elevateddiagnostics",
    "peerdistrepub", "ssh", "usoprivate", "usoshared", "softwaredistribution", "uninstall information",
    "reference assemblies", "msbuild", "dotnet", "windows kits", "windows sidebar", "windows mail", "windows nt",
    "windows photo viewer", "windows media player", "windowspowershell", "powershell", "internet explorer",
    "application data", "downloaded installations", "downloaded program files", "device stage", "devicesync",
    "fontcache", "iconcache", "systemtemp", "winget", "microsoft_corporation", "npm", "npm-cache", "pip", "pnpm",
    "pnpm-cache", "pnpm-state", "pnpm-store", "yarn", "node-gyp", "go-build", "ms-playwright", "composer", "fontconfig",
    "cache", "caches", "logs",
    "log", "crashpad", "crashreports", "sun", "nvidia", "nvidia corporation", "amd", "ati", "intel", "realtek",
    "synaptics", "conexant", "khronos", "vulkanrt", "easyanticheat", "battleye", "eossdk", "epic online services",
    "unity", "unity hub", "nuget", "chocolatey", "package management", "packagemanagement", "rid uninstaller",
    "windows defender", "windows defender advanced threat protection", "windows holographic devices", "desktop",
    "documents", "downloads", "start menu", "templates", "favorites", "pictures", "music", "videos", "onedrive",
    "diagnostics",
];

fn is_excluded_folder(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    l.starts_with("microsoft")
        || l.starts_with("windows")
        || l.starts_with("regid.")
        || l.starts_with('.')
        || EXCLUDED_FOLDERS.contains(&l.as_str())
}

const EXCLUDED_REGISTRY: &[&str] = &[
    "classes", "clients", "policies", "registeredapplications", "wow6432node", "intel", "amd", "ati",
    "nvidia corporation", "realtek", "synaptics", "conexant", "khronos", "odbc", "netscape", "im providers",
    "vb and vba program settings", "system", "description", "partner", "gitforwindows", "javasoft", "python", "cvsm",
    "winrar sfx", "sysinternals", "appdatalow", "installshield", "macrovision", "apple inc.", "rid uninstaller",
    "microsoft_corporation", "easyanticheat", "battleye", "eossdk", "epic online services", "vulkanrt",
    "registered applications", "wine", "windows nt", "windows", "accessibility", "changetracker", "deviceinfo", "uuid",
    "imput", "chromium", "mozillaplugins",
];

fn is_excluded_registry(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    l.starts_with("microsoft")
        || l.starts_with("windows")
        || l.starts_with("regid.")
        || l.starts_with('.')
        || EXCLUDED_REGISTRY.contains(&l.as_str())
}

fn is_document(path: &Path) -> bool {
    path.extension().and_then(|x| x.to_str()).is_some_and(|x| DOCUMENTS.contains(&x.to_ascii_lowercase().as_str()))
}

fn is_executable(path: &Path) -> bool {
    path.extension().and_then(|x| x.to_str()).is_some_and(|x| EXECUTABLES.contains(&x.to_ascii_lowercase().as_str()))
}

fn warn(warnings: &mut Vec<String>, message: String) {
    if warnings.len() < 20 && !warnings.contains(&message) {
        warnings.push(message);
    }
}

fn inspect_folder(path: &Path) -> Option<FolderStats> {
    let root_meta = fs::symlink_metadata(path).ok()?;
    if !root_meta.is_dir() || is_reparse(&root_meta) {
        return None;
    }
    let mut stats = FolderStats { newest: modified_secs(&root_meta), readable: true, ..FolderStats::default() };
    let mut stack = vec![path.to_path_buf()];
    let mut visited = 0u64;
    while let Some(dir) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => {
                if dir == path {
                    return None;
                }
                stats.readable = false;
                continue;
            }
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited > MAX_FILES_PER_FOLDER {
                stats.readable = false;
                stack.clear();
                break;
            }
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_symlink() {
                stats.entries = stats.entries.saturating_add(1);
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if is_reparse(&meta) {
                stats.entries = stats.entries.saturating_add(1);
                continue;
            }
            stats.entries = stats.entries.saturating_add(1);
            if let Some(t) = modified_secs(&meta) {
                stats.newest = Some(stats.newest.map_or(t, |n| n.max(t)));
            }
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                stats.files += 1;
                stats.bytes = stats.bytes.saturating_add(meta.len());
                let p = entry.path();
                if is_document(&p) {
                    stats.documents = stats.documents.saturating_add(1);
                }
                if is_executable(&p) {
                    stats.contains_executable = true;
                }
            }
        }
    }
    Some(stats)
}

/// The reason, score, default selection and related hint for a folder candidate.
fn folder_verdict(
    kind: FolderKind,
    stats: &FolderStats,
    now: u64,
    missing: Option<&str>,
) -> (Reason, u8, bool, Option<String>) {
    let newest = stats.newest;
    let recent = newest.is_none_or(|t| now.saturating_sub(t) < RECENT_SECS);
    let stale = newest.is_some_and(|t| now.saturating_sub(t) >= STALE_SECS);
    let very_stale = newest.is_some_and(|t| now.saturating_sub(t) >= VERY_STALE_SECS);
    let empty = stats.entries == 0;
    match kind {
        FolderKind::StoreData => {
            let score = if empty { 90 } else if recent { 65 } else { 80 };
            (Reason::StoreDataUnregistered, score, false, None)
        }
        FolderKind::Steam => {
            let score = if empty { 90 } else if recent { 65 } else { 80 };
            (Reason::SteamFolderUnowned, score, false, None)
        }
        FolderKind::MsiCache => (Reason::MsiCacheOrphan, 85, false, None),
        // A cache is safe to remove in the sense that its tool rebuilds it, but it is never
        // preselected: the user chooses whether to free the space.
        FolderKind::DevCache => (Reason::DevCache, 90, false, None),
        FolderKind::General if empty => {
            let score = if recent { 70 } else { 95 };
            (Reason::FolderEmpty, score, false, None)
        }
        FolderKind::General => {
            let mut score: i32 = 55;
            if very_stale {
                score += 15;
            } else if stale {
                score += 10;
            } else if recent {
                score -= 20;
            }
            if missing.is_some() {
                score += 15;
            }
            if stats.contains_executable {
                score -= 10;
            }
            let reason = if missing.is_some() { Reason::FolderPreviousProgram } else { Reason::FolderNoOwner };
            (reason, score.clamp(20, 85) as u8, false, missing.map(str::to_string))
        }
    }
}

/// Runs over the folders in parallel; each folder is walked once for size, documents, newest
/// change and whether it still contains executables or libraries.
fn measure_folders(
    candidates: Vec<FolderCandidate>,
    roots: &Roots,
    others: &[PathBuf],
    missing: &[MissingExe],
    now: u64,
) -> Vec<Orphan> {
    let next = AtomicUsize::new(0);
    let out = Mutex::new(Vec::new());
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8).max(2);
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(candidate) = candidates.get(i) else { break };
                if safety::check_path(&candidate.path, roots, others).is_err() {
                    continue;
                }
                let Some(stats) = inspect_folder(&candidate.path) else { continue };
                // shortcut: only installer-cache folders without files are offered, because a bundle names
                // its package folders by its own id rather than the product code (Windows SDK, Visual C++);
                // read the product code from the .msi inside if the full ones are worth offering.
                if candidate.kind == FolderKind::MsiCache && stats.files > 0 {
                    continue;
                }
                let name = leaf_label(&candidate.path);
                let history = match candidate.kind {
                    FolderKind::General => {
                        let key = names::key(&name);
                        missing.iter().find(|m| m.stem == key).map(|m| m.path.as_str())
                    }
                    _ => None,
                };
                let (reason, score, certain, related) = folder_verdict(candidate.kind, &stats, now, history);
                if !stats.readable && stats.entries == 0 {
                    continue;
                }
                let target = Target::Dir { path: candidate.path.to_string_lossy().into_owned() };
                let orphan = Orphan {
                    id: target_id(&target),
                    target,
                    label: candidate.label.clone(),
                    category: match candidate.kind {
                        FolderKind::General => Category::Folder,
                        FolderKind::StoreData => Category::StoreData,
                        FolderKind::Steam => Category::Steam,
                        FolderKind::MsiCache => Category::MsiCache,
                        FolderKind::DevCache => Category::DevCache,
                    },
                    reason,
                    certain: certain && stats.documents == 0,
                    score,
                    size_kb: stats.bytes.div_ceil(1024),
                    documents: stats.documents,
                    last_modified: stats.newest.map(date_from_unix),
                    related,
                    contains_executable: stats.contains_executable,
                };
                out.lock().unwrap_or_else(|e| e.into_inner()).push(orphan);
            });
        }
    });
    out.into_inner().unwrap_or_else(|e| e.into_inner())
}

fn find_shortcuts(dir: &Path, depth: u32, skip_startup: bool, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() && depth > 0 {
            if skip_startup && entry.file_name().eq_ignore_ascii_case("Startup") {
                continue;
            }
            find_shortcuts(&path, depth - 1, skip_startup, out);
        } else if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) {
            out.push(path);
        }
    }
}

fn collect_shortcuts(roots: &Roots, index: &mut Index, raw: &mut Vec<Structural>, _warnings: &mut Vec<String>) {
    let mut links_found = Vec::new();
    for menu in &roots.start_menus {
        find_shortcuts(menu, 3, true, &mut links_found);
    }
    for desktop in &roots.desktops {
        find_shortcuts(desktop, 0, false, &mut links_found);
    }
    links_found.sort();
    links_found.dedup();
    links_found.truncate(5000);
    for lnk in links_found {
        let label = stem_label(&lnk);
        if let Some(code) = links::msi_product(&lnk) {
            // An advertised product has no uninstall entry yet is still registered: its shortcut installs it on demand.
            if !index.msi_products.contains(&code.to_ascii_lowercase()) && product_record_exists(&code) == Ok(false) {
                raw.push(Structural {
                    target: Target::File { path: lnk.to_string_lossy().into_owned() },
                    label,
                    category: Category::Shortcut,
                    reason: Reason::BrokenShortcut,
                    related: Some(code),
                    score: 100,
                });
            }
            continue;
        }
        let Some(target) = links::target(&lnk) else { continue };
        if fs::symlink_metadata(&target).is_ok() {
            if under_windows(&target, roots) {
                continue;
            }
            if target.is_dir() {
                index.add_owned(&target);
                if let Some(leaf) = target.file_name().and_then(|n| n.to_str()) {
                    index.add_product(leaf);
                }
            } else {
                index.add_exe_path(&target);
            }
            continue;
        }
        if !fixed_drive_present(&target) || under_windows(&target, roots) || !probe_missing(&target) {
            continue;
        }
        raw.push(Structural {
            target: Target::File { path: lnk.to_string_lossy().into_owned() },
            label,
            category: Category::Shortcut,
            reason: Reason::BrokenShortcut,
            related: Some(target.to_string_lossy().into_owned()),
            score: 100,
        });
    }
}

fn collect_startup(roots: &Roots, index: &mut Index, raw: &mut Vec<Structural>) {
    const CV: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion";
    const CV32: &str = r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion";
    let keys = [
        ("HKLM", HKEY_LOCAL_MACHINE, CV, "Run"),
        ("HKLM", HKEY_LOCAL_MACHINE, CV32, "Run"),
        ("HKLM", HKEY_LOCAL_MACHINE, CV, "RunOnce"),
        ("HKLM", HKEY_LOCAL_MACHINE, CV32, "RunOnce"),
        ("HKCU", HKEY_CURRENT_USER, CV, "Run"),
        ("HKCU", HKEY_CURRENT_USER, CV, "RunOnce"),
    ];
    for (hive, root, base, list) in keys {
        let path = format!(r"{base}\{list}");
        let Ok(key) = RegKey::predef(root).open_subkey_with_flags(&path, KEY_READ | KEY_WOW64_64KEY) else { continue };
        for (name, value) in key.enum_values().flatten() {
            if name.is_empty() {
                continue;
            }
            let command = value.to_string();
            let Some(exe) = clean_exe(&command, roots) else { continue };
            let exe_path = Path::new(&exe);
            if fs::symlink_metadata(exe_path).is_ok() {
                if !under_windows(exe_path, roots) {
                    index.add_exe_path(exe_path);
                }
                index.add_product(&name);
                continue;
            }
            if !fixed_drive_present(exe_path) || under_windows(exe_path, roots) || !probe_missing(exe_path) {
                continue;
            }
            raw.push(Structural {
                target: Target::RegValue {
                    key: format!(r"{hive}\{base}\{list}"),
                    name: name.clone(),
                },
                label: name.clone(),
                category: Category::Startup,
                reason: Reason::StartupTargetMissing,
                related: Some(exe),
                score: 100,
            });
        }
    }
    let _com = links::Com::init();
    for menu in &roots.start_menus {
        let dir = menu.join("Startup");
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let file = entry.file_name().to_string_lossy().into_owned();
            if file.eq_ignore_ascii_case("desktop.ini") || !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let path = entry.path();
            if !path.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) {
                continue;
            }
            let Some(target) = links::target(&path) else { continue };
            if fs::symlink_metadata(&target).is_ok() {
                if !under_windows(&target, roots) {
                    index.add_exe_path(&target);
                }
                index.add_product(&stem_label(&path));
                continue;
            }
            if !fixed_drive_present(&target) || under_windows(&target, roots) || !probe_missing(&target) {
                continue;
            }
            raw.push(Structural {
                target: Target::File { path: path.to_string_lossy().into_owned() },
                label: stem_label(&path),
                category: Category::Startup,
                reason: Reason::StartupTargetMissing,
                related: Some(target.to_string_lossy().into_owned()),
                score: 100,
            });
        }
    }
}

fn collect_tasks(roots: &Roots, index: &mut Index, raw: &mut Vec<Structural>, warnings: &mut Vec<String>) {
    let list = match tasks::exec_tasks() {
        Ok(list) => list,
        Err(e) => {
            warn(warnings, format!("Scheduled tasks could not be read: {e}"));
            return;
        }
    };
    for task in list {
        let Some(exe) = clean_exe(&task.exe, roots) else { continue };
        let exe_path = Path::new(&exe);
        if fs::symlink_metadata(exe_path).is_ok() {
            if !under_windows(exe_path, roots) {
                index.add_exe_path(exe_path);
            }
            index.add_product(&task.name);
            continue;
        }
        if safety::check_task(&task.path).is_err()
            || !fixed_drive_present(exe_path)
            || under_windows(exe_path, roots)
            || !probe_missing(exe_path)
        {
            continue;
        }
        raw.push(Structural {
            target: Target::Task { path: task.path.clone() },
            label: task.name.clone(),
            category: Category::Task,
            reason: Reason::TaskTargetMissing,
            related: Some(exe),
            score: 100,
        });
    }
}

fn collect_services(roots: &Roots, index: &mut Index, raw: &mut Vec<Structural>, warnings: &mut Vec<String>) {
    const SERVICES: &str = r"SYSTEM\CurrentControlSet\Services";
    let root = match RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(SERVICES, KEY_READ | KEY_WOW64_64KEY) {
        Ok(root) => root,
        Err(e) => {
            warn(warnings, format!("Services could not be read: {e}"));
            return;
        }
    };
    for name in root.enum_keys().flatten().take(5000) {
        let Ok(key) = root.open_subkey_with_flags(&name, KEY_READ | KEY_WOW64_64KEY) else { continue };
        let kind: u32 = key.get_value("Type").unwrap_or(0);
        // Win32 own-process/share-process services only; drivers and kernel components are left alone.
        if kind & 0xF != 0 || kind & 0x30 == 0 {
            continue;
        }
        let image = crate::inventory::reg_text(&key, "ImagePath");
        if image.trim().is_empty() {
            continue;
        }
        let display = crate::inventory::reg_text(&key, "DisplayName");
        let Some(exe) = clean_exe(&image, roots) else { continue };
        let exe_path = Path::new(&exe);
        if fs::symlink_metadata(exe_path).is_ok() {
            if !under_windows(exe_path, roots) {
                index.add_exe_path(exe_path);
            }
            if !display.is_empty() {
                index.add_product(&display);
            }
            index.add_product(&name);
            continue;
        }
        if !fixed_drive_present(exe_path) || under_windows(exe_path, roots) || !probe_missing(exe_path) {
            continue;
        }
        let label = if display.trim().is_empty() { name.clone() } else { display };
        raw.push(Structural {
            target: Target::Service { name: name.clone() },
            label,
            category: Category::Service,
            reason: Reason::ServiceBinaryMissing,
            related: Some(exe),
            score: 95,
        });
    }
}

fn add_history_candidate(raw: &str, out: &mut HashMap<String, String>) {
    let candidate = raw.trim().trim_matches('"').trim_end_matches(',');
    if !candidate.to_ascii_lowercase().ends_with(".exe") || norm(Path::new(candidate)).is_none() {
        return;
    }
    out.entry(candidate.to_ascii_lowercase()).or_insert_with(|| candidate.to_string());
}

/// Executables Windows remembers being run (MuiCache and the AppCompat compatibility store).
/// Existing ones are alive and protect their folders; missing ones are a hint that data named
/// after them may be a remnant. Read errors are ignored: history is advisory, never proof.
fn collect_history(roots: &Roots, index: &mut Index, _warnings: &mut Vec<String>) -> Vec<MissingExe> {
    let mut raw: HashMap<String, String> = HashMap::new();
    let hive = RegKey::predef(HKEY_CURRENT_USER);
    if let Ok(key) = hive.open_subkey_with_flags(
        r"Software\Classes\Local Settings\Software\Microsoft\Windows\Shell\MuiCache",
        KEY_READ | KEY_WOW64_64KEY,
    ) {
        for (name, _) in key.enum_values().flatten() {
            let lower = name.to_ascii_lowercase();
            let end = lower
                .find(".exe.")
                .map(|i| i + 4)
                .or_else(|| lower.strip_suffix(".exe").map(|_| name.len()));
            if let Some(end) = end {
                add_history_candidate(&name[..end], &mut raw);
            }
        }
    }
    if let Ok(key) = hive.open_subkey_with_flags(
        r"Software\Microsoft\Windows NT\CurrentVersion\AppCompatFlags\Compatibility Assistant\Store",
        KEY_READ | KEY_WOW64_64KEY,
    ) {
        for (name, _) in key.enum_values().flatten() {
            add_history_candidate(&name, &mut raw);
        }
    }
    let mut missing = Vec::new();
    for path in raw.into_values() {
        let p = Path::new(&path);
        if under_windows(p, roots) {
            continue;
        }
        match fs::symlink_metadata(p) {
            Ok(meta) if meta.is_file() => index.add_exe_path(p),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound && fixed_drive_present(p) => {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    let key = names::key(stem);
                    if key.chars().count() >= 4 && !words(stem).is_empty() {
                        missing.push(MissingExe { stem: key, path: path.clone() });
                    }
                }
            }
            _ => {}
        }
    }
    missing.sort_by(|a, b| a.path.cmp(&b.path));
    missing
}

fn reg_key_from_path(path: &str) -> Option<String> {
    let (hive, rest) = path.split_once('\\')?;
    let short = match hive.to_ascii_uppercase().as_str() {
        "HKEY_LOCAL_MACHINE" => "HKLM",
        "HKEY_CURRENT_USER" => "HKCU",
        _ => return None,
    };
    Some(format!("{short}\\{rest}"))
}

fn collect_uninstall_entries(installed: &[App], raw: &mut Vec<Structural>) {
    for app in installed.iter().filter(|a| a.broken) {
        let Some(key) = reg_key_from_path(&app.reg_path) else { continue };
        let Some((hive, below)) = key.split_once('\\') else { continue };
        if scan::open(hive, below).is_none() || safety::check_key(&key).is_err() {
            continue;
        }
        raw.push(Structural {
            target: Target::RegKey { key },
            label: app.name.clone(),
            category: Category::UninstallEntry,
            reason: Reason::UninstallEntryBroken,
            related: (!app.uninstall_string.trim().is_empty()).then(|| app.uninstall_string.clone()),
            score: 95,
        });
    }
}

fn finish_structural(raw: Vec<Structural>, roots: &Roots, others: &[PathBuf], index: &Index) -> Vec<Orphan> {
    let mut out = Vec::new();
    for item in raw {
        let allowed = match &item.target {
            Target::File { path } => {
                let resolved = safety::resolve(Path::new(path));
                safety::check_path(&resolved, roots, others).is_ok()
            }
            Target::RegKey { key } => safety::check_key(key).is_ok(),
            Target::RegValue { key, .. } => safety::check_value(key).is_ok(),
            Target::Task { path } => safety::check_task(path).is_ok(),
            Target::Service { name } => {
                !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || " ._-".contains(c))
            }
            _ => false,
        };
        if !allowed {
            continue;
        }
        if let Some(related) = &item.related
            && norm(Path::new(related)).is_some()
            && index.path_inside_owned(Path::new(related))
        {
            // The missing target still belongs to a folder owned by a live program.
            continue;
        }
        out.push(Orphan {
            id: target_id(&item.target),
            target: item.target,
            label: item.label,
            category: item.category,
            reason: item.reason,
            certain: true,
            score: item.score,
            size_kb: 0,
            documents: 0,
            last_modified: None,
            related: item.related,
            contains_executable: false,
        });
    }
    out
}

fn child_dirs(dir: &Path, limit: usize) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .filter_map(|entry| {
            let ft = entry.file_type().ok()?;
            (ft.is_dir() && !ft.is_symlink()).then(|| entry.path())
        })
        .take(limit)
        .collect();
    dirs.sort_by_cached_key(|p| leaf_label(p).to_ascii_lowercase());
    dirs
}

fn has_claimed_descendant(dir: &Path, index: &Index, depth: u32) -> bool {
    if depth == 0 {
        return false;
    }
    for child in child_dirs(dir, 200) {
        let name = leaf_label(&child);
        if index.claims(&name) || has_claimed_descendant(&child, index, depth - 1) {
            return true;
        }
    }
    false
}

fn visit_folder(
    path: &Path,
    parent_label: Option<&str>,
    depth: u32,
    roots: &Roots,
    others: &[PathBuf],
    index: &Index,
    out: &mut Vec<FolderCandidate>,
) {
    let raw_name = leaf_label(path);
    if raw_name.is_empty() || is_excluded_folder(&raw_name) {
        return;
    }
    let resolved = safety::resolve(path);
    let Ok(meta) = fs::symlink_metadata(&resolved) else { return };
    if !meta.is_dir() || is_reparse(&meta) {
        return;
    }
    let name = leaf_label(&resolved);
    let Some(np) = norm(&resolved) else { return };
    if index.is_owned(&np) {
        return;
    }
    let product_claim = index.claims_product(&name);
    let publisher_claim = index.claims_publisher(&name);
    let contains = index.contains_owned(&np);
    let label = match parent_label {
        Some(parent) => format!("{parent}\\{name}"),
        None => name.clone(),
    };
    // Only a company's folder is taken apart. One with a program's own name holds that program's data
    // (sign-in, settings), whatever else of it runs from inside (#47).
    if contains && depth == 0 && !index.is_program_folder(&name) {
        for child in child_dirs(&resolved, MAX_VENDOR_CHILDREN) {
            visit_folder(&child, Some(&label), depth + 1, roots, others, index, out);
        }
        return;
    }
    if contains || product_claim || publisher_claim {
        return;
    }
    if !has_distinctive_name(&name) || is_opaque_name(&name) {
        return;
    }
    // Layered data (Godot\app_userdata\<Game>, Unity-style LocalLow\Vendor\Game) is
    // protected by an installed product named further down; never offer its container.
    if has_claimed_descendant(&resolved, index, 2) {
        return;
    }
    if safety::check_path(&resolved, roots, others).is_err() {
        return;
    }
    out.push(FolderCandidate { path: resolved, label, kind: FolderKind::General });
}

fn collect_general_folders(
    roots: &Roots,
    index: &Index,
    others: &[PathBuf],
    out: &mut Vec<FolderCandidate>,
    warnings: &mut Vec<String>,
) -> usize {
    let mut scan_roots: Vec<PathBuf> = Vec::new();
    for path in roots
        .program_files
        .iter()
        .cloned()
        .chain([roots.local.join("Programs"), roots.local.clone(), roots.roaming.clone(), roots.local_low.clone(), roots.program_data.clone()])
    {
        if scan_roots.iter().all(|r| norm(r) != norm(&path)) {
            scan_roots.push(path);
        }
    }
    let mut scanned = 0;
    for root in scan_roots {
        if !root.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&root) else {
            warn(warnings, format!("Could not read {}", root.display()));
            continue;
        };
        scanned += 1;
        let mut children: Vec<PathBuf> = Vec::new();
        for entry in entries.flatten().take(MAX_ROOT_CHILDREN) {
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() && !ft.is_symlink() {
                children.push(entry.path());
            }
        }
        children.sort_by_cached_key(|p| leaf_label(p).to_ascii_lowercase());
        for child in children {
            visit_folder(&child, None, 0, roots, others, index, out);
        }
    }
    scanned
}

fn is_package_family_name(name: &str) -> bool {
    let Some((family, publisher)) = name.rsplit_once('_') else { return false };
    family.contains('.')
        && !family.starts_with('.')
        && publisher.len() == 13
        && publisher.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

fn is_system_package_data(name: &str, family: &str) -> bool {
    let full = name.to_ascii_lowercase();
    let fam = family.to_ascii_lowercase();
    full.starts_with("microsoft.")
        || full.starts_with("windows.")
        || full.starts_with("cr.sb.")
        || full.starts_with("windows_ie_ac_")
        || matches!(fam.as_str(), "desktopspotlight" | "activesync" | "windows_ie_ac_001" | "aimgr" | "inputapp")
        || fam.starts_with("microsoft")
        || fam.starts_with("windows")
        || fam.starts_with("microsoftcorporation")
        || fam.starts_with("winstore")
}

fn collect_store_data(
    roots: &Roots,
    index: &Index,
    others: &[PathBuf],
    out: &mut Vec<FolderCandidate>,
    warnings: &mut Vec<String>,
) -> usize {
    let root = roots.local.join("Packages");
    if !root.is_dir() {
        return 0;
    }
    if index.registered_families.is_empty() {
        warn(warnings, "Store package data was skipped because the package list is empty".into());
        return 0;
    }
    let Ok(entries) = fs::read_dir(&root) else {
        warn(warnings, format!("Could not read {}", root.display()));
        return 0;
    };
    for entry in entries.flatten().take(MAX_ROOT_CHILDREN) {
        let Ok(ft) = entry.file_type() else { continue };
        if !ft.is_dir() || ft.is_symlink() {
            continue;
        }
        let raw_name = entry.file_name().to_string_lossy().into_owned();
        if !is_package_family_name(&raw_name) {
            continue;
        }
        let family = raw_name.rsplit_once('_').map_or(raw_name.as_str(), |(f, _)| f);
        if is_system_package_data(&raw_name, family)
            || index.registered_families.contains(&family.to_ascii_lowercase())
            || index.claims(family)
            || is_opaque_name(&raw_name)
        {
            continue;
        }
        let resolved = safety::resolve(&entry.path());
        let Some(np) = norm(&resolved) else { continue };
        if index.is_owned(&np) || index.contains_owned(&np) || safety::check_path(&resolved, roots, others).is_err() {
            continue;
        }
        out.push(FolderCandidate { path: resolved, label: family.to_string(), kind: FolderKind::StoreData });
    }
    1
}

fn parse_guid(text: &str) -> Option<String> {
    let t = text.trim();
    if t.len() != 38 || !t.starts_with('{') || !t.ends_with('}') {
        return None;
    }
    let inner = &t[1..37];
    let mut parts = inner.split('-');
    let lens = [8usize, 4, 4, 4, 12];
    for expected in lens {
        let part = parts.next()?;
        if part.len() != expected || !part.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
    }
    (parts.next().is_none()).then(|| t.to_ascii_uppercase())
}

fn guids_in_text(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 38 <= bytes.len() {
        if bytes[i] == b'{'
            && let Ok(slice) = std::str::from_utf8(&bytes[i..i + 38])
            && let Some(guid) = parse_guid(slice)
        {
            out.push(guid);
            i += 38;
            continue;
        }
        i += 1;
    }
    out
}

fn cache_guid(name: &str) -> Option<String> {
    if !name.starts_with('{') {
        return None;
    }
    let end = name.find('}')?;
    parse_guid(&name[..=end])
}

fn open_key_exists(hive: winreg::HKEY, path: &str) -> Result<bool, ()> {
    match RegKey::predef(hive).open_subkey_with_flags(path, KEY_READ | KEY_WOW64_64KEY) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(()),
    }
}

fn product_record_exists(guid: &str) -> Result<bool, ()> {
    let Some(packed) = msi::packed_product_code(guid) else { return Ok(false) };
    if open_key_exists(HKEY_LOCAL_MACHINE, &format!(r"SOFTWARE\Classes\Installer\Products\{packed}"))? {
        return Ok(true);
    }
    if open_key_exists(HKEY_CURRENT_USER, &format!(r"Software\Microsoft\Installer\Products\{packed}"))? {
        return Ok(true);
    }
    let user_data = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Installer\UserData";
    let users = match RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(user_data, KEY_READ | KEY_WOW64_64KEY) {
        Ok(root) => root,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(()),
    };
    for sid in users.enum_keys().flatten() {
        match open_key_exists(HKEY_LOCAL_MACHINE, &format!(r"{user_data}\{sid}\Products\{packed}")) {
            Ok(true) => return Ok(true),
            Ok(false) => {}
            Err(()) => return Err(()),
        }
    }
    Ok(false)
}

fn referenced_guids() -> (HashSet<String>, bool) {
    const UNINSTALL: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
    const UNINSTALL_WOW: &str = r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall";
    let roots = [
        (HKEY_LOCAL_MACHINE, UNINSTALL),
        (HKEY_LOCAL_MACHINE, UNINSTALL_WOW),
        (HKEY_CURRENT_USER, UNINSTALL),
        (HKEY_CURRENT_USER, UNINSTALL_WOW),
    ];
    let mut set = HashSet::new();
    let mut complete = true;
    for (hive, path) in roots {
        let root = match RegKey::predef(hive).open_subkey_with_flags(path, KEY_READ | KEY_WOW64_64KEY) {
            Ok(root) => root,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => {
                complete = false;
                continue;
            }
        };
        for name in root.enum_keys().flatten() {
            if let Some(guid) = parse_guid(&name) {
                set.insert(guid);
            }
            if let Ok(key) = root.open_subkey_with_flags(&name, KEY_READ | KEY_WOW64_64KEY) {
                for (_, value) in key.enum_values().flatten() {
                    set.extend(guids_in_text(&value.to_string()));
                }
            }
        }
    }
    (set, complete)
}

fn collect_msi_cache(
    roots: &Roots,
    index: &Index,
    others: &[PathBuf],
    out: &mut Vec<FolderCandidate>,
    warnings: &mut Vec<String>,
) -> usize {
    let root = roots.program_data.join("Package Cache");
    if !root.is_dir() {
        return 0;
    }
    let (referenced, mut complete) = referenced_guids();
    if !complete {
        warn(warnings, "Installer cache was skipped because the uninstall registry could not be fully read".into());
        return 0;
    }
    let Ok(entries) = fs::read_dir(&root) else {
        warn(warnings, format!("Could not read {}", root.display()));
        return 0;
    };
    let mut found = Vec::new();
    for entry in entries.flatten().take(MAX_ROOT_CHILDREN) {
        let Ok(ft) = entry.file_type() else { continue };
        if !ft.is_dir() || ft.is_symlink() {
            continue;
        }
        let raw_name = entry.file_name().to_string_lossy().into_owned();
        let Some(guid) = cache_guid(&raw_name) else { continue };
        if referenced.contains(&guid) {
            continue;
        }
        match product_record_exists(&guid) {
            Ok(true) => continue,
            Ok(false) => {}
            Err(()) => {
                complete = false;
                break;
            }
        }
        let resolved = safety::resolve(&entry.path());
        let Some(np) = norm(&resolved) else { continue };
        if index.is_owned(&np) || index.contains_owned(&np) || safety::check_path(&resolved, roots, others).is_err() {
            continue;
        }
        found.push(FolderCandidate { path: resolved, label: raw_name, kind: FolderKind::MsiCache });
    }
    if !complete {
        warn(warnings, "Installer cache scan was skipped because the installer registry could not be read".into());
        return 0;
    }
    out.extend(found);
    1
}

const SHARED_STEAM_FOLDERS: &[&str] = &[
    "steamworks shared",
    "steamworks common redistributables",
    "steamvr",
    "steam linux runtime",
    "steamlinuxruntime_sniper",
    "steamlinuxruntime_soldier",
    "proton",
    "proton experimental",
    "proton hotfix",
    "steam controller configs",
];

fn collect_steam(
    roots: &Roots,
    index: &Index,
    others: &[PathBuf],
    out: &mut Vec<FolderCandidate>,
    warnings: &mut Vec<String>,
) -> usize {
    let mut scanned = 0;
    for library in sources::steam_libraries() {
        let steamapps = library.join("steamapps");
        if !steamapps.is_dir() {
            continue;
        }
        scanned += 1;
        let Ok(entries) = fs::read_dir(&steamapps) else {
            warn(warnings, format!("Could not read {}", steamapps.display()));
            continue;
        };
        let mut installed_dirs: HashSet<String> = HashSet::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name.starts_with("appmanifest_") && name.ends_with(".acf")
                && let Ok(text) = fs::read_to_string(entry.path())
                && let Some((_, value)) = sources::vdf_pairs(&text).into_iter().find(|(k, _)| k.eq_ignore_ascii_case("installdir"))
            {
                // A game may be a level deeper, as in `Studio\Game`: the folder here is the first part.
                installed_dirs.insert(value.split(['\\', '/']).next().unwrap_or_default().to_ascii_lowercase());
            }
        }
        let common = steamapps.join("common");
        let Ok(entries) = fs::read_dir(&common) else { continue };
        for entry in entries.flatten().take(MAX_ROOT_CHILDREN) {
            let Ok(ft) = entry.file_type() else { continue };
            if !ft.is_dir() || ft.is_symlink() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let lower = name.to_ascii_lowercase();
            if installed_dirs.contains(&lower)
                || SHARED_STEAM_FOLDERS.contains(&lower.as_str())
                || index.claims(&name)
                || !has_distinctive_name(&name)
                || is_opaque_name(&name)
            {
                continue;
            }
            let resolved = safety::resolve(&entry.path());
            let Some(np) = norm(&resolved) else { continue };
            if index.is_owned(&np) || index.contains_owned(&np) || safety::check_path(&resolved, roots, others).is_err() {
                continue;
            }
            out.push(FolderCandidate { path: resolved, label: name, kind: FolderKind::Steam });
        }
    }
    scanned
}

/// Well-known cache folders of programming tools on Windows. Each entry is (label, default path).
/// Only the cache portions are listed: toolchain and package stores that are not regenerable
/// (rustup toolchains, Cargo's bin, global npm packages) are never included.
fn dev_cache_candidates(roots: &Roots) -> Vec<(&'static str, PathBuf)> {
    let p = &roots.profile;
    let l = &roots.local;
    vec![
        ("npm", l.join("npm-cache")),
        ("pnpm", l.join("pnpm").join("store")),
        ("pnpm", l.join("pnpm-store")),
        ("pnpm", l.join("pnpm-cache")),
        ("Yarn", l.join("Yarn").join("Cache")),
        ("Yarn", l.join("Yarn").join("Berry").join("cache")),
        ("Bun", p.join(".bun").join("install").join("cache")),
        ("Cargo", p.join(".cargo").join("registry").join("cache")),
        ("Cargo", p.join(".cargo").join("registry").join("src")),
        ("Cargo", p.join(".cargo").join("git")),
        ("Rustup", p.join(".rustup").join("downloads")),
        ("Rustup", p.join(".rustup").join("tmp")),
        ("pip", l.join("pip").join("Cache")),
        ("Go", l.join("go-build")),
        ("NuGet", p.join(".nuget").join("packages")),
        ("NuGet", l.join("NuGet").join("v3-cache")),
        ("Gradle", p.join(".gradle").join("caches")),
        ("Maven", p.join(".m2").join("repository")),
        ("Playwright", l.join("ms-playwright")),
        ("Composer", l.join("Composer")),
    ]
}

fn collect_dev_caches(
    roots: &Roots,
    others: &[PathBuf],
    out: &mut Vec<FolderCandidate>,
    _warnings: &mut Vec<String>,
) -> usize {
    let mut scanned = 0;
    for (label, path) in dev_cache_candidates(roots) {
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        if !meta.is_dir() || is_reparse(&meta) {
            continue;
        }
        let resolved = safety::resolve(&path);
        if safety::check_path(&resolved, roots, others).is_err() {
            continue;
        }
        scanned += 1;
        out.push(FolderCandidate { path: resolved, label: label.to_string(), kind: FolderKind::DevCache });
    }
    scanned
}

fn collect_registry(index: &Index, out: &mut Vec<Orphan>, warnings: &mut Vec<String>) -> usize {
    // Only HKCU: HKLM\SOFTWARE is full of hardware, runtime and shared component keys that
    // no uninstall entry lists. Per-program scans cover HKLM with product evidence.
    let bases = [
        (HKEY_CURRENT_USER, "Software", r"HKCU\Software"),
        (HKEY_CURRENT_USER, r"Software\WOW6432Node", r"HKCU\Software\WOW6432Node"),
    ];
    let mut scanned = 0;
    for (hive, base, prefix) in bases {
        let root = match RegKey::predef(hive).open_subkey_with_flags(base, KEY_READ | KEY_WOW64_64KEY) {
            Ok(root) => root,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => {
                warn(warnings, format!("Could not read {prefix}: {e}"));
                continue;
            }
        };
        scanned += 1;
        for name in root.enum_keys().flatten().take(MAX_ROOT_CHILDREN) {
            if is_excluded_registry(&name)
                || is_opaque_name(&name)
                || !has_distinctive_name(&name)
                || index.claims(&name)
            {
                continue;
            }
            let key = format!(r"{prefix}\{name}");
            if safety::check_key(&key).is_err() {
                continue;
            }
            let Some((hive_name, below)) = key.split_once('\\') else { continue };
            if scan::open(hive_name, below).is_none() {
                continue;
            }
            let target = Target::RegKey { key };
            out.push(Orphan {
                id: target_id(&target),
                target,
                label: name,
                category: Category::Registry,
                reason: Reason::RegistryNoOwner,
                certain: false,
                score: 50,
                size_kb: 0,
                documents: 0,
                last_modified: None,
                related: None,
                contains_executable: false,
            });
        }
    }
    scanned
}

fn category_rank(category: Category) -> u8 {
    match category {
        Category::Shortcut => 0,
        Category::Startup => 1,
        Category::Task => 2,
        Category::Service => 3,
        Category::UninstallEntry => 4,
        Category::Folder => 5,
        Category::Registry => 6,
        Category::StoreData => 7,
        Category::Steam => 8,
        Category::MsiCache => 9,
        Category::DevCache => 10,
    }
}

/// Finds leftovers that no installed program, Store package, running process, live shortcut,
/// startup entry, scheduled task, service or remembered executable claims. Read-only.
pub fn scan(installed: &[App], roots: &Roots) -> Report {
    let started = Instant::now();
    let mut warnings: Vec<String> = Vec::new();
    let others = scan::other_program_dirs(&[], installed);
    let mut index = Index::new(installed);

    for path in procs::all_images() {
        let p = Path::new(&path);
        if !under_windows(p, roots) {
            index.add_exe_path(p);
        }
    }

    let _com = links::Com::init();
    let mut structural: Vec<Structural> = Vec::new();
    collect_shortcuts(roots, &mut index, &mut structural, &mut warnings);
    collect_startup(roots, &mut index, &mut structural);
    collect_tasks(roots, &mut index, &mut structural, &mut warnings);
    collect_services(roots, &mut index, &mut structural, &mut warnings);
    let missing_history = collect_history(roots, &mut index, &mut warnings);
    collect_uninstall_entries(installed, &mut structural);

    let mut items = finish_structural(structural, roots, &others, &index);

    let mut folder_candidates = Vec::new();
    let mut scanned_roots = 0usize;
    scanned_roots += collect_general_folders(roots, &index, &others, &mut folder_candidates, &mut warnings);
    scanned_roots += collect_store_data(roots, &index, &others, &mut folder_candidates, &mut warnings);
    scanned_roots += collect_steam(roots, &index, &others, &mut folder_candidates, &mut warnings);
    scanned_roots += collect_msi_cache(roots, &index, &others, &mut folder_candidates, &mut warnings);
    scanned_roots += collect_dev_caches(roots, &others, &mut folder_candidates, &mut warnings);
    scanned_roots += collect_registry(&index, &mut items, &mut warnings);
    items.extend(measure_folders(folder_candidates, roots, &others, &missing_history, now_secs()));

    let mut seen = HashSet::new();
    items.retain(|item| seen.insert(item.id.clone()));
    items.sort_by(|a, b| {
        category_rank(a.category)
            .cmp(&category_rank(b.category))
            .then_with(|| b.certain.cmp(&a.certain))
            .then_with(|| b.score.cmp(&a.score))
            .then_with(|| b.size_kb.cmp(&a.size_kb))
            .then_with(|| a.label.to_ascii_lowercase().cmp(&b.label.to_ascii_lowercase()))
    });

    Report { items, warnings, scanned_roots, duration_ms: started.elapsed().as_millis() as u64 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Sandbox;

    fn app_in(id: &str, name: &str, location: &Path) -> App {
        App {
            id: id.into(),
            name: name.into(),
            publisher: "RidTestVendor".into(),
            install_location: location.to_string_lossy().into_owned(),
            ..App::default()
        }
    }

    #[test]
    fn token_claims_are_whole_and_conservative() {
        let mut index = Index::default();
        index.add_product("ToDesk 4.7");
        index.add_publisher("RidTestVendor Corporation");
        assert!(index.claims_product("ToDesk"));
        assert!(index.claims_product("todesk"));
        assert!(!index.claims_product("AutoToDesk"));
        assert!(index.claims_publisher("RidTestVendor"));
        assert!(index.claims("RidTestVendor"));
        index.add_product("7-Zip 26.06 (x64)");
        assert!(index.claims_product("7-Zip"));
        // Short and generic names never become claims.
        let mut empty = Index::default();
        empty.add_product("Go");
        empty.add_product("Tools 1.035");
        assert!(!empty.claims("Go"));
        assert!(!empty.claims("Tools"));
    }

    #[test]
    fn opaque_and_package_names_are_recognised() {
        assert!(is_opaque_name("{23170F69-40C1-2702-0938-000001000000}"));
        assert!(is_opaque_name("0123456789abcdef0123456789abcdef"));
        assert!(!is_opaque_name("RandomApp"));
        assert!(is_package_family_name("28017CharlesMilette.TranslucentTB_v826wp6bftszj"));
        assert!(!is_package_family_name("DesktopSpotlight"));
        assert!(is_system_package_data("cr.sb.odm123", "cr.sb.odm123"));
        assert!(is_system_package_data("Microsoft.Windows.Photos_8wekyb3d8bbwe", "Microsoft.Windows.Photos"));
        assert!(!is_system_package_data("28017CharlesMilette.TranslucentTB_v826wp6bftszj", "28017CharlesMilette.TranslucentTB"));
    }

    #[test]
    fn cache_guids_and_packed_codes() {
        assert_eq!(cache_guid("{0A4B84A8-839D-4263-A48D-FA732C6AB237}"), Some("{0A4B84A8-839D-4263-A48D-FA732C6AB237}".into()));
        assert_eq!(cache_guid("{0A4B84A8-839D-4263-A48D-FA732C6AB237}v1.0"), Some("{0A4B84A8-839D-4263-A48D-FA732C6AB237}".into()));
        assert_eq!(cache_guid("not-a-guid"), None);
        assert_eq!(guids_in_text(r#"MsiExec.exe /X{23170F69-40C1-2702-0938-000001000000} /qn"#), ["{23170F69-40C1-2702-0938-000001000000}"]);
        assert!(msi::packed_product_code("{23170F69-40C1-2702-0938-000001000000}").is_some());
    }

    #[test]
    fn folder_verdict_never_preselects_uncertain_or_recent_data() {
        let now = 2_000_000_000u64;
        let old_file = FolderStats { entries: 1, bytes: 4096, newest: Some(now - VERY_STALE_SECS - 1), contains_executable: false, readable: true, ..FolderStats::default() };
        let recent_file = FolderStats { newest: Some(now - 60), ..old_file };
        let old_empty = FolderStats { entries: 0, bytes: 0, newest: Some(now - VERY_STALE_SECS - 1), readable: true, ..FolderStats::default() };
        let recent_empty = FolderStats { newest: Some(now - 60), ..old_empty };
        assert_eq!(folder_verdict(FolderKind::General, &old_file, now, None), (Reason::FolderNoOwner, 70, false, None));
        assert_eq!(folder_verdict(FolderKind::General, &recent_file, now, None), (Reason::FolderNoOwner, 35, false, None));
        assert_eq!(folder_verdict(FolderKind::General, &old_file, now, Some(r"C:\Old\Foo\foo.exe")).0, Reason::FolderPreviousProgram);
        assert_eq!(folder_verdict(FolderKind::General, &old_empty, now, None), (Reason::FolderEmpty, 95, false, None));
        assert_eq!(folder_verdict(FolderKind::General, &recent_empty, now, None), (Reason::FolderEmpty, 70, false, None));
        assert_eq!(folder_verdict(FolderKind::Steam, &old_file, now, None), (Reason::SteamFolderUnowned, 80, false, None));
        assert!(!folder_verdict(FolderKind::MsiCache, &old_empty, now, None).2);
        assert_eq!(folder_verdict(FolderKind::DevCache, &recent_file, now, None), (Reason::DevCache, 90, false, None));
    }

    #[test]
    fn folders_owned_by_installed_apps_are_not_offered_and_vendor_containers_descend() {
        let s = Sandbox::new("orphans-folders");
        let roots = s.roots();
        let installed_dir = s.dir(r"PF\InstalledApp");
        s.file(r"PF\InstalledApp\installed.exe");
        let data_dir = s.dir(r"Profile\Local\InstalledApp");
        s.file(r"Profile\Local\InstalledApp\state.dat");
        let orphan = s.dir(r"PF\OrphanSuite");
        s.file(r"PF\OrphanSuite\orphan.dll");
        let vendor_app = s.dir(r"PF\RidTestVendor\KeptApp");
        s.file(r"PF\RidTestVendor\KeptApp\kept.exe");
        let vendor_orphan = s.dir(r"PF\RidTestVendor\OrphanTool");
        s.file(r"PF\RidTestVendor\OrphanTool\old.exe");
        let app = app_in("HKLM:64:installed", "InstalledApp", &installed_dir);
        let kept = app_in("HKLM:64:kept", "KeptApp", &vendor_app);
        let report = scan(&[app, kept], &roots);

        let dirs: Vec<_> = report
            .items
            .iter()
            .filter_map(|item| match &item.target {
                Target::Dir { path } => Some((PathBuf::from(path), item.clone())),
                _ => None,
            })
            .collect();
        let own = |p: &Path| dirs.iter().any(|(path, _)| path == p);
        assert!(!own(&installed_dir));
        assert!(!own(&data_dir));
        assert!(!own(&vendor_app));
        assert!(!own(&s.0.join(r"PF\RidTestVendor")));
        assert!(own(&orphan), "standalone orphan folder offered");
        assert!(own(&vendor_orphan), "unclaimed product under vendor folder offered");
        let found = dirs.iter().find(|(path, _)| path == &orphan).unwrap();
        assert_eq!(found.1.category, Category::Folder);
        assert_eq!(found.1.reason, Reason::FolderNoOwner);
        assert!(!found.1.certain, "a non-empty folder is never preselected");
        assert!(found.1.contains_executable);
    }

    /// #47: a helper program run from a program's data folder made every folder beside it, the
    /// sign-in data among them, look like a leftover of its own.
    #[test]
    fn a_live_programs_data_folder_is_not_taken_apart_like_a_vendors() {
        let s = Sandbox::new("orphans-live-data");
        let roots = s.roots();
        let installed_dir = s.dir(r"PF\Cherry Studio");
        s.file(r"PF\Cherry Studio\Cherry Studio.exe");
        // A part of it that is registered on its own and lives in the data folder, as a helper does.
        let helper_dir = s.dir(r"Profile\Roaming\CherryStudio\bin");
        s.file(r"Profile\Roaming\CherryStudio\bin\helper.exe");
        let credentials = s.dir(r"Profile\Roaming\CherryStudio\Credentials");
        s.file(r"Profile\Roaming\CherryStudio\Credentials\account.json");
        let apps = [app_in("HKLM:64:cherry", "Cherry Studio 2.2.12", &installed_dir), app_in("HKLM:64:helper", "RidHelperThing", &helper_dir)];
        let report = scan(&apps, &roots);
        let data = s.0.join(r"Profile\Roaming\CherryStudio");
        let offered: Vec<_> = report
            .items
            .iter()
            .filter(|item| matches!(&item.target, Target::Dir { path } if Path::new(path).starts_with(&data)))
            .map(|item| item.label.clone())
            .collect();
        assert!(credentials.is_dir() && offered.is_empty(), "{offered:?}");
    }

    #[test]
    fn empty_folders_are_offered_and_recent_ones_are_not_preselected() {
        let s = Sandbox::new("orphans-empty");
        let roots = s.roots();
        let empty = s.dir(r"ProgramData\RidOrphanEmpty");
        let report = scan(&[], &roots);
        let found = report
            .items
            .iter()
            .find(|item| matches!(&item.target, Target::Dir { path } if Path::new(path) == empty))
            .expect("empty folder should be a candidate");
        assert_eq!(found.reason, Reason::FolderEmpty);
        assert_eq!(found.category, Category::Folder);
        assert!(!found.certain, "a folder changed just now is not preselected");
    }

    #[test]
    fn startup_links_with_missing_targets_are_broken_shortcuts() {
        let s = Sandbox::new("orphans-startup");
        let roots = s.roots();
        let exe = s.file(r"Apps\GoneApp\gone.exe");
        startup::add(crate::startup::AddTo::FolderUser, "GoneApp", &exe.to_string_lossy(), "", &roots).unwrap();
        fs::remove_file(&exe).unwrap();
        let report = scan(&[], &roots);
        let found = report.items.iter().find(|item| item.category == Category::Startup).expect("broken startup link");
        assert_eq!(found.reason, Reason::StartupTargetMissing);
        assert!(found.certain);
        assert_eq!(found.score, 100);
        assert!(found.related.as_deref().is_some_and(|p| p.ends_with("gone.exe")));
    }

    #[test]
    fn history_and_claims_are_filtered() {
        let roots = Roots {
            windows: PathBuf::from(r"C:\Windows"),
            program_files: vec![PathBuf::from(r"C:\Program Files"), PathBuf::from(r"C:\Program Files (x86)")],
            program_data: PathBuf::from(r"C:\ProgramData"),
            profile: PathBuf::from(r"C:\Users\me"),
            roaming: PathBuf::from(r"C:\Users\me\AppData\Roaming"),
            local: PathBuf::from(r"C:\Users\me\AppData\Local"),
            local_low: PathBuf::from(r"C:\Users\me\AppData\LocalLow"),
            public: PathBuf::from(r"C:\Users\Public"),
            desktops: vec![PathBuf::from(r"C:\Users\me\Desktop")],
            start_menus: vec![PathBuf::from(r"C:\Users\me\AppData\Roaming\Microsoft\Windows\Start Menu\Programs")],
        };
        assert!(clean_exe(r#""C:\Program Files\App\app.exe" /tray"#, &roots).is_some_and(|p| p.ends_with(r"app.exe")));
        assert!(clean_exe("MsiExec.exe /X{GUID}", &roots).is_none());
        assert!(under_windows(Path::new(r"C:\Windows\System32\cmd.exe"), &roots));
        assert!(!under_windows(Path::new(r"C:\Program Files\App\app.exe"), &roots));
    }

    #[test]
    fn broken_uninstall_entries_pass_the_allowed_target_filter() {
        let s = Sandbox::new("orphans-uninstall-entry");
        let roots = s.roots();
        let raw = vec![Structural {
            target: Target::RegKey { key: r"HKCU\Software\RidTestVendorBroken".into() },
            label: "Broken App".into(),
            category: Category::UninstallEntry,
            reason: Reason::UninstallEntryBroken,
            related: Some(r"C:\Missing\unins000.exe".into()),
            score: 95,
        }];
        let items = finish_structural(raw, &roots, &[], &Index::default());
        assert_eq!(items.len(), 1, "a broken uninstall entry must survive the allowed-target filter");
        assert_eq!(items[0].category, Category::UninstallEntry);
        assert_eq!(items[0].reason, Reason::UninstallEntryBroken);
        assert!(items[0].certain);
    }

    #[test]
    fn developer_caches_are_offered_as_review_only_caches() {
        let s = Sandbox::new("orphans-dev-cache");
        let roots = s.roots();
        let npm_dir = roots.local.join("npm-cache");
        s.dir(r"Profile\Local\npm-cache\_cacache");
        s.file(r"Profile\Local\npm-cache\_cacache\content-v2");
        let cargo_cache = roots.profile.join(".cargo").join("registry").join("cache");
        s.dir(r"Profile\.cargo\registry\cache\index.crates.io");
        s.file(r"Profile\.cargo\registry\cache\index.crates.io\serde-1.0.0.crate");
        let cargo_src = roots.profile.join(".cargo").join("registry").join("src");
        s.dir(r"Profile\.cargo\registry\src\index.crates.io\serde-1.0.0");
        s.file(r"Profile\.cargo\registry\src\index.crates.io\serde-1.0.0\lib.rs");
        let report = scan(&[], &roots);

        let npm = report
            .items
            .iter()
            .find(|item| matches!(&item.target, Target::Dir { path } if Path::new(path) == npm_dir))
            .expect("npm cache should be offered");
        assert_eq!(npm.category, Category::DevCache);
        assert_eq!(npm.reason, Reason::DevCache);
        assert_eq!(npm.label, "npm");
        assert!(!npm.certain, "a cache is never preselected");
        assert!(npm.size_kb > 0);

        let cargo: Vec<_> = report
            .items
            .iter()
            .filter(|item| {
                matches!(&item.target, Target::Dir { path } if Path::new(path) == cargo_cache || Path::new(path) == cargo_src)
            })
            .collect();
        assert_eq!(cargo.len(), 2, "Cargo registry cache and sources are listed: {cargo:?}");
        assert!(cargo.iter().all(|item| item.category == Category::DevCache && item.reason == Reason::DevCache && !item.certain));
        assert!(cargo.iter().all(|item| item.size_kb > 0));
        assert!(
            !report
                .items
                .iter()
                .any(|item| item.category == Category::Folder && matches!(&item.target, Target::Dir { path } if Path::new(path) == npm_dir)),
            "the generic folder scan must not duplicate a known cache"
        );
    }

    #[test]
    fn only_installer_cache_folders_without_files_are_offered() {
        let s = Sandbox::new("orphans-msi-cache");
        let roots = s.roots();
        // Named like a bundle's package folder, whose id is not a product code; the cabinets may serve an installed product's repair.
        let full = s.dir(r"ProgramData\Package Cache\{2BBE2DFA-6106-03E7-2F10-974C16AF6F63}v10.1.26100.8249");
        s.file(r"ProgramData\Package Cache\{2BBE2DFA-6106-03E7-2F10-974C16AF6F63}v10.1.26100.8249\Installers\a.cab");
        let empty = s.dir(r"ProgramData\Package Cache\{19AB4ED7-05CC-4497-9935-AF829093B5CE}v3.14.4150.0\Installers");
        let empty = empty.parent().unwrap().to_path_buf();
        let report = scan(&[], &roots);
        let offered = |p: &Path| report.items.iter().any(|item| item.category == Category::MsiCache && matches!(&item.target, Target::Dir { path } if Path::new(path) == p));
        assert!(offered(&empty), "{:?}", report.items.iter().map(|i| &i.target).collect::<Vec<_>>());
        assert!(!offered(&full));
    }
}
