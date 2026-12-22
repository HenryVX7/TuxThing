use super::autostart;
use crate::{admin::SOCKET_ENV, resident::start_hidden};
use std::{
    env,
    ffi::OsString,
    fs,
    io::{self, IsTerminal, Write},
    net::Shutdown,
    os::{
        fd::OwnedFd,
        unix::{net::UnixStream, process::CommandExt},
    },
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use zbus::{
    blocking::{fdo::DBusProxy, Connection},
    names::BusName,
};

pub const FOREGROUND: &str = "--foreground";
const JOURNAL: &str = "/run/systemd/journal/stdout";
const IDENTIFIER: &str = "tuxthing-desktop";
const INFO: u8 = 6;
const SIGN_IN_WINDOW: Duration = Duration::from_secs(15);
const UNIT_START_WAIT: Duration = Duration::from_secs(5);
const UNIT_START_POLL: Duration = Duration::from_millis(100);

fn detaches(foreground: bool, on_terminal: bool, already_running: impl FnOnce() -> bool) -> bool {
    !foreground && on_terminal && !already_running()
}

fn shares_the_unit_socket(socket: Option<OsString>) -> bool {
    socket.is_none_or(|socket| socket.is_empty())
}

fn in_foreground(mut args: impl Iterator<Item = String>) -> bool {
    args.any(|arg| arg == FOREGROUND)
}

fn hands_over_quietly(on_terminal: bool, running_for: impl FnOnce() -> Option<Duration>) -> bool {
    !on_terminal && running_for().is_some_and(|age| age < SIGN_IN_WINDOW)
}

pub fn leave_terminal(identifier: &str) {
    let on_terminal = io::stdin().is_terminal() || io::stdout().is_terminal();
    if hands_over_quietly(on_terminal, || running_for(identifier)) {
        std::process::exit(0);
    }
    let foreground = cfg!(debug_assertions) || in_foreground(env::args().skip(1));
    if !detaches(foreground, on_terminal, || running(identifier)) {
        return;
    }
    if shares_the_unit_socket(env::var_os(SOCKET_ENV)) && autostart::unit_in_session() {
        match autostart::start_unit() {
            Ok(()) => {
                let hidden = start_hidden(env::args());
                if hands_over_after_unit_start(hidden, || appears(identifier)) {
                    return;
                }
                std::process::exit(0);
            }
            Err(error) => {
                eprintln!("Could not start the unit, starting in the background: {error}")
            }
        }
    }
    match relaunch() {
        Ok(()) => std::process::exit(0),
        Err(error) => eprintln!("Could not move to the background, staying here: {error}"),
    }
}

fn hands_over_after_unit_start(hidden: bool, appeared: impl FnOnce() -> bool) -> bool {
    !hidden && appeared()
}

fn appears(identifier: &str) -> bool {
    let deadline = Instant::now() + UNIT_START_WAIT;
    while Instant::now() < deadline {
        if running(identifier) {
            return true;
        }
        thread::sleep(UNIT_START_POLL);
    }
    eprintln!("tuxthing-desktop.service started but has no window yet; see journalctl --user -u tuxthing-desktop");
    false
}

fn single_instance(identifier: &str) -> Option<BusName<'static>> {
    BusName::try_from(format!("{identifier}.SingleInstance")).ok()
}

fn running(identifier: &str) -> bool {
    let Ok(bus) = Connection::session() else {
        return false;
    };
    let Ok(dbus) = DBusProxy::new(&bus) else {
        return false;
    };
    single_instance(identifier)
        .and_then(|name| dbus.name_has_owner(name).ok())
        .unwrap_or(false)
}

fn running_for(identifier: &str) -> Option<Duration> {
    let bus = Connection::session().ok()?;
    let dbus = DBusProxy::new(&bus).ok()?;
    let pid = dbus
        .get_connection_unix_process_id(single_instance(identifier)?)
        .ok()?;
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let uptime = fs::read_to_string("/proc/uptime").ok()?;
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    age(&stat, &uptime, u64::try_from(ticks).ok()?)
}

fn age(stat: &str, uptime: &str, ticks_per_second: u64) -> Option<Duration> {
    let (_, fields) = stat.rsplit_once(')')?;
    let started: u64 = fields.split_whitespace().nth(19)?.parse().ok()?;
    let now: f64 = uptime.split_whitespace().next()?.parse().ok()?;
    let started = Duration::from_secs_f64(started as f64 / ticks_per_second.max(1) as f64);
    Duration::try_from_secs_f64(now).ok()?.checked_sub(started)
}

fn relaunch() -> io::Result<()> {
    let mut command = Command::new(env::current_exe()?);
    command
        .args(env::args_os().skip(1))
        .arg(FOREGROUND)
        .stdin(Stdio::null());
    match journal() {
        Ok(stream) => {
            let errors = stream.try_clone()?;
            command
                .stdout(OwnedFd::from(stream))
                .stderr(OwnedFd::from(errors));
        }
        Err(_) => {
            command.stdout(Stdio::null()).stderr(Stdio::null());
        }
    }
    unsafe {
        command.pre_exec(|| match libc::setsid() {
            -1 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        });
    }
    command.spawn().map(drop)
}

fn journal() -> io::Result<UnixStream> {
    let mut stream = UnixStream::connect(JOURNAL)?;
    stream.write_all(journal_header(IDENTIFIER, INFO).as_bytes())?;
    stream.shutdown(Shutdown::Read)?;
    Ok(stream)
}

fn journal_header(identifier: &str, priority: u8) -> String {
    format!("{identifier}\n\n{priority}\n0\n0\n0\n0\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_terminal_start_without_foreground_detaches() {
        assert!(detaches(false, true, || false));
        assert!(!detaches(true, true, || false));
        assert!(!detaches(false, false, || false));
        assert!(!detaches(true, false, || false));
    }

    #[test]
    fn a_launch_with_its_own_socket_does_not_start_the_unit() {
        assert!(shares_the_unit_socket(None));
        assert!(shares_the_unit_socket(Some("".into())));
        assert!(!shares_the_unit_socket(Some(
            "/run/user/1000/other.sock".into()
        )));
    }

    #[test]
    fn a_running_copy_keeps_the_launch_in_the_foreground_to_hand_over() {
        assert!(!detaches(false, true, || true));
    }

    #[test]
    fn the_running_check_is_skipped_when_nothing_would_detach() {
        let never = || panic!("asked the bus without a reason");
        assert!(!detaches(true, true, never));
        assert!(!detaches(false, false, never));
    }

    #[test]
    fn a_launch_without_a_terminal_right_after_the_running_copy_started_stays_quiet() {
        let after = |seconds| move || Some(Duration::from_secs(seconds));
        assert!(hands_over_quietly(false, after(2)));
        assert!(hands_over_quietly(false, after(14)));
        assert!(!hands_over_quietly(false, after(15)));
        assert!(!hands_over_quietly(false, after(600)));
        assert!(!hands_over_quietly(false, || None));
    }

    #[test]
    fn a_terminal_launch_always_hands_over_without_asking_the_bus() {
        assert!(!hands_over_quietly(true, || panic!("asked the bus")));
    }

    #[test]
    fn the_running_copy_age_comes_from_its_start_time_after_boot() {
        let stat =
            "4242 (tuxthing (desk)) S 1 4242 4242 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 1 0 12000 0 0";
        assert_eq!(
            age(stat, "125.50 900.00\n", 100),
            Some(Duration::from_millis(5500))
        );
        assert_eq!(age(stat, "100.00 1.00\n", 100), None);
        assert_eq!(age("4242 (tux) S 1", "125.50 900.00\n", 100), None);
        assert_eq!(age(stat, "", 100), None);
    }

    #[test]
    fn after_starting_the_unit_only_a_visible_launch_hands_over() {
        assert!(hands_over_after_unit_start(false, || true));
        assert!(!hands_over_after_unit_start(false, || false));
        assert!(!hands_over_after_unit_start(true, || panic!(
            "waited for a hidden start"
        )));
    }

    #[test]
    fn the_foreground_flag_is_found_anywhere() {
        let args = |list: &[&str]| list.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        assert!(in_foreground(
            args(&["--hidden", "--foreground"]).into_iter()
        ));
        assert!(in_foreground(args(&["--foreground"]).into_iter()));
        assert!(!in_foreground(args(&["--hidden"]).into_iter()));
        assert!(!in_foreground(args(&["--foreground=no"]).into_iter()));
    }

    #[test]
    fn the_journal_stream_is_tagged_with_the_app_name_at_info_level() {
        assert_eq!(
            journal_header(IDENTIFIER, INFO),
            "tuxthing-desktop\n\n6\n0\n0\n0\n0\n"
        );
    }
}
