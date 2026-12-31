#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use webview2_com::Microsoft::Web::WebView2::Win32::{COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL, ICoreWebView2_19};
use windows_core::Interface;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use rid_core::inventory::{self, App, Inventory};
use rid_core::ops::{self, BatchInfo, Report};
use rid_core::procs::{self, Proc};
use rid_core::safety::Roots;
use rid_core::scan::{self, Leftover, Target};
use rid_core::paths::Scope;
use rid_core::worker::{self, Job};
use rid_core::proxy::Route;
use rid_core::{ai, classes, downloads, dropfiles, elevation, facts, icons, installer, links, orphans, owner, paths, proxy, rules, secrets, selfupdate, shell, startup, traced, uninstall, unlisted, updates, upgrade};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{Emitter, Manager};
use tauri_plugin_updater::UpdaterExt;
use tauri::http::{Response, StatusCode};

type CmdResult<T = ()> = Result<T, String>;

fn err(e: impl ToString) -> String {
    e.to_string()
}

#[derive(Default)]
struct AppState {
    /// The list as last shown. Removal works from this snapshot, because a program that has
    /// just been uninstalled is no longer in the registry but its leftovers still need its details.
    apps: Mutex<Vec<App>>,
    /// Programs an earlier list had and the current one does not: a list read while a removal is
    /// still being worked on must not take away the details it works from.
    gone: Mutex<Vec<App>>,
    /// Programs no list has, as last found in a folder. Their uninstallers are run from here: the window only
    /// names them.
    unlisted: Mutex<Vec<unlisted::Found>>,
    searching: AtomicBool,
    stop_search: AtomicBool,
    /// The change to the system being made now. One at a time: an update and an uninstall would fight
    /// over Windows Installer and over each other's files.
    activity: Mutex<Option<Activity>>,
    /// Stops the activity at hand. Set through `stop`, which names the activity it means.
    cancel: AtomicBool,
    /// Lets the update at hand finish and starts no other.
    stop_after: AtomicBool,
    /// The user chose to quit although something is running.
    quitting: AtomicBool,
    /// What the last check offered. Updates are installed from here: the window only names them.
    offered: Mutex<Vec<updates::Update>>,
    /// Administrator work: in this process when it is elevated, otherwise in a helper started through UAC.
    elevated: worker::Elevated,
    /// The list read while the window was still starting, for the first `list_apps`.
    prefetch: Mutex<Option<std::thread::JoinHandle<Inventory>>>,
    own_update: OwnUpdate,
    /// The newest size-measuring pass; older ones stop when they see a newer number.
    sizing: AtomicU64,
    smallest: Mutex<Smallest>,
}

type State<'a> = tauri::State<'a, AppState>;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Activity {
    Uninstall,
    Trace,
    Upgrade,
    /// Removing leftovers or entries, restoring, reverting an installation.
    Remove,
    /// RID replaces itself. Its download is not an activity: it changes nothing and may take its time.
    SelfUpdate,
}

/// RID's own update, from the check to the installation.
#[derive(Default)]
struct OwnUpdate {
    /// What the server offers, and the file of it that this edition can use.
    offer: Mutex<Option<(tauri_plugin_updater::Update, Option<selfupdate::Remote>)>>,
    /// Downloaded, and its signature checked.
    ready: Mutex<Option<Vec<u8>>>,
    downloading: AtomicBool,
    cancel: AtomicBool,
}

const BUSY: &str = "another task is still running";

/// Held while an activity runs.
struct Working<'a>(&'a AppState);

impl Drop for Working<'_> {
    fn drop(&mut self) {
        if let Ok(mut activity) = self.0.activity.lock() {
            *activity = None;
        }
    }
}

impl AppState {
    fn begin(&self, activity: Activity) -> CmdResult<Working<'_>> {
        let mut now = self.activity.lock().map_err(err)?;
        if now.is_some() {
            return Err(BUSY.into());
        }
        *now = Some(activity);
        self.cancel.store(false, Ordering::Relaxed);
        self.stop_after.store(false, Ordering::Relaxed);
        Ok(Working(self))
    }

    fn activity(&self) -> Option<Activity> {
        self.activity.lock().ok().and_then(|a| *a)
    }

    /// Stops `activity` if that is what runs; a late click never hits whatever came after it.
    fn stop(&self, activity: Activity) {
        let Ok(now) = self.activity.lock() else { return };
        if *now == Some(activity) {
            self.cancel.store(true, Ordering::Relaxed);
            self.elevated.cancel();
        }
    }
}

fn known(state: &AppState, ids: &[String]) -> CmdResult<Vec<App>> {
    let found: CmdResult<Vec<App>> = {
        let apps = state.apps.lock().map_err(err)?;
        let gone = state.gone.lock().map_err(err)?;
        let unlisted = state.unlisted.lock().map_err(err)?;
        ids.iter()
            .map(|id| apps.iter().chain(gone.iter()).chain(unlisted.iter().map(|f| &f.app)).find(|a| &a.id == id).cloned().ok_or_else(|| format!("unknown program: {id}")))
            .collect()
    };
    // The list is shown before Windows Installer's locations are known; work on a program needs them.
    let mut found = found?;
    inventory::complete(&mut found);
    Ok(found)
}

#[tauri::command(async)]
fn list_apps(state: State) -> CmdResult<Inventory> {
    let prefetched = state.prefetch.lock().map_err(err)?.take().and_then(|reader| reader.join().ok());
    let mut inv = prefetched.unwrap_or_else(|| {
        inventory::warm_up();
        inventory::list()
    });
    for record in traced::list() {
        match inv.apps.iter_mut().find(|a| a.id == record.app_id) {
            Some(app) => app.traced = true,
            // An installation that registered no uninstall entry: listed from its recording alone.
            None if record.app_id.starts_with("TRACE:") => {
                inv.apps.push(App { id: record.app_id, name: record.name, traced: true, ..App::default() });
            }
            None => {}
        }
    }
    inv.apps.sort_by_cached_key(|a| a.name.to_lowercase());
    let mut apps = state.apps.lock().map_err(err)?;
    let before = std::mem::replace(&mut *apps, inv.apps.clone());
    let mut gone = state.gone.lock().map_err(err)?;
    gone.retain(|g| !before.iter().any(|b| b.id == g.id));
    gone.extend(before.into_iter().filter(|b| !inv.apps.iter().any(|a| a.id == b.id)));
    Ok(inv)
}

/// Install locations only Windows Installer's component table knows, as (id, folder). Reading
/// that table takes seconds, so the window shows the list first and asks for these afterwards.
#[tauri::command(async)]
fn msi_locations(state: State) -> CmdResult<Vec<(String, String)>> {
    let mut apps: Vec<App> =
        state.apps.lock().map_err(err)?.iter().filter(|a| a.is_msi && a.install_location.is_empty()).cloned().collect();
    inventory::complete(&mut apps);
    let found: Vec<(String, String)> =
        apps.into_iter().filter(|a| !a.install_location.is_empty()).map(|a| (a.id, a.install_location)).collect();
    let mut shown = state.apps.lock().map_err(err)?;
    for (id, folder) in &found {
        if let Some(app) = shown.iter_mut().find(|a| &a.id == id && a.install_location.is_empty()) {
            app.install_location = folder.clone();
        }
    }
    Ok(found)
}

/// Measures the folders of `items` (id, folder) on several threads, reporting each as a
/// `dir-size` event the moment it is known. A call with a higher `pass` stops this one.
#[tauri::command(async)]
fn dir_sizes(app: tauri::AppHandle, state: State, pass: u64, items: Vec<(String, String)>) {
    let newest = &state.sizing;
    newest.fetch_max(pass, Ordering::Relaxed);
    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8);
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                while let Some((id, folder)) = items.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if newest.load(Ordering::Relaxed) > pass {
                        break;
                    }
                    let _ = app.emit("dir-size", (id, paths::dir_size_kb(Path::new(folder))));
                }
            });
        }
    });
}

#[derive(Serialize)]
struct TraceResult {
    items: Vec<Target>,
    /// Events Windows could not deliver. Non-zero means the recording is incomplete.
    dropped: u32,
    /// Registry keys written to the settings of the administrator who approved the setup; not recorded.
    other_account: u32,
    /// Programs that appeared in the installed list during the recording.
    new_apps: Vec<App>,
}

/// Runs a setup file under the tracer (which needs administrator rights). Events are streamed to the
/// window as `trace-event`; the recording stays with the administrator side until it is saved or reverted.
#[tauri::command(async)]
fn trace_run(app: tauri::AppHandle, state: State, path: String, arguments: String) -> CmdResult<TraceResult> {
    if path.contains('"') || path.chars().any(char::is_control) {
        return Err("invalid setup file path".into());
    }
    if !Path::new(&path).is_file() {
        return Err(format!("no such file: {path}"));
    }
    let _working = state.begin(Activity::Trace)?;
    let is_msi = Path::new(&path).extension().is_some_and(|x| x.eq_ignore_ascii_case("msi"));
    let command = match is_msi {
        true => format!("msiexec.exe /i \"{path}\" {arguments}"),
        false => format!("\"{path}\" {arguments}"),
    };
    let before: Vec<String> = inventory::list().apps.into_iter().map(|a| a.id).collect();
    let done: worker::TraceDone = state.elevated.run(Job::TraceRun { command: command.trim().to_string() }, &mut |event| {
        let _ = app.emit("trace-event", event);
    })?;
    let new_apps = inventory::list().apps.into_iter().filter(|a| !before.contains(&a.id)).collect();
    Ok(TraceResult { items: done.items, dropped: done.dropped, other_account: done.other_account, new_apps })
}

/// Keeps the last recording: for `app_id`, or as a list entry of its own named `custom_name`.
#[tauri::command(async)]
fn trace_save(state: State, app_id: Option<String>, custom_name: Option<String>, dependents: Vec<String>, append: bool) -> CmdResult {
    state.elevated.run(Job::TraceSave { app_id, custom_name, dependents, append }, &mut |_| {})
}

/// Undoes the installation just recorded: removes everything it created.
#[tauri::command(async)]
fn trace_revert(state: State) -> CmdResult<Report> {
    let _working = state.begin(Activity::Remove)?;
    state.elevated.run(Job::TraceRevert, &mut |_| {})
}

#[tauri::command(async)]
fn trace_get(id: String) -> Option<traced::Record> {
    traced::load(&id)
}

#[tauri::command(async)]
fn trace_forget(state: State, id: String) -> CmdResult {
    if traced::load(&id).is_none() {
        return Ok(());
    }
    state.elevated.run(Job::TraceForget { app_id: id }, &mut |_| {})
}

#[derive(Serialize, Clone)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Launch {
    /// `--trace <setup file>`
    Trace { path: String },
    /// `--uninstall-shortcut <file.lnk>`, or only paths: what was dropped on Rid's icon, which Explorer hands over
    /// that way. The window finds the programs, as for something dropped on it.
    Uninstall { paths: Vec<String> },
    /// `--startup`
    Startup,
    /// `--store-apps`
    StoreApps,
}

/// What this process was started for.
#[tauri::command(async)]
fn launch_request() -> Option<Launch> {
    launch(&std::env::args().skip(1).collect::<Vec<_>>())
}

/// What a command line asks for (Explorer's context menu and drops on the icon start Rid this way).
fn launch(args: &[String]) -> Option<Launch> {
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["--trace", path] => Some(Launch::Trace { path: path.into() }),
        ["--uninstall-shortcut", shortcut] => Some(Launch::Uninstall { paths: vec![shortcut.into()] }),
        ["--startup"] => Some(Launch::Startup),
        ["--store-apps"] => Some(Launch::StoreApps),
        [first, ..] if !first.starts_with('-') && args.iter().all(|a| Path::new(a).is_absolute()) => Some(Launch::Uninstall { paths: args.to_vec() }),
        _ => None,
    }
}

/// Which installed program each of `paths` belongs to. The paths are only looked at.
#[tauri::command(async)]
fn identify(state: State, paths: Vec<String>) -> CmdResult<Vec<owner::Identified>> {
    let mut apps = state.apps.lock().map_err(err)?.clone();
    inventory::complete(&mut apps);
    let roots = Roots::from_system();
    Ok(paths.iter().map(|path| owner::identify(Path::new(path), &apps, &roots)).collect())
}

#[tauri::command]
fn context_menu_enabled() -> bool {
    shell::context_menu_enabled()
}

/// Explorer's menu entries live under HKEY_LOCAL_MACHINE, for every user of the machine.
#[tauri::command(async)]
fn set_context_menu(state: State, enabled: bool, trace_label: String, uninstall_label: String) -> CmdResult {
    state.elevated.run(Job::ContextMenu { enabled, trace_label, uninstall_label }, &mut |_| {})
}

#[tauri::command]
fn open_folder(path: String) -> CmdResult {
    shell::open_folder(&path).map_err(err)
}

#[tauri::command]
fn open_url(url: String) -> CmdResult {
    shell::open_url(&url).map_err(err)
}

#[derive(Deserialize)]
#[serde(tag = "feature", rename_all = "snake_case")]
enum Question {
    Program { id: String },
    Startup { title: String, command: String, exe: String, company: String, source: String, status: String },
    Leftover { app_id: String, target: Target, evidence: String, size_kb: u64, documents: u32 },
}

/// Asks the server's model. What is sent is collected here, from the program's entry and folder.
#[tauri::command(async)]
fn ai_ask(state: State, question: Question, lang: String) -> CmdResult<ai::Answer> {
    let (feature, facts) = match &question {
        Question::Program { id } => ("program", facts::program(&known(&state, std::slice::from_ref(id))?[0])),
        Question::Startup { title, command, exe, company, source, status } => ("startup", facts::startup(title, command, exe, company, source, status)),
        Question::Leftover { app_id, target, evidence, size_kb, documents } => {
            let name = known(&state, std::slice::from_ref(app_id))?.remove(0).name;
            let (item, kind) = match target {
                Target::Dir { path } => (path.clone(), "dir"),
                Target::File { path } => (path.clone(), "file"),
                Target::RegKey { key } => (key.clone(), "registry key"),
                Target::RegValue { key, name } => (format!("{key} -> {name}"), "registry value"),
                Target::Service { name } => (name.clone(), "service"),
                Target::Task { path } => (path.clone(), "scheduled task"),
            };
            ("leftover", facts::leftover(&name, &item, kind, evidence, *size_kb, *documents))
        }
    };
    // A provider of the user's own, saved with the other preferences, takes the question away from the server.
    let provider = ai_provider();
    ai::ask(rid_core::SERVER, provider.as_ref(), feature, &lang, facts)
}

/// The user's own provider: address and model from the preferences, the key from Credential Manager
/// (or, until it could be moved there, from the preferences file of an older version).
fn ai_provider() -> Option<ai::Provider> {
    let saved = read_prefs();
    // Settings that cannot be read are still a wish for a provider of one's own: the question then fails
    // instead of going to the project's server.
    let mut provider = serde_json::from_value(saved.get("ai").cloned()?).unwrap_or(ai::Provider { enabled: Some(true), ..Default::default() });
    if let Ok(Some(key)) = secrets::get(secrets::AI_KEY) {
        provider.api_key = key;
    }
    Some(provider)
}

/// Whether a key for the user's own AI provider is stored. The key itself never goes back to the window.
#[tauri::command]
fn ai_key_saved() -> bool {
    matches!(secrets::get(secrets::AI_KEY), Ok(Some(key)) if !key.is_empty()) || legacy_ai_key(&read_prefs()).is_some()
}

#[tauri::command]
fn ai_key_set(key: String) -> CmdResult {
    let key = key.trim();
    if key.is_empty() {
        return Err("the key is empty".into());
    }
    secrets::set(secrets::AI_KEY, key).map_err(err)?;
    strip_legacy_ai_key()
}

#[tauri::command]
fn ai_key_clear() -> CmdResult {
    secrets::delete(secrets::AI_KEY).map_err(err)?;
    strip_legacy_ai_key()
}

/// Why the provider cannot be used as entered, in the words `ai::ask` would use.
#[tauri::command]
fn ai_problem(base_url: String, model: String) -> Option<String> {
    ai::Provider { base_url, model, ..Default::default() }.problem().map(str::to_string)
}

/// The provider as entered in Preferences, not saved yet. A field left empty means the stored key, which is only
/// sent to the address it was stored for.
fn ai_draft(mut draft: ai::Provider) -> ai::Provider {
    if draft.api_key.trim().is_empty()
        && let Some(saved) = ai_provider().filter(|saved| draft.same_place(saved))
    {
        draft.api_key = saved.api_key;
    }
    draft
}

#[tauri::command(async)]
fn ai_models(provider: ai::Provider) -> CmdResult<ai::Models> {
    ai::models(&ai_draft(provider))
}

/// Asks one small question with the settings as entered.
#[tauri::command(async)]
fn ai_trial(provider: ai::Provider) -> CmdResult<ai::Trial> {
    ai::trial(&ai_draft(provider))
}

#[tauri::command]
fn clipboard_text() -> String {
    shell::clipboard_text()
}

#[tauri::command]
fn app_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[derive(Serialize)]
struct Release {
    version: String,
    notes: String,
    portable: bool,
    /// The server offers no file this edition could replace itself with: the user fetches it.
    manual: bool,
    /// It was tried before and did not work out, so it is not installed unasked.
    failed: bool,
}

/// The updater for this program's server. Whatever the server says, an installer is only
/// accepted when its signature matches the key built into the program (tauri.conf.json).
fn updater(app: &tauri::AppHandle) -> CmdResult<tauri_plugin_updater::Updater> {
    // Each check asks a URL of its own: a cache in front of the server, whose rules are not ours
    // to set, then cannot answer with a release it was told about earlier.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let endpoint = format!("{}/v1/update?t={now}", rid_core::SERVER).parse().map_err(err)?;
    // The plugin would hide the window before it starts the installer, and leave it hidden when Windows was
    // not allowed to; nothing here needs its clean-up.
    app.updater_builder().endpoints(vec![endpoint]).map_err(err)?.on_before_exit(|| {}).build().map_err(err)
}

/// The newer release the server offers, if any.
#[tauri::command]
async fn check_update(app: tauri::AppHandle) -> CmdResult<Option<Release>> {
    if rid_core::offline() {
        *app.state::<AppState>().own_update.offer.lock().map_err(err)? = None;
        return Ok(None);
    }
    let found = updater(&app)?.check().await.map_err(err)?;
    let state = app.state::<AppState>();
    let own = &state.own_update;
    let portable = paths::is_portable();
    let Some(update) = found else {
        *own.offer.lock().map_err(err)? = None;
        return Ok(None);
    };
    let remote = selfupdate::remote(&update.raw_json, portable);
    let release = Release {
        notes: update.body.clone().unwrap_or_default(),
        manual: remote.is_none(),
        failed: selfupdate::failed_version().is_some_and(|v| v == update.version),
        version: update.version.clone(),
        portable,
    };
    let mut offer = own.offer.lock().map_err(err)?;
    if offer.as_ref().is_none_or(|(_, before)| *before != remote) {
        *own.ready.lock().map_err(err)? = None;
    }
    *offer = Some((update, remote));
    Ok(Some(release))
}

/// Downloads the release last offered, or the rest of it, and checks its signature. Nothing is installed.
/// `update-progress` tells how far it is: bytes so far, and the total once it is known.
#[tauri::command(async)]
fn update_download(app: tauri::AppHandle, state: State) -> CmdResult {
    let own = &state.own_update;
    if own.ready.lock().map_err(err)?.is_some() {
        return Ok(());
    }
    if own.downloading.swap(true, Ordering::Relaxed) {
        return Err(BUSY.into());
    }
    own.cancel.store(false, Ordering::Relaxed);
    let result = (|| {
        let offer = own.offer.lock().map_err(err)?.clone();
        let (mut update, Some(remote)) = offer.ok_or(selfupdate::NETWORK)? else { return Err(selfupdate::NETWORK.to_string()) };
        let dir = selfupdate::folder().map_err(err)?;
        let mut last: Option<std::time::Instant> = None;
        let bytes = selfupdate::download(&remote, &dir, &own.cancel, &mut |done, total| {
            if last.is_none_or(|l| l.elapsed().as_millis() >= 100) || total == Some(done) {
                last = Some(std::time::Instant::now());
                let _ = app.emit("update-progress", (done, total));
            }
        })?;
        // The updater knows the installer's signature; this edition's file may be the other one.
        update.signature = remote.signature;
        if update.verify(&bytes).is_err() {
            selfupdate::discard(&dir);
            return Err(selfupdate::MISMATCH.to_string());
        }
        *own.ready.lock().map_err(err)? = Some(bytes);
        Ok(())
    })();
    own.downloading.store(false, Ordering::Relaxed);
    result
}

/// Stops the download; what has arrived is kept for the next time.
#[tauri::command]
fn update_stop(state: State) {
    state.own_update.cancel.store(true, Ordering::Relaxed);
}

/// Installs what was downloaded and ends this program: the installer, or the copy that replaces a portable
/// one, starts it again. `stuck_text` is for the copy to show should neither version be complete.
#[tauri::command(async)]
fn update_install(window: tauri::WebviewWindow, state: State, stuck_text: String) -> CmdResult {
    let _working = state.begin(Activity::SelfUpdate)?;
    let (update, _) = state.own_update.offer.lock().map_err(err)?.clone().ok_or(selfupdate::NETWORK)?;
    let mut ready = state.own_update.ready.lock().map_err(err)?;
    let bytes = ready.as_ref().ok_or(selfupdate::NETWORK)?;
    save_window(&window.as_ref().window());
    // The helper is this same program file, which could not be replaced while it runs.
    state.elevated.close();
    if paths::is_portable() {
        selfupdate::replace_with(bytes, &update.version, &stuck_text)?;
        window.app_handle().exit(0);
        return Ok(());
    }
    selfupdate::installer_starts(&update.version).map_err(err)?;
    // Checks the signature once more and does not come back when the installer has started.
    let failed = update.install(bytes);
    selfupdate::installer_did_not_start();
    if matches!(failed, Err(tauri_plugin_updater::Error::Minisign(_))) {
        *ready = None;
        return Err(selfupdate::MISMATCH.into());
    }
    Err("the installer was not started".into())
}

/// What became of an update, told once. Asked by the window when it works, which is what the copy that
/// replaced a portable program waits for.
#[tauri::command(async)]
fn update_outcome() -> Option<(selfupdate::Outcome, String)> {
    selfupdate::outcome()
}

#[tauri::command]
fn open_registry(key_path: String) -> CmdResult {
    shell::open_registry(&key_path).map_err(err)
}

#[tauri::command]
fn system_tool(name: String) -> CmdResult {
    shell::system_tool(&name).map_err(err)
}

#[tauri::command]
async fn installed_fonts() -> Result<Vec<rid_core::fonts::FontFamily>, String> {
    tauri::async_runtime::spawn_blocking(rid_core::fonts::installed).await.map_err(err)?.map_err(err)
}

fn prefs_file() -> PathBuf {
    paths::data_dir().join("preferences.json")
}

/// The preferences as stored, key included if an older version put one there.
fn read_prefs() -> Value {
    fs::read_to_string(prefs_file()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null)
}

/// Written beside the file and moved over it, so that a crash or a full disk never leaves half a file.
fn write_prefs(prefs: &Value) -> CmdResult {
    let file = prefs_file();
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir).map_err(err)?;
    }
    let partial = file.with_extension("json.partial");
    fs::write(&partial, serde_json::to_vec_pretty(prefs).map_err(err)?).map_err(err)?;
    fs::rename(&partial, &file).map_err(err)
}

/// The key 0.2 and earlier kept in the preferences file.
fn legacy_ai_key(prefs: &Value) -> Option<String> {
    prefs.pointer("/ai/apiKey").and_then(Value::as_str).map(str::trim).filter(|k| !k.is_empty()).map(str::to_string)
}

fn without_ai_key(mut prefs: Value) -> Value {
    if let Some(ai) = prefs.get_mut("ai").and_then(Value::as_object_mut) {
        ai.remove("apiKey");
    }
    prefs
}

/// Drops the old copy of the key from the preferences file once Credential Manager has it, or the user removed it.
fn strip_legacy_ai_key() -> CmdResult {
    let saved = read_prefs();
    if legacy_ai_key(&saved).is_some() { write_prefs(&without_ai_key(saved)) } else { Ok(()) }
}

/// The preferences for the window. A key left in the file by an older version moves to Credential
/// Manager first; if that fails it stays where it is and keeps working, and is tried again next time.
#[tauri::command]
fn load_prefs() -> Value {
    let saved = read_prefs();
    if let Some(key) = legacy_ai_key(&saved) {
        let stored = match secrets::get(secrets::AI_KEY) {
            Ok(Some(_)) => true,
            Ok(None) => secrets::set(secrets::AI_KEY, &key).is_ok(),
            Err(_) => false,
        };
        if stored {
            let _ = write_prefs(&without_ai_key(saved.clone()));
        }
    }
    without_ai_key(saved)
}

#[tauri::command]
fn save_prefs(prefs: Value) -> CmdResult {
    let mut prefs = without_ai_key(prefs);
    // A key that could not be moved yet is kept, or saving any setting would lose it.
    if let Some(key) = legacy_ai_key(&read_prefs())
        && let Some(ai) = prefs.get_mut("ai").and_then(Value::as_object_mut)
    {
        ai.insert("apiKey".into(), Value::String(key));
    }
    write_prefs(&prefs)
}

#[tauri::command]
fn save_text_file(path: String, contents: String) -> CmdResult {
    // Only the exported program list is written this way; no other kind of file can be made through it.
    let html = std::path::Path::new(&path).extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm"));
    if !html {
        return Err("the list can only be saved as an .html file".into());
    }
    fs::write(path, contents).map_err(err)
}

#[derive(Serialize)]
struct RunResult {
    exit_code: u32,
    cancelled: bool,
    /// The program is still in the installed list: its uninstaller failed, was cancelled, or declined.
    still_installed: bool,
}

/// Looks through a folder, or the one a file is in, for programs that no list has. Only reads; `unlisted-progress`
/// tells how many folders and uninstallers there were so far.
#[tauri::command(async)]
fn unlisted_search(app: tauri::AppHandle, state: State, path: String, exclude: Vec<PathBuf>) -> CmdResult<unlisted::Report> {
    if state.searching.swap(true, Ordering::SeqCst) {
        return Err(BUSY.into());
    }
    state.stop_search.store(false, Ordering::Relaxed);
    let path = Path::new(&path);
    let root = if path.is_file() { path.parent().unwrap_or(path) } else { path };
    let installed = inventory::list_full().apps;
    let report = unlisted::search(root, &exclude, &installed, &Roots::from_system(), &state.stop_search, &|folders, found| {
        let _ = app.emit("unlisted-progress", (folders, found));
    });
    state.searching.store(false, Ordering::SeqCst);
    let report = report.map_err(err)?;
    *state.unlisted.lock().map_err(err)? = report.items.clone();
    Ok(report)
}

#[tauri::command]
fn unlisted_stop(state: State) {
    state.stop_search.store(true, Ordering::Relaxed);
}

/// Runs the uninstaller of a program found in a folder, if it still passes every check.
fn uninstall_unlisted(state: &AppState, window: &tauri::WebviewWindow, id: &str) -> CmdResult<RunResult> {
    let uninstaller = state.unlisted.lock().map_err(err)?.iter().find(|f| f.app.id == id).map(|f| PathBuf::from(&f.uninstaller));
    let uninstaller = uninstaller.ok_or_else(|| format!("unknown program: {id}"))?;
    let _working = state.begin(Activity::Uninstall)?;
    let now = unlisted::look_again(&uninstaller, &inventory::list_full().apps, &Roots::from_system());
    let Some(now) = now.filter(|f| f.blocked.is_none()) else {
        return Err("this program has changed since it was found".into());
    };
    if let Some(found) = state.unlisted.lock().map_err(err)?.iter_mut().find(|f| f.app.id == id) {
        *found = now.clone();
    }
    let parent = window.hwnd().map_or(0, |h| h.0 as isize);
    let outcome = unlisted::run(&now, parent, &state.cancel)?;
    Ok(RunResult { exit_code: outcome.exit_code, cancelled: outcome.cancelled, still_installed: uninstaller.exists() })
}

#[tauri::command(async)]
fn uninstall_run(window: tauri::WebviewWindow, state: State, id: String, modify: bool, quiet: bool) -> CmdResult<RunResult> {
    if id.starts_with(unlisted::PREFIX) {
        return uninstall_unlisted(&state, &window, &id);
    }
    let app = known(&state, std::slice::from_ref(&id))?.remove(0);
    let _working = state.begin(Activity::Uninstall)?;
    let elevated = || state.elevated.run::<uninstall::Outcome>(Job::Uninstall { app_id: id.clone(), modify, quiet }, &mut |_| {});
    let outcome = if !elevation::is_elevated() && worker::uninstall_needs_admin(&app, &Roots::from_system()) {
        elevated()?
    } else {
        let local = if modify { uninstall::modify(&app, &state.cancel) } else { uninstall::uninstall(&app, quiet, &state.cancel) };
        match local {
            Ok(outcome) => outcome,
            // ERROR_ELEVATION_REQUIRED: a per-user program whose uninstaller asks for an administrator all the same.
            Err(e) if e.raw_os_error() == Some(740) && !elevation::is_elevated() => elevated()?,
            Err(e) => return Err(err(e)),
        }
    };
    let still_installed = inventory::list().apps.iter().any(|a| a.id == id);
    Ok(RunResult { exit_code: outcome.exit_code, cancelled: outcome.cancelled, still_installed })
}

#[tauri::command]
fn cancel_task(state: State, activity: Activity) {
    state.stop(activity);
}

/// Stops what is running and closes the window, after the user was asked.
#[tauri::command(async)]
fn quit_anyway(window: tauri::WebviewWindow, state: State) -> CmdResult {
    if let Some(activity) = state.activity() {
        state.stop(activity);
    }
    let patience = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while state.activity().is_some() && std::time::Instant::now() < patience {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    state.quitting.store(true, Ordering::Relaxed);
    window.close().map_err(err)
}

/// For each program, whether it can be uninstalled without any window appearing.
#[tauri::command(async)]
fn quiet_support(state: State, ids: Vec<String>) -> CmdResult<Vec<bool>> {
    Ok(known(&state, &ids)?.iter().map(|a| uninstall::quiet_command(a).is_some()).collect())
}

/// Which installer built a program, for the details panel.
#[tauri::command(async)]
fn installer_of(state: State, id: String) -> CmdResult<Option<installer::Description>> {
    let app = known(&state, std::slice::from_ref(&id))?.remove(0);
    Ok(installer::of_program(&app.uninstall_string, app.is_msi))
}

/// Which installer built a setup file, and the arguments that make it run unattended.
#[tauri::command(async)]
fn installer_hint(path: String) -> installer::Description {
    installer::describe_file(&path)
}

#[derive(Serialize)]
struct UpdatesReport {
    updates: Vec<updates::Update>,
    sources: Vec<updates::SourceReport>,
    /// (program id, the update that belongs to it): what the program list shows.
    badges: Vec<(String, updates::Update)>,
    looks: Vec<(String, String)>,
    winget_direct: bool,
}

/// (update id, id of the program whose icon stands for it)
fn looks(programs: &updates::Programs, found: &[updates::Update]) -> Vec<(String, String)> {
    found.iter().filter_map(|u| Some((u.id.clone(), programs.like(u)?.id.clone()))).collect()
}

/// Checks every package manager. Each source is reported as it answers, so the window can
/// fill in while pip is still thinking.
#[tauri::command(async)]
fn updates_list(app: tauri::AppHandle, state: State) -> CmdResult<UpdatesReport> {
    let apps = state.apps.lock().map_err(err)?.clone();
    let programs = updates::Programs::new(&apps);
    let route = update_route()?;
    let found = updates::list_with(&route, |report, list| {
        // The window shows these at once, so they can be chosen while other sources are still being asked.
        if let Ok(mut offered) = state.offered.lock() {
            offered.retain(|u| u.source != report.source);
            offered.extend_from_slice(list);
        }
        let _ = app.emit("updates-source", (report, list, looks(&programs, list)));
    });
    // The program list may have been read, or read again, in the meantime.
    let apps = state.apps.lock().map_err(err)?.clone();
    let badges = updates::badges(&apps, &found.updates);
    let looks = looks(&updates::Programs::new(&apps), &found.updates);
    *state.offered.lock().map_err(err)? = found.updates.clone();
    // Entered by hand, but WinGet may not be told: it went the way it always goes.
    let winget_direct = !route.covers_winget() && found.answered(inventory::Source::Winget);
    Ok(UpdatesReport { updates: found.updates, sources: found.sources, badges, looks, winget_direct })
}

#[derive(Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum UpgradeState {
    Done,
    /// Looked at again before a retry: nothing left to update.
    Current,
    Failed,
    Cancelled,
    NotRun,
}

#[derive(Serialize, Clone)]
struct UpgradeResult {
    id: String,
    state: UpgradeState,
    exit_code: Option<u32>,
    reboot: bool,
    advice: Option<upgrade::Advice>,
    message: String,
    /// Where a copy was saved.
    folder: Option<String>,
}

impl UpgradeResult {
    fn new(id: &str) -> UpgradeResult {
        UpgradeResult { id: id.into(), state: UpgradeState::Failed, exit_code: None, reboot: false, advice: None, message: String::new(), folder: None }
    }

    fn set(&mut self, done: &upgrade::Done) {
        self.state = match () {
            _ if done.cancelled => UpgradeState::Cancelled,
            _ if done.ok => UpgradeState::Done,
            _ => UpgradeState::Failed,
        };
        (self.exit_code, self.reboot, self.advice) = (Some(done.exit_code), done.reboot, done.advice);
    }
}

/// What the window hears as `upgrade-event` while updates are installed.
#[derive(Serialize, Clone)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum UpgradeEvent {
    Start {
        id: String,
    },
    Output {
        id: String,
        #[serde(flatten)]
        output: upgrade::Output,
    },
    End(UpgradeResult),
}

/// The proxy for updates as saved in Preferences.
fn update_route() -> CmdResult<Route> {
    let settings = proxy_settings();
    let password = if settings.username.is_empty() { String::new() } else { secrets::get(secrets::PROXY_PASSWORD).map_err(err)?.unwrap_or_default() };
    Route::open(&settings, &password)
}

fn proxy_settings() -> proxy::Settings {
    read_prefs().get("proxy").cloned().and_then(|p| serde_json::from_value(p).ok()).unwrap_or_default()
}

/// How many packages are worked on at once.
fn update_lanes() -> usize {
    let prefs = read_prefs();
    let on = prefs.get("parallelUpdates").and_then(Value::as_bool).unwrap_or(false);
    let count = prefs.get("parallelCount").and_then(Value::as_u64).unwrap_or(3);
    if on { count.clamp(2, 6) as usize } else { 1 }
}

/// Which updates may not run beside each other. WinGet waits for Windows Installer by itself; the others share
/// a folder or a lock per tool, and administrator work goes through one helper.
fn alone_with(update: &updates::Update, programs: &[App]) -> Option<&'static str> {
    use inventory::Source;
    if worker::upgrade_needs_admin(update, programs) {
        return Some("administrator");
    }
    Some(match update.source {
        Source::Winget => return None,
        Source::Scoop => "scoop",
        Source::Npm => "npm",
        Source::Pip => "pip",
        Source::Cargo => "cargo",
        Source::Dotnet => "dotnet",
        Source::Vcpkg => "vcpkg",
        _ => "other",
    })
}

/// Works through `ids` on `lanes` threads, in order. Of those with the same key only one runs at a time;
/// the others are passed over until it is done.
fn in_lanes(ids: Vec<String>, lanes: usize, key: impl Fn(&str) -> Option<&'static str> + Sync, work: impl Fn(&str) + Sync) {
    let queue = Mutex::new((ids, HashSet::<&'static str>::new()));
    let freed = std::sync::Condvar::new();
    std::thread::scope(|scope| {
        for _ in 0..lanes.max(1) {
            scope.spawn(|| {
                let mut now = queue.lock().unwrap_or_else(|e| e.into_inner());
                while !now.0.is_empty() {
                    let next = now.0.iter().position(|id| key(id).is_none_or(|k| !now.1.contains(k)));
                    let Some(at) = next else {
                        now = freed.wait(now).unwrap_or_else(|e| e.into_inner());
                        continue;
                    };
                    let id = now.0.remove(at);
                    let taken = key(&id);
                    now.1.extend(taken);
                    drop(now);
                    work(&id);
                    now = queue.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(k) = taken {
                        now.1.remove(k);
                    }
                    freed.notify_all();
                }
            });
        }
    });
}

/// WinGet starts an installer while another one is at work only for some kinds, and says so: it is asked
/// again until its turn has come.
fn upgrade_in_turn(update: &updates::Update, route: &Route, cancel: &AtomicBool, output: &mut dyn FnMut(upgrade::Output)) -> CmdResult<upgrade::Done> {
    let begun = std::time::Instant::now();
    loop {
        let done = upgrade::run(update, route, cancel, output)?;
        if done.advice != Some(upgrade::Advice::InstallerBusy) || cancel.load(Ordering::Relaxed) || begun.elapsed().as_secs() > 15 * 60 {
            return Ok(done);
        }
        output(upgrade::Output { phase: Some(upgrade::Phase::Queued), ..Default::default() });
        for _ in 0..80 {
            if cancel.load(Ordering::Relaxed) {
                return Ok(upgrade::Done { cancelled: true, advice: None, ..done });
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        output(upgrade::Output { phase: Some(upgrade::Phase::Preparing), ..Default::default() });
    }
}

/// Installs the updates named by `ids` as the last check offered them, one after another or a few at a time.
/// A `retry` first asks their package managers again, so that what has been updated meanwhile is left alone.
#[tauri::command(async)]
fn upgrade_run(app: tauri::AppHandle, state: State, ids: Vec<String>, retry: bool) -> CmdResult {
    let _working = state.begin(Activity::Upgrade)?;
    let route = update_route()?;
    let tell = |event: UpgradeEvent| {
        let _ = app.emit("upgrade-event", event);
    };
    let wanted: HashSet<&str> = ids.iter().map(String::as_str).collect();
    let known: HashMap<String, updates::Update> =
        state.offered.lock().map_err(err)?.iter().filter(|u| wanted.contains(u.id.as_str())).map(|u| (u.id.clone(), u.clone())).collect();
    let mut again = None;
    let mut offered = known.clone();
    if retry {
        let sources: Vec<inventory::Source> = known.values().map(|u| u.source).collect();
        let found = updates::check(Some(&sources), &route, |_, _| {});
        let mut all = state.offered.lock().map_err(err)?;
        all.retain(|u| !found.answered(u.source));
        all.extend(found.updates.iter().cloned());
        offered = found.updates.iter().map(|u| (u.id.clone(), u.clone())).collect();
        again = Some(found);
    }
    let declined = AtomicBool::new(false);
    let programs = worker::programs_for_upgrades();
    let work = |id: &str| {
        let mut result = UpgradeResult::new(id);
        if state.cancel.load(Ordering::Relaxed) || state.stop_after.load(Ordering::Relaxed) {
            result.state = UpgradeState::NotRun;
        } else if let Some(update) = offered.get(id) {
            let needs_admin = worker::upgrade_needs_admin(update, &programs) && !elevation::is_elevated();
            if needs_admin && declined.load(Ordering::Relaxed) {
                // Asked once and refused; asking again for every package would not be an answer.
                result.state = UpgradeState::NotRun;
                result.message = worker::DECLINED.into();
            } else {
                tell(UpgradeEvent::Start { id: id.into() });
                let mut output = |output: upgrade::Output| tell(UpgradeEvent::Output { id: id.into(), output });
                let outcome = if needs_admin {
                    state.elevated.run::<upgrade::Done>(Job::Upgrade { update: update.clone(), via: route.via() }, &mut |event| {
                        // Cancelled while the UAC prompt was up: there was no job yet that could be told.
                        if state.cancel.load(Ordering::Relaxed) {
                            state.elevated.cancel();
                        }
                        if let Ok(o) = serde_json::from_value(event) {
                            output(o);
                        }
                    })
                } else {
                    upgrade_in_turn(update, &route, &state.cancel, &mut output)
                };
                match outcome {
                    Ok(done) => result.set(&done),
                    Err(e) => {
                        declined.fetch_or(e == worker::DECLINED, Ordering::Relaxed);
                        result.message = e;
                    }
                }
            }
        } else if known.get(id).zip(again.as_ref()).is_some_and(|(u, found)| found.answered(u.source)) {
            result.state = UpgradeState::Current;
        } else {
            result.message = "this update could not be found again".into();
        }
        tell(UpgradeEvent::End(result));
    };
    in_lanes(ids, update_lanes(), |id| offered.get(id).and_then(|u| alone_with(u, &programs)), work);
    // The installed versions have changed: read them again for the next list.
    inventory::warm_up();
    Ok(())
}

/// Saves a copy of the newer versions named by `ids` without installing them. Told and stopped like
/// `upgrade_run`, but a run of its own: a copy that fails says nothing about an update.
#[tauri::command(async)]
fn package_save(app: tauri::AppHandle, state: State, ids: Vec<String>, folder: String) -> CmdResult {
    let _working = state.begin(Activity::Upgrade)?;
    let route = update_route()?;
    let tell = |event: UpgradeEvent| {
        let _ = app.emit("upgrade-event", event);
    };
    let offered: HashMap<String, updates::Update> = state.offered.lock().map_err(err)?.iter().map(|u| (u.id.clone(), u.clone())).collect();
    downloads::clear_interrupted().map_err(err)?;
    // Each copy goes into a folder of its own, so any of them may run side by side.
    in_lanes(ids, update_lanes(), |_| None, |id| {
        let mut result = UpgradeResult::new(id);
        if state.cancel.load(Ordering::Relaxed) || state.stop_after.load(Ordering::Relaxed) {
            result.state = UpgradeState::NotRun;
        } else if let Some(update) = offered.get(id) {
            tell(UpgradeEvent::Start { id: id.into() });
            match downloads::save(update, &folder, &route, &state.cancel, &mut |output| tell(UpgradeEvent::Output { id: id.into(), output })) {
                Ok((done, at)) => {
                    result.set(&done);
                    result.folder = at.map(|p| p.to_string_lossy().into_owned());
                }
                Err(e) => result.message = e,
            }
        } else {
            result.message = "this update could not be found again".into();
        }
        tell(UpgradeEvent::End(result));
    });
    Ok(())
}

/// What Preferences shows about the proxy.
#[derive(Serialize)]
struct ProxyState {
    /// The one found in Windows.
    system: Option<String>,
    password_saved: bool,
    winget: proxy::WingetProxy,
}

#[tauri::command(async)]
fn proxy_state() -> ProxyState {
    let password_saved = matches!(secrets::get(secrets::PROXY_PASSWORD), Ok(Some(p)) if !p.is_empty());
    ProxyState { system: proxy::system().map(|found| found.server.address()), password_saved, winget: proxy::winget_state() }
}

/// An empty password removes the stored one.
#[tauri::command(async)]
fn proxy_password(password: String) -> CmdResult {
    if password.is_empty() { secrets::delete(secrets::PROXY_PASSWORD) } else { secrets::set(secrets::PROXY_PASSWORD, &password) }.map_err(err)
}

/// Tries the proxy as entered. Without a password the stored one is used, for the proxy and the name it was
/// stored for only.
#[tauri::command(async)]
fn proxy_trial(settings: proxy::Settings, password: String) -> CmdResult<proxy::Trial> {
    let saved = proxy_settings();
    let same = saved.host == settings.host && saved.port == settings.port && saved.username == settings.username;
    let password = if password.is_empty() && same { secrets::get(secrets::PROXY_PASSWORD).map_err(err)?.unwrap_or_default() } else { password };
    proxy::trial(&settings, &password)
}

/// Lets WinGet be told a proxy, which an administrator has to agree to. Returns what WinGet says afterwards.
#[tauri::command(async)]
fn winget_proxy(state: State, allowed: bool) -> CmdResult<proxy::WingetProxy> {
    let _working = state.begin(Activity::Remove)?;
    state.elevated.run::<Value>(Job::WingetProxy { allowed }, &mut |_| {})?;
    Ok(proxy::winget_state())
}

/// Whether downloads can be kept below this folder.
#[tauri::command(async)]
fn downloads_check(folder: String) -> CmdResult {
    downloads::check(&folder).map_err(err)
}

#[tauri::command(async)]
fn downloads_overview(folder: String) -> CmdResult<downloads::Overview> {
    downloads::overview(&folder).map_err(err)
}

/// Deletes what RID downloaded: all of it, or what is older than `days`. Not while something is being downloaded.
#[tauri::command(async)]
fn downloads_clean(state: State, days: Option<u64>) -> CmdResult<downloads::Cleaned> {
    let _working = state.begin(Activity::Remove)?;
    downloads::clean(days).map_err(err)
}

/// Starts no further update; `now` also ends the one at hand.
#[tauri::command]
fn upgrade_stop(state: State, now: bool) {
    if state.activity() == Some(Activity::Upgrade) {
        state.stop_after.store(true, Ordering::Relaxed);
        if now {
            state.stop(Activity::Upgrade);
        }
    }
}

/// The packages vcpkg would rebuild for these updates, to be shown before anything is done.
#[tauri::command(async)]
fn vcpkg_plan(state: State, ids: Vec<String>) -> CmdResult<Vec<String>> {
    let chosen: Vec<updates::Update> = state.offered.lock().map_err(err)?.iter().filter(|u| ids.contains(&u.id)).cloned().collect();
    updates::vcpkg_plan(&chosen)
}

#[derive(Serialize)]
struct Found {
    app_id: String,
    #[serde(flatten)]
    leftover: Leftover,
}

#[tauri::command(async)]
fn scan_leftovers(state: State, ids: Vec<String>) -> CmdResult<Vec<Found>> {
    let apps = known(&state, &ids)?;
    let installed = inventory::list_full().apps;
    let roots = Roots::from_system();
    let removing: Vec<&str> = ids.iter().map(String::as_str).collect();
    let others = scan::other_program_dirs(&removing, &installed);
    let mut found: Vec<Found> = Vec::new();
    for app in &apps {
        // What the install recording proves comes first; the search by name and location
        // only adds what the recording does not already cover.
        let recorded = traced::load(&app.id).map(|r| scan::traced(&r.items, &roots, &others)).unwrap_or_default();
        let searched = if app.id.starts_with("TRACE:") { Vec::new() } else { scan::scan(app, &installed, &roots) };
        // Package managers keep to their own folders; rules are for ordinary programs. The name of a program no
        // list has may be that of a folder, which is nobody else's business.
        let ordinary = !["TRACE:", "SCOOP:", "CHOCO:", unlisted::PREFIX].iter().any(|p| app.id.starts_with(p));
        let nominated = if ordinary { rules::leftovers(&rules::fetch(rid_core::SERVER, app), &roots, &others) } else { Vec::new() };
        for leftover in recorded.into_iter().chain(searched).chain(nominated) {
            // Two programs of one batch can point at the same item; it is listed once.
            if !found.iter().any(|f| scan::covered_by(&leftover.target, &f.leftover.target)) {
                found.push(Found { app_id: app.id.clone(), leftover });
            }
        }
    }
    Ok(found)
}

#[tauri::command(async)]
fn processes(state: State, ids: Vec<String>) -> CmdResult<Vec<Proc>> {
    let installed = inventory::list_full().apps;
    let roots = Roots::from_system();
    Ok(known(&state, &ids)?
        .iter()
        .filter_map(|app| scan::program_folder(app, &installed, &roots))
        .flat_map(|dir| procs::running_in(&dir))
        .collect())
}

#[tauri::command(async)]
fn kill_processes(state: State, ids: Vec<String>, pids: Vec<u32>) -> CmdResult<Vec<String>> {
    let installed = inventory::list_full().apps;
    let roots = Roots::from_system();
    let dirs: Vec<_> =
        known(&state, &ids)?.iter().filter_map(|app| scan::program_folder(app, &installed, &roots)).collect();
    // Each pid is re-checked against the programs' folders; a pid from anywhere else is refused.
    let refused: Vec<u32> = pids.iter().copied().filter(|&pid| !dirs.iter().any(|dir| procs::kill(pid, dir).is_ok())).collect();
    if refused.is_empty() {
        return Ok(Vec::new());
    }
    // Processes of another account, or elevated ones: the administrator side checks and ends them.
    let still_running: Vec<u32> = refused.into_iter().filter(|&pid| dirs.iter().any(|dir| procs::running_in(dir).iter().any(|p| p.pid == pid))).collect();
    // It only knows listed programs.
    let unknown_there = ids.iter().all(|id| id.starts_with(unlisted::PREFIX));
    if still_running.is_empty() || unknown_there || elevation::is_elevated() {
        return Ok(still_running.iter().map(|pid| format!("{pid}: could not be terminated")).collect());
    }
    state.elevated.run(Job::Kill { app_ids: ids, pids: still_running }, &mut |_| {})
}

/// Removes `targets`: what lies in the user's own profile and `HKEY_CURRENT_USER` here, into the user's
/// store; the rest with administrator rights, into the machine store. One report for both, in the order of
/// `targets`.
fn remove(state: &AppState, label: &str, ids: &[String], apps: &[App], targets: &[Target], permanent: bool) -> CmdResult<Report> {
    let roots = Roots::from_system();
    let (mine, machine) = if elevation::is_elevated() { (Vec::new(), targets.to_vec()) } else { ops::split_by_scope(targets, &roots) };
    let user_report = if mine.is_empty() {
        None
    } else {
        let installed = inventory::list_full().apps;
        let removing: Vec<&str> = ids.iter().map(String::as_str).collect();
        let others = scan::other_program_dirs(&removing, &installed);
        // Keys this program's recording or its rules name get the wider key check; from the cache only, so
        // that what may be removed is exactly what the scan could have offered.
        let mut keys = worker::recorded_keys(ids);
        keys.extend(apps.iter().flat_map(|a| rules::keys(&rules::cached(a))));
        keys.extend(classes::proven(&mine, &scan::known_folders(apps, &roots, &others), &roots, &others));
        let mut report = ops::remove_in(Scope::User, label, &mine, &roots, &others, &keys).map_err(err)?;
        if permanent {
            ops::make_permanent(&mut report);
        }
        Some(report)
    };
    // The administrator side also drops the recordings of programs that are now gone; with no machine items
    // it is only asked when there is such a recording.
    let gone_with_record = || {
        let installed = inventory::list().apps;
        ids.iter().any(|id| !installed.iter().any(|a| &a.id == id) && traced::load(id).is_some())
    };
    let machine_report = if !machine.is_empty() || gone_with_record() {
        let job = Job::Remove {
            label: label.into(),
            ids: ids.to_vec(),
            rule_names: apps.iter().filter(|a| !a.id.starts_with(unlisted::PREFIX)).map(|a| a.name.clone()).collect(),
            folders: scan::known_folders(apps, &roots, &[]),
            targets: machine,
            permanent,
        };
        match state.elevated.run::<Report>(job, &mut |_| {}) {
            Ok(report) => Some(report),
            // What needed an administrator stays, and says why; what was the user's is done.
            Err(reason) => Some(Report {
                log: ops::split_by_scope(targets, &roots)
                    .1
                    .into_iter()
                    .map(|target| ops::LogEntry { target, ok: false, message: reason.clone() })
                    .collect(),
                ..Report::default()
            }),
        }
    } else {
        None
    };
    let (report, _) = ops::merge_reports(targets, user_report, machine_report);
    Ok(report)
}

#[tauri::command(async)]
fn remove_leftovers(state: State, label: String, ids: Vec<String>, targets: Vec<Target>, permanent: bool) -> CmdResult<Report> {
    let _working = state.begin(Activity::Remove)?;
    let apps = known(&state, &ids)?;
    remove(&state, &label, &ids, &apps, &targets, permanent)
}

/// Global leftover scan: no program is being removed, so every item must stand on its own
/// evidence and pass the same safety checks at removal time.
#[tauri::command(async)]
fn scan_orphans() -> CmdResult<orphans::Report> {
    let installed = inventory::list_full();
    Ok(orphans::scan(&installed.apps, &Roots::from_system()))
}

#[tauri::command(async)]
fn remove_orphans(state: State, targets: Vec<Target>, permanent: bool) -> CmdResult<Report> {
    let _working = state.begin(Activity::Remove)?;
    let roots = Roots::from_system();
    let (mine, machine) = if elevation::is_elevated() { (Vec::new(), targets.clone()) } else { ops::split_by_scope(&targets, &roots) };
    let user_report = if mine.is_empty() {
        None
    } else {
        let others = scan::other_program_dirs(&[], &inventory::list_full().apps);
        let mut report = ops::remove_in(Scope::User, "Leftover scan", &mine, &roots, &others, &[]).map_err(err)?;
        if permanent {
            ops::make_permanent(&mut report);
        }
        Some(report)
    };
    let machine_report = if machine.is_empty() {
        None
    } else {
        Some(state.elevated.run::<Report>(Job::RemoveOrphans { targets: machine.clone(), permanent }, &mut |_| {}).unwrap_or_else(|reason| Report {
            log: machine.into_iter().map(|target| ops::LogEntry { target, ok: false, message: reason.clone() }).collect(),
            ..Report::default()
        }))
    };
    Ok(ops::merge_reports(&targets, user_report, machine_report).0)
}

/// Removes only the entries from the installed-programs list, nothing else.
#[tauri::command(async)]
fn remove_entries(state: State, label: String, ids: Vec<String>) -> CmdResult<Report> {
    let _working = state.begin(Activity::Remove)?;
    let targets: Vec<Target> = known(&state, &ids)?
        .iter()
        .filter(|a| !a.reg_path.is_empty())
        .map(|a| Target::RegKey { key: a.reg_path.clone() })
        .collect();
    remove(&state, &label, &ids, &[], &targets, false)
}

#[tauri::command(async)]
fn quarantine_list() -> Vec<BatchInfo> {
    ops::list()
}

/// Whether work on batch `id` needs the administrator side.
fn batch_needs_admin(id: &str) -> CmdResult<bool> {
    let store = ops::Store::of(id).ok_or("invalid batch id")?;
    Ok(store.needs_admin() && !elevation::is_elevated())
}

#[tauri::command(async)]
fn quarantine_restore(state: State, id: String) -> CmdResult<Vec<String>> {
    let _working = state.begin(Activity::Remove)?;
    if batch_needs_admin(&id)? {
        return state.elevated.run(Job::Restore { batch: id }, &mut |_| {});
    }
    ops::restore(&id).map_err(err)
}

/// Returns the files that are in use and will be deleted at the next restart.
#[tauri::command(async)]
fn quarantine_purge(state: State, id: String) -> CmdResult<Vec<String>> {
    if batch_needs_admin(&id)? {
        return state.elevated.run(Job::Purge { batch: id }, &mut |_| {});
    }
    ops::purge(&id).map_err(err)
}

/// Drops quarantine batches older than `days`. The retention period is the user's choice, so the window
/// asks for this once its preferences are loaded. The user's own batches go now; the machine's whenever
/// administrator rights are at hand anyway (no UAC prompt just for housekeeping).
#[tauri::command(async)]
fn quarantine_purge_old(state: State, days: Option<u64>) -> usize {
    state.elevated.set_keep_days(days);
    let Some(days) = days else { return 0 };
    let mut dropped = ops::purge_older_than(days);
    if state.elevated.connected() {
        dropped += state.elevated.run::<usize>(Job::PurgeExpired { days }, &mut |_| {}).unwrap_or(0);
    }
    dropped
}

#[tauri::command(async)]
fn startup_list(state: State) -> CmdResult<Vec<startup::Item>> {
    let mut items = startup::list(&Roots::from_system());
    // Store tasks are keyed by package family (`Name_PublisherId`); show the app's display name.
    let apps = state.apps.lock().map_err(err)?;
    for item in items.iter_mut().filter(|i| i.source == startup::Source::StoreApp) {
        let family = item.name.split('\\').next().unwrap_or_default();
        let Some((name, publisher_id)) = family.rsplit_once('_') else { continue };
        let full_name = |a: &App| a.id.strip_prefix("APPX:").map(str::to_owned);
        if let Some(app) = apps.iter().find(|a| {
            full_name(a).is_some_and(|f| f.starts_with(&format!("{name}_")) && f.ends_with(&format!("_{publisher_id}")))
        }) {
            item.title = app.name.clone();
            // A Store task names no program file; the app's logo is shown as its icon instead.
            item.exe = app.icon.clone();
            item.company = app.publisher.clone();
        }
    }
    Ok(items)
}

#[tauri::command(async)]
fn startup_set_enabled(state: State, source: startup::Source, name: String, enabled: bool) -> CmdResult {
    if worker::startup_needs_admin(source) && !elevation::is_elevated() {
        return state.elevated.run(Job::StartupEnable { source, name, enabled }, &mut |_| {});
    }
    startup::set_enabled(source, &name, enabled, &Roots::from_system()).map_err(err)
}

#[tauri::command(async)]
fn startup_delete(state: State, source: startup::Source, name: String) -> CmdResult {
    if worker::startup_needs_admin(source) && !elevation::is_elevated() {
        return state.elevated.run(Job::StartupDelete { source, name }, &mut |_| {});
    }
    startup::delete(source, &name, &Roots::from_system()).map_err(err)
}

#[tauri::command(async)]
fn startup_add(state: State, to: startup::AddTo, name: String, exe: String, arguments: String) -> CmdResult {
    if worker::startup_add_needs_admin(to) && !elevation::is_elevated() {
        return state.elevated.run(Job::StartupAdd { to, name, exe, arguments }, &mut |_| {});
    }
    startup::add(to, &name, &exe, &arguments, &Roots::from_system()).map_err(err)
}

/// The UI asks for `icon://localhost/<hex of the UTF-8 icon source>`.
fn icon_response(path: &str) -> Response<Vec<u8>> {
    let bytes = path.trim_start_matches('/').as_bytes();
    let source: Option<String> = bytes
        .chunks(2)
        .map(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok())
        .collect::<Option<Vec<u8>>>()
        .and_then(|b| String::from_utf8(b).ok());
    let response = match source.as_deref().and_then(icons::load) {
        Some((mime, image)) => Response::builder()
            .header("Content-Type", mime)
            .header("Cache-Control", "max-age=86400")
            .body(image),
        None => Response::builder().status(StatusCode::NOT_FOUND).body(Vec::new()),
    };
    response.expect("static headers are valid")
}

#[derive(Serialize, Deserialize)]
struct WindowPlace {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    maximized: bool,
}

fn window_file() -> PathBuf {
    paths::data_dir().join("window.json")
}

fn saved_place() -> Option<WindowPlace> {
    serde_json::from_slice(&fs::read(window_file()).ok()?).ok()
}

/// The smallest size the window may have. It grows with the interface zoom, or the page would have
/// less room than its layout needs.
struct Smallest {
    zoom: f64,
    /// What the window was last told; at first the size in tauri.conf.json.
    applied: Option<(f64, f64)>,
}

impl Default for Smallest {
    fn default() -> Self {
        Smallest { zoom: 1.0, applied: None }
    }
}

/// `base` at `zoom`, but never more than the `screen` has room for. A smaller zoom keeps `base`.
fn smallest_size(base: (f64, f64), zoom: f64, screen: (f64, f64)) -> (f64, f64) {
    let side = |base: f64, screen: f64| (base * zoom.max(1.0)).round().min(screen.floor()).max(base);
    (side(base.0, screen.0), side(base.1, screen.1))
}

/// Tells the window its smallest size if that has changed. Doing so ends the maximized state, so a maximized
/// or minimized window is told once it is back to normal, by the event for its new size.
fn fit_smallest(window: &tauri::Window) {
    if window.is_maximized().unwrap_or(true) || window.is_minimized().unwrap_or(true) {
        return;
    }
    let config = window.app_handle().config();
    let Some(base) = config.app.windows.first().and_then(|w| w.min_width.zip(w.min_height)) else { return };
    let (Ok(Some(monitor)), Ok(at), Ok(size), Ok(outer)) =
        (window.current_monitor(), window.outer_position(), window.inner_size(), window.outer_size())
    else {
        return;
    };
    let (scale, area) = (monitor.scale_factor(), *monitor.work_area());
    // The limits are for the page; the border around it needs room as well.
    let room = |area: u32, outer: u32, inner: u32| f64::from(area.saturating_sub(outer.saturating_sub(inner))) / scale;
    let screen = (room(area.size.width, outer.width, size.width), room(area.size.height, outer.height, size.height));
    let state = window.state::<AppState>();
    let (width, height) = {
        let Ok(mut smallest) = state.smallest.lock() else { return };
        let wanted = smallest_size(base, smallest.zoom, screen);
        if smallest.applied.unwrap_or(base) == wanted {
            return;
        }
        smallest.applied = Some(wanted);
        wanted
    };
    let _ = window.set_min_size(Some(tauri::LogicalSize::new(width, height)));
    // The limit only holds for dragging the border: a window that is too small now is made larger here,
    // and moved if it would reach past the edge of the screen.
    let grown = |min: f64, inner: u32| ((min * scale).round() as i32 - inner as i32).max(0);
    let (wider, taller) = (grown(width, size.width), grown(height, size.height));
    if (wider, taller) == (0, 0) {
        return;
    }
    let _ = window.set_size(tauri::PhysicalSize::new(size.width + wider as u32, size.height + taller as u32));
    let shift = |at: i32, length: u32, more: i32, start: i32, room: u32| {
        if more == 0 { at } else { at.min(start + room as i32 - length as i32 - more).max(start) }
    };
    let to = tauri::PhysicalPosition::new(
        shift(at.x, outer.width, wider, area.position.x, area.size.width),
        shift(at.y, outer.height, taller, area.position.y, area.size.height),
    );
    if to != at {
        let _ = window.set_position(to);
    }
}

/// Zooms the page, with room for it first.
#[tauri::command]
fn set_zoom(window: tauri::WebviewWindow, state: State, percent: f64) -> CmdResult {
    let zoom = percent.clamp(50.0, 300.0) / 100.0;
    state.smallest.lock().map_err(err)?.zoom = zoom;
    fit_smallest(&window.as_ref().window());
    window.set_zoom(zoom).map_err(err)
}

/// Puts the window where it was when it was last closed, unless no screen shows that place any more.
fn restore_window(window: &tauri::WebviewWindow) {
    let Some(place) = saved_place() else { return };
    let visible = window.available_monitors().unwrap_or_default().iter().any(|m| {
        let (origin, size) = (m.position(), m.size());
        // Enough of the title bar to grab the window by.
        (origin.x - place.width as i32 + 120..origin.x + size.width as i32 - 120).contains(&place.x)
            && (origin.y - 8..origin.y + size.height as i32 - 60).contains(&place.y)
    });
    if visible && place.width >= 300 && place.height >= 200 {
        let _ = window.set_size(tauri::PhysicalSize::new(place.width, place.height));
        let _ = window.set_position(tauri::PhysicalPosition::new(place.x, place.y));
    }
    fit_smallest(&window.as_ref().window());
    if place.maximized {
        let _ = window.maximize();
    }
}

fn save_window(window: &tauri::Window) {
    let maximized = window.is_maximized().unwrap_or(false);
    // A maximized or minimized window reports that state's rectangle; the one to come back to is the last normal one.
    let place = match (maximized || window.is_minimized().unwrap_or(false), saved_place(), window.outer_position(), window.inner_size()) {
        (true, Some(previous), ..) => WindowPlace { maximized, ..previous },
        (false, _, Ok(at), Ok(size)) => WindowPlace { x: at.x, y: at.y, width: size.width, height: size.height, maximized },
        _ => return,
    };
    if let Ok(json) = serde_json::to_vec(&place) {
        let _ = fs::create_dir_all(paths::data_dir()).and_then(|()| fs::write(window_file(), json));
    }
}

/// Up to 0.3.4 the program file was called rid-app.exe. The installer corrects its own shortcuts; the ones
/// each user made, on the taskbar above all, are corrected here.
fn follow_new_name() {
    let Ok(exe) = std::env::current_exe() else { return };
    let old = exe.with_file_name("rid-app.exe");
    if paths::is_portable() || exe == old || old.exists() {
        return;
    }
    let roots = Roots::from_system();
    let quick = roots.roaming.join(r"Microsoft\Internet Explorer\Quick Launch");
    let pinned = quick.join("User Pinned");
    let dirs = [pinned.join("TaskBar"), pinned.join("StartMenu"), quick, roots.desktops[0].clone(), roots.start_menus[0].clone()];
    links::repoint(&dirs, &old, &exe);
}

/// A minimized window shows nothing, so WebView2 is asked to give memory back until it is shown again.
/// Scripts keep running: work in progress goes on reporting.
fn rest_while_minimized(window: &tauri::Window) {
    static RESTING: AtomicBool = AtomicBool::new(false);
    let minimized = window.is_minimized().unwrap_or(false);
    if RESTING.swap(minimized, Ordering::Relaxed) == minimized {
        return;
    }
    let Some(webview) = window.app_handle().get_webview_window(window.label()) else { return };
    let _ = webview.with_webview(move |webview| {
        let level = if minimized { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW } else { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL };
        // An older runtime has no such setting; it then simply keeps what it holds.
        if let Ok(core) = unsafe { webview.controller().CoreWebView2() }.and_then(|core| core.cast::<ICoreWebView2_19>()) {
            let _ = unsafe { core.SetMemoryUsageTargetLevel(level) };
        }
    });
}

fn main() {
    // The elevated helper: no window, no single-instance hand-over; it only serves the window that started it.
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some(worker::SWITCH) {
        std::process::exit(worker::serve(&args[2..]));
    }
    // The copy of a portable program that replaces it with a newer version.
    if args.get(1).map(String::as_str) == Some(selfupdate::SWITCH) {
        std::process::exit(selfupdate::serve(&args[2..]));
    }
    if selfupdate::must_give_way() {
        return;
    }
    if tauri::webview_version().is_err() {
        rid_core::webview::tell_missing(read_prefs().get("lang").and_then(Value::as_str).unwrap_or_default());
        return;
    }
    if rid_core::paths::is_portable() {
        // The browser engine's profile stays beside the program too. Safe: no other thread exists yet.
        unsafe { std::env::set_var("WEBVIEW2_USER_DATA_FOLDER", rid_core::paths::data_dir().join("webview")) };
    }
    // A few workers, however many icons the list asks for: one thread per request would
    // mean hundreds of threads on a machine with many programs.
    let (icon_jobs, queue) = std::sync::mpsc::channel::<(String, tauri::UriSchemeResponder)>();
    let queue = std::sync::Arc::new(Mutex::new(queue));
    for _ in 0..4 {
        let queue = queue.clone();
        std::thread::spawn(move || {
            loop {
                let job = queue.lock().map(|q| q.recv());
                match job {
                    Ok(Ok((path, responder))) => responder.respond(icon_response(&path)),
                    _ => break,
                }
            }
        });
    }
    std::thread::spawn(follow_new_name);
    inventory::warm_up();
    let mut builder = tauri::Builder::default();
    // Starting Rid again hands the request to the window that is already open. Debug builds
    // skip this, so one can run beside the installed copy while developing.
    if !cfg!(debug_assertions) {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
            if let Some(request) = launch(args.get(1..).unwrap_or_default()) {
                let _ = app.emit("launch", request);
            }
        }));
    }
    builder
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_dialog::init())
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::Resized(_) | tauri::WindowEvent::ScaleFactorChanged { .. }) {
                fit_smallest(window);
                rest_while_minimized(window);
            }
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let state = window.state::<AppState>();
                if state.activity().is_some() && !state.quitting.load(Ordering::Relaxed) {
                    api.prevent_close();
                    let _ = window.emit("close-busy", ());
                    return;
                }
                save_window(window);
                state.elevated.close();
            }
        })
        .manage(AppState { prefetch: Mutex::new(Some(std::thread::spawn(inventory::list))), ..AppState::default() })
        .setup(|app| {
            // The window is created hidden and shown here in the theme's own colour, so
            // nothing white is on screen while the page loads.
            if let Some(window) = app.get_webview_window("main") {
                if let Ok(hwnd) = window.hwnd() {
                    app.state::<AppState>().elevated.set_parent(hwnd.0 as isize);
                    if elevation::is_elevated() {
                        let id = &app.config().identifier;
                        dropfiles::accept_hand_over(&format!("{id}-sic"), &format!("{id}-siw"));
                        let handle = app.handle().clone();
                        dropfiles::accept(hwnd.0 as isize, move |files| {
                            let _ = handle.emit("files-dropped", files);
                        });
                    }
                }
                let prefs = read_prefs();
                // The page asks for its zoom only once it has loaded; the window gets its size now.
                if let Some(percent) = prefs.get("zoom").and_then(Value::as_str).and_then(|z| z.parse::<f64>().ok())
                    && let Ok(mut smallest) = app.state::<AppState>().smallest.lock()
                {
                    smallest.zoom = percent.clamp(50.0, 300.0) / 100.0;
                }
                restore_window(&window);
                let (r, g, b) = theme_background(
                    prefs.get("theme").and_then(Value::as_str),
                    window.theme().is_ok_and(|t| t == tauri::Theme::Dark),
                );
                let _ = window.set_background_color(Some(tauri::window::Color(r, g, b, 255)));
                let _ = window.show();
            }
            Ok(())
        })
        .register_asynchronous_uri_scheme_protocol("icon", move |_ctx, request, responder| {
            let _ = icon_jobs.send((request.uri().path().to_string(), responder));
        })
        .invoke_handler(tauri::generate_handler![
            list_apps,
            msi_locations,
            identify,
            dir_sizes,
            open_folder,
            open_url,
            open_registry,
            app_version,
            clipboard_text,
            ai_ask,
            check_update,
            update_download,
            update_stop,
            update_install,
            update_outcome,
            system_tool,
            installed_fonts,
            set_zoom,
            load_prefs,
            save_prefs,
            ai_key_saved,
            ai_key_set,
            ai_key_clear,
            ai_problem,
            ai_models,
            ai_trial,
            save_text_file,
            unlisted_search,
            unlisted_stop,
            uninstall_run,
            cancel_task,
            quit_anyway,
            upgrade_stop,
            vcpkg_plan,
            proxy_state,
            proxy_password,
            proxy_trial,
            winget_proxy,
            quiet_support,
            installer_of,
            installer_hint,
            updates_list,
            upgrade_run,
            package_save,
            downloads_check,
            downloads_overview,
            downloads_clean,
            scan_leftovers,
            processes,
            kill_processes,
            remove_leftovers,
            remove_entries,
            scan_orphans,
            remove_orphans,
            quarantine_list,
            quarantine_restore,
            quarantine_purge,
            quarantine_purge_old,
            startup_list,
            startup_set_enabled,
            startup_delete,
            startup_add,
            trace_run,
            trace_save,
            trace_revert,
            trace_get,
            trace_forget,
            launch_request,
            context_menu_enabled,
            set_context_menu,
        ])
        .run(tauri::generate_context!())
        .expect("failed to start Rid Uninstaller");
}

fn theme_background(theme: Option<&str>, system_dark: bool) -> (u8, u8, u8) {
    match theme {
        Some("catppuccin-frappe") => (0x30, 0x34, 0x46),
        Some("dark") => (0x10, 0x11, 0x13),
        Some("light") => (0xfc, 0xfc, 0xfd),
        _ if system_dark => (0x10, 0x11, 0x13),
        _ => (0xfc, 0xfc, 0xfd),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_background_matches_configured_palette() {
        assert_eq!(theme_background(Some("catppuccin-frappe"), false), (0x30, 0x34, 0x46));
        assert_eq!(theme_background(Some("catppuccin-frappe"), true), (0x30, 0x34, 0x46));
        assert_eq!(theme_background(Some("dark"), false), (0x10, 0x11, 0x13));
        assert_eq!(theme_background(Some("light"), true), (0xfc, 0xfc, 0xfd));
        assert_eq!(theme_background(Some("auto"), true), (0x10, 0x11, 0x13));
        assert_eq!(theme_background(Some("auto"), false), (0xfc, 0xfc, 0xfd));
        assert_eq!(theme_background(None, true), (0x10, 0x11, 0x13));
        assert_eq!(theme_background(None, false), (0xfc, 0xfc, 0xfd));
    }

    #[test]
    fn the_smallest_window_grows_with_the_zoom_as_far_as_the_screen_allows() {
        let at = |zoom, screen| smallest_size((620.0, 440.0), zoom, screen);
        assert_eq!(at(1.0, (1920.0, 1040.0)), (620.0, 440.0));
        assert_eq!(at(1.5, (1920.0, 1040.0)), (930.0, 660.0));
        assert_eq!(at(0.8, (1920.0, 1040.0)), (620.0, 440.0), "a smaller zoom keeps the usual size");
        assert_eq!(at(1.5, (910.7, 480.0)), (910.0, 480.0), "no larger than the screen");
        assert_eq!(at(1.5, (600.0, 400.0)), (620.0, 440.0), "never below the usual size");
    }

    #[test]
    fn what_is_dropped_on_the_icon_is_looked_up() {
        let asked = |args: &[&str]| launch(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>());
        let paths = |args: &[&str]| match asked(args) {
            Some(Launch::Uninstall { paths }) => paths,
            _ => Vec::new(),
        };
        let dropped = [r"C:\Users\me\Desktop\An app.lnk", r"D:\Tools\b.exe"];
        assert_eq!(paths(&dropped), dropped);
        assert_eq!(paths(&["--uninstall-shortcut", dropped[0]]), [dropped[0]]);
        assert!(asked(&[]).is_none() && asked(&["b.exe"]).is_none() && asked(&["--other", dropped[0]]).is_none());
        assert!(matches!(asked(&["--trace", dropped[1]]), Some(Launch::Trace { .. })));
    }

    #[test]
    fn lanes_work_side_by_side_but_never_on_the_same_tool() {
        let ids: Vec<String> = ["pip:a", "pip:b", "pip:c", "winget:a", "winget:b", "winget:c"].map(String::from).into();
        let key = |id: &str| id.starts_with("pip").then_some("pip");
        let (pips, all, most, done) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0), Mutex::new(Vec::new()));
        in_lanes(ids.clone(), 3, key, |id| {
            let pip = key(id).is_some();
            assert!(!pip || pips.fetch_add(1, Ordering::SeqCst) == 0, "two of the same tool");
            most.fetch_max(all.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(60));
            all.fetch_sub(1, Ordering::SeqCst);
            if pip {
                pips.fetch_sub(1, Ordering::SeqCst);
            }
            done.lock().unwrap().push(id.to_string());
        });
        assert_eq!((done.lock().unwrap().len(), most.load(Ordering::SeqCst)), (6, 3));

        let order = Mutex::new(Vec::new());
        in_lanes(ids.clone(), 1, key, |id| order.lock().unwrap().push(id.to_string()));
        assert_eq!(*order.lock().unwrap(), ids, "one lane keeps the order");
    }
}
