// SPDX-License-Identifier: MIT
//! Core Audio: default output volume/mute, output devices, per-app sessions,
//! and switching the default device.
//!
//! Switching uses the undocumented `IPolicyConfig` interface (the same one
//! EarTrumpet, SoundSwitch and the Windows sound settings use). It is isolated
//! here; if it ever disappears, switching fails gracefully and everything else works.

use std::ffi::c_void;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::core::Interface;

#[derive(Debug, Clone, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

pub struct Session {
    pub pid: u32,
    pub name: String,
    pub volume: f32,
    pub muted: bool,
    volume_ctl: ISimpleAudioVolume,
}

impl Session {
    pub fn set_volume(&self, v: f32) {
        // SAFETY: COM call on a live interface.
        unsafe {
            let _ = self.volume_ctl.SetMasterVolume(v.clamp(0.0, 1.0), std::ptr::null());
        }
    }
}

fn enumerator() -> Option<IMMDeviceEnumerator> {
    // SAFETY: COM is initialised on the calling thread.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok() }
}

fn default_render() -> Option<IMMDevice> {
    // SAFETY: COM call.
    unsafe { enumerator()?.GetDefaultAudioEndpoint(eRender, eMultimedia).ok() }
}

/// The default microphone's volume control (communications role: what calls use).
fn capture_volume() -> Option<IAudioEndpointVolume> {
    // SAFETY: COM calls on documented interfaces.
    unsafe { enumerator()?.GetDefaultAudioEndpoint(eCapture, eCommunications).ok()?.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None).ok() }
}

/// Whether the default microphone is muted (None: no microphone).
pub fn mic_muted() -> Option<bool> {
    let v = capture_volume()?;
    // SAFETY: COM call.
    unsafe { v.GetMute().ok().map(|b| b.as_bool()) }
}

pub fn set_mic_muted(mute: bool) -> bool {
    let Some(v) = capture_volume() else { return false };
    // SAFETY: COM call.
    unsafe { v.SetMute(mute, std::ptr::null()).is_ok() }
}

fn endpoint_volume() -> Option<IAudioEndpointVolume> {
    // SAFETY: COM activation of a documented interface.
    unsafe { default_render()?.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None).ok() }
}

fn device_id(d: &IMMDevice) -> String {
    // SAFETY: GetId returns a CoTaskMem string we free.
    unsafe {
        match d.GetId() {
            Ok(p) => {
                let s = lbf_win::from_wide_ptr(p.0);
                CoTaskMemFree(Some(p.0 as *const c_void));
                s
            }
            Err(_) => String::new(),
        }
    }
}

fn device_name(d: &IMMDevice) -> String {
    // SAFETY: property store read; PROPVARIANT string converted by the windows crate.
    unsafe { d.OpenPropertyStore(STGM_READ).and_then(|s| s.GetValue(&PKEY_Device_FriendlyName)).map(|v| v.to_string()).unwrap_or_default() }
}

/// Master volume (0..1) and mute of the default output.
pub fn master() -> Option<(f32, bool)> {
    let v = endpoint_volume()?;
    // SAFETY: COM calls.
    unsafe { Some((v.GetMasterVolumeLevelScalar().ok()?, v.GetMute().ok()?.as_bool())) }
}

pub fn set_master(level: f32) {
    if let Some(v) = endpoint_volume() {
        // SAFETY: COM call.
        unsafe {
            let _ = v.SetMasterVolumeLevelScalar(level.clamp(0.0, 1.0), std::ptr::null());
        }
    }
}

pub fn set_mute(mute: bool) {
    if let Some(v) = endpoint_volume() {
        // SAFETY: COM call.
        unsafe {
            let _ = v.SetMute(mute, std::ptr::null());
        }
    }
}

/// Active output devices, default first-flagged.
pub fn output_devices() -> Vec<Device> {
    let Some(e) = enumerator() else { return vec![] };
    let default_id = default_render().map(|d| device_id(&d)).unwrap_or_default();
    let mut out = Vec::new();
    // SAFETY: COM enumeration.
    unsafe {
        let Ok(col) = e.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else { return out };
        let n = col.GetCount().unwrap_or(0);
        for i in 0..n {
            if let Ok(d) = col.Item(i) {
                let id = device_id(&d);
                out.push(Device { is_default: id == default_id, name: device_name(&d), id });
            }
        }
    }
    out
}

fn process_name(pid: u32) -> String {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
    // SAFETY: query-only handle, closed below.
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return format!("PID {pid}") };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return format!("PID {pid}");
        }
        let path = std::path::PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]));
        lbf_win::fileinfo::version_string(&path, "FileDescription")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default())
    }
}

/// Audio sessions on the default output (one per app; same-app sessions merged).
pub fn sessions(system_sounds_label: &str) -> Vec<Session> {
    let mut out: Vec<Session> = Vec::new();
    let Some(dev) = default_render() else { return out };
    // SAFETY: COM calls on documented interfaces.
    unsafe {
        let Ok(mgr) = dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { return out };
        let Ok(en) = mgr.GetSessionEnumerator() else { return out };
        let n = en.GetCount().unwrap_or(0);
        for i in 0..n {
            let Ok(ctl) = en.GetSession(i) else { continue };
            let Ok(ctl2) = ctl.cast::<IAudioSessionControl2>() else { continue };
            if ctl.GetState().map(|s| s == AudioSessionStateExpired).unwrap_or(true) {
                continue;
            }
            let Ok(vol) = ctl.cast::<ISimpleAudioVolume>() else { continue };
            let pid = ctl2.GetProcessId().unwrap_or(0);
            if out.iter().any(|s| s.pid == pid) {
                continue;
            }
            let system = ctl2.IsSystemSoundsSession() == windows::Win32::Foundation::S_OK;
            let name = if system { system_sounds_label.to_string() } else { process_name(pid) };
            out.push(Session {
                pid,
                name,
                volume: vol.GetMasterVolume().unwrap_or(1.0),
                muted: vol.GetMute().map(|b| b.as_bool()).unwrap_or(false),
                volume_ctl: vol,
            });
        }
    }
    out.sort_by(|a, b| lbf_text::natural_cmp(&a.name, &b.name));
    out
}

// ---- default device switching (undocumented IPolicyConfig) ------------------

mod policy {
    #![allow(non_snake_case)]
    use std::ffi::c_void;
    use windows::Win32::Media::Audio::{eCommunications, eConsole, eMultimedia};
    use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
    use windows::core::GUID;
    use windows::core::{HRESULT, PCWSTR};
    use windows_core::IUnknown;

    #[windows_core::interface("f8679f50-850a-41cf-9c72-430f290290c8")]
    pub unsafe trait IPolicyConfig: IUnknown {
        unsafe fn GetMixFormat(&self, id: PCWSTR, format: *mut *mut c_void) -> HRESULT;
        unsafe fn GetDeviceFormat(&self, id: PCWSTR, default: i32, format: *mut *mut c_void) -> HRESULT;
        unsafe fn ResetDeviceFormat(&self, id: PCWSTR) -> HRESULT;
        unsafe fn SetDeviceFormat(&self, id: PCWSTR, endpoint: *mut c_void, mix: *mut c_void) -> HRESULT;
        unsafe fn GetProcessingPeriod(&self, id: PCWSTR, default: i32, default_period: *mut i64, min_period: *mut i64) -> HRESULT;
        unsafe fn SetProcessingPeriod(&self, id: PCWSTR, period: *mut i64) -> HRESULT;
        unsafe fn GetShareMode(&self, id: PCWSTR, mode: *mut c_void) -> HRESULT;
        unsafe fn SetShareMode(&self, id: PCWSTR, mode: *mut c_void) -> HRESULT;
        unsafe fn GetPropertyValue(&self, id: PCWSTR, key: *const c_void, value: *mut c_void) -> HRESULT;
        unsafe fn SetPropertyValue(&self, id: PCWSTR, key: *const c_void, value: *mut c_void) -> HRESULT;
        unsafe fn SetDefaultEndpoint(&self, id: PCWSTR, role: i32) -> HRESULT;
        unsafe fn SetEndpointVisibility(&self, id: PCWSTR, visible: i32) -> HRESULT;
    }

    const CLSID_POLICY_CONFIG_CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

    /// Makes `device_id` the default output for all roles (console, multimedia, communications).
    pub fn set_default_output(device_id: &str) -> bool {
        let id = lbf_win::wide(device_id);
        // SAFETY: COM creation and calls with a NUL-terminated id.
        unsafe {
            let Ok(p) = CoCreateInstance::<_, IPolicyConfig>(&CLSID_POLICY_CONFIG_CLIENT, None, CLSCTX_ALL) else { return false };
            [eConsole, eMultimedia, eCommunications].iter().all(|r| p.SetDefaultEndpoint(PCWSTR(id.as_ptr()), r.0).is_ok())
        }
    }
}
pub use policy::set_default_output;
