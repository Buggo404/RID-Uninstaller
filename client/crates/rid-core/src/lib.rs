/// The server that answers for leftover rules and new versions.
/// RID_SERVER at build time points a build at another one (a local test set-up, say).
pub const SERVER: &str = match option_env!("RID_SERVER") {
    Some(address) if !address.is_empty() => address,
    _ => "https://rid.bitheart.top",
};

pub mod ai;
pub mod classes;
pub mod cmdline;
pub mod downloads;
pub mod dropfiles;
pub mod elevation;
pub mod facts;
pub mod icons;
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
pub mod updates;
pub mod upgrade;
pub mod usage;
pub mod worker;
