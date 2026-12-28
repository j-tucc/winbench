//! Winbench runs browser benchmarks on one computer for another one on the same network.

pub mod agent;
pub mod chrome;
pub mod files;
pub mod find;
pub mod identity;
pub mod log;
pub mod machine;
pub mod pair;
pub mod run;
pub mod tunnel;
pub mod update;
pub mod wire;

#[cfg(windows)]
pub mod install;
#[cfg(windows)]
pub mod tray;
#[cfg(windows)]
pub mod win;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
