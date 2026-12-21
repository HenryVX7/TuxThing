mod adb;
mod checkup;
mod cli;
#[cfg(all(test, unix))]
mod fake;
mod forward;
mod install;
mod key;
mod manager;
mod ownership;
mod store;

pub use adb::Adb;
pub use checkup::Checkup;
pub use cli::{Command, run as run_command, service_store};
pub use manager::{Manager, Pace, Setup};
pub use ownership::PROBE_PATH;
pub use store::Store;

pub const DEVICE_PORT: u16 = 8780;

#[cfg(test)]
pub fn refuse_in_tests(what: &str) {
    panic!("a test reached the real {what}; give it a scratch path or a fake instead");
}

#[cfg(not(test))]
pub fn refuse_in_tests(_: &str) {}
