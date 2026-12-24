mod demo;
mod device;
mod mirror;
mod runtime;
mod scores;
mod selection;
mod web;

use anyhow::bail;
use clap::{Args, Parser, Subcommand};
use futures_util::FutureExt;
use runtime::Runtime;
use scores::Scores;
use serde_json::Value;
use std::{
    net::Ipv4Addr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::watch;
use tuxthing::{
    admin::{self, Admin, AdminFuture},
    art::Art,
    config::{self, Settings},
    discord, doctor, logs,
    lyrics::{self, Lyrics},
    macros::Macros,
    upgrade,
};

const OPEN_REQUESTS_GRACE: Duration = Duration::from_secs(2);
const BLOCKING_GRACE: Duration = Duration::from_millis(500);

#[derive(Parser)]
#[command(
    version,
    about = "TuxThing: control this PC from a Car Thing",
    args_conflicts_with_subcommands = true
)]
struct Options {
    #[command(subcommand)]
    command: Option<Command>,
    #[command(flatten)]
    serve: Serve,
}

#[derive(Subcommand)]
enum Command {
    #[command(about = "Run the service (the default)")]
    Serve(Serve),
    #[cfg_attr(windows, command(hide = true))]
    #[command(
        about = "Check the service, audio tools, adb, settings and the Car Thing and explain what's wrong"
    )]
    Doctor {
        #[arg(long, default_value_t = 8781, help = "The service's host port")]
        port: u16,
    },
    #[command(about = "Install TuxThing on a Car Thing, enroll it and check the connection")]
    Setup {
        #[arg(long, value_name = "SERIAL", help = "The Car Thing to set up")]
        serial: Option<String>,
        #[arg(long, help = "Don't wait for the Car Thing to appear")]
        no_wait: bool,
        #[arg(long, default_value_t = 8781, help = "The service's host port")]
        port: u16,
    },
    #[command(
        subcommand,
        about = "Read and control an enrolled Car Thing through the service"
    )]
    Device(DeviceCommand),
    #[command(about = "(Re)install the loader page and sleep daemon, and enroll the Car Thing")]
    InstallLoader(Target),
    #[command(about = "(Re)install the sleep daemon with the configured timings")]
    InstallSleepd(Target),
    #[command(
        about = "Restore the stock daemons, remove the sleep daemon and forget the Car Thing"
    )]
    UninstallDevice(Target),
}

#[derive(Subcommand)]
enum DeviceCommand {
    #[command(about = "Show the Car Thing's firmware version, USID, Bluetooth MAC and brightness")]
    Info(Pick),
    #[command(about = "Set the screen brightness: 1 to 100, or auto for the light sensor")]
    Brightness {
        #[arg(value_name = "LEVEL", value_parser = device::Level::parse)]
        level: device::Level,
    },
    #[command(about = "Restart the Car Thing")]
    Reboot(Confirm),
    #[command(about = "Power the Car Thing off; it stays off until it is unplugged and replugged")]
    PowerOff(Confirm),
}

#[derive(Args)]
struct Pick {
    #[arg(long, value_name = "SERIAL", help = "The Car Thing to ask")]
    serial: Option<String>,
}

#[derive(Args)]
struct Confirm {
    #[arg(long, value_name = "SERIAL", help = "The Car Thing to change")]
    serial: Option<String>,
    #[arg(long, short, help = "Don't ask first")]
    yes: bool,
}

#[derive(Args)]
struct Target {
    #[arg(long, value_name = "SERIAL", help = "The Car Thing to change")]
    serial: Option<String>,
    #[arg(long, default_value_t = 8781, help = "The service's host port")]
    port: u16,
}

#[derive(Args)]
struct Serve {
    #[arg(long, default_value_t = 8781)]
    port: u16,
    #[arg(
        long,
        help = "Use a simulated player, microphone and Discord call without accessing desktop media, audio or Discord"
    )]
    demo: bool,
    #[arg(
        long,
        help = "Refuse playback, volume, mic and macro commands; wins over --allow-control"
    )]
    read_only: bool,
    #[arg(
        long = "allow-control",
        id = "allow_control",
        help = "Ignored; kept for older setups"
    )]
    _allow_control: bool,
    #[arg(
        long,
        value_name = "SERIAL",
        help = "Forward this Car Thing on USB to the service without enrolling it"
    )]
    device: Option<String>,
}

impl Serve {
    fn allows_control(&self) -> bool {
        !self.read_only
    }
}

async fn shutdown_signal() {
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            _ = term.recv() => return,
            _ = tokio::signal::ctrl_c() => return,
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

fn load_settings() -> Settings {
    let mut settings = Settings::new(config::config_path());
    match settings.reload() {
        Ok(_) => {
            for warning in settings.load_warnings() {
                log::warn!("Settings: {warning}");
            }
            if let Err(e) = settings.ensure_file() {
                log::warn!("Settings not saved: {e:#}");
            }
        }
        Err(e) => log::warn!("Settings unreadable, using defaults until fixed or saved: {e:#}"),
    }
    settings
}

fn load_macros() -> Macros {
    let macros = Macros::default();
    if let Err(e) = macros.ensure_file() {
        eprintln!("Macros: cannot create {}: {e:#}", macros.path().display());
    }
    match macros.refresh_header() {
        Ok(true) => eprintln!(
            "Macros: replaced the Python header of {}",
            macros.path().display()
        ),
        Ok(false) => {}
        Err(e) => eprintln!(
            "Macros: cannot update the header of {}: {e:#}",
            macros.path().display()
        ),
    }
    macros.reload_if_changed();
    macros.watch();
    macros
}

fn lyrics_source(demo_mode: bool) -> anyhow::Result<Lyrics> {
    if demo_mode {
        return Ok(Lyrics::with_fetch(
            Arc::new(demo::Lyrics),
            lyrics::API,
            lyrics::CACHE_MAX,
            lyrics::TIMEOUT,
        ));
    }
    Lyrics::new()
}

fn sports_source(demo_mode: bool) -> anyhow::Result<Arc<Scores>> {
    if demo_mode {
        Scores::demo()
    } else {
        Scores::native()
    }
}

fn changes_brightness(patch: &Value) -> bool {
    patch
        .get("device")
        .is_some_and(|device| device.get("brightness").is_some())
}

struct Control {
    service: web::Service,
    screen: Arc<mirror::Screen>,
}

impl Control {
    fn status(&self) -> Value {
        let mut status = self.service.status();
        status["installing"] = serde_json::json!(self.service.device.installing());
        status["working"] = serde_json::json!(self.service.device.working());
        status["sports"] = self.service.scores.source();
        status["stateDir"] = serde_json::json!(self.service.device.state_dir());
        status
    }
}

impl Admin for Control {
    fn call<'a>(&'a self, op: &'a str, args: Value) -> AdminFuture<'a> {
        Box::pin(async move {
            match op {
                "status" => Ok(self.status()),
                "config.get" => Ok(self.service.live.config_json()),
                "config.set" => {
                    if !self.service.control && changes_brightness(&args) {
                        bail!("Controls are read-only");
                    }
                    self.service.set_config(args).await
                }
                "macros.get" => Ok(self.service.macros.to_admin()),
                "macros.set" => {
                    let macros = self.service.macros.clone();
                    tokio::task::spawn_blocking(move || macros.save(&args)).await?
                }
                "macros.test" => self.service.macros.test(&args).await,
                "device.screenshot"
                | "device.image.chunk"
                | "device.mirror.start"
                | "device.mirror.frame"
                | "device.mirror.stop" => self.screen.call(op, args).await,
                op if op.starts_with("device.") => self.service.device.admin(op, args).await,
                "mics" => Ok(serde_json::to_value(self.service.runtime.inputs().await?)?),
                "logs" => Ok(logs::buffer().reply(&args)),
                "doctor" => {
                    let status = self.status();
                    let checkup = self.service.device.checkup();
                    Ok(doctor::run_in_service(self.service.ports[0], &status, &checkup).await)
                }
                "discord.status" => Ok(self.service.discord.status()),
                "discord.connect" => Ok(self.service.discord.authorize().await?),
                "discord.disconnect" => Ok(self.service.discord.forget().await?),
                "sports.teams" => self.service.scores.teams(&args).await,
                "sports.status" => Ok(self.service.scores.status()),
                _ => bail!("Unknown operation {op:?}"),
            }
        })
    }
}

fn main() -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let code = runtime.block_on(run()).unwrap_or_else(|error| {
        eprintln!("Error: {error:?}");
        1
    });
    runtime.shutdown_timeout(BLOCKING_GRACE);
    std::process::exit(code)
}

async fn run() -> anyhow::Result<i32> {
    let options = Options::parse();
    logs::init();
    let (command, port) = match options.command {
        None => return serve(options.serve).await,
        Some(Command::Serve(serve_options)) => return serve(serve_options).await,
        Some(Command::Doctor { port }) => {
            if cfg!(windows) {
                println!(
                    "On Windows the checks are in the TuxThing desktop app: open it from the \
                     notification area and look under Details."
                );
                return Ok(0);
            }
            std::process::exit(
                doctor::cli(
                    port,
                    &device::Checkup::platform(device::service_store().await),
                )
                .await,
            );
        }
        Some(Command::Setup {
            serial,
            no_wait,
            port,
        }) => (
            device::Command::Setup {
                serial,
                wait: !no_wait,
            },
            port,
        ),
        Some(Command::Device(command)) => {
            let remote = match command {
                DeviceCommand::Info(pick) => device::Remote::Info {
                    serial: pick.serial,
                },
                DeviceCommand::Brightness { level } => device::Remote::Brightness { level },
                DeviceCommand::Reboot(confirm) => device::Remote::Reboot {
                    serial: confirm.serial,
                    yes: confirm.yes,
                },
                DeviceCommand::PowerOff(confirm) => device::Remote::PowerOff {
                    serial: confirm.serial,
                    yes: confirm.yes,
                },
            };
            std::process::exit(device::run_remote(remote).await);
        }
        Some(Command::InstallLoader(target)) => (
            device::Command::InstallLoader {
                serial: target.serial,
            },
            target.port,
        ),
        Some(Command::InstallSleepd(target)) => (
            device::Command::InstallSleepd {
                serial: target.serial,
            },
            target.port,
        ),
        Some(Command::UninstallDevice(target)) => (
            device::Command::UninstallDevice {
                serial: target.serial,
            },
            target.port,
        ),
    };
    std::process::exit(device::run_command(command, port).await);
}

async fn serve(options: Serve) -> anyhow::Result<i32> {
    let installed = upgrade::installed_executable().and_then(upgrade::Watch::new);
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, options.port)).await?;
    let port = listener.local_addr()?.port();
    let allows_control = options.allows_control();
    let settings = load_settings();
    let runtime = Runtime::start(options.demo, settings.values().audio_prefs())?;
    let (stop, shutdown) = watch::channel(false);
    let live = web::Live::start(settings, lyrics_source(options.demo)?, &runtime);
    let manager = device::Manager::new(device::Setup {
        adb: device::Adb::platform(),
        usb: device::Usb::system(),
        store: device::Store::default_location(),
        serial: options.device,
        port,
        track: true,
        control: allows_control,
        pace: device::Pace::default(),
        settings: live.device_settings(),
        shutdown: shutdown.clone(),
    });
    let devices = tokio::spawn(manager.clone().run());
    let screen = mirror::Screen::new(manager.clone());
    let art = Art::new();
    let macros = load_macros();
    let scores = sports_source(options.demo)?;
    let avatars = art.clone();
    let discord = discord::Hub::with_default_factory(
        Arc::new(move |url: &str| avatars.allow_avatar(url)),
        options.demo,
    );
    let service = web::Service {
        runtime,
        ports: vec![port],
        device: manager,
        shutdown: shutdown.clone(),
        demo: options.demo,
        control: options.demo || allows_control,
        commands: allows_control,
        macros: macros.clone(),
        art: art.clone(),
        icons: tuxthing::icons::Icons::native(),
        live: live.clone(),
        discord: discord.clone(),
        scores: scores.clone(),
    };
    service.apply_discord();
    service.apply_sports();
    let scoring = tokio::spawn(scores.run(shutdown.clone()));
    service.watch_settings();
    let control: Arc<dyn Admin> = Arc::new(Control {
        service: service.clone(),
        screen: screen.clone(),
    });
    let administration = tokio::spawn(admin::serve(control, shutdown.clone()).map(|served| {
        if let Err(e) = served {
            log::warn!("Admin channel unavailable, continuing without it: {e:#}");
        }
    }));
    let app = web::router(service);
    println!("Listening on http://127.0.0.1:{port}");
    log::info!("Serving on http://127.0.0.1:{port}/");
    let signal = stop.clone();
    let upgraded = Arc::new(AtomicBool::new(false));
    let restart = upgraded.clone();
    let serving = axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            tokio::select! {
                _ = shutdown_signal() => {}
                _ = upgrade::replaced(installed, upgrade::CHECK_INTERVAL) => restart.store(true, Ordering::Relaxed),
            }
            signal.send_replace(true);
        })
        .into_future();
    let mut stopping = shutdown;
    let result = tokio::select! {
        result = serving => result,
        _ = async {
            let _ = stopping.wait_for(|stopping| *stopping).await;
            tokio::time::sleep(OPEN_REQUESTS_GRACE).await;
        } => {
            log::warn!("Closing connections with unfinished requests");
            Ok(())
        }
    };
    stop.send_replace(true);
    screen.close().await;
    devices.await?;
    administration.await?;
    scoring.await?;
    discord.stop();
    live.close();
    art.shutdown().await;
    macros.stop().await;
    result?;
    Ok(if upgraded.load(Ordering::Relaxed) {
        upgrade::RESTART_EXIT_CODE
    } else {
        0
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serve_is_the_default_and_device_commands_take_a_serial() {
        let options = Options::try_parse_from(["tuxthing", "--demo", "--port", "9"]).unwrap();
        assert!(options.command.is_none() && options.serve.demo && options.serve.port == 9);
        let options = Options::try_parse_from(["tuxthing", "serve", "--device", "SB1"]).unwrap();
        assert!(
            matches!(options.command, Some(Command::Serve(Serve { device: Some(ref s), .. })) if s == "SB1")
        );
        let options =
            Options::try_parse_from(["tuxthing", "setup", "--serial", "SB1", "--no-wait"]).unwrap();
        assert!(matches!(
            options.command,
            Some(Command::Setup { serial: Some(ref s), no_wait: true, port: 8781 }) if s == "SB1"
        ));
        for command in ["install-loader", "install-sleepd", "uninstall-device"] {
            assert!(
                Options::try_parse_from(["tuxthing", command]).is_ok(),
                "{command}"
            );
        }
        assert!(Options::try_parse_from(["tuxthing", "--demo", "setup"]).is_err());
        let options = Options::try_parse_from(["tuxthing", "doctor", "--port", "9"]).unwrap();
        assert!(matches!(options.command, Some(Command::Doctor { port: 9 })));
    }

    #[test]
    fn only_a_device_brightness_patch_counts_as_changing_brightness() {
        assert!(changes_brightness(
            &serde_json::json!({"device": {"brightness": 5}})
        ));
        assert!(!changes_brightness(
            &serde_json::json!({"device": {"wake_for_s": 5}})
        ));
        assert!(!changes_brightness(
            &serde_json::json!({"knob": {"brightness": 5}})
        ));
        assert!(!changes_brightness(&serde_json::json!({"device": 5})));
        assert!(!changes_brightness(&serde_json::json!(null)));
    }

    #[test]
    fn device_commands_read_and_control_an_enrolled_car_thing() {
        let parse =
            |args: &[&str]| Options::try_parse_from(["tuxthing", "device"].iter().chain(args));
        assert!(matches!(
            parse(&["info", "--serial", "SB1"]).unwrap().command,
            Some(Command::Device(DeviceCommand::Info(Pick { serial: Some(ref s) }))) if s == "SB1"
        ));
        assert!(matches!(
            parse(&["brightness", "auto"]).unwrap().command,
            Some(Command::Device(DeviceCommand::Brightness {
                level: device::Level::Auto
            }))
        ));
        assert!(matches!(
            parse(&["brightness", "40"]).unwrap().command,
            Some(Command::Device(DeviceCommand::Brightness {
                level: device::Level::Percent(40)
            }))
        ));
        assert!(parse(&["brightness", "0"]).is_err());
        assert!(parse(&["brightness"]).is_err());
        assert!(matches!(
            parse(&["power-off", "--yes"]).unwrap().command,
            Some(Command::Device(DeviceCommand::PowerOff(Confirm {
                yes: true,
                ..
            })))
        ));
        assert!(matches!(
            parse(&["reboot"]).unwrap().command,
            Some(Command::Device(DeviceCommand::Reboot(Confirm {
                yes: false,
                serial: None
            })))
        ));
    }

    #[test]
    fn control_is_on_unless_read_only_and_allow_control_changes_nothing() {
        let serve = |args: &[&str]| {
            Options::try_parse_from(["tuxthing"].iter().chain(args))
                .unwrap()
                .serve
        };
        assert!(serve(&[]).allows_control());
        assert!(serve(&["--allow-control"]).allows_control());
        assert!(!serve(&["--read-only"]).allows_control());
        assert!(!serve(&["--allow-control", "--read-only"]).allows_control());
        assert!(!serve(&["--read-only", "--allow-control"]).allows_control());
        let options =
            Options::try_parse_from(["tuxthing", "serve", "--read-only", "--allow-control"])
                .unwrap();
        assert!(matches!(
            options.command,
            Some(Command::Serve(ref serve)) if !serve.allows_control()
        ));
    }
}
