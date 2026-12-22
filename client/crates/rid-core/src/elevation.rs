//! Whose rights Rid runs with, and the user an elevated helper works for.
//!
//! The window runs with the user's ordinary rights. Work that needs an administrator is done by a
//! short-lived copy of Rid started through UAC (see `worker`). That copy may run under another
//! account (an administrator's, when the user is a standard user), so it must not take "the current
//! user" from its own token: it acts on the profile and registry hive of the user who asked.

use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_USER, TokenElevation, TokenUser};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::PWSTR;

struct Token(HANDLE);

impl Drop for Token {
    fn drop(&mut self) {
        // SAFETY: the handle came from OpenProcess or OpenProcessToken and is closed once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn own_token() -> io::Result<Token> {
    let mut token = HANDLE::default();
    // SAFETY: the pseudo handle of the current process is always valid; `token` receives a new handle.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.map_err(io::Error::other)?;
    Ok(Token(token))
}

/// Does this process have administrator rights in effect (elevated, or UAC switched off)?
pub fn is_elevated() -> bool {
    let Ok(token) = own_token() else { return false };
    let mut elevation = TOKEN_ELEVATION::default();
    let mut len = 0;
    // SAFETY: `elevation` is the structure this class fills, with its exact size.
    unsafe {
        GetTokenInformation(token.0, TokenElevation, Some((&raw mut elevation).cast()), size_of::<TOKEN_ELEVATION>() as u32, &mut len)
            .is_ok()
            && elevation.TokenIsElevated != 0
    }
}

/// The SID of the account this process runs as, in `S-1-5-21-...` form.
pub fn own_sid() -> io::Result<String> {
    sid_of_token(&own_token()?)
}

/// The SID of the account process `pid` runs as.
pub fn sid_of_process(pid: u32) -> io::Result<String> {
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    // SAFETY: both handles are closed by the guards below.
    unsafe {
        let process = Token(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).map_err(io::Error::other)?);
        let mut token = HANDLE::default();
        OpenProcessToken(process.0, TOKEN_QUERY, &mut token).map_err(io::Error::other)?;
        sid_of_token(&Token(token))
    }
}

/// The profile folder Windows has on record for the account `sid`.
pub fn profile_of(sid: &str) -> io::Result<PathBuf> {
    if !User::valid_sid(sid) {
        return Err(io::Error::other("not a valid user SID"));
    }
    let key = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE)
        .open_subkey(format!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\{sid}"))?;
    let raw: String = key.get_value("ProfileImagePath")?;
    // Stored as REG_EXPAND_SZ, usually `%SystemDrive%\Users\name`.
    let mut out = String::new();
    let mut rest = raw.as_str();
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) => {
                out.push_str(&std::env::var(&after[..end]).unwrap_or_default());
                rest = &after[end + 1..];
            }
            None => {
                out.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    Ok(PathBuf::from(out))
}

fn sid_of_token(token: &Token) -> io::Result<String> {
    let mut len = 0;
    // SAFETY: the first call only asks for the size; the second fills a buffer of that size, whose
    // TOKEN_USER points into the same buffer. The string from ConvertSidToStringSidW is freed here.
    unsafe {
        let _ = GetTokenInformation(token.0, TokenUser, None, 0, &mut len);
        let mut buf = vec![0u8; len as usize];
        GetTokenInformation(token.0, TokenUser, Some(buf.as_mut_ptr().cast()), len, &mut len).map_err(io::Error::other)?;
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut text).map_err(io::Error::other)?;
        let sid = text.to_string().map_err(io::Error::other);
        LocalFree(Some(HLOCAL(text.0.cast())));
        sid
    }
}

/// The user an elevated helper acts for: their SID (for their registry hive, `HKEY_USERS\<sid>`)
/// and their folders. Sent by the window, which reads them from its own, unelevated token, and
/// checked by the helper against the token of the window's process before it is used.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct User {
    pub sid: String,
    pub profile: PathBuf,
    pub roaming: PathBuf,
    pub local: PathBuf,
    pub local_low: PathBuf,
    pub desktop: PathBuf,
    pub start_menu: PathBuf,
}

impl User {
    /// The user this process runs as.
    pub fn current() -> io::Result<User> {
        let roots = crate::safety::Roots::from_system();
        Ok(User {
            sid: own_sid()?,
            profile: roots.profile,
            roaming: roots.roaming,
            local: roots.local,
            local_low: roots.local_low,
            desktop: roots.desktops.first().cloned().unwrap_or_default(),
            start_menu: roots.start_menus.first().cloned().unwrap_or_default(),
        })
    }

    /// A SID as Windows prints it: `S-1-` and numbers. Anything else must never reach a registry path.
    pub fn valid_sid(sid: &str) -> bool {
        sid.len() < 200 && sid.starts_with("S-1-") && sid[4..].split('-').all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    }
}

/// The user whose `HKEY_CURRENT_USER` and folders this process works on. Unset, it is the account
/// the process runs as; an elevated helper sets it to the user who started it.
static ACTING_FOR: std::sync::OnceLock<User> = std::sync::OnceLock::new();

/// Makes this process act for `user`. Only once, at the start of an elevated helper.
pub fn act_for(user: User) -> io::Result<()> {
    if !User::valid_sid(&user.sid) {
        return Err(io::Error::other("not a valid user SID"));
    }
    ACTING_FOR.set(user).map_err(|_| io::Error::other("already acting for a user"))
}

pub fn acting_for() -> Option<&'static User> {
    ACTING_FOR.get()
}

/// `HKEY_CURRENT_USER` of the user this process works for: the real one, or `HKEY_USERS\<sid>` in a
/// helper working for someone else. Returns the hive and the prefix to put before a subkey path.
pub fn current_user_hive() -> (winreg::RegKey, String) {
    match acting_for() {
        Some(user) => (winreg::RegKey::predef(winreg::enums::HKEY_USERS), format!("{}\\", user.sid)),
        None => (winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER), String::new()),
    }
}

/// Opens `path` under the acting user's `HKEY_CURRENT_USER`.
pub fn hkcu_open(path: &str, flags: u32) -> io::Result<winreg::RegKey> {
    let (hive, prefix) = current_user_hive();
    hive.open_subkey_with_flags(format!("{prefix}{path}"), flags)
}

/// Creates (or opens) `path` under the acting user's `HKEY_CURRENT_USER`.
pub fn hkcu_create(path: &str, flags: u32) -> io::Result<winreg::RegKey> {
    let (hive, prefix) = current_user_hive();
    hive.create_subkey_with_flags(format!("{prefix}{path}"), flags).map(|(k, _)| k)
}

/// `DOMAIN\\name` of the user this process works for, as the Task Scheduler wants it.
pub fn acting_account() -> io::Result<String> {
    let Some(user) = acting_for() else {
        return Ok(format!(
            "{}\\{}",
            std::env::var("USERDOMAIN").unwrap_or_default(),
            std::env::var("USERNAME").map_err(io::Error::other)?
        ));
    };
    account_of(&user.sid)
}

/// Looks up the account name of a SID.
pub fn account_of(sid: &str) -> io::Result<String> {
    use windows::Win32::Security::Authorization::ConvertStringSidToSidW;
    use windows::Win32::Security::{LookupAccountSidW, PSID, SID_NAME_USE};
    use windows::core::HSTRING;
    let mut psid = PSID::default();
    // SAFETY: `psid` receives a LocalAlloc'd SID, freed below; the name buffers are sized as passed.
    unsafe {
        ConvertStringSidToSidW(&HSTRING::from(sid), &mut psid).map_err(io::Error::other)?;
        let mut name = vec![0u16; 256];
        let mut domain = vec![0u16; 256];
        let (mut n, mut d) = (name.len() as u32, domain.len() as u32);
        let mut kind = SID_NAME_USE::default();
        let found = LookupAccountSidW(None, psid, Some(PWSTR(name.as_mut_ptr())), &mut n, Some(PWSTR(domain.as_mut_ptr())), &mut d, &mut kind);
        LocalFree(Some(HLOCAL(psid.0)));
        found.map_err(io::Error::other)?;
        Ok(format!("{}\\{}", String::from_utf16_lossy(&domain[..d as usize]), String::from_utf16_lossy(&name[..n as usize])))
    }
}

/// A process id's executable, for checking who is on the other end of a pipe.
pub fn image_of(pid: u32) -> Option<PathBuf> {
    crate::procs::image_path(pid).map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_own_identity() {
        let sid = own_sid().unwrap();
        assert!(User::valid_sid(&sid), "{sid}");
        let user = User::current().unwrap();
        assert!(user.profile.is_dir());
        assert!(user.local.starts_with(&user.profile));
        assert_eq!(sid_of_process(std::process::id()).unwrap(), sid);
        let recorded = crate::safety::norm(&profile_of(&sid).unwrap());
        assert_eq!(recorded, crate::safety::norm(&user.profile));
        let name = account_of(&sid).unwrap();
        assert!(name.contains('\\'), "{name}");
    }

    #[test]
    fn rejects_odd_sids() {
        for bad in ["", "S-1-", "S-1-5-..\\x", "S-1-5-21-1 ", "HKLM", "S-1-5-21-1\\Software"] {
            assert!(!User::valid_sid(bad), "{bad}");
        }
        assert!(User::valid_sid("S-1-5-21-1004336348-1177238915-682003330-512"));
    }
}
