mod icons;
mod media;
mod sound;

pub use icons::AppIcons;
pub use media::Media;
pub use sound::Sound;

use crate::icons::aumid::stem;
use std::marker::PhantomData;
use std::rc::Rc;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::core::PWSTR;

const MAX_IMAGE_PATH: usize = 1024;

#[derive(Default)]
struct Apartment {
    initialized: bool,
    thread_bound: PhantomData<Rc<()>>,
}

impl Apartment {
    fn initialize(&mut self) -> anyhow::Result<()> {
        if !self.initialized {
            unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
            self.initialized = true;
        }
        Ok(())
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.initialized {
            unsafe { RoUninitialize() };
        }
    }
}

struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

impl Owned {
    fn process(pid: u32) -> windows::core::Result<Self> {
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).map(Self) }
    }

    fn image_path(&self) -> windows::core::Result<String> {
        let mut path = [0u16; MAX_IMAGE_PATH];
        let mut size = path.len() as u32;
        unsafe {
            QueryFullProcessImageNameW(
                self.0,
                PROCESS_NAME_WIN32,
                PWSTR(path.as_mut_ptr()),
                &mut size,
            )?
        };
        Ok(String::from_utf16_lossy(&path[..size as usize]))
    }
}
