//! Secrets the user hands to Rid, kept in Windows Credential Manager under their own account
//! instead of in the preferences file. Windows protects them with the user's logon.

use std::io;
use windows::Win32::Foundation::ERROR_NOT_FOUND;
use windows::Win32::Security::Credentials::{
    CRED_FLAGS, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW, CredWriteW,
};
use windows::core::{HSTRING, PWSTR};

/// The key of the user's own AI provider.
pub const AI_KEY: &str = "Rid Uninstaller/ai-api-key";
/// The password of the proxy for updates.
pub const PROXY_PASSWORD: &str = "Rid Uninstaller/update-proxy";

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// The secret stored under `target`, if there is one.
pub fn get(target: &str) -> io::Result<Option<String>> {
    let mut found: *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: `found` receives a buffer owned by Windows, released with CredFree below.
    match unsafe { CredReadW(&HSTRING::from(target), CRED_TYPE_GENERIC, None, &mut found) } {
        Ok(()) => {}
        Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => return Ok(None),
        Err(e) => return Err(io::Error::other(e)),
    }
    // SAFETY: CredReadW succeeded, so `found` points to a credential whose blob is
    // `CredentialBlobSize` bytes long; nothing is read after CredFree.
    let text = unsafe {
        let credential = &*found;
        let bytes = std::slice::from_raw_parts(credential.CredentialBlob, credential.CredentialBlobSize as usize);
        let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let text = String::from_utf16_lossy(&units);
        CredFree(found as *const _);
        text
    };
    Ok(Some(text))
}

/// Stores `secret` under `target`, replacing what was there.
pub fn set(target: &str, secret: &str) -> io::Result<()> {
    let mut name = wide(target);
    let mut user = wide("Rid Uninstaller");
    let mut blob: Vec<u8> = secret.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let credential = CREDENTIALW {
        Flags: CRED_FLAGS(0),
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(name.as_mut_ptr()),
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        UserName: PWSTR(user.as_mut_ptr()),
        ..Default::default()
    };
    // SAFETY: every pointer in `credential` stays valid for the duration of the call.
    let result = unsafe { CredWriteW(&credential, 0) };
    blob.fill(0);
    result.map_err(io::Error::other)
}

/// Removes the secret under `target`; one that is not there is not an error.
pub fn delete(target: &str) -> io::Result<()> {
    // SAFETY: a plain call with a NUL-terminated name.
    match unsafe { CredDeleteW(&HSTRING::from(target), CRED_TYPE_GENERIC, None) } {
        Ok(()) => Ok(()),
        Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => Ok(()),
        Err(e) => Err(io::Error::other(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_reads_and_removes() {
        let target = format!("Rid Uninstaller/test-{}", std::process::id());
        // A session without a credential vault (a key-based SSH logon, a service) cannot store anything:
        // there is nothing to test there.
        match get(&target) {
            Err(e) if e.to_string().contains("0x80070520") => return,
            found => assert_eq!(found.unwrap(), None),
        }
        set(&target, "sk-测试 key").unwrap();
        assert_eq!(get(&target).unwrap().as_deref(), Some("sk-测试 key"));
        set(&target, "second").unwrap();
        assert_eq!(get(&target).unwrap().as_deref(), Some("second"));
        delete(&target).unwrap();
        assert_eq!(get(&target).unwrap(), None);
        delete(&target).unwrap();
    }
}
