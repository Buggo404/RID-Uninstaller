//! Turns the kernel's names into the ones users know: `\Device\HarddiskVolume3\x` to `C:\x`,
//! `\REGISTRY\MACHINE\x` to `HKLM\x`.

use windows::Win32::Storage::FileSystem::QueryDosDeviceW;
use windows::core::HSTRING;

pub struct Names {
    /// (device prefix in lower case, drive like `C:`)
    drives: Vec<(String, String)>,
    /// SID of the user whose hive is HKCU for this process.
    sid: String,
}

/// SID of the user this process works for: the name of their hive under `\REGISTRY\USER`. In an elevated
/// helper that is the user who asked, not the administrator account it may run as.
fn current_sid() -> String {
    match crate::elevation::acting_for() {
        Some(user) => user.sid.clone(),
        None => crate::elevation::own_sid().unwrap_or_default(),
    }
}

impl Names {
    pub fn new() -> Names {
        let mut drives = Vec::new();
        for letter in 'A'..='Z' {
            let drive = format!("{letter}:");
            let mut buf = [0u16; 512];
            // SAFETY: `buf` is a valid output buffer of the length passed.
            let len = unsafe { QueryDosDeviceW(&HSTRING::from(drive.as_str()), Some(&mut buf)) } as usize;
            if len > 0 {
                let end = buf.iter().position(|&c| c == 0).unwrap_or(len);
                drives.push((String::from_utf16_lossy(&buf[..end]).to_lowercase(), drive));
            }
        }
        Names { drives, sid: current_sid() }
    }

    /// `None` for paths that are not on a drive letter (pipes, mail slots, network redirectors).
    pub fn file(&self, nt_path: &str) -> Option<String> {
        // Process image names arrive in the object manager's DOS form, `\??\C:\...`.
        if let Some(dos) = nt_path.strip_prefix("\\??\\") {
            return Some(dos.to_string());
        }
        let lower = nt_path.to_lowercase();
        self.drives.iter().find_map(|(device, drive)| {
            let rest = lower.strip_prefix(device.as_str())?;
            (rest.is_empty() || rest.starts_with('\\')).then(|| format!("{drive}{}", &nt_path[device.len()..]))
        })
    }

    /// `HKLM\...` or `HKCU\...`. `None` for other users' hives and anything outside those two.
    pub fn key(&self, kernel_path: &str) -> Option<String> {
        let sep = '\\';
        let mut parts = kernel_path.trim_start_matches(sep).splitn(3, sep);
        if !parts.next()?.eq_ignore_ascii_case("REGISTRY") {
            return None;
        }
        let root = parts.next()?;
        let rest = parts.next().unwrap_or_default();
        if root.eq_ignore_ascii_case("MACHINE") {
            return Some(format!("HKLM{sep}{rest}"));
        }
        if !root.eq_ignore_ascii_case("USER") || self.sid.is_empty() {
            return None;
        }
        let (hive, below) = rest.split_once(sep).unwrap_or((rest, ""));
        if hive.eq_ignore_ascii_case(&self.sid) {
            Some(format!("HKCU{sep}{below}"))
        } else if hive.eq_ignore_ascii_case(&format!("{}_Classes", self.sid)) {
            // The per-user class registrations are mounted as their own hive.
            Some(format!("HKCU{sep}Software{sep}Classes{sep}{below}"))
        } else {
            None
        }
    }
}

impl Names {
    /// Whether a registry path is in the hive of a person other than the user this process works for. Happens
    /// when a standard user has an administrator approve the setup, which then runs as that administrator.
    /// The system's own accounts (`S-1-5-18` and the like) do not count: installers use them all the time.
    pub fn is_other_person(&self, kernel_path: &str) -> bool {
        let mut parts = kernel_path.trim_start_matches('\\').split('\\');
        let in_users = parts.next().is_some_and(|p| p.eq_ignore_ascii_case("REGISTRY")) && parts.next().is_some_and(|p| p.eq_ignore_ascii_case("USER"));
        let hive = parts.next().unwrap_or_default().to_uppercase();
        let sid = hive.strip_suffix("_CLASSES").unwrap_or(&hive);
        // Local and domain accounts, and Microsoft Entra ID ones.
        in_users && (sid.starts_with("S-1-5-21-") || sid.starts_with("S-1-12-1-")) && !self.sid.is_empty() && !sid.eq_ignore_ascii_case(&self.sid)
    }
}

impl Default for Names {
    fn default() -> Self {
        Names::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> Names {
        Names {
            drives: vec![
                (r"\device\harddiskvolume3".into(), "C:".into()),
                (r"\device\harddiskvolume31".into(), "D:".into()),
            ],
            sid: "S-1-5-21-1-2-3-1001".into(),
        }
    }

    #[test]
    fn device_paths_become_drive_paths() {
        let n = names();
        assert_eq!(n.file(r"\Device\HarddiskVolume3\Program Files\7-Zip\7z.exe").as_deref(), Some(r"C:\Program Files\7-Zip\7z.exe"));
        // A device name that merely starts with another one must not be mistaken for it.
        assert_eq!(n.file(r"\Device\HarddiskVolume31\Apps\a.exe").as_deref(), Some(r"D:\Apps\a.exe"));
        assert_eq!(n.file(r"\Device\HarddiskVolume3").as_deref(), Some("C:"));
        assert_eq!(n.file(r"\Device\NamedPipe\x"), None);
        assert_eq!(n.file(r"\Device\Mup\server\share\x"), None);
        assert_eq!(n.file(r"\??\C:\Windows\system32\reg.exe").as_deref(), Some(r"C:\Windows\system32\reg.exe"));
    }

    #[test]
    fn kernel_key_paths_become_hive_paths() {
        let n = names();
        assert_eq!(n.key(r"\REGISTRY\MACHINE\SOFTWARE\7-Zip").as_deref(), Some(r"HKLM\SOFTWARE\7-Zip"));
        assert_eq!(n.key(r"\REGISTRY\USER\S-1-5-21-1-2-3-1001\Software\7-Zip").as_deref(), Some(r"HKCU\Software\7-Zip"));
        assert_eq!(
            n.key(r"\REGISTRY\USER\S-1-5-21-1-2-3-1001_Classes\.7z").as_deref(),
            Some(r"HKCU\Software\Classes\.7z")
        );
        assert_eq!(n.key(r"\REGISTRY\USER\S-1-5-18\Software\X"), None);
        assert_eq!(n.key(r"\REGISTRY\USER\.DEFAULT\Software\X"), None);
        assert_eq!(n.key(r"\REGISTRY\A\{guid}\Root"), None);
        assert_eq!(n.key(r"\Device\x"), None);
    }

    #[test]
    fn another_persons_hive_is_told_from_the_systems() {
        let n = names();
        assert!(n.is_other_person(r"\REGISTRY\USER\S-1-5-21-1-2-3-1002\Software\X"));
        assert!(n.is_other_person(r"\REGISTRY\USER\S-1-5-21-1-2-3-1002_Classes\X"));
        for own in [r"\REGISTRY\USER\S-1-5-21-1-2-3-1001\Software\X", r"\REGISTRY\USER\S-1-5-18\Software\X", r"\REGISTRY\USER\.DEFAULT\X", r"\REGISTRY\MACHINE\SOFTWARE\X"] {
            assert!(!n.is_other_person(own), "{own}");
        }
    }

    #[test]
    fn this_machine_has_a_system_drive_and_a_user() {
        let n = Names::new();
        assert!(n.drives.iter().any(|(_, drive)| drive == "C:"));
        assert!(n.sid.starts_with("S-1-5-"), "{}", n.sid);
    }
}
