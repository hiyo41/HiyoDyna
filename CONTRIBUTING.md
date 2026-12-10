# Contributing

Thanks for helping improve HiyoDyna. Bug reports, feature ideas, documentation fixes, and code changes are welcome.

## Before you start

- Search existing issues and pull requests.
- Open an issue before large changes so the approach can be discussed.
- Keep each pull request focused on one concern.

## Reporting bugs

Include the Windows version, steps to reproduce, expected and actual behavior, and any logs or screenshots. Settings live in `%APPDATA%\HiyoDyna\settings.ini`; mention non-default values that affect the bug.

## Development

Requirements and build commands are in the [README](README.md). Run `.\scripts\check.ps1` before committing; it runs formatting, Clippy, tests, and a locked build. CI runs the Rust checks and workflow policy check on Windows, plus the site checks in [site/README.md](site/README.md) on Ubuntu.

The app is Windows-only: native Win32 and Windows APIs with software rendering and GDI, no webview or JavaScript. It also uses Windows media sessions, HTTP for lyrics and updates, and UI Automation. Keep changes native and avoid new dependencies unless they are clearly justified.

## Website

The landing page lives in `site/` and is built with Astro for GitHub Pages. Development, tests, type check, and the deployed build are documented in [site/README.md](site/README.md); CI runs them on Ubuntu with `PAGES_BASE=/HiyoDyna`. The repository must have Pages enabled with Source = GitHub Actions before the first deploy.

Design context lives in `PRODUCT.md` and `DESIGN.md`. Run `npx impeccable install` locally for the design tooling; only `.impeccable/config.json` is tracked, and runtime files are ignored.

## Code map

| Area | Modules | Responsibility |
| --- | --- | --- |
| Entry | `src/main.rs` | Module wiring, update-helper dispatch, and fatal-error dialog |
| Island shell | `src/window.rs`, `src/animation.rs`, `src/geometry.rs`, `src/island_surface.rs` | Layered window and message loop, placement, spring states, continuous-corner geometry, work-area anchoring |
| Island drawing | `src/canvas.rs`, `src/render.rs`, `src/text.rs`, `src/theme.rs`, `src/compact.rs`, `src/compact_glow.rs` | Software canvas, shadow/background/halo, Inter masks, palette, compact lyrics, and cover glow |
| Clock and interaction | `src/clock.rs`, `src/hover.rs`, `src/presentation.rs`, `src/display.rs`, `src/fullscreen.rs`, `src/quick_menu.rs` | Time formatting, hover timing, page auto-selection, refresh pacing, fullscreen retract, and popup menus |
| Player | `src/player.rs`, `src/media.rs` | Player drawing/input and Windows media sessions, artwork, seek, and transport |
| Lyrics | `src/lyrics.rs`, `src/lyric_provider.rs`, `src/lyric_search.rs` | Timed lyric model and parsing, AMLL/LRCLIB/NetEase fetch and cache, and the Find lyrics window |
| Settings | `src/settings.rs`, `src/preferences.rs`, `src/i18n.rs`, `src/hotkey.rs`, `src/autostart.rs` | INI model and presets, Settings window, EN/VI catalog, global shortcut, and Run-key autostart |
| Native windows | `src/native_ui.rs`, `src/window_chrome.rs`, `src/dark_scrollbar.rs` | DIB surfaces and frame pumping, custom frame hit testing, and dark scrollbars |
| System integration | `src/tray.rs`, `src/tray_icon.rs`, `src/accessibility.rs`, `src/update.rs`, `src/sha256.rs`, `src/net.rs` | Tray menu and icon, UI Automation, staged updater and helper, SHA-256, and bounded HTTP |
| Scripts | `scripts/` | Per-user setup, uninstaller, and checks |

## Pull requests

- Explain the problem, the fix, and how you verified it.
- Add or update unit tests for platform-neutral logic when practical; UI changes need manual verification on Windows.
- Update documentation when behavior, settings, or defaults change.
- Use clear, English commit messages. Vietnamese is welcome in issues and pull requests with full diacritics.

## For AI agents

- Read [AGENTS.md](AGENTS.md) before changing code.
- Run `.\scripts\check.ps1` for Rust changes, or the checks in [site/README.md](site/README.md) for site changes; do not report success without their output.
- Keep diffs minimal and preserve existing behavior unless the task asks otherwise.
- Verify UI changes on Windows; never commit build output, local settings, or private notes.

## Maintainers

Release steps are in [RELEASING.md](RELEASING.md).

## License

By contributing, you agree that your changes are licensed under the [GNU AGPL v3.0](LICENSE).
