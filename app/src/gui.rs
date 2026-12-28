// SPDX-License-Identifier: MIT
//! Tray icon + flyout with volume, output devices, per-app volume and brightness.

use crate::audio::{self, Device, Session};
use crate::display::{self, Monitor};
use crate::osd::{self, Kind};
use crate::{TOOL, WINDOW_CLASS};
use lbf_core::{AppPaths, CommonSettings, ThemePref, settings as cfg};
use lbf_i18n::{Arg, num, tr, tr_args};
use lbf_ui::dialogs::{self, Icon};
use lbf_ui::font::FontKind;
use lbf_ui::hotkey::{self, Hotkey};
use lbf_ui::layout::Rect;
use lbf_ui::theme::TextColor;
use lbf_ui::tray::{self, TrayIcon};
use lbf_ui::window::{self, WindowSpec};
use lbf_ui::{Ctl, Flow, Handler, Win};
use lbf_win::registry::{HKEY_CURRENT_USER, RegKey};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};

const ID_VOL_LABEL: u16 = 100;
const ID_VOL: u16 = 101;
const ID_MUTE: u16 = 102;
const ID_OUT_LABEL: u16 = 103;
const ID_APPS_LABEL: u16 = 104;
const ID_BRIGHT_LABEL: u16 = 105;
const ID_STATUS: u16 = 106;
const ID_DEVICE_BASE: u16 = 1000; // radio-like buttons, one per device
const ID_APP_SLIDER_BASE: u16 = 2000;
const ID_APP_LABEL_BASE: u16 = 3000;
const ID_MON_SLIDER_BASE: u16 = 4000;
const ID_MON_LABEL_BASE: u16 = 5000;
const ID_APP_OUTPUT_BASE: u16 = 6000;
/// "Default device" in the output menu of an app; the devices follow.
const MENU_ROUTE_BASE: u16 = 1000;

const MSG_TRAY: u32 = lbf_ui::WM_TOOL + 1;
const MSG_INIT: u32 = lbf_ui::WM_TOOL + 2;
const MSG_MONITORS: u32 = lbf_ui::WM_TOOL + 3;
const MSG_ROUTES: u32 = lbf_ui::WM_TOOL + 4;
/// Per process: the device chosen for it. None: this Windows cannot route apps.
type Routes = Option<Vec<(u32, Option<String>)>>;
const TIMER_BRIGHTNESS: usize = 1;
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "LBF Controls";

const MENU_SHOW: u16 = 900;
const MENU_AUTOSTART: u16 = 901;
const MENU_SOUND: u16 = 902;
const MENU_OSD: u16 = 903;
const MENU_SHORTCUTS: u16 = 904;
// Hotkey ids.
const HK_VOL_UP: i32 = 1;
const HK_VOL_DOWN: i32 = 2;
const HK_MUTE: i32 = 3;
const HK_MIC: i32 = 4;
const HK_BRIGHTER: i32 = 5;
const HK_DARKER: i32 = 6;
const HK_NEXT_OUTPUT: i32 = 7;
const MENU_LANG_SYS: u16 = 910;
const MENU_LANG_EN: u16 = 911;
const MENU_LANG_FA: u16 = 912;
const MENU_THEME_SYS: u16 = 920;
const MENU_THEME_LIGHT: u16 = 921;
const MENU_THEME_DARK: u16 = 922;
const MENU_ABOUT: u16 = 930;
const MENU_EXIT: u16 = 999;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    /// Take the volume keys and show our own display instead of Windows'.
    osd: bool,
    /// Keyboard shortcuts for microphone, brightness and output device.
    shortcuts: bool,
    volume_step: u32,
    brightness_step: u32,
    mic_key: String,
    brighter_key: String,
    darker_key: String,
    next_output_key: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            osd: false,
            shortcuts: false,
            volume_step: 2,
            brightness_step: 10,
            mic_key: "Ctrl+Alt+M".into(),
            brighter_key: "Ctrl+Alt+Up".into(),
            darker_key: "Ctrl+Alt+Down".into(),
            next_output_key: "Ctrl+Alt+O".into(),
        }
    }
}

struct Fixed {
    vol_label: Ctl,
    vol: Ctl,
    mute: Ctl,
    out_label: Ctl,
    apps_label: Ctl,
    bright_label: Ctl,
    status: Ctl,
}

/// One app in the flyout.
struct AppRow {
    session: Session,
    label: Ctl,
    slider: Ctl,
    /// Chooses the app's output device; only with several devices.
    output: Option<Ctl>,
    /// The device chosen for the app (None: the default one).
    route: Option<String>,
}

struct App {
    paths: AppPaths,
    common: CommonSettings,
    fixed: Option<Fixed>,
    devices: Vec<(Device, Ctl)>,
    sessions: Vec<AppRow>,
    /// Cleared when Windows turns out not to support per-app outputs.
    can_route: bool,
    /// The symbol on the output buttons (shared; made again when the theme or the screen's scale changes).
    output_icon: Option<(HICON, u32, u32)>,
    monitors: Vec<(Monitor, Ctl, Ctl)>,
    /// Brightness changes waiting to be sent (DDC/CI is slow; coalesced by a timer).
    pending_brightness: Vec<(usize, u32)>,
    tray: Option<TrayIcon>,
    taskbar_created: u32,
    exiting: bool,
    show_on_start: bool,
    settings: Settings,
    /// `LBF_CONTROLS_DRY=1`: keys and the display work, nothing is changed (tests).
    dry: bool,
    dry_state: (u32, bool, bool),
    /// A brightness step waiting for the monitor list.
    pending_bright: Option<i32>,
}

pub fn run(paths: AppPaths, common: CommonSettings, background: bool) {
    let app = App {
        paths,
        common,
        fixed: None,
        devices: vec![],
        sessions: vec![],
        can_route: true,
        output_icon: None,
        monitors: vec![],
        pending_brightness: vec![],
        tray: None,
        taskbar_created: tray::taskbar_created_message(),
        exiting: false,
        show_on_start: !background,
        settings: Settings::default(),
        dry: std::env::var("LBF_CONTROLS_DRY").is_ok_and(|v| v == "1"),
        dry_state: (50, false, false),
        pending_bright: None,
    };
    let spec = WindowSpec {
        class: WINDOW_CLASS.into(),
        title: tr("app-title"),
        width: 360,
        height: 420,
        min_width: 280,
        min_height: 200,
        accept_files: false,
        main: true,
        popup: true,
    };
    if window::create(spec, Box::new(app)).is_ok() {
        lbf_ui::run();
    }
}

/// One volume-key step: lands on multiples of the step, like Windows (37 → 39 → 41… would look odd).
fn step_volume(cur: u32, delta: i32, step: u32) -> u32 {
    let step = step.max(1) as i32;
    let cur = cur as i32;
    let next = if delta > 0 {
        (cur / step + 1) * step
    } else if delta < 0 {
        (cur + step - 1) / step * step - step
    } else {
        cur
    };
    next.clamp(0, 100) as u32
}

fn pct(v: f32) -> u32 {
    (v * 100.0).round() as u32
}

impl App {
    fn fixed(&self) -> &Fixed {
        self.fixed.as_ref().expect("created")
    }

    fn tray_tip(&self) -> String {
        let vol = audio::master().map(|(v, _)| pct(v)).unwrap_or(0);
        tr_args("tray-tip", &[("vol", Arg::Str(num(vol)))])
    }

    /// Rebuilds the dynamic rows (devices and apps) from the current audio state.
    fn refresh_audio(&mut self, w: Win) {
        for (_, c) in self.devices.drain(..) {
            c.destroy();
        }
        for r in self.sessions.drain(..) {
            r.label.destroy();
            r.slider.destroy();
            if let Some(b) = r.output {
                b.destroy();
            }
        }
        if let Some((v, m)) = audio::master() {
            let f = self.fixed();
            f.vol.set_slider(pct(v));
            f.mute.set_checked(m);
            f.vol_label.set_text(&format!("{}  {}%", tr("volume"), num(pct(v))));
        }
        let mut devices = audio::output_devices();
        if self.dry {
            // A second device, so that the per-app choice can be looked at on any PC.
            devices.push(Device { id: "dry".into(), name: "Test output".into(), is_default: false });
        }
        for (i, d) in devices.into_iter().enumerate() {
            let label = if d.is_default { format!("● {}", d.name) } else { format!("○ {}", d.name) };
            let c = Ctl::button(w, ID_DEVICE_BASE + i as u16, &label);
            self.devices.push((d, c));
        }
        // One device: nothing to choose.
        let icon = if self.can_route && self.devices.len() > 1 { self.output_icon(w) } else { None };
        for (i, s) in audio::sessions(&tr("system-sounds")).into_iter().enumerate() {
            let name = if s.muted { format!("🔇 {}", s.name) } else { s.name.clone() };
            let label = Ctl::label(w, ID_APP_LABEL_BASE + i as u16, &lbf_i18n::ltr(&name));
            let slider = Ctl::slider(w, ID_APP_SLIDER_BASE + i as u16, 0, 100);
            slider.set_slider(pct(s.volume));
            let output = icon.filter(|_| !s.system).map(|icon| {
                let b = Ctl::button(w, ID_APP_OUTPUT_BASE + i as u16, "");
                lbf_ui::icons::set_icon(b.0, icon, &self.route_label(&s.name, None));
                b
            });
            self.sessions.push(AppRow { session: s, label, slider, output, route: None });
        }
        self.refresh_routes(w);
        if let Some(t) = &self.tray {
            t.update(None, Some(&self.tray_tip()));
        }
    }

    /// What a screen reader says for an app's output button.
    fn route_label(&self, app: &str, route: Option<&str>) -> String {
        let device = match route {
            // A chosen device may be unplugged: Windows uses the default one until it is back.
            Some(id) => self.devices.iter().find(|(d, _)| d.id.eq_ignore_ascii_case(id)).map(|(d, _)| d.name.clone()).unwrap_or_else(|| tr("route-missing")),
            None => tr("route-default"),
        };
        tr_args("route-button", &[("app", Arg::from(app.to_string())), ("device", Arg::from(device))])
    }

    /// Asks on a worker thread which apps play on a device of their own (too slow to wait for before showing).
    fn refresh_routes(&self, w: Win) {
        let pids: Vec<u32> = self.sessions.iter().filter(|r| r.output.is_some()).map(|r| r.session.pid).collect();
        if pids.is_empty() {
            return;
        }
        let ui = w.handle();
        std::thread::spawn(move || {
            let _com = lbf_win::com::ComGuard::mta();
            let routes: Routes = audio::routing::outputs_of(&pids).map(|v| pids.into_iter().zip(v).collect());
            ui.post(MSG_ROUTES, routes);
        });
    }

    fn set_routes(&mut self, w: Win, routes: Routes) {
        let Some(routes) = routes else {
            self.can_route = false;
            self.refresh_audio(w);
            self.relayout(w);
            return;
        };
        let Some((icon, _, _)) = self.output_icon else { return };
        for (pid, route) in routes {
            let Some(i) = self.sessions.iter().position(|r| r.session.pid == pid) else { continue };
            if self.sessions[i].route == route {
                continue;
            }
            let name = self.route_label(&self.sessions[i].session.name, route.as_deref());
            let r = &mut self.sessions[i];
            r.label.set_color(route.is_some().then_some(TextColor::Accent));
            if let Some(b) = &r.output {
                lbf_ui::icons::set_icon(b.0, icon, &name);
            }
            r.route = route;
        }
        w.invalidate();
    }

    fn output_icon(&mut self, w: Win) -> Option<HICON> {
        let fg = lbf_ui::theme::palette().fg;
        let key = (w.dpi(), fg.0);
        if let Some((icon, dpi, color)) = self.output_icon {
            if (dpi, color) == key {
                return Some(icon);
            }
            // SAFETY: our icon; the buttons that showed it are gone (rows are rebuilt before this is called).
            unsafe {
                let _ = DestroyIcon(icon);
            }
        }
        self.output_icon = lbf_ui::icons::symbol_icon("🔈", w.s(16), fg, Default::default()).map(|i| (i, key.0, key.1));
        self.output_icon.map(|(i, _, _)| i)
    }

    /// The menu of one app's output button: the default device, or one of the others.
    fn choose_output(&mut self, w: Win, row: usize) {
        let Some(r) = self.sessions.get(row) else { return };
        let (pid, route) = (r.session.pid, r.route.clone());
        let check = |b: bool, s: &str| if b { format!("✓ {s}") } else { s.to_string() };
        let mut items: Vec<(u16, String)> = vec![(MENU_ROUTE_BASE, check(route.is_none(), &tr("route-default")))];
        for (i, (d, _)) in self.devices.iter().enumerate() {
            let chosen = route.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(&d.id));
            items.push((MENU_ROUTE_BASE + 1 + i as u16, check(chosen, &d.name)));
        }
        let refs: Vec<tray::MenuItem> = items.iter().map(|(id, s)| Some((*id, s.as_str()))).collect();
        let Some(choice) = tray::popup_menu(w.hwnd, &refs) else { return };
        let device = (choice as usize).checked_sub(MENU_ROUTE_BASE as usize + 1).and_then(|i| self.devices.get(i)).map(|(d, _)| d.id.clone());
        let failed = !self.dry && !audio::routing::set_output(pid, device.as_deref());
        self.refresh_audio(w);
        self.relayout(w);
        self.fixed().status.set_text(&if failed { tr("route-failed") } else { String::new() });
    }

    /// Reads monitors on a worker thread (DDC/CI can take ~50 ms per display).
    fn refresh_monitors(&self, w: Win) {
        let ui = w.handle();
        let builtin = tr("built-in-display");
        std::thread::spawn(move || {
            let _com = lbf_win::com::ComGuard::mta();
            ui.post(MSG_MONITORS, display::all_monitors(&builtin));
        });
    }

    fn set_monitors(&mut self, w: Win, mons: Vec<Monitor>) {
        for (_, l, s) in self.monitors.drain(..) {
            l.destroy();
            s.destroy();
        }
        for (i, m) in mons.into_iter().enumerate() {
            let l = Ctl::label(w, ID_MON_LABEL_BASE + i as u16, &lbf_i18n::ltr(&m.name));
            let s = Ctl::slider(w, ID_MON_SLIDER_BASE + i as u16, m.min as u16, m.max as u16);
            s.set_slider(m.current);
            self.monitors.push((m, l, s));
        }
        let f = self.fixed();
        if self.monitors.is_empty() {
            f.status.set_text(&tr("no-ddc"));
        } else {
            f.status.set_text("");
        }
        self.relayout(w);
    }

    fn relayout(&mut self, w: Win) {
        let r = w.client_rect();
        self.do_layout(w, r);
        w.invalidate();
    }

    fn show(&mut self, w: Win) {
        self.refresh_audio(w);
        self.refresh_monitors(w);
        // Position above the tray area (bottom-right of the work area), like Windows flyouts.
        let (cx, cy) = window::cursor_pos();
        let area = window::work_area_at(cx, cy);
        let (fw, fh) = (w.s(360), self.wanted_height(w));
        let x = if lbf_i18n::is_rtl() { area.x + w.s(12) } else { area.right() - fw - w.s(12) };
        w.set_bounds(Rect::new(x, area.bottom() - fh - w.s(12), fw, fh));
        self.relayout(w);
        w.set_visible(true);
        w.activate();
        // No initial focus: a focused trackbar paints a light focus box in dark mode.
    }

    fn wanted_height(&self, w: Win) -> i32 {
        let rows = 4 + self.devices.len() + self.sessions.len() + self.monitors.len().max(1) + 2;
        w.s(44 + rows as i32 * 34).min(w.s(760))
    }

    fn do_layout(&mut self, w: Win, client: Rect) {
        let Some(fx) = &self.fixed else { return };
        let mut f = Flow::new(client, w.dpi(), 12, 6);
        let lh = f.s(26);
        let full = f.remaining();
        f.place(&fx.vol_label, full, lh);
        f.newline();
        let mute_w = fx.mute.preferred_width() + f.s(10);
        f.place(&fx.vol, full - mute_w - f.gap, lh);
        f.place(&fx.mute, mute_w, lh);
        f.newline();
        f.space(4);
        f.place(&fx.out_label, full, lh);
        f.newline();
        for (_, c) in &self.devices {
            f.place(c, full, f.s(30));
            f.newline();
        }
        f.space(4);
        f.place(&fx.apps_label, full, lh);
        f.newline();
        let name_w = full * 45 / 100;
        // The sliders end at one line, whether or not a row has an output button.
        let button_w = if self.sessions.iter().any(|r| r.output.is_some()) { f.s(30) + f.gap } else { 0 };
        for r in &self.sessions {
            f.place(&r.label, name_w, lh);
            f.place(&r.slider, full - name_w - f.gap - button_w, lh);
            if let Some(b) = &r.output {
                f.place(b, f.s(30), lh);
            }
            f.newline();
        }
        f.space(4);
        f.place(&fx.bright_label, full, lh);
        f.newline();
        for (_, l, s) in &self.monitors {
            f.place(l, name_w, lh);
            f.place(s, full - name_w - f.gap, lh);
            f.newline();
        }
        f.place(&fx.status, full, lh * 2);
    }

    fn autostart_enabled() -> bool {
        lbf_win::registry::read_string(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE).is_some()
    }

    fn set_autostart(on: bool) {
        if let Ok(k) = RegKey::create(HKEY_CURRENT_USER, RUN_KEY) {
            if on {
                let exe = lbf_win::process::current_exe().display().to_string();
                let _ = k.set_string(RUN_VALUE, &format!("\"{exe}\" --background"));
            } else {
                let _ = k.delete_value(RUN_VALUE);
            }
        }
    }

    /// (Re)registers the keys the settings ask for; names the ones another program already owns.
    fn register_keys(&mut self, w: Win) {
        for id in HK_VOL_UP..=HK_NEXT_OUTPUT {
            hotkey::unregister(w.hwnd, id);
        }
        let mut taken = Vec::new();
        let mut reg = |id: i32, key: &str, repeat: bool| {
            let Some(hk) = Hotkey::parse(key) else {
                taken.push(key.to_string());
                return;
            };
            let ok = if repeat { hotkey::register_repeating(w.hwnd, id, hk) } else { hotkey::register(w.hwnd, id, hk) };
            if !ok {
                taken.push(hk.label());
            }
        };
        if self.settings.osd {
            reg(HK_VOL_UP, "VolumeUp", true);
            reg(HK_VOL_DOWN, "VolumeDown", true);
            reg(HK_MUTE, "VolumeMute", false);
        }
        if self.settings.shortcuts {
            let s = self.settings.clone();
            reg(HK_MIC, &s.mic_key, false);
            reg(HK_BRIGHTER, &s.brighter_key, true);
            reg(HK_DARKER, &s.darker_key, true);
            reg(HK_NEXT_OUTPUT, &s.next_output_key, false);
        }
        if self.dry {
            eprintln!("lbfctl: keys registered; taken: {taken:?}");
        }
        if !taken.is_empty()
            && let Some(t) = &self.tray
        {
            t.notify(&tr("app-title"), &tr_args("keys-taken", &[("keys", Arg::from(taken.join(", ")))]));
        }
    }

    fn volume_key(&mut self, w: Win, delta: i32, toggle_mute: bool) {
        let (cur, muted) = if self.dry { (self.dry_state.0, self.dry_state.1) } else { audio::master().map(|(v, m)| (pct(v), m)).unwrap_or((0, false)) };
        let (level, muted) =
            if toggle_mute { (cur, !muted) } else { (step_volume(cur, delta, self.settings.volume_step), if delta > 0 { false } else { muted }) };
        if self.dry {
            self.dry_state.0 = level;
            self.dry_state.1 = muted;
        } else {
            if !toggle_mute {
                audio::set_master(level as f32 / 100.0);
            }
            if muted != audio::master().map(|(_, m)| m).unwrap_or(muted) {
                audio::set_mute(muted);
            }
        }
        osd::show(Kind::Volume { level, muted });
        if w.is_visible() {
            self.refresh_audio(w);
        }
    }

    fn mic_key(&mut self) {
        let muted = if self.dry {
            self.dry_state.2 = !self.dry_state.2;
            Some(self.dry_state.2)
        } else {
            audio::mic_muted().map(|m| {
                audio::set_mic_muted(!m);
                !m
            })
        };
        match muted {
            Some(m) => osd::show(Kind::Mic { muted: m }),
            None => osd::show(Kind::Device { name: tr("no-mic") }),
        }
    }

    fn brightness_key(&mut self, w: Win, delta: i32) {
        if self.monitors.is_empty() {
            // Not read yet (the flyout was never opened): read them, then step.
            self.pending_bright = Some(delta);
            self.refresh_monitors(w);
            return;
        }
        let step = self.settings.brightness_step.max(1) as i32;
        let mut shown = None;
        for (m, _, s) in self.monitors.iter_mut() {
            let next = (m.current as i32 + delta * step).clamp(m.min as i32, m.max as i32) as u32;
            m.current = next;
            s.set_slider(next);
            shown.get_or_insert(next);
            self.pending_brightness.retain(|(i, _)| *i != m.index);
            self.pending_brightness.push((m.index, next));
        }
        if self.dry {
            self.pending_brightness.clear();
        } else {
            w.set_timer(TIMER_BRIGHTNESS, 60);
        }
        if let Some(level) = shown {
            osd::show(Kind::Brightness { level });
        }
    }

    fn next_output(&mut self, w: Win) {
        let devs = audio::output_devices();
        if devs.is_empty() {
            return;
        }
        let cur = devs.iter().position(|d| d.is_default).unwrap_or(0);
        let next = &devs[(cur + 1) % devs.len()];
        if !self.dry && !audio::set_default_output(&next.id) {
            osd::show(Kind::Device { name: tr("switch-failed") });
            return;
        }
        osd::show(Kind::Device { name: next.name.clone() });
        if w.is_visible() {
            self.refresh_audio(w);
            self.relayout(w);
        }
    }

    fn tray_menu(&mut self, w: Win) {
        let check = |b: bool, s: String| if b { format!("✓ {s}") } else { s };
        let lang = self.common.language.clone().unwrap_or_default();
        let items = vec![
            Some((MENU_SHOW, tr("menu-show"))),
            Some((MENU_SOUND, tr("menu-sound-settings"))),
            Some((MENU_AUTOSTART, check(Self::autostart_enabled(), tr("menu-autostart")))),
            None,
            Some((MENU_OSD, check(self.settings.osd, tr("menu-osd")))),
            Some((
                MENU_SHORTCUTS,
                check(
                    self.settings.shortcuts,
                    tr_args(
                        "menu-shortcuts",
                        &[
                            ("mic", Arg::from(self.settings.mic_key.clone())),
                            ("up", Arg::from(self.settings.brighter_key.clone())),
                            ("down", Arg::from(self.settings.darker_key.clone())),
                            ("out", Arg::from(self.settings.next_output_key.clone())),
                        ],
                    ),
                ),
            )),
            None,
            Some((MENU_LANG_SYS, check(lang.is_empty(), tr("menu-lang-system")))),
            Some((MENU_LANG_EN, check(lang == "en", tr("menu-lang-en")))),
            Some((MENU_LANG_FA, check(lang == "fa", tr("menu-lang-fa")))),
            None,
            Some((MENU_THEME_SYS, check(self.common.theme == ThemePref::System, tr("menu-theme-system")))),
            Some((MENU_THEME_LIGHT, check(self.common.theme == ThemePref::Light, tr("menu-theme-light")))),
            Some((MENU_THEME_DARK, check(self.common.theme == ThemePref::Dark, tr("menu-theme-dark")))),
            None,
            Some((MENU_ABOUT, tr("menu-about"))),
            Some((MENU_EXIT, tr("menu-exit"))),
        ];
        let refs: Vec<tray::MenuItem> = items.iter().map(|i| i.as_ref().map(|(id, s)| (*id, s.as_str()))).collect();
        let Some(choice) = tray::popup_menu(w.hwnd, &refs) else { return };
        match choice {
            MENU_SHOW => self.show(w),
            MENU_SOUND => {
                let _ = lbf_win::process::open_with_shell("ms-settings:sound");
            }
            MENU_AUTOSTART => Self::set_autostart(!Self::autostart_enabled()),
            MENU_OSD | MENU_SHORTCUTS => {
                if choice == MENU_OSD {
                    self.settings.osd = !self.settings.osd;
                } else {
                    self.settings.shortcuts = !self.settings.shortcuts;
                }
                let _ = cfg::save(&self.paths.settings_file(), &self.settings);
                self.register_keys(w);
            }
            MENU_LANG_SYS | MENU_LANG_EN | MENU_LANG_FA => {
                self.common.language = match choice {
                    MENU_LANG_EN => Some("en".into()),
                    MENU_LANG_FA => Some("fa".into()),
                    _ => None,
                };
                let _ = cfg::save(&self.paths.common_file, &self.common);
                dialogs::message(None, &tr("restart-to-apply"), &tr("app-title"), Icon::Info);
            }
            MENU_THEME_SYS | MENU_THEME_LIGHT | MENU_THEME_DARK => {
                self.common.theme = match choice {
                    MENU_THEME_LIGHT => ThemePref::Light,
                    MENU_THEME_DARK => ThemePref::Dark,
                    _ => ThemePref::System,
                };
                let _ = cfg::save(&self.paths.common_file, &self.common);
                lbf_ui::theme::init(self.common.theme);
                w.retheme();
                if w.is_visible() {
                    self.refresh_audio(w);
                    self.relayout(w);
                }
            }
            MENU_ABOUT => {
                let text = tr_args("about-text", &[("name", Arg::from(TOOL.name)), ("version", Arg::from(TOOL.version))]);
                dialogs::message(None, &text, &tr("about"), Icon::Info);
            }
            MENU_EXIT => {
                self.exiting = true;
                w.close();
            }
            _ => {}
        }
    }
}

impl Handler for App {
    fn on_create(&mut self, w: Win) {
        w.round_corners();
        let heading = |id, key: &str| {
            let c = Ctl::label(w, id, &tr(key));
            c.set_font_kind(w.dpi(), FontKind::Bold);
            c
        };
        let fixed = Fixed {
            vol_label: heading(ID_VOL_LABEL, "volume"),
            vol: Ctl::slider(w, ID_VOL, 0, 100),
            mute: Ctl::checkbox(w, ID_MUTE, &tr("mute"), false),
            out_label: heading(ID_OUT_LABEL, "output"),
            apps_label: heading(ID_APPS_LABEL, "apps"),
            bright_label: heading(ID_BRIGHT_LABEL, "brightness"),
            status: Ctl::label(w, ID_STATUS, ""),
        };
        fixed.status.set_color(Some(TextColor::Muted));
        self.fixed = Some(fixed);
        if self.show_on_start {
            self.show(w);
        }
        w.handle().signal(MSG_INIT, 0);
    }

    fn layout(&mut self, w: Win, client: Rect) {
        self.do_layout(w, client);
    }

    fn on_slider(&mut self, w: Win, id: u16, pos: u32) {
        if id == ID_VOL {
            audio::set_master(pos as f32 / 100.0);
            self.fixed().vol_label.set_text(&format!("{}  {}%", tr("volume"), num(pos)));
        } else if (ID_APP_SLIDER_BASE..ID_APP_LABEL_BASE).contains(&id) {
            if let Some(r) = self.sessions.get((id - ID_APP_SLIDER_BASE) as usize) {
                r.session.set_volume(pos as f32 / 100.0);
            }
        } else if (ID_MON_SLIDER_BASE..ID_MON_LABEL_BASE).contains(&id)
            && let Some((m, _, _)) = self.monitors.get((id - ID_MON_SLIDER_BASE) as usize)
        {
            self.pending_brightness.retain(|(i, _)| *i != m.index);
            self.pending_brightness.push((m.index, pos));
            w.set_timer(TIMER_BRIGHTNESS, 120);
        }
    }

    fn on_command(&mut self, w: Win, id: u16, _code: u16) {
        if id == ID_MUTE {
            audio::set_mute(self.fixed().mute.checked());
        } else if (ID_DEVICE_BASE..ID_APP_SLIDER_BASE).contains(&id) {
            if let Some((d, _)) = self.devices.get((id - ID_DEVICE_BASE) as usize) {
                if !self.dry && !d.is_default && !audio::set_default_output(&d.id) {
                    self.fixed().status.set_text(&tr("switch-failed"));
                }
                self.refresh_audio(w);
                self.relayout(w);
            }
        } else if id >= ID_APP_OUTPUT_BASE {
            self.choose_output(w, (id - ID_APP_OUTPUT_BASE) as usize);
        } else if id == 2 {
            // Escape (IDCANCEL via IsDialogMessage)
            w.set_visible(false);
        }
    }

    fn on_timer(&mut self, w: Win, id: usize) {
        if id == TIMER_BRIGHTNESS {
            w.kill_timer(id);
            let pending = std::mem::take(&mut self.pending_brightness);
            std::thread::spawn(move || {
                let _com = lbf_win::com::ComGuard::mta();
                for (index, value) in pending {
                    display::set(index, value);
                }
            });
        }
    }

    fn on_app(&mut self, w: Win, msg: u32, _wparam: WPARAM, lparam: LPARAM) {
        if msg == MSG_INIT {
            self.tray = Some(TrayIcon::add(w.hwnd, 1, MSG_TRAY, window::app_icon(true, w.dpi()), &self.tray_tip()));
            self.settings = cfg::load(&self.paths.settings_file());
            self.register_keys(w);
        } else if msg == MSG_TRAY {
            match (lparam.0 & 0xFFFF) as u32 {
                0x0400 | 0x0401 | 0x0202 => {
                    if w.is_visible() {
                        w.set_visible(false);
                    } else {
                        self.show(w);
                    }
                }
                0x007B | 0x0205 => self.tray_menu(w),
                _ => {}
            }
        } else if msg == MSG_ROUTES {
            // SAFETY: MSG_ROUTES is only posted with Routes.
            let routes = unsafe { lbf_ui::post::take::<Routes>(lparam) };
            self.set_routes(w, routes);
        } else if msg == MSG_MONITORS {
            // SAFETY: MSG_MONITORS is only posted with Vec<Monitor>.
            let mons = unsafe { lbf_ui::post::take::<Vec<Monitor>>(lparam) };
            self.set_monitors(w, mons);
            if let Some(d) = self.pending_bright.take()
                && !self.monitors.is_empty()
            {
                self.brightness_key(w, d);
            }
            if w.is_visible() {
                let r = w.client_rect();
                let (cx, cy) = window::cursor_pos();
                let area = window::work_area_at(cx, cy);
                let h = self.wanted_height(w);
                let _ = r;
                let wr =
                    Rect::new(if lbf_i18n::is_rtl() { area.x + w.s(12) } else { area.right() - w.s(360) - w.s(12) }, area.bottom() - h - w.s(12), w.s(360), h);
                w.set_bounds(wr);
            }
        } else if msg == self.taskbar_created {
            self.tray = Some(TrayIcon::add(w.hwnd, 1, MSG_TRAY, window::app_icon(true, w.dpi()), &self.tray_tip()));
        }
    }

    fn on_hotkey(&mut self, w: Win, id: i32) {
        match id {
            HK_VOL_UP => self.volume_key(w, 1, false),
            HK_VOL_DOWN => self.volume_key(w, -1, false),
            HK_MUTE => self.volume_key(w, 0, true),
            HK_MIC => self.mic_key(),
            HK_BRIGHTER => self.brightness_key(w, 1),
            HK_DARKER => self.brightness_key(w, -1),
            HK_NEXT_OUTPUT => self.next_output(w),
            _ => {}
        }
    }

    fn on_forwarded_args(&mut self, w: Win, _args: Vec<String>) {
        self.show(w);
    }

    fn on_activate(&mut self, w: Win, active: bool) {
        if !active && w.is_visible() {
            w.set_visible(false);
        }
    }

    fn on_close(&mut self, w: Win) -> bool {
        if self.exiting {
            for id in HK_VOL_UP..=HK_NEXT_OUTPUT {
                hotkey::unregister(w.hwnd, id);
            }
            self.tray = None;
            true
        } else {
            w.set_visible(false);
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_steps_and_default_keys() {
        assert_eq!(step_volume(50, 1, 2), 52);
        assert_eq!(step_volume(37, 1, 2), 38);
        assert_eq!(step_volume(37, -1, 2), 36);
        assert_eq!(step_volume(38, -1, 2), 36);
        assert_eq!(step_volume(99, 1, 2), 100);
        assert_eq!(step_volume(1, -1, 2), 0);
        assert_eq!(step_volume(0, -1, 2), 0);
        assert_eq!(step_volume(45, 1, 10), 50);
        let s = Settings::default();
        for k in [&s.mic_key, &s.brighter_key, &s.darker_key, &s.next_output_key] {
            assert!(Hotkey::parse(k).is_some(), "{k}");
        }
        assert!(!s.osd && !s.shortcuts, "both are opt-in");
    }
}
