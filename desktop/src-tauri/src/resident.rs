use crate::Status;
#[cfg(any(windows, test))]
use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    time::Duration,
};
use tauri::RunEvent;

pub const HIDDEN: &str = "--hidden";
const TOOLTIP_MAX: usize = 120;
#[cfg(any(windows, test))]
const RESTART_AFTER: Duration = Duration::from_secs(30);
#[cfg(any(windows, test))]
const SERVICE_UPGRADED: i32 = 75;
#[cfg(any(windows, test))]
const READ_ONLY: &str = "--read-only";

pub fn start_hidden(mut args: impl Iterator<Item = String>) -> bool {
    args.any(|arg| arg == HIDDEN)
}

pub fn keep_running(event: &RunEvent) {
    if let RunEvent::ExitRequested {
        code: None, api, ..
    } = event
    {
        api.prevent_exit();
    }
}

#[cfg(any(windows, test))]
pub fn restart_due(exit_code: Option<i32>, since_start: Option<Duration>) -> bool {
    exit_code == Some(SERVICE_UPGRADED)
        || since_start.is_none_or(|elapsed| elapsed >= RESTART_AFTER)
}

#[cfg(any(windows, test))]
pub fn service_args(allow_control: bool) -> &'static [&'static str] {
    if allow_control {
        &[]
    } else {
        &[READ_ONLY]
    }
}

#[cfg(any(windows, test))]
pub fn allows_control(stored: Option<u32>) -> bool {
    stored.is_none_or(|value| value != 0)
}

#[cfg(any(windows, test))]
pub fn stored_control(allow_control: bool) -> u32 {
    u32::from(allow_control)
}

#[cfg(any(windows, test))]
pub fn starts_with_windows(run: bool, approved: Option<&[u8]>) -> bool {
    run && approved
        .and_then(|bytes| bytes.first())
        .is_none_or(|state| state & 1 == 0)
}

#[cfg(any(windows, test))]
pub fn old_log(log: &Path) -> PathBuf {
    log.with_extension("old.log")
}

#[cfg(any(windows, test))]
pub fn fresh_log(log: &Path) -> io::Result<File> {
    match fs::rename(log, old_log(log)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            OpenOptions::new().create(true).append(true).open(log)
        }
        _ => File::create(log),
    }
}

pub fn describe(status: &Status) -> String {
    let text = match &status.player {
        Some(player) if !player.title.is_empty() && !player.artist.is_empty() => {
            format!("{}\n{}", player.title, player.artist)
        }
        Some(player) if !player.title.is_empty() => player.title.clone(),
        _ => "TuxThing\nNothing playing".into(),
    };
    shorten(&text)
}

fn shorten(text: &str) -> String {
    let mut units = 0;
    text.chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= TOOLTIP_MAX
        })
        .collect()
}

pub fn fitted_height(height: i32, room: i32, gap: i32) -> i32 {
    height.min(room - 2 * gap).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_is_no_taller_than_the_room_between_its_gaps() {
        assert_eq!(fitted_height(560, 1032, 12), 560);
        assert_eq!(fitted_height(560, 584, 12), 560);
        assert_eq!(fitted_height(560, 464, 12), 440);
    }

    #[test]
    fn tooltips_fit_the_windows_limit() {
        assert_eq!(shorten("short"), "short");
        assert_eq!(shorten(&"a".repeat(500)).len(), TOOLTIP_MAX);
        let emoji = shorten(&"\u{1f3b5}".repeat(500));
        assert_eq!(emoji.encode_utf16().count(), TOOLTIP_MAX);
    }

    #[test]
    fn an_upgraded_service_restarts_at_once_and_a_crashing_one_waits() {
        let soon = Some(Duration::from_secs(2));
        let later = Some(RESTART_AFTER);
        assert!(restart_due(None, None));
        assert!(restart_due(Some(SERVICE_UPGRADED), soon));
        assert!(!restart_due(Some(1), soon));
        assert!(!restart_due(None, soon));
        assert!(!restart_due(Some(0), soon));
        assert!(restart_due(Some(1), later));
        assert!(restart_due(None, later));
    }

    #[test]
    fn the_service_gets_read_only_only_when_controls_are_off() {
        assert!(service_args(true).is_empty());
        assert_eq!(service_args(false), ["--read-only"]);
    }

    #[test]
    fn controls_stay_on_until_turned_off_and_survive_a_round_trip() {
        assert!(allows_control(None));
        assert!(!allows_control(Some(0)));
        assert!(allows_control(Some(1)));
        for allow in [true, false] {
            assert_eq!(allows_control(Some(stored_control(allow))), allow);
        }
    }

    #[test]
    fn a_restart_keeps_the_log_of_the_run_before() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("tuxthing-log-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let log = dir.join("service.log");
        for run in ["first", "second", "third"] {
            fresh_log(&log).unwrap().write_all(run.as_bytes()).unwrap();
        }
        assert_eq!(old_log(&log), dir.join("service.old.log"));
        assert_eq!(fs::read_to_string(&log).unwrap(), "third");
        assert_eq!(fs::read_to_string(old_log(&log)).unwrap(), "second");
        fs::remove_file(old_log(&log)).unwrap();
        fs::create_dir_all(old_log(&log).join("in the way")).unwrap();
        fresh_log(&log).unwrap().write_all(b", fourth").unwrap();
        assert_eq!(fs::read_to_string(&log).unwrap(), "third, fourth");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_start_disabled_in_task_manager_counts_as_off() {
        assert!(starts_with_windows(true, None));
        assert!(starts_with_windows(true, Some(&[2, 0, 0, 0])));
        assert!(starts_with_windows(true, Some(&[6, 0, 0, 0])));
        assert!(!starts_with_windows(true, Some(&[3, 0, 0, 0, 9, 9])));
        assert!(!starts_with_windows(true, Some(&[7])));
        assert!(starts_with_windows(true, Some(&[])));
        assert!(!starts_with_windows(false, None));
    }

    #[test]
    fn only_the_sign_in_start_is_hidden() {
        let args = |list: &[&str]| list.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        assert!(start_hidden(args(&["app.exe", "--hidden"]).into_iter()));
        assert!(!start_hidden(args(&["app.exe"]).into_iter()));
    }
}
