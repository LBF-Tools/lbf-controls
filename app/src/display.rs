// SPDX-License-Identifier: MIT
//! Monitor brightness over DDC/CI (external monitors) via the documented
//! high-level monitor configuration API (dxva2). DDC/CI is slow (tens of ms per
//! call), so everything runs on the thread of a [`Worker`].

use lbf_ui::UiHandle;
use std::sync::mpsc::{Receiver, Sender, channel};
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::{HANDLE, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{DISPLAY_DEVICEW, EnumDisplayDevicesW, EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW};
use windows::Win32::UI::WindowsAndMessaging::EDD_GET_DEVICE_INTERFACE_NAME;
use windows::core::{BOOL, PCWSTR};

#[derive(Debug, Clone, PartialEq)]
pub struct Monitor {
    /// Which monitor this is, also after others were plugged in or out (its device path, not its place in the list).
    pub key: String,
    pub name: String,
    /// Brightness in percent of what the monitor can do.
    pub level: u32,
}

/// Monitors count from any `min` to any `max` (0–100, 0–255, 20–80 …); people think in percent.
fn to_percent(v: u32, min: u32, max: u32) -> u32 {
    let (v, range) = (v.clamp(min, max) - min, (max - min).max(1));
    ((v as u64 * 100 + range as u64 / 2) / range as u64) as u32
}

fn from_percent(p: u32, min: u32, max: u32) -> u32 {
    min + ((p.min(100) as u64 * (max - min) as u64 + 50) / 100) as u32
}

struct Physical {
    key: String,
    handle: PHYSICAL_MONITOR,
}

/// The device paths of the monitors that show one part of the desktop (several when they show the same picture).
fn device_paths(h: HMONITOR) -> Vec<String> {
    let mut mi = MONITORINFOEXW::default();
    mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    let mut out = Vec::new();
    // SAFETY: structures with their sizes set; the device name is NUL-terminated.
    unsafe {
        if !GetMonitorInfoW(h, &mut mi as *mut _ as *mut MONITORINFO).as_bool() {
            return out;
        }
        for i in 0.. {
            let mut d = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
            if !EnumDisplayDevicesW(PCWSTR(mi.szDevice.as_ptr()), i, &mut d, EDD_GET_DEVICE_INTERFACE_NAME).as_bool() {
                break;
            }
            // 1: DISPLAY_DEVICE_ACTIVE — Windows also lists monitors that were connected earlier.
            if d.StateFlags.0 & 1 != 0 {
                out.push(lbf_win::from_wide(&d.DeviceID));
            }
        }
    }
    out
}

fn physical_monitors() -> Vec<Physical> {
    unsafe extern "system" fn cb(h: HMONITOR, _dc: HDC, _r: *mut RECT, l: LPARAM) -> BOOL {
        // SAFETY: l points to the Vec owned by `physical_monitors` during enumeration.
        unsafe {
            let v = &mut *(l.0 as *mut Vec<Physical>);
            let mut n = 0u32;
            if GetNumberOfPhysicalMonitorsFromHMONITOR(h, &mut n).is_ok() && n > 0 {
                let mut arr = vec![PHYSICAL_MONITOR::default(); n as usize];
                if GetPhysicalMonitorsFromHMONITOR(h, &mut arr).is_ok() {
                    let paths = device_paths(h);
                    for (i, handle) in arr.into_iter().enumerate() {
                        let key = paths.get(i).cloned().unwrap_or_else(|| format!("{}|{i}", paths.first().map_or("", |p| p)));
                        v.push(Physical { key, handle });
                    }
                }
            }
        }
        true.into()
    }
    let mut v: Vec<Physical> = Vec::new();
    // SAFETY: callback only touches `v`.
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

fn close(v: Vec<Physical>) {
    let handles: Vec<PHYSICAL_MONITOR> = v.into_iter().map(|p| p.handle).collect();
    // SAFETY: handles came from GetPhysicalMonitorsFromHMONITOR.
    unsafe {
        let _ = DestroyPhysicalMonitors(&handles);
    }
}

/// Minimum, current and maximum brightness. Monitors now and then miss a question, so ask twice.
fn range(p: &Physical) -> Option<(u32, u32, u32)> {
    (0..2).find_map(|_| {
        let (mut min, mut cur, mut max) = (0u32, 0u32, 0u32);
        // SAFETY: valid physical monitor handle.
        let ok = unsafe { GetMonitorBrightness(HANDLE(p.handle.hPhysicalMonitor.0), &mut min, &mut cur, &mut max) } != 0;
        (ok && max > min).then_some((min, cur, max))
    })
}

/// Monitors that answer DDC/CI brightness queries.
fn monitors() -> Vec<Monitor> {
    let phys = physical_monitors();
    let mut out = Vec::new();
    for p in &phys {
        if let Some((min, cur, max)) = range(p) {
            let desc = p.handle.szPhysicalMonitorDescription; // copy out of the packed struct
            out.push(Monitor { key: p.key.clone(), name: lbf_win::from_wide(&desc), level: to_percent(cur, min, max) });
        }
    }
    close(phys);
    out
}

fn set_brightness(key: &str, percent: u32) -> bool {
    let phys = physical_monitors();
    let ok = phys.iter().find(|p| p.key == key).is_some_and(|p| {
        let Some((min, _, max)) = range(p) else { return false };
        // SAFETY: valid physical monitor handle.
        (0..2).any(|_| unsafe { SetMonitorBrightness(HANDLE(p.handle.hPhysicalMonitor.0), from_percent(percent, min, max)) } != 0)
    });
    close(phys);
    ok
}

// ---- built-in panels (laptops) via WMI root\WMI ------------------------------

mod wmi {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, CoCreateInstance, CoSetProxyBlanket, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE,
    };
    use windows::Win32::System::Variant::{VARIANT, VT_I4, VT_UI1};
    use windows::Win32::System::Wmi::*;
    use windows::core::{BSTR, w};

    const RPC_C_AUTHN_WINNT: u32 = 10;
    const RPC_C_AUTHZ_NONE: u32 = 0;

    fn services() -> Option<IWbemServices> {
        // SAFETY: COM is initialised on the calling thread; documented WMI client sequence.
        unsafe {
            let loc: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER).ok()?;
            let svc = loc.ConnectServer(&BSTR::from(r"ROOT\WMI"), &BSTR::new(), &BSTR::new(), &BSTR::new(), 0, &BSTR::new(), None).ok()?;
            CoSetProxyBlanket(&svc, RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE, None, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE, None, EOAC_NONE).ok()?;
            Some(svc)
        }
    }

    fn first(svc: &IWbemServices, query: &str) -> Option<IWbemClassObject> {
        // SAFETY: COM calls; enumerator returns at most one object here.
        unsafe {
            let e = svc.ExecQuery(&BSTR::from("WQL"), &BSTR::from(query), WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY, None).ok()?;
            let mut objs = [None];
            let mut n = 0u32;
            let _ = e.Next(WBEM_INFINITE, &mut objs, &mut n);
            objs[0].take()
        }
    }

    fn var_i4(v: i32) -> VARIANT {
        let mut var = VARIANT::default();
        // SAFETY: writing the active union member together with its type tag.
        unsafe {
            let inner = &mut *var.Anonymous.Anonymous;
            inner.vt = VT_I4;
            inner.Anonymous.lVal = v;
        }
        var
    }

    fn var_u1(v: u8) -> VARIANT {
        let mut var = VARIANT::default();
        // SAFETY: as above.
        unsafe {
            let inner = &mut *var.Anonymous.Anonymous;
            inner.vt = VT_UI1;
            inner.Anonymous.bVal = v;
        }
        var
    }

    /// Current brightness (0–100) of the built-in panel, if the system exposes one.
    pub fn brightness() -> Option<u32> {
        let svc = services()?;
        let obj = first(&svc, "SELECT CurrentBrightness FROM WmiMonitorBrightness WHERE Active=TRUE")?;
        let mut v = VARIANT::default();
        // SAFETY: property read into a VARIANT we own.
        unsafe { obj.Get(w!("CurrentBrightness"), 0, &mut v, None, None).ok()? };
        // CIM uint8 arrives as VT_UI1; the windows crate converts via i32/u32 helpers.
        u32::try_from(&v).ok().or_else(|| i32::try_from(&v).ok().map(|x| x as u32)).or_else(|| {
            // SAFETY: reading the byte member when vt == VT_UI1.
            unsafe { (v.Anonymous.Anonymous.vt == VT_UI1).then(|| v.Anonymous.Anonymous.Anonymous.bVal as u32) }
        })
    }

    /// Sets the built-in panel's brightness (0–100).
    pub fn set_brightness(level: u32) -> bool {
        let Some(svc) = services() else { return false };
        let Some(inst) = first(&svc, "SELECT * FROM WmiMonitorBrightnessMethods WHERE Active=TRUE") else { return false };
        // SAFETY: documented WMI method-call sequence with owned VARIANTs.
        unsafe {
            let mut path = VARIANT::default();
            if inst.Get(w!("__PATH"), 0, &mut path, None, None).is_err() {
                return false;
            }
            let Ok(path) = BSTR::try_from(&path) else { return false };
            let mut class = None;
            if svc.GetObject(&BSTR::from("WmiMonitorBrightnessMethods"), WBEM_FLAG_RETURN_WBEM_COMPLETE, None, Some(&mut class), None).is_err() {
                return false;
            }
            let Some(class) = class else { return false };
            let mut sig = None;
            if class.GetMethod(w!("WmiSetBrightness"), 0, &mut sig, std::ptr::null_mut()).is_err() {
                return false;
            }
            let Some(params) = sig.and_then(|s| s.SpawnInstance(0).ok()) else { return false };
            let _ = params.Put(w!("Timeout"), 0, &var_i4(0), 0);
            let _ = params.Put(w!("Brightness"), 0, &var_u1(level.min(100) as u8), 0);
            svc.ExecMethod(&path, &BSTR::from("WmiSetBrightness"), WBEM_GENERIC_FLAG_TYPE(0), None, &params, None, None).is_ok()
        }
    }
}

/// [`Monitor::key`] of the built-in panel.
const BUILT_IN: &str = "built-in";

/// All controllable displays: the built-in panel (WMI) and DDC/CI monitors.
fn all_monitors(builtin_name: &str) -> Vec<Monitor> {
    let mut v = Vec::new();
    if let Some(b) = wmi::brightness() {
        v.push(Monitor { key: BUILT_IN.into(), name: builtin_name.to_string(), level: b.min(100) });
    }
    v.extend(monitors());
    number_twins(&mut v);
    v
}

/// Windows calls most monitors "Generic PnP Monitor": two of them get numbers.
fn number_twins(v: &mut [Monitor]) {
    let names: Vec<String> = v.iter().map(|m| m.name.clone()).collect();
    for (i, m) in v.iter_mut().enumerate() {
        if names.iter().filter(|n| **n == names[i]).count() > 1 {
            m.name = format!("{} {}", names[i], names[..=i].iter().filter(|n| **n == names[i]).count());
        }
    }
}

// ---- the thread that talks to the monitors -----------------------------------

enum Job {
    Read(u64),
    Set(String, u32),
}

/// Brightness in percent for some monitors.
type Values = Vec<(String, u32)>;

/// The answer to [`Worker::read`]: the number it was asked with, and the monitors.
pub type Reading = (u64, Vec<Monitor>);

/// One thread for all monitors: two that write at the same time could finish in the wrong order.
pub struct Worker {
    tx: Sender<Job>,
}

impl Worker {
    /// `msg_read` arrives with a [`Reading`], `msg_failed` when a monitor did not take a value.
    pub fn start(ui: UiHandle, msg_read: u32, msg_failed: u32, builtin_name: String) -> Worker {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _com = lbf_win::com::ComGuard::mta();
            while let Some((sets, read)) = next_jobs(&rx) {
                for (key, percent) in sets {
                    let ok = if key == BUILT_IN { wmi::set_brightness(percent) } else { set_brightness(&key, percent) };
                    if !ok {
                        ui.signal(msg_failed, 0);
                    }
                }
                if let Some(n) = read {
                    let reading: Reading = (n, all_monitors(&builtin_name));
                    ui.post(msg_read, reading);
                }
            }
        });
        Worker { tx }
    }

    pub fn read(&self, n: u64) {
        let _ = self.tx.send(Job::Read(n));
    }

    pub fn set(&self, key: &str, percent: u32) {
        let _ = self.tx.send(Job::Set(key.to_string(), percent));
    }
}

/// Waits for work and takes all there is: of several values for one monitor only the last counts, and reading comes after
/// writing. None: the program ends.
fn next_jobs(rx: &Receiver<Job>) -> Option<(Values, Option<u64>)> {
    let first = rx.recv().ok()?;
    if matches!(first, Job::Set(..)) {
        // A slider sends many values.
        std::thread::sleep(std::time::Duration::from_millis(60));
    }
    let mut sets = Values::new();
    let mut read = None;
    for j in std::iter::once(first).chain(rx.try_iter()) {
        match j {
            Job::Read(n) => read = Some(n),
            Job::Set(key, v) => {
                sets.retain(|(k, _)| *k != key);
                sets.push((key, v));
            }
        }
    }
    Some((sets, read))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_of_any_range() {
        for (min, max) in [(0, 100), (0, 255), (20, 220), (0, 65535)] {
            for p in 0..=100 {
                assert_eq!(to_percent(from_percent(p, min, max), min, max), p, "{p} % of {min}..{max}");
            }
        }
        assert_eq!(from_percent(50, 0, 100), 50);
        assert_eq!(from_percent(50, 0, 255), 128);
        // Nonsense from the monitor: a value outside of its own range.
        assert_eq!(to_percent(300, 0, 255), 100);
        assert_eq!(to_percent(3, 10, 20), 0);
    }

    #[test]
    fn last_value_wins_and_reading_comes_last() {
        let (tx, rx) = channel();
        for j in [Job::Set("a".into(), 10), Job::Set("b".into(), 5), Job::Read(1), Job::Set("a".into(), 80), Job::Read(2)] {
            tx.send(j).unwrap();
        }
        assert_eq!(next_jobs(&rx), Some((vec![("b".into(), 5), ("a".into(), 80)], Some(2))));
        drop(tx);
        assert_eq!(next_jobs(&rx), None);
    }

    #[test]
    fn equal_names_get_numbers() {
        let m = |n: &str| Monitor { key: String::new(), name: n.into(), level: 0 };
        let mut v = vec![m("Generic"), m("Dell"), m("Generic")];
        number_twins(&mut v);
        assert_eq!(v.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["Generic 1", "Dell", "Generic 2"]);
    }

    /// Reads only: every display has a key of its own, and the same one each time.
    #[test]
    fn keys_are_unique_and_stable() {
        let keys = || {
            let p = physical_monitors();
            let k: Vec<String> = p.iter().map(|p| p.key.clone()).collect();
            close(p);
            k
        };
        let k = keys();
        assert_eq!(k, keys());
        let mut u = k.clone();
        u.sort();
        u.dedup();
        assert_eq!(u.len(), k.len());
        assert!(k.iter().all(|k| !k.is_empty()));
    }
}
