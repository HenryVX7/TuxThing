use super::{Token, log};
use std::{
    sync::{Arc, Mutex, MutexGuard, TryLockError},
    time::{Duration, Instant},
};

pub const LABEL: &str = "TuxThing Discord login";
const KEYRING_LIMIT: Duration = Duration::from_secs(60);
const IO_POLL: Duration = Duration::from_millis(20);
const WORKER_GRACE: Duration = Duration::from_secs(1);
const WRITE_RETRIES: [Duration; 3] = [
    Duration::from_secs(60),
    Duration::from_secs(5 * 60),
    Duration::from_secs(30 * 60),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreError(pub String);

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum Found {
    Missing,
    Locked,
    Login(Vec<u8>),
}

impl From<Option<Vec<u8>>> for Found {
    fn from(blob: Option<Vec<u8>>) -> Self {
        blob.map_or(Self::Missing, Self::Login)
    }
}

pub trait Keyring: Send + Sync + 'static {
    fn available(&self) -> bool;
    fn read(&self) -> Result<Option<Vec<u8>>, StoreError>;
    fn write(&self, blob: &[u8]) -> Result<(), StoreError>;
    fn delete(&self, deadline: Instant) -> Result<(), StoreError>;
    fn read_without_prompt(&self, _deadline: Instant) -> Result<Found, StoreError> {
        self.read().map(Found::from)
    }
}

enum Login {
    Unread { asked: bool },
    Held(Token),
    Gone,
}

struct Memory {
    login: Login,
    epoch: u64,
    change: u64,
    write_failed: bool,
    read_failed: bool,
}

struct Inner {
    keyring: Option<Box<dyn Keyring>>,
    memory: Mutex<Memory>,
    io: Mutex<()>,
    retries: Vec<Duration>,
}

#[derive(Clone)]
pub struct Store(Arc<Inner>);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn timed_out() -> StoreError {
    StoreError("timeout".into())
}

fn within_limit() -> Instant {
    Instant::now() + KEYRING_LIMIT
}

fn lock_until<T>(mutex: &Mutex<T>, deadline: Instant) -> Option<MutexGuard<'_, T>> {
    loop {
        match mutex.try_lock() {
            Ok(guard) => return Some(guard),
            Err(TryLockError::Poisoned(e)) => return Some(e.into_inner()),
            Err(TryLockError::WouldBlock) if Instant::now() >= deadline => return None,
            Err(TryLockError::WouldBlock) => std::thread::sleep(IO_POLL),
        }
    }
}

fn erase(keyring: &dyn Keyring, deadline: Instant) -> Result<(), StoreError> {
    let deleted = keyring.delete(deadline);
    let left = match keyring.read_without_prompt(deadline) {
        Ok(Found::Missing) => return Ok(()),
        Ok(Found::Locked) => StoreError("the keyring is locked".into()),
        Ok(Found::Login(_)) => StoreError("the login is still stored".into()),
        Err(e) => e,
    };
    Err(deleted.err().unwrap_or(left))
}

impl Store {
    pub fn memory() -> Self {
        Self::with_keyring(None)
    }

    pub fn with_keyring(keyring: Option<Box<dyn Keyring>>) -> Self {
        Self::with_retries(keyring, WRITE_RETRIES.to_vec())
    }

    fn with_retries(keyring: Option<Box<dyn Keyring>>, retries: Vec<Duration>) -> Self {
        Self(Arc::new(Inner {
            keyring,
            memory: Mutex::new(Memory {
                login: Login::Unread { asked: false },
                epoch: 0,
                change: 0,
                write_failed: false,
                read_failed: false,
            }),
            io: Mutex::default(),
            retries,
        }))
    }

    pub fn platform(client_id: &str) -> Self {
        #[cfg(unix)]
        let keyring: Option<Box<dyn Keyring>> = Some(Box::new(SecretTool::new(client_id)));
        #[cfg(windows)]
        let keyring: Option<Box<dyn Keyring>> = Some(Box::new(CredentialManager::new(client_id)));
        #[cfg(not(any(unix, windows)))]
        let keyring: Option<Box<dyn Keyring>> = {
            let _ = client_id;
            None
        };
        Self::with_keyring(keyring)
    }

    fn available(&self) -> bool {
        self.0.keyring.as_ref().is_some_and(|k| k.available())
    }

    pub fn keyring(&self) -> bool {
        self.available() && !lock(&self.0.memory).write_failed
    }

    pub fn unsaved(&self) -> bool {
        let memory = lock(&self.0.memory);
        memory.write_failed && matches!(memory.login, Login::Held(_))
    }

    async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Store, &dyn Keyring) -> T + Send + 'static,
        fallback: T,
    ) -> T {
        if !self.available() {
            return fallback;
        }
        let store = self.clone();
        tokio::task::spawn_blocking(move || {
            let _io = lock(&store.0.io);
            match store.0.keyring.as_deref() {
                Some(keyring) => work(&store, keyring),
                None => fallback,
            }
        })
        .await
        .expect("keyring worker panicked")
    }

    pub fn login(&self) -> (u64, Option<Token>) {
        let memory = lock(&self.0.memory);
        let token = match &memory.login {
            Login::Held(token) => Some(token.clone()),
            _ => None,
        };
        (memory.epoch, token)
    }

    pub fn logged_in(&self) -> bool {
        matches!(lock(&self.0.memory).login, Login::Held(_))
    }

    pub async fn get(&self) -> Option<Token> {
        if matches!(lock(&self.0.memory).login, Login::Unread { .. }) {
            self.blocking(|store, keyring| store.load(keyring), ())
                .await;
        }
        self.login().1
    }

    fn load(&self, keyring: &dyn Keyring) {
        let (change, may_prompt) = {
            let mut memory = lock(&self.0.memory);
            let change = memory.change;
            let Login::Unread { asked } = &mut memory.login else {
                return;
            };
            (change, !std::mem::replace(asked, true))
        };
        let found = if may_prompt {
            keyring.read().map(Found::from)
        } else {
            keyring.read_without_prompt(within_limit())
        };
        let mut memory = lock(&self.0.memory);
        if memory.change != change {
            return;
        }
        match found {
            Ok(Found::Login(blob)) => {
                memory.login = match Token::parse(&blob) {
                    Some(token) => Login::Held(token),
                    None => {
                        log("stored login unreadable");
                        Login::Gone
                    }
                }
            }
            Ok(Found::Missing | Found::Locked) => {}
            Err(e) => {
                if !std::mem::replace(&mut memory.read_failed, true) {
                    log(format_args!(
                        "keyring read failed ({e}); trying again later"
                    ));
                }
            }
        }
    }

    pub async fn set(&self, token: &Token) {
        let (epoch, _) = self.login();
        self.log_in(epoch, token).await;
    }

    pub async fn log_in(&self, epoch: u64, token: &Token) -> bool {
        self.keep(epoch, token, true).await
    }

    pub async fn renew(&self, epoch: u64, token: &Token) -> bool {
        self.keep(epoch, token, false).await
    }

    async fn keep(&self, epoch: u64, token: &Token, new_login: bool) -> bool {
        let change = {
            let mut memory = lock(&self.0.memory);
            if memory.epoch != epoch {
                return false;
            }
            memory.login = Login::Held(token.clone());
            memory.epoch += u64::from(new_login);
            memory.change += 1;
            memory.change
        };
        let blob = token.to_json();
        let first = blob.clone();
        self.blocking(
            move |store, keyring| store.save(keyring, change, &first),
            (),
        )
        .await;
        if self.still_unsaved(change) {
            tokio::spawn(self.clone().save_later(change, blob));
        }
        true
    }

    fn still_unsaved(&self, change: u64) -> bool {
        let memory = lock(&self.0.memory);
        memory.write_failed && memory.change == change
    }

    fn save(&self, keyring: &dyn Keyring, change: u64, blob: &[u8]) {
        if lock(&self.0.memory).change != change {
            return;
        }
        let written = keyring.write(blob);
        lock(&self.0.memory).write_failed = written.is_err();
        if let Err(e) = written {
            log(format_args!(
                "keyring write failed ({e}); keeping the login in memory and trying again later"
            ));
            let _ = keyring.delete(within_limit());
        }
    }

    async fn save_later(self, change: u64, blob: Vec<u8>) {
        for delay in self.0.retries.clone() {
            tokio::time::sleep(delay).await;
            if !self.still_unsaved(change) {
                return;
            }
            let blob = blob.clone();
            self.blocking(
                move |store, keyring| store.save_again(keyring, change, &blob),
                (),
            )
            .await;
        }
    }

    fn save_again(&self, keyring: &dyn Keyring, change: u64, blob: &[u8]) {
        let locked = matches!(
            keyring.read_without_prompt(within_limit()),
            Ok(Found::Locked)
        );
        if locked || !self.still_unsaved(change) {
            return;
        }
        match keyring.write(blob) {
            Ok(()) => {
                lock(&self.0.memory).write_failed = false;
                log("login saved in the keyring");
            }
            Err(e) => log(format_args!("keyring write failed again ({e})")),
        }
    }

    pub async fn reject(&self, epoch: u64) -> Result<(), StoreError> {
        self.clear(Some(epoch), within_limit()).await
    }

    pub async fn delete(&self) -> Result<(), StoreError> {
        self.delete_by(within_limit()).await
    }

    pub async fn delete_by(&self, deadline: Instant) -> Result<(), StoreError> {
        self.clear(None, deadline).await
    }

    async fn clear(&self, only: Option<u64>, deadline: Instant) -> Result<(), StoreError> {
        let change = {
            let mut memory = lock(&self.0.memory);
            if only.is_some_and(|epoch| epoch != memory.epoch) {
                return Ok(());
            }
            memory.login = Login::Gone;
            memory.write_failed = false;
            memory.epoch += u64::from(only.is_none());
            memory.change += 1;
            memory.change
        };
        if !self.available() {
            return Ok(());
        }
        let store = self.clone();
        let erased = tokio::task::spawn_blocking(move || {
            let _io = lock_until(&store.0.io, deadline).ok_or_else(timed_out)?;
            if lock(&store.0.memory).change != change {
                return Ok(());
            }
            match store.0.keyring.as_deref() {
                Some(keyring) => erase(keyring, deadline),
                None => Ok(()),
            }
        });
        match tokio::time::timeout_at((deadline + WORKER_GRACE).into(), erased).await {
            Ok(result) => result.expect("keyring worker panicked"),
            Err(_) => Err(timed_out()),
        }
    }
}

#[cfg(unix)]
pub struct SecretTool {
    tool: std::ffi::OsString,
    attributes: Vec<String>,
    timeout: std::time::Duration,
}

#[cfg(unix)]
impl SecretTool {
    pub fn new(client_id: &str) -> Self {
        Self::with_tool("secret-tool", client_id)
    }

    pub fn with_tool(tool: impl Into<std::ffi::OsString>, client_id: &str) -> Self {
        Self {
            tool: tool.into(),
            attributes: [
                "service",
                "tuxthing",
                "kind",
                "discord-token",
                "client",
                client_id,
            ]
            .map(str::to_owned)
            .to_vec(),
            timeout: std::time::Duration::from_secs(30),
        }
    }

    fn resolve(&self) -> Option<std::path::PathBuf> {
        let tool = std::path::Path::new(&self.tool);
        if tool.components().count() > 1 {
            return tool.is_file().then(|| tool.to_path_buf());
        }
        let path = std::env::var_os("PATH")?;
        std::env::split_paths(&path)
            .map(|dir| dir.join(tool))
            .find(|candidate| {
                use std::os::unix::fs::PermissionsExt;
                candidate
                    .metadata()
                    .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            })
    }

    fn run(
        &self,
        args: &[&str],
        stdin: Option<&[u8]>,
        deadline: Instant,
    ) -> Result<(i32, Vec<u8>), StoreError> {
        use std::io::{Read, Write};
        use std::process::{Command, Stdio};
        let limit = self
            .timeout
            .min(deadline.saturating_duration_since(Instant::now()));
        if limit.is_zero() {
            return Err(timed_out());
        }
        let program = self
            .resolve()
            .ok_or_else(|| StoreError("secret-tool missing".into()))?;
        let mut command = Command::new(program);
        #[cfg(target_os = "linux")]
        if matches!(args.first(), Some(&("lookup" | "search"))) {
            end_with_service(&mut command);
        }
        let mut child = command
            .args(args)
            .args(&self.attributes)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| StoreError(format!("{:?}", e.kind())))?;
        if let (Some(data), Some(mut pipe)) = (stdin, child.stdin.take()) {
            let _ = pipe.write_all(data);
        }
        let mut stdout = child.stdout.take();
        let reader = std::thread::spawn(move || {
            let mut out = Vec::new();
            if let Some(pipe) = stdout.as_mut() {
                let _ = pipe.take(1024 * 1024).read_to_end(&mut out);
            }
            out
        });
        let status = match wait(&mut child, limit) {
            Some(status) => status,
            None => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(timed_out());
            }
        };
        let out = reader.join().unwrap_or_default();
        Ok((status.code().unwrap_or(-1), out))
    }
}

#[cfg(target_os = "linux")]
fn end_with_service(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    unsafe {
        command.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[cfg(target_os = "linux")]
fn wait(
    child: &mut std::process::Child,
    limit: std::time::Duration,
) -> Option<std::process::ExitStatus> {
    use wait_timeout::ChildExt;
    child.wait_timeout(limit).ok().flatten()
}

#[cfg(all(unix, not(target_os = "linux")))]
fn wait(
    child: &mut std::process::Child,
    limit: std::time::Duration,
) -> Option<std::process::ExitStatus> {
    let deadline = std::time::Instant::now() + limit;
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Some(status);
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[cfg(unix)]
impl Keyring for SecretTool {
    fn available(&self) -> bool {
        self.resolve().is_some()
    }

    fn read(&self) -> Result<Option<Vec<u8>>, StoreError> {
        let (code, out) = self.run(&["lookup"], None, within_limit())?;
        if code != 0 || out.iter().all(u8::is_ascii_whitespace) {
            return Ok(None);
        }
        Ok(Some(out))
    }

    fn write(&self, blob: &[u8]) -> Result<(), StoreError> {
        let label = format!("--label={LABEL}");
        match self.run(&["store", &label], Some(blob), within_limit())? {
            (0, _) => Ok(()),
            (code, _) => Err(StoreError(format!("exit status {code}"))),
        }
    }

    fn delete(&self, deadline: Instant) -> Result<(), StoreError> {
        match self.run(&["clear"], None, deadline)? {
            (0, _) => Ok(()),
            (code, _) => Err(StoreError(format!("exit status {code}"))),
        }
    }

    fn read_without_prompt(&self, deadline: Instant) -> Result<Found, StoreError> {
        let (code, out) = self.run(&["search"], None, deadline)?;
        if code != 0 {
            return Err(StoreError(format!("exit status {code}")));
        }
        if out.iter().all(u8::is_ascii_whitespace) {
            return Ok(Found::Missing);
        }
        Ok(out
            .split(|byte| *byte == b'\n')
            .find_map(|line| line.strip_prefix(b"secret = "))
            .filter(|secret| !secret.iter().all(u8::is_ascii_whitespace))
            .map_or(Found::Locked, |secret| Found::Login(secret.to_vec())))
    }
}

#[cfg(windows)]
pub struct CredentialManager {
    target: widestring::U16CString,
}

#[cfg(windows)]
const CRED_MAX_CREDENTIAL_BLOB_SIZE: usize = 5 * 512;

#[cfg(windows)]
impl CredentialManager {
    pub fn new(client_id: &str) -> Self {
        Self {
            target: widestring::U16CString::from_str_truncate(format!("{LABEL} ({client_id})")),
        }
    }

    fn last_error() -> u32 {
        unsafe { windows_sys::Win32::Foundation::GetLastError() }
    }
}

#[cfg(windows)]
impl Keyring for CredentialManager {
    fn available(&self) -> bool {
        true
    }

    fn read(&self) -> Result<Option<Vec<u8>>, StoreError> {
        use windows_sys::Win32::{
            Foundation::ERROR_NOT_FOUND,
            Security::Credentials::{CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW},
        };
        let mut found: *mut CREDENTIALW = std::ptr::null_mut();
        let ok = unsafe { CredReadW(self.target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut found) };
        if ok == 0 {
            return match Self::last_error() {
                ERROR_NOT_FOUND => Ok(None),
                code => Err(StoreError(format!("error {code}"))),
            };
        }
        let blob = unsafe {
            let cred = &*found;
            let data = if cred.CredentialBlob.is_null() {
                Vec::new()
            } else {
                std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize)
                    .to_vec()
            };
            CredFree(found as *const _);
            data
        };
        Ok(Some(blob))
    }

    fn write(&self, blob: &[u8]) -> Result<(), StoreError> {
        use windows_sys::Win32::Security::Credentials::{
            CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredWriteW,
        };
        if blob.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE {
            return Err(StoreError("too large".into()));
        }
        let mut data = blob.to_vec();
        let mut cred: CREDENTIALW = unsafe { std::mem::zeroed() };
        cred.Type = CRED_TYPE_GENERIC;
        cred.TargetName = self.target.as_ptr() as *mut u16;
        cred.CredentialBlobSize = data.len() as u32;
        cred.CredentialBlob = data.as_mut_ptr();
        cred.Persist = CRED_PERSIST_LOCAL_MACHINE;
        if unsafe { CredWriteW(&cred, 0) } == 0 {
            return Err(StoreError(format!("error {}", Self::last_error())));
        }
        Ok(())
    }

    fn delete(&self, _: Instant) -> Result<(), StoreError> {
        use windows_sys::Win32::{
            Foundation::ERROR_NOT_FOUND,
            Security::Credentials::{CRED_TYPE_GENERIC, CredDeleteW},
        };
        if unsafe { CredDeleteW(self.target.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 {
            return match Self::last_error() {
                ERROR_NOT_FOUND => Ok(()),
                code => Err(StoreError(format!("error {code}"))),
            };
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[derive(Default)]
    struct Fake {
        blob: Mutex<Option<Vec<u8>>>,
        fail_read: AtomicBool,
        fail_write: AtomicBool,
        fail_delete: AtomicBool,
        deletes: AtomicUsize,
    }

    struct Shared(Arc<Fake>);

    impl Keyring for Shared {
        fn available(&self) -> bool {
            true
        }
        fn read(&self) -> Result<Option<Vec<u8>>, StoreError> {
            if self.0.fail_read.load(Ordering::SeqCst) {
                return Err(StoreError("error 5".into()));
            }
            Ok(lock(&self.0.blob).clone())
        }
        fn write(&self, blob: &[u8]) -> Result<(), StoreError> {
            if self.0.fail_write.load(Ordering::SeqCst) {
                return Err(StoreError("error 5".into()));
            }
            *lock(&self.0.blob) = Some(blob.to_vec());
            Ok(())
        }
        fn delete(&self, _: Instant) -> Result<(), StoreError> {
            self.0.deletes.fetch_add(1, Ordering::SeqCst);
            if self.0.fail_delete.load(Ordering::SeqCst) {
                return Err(StoreError("error 5".into()));
            }
            *lock(&self.0.blob) = None;
            Ok(())
        }
    }

    fn token(access: &str) -> Token {
        Token {
            access_token: access.into(),
            refresh_token: Some("ref".into()),
            expires_at: 1.0e10,
        }
    }

    fn store(fake: &Arc<Fake>) -> Store {
        Store::with_keyring(Some(Box::new(Shared(fake.clone()))))
    }

    #[tokio::test]
    async fn round_trip_through_a_second_store() {
        let fake = Arc::new(Fake::default());
        let first = store(&fake);
        assert!(first.keyring());
        assert_eq!(first.get().await, None);
        first.set(&token("acc-1")).await;
        assert_eq!(store(&fake).get().await, Some(token("acc-1")));
        assert_eq!(first.delete().await, Ok(()));
        assert_eq!(store(&fake).get().await, None);
    }

    #[tokio::test]
    async fn memory_only_without_a_keyring() {
        let s = Store::memory();
        assert!(!s.keyring());
        s.set(&token("acc-1")).await;
        assert_eq!(s.get().await, Some(token("acc-1")));
        assert_eq!(s.delete().await, Ok(()));
        assert_eq!(s.get().await, None);
    }

    #[tokio::test]
    async fn write_failure_keeps_memory_and_removes_the_older_login() {
        let fake = Arc::new(Fake::default());
        *lock(&fake.blob) = Some(token("old").to_json());
        fake.fail_write.store(true, Ordering::SeqCst);
        let s = store(&fake);
        s.set(&token("new")).await;
        assert!(!s.keyring());
        assert_eq!(s.get().await, Some(token("new")));
        assert_eq!(*lock(&fake.blob), None);
    }

    #[tokio::test]
    async fn the_next_login_is_saved_after_a_failed_write() {
        let fake = Arc::new(Fake::default());
        fake.fail_write.store(true, Ordering::SeqCst);
        let s = store(&fake);
        s.set(&token("first")).await;
        assert!(s.unsaved());
        fake.fail_write.store(false, Ordering::SeqCst);
        s.set(&token("second")).await;
        assert!(!s.unsaved() && s.keyring());
        assert_eq!(store(&fake).get().await, Some(token("second")));
    }

    #[tokio::test]
    async fn a_failed_write_is_tried_again_later() {
        let fake = Arc::new(Fake::default());
        fake.fail_write.store(true, Ordering::SeqCst);
        let soon = vec![Duration::from_millis(20); 200];
        let s = Store::with_retries(Some(Box::new(Shared(fake.clone()))), soon.clone());
        s.set(&token("acc")).await;
        assert!(s.unsaved());
        fake.fail_write.store(false, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(10);
        while s.unsaved() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!s.unsaved());
        assert_eq!(store(&fake).get().await, Some(token("acc")));

        fake.fail_write.store(true, Ordering::SeqCst);
        let s = Store::with_retries(Some(Box::new(Shared(fake.clone()))), soon);
        s.set(&token("gone")).await;
        assert_eq!(s.delete().await, Ok(()));
        fake.fail_write.store(false, Ordering::SeqCst);
        while Arc::strong_count(&s.0) > 1 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(Arc::strong_count(&s.0), 1, "the retry has given up");
        assert!(!s.unsaved());
        assert_eq!(*lock(&fake.blob), None);
    }

    #[tokio::test]
    async fn a_failed_read_is_tried_again() {
        let fake = Arc::new(Fake::default());
        fake.fail_read.store(true, Ordering::SeqCst);
        *lock(&fake.blob) = Some(token("acc").to_json());
        let s = store(&fake);
        assert_eq!(s.get().await, None);
        assert!(s.keyring());
        fake.fail_read.store(false, Ordering::SeqCst);
        assert_eq!(s.get().await, Some(token("acc")));
    }

    #[tokio::test]
    async fn failed_delete_is_reported_and_does_not_bring_the_login_back() {
        let fake = Arc::new(Fake::default());
        let s = store(&fake);
        s.set(&token("acc")).await;
        fake.fail_delete.store(true, Ordering::SeqCst);
        assert!(s.delete().await.is_err());
        assert_eq!(s.get().await, None);
        fake.fail_delete.store(false, Ordering::SeqCst);
        assert_eq!(s.delete().await, Ok(()));
        assert_eq!(fake.deletes.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_login_changed_meanwhile_is_neither_renewed_nor_rejected() {
        let fake = Arc::new(Fake::default());
        let s = store(&fake);
        s.set(&token("old")).await;
        let (seen, _) = s.login();
        assert!(s.renew(seen, &token("renewed")).await);
        assert!(s.log_in(seen, &token("new")).await);
        assert!(!s.renew(seen, &token("late")).await);
        assert_eq!(s.reject(seen).await, Ok(()));
        assert_eq!(s.get().await, Some(token("new")));
        assert_eq!(store(&fake).get().await, Some(token("new")));
        let (seen, _) = s.login();
        assert_eq!(s.delete().await, Ok(()));
        assert!(!s.renew(seen, &token("late")).await);
        assert!(!s.log_in(seen, &token("late")).await);
        assert_eq!(s.get().await, None);
        assert_eq!(*lock(&fake.blob), None);
    }

    #[tokio::test]
    async fn unreadable_content_yields_none() {
        let fake = Arc::new(Fake::default());
        for blob in [&b"not json"[..], b"[1]", br#"{"refresh_token":"r"}"#] {
            *lock(&fake.blob) = Some(blob.to_vec());
            assert_eq!(store(&fake).get().await, None);
        }
    }

    #[cfg(unix)]
    mod secret_tool {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        struct Dir(std::path::PathBuf);

        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        fn tool_script(script: &str) -> (Dir, std::path::PathBuf) {
            let dir = std::env::temp_dir()
                .join(format!("tt-secret-{}", super::super::super::ipc::nonce()));
            std::fs::create_dir_all(&dir).unwrap();
            let tool = dir.join("secret-tool");
            std::fs::write(&tool, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
            (Dir(dir), tool)
        }

        const LOCKED: &str =
            "printf '[/12]\\nlabel = TuxThing Discord login\\ncreated = 2026-12-21 10:00:00\\n'";
        const UNLOCKED: &str = r#"printf '[/12]\nlabel = TuxThing Discord login\nsecret = {"access_token":"acc-1","refresh_token":"ref","expires_at":10000000000.0}\ncreated = 2026-12-21 10:00:00\n'"#;

        #[tokio::test]
        async fn delete_checks_that_the_entry_is_gone() {
            for (clear, search, removed) in [
                ("exit 0", LOCKED, false),
                ("exit 1", LOCKED, false),
                ("exit 0", UNLOCKED, false),
                ("exit 0", "exit 1", false),
                ("exit 1", "exit 0", true),
                ("exit 0", "exit 0", true),
            ] {
                let script = format!("case \"$1\" in clear) {clear} ;; search) {search} ;; esac");
                let (_dir, tool) = tool_script(&script);
                let s = Store::with_keyring(Some(Box::new(SecretTool::with_tool(&tool, "123"))));
                let result = s.delete().await;
                assert_eq!(result.is_ok(), removed, "{clear} / {search}: {result:?}");
            }
        }

        #[tokio::test]
        async fn only_the_first_read_may_prompt() {
            let (dir, tool) = tool_script("");
            let state = dir.0.join("state");
            let argv = dir.0.join("argv.log");
            let script = format!(
                "#!/bin/sh\necho \"$1\" >> {}\ncase \"$1\" in lookup) exit 1 ;; search) . {} ;; esac\n",
                argv.display(),
                state.display()
            );
            std::fs::write(&tool, script).unwrap();
            std::fs::write(&state, LOCKED).unwrap();
            let s = Store::with_keyring(Some(Box::new(SecretTool::with_tool(&tool, "123"))));
            for _ in 0..3 {
                assert_eq!(s.get().await, None);
            }
            std::fs::write(&state, UNLOCKED).unwrap();
            assert_eq!(s.get().await, Some(token("acc-1")));
            assert_eq!(
                std::fs::read_to_string(&argv).unwrap(),
                "lookup\nsearch\nsearch\nsearch\n"
            );
        }

        fn fake_tool(fail_store: bool) -> (Dir, std::path::PathBuf) {
            let dir = std::env::temp_dir()
                .join(format!("tt-secret-{}", super::super::super::ipc::nonce()));
            std::fs::create_dir_all(&dir).unwrap();
            let db = dir.join("db.json");
            let argv = dir.join("argv.log");
            let store = if fail_store {
                "exit 1".to_owned()
            } else {
                format!("cat > {}", db.display())
            };
            let script = format!(
                "#!/bin/sh\necho \"$@\" >> {argv}\ncase \"$1\" in\n  store) {store} ;;\n  lookup) [ -f {db} ] && cat {db} || exit 1 ;;\n  clear) rm -f {db} ;;\nesac\n",
                argv = argv.display(),
                db = db.display(),
            );
            let tool = dir.join("secret-tool");
            std::fs::write(&tool, script).unwrap();
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
            (Dir(dir), tool)
        }

        #[tokio::test]
        async fn secret_goes_on_stdin_with_python_attributes() {
            let (dir, tool) = fake_tool(false);
            let s = Store::with_keyring(Some(Box::new(SecretTool::with_tool(&tool, "123"))));
            assert!(s.keyring());
            assert_eq!(s.get().await, None);
            s.set(&token("acc-1")).await;
            let stored = std::fs::read(dir.0.join("db.json")).unwrap();
            assert_eq!(Token::parse(&stored), Some(token("acc-1")));
            let argv = std::fs::read_to_string(dir.0.join("argv.log")).unwrap();
            assert!(!argv.contains("acc-1"));
            assert!(argv.contains(
                "store --label=TuxThing Discord login service tuxthing kind discord-token client 123"
            ));
            let again = Store::with_keyring(Some(Box::new(SecretTool::with_tool(&tool, "123"))));
            assert_eq!(
                again.get().await.unwrap().refresh_token.as_deref(),
                Some("ref")
            );
            assert_eq!(again.delete().await, Ok(()));
            assert!(!dir.0.join("db.json").exists());
            assert!(again.keyring());
        }

        #[tokio::test]
        async fn failing_store_keeps_memory_only() {
            let (dir, tool) = fake_tool(true);
            let s = Store::with_keyring(Some(Box::new(SecretTool::with_tool(&tool, "123"))));
            s.set(&token("acc-1")).await;
            assert!(!s.keyring());
            assert_eq!(s.get().await, Some(token("acc-1")));
            assert!(!dir.0.join("db.json").exists());
        }

        #[tokio::test]
        async fn missing_tool_is_memory_only() {
            let s = Store::with_keyring(Some(Box::new(SecretTool::with_tool(
                "definitely-not-a-real-secret-tool",
                "1",
            ))));
            assert!(!s.keyring());
            s.set(&token("acc-1")).await;
            assert_eq!(s.get().await, Some(token("acc-1")));
            assert_eq!(s.delete().await, Ok(()));
        }
    }
}
