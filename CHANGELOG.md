# Changelog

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
