use std::io::{self, BufRead, Write};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use rid_core::inventory::{self, App};
use rid_core::safety::Roots;
use rid_core::scan::{self, Leftover, Target};
use rid_core::{ops, uninstall};
use serde_json::{Map, Value, json};

const USAGE: &str = "usage:
  rid list [--json | --csv]        installed programs
  rid scan <name> [--json]         what removing <name> would delete (changes nothing)
  rid scan <name> <server> --rules   the same, also asking the rules server at <server>
  rid uninstall <name> [options]   run the program's uninstaller, then remove leftovers
  rid force-remove <name> [options]  remove files and registry items without the uninstaller
  rid remove-entry <name> [options]  remove only the entry from the installed-programs list
  rid history [--json]             removals that can still be undone
  rid startup [--json]             programs that start with Windows
  rid update [--json]              packages a package manager can update
  rid update --all                 install every one of those updates
  rid trace '<command line>' [--msi]  run a setup program and record what it changes (as administrator)
  rid context-menu on|off          add or remove Rid's entries in Explorer's right-click menu
  rid restore <batch> [--json]     undo a removal
  rid purge <batch> [--json]       delete a removal from quarantine for good
  rid key <program name>           the key a program's leftover rules are filed under on the server

options:
  --quiet     uninstall: use the installer's silent mode; fails if it has none
  --no-clean  uninstall: do not remove leftovers afterwards
  --all       also remove leftovers Rid is less sure about (shown as [ ] by scan)
  --dry-run   show what would be done and stop
  --yes       do not ask for confirmation
  --only <file>  uninstall, force-remove: of the leftovers, remove only those listed in <file>, a copy
              of what `rid scan <name> --json` printed with the unwanted items deleted. The scan is
              run again; an item it no longer finds is skipped, whatever the file says
  --json      print the result as one JSON document; progress and questions go to the error stream

<name> is a program name as shown by `rid list`, or a unique part of it.

exit codes:
  0  done
  1  failed
  2  the command line is wrong
  3  not confirmed: a question was not answered with y, so what it asked about was not done
  4  no installed program matches <name>, or more than one does
  5  partly done: some items could not be removed, restored or updated";

/// A question was not answered with yes.
const DECLINED: u8 = 3;
/// The name given matches no installed program, or several.
const NOT_FOUND: u8 = 4;
/// The command ran, and some of the items it worked through went wrong.
const PARTLY: u8 = 5;

/// Why a command did not finish. The exit code tells a script which kind of reason it is.
struct Failure {
    code: u8,
    message: String,
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Failure { code: 1, message }
    }
}

fn partly(message: String) -> Failure {
    Failure { code: PARTLY, message }
}

/// Progress, for a person. With --json it goes to the error stream, which leaves standard output
/// to the one JSON document.
macro_rules! say {
    ($json:expr, $($arg:tt)*) => {
        if $json { eprintln!($($arg)*) } else { println!($($arg)*) }
    };
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (flags, words): (Vec<&str>, Vec<&str>) = args.iter().map(String::as_str).partition(|a| a.starts_with("--"));
    let has = |flag: &str| flags.contains(&flag);
    let known = ["--json", "--csv", "--quiet", "--no-clean", "--all", "--dry-run", "--yes", "--msi", "--rules", "--only"];
    if let Some(bad) = flags.iter().find(|f| !known.contains(f)) {
        eprintln!("unknown option {bad}\n\n{USAGE}");
        return ExitCode::from(2);
    }
    // With --only the last word is its file. Anything else it is given with is refused: it must not
    // quietly become "remove everything the scan is sure of", and --all would say the opposite.
    let (words, file) = match words.split_last() {
        _ if !has("--only") => (&words[..], None),
        Some((file, rest)) if !has("--all") && matches!(rest, ["uninstall" | "force-remove", _]) => (rest, Some(*file)),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    let only = match file.map(reviewed).transpose() {
        Ok(only) => only,
        Err(failure) => {
            eprintln!("error: {}", failure.message);
            return ExitCode::from(failure.code);
        }
    };
    let opts = Options { all: has("--all"), dry_run: has("--dry-run"), yes: has("--yes"), json: has("--json"), only };
    let result = match words[..] {
        ["list"] => list(opts.json, has("--csv")),
        ["scan", name] => scan_one(name, opts.json, None),
        ["scan", name, server] if has("--rules") => scan_one(name, opts.json, Some(server)),
        ["uninstall", name] => reported(&opts, |out| uninstall_one(name, has("--quiet"), !has("--no-clean"), &opts, out)),
        ["force-remove", name] => reported(&opts, |out| force_remove(name, &opts, out)),
        ["remove-entry", name] => reported(&opts, |out| remove_entry(name, &opts, out)),
        ["history"] => history(opts.json),
        ["key", name] => rid_core::names::name_keys(name).pop().map(|key| println!("{key}")).ok_or_else(|| String::from("this name is too generic to file rules under").into()),
        ["trace", command] => trace(command, has("--msi")),
        ["context-menu", switch @ ("on" | "off")] => std::env::current_exe()
            .and_then(|cli| {
                // Explorer starts the window program, which sits beside this one.
                rid_core::shell::set_context_menu(
                    switch == "on",
                    &cli.with_file_name("Rid Uninstaller.exe"),
                    "Install and trace with Rid Uninstaller",
                    "Uninstall with Rid Uninstaller",
                )
            })
            .map_err(|e| e.to_string().into()),
        ["startup"] => startup(opts.json),
        ["restore", batch] => restore(batch, opts.json),
        ["purge", batch] => purge(batch, opts.json),
        ["update"] if has("--all") => update_all(),
        ["update"] => updates(opts.json),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            eprintln!("error: {}", failure.message);
            ExitCode::from(failure.code)
        }
    }
}

struct Options {
    all: bool,
    dry_run: bool,
    yes: bool,
    json: bool,
    /// The leftovers a person or a script approved. It can only narrow what a scan offers.
    only: Option<Vec<Target>>,
}

/// The items listed in `file`, which holds what `rid scan --json` printed, less whatever was deleted from it.
fn reviewed(file: &str) -> Result<Vec<Target>, Failure> {
    #[derive(serde::Deserialize)]
    struct Item {
        target: Target,
    }
    let bytes = std::fs::read(file).map_err(|e| format!("{file}: {e}"))?;
    // Windows PowerShell's `>` writes UTF-16.
    let text = match bytes.strip_prefix(&[0xFF, 0xFE]) {
        Some(wide) => String::from_utf16_lossy(&wide.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>()),
        None => String::from_utf8_lossy(&bytes).into_owned(),
    };
    let items: Vec<Item> = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| format!("{file} is not a list as `rid scan --json` prints it: {e}"))?;
    Ok(items.into_iter().map(|item| item.target).collect())
}

/// Whether a found item is to be removed: with a reviewed list, only if the list names it; otherwise if the scan is sure of it.
fn chosen(found: &Leftover, opts: &Options) -> bool {
    match &opts.only {
        Some(list) => list.contains(&found.target),
        None => found.certain || opts.all,
    }
}

/// The listed items the scan does not offer. They are never removed: a list can drop items from a
/// scan, it cannot add a path of its own choosing to it.
fn not_offered<'a>(found: &[Leftover], opts: &'a Options) -> Vec<&'a Target> {
    opts.only.iter().flatten().filter(|listed| !found.iter().any(|f| &f.target == *listed)).collect()
}

fn print_json(value: &impl serde::Serialize) {
    println!("{}", serde_json::to_string_pretty(value).expect("plain data"));
}

/// Runs a command that changes things. With --json, what it got done is printed whether it
/// finished or not: the batch to undo matters most when something went wrong halfway.
fn reported(opts: &Options, run: impl FnOnce(&mut Map<String, Value>) -> Result<(), Failure>) -> Result<(), Failure> {
    let mut out = Map::new();
    let result = run(&mut out);
    if opts.json && !out.is_empty() {
        print_json(&out);
    }
    result
}

fn list(json: bool, csv: bool) -> Result<(), Failure> {
    let inv = inventory::list();
    if json {
        print_json(&inv);
    } else if csv {
        let quote = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
        println!("name,version,publisher,category,installed,size_kb,location");
        for a in &inv.apps {
            println!(
                "{},{},{},{:?},{},{},{}",
                quote(&a.name),
                quote(&a.version),
                quote(&a.publisher),
                a.category,
                a.install_date.as_deref().unwrap_or_default(),
                a.size_kb.map(|kb| kb.to_string()).unwrap_or_default(),
                quote(&a.install_location)
            );
        }
    } else {
        for a in &inv.apps {
            println!(
                "{:<8} {:<60.60} {:<20.20} {}",
                format!("{:?}", a.category).to_lowercase(),
                a.name,
                a.version,
                a.install_date.as_deref().unwrap_or("-")
            );
        }
        eprintln!("{} programs", inv.apps.len());
    }
    for w in &inv.warnings {
        eprintln!("warning: {w}");
    }
    Ok(())
}

/// The one program whose name equals `name`, or failing that the one containing it.
fn find<'a>(apps: &'a [App], name: &str) -> Result<&'a App, Failure> {
    let wanted = name.to_lowercase();
    let exact: Vec<&App> = apps.iter().filter(|a| a.name.to_lowercase() == wanted).collect();
    let hits = if exact.is_empty() { apps.iter().filter(|a| a.name.to_lowercase().contains(&wanted)).collect() } else { exact };
    let message = match hits[..] {
        [one] => return Ok(one),
        [] => format!("no installed program matches '{name}'"),
        _ => format!(
            "'{name}' matches {} programs, be more specific:\n{}",
            hits.len(),
            hits.iter().map(|a| format!("  {}", a.name)).collect::<Vec<_>>().join("\n")
        ),
    };
    Err(Failure { code: NOT_FOUND, message })
}

fn describe(target: &Target) -> String {
    match target {
        Target::Dir { path } => format!("dir      {path}"),
        Target::File { path } => format!("file     {path}"),
        Target::RegKey { key } => format!("key      {key}"),
        Target::RegValue { key, name } => format!("value    {key} -> {name}"),
        Target::Service { name } => format!("service  {name}"),
        Target::Task { path } => format!("task     {path}"),
    }
}

fn print_leftovers(found: &[Leftover], marked: impl Fn(&Leftover) -> bool, json: bool) {
    for l in found {
        let mark = if marked(l) { 'x' } else { ' ' };
        say!(json, "  [{mark}] {}  ({:?}, {} KB)", describe(&l.target), l.evidence, l.size_kb);
    }
}

fn scan_one(name: &str, json: bool, rules_server: Option<&str>) -> Result<(), Failure> {
    let inv = inventory::list_full();
    let app = find(&inv.apps, name)?;
    let roots = Roots::from_system();
    let mut found = scan::scan(app, &inv.apps, &roots);
    if let Some(server) = rules_server {
        let others = scan::other_program_dirs(&[&app.id], &inv.apps);
        let nominated = rid_core::rules::leftovers(&rid_core::rules::fetch(server, app), &roots, &others);
        for leftover in nominated {
            if !found.iter().any(|f| scan::covered_by(&leftover.target, &f.target)) {
                found.push(leftover);
            }
        }
    }
    if json {
        print_json(&found);
    } else {
        println!("{} ({})", app.name, app.id);
        print_leftovers(&found, |l| l.certain, false);
    }
    Ok(())
}

/// Asks before something is changed. Anything but a yes fails, a closed or empty input included:
/// run unattended without --yes, a command must not look like it did what it was asked to.
fn confirm(question: &str, opts: &Options) -> Result<(), Failure> {
    if opts.yes {
        return Ok(());
    }
    if opts.json {
        eprint!("{question} [y/N] ");
    } else {
        print!("{question} [y/N] ");
        io::stdout().flush().map_err(|e| e.to_string())?;
    }
    let mut answer = String::new();
    io::stdin().lock().read_line(&mut answer).map_err(|e| e.to_string())?;
    if matches!(answer.trim(), "y" | "Y" | "yes") {
        return Ok(());
    }
    Err(Failure { code: DECLINED, message: "not confirmed (pass --yes to go ahead without being asked)".into() })
}

/// Removes `targets` and reports every item. Fails if any item could not be removed.
fn remove(app: &App, targets: &[Target], opts: &Options, out: &mut Map<String, Value>) -> Result<(), Failure> {
    let installed = inventory::list_full().apps;
    let others = scan::other_program_dirs(&[&app.id], &installed);
    // Elevated, everything is recorded in the machine store; otherwise only what is the user's own can be
    // removed (and is recorded in theirs), and the rest is reported as needing an administrator.
    let roots = Roots::from_system();
    let scope = if rid_core::elevation::is_elevated() { rid_core::paths::Scope::Machine } else { rid_core::paths::Scope::User };
    let folders = scan::known_folders(std::slice::from_ref(app), &roots, &others);
    let keys = rid_core::classes::proven(targets, &folders, &roots, &others);
    let report = ops::remove_in(scope, &app.name, targets, &roots, &others, &keys).map_err(|e| e.to_string())?;
    for entry in &report.log {
        say!(opts.json, "  {} {}  ({})", if entry.ok { "ok    " } else { "FAILED" }, describe(&entry.target), entry.message);
    }
    for path in &report.pending_reboot {
        say!(opts.json, "  in use, deleted at next restart (cannot be undone): {path}");
    }
    if let Some(batch) = &report.batch {
        say!(opts.json, "undo with: rid restore {batch}");
    }
    out.insert("removal".into(), json!(report));
    match report.log.iter().filter(|l| !l.ok).count() {
        0 => Ok(()),
        n => Err(partly(format!("{n} items could not be removed"))),
    }
}

fn clean(app: &App, installed: &[App], opts: &Options, out: &mut Map<String, Value>) -> Result<(), Failure> {
    let found = scan::scan(app, installed, &Roots::from_system());
    out.insert("leftovers".into(), json!(found));
    if opts.only.is_some() {
        let skipped = not_offered(&found, opts);
        for target in &skipped {
            say!(opts.json, "  skipped, the scan does not offer it: {}", describe(target));
        }
        out.insert("skipped".into(), json!(skipped));
    }
    if found.is_empty() {
        say!(opts.json, "no leftovers found");
        return Ok(());
    }
    print_leftovers(&found, |l| chosen(l, opts), opts.json);
    if opts.dry_run {
        return Ok(());
    }
    let targets: Vec<Target> = found.into_iter().filter(|l| chosen(l, opts)).map(|l| l.target).collect();
    if targets.is_empty() {
        return Ok(());
    }
    confirm(&format!("Remove the {} marked items?", targets.len()), opts)?;
    remove(app, &targets, opts, out)
}

fn uninstall_one(name: &str, quiet: bool, clean_after: bool, opts: &Options, out: &mut Map<String, Value>) -> Result<(), Failure> {
    let inv = inventory::list_full();
    let app = find(&inv.apps, name)?;
    let command = if quiet {
        uninstall::quiet_command(app).ok_or_else(|| format!("'{}' has no silent uninstall mode; run without --quiet", app.name))?
    } else {
        app.uninstall_string.clone()
    };
    say!(opts.json, "{} ({})", app.name, app.id);
    say!(opts.json, "  runs: {}", if command.is_empty() { "package removal" } else { &command });
    out.insert("program".into(), json!({ "id": app.id, "name": app.name }));
    out.insert("command".into(), json!(command));
    out.insert("uninstalled".into(), json!(false));
    if opts.dry_run {
        return if clean_after { clean(app, &inv.apps, opts, out) } else { Ok(()) };
    }
    confirm(&format!("Uninstall '{}'?", app.name), opts)?;
    let outcome = uninstall::uninstall(app, quiet, &AtomicBool::new(false)).map_err(|e| e.to_string())?;
    out.insert("exit_code".into(), json!(outcome.exit_code));
    let installed = inventory::list_full().apps;
    if installed.iter().any(|a| a.id == app.id) {
        // Its files are still in use by an installed program, so nothing is cleaned.
        return Err(format!("the uninstaller exited with code {} and the program is still installed", outcome.exit_code).into());
    }
    out.insert("uninstalled".into(), json!(true));
    say!(opts.json, "uninstalled");
    if clean_after { clean(app, &installed, opts, out) } else { Ok(()) }
}

fn force_remove(name: &str, opts: &Options, out: &mut Map<String, Value>) -> Result<(), Failure> {
    let inv = inventory::list_full();
    let app = find(&inv.apps, name)?;
    say!(opts.json, "{} ({}) - the program's uninstaller will NOT be run", app.name, app.id);
    out.insert("program".into(), json!({ "id": app.id, "name": app.name }));
    clean(app, &inv.apps, opts, out)
}

fn remove_entry(name: &str, opts: &Options, out: &mut Map<String, Value>) -> Result<(), Failure> {
    let inv = inventory::list_full();
    let app = find(&inv.apps, name)?;
    if app.reg_path.is_empty() {
        return Err(format!("'{}' has no registry entry", app.name).into());
    }
    say!(opts.json, "{} ({})\n  key      {}", app.name, app.id, app.reg_path);
    out.insert("program".into(), json!({ "id": app.id, "name": app.name }));
    out.insert("entry".into(), json!(app.reg_path));
    if opts.dry_run {
        return Ok(());
    }
    confirm("Remove this entry from the list? Files stay.", opts)?;
    remove(app, &[Target::RegKey { key: app.reg_path.clone() }], opts, out)
}

fn history(json: bool) -> Result<(), Failure> {
    let batches = ops::list();
    if json {
        print_json(&batches);
        return Ok(());
    }
    for b in batches {
        println!("{}  {} items, {} KB  {}", b.id, b.items, b.size_kb, b.label);
    }
    Ok(())
}

fn startup(json: bool) -> Result<(), Failure> {
    let items = rid_core::startup::list(&Roots::from_system());
    if json {
        print_json(&items);
        return Ok(());
    }
    for i in items {
        println!("{:<11} {:<15} {:<36.36} {}", format!("{:?}", i.status), format!("{:?}", i.source), i.title, i.command);
    }
    Ok(())
}

/// Packages that have a newer version, one per line: `SOURCE  name  installed -> available`.
fn updates(json: bool) -> Result<(), Failure> {
    let found = rid_core::updates::list();
    if json {
        print_json(&found);
    } else {
        for u in &found.updates {
            println!("{:<11} {:<40.40} {} -> {}", format!("{:?}", u.source), u.name, u.installed, u.available);
        }
    }
    for warning in &found.warnings {
        eprintln!("warning: {warning}");
    }
    Ok(())
}

/// Installs every update, stopping at the first one the package manager refuses.
fn update_all() -> Result<(), Failure> {
    let found = rid_core::updates::list();
    let cancel = AtomicBool::new(false);
    let mut failures = 0;
    for update in &found.updates {
        print!("{:<40.40} ", update.name);
        let _ = io::stdout().flush();
        let mut last = String::new();
        let outcome = rid_core::upgrade::run(update, &rid_core::proxy::Route::default(), &cancel, &mut |output| {
            if let Some(line) = output.lines.last() {
                last = line.clone();
            }
        });
        match outcome {
            Ok(done) if done.reboot => println!("ok (restart Windows to finish)"),
            Ok(done) if done.ok => println!("ok"),
            Ok(done) => {
                println!("failed (exit code {}): {last}", done.exit_code);
                failures += 1;
            }
            Err(e) => {
                println!("failed ({e})");
                failures += 1;
            }
        }
    }
    match failures {
        0 => Ok(()),
        n => Err(partly(format!("{n} updates failed"))),
    }
}

/// Runs a setup program and prints what Windows reports it changed.
fn trace(command: &str, follow_msiexec: bool) -> Result<(), Failure> {
    let recording = rid_core::trace::record(command, follow_msiexec, &AtomicBool::new(false), |event| {
        println!("{:>6} {}", event.pid, serde_json::to_string(&event.change).expect("plain data"));
    })
    .map_err(|e| e.to_string())?;
    eprintln!("{} events, {} dropped", recording.events.len(), recording.dropped);
    if recording.other_account > 0 {
        eprintln!("{} registry keys were written to another account's settings and are not listed", recording.other_account);
    }
    Ok(())
}

fn restore(batch: &str, json: bool) -> Result<(), Failure> {
    let problems = ops::restore(batch).map_err(|e| e.to_string())?;
    if json {
        print_json(&json!({ "batch": batch, "problems": problems }));
    }
    if problems.is_empty() {
        say!(json, "restored");
        return Ok(());
    }
    Err(partly(format!("not everything could be restored (the rest stays in quarantine):\n  {}", problems.join("\n  "))))
}

fn purge(batch: &str, json: bool) -> Result<(), Failure> {
    let at_restart = ops::purge(batch).map_err(|e| e.to_string())?;
    if json {
        print_json(&json!({ "batch": batch, "pending_reboot": at_restart }));
    } else {
        at_restart.iter().for_each(|f| println!("in use, deleted at the next restart: {f}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_script_can_tell_the_outcomes_apart() {
        assert_eq!(Failure::from(String::from("the uninstaller could not be started")).code, 1);
        assert_eq!(find(&[], "nothing").err().map(|f| f.code), Some(NOT_FOUND));
        assert_eq!(partly(String::from("2 items could not be removed")).code, PARTLY);
        let yes = Options { all: false, dry_run: false, yes: true, json: true, only: None };
        assert!(confirm("Uninstall?", &yes).is_ok());
        // What a command got done reaches the caller with the failure, not instead of it.
        let stopped = reported(&Options { json: false, ..yes }, |out| {
            out.insert("uninstalled".into(), json!(true));
            Err(Failure { code: DECLINED, message: String::new() })
        });
        assert_eq!(stopped.err().map(|f| f.code), Some(DECLINED));
    }

    #[test]
    fn a_reviewed_list_only_narrows_what_the_scan_offers() {
        use rid_core::scan::Evidence;
        let dir = |path: &str| Target::Dir { path: path.into() };
        let found = |path: &str, certain: bool| Leftover { target: dir(path), evidence: Evidence::NameMatch, certain, size_kb: 0, documents: 0 };
        let scan = [found(r"C:\Program Files\App", true), found(r"C:\ProgramData\App", true), found(r"C:\Users\me\AppData\Roaming\App", false)];

        // As the scan printed it, one item deleted by the reviewer, one path added that no scan offered.
        let file = std::env::temp_dir().join(format!("rid-reviewed-{}.json", std::process::id()));
        let text = r#"[{"target":{"kind":"dir","path":"C:\\Program Files\\App"},"evidence":"name_match","certain":true,"size_kb":3,"documents":0},
            {"target":{"kind":"dir","path":"C:\\Users\\me\\AppData\\Roaming\\App"},"evidence":"name_match","certain":false,"size_kb":0,"documents":0},
            {"target":{"kind":"dir","path":"C:\\Users\\me\\Documents"}}]"#;
        // Once as Windows PowerShell's `>` writes it, once as everything else does.
        let wide: Vec<u8> = [0xFF, 0xFE].into_iter().chain(text.encode_utf16().flat_map(u16::to_le_bytes)).collect();
        for bytes in [wide, text.as_bytes().to_vec()] {
            std::fs::write(&file, bytes).unwrap();
            let opts = Options { all: false, dry_run: false, yes: true, json: false, only: Some(reviewed(file.to_str().unwrap()).ok().unwrap()) };
            let removed: Vec<&Target> = scan.iter().filter(|l| chosen(l, &opts)).map(|l| &l.target).collect();
            // The uncertain item is in because the reviewer kept it; the certain one they deleted is out.
            assert_eq!(removed, [&dir(r"C:\Program Files\App"), &dir(r"C:\Users\me\AppData\Roaming\App")]);
            assert_eq!(not_offered(&scan, &opts), [&dir(r"C:\Users\me\Documents")]);
        }
        std::fs::remove_file(&file).unwrap();
        assert!(reviewed(file.to_str().unwrap()).is_err());
    }
}
