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
    /// Windows' own sounds: always on the default device.
    pub system: bool,
    pub name: String,
    pub volume: f32,
    pub muted: bool,
    /// One per audio session of the app (it may play on several devices).
    volume_ctls: Vec<ISimpleAudioVolume>,
}

impl Session {
    /// Volume and mute now.
    pub fn get(&self) -> Option<(f32, bool)> {
        let c = self.volume_ctls.first()?;
        // SAFETY: COM calls on a live interface.
        unsafe { Some((c.GetMasterVolume().ok()?, c.GetMute().ok()?.as_bool())) }
    }

    pub fn set_volume(&self, v: f32) {
        // SAFETY: COM call on a live interface.
        unsafe {
            for c in &self.volume_ctls {
                let _ = c.SetMasterVolume(v.clamp(0.0, 1.0), std::ptr::null());
            }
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

/// The microphones programs use when nobody chose one: calls take the communications device, everything else the
/// ordinary default. Mostly one and the same.
fn default_mics() -> Vec<IAudioEndpointVolume> {
    let Some(e) = enumerator() else { return vec![] };
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for role in [eCommunications, eConsole] {
        // SAFETY: COM calls on documented interfaces.
        unsafe {
            let Ok(d) = e.GetDefaultAudioEndpoint(eCapture, role) else { continue };
            let id = device_id(&d);
            if !seen.contains(&id)
                && let Ok(v) = d.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)
            {
                seen.push(id);
                out.push(v);
            }
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mic {
    None,
    Muted,
    On,
    /// Windows refused: nobody may believe the microphone is off.
    Failed,
}

/// One press of the microphone key: as long as one microphone is on, it means "off".
fn next_mic_mute(muted: &[bool]) -> bool {
    !muted.iter().all(|m| *m)
}

/// Switches the default microphones off, or on again when all are off. The answer is read back from Windows.
pub fn toggle_mic() -> Mic {
    let mics = default_mics();
    if mics.is_empty() {
        return Mic::None;
    }
    // SAFETY: COM calls.
    let state = || mics.iter().map(|v| unsafe { v.GetMute() }.map(|b| b.as_bool())).collect::<Result<Vec<bool>, _>>();
    let Ok(before) = state() else { return Mic::Failed };
    let mute = next_mic_mute(&before);
    for v in &mics {
        // SAFETY: COM call; checked below.
        unsafe {
            let _ = v.SetMute(mute, std::ptr::null());
        }
    }
    match state() {
        Ok(now) if now.iter().all(|m| *m == mute) => {
            if mute {
                Mic::Muted
            } else {
                Mic::On
            }
        }
        _ => Mic::Failed,
    }
}

/// The volume of one output. It stays with the device it was opened for, also when another one becomes the default.
pub struct Master(IAudioEndpointVolume);

impl Master {
    pub fn open() -> Option<Master> {
        // SAFETY: COM activation of a documented interface.
        unsafe { default_render()?.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None).ok().map(Master) }
    }

    /// Volume (0..1) and mute.
    pub fn get(&self) -> Option<(f32, bool)> {
        // SAFETY: COM calls.
        unsafe { Some((self.0.GetMasterVolumeLevelScalar().ok()?, self.0.GetMute().ok()?.as_bool())) }
    }

    /// Keeps the balance between the channels. False: the device is gone.
    pub fn set(&self, level: f32) -> bool {
        // SAFETY: COM call.
        unsafe { self.0.SetMasterVolumeLevelScalar(level.clamp(0.0, 1.0), std::ptr::null()).is_ok() }
    }

    pub fn set_mute(&self, mute: bool) -> bool {
        // SAFETY: COM call.
        unsafe { self.0.SetMute(mute, std::ptr::null()).is_ok() }
    }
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

/// What the flyout lists: the outputs, which of them is the default, and the processes with a sound session. Cheap enough
/// to compare once a second while the flyout is open.
pub fn list_key() -> Vec<String> {
    let mut key: Vec<String> = vec![default_render().map(|d| device_id(&d)).unwrap_or_default()];
    let mut pids: Vec<u32> = Vec::new();
    // SAFETY: COM enumeration on documented interfaces.
    unsafe {
        let Some(col) = enumerator().and_then(|e| e.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE).ok()) else { return key };
        for d in (0..col.GetCount().unwrap_or(0)).filter_map(|i| col.Item(i).ok()) {
            key.push(device_id(&d));
            let Ok(en) = d.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None).and_then(|m| m.GetSessionEnumerator()) else { continue };
            for ctl in (0..en.GetCount().unwrap_or(0)).filter_map(|i| en.GetSession(i).ok()) {
                if ctl.GetState().is_ok_and(|s| s != AudioSessionStateExpired)
                    && let Ok(c2) = ctl.cast::<IAudioSessionControl2>()
                {
                    pids.push(c2.GetProcessId().unwrap_or(0));
                }
            }
        }
    }
    pids.sort_unstable();
    pids.dedup();
    key.extend(pids.iter().map(u32::to_string));
    key
}

/// Audio sessions on every output, the default one first (one entry per app; its sessions are merged).
pub fn sessions(system_sounds_label: &str) -> Vec<Session> {
    let mut out: Vec<Session> = Vec::new();
    let Some(default) = default_render() else { return out };
    let default_id = device_id(&default);
    add_sessions(&default, true, system_sounds_label, &mut out);
    // SAFETY: COM enumeration.
    unsafe {
        if let Some(col) = enumerator().and_then(|e| e.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE).ok()) {
            for d in (0..col.GetCount().unwrap_or(0)).filter_map(|i| col.Item(i).ok()).filter(|d| device_id(d) != default_id) {
                add_sessions(&d, false, system_sounds_label, &mut out);
            }
        }
    }
    out.sort_by(|a, b| lbf_text::natural_cmp(&a.name, &b.name));
    out
}

fn add_sessions(dev: &IMMDevice, default: bool, system_sounds_label: &str, out: &mut Vec<Session>) {
    // SAFETY: COM calls on documented interfaces.
    unsafe {
        let Ok(mgr) = dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { return };
        let Ok(en) = mgr.GetSessionEnumerator() else { return };
        let n = en.GetCount().unwrap_or(0);
        for i in 0..n {
            let Ok(ctl) = en.GetSession(i) else { continue };
            let Ok(ctl2) = ctl.cast::<IAudioSessionControl2>() else { continue };
            if ctl.GetState().map(|s| s == AudioSessionStateExpired).unwrap_or(true) {
                continue;
            }
            let Ok(vol) = ctl.cast::<ISimpleAudioVolume>() else { continue };
            let pid = ctl2.GetProcessId().unwrap_or(0);
            let system = ctl2.IsSystemSoundsSession() == windows::Win32::Foundation::S_OK;
            if system && !default {
                continue; // every device has one; only the default's is heard
            }
            if let Some(s) = out.iter_mut().find(|s| s.pid == pid) {
                s.volume_ctls.push(vol);
                continue;
            }
            let name = if system { system_sounds_label.to_string() } else { process_name(pid) };
            out.push(Session {
                pid,
                system,
                name,
                volume: vol.GetMasterVolume().unwrap_or(1.0),
                muted: vol.GetMute().map(|b| b.as_bool()).unwrap_or(false),
                volume_ctls: vec![vol],
            });
        }
    }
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

// ---- per-app output (undocumented Windows.Media.Internal.AudioPolicyConfig) --

/// What Settings → Sound → Volume mixer uses for "Output device" of an app. Windows remembers the choice per program.
/// Isolated and feature-detected like the default-device switch: [`routing::available`] is false if it disappears.
pub mod routing {
    #![allow(non_snake_case)]
    use std::ffi::c_void;
    use windows::Win32::Media::Audio::{ERole, eConsole, eMultimedia, eRender};
    use windows::Win32::System::WinRT::RoGetActivationFactory;
    use windows::core::{HRESULT, HSTRING};
    use windows_core::IUnknown;

    /// Both known versions of the interface share one layout: three IInspectable methods, 19 we do not use, then ours.
    macro_rules! policy_factory {
        ($name:ident, $iid:literal) => {
            #[windows_core::interface($iid)]
            unsafe trait $name: IUnknown {
                unsafe fn GetIids(&self) -> HRESULT;
                unsafe fn GetRuntimeClassName(&self) -> HRESULT;
                unsafe fn GetTrustLevel(&self) -> HRESULT;
                unsafe fn add_CtxVolumeChange(&self) -> HRESULT;
                unsafe fn remove_CtxVolumeChanged(&self) -> HRESULT;
                unsafe fn add_RingerVibrateStateChanged(&self) -> HRESULT;
                unsafe fn remove_RingerVibrateStateChange(&self) -> HRESULT;
                unsafe fn SetVolumeGroupGainForId(&self) -> HRESULT;
                unsafe fn GetVolumeGroupGainForId(&self) -> HRESULT;
                unsafe fn GetActiveVolumeGroupForEndpointId(&self) -> HRESULT;
                unsafe fn GetVolumeGroupsForEndpoint(&self) -> HRESULT;
                unsafe fn GetCurrentVolumeContext(&self) -> HRESULT;
                unsafe fn SetVolumeGroupMuteForId(&self) -> HRESULT;
                unsafe fn GetVolumeGroupMuteForId(&self) -> HRESULT;
                unsafe fn SetRingerVibrateState(&self) -> HRESULT;
                unsafe fn GetRingerVibrateState(&self) -> HRESULT;
                unsafe fn SetPreferredChatApplication(&self) -> HRESULT;
                unsafe fn ResetPreferredChatApplication(&self) -> HRESULT;
                unsafe fn GetPreferredChatApplication(&self) -> HRESULT;
                unsafe fn GetCurrentChatApplications(&self) -> HRESULT;
                unsafe fn add_ChatContextChanged(&self) -> HRESULT;
                unsafe fn remove_ChatContextChanged(&self) -> HRESULT;
                unsafe fn SetPersistedDefaultAudioEndpoint(&self, pid: u32, flow: i32, role: i32, id: *mut c_void) -> HRESULT;
                unsafe fn GetPersistedDefaultAudioEndpoint(&self, pid: u32, flow: i32, role: i32, id: *mut *mut c_void) -> HRESULT;
            }
        };
    }
    policy_factory!(IPolicyFactory, "ab3d4648-e242-459f-b02f-541c70306324");
    policy_factory!(IPolicyFactoryOld, "2a59116d-6c4f-45e0-a74f-707e3fef9258");

    enum Factory {
        New(IPolicyFactory),
        Old(IPolicyFactoryOld),
    }

    fn factory() -> Option<Factory> {
        let class = HSTRING::from("Windows.Media.Internal.AudioPolicyConfig");
        // SAFETY: activation by class name; an unknown interface id is refused by the class, not misread.
        unsafe {
            RoGetActivationFactory::<IPolicyFactory>(&class)
                .map(Factory::New)
                .or_else(|_| RoGetActivationFactory::<IPolicyFactoryOld>(&class).map(Factory::Old))
                .ok()
        }
    }

    const PREFIX: &str = r"\\?\SWD#MMDEVAPI#";
    const RENDER: &str = "#{e6327cad-dcec-4949-ae8a-991e976a79d2}";

    fn pack(device_id: &str) -> String {
        format!("{PREFIX}{device_id}{RENDER}")
    }

    fn unpack(s: &str) -> &str {
        let s = s.strip_prefix(PREFIX).unwrap_or(s);
        s.strip_suffix(RENDER).unwrap_or(s)
    }

    /// The devices chosen for the programs of these processes (None: the default device), or None when this Windows
    /// cannot route apps. Takes over 10 ms: call it from a worker thread.
    pub fn outputs_of(pids: &[u32]) -> Option<Vec<Option<String>>> {
        let f = factory()?;
        Some(pids.iter().map(|p| output_of(&f, *p)).collect())
    }

    fn output_of(f: &Factory, pid: u32) -> Option<String> {
        let mut raw: *mut c_void = std::ptr::null_mut();
        // SAFETY: on success the callee hands us an HSTRING, which `HSTRING` owns and frees.
        unsafe {
            let hr = match f {
                Factory::New(f) => f.GetPersistedDefaultAudioEndpoint(pid, eRender.0, eMultimedia.0, &mut raw),
                Factory::Old(f) => f.GetPersistedDefaultAudioEndpoint(pid, eRender.0, eMultimedia.0, &mut raw),
            };
            let s: HSTRING = std::mem::transmute(raw);
            let s = s.to_string_lossy();
            (hr.is_ok() && !s.is_empty()).then(|| unpack(&s).to_string())
        }
    }

    /// Sends the sound of the program of process `pid` to a device; None: back to the default device.
    pub fn set_output(pid: u32, device_id: Option<&str>) -> bool {
        let Some(f) = factory() else { return false };
        let id = device_id.map(|d| HSTRING::from(pack(d))).unwrap_or_default();
        // SAFETY: the HSTRING outlives the calls, which only borrow it (an empty one is null).
        unsafe {
            let raw: *mut c_void = std::mem::transmute_copy(&id);
            let set = |role: ERole| match &f {
                Factory::New(f) => f.SetPersistedDefaultAudioEndpoint(pid, eRender.0, role.0, raw),
                Factory::Old(f) => f.SetPersistedDefaultAudioEndpoint(pid, eRender.0, role.0, raw),
            };
            [eMultimedia, eConsole].into_iter().all(|r| set(r).is_ok())
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn device_ids_round_trip() {
            let id = "{0.0.0.00000000}.{6a4f0b6e-0000-0000-0000-000000000000}";
            assert_eq!(unpack(&pack(id)), id);
            assert_eq!(unpack(id), id);
        }

        /// Reads only: a program nobody routed plays on the default device.
        #[test]
        fn reads_own_route() {
            let _c = lbf_win::com::ComGuard::sta();
            if let Some(v) = outputs_of(&[std::process::id()]) {
                assert_eq!(v, [None]);
            }
        }

        /// Routes this test program (nothing else) to a real device and back:
        /// `cargo test -p lbf-controls routes_itself -- --ignored`
        #[test]
        #[ignore = "writes a per-program Windows setting (for this test program)"]
        fn routes_itself_and_back() {
            let _c = lbf_win::com::ComGuard::sta();
            let me = std::process::id();
            let dev = crate::audio::output_devices().pop().expect("an output device");
            let set = set_output(me, Some(&dev.id));
            let got = outputs_of(&[me]).unwrap().remove(0);
            let reset = set_output(me, None);
            assert!(set && reset);
            assert_eq!(got.map(|s| s.to_lowercase()), Some(dev.id.to_lowercase()));
            assert_eq!(outputs_of(&[me]).unwrap(), [None]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn microphone_key_switches_every_default_microphone_off() {
        assert!(next_mic_mute(&[false]));
        assert!(!next_mic_mute(&[true]));
        // Calls and other programs use different microphones, one is still on: the key means off.
        assert!(next_mic_mute(&[true, false]));
        assert!(next_mic_mute(&[false, true]));
        assert!(!next_mic_mute(&[true, true]));
    }

    /// Reads only.
    #[test]
    fn list_key_is_stable() {
        let _c = lbf_win::com::ComGuard::sta();
        assert_eq!(list_key(), list_key());
    }
}
