use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fmt, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf},
    sync::{oneshot, watch},
    task::JoinHandle,
    time::{Instant, timeout, timeout_at},
};

pub const OP_HANDSHAKE: u32 = 0;
pub const OP_FRAME: u32 = 1;
pub const OP_CLOSE: u32 = 2;
pub const OP_PING: u32 = 3;
pub const OP_PONG: u32 = 4;
pub const MAX_FRAME: usize = 4 * 1024 * 1024;
const PONG_TIMEOUT: Duration = Duration::from_secs(5);

pub trait Stream: AsyncRead + AsyncWrite + Send + Unpin + 'static {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin + 'static> Stream for T {}

type Boxed = Box<dyn Stream>;
type Pending = Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value, IpcError>>>>>;
pub type Handler = Arc<dyn Fn(u64, &str, Value) + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IpcError {
    Rpc(Option<i64>),
    Timeout,
    Closed,
}

impl IpcError {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Rpc(_) => "rpc error",
            Self::Timeout => "timeout",
            Self::Closed => "connection closed",
        }
    }
}

impl fmt::Display for IpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.kind())
    }
}

pub enum OpenError {
    Unavailable,
    Untrusted,
    Refused(Option<i64>),
    Handshake(&'static str),
}

pub fn encode(op: u32, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(8 + payload.len());
    frame.extend_from_slice(&op.to_le_bytes());
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(payload);
    frame
}

pub async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<(u32, Vec<u8>)> {
    let mut head = [0u8; 8];
    reader.read_exact(&mut head).await?;
    let op = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
    let length = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
    if length > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame too large",
        ));
    }
    let mut payload = vec![0u8; length];
    reader.read_exact(&mut payload).await?;
    Ok((op, payload))
}

fn decode(raw: &[u8]) -> Value {
    serde_json::from_slice(raw).unwrap_or(Value::Null)
}

fn close_code(message: &Value) -> Option<i64> {
    message.get("code").and_then(Value::as_i64)
}

#[cfg(unix)]
pub fn default_paths() -> Vec<PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty());
    let mut bases: Vec<PathBuf> = Vec::new();
    for var in ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"] {
        if let Some(value) = std::env::var_os(var).filter(|v| !v.is_empty()) {
            let base = PathBuf::from(value);
            if !bases.contains(&base) {
                bases.push(base);
            }
        }
    }
    if !bases.iter().any(|b| b == Path::new("/tmp")) {
        bases.push(PathBuf::from("/tmp"));
    }
    let mut paths: Vec<PathBuf> = bases
        .iter()
        .flat_map(|base| (0..10).map(move |i| base.join(format!("discord-ipc-{i}"))))
        .collect();
    if let Some(runtime) = runtime {
        let runtime = PathBuf::from(runtime);
        for sub in ["app/com.discordapp.Discord", "snap.discord"] {
            paths.extend((0..10).map(|i| runtime.join(sub).join(format!("discord-ipc-{i}"))));
        }
    }
    paths
}

#[cfg(windows)]
pub fn default_paths() -> Vec<PathBuf> {
    (0..10)
        .map(|i| PathBuf::from(format!(r"\\.\pipe\discord-ipc-{i}")))
        .collect()
}

#[cfg(not(any(unix, windows)))]
pub fn default_paths() -> Vec<PathBuf> {
    Vec::new()
}

pub fn supported() -> bool {
    cfg!(any(unix, windows))
}

#[cfg(unix)]
#[derive(Clone, Copy, Debug)]
pub struct Owner(pub u32);

#[cfg(unix)]
impl Owner {
    pub fn current() -> Self {
        Self(unsafe { libc::geteuid() })
    }

    fn holds(self, stream: &tokio::net::UnixStream) -> bool {
        stream.peer_cred().is_ok_and(|peer| peer.uid() == self.0)
    }
}

#[cfg(unix)]
async fn open_stream(path: &Path, owner: Owner) -> Result<Boxed, OpenError> {
    let stream = tokio::net::UnixStream::connect(path)
        .await
        .map_err(|_| OpenError::Unavailable)?;
    if !owner.holds(&stream) {
        return Err(OpenError::Untrusted);
    }
    Ok(Box::new(stream))
}

#[cfg(windows)]
mod pipe_owner {
    use std::{
        io,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        ptr,
    };
    use windows_sys::Win32::{
        Foundation::{ERROR_SUCCESS, HLOCAL, LocalFree},
        Security::{
            Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT},
            EqualSid, GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
            TOKEN_INFORMATION_CLASS, TOKEN_OWNER, TOKEN_QUERY, TOKEN_USER, TokenOwner, TokenUser,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    #[derive(Clone, Copy, Debug)]
    pub struct Owner;

    fn token_information(class: TOKEN_INFORMATION_CLASS) -> io::Result<Vec<u64>> {
        let mut raw = ptr::null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = unsafe { OwnedHandle::from_raw_handle(raw) };
        let handle = token.as_raw_handle();
        let mut length = 0u32;
        unsafe { GetTokenInformation(handle, class, ptr::null_mut(), 0, &mut length) };
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buffer = vec![0u64; (length as usize).div_ceil(8)];
        let into = buffer.as_mut_ptr().cast();
        if unsafe { GetTokenInformation(handle, class, into, length, &mut length) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(buffer)
    }

    fn owned_by_us(pipe: &impl AsRawHandle) -> io::Result<bool> {
        let user = token_information(TokenUser)?;
        let default_owner = token_information(TokenOwner)?;
        let ours: [PSID; 2] = unsafe {
            [
                (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid,
                (*default_owner.as_ptr().cast::<TOKEN_OWNER>()).Owner,
            ]
        };
        let mut owner: PSID = ptr::null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
        let status = unsafe {
            GetSecurityInfo(
                pipe.as_raw_handle(),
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
        let equal =
            !owner.is_null() && ours.iter().any(|sid| unsafe { EqualSid(owner, *sid) } != 0);
        unsafe { LocalFree(descriptor as HLOCAL) };
        Ok(equal)
    }

    impl Owner {
        pub fn current() -> Self {
            Self
        }

        pub fn holds(self, pipe: &impl AsRawHandle) -> bool {
            owned_by_us(pipe).unwrap_or(false)
        }
    }
}

#[cfg(windows)]
pub use pipe_owner::Owner;

#[cfg(windows)]
async fn open_stream(path: &Path, owner: Owner) -> Result<Boxed, OpenError> {
    use tokio::net::windows::named_pipe::ClientOptions;
    use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;
    const BUSY_WAIT: Duration = Duration::from_secs(1);
    let deadline = Instant::now() + BUSY_WAIT;
    loop {
        match ClientOptions::new().open(path) {
            Ok(pipe) if owner.holds(&pipe) => return Ok(Box::new(pipe)),
            Ok(_) => return Err(OpenError::Untrusted),
            Err(e)
                if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32)
                    && Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(_) => return Err(OpenError::Unavailable),
        }
    }
}

#[cfg(not(any(unix, windows)))]
#[derive(Clone, Copy, Debug)]
pub struct Owner;

#[cfg(not(any(unix, windows)))]
impl Owner {
    pub fn current() -> Self {
        Self
    }
}

#[cfg(not(any(unix, windows)))]
async fn open_stream(_: &Path, _: Owner) -> Result<Boxed, OpenError> {
    Err(OpenError::Unavailable)
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub fn nonce() -> String {
    let mut bytes = [0u8; 16];
    super::oauth::random_bytes(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

struct Inner {
    id: u64,
    writer: tokio::sync::Mutex<Option<WriteHalf<Boxed>>>,
    pending: Pending,
    closed: watch::Sender<bool>,
    reader: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Clone)]
pub struct Conn(Arc<Inner>);

impl Conn {
    pub async fn open(
        path: &Path,
        owner: Owner,
        client_id: &str,
        ready: Duration,
        handler: Handler,
    ) -> Result<Conn, OpenError> {
        let deadline = Instant::now() + ready;
        let stream = timeout_at(deadline, open_stream(path, owner))
            .await
            .unwrap_or(Err(OpenError::Unavailable))?;
        let (mut reader, writer) = tokio::io::split(stream);
        let conn = Conn(Arc::new(Inner {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            writer: tokio::sync::Mutex::new(Some(writer)),
            pending: Arc::default(),
            closed: watch::Sender::new(false),
            reader: Mutex::new(None),
        }));
        let hello = json!({"v": 1, "client_id": client_id}).to_string();
        let ready = timeout_at(deadline, async {
            conn.write_raw(&encode(OP_HANDSHAKE, hello.as_bytes()))
                .await
                .map_err(|_| OpenError::Handshake("write failed"))?;
            loop {
                let (op, raw) = read_frame(&mut reader)
                    .await
                    .map_err(|_| OpenError::Handshake("read failed"))?;
                match op {
                    OP_PING => {
                        conn.write_raw(&encode(OP_PONG, &raw))
                            .await
                            .map_err(|_| OpenError::Handshake("write failed"))?;
                    }
                    OP_CLOSE => return Err(OpenError::Refused(close_code(&decode(&raw)))),
                    OP_FRAME
                        if decode(&raw).get("evt").and_then(Value::as_str) == Some("READY") =>
                    {
                        return Ok(());
                    }
                    _ => {}
                }
            }
        })
        .await
        .unwrap_or(Err(OpenError::Handshake("timeout")));
        if let Err(e) = ready {
            conn.close().await;
            return Err(e);
        }
        let task = tokio::spawn(read_loop(conn.clone(), reader, handler));
        *conn.0.reader.lock().unwrap_or_else(|e| e.into_inner()) = Some(task);
        Ok(conn)
    }

    pub fn id(&self) -> u64 {
        self.0.id
    }

    pub fn is_closed(&self) -> bool {
        *self.0.closed.borrow()
    }

    pub async fn closed(&self) {
        let mut rx = self.0.closed.subscribe();
        let _ = rx.wait_for(|closed| *closed).await;
    }

    async fn write_raw(&self, frame: &[u8]) -> io::Result<()> {
        let mut writer = self.0.writer.lock().await;
        let Some(writer) = writer.as_mut() else {
            return Err(io::ErrorKind::NotConnected.into());
        };
        writer.write_all(frame).await?;
        writer.flush().await
    }

    async fn write_within(&self, frame: &[u8], deadline: Instant) -> Result<(), IpcError> {
        let mut written = false;
        let result = timeout_at(deadline, async {
            let r = self.write_raw(frame).await;
            written = true;
            r
        })
        .await;
        match result {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => {
                self.close().await;
                Err(IpcError::Closed)
            }
            Err(_) => {
                if !written {
                    self.close().await;
                }
                Err(IpcError::Timeout)
            }
        }
    }

    pub async fn request(
        &self,
        cmd: &str,
        args: Value,
        evt: Option<&str>,
        deadline: Duration,
    ) -> Result<Value, IpcError> {
        if self.is_closed() {
            return Err(IpcError::Closed);
        }
        let deadline = Instant::now() + deadline;
        let nonce = nonce();
        let (tx, rx) = oneshot::channel();
        self.0
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(nonce.clone(), tx);
        let mut frame = json!({"cmd": cmd, "args": args, "nonce": nonce});
        if let Some(evt) = evt {
            frame["evt"] = json!(evt);
        }
        let payload = frame.to_string();
        let result = async {
            self.write_within(&encode(OP_FRAME, payload.as_bytes()), deadline)
                .await?;
            match timeout_at(deadline, rx).await {
                Ok(Ok(answer)) => answer,
                Ok(Err(_)) => Err(IpcError::Closed),
                Err(_) => Err(IpcError::Timeout),
            }
        }
        .await;
        self.0
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&nonce);
        result
    }

    fn finish(&self) {
        self.0.closed.send_replace(true);
        let pending: Vec<_> = self
            .0
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain()
            .collect();
        for (_, tx) in pending {
            let _ = tx.send(Err(IpcError::Closed));
        }
    }

    pub async fn close(&self) {
        self.finish();
        if let Some(task) = self
            .0
            .reader
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            task.abort();
        }
        if let Ok(mut writer) = timeout(Duration::from_millis(500), self.0.writer.lock()).await
            && let Some(mut half) = writer.take()
        {
            let _ = timeout(Duration::from_millis(500), half.shutdown()).await;
        }
    }
}

async fn read_loop(conn: Conn, mut reader: ReadHalf<Boxed>, handler: Handler) {
    loop {
        let Ok((op, raw)) = read_frame(&mut reader).await else {
            break;
        };
        match op {
            OP_PING => {
                let pong = conn.clone();
                tokio::spawn(async move {
                    let deadline = Instant::now() + PONG_TIMEOUT;
                    let _ = pong.write_within(&encode(OP_PONG, &raw), deadline).await;
                });
            }
            OP_CLOSE => break,
            OP_FRAME => {
                let message = decode(&raw);
                let nonce = message.get("nonce").and_then(Value::as_str);
                let waiter = nonce.and_then(|n| {
                    conn.0
                        .pending
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(n)
                });
                if let Some(tx) = waiter {
                    let answer = if message.get("evt").and_then(Value::as_str) == Some("ERROR") {
                        Err(IpcError::Rpc(
                            message.pointer("/data/code").and_then(Value::as_i64),
                        ))
                    } else {
                        Ok(message.get("data").cloned().unwrap_or(Value::Null))
                    };
                    let _ = tx.send(answer);
                    continue;
                }
                if message.get("cmd").and_then(Value::as_str) == Some("DISPATCH") {
                    let evt = match message.get("evt") {
                        Some(Value::String(s)) => s.clone(),
                        Some(other) => other.to_string(),
                        None => "None".into(),
                    };
                    let data = message.get("data").cloned().unwrap_or(Value::Null);
                    handler(conn.id(), &evt, data);
                }
            }
            _ => {}
        }
    }
    conn.finish();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_little_endian_op_length_json() {
        let frame = encode(OP_FRAME, b"{}");
        assert_eq!(frame, [1, 0, 0, 0, 2, 0, 0, 0, b'{', b'}']);
    }

    #[tokio::test]
    async fn oversized_frames_are_rejected() {
        let mut data = encode(OP_FRAME, b"");
        data[4..8].copy_from_slice(&((MAX_FRAME as u32) + 1).to_le_bytes());
        let mut reader = &data[..];
        assert!(read_frame(&mut reader).await.is_err());
        let ok = encode(OP_PING, b"[1]");
        let mut reader = &ok[..];
        assert_eq!(
            read_frame(&mut reader).await.unwrap(),
            (OP_PING, b"[1]".to_vec())
        );
    }

    #[test]
    fn nonces_look_like_uuid4() {
        let a = nonce();
        assert_eq!(a.len(), 36);
        assert_eq!(&a[14..15], "4");
        assert_ne!(a, nonce());
    }

    #[cfg(unix)]
    #[test]
    fn unix_paths_follow_the_python_order() {
        let paths = default_paths();
        assert!(paths.len() >= 10);
        assert!(paths.iter().any(|p| p == Path::new("/tmp/discord-ipc-9")));
        if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
            let runtime = PathBuf::from(runtime);
            assert_eq!(paths[0], runtime.join("discord-ipc-0"));
            assert_eq!(
                paths[paths.len() - 1],
                runtime.join("snap.discord").join("discord-ipc-9")
            );
        }
    }
}
