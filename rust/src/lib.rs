pub mod admin;
pub mod art;
pub mod config;
pub mod discord;
pub mod doctor;
pub mod icons;
pub mod logs;
pub mod lyrics;
pub mod macros;
pub mod model;
pub mod sports;
pub mod upgrade;

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(windows)]
pub mod windows;
