/// The server that answers for leftover rules and new versions.
/// RID_SERVER at build time points a build at another one (a local test set-up, say).
pub const SERVER: &str = match option_env!("RID_SERVER") {
    Some(address) if !address.is_empty() => address,
    _ => "https://rid.bitheart.top",
};

/// Whether the user switched off everything that goes to `SERVER`: cleanup rules, RID's own updates and
/// the project's AI answers. Read from the preferences each time, so the window, its helper and the
/// command line follow one switch.
pub fn offline() -> bool {
    // Tests must not depend on the preferences of whoever runs them.
    if cfg!(test) {
        return false;
    }
    // An elevated helper may run under another account; the switch is the user's it works for.
    let dir = match elevation::acting_for() {
        Some(user) if !paths::is_portable() => user.roaming.join("Rid Uninstaller"),
        _ => paths::data_dir(),
    };
    std::fs::read(dir.join("preferences.json")).is_ok_and(|bytes| asks_offline(&bytes))
}

fn asks_offline(preferences: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(preferences).is_ok_and(|p| p["offline"] == true)
}

#[cfg(test)]
mod offline_tests {
    #[test]
    fn only_a_true_switch_takes_rid_offline() {
        assert!(super::asks_offline(br#"{"offline":true}"#));
        for other in [&br#"{"offline":false}"#[..], br#"{"offline":"true"}"#, b"{}", b"not json"] {
            assert!(!super::asks_offline(other));
        }
    }
}

pub mod ai;
pub mod classes;
pub mod cmdline;
pub mod downloads;
pub mod dropfiles;
pub mod elevation;
pub mod facts;
pub mod fonts;
pub mod icons;
mod innolog;
pub mod installer;
pub mod inventory;
pub mod links;
pub mod msi;
pub mod names;
pub mod ops;
pub mod orphans;
pub mod owner;
pub mod paths;
pub mod pipe;
pub mod procs;
pub mod proxy;
mod pty;
pub mod rules;
pub mod safety;
pub mod scan;
pub mod secrets;
pub mod selfupdate;
pub mod shell;
pub mod sources;
pub mod startup;
pub mod tasks;
pub mod trace;
pub mod traced;
#[cfg(test)]
mod testutil;
pub mod uninstall;
pub mod unlisted;
pub mod updates;
pub mod upgrade;
pub mod usage;
pub mod webview;
pub mod worker;
