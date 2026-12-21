use crate::resident::HIDDEN;
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

const FILE: &str = "app.hphan.tuxthing.desktop";
const APP: &str = "tuxthing-desktop";
const APP_ID: &str = "app.hphan.tuxthing";
const SAFE: &str = "/._+-=:,@%";
const UNIT: &str = "tuxthing-desktop.service";
const SESSION: &str = "graphical-session.target";

#[derive(Debug, PartialEq)]
enum Method {
    Unit { enabled: bool },
    Entry,
}

fn choose(unit: Option<bool>, graphical_session: bool) -> Method {
    match unit {
        Some(enabled) if graphical_session => Method::Unit { enabled },
        _ => Method::Entry,
    }
}

fn unit_enabled(is_enabled: &str) -> Option<bool> {
    match is_enabled.trim() {
        "" | "not-found" => None,
        state => Some(matches!(state, "enabled" | "enabled-runtime")),
    }
}

fn systemctl(args: &[&str]) -> io::Result<Output> {
    Command::new("systemctl")
        .arg("--user")
        .args(args)
        .stdin(Stdio::null())
        .output()
}

fn method() -> Method {
    let unit = systemctl(&["is-enabled", UNIT])
        .ok()
        .and_then(|output| unit_enabled(&String::from_utf8_lossy(&output.stdout)));
    if unit.is_none() {
        return Method::Entry;
    }
    let graphical_session =
        systemctl(&["is-active", "--quiet", SESSION]).is_ok_and(|output| output.status.success());
    choose(unit, graphical_session)
}

fn switch_unit(enabled: bool) -> io::Result<()> {
    let verb = if enabled { "enable" } else { "disable" };
    let output = systemctl(&[verb, UNIT])?;
    if output.status.success() {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "systemctl --user {verb} {UNIT}: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    )))
}

pub fn unit_in_session() -> bool {
    matches!(method(), Method::Unit { .. })
}

pub fn start_unit() -> io::Result<()> {
    let output = systemctl(&["start", UNIT])?;
    if output.status.success() {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "systemctl --user start {UNIT}: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    )))
}

fn autostart_dir() -> Option<PathBuf> {
    let config = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(config.join("autostart"))
}

fn switched_off(entry: &str) -> bool {
    entry.lines().map(str::trim).any(|line| {
        line.eq_ignore_ascii_case("Hidden=true")
            || line.eq_ignore_ascii_case("X-GNOME-Autostart-enabled=false")
    })
}

fn exec_line(entry: &str) -> Option<&str> {
    let mut in_main_group = false;
    for line in entry.lines().map(str::trim) {
        if line.starts_with('[') {
            in_main_group = line == "[Desktop Entry]";
        } else if in_main_group {
            if let Some((key, value)) = line.split_once('=') {
                if key.trim_end() == "Exec" {
                    return Some(value.trim_start());
                }
            }
        }
    }
    None
}

fn exec_words(exec: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quoted = false;
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(next) = chars.next() {
                    word.push(match next {
                        's' if !quoted => ' ',
                        other => other,
                    });
                }
                started = true;
            }
            '"' => {
                quoted = !quoted;
                started = true;
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            c => {
                word.push(c);
                started = true;
            }
        }
    }
    if started {
        words.push(word);
    }
    words
}

fn base_name(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

fn launches_app(words: &[String]) -> bool {
    let mut words = words.iter().map(String::as_str);
    let mut program = words.next();
    if program.map(base_name) == Some("env") {
        program = None;
        while let Some(word) = words.next() {
            if matches!(word, "-u" | "--unset" | "-C" | "--chdir") {
                words.next();
            } else if !word.starts_with('-') && !word.contains('=') {
                program = Some(word);
                break;
            }
        }
    }
    match program.map(base_name) {
        Some(APP) => true,
        Some("flatpak") if words.next() == Some("run") => {
            let mut command = None;
            for word in words {
                if let Some(name) = word.strip_prefix("--command=") {
                    command = Some(base_name(name));
                } else if !word.starts_with('-') {
                    return command.map_or(word == APP_ID, |name| name == APP);
                }
            }
            false
        }
        _ => false,
    }
}

fn starts_app(entry: &str) -> bool {
    !switched_off(entry) && exec_line(entry).is_some_and(|exec| launches_app(&exec_words(exec)))
}

fn active_entries() -> Vec<PathBuf> {
    let Some(dir) = autostart_dir() else {
        return Vec::new();
    };
    let Ok(listing) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<PathBuf> = listing
        .filter_map(|item| item.ok().map(|item| item.path()))
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "desktop")
        })
        .filter(|path| fs::read_to_string(path).is_ok_and(|entry| starts_app(&entry)))
        .collect();
    entries.sort();
    entries
}

fn launchers(unit_enabled: bool, entries: &[PathBuf]) -> Vec<String> {
    let home = env::var_os("HOME").map(PathBuf::from);
    let shown = |path: &PathBuf| match home.as_ref().and_then(|home| path.strip_prefix(home).ok()) {
        Some(inside) => format!("~/{}", inside.display()),
        None => path.display().to_string(),
    };
    unit_enabled
        .then(|| UNIT.to_string())
        .into_iter()
        .chain(entries.iter().map(shown))
        .collect()
}

pub fn starters() -> Vec<String> {
    launchers(
        matches!(method(), Method::Unit { enabled: true }),
        &active_entries(),
    )
}

pub fn enabled() -> bool {
    matches!(method(), Method::Unit { enabled: true }) || !active_entries().is_empty()
}

pub fn set(enabled: bool) -> io::Result<()> {
    let unit = matches!(method(), Method::Unit { .. });
    if unit {
        switch_unit(enabled)?;
    }
    remove_entries()?;
    if enabled && !unit {
        write_entry()?;
    }
    Ok(())
}

fn own_entry() -> io::Result<PathBuf> {
    autostart_dir().map(|dir| dir.join(FILE)).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "neither XDG_CONFIG_HOME nor HOME is set",
        )
    })
}

fn remove_entries() -> io::Result<()> {
    let own = own_entry()?;
    let mut paths = active_entries();
    if !paths.contains(&own) {
        paths.push(own);
    }
    for path in paths {
        match fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    Ok(())
}

fn write_entry() -> io::Result<()> {
    let path = own_entry()?;
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    fs::write(&path, entry(&env::current_exe()?)?)
}

fn entry(exe: &Path) -> io::Result<String> {
    let exe = exe.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "the app's path is not valid UTF-8",
        )
    })?;
    Ok(format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=TuxThing\n\
         Comment=Car Thing status in the system tray\n\
         Exec={} {HIDDEN}\n\
         Icon=app.hphan.tuxthing\n\
         Terminal=false\n",
        exec_argument(exe)
    ))
}

fn exec_argument(argument: &str) -> String {
    let argument = argument.replace('%', "%%");
    if argument
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || SAFE.contains(c))
    {
        return argument;
    }
    let mut quoted = String::from('"');
    for c in argument.chars() {
        if matches!(c, '"' | '`' | '$' | '\\') {
            quoted.push('\\');
        }
        quoted.push(c);
    }
    quoted.push('"');
    quoted.replace('\\', "\\\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(exec: &str) -> Vec<String> {
        exec_words(exec)
    }

    #[test]
    fn exec_lines_split_into_words_with_quotes_and_escapes() {
        assert_eq!(words("tuxthing-desktop"), ["tuxthing-desktop"]);
        assert_eq!(
            words("  \"/opt/My Apps/tuxthing-desktop\"   --x "),
            ["/opt/My Apps/tuxthing-desktop", "--x"]
        );
        assert_eq!(words("a\\sb \"c\\\"d\""), ["a b", "c\"d"]);
        assert_eq!(words("say \"\""), ["say", ""]);
    }

    #[test]
    fn entries_that_run_the_app_are_found_through_wrappers() {
        let runs = |exec: &str| launches_app(&words(exec));
        assert!(runs("tuxthing-desktop"));
        assert!(runs("/usr/bin/tuxthing-desktop --hidden"));
        assert!(runs("env GDK_BACKEND=wayland tuxthing-desktop"));
        assert!(runs(
            "/usr/bin/env -u DISPLAY A=1 /usr/bin/tuxthing-desktop"
        ));
        assert!(runs("flatpak run app.hphan.tuxthing"));
        assert!(runs(
            "flatpak run --branch=stable --command=tuxthing-desktop app.hphan.tuxthing --hidden"
        ));
        assert!(!runs("flatpak run --command=sh app.hphan.tuxthing"));
        assert!(!runs("flatpak run org.example.Other tuxthing-desktop"));
        assert!(!runs("tuxthing"));
        assert!(!runs("sh -c tuxthing-desktop"));
        assert!(!runs("env"));
        assert!(!runs(""));
    }

    #[test]
    fn only_the_main_group_exec_of_an_entry_that_is_on_counts() {
        assert!(starts_app(
            "[Desktop Entry]\nType=Application\nExec=tuxthing-desktop\n"
        ));
        assert!(starts_app(
            "[Desktop Entry]\nExec = tuxthing-desktop --hidden\n"
        ));
        assert!(!starts_app(
            "[Desktop Entry]\nExec=tuxthing-desktop\nHidden=true\n"
        ));
        assert!(!starts_app(
            "[Desktop Entry]\nExec=tuxthing-desktop\nX-GNOME-Autostart-enabled=false\n"
        ));
        assert!(!starts_app(
            "[Desktop Entry]\nExec=foot\n[Desktop Action tux]\nExec=tuxthing-desktop\n"
        ));
        assert!(!starts_app(
            "[Desktop Entry]\nTryExec=tuxthing-desktop\nExec=other\n"
        ));
        let own = entry(Path::new("/usr/bin/tuxthing-desktop")).unwrap();
        assert!(starts_app(&own));
    }

    #[test]
    fn the_unit_and_each_entry_count_as_one_launcher() {
        let entries = [PathBuf::from("/nowhere/autostart/tuxthing.desktop")];
        assert_eq!(
            launchers(true, &entries),
            [UNIT, "/nowhere/autostart/tuxthing.desktop"]
        );
        assert_eq!(launchers(true, &[]), [UNIT]);
        assert!(launchers(false, &[]).is_empty());
    }

    #[test]
    fn plain_paths_stay_bare_and_others_are_quoted_for_exec() {
        assert_eq!(
            exec_argument("/usr/bin/tuxthing-desktop"),
            "/usr/bin/tuxthing-desktop"
        );
        assert_eq!(
            exec_argument("/home/me/My Apps/tux"),
            "\"/home/me/My Apps/tux\""
        );
        assert_eq!(exec_argument("/opt/100%/tux"), "/opt/100%%/tux");
        assert_eq!(exec_argument("/a\"b$c"), "\"/a\\\\\"b\\\\$c\"");
        assert_eq!(exec_argument("/a\\b"), "\"/a\\\\\\\\b\"");
    }

    #[test]
    fn the_entry_starts_the_app_hidden() {
        let entry = entry(Path::new("/usr/bin/tuxthing-desktop")).unwrap();
        assert!(entry.starts_with("[Desktop Entry]\n"));
        assert!(entry.contains("\nExec=/usr/bin/tuxthing-desktop --hidden\n"));
        assert!(!switched_off(&entry));
    }

    #[test]
    fn an_entry_switched_off_by_the_desktop_counts_as_off() {
        assert!(switched_off("[Desktop Entry]\nHidden=true\n"));
        assert!(switched_off(
            "[Desktop Entry]\nX-GNOME-Autostart-enabled=false\n"
        ));
        assert!(!switched_off("[Desktop Entry]\nHidden=false\n"));
    }

    #[test]
    fn the_unit_is_used_only_when_installed_and_the_session_runs_under_systemd() {
        assert_eq!(choose(Some(true), true), Method::Unit { enabled: true });
        assert_eq!(choose(Some(false), true), Method::Unit { enabled: false });
        assert_eq!(choose(Some(true), false), Method::Entry);
        assert_eq!(choose(None, true), Method::Entry);
        assert_eq!(choose(None, false), Method::Entry);
    }

    #[test]
    fn unit_states_map_to_installed_and_enabled() {
        assert_eq!(unit_enabled("enabled\n"), Some(true));
        assert_eq!(unit_enabled("enabled-runtime\n"), Some(true));
        assert_eq!(unit_enabled("disabled\n"), Some(false));
        assert_eq!(unit_enabled("masked\n"), Some(false));
        assert_eq!(unit_enabled("static\n"), Some(false));
        assert_eq!(unit_enabled("not-found\n"), None);
        assert_eq!(unit_enabled(""), None);
    }
}
