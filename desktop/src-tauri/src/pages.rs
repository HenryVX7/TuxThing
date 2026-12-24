use std::io;

const PAGES: [(&str, &str); 2] = [
    (
        "firmware",
        "https://thingify.tools/firmware/P3QZbZIDWnp5m_azQFQqP/Sn_vBLpPfJjic6DZtCj6k",
    ),
    ("terbium", "https://terbium.app"),
];

pub fn address(page: &str) -> Option<&'static str> {
    PAGES
        .iter()
        .find(|(name, _)| *name == page)
        .map(|(_, address)| *address)
}

#[cfg(target_os = "linux")]
const FAILS_WITHIN: std::time::Duration = std::time::Duration::from_secs(1);

#[cfg(target_os = "linux")]
pub fn open(address: &'static str) -> io::Result<()> {
    launch("xdg-open", address, FAILS_WITHIN)
}

#[cfg(target_os = "linux")]
fn launch(program: &'static str, address: &str, wait: std::time::Duration) -> io::Result<()> {
    use std::{
        os::unix::process::CommandExt,
        process::{Command, Stdio},
        sync::mpsc,
    };
    let mut opener = Command::new(program)
        .arg(address)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    let (ended, end) = mpsc::channel();
    std::thread::spawn(move || {
        if let Err(mpsc::SendError(Ok(status))) = ended.send(opener.wait()) {
            if !status.success() {
                eprintln!("{program}: {status}");
            }
        }
    });
    match end.recv_timeout(wait) {
        Ok(Ok(status)) if !status.success() => {
            Err(io::Error::other(format!("{program}: {status}")))
        }
        Ok(Err(error)) => Err(error),
        _ => Ok(()),
    }
}

#[cfg(windows)]
pub fn open(address: &'static str) -> io::Result<()> {
    use std::ptr;
    use windows_sys::{
        core::w,
        Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
    };
    const FAILED_UP_TO: usize = 32;
    let address: Vec<u16> = address.encode_utf16().chain([0]).collect();
    let opened = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            w!("open"),
            address.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if opened as usize > FAILED_UP_TO {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn open(_: &'static str) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_listed_names_have_a_page() {
        for (name, address) in PAGES {
            assert_eq!(super::address(name), Some(address));
            assert!(address.starts_with("https://"), "{address}");
        }
        for other in [
            "",
            "Firmware",
            "https://terbium.app",
            "file:///etc/passwd",
            "firmware ",
        ] {
            assert_eq!(address(other), None, "{other}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_opener_that_fails_at_once_is_an_error_and_a_slow_one_is_not() {
        use std::time::{Duration, Instant};
        let long = Duration::from_secs(20);
        let page = address("terbium").unwrap();
        launch("true", page, long).unwrap();
        assert!(launch("false", page, long).is_err());
        let missing = launch("tuxthing-no-such-opener", page, long).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        let started = Instant::now();
        launch("sleep", "5", Duration::from_millis(50)).unwrap();
        assert!(started.elapsed() < Duration::from_secs(4));
    }
}
