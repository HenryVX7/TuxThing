use super::{Apartment, Owned, stem};
use crate::model::{Audio, AudioAction, AudioPrefs, Input, Player};
use anyhow::{Context, Result};
use std::ptr::null;
use windows::Win32::{
    Foundation::{PROPERTYKEY, S_OK},
    Media::Audio::{
        AudioSessionStateActive, AudioSessionStateExpired, DEVICE_STATE_ACTIVE,
        Endpoints::IAudioEndpointVolume, IAudioSessionControl2, IAudioSessionManager2, IMMDevice,
        IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator, eCapture, eConsole,
        eMultimedia, eRender,
    },
    System::Com::{
        CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ,
        StructuredStorage::PropVariantToStringAlloc,
    },
};
use windows::core::{GUID, Interface, PWSTR};

const FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 14,
};

#[derive(Default)]
pub struct Sound {
    apartment: Apartment,
}

fn take_string(value: PWSTR) -> String {
    if value.is_null() {
        return String::new();
    }
    unsafe {
        let text = value.to_string().unwrap_or_default();
        CoTaskMemFree(Some(value.0.cast()));
        text
    }
}

fn friendly_name(device: &IMMDevice) -> String {
    unsafe {
        device
            .OpenPropertyStore(STGM_READ)
            .and_then(|store| store.GetValue(&FRIENDLY_NAME))
            .and_then(|value| PropVariantToStringAlloc(&value))
            .map(take_string)
            .unwrap_or_default()
    }
}

fn device_id(device: &IMMDevice) -> String {
    unsafe { device.GetId().map(take_string).unwrap_or_default() }
}

fn captures(devices: &IMMDeviceEnumerator) -> Result<Vec<IMMDevice>> {
    unsafe {
        let collection = devices.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
        (0..collection.GetCount()?)
            .map(|index| Ok(collection.Item(index)?))
            .collect()
    }
}

fn chosen_capture(devices: &IMMDeviceEnumerator, prefs: &AudioPrefs) -> Result<IMMDevice> {
    if prefs.mic_match.trim().is_empty() {
        return Ok(unsafe { devices.GetDefaultAudioEndpoint(eCapture, eConsole)? });
    }
    captures(devices)?
        .into_iter()
        .find(|device| prefs.mic_matches([friendly_name(device).as_str()]))
        .context("selected input unavailable")
}

fn microphone(
    devices: &IMMDeviceEnumerator,
    prefs: &AudioPrefs,
    toggle: bool,
) -> Result<(String, bool)> {
    let device = chosen_capture(devices, prefs)?;
    unsafe {
        let volume: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None)?;
        if toggle {
            volume.SetMute(!volume.GetMute()?.as_bool(), null())?;
        }
        Ok((friendly_name(&device), volume.GetMute()?.as_bool()))
    }
}

fn process_name(pid: u32) -> Result<String> {
    Ok(stem(&Owned::process(pid)?.image_path()?).to_lowercase())
}

fn identifier_exe(identifier: &str) -> Option<String> {
    let identifier = identifier.to_lowercase();
    let path = identifier.split("%b").find(|part| part.ends_with(".exe"))?;
    let name = stem(path.rsplit('|').next()?);
    (!name.is_empty()).then(|| name.to_owned())
}

fn executable(session: &IAudioSessionControl2) -> Option<String> {
    unsafe {
        session
            .GetSessionIdentifier()
            .ok()
            .map(take_string)
            .and_then(|id| identifier_exe(&id))
            .or_else(|| {
                let pid = session.GetProcessId().ok().filter(|pid| *pid != 0)?;
                process_name(pid).ok()
            })
    }
}

fn app_names(player: &Player) -> Vec<String> {
    let id = player.id.strip_prefix("smtc:").unwrap_or(&player.id);
    let id = id
        .rsplit_once('#')
        .filter(|(_, n)| n.parse::<u32>().is_ok())
        .map_or(id, |(base, _)| base);
    let mut names = vec![stem(id).to_lowercase()];
    if let Some((family, app)) = id.split_once('!') {
        let family = family.split_once('_').map_or(family, |(name, _)| name);
        names.push(family.to_lowercase());
        for name in [family, app] {
            if let Some((_, last)) = name.rsplit_once('.') {
                names.push(last.to_lowercase());
            }
        }
    }
    names
}

fn matches_name(name: &str, candidate: &str) -> bool {
    if name.is_empty() || candidate.is_empty() || candidate == "app" || candidate == "unknown" {
        return false;
    }
    if name == candidate {
        return true;
    }
    let (short, long) = if name.len() < candidate.len() {
        (name, candidate)
    } else {
        (candidate, name)
    };
    short.len() >= 3
        && long.match_indices(short).any(|(i, _)| {
            !long[..i].ends_with(char::is_alphanumeric)
                && !long[i + short.len()..].starts_with(char::is_alphanumeric)
        })
}

fn app_volumes(device: &IMMDevice, player: &Player) -> Result<Vec<ISimpleAudioVolume>> {
    let names = app_names(player);
    let identity = player.name.to_lowercase();
    let mut matches = Vec::new();
    unsafe {
        let manager: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None)?;
        let sessions = manager.GetSessionEnumerator()?;
        for index in 0..sessions.GetCount()? {
            let Ok(session) = sessions
                .GetSession(index)
                .and_then(|s| s.cast::<IAudioSessionControl2>())
            else {
                continue;
            };
            let Ok(state) = session.GetState() else {
                continue;
            };
            if state == AudioSessionStateExpired || session.IsSystemSoundsSession() == S_OK {
                continue;
            }
            let Some(exe) = executable(&session) else {
                continue;
            };
            let display = session
                .GetDisplayName()
                .map(take_string)
                .unwrap_or_default()
                .to_lowercase();
            let matches_app = |name: &str| {
                matches_name(&exe, name)
                    || (!display.starts_with('@') && matches_name(&display, name))
            };
            let by_id = names.iter().any(|name| matches_app(name));
            if (by_id || matches_app(&identity))
                && let Ok(volume) = session.cast::<ISimpleAudioVolume>()
            {
                matches.push((by_id, state == AudioSessionStateActive, volume));
            }
        }
    }
    if matches.iter().any(|m| m.0) {
        matches.retain(|m| m.0);
    }
    matches.sort_by_key(|m| !m.1);
    Ok(matches.into_iter().map(|(_, _, volume)| volume).collect())
}

fn percent(scalar: f32) -> u8 {
    (scalar * 100.0).round().clamp(0.0, 100.0) as u8
}

fn step(scalar: f32, delta: i32) -> f32 {
    i32::from(percent(scalar))
        .saturating_add(delta)
        .clamp(0, 100) as f32
        / 100.0
}

fn output(
    device: &IMMDevice,
    player: Option<&Player>,
    action: Option<AudioAction>,
) -> Result<Audio> {
    if let Some(player) = player {
        let volumes = app_volumes(device, player)?;
        if let Some(primary) = volumes.first() {
            unsafe {
                match action {
                    Some(AudioAction::Step(delta)) if delta != 0 => {
                        let scalar = step(primary.GetMasterVolume()?, delta);
                        let unmute = delta > 0 && primary.GetMute()?.as_bool();
                        for volume in &volumes {
                            if unmute {
                                volume.SetMute(false, null())?;
                            }
                            volume.SetMasterVolume(scalar, null())?;
                        }
                    }
                    Some(AudioAction::ToggleMute) => {
                        let muted = !primary.GetMute()?.as_bool();
                        for volume in &volumes {
                            volume.SetMute(muted, null())?;
                        }
                    }
                    _ => {}
                }
                return Ok(Audio {
                    level: percent(primary.GetMasterVolume()?),
                    muted: primary.GetMute()?.as_bool(),
                    player_id: Some(player.id.clone()),
                    ..Default::default()
                });
            }
        }
    }
    unsafe {
        let volume: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None)?;
        match action {
            Some(AudioAction::Step(delta)) if delta != 0 => {
                if delta > 0 && volume.GetMute()?.as_bool() {
                    volume.SetMute(false, null())?;
                }
                volume.SetMasterVolumeLevelScalar(
                    step(volume.GetMasterVolumeLevelScalar()?, delta),
                    null(),
                )?;
            }
            Some(AudioAction::ToggleMute) => {
                volume.SetMute(!volume.GetMute()?.as_bool(), null())?
            }
            _ => {}
        }
        Ok(Audio {
            level: percent(volume.GetMasterVolumeLevelScalar()?),
            muted: volume.GetMute()?.as_bool(),
            ..Default::default()
        })
    }
}

impl Sound {
    fn devices(&mut self) -> Result<IMMDeviceEnumerator> {
        self.apartment.initialize()?;
        Ok(unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? })
    }

    pub fn audio(
        &mut self,
        player: Option<&Player>,
        action: Option<AudioAction>,
        prefs: &AudioPrefs,
    ) -> Result<Audio> {
        let devices = self.devices()?;
        let toggle = action == Some(AudioAction::ToggleMic);
        let mic = microphone(&devices, prefs, toggle);
        let render = unsafe { devices.GetDefaultAudioEndpoint(eRender, eMultimedia) };
        let mut audio = match render {
            Ok(device) => match output(&device, prefs.knob_player(player), action) {
                Err(_) if toggle => Audio::default(),
                result => result?,
            },
            Err(_) if toggle || action.is_none() => Audio::default(),
            Err(error) => return Err(error.into()),
        };
        match mic {
            Ok((name, muted)) => {
                audio.mic_present = true;
                audio.mic_name = name;
                audio.mic_muted = muted;
            }
            Err(error) if toggle => return Err(error).context("microphone unavailable"),
            Err(_) => audio.mic_name = prefs.mic_match.trim().to_owned(),
        }
        Ok(audio)
    }

    pub fn inputs(&mut self) -> Result<Vec<Input>> {
        let devices = self.devices()?;
        let default = unsafe { devices.GetDefaultAudioEndpoint(eCapture, eConsole) }
            .map(|device| device_id(&device))
            .unwrap_or_default();
        Ok(captures(&devices)?
            .iter()
            .map(|device| {
                let name = device_id(device);
                let muted = unsafe {
                    device
                        .Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)
                        .and_then(|volume| volume.GetMute())
                        .is_ok_and(|muted| muted.as_bool())
                };
                Input {
                    is_default: !name.is_empty() && name == default,
                    description: friendly_name(device),
                    name,
                    muted,
                }
            })
            .collect())
    }
}
