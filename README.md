# HiyoDyna

**English** | [Tiếng Việt](README_vn.md)

[![CI](https://github.com/hiyo41/HiyoDyna/actions/workflows/ci.yml/badge.svg)](https://github.com/hiyo41/HiyoDyna/actions/workflows/ci.yml)

A native Rust Dynamic Island-style overlay for Windows with a live clock, media controls, and synchronized lyrics.

Website: [hiyo41.github.io/HiyoDyna](https://hiyo41.github.io/HiyoDyna/)

## Features

- Spring-animated capsule that expands after a brief hover and collapses after a short delay, paced by the monitor refresh rate (60-240 Hz) with a configurable frame rate (match display, unlimited, or any fixed FPS)
- Live clock with 24- or 12-hour format, smaller seconds, an accent indicator, weekday and date, concave shoulders at the screen edge, rounded lower corners, a soft shadow, and a hover glow
- Native Win32 and software rendering with bundled Inter typography; no webview, HTML, or JavaScript
- Player with artwork, source selection, seeking, and synchronized lyrics from AMLL TTML DB, LRCLIB, and NetEase
- Compact lyrics with a cover-sampled glow, plus Settings and Find lyrics windows
- Tray and Island quick menus, three pastel accents, left/center/right docking, an optional top gap, and live English/Vietnamese switching
- Configurable Ctrl+Alt+D fade and click-through, fullscreen auto-retract, optional Start with Windows, and settings in `%APPDATA%\HiyoDyna\settings.ini`
- In-app Build and Stable updates with SHA-256 and release-signature verification, plus Windows UI Automation and keyboard navigation

## Requirements

- Windows 10 or 11; media integration requires Windows 10 version 1809 or later
- Rust stable with edition 2024 support when building from source

## Install

### Install a release

1. Download `HiyoDyna.exe` from the [Releases page](https://github.com/hiyo41/HiyoDyna/releases).
2. Move it to a folder where it can stay.
3. Run `HiyoDyna.exe`.

No installer or admin rights. Windows 10/11 x64 only. Settings live in `%APPDATA%\HiyoDyna\settings.ini`.

### Install from source

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\setup.ps1
```

The per-user install goes to `%LOCALAPPDATA%\Programs\HiyoDyna`. Setup creates Desktop and Start Menu shortcuts, an uninstall entry, and Start with Windows. Use `-NoAutostart` to skip autostart.

This installer builds the checkout locally and needs Rust. Release downloads run the packaged executable and update through the in-app updater.

## Usage

### Clock and player

Rest the pointer on the capsule to expand the clock. Scroll down/up or use the two dots at the right center to switch between clock and player; the active page's dot is brighter. Moving away collapses the Island after a short delay; dragging the white seek thumb previews the position immediately, keeps the Island open, and sends the final seek when released.

Play music in Spotify desktop or another app that publishes a Windows media session. HiyoDyna prefers Spotify automatically when its session is available; a manual source choice stays selected until that source disappears. No Spotify login is required.

The Island starts on Clock and automatically switches to the player when synchronized lyrics are ready, until you choose a page manually. Collapse and Escape preserve that choice. After ten continuous seconds without playback it returns to Clock; resuming sooner cancels the timer.

### Lyrics

Lyrics come from the free public [AMLL TTML DB](https://github.com/amll-dev/amll-ttml-db), [LRCLIB](https://lrclib.net), and [NetEase](https://music.163.com), with contributor credits when provided. No account or API key is required. Lyrics require genuine timestamps: word timing takes priority, with line timing as the fallback. Untimed text is not applied; instrumental recordings display a status. Coverage and service availability vary. Unsupported media timelines disable synchronized following; playback controls remain available.

Scroll over the lyric area, use Ctrl+wheel, or press Up/Down to browse lyrics; visible lines keep their live playback highlighting. Choose **Resume lyrics** to follow again, or click a timed line to seek when supported. Wheel input outside the lyric area switches clock/player pages. The source name opens the scrollable session picker. Timing offset and mode are in Settings.

Compact lyrics are enabled by default and can be changed in Settings. When disabled or unavailable, the compact view shows a clock with the active source icon. The collapsed capsule displays the current timed lyric and adapts its width to the text, with a clock fallback when timing is unavailable. Before the next lyric starts, it shows the upcoming line in muted text, retaining the note icon and cover glow. During the final three seconds, the lyric and note gently pulse in brightness while playing; pausing stops the pulse, and the capsule itself stays steady. A baseline-aligned countdown appears only while the wait exceeds three seconds. Compact lyrics display the complete sentence without ellipsis; the capsule grows within the display width and reduces the text size when necessary to fit. Pause indicators follow playback only during long gaps before an upcoming line; completed lyrics retain their final position.

Lyrics cache lives in `%LOCALAPPDATA%\HiyoDyna\lyrics`, bounded to 128 entries. Successful matches expire after seven days; misses after five minutes. **Clear lyrics cache** removes only this cache. The visual treatment is inspired by [Spicy Lyrics](https://github.com/Spikerko/spicy-lyrics); HiyoDyna has no Spicetify or companion service dependency.

### Find lyrics

Choose **Find lyrics** in the player footer or **Find lyrics…** in the Island quick menu to search by an editable title and artist. The window has a current-track header, a search card, scrollable recording rows, and a fixed status/action footer. Results show provider badges, duration, and timing chips: **Words**, **Lines**, or **Unknown** until fetched. Initial, searching, selected-result, empty, provider/network error, and no-target states keep the next action clear. Known untimed results are filtered; a fetched recording must contain synchronized lyrics or be identified as instrumental before it can be applied. Select a recording and choose **Use selected lyrics**; the window closes immediately when the selection is queued. Your choice stays active until the track changes or lyrics are explicitly refreshed; changing the query or track cancels obsolete requests. Searching runs in the background and leaves media controls available. Manual choices apply to the current playback session and are not saved to the automatic-match cache.

### Settings, shortcuts, and fullscreen

Right-click the Island or tray icon for **Clock**, **Music player**, **Resume following lyrics**, **Find lyrics…**, **Fade and click through**, **Settings…**, and **Exit**. While click-through is active, its action becomes **Restore Island interaction**. Open Settings from this menu or the expanded gear for motion, bounce, shadow, accent, clock format, seconds, docking, lyrics, language, startup, and update options.

Settings opens in its own window: a searchable category sidebar with pages for Appearance, Motion, Clock & position, Music & lyrics, Application, and About, and grouped cards for each control. It can be moved, resized, minimized, and left open while using other apps; changes apply immediately, and the search field filters pages and items by name. Tab/Shift+Tab moves focus and Enter/Space activates the focused control.

Settings offers left, center, or right docking and an optional 8 or 16 px top gap. Ctrl+Alt+D is the default shortcut for temporary fading and click-through; capture and apply another combination in Settings. A conflict preserves the previous binding and shows an explanation. Use the tray's **Restore Island interaction** action if the shortcut is unavailable. Fullscreen apps covering the Island's monitor automatically retract and fade it; leaving fullscreen restores it with the selected page and click-through preference retained. Ordinary maximized windows keep it visible. The clock defaults to 24-hour time and also supports 12-hour time. Settings also offers **System**, **English**, or **Vietnamese**, applied immediately to open application windows.

### Accessibility

The Island exposes named controls and a seek slider through Windows UI Automation. The Find lyrics Search, Use selected lyrics, and Cancel controls and its result rows are exposed the same way. When focused through accessibility tools, Tab moves between controls, Enter/Space activates, Page Up/Down switches pages, Up/Down browses lyrics or sources, Left/Right seeks five seconds when supported, and Escape returns to the capsule.

## Auto-update

HiyoDyna updates itself from GitHub. It checks at startup and every 30 minutes. Select the update channel or run **Check for updates** in Settings. A manual check inspects the selected channel off the UI thread and reports published releases; it opens a release page only when requested. It does not download, install, or replace the app, while automatic checks still stage and apply new builds.

- **Build** follows pre-release builds from `main` (`pre-N`).
- **Stable** follows official releases; until the first official release exists it uses the newest pre-release.
- Downloads are verified with SHA-256 and a release signature before they are staged and applied; unsigned downloads are rejected.
- Log: `%LOCALAPPDATA%\HiyoDyna\auto-update.log`

The updater runs inside HiyoDyna. It starts a short-lived helper only while replacing the executable; there is no resident watcher and no Startup shortcut for updates.

## Uninstall

### Uninstall a release

Turn off **Start with Windows** in Settings, exit HiyoDyna, and delete `HiyoDyna.exe`. Delete `%APPDATA%\HiyoDyna` as well to remove your settings.

### Uninstall a source install

Use **Settings > Apps** or run:

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$env:LOCALAPPDATA\Programs\HiyoDyna\uninstall.ps1"
```

Add `-KeepSettings` to keep `%APPDATA%\HiyoDyna` and `%LOCALAPPDATA%\HiyoDyna`.

## Build

```powershell
cargo build --release
```

The executable is written to `target\release\hiyodyna.exe`.

## Releases

Download builds from the [Releases page](https://github.com/hiyo41/HiyoDyna/releases). Each release includes the raw executable and its SHA-256 and signature for the in-app updater, plus a zip with the executable, both READMEs, the license, and the Inter font license (`OFL.txt`).

Pre-releases are test builds from `main` and feed the Build channel. Official releases feed the Stable channel and include a full changelog.

Found a problem? [Open an issue](https://github.com/hiyo41/HiyoDyna/issues).

## Development

Run from source:

```powershell
cargo run --release
```

Run the checks before committing:

```powershell
.\scripts\check.ps1
```

CI runs the Rust checks and workflow policy check on `windows-latest`, and the site tests, type check, and build on Ubuntu.

## Debug log

`%LOCALAPPDATA%\HiyoDyna\debug.log` records timestamped, leveled lines (render timings, input, window lifecycle, errors, and panic backtraces) for bug reports. Lines are scrubbed of your profile folder and user name, and the file is capped at 16 MiB with 3 rotated generations (`.1`–`.3`). Settings → About also offers a copy-ready diagnostics block: system info plus this run's errors with counts and source locations.

Verbosity is controlled by `HIYODYNA_LOG_LEVEL` (`error|warn|info|debug|trace|off`, or per-category filters such as `render=trace,media=warn`) or the command-line equivalents `--log-level=…`, `--debug`, `--trace`, `--log-stderr`, `--log-file=<path>`, and `--log-max-mb=<n>`. Defaults are `info` (release) and `debug` (debug builds).

## Contributing

Contributions are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

GNU Affero General Public License v3.0 — see [LICENSE](LICENSE).

Bundled Inter fonts are licensed under the SIL Open Font License; see [assets/fonts/OFL.txt](assets/fonts/OFL.txt).
