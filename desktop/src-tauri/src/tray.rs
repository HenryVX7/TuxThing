use crate::{
    admin,
    flyout::{self, Area, Edge},
    resident::{
        allows_control, describe, fitted_height, fresh_log, old_log, restart_due, service_args,
        start_hidden, starts_with_windows, stored_control, HIDDEN,
    },
    setup::Setup,
    Controls, Help, Status,
};
use serde_json::Value;
use std::{
    fs, io,
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    ptr,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, PoisonError,
    },
    time::{Duration, Instant},
};
use tauri::{
    menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem},
    plugin::TauriPlugin,
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    window::Color,
    AppHandle, Manager, PhysicalPosition, PhysicalSize, Rect, WebviewWindow, WebviewWindowBuilder,
    Window, WindowEvent, Wry,
};
use windows_sys::core::{w, PCWSTR};
use windows_sys::Win32::{
    Foundation::{HWND, RECT, WAIT_OBJECT_0},
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK,
        },
        Threading::{CreateEventW, WaitForSingleObject, CREATE_NO_WINDOW, INFINITE},
    },
    UI::{
        Shell::{
            SHAppBarMessage, ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETTASKBARPOS,
            APPBARDATA,
        },
        WindowsAndMessaging::{
            FindWindowExW, FindWindowW, GetForegroundWindow, GetWindowRect, IsWindowVisible,
        },
    },
};
use winreg::{
    enums::{HKEY_CURRENT_USER, KEY_SET_VALUE},
    RegKey,
};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const APPROVED_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const THEME_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
const PAPER_LIGHT: Color = Color(249, 249, 255, 255);
const PAPER_DARK: Color = Color(17, 19, 24, 255);
const APP_KEY: &str = r"Software\TuxThing";
const NAME: &str = "TuxThing";
const ASKED: &str = "StartAtSignInSet";
const SETUP_DISMISSED: &str = "SetupDismissed";
const ALLOW_CONTROL: &str = "AllowControl";
const OFFLINE: &str = "TuxThing\nService offline";
const SWITCH_WAIT: Duration = Duration::from_secs(15);
const SWITCH_POLL: Duration = Duration::from_millis(250);
const RESPAWN_AFTER: Duration = Duration::from_secs(1);
const POLL: Duration = Duration::from_secs(5);
const TRAY_ID: &str = "main";
const WINDOW: &str = "main";
const GAP: f64 = 12.0;
const BLUR_GRACE: Duration = Duration::from_millis(300);
const FOCUS_SETTLE: Duration = Duration::from_millis(50);

#[derive(Clone, Copy)]
struct Seen {
    icon: Area,
    taskbar: Option<(Area, Edge)>,
}

#[derive(Default)]
struct Flyout {
    icon: Mutex<Option<Seen>>,
    blurred_at: Mutex<Option<Instant>>,
    opening: Mutex<()>,
}

pub fn single_instance() -> TauriPlugin<Wry> {
    tauri_plugin_single_instance::init(|app, args, _| {
        if !start_hidden(args.into_iter()) {
            show(app);
        }
    })
}

pub fn show(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        if let Err(error) = open(&app) {
            eprintln!("Could not open the window: {error}");
        }
    });
}

pub fn hide(window: &Window) {
    if let Err(error) = window.destroy() {
        eprintln!("Could not close the window: {error}");
    }
}

pub fn window_event(window: &Window, event: &WindowEvent) {
    if matches!(event, WindowEvent::Focused(false)) && window.is_visible().unwrap_or(false) {
        let window = window.clone();
        let blurred_at = Instant::now();
        std::thread::spawn(move || {
            std::thread::sleep(FOCUS_SETTLE);
            if in_front(&window) || window.state::<Setup>().on_screen() {
                return;
            }
            if let Some(flyout) = window.app_handle().try_state::<Flyout>() {
                *lock(&flyout.blurred_at) = Some(blurred_at);
            }
            hide(&window);
        });
    }
}

fn in_front(window: &Window) -> bool {
    window
        .hwnd()
        .is_ok_and(|handle| handle.0 == unsafe { GetForegroundWindow() })
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn open(app: &AppHandle) -> tauri::Result<()> {
    let flyout = app.state::<Flyout>();
    let _opening = lock(&flyout.opening);
    let window = match app.get_webview_window(WINDOW) {
        Some(window) => window,
        None => WebviewWindowBuilder::from_config(app, &app.config().app.windows[0])?
            .background_color(paper())
            .build()?,
    };
    position(app, &flyout, &window)?;
    window.show()?;
    window.set_focus()
}

fn paper() -> Color {
    let light = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(THEME_KEY)
        .and_then(|key| key.get_value::<u32, _>("AppsUseLightTheme"))
        .map_or(true, |value| value != 0);
    if light {
        PAPER_LIGHT
    } else {
        PAPER_DARK
    }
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

fn area_of(rect: &Rect) -> Area {
    let position = rect.position.to_physical::<i32>(1.0);
    let size = rect.size.to_physical::<i32>(1.0);
    Area {
        x: position.x,
        y: position.y,
        width: size.width,
        height: size.height,
    }
}

fn taskbar() -> Option<(Area, Edge)> {
    let mut data = APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        ..Default::default()
    };
    if unsafe { SHAppBarMessage(ABM_GETTASKBARPOS, &mut data) } == 0 {
        return None;
    }
    let edge = match data.uEdge {
        ABE_BOTTOM => Edge::Bottom,
        ABE_TOP => Edge::Top,
        ABE_LEFT => Edge::Left,
        ABE_RIGHT => Edge::Right,
        _ => return None,
    };
    Some((from_edges(&data.rc), edge))
}

fn icon_rect(event: &TrayIconEvent) -> Option<&Rect> {
    match event {
        TrayIconEvent::Click { rect, .. }
        | TrayIconEvent::DoubleClick { rect, .. }
        | TrayIconEvent::Enter { rect, .. }
        | TrayIconEvent::Move { rect, .. }
        | TrayIconEvent::Leave { rect, .. } => Some(rect),
        _ => None,
    }
}

fn known_icon(app: &AppHandle, flyout: &Flyout) -> Option<Area> {
    let asked = app
        .tray_by_id(TRAY_ID)
        .and_then(|tray| tray.rect().ok().flatten())
        .map(|rect| area_of(&rect))
        .filter(|area| area.width > 0 && area.height > 0);
    let remembered = || {
        (*lock(&flyout.icon))
            .filter(|seen| seen.taskbar == taskbar())
            .map(|seen| seen.icon)
    };
    asked.or_else(remembered).or_else(hidden_icons_button)
}

fn hidden_icons_button() -> Option<Area> {
    let child = |parent: HWND, class: PCWSTR| unsafe {
        let found = FindWindowExW(parent, ptr::null_mut(), class, ptr::null());
        (!found.is_null()).then_some(found)
    };
    let taskbar = child(ptr::null_mut(), w!("Shell_TrayWnd"))?;
    let icons = child(taskbar, w!("TrayNotifyWnd"))?;
    let button = child(icons, w!("Button")).unwrap_or(icons);
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(button, &mut rect) } == 0 {
        return None;
    }
    Some(from_edges(&rect)).filter(|area| area.width > 0 && area.height > 0)
}

fn overflow_panel() -> Option<Area> {
    [
        w!("TopLevelWindowForOverflowXamlIsland"),
        w!("NotifyIconOverflowWindow"),
    ]
    .into_iter()
    .find_map(|class| unsafe {
        let panel = FindWindowW(class, ptr::null());
        if panel.is_null() || IsWindowVisible(panel) == 0 {
            return None;
        }
        let mut rect = RECT::default();
        if GetWindowRect(panel, &mut rect) == 0 {
            return None;
        }
        Some(from_edges(&rect)).filter(|area| area.width > 0 && area.height > 0)
    })
}

fn from_edges(rect: &RECT) -> Area {
    Area {
        x: rect.left,
        y: rect.top,
        width: rect.right - rect.left,
        height: rect.bottom - rect.top,
    }
}

fn position(app: &AppHandle, flyout: &Flyout, window: &WebviewWindow) -> tauri::Result<()> {
    let icon = known_icon(app, flyout);
    let beside_icon = match icon {
        Some(icon) => {
            let (x, y) = icon.centre();
            app.monitor_from_point(x.into(), y.into())
                .ok()
                .flatten()
                .map(|monitor| (monitor, icon))
        }
        None => None,
    };
    let (monitor, icon) = match beside_icon {
        Some((monitor, icon)) => (monitor, Some(icon)),
        None => match app.primary_monitor()? {
            Some(monitor) => (monitor, None),
            None => return Ok(()),
        },
    };
    let scale = monitor.scale_factor();
    let config = &app.config().app.windows[0];
    let physical = |value: f64| (value * scale).round() as i32;
    let gap = physical(GAP);
    let work = monitor.work_area();
    let work = Area {
        x: work.position.x,
        y: work.position.y,
        width: work.size.width as i32,
        height: work.size.height as i32,
    };
    let whole = Area {
        x: monitor.position().x,
        y: monitor.position().y,
        width: monitor.size().width as i32,
        height: monitor.size().height as i32,
    };
    let work = taskbar().map_or(work, |(bar, edge)| {
        flyout::beside_taskbar(work, whole, bar, edge)
    });
    let size = (
        physical(config.width),
        fitted_height(physical(config.height), work.height, gap),
    );
    let (x, y) = match icon {
        Some(icon) => flyout::place(icon, overflow_panel(), whole, work, size, gap),
        None => flyout::corner(work, size, gap),
    };
    window.set_position(PhysicalPosition::new(x, y))?;
    window.set_size(PhysicalSize::new(size.0 as u32, size.1 as u32))?;
    let outer = window.outer_position()?;
    let inner = window.inner_position()?;
    window.set_position(PhysicalPosition::new(
        x - (inner.x - outer.x),
        y - (inner.y - outer.y),
    ))
}

fn service_path() -> Option<PathBuf> {
    let path = std::env::current_exe().ok()?.with_file_name("tuxthing.exe");
    path.is_file().then_some(path)
}

fn starts_at_sign_in() -> bool {
    starts_from(RUN_KEY, APPROVED_KEY)
}

fn starts_from(run_key: &str, approved_key: &str) -> bool {
    let user = RegKey::predef(HKEY_CURRENT_USER);
    let run = user
        .open_subkey(run_key)
        .and_then(|key| key.get_value::<String, _>(NAME))
        .is_ok();
    let approved = user
        .open_subkey(approved_key)
        .and_then(|key| key.get_raw_value(NAME))
        .ok();
    starts_with_windows(run, approved.as_ref().map(|value| &value.bytes[..]))
}

fn delete_value(key: &str) -> io::Result<()> {
    let deleted = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(key, KEY_SET_VALUE)
        .and_then(|key| key.delete_value(NAME));
    match deleted {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn set_start_at_sign_in(enabled: bool) -> io::Result<()> {
    switch_start(RUN_KEY, APPROVED_KEY, enabled)?;
    RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(APP_KEY)?
        .0
        .set_value(ASKED, &1u32)
}

fn switch_start(run_key: &str, approved_key: &str, enabled: bool) -> io::Result<()> {
    if !enabled {
        return delete_value(run_key);
    }
    let exe = std::env::current_exe()?;
    RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(run_key)?
        .0
        .set_value(NAME, &format!("\"{}\" {HIDDEN}", exe.display()))?;
    delete_value(approved_key)
}

fn stored_allow_control(key: &str) -> bool {
    allows_control(
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(key)
            .and_then(|key| key.get_value::<u32, _>(ALLOW_CONTROL))
            .ok(),
    )
}

fn store_allow_control(key: &str, allow_control: bool) -> io::Result<()> {
    RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(key)?
        .0
        .set_value(ALLOW_CONTROL, &stored_control(allow_control))
}

fn first_run() -> bool {
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(APP_KEY)
        .and_then(|key| key.get_value::<u32, _>(ASKED))
        .is_err()
}

pub fn setup_dismissed() -> bool {
    stored_dismissal(APP_KEY)
}

pub fn dismiss_setup() {
    if let Err(error) = store_dismissal(APP_KEY) {
        eprintln!("Could not remember that the setup was closed: {error}");
    }
}

fn stored_dismissal(key: &str) -> bool {
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(key)
        .and_then(|key| key.get_value::<u32, _>(SETUP_DISMISSED))
        .is_ok()
}

fn store_dismissal(key: &str) -> io::Result<()> {
    RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(key)?
        .0
        .set_value(SETUP_DISMISSED, &1u32)
}

#[derive(Default)]
struct Sidecar {
    service: Mutex<Option<Service>>,
    switching: AtomicBool,
}

struct Service {
    path: PathBuf,
    log: PathBuf,
    job: OwnedHandle,
    child: Option<Child>,
    started: Option<Instant>,
    allow_control: bool,
}

impl Service {
    fn new(path: PathBuf, log: PathBuf, allow_control: bool) -> io::Result<Self> {
        let raw = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
        let set = unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )
        };
        if set == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            path,
            log,
            job,
            child: None,
            started: None,
            allow_control,
        })
    }

    fn running(&mut self) -> io::Result<bool> {
        Ok(match self.child.as_mut() {
            Some(child) => child.try_wait()?.is_none(),
            None => false,
        })
    }

    fn stop(&mut self) -> io::Result<()> {
        if let Some(child) = self.child.as_mut() {
            if child.try_wait()?.is_none() {
                child.kill()?;
            }
            child.wait()?;
        }
        self.child = None;
        Ok(())
    }

    fn restart(&mut self, allow_control: bool) -> io::Result<()> {
        self.stop()?;
        self.allow_control = allow_control;
        self.started = None;
        self.ensure()
    }

    fn revive(&mut self) -> io::Result<()> {
        let settled = self.started.is_none_or(|at| at.elapsed() >= RESPAWN_AFTER);
        if settled && !self.running()? {
            self.restart(self.allow_control)?;
        }
        Ok(())
    }

    fn ensure(&mut self) -> io::Result<()> {
        let exit_code = match self.child.as_mut().map(Child::try_wait).transpose()? {
            Some(None) => return Ok(()),
            Some(Some(status)) => status.code(),
            None => None,
        };
        self.child = None;
        if !restart_due(exit_code, self.started.map(|at| at.elapsed())) {
            return Ok(());
        }
        self.started = Some(Instant::now());
        let mut command = Command::new(&self.path);
        if let Some(home) = std::env::var_os("USERPROFILE") {
            command.current_dir(home);
        }
        let mut child = command
            .args(service_args(self.allow_control))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(fresh_log(&self.log)?)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        if unsafe { AssignProcessToJobObject(self.job.as_raw_handle(), child.as_raw_handle()) } == 0
        {
            let error = io::Error::last_os_error();
            child.kill()?;
            return Err(error);
        }
        self.child = Some(child);
        Ok(())
    }
}

async fn status(
    endpoint: &admin::Endpoint,
    limit: Duration,
) -> Result<Option<Status>, admin::ClientError> {
    let value = admin::call(endpoint, "status", Value::Null, limit).await?;
    Ok(serde_json::from_value(value).ok())
}

fn with_service<T>(app: &AppHandle, act: impl FnOnce(&mut Service) -> T) -> Option<T> {
    lock(&app.state::<Sidecar>().service).as_mut().map(act)
}

async fn check(app: &AppHandle) -> String {
    let Ok(endpoint) = admin::default_endpoint() else {
        return OFFLINE.into();
    };
    match status(&endpoint, Duration::from_secs(3)).await {
        Ok(Some(status)) => describe(&status),
        Ok(None) => NAME.into(),
        Err(error) => {
            if let admin::ClientError::Offline(_) = error {
                if let Some(Err(error)) = with_service(app, Service::ensure) {
                    eprintln!("Could not start the service: {error}");
                }
            }
            OFFLINE.into()
        }
    }
}

pub fn controls(app: &AppHandle) -> Controls {
    Controls {
        switchable: lock(&app.state::<Sidecar>().service).is_some(),
        stored: stored_allow_control(APP_KEY),
        unit: false,
    }
}

pub fn help(app: &AppHandle) -> Help {
    let log = with_service(app, |service| service.log.clone());
    Help {
        start: None,
        restarts: log.is_some(),
        logs: log
            .iter()
            .flat_map(|log| [log.clone(), old_log(log)])
            .filter(|log| log.is_file())
            .map(|log| log.display().to_string())
            .collect(),
    }
}

pub async fn set_controls(app: &AppHandle, allow_control: bool) -> Result<(), String> {
    let sidecar = app.state::<Sidecar>();
    if sidecar.switching.swap(true, Ordering::AcqRel) {
        return Err("Already restarting".into());
    }
    let result = switch_controls(app, allow_control).await;
    sidecar.switching.store(false, Ordering::Release);
    result
}

async fn switch_controls(app: &AppHandle, allow_control: bool) -> Result<(), String> {
    let endpoint = admin::default_endpoint().map_err(|error| format!("{error:#}"))?;
    let running = with_service(app, Service::running)
        .ok_or("TuxThing didn't start this service, so it can't restart it")?
        .map_err(|error| format!("Couldn't check the service: {error}"))?;
    let offline = matches!(
        status(&endpoint, Duration::from_secs(1)).await,
        Err(admin::ClientError::Offline(_))
    );
    if !running && !offline {
        return Err("Another copy of the service is running. Quit it and try again".into());
    }
    store_allow_control(APP_KEY, allow_control)
        .map_err(|error| format!("Couldn't save the setting: {error}"))?;
    with_service(app, |service| service.restart(allow_control))
        .transpose()
        .map_err(|error| format!("Couldn't restart the service: {error}"))?;
    let deadline = Instant::now() + SWITCH_WAIT;
    loop {
        match status(&endpoint, Duration::from_secs(1)).await {
            Ok(Some(status)) if status.macros == allow_control => return Ok(()),
            Err(admin::ClientError::Offline(_)) => {
                if let Some(Err(error)) = with_service(app, Service::revive) {
                    eprintln!("Could not start the service: {error}");
                }
            }
            _ => {}
        }
        if Instant::now() >= deadline {
            let log = with_service(app, |service| service.log.display().to_string());
            return Err(format!(
                "Service not back after {} seconds. Log: {}",
                SWITCH_WAIT.as_secs(),
                log.unwrap_or_default()
            ));
        }
        tokio::time::sleep(SWITCH_POLL).await;
    }
}

fn quit_on_request(app: &AppHandle) -> io::Result<()> {
    let raw = unsafe { CreateEventW(ptr::null(), 0, 0, w!("Local\\TuxThing.Quit")) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let event = unsafe { OwnedHandle::from_raw_handle(raw) };
    let app = app.clone();
    std::thread::spawn(move || {
        if unsafe { WaitForSingleObject(event.as_raw_handle(), INFINITE) } == WAIT_OBJECT_0 {
            app.exit(0);
        }
    });
    Ok(())
}

fn prepare_service(log_dir: &Path) -> io::Result<Option<Service>> {
    let Some(path) = service_path() else {
        return Ok(None);
    };
    fs::create_dir_all(log_dir)?;
    Service::new(
        path,
        log_dir.join("service.log"),
        stored_allow_control(APP_KEY),
    )
    .map(Some)
}

pub fn start(app: &AppHandle) -> tauri::Result<()> {
    if service_path().is_some() && first_run() {
        if let Err(error) = set_start_at_sign_in(true) {
            eprintln!("Could not turn on starting at sign-in: {error}");
        }
    }
    let open = MenuItem::with_id(app, "open", "Open TuxThing", true, None::<&str>)?;
    let sign_in = CheckMenuItem::with_id(
        app,
        "sign-in",
        "Start at sign-in",
        true,
        starts_at_sign_in(),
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
    let sign_in_shown = sign_in.clone();
    app.manage(Flyout::default());
    if let Err(error) = quit_on_request(app) {
        eprintln!("The installer cannot ask TuxThing to quit: {error}");
    }
    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip(NAME)
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app, event| match event.id().as_ref() {
            "open" => show(app),
            "quit" => app.exit(0),
            "sign-in" => {
                if let Err(error) = set_start_at_sign_in(!starts_at_sign_in()) {
                    eprintln!("Could not change starting at sign-in: {error}");
                }
                let _ = sign_in.set_checked(starts_at_sign_in());
            }
            item => {
                if crate::ask_device(app, item) {
                    show(app);
                }
            }
        })
        .on_tray_icon_event(|tray, event| {
            let app = tray.app_handle();
            if let Some(rect) = icon_rect(&event) {
                *lock(&app.state::<Flyout>().icon) = Some(Seen {
                    icon: area_of(rect),
                    taskbar: taskbar(),
                });
            }
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                toggle(app);
            }
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;

    let service = prepare_service(&app.path().app_log_dir()?).unwrap_or_else(|error| {
        eprintln!("The service cannot be started from here: {error}");
        None
    });
    app.manage(Sidecar {
        service: Mutex::new(service),
        ..Sidecar::default()
    });
    tauri::async_runtime::block_on(check(app));
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut shown = String::new();
        let mut starts = starts_at_sign_in();
        tokio::time::sleep(Duration::from_secs(1)).await;
        loop {
            let text = check(&app).await;
            if text != shown
                && app
                    .tray_by_id(TRAY_ID)
                    .is_some_and(|tray| tray.set_tooltip(Some(&text)).is_ok())
            {
                shown = text;
            }
            let starts_now = starts_at_sign_in();
            if starts_now != starts && sign_in_shown.set_checked(starts_now).is_ok() {
                starts = starts_now;
            }
            tokio::time::sleep(POLL).await;
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use winreg::{enums::REG_BINARY, RegValue};

    #[test]
    fn switching_on_undoes_task_managers_switch() {
        let key = format!(r"{APP_KEY}\Test-sign-in-{}", std::process::id());
        let (run, approved) = (format!(r"{key}\Run"), format!(r"{key}\Approved"));
        let user = RegKey::predef(HKEY_CURRENT_USER);
        assert!(!starts_from(&run, &approved));
        switch_start(&run, &approved, true).unwrap();
        assert!(starts_from(&run, &approved));
        user.create_subkey(&approved)
            .unwrap()
            .0
            .set_raw_value(
                NAME,
                &RegValue {
                    bytes: vec![3, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8].into(),
                    vtype: REG_BINARY,
                },
            )
            .unwrap();
        assert!(!starts_from(&run, &approved));
        switch_start(&run, &approved, true).unwrap();
        assert!(starts_from(&run, &approved));
        switch_start(&run, &approved, false).unwrap();
        switch_start(&run, &approved, false).unwrap();
        assert!(!starts_from(&run, &approved));
        user.delete_subkey_all(&key).unwrap();
    }

    #[test]
    fn a_closed_setup_is_remembered_in_the_registry() {
        let key = format!(r"{APP_KEY}\Test-setup-{}", std::process::id());
        assert!(!stored_dismissal(&key));
        store_dismissal(&key).unwrap();
        assert!(stored_dismissal(&key));
        RegKey::predef(HKEY_CURRENT_USER)
            .delete_subkey_all(&key)
            .unwrap();
    }

    #[test]
    fn the_controls_setting_survives_a_round_trip_through_the_registry() {
        let key = format!(r"{APP_KEY}\Test-{}", std::process::id());
        assert!(stored_allow_control(&key));
        store_allow_control(&key, false).unwrap();
        assert!(!stored_allow_control(&key));
        store_allow_control(&key, true).unwrap();
        assert!(stored_allow_control(&key));
        store_allow_control(&key, false).unwrap();
        assert!(!stored_allow_control(&key));
        RegKey::predef(HKEY_CURRENT_USER)
            .delete_subkey_all(&key)
            .unwrap();
    }
}
