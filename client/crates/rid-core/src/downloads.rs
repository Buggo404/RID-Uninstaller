//! Files RID downloads and keeps: copies of packages the user asked for, and its own updates.
//!
//! They lie in a folder of RID's own (`RID Downloads`) inside the folder the user chose. Every file is
//! recorded, and only recorded files are ever deleted: whatever else lies there is the user's.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FileDispositionInfo,
    GETFINALPATHNAMEBYHANDLE_FLAGS, GetFinalPathNameByHandleW, SetFileInformationByHandle,
};

use crate::inventory::Source;
use crate::paths;
use crate::proxy::Route;
use crate::updates::{self, Update};
use crate::upgrade::{self, Done, Output};

/// The folder RID makes for itself inside the one the user chose.
const OWN: &str = "RID Downloads";

/// One file RID put there.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// RID's own folder at that time; the setting may have changed since.
    root: PathBuf,
    /// Below `root`.
    file: PathBuf,
    /// What it is of: an [`Update::id`], or `RID`.
    of: String,
    version: String,
    size: u64,
    /// In seconds since 1970, like `created`. A file that has changed since is no longer RID's to delete.
    modified: u64,
    created: u64,
}

impl Entry {
    fn path(&self) -> PathBuf {
        self.root.join(&self.file)
    }

    fn unchanged(&self) -> bool {
        fs::symlink_metadata(self.path()).is_ok_and(|m| m.is_file() && m.len() == self.size && modified(&m) == self.modified)
    }
}

#[derive(Serialize, Deserialize, Default)]
struct Record {
    files: Vec<Entry>,
    /// Folders being downloaded into. One still here at the next clean-up was left by a crash.
    #[serde(default)]
    unfinished: Vec<(PathBuf, PathBuf)>,
}

#[derive(Serialize, Default, Debug)]
pub struct Overview {
    pub folder: String,
    pub files: usize,
    pub size_kb: u64,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kept {
    InUse,
    /// Changed or replaced since it was downloaded, or no longer where it was put (a link in the way).
    Changed,
    Failed,
}

#[derive(Serialize, Default, Debug)]
pub struct Cleaned {
    pub files: usize,
    pub size_kb: u64,
    pub kept: Vec<(String, Kept)>,
}

static RECORD: Mutex<()> = Mutex::new(());

fn record_file() -> io::Result<PathBuf> {
    Ok(paths::user_store()?.join("downloads.json"))
}

/// Reads the record, lets `change` work on it and writes it back. One at a time.
fn with_record<T>(change: impl FnOnce(&mut Record) -> T) -> io::Result<T> {
    let _one = RECORD.lock().map_err(|_| io::Error::other("the download record is not available"))?;
    let file = record_file()?;
    let mut record: Record = match fs::read(&file) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Record::default(),
        Err(e) => return Err(e),
    };
    let before = serde_json::to_vec(&record)?;
    let result = change(&mut record);
    let after = serde_json::to_vec(&record)?;
    if before != after {
        let partial = file.with_extension("json.partial");
        fs::write(&partial, after)?;
        fs::rename(&partial, &file)?;
    }
    Ok(result)
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn modified(meta: &fs::Metadata) -> u64 {
    meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())
}

/// RID's folder for a setting: inside `chosen`, or beside RID's own records when nothing was chosen.
pub fn folder(chosen: &str) -> io::Result<PathBuf> {
    let chosen = chosen.trim();
    Ok(if chosen.is_empty() { paths::user_store()?.join(OWN) } else { Path::new(chosen).join(OWN) })
}

fn is_link(meta: &fs::Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
}

/// Creates RID's folder for a setting and makes sure files can be written there.
pub fn prepare(chosen: &str) -> io::Result<PathBuf> {
    let chosen = chosen.trim();
    if !chosen.is_empty() && !(Path::new(chosen).is_absolute() && Path::new(chosen).is_dir()) {
        return Err(io::Error::other("this folder does not exist"));
    }
    let root = folder(chosen)?;
    fs::create_dir_all(&root)?;
    if is_link(&fs::symlink_metadata(&root)?) {
        return Err(io::Error::other("the download folder is a link to another place"));
    }
    let probe = root.join(format!(".rid-{}", std::process::id()));
    File::create_new(&probe)?;
    fs::remove_file(&probe)?;
    Ok(root)
}

/// Whether RID could keep downloads below `chosen`; leaves nothing behind.
pub fn check(chosen: &str) -> io::Result<()> {
    let root = prepare(chosen)?;
    let _ = fs::remove_dir(root); // only if it is empty
    Ok(())
}

pub fn overview(chosen: &str) -> io::Result<Overview> {
    let root = folder(chosen)?;
    let sizes = with_record(|r| r.files.iter().filter(|e| e.unchanged()).map(|e| e.size).collect::<Vec<_>>())?;
    Ok(Overview { folder: root.to_string_lossy().into_owned(), files: sizes.len(), size_kb: sizes.iter().sum::<u64>().div_ceil(1024) })
}

/// Deletes what an interrupted download left behind.
fn drop_unfinished(record: &mut Record) {
    for (root, dir) in std::mem::take(&mut record.unfinished) {
        for entry in entries_in(&root, &dir, "", "") {
            if let Err(Some(_)) = delete(&entry) {
                // Tried again next time, as an ordinary file that is long due.
                record.files.push(Entry { created: 0, ..entry });
            }
        }
        remove_empty(&root, &root.join(&dir));
    }
}

/// Deletes RID's downloads that are older than `days`, or all of them. Not to be called during a download.
pub fn clean(days: Option<u64>) -> io::Result<Cleaned> {
    let cutoff = days.map_or(u64::MAX, |d| now().saturating_sub(d * 86_400));
    with_record(|record| {
        let mut out = Cleaned::default();
        drop_unfinished(record);
        record.files.retain(|entry| {
            if entry.created > cutoff {
                return true;
            }
            match delete(entry) {
                Ok(()) => {
                    out.files += 1;
                    out.size_kb += entry.size.div_ceil(1024);
                    false
                }
                Err(None) => false, // gone already
                Err(Some(why)) => {
                    out.kept.push((entry.path().to_string_lossy().into_owned(), why));
                    why != Kept::Changed // the user's now
                }
            }
        });
        out
    })
}

/// Deletes one recorded file if it is still the one RID put there. `Err(None)`: there is no such file.
fn delete(entry: &Entry) -> Result<(), Option<Kept>> {
    let plain = entry.file.components().all(|c| matches!(c, Component::Normal(_))) && entry.file.components().next().is_some();
    if !plain || !entry.root.is_absolute() || entry.root.file_name().is_none_or(|n| n != OWN) {
        return Err(Some(Kept::Changed));
    }
    let gone = |e: &io::Error| matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory);
    // Shared with nobody: this fails while anything has the file open, and nothing can swap it afterwards.
    let file = OpenOptions::new()
        .access_mode(DELETE.0 | FILE_READ_ATTRIBUTES.0)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(entry.path())
        .map_err(|e| match e.raw_os_error() {
            _ if gone(&e) => None,
            Some(32 | 33) => Some(Kept::InUse), // sharing or lock violation
            _ => Some(Kept::Failed),
        })?;
    let failed = |_: io::Error| Some(Kept::Failed);
    let meta = file.metadata().map_err(failed)?;
    let root = fs::symlink_metadata(&entry.root).map_err(failed)?;
    if is_link(&root) || is_link(&meta) || !meta.is_file() || meta.len() != entry.size || modified(&meta) != entry.modified {
        return Err(Some(Kept::Changed));
    }
    // Where the open file really is: a junction anywhere below RID's folder would show here.
    let expected = fs::canonicalize(&entry.root).map_err(failed)?.join(&entry.file);
    let real = final_path(&file).ok_or(Some(Kept::Failed))?;
    if !real.eq_ignore_ascii_case(&expected.to_string_lossy()) {
        return Err(Some(Kept::Changed));
    }
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: the handle is open with DELETE access and `info` outlives the call, whose size is passed with it.
    unsafe {
        SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            FileDispositionInfo,
            (&raw const info).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    }
    .map_err(|_| Some(Kept::Failed))?;
    drop(file);
    if let Some(dir) = entry.path().parent() {
        remove_empty(&entry.root, dir);
    }
    Ok(())
}

fn final_path(file: &File) -> Option<String> {
    let mut buf = vec![0u16; 32_768];
    // SAFETY: a handle this process owns, and a buffer passed with its length.
    let n = unsafe { GetFinalPathNameByHandleW(HANDLE(file.as_raw_handle()), &mut buf, GETFINALPATHNAMEBYHANDLE_FLAGS(0)) } as usize;
    (n > 0 && n < buf.len()).then(|| String::from_utf16_lossy(&buf[..n]))
}

/// Removes `dir` and the folders above it up to RID's own, as far as they are empty.
fn remove_empty(root: &Path, dir: &Path) {
    for dir in dir.ancestors().take_while(|d| d.starts_with(root)) {
        if fs::remove_dir(dir).is_err() {
            break;
        }
    }
}

/// The files in `root\dir`, as entries. Links are neither followed nor listed.
fn entries_in(root: &Path, dir: &Path, of: &str, version: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for item in fs::read_dir(root.join(&dir)).into_iter().flatten().flatten() {
            let (Ok(meta), file) = (item.metadata(), dir.join(item.file_name())) else { continue };
            if is_link(&meta) {
                continue;
            }
            if meta.is_dir() {
                dirs.push(file);
            } else {
                let (of, version) = (of.to_string(), version.to_string());
                out.push(Entry { root: root.to_path_buf(), file, of, version, size: meta.len(), modified: modified(&meta), created: now() });
            }
        }
    }
    out
}

/// The command line that downloads the newer version of `update` into `%RID_SAVE_TO%` without installing it.
/// WinGet and pip have a command for that; the other sources offer none that fits.
fn save_line(update: &Update, route: &Route) -> Option<String> {
    let (_, package) = update.id.split_once(':')?;
    let version = &update.available;
    if !updates::is_package(package) || package.starts_with('-') || !updates::is_version(version) {
        return None;
    }
    match update.source {
        // Only WinGet's own source: the Store wants a work account for this.
        Source::Winget => Some(format!(
            "{} download --id {package} -e --version {version} --source winget --skip-dependencies --accept-package-agreements --accept-source-agreements --disable-interactivity {} -d \"%RID_SAVE_TO%\"",
            updates::winget_command(),
            route.winget_arguments().join(" ")
        )),
        // Ready-made packages only: pip runs code from a source package just to look at it.
        Source::Pip => Some(format!(
            "pip download {package}=={version} --no-deps --only-binary :all: --progress-bar raw --no-input --disable-pip-version-check -d \"%RID_SAVE_TO%\""
        )),
        _ => None,
    }
}

/// `winget-7zip.7zip-26.06`: a plain folder name whatever the package is called.
fn folder_name(update: &Update) -> String {
    let source = serde_json::to_value(update.source).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
    let package = update.id.split_once(':').map_or("", |(_, p)| p);
    let name: String = format!("{source}-{package}-{}", update.available)
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || "._+-".contains(c) { c } else { '_' })
        .take(120)
        .collect();
    name.trim_end_matches('.').to_string()
}

/// Before a run of downloads: none is under way, so whatever is unfinished was interrupted.
pub fn clear_interrupted() -> io::Result<()> {
    with_record(drop_unfinished)
}

/// Fetches a copy of the newer version of `update` into RID's folder below `chosen`. Nothing is installed.
/// Returns how it went and the folder the copy is in.
pub fn save(update: &Update, chosen: &str, route: &Route, cancel: &AtomicBool, on_output: &mut dyn FnMut(Output)) -> Result<(Done, Option<PathBuf>), String> {
    let line = save_line(update, route).ok_or("this source offers no separate download")?;
    let err = |e: io::Error| e.to_string();
    let root = prepare(chosen).map_err(err)?;
    let same = |e: &&Entry| e.root == root && e.of == update.id && e.version == update.available;
    let there = with_record(|r| {
        let mut files = r.files.iter().filter(same).peekable();
        let dir = files.peek().and_then(|e| e.file.components().next().map(|c| root.join(c)));
        dir.filter(|_| files.all(Entry::unchanged))
    })
    .map_err(err)?;
    if there.is_some() {
        return Ok((Done { ok: true, exit_code: 0, cancelled: false, reboot: false, advice: None }, there));
    }
    let name = folder_name(update);
    let dir = (1..100)
        .map(|n| PathBuf::from(if n == 1 { name.clone() } else { format!("{name} ({n})") }))
        .find(|dir| fs::create_dir(root.join(dir)).is_ok())
        .ok_or("the download folder cannot be written to")?;
    let to = root.join(&dir);
    with_record(|r| r.unfinished.push((root.clone(), dir.clone()))).map_err(err)?;
    let mut env = route.env();
    env.push(("RID_SAVE_TO".into(), to.clone().into()));
    let mut result = upgrade::run_for(update.source, &line, &env, false, cancel, on_output);
    let files = entries_in(&root, &dir, &update.id, &update.available);
    if let Ok(done) = &mut result {
        // Whatever the exit code says, without a file there is no copy.
        done.ok &= !files.is_empty();
    }
    let ok = result.as_ref().is_ok_and(|done| done.ok);
    with_record(|r| {
        if ok {
            r.files.extend(files);
        } else {
            for file in &files {
                let _ = delete(file);
            }
            remove_empty(&root, &to);
        }
        // What could not be deleted just now is left for the next clean-up.
        if ok || !to.exists() {
            r.unfinished.retain(|u| *u != (root.clone(), dir.clone()));
        }
    })
    .map_err(err)?;
    result.map(|done| (done, ok.then_some(to)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Sandbox;

    fn update(source: Source, id: &str, available: &str) -> Update {
        Update { id: id.into(), source, name: id.into(), installed: "1".into(), available: available.into(), per_user: false }
    }

    /// A store and a chosen folder of the test's own.
    fn setup(name: &str) -> (Sandbox, String) {
        let dir = Sandbox::new(&format!("downloads-{name}"));
        paths::TEST_STORE.with(|b| *b.borrow_mut() = Some(dir.dir("store")));
        let chosen = dir.dir("chosen").to_string_lossy().into_owned();
        (dir, chosen)
    }

    fn put(chosen: &str, dir: &str, file: &str) -> Entry {
        let root = prepare(chosen).unwrap();
        fs::create_dir_all(root.join(dir)).unwrap();
        fs::write(root.join(dir).join(file), "content").unwrap();
        let entry = entries_in(&root, Path::new(dir), "PIP:x", "2").into_iter().find(|e| e.file.ends_with(file)).unwrap();
        with_record(|r| r.files.push(entry.clone())).unwrap();
        entry
    }

    #[test]
    fn only_recorded_files_are_deleted_and_the_chosen_folder_stays() {
        let (_dir, chosen) = setup("only");
        let mine = put(&chosen, "a", "one.whl");
        let own = folder(&chosen).unwrap();
        fs::write(own.join("a").join("theirs.txt"), "x").unwrap();
        fs::write(Path::new(&chosen).join("photo.jpg"), "x").unwrap();
        assert_eq!(overview(&chosen).unwrap().files, 1);
        let out = clean(None).unwrap();
        assert_eq!((out.files, out.kept.len()), (1, 0));
        assert!(!mine.path().exists());
        assert!(own.join("a").join("theirs.txt").exists() && Path::new(&chosen).join("photo.jpg").exists());
        fs::remove_file(own.join("a").join("theirs.txt")).unwrap();
        put(&chosen, "a", "one.whl");
        clean(None).unwrap();
        assert!(!own.exists() && Path::new(&chosen).is_dir(), "empty folders of RID's own go, the user's stays");
    }

    #[test]
    fn recent_changed_and_open_files_are_kept() {
        let (_dir, chosen) = setup("recent");
        let entry = put(&chosen, "a", "one.whl");
        assert_eq!(clean(Some(7)).unwrap().files, 0);
        let open = File::open(entry.path()).unwrap();
        assert_eq!(clean(None).unwrap().kept[0].1, Kept::InUse);
        drop(open);
        assert_eq!(overview(&chosen).unwrap().files, 1, "tried again next time");
        fs::write(entry.path(), "something else").unwrap();
        assert_eq!(clean(None).unwrap().kept[0].1, Kept::Changed);
        assert!(entry.path().exists());
        assert!(clean(None).unwrap().kept.is_empty(), "the user's now");
    }

    #[test]
    fn a_junction_does_not_lead_the_clean_up_elsewhere() {
        let (dir, chosen) = setup("junction");
        let entry = put(&chosen, "a", "one.whl");
        let elsewhere = dir.0.join("elsewhere");
        fs::rename(entry.path().parent().unwrap(), &elsewhere).unwrap();
        let made = std::process::Command::new(crate::ops::system32("cmd.exe"))
            .args(["/c", "mklink", "/J"])
            .arg(entry.path().parent().unwrap())
            .arg(&elsewhere)
            .output()
            .unwrap();
        assert!(made.status.success());
        assert!(entry.unchanged(), "through the junction it looks the same");
        assert_eq!(clean(None).unwrap().kept[0].1, Kept::Changed);
        assert!(elsewhere.join("one.whl").exists());
    }

    #[test]
    fn a_forged_record_reaches_nothing_outside() {
        let (dir, chosen) = setup("forged");
        let entry = put(&chosen, "a", "one.whl");
        fs::write(dir.0.join("victim"), "content").unwrap();
        for (root, file) in [(entry.root.clone(), "..\\..\\victim"), (dir.0.clone(), "victim"), (entry.root.clone(), "")] {
            assert_eq!(delete(&Entry { root, file: file.into(), ..entry.clone() }), Err(Some(Kept::Changed)));
        }
        assert!(dir.0.join("victim").exists());
    }

    #[test]
    fn what_a_crash_left_goes_with_the_next_clean_up() {
        let (_dir, chosen) = setup("crash");
        let root = prepare(&chosen).unwrap();
        fs::create_dir_all(root.join("x").join("sub")).unwrap();
        fs::write(root.join("x").join("sub").join("half.msi"), "ha").unwrap();
        with_record(|r| r.unfinished.push((root.clone(), "x".into()))).unwrap();
        clean(Some(30)).unwrap();
        assert!(!root.join("x").exists());
        assert!(with_record(|r| r.unfinished.is_empty()).unwrap());
    }

    #[test]
    fn copies_are_offered_only_where_a_source_can_fetch_one() {
        assert!(save_line(&update(Source::Winget, "WINGET:7zip.7zip", "26.06"), &Route::default()).unwrap().contains("--version 26.06 --source winget"));
        assert!(save_line(&update(Source::Pip, "PIP:idna", "3.22"), &Route::default()).unwrap().contains("idna==3.22 --no-deps --only-binary :all:"));
        for (source, id, version) in [
            (Source::Npm, "NPM:x", "1"),
            (Source::Vcpkg, "VCPKG:fmt:x64-windows", "1"),
            (Source::Pip, "PIP:a&calc", "1"),
            (Source::Pip, "PIP:-r", "1"),
            (Source::Winget, "WINGET:A.B", "1.2\u{2026}"),
        ] {
            assert!(save_line(&update(source, id, version), &Route::default()).is_none(), "{id}");
        }
        assert_eq!(folder_name(&update(Source::Pip, "PIP:../..", "1")), "pip-.._..-1");
    }
}
