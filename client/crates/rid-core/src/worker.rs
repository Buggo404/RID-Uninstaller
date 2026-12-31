//! Work that needs administrator rights, done by a short-lived elevated copy of Rid.
//!
//! The window runs with the user's ordinary rights, so that Explorer can drop files on it and nothing it
//! does by accident can reach the whole machine. When a job needs an administrator (a program installed
//! for all users, a machine-wide startup entry, a record in the protected store), the window starts this
//! same program through UAC with `--rid-worker <pipe> <window pid>`. The helper joins the window's private
//! pipe (see `pipe`), is told which user it works for, checks that against the window's own token, and then
//! takes jobs one at a time until it has been idle for a while or the window goes away. One UAC prompt
//! covers a whole batch of work.
//!
//! The helper re-derives what it can instead of trusting the window: it reads the installed programs, the
//! other programs' folders and the install recordings itself, applies the same safety checks to every item,
//! and keeps an install recording it made until the window decides what to do with it.
//!
//! When the window is already elevated (UAC switched off, or started as administrator) the same jobs run
//! in its own process and no helper is started.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::elevation::{self, User};
use crate::inventory::{self, App};
use crate::ops::{self, Report};
use crate::paths::Scope;
use crate::pipe::{self, Reader, Writer};
use crate::safety::{Roots, norm, within};
use crate::scan::{self, Target};
use crate::{classes, procs, proxy, rules, shell, startup, trace, traced, uninstall, updates, upgrade};

/// The command-line switch that starts a helper.
pub const SWITCH: &str = "--rid-worker";

/// A helper with nothing to do ends after this long.
const IDLE: Duration = Duration::from_secs(10 * 60);

/// One piece of administrator work.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "job", rename_all = "snake_case")]
pub enum Job {
    /// Runs a program's uninstaller (or its "modify" command). The helper finds the program itself.
    Uninstall { app_id: String, modify: bool, quiet: bool },
    /// Removes `targets` into the machine store. `ids` are the programs being removed (their folders are
    /// not counted as other programs'; their recordings are dropped once they are gone), `rule_names` the
    /// names whose leftover rules widen the registry check, `folders` where they are or were installed: what
    /// is registered as running from there is theirs.
    Remove { label: String, ids: Vec<String>, rule_names: Vec<String>, folders: Vec<String>, targets: Vec<Target>, permanent: bool },
    /// The global leftover scan's removal: every installed program counts as another program.
    RemoveOrphans { targets: Vec<Target>, permanent: bool },
    Restore { batch: String },
    Purge { batch: String },
    /// Drops machine batches older than `days`.
    PurgeExpired { days: u64 },
    /// Runs a setup program under the tracer. Events are sent as they arrive; the result is kept until
    /// `TraceSave` or `TraceRevert`.
    TraceRun { command: String },
    TraceSave { app_id: Option<String>, custom_name: Option<String>, dependents: Vec<String>, append: bool },
    TraceRevert,
    TraceForget { app_id: String },
    StartupEnable { source: startup::Source, name: String, enabled: bool },
    StartupDelete { source: startup::Source, name: String },
    StartupAdd { to: startup::AddTo, name: String, exe: String, arguments: String },
    ContextMenu { enabled: bool, trace_label: String, uninstall_label: String },
    /// Ends processes that run from the folders of `app_ids`; a pid from anywhere else is refused.
    Kill { app_ids: Vec<String>, pids: Vec<u32> },
    /// `via`: the proxy to go through.
    Upgrade { update: updates::Update, via: Option<proxy::Via> },
    /// Lets WinGet be told a proxy on its command line, or no longer.
    WingetProxy { allowed: bool },
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "t", rename_all = "snake_case")]
enum ToWorker {
    Hello { user: User },
    Job { id: u64, job: Job },
    Cancel { id: u64 },
    Bye,
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "t", rename_all = "snake_case")]
enum FromWorker {
    Ready,
    Event { id: u64, event: Value },
    Done { id: u64, result: Result<Value, String> },
}

#[derive(Serialize, Deserialize, Debug)]
pub struct TraceDone {
    pub items: Vec<Target>,
    pub dropped: u32,
    pub other_account: u32,
}

fn err(e: impl ToString) -> String {
    e.to_string()
}

fn to_value(v: impl Serialize) -> Result<Value, String> {
    serde_json::to_value(v).map_err(err)
}

/// Registry keys that the recordings of `ids` show those programs created.
pub fn recorded_keys(ids: &[String]) -> Vec<String> {
    ids.iter()
        .filter_map(|id| traced::load(id))
        .flat_map(|r| r.items)
        .filter_map(|item| match item {
            Target::RegKey { key } => Some(key),
            _ => None,
        })
        .collect()
}

/// Does the work of jobs. Lives in the helper, or in the window when that is elevated itself.
#[derive(Default)]
pub struct Executor {
    /// The last install recording, until it is saved or reverted.
    pending_trace: Vec<Target>,
}

impl Executor {
    /// Whether a recording waits for the user's decision (the helper then stays, however long that takes).
    pub fn holds_recording(&self) -> bool {
        !self.pending_trace.is_empty()
    }

    pub fn execute(&mut self, job: Job, cancel: &AtomicBool, emit: &mut dyn FnMut(Value)) -> Result<Value, String> {
        let roots = Roots::for_acting_user();
        match job {
            Job::Uninstall { app_id, modify, quiet } => {
                let app = find_app(&app_id)?;
                let outcome = if modify { uninstall::modify(&app, cancel) } else { uninstall::uninstall(&app, quiet, cancel) };
                to_value(outcome.map_err(err)?)
            }
            Job::Remove { label, ids, rule_names, folders, targets, permanent } => {
                let installed = inventory::list_full().apps;
                let removing: Vec<&str> = ids.iter().map(String::as_str).collect();
                let others = scan::other_program_dirs(&removing, &installed);
                let mut keys = recorded_keys(&ids);
                for name in rule_names {
                    let app = App { name, ..App::default() };
                    keys.extend(rules::keys(&rules::fetch(crate::SERVER, &app)));
                }
                keys.extend(classes::proven(&targets, &folders, &roots, &others));
                let mut report = if targets.is_empty() {
                    Report::default()
                } else {
                    ops::remove_in(Scope::Machine, &label, &targets, &roots, &others, &keys).map_err(err)?
                };
                if permanent {
                    ops::make_permanent(&mut report);
                }
                // A recording describes an installation that is now gone. Checked after the removal, which is
                // what takes the program's entry off the list.
                let still_installed = inventory::list().apps;
                for id in ids.iter().filter(|id| !still_installed.iter().any(|a| &a.id == *id)) {
                    let _ = traced::forget(id);
                }
                to_value(report)
            }
            Job::RemoveOrphans { targets, permanent } => {
                let others = scan::other_program_dirs(&[], &inventory::list_full().apps);
                let mut report = ops::remove_in(Scope::Machine, "Leftover scan", &targets, &roots, &others, &[]).map_err(err)?;
                if permanent {
                    ops::make_permanent(&mut report);
                }
                to_value(report)
            }
            Job::Restore { batch } => to_value(ops::restore(&batch).map_err(err)?),
            Job::Purge { batch } => to_value(ops::purge(&batch).map_err(err)?),
            Job::PurgeExpired { days } => {
                let dropped = ops::expired_machine_batches(days).iter().filter(|id| ops::purge(id).is_ok()).count();
                to_value(dropped)
            }
            Job::TraceRun { command } => {
                self.pending_trace.clear();
                // Windows Installer works in its service process, also when a setup.exe merely wraps an MSI.
                let recording = trace::record(&command, true, cancel, |event| emit(serde_json::to_value(event).unwrap_or(Value::Null)))
                    .map_err(err)?;
                self.pending_trace = traced::reduce(&recording.events);
                to_value(TraceDone { items: self.pending_trace.clone(), dropped: recording.dropped, other_account: recording.other_account })
            }
            Job::TraceSave { app_id, custom_name, dependents, append } => {
                let items = std::mem::take(&mut self.pending_trace);
                let (id, name) = match (app_id, custom_name) {
                    (Some(id), _) => {
                        let name = inventory::list().apps.into_iter().find(|a| a.id == id).map(|a| a.name).unwrap_or_default();
                        (id, name)
                    }
                    (None, Some(name)) if !name.trim().is_empty() => (format!("TRACE:{}", name.trim()), name.trim().to_string()),
                    _ => return Err("nothing to attach the recording to".into()),
                };
                if append {
                    return to_value(traced::append(&id, items).map_err(err)?);
                }
                if id.starts_with("TRACE:") && traced::load(&id).is_some() {
                    // Kept, so that the user can pick another name.
                    self.pending_trace = items;
                    return Err(format!("'{name}' already exists in the list, choose another name"));
                }
                to_value(traced::save(&traced::Record { app_id: id, name, created: traced::now(), items, dependents }).map_err(err)?)
            }
            Job::TraceRevert => {
                let items = std::mem::take(&mut self.pending_trace);
                let keys: Vec<String> = items
                    .iter()
                    .filter_map(|i| match i {
                        Target::RegKey { key } => Some(key.clone()),
                        _ => None,
                    })
                    .collect();
                let others = scan::other_program_dirs(&[], &inventory::list_full().apps);
                // The freshly installed program is in `others`; its own folder is refused, which is why
                // reverting is offered only when the installation registered nothing.
                to_value(ops::remove_in(Scope::Machine, "Reverted installation", &items, &roots, &others, &keys).map_err(err)?)
            }
            Job::TraceForget { app_id } => to_value(traced::forget(&app_id).map_err(err)?),
            Job::StartupEnable { source, name, enabled } => to_value(startup::set_enabled(source, &name, enabled, &roots).map_err(err)?),
            Job::StartupDelete { source, name } => to_value(startup::delete(source, &name, &roots).map_err(err)?),
            Job::StartupAdd { to, name, exe, arguments } => to_value(startup::add(to, &name, &exe, &arguments, &roots).map_err(err)?),
            Job::ContextMenu { enabled, trace_label, uninstall_label } => {
                let app = std::env::current_exe().map_err(err)?;
                to_value(shell::set_context_menu(enabled, &app, &trace_label, &uninstall_label).map_err(err)?)
            }
            Job::Kill { app_ids, pids } => {
                let installed = inventory::list_full().apps;
                let dirs: Vec<_> = installed
                    .iter()
                    .filter(|a| app_ids.contains(&a.id))
                    .filter_map(|app| scan::program_folder(app, &installed, &roots))
                    .collect();
                let failed: Vec<String> = pids
                    .iter()
                    .filter(|&&pid| !dirs.iter().any(|dir| procs::kill(pid, dir).is_ok()))
                    .map(|pid| format!("{pid}: could not be terminated"))
                    .collect();
                to_value(failed)
            }
            Job::WingetProxy { allowed } => to_value(proxy::allow_winget(allowed)?),
            Job::Upgrade { update, via } => {
                // The helper reads the installed programs itself rather than taking the window's word.
                if !upgrade_needs_admin(&update, &programs_for_upgrades()) {
                    return Err("this package is not updated with administrator rights".into());
                }
                to_value(upgrade::run(&update, &proxy::Route::through(via.as_ref())?, cancel, &mut |output| emit(serde_json::to_value(output).unwrap_or(Value::Null)))?)
            }
        }
    }
}

fn find_app(id: &str) -> Result<App, String> {
    let mut apps = inventory::list().apps;
    let at = apps.iter().position(|a| a.id == id).ok_or_else(|| format!("unknown program: {id}"))?;
    let mut app = apps.swap_remove(at);
    inventory::complete(std::slice::from_mut(&mut app));
    Ok(app)
}

/// Which programs' uninstallers need an administrator: those registered for the whole machine, and package
/// managers' packages installed outside the user's profile.
pub fn uninstall_needs_admin(app: &App, roots: &Roots) -> bool {
    let outside_profile = || {
        let location = norm(Path::new(&app.install_location));
        let profile = norm(&roots.profile);
        !matches!((location, profile), (Some(l), Some(p)) if within(&l, &p))
    };
    match app.id.split_once(':').map(|(source, _)| source) {
        Some("HKLM" | "CHOCO") => true,
        Some("SCOOP") => outside_profile(),
        _ => false,
    }
}

/// Startup sources only an administrator may change.
pub fn startup_needs_admin(source: startup::Source) -> bool {
    use startup::Source::*;
    matches!(source, HklmRun | HklmRun32 | HklmRunOnce | HklmRunOnce32 | FolderCommon | Task)
}

pub fn startup_add_needs_admin(to: startup::AddTo) -> bool {
    use startup::AddTo::*;
    matches!(to, HklmRun | FolderCommon | Task | TaskElevated)
}

pub fn upgrade_needs_admin(update: &updates::Update, programs: &[App]) -> bool {
    match update.source {
        // WinGet's silent removal of the old version fails without the rights (#45).
        inventory::Source::Winget => machine_wide_msi(programs, update),
        inventory::Source::Chocolatey => true,
        inventory::Source::Scoop => update.id.split_once(':').is_some_and(|(_, package)| updates::scoop_is_global(package)),
        _ => false,
    }
}

/// The installed programs `upgrade_needs_admin` looks through: read once for a whole batch.
pub fn programs_for_upgrades() -> Vec<App> {
    inventory::registry_apps().0
}

/// Whether `update` is for a Windows Installer package of the whole machine. Such a package cannot
/// ask for the rights itself when run silently; setup programs of other kinds do ask.
fn machine_wide_msi(apps: &[App], update: &updates::Update) -> bool {
    updates::Programs::new(apps).of(update).is_some_and(|app| app.is_msi && app.id.starts_with("HKLM:"))
}

#[cfg(test)]
mod upgrade_tests {
    use super::*;

    #[test]
    fn only_machine_wide_installer_packages_are_updated_with_administrator_rights() {
        let app = |id: &str, is_msi| App { id: id.into(), name: "Pandoc 3.14".into(), version: "3.14".into(), is_msi, ..App::default() };
        let update = updates::Update {
            id: "WINGET:JohnMacFarlane.Pandoc".into(),
            source: inventory::Source::Winget,
            name: "Pandoc 3.14".into(),
            installed: "3.14".into(),
            available: "3.15".into(),
            per_user: false,
        };
        assert!(machine_wide_msi(&[app("HKLM:64:{1}", true)], &update));
        assert!(!machine_wide_msi(&[app("HKCU:64:{1}", true)], &update));
        assert!(!machine_wide_msi(&[app("HKLM:64:Pandoc", false)], &update));
        assert!(!machine_wide_msi(&[], &update));
    }
}

// ---------------------------------------------------------------------------------------------------
// The helper's side.

/// Runs as the helper: joins the window's pipe and works until idle or the window goes. Returns the exit code.
pub fn serve(args: &[String]) -> i32 {
    match serve_inner(args) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

fn serve_inner(args: &[String]) -> io::Result<()> {
    let [name, window] = args else { return Err(io::Error::other("usage: --rid-worker <pipe> <window pid>")) };
    let window: u32 = window.parse().map_err(io::Error::other)?;
    if !elevation::is_elevated() {
        return Err(io::Error::other("the helper must run elevated"));
    }
    let channel = pipe::connect(name, window)?;
    let (mut reader, mut writer) = (channel.reader, channel.writer);
    let hello = reader.receive_within(Duration::from_secs(30))?.ok_or_else(|| io::Error::other("the window went away"))?;
    let Ok(ToWorker::Hello { user }) = serde_json::from_str(&hello) else {
        return Err(io::Error::other("expected a greeting"));
    };
    let user = checked_user(user, window)?;
    elevation::act_for(user)?;
    send(&mut writer, &FromWorker::Ready)?;

    // Messages are read on their own thread, so that a cancel arrives while a job runs.
    let current = Arc::new(AtomicU64::new(0));
    let cancel = Arc::new(AtomicBool::new(false));
    let (jobs, inbox) = mpsc::channel::<(u64, Job)>();
    std::thread::spawn({
        let (current, cancel) = (current.clone(), cancel.clone());
        move || {
            while let Ok(Some(line)) = reader.receive() {
                match serde_json::from_str::<ToWorker>(&line) {
                    Ok(ToWorker::Job { id, job }) => {
                        // Set here, in the order the messages came: a cancel right behind its job then
                        // always finds it. The window sends the next job only after this one's answer.
                        cancel.store(false, Ordering::SeqCst);
                        current.store(id, Ordering::SeqCst);
                        if jobs.send((id, job)).is_err() {
                            break;
                        }
                    }
                    Ok(ToWorker::Cancel { id }) if current.load(Ordering::SeqCst) == id => cancel.store(true, Ordering::SeqCst),
                    Ok(ToWorker::Bye) => break,
                    _ => {}
                }
            }
            // Dropping `jobs` ends the loop below once the job at hand is done.
        }
    });

    let mut executor = Executor::default();
    loop {
        let next = if executor.holds_recording() { inbox.recv().map_err(|_| ()) } else { inbox.recv_timeout(IDLE).map_err(|_| ()) };
        let Ok((id, job)) = next else { return Ok(()) };
        let events = Mutex::new(writer.try_clone()?);
        let mut emit = |event: Value| {
            if let Ok(mut w) = events.lock() {
                let _ = send(&mut w, &FromWorker::Event { id, event });
            }
        };
        let result = executor.execute(job, &cancel, &mut emit);
        current.store(0, Ordering::SeqCst);
        send(&mut writer, &FromWorker::Done { id, result })?;
    }
}

/// The window says whose files and registry the helper works on. Taken only if it is the account the
/// window's process runs as, with that account's profile folder; the other folders must lie within it.
fn checked_user(mut user: User, window: u32) -> io::Result<User> {
    if elevation::sid_of_process(window)? != user.sid {
        return Err(io::Error::other("the window runs as another user"));
    }
    let profile = elevation::profile_of(&user.sid)?;
    if norm(&profile).is_none() || norm(&profile) != norm(&user.profile) {
        return Err(io::Error::other("the profile folder does not match the user"));
    }
    let profile_norm = norm(&profile).unwrap_or_default();
    let inside = |p: &Path| norm(p).is_some_and(|p| within(&p, &profile_norm));
    let fallback = |p: &mut std::path::PathBuf, default: &[&str]| {
        if !inside(p) {
            *p = default.iter().fold(profile.clone(), |acc, part| acc.join(part));
        }
    };
    fallback(&mut user.roaming, &["AppData", "Roaming"]);
    fallback(&mut user.local, &["AppData", "Local"]);
    fallback(&mut user.local_low, &["AppData", "LocalLow"]);
    fallback(&mut user.desktop, &["Desktop"]);
    fallback(&mut user.start_menu, &["AppData", "Roaming", "Microsoft", "Windows", "Start Menu", "Programs"]);
    user.profile = profile;
    Ok(user)
}

fn send<T: Serialize>(writer: &mut Writer, message: &T) -> io::Result<()> {
    writer.send(&serde_json::to_string(message)?)
}

// ---------------------------------------------------------------------------------------------------
// The window's side.

struct Conn {
    reader: Reader,
    writer: Arc<Mutex<Writer>>,
    next: u64,
    _process: OwnedHandle,
}

/// The window's way to administrator work: in its own process when elevated, otherwise through a helper
/// started on first use and kept for the batch.
#[derive(Default)]
pub struct Elevated {
    local: Mutex<Executor>,
    local_cancel: AtomicBool,
    remote: Mutex<Option<Conn>>,
    /// The writer and job id of the job running in the helper, for `cancel`.
    running: Mutex<Running>,
    /// The window the UAC prompt belongs to.
    parent: AtomicU64,
    /// How long machine batches are kept; sent to each new helper.
    keep_days: Mutex<Option<u64>>,
}

impl Elevated {
    pub fn set_parent(&self, hwnd: isize) {
        self.parent.store(hwnd as u64, Ordering::Relaxed);
    }

    /// Machine batches older than `days` are dropped whenever a helper starts (or now, when elevated).
    pub fn set_keep_days(&self, days: Option<u64>) {
        if let Ok(mut k) = self.keep_days.lock() {
            *k = days;
        }
    }

    /// Whether a helper is running now (no UAC prompt is needed for the next job).
    pub fn connected(&self) -> bool {
        self.remote.lock().is_ok_and(|r| r.as_ref().is_some_and(|conn| !conn.reader.ready()))
    }

    /// Runs `job` with administrator rights. `on_event` sees the job's progress (trace events).
    pub fn run<T: DeserializeOwned>(&self, job: Job, on_event: &mut dyn FnMut(Value)) -> Result<T, String> {
        let value = if elevation::is_elevated() {
            self.local_cancel.store(false, Ordering::SeqCst);
            let mut local = self.local.lock().map_err(err)?;
            local.execute(job, &self.local_cancel, on_event)?
        } else {
            self.run_remote(job, on_event)?
        };
        serde_json::from_value(value).map_err(err)
    }

    /// Stops the job at hand (an uninstaller, a recording, an upgrade).
    pub fn cancel(&self) {
        self.local_cancel.store(true, Ordering::SeqCst);
        if let Ok(running) = self.running.lock()
            && let Some((writer, id)) = running.as_ref()
            && let Ok(mut w) = writer.lock()
        {
            let _ = send(&mut w, &ToWorker::Cancel { id: *id });
        }
    }

    /// Lets the helper go (it would also leave by itself once idle). Never waits: called while the window
    /// closes, and a helper still at work ends by itself when it finds the window gone.
    pub fn close(&self) {
        if let Ok(mut remote) = self.remote.try_lock()
            && let Some(conn) = remote.take()
            && let Ok(mut w) = conn.writer.lock()
        {
            let _ = send(&mut w, &ToWorker::Bye);
        }
    }

    fn run_remote(&self, job: Job, on_event: &mut dyn FnMut(Value)) -> Result<Value, String> {
        let mut remote = self.remote.lock().map_err(err)?;
        // Between jobs a helper says nothing: something to read now means it has left (idle for long, or
        // ended by someone). A new one takes the job, instead of the job failing.
        if remote.as_ref().is_some_and(|conn| conn.reader.ready()) {
            *remote = None;
        }
        if remote.is_none() {
            let mut conn = start(self.parent.load(Ordering::Relaxed) as isize)?;
            let days = self.keep_days.lock().ok().and_then(|d| *d);
            if let Some(days) = days {
                // Housekeeping while a helper is here anyway; its result does not matter.
                let _ = call(&mut conn, &self.running, Job::PurgeExpired { days }, &mut |_| {});
            }
            *remote = Some(conn);
        }
        let conn = remote.as_mut().expect("just set");
        let result = call(conn, &self.running, job, on_event);
        if matches!(&result, Err(CallError::Gone(_))) {
            *remote = None;
        }
        result.map_err(|e| match e {
            CallError::Gone(m) | CallError::Failed(m) => m,
        })
    }
}

/// The job the helper is on: where to send its cancellation, and its number.
type Running = Option<(Arc<Mutex<Writer>>, u64)>;

enum CallError {
    /// The helper is gone; the next job starts a new one.
    Gone(String),
    Failed(String),
}

fn call(conn: &mut Conn, running: &Mutex<Running>, job: Job, on_event: &mut dyn FnMut(Value)) -> Result<Value, CallError> {
    let gone = |e: io::Error| CallError::Gone(format!("the administrator helper stopped: {e}"));
    conn.next += 1;
    let id = conn.next;
    {
        let mut w = conn.writer.lock().map_err(|e| CallError::Failed(err(e)))?;
        send(&mut w, &ToWorker::Job { id, job }).map_err(gone)?;
    }
    if let Ok(mut r) = running.lock() {
        *r = Some((conn.writer.clone(), id));
    }
    let outcome = loop {
        let line = match conn.reader.receive() {
            Ok(Some(line)) => line,
            Ok(None) => break Err(CallError::Gone("the administrator helper stopped unexpectedly".into())),
            Err(e) => break Err(gone(e)),
        };
        match serde_json::from_str::<FromWorker>(&line) {
            Ok(FromWorker::Event { id: of, event }) if of == id => on_event(event),
            Ok(FromWorker::Done { id: of, result }) if of == id => break result.map_err(CallError::Failed),
            _ => {}
        }
    };
    if let Ok(mut r) = running.lock() {
        *r = None;
    }
    outcome
}

/// Error 1223: the user said no to the UAC prompt.
pub const DECLINED: &str = "Administrator rights were not granted.";

/// Starts a helper through UAC and waits for it to join.
fn start(parent: isize) -> Result<Conn, String> {
    use windows::Win32::Foundation::{HANDLE, HWND, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{GetProcessId, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::{HSTRING, PCWSTR, w};

    let name = pipe::new_name().map_err(err)?;
    let listener = pipe::Listener::create(&name).map_err(err)?;
    let exe = std::env::current_exe().map_err(err)?;
    let file = HSTRING::from(exe.as_os_str());
    let parameters = HSTRING::from(format!("{SWITCH} {name} {}", std::process::id()));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        hwnd: HWND(parent as *mut _),
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(parameters.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: `info` and the strings it points to outlive the call; the process handle it returns is owned below.
    unsafe { ShellExecuteExW(&mut info) }.map_err(|e| if e.code().0 as u32 & 0xFFFF == 1223 { DECLINED.to_string() } else { err(e) })?;
    if info.hProcess.is_invalid() {
        return Err("the administrator helper did not start".into());
    }
    // SAFETY: a process handle from ShellExecuteExW that nothing else owns.
    let process = unsafe { OwnedHandle::from_raw_handle(info.hProcess.0) };
    // SAFETY: a valid process handle.
    let pid = unsafe { GetProcessId(HANDLE(process.as_raw_handle())) };
    // The watcher below gets a handle of its own, so it never waits on one this function has closed.
    let watched = process.try_clone().map_err(err)?;

    // `accept` blocks until someone joins. Should the helper end before it does, this joins instead, so
    // that the wait ends (and fails: it is not the expected process).
    let joined = Arc::new(AtomicBool::new(false));
    std::thread::spawn({
        let (joined, name) = (joined.clone(), name.clone());
        move || {
            for _ in 0..600 {
                // SAFETY: `watched` is owned by this thread and open until it ends.
                let ended = unsafe { WaitForSingleObject(HANDLE(watched.as_raw_handle()), 100) } == WAIT_OBJECT_0;
                if joined.load(Ordering::SeqCst) {
                    return;
                }
                if ended {
                    break;
                }
            }
            if !joined.load(Ordering::SeqCst) {
                let _ = std::fs::OpenOptions::new().read(true).write(true).open(&name);
            }
        }
    });
    let channel = listener.accept(pid);
    joined.store(true, Ordering::SeqCst);
    let channel = channel.map_err(|e| format!("the administrator helper could not be reached: {e}"))?;
    let (mut reader, mut writer) = (channel.reader, channel.writer);
    let user = User::current().map_err(err)?;
    send(&mut writer, &ToWorker::Hello { user }).map_err(err)?;
    match reader.receive_within(Duration::from_secs(30)) {
        Ok(Some(line)) if matches!(serde_json::from_str(&line), Ok(FromWorker::Ready)) => {}
        _ => return Err("the administrator helper refused to work for this window".into()),
    }
    Ok(Conn { reader, writer: Arc::new(Mutex::new(writer)), next: 0, _process: process })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip() {
        let job = Job::Remove { label: "x".into(), ids: vec!["HKLM:64:a".into()], rule_names: vec![], folders: vec![], targets: vec![Target::Dir { path: r"C:\x".into() }], permanent: true };
        let line = serde_json::to_string(&ToWorker::Job { id: 7, job }).unwrap();
        assert!(!line.contains('\n'));
        let Ok(ToWorker::Job { id: 7, job: Job::Remove { targets, permanent: true, .. } }) = serde_json::from_str(&line) else { panic!("{line}") };
        assert_eq!(targets.len(), 1);
        let done = serde_json::to_string(&FromWorker::Done { id: 7, result: Err("no".into()) }).unwrap();
        assert!(matches!(serde_json::from_str(&done), Ok(FromWorker::Done { id: 7, result: Err(_) })));
    }

    #[test]
    fn the_window_user_is_checked() {
        let me = User::current().unwrap();
        let pid = std::process::id();
        assert!(checked_user(me.clone(), pid).is_ok());
        let other_sid = User { sid: "S-1-5-18".into(), ..me.clone() };
        assert!(checked_user(other_sid, pid).is_err());
        let other_profile = User { profile: r"C:\Windows".into(), ..me.clone() };
        assert!(checked_user(other_profile, pid).is_err());
        // A folder outside the profile is replaced by the profile's own.
        let odd = checked_user(User { local: r"C:\Windows\Temp".into(), ..me.clone() }, pid).unwrap();
        assert!(odd.local.starts_with(&odd.profile));
    }

    #[test]
    fn machine_programs_need_an_administrator() {
        let roots = Roots::from_system();
        let app = |id: &str, location: &str| App { id: id.into(), install_location: location.into(), ..App::default() };
        assert!(uninstall_needs_admin(&app("HKLM:64:x", ""), &roots));
        assert!(!uninstall_needs_admin(&app("HKCU:64:x", ""), &roots));
        assert!(!uninstall_needs_admin(&app("APPX:x", ""), &roots));
        assert!(uninstall_needs_admin(&app("SCOOP:x", r"C:\ProgramData\scoop\apps\x"), &roots));
        let mine = roots.profile.join("scoop").join("apps").join("x");
        assert!(!uninstall_needs_admin(&app("SCOOP:x", &mine.to_string_lossy()), &roots));
    }
}
