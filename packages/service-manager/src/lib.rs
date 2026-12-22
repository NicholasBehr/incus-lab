//! Shared operator protocol. The host and workstation are compiled separately.
pub mod protocol;

#[cfg(all(feature = "host", target_os = "linux"))]
pub mod host;
#[cfg(feature = "workstation")]
pub mod maintenance;
#[cfg(feature = "workstation")]
pub mod workstation;

pub mod cli;
#[cfg(feature = "workstation")]
pub mod console;
#[cfg(all(feature = "host", target_os = "linux"))]
mod deployment;
#[cfg(all(feature = "host", target_os = "linux"))]
pub mod gateway;
