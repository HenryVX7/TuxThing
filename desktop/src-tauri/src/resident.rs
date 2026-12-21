use crate::Status;
#[cfg(any(windows, test))]
use std::time::Duration;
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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn only_the_sign_in_start_is_hidden() {
        let args = |list: &[&str]| list.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        assert!(start_hidden(args(&["app.exe", "--hidden"]).into_iter()));
        assert!(!start_hidden(args(&["app.exe"]).into_iter()));
    }
}
