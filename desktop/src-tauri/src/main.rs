#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../../rust/src/admin.rs"]
mod admin;
mod config;
#[cfg(any(windows, test))]
mod flyout;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(windows, target_os = "linux"))]
mod resident;
#[cfg(windows)]
mod tray;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;
#[cfg(not(windows))]
use tauri::{AppHandle, Manager, WebviewWindowBuilder};

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Demo,
    Native,
}

#[derive(Deserialize, Serialize)]
struct Player {
    name: String,
    title: String,
    artist: String,
    status: String,
}

#[derive(Deserialize, Serialize)]
struct Volume {
    level: u8,
    muted: bool,
    target: String,
    name: String,
}

#[derive(Deserialize, Serialize)]
struct Mic {
    present: bool,
    muted: bool,
    name: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    version: String,
    mode: Mode,
    control: bool,
    device: bool,
    player: Option<Player>,
    volume: Volume,
    mic: Mic,
    audio_available: bool,
    media_available: bool,
    #[serde(default)]
    macros: bool,
    #[serde(default)]
    enrolled: Vec<String>,
    #[serde(default)]
    forwarding: Vec<String>,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Serialize)]
struct Check {
    name: String,
    ok: bool,
    detail: String,
    fix: Option<String>,
}

#[derive(Serialize)]
struct Snapshot {
    endpoint: String,
    status: Status,
}

#[derive(Serialize)]
struct Controls {
    switchable: bool,
    stored: bool,
    unit: bool,
}

#[derive(Serialize)]
struct Failure {
    endpoint: Option<String>,
    message: String,
    unsupported: bool,
}

const READ_OPS: [&str; 8] = [
    "config.get",
    "mics",
    "discord.status",
    "discord.connect",
    "discord.disconnect",
    "doctor",
    "macros.get",
    "device.list",
];
const OBJECT_OPS: [&str; 4] = ["config.set", "logs", "macros.set", "macros.test"];
const DEVICE_OPS: [&str; 4] = [
    "device.enroll",
    "device.forget",
    "device.install",
    "device.uninstall",
];
const UNKNOWN_OP: &str = "Unknown operation";
const VERSION_MISMATCH: &str = "Unexpected reply. Update the service and app to the same version.";

fn limit(op: &str) -> Duration {
    Duration::from_secs(match op {
        "discord.connect" => 130,
        "macros.test" => 5,
        "device.list" | "device.enroll" => 6,
        "doctor" => 20,
        "device.install" | "device.uninstall" => 150,
        _ => 3,
    })
}

fn describe(error: admin::ClientError, limit: Duration) -> String {
    match error {
        admin::ClientError::Offline(_) => "The service is not running.".into(),
        admin::ClientError::Denied(_) => {
            "Access denied. Run TuxThing and the service as the same user.".into()
        }
        admin::ClientError::Untrusted(reason) => {
            format!("Admin channel not trusted: {reason}. Restart the service.")
        }
        admin::ClientError::Timeout => {
            format!("No reply from the service in {} s.", limit.as_secs())
        }
        admin::ClientError::Io(error) => format!("Could not read the reply: {error}"),
        admin::ClientError::Protocol(_) => VERSION_MISMATCH.into(),
        admin::ClientError::Remote(message) => format!("Service error: {message}"),
    }
}

fn failure(endpoint: Option<String>, message: String) -> Failure {
    Failure {
        endpoint,
        message,
        unsupported: false,
    }
}

async fn call(op: &str, args: Value) -> Result<(String, Value), Failure> {
    let endpoint =
        admin::default_endpoint().map_err(|error| failure(None, format!("{error:#}")))?;
    let shown = endpoint.to_string();
    let limit = limit(op);
    match admin::call(&endpoint, op, args, limit).await {
        Ok(value) => Ok((shown, value)),
        Err(admin::ClientError::Remote(message)) if message.starts_with(UNKNOWN_OP) => {
            Err(Failure {
                endpoint: Some(shown),
                message: "Needs a newer service".into(),
                unsupported: true,
            })
        }
        Err(error) => Err(failure(Some(shown), describe(error, limit))),
    }
}

fn arguments(op: &str, args: Option<Value>) -> Result<Value, Failure> {
    match (op, args) {
        (op, Some(args @ Value::Object(_))) if OBJECT_OPS.contains(&op) => Ok(args),
        (op, Some(args @ Value::Object(_)))
            if DEVICE_OPS.contains(&op) && args.get("serial").is_some_and(Value::is_string) =>
        {
            Ok(args)
        }
        (op, _) if DEVICE_OPS.contains(&op) => {
            Err(failure(None, format!("{op:?} needs a Car Thing serial.")))
        }
        (op, _) if OBJECT_OPS.contains(&op) => Err(failure(
            None,
            format!("{op:?} needs its arguments as an object."),
        )),
        (op, _) if READ_OPS.contains(&op) => Ok(Value::Null),
        (op, _) => Err(failure(
            None,
            format!("{op:?} is not available to this app."),
        )),
    }
}

#[tauri::command]
async fn admin_call(op: String, args: Option<Value>) -> Result<Value, Failure> {
    let args = arguments(&op, args)?;
    Ok(call(&op, args).await?.1)
}

#[tauri::command]
async fn read_status() -> Result<Snapshot, Failure> {
    let (shown, value) = call("status", Value::Null).await?;
    let failure = |message: String| failure(Some(shown.clone()), message);
    let status = serde_json::from_value(value).map_err(|_| failure(VERSION_MISMATCH.into()))?;
    Ok(Snapshot {
        endpoint: shown,
        status,
    })
}

#[cfg(windows)]
use tray::{controls, set_controls as switch_controls};

#[cfg(not(windows))]
fn controls(_: &tauri::AppHandle) -> Controls {
    Controls {
        switchable: false,
        stored: false,
        unit: cfg!(target_os = "linux"),
    }
}

#[cfg(not(windows))]
async fn switch_controls(_: &tauri::AppHandle, _: bool) -> Result<(), String> {
    Err("Set in the tuxthing user service: systemctl --user edit tuxthing".into())
}

#[tauri::command]
fn read_controls(app: tauri::AppHandle) -> Controls {
    controls(&app)
}

#[tauri::command]
async fn set_controls(app: tauri::AppHandle, allow: bool) -> Result<Snapshot, Failure> {
    switch_controls(&app, allow)
        .await
        .map_err(|message| failure(None, message))?;
    read_status().await
}

#[tauri::command]
async fn desktop_checks() -> Vec<Check> {
    #[cfg(target_os = "linux")]
    return tauri::async_runtime::spawn_blocking(linux::checks)
        .await
        .unwrap_or_default();
    #[cfg(not(target_os = "linux"))]
    Vec::new()
}

#[tauri::command]
fn dismiss(_window: tauri::Window) {
    #[cfg(windows)]
    tray::hide(&_window);
    #[cfg(target_os = "linux")]
    linux::dismiss(&_window);
}

#[tauri::command]
fn pointer_entered(_window: tauri::Window) {
    #[cfg(target_os = "linux")]
    linux::pointer_entered(&_window);
}

#[cfg(not(windows))]
fn open_window(app: &AppHandle) -> tauri::Result<()> {
    if let Some(window) = app.get_webview_window("main") {
        window.unminimize()?;
        window.show()?;
        return window.set_focus();
    }
    WebviewWindowBuilder::from_config(app, &app.config().app.windows[0])?.build()?;
    Ok(())
}

fn main() {
    let context = tauri::generate_context!();
    #[cfg(target_os = "linux")]
    linux::leave_terminal(&context.config().identifier);
    let builder = tauri::Builder::default();
    #[cfg(windows)]
    let builder = builder
        .plugin(tray::single_instance())
        .on_window_event(tray::window_event);
    #[cfg(target_os = "linux")]
    let builder = builder
        .plugin(linux::single_instance())
        .on_window_event(linux::window_event);
    builder
        .invoke_handler(tauri::generate_handler![
            read_status,
            read_controls,
            set_controls,
            admin_call,
            desktop_checks,
            dismiss,
            pointer_entered
        ])
        .setup(|app| {
            #[cfg(windows)]
            {
                tray::start(app.handle())?;
                if !resident::start_hidden(std::env::args()) {
                    tray::show(app.handle());
                }
            }
            #[cfg(target_os = "linux")]
            if !linux::start(app.handle(), resident::start_hidden(std::env::args()))? {
                open_window(app.handle())?;
            }
            #[cfg(not(any(windows, target_os = "linux")))]
            open_window(app.handle())?;
            Ok(())
        })
        .build(context)
        .expect("Could not open TuxThing")
        .run(|_app, _event| {
            #[cfg(windows)]
            resident::keep_running(&_event);
            #[cfg(target_os = "linux")]
            linux::keep_running(_app, &_event);
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_listed_operations_pass_and_only_object_ops_carry_arguments() {
        let patch = serde_json::json!({"knob": {"target": "system"}});
        for op in OBJECT_OPS {
            assert_eq!(arguments(op, Some(patch.clone())).ok(), Some(patch.clone()));
            assert!(arguments(op, None).is_err(), "{op}");
            assert!(arguments(op, Some(Value::from("x"))).is_err(), "{op}");
        }
        assert_eq!(
            arguments("mics", Some(patch.clone())).ok(),
            Some(Value::Null)
        );
        let device = serde_json::json!({"serial": "8550J1", "part": "loader"});
        for op in DEVICE_OPS {
            assert_eq!(
                arguments(op, Some(device.clone())).ok(),
                Some(device.clone())
            );
            assert!(arguments(op, Some(patch.clone())).is_err(), "{op}");
            assert!(
                arguments(op, Some(serde_json::json!({"serial": 5}))).is_err(),
                "{op}"
            );
            assert!(arguments(op, None).is_err(), "{op}");
        }
        for op in [
            "status",
            "shell",
            "device.reboot",
            "device.screenshot",
            "device.mirror.start",
            "",
            "config.set ",
        ] {
            assert!(arguments(op, Some(Value::Null)).is_err(), "{op}");
        }
    }

    #[test]
    fn long_operations_get_longer_limits() {
        assert_eq!(limit("discord.connect"), Duration::from_secs(130));
        assert_eq!(limit("macros.test"), Duration::from_secs(5));
        assert_eq!(limit("device.install"), Duration::from_secs(150));
        assert_eq!(limit("device.uninstall"), Duration::from_secs(150));
        assert_eq!(limit("device.list"), Duration::from_secs(6));
        assert_eq!(limit("doctor"), Duration::from_secs(20));
        assert_eq!(limit("device.forget"), Duration::from_secs(3));
        assert_eq!(limit("logs"), Duration::from_secs(3));
    }
}
