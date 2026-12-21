use super::{Token, log};
use std::sync::{Arc, Mutex, MutexGuard};

pub const LABEL: &str = "TuxThing Discord login";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreError(pub String);

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

pub trait Keyring: Send + Sync + 'static {
    fn available(&self) -> bool;
    fn read(&self) -> Result<Option<Vec<u8>>, StoreError>;
    fn write(&self, blob: &[u8]) -> Result<(), StoreError>;
    fn delete(&self) -> Result<(), StoreError>;
}

#[derive(Default)]
struct Memory {
    token: Option<Token>,
    generation: u64,
    failed: bool,
}

struct Inner {
    keyring: Option<Box<dyn Keyring>>,
    memory: Mutex<Memory>,
    io: Mutex<()>,
}

#[derive(Clone)]
pub struct Store(Arc<Inner>);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Store {
    pub fn memory() -> Self {
        Self::with_keyring(None)
    }

    pub fn with_keyring(keyring: Option<Box<dyn Keyring>>) -> Self {
        Self(Arc::new(Inner {
            keyring,
            memory: Mutex::default(),
            io: Mutex::default(),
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
        self.available() && !lock(&self.0.memory).failed
    }

    fn fail(&self, action: &str, error: &StoreError) {
        let mut memory = lock(&self.0.memory);
        if !memory.failed {
            memory.failed = true;
            log(format_args!(
                "keyring {action} failed ({error}); keeping the login in memory only"
            ));
        }
    }

    async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Store, &dyn Keyring) -> T + Send + 'static,
        fallback: T,
    ) -> T {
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

    pub async fn get(&self) -> Option<Token> {
        let generation = {
            let memory = lock(&self.0.memory);
            if memory.token.is_some() || memory.failed || !self.available() {
                return memory.token.clone();
            }
            memory.generation
        };
        let loaded = self
            .blocking(
                |store, keyring| {
                    if lock(&store.0.memory).failed {
                        return None;
                    }
                    match keyring.read() {
                        Ok(Some(blob)) => {
                            let token = Token::parse(&blob);
                            if token.is_none() {
                                log("stored login unreadable");
                            }
                            token
                        }
                        Ok(None) => None,
                        Err(e) => {
                            store.fail("read", &e);
                            None
                        }
                    }
                },
                None,
            )
            .await;
        let mut memory = lock(&self.0.memory);
        if memory.generation == generation && memory.token.is_none() {
            memory.token = loaded;
        }
        memory.token.clone()
    }

    pub async fn set(&self, token: &Token) {
        let generation = {
            let mut memory = lock(&self.0.memory);
            memory.token = Some(token.clone());
            memory.generation += 1;
            memory.generation
        };
        if !self.available() {
            return;
        }
        let blob = token.to_json();
        self.blocking(
            move |store, keyring| {
                let (current, failed) = {
                    let memory = lock(&store.0.memory);
                    (memory.generation, memory.failed)
                };
                if current != generation {
                    return;
                }
                if !failed {
                    match keyring.write(&blob) {
                        Ok(()) => return,
                        Err(e) => store.fail("write", &e),
                    }
                }
                let _ = keyring.delete();
            },
            (),
        )
        .await;
    }

    pub async fn delete(&self) -> Result<(), StoreError> {
        let generation = {
            let mut memory = lock(&self.0.memory);
            memory.token = None;
            memory.generation += 1;
            memory.generation
        };
        if !self.available() {
            return Ok(());
        }
        self.blocking(
            move |store, keyring| {
                if lock(&store.0.memory).generation != generation {
                    return Ok(());
                }
                keyring.delete().inspect_err(|e| store.fail("delete", e))
            },
            Ok(()),
        )
        .await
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

    fn run(&self, args: &[&str], stdin: Option<&[u8]>) -> Result<(i32, Vec<u8>), StoreError> {
        use std::io::{Read, Write};
        use std::process::{Command, Stdio};
        let program = self
            .resolve()
            .ok_or_else(|| StoreError("secret-tool missing".into()))?;
        let mut child = Command::new(program)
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
        let status = match wait(&mut child, self.timeout) {
            Some(status) => status,
            None => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return Err(StoreError("timeout".into()));
            }
        };
        let out = reader.join().unwrap_or_default();
        Ok((status.code().unwrap_or(-1), out))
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
        let (code, out) = self.run(&["lookup"], None)?;
        if code != 0 || out.iter().all(u8::is_ascii_whitespace) {
            return Ok(None);
        }
        Ok(Some(out))
    }

    fn write(&self, blob: &[u8]) -> Result<(), StoreError> {
        let label = format!("--label={LABEL}");
        match self.run(&["store", &label], Some(blob))? {
            (0, _) => Ok(()),
            (code, _) => Err(StoreError(format!("exit status {code}"))),
        }
    }

    fn delete(&self) -> Result<(), StoreError> {
        if !self.available() {
            return Ok(());
        }
        match self.run(&["clear"], None)? {
            (0, _) => Ok(()),
            (code, _) => Err(StoreError(format!("exit status {code}"))),
        }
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

    fn delete(&self) -> Result<(), StoreError> {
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
        fn delete(&self) -> Result<(), StoreError> {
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
    async fn read_failure_falls_back_to_memory() {
        let fake = Arc::new(Fake::default());
        fake.fail_read.store(true, Ordering::SeqCst);
        let s = store(&fake);
        assert_eq!(s.get().await, None);
        assert!(!s.keyring());
        s.set(&token("acc")).await;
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
