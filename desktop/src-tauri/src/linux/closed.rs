use std::{
    env,
    ffi::OsString,
    fs::{DirBuilder, OpenOptions},
    io,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

const FILE: &str = "desktop-setup-closed";

fn file(env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let absolute = |name| env(name).map(PathBuf::from).filter(|dir| dir.is_absolute());
    let state = absolute("XDG_STATE_HOME")
        .or_else(|| absolute("HOME").map(|home| home.join(".local").join("state")))?;
    Some(state.join("tuxthing").join(FILE))
}

fn is_there(file: &Path) -> bool {
    file.symlink_metadata().is_ok()
}

fn create(file: &Path) -> io::Result<()> {
    if let Some(dir) = file.parent() {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    let created = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(file);
    match created {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => Err(error),
        _ => Ok(()),
    }
}

pub fn setup_dismissed() -> bool {
    file(|name| env::var_os(name)).is_some_and(|file| is_there(&file))
}

pub fn dismiss_setup() {
    let Some(file) = file(|name| env::var_os(name)) else {
        return;
    };
    if let Err(error) = create(&file) {
        eprintln!(
            "Could not remember in {} that the setup was closed: {error}",
            file.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir =
                env::temp_dir().join(format!("tuxthing-closed-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn the_file_sits_in_the_state_directory_of_the_service() {
        let with = |vars: &'static [(&str, &str)]| {
            file(move |name| {
                let found = vars.iter().find(|(known, _)| *known == name);
                found.map(|(_, value)| value.into())
            })
        };
        let at = |path: &str| Some(PathBuf::from(path));
        assert_eq!(
            with(&[("XDG_STATE_HOME", "/s"), ("HOME", "/home/u")]),
            at("/s/tuxthing/desktop-setup-closed")
        );
        for state in ["", "relative"] {
            let vars = move |name: &str| match name {
                "XDG_STATE_HOME" => Some(state.into()),
                "HOME" => Some("/home/u".into()),
                _ => None,
            };
            assert_eq!(
                file(vars),
                at("/home/u/.local/state/tuxthing/desktop-setup-closed")
            );
        }
        assert_eq!(with(&[]), None);
    }

    #[test]
    fn closing_is_remembered_privately_and_leaves_other_files_alone() {
        let scratch = Scratch::new("private");
        let file = scratch.0.join("state").join("tuxthing").join(FILE);
        assert!(!is_there(&file));
        create(&file).unwrap();
        assert!(is_there(&file));
        assert_eq!(mode(&file), 0o600);
        assert_eq!(mode(file.parent().unwrap()), 0o700);
        let other = file.with_file_name("enrolled-devices.json");
        fs::write(&other, "{}").unwrap();
        create(&file).unwrap();
        assert_eq!(fs::read_to_string(&other).unwrap(), "{}");
        assert_eq!(fs::read_dir(file.parent().unwrap()).unwrap().count(), 2);
    }

    #[test]
    fn a_file_with_any_content_counts_and_is_not_rewritten() {
        let scratch = Scratch::new("content");
        let file = scratch.0.join(FILE);
        fs::write(&file, [0xff, 0x00]).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
        assert!(is_there(&file));
        create(&file).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(fs::read(&file).unwrap(), [0xff, 0x00]);
    }

    #[test]
    fn a_place_that_cannot_be_written_is_an_error_and_not_remembered() {
        let scratch = Scratch::new("blocked");
        let blocked = scratch.0.join("tuxthing");
        fs::write(&blocked, "a file where the directory should be").unwrap();
        let file = blocked.join(FILE);
        assert!(create(&file).is_err());
        assert!(!is_there(&file));
    }
}
