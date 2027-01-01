# Changelog

## 0.3.0 — 2027-01-01

- Per-app output device: a speaker button per app when there are several outputs (undocumented
  `Windows.Media.Internal.AudioPolicyConfig`, both known interface versions, feature-detected). Routes are read on a
  worker thread, so the flyout opens as fast as before; an app with its own device is shown in the accent colour.
- Apps playing on another output than the default one are listed too, and the volume slider covers all of an app's
  sessions.
- `LBF_CONTROLS_DRY=1` also adds pretend outputs.
- Checked before the first release (2027-01-01), fixed:
  - brightness went to a monitor by its place in a list: after plugging one in or out, another monitor could be changed;
  - the volume slider changed the new default device when the one it showed had just been unplugged; the open flyout now
    follows devices, apps and volumes that change elsewhere;
  - the microphone key said "muted" also when Windows had refused, and left the ordinary default microphone on when calls use
    another one;
  - two brightness changes at once could finish in the wrong order; monitors that miss a question are asked twice, and one
    that does not accept a value is reported;
  - monitors that do not count from 0 to 100 got wrong steps and a wrong number on the display;
  - brightness keys started from an old value after the slider, the laptop's own keys or the monitor's buttons were used;
  - a volume key with the flyout open made its devices and apps disappear;
  - a click on the tray icon opened the flyout and closed it again, its menu came twice, and the icon was lost when Explorer
    restarted;
  - changing the theme or language here undid what LBF Hub had changed meanwhile; settings that cannot be saved are reported;
  - keys without an effect (no output device, no adjustable display) did nothing at all, now the display says why;
  - many apps on a small screen pushed the brightness out of the flyout; names with brackets were garbled in Persian.

## 0.2.0 — unreleased

- Own OSD (opt-in): the volume keys are taken with RegisterHotKey (no low-level keyboard hook, nothing added to other
  keystrokes), applied through Core Audio in steps that land on multiples of 2, and shown on a non-activating,
  click-through, fading bar on the pointer's monitor (Segoe Fluent Icons / MDL2 glyphs, Persian digits, mirrored
  for right-to-left). Holding a key repeats.
- Shortcuts (opt-in, configurable): microphone mute (default communications microphone), brightness up/down for all
  monitors (reads them first if the flyout was never opened), next output device; each shows the OSD. Keys already
  owned by another program are reported.
- `LBF_CONTROLS_DRY=1` runs keys and display without changing volume, microphone or brightness (tests).

## 0.1.0 — unreleased

- Tray flyout: master volume + mute, output-device switching, per-app volume, brightness for built-in (WMI) and DDC/CI monitors.
- Brightness changes are coalesced and applied on a worker thread (DDC/CI is slow).
- Start with Windows, Windows sound settings shortcut, language and theme from the tray menu.
- English and Persian UI, light/dark theme.
