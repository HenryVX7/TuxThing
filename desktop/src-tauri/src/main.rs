#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../../rust/src/admin.rs"]
mod admin;
mod config;
#[cfg(any(windows, test))]
mod flyout;
mod jobs;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(all(target_os = "linux", test))]
mod model;
mod pages;
#[cfg(any(windows, target_os = "linux"))]
mod resident;
#[cfg(any(windows, test))]
mod saved;
mod saves;
mod setup;
#[cfg(windows)]
mod tray;
#[cfg(target_os = "linux")]
#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../../rust/src/upgrade.rs"]
mod upgrade;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::{Duration, Instant};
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
    #[serde(default)]
    working: Vec<String>,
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
    offline: bool,
    #[serde(skip)]
    unsure: bool,
}

#[derive(Serialize)]
struct Help {
    start: Option<String>,
    restarts: bool,
    logs: Vec<String>,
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
const OBJECT_OPS: [&str; 5] = [
    "config.set",
    "logs",
    "macros.set",
    "macros.test",
    "sports.teams",
];
const DEVICE_OPS: [&str; 6] = [
    "device.forget",
    "device.install",
    "device.uninstall",
    "device.info",
    "device.reboot",
    "device.poweroff",
];
const DEVICE_PROMPTS: [(&str, &str); 2] =
    [("device-reboot", "reboot"), ("device-poweroff", "poweroff")];
const PROMPT_KEEP: Duration = Duration::from_secs(60);
const EXIT_WAIT: Duration = Duration::from_secs(5);
#[cfg(any(windows, target_os = "linux"))]
const TELL_PAGE: &str = "window.dispatchEvent(new Event('device-prompt'))";
const UNKNOWN_OP: &str = "Unknown operation";
const VERSION_MISMATCH: &str = "Unexpected reply. Update the service and app to the same version.";

fn limit(op: &str) -> Duration {
    Duration::from_secs(match op {
        "discord.connect" => 130,
        "discord.disconnect" => 70,
        "macros.test" => 5,
        "device.list" => 6,
        "doctor" => 20,
        "device.info" => 15,
        "sports.teams" => 12,
        "device.reboot" | "device.poweroff" => 20,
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
        offline: false,
        unsure: false,
    }
}

fn may_have_landed(error: &admin::ClientError) -> bool {
    match error {
        admin::ClientError::Timeout
        | admin::ClientError::Io(_)
        | admin::ClientError::Protocol(_) => true,
        admin::ClientError::Offline(_)
        | admin::ClientError::Denied(_)
        | admin::ClientError::Untrusted(_)
        | admin::ClientError::Remote(_) => false,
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
                offline: false,
                unsure: false,
            })
        }
        Err(error) => Err(Failure {
            offline: matches!(error, admin::ClientError::Offline(_)),
            unsure: may_have_landed(&error),
            ..failure(Some(shown), describe(error, limit))
        }),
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

#[derive(Clone, Copy)]
struct Asked {
    action: &'static str,
    at: Instant,
}

#[derive(Default)]
struct DevicePrompt(std::sync::Mutex<Option<Asked>>);

fn still_asked(asked: Option<Asked>, now: Instant) -> Option<&'static str> {
    asked
        .filter(|asked| now.duration_since(asked.at) < PROMPT_KEEP)
        .map(|asked| asked.action)
}

fn prompt_for(item: &str) -> Option<&'static str> {
    DEVICE_PROMPTS
        .iter()
        .find(|(id, _)| *id == item)
        .map(|(_, action)| *action)
}

#[cfg(any(windows, target_os = "linux"))]
fn ask_device(app: &tauri::AppHandle, item: &str) -> bool {
    use tauri::Manager;
    let Some(action) = prompt_for(item) else {
        return false;
    };
    *app.state::<DevicePrompt>()
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Asked {
        action,
        at: Instant::now(),
    });
    if let Some(window) = app.get_webview_window("main") {
        if let Err(error) = window.eval(TELL_PAGE) {
            eprintln!("Could not show the question in the open window: {error}");
        }
    }
    true
}

#[tauri::command]
fn take_device_prompt(prompt: tauri::State<DevicePrompt>) -> Option<&'static str> {
    let asked = prompt
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    still_asked(asked, Instant::now())
}

#[tauri::command]
fn take_device_job(jobs: tauri::State<jobs::Jobs>, setup: Option<String>) -> Option<jobs::Job> {
    match setup {
        Some(serial) => jobs.collect_setup(&serial, Instant::now()),
        None => jobs.collect(Instant::now()),
    }
}

#[tauri::command]
async fn admin_call(
    jobs: tauri::State<'_, jobs::Jobs>,
    saves: tauri::State<'_, saves::Saves>,
    op: String,
    args: Option<Value>,
    turn: Option<saves::Turn>,
) -> Result<Value, Failure> {
    let args = arguments(&op, args)?;
    if op == "config.set" {
        let send = |patch| async { call("config.set", patch).await.map(|(_, value)| value) };
        return saves.run(turn, args, send).await;
    }
    if op == "config.get" {
        saves.finished().await;
    }
    let job = jobs.begin(&op, &args);
    let result = call(&op, args).await.map(|(_, value)| value);
    if let Some(job) = job {
        jobs.finish(job, &result, Instant::now());
    }
    result
}

#[tauri::command]
async fn last_failed_save(
    saves: tauri::State<'_, saves::Saves>,
) -> Result<Option<saves::Failed>, Failure> {
    Ok(saves.last_failed().await)
}

#[tauri::command]
async fn failed_save_shown(
    saves: tauri::State<'_, saves::Saves>,
    turn: saves::Turn,
) -> Result<(), Failure> {
    saves.shown(&turn).await;
    Ok(())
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
use tray::{controls, help, set_controls as switch_controls};

#[cfg(not(windows))]
fn help(_: &tauri::AppHandle) -> Help {
    if !cfg!(target_os = "linux") {
        return Help {
            start: None,
            restarts: false,
            logs: Vec::new(),
        };
    }
    Help {
        start: Some("systemctl --user enable --now tuxthing".into()),
        restarts: false,
        logs: vec!["journalctl --user -u tuxthing".into()],
    }
}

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
fn service_help(app: tauri::AppHandle) -> Help {
    help(&app)
}

#[cfg(windows)]
#[tauri::command]
fn open_page(page: String) -> Result<(), Failure> {
    show_page(&page)
}

#[cfg(not(windows))]
#[tauri::command]
async fn open_page(page: String) -> Result<(), Failure> {
    tauri::async_runtime::spawn_blocking(move || show_page(&page))
        .await
        .unwrap_or_else(|error| Err(failure(None, error.to_string())))
}

fn show_page(page: &str) -> Result<(), Failure> {
    let address = pages::address(page)
        .ok_or_else(|| failure(None, format!("{page:?} is not a page of this app.")))?;
    pages::open(address).map_err(|error| {
        eprintln!("Could not open {address}: {error}");
        failure(
            None,
            "Could not open the browser. Copy the link instead.".into(),
        )
    })
}

#[cfg(target_os = "linux")]
use linux::closed::{dismiss_setup, setup_dismissed};
#[cfg(windows)]
use tray::{dismiss_setup, setup_dismissed};

#[cfg(not(any(windows, target_os = "linux")))]
fn setup_dismissed() -> bool {
    false
}

#[cfg(not(any(windows, target_os = "linux")))]
fn dismiss_setup() {}

#[tauri::command]
async fn read_setup(setup: tauri::State<'_, setup::Setup>) -> Result<setup::Kept, Failure> {
    let dismissed = tauri::async_runtime::spawn_blocking(setup_dismissed)
        .await
        .unwrap_or_default();
    Ok(setup.read(dismissed))
}

#[tauri::command]
fn keep_setup(setup: tauri::State<setup::Setup>, flow: setup::Flow) {
    setup.keep(flow);
}

#[tauri::command]
fn skip_setup(setup: tauri::State<setup::Setup>) {
    setup.skip();
    std::thread::spawn(dismiss_setup);
}

#[tauri::command]
fn leave_setup(setup: tauri::State<setup::Setup>) {
    setup.leave();
    std::thread::spawn(dismiss_setup);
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
    let builder = WebviewWindowBuilder::from_config(app, &app.config().app.windows[0])?;
    #[cfg(target_os = "linux")]
    let builder = {
        let (width, height) = linux::window_size(app);
        builder.inner_size(width.into(), height.into())
    };
    builder.build()?;
    Ok(())
}

fn finish_saves(app: &tauri::AppHandle) {
    use tauri::Manager;
    let saves = app.state::<saves::Saves>();
    let waited = tauri::async_runtime::block_on(async {
        tokio::time::timeout(EXIT_WAIT, saves.finished()).await
    });
    if waited.is_err() {
        eprintln!("Closed before every setting was saved");
    }
}

fn main() {
    #[cfg(windows)]
    if std::env::args().nth(1).as_deref() == Some(saved::DELETE) {
        std::process::exit(i32::from(saved::delete_all().is_err()));
    }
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
            last_failed_save,
            failed_save_shown,
            desktop_checks,
            dismiss,
            pointer_entered,
            take_device_prompt,
            take_device_job,
            service_help,
            open_page,
            read_setup,
            keep_setup,
            leave_setup,
            skip_setup
        ])
        .manage(jobs::Jobs::default())
        .manage(saves::Saves::default())
        .manage(setup::Setup::default())
        .manage(DevicePrompt::default())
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
        .run(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                finish_saves(app);
            }
            #[cfg(windows)]
            resident::keep_running(&event);
            #[cfg(target_os = "linux")]
            linux::keep_running(app, &event);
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
            "sports.status",
            "device.enroll",
            "device.screenshot",
            "device.mirror.start",
            "",
            "config.set ",
        ] {
            assert!(arguments(op, Some(Value::Null)).is_err(), "{op}");
        }
    }

    #[test]
    fn power_operations_need_a_serial() {
        for op in ["device.info", "device.reboot", "device.poweroff"] {
            assert!(DEVICE_OPS.contains(&op), "{op}");
            assert!(arguments(op, Some(serde_json::json!({}))).is_err(), "{op}");
        }
    }

    #[test]
    fn a_team_list_is_asked_for_by_league() {
        let league = serde_json::json!({"league": "nfl"});
        assert_eq!(
            arguments("sports.teams", Some(league.clone())).ok(),
            Some(league)
        );
        assert!(arguments("sports.teams", None).is_err());
    }

    #[test]
    fn only_the_device_menu_items_ask_for_a_prompt() {
        assert_eq!(prompt_for("device-reboot"), Some("reboot"));
        assert_eq!(prompt_for("device-poweroff"), Some("poweroff"));
        for item in ["open", "quit", "sign-in", "reboot", ""] {
            assert_eq!(prompt_for(item), None, "{item}");
        }
    }

    #[test]
    fn a_request_from_the_tray_menu_expires() {
        let at = Instant::now();
        let asked = Some(Asked {
            action: "reboot",
            at,
        });
        assert_eq!(still_asked(asked, at), Some("reboot"));
        assert_eq!(still_asked(asked, at + PROMPT_KEEP), None);
        assert_eq!(still_asked(None, at), None);
    }

    #[test]
    fn only_a_save_without_a_usable_answer_may_have_landed() {
        assert!(may_have_landed(&admin::ClientError::Timeout));
        assert!(may_have_landed(&admin::ClientError::Protocol("".into())));
        assert!(!may_have_landed(&admin::ClientError::Remote("".into())));
        let offline = std::io::ErrorKind::NotFound.into();
        assert!(!may_have_landed(&admin::ClientError::Offline(offline)));
    }

    #[test]
    fn disconnect_waits_longer_than_the_service_may_take() {
        let service = Duration::from_secs(62);
        assert!(limit("discord.disconnect") > service);
    }

    #[test]
    fn a_status_without_running_work_is_still_read() {
        let mut status = serde_json::json!({
            "version": "1.0.0", "mode": "native", "control": true, "device": false,
            "player": null,
            "volume": {"level": 1, "muted": false, "target": "system", "name": ""},
            "mic": {"present": false, "muted": false, "name": ""},
            "audioAvailable": true, "mediaAvailable": true,
            "installing": ["SB1"],
        });
        let read = |status: &Value| serde_json::from_value::<Status>(status.clone()).unwrap();
        assert!(read(&status).working.is_empty());
        status["working"] = serde_json::json!(["SB1"]);
        assert_eq!(read(&status).working, ["SB1"]);
    }

    #[test]
    fn long_operations_get_longer_limits() {
        assert_eq!(limit("discord.connect"), Duration::from_secs(130));
        assert_eq!(limit("macros.test"), Duration::from_secs(5));
        assert_eq!(limit("device.install"), Duration::from_secs(150));
        assert_eq!(limit("device.uninstall"), Duration::from_secs(150));
        assert_eq!(limit("device.list"), Duration::from_secs(6));
        assert_eq!(limit("doctor"), Duration::from_secs(20));
        assert_eq!(limit("device.info"), Duration::from_secs(15));
        assert_eq!(limit("sports.teams"), Duration::from_secs(12));
        assert_eq!(limit("device.reboot"), Duration::from_secs(20));
        assert_eq!(limit("device.poweroff"), Duration::from_secs(20));
        assert_eq!(limit("device.forget"), Duration::from_secs(3));
        assert_eq!(limit("logs"), Duration::from_secs(3));
    }
}
