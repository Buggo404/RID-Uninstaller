use std::fs;

use winreg::RegKey;
use winreg::enums::HKEY_CURRENT_USER;

use super::*;
use crate::testutil::Sandbox;
use crate::{orphans, startup};

thread_local! {
    /// The sandbox's folders, for the checks `restore` makes (each test runs on its own thread).
    pub(super) static ROOTS: std::cell::RefCell<Option<Roots>> = const { std::cell::RefCell::new(None) };
}

fn sandbox(name: &str) -> Sandbox {
    let s = Sandbox::new(name);
    paths::TEST_STORE.with(|b| *b.borrow_mut() = Some(s.0.join("quarantine")));
    ROOTS.with(|r| *r.borrow_mut() = Some(s.roots()));
    s
}

fn dir(path: &std::path::Path) -> Target {
    Target::Dir { path: path.to_string_lossy().into_owned() }
}

#[test]
fn removed_files_come_back_on_restore() {
    let s = sandbox("roundtrip");
    let roots = s.roots();
    let app = s.dir(r"Apps\Thing");
    let deep = s.file(r"Apps\Thing\bin\x64\thing.exe");
    let data = s.file(r"Profile\Roaming\Vendor\Thing\settings.json");
    let targets = [dir(&app), dir(data.parent().unwrap())];

    let report = remove("Thing", &targets, &roots, &[], &[]).unwrap();
    assert!(report.log.iter().all(|l| l.ok), "{:?}", report.log);
    assert!(report.pending_reboot.is_empty());
    assert!(!app.exists() && !data.exists());
    // The vendor folder was left empty by the removal and is tidied away.
    assert!(!s.0.join(r"Profile\Roaming\Vendor").exists());
    assert!(roots.roaming.exists());

    let id = report.batch.expect("something was removed");
    let listed = list();
    assert_eq!(listed.len(), 1);
    assert_eq!((listed[0].id.as_str(), listed[0].label.as_str(), listed[0].items), (id.as_str(), "Thing", 2));

    assert_eq!(restore(&id).unwrap(), Vec::<String>::new());
    assert_eq!(fs::read_to_string(&deep).unwrap(), r"Apps\Thing\bin\x64\thing.exe");
    assert_eq!(fs::read_to_string(&data).unwrap(), r"Profile\Roaming\Vendor\Thing\settings.json");
    assert!(list().is_empty());
}

#[test]
fn restore_never_overwrites_what_is_there_now() {
    let s = sandbox("nooverwrite");
    let roots = s.roots();
    let file = s.file(r"Apps\Thing\config.ini");
    let id = remove("Thing", &[dir(file.parent().unwrap())], &roots, &[], &[]).unwrap().batch.unwrap();

    // The program was reinstalled in the meantime.
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "new").unwrap();

    let problems = restore(&id).unwrap();
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(fs::read_to_string(&file).unwrap(), "new");
    assert_eq!(list().len(), 1, "the unrestored batch stays in quarantine");

    purge(&id).unwrap();
    assert!(list().is_empty());
    assert!(!s.0.join(r"quarantine\payload").join(&id).exists());
}

/// The UI only proposes; a request for a protected folder is refused when it is carried out.
#[test]
fn protected_targets_are_refused_at_removal_time() {
    let s = sandbox("guard");
    let roots = s.roots();
    let other = s.dir(r"Apps\Suite\Other");
    let suite = other.parent().unwrap().to_path_buf();
    let targets = [dir(&roots.program_files[0]), dir(&roots.roaming), dir(&suite), Target::Dir { path: r"..\x".into() }];

    let report = remove("bad", &targets, &roots, &[other.clone()], &[]).unwrap();
    assert!(report.log.iter().all(|l| !l.ok), "{:?}", report.log);
    assert_eq!(report.batch, None);
    assert!(roots.program_files[0].exists() && roots.roaming.exists() && other.exists());
    assert!(list().is_empty());

    for key in [r"HKLM\SOFTWARE\Microsoft", r"HKLM\SYSTEM\CurrentControlSet\Services\Tcpip", r"HKCU\Software"] {
        let report = remove("bad", &[Target::RegKey { key: key.into() }], &roots, &[], &[]).unwrap();
        assert!(!report.log[0].ok, "{key}");
    }
    let report = remove("bad", &[Target::Service { name: "Tcpip".into() }], &roots, &[], &[]).unwrap();
    assert!(!report.log[0].ok, "a Windows service must be refused: {:?}", report.log);
}

/// A broken startup shortcut offered by the global scan is removed through the normal
/// quarantine and restored like any other leftover.
#[test]
fn orphan_scan_targets_go_through_quarantine_and_restore() {
    let s = sandbox("orphan-roundtrip");
    let roots = s.roots();
    let exe = s.file(r"Apps\GoneApp\gone.exe");
    startup::add(startup::AddTo::FolderUser, "GoneApp", &exe.to_string_lossy(), "", &roots).unwrap();
    fs::remove_file(&exe).unwrap();
    let link = roots.start_menus[0].join("Startup").join("GoneApp.lnk");
    assert!(link.exists());

    let report = orphans::scan(&[], &roots);
    let found = report
        .items
        .into_iter()
        .find(|item| item.category == orphans::Category::Startup)
        .expect("broken startup shortcut should be offered");
    assert!(found.certain);

    let removed = remove("Leftovers", &[found.target], &roots, &[], &[]).unwrap();
    assert!(removed.log.iter().all(|l| l.ok), "{:?}", removed.log);
    assert!(!link.exists());
    let batch = removed.batch.expect("removal should create an undo batch");
    assert_eq!(restore(&batch).unwrap(), Vec::<String>::new());
    assert!(link.exists(), "restore should put the startup shortcut back");
}

#[test]
fn batch_ids_cannot_escape_the_quarantine_folder() {
    let _s = sandbox("ids");
    for id in ["", "..", r"..\..\Windows", "1/2", "abc", "1-2\\3"] {
        assert!(restore(id).is_err(), "{id}");
        assert!(purge(id).is_err(), "{id}");
    }
}

/// Uses a key of its own under HKCU\Software and deletes it afterwards.
#[test]
fn registry_keys_and_values_come_back_on_restore() {
    let s = sandbox("registry");
    let roots = s.roots();
    let name = format!("RidOpsTest{}", std::process::id());
    let key = format!(r"HKCU\Software\{name}");
    let software = RegKey::predef(HKEY_CURRENT_USER).open_subkey("Software").unwrap();
    let (k, _) = software.create_subkey(format!(r"{name}\Sub")).unwrap();
    k.set_value("text", &"héllo").unwrap();
    k.set_value("number", &42u32).unwrap();

    let report = remove("reg", &[Target::RegKey { key: key.clone() }], &roots, &[], &[]).unwrap();
    assert!(report.log[0].ok, "{:?}", report.log);
    assert!(software.open_subkey(&name).is_err(), "key should be gone");

    let problems = restore(&report.batch.unwrap()).unwrap();
    let restored = software.open_subkey(format!(r"{name}\Sub"));
    let values = restored.as_ref().map(|k| (k.get_value::<String, _>("text").ok(), k.get_value::<u32, _>("number").ok()));
    let _ = software.delete_subkey_all(&name);
    assert_eq!(problems, Vec::<String>::new());
    assert_eq!(values.unwrap(), (Some("héllo".to_string()), Some(42)));
}

#[test]
fn purging_a_batch_with_a_file_in_use_leaves_nothing_behind_in_quarantine() {
    use windows::Win32::Foundation::FreeLibrary;
    use windows::Win32::System::LibraryLoader::LoadLibraryW;
    let s = sandbox("purge-in-use");
    let roots = s.roots();
    let app = s.dir(r"Apps\Shelly");
    s.file(r"Apps\Shelly\readme.txt");
    let loaded = s.file(r"Apps\Shelly\ext\shell.dll");
    // A library a program has loaded can be moved but not deleted, as with a shell extension in Explorer.
    fs::copy(system32("version.dll"), &loaded).unwrap();
    // SAFETY: a copy of a system library with no side effects on load; released below.
    let held = unsafe { LoadLibraryW(&HSTRING::from(loaded.as_os_str())) }.unwrap();

    let report = remove("Shelly", &[dir(&app)], &roots, &[], &[]).unwrap();
    let id = report.batch.expect("something was removed");
    let at_restart = purge(&id);
    // SAFETY: the handle came from LoadLibraryW above.
    unsafe { FreeLibrary(held) }.unwrap();
    let at_restart = at_restart.unwrap();

    assert_eq!(at_restart.len(), 1, "{at_restart:?}");
    assert!(at_restart[0].ends_with("shell.dll"));
    assert!(list().is_empty(), "the batch is gone from the list");
    let stored = std::path::Path::new(&at_restart[0]);
    assert!(stored.exists(), "the file in use waits for the restart");
    assert!(!stored.parent().unwrap().parent().unwrap().join("readme.txt").exists(), "everything else is deleted now");
}

#[test]
fn user_scope_records_the_profile_and_refuses_the_rest() {
    let s = sandbox("user-scope");
    let roots = s.roots();
    let mine = s.file(r"Profile\Roaming\Vendor\Mine\a.txt");
    let machine = s.file(r"PF\Vendor\App\b.txt");
    let targets = [dir(mine.parent().unwrap()), dir(machine.parent().unwrap()), Target::RegKey { key: r"HKLM\SOFTWARE\RidNoSuchKey".into() }];
    assert_eq!(scope_of(&targets[0], &roots), Scope::User);
    assert_eq!(scope_of(&targets[1], &roots), Scope::Machine);
    assert_eq!(scope_of(&Target::RegKey { key: r"HKCU\Software\X".into() }, &roots), Scope::User);
    assert_eq!(scope_of(&Target::Service { name: "x".into() }, &roots), Scope::Machine);

    let report = remove_in(Scope::User, "Mine", &targets, &roots, &[], &[]).unwrap();
    assert!(report.log[0].ok && !report.log[1].ok && !report.log[2].ok, "{:?}", report.log);
    assert!(machine.exists(), "outside the profile: left for the administrator");
    let id = report.batch.unwrap();
    assert!(id.starts_with('u'));
    let listed = list();
    assert_eq!((listed.len(), listed[0].store), (1, Store::User));
    assert_eq!(restore(&id).unwrap(), Vec::<String>::new());
    assert!(mine.exists());
}

#[test]
fn a_user_record_cannot_restore_outside_the_profile() {
    let s = sandbox("user-tamper");
    let roots = s.roots();
    let mine = s.file(r"Profile\Local\Vendor\Mine\a.txt");
    let id = remove_in(Scope::User, "Mine", &[dir(mine.parent().unwrap())], &roots, &[], &[]).unwrap().batch.unwrap();
    // Someone with access to the user's store points the record elsewhere.
    let file = s.0.join(r"quarantine\user\quarantine").join(&id).join("manifest.json");
    let text = fs::read_to_string(&file).unwrap();
    let elsewhere = s.0.join(r"PF\Planted").to_string_lossy().replace('\\', "\\\\");
    let original = mine.parent().unwrap().to_string_lossy().replace('\\', "\\\\");
    fs::write(&file, text.replace(&original, &elsewhere)).unwrap();
    let problems = restore(&id).unwrap();
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(!s.0.join(r"PF\Planted").exists());
}

#[test]
fn merged_reports_keep_the_order_of_the_targets() {
    let t = |p: &str| Target::File { path: p.into() };
    let entry = |p: &str| LogEntry { target: t(p), ok: true, message: String::new() };
    let user = Report { batch: Some("u1".into()), log: vec![entry("a"), entry("c")], pending_reboot: vec![] };
    let machine = Report { batch: Some("2".into()), log: vec![entry("b")], pending_reboot: vec!["x".into()] };
    let (merged, batches) = merge_reports(&[t("a"), t("b"), t("c")], Some(user), Some(machine));
    let order: Vec<_> = merged.log.iter().map(|e| e.target.clone()).collect();
    assert_eq!(order, vec![t("a"), t("b"), t("c")]);
    assert_eq!(batches, vec!["u1".to_string(), "2".to_string()]);
    assert_eq!(merged.pending_reboot, vec!["x".to_string()]);
}

#[test]
fn store_ids() {
    assert_eq!(Store::of("u123-4"), Some(Store::User));
    assert_eq!(Store::of("123-4"), Some(Store::Machine));
    assert_eq!(Store::of("l123-4"), Some(Store::Legacy));
    for bad in ["", "u", "x12", "u..", "1/2", "l"] {
        assert_eq!(Store::of(bad), None, "{bad}");
    }
}

/// The batch's own folder counts, not only what is in it: `purge` deletes by that folder.
#[test]
fn a_batch_reaches_its_own_quarantine_folder_and_no_other() {
    let own = |p: &str| machine_payload(p, "1797902411-1696");
    assert!(own(r"c:\ridquarantine\1797902411-1696"));
    assert!(own(r"d:\ridquarantine\1797902411-1696\0\thing"));
    for other in [r"c:\ridquarantine", r"c:\ridquarantine\1-1", r"c:\windows\1797902411-1696", r"c:\x\ridquarantine\1797902411-1696"] {
        assert!(!own(other), "{other}");
    }
}

#[test]
fn a_record_cannot_purge_another_batch() {
    let s = sandbox("purgeother");
    let roots = s.roots();
    let (a, b) = (s.file(r"Apps\A\a.txt"), s.file(r"Apps\B\b.txt"));
    let first = remove("A", &[dir(a.parent().unwrap())], &roots, &[], &[]).unwrap().batch.unwrap();
    // Ids are made of the time and the process; this one needs to be another.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let second = remove("B", &[dir(b.parent().unwrap())], &roots, &[], &[]).unwrap().batch.unwrap();
    assert_ne!(first, second);
    let file = |id: &str| batches_dir(Store::Machine).unwrap().join(id).join("manifest.json");
    fs::copy(file(&second), file(&first)).unwrap();

    purge(&first).unwrap();
    assert_eq!(restore(&second).unwrap(), Vec::<String>::new());
    assert!(b.exists());
}
