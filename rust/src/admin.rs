use anyhow::Context;
use interprocess::local_socket::{
    GenericFilePath, Name, ToFsName,
    tokio::Stream,
    traits::tokio::{Listener as _, Stream as _},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    env, fmt,
    future::Future,
    io,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    sync::{Semaphore, watch},
    task::JoinSet,
    time::timeout,
};

pub const MAX_LINE: usize = 64 * 1024;
pub const SOCKET_ENV: &str = "TUXTHING_SOCKET";
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
const REFUSE_TIMEOUT: Duration = Duration::from_secs(1);
const MAX_CONNECTIONS: usize = 24;

pub type AdminFuture<'a> = Pin<Box<dyn Future<Output = anyhow::Result<Value>> + Send + 'a>>;

pub trait Admin: Send + Sync {
    fn call<'a>(&'a self, op: &'a str, args: Value) -> AdminFuture<'a>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint(PathBuf);

impl Endpoint {
    pub fn new(path: impl Into<PathBuf>) -> anyhow::Result<Self> {
        let path = path.into();
        platform::validate(&path)?;
        Ok(Self(path))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    fn name(&self) -> io::Result<Name<'_>> {
        self.0.as_path().to_fs_name::<GenericFilePath>()
    }
}

impl fmt::Display for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.display().fmt(f)
    }
}

pub fn default_endpoint() -> anyhow::Result<Endpoint> {
    crate::config::refuse_in_tests("admin channel");
    match env::var_os(SOCKET_ENV) {
        Some(value) if !value.is_empty() => {
            Endpoint::new(value).with_context(|| format!("Invalid {SOCKET_ENV}"))
        }
        _ => platform::default_endpoint(),
    }
}

#[derive(Deserialize, Serialize)]
struct Request {
    id: u64,
    op: String,
    #[serde(default)]
    args: Value,
}

#[derive(Deserialize, Serialize)]
struct Response {
    id: Option<u64>,
    ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl Response {
    fn success(id: u64, result: Value) -> Self {
        Self {
            id: Some(id),
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    fn failure(id: Option<u64>, error: impl Into<String>) -> Self {
        Self {
            id,
            ok: false,
            result: None,
            error: Some(error.into()),
        }
    }

    fn encode(&self) -> Vec<u8> {
        let mut line = serde_json::to_vec(self).unwrap_or_default();
        if line.is_empty() || line.len() > MAX_LINE {
            line = serde_json::to_vec(&Self::failure(self.id, "Response exceeds 64 KiB."))
                .unwrap_or_default();
        }
        line.push(b'\n');
        line
    }
}

enum Line {
    Complete,
    Eof,
    TooLong,
}

async fn read_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    line: &mut Vec<u8>,
) -> io::Result<Line> {
    line.clear();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(Line::Eof);
        }
        let (chunk, done) = match available.iter().position(|&byte| byte == b'\n') {
            Some(end) => (&available[..end], true),
            None => (available, false),
        };
        if line.len() + chunk.len() > MAX_LINE {
            return Ok(Line::TooLong);
        }
        line.extend_from_slice(chunk);
        let used = chunk.len() + usize::from(done);
        reader.consume(used);
        if done {
            return Ok(Line::Complete);
        }
    }
}

async fn write_line<W: AsyncWrite + Unpin>(writer: &mut W, line: &[u8]) -> io::Result<()> {
    timeout(WRITE_TIMEOUT, async {
        writer.write_all(line).await?;
        writer.flush().await
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "write timed out"))?
}

async fn stopped(shutdown: &mut watch::Receiver<bool>) {
    loop {
        if *shutdown.borrow_and_update() {
            return;
        }
        if shutdown.changed().await.is_err() {
            return;
        }
    }
}

async fn session(stream: Stream, admin: Arc<dyn Admin>, mut shutdown: watch::Receiver<bool>) {
    let (reader, mut writer) = tokio::io::split(stream);
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    loop {
        let read = tokio::select! {
            _ = stopped(&mut shutdown) => return,
            read = timeout(IDLE_TIMEOUT, read_line(&mut reader, &mut line)) => read,
        };
        let response = match read {
            Err(_) | Ok(Err(_)) | Ok(Ok(Line::Eof)) => return,
            Ok(Ok(Line::TooLong)) => {
                let response = Response::failure(None, "Request exceeds 64 KiB.").encode();
                let _ = timeout(REFUSE_TIMEOUT, async {
                    writer.write_all(&response).await?;
                    tokio::io::copy(&mut reader, &mut tokio::io::sink()).await
                })
                .await;
                platform::close_now(reader.into_inner().unsplit(writer));
                return;
            }
            Ok(Ok(Line::Complete)) => match serde_json::from_slice::<Request>(&line) {
                Err(error) => {
                    Response::failure(request_id(&line), format!("Invalid request: {error}"))
                }
                Ok(request) => match admin.call(&request.op, request.args).await {
                    Ok(result) => Response::success(request.id, result),
                    Err(error) => Response::failure(Some(request.id), format!("{error:#}")),
                },
            },
        };
        if write_line(&mut writer, &response.encode()).await.is_err() {
            return;
        }
    }
}

fn request_id(line: &[u8]) -> Option<u64> {
    serde_json::from_slice::<Value>(line)
        .ok()?
        .get("id")?
        .as_u64()
}

pub async fn serve(admin: Arc<dyn Admin>, shutdown: watch::Receiver<bool>) -> anyhow::Result<()> {
    serve_at(&default_endpoint()?, admin, shutdown).await
}

pub async fn serve_at(
    endpoint: &Endpoint,
    admin: Arc<dyn Admin>,
    mut shutdown: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let listener = platform::bind(endpoint)
        .with_context(|| format!("Could not open the admin channel at {endpoint}"))?;
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let mut sessions = JoinSet::new();
    loop {
        tokio::select! {
            _ = stopped(&mut shutdown) => break,
            Some(_) = sessions.join_next(), if !sessions.is_empty() => {}
            accepted = listener.accept() => {
                let stream = match accepted {
                    Ok(stream) => stream,
                    Err(error) => {
                        log::warn!("Admin channel: accept failed: {error}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                };
                if let Err(error) = platform::authorize_client(&stream) {
                    log::warn!("Admin channel: rejected client: {error:#}");
                    continue;
                }
                let Ok(slot) = slots.clone().try_acquire_owned() else {
                    log::warn!("Admin channel: too many connections");
                    continue;
                };
                let admin = admin.clone();
                let shutdown = shutdown.clone();
                sessions.spawn(async move {
                    session(stream, admin, shutdown).await;
                    drop(slot);
                });
            }
        }
    }
    drop(listener);
    if timeout(DRAIN_TIMEOUT, async {
        while sessions.join_next().await.is_some() {}
    })
    .await
    .is_err()
    {
        sessions.shutdown().await;
    }
    Ok(())
}

#[derive(Debug)]
pub enum ClientError {
    Offline(io::Error),
    Denied(io::Error),
    Untrusted(String),
    Timeout,
    Io(io::Error),
    Protocol(String),
    Remote(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Offline(error) => write!(f, "The service is not running: {error}"),
            Self::Denied(error) => write!(f, "Access to the admin channel was denied: {error}"),
            Self::Untrusted(reason) => write!(f, "The admin channel is not trusted: {reason}"),
            Self::Timeout => f.write_str("The service did not respond in time."),
            Self::Io(error) => write!(f, "Admin channel error: {error}"),
            Self::Protocol(reason) => write!(f, "Unexpected reply from the service: {reason}"),
            Self::Remote(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ClientError {}

fn connect_error(error: io::Error) -> ClientError {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => ClientError::Offline(error),
        io::ErrorKind::PermissionDenied => ClientError::Denied(error),
        _ => ClientError::Io(error),
    }
}

pub async fn call(
    endpoint: &Endpoint,
    op: &str,
    args: Value,
    limit: Duration,
) -> Result<Value, ClientError> {
    timeout(limit, exchange(endpoint, op, args))
        .await
        .map_err(|_| ClientError::Timeout)?
}

async fn exchange(endpoint: &Endpoint, op: &str, args: Value) -> Result<Value, ClientError> {
    let id = 1;
    let mut request = serde_json::to_vec(&Request {
        id,
        op: op.into(),
        args,
    })
    .map_err(|error| ClientError::Protocol(error.to_string()))?;
    if request.len() > MAX_LINE {
        return Err(ClientError::Protocol("request exceeds 64 KiB".into()));
    }
    request.push(b'\n');

    let name = endpoint.name().map_err(ClientError::Io)?;
    let stream = Stream::connect(name).await.map_err(connect_error)?;
    platform::verify_server(&stream)?;
    let (reader, mut writer) = tokio::io::split(stream);
    writer.write_all(&request).await.map_err(ClientError::Io)?;
    writer.flush().await.map_err(ClientError::Io)?;

    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    match read_line(&mut reader, &mut line)
        .await
        .map_err(ClientError::Io)?
    {
        Line::Complete => {}
        Line::Eof => {
            return Err(ClientError::Protocol(
                "connection closed without a reply".into(),
            ));
        }
        Line::TooLong => return Err(ClientError::Protocol("reply exceeds 64 KiB".into())),
    }
    let response: Response =
        serde_json::from_slice(&line).map_err(|error| ClientError::Protocol(error.to_string()))?;
    if response.id != Some(id) {
        return Err(ClientError::Protocol(match response.error {
            Some(error) => error,
            None => "reply id does not match the request".into(),
        }));
    }
    if response.ok {
        Ok(response.result.unwrap_or(Value::Null))
    } else {
        Err(ClientError::Remote(
            response.error.unwrap_or_else(|| "request failed".into()),
        ))
    }
}

#[cfg(unix)]
mod platform {
    use super::{ClientError, Endpoint};
    use anyhow::{Context, anyhow, bail};
    use interprocess::local_socket::{
        ListenerOptions,
        tokio::{Listener, Stream},
        traits::StreamCommon,
    };
    use interprocess::os::unix::local_socket::ListenerOptionsExt;
    use std::{
        env, fs, io,
        os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt},
        path::Path,
    };

    pub fn own_uid() -> u32 {
        unsafe { libc::geteuid() }
    }

    pub fn validate(path: &Path) -> anyhow::Result<()> {
        if !path.is_absolute() {
            bail!("{} is not an absolute path", path.display());
        }
        if path.file_name().is_none() || path.parent().is_none() {
            bail!("{} does not name a socket file", path.display());
        }
        Ok(())
    }

    pub fn default_endpoint() -> anyhow::Result<Endpoint> {
        let runtime = env::var_os("XDG_RUNTIME_DIR")
            .filter(|value| Path::new(value).is_absolute())
            .ok_or_else(|| {
                anyhow!(
                    "XDG_RUNTIME_DIR is not set. Log in to a user session or set {}.",
                    super::SOCKET_ENV
                )
            })?;
        Endpoint::new(Path::new(&runtime).join("tuxthing").join("admin.sock"))
    }

    pub fn prepare_dir(dir: &Path) -> anyhow::Result<()> {
        match fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(error).with_context(|| format!("Could not create {}", dir.display()));
            }
        }
        let metadata = fs::symlink_metadata(dir)
            .with_context(|| format!("Could not inspect {}", dir.display()))?;
        if !metadata.file_type().is_dir() {
            bail!("{} is not a directory", dir.display());
        }
        if metadata.uid() != own_uid() {
            bail!(
                "{} is owned by uid {}, not by this user (uid {})",
                dir.display(),
                metadata.uid(),
                own_uid()
            );
        }
        if metadata.mode() & 0o077 != 0 {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
                .with_context(|| format!("Could not restrict {}", dir.display()))?;
        }
        Ok(())
    }

    fn clear_stale(path: &Path) -> anyhow::Result<()> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        if !metadata.file_type().is_socket() {
            bail!("{} exists and is not a socket", path.display());
        }
        if std::os::unix::net::UnixStream::connect(path).is_ok() {
            bail!(
                "Another TuxThing service is already listening on {}",
                path.display()
            );
        }
        fs::remove_file(path).with_context(|| format!("Could not remove stale {}", path.display()))
    }

    pub fn bind(endpoint: &Endpoint) -> anyhow::Result<Listener> {
        let path = endpoint.path();
        let dir = path
            .parent()
            .ok_or_else(|| anyhow!("{} has no parent directory", path.display()))?;
        prepare_dir(dir)?;
        clear_stale(path)?;
        Ok(ListenerOptions::new()
            .name(endpoint.name()?)
            .mode(0o600)
            .reclaim_name(true)
            .create_tokio()?)
    }

    pub fn close_now(stream: Stream) {
        drop(stream);
    }

    fn peer_uid(stream: &Stream) -> io::Result<Option<u32>> {
        Ok(stream.peer_creds()?.euid())
    }

    pub fn authorize_client(stream: &Stream) -> anyhow::Result<()> {
        match peer_uid(stream)? {
            Some(uid) if uid == own_uid() => Ok(()),
            Some(uid) => bail!("peer uid {uid} is not this user"),
            None => bail!("peer credentials unavailable"),
        }
    }

    pub fn verify_server(stream: &Stream) -> Result<(), ClientError> {
        match peer_uid(stream).map_err(ClientError::Io)? {
            Some(uid) if uid == own_uid() => Ok(()),
            Some(uid) => Err(ClientError::Untrusted(format!("it is served by uid {uid}"))),
            None => Err(ClientError::Untrusted(
                "peer credentials unavailable".into(),
            )),
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::{ClientError, Endpoint};
    use anyhow::{Context, anyhow, bail};
    use interprocess::{
        local_socket::{
            ListenerOptions,
            tokio::{Listener, Stream},
        },
        os::windows::{local_socket::ListenerOptionsExt, security_descriptor::SecurityDescriptor},
    };
    use std::{
        io,
        os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle},
        path::Path,
        ptr,
    };
    use widestring::U16CString;
    use windows_sys::Win32::{
        Foundation::{ERROR_SUCCESS, HLOCAL, LocalFree},
        Security::{
            Authorization::{ConvertSidToStringSidW, GetSecurityInfo, SE_KERNEL_OBJECT},
            EqualSid, GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
            TOKEN_QUERY, TOKEN_USER, TokenUser,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    const PIPE_PREFIX: &str = r"\\.\pipe\";

    struct UserSid(Vec<u64>);

    impl UserSid {
        fn current() -> io::Result<Self> {
            let mut raw = ptr::null_mut();
            if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw) } == 0 {
                return Err(io::Error::last_os_error());
            }
            let token = unsafe { OwnedHandle::from_raw_handle(raw) };
            let mut length = 0u32;
            unsafe {
                GetTokenInformation(
                    token.as_raw_handle(),
                    TokenUser,
                    ptr::null_mut(),
                    0,
                    &mut length,
                )
            };
            if length == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut buffer = vec![0u64; (length as usize).div_ceil(8)];
            let filled = unsafe {
                GetTokenInformation(
                    token.as_raw_handle(),
                    TokenUser,
                    buffer.as_mut_ptr().cast(),
                    length,
                    &mut length,
                )
            };
            if filled == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(buffer))
        }

        fn as_psid(&self) -> PSID {
            unsafe { (*self.0.as_ptr().cast::<TOKEN_USER>()).User.Sid }
        }

        fn to_sddl(&self) -> io::Result<String> {
            let mut text = ptr::null_mut();
            if unsafe { ConvertSidToStringSidW(self.as_psid(), &mut text) } == 0 {
                return Err(io::Error::last_os_error());
            }
            let length = (0..)
                .take_while(|&index| unsafe { *text.add(index) } != 0)
                .count();
            let sid = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, length) });
            unsafe { LocalFree(text as HLOCAL) };
            Ok(sid)
        }
    }

    pub fn validate(path: &Path) -> anyhow::Result<()> {
        let text = path.to_str().unwrap_or_default();
        let name = text.strip_prefix(PIPE_PREFIX).unwrap_or_default();
        if name.is_empty() || name.contains('\\') {
            bail!(
                "{} is not a local named pipe like {PIPE_PREFIX}name",
                path.display()
            );
        }
        Ok(())
    }

    pub fn default_endpoint() -> anyhow::Result<Endpoint> {
        let sid = UserSid::current()
            .and_then(|user| user.to_sddl())
            .context("Could not identify the current Windows user")?;
        Endpoint::new(format!("{PIPE_PREFIX}tuxthing-admin-{sid}"))
    }

    fn user_only_descriptor() -> anyhow::Result<SecurityDescriptor> {
        let sid = UserSid::current()?.to_sddl()?;
        let sddl = U16CString::from_str(format!("O:{sid}D:P(A;;GA;;;{sid})"))?;
        Ok(SecurityDescriptor::deserialize(&sddl)?)
    }

    pub fn bind(endpoint: &Endpoint) -> anyhow::Result<Listener> {
        ListenerOptions::new()
            .name(endpoint.name()?)
            .security_descriptor(user_only_descriptor()?)
            .create_tokio()
            .map_err(|error| match error.kind() {
                io::ErrorKind::PermissionDenied => {
                    anyhow!("Another TuxThing service is already listening on {endpoint}")
                }
                _ => error.into(),
            })
    }

    pub fn authorize_client(_: &Stream) -> anyhow::Result<()> {
        Ok(())
    }

    pub fn close_now(stream: Stream) {
        let Stream::NamedPipe(pipe) = stream;
        pipe.inner().assume_flushed();
    }

    fn owned_by_current_user(stream: &Stream) -> io::Result<bool> {
        let Stream::NamedPipe(pipe) = stream;
        let user = UserSid::current()?;
        let mut owner: PSID = ptr::null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
        let status = unsafe {
            GetSecurityInfo(
                pipe.as_handle().as_raw_handle(),
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut descriptor,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let equal = !owner.is_null() && unsafe { EqualSid(owner, user.as_psid()) } != 0;
        unsafe { LocalFree(descriptor as HLOCAL) };
        Ok(equal)
    }

    pub fn verify_server(stream: &Stream) -> Result<(), ClientError> {
        if owned_by_current_user(stream).map_err(ClientError::Io)? {
            Ok(())
        } else {
            Err(ClientError::Untrusted(
                "the pipe is owned by another account".into(),
            ))
        }
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::io::{BufRead, Write};

    struct Echo;

    impl Admin for Echo {
        fn call<'a>(&'a self, op: &'a str, _: Value) -> AdminFuture<'a> {
            Box::pin(async move { Ok(Value::from(op)) })
        }
    }

    fn endpoint(name: &str) -> Endpoint {
        let pid = std::process::id();
        Endpoint::new(format!(r"\\.\pipe\tuxthing-test-{name}-{pid}")).unwrap()
    }

    fn start(endpoint: &Endpoint) -> watch::Sender<bool> {
        let (stop, shutdown) = watch::channel(false);
        let endpoint = endpoint.clone();
        tokio::spawn(async move { serve_at(&endpoint, Arc::new(Echo), shutdown).await });
        stop
    }

    async fn connect(endpoint: &Endpoint) -> Stream {
        for _ in 0..100 {
            if let Ok(stream) = Stream::connect(endpoint.name().unwrap()).await {
                return stream;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the admin channel never opened");
    }

    #[tokio::test]
    async fn answers_this_user() {
        let endpoint = endpoint("call");
        let _stop = start(&endpoint);
        drop(connect(&endpoint).await);
        let reply = call(&endpoint, "status", Value::Null, Duration::from_secs(2)).await;
        assert_eq!(reply.unwrap(), Value::from("status"));
    }

    async fn blocking<T: Send + 'static>(
        endpoint: &Endpoint,
        work: impl FnOnce(std::fs::File) -> T + Send + 'static,
    ) -> T {
        drop(connect(endpoint).await);
        let path = endpoint.path().to_owned();
        let (done, finished) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            let file = loop {
                match std::fs::File::options().read(true).write(true).open(&path) {
                    Ok(file) => break file,
                    Err(_) => std::thread::sleep(Duration::from_millis(20)),
                }
            };
            let _ = done.send(work(file));
        });
        let limit = Duration::from_secs(4);
        timeout(limit, finished).await.expect("hung").unwrap()
    }

    #[tokio::test]
    async fn refuses_a_huge_request_without_hanging_the_client() {
        let endpoint = endpoint("huge");
        let _stop = start(&endpoint);
        let line = blocking(&endpoint, |mut file| {
            file.write_all(&[b'x'; 5 * MAX_LINE]).unwrap();
            let mut line = String::new();
            std::io::BufReader::new(file).read_line(&mut line).unwrap();
            line
        })
        .await;
        let reply: Response = serde_json::from_str(&line).unwrap();
        assert_eq!(reply.error.as_deref(), Some("Request exceeds 64 KiB."));
    }

    #[tokio::test]
    async fn closes_on_a_client_that_never_reads() {
        let endpoint = endpoint("deaf");
        let _stop = start(&endpoint);
        blocking(&endpoint, |mut file| {
            while file.write_all(&[b'x'; MAX_LINE]).is_ok() {}
        })
        .await;
    }

    #[tokio::test]
    async fn a_second_service_is_told_the_channel_is_taken() {
        let endpoint = endpoint("taken");
        let _stop = start(&endpoint);
        let _client = connect(&endpoint).await;
        let error = platform::bind(&endpoint).unwrap_err();
        assert!(error.to_string().contains("already listening"), "{error:#}");
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use anyhow::anyhow;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::AsyncReadExt;

    struct Echo;

    impl Admin for Echo {
        fn call<'a>(&'a self, op: &'a str, args: Value) -> AdminFuture<'a> {
            Box::pin(async move {
                match op {
                    "status" => Ok(serde_json::json!({"op": op, "args": args})),
                    _ => Err(anyhow!("unknown op {op}")),
                }
            })
        }
    }

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = env::temp_dir().join(format!(
                "tuxthing-admin-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir(&path).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            Self(path)
        }

        fn endpoint(&self) -> Endpoint {
            Endpoint::new(self.0.join("run").join("admin.sock")).unwrap()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    async fn start(
        endpoint: &Endpoint,
    ) -> (
        watch::Sender<bool>,
        tokio::task::JoinHandle<anyhow::Result<()>>,
    ) {
        let (stop, shutdown) = watch::channel(false);
        let task = {
            let endpoint = endpoint.clone();
            tokio::spawn(async move { serve_at(&endpoint, Arc::new(Echo), shutdown).await })
        };
        for _ in 0..100 {
            if endpoint.path().exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        (stop, task)
    }

    #[tokio::test]
    async fn round_trip_over_private_socket() {
        let scratch = Scratch::new();
        let endpoint = scratch.endpoint();
        let (stop, task) = start(&endpoint).await;

        let dir = std::fs::metadata(endpoint.path().parent().unwrap()).unwrap();
        assert_eq!(dir.mode() & 0o777, 0o700);
        let socket = std::fs::symlink_metadata(endpoint.path()).unwrap();
        assert_eq!(socket.mode() & 0o777, 0o600);

        let limit = Duration::from_secs(2);
        let result = call(&endpoint, "status", serde_json::json!({"x": 1}), limit)
            .await
            .unwrap();
        assert_eq!(
            result,
            serde_json::json!({"op": "status", "args": {"x": 1}})
        );

        match call(&endpoint, "nope", Value::Null, limit).await {
            Err(ClientError::Remote(message)) => assert_eq!(message, "unknown op nope"),
            other => panic!("expected a remote error, got {other:?}"),
        }

        let second = start(&endpoint).await.1.await.unwrap();
        assert!(format!("{:#}", second.unwrap_err()).contains("already listening"));

        stop.send(true).unwrap();
        task.await.unwrap().unwrap();
        assert!(!endpoint.path().exists());
        assert!(matches!(
            call(&endpoint, "status", Value::Null, limit).await,
            Err(ClientError::Offline(_))
        ));
    }

    #[tokio::test]
    async fn oversize_line_is_rejected_and_closed() {
        let scratch = Scratch::new();
        let endpoint = scratch.endpoint();
        let (stop, task) = start(&endpoint).await;

        let mut stream = Stream::connect(endpoint.name().unwrap()).await.unwrap();
        let _ = stream.write_all(&vec![b'x'; MAX_LINE + 1]).await;
        let mut reply = String::new();
        timeout(Duration::from_secs(2), stream.read_to_string(&mut reply))
            .await
            .unwrap()
            .unwrap();
        let response: Response = serde_json::from_str(reply.trim_end()).unwrap();
        assert!(!response.ok);
        assert_eq!(response.id, None);
        assert_eq!(response.error.as_deref(), Some("Request exceeds 64 KiB."));

        let mut stream = Stream::connect(endpoint.name().unwrap()).await.unwrap();
        stream
            .write_all(b"not json\n{\"id\":7,\"op\":\"status\"}\n")
            .await
            .unwrap();
        let mut reader = BufReader::new(&mut stream);
        let mut first = String::new();
        reader.read_line(&mut first).await.unwrap();
        let first: Response = serde_json::from_str(&first).unwrap();
        assert!(!first.ok && first.error.unwrap().starts_with("Invalid request"));
        let mut second = String::new();
        reader.read_line(&mut second).await.unwrap();
        let second: Response = serde_json::from_str(&second).unwrap();
        assert!(second.ok && second.id == Some(7));

        stop.send(true).unwrap();
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn refuses_directories_it_does_not_own() {
        let foreign = Path::new("/");
        assert_ne!(
            std::fs::metadata(foreign).unwrap().uid(),
            platform::own_uid()
        );
        let error = platform::prepare_dir(foreign).unwrap_err();
        assert!(format!("{error:#}").contains("not by this user"));

        let endpoint = Endpoint::new("/tuxthing-admin-test.sock").unwrap();
        let (_stop, shutdown) = watch::channel(false);
        let error = serve_at(&endpoint, Arc::new(Echo), shutdown)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("not by this user"));
        assert!(!endpoint.path().exists());

        let scratch = Scratch::new();
        let link = scratch.0.join("link");
        std::os::unix::fs::symlink(&scratch.0, &link).unwrap();
        let error = platform::prepare_dir(&link).unwrap_err();
        assert!(format!("{error:#}").contains("not a directory"));

        let loose = scratch.0.join("loose");
        std::fs::create_dir(&loose).unwrap();
        std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o755)).unwrap();
        platform::prepare_dir(&loose).unwrap();
        assert_eq!(std::fs::metadata(&loose).unwrap().mode() & 0o777, 0o700);

        assert!(Endpoint::new("relative.sock").is_err());
    }
}
