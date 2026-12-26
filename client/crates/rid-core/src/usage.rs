//! Records Windows itself keeps of programs that were run: the tray icon's settings, how often a window was
//! switched to, names shown in menus, compatibility checks. They do nothing once the program is gone, and
//! nothing depends on them, so they are found and may be removed, but are never selected by default.
//!
//! Not looked at: records only Windows' own account may change (background activity) and those kept as
//! undocumented blocks shared with other programs (the Start menu's store).

use crate::safety::{Denied, Roots, norm};
use crate::scan::{Target, open, runs_from};

const TRAY: &str = r"Control Panel\NotifyIconSettings";

/// Lists whose value names are the program files.
const LISTS: [&str; 8] = [
    r"SOFTWARE\Classes\Local Settings\Software\Microsoft\Windows\Shell\MuiCache",
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\FeatureUsage\AppBadgeUpdated",
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\FeatureUsage\AppLaunch",
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\FeatureUsage\AppSwitched",
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\FeatureUsage\ShowJumpView",
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\AppCompatFlags\Compatibility Assistant\Persisted",
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\AppCompatFlags\Compatibility Assistant\Store",
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\AppCompatFlags\Layers",
];

/// Some lists write a well-known folder as its identifier: `{6D80...}\App\app.exe`.
fn spelled_out(path: &str, roots: &Roots) -> String {
    let Some((id, rest)) = path.split_once('\\').filter(|(id, _)| id.starts_with('{')) else { return path.into() };
    let folder = match id.to_ascii_uppercase().as_str() {
        "{6D809377-6AF0-444B-8957-A3773F02200E}" | "{905E63B6-C1BF-494E-B29C-65B732D3D21A}" => roots.program_files.first().cloned(),
        "{7C5A40EF-A0FB-4BFC-874A-C0F2E0B9FA8E}" => roots.program_files.get(1).cloned(),
        "{5CD7AEE2-2219-4A67-B85D-6C9CE15660CB}" => Some(roots.local.join("Programs")),
        "{F1B32785-6FBA-4FCF-9D55-7B8E7F157091}" => Some(roots.local.clone()),
        "{3EB685DB-65F9-4CF6-A03A-E3EF65729F3D}" => Some(roots.roaming.clone()),
        _ => None,
    };
    folder.map_or_else(|| path.into(), |f| f.join(rest).to_string_lossy().into_owned())
}

/// What Windows noted about the files in `program` (a folder in `norm` form).
pub fn records(program: &str, roots: &Roots) -> Vec<Target> {
    let ours = |path: &str| runs_from(&spelled_out(path, roots), program);
    let mut found = Vec::new();
    if let Some(tray) = open("HKCU", TRAY) {
        for id in tray.enum_keys().flatten() {
            if tray.open_subkey(&id).and_then(|k| k.get_value::<String, _>("ExecutablePath")).is_ok_and(|exe| ours(&exe)) {
                found.push(Target::RegKey { key: format!(r"HKCU\{TRAY}\{id}") });
            }
        }
    }
    for list in LISTS {
        for (name, _) in open("HKCU", list).iter().flat_map(|k| k.enum_values().flatten()) {
            if ours(&name) {
                found.push(Target::RegValue { key: format!(r"HKCU\{list}"), name });
            }
        }
    }
    found
}

/// May this key be removed as such a record? Only one icon's own entry in the user's list.
pub fn check_key(key: &str) -> Result<(), Denied> {
    let id = key.get(..5).filter(|h| h.eq_ignore_ascii_case(r"HKCU\")).and_then(|_| {
        let rest = &key[5..];
        rest.get(..TRAY.len()).filter(|t| t.eq_ignore_ascii_case(TRAY))?;
        rest[TRAY.len()..].strip_prefix('\\')
    });
    if id.is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())) { Ok(()) } else { Err(Denied::Protected) }
}

/// May this value be removed as such a record? Only one named after a program file, from one of the lists.
pub fn check_value(key: &str, name: &str) -> Result<(), Denied> {
    let listed = key.split_once('\\').is_some_and(|(hive, path)| {
        hive.eq_ignore_ascii_case("HKCU") && LISTS.iter().any(|l| l.eq_ignore_ascii_case(path))
    });
    let file = norm(std::path::Path::new(name)).is_some() || name.starts_with('{');
    if listed && file && name.contains('\\') { Ok(()) } else { Err(Denied::Protected) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::safety::tests::roots;

    #[test]
    fn only_single_records_may_go() {
        assert!(check_key(r"HKCU\Control Panel\NotifyIconSettings\4886567038864383470").is_ok());
        for bad in [
            r"HKCU\Control Panel\NotifyIconSettings",
            r"HKCU\Control Panel\NotifyIconSettings\",
            r"HKCU\Control Panel\NotifyIconSettings\12\34",
            r"HKCU\Control Panel\Desktop",
            r"HKLM\Control Panel\NotifyIconSettings\12",
        ] {
            assert!(check_key(bad).is_err(), "{bad}");
        }
        let layers = r"HKCU\Software\Microsoft\Windows NT\CurrentVersion\AppCompatFlags\Layers";
        assert!(check_value(layers, r"C:\App\app.exe").is_ok());
        assert!(check_value(layers, r"{6D809377-6AF0-444B-8957-A3773F02200E}\App\app.exe").is_ok());
        assert!(check_value(layers, "LangID").is_err());
        assert!(check_value(&layers.replace("HKCU", "HKLM"), r"C:\App\app.exe").is_err());
        assert!(check_value(r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer", r"C:\App\app.exe").is_err());
    }

    #[test]
    fn folders_written_as_identifiers_are_read() {
        let r = roots();
        assert_eq!(spelled_out(r"{6D809377-6AF0-444B-8957-A3773F02200E}\App\app.exe", &r), r"C:\Program Files\App\app.exe");
        assert_eq!(spelled_out(r"{00000000-0000-0000-0000-000000000000}\App\app.exe", &r), r"{00000000-0000-0000-0000-000000000000}\App\app.exe");
        assert_eq!(spelled_out(r"D:\App\app.exe", &r), r"D:\App\app.exe");
    }
}
