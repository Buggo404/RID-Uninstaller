//! What a program registered with the shell and COM: file types, URL protocols, "open with" entries,
//! verbs in Explorer's menus and class servers. An entry counts as the program's own only when what it
//! runs lies in the program's folder, and that is asked again, of the registry itself, before one is removed.

use std::path::Path;

use winreg::RegKey;

use crate::safety::{self, Roots, norm};
use crate::scan::{Target, open, runs_from};
use crate::startup::expand_env;

/// Classes of Windows itself that programs take over by changing what they run. Under
/// `HKEY_LOCAL_MACHINE` the class stays, whoever is behind it now.
const WINDOWS_CLASSES: [&str; 36] = [
    "http", "https", "ftp", "file", "mailto", "news", "nntp", "snews", "telnet", "tel", "ms-settings", "search-ms", "htmlfile",
    "htmfile", "xhtmlfile", "xmlfile", "xslfile", "mhtmlfile", "svgfile", "txtfile", "txtfilelegacy", "inifile", "inffile", "batfile",
    "cmdfile", "regfile", "jsfile", "vbsfile", "wshfile", "jpegfile", "pngfile", "giffile", "tiffile", "paint.picture",
    "internetshortcut", "msi.package",
];

/// Verbs that a class of Windows' own has from the start.
const STANDARD_VERBS: [&str; 8] = ["open", "opennew", "edit", "print", "printto", "runas", "explore", "find"];

/// Classes whose verbs apply to many kinds of items; only single verbs below them are ever a program's.
const CONTAINERS: [&str; 7] =
    ["*", "Directory", r"Directory\Background", "DesktopBackground", "Folder", "Drive", "AllFilesystemObjects"];

fn runs(command: &str, program: &str) -> bool {
    runs_from(&expand_env(command), program)
}

/// The verbs of `class` that run a command line, and whether it is one of `program`'s files.
fn verbs(class: &RegKey, program: &str) -> Vec<(String, bool)> {
    let Ok(shell) = class.open_subkey("shell") else { return Vec::new() };
    shell
        .enum_keys()
        .flatten()
        .filter_map(|verb| {
            let command: String = shell.open_subkey(format!(r"{verb}\command")).ok()?.get_value("").ok()?;
            (!command.trim().is_empty()).then(|| (verb, runs(&command, program)))
        })
        .collect()
}

/// `list`: the key the class is in, `Applications` or `SystemFileAssociations`, or nothing. What is in the
/// latter belongs to a file type, not to a program.
fn whole_class(hive: &str, list: &str, name: &str, verbs: &[(String, bool)]) -> bool {
    let shared = list.eq_ignore_ascii_case("SystemFileAssociations") || name.starts_with('.') || CONTAINERS.iter().any(|c| c.eq_ignore_ascii_case(name));
    let windows = hive == "HKLM" && WINDOWS_CLASSES.iter().any(|c| c.eq_ignore_ascii_case(name));
    !shared && !windows && !verbs.is_empty() && verbs.iter().all(|(_, ours)| *ours)
}

fn own_verb(hive: &str, class: &str, verb: &str) -> bool {
    let windows = hive == "HKLM" && WINDOWS_CLASSES.iter().any(|c| c.eq_ignore_ascii_case(class));
    !(windows && STANDARD_VERBS.iter().any(|v| v.eq_ignore_ascii_case(verb)))
}

/// Is every server of this COM class one of `program`'s files?
fn served(class: &RegKey, program: &str) -> bool {
    let servers: Vec<String> = ["InprocServer32", "LocalServer32"]
        .iter()
        .filter_map(|kind| class.open_subkey(kind).ok()?.get_value::<String, _>("").ok())
        .filter(|s| !s.trim().is_empty())
        .collect();
    !servers.is_empty() && servers.iter().all(|s| runs(s, program))
}

/// The keys `program` (a folder in `norm` form, which may be gone already) has below `Software\Classes`.
pub fn registered(program: &str) -> Vec<String> {
    let mut found = Vec::new();
    for hive in ["HKCU", "HKLM"] {
        let classes = format!(r"{hive}\SOFTWARE\Classes");
        let Some(root) = open(hive, r"SOFTWARE\Classes") else { continue };
        let mut look = |name: &str, list: &str| {
            let path = if list.is_empty() { name.to_string() } else { format!(r"{list}\{name}") };
            let Ok(class) = root.open_subkey(&path) else { return };
            let verbs = verbs(&class, program);
            if whole_class(hive, list, name, &verbs) {
                found.push(format!(r"{classes}\{path}"));
            } else {
                let ours = verbs.iter().filter(|(verb, ours)| *ours && own_verb(hive, name, verb));
                found.extend(ours.map(|(verb, _)| format!(r"{classes}\{path}\shell\{verb}")));
            }
        };
        for name in root.enum_keys().flatten() {
            look(&name, "");
        }
        look(r"Directory\Background", "");
        for list in ["Applications", "SystemFileAssociations"] {
            for name in root.open_subkey(list).iter().flat_map(|k| k.enum_keys().flatten().collect::<Vec<_>>()) {
                look(&name, list);
            }
        }
        for view in ["CLSID", r"WOW6432Node\CLSID"] {
            let Ok(list) = root.open_subkey(view) else { continue };
            for id in list.enum_keys().flatten().filter(|id| id.starts_with('{')) {
                if list.open_subkey(&id).is_ok_and(|class| served(&class, program)) {
                    found.push(format!(r"{classes}\{view}\{id}"));
                }
            }
        }
    }
    found.retain(|key| safety::check_key_traced(key).is_ok());
    found
}

/// Does the registry say that `key` is a registration of the program in `program`?
fn is_registration(key: &str, program: &str) -> bool {
    let Some((hive, path)) = key.split_once('\\') else { return false };
    let (hive, parts) = (hive.to_ascii_uppercase(), path.split('\\').collect::<Vec<_>>());
    if !matches!(hive.as_str(), "HKCU" | "HKLM") || parts.len() < 3 || !parts[1].eq_ignore_ascii_case("Classes") {
        return false;
    }
    let Some(class) = open(&hive, path) else { return false };
    let below = &parts[2..];
    let is = |at: usize, name: &str| below.get(at).is_some_and(|p| p.eq_ignore_ascii_case(name));
    if is(0, "CLSID") || (is(0, "WOW6432Node") && is(1, "CLSID")) {
        return below.last().is_some_and(|id| id.starts_with('{')) && below.len() <= 3 && served(&class, program);
    }
    if let [owner @ .., shell, verb] = below
        && !owner.is_empty()
        && shell.eq_ignore_ascii_case("shell")
    {
        let command = class.open_subkey("command").and_then(|c| c.get_value::<String, _>(""));
        return own_verb(&hive, owner.last().unwrap_or(&""), verb) && command.is_ok_and(|c| runs(&c, program));
    }
    let name = match below {
        [name] => name,
        [list, name] if list.eq_ignore_ascii_case("Applications") => name,
        _ => return false,
    };
    whole_class(&hive, "", name, &verbs(&class, program))
}

/// Those of `targets` that the ordinary key rules refuse but that are, as the registry stands now, a
/// registration of a program in one of `folders`. A folder that could not be a program's proves nothing.
pub fn proven(targets: &[Target], folders: &[String], roots: &Roots, others: &[std::path::PathBuf]) -> Vec<String> {
    let folders: Vec<String> = folders
        .iter()
        .map(|f| safety::resolve(Path::new(f)))
        .filter(|f| safety::check_path(f, roots, others).is_ok())
        .filter_map(|f| norm(&f))
        .collect();
    targets
        .iter()
        .filter_map(|t| match t {
            Target::RegKey { key } if safety::check_key(key).is_err() => Some(key),
            _ => None,
        })
        .filter(|key| folders.iter().any(|f| is_registration(key, f)))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use winreg::enums::HKEY_CURRENT_USER;

    /// Class keys of the test's own under HKEY_CURRENT_USER, removed again when it ends.
    struct Classes(Vec<String>);

    impl Classes {
        fn command(&mut self, class: &str, verb: &str, command: &str) {
            self.0.push(class.split('\\').take(if class.starts_with("CLSID") || class.starts_with("Applications") { 2 } else { 1 }).collect::<Vec<_>>().join("\\"));
            let path = format!(r"Software\Classes\{class}\shell\{verb}\command");
            RegKey::predef(HKEY_CURRENT_USER).create_subkey(path).unwrap().0.set_value("", &command).unwrap();
        }
    }

    impl Drop for Classes {
        fn drop(&mut self) {
            for class in self.0.iter().filter(|c| c.contains("RidTest")) {
                let _ = RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(format!(r"Software\Classes\{class}"));
            }
        }
    }

    #[test]
    fn registrations_are_the_programs_only_when_they_run_its_files() {
        let folder = r"c:\ridtest\classes app";
        let exe = r#""C:\RidTest\Classes App\app.exe" "%1""#;
        let mut classes = Classes(Vec::new());
        classes.command("RidTestClasses.own", "open", exe);
        classes.command("RidTestClasses.own", "print", exe);
        classes.command("RidTestClasses.mixed", "open", r"C:\Windows\notepad.exe %1");
        classes.command("RidTestClasses.mixed", "edit", exe);
        classes.command("RidTestClasses.other", "open", r#""C:\RidTest\Classes App 2\app.exe" "%1""#);
        classes.command(r"Applications\RidTestClasses.exe", "open", exe);

        let mut found: Vec<String> = registered(folder).into_iter().map(|k| k.replace(r"HKCU\SOFTWARE\Classes\", "")).collect();
        found.sort();
        assert_eq!(found, [r"Applications\RidTestClasses.exe", r"RidTestClasses.mixed\shell\edit", "RidTestClasses.own"]);

        let key = |k: &str| Target::RegKey { key: format!(r"HKCU\Software\Classes\{k}") };
        let roots = safety::tests::roots();
        let asked = ["RidTestClasses.own", "RidTestClasses.mixed", r"RidTestClasses.mixed\shell\edit", "RidTestClasses.other", r"RidTestClasses.own\shell", "CLSID", ".txt"];
        let allowed = proven(&asked.map(key), &[r"C:\RidTest\Classes App".into()], &roots, &[]);
        assert_eq!(allowed, [r"HKCU\Software\Classes\RidTestClasses.own", r"HKCU\Software\Classes\RidTestClasses.mixed\shell\edit"]);
        // A folder that is no program's cannot vouch for anything.
        assert!(proven(&[key("RidTestClasses.mixed")], &[r"C:\Windows".into()], &roots, &[]).is_empty());
    }

    #[test]
    fn classes_of_windows_stay() {
        let ours = [("open".to_string(), true)];
        assert!(!whole_class("HKLM", "", "http", &ours) && !whole_class("HKLM", "", "txtfile", &ours));
        assert!(!whole_class("HKCU", "", "Directory", &ours) && !whole_class("HKCU", "", ".txt", &ours));
        assert!(!whole_class("HKLM", "SystemFileAssociations", "image", &ours));
        assert!(whole_class("HKLM", "", "Tool.Document", &ours) && !whole_class("HKLM", "", "Tool.Document", &[]));
        assert!(!own_verb("HKLM", "txtfile", "open") && own_verb("HKLM", "txtfile", "OpenWithTool"));
    }
}
