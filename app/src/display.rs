// SPDX-License-Identifier: MIT
//! Monitor brightness over DDC/CI (external monitors) via the documented
//! high-level monitor configuration API (dxva2). DDC/CI is slow (tens of ms per
//! call), so callers run these functions on a worker thread.

use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::{HANDLE, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
use windows::core::BOOL;

#[derive(Debug, Clone)]
pub struct Monitor {
    /// Index used to address the monitor again (`set_brightness`).
    pub index: usize,
    pub name: String,
    pub min: u32,
    pub current: u32,
    pub max: u32,
}

fn physical_monitors() -> Vec<PHYSICAL_MONITOR> {
    unsafe extern "system" fn cb(h: HMONITOR, _dc: HDC, _r: *mut RECT, l: LPARAM) -> BOOL {
        // SAFETY: l points to the Vec owned by `physical_monitors` during enumeration.
        unsafe {
            let v = &mut *(l.0 as *mut Vec<PHYSICAL_MONITOR>);
            let mut n = 0u32;
            if GetNumberOfPhysicalMonitorsFromHMONITOR(h, &mut n).is_ok() && n > 0 {
                let mut arr = vec![PHYSICAL_MONITOR::default(); n as usize];
                if GetPhysicalMonitorsFromHMONITOR(h, &mut arr).is_ok() {
                    v.extend(arr);
                }
            }
        }
        true.into()
    }
    let mut v: Vec<PHYSICAL_MONITOR> = Vec::new();
    // SAFETY: callback only touches `v`.
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

fn close(v: &[PHYSICAL_MONITOR]) {
    // SAFETY: handles came from GetPhysicalMonitorsFromHMONITOR.
    unsafe {
        let _ = DestroyPhysicalMonitors(v);
    }
}

/// Monitors that answer DDC/CI brightness queries.
pub fn monitors() -> Vec<Monitor> {
    let phys = physical_monitors();
    let mut out = Vec::new();
    for (index, p) in phys.iter().enumerate() {
        let (mut min, mut cur, mut max) = (0u32, 0u32, 0u32);
        // SAFETY: valid physical monitor handle.
        if unsafe { GetMonitorBrightness(HANDLE(p.hPhysicalMonitor.0), &mut min, &mut cur, &mut max) } != 0 && max > min {
            let desc = p.szPhysicalMonitorDescription; // copy out of the packed struct
            out.push(Monitor { index, name: lbf_win::from_wide(&desc), min, current: cur, max });
        }
    }
    close(&phys);
    out
}

/// Sets brightness (in the monitor's own min..max range).
pub fn set_brightness(index: usize, value: u32) -> bool {
    let phys = physical_monitors();
    // SAFETY: valid physical monitor handle.
    let ok = phys.get(index).is_some_and(|p| unsafe { SetMonitorBrightness(HANDLE(p.hPhysicalMonitor.0), value) } != 0);
    close(&phys);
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

/// Index used for the built-in panel in [`Monitor::index`].
pub const BUILT_IN: usize = usize::MAX;

/// All controllable displays: the built-in panel (WMI) and DDC/CI monitors.
pub fn all_monitors(builtin_name: &str) -> Vec<Monitor> {
    let mut v = Vec::new();
    if let Some(b) = wmi::brightness() {
        v.push(Monitor { index: BUILT_IN, name: builtin_name.to_string(), min: 0, current: b, max: 100 });
    }
    v.extend(monitors());
    v
}

/// Sets brightness for an entry returned by [`all_monitors`].
pub fn set(index: usize, value: u32) -> bool {
    if index == BUILT_IN { wmi::set_brightness(value) } else { set_brightness(index, value) }
}
