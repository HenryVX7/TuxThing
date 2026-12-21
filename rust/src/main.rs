mod demo;
mod device;
mod mirror;
mod runtime;
mod selection;
mod web;

use anyhow::bail;
use clap::{Args, Parser, Subcommand};
use futures_util::FutureExt;
use runtime::Runtime;
use serde_json::Value;
use std::{
    net::Ipv4Addr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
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
    #[command(about = "(Re)install the loader page and sleep daemon, and enroll the Car Thing")]
    InstallLoader(Target),
    #[command(about = "(Re)install the sleep daemon with the configured timings")]
    InstallSleepd(Target),
    #[command(
        about = "Restore the stock daemons, remove the sleep daemon and forget the Car Thing"
    )]
    UninstallDevice(Target),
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

struct Control {
    service: web::Service,
    screen: Arc<mirror::Screen>,
}

impl Control {
    fn status(&self) -> Value {
        let mut status = self.service.status();
        status["installing"] = serde_json::json!(self.service.device.installing());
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
                "config.set" => self.service.set_config(args).await,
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
                _ => bail!("Unknown operation {op:?}"),
            }
        })
    }
}

#[tokio::main(worker_threads = 2)]
async fn main() -> anyhow::Result<()> {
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
                return Ok(());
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

async fn serve(options: Serve) -> anyhow::Result<()> {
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
        store: device::Store::default_location(),
        serial: options.device,
        port,
        track: true,
        pace: device::Pace::default(),
        settings: live.device_settings(),
        shutdown: shutdown.clone(),
    });
    let devices = tokio::spawn(manager.clone().run());
    let screen = mirror::Screen::new(manager.clone());
    let art = Art::new();
    let macros = load_macros();
    let avatars = art.clone();
    let discord = discord::Hub::with_default_factory(
        Arc::new(move |url: &str| avatars.allow(url)),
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
    };
    service.apply_discord();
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
    let result = axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            tokio::select! {
                _ = shutdown_signal() => {}
                _ = upgrade::replaced(installed, upgrade::CHECK_INTERVAL) => restart.store(true, Ordering::Relaxed),
            }
            signal.send_replace(true);
        })
        .await;
    stop.send_replace(true);
    screen.close().await;
    devices.await?;
    administration.await?;
    discord.stop();
    live.close();
    art.shutdown().await;
    macros.stop().await;
    result?;
    if upgraded.load(Ordering::Relaxed) {
        std::process::exit(upgrade::RESTART_EXIT_CODE);
    }
    Ok(())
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
