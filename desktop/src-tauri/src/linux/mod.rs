mod autostart;
pub mod closed;
mod detach;
mod layer;

pub use detach::leave_terminal;

use crate::{
    admin,
    jobs::Jobs,
    resident::{self, describe, start_hidden, HIDDEN},
    setup::Setup,
    upgrade::{self, Watch},
    Check, Status,
};
use gtk::prelude::*;
use serde_json::Value;
use std::{
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Mutex, MutexGuard, OnceLock, PoisonError,
    },
    time::{Duration, Instant},
};
use tauri::{
    menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem},
    plugin::TauriPlugin,
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    window::Color,
    AppHandle, Manager, Monitor, PhysicalPosition, RunEvent, Theme, WebviewWindow,
    WebviewWindowBuilder, Window, WindowEvent, Wry,
};
use zbus::{
    blocking::{fdo::DBusProxy, Connection},
    names::BusName,
};

const NAME: &str = "TuxThing";
const OFFLINE: &str = "TuxThing\nService offline";
const TRAY_ID: &str = "tuxthing";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WINDOW: &str = "main";
const PAPER_LIGHT: Color = Color(249, 249, 255, 255);
const PAPER_DARK: Color = Color(17, 19, 24, 255);
const POLL: Duration = Duration::from_secs(5);
const GAP: f64 = 12.0;
const PANEL: f64 = 48.0;
const BLUR_GRACE: Duration = Duration::from_millis(300);
const FOCUS_SETTLE: Duration = Duration::from_millis(50);
const SIGN_IN: &str = "Start at sign-in";

#[derive(Default)]
struct Flyout {
    blurred_at: Mutex<Option<Instant>>,
    pointer_visited: AtomicBool,
    opening: Mutex<()>,
    replaced_by: OnceLock<PathBuf>,
}

fn restarts(replaced: bool, window_open: bool, installing: bool) -> bool {
    replaced && !window_open && !installing
}

fn new_copy(path: &Path) -> Command {
    let mut command = Command::new(path);
    command.args([HIDDEN, detach::FOREGROUND]);
    command
}

fn restart_if_replaced(app: &AppHandle, watch: Option<&mut Watch>, installing: bool) -> bool {
    let Some(watch) = watch else {
        return false;
    };
    let replaced = watch.replaced();
    let flyout = app.state::<Flyout>();
    let _opening = lock(&flyout.opening);
    let window_open = app.get_webview_window(WINDOW).is_some();
    let installing = installing || app.state::<Jobs>().unread(Instant::now());
    if !restarts(replaced, window_open, installing) {
        return false;
    }
    if flyout.replaced_by.set(watch.path().to_owned()).is_ok() {
        eprintln!("{} was replaced; restarting", watch.path().display());
        app.exit(upgrade::RESTART_EXIT_CODE);
    }
    true
}

fn become_new_copy(app: &AppHandle) {
    let flyout = app.state::<Flyout>();
    let Some(path) = flyout.replaced_by.get() else {
        return;
    };
    app.cleanup_before_exit();
    let error = new_copy(path).exec();
    eprintln!("Could not start {}: {error}", path.display());
    std::process::exit(upgrade::RESTART_EXIT_CODE);
}

fn closes_on_blur(setup: bool, pointer_visited: bool, visible: bool, focused: bool) -> bool {
    !setup && pointer_visited && visible && !focused
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn in_tray(app: &AppHandle) -> bool {
    app.try_state::<Flyout>().is_some()
}

pub fn single_instance() -> TauriPlugin<Wry> {
    tauri_plugin_single_instance::init(|app, args, _| {
        if start_hidden(args.into_iter()) {
            return;
        }
        if in_tray(app) {
            show(app);
        } else if let Err(error) = crate::open_window(app) {
            eprintln!("Could not open the window: {error}");
        }
    })
}

pub fn keep_running(app: &AppHandle, event: &RunEvent) {
    if in_tray(app) {
        resident::keep_running(event);
        if matches!(event, RunEvent::Exit) {
            become_new_copy(app);
        }
    }
}

pub fn dismiss(window: &Window) {
    if in_tray(window.app_handle()) {
        hide(window);
    }
}

fn show(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        if let Err(error) = open(&app) {
            eprintln!("Could not open the window: {error}");
        }
    });
}

fn hide(window: &Window) {
    if let Err(error) = window.destroy() {
        eprintln!("Could not close the window: {error}");
    }
}

pub fn pointer_entered(window: &Window) {
    if window.label() != WINDOW {
        return;
    }
    if let Some(flyout) = window.app_handle().try_state::<Flyout>() {
        flyout.pointer_visited.store(true, Ordering::SeqCst);
    }
}

pub fn window_event(window: &Window, event: &WindowEvent) {
    if !matches!(event, WindowEvent::Focused(false)) || !in_tray(window.app_handle()) {
        return;
    }
    let window = window.clone();
    let blurred_at = Instant::now();
    std::thread::spawn(move || {
        std::thread::sleep(FOCUS_SETTLE);
        let flyout = window.app_handle().state::<Flyout>();
        if !closes_on_blur(
            window.state::<Setup>().on_screen(),
            flyout.pointer_visited.load(Ordering::SeqCst),
            window.is_visible().unwrap_or(false),
            window.is_focused().unwrap_or(false),
        ) {
            return;
        }
        *lock(&flyout.blurred_at) = Some(blurred_at);
        hide(&window);
    });
}

fn toggle(app: &AppHandle) {
    let flyout = app.state::<Flyout>();
    let just_blurred = lock(&flyout.blurred_at)
        .take()
        .is_some_and(|at| at.elapsed() < BLUR_GRACE);
    if just_blurred {
        return;
    }
    match app.get_webview_window(WINDOW) {
        Some(window) if window.is_visible().unwrap_or(false) => hide(&window.as_ref().window()),
        _ => show(app),
    }
}

fn open(app: &AppHandle) -> tauri::Result<()> {
    let flyout = app.state::<Flyout>();
    let _opening = lock(&flyout.opening);
    if let Some(window) = app.get_webview_window(WINDOW) {
        window.show()?;
        return window.set_focus();
    }
    flyout.pointer_visited.store(false, Ordering::SeqCst);
    let size = window_size(app);
    let window = WebviewWindowBuilder::from_config(app, &app.config().app.windows[0])?
        .inner_size(size.0.into(), size.1.into())
        .decorations(false)
        .skip_taskbar(true)
        .always_on_top(true)
        .visible(false)
        .build()?;
    window.set_background_color(Some(paper(&window)))?;
    watch_pointer(&window)?;
    if on_layer_shell(&window, size)? {
        return window.show();
    }
    position(app, &window)?;
    window.show()?;
    window.set_focus()
}

pub fn window_size(app: &AppHandle) -> (i32, i32) {
    let config = &app.config().app.windows[0];
    let height = config.height.round() as i32;
    let shortest = app
        .available_monitors()
        .unwrap_or_default()
        .iter()
        .map(|monitor| f64::from(monitor.work_area().size.height) / monitor.scale_factor() - PANEL)
        .reduce(f64::min);
    let height = shortest.map_or(height, |room| {
        resident::fitted_height(height, room as i32, GAP.round() as i32)
    });
    (config.width.round() as i32, height)
}

fn watch_pointer(window: &WebviewWindow) -> tauri::Result<()> {
    let target = window.clone();
    window.run_on_main_thread(move || {
        let Ok(surface) = target.gtk_window() else {
            return;
        };
        surface.add_events(gtk::gdk::EventMask::ENTER_NOTIFY_MASK);
        surface.connect_enter_notify_event(move |_, _| {
            pointer_entered(&target.as_ref().window());
            gtk::glib::Propagation::Proceed
        });
    })
}

fn on_layer_shell(window: &WebviewWindow, size: (i32, i32)) -> tauri::Result<bool> {
    let (sender, receiver) = mpsc::channel();
    let target = window.clone();
    window.run_on_main_thread(move || {
        let gap = GAP.round() as i32;
        let layered = target
            .gtk_window()
            .is_ok_and(|surface| layer::attach(&surface, size, gap));
        let _ = sender.send(layered);
    })?;
    Ok(receiver.recv().unwrap_or(false))
}

fn paper(window: &WebviewWindow) -> Color {
    match window.theme() {
        Ok(Theme::Dark) => PAPER_DARK,
        _ => PAPER_LIGHT,
    }
}

fn focused_monitor(app: &AppHandle) -> tauri::Result<Option<Monitor>> {
    let under_pointer = app
        .cursor_position()
        .ok()
        .and_then(|at| app.monitor_from_point(at.x, at.y).ok().flatten());
    if under_pointer.is_some() {
        return Ok(under_pointer);
    }
    match app.primary_monitor()? {
        Some(monitor) => Ok(Some(monitor)),
        None => Ok(app.available_monitors()?.into_iter().next()),
    }
}

fn top_right(left: i32, top: i32, work_width: i32, width: i32, gap: i32) -> (i32, i32) {
    ((left + work_width - width - gap).max(left), top + gap)
}

fn position(app: &AppHandle, window: &WebviewWindow) -> tauri::Result<()> {
    let Some(monitor) = focused_monitor(app)? else {
        return Ok(());
    };
    let scale = monitor.scale_factor();
    let physical = |value: f64| (value * scale).round() as i32;
    let width = physical(app.config().app.windows[0].width);
    let work = monitor.work_area();
    let (x, y) = top_right(
        work.position.x,
        work.position.y,
        work.size.width as i32,
        width,
        physical(GAP),
    );
    window.set_position(PhysicalPosition::new(x, y))
}

fn tray_host() -> bool {
    let Ok(bus) = Connection::session() else {
        return false;
    };
    let Ok(dbus) = DBusProxy::new(&bus) else {
        return false;
    };
    BusName::try_from(WATCHER)
        .ok()
        .and_then(|name| dbus.name_has_owner(name).ok())
        .unwrap_or(false)
}

async fn check() -> (String, bool) {
    let Ok(endpoint) = admin::default_endpoint() else {
        return (OFFLINE.into(), false);
    };
    match admin::call(&endpoint, "status", Value::Null, Duration::from_secs(3)).await {
        Ok(value) => serde_json::from_value(value).map_or_else(
            |_| (NAME.into(), false),
            |status: Status| (describe(&status), !status.working.is_empty()),
        ),
        Err(_) => (OFFLINE.into(), false),
    }
}

fn publish_new_layout(app: &AppHandle, menu: &Menu<Wry>) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };
    let republished = tray
        .set_menu(None::<Menu<Wry>>)
        .and_then(|()| tray.set_menu(Some(menu.clone())));
    if let Err(error) = republished {
        eprintln!("Could not refresh the tray menu: {error}");
    }
}

fn sign_in_check(starters: &[String]) -> Check {
    if starters.len() < 2 {
        return Check {
            name: SIGN_IN.into(),
            ok: true,
            detail: String::new(),
            fix: None,
        };
    }
    Check {
        name: SIGN_IN.into(),
        ok: false,
        detail: format!(
            "Started {} times at sign-in: {}",
            starters.len(),
            starters.join(" and ")
        ),
        fix: Some(
            "Turn Start at sign-in off and on in the tray menu, or delete the extra entry".into(),
        ),
    }
}

pub fn checks() -> Vec<Check> {
    vec![sign_in_check(&autostart::starters())]
}

pub fn start(app: &AppHandle, hidden: bool) -> tauri::Result<bool> {
    if !hidden && !tray_host() {
        return Ok(false);
    }
    app.manage(Flyout::default());
    let sign_in_check = sign_in_check(&autostart::starters());
    if !sign_in_check.ok {
        eprintln!("{}", sign_in_check.detail);
    }
    let open = MenuItem::with_id(app, "open", "Open TuxThing", true, None::<&str>)?;
    let sign_in = CheckMenuItem::with_id(
        app,
        "sign-in",
        "Start at sign-in",
        true,
        autostart::enabled(),
        None::<&str>,
    )?;
    let reboot = MenuItem::with_id(
        app,
        "device-reboot",
        "Restart Car Thing…",
        true,
        None::<&str>,
    )?;
    let poweroff = MenuItem::with_id(
        app,
        "device-poweroff",
        "Power off Car Thing…",
        true,
        None::<&str>,
    )?;
    let quit = MenuItem::with_id(app, "quit", "Quit TuxThing", true, None::<&str>)?;
    let line = PredefinedMenuItem::separator(app)?;
    let device_line = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(
        app,
        &[
            &open,
            &sign_in,
            &device_line,
            &reboot,
            &poweroff,
            &line,
            &quit,
        ],
    )?;
    let listed = menu.clone();
    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .title(NAME)
        .tooltip(NAME)
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app, event| match event.id().as_ref() {
            "open" => show(app),
            "quit" => app.exit(0),
            "sign-in" => {
                if let Err(error) = autostart::set(!autostart::enabled()) {
                    eprintln!("Could not change starting at sign-in: {error}");
                }
                let _ = sign_in.set_checked(autostart::enabled());
                publish_new_layout(app, &listed);
            }
            item => {
                if crate::ask_device(app, item) {
                    show(app);
                }
            }
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                toggle(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    let tray = builder.build(app)?;

    let running = app.clone();
    let mut watch = upgrade::installed_executable().and_then(Watch::new);
    tauri::async_runtime::spawn(async move {
        let mut shown = String::new();
        loop {
            let (text, installing) = check().await;
            if restart_if_replaced(&running, watch.as_mut(), installing) {
                return;
            }
            if text != shown && tray.set_tooltip(Some(&text)).is_ok() {
                shown = text;
            }
            tokio::time::sleep(POLL).await;
        }
    });
    if !hidden {
        show(app);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn more_than_one_starter_at_sign_in_is_reported_with_its_fix() {
        let starters = |list: &[&str]| list.iter().map(|item| item.to_string()).collect::<Vec<_>>();
        assert!(sign_in_check(&[]).ok);
        assert!(sign_in_check(&starters(&["tuxthing-desktop.service"])).ok);
        let check = sign_in_check(&starters(&[
            "tuxthing-desktop.service",
            "~/.config/autostart/tuxthing.desktop",
        ]));
        assert!(!check.ok);
        assert_eq!(check.name, SIGN_IN);
        assert_eq!(
            check.detail,
            "Started 2 times at sign-in: tuxthing-desktop.service and ~/.config/autostart/tuxthing.desktop"
        );
        assert!(check.fix.is_some());
    }

    #[test]
    fn a_replaced_app_restarts_only_with_no_window_and_no_install() {
        assert!(restarts(true, false, false));
        assert!(!restarts(true, true, false));
        assert!(!restarts(true, false, true));
        assert!(!restarts(false, false, false));
    }

    #[test]
    fn the_new_copy_starts_hidden_and_keeps_its_process() {
        let command = new_copy(Path::new("/usr/bin/tuxthing-desktop"));
        assert_eq!(command.get_program(), "/usr/bin/tuxthing-desktop");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            ["--hidden", "--foreground"]
        );
    }

    #[test]
    fn focus_loss_closes_only_after_the_pointer_has_visited() {
        assert!(!closes_on_blur(false, false, true, false));
        assert!(closes_on_blur(false, true, true, false));
        assert!(!closes_on_blur(false, true, true, true));
        assert!(!closes_on_blur(false, true, false, false));
        assert!(!closes_on_blur(true, true, true, false));
    }

    #[test]
    fn the_fallback_window_sits_in_the_top_right_corner_of_the_work_area() {
        assert_eq!(top_right(0, 32, 1920, 360, 12), (1920 - 360 - 12, 44));
        assert_eq!(
            top_right(1920, 0, 2560, 450, 15),
            (1920 + 2560 - 450 - 15, 15)
        );
        assert_eq!(top_right(-1280, 0, 300, 360, 12), (-1280, 12));
    }
}
