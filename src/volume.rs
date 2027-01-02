//! Speaker volume of this PC or laptop, so that a phone can show and set it with a slider.

use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct VolumeStatus {
    /// 0 to 100.
    pub level: u8,
    pub muted: bool,
}

#[cfg(target_os = "windows")]
mod os {
    use super::VolumeStatus;
    use anyhow::Result;
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eMultimedia, eRender};
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    };

    fn speaker() -> Result<IAudioEndpointVolume> {
        // SAFETY: plain COM calls; the thread is set up for COM first, and doing that again is fine.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = devices.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
            Ok(device.Activate(CLSCTX_ALL, None)?)
        }
    }

    pub fn get() -> Result<VolumeStatus> {
        let speaker = speaker()?;
        // SAFETY: `speaker` is a live interface.
        unsafe {
            Ok(VolumeStatus {
                level: (speaker.GetMasterVolumeLevelScalar()? * 100.0).round() as u8,
                muted: speaker.GetMute()?.as_bool(),
            })
        }
    }

    pub fn set(level: u8) -> Result<()> {
        let speaker = speaker()?;
        // SAFETY: `speaker` is a live interface, and no event context is passed.
        unsafe {
            speaker.SetMasterVolumeLevelScalar(f32::from(level) / 100.0, std::ptr::null())?;
            if level > 0 {
                speaker.SetMute(false, std::ptr::null())?;
            }
        }
        Ok(())
    }
}

#[cfg(not(target_os = "windows"))]
mod os {
    use super::{VolumeStatus, parse_wpctl};
    use anyhow::{Context, Result, anyhow};

    const SPEAKER: &str = "@DEFAULT_AUDIO_SINK@";

    fn wpctl(args: &[&str]) -> Result<String> {
        let out = std::process::Command::new("wpctl")
            .args(args)
            .output()
            .context("failed to run `wpctl`")?;
        if !out.status.success() {
            return Err(anyhow!("`wpctl` exited with {}", out.status));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    pub fn get() -> Result<VolumeStatus> {
        let text = wpctl(&["get-volume", SPEAKER])?;
        parse_wpctl(&text).ok_or_else(|| anyhow!("unexpected answer from `wpctl`: {text}"))
    }

    pub fn set(level: u8) -> Result<()> {
        wpctl(&["set-volume", SPEAKER, &format!("{level}%")])?;
        if level > 0 {
            wpctl(&["set-mute", SPEAKER, "0"])?;
        }
        Ok(())
    }
}

/// `Volume: 0.45` or `Volume: 0.45 [MUTED]`. It can go over 1.0, which the slider can't show.
#[cfg(any(test, not(target_os = "windows")))]
fn parse_wpctl(text: &str) -> Option<VolumeStatus> {
    let rest = text.trim().strip_prefix("Volume:")?;
    let level: f32 = rest.split_whitespace().next()?.parse().ok()?;
    Some(VolumeStatus {
        level: (level * 100.0).round().clamp(0.0, 100.0) as u8,
        muted: rest.contains("[MUTED]"),
    })
}

/// Blocks.
pub fn get() -> Result<VolumeStatus> {
    os::get()
}

/// Blocks. Anything above 0 also turns the sound back on.
pub fn set(level: u8) -> Result<()> {
    os::set(level.min(100))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_wpctl_reads_level_and_mute() {
        let status = |level, muted| Some(VolumeStatus { level, muted });
        assert_eq!(parse_wpctl("Volume: 0.45\n"), status(45, false));
        assert_eq!(parse_wpctl("Volume: 0.45 [MUTED]\n"), status(45, true));
        assert_eq!(parse_wpctl("Volume: 1.30"), status(100, false));
        assert_eq!(parse_wpctl("no sink"), None);
    }
}