use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
};

#[cfg(windows)]
pub const DELETE: &str = "--delete-data";
const LOGIN: &str = "TuxThing Discord login (";
const CONFIG_FILES: [&str; 6] = [
    "config.toml",
    "config.toml.bak",
    "config.toml.tmp",
    "macros.toml",
    "macros.toml.bak",
    "macros.toml.tmp",
];
const STATE_FILES: [&str; 5] = [
    "state.lock",
    "enrolled-devices.json",
    "enrolled-devices.json.tmp",
    "pending-installs.json",
    "pending-installs.json.tmp",
];
const PYTHON_STATE_FILES: [&str; 3] = ["devices.json", "tuxthing.log", "tuxthing.log.1"];

fn files(env: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let absolute = |name| env(name).map(PathBuf::from).filter(|dir| dir.is_absolute());
    let config = absolute("TUXTHING_CONFIG_DIR")
        .into_iter()
        .chain(absolute("APPDATA").map(|dir| dir.join("tuxthing")))
        .flat_map(|dir| CONFIG_FILES.map(|name| dir.join(name)));
    let state = absolute("LOCALAPPDATA")
        .map(|dir| dir.join("tuxthing"))
        .into_iter()
        .flat_map(|dir| {
            let named = STATE_FILES.into_iter().chain(PYTHON_STATE_FILES);
            let mut files: Vec<_> = named.map(|name| dir.join(name)).collect();
            files.extend(install_locks(&dir));
            files
        });
    config.chain(state).collect()
}

fn is_install_lock(name: &str) -> bool {
    name.strip_prefix("install-")
        .and_then(|rest| rest.strip_suffix(".lock"))
        .is_some_and(|id| {
            id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
}

fn install_locks(state: &Path) -> Vec<PathBuf> {
    fs::read_dir(state)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_str().is_some_and(is_install_lock))
        .map(|entry| entry.path())
        .collect()
}

fn delete_files(files: &[PathBuf]) -> io::Result<()> {
    let mut result = Ok(());
    for file in files {
        match fs::remove_file(file) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => result = Err(error),
            _ => {}
        }
    }
    for dir in files.iter().filter_map(|file| file.parent()) {
        if dir.file_name() == Some("tuxthing".as_ref()) {
            remove_if_empty(dir);
        }
    }
    result
}

fn remove_if_empty(dir: &Path) {
    let _ = fs::remove_dir(dir);
}

fn is_login(target: &str) -> bool {
    target
        .strip_prefix(LOGIN)
        .and_then(|rest| rest.strip_suffix(')'))
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
}

#[cfg(windows)]
pub fn delete_all() -> io::Result<()> {
    let files = delete_files(&files(|name| std::env::var_os(name)));
    delete_logins().and(files)
}

#[cfg(windows)]
fn delete_logins() -> io::Result<()> {
    use widestring::{U16CStr, U16CString};
    use windows_sys::Win32::{
        Foundation::ERROR_NOT_FOUND,
        Security::Credentials::{
            CredDeleteW, CredEnumerateW, CredFree, CREDENTIALW, CRED_TYPE_GENERIC,
        },
    };
    let filter = U16CString::from_str_truncate(format!("{LOGIN}*"));
    let mut count = 0;
    let mut found: *mut *mut CREDENTIALW = std::ptr::null_mut();
    if unsafe { CredEnumerateW(filter.as_ptr(), 0, &mut count, &mut found) } == 0 {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(ERROR_NOT_FOUND as i32) {
            Ok(())
        } else {
            Err(error)
        };
    }
    let mut result = Ok(());
    for index in 0..count as usize {
        let (kind, target) = unsafe {
            let login = &**found.add(index);
            (login.Type, login.TargetName)
        };
        let ours = kind == CRED_TYPE_GENERIC
            && !target.is_null()
            && is_login(&unsafe { U16CStr::from_ptr_str(target) }.to_string_lossy());
        if ours && unsafe { CredDeleteW(target, CRED_TYPE_GENERIC, 0) } == 0 {
            result = Err(io::Error::last_os_error());
        }
    }
    unsafe { CredFree(found as *const _) };
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("tuxthing-saved-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn write(&self, path: &str) {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "x").unwrap();
        }

        fn files(&self) -> Vec<PathBuf> {
            files(|name| match name {
                "TUXTHING_CONFIG_DIR" => Some(self.0.join("custom").into()),
                "APPDATA" => Some(self.0.join("Roaming").into()),
                "LOCALAPPDATA" => Some(self.0.join("Local").into()),
                _ => None,
            })
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn everything_saved_goes_and_the_emptied_folders_with_it() {
        let scratch = Scratch::new("all");
        for file in [
            "Roaming/tuxthing/config.toml",
            "Roaming/tuxthing/config.toml.bak",
            "Roaming/tuxthing/macros.toml",
            "Roaming/tuxthing/macros.toml.bak",
            "Local/tuxthing/enrolled-devices.json",
            "Local/tuxthing/pending-installs.json",
            "Local/tuxthing/state.lock",
            "Local/tuxthing/install-0123456789abcdef0123456789abcdef.lock",
            "Local/tuxthing/install-ffffffffffffffffffffffffffffffff.lock",
            "Local/tuxthing/devices.json",
            "Local/tuxthing/tuxthing.log",
            "custom/config.toml",
        ] {
            scratch.write(file);
        }
        delete_files(&scratch.files()).unwrap();
        assert!(!scratch.0.join("Roaming/tuxthing").exists());
        assert!(!scratch.0.join("Local/tuxthing").exists());
        assert!(!scratch.0.join("custom/config.toml").exists());
        assert!(scratch.0.join("custom").exists());
        delete_files(&scratch.files()).unwrap();
    }

    #[test]
    fn files_that_are_not_tuxthings_stay() {
        let scratch = Scratch::new("others");
        for file in [
            "Roaming/tuxthing/config.toml",
            "Roaming/tuxthing/notes.txt",
            "Roaming/other/config.toml",
            "Local/tuxthing/venv/python.exe",
            "Local/tuxthing/install-notes.lock",
        ] {
            scratch.write(file);
        }
        delete_files(&scratch.files()).unwrap();
        assert!(!scratch.0.join("Roaming/tuxthing/config.toml").exists());
        assert!(scratch.0.join("Roaming/tuxthing/notes.txt").exists());
        assert!(scratch.0.join("Roaming/other/config.toml").exists());
        assert!(scratch.0.join("Local/tuxthing/venv/python.exe").exists());
        assert!(scratch.0.join("Local/tuxthing/install-notes.lock").exists());
    }

    #[test]
    fn only_install_locks_with_an_id_match() {
        let id = "0123456789abcdef0123456789abcdef";
        assert!(is_install_lock(&format!("install-{id}.lock")));
        for other in [
            format!("install-{}.lock", &id[1..]),
            format!("install-{id}0.lock"),
            format!("install-{}.lock", id.to_uppercase()),
            format!("install-{}.lock", id.replace('a', "g")),
            format!("install-{id}.lock.bak"),
            format!("my-install-{id}.lock"),
            "install-.lock".into(),
            "install.lock".into(),
        ] {
            assert!(!is_install_lock(&other), "{other}");
        }
    }

    #[test]
    fn missing_or_relative_folders_name_no_files() {
        assert!(files(|_| None).is_empty());
        assert!(files(|_| Some("tuxthing".into())).is_empty());
    }

    #[test]
    fn a_file_that_cannot_be_deleted_is_reported_and_the_rest_still_goes() {
        let scratch = Scratch::new("stuck");
        scratch.write("Roaming/tuxthing/config.toml/inside");
        scratch.write("Local/tuxthing/enrolled-devices.json");
        assert!(delete_files(&scratch.files()).is_err());
        assert!(!scratch
            .0
            .join("Local/tuxthing/enrolled-devices.json")
            .exists());
    }

    #[test]
    fn only_tuxthings_discord_logins_match() {
        assert!(is_login("TuxThing Discord login (123456)"));
        for other in [
            "TuxThing Discord login ()",
            "TuxThing Discord login (12a)",
            "TuxThing Discord login (12) copy",
            "TuxThing Discord login",
            "git:https://example.com",
        ] {
            assert!(!is_login(other), "{other}");
        }
    }
}
