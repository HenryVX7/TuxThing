use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, TryLockError},
    io::ErrorKind,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tuxthing::config;

use super::key::{Secret, fingerprint};

const ENROLLED_FILE: &str = "enrolled-devices.json";
const PENDING_FILE: &str = "pending-installs.json";
const STATE_LOCK: &str = "state.lock";
const VERSION: u32 = 1;
const ENROLLED_VERSION: u32 = 2;
const ENROLLED_MAX: usize = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mount {
    Ro,
    Rw,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Installing,
    Committing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    pub transport: Option<u64>,
    pub mount: Mount,
    pub phase: Phase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Credential {
    Key(Secret),
    Pending,
    Legacy,
}

impl Credential {
    pub fn needs_install(&self) -> bool {
        !matches!(self, Credential::Key(_))
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Enrolled {
    version: u32,
    #[serde(default)]
    serials: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    keys: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    legacy: Vec<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct Journal {
    version: u32,
    devices: BTreeMap<String, Pending>,
}

#[derive(Clone, Debug)]
pub struct Store {
    dir: PathBuf,
}

#[derive(Debug)]
struct Locked(File);

impl Drop for Locked {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[derive(Debug)]
pub struct InstallLock {
    serial: String,
    _file: Locked,
}

impl InstallLock {
    pub fn serial(&self) -> &str {
        &self.serial
    }
}

#[cfg(unix)]
fn create_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

#[cfg(not(unix))]
fn create_dir(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)
}

fn open_lock(path: &Path) -> std::io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

fn read<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("cannot parse {}", path.display())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(error).with_context(|| format!("cannot read {}", path.display())),
    }
}

fn write<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let text = serde_json::to_string_pretty(value)? + "\n";
    config::write_private(path, &text)
}

impl Store {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn default_location() -> Self {
        super::refuse_in_tests("state directory");
        Self::new(config::state_dir())
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn enrolled_path(&self) -> PathBuf {
        self.dir.join(ENROLLED_FILE)
    }

    fn pending_path(&self) -> PathBuf {
        self.dir.join(PENDING_FILE)
    }

    fn lock_file(&self, name: &str) -> Result<(File, PathBuf)> {
        create_dir(&self.dir).with_context(|| format!("cannot create {}", self.dir.display()))?;
        let path = self.dir.join(name);
        let file = open_lock(&path).with_context(|| format!("cannot open {}", path.display()))?;
        Ok((file, path))
    }

    pub fn try_lock_install(&self, serial: &str) -> Result<Option<InstallLock>> {
        let name = format!("install-{}.lock", fingerprint(serial.as_bytes()));
        let (file, path) = self.lock_file(&name)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(InstallLock {
                serial: serial.to_owned(),
                _file: Locked(file),
            })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => {
                Err(error).with_context(|| format!("cannot lock {}", path.display()))
            }
        }
    }

    fn changing(&self) -> Result<Locked> {
        let (file, path) = self.lock_file(STATE_LOCK)?;
        file.lock()
            .with_context(|| format!("cannot lock {}", path.display()))?;
        Ok(Locked(file))
    }

    pub fn devices(&self) -> Result<BTreeMap<String, Credential>> {
        let file: Enrolled = read(&self.enrolled_path())?;
        let migrated = file.version < ENROLLED_VERSION;
        Ok(file
            .serials
            .into_iter()
            .filter(|serial| super::adb::valid_serial(serial))
            .map(|serial| {
                let credential = match file.keys.get(&serial).and_then(|k| Secret::from_hex(k)) {
                    Some(secret) => Credential::Key(secret),
                    None if migrated || file.legacy.contains(&serial) => Credential::Legacy,
                    None => Credential::Pending,
                };
                (serial, credential)
            })
            .collect())
    }

    pub fn enrolled(&self) -> Result<BTreeSet<String>> {
        Ok(self.devices()?.into_keys().collect())
    }

    fn save_devices(&self, devices: &BTreeMap<String, Credential>) -> Result<()> {
        let mut file = Enrolled {
            version: ENROLLED_VERSION,
            serials: devices.keys().cloned().collect(),
            ..Enrolled::default()
        };
        for (serial, credential) in devices {
            match credential {
                Credential::Key(secret) => {
                    file.keys.insert(serial.clone(), secret.hex());
                }
                Credential::Legacy => file.legacy.push(serial.clone()),
                Credential::Pending => {}
            }
        }
        write(&self.enrolled_path(), &file)
    }

    fn admit(devices: &BTreeMap<String, Credential>, serial: &str) -> Result<()> {
        anyhow::ensure!(
            super::adb::valid_serial(serial),
            "invalid serial {serial:?}"
        );
        anyhow::ensure!(
            devices.contains_key(serial) || devices.len() < ENROLLED_MAX,
            "{ENROLLED_MAX} Car Things are already enrolled; forget one first"
        );
        Ok(())
    }

    pub fn enroll(&self, serial: &str) -> Result<bool> {
        let _changing = self.changing()?;
        let mut devices = self.devices()?;
        Self::admit(&devices, serial)?;
        if devices.contains_key(serial) {
            return Ok(false);
        }
        devices.insert(serial.to_owned(), Credential::Pending);
        self.save_devices(&devices)?;
        Ok(true)
    }

    pub fn enroll_with_key(&self, serial: &str, secret: &Secret) -> Result<()> {
        let _changing = self.changing()?;
        let mut devices = self.devices()?;
        Self::admit(&devices, serial)?;
        devices.insert(serial.to_owned(), Credential::Key(secret.clone()));
        self.save_devices(&devices)
    }

    pub fn renew_key(&self, serial: &str, secret: &Secret) -> Result<bool> {
        let _changing = self.changing()?;
        let mut devices = self.devices()?;
        let Some(credential) = devices.get_mut(serial) else {
            return Ok(false);
        };
        *credential = Credential::Key(secret.clone());
        self.save_devices(&devices)?;
        Ok(true)
    }

    pub fn forget(&self, serial: &str) -> Result<bool> {
        let _changing = self.changing()?;
        let mut devices = self.devices()?;
        if devices.remove(serial).is_none() {
            return Ok(false);
        }
        self.save_devices(&devices)?;
        Ok(true)
    }

    pub fn pending_all(&self) -> Result<BTreeMap<String, Pending>> {
        let journal: Journal = read(&self.pending_path())?;
        Ok(journal.devices)
    }

    pub fn pending(&self, serial: &str) -> Result<Option<Pending>> {
        Ok(self.pending_all()?.remove(serial))
    }

    pub fn set_pending(&self, serial: &str, pending: Pending) -> Result<()> {
        let _changing = self.changing()?;
        let mut journal: Journal = read(&self.pending_path()).unwrap_or_default();
        journal.version = VERSION;
        journal.devices.insert(serial.to_owned(), pending);
        write(&self.pending_path(), &journal)
    }

    pub fn clear_pending(&self, serial: &str) -> Result<()> {
        let _changing = self.changing()?;
        let mut journal: Journal = read(&self.pending_path()).unwrap_or_default();
        if journal.devices.remove(serial).is_none() {
            return Ok(());
        }
        journal.version = VERSION;
        write(&self.pending_path(), &journal)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::time::SystemTime;

    pub struct Scratch(pub PathBuf);

    impl Scratch {
        pub fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "tuxthing-device-{name}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    #[should_panic(expected = "a test reached the real state directory")]
    fn tests_never_touch_the_real_enrolled_devices() {
        Store::default_location();
    }

    #[test]
    #[should_panic(expected = "a test reached the real adb")]
    fn tests_never_run_the_real_adb() {
        super::super::Adb::platform();
    }

    #[test]
    fn enrollment_is_explicit_and_revocable() {
        let scratch = Scratch::new("store");
        let store = Store::new(scratch.0.join("state"));
        assert!(store.enrolled().unwrap().is_empty());
        assert!(store.enroll("SB1").unwrap());
        assert!(!store.enroll("SB1").unwrap());
        assert!(store.enroll("SB2").unwrap());
        assert!(store.enroll("bad serial").is_err());
        assert_eq!(
            store.enrolled().unwrap().into_iter().collect::<Vec<_>>(),
            ["SB1", "SB2"]
        );
        assert!(store.forget("SB1").unwrap());
        assert!(!store.forget("SB1").unwrap());
        assert_eq!(
            store.enrolled().unwrap().into_iter().collect::<Vec<_>>(),
            ["SB2"]
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(scratch.0.join("state").join(ENROLLED_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn keys_are_stored_privately_per_serial_and_forget_deletes_them() {
        let scratch = Scratch::new("keys");
        let store = Store::new(&scratch.0);
        let one = Secret::generate().unwrap();
        let two = Secret::generate().unwrap();
        assert!(store.enroll("SB1").unwrap());
        assert_eq!(store.devices().unwrap()["SB1"], Credential::Pending);
        store.enroll_with_key("SB1", &one).unwrap();
        store.enroll_with_key("SB2", &two).unwrap();
        assert!(!store.enroll("SB1").unwrap());
        let devices = store.devices().unwrap();
        assert_eq!(devices["SB1"], Credential::Key(one.clone()));
        assert_eq!(devices["SB2"], Credential::Key(two.clone()));
        let path = scratch.0.join(ENROLLED_FILE);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains(&one.hex()) && text.contains(&two.hex()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert!(store.forget("SB1").unwrap());
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains(&one.hex()) && !text.contains("SB1"));
        assert!(text.contains(&two.hex()));
        assert!(store.enroll("SB1").unwrap());
        assert_eq!(store.devices().unwrap()["SB1"], Credential::Pending);
    }

    #[test]
    fn devices_enrolled_before_keys_stay_legacy_until_reinstalled() {
        let scratch = Scratch::new("legacy");
        let path = scratch.0.join(ENROLLED_FILE);
        fs::write(&path, r#"{"version": 1, "serials": ["SB1", "SB2"]}"#).unwrap();
        let store = Store::new(&scratch.0);
        let devices = store.devices().unwrap();
        assert_eq!(devices["SB1"], Credential::Legacy);
        assert!(devices["SB1"].needs_install());
        assert!(store.enroll("SB3").unwrap());
        let secret = Secret::generate().unwrap();
        store.enroll_with_key("SB2", &secret).unwrap();
        let devices = store.devices().unwrap();
        assert_eq!(devices["SB1"], Credential::Legacy);
        assert_eq!(devices["SB2"], Credential::Key(secret));
        assert_eq!(devices["SB3"], Credential::Pending);
        assert!(!devices["SB2"].needs_install());
        #[derive(Deserialize)]
        struct OlderBinary {
            #[serde(rename = "version")]
            _version: u32,
            serials: Vec<String>,
        }
        let older: OlderBinary = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(older.serials, ["SB1", "SB2", "SB3"]);
        fs::write(
            &path,
            r#"{"version": 2, "serials": ["SB1"], "keys": {"SB1": "short"}}"#,
        )
        .unwrap();
        assert_eq!(store.devices().unwrap()["SB1"], Credential::Pending);
    }

    #[test]
    fn concurrent_changes_from_several_stores_are_all_kept() {
        let scratch = Scratch::new("concurrent");
        let pending = Pending {
            transport: Some(1),
            mount: Mount::Ro,
            phase: Phase::Installing,
            slot: None,
        };
        std::thread::scope(|scope| {
            for worker in 0..8 {
                let store = Store::new(&scratch.0);
                let pending = pending.clone();
                scope.spawn(move || {
                    for n in 0..5 {
                        let serial = format!("SB{worker}{n}");
                        assert!(store.enroll(&serial).unwrap());
                        store.set_pending(&serial, pending.clone()).unwrap();
                    }
                });
            }
        });
        let store = Store::new(&scratch.0);
        assert_eq!(store.enrolled().unwrap().len(), 40);
        assert_eq!(store.pending_all().unwrap().len(), 40);
    }

    #[test]
    fn an_install_lock_covers_one_serial_until_it_is_dropped() {
        let scratch = Scratch::new("lock");
        let one = Store::new(scratch.0.join("state"));
        let two = one.clone();
        let held = one.try_lock_install("SB/1").unwrap().unwrap();
        assert_eq!(held.serial(), "SB/1");
        assert!(two.try_lock_install("SB/1").unwrap().is_none());
        assert!(two.try_lock_install("SB2").unwrap().is_some());
        drop(held);
        assert!(two.try_lock_install("SB/1").unwrap().is_some());
    }

    #[test]
    fn python_remembered_devices_are_not_enrolled() {
        let scratch = Scratch::new("python");
        fs::write(
            scratch.0.join("devices.json"),
            r#"{"version": 1, "serials": ["SB1"]}"#,
        )
        .unwrap();
        assert!(Store::new(&scratch.0).enrolled().unwrap().is_empty());
    }

    #[test]
    fn unreadable_files_are_errors_not_empty_grants() {
        let scratch = Scratch::new("corrupt");
        fs::write(scratch.0.join(ENROLLED_FILE), "{").unwrap();
        let store = Store::new(&scratch.0);
        assert!(store.enrolled().is_err());
        assert!(store.enroll("SB1").is_err());
    }

    #[test]
    fn pending_installs_are_journaled_per_serial() {
        let scratch = Scratch::new("journal");
        let store = Store::new(&scratch.0);
        let pending = Pending {
            transport: Some(3),
            mount: Mount::Ro,
            phase: Phase::Installing,
            slot: Some("_a".into()),
        };
        assert_eq!(store.pending("SB1").unwrap(), None);
        store.set_pending("SB1", pending.clone()).unwrap();
        store
            .set_pending(
                "SB2",
                Pending {
                    phase: Phase::Committing,
                    ..pending.clone()
                },
            )
            .unwrap();
        assert_eq!(store.pending("SB1").unwrap(), Some(pending));
        store.clear_pending("SB1").unwrap();
        assert_eq!(store.pending("SB1").unwrap(), None);
        assert_eq!(
            store.pending("SB2").unwrap().unwrap().phase,
            Phase::Committing
        );
        fs::write(
            scratch.0.join(PENDING_FILE),
            r#"{"version": 1, "devices": {"SB3": {"transport": 2, "mount": "ro", "phase": "installing"}}}"#,
        )
        .unwrap();
        assert_eq!(store.pending("SB3").unwrap().unwrap().slot, None);
    }
}
