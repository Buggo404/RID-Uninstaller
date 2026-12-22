//! Which installed program a file, shortcut or folder belongs to. Only looks: nothing given
//! here is ever run, and a folder given here is never itself something to remove.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::inventory::{App, Category};
use crate::safety::{self, Roots, norm, within};
use crate::{links, scan, startup};

/// Why there is no single answer.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// The item itself is gone.
    Missing,
    /// The shortcut points to something that is gone.
    TargetMissing,
    Unreadable,
    /// Neither a shortcut, a program nor a folder.
    Unsupported,
    /// The shortcut opens a Store app or another shell item, and it matches no installed package.
    ShellEntry,
    /// A part of Windows, or a folder many programs share.
    System,
    /// It exists, but no installed program claims it: a portable program, usually.
    NotInstalled,
    /// The folder is no program's own, but the programs in `app_ids` are installed inside it.
    Contains,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct Identified {
    pub path: String,
    /// What a shortcut leads to.
    pub target: Option<String>,
    /// One id is the answer, unless `reason` is set; several are for the user to choose from.
    pub app_ids: Vec<String>,
    pub reason: Option<Reason>,
}

/// `all` should have its Windows Installer locations filled in (`inventory::complete`).
pub fn identify(path: &Path, all: &[App], roots: &Roots) -> Identified {
    let _com = links::Com::init();
    let mut target = None;
    let (apps, reason) = match look_up(path, all, roots, &mut target) {
        Ok(apps) => (apps, None),
        Err((apps, reason)) => (apps, Some(reason)),
    };
    let app_ids = apps.into_iter().map(|a| a.id.clone()).collect();
    Identified { path: path.to_string_lossy().into_owned(), target, app_ids, reason }
}

type Answer<'a> = Result<Vec<&'a App>, (Vec<&'a App>, Reason)>;

fn look_up<'a>(path: &Path, all: &'a [App], roots: &Roots, target: &mut Option<String>) -> Answer<'a> {
    let no = |reason| Err((Vec::new(), reason));
    let is_dir = match fs::metadata(path) {
        Ok(meta) => meta.is_dir(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return no(Reason::Missing),
        Err(_) => return no(Reason::Unreadable),
    };
    let extension = path.extension().map(|x| x.to_ascii_lowercase()).unwrap_or_default();
    if is_dir || extension == "exe" {
        return by_path(path, all, roots, Reason::Missing);
    }
    if extension != "lnk" {
        return no(Reason::Unsupported);
    }
    if let Some(code) = links::msi_product(path) {
        let product = all.iter().find(|a| a.is_msi && a.id.rsplit(':').next().is_some_and(|k| k.eq_ignore_ascii_case(&code)));
        *target = Some(code);
        return product.map(|a| vec![a]).ok_or((Vec::new(), Reason::NotInstalled));
    }
    let Some(link) = links::read(path) else { return no(Reason::Unreadable) };
    if let Some(file) = link.path {
        let file = startup::expand_env(&file.to_string_lossy());
        *target = Some(file.clone());
        return by_path(Path::new(&file), all, roots, Reason::TargetMissing);
    }
    let package = link.item.as_deref().and_then(|item| store_app(item, all));
    *target = link.item;
    package.map(|a| vec![a]).ok_or((Vec::new(), Reason::ShellEntry))
}

fn by_path<'a>(path: &Path, all: &'a [App], roots: &Roots, gone: Reason) -> Answer<'a> {
    let forms = forms(path);
    let inside = |dir: &str| forms.iter().any(|p| within(p, dir));
    let folders: Vec<(&App, Vec<String>)> = all.iter().map(|a| (a, folders_of(a, roots))).collect();

    // The innermost program folder decides: a component inside a suite is the component.
    // Its uninstaller may still work when the file itself is gone, so this comes first.
    let depth = |dirs: &[String]| dirs.iter().filter(|d| inside(d)).map(|d| d.matches('\\').count()).max();
    if let Some(deepest) = folders.iter().filter_map(|(_, dirs)| depth(dirs)).max() {
        return Ok(preferred(folders.iter().filter(|(_, dirs)| depth(dirs) == Some(deepest)).map(|(a, _)| *a).collect()));
    }
    let in_windows = norm(&roots.windows).is_some_and(|w| inside(&w));
    if !in_windows {
        // Installers that register no folder still name the program's file as its icon.
        let shown: Vec<&App> = all.iter().filter(|a| icon_file(a).is_some_and(|i| forms.contains(&i))).collect();
        if !shown.is_empty() {
            return Ok(preferred(shown));
        }
    }

    let no = |reason| Err((Vec::new(), reason));
    let is_dir = match fs::metadata(path) {
        Ok(meta) => meta.is_dir(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return no(gone),
        Err(_) => return no(Reason::Unreadable),
    };
    if in_windows {
        return no(Reason::System);
    }
    if norm(&roots.local.join(r"Microsoft\WindowsApps")).is_some_and(|aliases| inside(&aliases)) {
        return no(Reason::ShellEntry);
    }
    if is_dir {
        if safety::check_path(&safety::resolve(path), roots, &[]).is_err() {
            return no(Reason::System);
        }
        let held: Vec<&App> =
            folders.iter().filter(|(_, dirs)| dirs.iter().any(|d| forms.iter().any(|p| within(d, p)))).map(|(a, _)| *a).collect();
        if !held.is_empty() {
            return Err((preferred(held), Reason::Contains));
        }
    }
    no(Reason::NotInstalled)
}

/// A path as written and with its parent resolved, for comparing: either side may go through a junction.
fn forms(path: &Path) -> Vec<String> {
    let mut forms: Vec<String> = [norm(path), norm(&safety::resolve(path))].into_iter().flatten().collect();
    forms.dedup();
    forms
}

/// The folder a program is installed in. Shared places (Program Files itself, a drive) say
/// nothing about ownership and are left out.
fn folders_of(app: &App, roots: &Roots) -> Vec<String> {
    let dir = if app.install_location.is_empty() { scan::uninstaller_dir(app) } else { Some(PathBuf::from(&app.install_location)) };
    match dir {
        Some(dir) if safety::check_path(&safety::resolve(&dir), roots, &[]).is_ok() => forms(&dir),
        _ => Vec::new(),
    }
}

/// `"C:\App\app.exe",0` -> `c:\app\app.exe`
fn icon_file(app: &App) -> Option<String> {
    let icon = app.icon.trim();
    let file = match icon.rsplit_once(',') {
        Some((file, index)) if index.trim().parse::<i32>().is_ok() => file,
        _ => icon,
    };
    norm(Path::new(&startup::expand_env(file.trim().trim_matches('"'))))
}

/// Entries that only repeat another one do not make the answer ambiguous: updates of a program
/// that is there itself, and hidden components beside a visible program.
fn preferred(found: Vec<&App>) -> Vec<&App> {
    let ids: Vec<&str> = found.iter().map(|a| a.id.as_str()).collect();
    let visible = found.iter().any(|a| a.category != Category::Hidden);
    found
        .iter()
        .copied()
        .filter(|a| !a.parent.as_deref().is_some_and(|p| ids.contains(&p)) && (!visible || a.category != Category::Hidden))
        .collect()
}

/// A Store shortcut names `<name>_<publisher hash>!<app>`; the installed package's full name is
/// `<name>_<version>_<architecture>_<resource>_<publisher hash>`.
fn store_app<'a>(item: &str, all: &'a [App]) -> Option<&'a App> {
    let family = item.rsplit('\\').next()?.split_once('!')?.0;
    let (name, publisher) = family.rsplit_once('_')?;
    all.iter().find(|a| {
        a.id.strip_prefix("APPX:").is_some_and(|full| {
            full.split('_').next().is_some_and(|n| n.eq_ignore_ascii_case(name))
                && full.rsplit('_').next().is_some_and(|p| p.eq_ignore_ascii_case(publisher))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Sandbox;

    fn app(id: &str, location: &Path) -> App {
        App { id: id.into(), name: id.into(), install_location: location.to_string_lossy().into_owned(), ..App::default() }
    }

    fn ids(found: &Identified) -> Vec<&str> {
        found.app_ids.iter().map(String::as_str).collect()
    }

    fn shortcut(s: &Sandbox, name: &str, to: &Path) -> PathBuf {
        startup::add(startup::AddTo::FolderUser, name, &to.to_string_lossy(), "", &s.roots()).unwrap();
        s.0.join(r"Profile\Roaming\Microsoft\Windows\Start Menu\Programs\Startup").join(format!("{name}.lnk"))
    }

    #[test]
    fn shortcut_program_and_folder_lead_to_the_same_program() {
        let s = Sandbox::new("owner-same");
        let exe = s.file(r"PF\Tool\bin\tool.exe");
        let all = [app("tool", &s.0.join(r"PF\Tool")), app("other", &s.dir(r"PF\Tool 2"))];
        let lnk = shortcut(&s, "Tool", &exe);
        for path in [&lnk, &exe, &s.0.join(r"PF\Tool"), &s.0.join(r"PF\Tool\bin")] {
            let found = identify(path, &all, &s.roots());
            assert_eq!((ids(&found), found.reason), (vec!["tool"], None), "{}", path.display());
        }
        assert!(identify(&lnk, &all, &s.roots()).target.is_some_and(|t| t.ends_with("tool.exe")));
    }

    #[test]
    fn innermost_program_wins_and_a_shared_folder_is_for_the_user_to_choose() {
        let s = Sandbox::new("owner-nested");
        let roots = s.roots();
        let (part, suite) = (s.file(r"Suite\Part\part.exe"), s.file(r"Suite\suite.exe"));
        let mut all = vec![app("suite", &s.0.join("Suite")), app("part", &s.0.join(r"Suite\Part"))];
        assert_eq!(ids(&identify(&part, &all, &roots)), ["part"]);
        assert_eq!(ids(&identify(&suite, &all, &roots)), ["suite"]);
        all.push(app("twin", &s.0.join("Suite")));
        assert_eq!(ids(&identify(&suite, &all, &roots)), ["suite", "twin"]);
        // An update of it, or a hidden component beside it, is no second candidate.
        all[2].parent = Some("suite".into());
        assert_eq!(ids(&identify(&suite, &all, &roots)), ["suite"]);
        all[2].parent = None;
        all[2].category = Category::Hidden;
        assert_eq!(ids(&identify(&suite, &all, &roots)), ["suite"]);
    }

    #[test]
    fn a_folder_around_programs_only_suggests_them() {
        let s = Sandbox::new("owner-around");
        let roots = s.roots();
        let all = [app("a", &s.dir(r"Vendor\A")), app("shared", &s.dir("PF"))];
        let found = identify(&s.0.join("Vendor"), &all, &roots);
        assert_eq!((ids(&found), found.reason), (vec!["a"], Some(Reason::Contains)));
        // Program Files is nobody's, whatever an entry registered.
        let found = identify(&s.0.join("PF"), &all, &roots);
        assert_eq!((ids(&found), found.reason), (vec![], Some(Reason::System)));
        assert_eq!(identify(&s.file(r"PF\loose.exe"), &all, &roots).reason, Some(Reason::NotInstalled));
    }

    #[test]
    fn what_cannot_be_matched_says_why() {
        let s = Sandbox::new("owner-why");
        let roots = s.roots();
        let why = |path: &Path| identify(path, &[], &roots).reason;
        assert_eq!(why(&s.0.join("gone.lnk")), Some(Reason::Missing));
        assert_eq!(why(&s.file("notes.txt")), Some(Reason::Unsupported));
        assert_eq!(why(&s.file(r"Portable\app.exe")), Some(Reason::NotInstalled));
        assert_eq!(why(&s.file(r"Windows\System32\cmd.exe")), Some(Reason::System));
        assert_eq!(why(&s.file("garbage.lnk")), Some(Reason::Unreadable));
        let exe = s.file(r"Old\old.exe");
        let lnk = shortcut(&s, "Old", &exe);
        fs::remove_dir_all(s.0.join("Old")).unwrap();
        assert_eq!(why(&lnk), Some(Reason::TargetMissing));
        // Still listed as installed: its uninstaller is worth offering although the file is gone.
        assert_eq!(ids(&identify(&lnk, &[app("old", &s.0.join("Old"))], &roots)), ["old"]);
    }

    #[test]
    fn icon_names_the_program_when_no_folder_does() {
        let s = Sandbox::new("owner-icon");
        let exe = s.file(r"Stuff\app.exe");
        let mut a = app("a", Path::new(""));
        a.icon = format!("\"{}\",0", exe.display());
        assert_eq!(ids(&identify(&exe, &[a], &s.roots())), ["a"]);
    }

    #[test]
    fn store_entries_match_by_package_family() {
        let all = [app("APPX:Vendor.App_1.2.3.0_x64__8wekyb3d8bbwe", Path::new("")), app("APPX:Vendor.AppTwo_1.0.0.0_x64__8wekyb3d8bbwe", Path::new(""))];
        assert_eq!(store_app(r"::{4234D49B-0245-4DF3-B780-3893943456E1}\Vendor.AppTwo_8wekyb3d8bbwe!App", &all).map(|a| &a.id), Some(&all[1].id));
        assert!(store_app("Vendor.App_other00000000!App", &all).is_none());
        assert!(store_app("Some.Desktop.Program", &all).is_none());
    }
}
