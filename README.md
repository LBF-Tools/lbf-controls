# LBF Controls

**Volume, audio devices and monitor brightness from the tray** — part of [LBF Tools](https://github.com/LBF-Tools).

[فارسی](README.fa.md)

One small native flyout instead of several tools (EarTrumpet, SoundSwitch, Twinkle Tray, Monitorian):

- **Master volume** and mute for the default output.
- **Output device switching** in one click (default for all roles).
- **Per-app volume** for every app playing sound, on any output.
- **Per-app output:** with several outputs, the speaker button next to an app sends its sound to the one you choose
  (music to the speakers, calls to the headset). Windows remembers it for that program.
- **Brightness** for the built-in laptop panel (WMI) and external monitors over **DDC/CI** — no driver needed.
- **Own volume display** (opt-in, tray menu): the volume keys change the volume in steps of 2 and show a small bar at
  the bottom of the screen instead of Windows' flyout. It never takes focus and fades out by itself.
- **Shortcuts** (opt-in): Ctrl+Alt+M microphone on/off (the default one, and the one for calls if that is another),
  Ctrl+Alt+↑/↓ brightness of all monitors, Ctrl+Alt+O next speaker — each with the same display. Keys can be changed in
  `settings.toml` (`mic_key`, `brighter_key`, `darker_key`, `next_output_key`, `volume_step`, `brightness_step`); keys
  another program owns are named in a notification.
- Starts with Windows (optional), lives in the notification area, ~3 MB of memory.
- English and Persian (right-to-left), light/dark theme.

| Measured (release, x64) | LBF Controls | Budget |
|---|---|---|
| Start → flyout visible | ~43 ms | ≤ 50 ms |
| Idle private memory | ~3.1 MB | ≤ 6 MB |
| Program size | ~0.85 MB | ≤ 1.5 MB |

Notes:
- Default-device switching uses Windows' undocumented `IPolicyConfig` interface (as EarTrumpet and SoundSwitch do). If a future Windows changes it, switching shows an error and everything else keeps working.
- Per-app outputs use the undocumented interface behind Windows' own *Volume mixer* page; where it is missing, the
  buttons are not shown. An app may have to restart its playback before it moves.
- External monitors must have DDC/CI enabled in their on-screen menu.

Planned: brightness schedules, device profiles.

## Install

Portable: download the zip from [Releases](https://github.com/LBF-Tools/lbf-controls/releases), extract it anywhere and run
`lbfctl.exe`. The program is not signed yet, so Windows SmartScreen may warn on first start; `SHA256SUMS` on the release
page lets you check the download.

## Uninstall

1. Right-click the tray icon, untick **Start with Windows** if it is ticked, then choose **Exit**.
2. Delete the folder you extracted it to.
3. To delete your settings and data too, delete `%APPDATA%\LBF\controls` and `%LOCALAPPDATA%\LBF\controls`, as far as they exist.

With a file named `portable` next to the program, its data is in the `data` folder there instead. Preferences shared by all LBF
tools are in `%APPDATA%\LBF\common.toml`.

[Code signing policy](https://github.com/LBF-Tools/.github/blob/main/CODE_SIGNING.md) · [Privacy](https://github.com/LBF-Tools/.github/blob/main/PRIVACY.md)

MIT License.
