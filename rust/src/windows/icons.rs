use super::{Apartment, Owned, media, stem};
use crate::icons::aumid::{self, Origin};
use crate::icons::bitmap::{self, MAX_SIDE};
use crate::icons::{Finder, GOOD_PNG, Image, MAX_FILE_BYTES};
use bytes::Bytes;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use windows::ApplicationModel::AppInfo;
use windows::Foundation::Size;
use windows::Storage::Streams::IRandomAccessStreamReference;
use windows::Win32::Foundation::{HANDLE, S_OK};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GetDIBits, GetObjectW, HBITMAP, HDC, RGBQUAD,
};
use windows::Win32::Security::{EqualSid, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::{KF_FLAG_DEFAULT, SHDefExtractIconW, SHGetKnownFolderPath};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};
use windows::core::{GUID, HSTRING, Interface};

const SMALL_ICON: u32 = 16;
const MAX_PROCESSES: usize = 8192;
const MAX_TOKEN_BYTES: u32 = 4096;

pub struct AppIcons;

impl Finder for AppIcons {
    fn find(&self, _: &str, app_id: &str, _: &str) -> Option<Image> {
        let mut apartment = Apartment::default();
        apartment.initialize().ok()?;
        find_png(app_id)
            .filter(|data| data.len() as u64 <= MAX_FILE_BYTES && bitmap::is_png(data))
            .map(Image::Png)
    }
}

fn find_png(app_id: &str) -> Option<Bytes> {
    let origin = aumid::origin(app_id);
    if origin == Origin::Packaged
        && let Some(logo) = package_logo(app_id)
    {
        return Some(logo);
    }
    installed_exe(app_id, origin)
        .and_then(|path| exe_icon(&path))
        .or_else(|| {
            let names = aumid::exe_names(app_id, &media::display_name(app_id));
            running_exe(&names).and_then(|path| exe_icon(&path))
        })
}

fn package_logo(app_id: &str) -> Option<Bytes> {
    let side = GOOD_PNG as f32;
    let logo = AppInfo::GetFromAppUserModelId(&HSTRING::from(app_id))
        .and_then(|info| info.DisplayInfo())
        .and_then(|display| {
            display.GetLogo(Size {
                Width: side,
                Height: side,
            })
        })
        .and_then(|logo| logo.cast::<IRandomAccessStreamReference>())
        .ok()?;
    media::read_reference(&logo, MAX_FILE_BYTES)
        .ok()
        .flatten()
        .filter(|data| bitmap::is_png(data))
}

fn installed_exe(app_id: &str, origin: Origin<'_>) -> Option<PathBuf> {
    match origin {
        Origin::Mozilla(_) => media::mozilla_install(app_id)
            .map(|(product, dir)| Path::new(&dir).join(format!("{}.exe", product.to_lowercase()))),
        Origin::KnownFolder(folder, rest) => known_folder(folder).map(|dir| dir.join(rest)),
        Origin::Path(path) => Some(PathBuf::from(path)),
        Origin::Packaged | Origin::Named => None,
    }
}

fn known_folder(folder: u128) -> Option<PathBuf> {
    unsafe {
        let path = SHGetKnownFolderPath(&GUID::from_u128(folder), KF_FLAG_DEFAULT, None).ok()?;
        let text = path.to_string().ok();
        CoTaskMemFree(Some(path.0.cast()));
        text.map(PathBuf::from)
    }
}

struct TokenUserInfo(Vec<u64>);

impl TokenUserInfo {
    fn of(process: HANDLE) -> Option<Self> {
        let mut token = HANDLE::default();
        unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.ok()?;
        let token = Owned(token);
        let mut size = 0;
        let _ = unsafe { GetTokenInformation(token.0, TokenUser, None, 0, &mut size) };
        if size < size_of::<TOKEN_USER>() as u32 || size > MAX_TOKEN_BYTES {
            return None;
        }
        let mut buffer = vec![0u64; (size as usize).div_ceil(size_of::<u64>())];
        unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                Some(buffer.as_mut_ptr().cast()),
                size,
                &mut size,
            )
        }
        .ok()?;
        Some(Self(buffer))
    }

    fn same_user(&self, other: &Self) -> bool {
        unsafe {
            let mine = &*self.0.as_ptr().cast::<TOKEN_USER>();
            let theirs = &*other.0.as_ptr().cast::<TOKEN_USER>();
            EqualSid(mine.User.Sid, theirs.User.Sid).is_ok()
        }
    }
}

fn running_exe(names: &[String]) -> Option<PathBuf> {
    if names.is_empty() {
        return None;
    }
    let me = TokenUserInfo::of(unsafe { GetCurrentProcess() })?;
    let snapshot = Owned(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.ok()?);
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = Vec::new();
    let mut more = unsafe { Process32FirstW(snapshot.0, &mut entry) }.is_ok();
    for _ in 0..MAX_PROCESSES {
        if !more {
            break;
        }
        let file = &entry.szExeFile;
        let len = file.iter().position(|c| *c == 0).unwrap_or(file.len());
        let exe = String::from_utf16_lossy(&file[..len]);
        if let Some(rank) = names
            .iter()
            .position(|n| n.eq_ignore_ascii_case(stem(&exe)))
        {
            found.push((rank, entry.th32ProcessID));
        }
        more = unsafe { Process32NextW(snapshot.0, &mut entry) }.is_ok();
    }
    found.sort_unstable();
    found.into_iter().find_map(|(_, pid)| {
        let process = Owned::process(pid).ok()?;
        let owner = TokenUserInfo::of(process.0)?;
        me.same_user(&owner)
            .then(|| process.image_path().ok())
            .flatten()
            .map(PathBuf::from)
    })
}

fn exe_icon(path: &Path) -> Option<Bytes> {
    if !path.to_str().is_some_and(aumid::is_local_exe) || !path.is_file() {
        return None;
    }
    let mut icon = HICON::default();
    let sizes = GOOD_PNG | (SMALL_ICON << 16);
    let result =
        unsafe { SHDefExtractIconW(&HSTRING::from(path), 0, 0, Some(&mut icon), None, sizes) };
    if result != S_OK || icon.is_invalid() {
        return None;
    }
    let png = icon_png(icon);
    let _ = unsafe { DestroyIcon(icon) };
    png
}

struct Bitmap(HBITMAP);

impl Drop for Bitmap {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { DeleteObject(self.0.into()) };
        }
    }
}

struct MemoryDc(HDC);

impl Drop for MemoryDc {
    fn drop(&mut self) {
        let _ = unsafe { DeleteDC(self.0) };
    }
}

#[repr(C)]
struct BitmapHeader {
    header: BITMAPINFOHEADER,
    colors: [RGBQUAD; 2],
}

fn dimensions(bitmap: &Bitmap) -> Option<(u32, u32)> {
    let mut info = BITMAP::default();
    let read = unsafe {
        GetObjectW(
            bitmap.0.into(),
            size_of::<BITMAP>() as i32,
            Some((&mut info as *mut BITMAP).cast()),
        )
    };
    let width = u32::try_from(info.bmWidth).ok()?;
    let height = u32::try_from(info.bmHeight).ok()?;
    (read != 0 && (1..=MAX_SIDE).contains(&width) && (1..=MAX_SIDE * 2).contains(&height))
        .then_some((width, height))
}

fn bits(dc: &MemoryDc, bitmap: &Bitmap, depth: u16) -> Option<(u32, u32, Vec<u8>)> {
    let (width, height) = dimensions(bitmap)?;
    let stride = match depth {
        1 => bitmap::mask_stride(width),
        _ => width as usize * 4,
    };
    let mut info = BitmapHeader {
        header: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: depth,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        colors: [RGBQUAD::default(); 2],
    };
    let mut data = vec![0u8; stride * height as usize];
    let lines = unsafe {
        GetDIBits(
            dc.0,
            bitmap.0,
            0,
            height,
            Some(data.as_mut_ptr().cast()),
            (&mut info as *mut BitmapHeader).cast::<BITMAPINFO>(),
            DIB_RGB_COLORS,
        )
    };
    (lines == height as i32).then_some((width, height, data))
}

fn icon_png(icon: HICON) -> Option<Bytes> {
    let mut info = ICONINFO::default();
    unsafe { GetIconInfo(icon, &mut info) }.ok()?;
    let color = Bitmap(info.hbmColor);
    let mask = Bitmap(info.hbmMask);
    let dc = MemoryDc(unsafe { CreateCompatibleDC(None) });
    if dc.0.is_invalid() {
        return None;
    }
    let (width, height, rgba) = if color.0.is_invalid() {
        let (width, double_height, raw) = bits(&dc, &mask, 1)?;
        let (height, bgra, and) = bitmap::monochrome(width, double_height, &raw)?;
        (
            width,
            height,
            bitmap::rgba(width, height, &bgra, Some(and))?,
        )
    } else {
        let (width, height, bgra) = bits(&dc, &color, 32)?;
        let and = bits(&dc, &mask, 1)
            .filter(|(w, h, _)| (*w, *h) == (width, height))
            .map(|(_, _, raw)| raw);
        (
            width,
            height,
            bitmap::rgba(width, height, &bgra, and.as_deref())?,
        )
    };
    bitmap::encode_png(width, height, &rgba).map(Bytes::from)
}
