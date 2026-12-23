# PKiller

The fastest way to close apps on Windows 11 — a local-only process/app killer built in **Rust + GPUI**. Deliberately not a general Task Manager: one fast list, one-second refresh, and every destructive path behind an explicit confirmation.

No network access, no telemetry, no elevation prompt. Everything runs as your user, scoped to your session.

## Benchmarks (measured, not estimated)

Machine: 32 logical processors, Windows 11, session-scoped list of ~148 processes → 62 app groups. Measured 2026-12-21/22.

| Metric | Task Manager | pk-tickbench (data path) | PKiller (Rust/GPUI, debug) |
|---|---|---|---|
| Working set | 206.5 MB | **7.8 MB** | **~86–107 MB** |
| Private bytes | 136.4 MB | **1.5 MB** | — |
| CPU (one core, 5 s) | 8.12 % | **1.64 %** | **4.3–5.3 %** |

- The tick pipeline (enumerate → sample CPU → group → present) runs at **median 14.7 ms / p95 17.1 ms** per second in `pk-tickbench --seconds 20` — the same code path the app uses, off the UI thread.
- The Rust app beats Task Manager on both memory and CPU **with the full UI included**, on a debug build. A release build shrinks it further.
- Discipline: measure, publish, beat — every number above is reproducible on your machine via the in-app self-test.

### Measure it yourself

`Ctrl+Shift+P` → **Run self-test** runs 10 back-to-back bursts of the exact tick pipeline in-app and reports enumeration vs tick-pipeline median/p95/max, process/group counts, working-set delta, and live UI-pass time. Every number in this README is reproducible on your machine that way.

## Features

- **Six views**: Processes (grouped app rows with heat-tinted cells), Details (flat per-process, optional tree mode), Startup (enable/disable like Task Manager's Startup tab), Users, Services (stop/start behind confirmations), Performance (Task Manager-style graphs: CPU with per-core grid, memory, GPU, disk, network — totals bar on top).
- **Floating mini-window** (off by default — zero cost until enabled): live sparklines for CPU / memory / GPU / disk / network in a small always-on-top window. Toggle it from Settings, then switch each graph individually; drag it anywhere; glass backdrop when transparency is enabled; reopens where you left the setting after restart.
- **Preview card** (`Space`): command line, owning account, parent process, start time, plus a live CPU/memory sparkline for the selected group.
- **Command palette** (`Ctrl+Shift+P`): end selected, pause/resume updates, sort by memory, session log, saved views, self-test, language toggle.
- **Keyboard-first**: `Del` ends the selection, `/` focuses search, `Space` previews, `Esc` closes everything.
- **Right-click menu** on any row: end task, open file location, search online, copy name, and **End tree** (kills a process subtree — always behind a confirmation).
- **Column system**: drag to reorder, drag the edge to resize, show/hide columns from Settings; widths persist.
- **Window controls**: always-on-top toggle, window opacity, and a Background slider from structural lines to solid. Below the transparency threshold a real-time glass backdrop engine (live desktop blur with refraction) renders behind the window; above it, Mica depth. Glass look sliders: frost / tint / refraction / saturation.
- **Saved views**: built-in presets (Browsers / Dev tools / Messaging) filter the list like search does.
- **Session activity log**: what was closed this run — logged, not undone.
- **10 locales** (EN · TR · ES · IT · DE · FR · JA · ZH · KO · RU), 160 localized strings: auto-detected from Windows; the Language picker in Settings switches and persists the choice. Untranslated strings fall back to English by design.
- **Motion**: critically-damped spring expand/collapse (gated by the Windows reduced-motion setting), Mica or live-glass backdrop, window size/position memory with jitter guards.
- **Safety contract**: PID-reuse revalidation before every stop, no automatic elevation, confirmations for force-stop/batch/service-stop, other-session processes hidden, core processes excluded, CPU normalized 0–100 %.

## Screenshots

| Processes | Details | Startup |
|---|---|---|
| ![Processes view](screenshots/processes.png) | ![Details view](screenshots/details.png) | ![Startup view](screenshots/startup.png) |

Floating mini-window over the Processes view:

![Mini window](screenshots/mini-window.png)

## Install

Release assets attach per tag on GitHub Releases. Two install ways, both per-user with **no admin rights**:

- **Installer**: `PKiller-Setup-v1.2.0-win64.exe` — installs to `%LOCALAPPDATA%\Programs\PKiller`, adds a Start-menu shortcut, uninstall via Windows Settings.
- **Portable**: `PKiller-v1.2.0-win64.zip` — extract anywhere and run `PKiller.exe`; uninstall is deleting the folder.

The v1.2.0 binaries remain available while packaging for the newer tags (v1.3.0, v1.4.0) catches up; those tags ship source.

No services, no elevation, no ceremony either way.

## Build from source

Requirements: Rust (MSVC toolchain), Windows 11 SDK. From the `rust/` directory:

```powershell
cargo build -p pk-app            # binary at rust\target\debug\pk-app.exe
cargo test --workspace           # unit tests (model, grouper, stop planner), no device needed
```

## Architecture

| Crate | Role |
|---|---|
| `pk-core` | Zero-dependency model: groups, classifier, metrics, stop planner (tests included) |
| `pk-win` | Windows API layer: Toolhelp/PSAPI enumeration, PDH performance sampling (CPU per-core, memory, GPU, disk, network), graceful close + force stop, services (SCM), startup (StartupApproved), sessions (WTS), preview extras (command line, owner token), prefs |
| `pk-app` | GPUI application: window, chrome, all six views, floating mini-window, overlays, glass backdrop lifecycle, localization |
| `pk-tickbench` | Headless benchmark harness for the data path |

Threading model (never-wait discipline): a 1 Hz background task owns the snapshot source and CPU sampler; only finished groups cross to the UI thread. One-shot data (services, startup, sessions) and preview extras are fetched off-thread and delivered via `update_in`.

## Distribution & release

- **Release assets attach per tag**: unsigned per-user installer + portable zip. Current source tag: **v1.4.0**; binary packaging for the newest tags is in progress. A code-signed installer is a future candidate.
- MSIX/winget are future candidates.
- Release hygiene in place: `rust/target/` ignored, no credentials in repo, deploy keys live outside the tree.


## Planned

- **Mini graph window redesign**: it will change its orientation and look — placement options and visual style are being reworked.
- Mini-window position memory: a dragged position persists across restarts.
- Mini-window auto-resize when graphs are toggled on/off.

## License

MIT — see [LICENSE](LICENSE).