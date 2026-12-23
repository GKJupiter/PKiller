//! pkiller-app — the PKiller window on GPUI Kit.
//!
//! Phase 2 increment 1 (this file): plan chrome — TitleBar strip with the current view name next
//! to the app name, left nav rail, command bar (pause + End selected), status bar; REAL stop
//! wiring: pk-core::StopPlanner decides action + confirmation (ported rules), pk-win::stop
//! executes (WM_CLOSE graceful / TerminateProcess force, both PID-reuse revalidated); Details
//! flat list; selection + expand/collapse.
//!
//! Deferred to increment 2 (tracked in PKiller-PLAN.md): virtualized list (v_virtual_list),
//! search input, spring motion + number tweening, window-size memory, rail icons.

// No console window: PKiller is a GUI app — a cmd/conhost window on launch reads as
// "unsecure" to users and serves no purpose (all diagnostics go through the session log).
#![windows_subsystem = "windows"]
#![recursion_limit = "512"]  // gpui derive macros + #[test] expansion in the bin test target

extern crate gpui_kit as gpui;
use std::os::windows::process::CommandExt;

use std::collections::{HashMap, HashSet, VecDeque};
use std::borrow::Cow;
use std::time::{Duration, Instant};

use gpui::*;
use gpui_kit::base::StyledExt;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{Icon, Theme, ThemeMode, TitleBar};
use pk_core::model::{AppGroup, AppStopTarget, ProcessInfo, ServiceInfo, StartupEntry, StopAction, UserSession};
use pk_core::{CpuSampler, MetricsAggregator, ProcessListPresenter, SortDirection, SortMetric, SortOrder, StopPlanner};
use pk_win::SnapshotSource;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::ffi::c_void;

// ---------- window style control (suggestion 7: always-on-top + opacity) ----------
#[link(name = "user32")]
unsafe extern "system" {
    fn SetWindowPos(hwnd: *mut c_void, insert_after: *mut c_void, x: i32, y: i32, cx: i32, cy: i32, u_flags: u32) -> i32;
    fn GetSystemMetrics(i: i32) -> i32;
    fn GetWindowLongPtrW(hwnd: *mut c_void, idx: i32) -> isize;
    fn SetWindowLongPtrW(hwnd: *mut c_void, idx: i32, value: isize) -> isize;
    fn SetLayeredWindowAttributes(hwnd: *mut c_void, key: u32, alpha: u8, flags: u32) -> i32;
}
const GWL_EXSTYLE: i32 = -20;
const WS_EX_LAYERED: isize = 0x0008_0000;
const LWA_ALPHA: u32 = 0x02;
const SWP_NOSIZE: u32 = 0x0001;
const SWP_NOMOVE: u32 = 0x0002;
const SWP_NOACTIVATE: u32 = 0x0010;
/// Opacity slider range + track width (the bar is centered in the 430px settings card,
/// so its absolute left edge is deterministic: (win_w - 430)/2 + 105).
const OPACITY_MIN: f32 = 40.0;
const OPACITY_TRACK_W: f32 = 220.0;

// ---------- palette (UI plan §3.1 — dark Mica theme) ----------
fn accent() -> Rgba { rgb(0x0a84ff) }
fn danger() -> Rgba { rgb(0xff453a) }
fn ink() -> Rgba { rgb(0xececf1) }
fn white() -> Rgba { rgb(0xffffff) }
fn warning() -> Rgba { rgb(0xffd60a) }
fn ink_dim() -> Rgba { Rgba { r: 0.925, g: 0.925, b: 0.945, a: 0.64 } }
fn ink_faint() -> Rgba { Rgba { r: 0.925, g: 0.925, b: 0.945, a: 0.40 } }
fn transparent() -> Rgba { Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.0 } }
fn hover_bg() -> Rgba { Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.045 } }
fn selected_bg() -> Rgba { Rgba { r: 0.04, g: 0.52, b: 1.0, a: 0.13 } }
fn accent_soft() -> Rgba { Rgba { r: 0.04, g: 0.52, b: 1.0, a: 0.16 } }
fn danger_soft() -> Rgba { Rgba { r: 1.0, g: 0.27, b: 0.23, a: 0.14 } }
fn scrim_bg() -> Rgba { Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.38 } }
fn card_bg() -> Rgba { Rgba { r: 0.16, g: 0.16, b: 0.19, a: 0.94 } }

/// Liquid Glass edge: floating cards get a hairline rim so the material reads as glass.
fn card_rim() -> Rgba { Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.16 } }

/// Window backdrop follows the Background slider: below-solid alpha needs true transparency
/// (desktop shows through); at/above it, Mica gives the classic dark depth.
fn appearance_for_bg(bg: f32) -> WindowBackgroundAppearance {
    if bg >= 95.0 { WindowBackgroundAppearance::MicaBackdrop } else { WindowBackgroundAppearance::Transparent }
}

/// Probe/support hook: with PK_GLASS_DEBUG=1 the glass state machine appends transitions to
/// %TEMP%\pk-glass-state.txt. Silent otherwise; never panics.
fn glass_dbg(event: &str, why: &str) {
    if std::env::var_os("PK_GLASS_DEBUG").is_none() { return; }
    let Some(dir) = std::env::var_os("TEMP") else { return };
    use std::io::Write;
    let path = std::path::Path::new(&dir).join("pk-glass-state.txt");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs()).unwrap_or(0);
        let _ = writeln!(f, "{secs} {event} {why}");
    }
}
/// Near-solid dark base (UI plan §4 "near-solid content"). Mica's tint follows the system
/// theme/wallpaper — on a light-mode system it renders LIGHT and washes out the dark UI, so
/// the root carries its own dark base; a hint of backdrop still shows through at 4% alpha.
fn base_bg() -> Rgba { Rgba { r: 0.086, g: 0.086, b: 0.117, a: 0.96 } }

/// gpui quirk (root-caused 2026-12-22): click listeners are only registered for elements that
/// carry an ElementId — paint gates listener registration on `global_id`
/// (with_optional_state_mut), and id-less elements silently drop on_click while still inserting
/// a hitbox. IDs must be stable across re-renders of the same logical element: click state
/// (pending down → up pairing) is keyed by it, so per-render counters would break clicks.
fn click(
    el: Div,
    id: impl Into<ElementId>,
    f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let mut el = el;
    let ix = el.interactivity();
    ix.element_id = Some(id.into());
    ix.on_click(f);
    el
}

/// click() plus a right/middle-button listener. gpui dispatches aux clicks to a separate
/// listener set (interactivity.rs: on_click only ever fires for MouseButton::Left), so the
/// context-menu trigger must register here — verified in the fork source, probe-proven.
fn click_aux(
    el: Div,
    id: impl Into<ElementId>,
    f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    g: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let mut el = el;
    let ix = el.interactivity();
    ix.element_id = Some(id.into());
    ix.on_click(f);
    ix.on_aux_click(g);
    el
}

// ---------- prototype-fidelity helpers (exact SVGs from PRkiller-prototype.html) ----------
// Rendered via Icon::data() so the Rust UI matches the approved design; stroke=currentColor
// inherits the enclosing text_color like the prototype's CSS.
const SVG_ACTIVITY: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><polyline points="22 12 18 12 15 21 9 3 6 12 2 12"/></svg>"##;
const SVG_LIST: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><line x1="4" y1="7" x2="20" y2="7"/><line x1="4" y1="12" x2="20" y2="12"/><line x1="4" y1="17" x2="20" y2="17"/></svg>"##;
const SVG_STARTUP: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><line x1="12" y1="19" x2="12" y2="6"/><polyline points="6,11 12,5 18,11"/><line x1="5" y1="21" x2="19" y2="21"/></svg>"##;
const SVG_USERS: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="M15 19.5v-1.2a3.5 3.5 0 0 0-3.5-3.5H6.5A3.5 3.5 0 0 0 3 18.3v1.2"/><circle cx="9" cy="8" r="3.2"/><path d="M16.5 11.2a3 3 0 1 0-1.9-5.3"/><path d="M21 19.4v-1a3.3 3.3 0 0 0-2.4-3.1"/></svg>"##;
const SVG_SERVICES: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="3.2"/><line x1="12" y1="2.8" x2="12" y2="5.4"/><line x1="12" y1="18.6" x2="12" y2="21.2"/><line x1="2.8" y1="12" x2="5.4" y2="12"/><line x1="18.6" y1="12" x2="21.2" y2="12"/><line x1="5.3" y1="5.3" x2="7.1" y2="7.1"/><line x1="16.9" y1="16.9" x2="18.7" y2="18.7"/><line x1="5.3" y1="18.7" x2="7.1" y2="16.9"/><line x1="16.9" y1="7.1" x2="18.7" y2="5.3"/></svg>"##;
const SVG_SEARCH: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><circle cx="11" cy="11" r="7"/><line x1="16.5" y1="16.5" x2="21" y2="21"/></svg>"##;
/// Settings gear — same lucide geometry the kit icon set ships (ISC), stroke-matched to the rail icons.
const SVG_GEAR: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z"/><circle cx="12" cy="12" r="3"/></svg>"##;

/// The original PKiller icon (multi-size .ico), embedded for WM_SETICON at startup.
const TASKBAR_ICO: &[u8] = include_bytes!("../assets/pkiller.ico");

/// The original PKiller square logo (44px PNG with rounded corners + transparency),
/// served through the app asset source so gpui's raster pipeline paints it full-color.
const MARK_PNG: &[u8] = include_bytes!("../assets/pkiller-mark.png");

// ---------- localization (PLAN Phase 3: TR + EN JSON from day one) ----------
// Key = the English source string; a missing entry falls back to the key itself, so
// untranslated copy degrades to English instead of breaking. Templates use {0}/{1}.
const EN_JSON: &str = include_str!("../locales/en.json");

/// All embedded locale tables, picker order. Adding a language = drop in its JSON + one row here.
const LOCALE_FILES: [(&str, &str); 10] = [
    ("en", EN_JSON),
    ("tr", include_str!("../locales/tr.json")),
    ("es", include_str!("../locales/es.json")),
    ("it", include_str!("../locales/it.json")),
    ("de", include_str!("../locales/de.json")),
    ("fr", include_str!("../locales/fr.json")),
    ("ja", include_str!("../locales/ja.json")),
    ("zh", include_str!("../locales/zh.json")),
    ("ko", include_str!("../locales/ko.json")),
    ("ru", include_str!("../locales/ru.json")),
];

/// Language codes; native names are proper nouns — never translated (same rule as the brand).
const LANG_CODES: [&str; 10] = ["en", "tr", "es", "it", "de", "fr", "ja", "zh", "ko", "ru"];
const LANG_NAMES: [(&str, &str); 10] = [
    ("en", "English"), ("tr", "Türkçe"), ("es", "Español"), ("it", "Italiano"),
    ("de", "Deutsch"), ("fr", "Français"), ("ja", "日本語"), ("zh", "中文"),
    ("ko", "한국어"), ("ru", "Русский"),
];

struct L10n {
    lang: String, // one of LANG_CODES
    en: std::collections::HashMap<String, String>,
    tables: std::collections::HashMap<String, std::collections::HashMap<String, String>>,
}

impl L10n {
    fn load() -> Self {
        let parse = |s: &str| {
            serde_json::from_str::<std::collections::HashMap<String, String>>(s).unwrap_or_default()
        };
        let mut en = std::collections::HashMap::new();
        let mut tables = std::collections::HashMap::new();
        for (code, json) in LOCALE_FILES {
            let map = parse(json);
            if code == "en" {
                en = map;
            } else {
                tables.insert(code.to_string(), map);
            }
        }
        Self { lang: detect_lang(), en, tables }
    }

    fn t(&self, key: &str) -> String {
        let map = if self.lang == "en" {
            &self.en
        } else {
            self.tables.get(self.lang.as_str()).unwrap_or(&self.en)
        };
        map.get(key).cloned().unwrap_or_else(|| key.to_string())
    }

    /// Template substitution for status messages with dynamic parts.
    fn t_fmt(&self, key: &str, a: &str, b: &str) -> String {
        self.t(key).replace("{0}", a).replace("{1}", b)
    }

    /// Three-part template substitution (totals line and friends).
    fn t_fmt3(&self, key: &str, a: &str, b: &str, c: &str) -> String {
        self.t(key).replace("{0}", a).replace("{1}", b).replace("{2}", c)
    }
}

fn lang_file_path() -> Option<std::path::PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|d| std::path::Path::new(&d).join("Prkiller").join("lang.txt"))
}

/// Language choice: persisted override (Language picker) wins; else system locale seeds it.
fn detect_lang() -> String {
    if let Some(p) = lang_file_path() {
        if let Ok(s) = std::fs::read_to_string(p) {
            let s = s.trim().to_lowercase();
            if LANG_CODES.contains(&s.as_str()) {
                return s;
            }
        }
    }
    let loc = pk_win::prefs::system_locale().to_lowercase();
    for code in ["tr", "es", "it", "de", "fr", "ja", "zh", "ko", "ru"] {
        if loc.starts_with(code) {
            return code.to_string();
        }
    }
    "en".to_string()
}

fn persist_lang(lang: &str) {
    if let Some(p) = lang_file_path() {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(p, lang);
    }
}

// ---------- layout/theme prefs (layout.json — hand-rolled like window.txt, serde_json for I/O) ----------
fn layout_path() -> Option<std::path::PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|d| std::path::Path::new(&d).join("Prkiller").join("layout.json"))
}

/// Theme choice: "dark" (default) or "glass". Glass rendering arrives in a future update;
/// the choice persists now so the UI never forgets it. Corrupt/missing file → dark.
fn load_theme() -> String {
    let Some(path) = layout_path() else { return "dark".to_string() };
    let Ok(text) = std::fs::read_to_string(path) else { return "dark".to_string() };
    serde_json::from_str::<serde_json::Value>(&text).ok()
        .and_then(|v| v.get("theme").and_then(|t| t.as_str()).map(|s| s.to_string()))
        .filter(|s| s == "dark" || s == "glass")
        .unwrap_or_else(|| "dark".to_string())
}

/// Row context-menu state (right-click): target snapshot + cursor position, so the overlay
/// never borrows from `groups` during render.
struct CtxMenu { key: String, name: String, path: Option<String>, x: f32, y: f32 }

/// Percent-encode for the "Search online" URL (keeps alphanumerics and -_.~ literal).
fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

/// Performance-tab sub-views — mirrors Task Manager's per-component pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PerfMetric { Cpu, Memory, Disk, Network, Gpu }

impl PerfMetric {
    const ALL: [PerfMetric; 5] = [
        PerfMetric::Cpu, PerfMetric::Memory, PerfMetric::Disk, PerfMetric::Network, PerfMetric::Gpu,
    ];

    fn label(self) -> &'static str {
        match self {
            PerfMetric::Cpu => "CPU",
            PerfMetric::Memory => "Memory",
            PerfMetric::Disk => "Disk",
            PerfMetric::Network => "Network",
            PerfMetric::Gpu => "GPU",
        }
    }

    fn from_label(s: &str) -> PerfMetric {
        Self::ALL.iter().copied().find(|m| m.label() == s).unwrap_or(Self::Cpu)
    }
}

fn load_perf_view() -> PerfMetric {
    let Some(path) = layout_path() else { return PerfMetric::Cpu };
    let Ok(text) = std::fs::read_to_string(path) else { return PerfMetric::Cpu };
    serde_json::from_str::<serde_json::Value>(&text).ok()
        .and_then(|v| v.get("perf_view").and_then(|t| t.as_str()).map(|s| s.to_string()))
        .map(|s| PerfMetric::from_label(&s))
        .unwrap_or(PerfMetric::Cpu)
}

fn save_perf_view(m: PerfMetric) {
    let Some(path) = layout_path() else { return };
    let mut v = std::fs::read_to_string(&path).ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    v["perf_view"] = serde_json::json!(m.label());
    if let Some(dir) = path.parent() { let _ = std::fs::create_dir_all(dir); }
    let _ = std::fs::write(path, serde_json::to_string_pretty(&v).unwrap_or_default());
}

/// Active column-header drag: resize or reorder. `moved` accumulates |dx| so a plain click
/// (sort toggle) is never confused with a drag that happens to end on the same header.
struct ColDrag { key: String, resize: bool, start_x: f32, start_w: f32, last_x: f32, moved: f32 }

/// Active rail-tab drag (reorder); `moved` distinguishes it from a view-switch click.
struct TabDrag { key: String, last_y: f32, moved: f32 }

const DEFAULT_COL_ORDER: [&str; 7] = ["PROCS", "CPU", "MEMORY", "DISK", "READ", "WRITE", "COMMIT"];
const DEFAULT_TAB_ORDER: [&str; 6] = ["Processes", "Details", "Startup", "Users", "Services", "Performance"];

/// Column order + widths from layout.json; unknown/missing entries fall back to defaults.
fn load_col_prefs() -> (Vec<String>, HashMap<String, f32>) {
    let mut order: Vec<String> = Vec::new();
    let mut widths: HashMap<String, f32> = DEFAULT_COL_ORDER.iter()
        // Tightened resource columns (2026-12-23): names were getting squeezed — the fixed
        // columns used to total 616px; now 480px, so NAME (flex_1) gains ~136px. All stay
        // above the 56px resize clamp and still fit their widest values ("100.0%", "12.4 MB/s").
        .map(|k| (k.to_string(), match *k {
            "PROCS" => 56.0, "CPU" => 62.0, "MEMORY" => 84.0, "DISK" => 72.0,
            "READ" => 66.0, "WRITE" => 66.0, "COMMIT" => 74.0, _ => 104.0,
        }))
        .collect();
    if let Some(path) = layout_path() {
        if let Ok(text) = std::fs::read_to_string(path) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some(arr) = v.get("col_order").and_then(|a| a.as_array()) {
                    for item in arr {
                        if let Some(s) = item.as_str() {
                            if DEFAULT_COL_ORDER.contains(&s) && !order.iter().any(|x| x == s) {
                                order.push(s.to_string());
                            }
                        }
                    }
                }
                if let Some(obj) = v.get("col_widths").and_then(|o| o.as_object()) {
                    for (k, val) in obj {
                        if DEFAULT_COL_ORDER.contains(&k.as_str()) {
                            if let Some(f) = val.as_f64() {
                                widths.insert(k.clone(), (f as f32).clamp(56.0, 320.0));
                            }
                        }
                    }
                }
            }
        }
    }
    for d in DEFAULT_COL_ORDER {
        if !order.iter().any(|x| x == d) { order.push(d.to_string()); }
    }
    (order, widths)
}

fn load_col_hidden() -> HashSet<String> {
    let Some(path) = layout_path() else { return HashSet::new() };
    let Ok(text) = std::fs::read_to_string(path) else { return HashSet::new() };
    serde_json::from_str::<serde_json::Value>(&text).ok()
        .and_then(|v| v.get("col_hidden").and_then(|a| a.as_array()).cloned())
        .map(|arr| arr.iter().filter_map(|x| x.as_str())
            .filter(|s| DEFAULT_COL_ORDER.contains(s))
            .map(|s| s.to_string()).collect())
        .unwrap_or_default()
}

fn save_col_hidden(hidden: &HashSet<String>) {
    let Some(path) = layout_path() else { return };
    let mut v = std::fs::read_to_string(&path).ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    v["col_hidden"] = serde_json::json!(hidden.iter().collect::<Vec<_>>());
    if let Some(dir) = path.parent() { let _ = std::fs::create_dir_all(dir); }
    let _ = std::fs::write(path, serde_json::to_string_pretty(&v).unwrap_or_default());
}

fn save_col_prefs(order: &[String], widths: &HashMap<String, f32>) {
    let Some(path) = layout_path() else { return };
    let mut v = std::fs::read_to_string(&path).ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    v["col_order"] = serde_json::json!(order);
    let wmap: serde_json::Map<String, serde_json::Value> = widths.iter()
        .map(|(k, w)| (k.clone(), serde_json::json!(w))).collect();
    v["col_widths"] = serde_json::Value::Object(wmap);
    if let Some(dir) = path.parent() { let _ = std::fs::create_dir_all(dir); }
    let _ = std::fs::write(path, serde_json::to_string_pretty(&v).unwrap_or_default());
}

/// Glass look params (frost/tint/refraction/saturation, 0-100) from layout.json;
/// defaults = the engine's shipped look.
fn load_look() -> [f32; 4] {
    let dflt = [52.0f32, 50.0, 67.0, 62.0];
    let Some(path) = layout_path() else { return dflt };
    let Ok(text) = std::fs::read_to_string(path) else { return dflt };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { return dflt };
    let mut out = dflt;
    for (i, key) in ["look_frost", "look_tint", "look_refraction", "look_saturation"].iter().enumerate() {
        if let Some(f) = v.get(*key).and_then(|a| a.as_f64()) {
            out[i] = (f as f32).clamp(0.0, 100.0);
        }
    }
    out
}

fn save_look(look: &[f32; 4]) {
    let Some(path) = layout_path() else { return };
    let mut v = std::fs::read_to_string(&path).ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    for (i, key) in ["look_frost", "look_tint", "look_refraction", "look_saturation"].iter().enumerate() {
        v[*key] = serde_json::json!(look[i]);
    }
    if let Some(dir) = path.parent() { let _ = std::fs::create_dir_all(dir); }
    let _ = std::fs::write(path, serde_json::to_string_pretty(&v).unwrap_or_default());
}

/// Mini-window prefs (on/off + per-graph visibility) from layout.json. Off by default.
fn load_mini() -> (bool, [bool; 5]) {
    let Some(path) = layout_path() else { return (false, [true; 5]) };
    let Ok(text) = std::fs::read_to_string(path) else { return (false, [true; 5]) };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { return (false, [true; 5]) };
    let on = v.get("mini_on").and_then(|a| a.as_bool()).unwrap_or(false);
    let mut graphs = [true; 5];
    if let Some(arr) = v.get("mini_graphs").and_then(|a| a.as_array()) {
        for (i, g) in graphs.iter_mut().enumerate() {
            if let Some(b) = arr.get(i).and_then(|a| a.as_bool()) { *g = b; }
        }
    }
    (on, graphs)
}

fn save_mini(on: bool, graphs: &[bool; 5]) {
    let Some(path) = layout_path() else { return };
    let mut v = std::fs::read_to_string(&path).ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    v["mini_on"] = serde_json::json!(on);
    v["mini_graphs"] = serde_json::json!(graphs);
    if let Some(dir) = path.parent() { let _ = std::fs::create_dir_all(dir); }
    let _ = std::fs::write(path, serde_json::to_string_pretty(&v).unwrap_or_default());
}

fn load_tab_order() -> Vec<String> {
    let mut order: Vec<String> = Vec::new();
    if let Some(path) = layout_path() {
        if let Ok(text) = std::fs::read_to_string(path) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some(arr) = v.get("tab_order").and_then(|a| a.as_array()) {
                    for item in arr {
                        if let Some(s) = item.as_str() {
                            if DEFAULT_TAB_ORDER.contains(&s) && !order.iter().any(|x| x == s) {
                                order.push(s.to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    for d in DEFAULT_TAB_ORDER {
        if !order.iter().any(|x| x == d) { order.push(d.to_string()); }
    }
    order
}

fn save_tab_order(order: &[String]) {
    let Some(path) = layout_path() else { return };
    let mut v = std::fs::read_to_string(&path).ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    v["tab_order"] = serde_json::json!(order);
    if let Some(dir) = path.parent() { let _ = std::fs::create_dir_all(dir); }
    let _ = std::fs::write(path, serde_json::to_string_pretty(&v).unwrap_or_default());
}

/// Merge-write one key into layout.json (future keys — column/tab order — survive).
fn save_theme(theme: &str) {
    let Some(path) = layout_path() else { return };
    let mut v = std::fs::read_to_string(&path).ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    v["theme"] = serde_json::json!(theme);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, serde_json::to_string_pretty(&v).unwrap_or_default());
}

/// Suggestion 5 persistence: Details hierarchy mode.
fn load_details_tree() -> bool {
    let Some(path) = layout_path() else { return false };
    let Ok(text) = std::fs::read_to_string(path) else { return false };
    serde_json::from_str::<serde_json::Value>(&text).ok()
        .and_then(|v| v.get("details_tree").and_then(|a| a.as_bool()))
        .unwrap_or(false)
}

fn save_details_tree(on: bool) {
    let Some(path) = layout_path() else { return };
    let mut v = std::fs::read_to_string(&path).ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    v["details_tree"] = serde_json::json!(on);
    if let Some(dir) = path.parent() { let _ = std::fs::create_dir_all(dir); }
    let _ = std::fs::write(path, serde_json::to_string_pretty(&v).unwrap_or_default());
}

/// Suggestion 7 persistence: always-on-top + opacity in layout.json.
fn load_win_style() -> (bool, f32, f32) {
    // Background-slider default preserves each theme's current look: glass stays translucent.
    let bg_dflt = if load_theme() == "glass" { 35.0 } else { 96.0 };
    let Some(path) = layout_path() else { return (false, 100.0, bg_dflt) };
    let Ok(text) = std::fs::read_to_string(path) else { return (false, 100.0, bg_dflt) };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { return (false, 100.0, bg_dflt) };
    let aot = v.get("aot").and_then(|a| a.as_bool()).unwrap_or(false);
    let op = v.get("opacity").and_then(|a| a.as_f64()).unwrap_or(100.0) as f32;
    let bg = v.get("bg_opacity").and_then(|a| a.as_f64()).unwrap_or(bg_dflt as f64) as f32;
    (aot, op.clamp(OPACITY_MIN, 100.0), bg.clamp(0.0, 100.0))
}

fn save_win_style(aot: bool, opacity_pct: f32, bg_opacity: f32) {
    let Some(path) = layout_path() else { return };
    let mut v = std::fs::read_to_string(&path).ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    v["aot"] = serde_json::json!(aot);
    v["opacity"] = serde_json::json!(opacity_pct);
    v["bg_opacity"] = serde_json::json!(bg_opacity);
    if let Some(dir) = path.parent() { let _ = std::fs::create_dir_all(dir); }
    let _ = std::fs::write(path, serde_json::to_string_pretty(&v).unwrap_or_default());
}

/// Asset source wrapper: serves the embedded PKiller mark, delegates everything else
/// (kit's bundled lucide icons etc.) to gpui-kit's default source. Needed because gpui
/// paints SVG elements as monochrome masks — full-color art must go through raster images.
struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path.ends_with("pkiller-mark.png") {
            return Ok(Some(Cow::Borrowed(MARK_PNG)));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_kit::assets::Assets.list(path)
    }
}
const SVG_PAUSE: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><line x1="9" y1="6" x2="9" y2="18"/><line x1="15" y1="6" x2="15" y2="18"/></svg>"##;
const SVG_PLAY: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><polyline points="7,5 19,12 7,19"/></svg>"##;
const SVG_GAUGE: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="m12 14 4-4"/><path d="M3.34 19a10 10 0 1 1 17.32 0"/></svg>"##;
const SVG_POWER: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="M18.4 6.6a9 9 0 1 1-12.8 0"/><line x1="12" y1="2.5" x2="12" y2="11"/></svg>"##;

/// App-icon background — mirrors the prototype's hueOf(): h*31+char hash → hue, hsl(hue,42%,46%).
fn app_icon_bg(name: &str) -> Rgba {
    let mut h: u32 = 0;
    for ch in name.chars() {
        h = h.wrapping_mul(31).wrapping_add(ch as u32);
    }
    hsl_to_rgb((h % 360) as f32, 0.42, 0.46)
}

fn hsl_to_rgb(h_deg: f32, s: f32, l: f32) -> Rgba {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h_deg / 60.0;
    let x = c * (1.0 - ((hp % 2.0) - 1.0).abs());
    let (r1, g1, b1) = if hp < 1.0 { (c, x, 0.0) }
    else if hp < 2.0 { (x, c, 0.0) }
    else if hp < 3.0 { (0.0, c, x) }
    else if hp < 4.0 { (0.0, x, c) }
    else if hp < 5.0 { (x, 0.0, c) }
    else { (c, 0.0, x) };
    let m = l - c / 2.0;
    Rgba { r: r1 + m, g: g1 + m, b: b1 + m, a: 1.0 }
}

/// Green heat ramp for usage cells: higher percent → deeper green (alpha ramp over the dark
/// base). 0% stays a faint tint; 100% is a solid saturated chip.
fn heat_bg(pct: f64) -> Rgba {
    let a = 0.06 + (pct.clamp(0.0, 100.0) / 100.0) * 0.40;
    Rgba { r: 0.13, g: 0.78, b: 0.42, a: a as f32 }
}

/// UI-side search filter — mirrors pk-core's present() predicate so typing filters instantly
/// without round-tripping the tick pipeline. `q` must already be lowercased+trimmed.
fn matches_search(g: &AppGroup, q: &str) -> bool {
    if q.is_empty() {
        return true;
    }
    g.display_name.to_lowercase().contains(q)
        || g.processes.iter().any(|p| p.name.to_lowercase().contains(q))
}

/// Details-tab filter: process name, PID string, or owning group name (prototype parity).

fn details_matches(p: &ProcessInfo, q: &str, pid_group: &HashMap<i32, String>) -> bool {
    if q.is_empty() {
        return true;
    }
    p.name.to_lowercase().contains(q)
        || p.pid.to_string().contains(q)
        || pid_group.get(&p.pid).map(|g| g.to_lowercase().contains(q)).unwrap_or(false)
}

// ---------- window-size memory (increment 2: remembered prefs) ----------
fn default_window_bounds() -> Bounds<Pixels> {
    Bounds { origin: point(px(120.), px(120.)), size: size(px(960.), px(720.)) }
}

fn window_settings_path() -> Option<std::path::PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|d| std::path::Path::new(&d).join("Prkiller").join("window.txt"))
}

/// Stored as "x,y,w,h" in px — hand-rolled to avoid a serde dep for four numbers.
fn load_window_bounds() -> Option<Bounds<Pixels>> {
    let text = std::fs::read_to_string(window_settings_path()?).ok()?;
    let mut it = text.trim().split(',');
    let mut num = || it.next().and_then(|v| v.trim().parse::<f32>().ok());
    let (Some(x), Some(y), Some(w), Some(h)) = (num(), num(), num(), num()) else { return None };
    if w < 100.0 || h < 100.0 || x.abs() > 10_000.0 || y.abs() > 10_000.0 {
        return None; // sanity guard against a corrupt file
    }
    Some(Bounds::new(point(px(x), px(y)), size(px(w), px(h))))
}

fn save_window_bounds(b: Bounds<Pixels>) {
    let Some(path) = window_settings_path() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(
        path,
        format!(
            "{},{},{},{}",
            f32::from(b.origin.x),
            f32::from(b.origin.y),
            f32::from(b.size.width),
            f32::from(b.size.height)
        ),
    );
}

// ---------- views ----------
#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewKind { Processes, Details, Startup, Users, Services, Performance }

impl ViewKind {
    const ALL: [ViewKind; 6] = [
        ViewKind::Processes,
        ViewKind::Details,
        ViewKind::Startup,
        ViewKind::Users,
        ViewKind::Services,
        ViewKind::Performance,
    ];

    /// Persisted tab order stores labels; resolve back to variants (unknown → Processes).
    fn from_label(s: &str) -> ViewKind {
        Self::ALL.iter().copied().find(|v| v.label() == s).unwrap_or(Self::Processes)
    }

    fn label(self) -> &'static str {
        match self {
            ViewKind::Processes => "Processes",
            ViewKind::Details => "Details",
            ViewKind::Startup => "Startup",
            ViewKind::Users => "Users",
            ViewKind::Services => "Services",
            ViewKind::Performance => "Performance",
        }
    }
}

/// A confirmation awaiting the user — built from StopPlanner's verbatim ported strings.
struct PendingStop {
    action: StopAction,
    title: String,
    body: String,
    targets: Vec<AppStopTarget>,
}

/// Non-process confirmations. Service stop is destructive-adjacent (prototype: danger dialog);
/// startup toggling is instant + reversible like Task Manager's own switch, so it never dialogs.
enum PendingOp {
    ServiceStop { name: String },
}

pub struct Pkiller {
    view: ViewKind,
    groups: Vec<AppGroup>,
    flat: Vec<ProcessInfo>,
    selected: HashSet<String>, // group keys — stable across re-sorts
    expanded: HashSet<String>,
    /// Spring progress per group key (0=closed, 1=open) driving the expand/collapse animation.
    expand_springs: HashMap<String, SpringState>,
    /// Generation counter per key: a newer pump supersedes an in-flight one (interruptibility).
    expand_gens: HashMap<String, u64>,
    /// Windows "animations off" → springs jump straight to target (a11y spec: motion reduced).
    reduced_motion: bool,
    /// Command palette (Ctrl+Shift+P) — overlay card with filtered commands.
    palette_open: bool,
    palette_focused: bool,
    palette_input: Option<Entity<InputState>>,
    /// Taskbar/alt-tab icon applied once per process via WM_SETICON.
    window_icon_set: bool,
    /// Retains keystroke-interceptor subscriptions — dropping a Subscription unsubscribes it.
    shortcut_subs: Vec<Subscription>,
    paused: bool,
    tick: u64,
    status_note: Option<String>,
    pending_stop: Option<PendingStop>,
    pending_op: Option<PendingOp>,
    tick_started: bool,
    /// Search box entity — created once in render() (needs window + cx; command_bar takes &self).
    search_input: Option<Entity<InputState>>,
    /// Header-driven sort; re-applied to every tick arrival so user choice survives refreshes.
    sort: SortOrder,
    /// Display-only per-group IO rate (bytes/sec), computed from cumulative deltas in the tick.
    io_rate: HashMap<String, f64>,
    prev_io: HashMap<String, u64>,
    /// Per-group disk read/write split rates (bytes/sec) + their cumulative trackers.
    io_read_rate: HashMap<String, f64>,
    io_write_rate: HashMap<String, f64>,
    prev_io_read: HashMap<String, u64>,
    prev_io_write: HashMap<String, u64>,
    /// Last-persisted window bounds; the tick loop saves whenever live bounds diverge.
    last_saved_bounds: Bounds<Pixels>,
    /// Phase-3 tab data (fetched once off-thread at startup; None = still loading).
    startup: Option<Vec<StartupEntry>>,
    services: Option<Vec<ServiceInfo>>,
    sessions: Option<Vec<UserSession>>,
    /// Per-process IO rate (bytes/sec) for the Details disk column + pid→group map for icons.
    io_rate_pid: HashMap<i32, f64>,
    prev_io_pid: HashMap<i32, u64>,
    pid_group: HashMap<i32, String>,
    /// Session activity log — every completed app-stop action ("can't un-kill; log instead").
    session_log: Vec<LogEntry>,
    session_log_open: bool,
    /// Active saved view (index into VIEW_PRESETS); None = no view filter.
    active_view: Option<usize>,
    /// Space-preview card (DirectLook-style): open flag + selected group key + fetched extras.
    preview_open: bool,
    preview_key: Option<String>,
    preview_extra: Option<PreviewExtra>,
    /// Per-group sparkline history for the preview card: (cpu %, mem MB), capped at 60 samples.
    hist: HashMap<String, (VecDeque<f64>, VecDeque<f64>)>,
    /// Phase-4 self-test: running flag, last result, open card, and live UI-pass timing.
    self_test_running: bool,
    self_test: Option<SelfTestResult>,
    self_test_open: bool,
    last_render_us: f64,
    /// UI language — loaded once at startup; the Language picker persists the choice.
    l10n: L10n,
    lang_picker_open: bool,
    /// Manual list scroll offset (px) per view key. gpui-fast never lets kit's overflow
    /// wrapper overflow (the area stretches to content height → dead wheel + no bar), so
    /// scrolling is driven here via on_scroll_wheel + a custom draggable scrollbar.
    scroll_off: HashMap<String, f32>,
    gear_top: f32,
    /// Active thumb drag: (view key, cursor y at grab, offset at grab). Self-heals when the
    /// button releases outside the window (mouse-move without pressed_button clears it).
    scroll_drag: Option<(String, f32, f32)>,
    /// List viewport height (px): window height minus fixed chrome (title 34 + command 54
    /// + header 34 + status 32 = 154). Refreshed every render; window is resizable.
    viewport_h: f32,
    /// Settings / keyboard-shortcuts overlay — gear button pinned to the rail bottom.
    settings_open: bool,
    /// Theme choice ("dark" | "glass"), persisted in layout.json. Glass visuals are a
    /// future update; the selection is remembered now.
    theme: String,
    /// Processes data-column order + widths (persisted). NAME stays the flexible anchor.
    col_order: Vec<String>,
    col_widths: HashMap<String, f32>,
    col_drag: Option<ColDrag>,
    /// A column drag just ended with real movement — eats the next sort click.
    just_col_dragged: bool,
    /// Rail tab order (labels), persisted; drag-reorder like columns.
    tab_order: Vec<String>,
    tab_drag: Option<TabDrag>,
    just_tab_dragged: bool,
    /// Latest system-wide performance sample (Performance tab + Processes totals bar).
    perf: Option<pk_win::perf::PerfSample>,
    /// Ring buffers for Performance-tab graphs — 60 samples ≈ 1 minute at 1 Hz.
    perf_hist_cpu: VecDeque<f32>,
    /// Per-core CPU snapshots (suggestion 6): each entry = all cores' % at one tick.
    perf_hist_cores: VecDeque<Vec<f32>>,
    perf_hist_mem_pct: VecDeque<f32>,
    perf_hist_disk: VecDeque<f32>,
    perf_hist_net_rx: VecDeque<f32>,
    perf_hist_net_tx: VecDeque<f32>,
    perf_hist_gpu_mb: VecDeque<f64>,
    /// Selected Performance sub-view (persisted in layout.json).
    perf_view: PerfMetric,
    /// Open row context menu (right-click), if any.
    ctx_menu: Option<CtxMenu>,
    /// Columns hidden via the settings picker (persisted in layout.json).
    col_hidden: HashSet<String>,
    /// Suggestion 5: Details tab hierarchy mode (DFS parent→child order + indent).
    details_tree: bool,
    /// Suggestion 7: always-on-top + window opacity (persisted in layout.json).
    aot: bool,
    opacity_pct: f32,
    /// Background-slider alpha (0-100): 0 = no base fill (lines only), 100 = solid dark.
    bg_opacity: f32,
    hwnd_val: Option<isize>,
    /// Glass engine state machine: bounded retries, then the
    /// app's own translucent fill stays as the backdrop for good.
    glass_retries: u8,
    glass_next_retry_tick: u64,
    glass_running_logged: bool,
    /// Glass look (0-100 each), persisted; fed to rf_glass::set_look live.
    look_frost: f32,
    look_tint: f32,
    look_refraction: f32,
    look_saturation: f32,
    /// Mean brightness behind the glass (engine readback), for the adaptive wash. None = no glass.
    backdrop_lum: Option<f32>,
    /// Floating mini-window: OFF by default (zero cost until enabled); the shared snapshot is
    /// fed at 1 Hz only while it is open. Graph visibility lives in the snapshot itself.
    mini_on: bool,
    mini_snap: std::sync::Arc<std::sync::Mutex<MiniSnapshot>>,
    mini_glass: u8,        // 0 = none, 1 = attach attempted, 2+ = settled
    mini_topmost: bool,
    win_style_applied: bool,
    /// Window size cache for overlay clamping (updated each render).
    win_w: f32,
    win_h: f32,
    /// One-shot system identity (CPU/GPU/NIC names, core count) for info panels.
    sys_info: pk_win::perf::SysInfo,
}

impl Pkiller {
    fn new() -> Self {
        let (col_order, col_widths) = load_col_prefs();
        Pkiller {
            view: ViewKind::Processes,
            groups: Vec::new(),
            flat: Vec::new(),
            selected: HashSet::new(),
            expanded: HashSet::new(),
            expand_springs: HashMap::new(),
            expand_gens: HashMap::new(),
            reduced_motion: pk_win::prefs::reduced_motion(),
            palette_open: false,
            palette_focused: false,
            palette_input: None,
            window_icon_set: false,
            shortcut_subs: Vec::new(),
            paused: false,
            tick: 0,
            status_note: None,
            pending_stop: None,
            pending_op: None,
            tick_started: false,
            search_input: None,
            sort: SortOrder::DEFAULT,
            io_rate: HashMap::new(),
            prev_io: HashMap::new(),
            io_read_rate: HashMap::new(),
            io_write_rate: HashMap::new(),
            prev_io_read: HashMap::new(),
            prev_io_write: HashMap::new(),
            last_saved_bounds: load_window_bounds().unwrap_or_else(default_window_bounds),
            startup: None,
            services: None,
            sessions: None,
            io_rate_pid: HashMap::new(),
            prev_io_pid: HashMap::new(),
            pid_group: HashMap::new(),
            session_log: Vec::new(),
            session_log_open: false,
            active_view: None,
            preview_open: false,
            preview_key: None,
            preview_extra: None,
            hist: HashMap::new(),
            self_test_running: false,
            self_test: None,
            self_test_open: false,
            last_render_us: 0.0,
            l10n: L10n::load(),
            lang_picker_open: false,
            scroll_off: HashMap::new(),
            gear_top: 579.0,
            scroll_drag: None,
            viewport_h: 600.0,
            settings_open: false,
            details_tree: load_details_tree(),
            aot: false,
            opacity_pct: 100.0,
            bg_opacity: load_win_style().2,
            hwnd_val: None,
            glass_retries: 0,
            glass_next_retry_tick: 0,
            glass_running_logged: false,
            look_frost: 52.0,
            look_tint: 50.0,
            look_refraction: 67.0,
            look_saturation: 62.0,
            backdrop_lum: None,
            mini_on: false,
            mini_snap: std::sync::Arc::new(std::sync::Mutex::new(MiniSnapshot::default())),
            mini_glass: 0,
            mini_topmost: false,
            win_style_applied: false,
            theme: load_theme(),
            col_order,
            col_widths,
            col_drag: None,
            just_col_dragged: false,
            tab_order: load_tab_order(),
            tab_drag: None,
            just_tab_dragged: false,
            perf: None,
            perf_hist_cpu: VecDeque::new(),
            perf_hist_mem_pct: VecDeque::new(),
            perf_hist_disk: VecDeque::new(),
            perf_hist_net_rx: VecDeque::new(),
            perf_hist_net_tx: VecDeque::new(),
            perf_hist_gpu_mb: VecDeque::new(),
            perf_hist_cores: VecDeque::new(),
            perf_view: load_perf_view(),
            ctx_menu: None,
            col_hidden: load_col_hidden(),
            win_w: 900.0,
            win_h: 650.0,
            sys_info: pk_win::perf::system_info(),
        }
    }

    /// Append a session-log entry (activity log = "can't un-kill; log instead").
    fn log_stop(&mut self, name: String, detail: String) {
        self.session_log.push(LogEntry {
            time: pk_win::prefs::local_time_hms(),
            name,
            detail,
        });
    }

    /// Translate a UI string (key = English source; falls back to the key itself).
    fn t(&self, key: &str) -> String {
        self.l10n.t(key)
    }

    /// Translated template with {0}/{1} substitution.
    fn t_fmt(&self, key: &str, a: &str, b: &str) -> String {
        self.l10n.t_fmt(key, a, b)
    }

    /// Translated template with {0}/{1}/{2} substitution.
    fn t_fmt3(&self, key: &str, a: &str, b: &str, c: &str) -> String {
        self.l10n.t_fmt3(key, a, b, c)
    }

    /// 1 Hz background loop (never-wait discipline): the task owns its data
    /// sources; enumeration/sampling/grouping run off the UI thread; only finished groups cross.
    fn start_tick_loop(&self, window: &mut Window, cx: &mut Context<Self>) {
        // Phase-3 one-shot data sources (registry / services / sessions): off the UI thread per
        // the never-wait discipline; tabs show a loading state until the delivery lands.
        cx.spawn_in(window, async move |this, window| {
            let startup = pk_win::startup::enumerate_startup();
            let services = pk_win::services::enumerate_services();
            let sessions = pk_win::sessions::enumerate_sessions();
            _ = this.update_in(window, move |view: &mut Pkiller, _, cx| {
                view.startup = Some(startup);
                view.services = Some(services);
                view.sessions = Some(sessions);
                cx.notify();
            });
        })
        .detach();

        cx.spawn_in(window, async move |this, window| {
            let mut source = SnapshotSource::new();
            let mut sampler = CpuSampler::new(source.logical_processor_count() as i32);
            let mut perf = pk_win::perf::PerfSampler::new();
            let presenter = ProcessListPresenter::default();
            let mut snapshot: Vec<ProcessInfo> = Vec::new();
            let mut last = Instant::now();

            loop {
                window.background_executor().timer(Duration::from_secs(1)).await;

                let now = Instant::now();
                let elapsed = now.duration_since(last).as_secs_f64();
                last = now;

                source.read_for_display_into(&mut snapshot);
                sampler.sample_in_place(&mut snapshot, elapsed);
                let groups =
                    presenter.present(&snapshot, source.current_session_id(), None, SortOrder::DEFAULT);
                // System-wide perf snapshot (CPU/RAM/disk/net/GPU) — cheap, off the UI thread.
                let psample = perf.as_mut().map(|p| p.sample());

                _ = this.update_in(window, move |view: &mut Pkiller, window, cx| {
                    // Glass sync: attach / detach / observe the real glass backdrop (1 Hz).
                    view.sync_glass(window);
                    // Floating mini-window feed + lifecycle (one flag check when off).
                    view.mini_tick(psample.as_ref());
                    // Window-size memory: persist bounds when they change (checked each tick;
                    // the file write only happens after an actual move/resize). Win11 frame
                    // math shifts the realized rect a few px vs the requested bounds (border/
                    // shadow accounting); recording that jitter would drift position ~4px per
                    // launch, so sub-threshold deltas are treated as noise, not user intent.
                    let live = window.bounds();
                    let saved = view.last_saved_bounds;
                    let dx = f32::from(live.origin.x) - f32::from(saved.origin.x);
                    let dy = f32::from(live.origin.y) - f32::from(saved.origin.y);
                    let dw = f32::from(live.size.width) - f32::from(saved.size.width);
                    let dh = f32::from(live.size.height) - f32::from(saved.size.height);
                    let jitter = dx.abs() <= 6.0 && dy.abs() <= 6.0
                        && dw.abs() <= 1.0 && dh.abs() <= 1.0;
                    if !jitter {
                        save_window_bounds(live);
                        view.last_saved_bounds = live;
                    }
                    if view.paused {
                        return; // pause freezes the whole pipeline (UI plan §5)
                    }
                    // User-driven sort applied on arrival — grouping stays off the UI thread;
                    // re-sorting ~60 groups is sub-millisecond.
                    let groups = ProcessListPresenter::sort(groups, view.sort);
                    // Display-only IO rate: cumulative read+write delta per group over elapsed,
                    // plus the read/write split for the READ/WRITE columns (bytes/sec).
                    let mut rates = HashMap::new();
                    let mut r_rates = HashMap::new();
                    let mut w_rates = HashMap::new();
                    for g in &groups {
                        let cur = (g.read_bytes.max(0) as u64)
                            .saturating_add(g.write_bytes.max(0) as u64);
                        if let Some(prev) = view.prev_io.get(&g.key) {
                            rates.insert(g.key.clone(), cur.saturating_sub(*prev) as f64 / elapsed.max(1e-3));
                        }
                        view.prev_io.insert(g.key.clone(), cur);
                        let rcur = g.read_bytes.max(0) as u64;
                        let wcur = g.write_bytes.max(0) as u64;
                        if let Some(prev) = view.prev_io_read.get(&g.key) {
                            r_rates.insert(g.key.clone(), rcur.saturating_sub(*prev) as f64 / elapsed.max(1e-3));
                        }
                        if let Some(prev) = view.prev_io_write.get(&g.key) {
                            w_rates.insert(g.key.clone(), wcur.saturating_sub(*prev) as f64 / elapsed.max(1e-3));
                        }
                        view.prev_io_read.insert(g.key.clone(), rcur);
                        view.prev_io_write.insert(g.key.clone(), wcur);
                    }
                    view.io_rate = rates;
                    view.io_read_rate = r_rates;
                    view.io_write_rate = w_rates;
                    // Per-process IO rates (Details disk column) + pid→group map (app icons).
                    let mut prates = HashMap::new();
                    let mut pmap = HashMap::new();
                    for g in &groups {
                        for p in &g.processes {
                            pmap.insert(p.pid, g.display_name.clone());
                            let cur = (p.read_bytes.max(0) as u64)
                                .saturating_add(p.write_bytes.max(0) as u64);
                            if let Some(prev) = view.prev_io_pid.get(&p.pid) {
                                prates.insert(p.pid, cur.saturating_sub(*prev) as f64 / elapsed.max(1e-3));
                            }
                            view.prev_io_pid.insert(p.pid, cur);
                        }
                    }
                    view.io_rate_pid = prates;
                    view.pid_group = pmap;
                    let flat: Vec<ProcessInfo> = groups
                        .iter()
                        .flat_map(|g| g.processes.iter().cloned())
                        .collect();
                    view.groups = groups;
                    view.flat = flat;
                    // Performance sample: store latest + push graph history (60-sample cap).
                    if let Some(ps) = &psample {
                        let mem_pct = if ps.mem_total_mb > 0.0 {
                            (ps.mem_used_mb / ps.mem_total_mb * 100.0) as f32
                        } else { 0.0 };
                        view.perf_hist_cpu.push_back(ps.cpu_pct);
                        view.perf_hist_mem_pct.push_back(mem_pct);
                        view.perf_hist_disk.push_back(ps.disk_pct);
                        view.perf_hist_net_rx.push_back(ps.net_rx_mbps as f32);
                        view.perf_hist_net_tx.push_back(ps.net_tx_mbps as f32);
                        if let Some(g) = ps.gpu_mem_used_mb {
                            view.perf_hist_gpu_mb.push_back(g);
                        }
                        view.perf_hist_cores.push_back(ps.per_core_cpu.clone());
                        while view.perf_hist_cpu.len() > 60 { view.perf_hist_cpu.pop_front(); }
                        while view.perf_hist_mem_pct.len() > 60 { view.perf_hist_mem_pct.pop_front(); }
                        while view.perf_hist_disk.len() > 60 { view.perf_hist_disk.pop_front(); }
                        while view.perf_hist_net_rx.len() > 60 { view.perf_hist_net_rx.pop_front(); }
                        while view.perf_hist_net_tx.len() > 60 { view.perf_hist_net_tx.pop_front(); }
                        while view.perf_hist_gpu_mb.len() > 60 { view.perf_hist_gpu_mb.pop_front(); }
                        while view.perf_hist_cores.len() > 60 { view.perf_hist_cores.pop_front(); }
                    }
                    view.perf = psample;
                    // Sparkline history for the preview card: per-group cpu% + mem MB, 60-sample cap.
                    for g in view.groups.iter() {
                        let entry = view.hist.entry(g.key.clone()).or_default();
                        entry.0.push_back(g.cpu_percent);
                        entry.1.push_back(MetricsAggregator::working_set_mb(g.working_set_bytes) as f64);
                        while entry.0.len() > 60 { entry.0.pop_front(); }
                        while entry.1.len() > 60 { entry.1.pop_front(); }
                    }
                    view.tick += 1;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn toggle_select(&mut self, key: String) {
        if !self.selected.remove(&key) {
            self.selected.insert(key);
        }
    }

    fn toggle_expand(&mut self, key: String, window: &mut Window, cx: &mut Context<Self>) {
        if !self.expanded.remove(&key) {
            self.expanded.insert(key.clone());
        }
        self.pump_spring(key, window, cx);
    }

    /// Drive one group's expand/collapse spring until it settles. Interruptible by design:
    /// retoggling mid-flight flips the target (read fresh each step) and a newer pump
    /// supersedes this one through the generation counter — no double-stepping, ever.
    /// Spring: critically damped (ζ=1.0 → k=144, c=24, m=1), settles in ~0.38 s per spec.
    fn pump_spring(&mut self, key: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.reduced_motion {
            let pos = if self.expanded.contains(&key) { 1.0 } else { 0.0 };
            self.expand_springs.insert(key, SpringState { position: pos, velocity: 0.0 });
            cx.notify();
            return;
        }
        let pump_gen = self.expand_gens.get(&key).copied().unwrap_or(0) + 1;
        self.expand_gens.insert(key.clone(), pump_gen);
        cx.spawn_in(window, async move |this, window| {
            let config = SpringConfig::new(144.0, 24.0, 1.0);
            let mut last = Instant::now();
            loop {
                window.background_executor().timer(Duration::from_millis(16)).await;
                let dt = last.elapsed().as_secs_f32().min(0.05);
                last = Instant::now();
                let k = key.clone(); // fresh owned copy per iteration (closure moves it)
                let done = this.update_in(window, move |view: &mut Pkiller, _, cx| {
                    if view.expand_gens.get(&k).copied() != Some(pump_gen) {
                        return true; // superseded by a newer pump
                    }
                    let target = if view.expanded.contains(&k) { 1.0 } else { 0.0 };
                    let cur = view
                        .expand_springs
                        .entry(k)
                        .or_insert(SpringState { position: target, velocity: 0.0 });
                    *cur = config.step(
                        SpringState { position: cur.position, velocity: cur.velocity },
                        target,
                        dt,
                    );
                    let settled = config.is_settled(*cur, target, 0.002);
                    cx.notify();
                    settled
                });
                match done {
                    Ok(true) | Err(_) => break,
                    Ok(false) => {}
                }
            }
        })
        .detach();
    }

    /// End-selected flow — StopPlanner decides the action and whether to confirm (ported rules):
    /// single windowed app → graceful, no dialog; any headless → force + confirm; batch → confirm.
    fn end_selected(&mut self) {
        let chosen: Vec<AppGroup> = self
            .groups
            .iter()
            .filter(|g| self.selected.contains(&g.key))
            .cloned()
            .collect();
        if chosen.is_empty() {
            return;
        }

        let planner = StopPlanner;
        let action = if chosen.iter().any(|g| !g.has_closeable_window) {
            StopAction::ForceStop
        } else {
            StopAction::GracefulClose
        };
        let targets: Vec<AppStopTarget> = chosen.iter().map(AppStopTarget::from_group).collect();

        if planner.requires_confirmation(&targets, action) {
            // Localized at the UI layer — pk-core keeps its verbatim English contract.
            let (title, body) = self.stop_confirmation_texts(&targets, action);
            self.pending_stop = Some(PendingStop { action, title, body, targets });
        } else {
            // Single graceful close — straight through, no confirmation (ported rule).
            let outcome = pk_win::stop::execute(&targets[0], StopAction::GracefulClose);
            self.status_note = Some(if outcome.skipped > 0 {
                self.t_fmt(
                    "Closed {0} gracefully ({1} skipped).",
                    &chosen[0].display_name,
                    &outcome.skipped.to_string(),
                )
            } else {
                self.t_fmt("Closed {0} gracefully.", &chosen[0].display_name, "")
            });
            self.log_stop(
                chosen[0].display_name.clone(),
                stop_detail("graceful close", outcome.acted, outcome.skipped),
            );
            self.selected.clear();
        }
    }

    /// "End tree" (suggestion E): the selected group's processes plus every descendant via
    /// parent_pid links. Always confirms — a subtree kill is destructive and its size is not
    /// obvious from the row. Force action: mixed headless/windowed members make a graceful
    /// pass ambiguous, and force always confirms per the ported contract.
    fn end_tree(&mut self, key: String) {
        let Some(g) = self.groups.iter().find(|g| g.key == key).cloned() else { return };
        let roots: Vec<i32> = g.processes.iter().map(|p| p.pid).collect();
        let all = pk_core::subtree_pids(&self.flat, &roots);
        let procs: Vec<_> = self.flat.iter()
            .filter(|p| all.contains(&p.pid))
            .map(|p| p.identity())
            .collect();
        if procs.is_empty() { return; }
        let target = AppStopTarget {
            key: format!("tree_{}", g.key),
            display_name: g.display_name.clone(),
            processes: procs,
        };
        let (title, body) = self.stop_confirmation_texts(std::slice::from_ref(&target), StopAction::ForceStop);
        self.pending_stop = Some(PendingStop {
            action: StopAction::ForceStop, title, body, targets: vec![target],
        });
        self.selected.clear();
    }

    /// Row-end power-button flow (prototype's `end-one`): single windowed app → graceful,
    /// straight through; headless → force + confirm. Same StopPlanner rules as the batch path.
    fn end_one(&mut self, key: String) {
        let Some(g) = self.groups.iter().find(|g| g.key == key).cloned() else { return };
        let target = AppStopTarget::from_group(&g);
        if g.has_closeable_window {
            let outcome = pk_win::stop::execute(&target, StopAction::GracefulClose);
            self.status_note = Some(if outcome.skipped > 0 {
                self.t_fmt(
                    "Closed {0} gracefully ({1} skipped).",
                    &g.display_name,
                    &outcome.skipped.to_string(),
                )
            } else {
                self.t_fmt("Closed {0} gracefully.", &g.display_name, "")
            });
            self.log_stop(
                g.display_name.clone(),
                stop_detail("graceful close", outcome.acted, outcome.skipped),
            );
        } else {
            let targets = vec![target];
            // Force always confirms (ported rule); texts localized at the UI layer.
            let (title, body) = self.stop_confirmation_texts(&targets, StopAction::ForceStop);
            self.pending_stop = Some(PendingStop {
                action: StopAction::ForceStop,
                title,
                body,
                targets,
            });
        }
        self.selected.clear();
    }

    /// Run the confirmed stop. Cold path, short work — synchronous is fine here; spawn-based
    /// execution is a refinement if large trees ever block visibly.
    fn execute_pending(&mut self) {
        let Some(ps) = self.pending_stop.take() else { return; };
        let mut acted = 0usize;
        let mut skipped = 0usize;
        for t in &ps.targets {
            let o = pk_win::stop::execute(t, ps.action);
            acted += o.acted;
            skipped += o.skipped;
            let action_word = match ps.action {
                StopAction::ForceStop => "force stop",
                StopAction::GracefulClose => "graceful close",
            };
            self.log_stop(t.display_name.clone(), stop_detail(action_word, o.acted, o.skipped));
        }
        self.status_note = Some(match ps.action {
            StopAction::ForceStop => {
                self.t_fmt("Force stop done — {0} terminated, {1} skipped.", &acted.to_string(), &skipped.to_string())
            }
            StopAction::GracefulClose => {
                self.t_fmt("Close requested — {0} asked to close, {1} skipped.", &acted.to_string(), &skipped.to_string())
            }
        });
        self.selected.clear();
    }

    /// Run a confirmed non-process op (service stop). Cold path, short work — synchronous is
    /// fine here; the list refresh lands off-thread afterwards.
    fn execute_pending_op(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(op) = self.pending_op.take() else { return; };
        match op {
            PendingOp::ServiceStop { name } => {
                match pk_win::services::stop_service(&name) {
                    Ok(()) => self.status_note = Some(self.t_fmt("Stop requested for {0}.", &name, "")),
                    Err(e) => self.status_note = Some(self.t_fmt("Could not stop {0}: {1}", &name, &e.to_string())),
                }
                self.refresh_services(window, cx);
            }
        }
        cx.notify();
    }

    /// Re-enumerate startup entries off-thread after a toggle write (never-wait discipline).
    fn refresh_startup(&self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, window| {
            let startup = pk_win::startup::enumerate_startup();
            _ = this.update_in(window, move |view: &mut Pkiller, _, cx| {
                view.startup = Some(startup);
                cx.notify();
            });
        })
        .detach();
    }

    /// Re-enumerate services off-thread after a stop/start request.
    fn refresh_services(&self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, window| {
            let services = pk_win::services::enumerate_services();
            _ = this.update_in(window, move |view: &mut Pkiller, _, cx| {
                view.services = Some(services);
                cx.notify();
            });
        })
        .detach();
    }

    // ---------- chrome ----------

    fn title_bar(&self) -> impl IntoElement {
        // Prototype .titlebar parity: [mark] gap [PKiller] gap [|] gap [current view], left
        // anchored. TitleBar's own container is justify_between with an 80px start pad, so the
        // group goes in ONE child (scatter fix) and pl(14.) overrides the pad via refine_style.
        TitleBar::new()
            .pl(px(14.))
            .child(
                div().h_full().flex().items_center().gap_2()
                    .child(
                        // Original PKiller icon (user-approved): full-color raster served via
                        // AppAssets — gpui paints SVGs as monochrome masks, PNGs stay colorful.
                        img("pkiller-mark.png").w(px(20.)).h(px(20.)),
                    )
                    .child(
                        div().text_size(px(12.5)).text_color(ink())
                            .child(Label::new("PKiller").text_size(px(12.5)).text_color(ink_dim())),
                    )
                    .child(div().w(px(1.)).h(px(16.)).bg(Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.13 }))
                    .child(
                        div().text_size(px(11.5)).text_color(ink_dim())
                            .child(Label::new(self.t(self.view.label())).text_size(px(12.5)).text_color(ink_dim())),
                    ),
            )
    }

    fn rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // gpui-kit quirk (probe-verified): children of an h_flex row only PAINT when they fill
        // the cross axis — hence h_full() on the column. Buttons stack icon + label per the
        // prototype's .rail-btn (flex column: 19px SVG over a 10.5px label).
        // `.relative()` anchors the absolutely-positioned settings gear at the rail bottom.
        // (A flex_1 spacer was tried first and FAILED probe-verified: this fork's vertical
        // flex gives the spacer the full height and pushes the gear off-window — horizontal
        // spacers are fine, vertical ones are not. Absolute placement is deterministic.)
        let mut col = div().v_flex().w(px(72.)).h_full().relative().pt(px(10.)).pb(px(8.)).px(px(6.)).gap_1()
            .border_r_1().border_color(Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.08 })
            .on_mouse_up(MouseButton::Left, cx.listener(|this: &mut Pkiller, _, _, cx| {
                if let Some(d) = this.tab_drag.take() {
                    if d.moved > 4.0 {
                        this.just_tab_dragged = true; // eat the view-switch click that ends the drag
                        save_tab_order(&this.tab_order);
                    }
                    cx.notify();
                }
            }));
        // Tabs render in the user's persisted order; body-drag reorders via hover-swap.
        for label in self.tab_order.iter() {
            let v = ViewKind::from_label(label);
            let active = self.view == v;
            let svg: &[u8] = match v {
                ViewKind::Processes => SVG_ACTIVITY,
                ViewKind::Details => SVG_LIST,
                ViewKind::Startup => SVG_STARTUP,
                ViewKind::Users => SVG_USERS,
                ViewKind::Services => SVG_SERVICES,
                ViewKind::Performance => SVG_GAUGE,
            };
            let btn = div().v_flex().items_center().justify_center().gap_1()
                .pt(px(9.)).pb(px(8.))
                .rounded(px(8.))
                .bg(if active { accent_soft() } else { transparent() })
                .text_size(px(10.5))
                .text_color(if active { accent() } else { ink_dim() })
                .child(Icon::default().data(svg).size(px(19.)))
                .child(Label::new(self.t(v.label())).text_size(px(10.5)).text_color(if active { accent() } else { ink_dim() }));
            let k_down = label.clone();
            let k_move = label.clone();
            let item = div()
                .on_mouse_down(MouseButton::Left, cx.listener(move |this: &mut Pkiller, ev: &MouseDownEvent, _, cx| {
                    this.tab_drag = Some(TabDrag { key: k_down.clone(), last_y: f32::from(ev.position.y), moved: 0.0 });
                    cx.notify();
                }))
                .on_mouse_move(cx.listener(move |this: &mut Pkiller, ev: &MouseMoveEvent, _, cx| {
                    let Some(d) = this.tab_drag.as_mut() else { return; };
                    if ev.pressed_button != Some(MouseButton::Left) {
                        this.tab_drag = None; // released outside — self-heal
                        cx.notify();
                        return;
                    }
                    let y = f32::from(ev.position.y);
                    d.moved += (y - d.last_y).abs();
                    d.last_y = y;
                    if d.moved > 4.0 && d.key != *k_move {
                        // Hover-swap: the tab under the cursor trades places with the dragged one.
                        if let (Some(a), Some(b)) = (
                            this.tab_order.iter().position(|x| x == &d.key),
                            this.tab_order.iter().position(|x| x == k_move.as_str()),
                        ) {
                            if a != b { this.tab_order.swap(a, b); }
                        }
                    }
                    cx.notify();
                }))
                .child(btn);
            col = col.child(click(item, format!("rail_{}", v.label()), cx.listener(move |this: &mut Pkiller, _, _, cx| {
                if this.just_tab_dragged {
                    this.just_tab_dragged = false; // the drag's own mouseup — not a view switch
                    return;
                }
                this.view = v;
                cx.notify();
            })));
        }
        col
    }

    /// Settings gear pinned to the rail bottom. Mounted at BODY level (not inside the rail):
    /// probe-verified that absolute children of the flex rail column never paint in this
    /// fork, while body-level absolutes do (the overlay scrims use exactly this). Top is
    /// computed from the client height: gear_bottom_margin 8 + height 54.
    /// Right-click context menu: solid card (no stacked translucency) over a
    /// click-catching scrim; any left click outside dismisses it (never trap the user).
    fn ctx_menu_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(m) = self.ctx_menu.as_ref() else { return div() };
        const ITEM_H: f32 = 32.0;
        const MENU_W: f32 = 196.0;
        let x = m.x.min((self.win_w - MENU_W - 8.0).max(8.0));
        let y = m.y.min((self.win_h - ITEM_H * 5.0 - 24.0).max(8.0));

        // Proven settings_overlay pattern: the scrim IS the root container (absolute,
        // w_full/h_full, no offsets — probe-proven at the origin) and dismisses via click()
        // with an ElementId; the card becomes its child and swallows clicks so in-card
        // interaction never dismisses. A sibling scrim with on_mouse_down did not reliably
        // precede item clicks (probe: Copy-name click died).
        let scrim = div().absolute().w_full().h_full()
            .bg(Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.15 });
        let scrim = click(scrim, "ctx_scrim", cx.listener(|this: &mut Pkiller, _, _, cx| {
            this.ctx_menu = None;
            cx.notify();
        }));

        // Explicit height is mandatory: absolute + auto-sizing paints nothing in this fork
        // (the gear-button quirk). 5 + 5×32 + 5 = 170.
        // v_flex is mandatory: gpui's default direction would lay the items out in a row
        // and overflow_hidden would clip them to nothing (probe-proven).
        let mut menu = div().absolute().left(px(x)).top(px(y)).w(px(MENU_W)).h(px(170.))
            .v_flex()
            .rounded(px(9.))
            .bg(card_bg())
            .border_1().border_color(Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.10 })
            .py(px(5.))
            .overflow_hidden();

        // End task — routes through the existing confirmation flow (contract preserved).
        let item_end = {
            let k = m.key.clone();
            let d = div().h(px(ITEM_H)).px(px(12.)).flex().items_center()
                .child(Label::new(self.t("End task")).text_size(px(12.)).text_color(danger()));
            click(d, "ctx_end", cx.listener(move |this: &mut Pkiller, _, _, cx| {
                this.ctx_menu = None;
                this.end_one(k.clone());
                cx.notify();
            }))
        };
        // Open file location — explorer /select on the group's first known image path.
        let item_loc = {
            let pt = m.path.clone();
            let d = div().h(px(ITEM_H)).px(px(12.)).flex().items_center()
                .child(Label::new(self.t("Open file location")).text_size(px(12.)).text_color(ink()));
            click(d, "ctx_loc", cx.listener(move |this: &mut Pkiller, _, _, cx| {
                this.ctx_menu = None;
                if let Some(pt) = pt.clone() {
                    // CREATE_NO_WINDOW keeps the security promise: no console flash.
                    let _ = std::process::Command::new("explorer.exe")
                        .args([format!("/select,\"{}\"", pt)])
                        .creation_flags(0x0800_0000)
                        .spawn();
                }
                cx.notify();
            }))
        };
        // Search online — encoded query through cmd start, again windowless.
        let item_search = {
            let n = m.name.clone();
            let d = div().h(px(ITEM_H)).px(px(12.)).flex().items_center()
                .child(Label::new(self.t("Search online")).text_size(px(12.)).text_color(ink()));
            click(d, "ctx_search", cx.listener(move |this: &mut Pkiller, _, _, cx| {
                this.ctx_menu = None;
                let url = format!("https://www.google.com/search?q={}", url_encode(&n));
                let _ = std::process::Command::new("cmd.exe")
                    .args(["/C", "start", "", &url])
                    .creation_flags(0x0800_0000)
                    .spawn();
                cx.notify();
            }))
        };
        // Copy name — straight to the system clipboard.
        let item_copy = {
            let n = m.name.clone();
            let d = div().h(px(ITEM_H)).px(px(12.)).flex().items_center()
                .child(Label::new(self.t("Copy name")).text_size(px(12.)).text_color(ink()));
            click(d, "ctx_copy", cx.listener(move |this: &mut Pkiller, _, _, cx| {
                this.ctx_menu = None;
                cx.write_to_clipboard(ClipboardItem {
                    entries: vec![ClipboardEntry::String(n.clone().into())],
                });
                cx.notify();
            }))
        };

        // End tree — the group plus every descendant process; always confirms (destructive).
        let item_tree = {
            let k = m.key.clone();
            let d = div().h(px(ITEM_H)).px(px(12.)).flex().items_center()
                .child(Label::new(self.t("End tree")).text_size(px(12.)).text_color(danger()));
            click(d, "ctx_tree", cx.listener(move |this: &mut Pkiller, _, _, cx| {
                this.ctx_menu = None;
                this.end_tree(k.clone());
                cx.notify();
            }))
        };

        menu = menu.child(item_end).child(item_tree).child(item_loc).child(item_search).child(item_copy);
        // The card swallows clicks so the scrim doesn't dismiss on in-card interaction.
        let menu = click(menu, "ctx_card", cx.listener(|_this: &mut Pkiller, _, _, cx| {
            cx.stop_propagation();
        }));
        scrim.child(menu)
    }

    fn gear_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let gear = div().v_flex().items_center().justify_center().gap_1()
            .absolute().top(px(self.gear_top)).left(px(6.)).w(px(60.)).h(px(54.))
            .pt(px(9.)).pb(px(8.))
            .rounded(px(8.))
            .bg(transparent())
            .text_size(px(10.5))
            .text_color(ink_dim())
            .child(Icon::default().data(SVG_GEAR).size(px(19.)))
            .child(Label::new(self.t("Settings")).text_size(px(10.5)).text_color(ink_dim()));
        click(gear, "rail_settings", cx.listener(|this: &mut Pkiller, _, _, cx| {
            this.settings_open = true;
            cx.notify();
        }))
    }

    fn command_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let has_selection = !self.selected.is_empty();

        // Search (prototype toolbar): entity created once in render(); field-styled wrapper
        // carries the magnifier icon like the prototype's .search box.
        let search_el: Option<Div> = self.search_input.as_ref().map(|state| {
            div().w(px(280.)).h(px(32.)).flex().items_center().gap_2()
                .rounded(px(8.))
                .bg(Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.06 })
                .border_1().border_color(Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.12 })
                .px(px(10.))
                .text_color(ink_dim())
                .child(Icon::default().data(SVG_SEARCH).size(px(14.)))
                .child(Input::new(state).flex_1())
        });

        let pause_icon = if self.paused { SVG_PLAY } else { SVG_PAUSE };
        let pause_btn = div().h(px(32.)).px(px(12.)).rounded(px(8.))
            .bg(Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.06 })
            .border_1().border_color(Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.12 })
            .flex().items_center().gap_2()
            .text_size(px(12.)).text_color(ink())
            .child(Icon::default().data(pause_icon).size(px(14.)))
            .child(Label::new(self.t(if self.paused { "Resume" } else { "Pause" })).text_color(ink()));
        let pause_btn = click(pause_btn, "pause", cx.listener(|this: &mut Pkiller, _, _, cx| {
            this.paused = !this.paused;
            cx.notify();
        }));

        // "End" — the most common user-facing term (Task Manager: "End task"); selection count
        // and outcome live in the row highlights and the status bar.
        let end_btn = div().h(px(32.)).px(px(12.)).rounded(px(8.))
            .bg(if has_selection { danger_soft() } else { Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.06 } })
            .border_1().border_color(if has_selection {
                Rgba { r: 1.0, g: 0.27, b: 0.23, a: 0.35 }
            } else {
                Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.12 }
            })
            .flex().items_center().gap_2()
            .text_size(px(12.))
            .text_color(if has_selection { danger() } else { ink_faint() })
            .child(Icon::default().data(SVG_POWER).size(px(13.)))
            .child(Label::new(self.t("End")).text_size(px(12.)).text_color(if has_selection { danger() } else { ink_faint() }));
        let end_btn = click(end_btn, "end_apps", cx.listener(|this: &mut Pkiller, _, _, cx| {
            if this.selected.is_empty() {
                return;
            }
            this.end_selected();
            cx.notify();
        }));

        div().h(px(54.)).px(px(14.)).flex().items_center().gap_2()
            .border_b_1().border_color(Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.08 })
            .children(search_el)
            .child(div().flex_1())
            .child(pause_btn)
            .child(end_btn)
    }

    fn status_bar(&self) -> impl IntoElement {
        let total_procs: usize = self.groups.iter().map(|g| g.process_count()).sum();
        let mem_gb: f64 =
            self.groups.iter().map(|g| g.working_set_bytes).sum::<i64>() as f64 / 1_073_741_824.0;
        let cpu: f64 = self.groups.iter().map(|g| g.cpu_percent).sum::<f64>().min(100.0);

        div().h_8().flex().items_center().gap_3().px_3()
            .text_size(px(11.)).text_color(ink_faint())
            .child(Label::new(
                self.t_fmt("{0} apps · {1} processes", &self.groups.len().to_string(), &total_procs.to_string()),
            ).text_color(ink_faint()))
            .children(self.paused.then(|| {
                div().text_color(warning()).child(Label::new(self.t("paused")).text_color(warning()))
            }))
            .child(Label::new(format!("{:.1} GB RAM", mem_gb)).text_color(ink_faint()))
            .child(Label::new(self.t("CPU")).text_color(ink_faint()))
            .child(
                // CPU meter (prototype's .meter): 72×4 track + accent fill. The h_full wrapper
                // keeps the fixed-size fill alive under the items_center cross-axis rule.
                div().h_full().flex().items_center().child(
                    div().w(px(72.)).h(px(4.)).rounded(px(2.)).bg(Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.10 })
                        .flex().items_center()
                        .child(div().h_full().rounded(px(2.)).bg(accent()).w(px(((72.0 * cpu / 100.0).max(0.0)) as f32))),
                ),
            )
            .child(Label::new(format!("{:.0}%", cpu)).text_color(ink_faint()))
            .child(div().flex_1())
            .children(self.status_note.as_ref().map(|n| {
                div().text_color(accent()).child(Label::new(n.clone()).text_color(accent()))
            }))
            .child(Label::new(self.t_fmt("tick {0}", &self.tick.to_string(), "")).text_color(ink_faint()))
    }

    /// Floating mini-window: open/close + per-graph toggles. The window closes itself when
    /// `close_requested` lands in the shared snapshot (✕ button or settings toggle-off).
    fn set_mini_on(&mut self, on: bool, cx: &mut Context<Self>) {
        if on == self.mini_on { return; }
        self.mini_on = on;
        let graphs = { self.mini_snap.lock().unwrap().graphs };
        save_mini(on, &graphs);
        if on {
            self.open_mini_window(cx);
        } else {
            self.mini_snap.lock().unwrap().close_requested = true;
        }
        cx.notify();
    }

    fn toggle_mini_graph(&mut self, i: usize, cx: &mut Context<Self>) {
        let mut s = self.mini_snap.lock().unwrap();
        s.graphs[i] = !s.graphs[i];
        let graphs = s.graphs;
        drop(s);
        save_mini(self.mini_on, &graphs);
        cx.notify();
    }

    fn open_mini_window(&mut self, cx: &mut Context<Self>) {
        // Top-right of the primary monitor, clear of the taskbar (which sits at the bottom).
        let screen_w = unsafe { GetSystemMetrics(0) };
        let x = (screen_w - 276).max(8);
        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: point(px(x as f32), px(10.)),
                size: size(px(264.), px(192.)),
            })),
            titlebar: Some(gpui::TitlebarOptions {
                title: None, appears_transparent: true, traffic_light_position: None,
            }),
            focus: false,
            show: true,
            ..Default::default()
        };
        let snap = self.mini_snap.clone();
        let built = cx.open_window_sync(opts, move |_window, cx| {
            cx.new(|_| MiniView { snap: snap.clone(), ticked: false })
        });
        if built.is_err() { self.mini_on = false; }
    }

    /// 1 Hz mini-window feed + glass/topmost lifecycle. No-op (one flag check) when off.
    fn mini_tick(&mut self, psample: Option<&pk_win::perf::PerfSample>) {
        {
            let mut s = self.mini_snap.lock().unwrap();
            if s.close_requested {
                s.close_requested = false;
                if self.mini_on {
                    self.mini_on = false;
                    save_mini(false, &s.graphs);
                }
                // The window is gone: drop its glass/topmost bookkeeping and stale HWND.
                s.hwnd = None;
                self.mini_topmost = false;
                self.mini_glass = 0;
            }
            s.names = [self.t("CPU"), self.t("Memory"), self.t("GPU"), self.t("Disk"), self.t("Network")];
        }
        if !self.mini_on { return; }
        if let Some(p) = psample {
            let mut s = self.mini_snap.lock().unwrap();
            s.cpu = p.cpu_pct as f64;
            s.mem_used = p.mem_used_mb;
            s.mem_total = p.mem_total_mb;
            s.gpu_mem = p.gpu_mem_used_mb.unwrap_or(0.0);
            s.disk_r = p.disk_read_mbs;
            s.disk_w = p.disk_write_mbs;
            s.net_rx = p.net_rx_mbps;
            s.net_tx = p.net_tx_mbps;
            push_hist(&mut s.hist_cpu, p.cpu_pct as f64);
            push_hist(&mut s.hist_mem, p.mem_used_mb);
            push_hist(&mut s.hist_gpu, p.gpu_mem_used_mb.unwrap_or(0.0));
            push_hist(&mut s.hist_disk, p.disk_read_mbs + p.disk_write_mbs);
            push_hist(&mut s.hist_net, p.net_rx_mbps + p.net_tx_mbps);
        }
        // Always-on-top once per window; glass follows the Background slider like the main one.
        let hwnd = self.mini_snap.lock().unwrap().hwnd;
        if let Some(h) = hwnd {
            if !self.mini_topmost {
                unsafe {
                    SetWindowPos(
                        h as *mut std::ffi::c_void, (-1isize) as *mut std::ffi::c_void,
                        0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
                self.mini_topmost = true;
            }
            let want = self.bg_opacity < 95.0;
            if want && self.mini_glass == 0 {
                rf_glass::attach_with(h, rf_glass::GlassOptions::window(true));
                self.mini_glass = 1;
            } else if !want && self.mini_glass != 0 {
                rf_glass::detach(h);
                self.mini_glass = 0;
            }
        }
    }

    /// Glass sync (called from the 1 Hz tick): the real bend-and-frost backdrop engine —
    /// rf-glass engine — attached whenever the Background slider asks for true transparency
    /// (bg < 95), detached when the base goes solid (Mica depth instead). GPUI stays untouched:
    /// the window is already Transparent, the engine composites its own target behind the scene.
    /// On engine failure the app's own translucent fill (root_bg) remains the backdrop — the
    /// pre-glass look — with at most 3 retries spaced (5 s / 30 s / 120 s).
    fn sync_glass(&mut self, window: &mut Window) {
        let Ok(wh) = HasWindowHandle::window_handle(window) else { return };
        let RawWindowHandle::Win32(w32) = wh.as_raw() else { return };
        let hwnd = w32.hwnd.get();
        if self.hwnd_val.is_none() { self.hwnd_val = Some(hwnd); }

        if self.bg_opacity < 95.0 {
            match rf_glass::state(hwnd) {
                rf_glass::GlassState::Running => {
                    if !self.glass_running_logged {
                        glass_dbg("running", "");
                        self.glass_running_logged = true;
                    }
                    self.glass_retries = 0;
                    // Adaptive wash input: mean brightness behind the glass (free readback).
                    self.backdrop_lum = rf_glass::backdrop_luma(hwnd);
                }
                rf_glass::GlassState::Failed(why) => {
                    glass_dbg("failed", &why);
                    self.glass_running_logged = false;
                    if self.glass_retries < 3 && self.tick >= self.glass_next_retry_tick {
                        self.glass_retries += 1;
                        let wait = match self.glass_retries { 1 => 5, 2 => 30, _ => 120 };
                        self.glass_next_retry_tick = self.tick + wait;
                        if rf_glass::attach_with(hwnd, rf_glass::GlassOptions::window(true)) {
                            glass_dbg("reattach", "");
                        } else {
                            glass_dbg("reattach_failed", "");
                        }
                    }
                }
                rf_glass::GlassState::Off => {
                    if self.glass_retries < 3 && self.tick >= self.glass_next_retry_tick {
                        self.glass_retries += 1;
                        let wait = match self.glass_retries { 1 => 5, 2 => 30, _ => 120 };
                        self.glass_next_retry_tick = self.tick + wait;
                        if rf_glass::attach_with(hwnd, rf_glass::GlassOptions::window(true)) {
                            glass_dbg("attach", "");
                        } else {
                            glass_dbg("attach_failed", "");
                        }
                    }
                }
                rf_glass::GlassState::Starting => {}
            }
        } else if rf_glass::state(hwnd) != rf_glass::GlassState::Off {
            rf_glass::detach(hwnd);
            glass_dbg("detached", "");
            self.glass_running_logged = false;
        }
    }

    /// Suggestion 7: always-on-top Z-order + layered-window opacity on the native HWND.
    /// The handle is fetched once via raw-window-handle, then cached in hwnd_val.
    fn apply_win_style(&mut self, window: &mut Window) {
        let hwnd = match self.hwnd_val {
            Some(v) => v as *mut c_void,
            None => {
                let Ok(wh) = HasWindowHandle::window_handle(window) else { return };
                let RawWindowHandle::Win32(w32) = wh.as_raw() else { return };
                let v = w32.hwnd.get();
                self.hwnd_val = Some(v);
                v as *mut c_void
            }
        };
        // Edition-2024 unsafe-extern calls; hwnd is our own cached window handle.
        unsafe {
            SetWindowPos(
                hwnd,
                if self.aot { (-1isize) as *mut c_void } else { (-2isize) as *mut c_void },
                0, 0, 0, 0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            if self.opacity_pct < 100.0 {
                if ex & WS_EX_LAYERED == 0 {
                    SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_LAYERED);
                }
                let byte = (self.opacity_pct.clamp(OPACITY_MIN, 100.0) / 100.0 * 255.0).round() as u8;
                SetLayeredWindowAttributes(hwnd, 0, byte, LWA_ALPHA);
            } else if ex & WS_EX_LAYERED != 0 {
                // Back to opaque: drop the layered style (alpha becomes irrelevant).
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex & !WS_EX_LAYERED);
            }
        }
    }

    // ---------- content per view ----------

    /// Manual scroll region — replaces kit's `overflow_y_scrollbar` wrapper, which never
    /// overflows under gpui-fast (the area stretches to content height → dead wheel + no bar;
    /// probe-verified 2026-12-22). Structure: clip container → negative-margin content +
    /// custom scrollbar overlay. Wheel via `on_scroll_wheel`; the bar gives mouse-drag
    /// navigation (user request). Offsets are per-view and survive tab switches.
    /// TM-style canvas graph: horizontal grid + filled area columns + a crisp stroke line on
    /// top. `series` holds owned value lists so the paint closure stays 'static; values are
    /// raw units scaled by `scale_max`.
    fn perf_canvas(&self, series: Vec<(Vec<f32>, Rgba)>, scale_max: f32) -> impl IntoElement {
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let w = f32::from(bounds.size.width);
                let h = f32::from(bounds.size.height);
                let ox = f32::from(bounds.origin.x);
                let oy = f32::from(bounds.origin.y);
                // Horizontal grid at 0/25/50/75/100% of scale.
                for g in 0..=4 {
                    let y = oy + h * (g as f32) / 4.0;
                    window.paint_quad(quad(
                        Bounds { origin: point(px(ox), px(y - 0.5)), size: size(px(w), px(1.0)) },
                        px(0.), Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.07 }, px(0.), transparent(), Default::default(),
                    ));
                }
                for (vals, color) in &series {
                    if vals.len() < 2 { continue; }
                    let cw = w / vals.len() as f32;
                    // Filled area: one column per sample (TM's solid-graph look).
                    for (i, v) in vals.iter().enumerate() {
                        let vh = (v / scale_max).clamp(0.0, 1.0) * h;
                        if vh <= 0.0 { continue; }
                        window.paint_quad(quad(
                            Bounds { origin: point(px(ox + cw * i as f32), px(oy + h - vh)), size: size(px(cw.max(1.0)), px(vh)) },
                            px(0.), Rgba { r: color.r, g: color.g, b: color.b, a: 0.30 }, px(0.), transparent(), Default::default(),
                        ));
                    }
                    // Stroke line on top of the fill.
                    let mut builder = PathBuilder::stroke(px(1.5));
                    for (i, v) in vals.iter().enumerate() {
                        let x = ox + cw * (i as f32 + 0.5);
                        let y = oy + h - (v / scale_max).clamp(0.0, 1.0) * h;
                        if i == 0 { builder.move_to(point(px(x), px(y))); } else { builder.line_to(point(px(x), px(y))); }
                    }
                    if let Ok(path) = builder.build() {
                        window.paint_path(path, *color);
                    }
                }
            },
        )
        .size_full()
    }

    /// Suggestion 6: per-core sparkline grid — one mini filled graph per logical processor,
    /// painted as a single canvas (cell layout computed from the paint bounds).
    fn perf_cores_canvas(&self, hist: Vec<Vec<f32>>, cols: usize) -> impl IntoElement {
        let n = hist.last().map(|v| v.len()).unwrap_or(0);
        let rows = if cols > 0 { (n + cols - 1) / cols } else { 0 };
        let cell_h = 34.0f32;
        let gap = 6.0f32;
        let total_h = rows as f32 * (cell_h + gap);
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let w = f32::from(bounds.size.width);
                let ox = f32::from(bounds.origin.x);
                let oy = f32::from(bounds.origin.y);
                if cols == 0 || hist.is_empty() { return; }
                let Some(last) = hist.last() else { return };
                let cell_w = (w - gap * (cols as f32 - 1.0)) / cols as f32;
                for c in 0..last.len() {
                    let cx = ox + (c as f32 % cols as f32) * (cell_w + gap);
                    let cy = oy + (c as f32 / cols as f32).floor() * (cell_h + gap);
                    // Cell background.
                    window.paint_quad(quad(
                        Bounds { origin: point(px(cx), px(cy)), size: size(px(cell_w), px(cell_h)) },
                        px(5.), Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.04 }, px(5.), transparent(), Default::default(),
                    ));
                    // Sparkline for this core: filled columns + stroke (TM's solid-graph look).
                    let series: Vec<f32> = hist.iter().filter_map(|snap| snap.get(c).copied()).collect();
                    if series.len() < 2 { continue; }
                    let cw = cell_w / series.len() as f32;
                    for (i, v) in series.iter().enumerate() {
                        let vh = (v / 100.0).clamp(0.0, 1.0) * (cell_h - 4.0);
                        if vh <= 0.0 { continue; }
                        window.paint_quad(quad(
                            Bounds { origin: point(px(cx + cw * i as f32), px(cy + cell_h - 2.0 - vh)), size: size(px(cw.max(1.0)), px(vh)) },
                            px(0.), Rgba { r: 0.19, g: 0.82, b: 0.35, a: 0.30 }, px(0.), transparent(), Default::default(),
                        ));
                    }
                    let mut builder = PathBuilder::stroke(px(1.2));
                    for (i, v) in series.iter().enumerate() {
                        let x = cx + cw * (i as f32 + 0.5);
                        let y = cy + cell_h - 2.0 - (v / 100.0).clamp(0.0, 1.0) * (cell_h - 4.0);
                        if i == 0 { builder.move_to(point(px(x), px(y))); } else { builder.line_to(point(px(x), px(y))); }
                    }
                    if let Ok(path) = builder.build() {
                        window.paint_path(path, rgb(0x30d158));
                    }
                }
            },
        )
        .w_full()
        .h(px(total_h))
    }

    /// Performance tab rebuilt Task-Manager-style: component sub-nav chips on top, then a big
    /// value + canvas graph (grid, area fill, stroke line) with a right-hand info column of
    /// static identity rows. Data lands at 1 Hz from the tick task; until the first sample
    /// arrives the tab shows an empty state. Untranslated strings fall back to their key.
    fn performance_content(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // Sub-nav chips — Task Manager's component switcher.
        let mut nav = div().h(px(36.)).flex().items_center().gap(px(6.));
        for m in PerfMetric::ALL {
            let active = self.perf_view == m;
            let chip = div().h(px(28.)).px(px(12.)).rounded(px(7.))
                .flex().items_center()
                .bg(if active { accent_soft() } else { transparent() })
                .text_size(px(12.))
                .text_color(if active { accent() } else { ink_dim() })
                .child(Label::new(self.t(m.label())).text_size(px(12.)).text_color(if active { accent() } else { ink_dim() }));
            let chip = click(chip, format!("perf_metric_{}", m.label()), cx.listener(move |this: &mut Pkiller, _, _, cx| {
                this.perf_view = m;
                save_perf_view(m);
                cx.notify();
            }));
            nav = nav.child(chip);
        }

        let Some(ps) = self.perf.as_ref() else {
            let waiting = div().w_full().rounded(px(10.))
                .bg(Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.04 })
                .border_1().border_color(Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.08 })
                .p(px(24.))
                .child(Label::new(self.t("Waiting for performance data...")).text_color(ink_dim()));
            return div().v_flex().flex_1().px(px(14.)).pt(px(8.)).gap(px(10.))
                .child(nav).child(waiting);
        };

        // Per-metric payload: big value, graph series, scale, info rows.
        let mut value_text = String::new();
        let mut sub_text = String::new();
        let mut series: Vec<(Vec<f32>, Rgba)> = Vec::new();
        let mut scale_max = 100.0f32;
        let mut rows: Vec<(String, String)> = Vec::new();
        match self.perf_view {
            PerfMetric::Cpu => {
                let vals: Vec<f32> = self.perf_hist_cpu.iter().copied().collect();
                value_text = format!("{:.0}%", ps.cpu_pct);
                sub_text = self.t("Utilization");
                series = vec![(vals, rgb(0x30d158))];
                scale_max = 100.0;
                rows.push((self.t("CPU"), self.sys_info.cpu_name.clone()));
                rows.push((self.t("Logical processors"), self.sys_info.logical_procs.to_string()));
                if self.sys_info.cpu_mhz > 0 {
                    rows.push((self.t("Base speed"), format!("{} MHz", self.sys_info.cpu_mhz)));
                }
            }
            PerfMetric::Memory => {
                let total_gb = (ps.mem_total_mb as f32 / 1024.0).max(0.1);
                let vals: Vec<f32> = self.perf_hist_mem_pct.iter().map(|p| p / 100.0 * total_gb).collect();
                value_text = format!("{:.1} / {:.0} GB", ps.mem_used_mb / 1024.0, total_gb);
                sub_text = self.t("In use");
                series = vec![(vals, rgb(0x0a84ff))];
                scale_max = total_gb;
                rows.push((self.t("Installed"), format!("{:.0} GB", total_gb)));
                rows.push((self.t("In use"), format!("{:.1} GB", ps.mem_used_mb / 1024.0)));
                rows.push((self.t("Available"), format!("{:.1} GB", ps.mem_avail_mb / 1024.0)));
                rows.push((self.t("Committed"), format!("{:.1} / {:.0} GB", ps.commit_used_mb / 1024.0, ps.commit_limit_mb / 1024.0)));
            }
            PerfMetric::Disk => {
                let vals: Vec<f32> = self.perf_hist_disk.iter().copied().collect();
                value_text = format!("{:.0}%", ps.disk_pct);
                sub_text = self.t("Active time");
                series = vec![(vals, rgb(0xff9f0a))];
                scale_max = 100.0;
                rows.push((self.t("Active time"), format!("{:.0}%", ps.disk_pct)));
                rows.push((self.t("Read"), format!("{:.1} MB/s", ps.disk_read_mbs)));
                rows.push((self.t("Write"), format!("{:.1} MB/s", ps.disk_write_mbs)));
            }
            PerfMetric::Network => {
                let rx: Vec<f32> = self.perf_hist_net_rx.iter().copied().collect();
                let tx: Vec<f32> = self.perf_hist_net_tx.iter().copied().collect();
                scale_max = rx.iter().chain(tx.iter()).cloned().fold(1.0f32, f32::max);
                value_text = format!("↓ {:.2} · ↑ {:.2} Mb/s", ps.net_rx_mbps, ps.net_tx_mbps);
                sub_text = self.t("Receive / Send");
                series = vec![(rx, rgb(0xbf5af2)), (tx, rgb(0x64d2ff))];
                if let Some(a) = self.sys_info.net_adapters.first() {
                    rows.push((self.t("Adapter"), a.clone()));
                }
                rows.push((self.t("Receive"), format!("{:.2} Mb/s", ps.net_rx_mbps)));
                rows.push((self.t("Send"), format!("{:.2} Mb/s", ps.net_tx_mbps)));
            }
            PerfMetric::Gpu => {
                let vals: Vec<f32> = self.perf_hist_gpu_mb.iter().map(|&v| v as f32).collect();
                scale_max = vals.iter().cloned().fold(1.0f32, f32::max);
                value_text = match ps.gpu_mem_used_mb { Some(g) => format!("{:.0} MB", g), None => "—".to_string() };
                sub_text = self.t("Dedicated GPU memory in use");
                series = vec![(vals, rgb(0x64d2ff))];
                rows.push((self.t("GPU"), if self.sys_info.gpu_names.is_empty() { "—".to_string() } else { self.sys_info.gpu_names.join(", ") }));
                rows.push((self.t("Dedicated GPU memory in use"), match ps.gpu_mem_used_mb { Some(g) => format!("{:.0} MB", g), None => self.t("Not available") }));
            }
        }

        // Info column (TM's right-hand static facts panel).
        let mut info = div().w(px(230.)).v_flex().gap(px(5.));
        for (k, v) in rows {
            info = info.child(
                div().flex().justify_between().gap(px(8.))
                    .child(Label::new(k).text_size(px(11.5)).text_color(ink_dim()).truncate())
                    .child(Label::new(v).text_size(px(11.5)).text_color(ink()).truncate()),
            );
        }

        let graph = div().w_full().h(px(240.)).rounded(px(10.))
            .bg(Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.04 })
            .border_1().border_color(Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.08 })
            .overflow_hidden()
            .child(self.perf_canvas(series, scale_max));

        // Suggestion 6: per-core sparkline grid under the main graph (CPU view only).
        let cores_cols = 8usize;
        let show_cores = self.perf_view == PerfMetric::Cpu && !self.perf_hist_cores.is_empty();
        let n_cores = self.perf_hist_cores.back().map(|v| v.len()).unwrap_or(0);
        let core_rows = if show_cores { (n_cores + cores_cols - 1) / cores_cols } else { 0 };
        let grid_h = core_rows as f32 * 40.0;
        let cores_section = if show_cores {
            let hist: Vec<Vec<f32>> = self.perf_hist_cores.iter().cloned().collect();
            div().v_flex().gap(px(6.))
                .child(Label::new(self.t("Logical processors")).text_size(px(11.5)).text_color(ink_dim()))
                .child(self.perf_cores_canvas(hist, cores_cols))
        } else {
            div()
        };

        let body = div().v_flex().flex_1().px(px(14.)).pt(px(8.)).gap(px(10.))
            .child(nav)
            .child(
                div().h_flex().gap(px(12.))
                    .child(div().flex_1().v_flex().gap(px(6.))
                        .child(div().flex().items_end().gap(px(8.))
                            .child(Label::new(value_text).text_size(px(26.)).text_color(ink()))
                            .child(Label::new(sub_text).text_size(px(11.5)).text_color(ink_dim())))
                        .child(graph)
                        .child(cores_section))
                    .child(info),
            );
        // One screenful normally; scroll_area keeps short windows usable.
        let content_h = 360.0 + if show_cores { grid_h + 24.0 } else { 0.0 };
        div().v_flex().flex_1()
            .child(self.scroll_area("performance", content_h, body, cx))
    }


    fn scroll_area(&self, key: &str, content_h: f32, inner: Div, cx: &mut Context<Self>) -> impl IntoElement {
        let vh = self.viewport_h.max(120.0);
        let max_off = (content_h - vh).max(0.0);
        let off = self.scroll_off.get(key).copied().unwrap_or(0.0).clamp(0.0, max_off);
        let k = key.to_string();
        // Each listener closure owns its own copy — `move` closures can't share one String.
        let k_move = key.to_string();
        let k_down = key.to_string();

        let area = div().v_flex().w_full().flex_1().relative().overflow_hidden()
            .on_scroll(cx.listener(move |this: &mut Pkiller, ev: &ScrollEvent, _, cx| {
                // Sign convention (bisect-proven 2026-12-22): this fork delivers wheel-DOWN
                // as a NEGATIVE delta, so scrolling down means subtracting. Lines multiplier
                // ≈ one row height (Windows default = 3 lines/notch → ~120 px/notch).
                let dy = match &ev.delta {
                    ScrollDelta::Pixels(p) => f32::from(p.y),
                    ScrollDelta::Lines(l) => l.y * 40.0,
                };
                if dy == 0.0 { return; }
                let mx = (content_h - vh).max(0.0);
                let cur = this.scroll_off.get(&k).copied().unwrap_or(0.0);
                this.scroll_off.insert(k.clone(), (cur - dy).clamp(0.0, mx));
                cx.notify();
            }))
            .on_mouse_move(cx.listener(move |this: &mut Pkiller, ev: &MouseMoveEvent, _, cx| {
                let Some((dk, gy, off0)) = this.scroll_drag.clone() else { return; };
                if dk != k_move { return; }
                if ev.pressed_button != Some(MouseButton::Left) {
                    // Released outside the window — self-heal instead of sticking.
                    this.scroll_drag = None;
                    cx.notify();
                    return;
                }
                let dy = (f32::from(ev.position.y) - gy) * (content_h / vh.max(1.0));
                let mx = (content_h - vh).max(0.0);
                this.scroll_off.insert(k_move.clone(), (off0 + dy).clamp(0.0, mx));
                cx.notify();
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(move |this: &mut Pkiller, _, _, cx| {
                if this.scroll_drag.take().is_some() { cx.notify(); }
            }))
            .child(div().w_full().mt(px(-off)).child(inner));

        // Custom scrollbar — only when the list actually overflows. Thumb height follows the
        // visible fraction; position follows the offset fraction. Drag is handled by the
        // area-level mouse-move listener above (works anywhere over the list, not just on the thumb).
        if max_off <= 0.0 { return area; }
        let thumb_h = ((vh / content_h.max(1.0)) * vh).clamp(28.0, vh);
        let thumb_y = (off / max_off) * (vh - thumb_h);
        let track = div().absolute().top(px(0.)).bottom(px(0.)).right(px(3.)).w(px(9.))
            .rounded(px(4.5)).bg(Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.05 })
            .child(
                div().absolute().top(px(thumb_y)).left(px(1.5)).right(px(1.5)).h(px(thumb_h))
                    .rounded(px(3.)).bg(Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.30 })
                    .on_mouse_down(MouseButton::Left, cx.listener(move |this: &mut Pkiller, ev: &MouseDownEvent, _, cx| {
                        this.scroll_drag = Some((k_down.clone(), f32::from(ev.position.y), this.scroll_off.get(&k_down).copied().unwrap_or(0.0)));
                        cx.notify();
                    })),
            );
        area.child(track)
    }

    /// Settings / keyboard-shortcuts card — opened by the gear pinned to the rail bottom.
    /// The shortcut list mirrors `intercept_keystrokes`; combos are universal (never localized).
    /// Header/picker label for a column key — READ/WRITE/COMMIT reuse existing locale keys.
    fn col_label(&self, ck: &str) -> String {
        match ck {
            "READ" => self.t("Read"),
            "WRITE" => self.t("Write"),
            "COMMIT" => self.t("Committed"),
            _ => self.t(ck),
        }
    }

    fn settings_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let scrim = div().absolute().w_full().h_full()
            .bg(scrim_bg())
            .flex().justify_center().items_start();
        let scrim = click(scrim, "settings_scrim", cx.listener(|this: &mut Pkiller, _, _, cx| {
            this.settings_open = false;
            cx.notify();
        }));
        // Language chips — two rows of five; native names are proper nouns (never translated).
        let mut lang_grid = div().v_flex().mx_2().gap(px(6.));
        for chunk in LANG_NAMES.chunks(5) {
            let mut row = div().flex().items_center().gap(px(6.));
            for (code, name) in chunk {
                let active = self.l10n.lang == *code;
                let c = code.to_string();
                let chip = div().h(px(26.)).px(px(9.)).rounded(px(13.))
                    .flex().items_center().justify_center()
                    .bg(if active { accent_soft() } else { Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.05 } })
                    .text_size(px(11.5))
                    .text_color(if active { accent() } else { ink_dim() })
                    .child(Label::new(name.to_string()).text_size(px(11.5)).text_color(if active { accent() } else { ink_dim() }));
                let chip = click(chip, format!("lang_set_{}", code), cx.listener(move |this: &mut Pkiller, _, _, cx| {
                    this.l10n.lang = c.clone();
                    persist_lang(&c);
                    cx.notify();
                }));
                row = row.child(chip);
            }
            lang_grid = lang_grid.child(row);
        }

        // Theme chips — Glass rendering arrives in a future update; the choice persists now.
        let mut theme_row = div().flex().items_center().gap(px(6.)).mx_2();
        for (key, label) in [("dark", self.t("Dark")), ("glass", self.t("Glass"))] {
            let active = self.theme == key;
            let k = key.to_string();
            let chip = div().h(px(26.)).px(px(12.)).rounded(px(13.))
                .flex().items_center().justify_center()
                .bg(if active { accent_soft() } else { Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.05 } })
                .text_size(px(11.5))
                .text_color(if active { accent() } else { ink_dim() })
                .child(Label::new(label).text_size(px(11.5)).text_color(if active { accent() } else { ink_dim() }));
            let chip = click(chip, format!("theme_set_{}", key), cx.listener(move |this: &mut Pkiller, _, window: &mut Window, cx| {
                this.theme = k.clone();
                save_theme(&k);
                // Theme chips act as Background-slider presets; appearance follows the alpha.
                // With the real glass engine behind, a light wash (35) keeps the glass clearly visible.
                this.bg_opacity = if k == "glass" { 35.0 } else { 96.0 };
                window.set_background_appearance(appearance_for_bg(this.bg_opacity));
                save_win_style(this.aot, this.opacity_pct, this.bg_opacity);
                cx.notify();
            }));
            theme_row = theme_row.child(chip);
        }

        // Column visibility chips — ✓ = shown; click toggles, choice persists in layout.json.
        let mut col_grid = div().flex().items_center().gap(px(6.)).mx_2().flex_wrap();
        for ck in self.col_order.iter() {
            let visible = !self.col_hidden.contains(ck.as_str());
            let k = ck.clone();
            let label = self.col_label(ck);
            let chip = div().h(px(26.)).px(px(10.)).rounded(px(13.))
                .flex().items_center().justify_center()
                .bg(if visible { accent_soft() } else { Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.05 } })
                .text_size(px(11.5))
                .text_color(if visible { accent() } else { ink_dim() })
                .child(Label::new(format!("{}{}", if visible { "✓ " } else { "" }, label)).text_size(px(11.5)).text_color(if visible { accent() } else { ink_dim() }));
            let chip = click(chip, format!("col_toggle_{}", k), cx.listener(move |this: &mut Pkiller, _, _, cx| {
                if this.col_hidden.contains(&k) { this.col_hidden.remove(&k); }
                else { this.col_hidden.insert(k.clone()); }
                save_col_hidden(&this.col_hidden);
                cx.notify();
            }));
            col_grid = col_grid.child(chip);
        }

        let rows: [(String, &str); 5] = [
            (self.t("End selected app(s)"), "Del"),
            (self.t("Preview selected app"), "Space"),
            (self.t("Search"), "/"),
            (self.t("Command palette"), "Ctrl+Shift+P"),
            (self.t("Close dialogs & overlays"), "Esc"),
        ];
        // Suggestion 7: always-on-top toggle + opacity slider (click/drag the bar; drag
        // state comes free from MouseMoveEvent.pressed_button — self-heals on out-window release).
        let win_header = div().px_3().pt(px(10.)).pb(px(4.))
            .child(Label::new(self.t("Window")).text_size(px(13.5)).text_color(ink()));
        let aot_chip = div().h(px(26.)).px(px(10.)).rounded(px(13.))
            .flex().items_center().justify_center()
            .bg(if self.aot { accent_soft() } else { Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.05 } })
            .child(Label::new(self.t("Always on top")).text_size(px(11.5))
                .text_color(if self.aot { accent() } else { ink_dim() }));
        let aot_chip = click(aot_chip, "set_aot", cx.listener(|this: &mut Pkiller, _, window: &mut Window, cx| {
            this.aot = !this.aot;
            this.apply_win_style(window);
            save_win_style(this.aot, this.opacity_pct, this.bg_opacity);
            cx.notify();
        }));
        let fill_frac = ((self.opacity_pct - OPACITY_MIN) / (100.0 - OPACITY_MIN)).clamp(0.0, 1.0);
        let op_bar = div().w(px(OPACITY_TRACK_W)).h(px(6.)).flex()
            .child(div().w(px(OPACITY_TRACK_W * fill_frac)).h(px(6.)).rounded(px(3.)).bg(accent()))
            .child(div().flex_1().h(px(6.)).rounded(px(3.)).bg(Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.10 }));
        // Label lives on the chip row, NOT beside the bar: justify_center would center the
        // [bar+label] pair and shift the bar off the deterministic click math
        // (bar_left = win_w/2 - 110 requires the bar alone centered in the padded content).
        let op_label = Label::new(format!("{:.0}%", self.opacity_pct)).text_size(px(11.)).text_color(ink_dim());
        let op_row = div().py(px(6.)).flex().items_center().justify_center()
            .child(op_bar);
        let op_row = click(op_row, "opacity_track", cx.listener(|_this: &mut Pkiller, _, _, cx| {
            cx.stop_propagation();
        }))
            .on_mouse_down(MouseButton::Left, cx.listener(move |this: &mut Pkiller, ev: &MouseDownEvent, window: &mut Window, cx| {
                let bar_left = (this.win_w - 430.0) / 2.0 + 105.0;
                let frac = ((f32::from(ev.position.x) - bar_left) / OPACITY_TRACK_W).clamp(0.0, 1.0);
                this.opacity_pct = (OPACITY_MIN + (100.0 - OPACITY_MIN) * frac).round();
                this.apply_win_style(window);
                save_win_style(this.aot, this.opacity_pct, this.bg_opacity);
                cx.notify();
            }))
            .on_mouse_move(cx.listener(move |this: &mut Pkiller, ev: &MouseMoveEvent, window: &mut Window, cx| {
                if ev.pressed_button == Some(MouseButton::Left) {
                    let bar_left = (this.win_w - 430.0) / 2.0 + 105.0;
                    let frac = ((f32::from(ev.position.x) - bar_left) / OPACITY_TRACK_W).clamp(0.0, 1.0);
                    this.opacity_pct = (OPACITY_MIN + (100.0 - OPACITY_MIN) * frac).round();
                    this.apply_win_style(window);
                    save_win_style(this.aot, this.opacity_pct, this.bg_opacity);
                    cx.notify();
                }
            }));
        // Background slider (the Liquid Glass control): 0 = no base fill at all — only the
        // structural lines and the desktop show through; 100 = solid dark. Same centered-track
        // click math as the opacity bar (x-only, so stacking rows needs no extra geometry).
        let bg_fill = (self.bg_opacity / 100.0).clamp(0.0, 1.0);
        let bg_bar = div().w(px(OPACITY_TRACK_W)).h(px(6.)).flex()
            .child(div().w(px(OPACITY_TRACK_W * bg_fill)).h(px(6.)).rounded(px(3.)).bg(accent()))
            .child(div().flex_1().h(px(6.)).rounded(px(3.)).bg(Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.10 }));
        let bg_pct = Label::new(format!("{:.0}%", self.bg_opacity)).text_size(px(11.)).text_color(ink_dim());
        let bg_head = div().flex().items_center().gap(px(8.))
            .child(Label::new(self.t("Background")).text_size(px(11.5)).text_color(ink_dim()))
            .child(bg_pct);
        let bg_row = div().py(px(6.)).flex().items_center().justify_center()
            .child(bg_bar);
        let bg_row = click(bg_row, "bg_track", cx.listener(|_this: &mut Pkiller, _, _, cx| {
            cx.stop_propagation();
        }))
            .on_mouse_down(MouseButton::Left, cx.listener(move |this: &mut Pkiller, ev: &MouseDownEvent, window: &mut Window, cx| {
                let bar_left = (this.win_w - 430.0) / 2.0 + 105.0;
                let frac = ((f32::from(ev.position.x) - bar_left) / OPACITY_TRACK_W).clamp(0.0, 1.0);
                this.bg_opacity = (100.0 * frac).round();
                window.set_background_appearance(appearance_for_bg(this.bg_opacity));
                save_win_style(this.aot, this.opacity_pct, this.bg_opacity);
                cx.notify();
            }))
            .on_mouse_move(cx.listener(move |this: &mut Pkiller, ev: &MouseMoveEvent, window: &mut Window, cx| {
                if ev.pressed_button == Some(MouseButton::Left) {
                    let bar_left = (this.win_w - 430.0) / 2.0 + 105.0;
                    let frac = ((f32::from(ev.position.x) - bar_left) / OPACITY_TRACK_W).clamp(0.0, 1.0);
                    this.bg_opacity = (100.0 * frac).round();
                    window.set_background_appearance(appearance_for_bg(this.bg_opacity));
                    save_win_style(this.aot, this.opacity_pct, this.bg_opacity);
                    cx.notify();
                }
            }));
        // Glass look sliders (B): frost / tint / refraction / saturation, 0-100 each,
        // live to the engine + persisted. Compact single row per param: label(88) + bar(220)
        // + percent; x-only click math like the others — bar_left = card_left + 12 + 88 + 8.
        let mut look_rows: Vec<Div> = Vec::new();
        for (pk, label, val) in [
            ("frost", self.t("Frost"), self.look_frost),
            ("tint", self.t("Tint"), self.look_tint),
            ("refraction", self.t("Refraction"), self.look_refraction),
            ("saturation", self.t("Saturation"), self.look_saturation),
        ] {
            let fill = (val / 100.0).clamp(0.0, 1.0);
            let bar = div().w(px(OPACITY_TRACK_W)).h(px(6.)).flex()
                .child(div().w(px(OPACITY_TRACK_W * fill)).h(px(6.)).rounded(px(3.)).bg(accent()))
                .child(div().flex_1().h(px(6.)).rounded(px(3.)).bg(Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.10 }));
            let pct = Label::new(format!("{:.0}%", val)).text_size(px(11.)).text_color(ink_dim());
            let row = div().flex().items_center().gap(px(8.))
                .child(div().w(px(88.)).child(Label::new(label).text_size(px(11.5)).text_color(ink_dim())))
                .child(bar)
                .child(div().w(px(40.)).flex().justify_end().child(pct));
            let row = click(row, format!("look_track_{}", pk), cx.listener(|_this: &mut Pkiller, _, _, cx| {
                cx.stop_propagation();
            }))
                .on_mouse_down(MouseButton::Left, cx.listener(move |this: &mut Pkiller, ev: &MouseDownEvent, _, cx| {
                    let bar_left = (this.win_w - 430.0) / 2.0 + 108.0;
                    let frac = ((f32::from(ev.position.x) - bar_left) / OPACITY_TRACK_W).clamp(0.0, 1.0);
                    let v = (100.0 * frac).round();
                    match pk {
                        "frost" => this.look_frost = v,
                        "tint" => this.look_tint = v,
                        "refraction" => this.look_refraction = v,
                        _ => this.look_saturation = v,
                    }
                    rf_glass::set_look(rf_glass::LookParams {
                        frost: this.look_frost, tint: this.look_tint,
                        refraction: this.look_refraction, saturation: this.look_saturation,
                    });
                    save_look(&[this.look_frost, this.look_tint, this.look_refraction, this.look_saturation]);
                    cx.notify();
                }))
                .on_mouse_move(cx.listener(move |this: &mut Pkiller, ev: &MouseMoveEvent, _, cx| {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        let bar_left = (this.win_w - 430.0) / 2.0 + 108.0;
                        let frac = ((f32::from(ev.position.x) - bar_left) / OPACITY_TRACK_W).clamp(0.0, 1.0);
                        let v = (100.0 * frac).round();
                        match pk {
                            "frost" => this.look_frost = v,
                            "tint" => this.look_tint = v,
                            "refraction" => this.look_refraction = v,
                            _ => this.look_saturation = v,
                        }
                        rf_glass::set_look(rf_glass::LookParams {
                            frost: this.look_frost, tint: this.look_tint,
                            refraction: this.look_refraction, saturation: this.look_saturation,
                        });
                        save_look(&[this.look_frost, this.look_tint, this.look_refraction, this.look_saturation]);
                        cx.notify();
                    }
                }));
            look_rows.push(row);
        }
        let chip_row = div().flex().items_center().gap(px(8.)).child(aot_chip).child(op_label);
        let win_row = div().px_3().v_flex().gap(px(6.)).child(chip_row).child(op_row).child(bg_head).child(bg_row).children(look_rows);

        let mut card = div().v_flex().w(px(430.)).rounded(px(12.)).bg(card_bg())
            .border_1().border_color(card_rim()).py(px(6.))
            .child(
                div().px_3().pt(px(8.)).pb(px(4.))
                    .child(Label::new(self.t("Language")).text_size(px(13.5)).text_color(ink())),
            )
            .child(lang_grid)
            .child(
                div().px_3().pt(px(10.)).pb(px(4.))
                    .child(Label::new(self.t("Theme")).text_size(px(13.5)).text_color(ink())),
            )
            .child(theme_row)
            .child(
                div().px_3().pt(px(10.)).pb(px(4.))
                    .child(Label::new(self.t("Columns")).text_size(px(13.5)).text_color(ink())),
            )
            .child(col_grid)
            .child(win_header)
            .child(win_row)
            .child({
                // Mini window section: master toggle (off by default = zero resource use);
                // per-graph checkboxes appear only while it is on.
                let master = div().h(px(26.)).px(px(10.)).rounded(px(13.))
                    .flex().items_center().justify_center()
                    .bg(if self.mini_on { accent_soft() } else { Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.05 } })
                    .child(Label::new(self.t("Floating graphs")).text_size(px(11.5))
                        .text_color(if self.mini_on { accent() } else { ink_dim() }));
                let master = click(master, "set_mini", cx.listener(|this: &mut Pkiller, _, _, cx| {
                    this.set_mini_on(!this.mini_on, cx);
                }));
                let graphs = self.mini_snap.lock().unwrap().graphs;
                let mut chips = div().flex().items_center().gap(px(6.)).flex_wrap();
                for (i, key) in ["CPU", "Memory", "GPU", "Disk", "Network"].iter().enumerate() {
                    let on = graphs[i];
                    let chip = div().h(px(24.)).px(px(9.)).rounded(px(12.))
                        .flex().items_center().justify_center()
                        .bg(if on { accent_soft() } else { Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.05 } })
                        .child(Label::new(format!("{}{}", if on { "✓ " } else { "" }, self.t(key))).text_size(px(11.))
                            .text_color(if on { accent() } else { ink_dim() }));
                    let chip = click(chip, format!("mini_graph_{}", i), cx.listener(move |this: &mut Pkiller, _, _, cx| {
                        this.toggle_mini_graph(i, cx);
                    }));
                    chips = chips.child(chip);
                }
                div().px_3().pt(px(10.)).pb(px(4.)).v_flex().gap(px(6.))
                    .child(Label::new(self.t("Mini window")).text_size(px(13.5)).text_color(ink()))
                    .child(master)
                    .child(if self.mini_on { chips } else { div() })
            })
            .child(
                div().px_3().pt(px(10.)).pb(px(4.))
                    .child(Label::new(self.t("Keyboard shortcuts")).text_size(px(13.5)).text_color(ink())),
            );
        for (action, combo) in rows {
            card = card.child(
                div().h(px(30.)).mx_2().px_3().rounded(px(6.))
                    .flex().items_center().justify_between()
                    .text_size(px(12.5))
                    .child(Label::new(action).text_color(ink()))
                    .child(Label::new(combo).text_size(px(12.)).text_color(accent())),
            );
        }
        // Card swallows clicks so the scrim doesn't dismiss on in-card interaction.
        let card = click(card, "settings_card", cx.listener(|_this: &mut Pkiller, _, _, cx| {
            cx.stop_propagation();
        }));
        scrim.child(div().pt(px(64.)).child(card))
    }

    /// Localized stop-confirmation texts — replaces pk-core's verbatim English strings at the
    /// UI layer (pk-core keeps its ported contract; translation lives here where l10n lives).
    fn stop_confirmation_texts(&self, targets: &[AppStopTarget], action: StopAction) -> (String, String) {
        let force = action == StopAction::ForceStop;
        let question = if targets.len() == 1 {
            let name = &targets[0].display_name;
            if force { self.t_fmt("Force stop {0}?", name, "") } else { self.t_fmt("Close {0}?", name, "") }
        } else {
            let n = targets.len().to_string();
            if force { self.t_fmt("Force stop {0} apps?", &n, "") } else { self.t_fmt("Close {0} apps?", &n, "") }
        };
        let warning = if force {
            self.t("This will end the process tree immediately and may lose unsaved work.")
        } else {
            self.t("Each app is asked to close normally.")
        };
        let names: Vec<&str> = targets.iter().map(|t| t.display_name.as_str()).collect();
        let affected = self.t_fmt("Apps affected: {0}", &names.join(", "), "");
        (format!("{} {}", question, warning), affected)
    }

    fn content(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // child() is generic over IntoElement, so the arms need not share one opaque type.
        let mut root = div().v_flex().flex_1();
        match self.view {
            ViewKind::Processes => root = root.child(self.processes_content(cx)),
            ViewKind::Details => root = root.child(self.details_content(cx)),
            ViewKind::Startup => root = root.child(self.startup_content(cx)),
            ViewKind::Users => root = root.child(self.users_content(cx)),
            ViewKind::Services => root = root.child(self.services_content(cx)),
            ViewKind::Performance => root = root.child(self.performance_content(cx)),
        }
        root
    }

    fn processes_content(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // Search filter (UI-side so typing is instant; mirrors pk-core's present() predicate).
        let query = self.search_query(cx);
        // Active saved view (palette-applied preset); None = unfiltered.
        let view = self.active_view.and_then(|i| VIEW_PRESETS.get(i));

        // Totals line above the header: summed CPU + memory of the FILTERED groups (what you
        // see is what adds up) + system-wide network rate from the latest perf sample.
        let filtered: Vec<&AppGroup> = self.groups.iter()
            .filter(|g| matches_search(g, &query) && matches_view(g, view))
            .collect();
        let cpu_sum: f64 = filtered.iter().map(|g| g.cpu_percent).sum();
        let mem_sum_mb: f64 = filtered.iter()
            .map(|g| MetricsAggregator::working_set_mb(g.working_set_bytes) as f64)
            .sum();
        let net_mbps = self.perf.as_ref().map(|p| p.net_rx_mbps + p.net_tx_mbps).unwrap_or(0.0);
        let totals = div().h(px(30.)).w_full().flex().items_center().px(px(14.))
            .text_size(px(11.5)).text_color(ink_dim())
            .child(Label::new(self.t_fmt3(
                "{0} CPU | {1} Memory | {2} network",
                &format!("{:.0}%", cpu_sum),
                &format!("{:.0} MB", mem_sum_mb),
                &format!("{:.1} Mb/s", net_mbps),
            )).text_size(px(11.5)).text_color(ink_dim())).text_color(ink_dim());

        // Fixed header above the scroll region (prototype's sticky header): uppercase, with
        // Name/CPU/Memory sortable — click toggles direction, arrow shows the active one.
        // Data-column headers follow col_order: body-drag reorders (hover-swap), the thin
        // right-edge handle resizes; release persists both to layout.json. NAME stays flex_1.
        let mut data_header = div().flex().items_center().gap_2();
        for ck in self.col_order.iter() {
            if self.col_hidden.contains(ck.as_str()) { continue; }
            let w = self.col_widths.get(ck).copied().unwrap_or(96.0);
            let label_cell: Div = match ck.as_str() {
                "CPU" => self.sort_cell("CPU", SortMetric::Cpu, Some(w), cx),
                "MEMORY" => self.sort_cell("MEMORY", SortMetric::Memory, Some(w), cx),
                _ => div().flex().items_center().justify_end()
                    .child(Label::new(self.col_label(ck)).text_size(px(10.5)).text_color(ink_dim())),
            };
            let k = ck.clone();
            let k_move = ck.clone();
            let k_handle = ck.clone();
            let cell = div().w(px(w)).h_full().relative()
                .on_mouse_down(MouseButton::Left, cx.listener(move |this: &mut Pkiller, ev: &MouseDownEvent, _, cx| {
                    this.col_drag = Some(ColDrag {
                        key: k.clone(), resize: false,
                        start_x: f32::from(ev.position.x), start_w: 0.0,
                        last_x: f32::from(ev.position.x), moved: 0.0,
                    });
                    cx.notify();
                }))
                .on_mouse_move(cx.listener(move |this: &mut Pkiller, ev: &MouseMoveEvent, _, cx| {
                    let Some(d) = this.col_drag.as_mut() else { return; };
                    if ev.pressed_button != Some(MouseButton::Left) {
                        this.col_drag = None; // released outside — self-heal
                        cx.notify();
                        return;
                    }
                    let x = f32::from(ev.position.x);
                    d.moved += (x - d.last_x).abs();
                    d.last_x = x;
                    if d.resize {
                        let nw = (d.start_w + (x - d.start_x)).clamp(56.0, 320.0);
                        this.col_widths.insert(d.key.clone(), nw);
                    } else if d.moved > 4.0 && d.key != *k_move {
                        // Hover-swap: the cell under the cursor trades places with the dragged one.
                        if let (Some(a), Some(b)) = (
                            this.col_order.iter().position(|x| x == &d.key),
                            this.col_order.iter().position(|x| x == k_move.as_str()),
                        ) {
                            if a != b { this.col_order.swap(a, b); }
                        }
                    }
                    cx.notify();
                }))
                .child(label_cell)
                .child(
                    div().absolute().top(px(0.)).bottom(px(0.)).right(px(0.)).w(px(6.))
                        .on_mouse_down(MouseButton::Left, cx.listener(move |this: &mut Pkiller, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.col_drag = Some(ColDrag {
                                key: k_handle.clone(), resize: true,
                                start_x: f32::from(ev.position.x),
                                start_w: this.col_widths.get(&k_handle).copied().unwrap_or(96.0),
                                last_x: f32::from(ev.position.x), moved: 0.0,
                            });
                            cx.notify();
                        })),
                );
            data_header = data_header.child(cell);
        }

        let header = div().h(px(34.)).w_full().flex().items_center().gap_2().px(px(14.))
            .text_size(px(10.5)).text_color(ink_faint())
            .on_mouse_up(MouseButton::Left, cx.listener(|this: &mut Pkiller, _, _, cx| {
                if let Some(d) = this.col_drag.take() {
                    if d.moved > 4.0 {
                        this.just_col_dragged = true; // eat the sort click that ends the drag
                        save_col_prefs(&this.col_order, &this.col_widths);
                    }
                    cx.notify();
                }
            }))
            .child(div().w(px(16.))) // checkbox column spacer
            .child(div().w(px(22.))) // chevron column spacer
            .child(div().w(px(20.))) // app-icon column spacer
            .child(self.sort_cell("NAME", SortMetric::Name, None, cx))
            .child(data_header)
            .child(div().w(px(40.)));

        let mut list = div().v_flex().w_full();
        // Exact rendered height accumulator for the manual scroll clamp (rows 38 px, expanded
        // children 30 px each × spring progress — matches what layout actually paints).
        let mut content_h = 0f32;

        if self.groups.is_empty() && query.is_empty() {
            list = list.child(
                div().p_4().text_size(px(12.5)).text_color(ink_dim())
                    .child(Label::new(self.t("Collecting processes…")).text_size(px(12.5)).text_color(ink_dim())),
            );
        } else if !query.is_empty()
            && self.groups.iter().all(|g| !matches_search(g, &query))
        {
            list = list.child(
                div().p_4().text_size(px(12.5)).text_color(ink_dim())
                    .child(Label::new(self.t_fmt("No apps match “{0}”.", &query, "")).text_size(px(12.5)).text_color(ink_dim())),
            );
        } else if view.is_some()
            && self.groups.iter().all(|g| !(matches_search(g, &query) && matches_view(g, view)))
        {
            list = list.child(
                div().p_4().text_size(px(12.5)).text_color(ink_dim())
                    .child(Label::new(self.t("No apps in this view.")).text_size(px(12.5)).text_color(ink_dim())),
            );
        }

        for g in self.groups.iter().filter(|g| matches_search(g, &query) && matches_view(g, view)) {
            let key = g.key.clone();
            let selected = self.selected.contains(&key);
            let expanded = self.expanded.contains(&key);
            let multi = g.processes.len() > 1;
            let mem_mb = MetricsAggregator::working_set_mb(g.working_set_bytes);
            let rate_mbs = self.io_rate.get(&key).copied().unwrap_or(0.0) / 1_048_576.0;
            let read_mbs = self.io_read_rate.get(&key).copied().unwrap_or(0.0) / 1_048_576.0;
            let write_mbs = self.io_write_rate.get(&key).copied().unwrap_or(0.0) / 1_048_576.0;
            let initial = g
                .display_name
                .chars()
                .next()
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_else(|| "?".to_string());

            // Checkbox (prototype .cb): 16×16 rounded-4; checked = accent fill + white ✓.
            // Wrapped in an h_full cell so the fixed-size painted box survives the
            // items_center cross-axis rule (probe-verified gpui-kit quirk).
            let cb_key = key.clone();
            let cb = div().w(px(16.)).h(px(16.)).rounded(px(4.))
                .border_1().border_color(if selected {
                    Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }
                } else {
                    Rgba { r: 0.925, g: 0.925, b: 0.945, a: 0.40 }
                })
                .bg(if selected { accent() } else { transparent() })
                .flex().items_center().justify_center()
                .text_size(px(10.)).text_color(white())
                .child(Label::new(if selected { "✓" } else { "" }).text_color(white()));
            let cb = click(cb, format!("cb_{}", cb_key), cx.listener(move |this: &mut Pkiller, _, _, cx| {
                cx.stop_propagation();
                this.toggle_select(cb_key.clone());
                cx.notify();
            }));

            // Chevron — multi-process groups only; glyph text paints without a wrapper.
            let chev_key = key.clone();
            let chev: Div = if multi {
                let c = div().w(px(22.)).h(px(22.)).rounded(px(5.))
                    .flex().items_center().justify_center()
                    .text_size(px(11.)).text_color(ink_dim())
                    .child(Label::new(if expanded { "▾" } else { "▸" }).text_size(px(11.)).text_color(ink_dim()));
                click(c, format!("chev_{}", chev_key), cx.listener(move |this: &mut Pkiller, _, window, cx| {
                    cx.stop_propagation();
                    this.toggle_expand(chev_key.clone(), window, cx);
                }))
            } else {
                div().w(px(22.)).h(px(22.))
            };

            // App icon — hue hashed from the name (prototype's appIcon), initial letter.
            let appicon = div().w(px(20.)).h(px(20.)).rounded(px(5.)).bg(app_icon_bg(&g.display_name))
                .flex().items_center().justify_center()
                .text_size(px(10.)).text_color(white())
                .child(Label::new(initial).text_color(white()));

            // Row-end power button — visible when selected (prototype: hover/selected state).
            let end_cell: Div = if selected {
                let end_key = key.clone();
                let e = div().w(px(28.)).h(px(28.)).rounded(px(6.))
                    .bg(danger_soft())
                    .flex().items_center().justify_center()
                    .text_color(danger())
                    .child(Icon::default().data(SVG_POWER).size(px(13.)));
                let e = click(e, format!("end_{}", end_key), cx.listener(move |this: &mut Pkiller, _, _, cx| {
                    cx.stop_propagation();
                    this.end_one(end_key.clone());
                    cx.notify();
                }));
                div().w(px(40.)).h_full().flex().items_center().justify_center().child(e)
            } else {
                div().w(px(40.))
            };

            let row_key = key.clone();
            let mut row = div().h(px(38.)).w_full().flex().items_center().gap_2().px(px(14.)).rounded(px(6.))
                .bg(if selected { selected_bg() } else { transparent() })
                .child(div().h_full().flex().items_center().child(cb))
                .child(chev)
                .child(div().h_full().flex().items_center().child(appicon))
                .child(div().flex_1().truncate().text_size(px(12.5)).text_color(ink()).child(Label::new(g.display_name.clone()).text_color(ink())));
            // Data cells follow the user's column order + widths (header drag persists both).
            for ck in self.col_order.iter() {
                if self.col_hidden.contains(ck.as_str()) { continue; }
                let w = self.col_widths.get(ck).copied().unwrap_or(96.0);
                let cell: Div = match ck.as_str() {
                    "CPU" => div().w(px(w)).h(px(26.)).flex().items_center().justify_end().rounded(px(6.))
                        .bg(heat_bg(g.cpu_percent)).text_size(px(12.))
                        .text_color(if g.cpu_percent > 25.0 { ink() } else { ink_dim() })
                        .child(Label::new(format!("{:.1}%", g.cpu_percent)).text_color(if g.cpu_percent > 25.0 { ink() } else { ink_dim() })),
                    "MEMORY" => div().w(px(w)).h(px(26.)).flex().items_center().justify_end().rounded(px(6.))
                        .bg(heat_bg(self.perf.as_ref().map(|p| if p.mem_total_mb > 0.0 { mem_mb / p.mem_total_mb * 100.0 } else { 0.0 }).unwrap_or(0.0)))
                        .text_size(px(12.))
                        .text_color(if mem_mb > 800.0 { ink() } else { ink_dim() })
                        .child(Label::new(format!("{:.0} MB", mem_mb)).text_color(if mem_mb > 800.0 { ink() } else { ink_dim() })),
                    "PROCS" => div().w(px(w)).flex().justify_end().text_size(px(12.)).text_color(ink_dim())
                        .child(Label::new(format!("{}", g.process_count())).text_color(ink_dim())),
                    "READ" => div().w(px(w)).flex().justify_end().text_size(px(12.)).text_color(ink_dim())
                        .child(Label::new(format!("{:.1} MB/s", read_mbs)).text_color(ink_dim())),
                    "WRITE" => div().w(px(w)).flex().justify_end().text_size(px(12.)).text_color(ink_dim())
                        .child(Label::new(format!("{:.1} MB/s", write_mbs)).text_color(ink_dim())),
                    "COMMIT" => div().w(px(w)).flex().justify_end().text_size(px(12.)).text_color(ink_dim())
                        .child(Label::new(format!("{:.0} MB", MetricsAggregator::working_set_mb(g.private_bytes))).text_color(ink_dim())),
                    _ => div().w(px(w)).flex().justify_end().text_size(px(12.)).text_color(ink_dim())
                        .child(Label::new(format!("{:.1} MB/s", rate_mbs)).text_color(ink_dim())),
                };
                row = row.child(cell);
            }
            let row = row.child(end_cell);
            // Left selects; right opens the context menu at the cursor (anchored
            // to the trigger). Aux clicks dispatch separately in gpui — see click_aux.
            let rc_key = key.clone();
            let rc_name = g.display_name.clone();
            let rc_path = g.processes.iter().find_map(|p| p.image_path.clone());
            let row = click_aux(row, format!("row_{}", row_key),
                cx.listener(move |this: &mut Pkiller, _, _, cx| {
                    this.toggle_select(row_key.clone());
                    cx.notify();
                }),
                cx.listener(move |this: &mut Pkiller, ev: &ClickEvent, _, cx| {
                    if !ev.is_right_click() { return; }
                    let pos = ev.mouse_position();
                    this.ctx_menu = Some(CtxMenu {
                        key: rc_key.clone(), name: rc_name.clone(), path: rc_path.clone(),
                        x: pos.map(|p| f32::from(p.x)).unwrap_or(400.0),
                        y: pos.map(|p| f32::from(p.y)).unwrap_or(200.0),
                    });
                    cx.notify();
                }));

            let mut block = div().v_flex().w_full().child(row);
            content_h += 38.;
            // Spring-driven expand/collapse: child rows are built whenever motion is in play;
            // the wrapper's height follows spring position (0..1 × n × 30 px) and clips. At
            // rest-closed nothing is built, so the common case costs zero extra layout.
            let prog = match self.expand_springs.get(&key) {
                Some(s) => s.position.clamp(0.0, 1.0),
                None => if expanded { 1.0 } else { 0.0 },
            };
            if prog > 0.001 || expanded {
                content_h += prog * g.processes.len() as f32 * 30.0;
                let kids = div().w_full().h(px(prog * g.processes.len() as f32 * 30.0))
                    .overflow_hidden().flex_shrink_0().v_flex();
                let mut kids = kids;
                for p in &g.processes {
                    kids = kids.child(
                        div().h(px(30.)).w_full().flex().items_center().gap_2().pl(px(64.)).pr(px(14.))
                            .text_size(px(11.5)).text_color(ink_dim())
                            .child(div().flex_1().truncate().child(Label::new(p.name.clone()).text_size(px(11.5)).text_color(ink_dim())))
                            .child(div().w(px(92.)).flex().justify_end().child(Label::new(format!("{:.1}%", p.cpu_percent)).text_size(px(11.5)).text_color(ink_dim())))
                            .child(div().w(px(104.)).flex().justify_end().child(Label::new(format!(
                                "{:.0} MB",
                                MetricsAggregator::working_set_mb(p.working_set_bytes)
                            )).text_size(px(11.5)).text_color(ink_dim())))
                            .child(div().w(px(104.))),
                    );
                }
                block = block.child(kids);
            }
            list = list.child(block);
        }

        div().v_flex().flex_1().child(totals).child(header).child(self.scroll_area("processes", content_h, list, cx))
    }

    /// Sortable header cell (prototype's th): click cycles direction; the active column shows
    /// ▲/▼ and brightens. `width: None` → flexible NAME column; Some(w) → right-aligned numeric.
    fn sort_cell(
        &self,
        label: &'static str,
        metric: SortMetric,
        width: Option<f32>,
        cx: &mut Context<Self>,
    ) -> Div {
        let active = self.sort.metric == metric;
        let arrow = if !active {
            ""
        } else if self.sort.direction == SortDirection::Descending {
            " ▼"
        } else {
            " ▲"
        };
        let cell = div().flex().items_center()
            .text_color(if active { ink_dim() } else { ink_faint() })
            .child(Label::new(format!("{}{}", label, arrow)).text_color(if active { ink_dim() } else { ink_faint() }));
        let cell = match width {
            Some(w) => cell.w(px(w)).justify_end(),
            None => cell.flex_1(),
        };
        click(cell, format!("sort_{}", label), cx.listener(move |this: &mut Pkiller, _, _, cx| {
            if this.just_col_dragged {
                this.just_col_dragged = false; // the drag's own mouseup — not a sort intent
                return;
            }
            let dir = if this.sort.metric == metric
                && this.sort.direction == SortDirection::Descending
            {
                SortDirection::Ascending
            } else {
                SortDirection::Descending
            };
            this.sort = SortOrder { metric, direction: dir };
            this.groups = ProcessListPresenter::sort(this.groups.clone(), this.sort);
            cx.notify();
        }))
    }

    fn details_content(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.search_query(cx);

        // Fixed header (prototype cols-det): PID | NAME | STATUS | CPU | MEMORY | DISK | Tree.
        let tree_chip = div().h(px(22.)).px(px(8.)).rounded(px(5.))
            .flex().items_center().justify_center()
            .bg(if self.details_tree { accent_soft() } else { Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.05 } })
            .child(Label::new(self.t("Tree")).text_size(px(10.5))
                .text_color(if self.details_tree { accent() } else { ink_dim() }));
        let tree_chip = click(tree_chip, "details_tree_toggle", cx.listener(|this: &mut Pkiller, _, _, cx| {
            this.details_tree = !this.details_tree;
            save_details_tree(this.details_tree);
            cx.notify();
        }));
        let header = div().h(px(34.)).w_full().flex().items_center().gap_2().px(px(14.))
            .text_size(px(10.5)).text_color(ink_faint())
            .child(div().w(px(76.)).child(Label::new(self.t("PID")).text_size(px(10.5)).text_color(ink_faint())))
            .child(div().flex_1().child(Label::new(self.t("NAME")).text_size(px(10.5)).text_color(ink_faint())))
            .child(div().w(px(100.)).child(Label::new(self.t("STATUS")).text_size(px(10.5)).text_color(ink_faint())))
            .child(div().w(px(92.)).flex().justify_end().child(Label::new(self.t("CPU")).text_size(px(10.5)).text_color(ink_faint())))
            .child(div().w(px(104.)).flex().justify_end().child(Label::new(self.t("MEMORY")).text_size(px(10.5)).text_color(ink_faint())))
            .child(div().w(px(104.)).flex().justify_end().child(Label::new(self.t("DISK")).text_size(px(10.5)).text_color(ink_faint())))
            .child(div().w(px(52.)).flex().justify_end().child(tree_chip));

        let mut list = div().v_flex().w_full();
        let mut content_h = 0f32;

        if !self.flat.is_empty() && !self.flat.iter().any(|p| details_matches(p, &query, &self.pid_group)) {
            list = list.child(
                div().p_4().text_size(px(12.5)).text_color(ink_dim())
                    .child(Label::new(self.t_fmt("No processes match “{0}”.", &query, "")).text_size(px(12.5)).text_color(ink_dim())),
            );
        }

        // Suggestion 5: hierarchy mode (DFS order + indent) when enabled and not searching;
        // search falls back to the flat filtered list (hierarchy context would be lost anyway).
        let ordered: Vec<(usize, usize)> = if self.details_tree && query.is_empty() {
            pk_core::tree_order(&self.flat)
        } else {
            self.flat.iter().enumerate()
                .filter(|(_, p)| details_matches(p, &query, &self.pid_group))
                .map(|(i, _)| (i, 0usize))
                .collect()
        };

        for (idx, depth) in ordered {
            let p = &self.flat[idx];
            content_h += 38.;
            let mem_mb = MetricsAggregator::working_set_mb(p.working_set_bytes);
            let rate_mbs = self.io_rate_pid.get(&p.pid).copied().unwrap_or(0.0) / 1_048_576.0;
            // App icon comes from the owning group (prototype shows the group icon per process).
            let group_name = self.pid_group.get(&p.pid).cloned().unwrap_or_default();
            let icon_source = if group_name.is_empty() { p.name.clone() } else { group_name };
            let initial = icon_source.chars().next()
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_else(|| "?".to_string());
            let appicon = div().w(px(20.)).h(px(20.)).rounded(px(5.)).bg(app_icon_bg(&icon_source))
                .flex().items_center().justify_center()
                .text_size(px(10.)).text_color(white())
                .child(Label::new(initial).text_color(white()));

            list = list.child(
                div().h(px(38.)).w_full().flex().items_center().gap_2().px(px(14.))
                    .child(div().w(px(76.)).text_size(px(12.)).text_color(ink_faint())
                        .child(Label::new(p.pid.to_string()).text_color(ink_faint())))
                    .child(div().w(px(depth as f32 * 14.0)))
                    .child(div().h_full().flex().items_center().child(appicon))
                    .child(div().flex_1().truncate().text_size(px(12.5)).text_color(ink()).child(Label::new(p.name.clone()).text_color(ink())))
                    .child(div().w(px(100.)).text_size(px(11.5))
                        .text_color(if p.is_accessible { ink_dim() } else { warning() })
                        .child(Label::new(self.t(if p.is_accessible { "Running" } else { "Elevated" })).text_color(if p.is_accessible { ink_dim() } else { warning() })))
                    .child(div().w(px(92.)).flex().justify_end().text_size(px(12.))
                        .text_color(if p.cpu_percent > 25.0 { ink() } else { ink_dim() })
                        .child(Label::new(format!("{:.1}%", p.cpu_percent)).text_color(if p.cpu_percent > 25.0 { ink() } else { ink_dim() })))
                    .child(div().w(px(104.)).flex().justify_end().text_size(px(12.))
                        .text_color(if mem_mb > 800.0 { ink() } else { ink_dim() })
                        .child(Label::new(format!("{:.0} MB", mem_mb)).text_color(if mem_mb > 800.0 { ink() } else { ink_dim() })))
                    .child(div().w(px(104.)).flex().justify_end().text_size(px(12.)).text_color(ink_dim())
                        .child(Label::new(format!("{:.1} MB/s", rate_mbs)).text_color(ink_dim()))),
            );
        }

        div().v_flex().flex_1().child(header).child(self.scroll_area("details", content_h, list, cx))
    }

    // ---------- Phase 3 tabs: Startup / Users / Services (read-only this increment) ----------

    fn startup_content(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.search_query(cx);

        let header = div().h(px(34.)).w_full().flex().items_center().gap_2().px(px(14.))
            .text_size(px(10.5)).text_color(ink_faint())
            .child(div().flex_1().child(Label::new(self.t("STARTUP APP")).text_size(px(10.5)).text_color(ink_faint())))
            .child(div().flex_1().child(Label::new(self.t("COMMAND")).text_size(px(10.5)).text_color(ink_faint())))
            .child(div().w(px(150.)).flex().justify_end().child(Label::new(self.t("LOCATION")).text_size(px(10.5)).text_color(ink_faint())))
            .child(div().w(px(64.)).flex().justify_end().child(Label::new(self.t("ENABLED")).text_size(px(10.5)).text_color(ink_faint())));

        let mut list = div().v_flex().w_full();
        let mut content_h = 0f32;
        match &self.startup {
            None => list = list.child(
                div().p_4().text_size(px(12.5)).text_color(ink_dim())
                    .child(Label::new(self.t("Collecting startup entries…")).text_size(px(12.5)).text_color(ink_dim())),
            ),
            Some(entries) => {
                let filtered: Vec<&StartupEntry> = entries.iter()
                    .filter(|e| query.is_empty()
                        || e.name.to_lowercase().contains(&query)
                        || e.command.to_lowercase().contains(&query))
                    .collect();
                if filtered.is_empty() {
                    list = list.child(
                        div().p_4().text_size(px(12.5)).text_color(ink_dim())
                            .child(Label::new(if query.is_empty() {
                                self.t("No startup entries found.")
                            } else {
                                self.t_fmt("No startup entries match “{0}”.", &query, "")
                            }).text_size(px(12.5)).text_color(ink_dim())).text_color(ink_dim()),
                    );
                }
                for e in filtered {
                    content_h += 38.;
                    // Prototype's .switch: 38×22 pill, 16px knob, accent when on. Toggling is
                    // instant + reversible (StartupApproved write) — no dialog, status-bar
                    // feedback like the prototype's toast. Folder entries can't be mapped to a
                    // reliable approval key → show a dash instead of a switch.
                    let toggle_el: Div = if e.location == "Startup folder" {
                        div().w(px(38.)).flex().justify_end().text_size(px(12.))
                            .text_color(ink_faint()).child(Label::new("—").text_size(px(12.)).text_color(ink_faint()))
                    } else {
                        let on = e.enabled;
                        let ename = e.name.clone();
                        let track = div().w(px(38.)).h(px(22.)).rounded(px(11.))
                            .bg(if on { accent() } else { Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.06 } })
                            .border_1().border_color(if on {
                                accent()
                            } else {
                                Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.14 }
                            })
                            .flex().items_center().px(px(3.));
                        let track = if on { track.justify_end() } else { track.justify_start() };
                        let track = track
                            .child(div().w(px(16.)).h(px(16.)).rounded(px(8.)).bg(white()));
                        click(track, format!("startup_toggle_{}", ename),
                            cx.listener(move |this: &mut Pkiller, _, window, cx| {
                                let target = !on;
                                match pk_win::startup::set_startup_enabled(&ename, target) {
                                    Ok(()) => {
                                        this.status_note = Some(if target {
                                            this.t_fmt("Enabled {0} at startup.", &ename, "")
                                        } else {
                                            this.t_fmt("Disabled {0} at startup.", &ename, "")
                                        });
                                        this.refresh_startup(window, cx);
                                    }
                                    Err(err) => {
                                        this.status_note = Some(this.t_fmt("Could not toggle {0}: {1}", &ename, &err.to_string()));
                                    }
                                }
                                cx.notify();
                            }))
                    };
                    list = list.child(
                        div().h(px(38.)).w_full().flex().items_center().gap_2().px(px(14.))
                            .child(div().flex_1().truncate().text_size(px(12.5)).text_color(ink())
                                .child(Label::new(e.name.clone()).text_color(ink())))
                            .child(div().flex_1().truncate().text_size(px(11.5)).text_color(ink_dim())
                                .child(Label::new(e.command.clone()).text_color(ink_dim())))
                            .child(div().w(px(150.)).flex().justify_end().text_size(px(11.5))
                                .text_color(ink_faint()).child(Label::new(self.t(&e.location)).text_color(ink_faint())))
                            .child(div().w(px(64.)).h_full().flex().items_center().justify_end()
                                .child(toggle_el)),
                    );
                }
            }
        }

        div().v_flex().flex_1().child(header).child(self.scroll_area("startup", content_h, list, cx))
    }

    fn users_content(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // Per-session totals from the live snapshot (CPU normalized to machine capacity, capped
        // at 100 like the prototype).
        let mut cpu_by: HashMap<u32, f64> = HashMap::new();
        let mut mem_by: HashMap<u32, i64> = HashMap::new();
        for p in &self.flat {
            let sid = p.session_id as u32;
            *cpu_by.entry(sid).or_default() += p.cpu_percent;
            *mem_by.entry(sid).or_default() += p.working_set_bytes;
        }

        let header = div().h(px(34.)).w_full().flex().items_center().gap_2().px(px(14.))
            .text_size(px(10.5)).text_color(ink_faint())
            .child(div().flex_1().child(Label::new(self.t("USER")).text_size(px(10.5)).text_color(ink_faint())))
            .child(div().w(px(90.)).child(Label::new(self.t("SESSION")).text_size(px(10.5)).text_color(ink_faint())))
            .child(div().w(px(110.)).child(Label::new(self.t("STATUS")).text_size(px(10.5)).text_color(ink_faint())))
            .child(div().w(px(92.)).flex().justify_end().child(Label::new(self.t("CPU")).text_size(px(10.5)).text_color(ink_faint())))
            .child(div().w(px(104.)).flex().justify_end().child(Label::new(self.t("MEMORY")).text_size(px(10.5)).text_color(ink_faint())));

        let mut list = div().v_flex().w_full();
        let mut content_h = 0f32;
        match &self.sessions {
            None => list = list.child(
                div().p_4().text_size(px(12.5)).text_color(ink_dim())
                    .child(Label::new(self.t("Collecting sessions…")).text_size(px(12.5)).text_color(ink_dim())),
            ),
            Some(sessions) => {
                // Highest-CPU session first (prototype default), stable for ties.
                let mut ordered: Vec<&UserSession> = sessions.iter().collect();
                ordered.sort_by(|a, b| {
                    cpu_by.get(&(b.session_id)).partial_cmp(&cpu_by.get(&(a.session_id))).unwrap_or(std::cmp::Ordering::Equal)
                });
                for s in ordered {
                    content_h += 38.;
                    let active = s.state == "Active";
                    let user = if s.user_name.is_empty() { self.t("(no user)") } else { s.user_name.clone() };
                    let cpu = cpu_by.get(&s.session_id).copied().unwrap_or(0.0).min(100.0);
                    let mem_mb = MetricsAggregator::working_set_mb(*mem_by.get(&s.session_id).unwrap_or(&0));
                    // Status dot is a painted fixed-size chip → h_full wrapper (cross-axis rule).
                    let dot = div().w(px(8.)).h(px(8.)).rounded(px(4.))
                        .bg(if active { rgb(0x30d158) } else { Rgba { r: 0.55, g: 0.55, b: 0.60, a: 1.0 } });
                    let status_cell = div().w(px(110.)).flex().items_center().gap_2()
                        .child(div().h_full().flex().items_center().child(dot))
                        .child(Label::new(self.t(&s.state)));

                    list = list.child(
                        div().h(px(38.)).w_full().flex().items_center().gap_2().px(px(14.))
                            .child(div().flex_1().truncate().text_size(px(12.5)).text_color(ink())
                                .child(Label::new(user).text_color(ink())))
                            .child(div().w(px(90.)).text_size(px(12.)).text_color(ink_dim())
                                .child(Label::new(format!("#{}", s.session_id)).text_color(ink_dim())))
                            .child(status_cell)
                            .child(div().w(px(92.)).flex().justify_end().text_size(px(12.))
                                .text_color(if active { ink_dim() } else { ink_faint() })
                                .child(Label::new(if active { format!("{:.1}%", cpu) } else { "—".to_string() }).text_color(if active { ink_dim() } else { ink_faint() })))
                            .child(div().w(px(104.)).flex().justify_end().text_size(px(12.))
                                .text_color(if active { ink_dim() } else { ink_faint() })
                                .child(Label::new(if active { format!("{:.0} MB", mem_mb) } else { "—".to_string() }).text_color(if active { ink_dim() } else { ink_faint() }))),
                    );
                }
            }
        }

        div().v_flex().flex_1().child(header).child(self.scroll_area("users", content_h, list, cx))
    }

    fn services_content(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.search_query(cx);

        // Prototype cols-svc parity: Name | Description | Status | PID | Start type | Actions.
        let header = div().h(px(34.)).w_full().flex().items_center().gap_2().px(px(14.))
            .text_size(px(10.5)).text_color(ink_faint())
            .child(div().w(px(200.)).child(Label::new(self.t("NAME")).text_size(px(10.5)).text_color(ink_faint())))
            .child(div().flex_1().child(Label::new(self.t("DESCRIPTION")).text_size(px(10.5)).text_color(ink_faint())))
            .child(div().w(px(110.)).child(Label::new(self.t("STATUS")).text_size(px(10.5)).text_color(ink_faint())))
            .child(div().w(px(76.)).flex().justify_end().child(Label::new(self.t("PID")).text_size(px(10.5)).text_color(ink_faint())))
            .child(div().w(px(110.)).child(Label::new(self.t("START TYPE")).text_size(px(10.5)).text_color(ink_faint())))
            .child(div().w(px(84.)).flex().justify_end().child(Label::new("").text_size(px(10.5)).text_color(ink_faint())));

        let mut list = div().v_flex().w_full();
        let mut content_h = 0f32;
        match &self.services {
            None => list = list.child(
                div().p_4().text_size(px(12.5)).text_color(ink_dim())
                    .child(Label::new(self.t("Collecting services…")).text_size(px(12.5)).text_color(ink_dim())),
            ),
            Some(svcs) => {
                let filtered: Vec<&ServiceInfo> = svcs.iter()
                    .filter(|s| query.is_empty()
                        || s.name.to_lowercase().contains(&query)
                        || s.display_name.to_lowercase().contains(&query))
                    .collect();
                if filtered.is_empty() {
                    list = list.child(
                        div().p_4().text_size(px(12.5)).text_color(ink_dim())
                            .child(Label::new(if query.is_empty() {
                                self.t("No services found.")
                            } else {
                                self.t_fmt("No services match “{0}”.", &query, "")
                            }).text_size(px(12.5)).text_color(ink_dim())).text_color(ink_dim()),
                    );
                }
                for s in filtered {
                    content_h += 38.;
                    let dot = div().w(px(8.)).h(px(8.)).rounded(px(4.))
                        .bg(if s.running { rgb(0x30d158) } else { Rgba { r: 0.55, g: 0.55, b: 0.60, a: 1.0 } });
                    let status_cell = div().w(px(110.)).flex().items_center().gap_2()
                        .child(div().h_full().flex().items_center().child(dot))
                        .child(Label::new(self.t(if s.running { "Running" } else { "Stopped" })).text_color(ink_dim()));

                    // Actions (prototype): running → danger Stop behind the confirm dialog;
                    // stopped → Start, instant + additive. Unelevated failures surface honestly
                    // in the status bar — PKiller never auto-elevates.
                    let sname = s.name.clone();
                    let action: Div = if s.running {
                        let btn = div().h(px(26.)).px(px(10.)).rounded(px(7.))
                            .bg(danger_soft())
                            .flex().items_center()
                            .text_size(px(11.5)).text_color(danger())
                            .child(Label::new(self.t("Stop")).text_size(px(11.5)).text_color(danger()));
                        click(btn, format!("svc_stop_{}", sname),
                            cx.listener(move |this: &mut Pkiller, _, _, cx| {
                                this.pending_op = Some(PendingOp::ServiceStop { name: sname.clone() });
                                cx.notify();
                            }))
                    } else {
                        let btn = div().h(px(26.)).px(px(10.)).rounded(px(7.))
                            .bg(Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.06 })
                            .border_1().border_color(Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.12 })
                            .flex().items_center()
                            .text_size(px(11.5)).text_color(ink())
                            .child(Label::new(self.t("Start")).text_color(ink()));
                        click(btn, format!("svc_start_{}", sname),
                            cx.listener(move |this: &mut Pkiller, _, window, cx| {
                                match pk_win::services::start_service(&sname) {
                                    Ok(()) => this.status_note = Some(this.t_fmt("Started {0}.", &sname, "")),
                                    Err(e) => this.status_note = Some(this.t_fmt("Could not start {0}: {1}", &sname, &e.to_string())),
                                }
                                this.refresh_services(window, cx);
                                cx.notify();
                            }))
                    };

                    list = list.child(
                        div().h(px(38.)).w_full().flex().items_center().gap_2().px(px(14.))
                            .child(div().w(px(200.)).text_size(px(12.5)).text_color(ink())
                                .child(Label::new(s.name.clone()).text_color(ink())))
                            .child(div().flex_1().truncate().text_size(px(12.)).text_color(ink_dim())
                                .child(Label::new(s.display_name.clone()).text_color(ink_dim())))
                            .child(status_cell)
                            .child(div().w(px(76.)).flex().justify_end().text_size(px(12.))
                                .text_color(ink_faint())
                                .child(Label::new(if s.pid > 0 { s.pid.to_string() } else { "—".to_string() }).text_color(ink_faint())))
                            .child(div().w(px(110.)).text_size(px(12.)).text_color(ink_dim())
                                .child(Label::new(self.t(&s.start_type)).text_color(ink_dim())))
                            .child(div().w(px(84.)).h_full().flex().items_center().justify_end()
                                .child(action)),
                    );
                }
            }
        }

        div().v_flex().flex_1().child(header).child(self.scroll_area("services", content_h, list, cx))
    }

    /// Current search box value, lowercased+trimmed ("" = no filter).
    fn search_query(&self, cx: &Context<Self>) -> String {
        self.search_input
            .as_ref()
            .map(|e| e.read(cx).value().to_lowercase())
            .unwrap_or_default()
            .trim()
            .to_string()
    }

    // ---------- confirmation dialog (acrylic card over scrim — UI plan §4) ----------

    fn stop_dialog(&self, ps: &PendingStop, cx: &mut Context<Self>) -> impl IntoElement {
        let force = ps.action == StopAction::ForceStop;

        // scrim click cancels
        let scrim = div().absolute().w_full().h_full()
            .bg(scrim_bg())
            .flex().items_center().justify_center();
        let scrim = click(scrim, "dlg_scrim", cx.listener(|this: &mut Pkiller, _, _, cx| {
            this.pending_stop = None;
            cx.notify();
        }));

        // card clicks are swallowed so they never reach the scrim-cancel handler
        let cancel_btn = div().h_8().px_3().rounded(px(8.)).bg(hover_bg())
            .flex().items_center()
            .text_size(px(12.5)).text_color(ink())
            .child(Label::new(self.t("Cancel")).text_color(ink()));
        let cancel_btn = click(cancel_btn, "dlg_cancel", cx.listener(|this: &mut Pkiller, _, _, cx| {
            this.pending_stop = None;
            cx.notify();
        }));

        let ok_btn = div().h_8().px_3().rounded(px(8.))
            .bg(if force { danger() } else { accent() })
            .flex().items_center()
            .text_size(px(12.5)).text_color(white())
            .child(Label::new(self.t(if force { "Force stop" } else { "Close all" })).text_color(white()));
        let ok_btn = click(ok_btn, "dlg_ok", cx.listener(|this: &mut Pkiller, _, _, cx| {
            this.execute_pending();
            cx.notify();
        }));

        let card = div().v_flex().w(px(430.)).p_5().rounded(px(12.)).bg(card_bg()).gap_3()
            .child(
                div().text_size(px(15.)).text_color(ink())
                    .child(Label::new(ps.title.clone()).text_size(px(15.)).text_color(ink_dim())),
            )
            .child(
                div().text_size(px(12.5)).text_color(ink_dim())
                    .child(Label::new(ps.body.clone()).text_size(px(15.)).text_color(ink_dim())),
            )
            .child(
                div().h_flex().justify_end().gap_2()
                    .child(cancel_btn)
                    .child(ok_btn),
            );
        let card = click(card, "dlg_card", cx.listener(|_this: &mut Pkiller, _, _, cx| {
            cx.stop_propagation();
        }));

        scrim.child(card)
    }

    /// Service-stop confirmation — same acrylic card pattern as the process dialog, prototype
    /// copy verbatim: title `Stop service "X"?`, dependent-service warning, danger OK.
    fn op_dialog(&self, name: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let title = self.t_fmt("Stop service “{0}”?", name, "");
        let body_text =
            self.t("Dependent services may not start correctly until it is restarted.");

        // scrim click cancels
        let scrim = div().absolute().w_full().h_full()
            .bg(scrim_bg())
            .flex().items_center().justify_center();
        let scrim = click(scrim, "dlg_scrim_op", cx.listener(|this: &mut Pkiller, _, _, cx| {
            this.pending_op = None;
            cx.notify();
        }));

        let cancel_btn = div().h_8().px_3().rounded(px(8.)).bg(hover_bg())
            .flex().items_center()
            .text_size(px(12.5)).text_color(ink())
            .child(Label::new(self.t("Cancel")).text_color(ink()));
        let cancel_btn = click(cancel_btn, "dlg_cancel_op", cx.listener(|this: &mut Pkiller, _, _, cx| {
            this.pending_op = None;
            cx.notify();
        }));

        let ok_btn = div().h_8().px_3().rounded(px(8.)).bg(danger())
            .flex().items_center()
            .text_size(px(12.5)).text_color(white())
            .child(Label::new(self.t("Stop")).text_color(white()));
        let ok_btn = click(ok_btn, "dlg_ok_op", cx.listener(|this: &mut Pkiller, _, window, cx| {
            this.execute_pending_op(window, cx);
        }));

        let card = div().v_flex().w(px(430.)).p_5().rounded(px(12.)).bg(card_bg()).gap_3()
            .child(
                div().text_size(px(15.)).text_color(ink())
                    .child(Label::new(title).text_size(px(15.)).text_color(ink_dim())),
            )
            .child(
                div().text_size(px(12.5)).text_color(ink_dim())
                    .child(Label::new(body_text).text_size(px(15.)).text_color(ink_dim())),
            )
            .child(
                div().h_flex().justify_end().gap_2()
                    .child(cancel_btn)
                    .child(ok_btn),
            );
        let card = click(card, "dlg_card_op", cx.listener(|_this: &mut Pkiller, _, _, cx| {
            cx.stop_propagation();
        }));

        scrim.child(card)
    }

    // ---------- command palette (Phase 3: keyboard-first control) ----------

    fn filtered_palette_cmds(&self, cx: &Context<Self>) -> Vec<PaletteCmd> {
        let q = self
            .palette_input
            .as_ref()
            .map(|e| e.read(cx).value().to_lowercase())
            .unwrap_or_default();
        let q = q.trim().to_string();
        PaletteCmd::ALL
            .iter()
            .copied()
            .filter(|c| q.is_empty() || c.label(self.paused, &self.l10n).to_lowercase().contains(&q))
            .collect()
    }

    fn exec_palette_cmd(&mut self, cmd: PaletteCmd, window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            PaletteCmd::EndSelected => {
                if !self.selected.is_empty() {
                    self.end_selected();
                }
            }
            PaletteCmd::TogglePause => self.paused = !self.paused,
            PaletteCmd::SortByMemory => self.sort = SortOrder::DEFAULT,
            PaletteCmd::SessionLog => {
                self.session_log_open = true;
            }
            PaletteCmd::View(i) => {
                self.active_view = Some(i);
                self.status_note = Some(self.t_fmt("View: {0} applied.", &self.t(VIEW_PRESETS[i].name), ""));
            }
            PaletteCmd::ClearView => {
                self.active_view = None;
                self.status_note = Some(self.t("Saved view cleared."));
            }
            PaletteCmd::RunSelfTest => {
                self.self_test_open = true;
                self.run_self_test(window, cx);
            }
            PaletteCmd::LanguagePicker => {
                self.lang_picker_open = true;
            }
        }
        cx.notify();
    }

    /// Phase-4 self-test: 10 back-to-back bursts of the exact tick pipeline (enumeration, then
    /// CPU-sample + grouping), off-thread per the never-wait discipline; results land in the card.
    fn run_self_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.self_test_running {
            return;
        }
        self.self_test_running = true;
        self.self_test = None;
        let ws_before = pk_win::prefs::process_ws_bytes(std::process::id() as i32)
            .map(|b| b as f64 / 1_048_576.0)
            .unwrap_or(0.0);
        cx.spawn_in(window, async move |this, window| {
            let mut source = SnapshotSource::new();
            let mut sampler = CpuSampler::new(source.logical_processor_count() as i32);
            let presenter = ProcessListPresenter::default();
            let mut snapshot: Vec<ProcessInfo> = Vec::new();
            let mut enum_ms: Vec<f64> = Vec::new();
            let mut tick_ms: Vec<f64> = Vec::new();
            let mut groups_n = 0usize;
            for _ in 0..10 {
                let t0 = Instant::now();
                source.read_for_display_into(&mut snapshot);
                enum_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
                let t1 = Instant::now();
                sampler.sample_in_place(&mut snapshot, 0.25);
                let groups =
                    presenter.present(&snapshot, source.current_session_id(), None, SortOrder::DEFAULT);
                groups_n = groups.len();
                tick_ms.push(t1.elapsed().as_secs_f64() * 1000.0);
            }
            let ws_after = pk_win::prefs::process_ws_bytes(std::process::id() as i32)
                .map(|b| b as f64 / 1_048_576.0)
                .unwrap_or(0.0);
            _ = this.update_in(window, move |view: &mut Pkiller, _, cx| {
                view.self_test = Some(SelfTestResult {
                    enum_ms,
                    tick_ms,
                    procs: snapshot.len(),
                    groups: groups_n,
                    ws_before_mb: ws_before,
                    ws_after_mb: ws_after,
                });
                view.self_test_running = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn run_first_palette_cmd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let has_sel = !self.selected.is_empty();
        if let Some(cmd) = self.filtered_palette_cmds(cx).first().copied() {
            if cmd.enabled(has_sel, self.active_view.is_some()) {
                self.palette_open = false;
                self.exec_palette_cmd(cmd, window, cx);
            }
        }
    }

    fn palette_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let cmds = self.filtered_palette_cmds(cx);
        let has_sel = !self.selected.is_empty();

        // Card: dialog-family acrylic surface, top-centered over a click-to-dismiss scrim.
        let mut card = div().v_flex().w(px(480.)).rounded(px(12.)).bg(card_bg()).py(px(6.));
        if let Some(st) = &self.palette_input {
            card = card.child(div().px_3().pt(px(8.)).pb(px(4.)).child(Input::new(st).w_full()));
        }
        for (i, cmd) in cmds.into_iter().enumerate() {
            let enabled = cmd.enabled(has_sel, self.active_view.is_some());
            let row = div().h(px(34.)).mx_2().px_3().rounded(px(6.))
                .flex().items_center()
                .text_size(px(12.5))
                .text_color(if enabled { ink() } else { ink_faint() })
                .child(Label::new(cmd.label(self.paused, &self.l10n)).text_size(px(12.5)).text_color(if enabled { ink() } else { ink_faint() }));
            if enabled {
                card = card.child(click(row, format!("pal_cmd_{i}"),
                    cx.listener(move |this: &mut Pkiller, _, window, cx| {
                        this.palette_open = false;
                        this.exec_palette_cmd(cmd, window, cx);
                    })));
            } else {
                card = card.child(row);
            }
        }
        // Card swallows clicks so the scrim doesn't dismiss on in-card interaction.
        let card = click(card, "pal_card", cx.listener(|_this: &mut Pkiller, _, _, cx| {
            cx.stop_propagation();
        }));

        let scrim = div().absolute().w_full().h_full()
            .bg(scrim_bg())
            .flex().justify_center().items_start();
        let scrim = click(scrim, "pal_scrim", cx.listener(|this: &mut Pkiller, _, _, cx| {
            this.palette_open = false;
            cx.notify();
        }));

        scrim.child(div().pt(px(64.)).child(card))
    }

    /// Session activity log card — what was closed this run (logged, never undone). Newest first,
    /// capped at 12 rows with a count note; Esc or scrim dismisses like the palette.
    fn log_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let total = self.session_log.len();
        let shown: Vec<LogEntry> = self.session_log.iter().rev().take(12).cloned().collect();

        let mut card = div().v_flex().w(px(520.)).rounded(px(12.)).bg(card_bg()).py(px(6.))
            .child(
                div().px_3().pt(px(8.)).pb(px(4.)).v_flex().gap_1()
                    .child(Label::new(self.t("Session log")).text_size(px(13.5)).text_color(ink()))
                    .child(Label::new(self.t("What was closed this run — logged, not undone.")).text_size(px(11.5)).text_color(ink_dim())),
            );
        if shown.is_empty() {
            card = card.child(
                div().px_3().py(px(10.))
                    .child(Label::new(self.t("Nothing closed yet this session.")).text_size(px(12.5)).text_color(ink_faint())),
            );
        } else {
            for e in shown.iter() {
                card = card.child(
                    div().h(px(28.)).mx_2().px_3().rounded(px(6.)).flex().items_center().gap_3()
                        .child(div().w(px(58.)).child(Label::new(e.time.clone()).text_size(px(11.)).text_color(ink_faint())))
                        .child(div().flex_1().truncate().child(Label::new(e.name.clone()).text_size(px(12.))))
                        .child(div().w(px(200.)).truncate().child(Label::new(e.detail.clone()).text_size(px(11.5)).text_color(ink_dim())),),
                );
            }
            if total > shown.len() {
                card = card.child(
                    div().px_3().py(px(4.))
                        .child(Label::new(self.t_fmt("Showing latest {0} of {1}.", &shown.len().to_string(), &total.to_string())).text_size(px(11.)).text_color(ink_faint())),
                );
            }
        }
        // Card swallows clicks; scrim dismisses (same pattern as the palette).
        let card = click(card, "log_card", cx.listener(|_this: &mut Pkiller, _, _, cx| {
            cx.stop_propagation();
        }));
        let scrim = div().absolute().w_full().h_full()
            .bg(scrim_bg())
            .flex().justify_center().items_start();
        let scrim = click(scrim, "log_scrim", cx.listener(|this: &mut Pkiller, _, _, cx| {
            this.session_log_open = false;
            cx.notify();
        }));
        scrim.child(div().pt(px(64.)).child(card))
    }

    /// Language picker card — ten native names; click sets + persists, scrim/Esc dismisses.
    fn lang_picker_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut card = div().v_flex().w(px(360.)).rounded(px(12.)).bg(card_bg()).py(px(6.))
            .child(
                div().px_3().pt(px(8.)).pb(px(4.))
                    .child(Label::new(self.t("Language")).text_size(px(13.5)).text_color(ink())),
            );
        for (code, name) in LANG_NAMES {
            let active = code == self.l10n.lang;
            let c = code.to_string();
            let row = div().h(px(32.)).mx_2().px_3().rounded(px(6.))
                .flex().items_center().justify_between()
                .text_size(px(12.5))
                .text_color(if active { accent() } else { ink() })
                .child(Label::new(name.to_string()).text_color(if active { accent() } else { ink() }))
                .child(Label::new(if active { "✓" } else { "" }).text_size(px(12.)).text_color(accent()));
            let row = click(row, format!("langrow_{}", code), cx.listener(move |this: &mut Pkiller, _, _, cx| {
                this.l10n.lang = c.clone();
                persist_lang(&c);
                this.lang_picker_open = false;
                cx.notify();
            }));
            card = card.child(row);
        }
        // Card swallows clicks so the scrim doesn't dismiss on in-card interaction.
        let card = click(card, "lang_card", cx.listener(|_this: &mut Pkiller, _, _, cx| {
            cx.stop_propagation();
        }));
        let scrim = div().absolute().w_full().h_full()
            .bg(scrim_bg())
            .flex().justify_center().items_start();
        let scrim = click(scrim, "lang_scrim", cx.listener(|this: &mut Pkiller, _, _, cx| {
            this.lang_picker_open = false;
            cx.notify();
        }));
        scrim.child(div().pt(px(64.)).child(card))
    }

    /// Space-preview card (DirectLook-style): command line, owner, parent, start time and
    /// CPU/MEM sparkline history for the selected group. Values read live; extras arrive off-thread.
    fn preview_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let scrim = div().absolute().w_full().h_full()
            .bg(scrim_bg())
            .flex().justify_center().items_start();
        let scrim = click(scrim, "prev_scrim", cx.listener(|this: &mut Pkiller, _, _, cx| {
            this.preview_open = false;
            cx.notify();
        }));

        let Some(g) = self.preview_key.as_ref().and_then(|k| self.groups.iter().find(|g| g.key == *k)).cloned() else {
            // Selection vanished (app ended mid-preview) — honest empty card; Esc/scrim closes.
            let card = div().w(px(420.)).rounded(px(12.)).bg(card_bg()).p_4()
                .child(Label::new(self.t("Selected app is no longer running.")).text_size(px(12.5)).text_color(ink_dim()));
            let card = click(card, "prev_card", cx.listener(|_this: &mut Pkiller, _, _, cx| {
                cx.stop_propagation();
            }));
            return scrim.child(div().pt(px(64.)).child(card));
        };

        let extra = self.preview_extra.as_ref();
        let parent_name = g.roots.first().and_then(|r| {
            let pp = r.parent_pid;
            self.flat.iter().find(|p| p.pid == pp).map(|p| p.name.clone())
        });
        let started = g
            .roots
            .first()
            .map(|r| pk_win::preview::filetime_to_local_string(r.start_time_ticks))
            .unwrap_or_else(|| "—".to_string());
        let hist = self.hist.get(&g.key);
        let cpu_vec: Vec<f64> = hist.map(|h| h.0.iter().copied().collect()).unwrap_or_default();
        let mem_vec: Vec<f64> = hist.map(|h| h.1.iter().copied().collect()).unwrap_or_default();

        let row = |label: String, value: String| {
            div().flex().items_start().gap_3().py(px(2.))
                .child(div().w(px(96.)).child(Label::new(label).text_size(px(11.5)).text_color(ink_faint())))
                .child(div().flex_1().truncate().child(Label::new(value).text_size(px(12.))))
        };

        let card = div().v_flex().w(px(560.)).rounded(px(12.)).bg(card_bg()).p(px(14.)).gap_2()
            .child(
                div().flex().items_center().justify_between()
                    .child(Label::new(g.display_name.clone()).text_size(px(14.)))
                    .child(Label::new(format!("{} processes", g.processes.len())).text_size(px(11.5)).text_color(ink_faint())),
            )
            .child(row(self.t("Command line"), extra.and_then(|e| e.cmd_line.clone()).unwrap_or_else(|| "—".into())))
            .child(row(self.t("Owner"), extra.and_then(|e| e.owner.clone()).unwrap_or_else(|| "—".into())))
            .child(row(self.t("Parent"), parent_name.unwrap_or_else(|| "—".into())))
            .child(row(self.t("Started"), started))
            .child(row(
                "CPU / Memory".into(),
                format!(
                    "{:.1}%  ·  {:.0} MB",
                    g.cpu_percent,
                    MetricsAggregator::working_set_mb(g.working_set_bytes)
                ),
            ))
            .child(div().v_flex().gap_1().pt(px(4.))
                .child(Label::new(self.t("CPU — last minute")).text_size(px(10.5)).text_color(ink_faint()))
                .child(spark_bars(&cpu_vec, danger())))
            .child(div().v_flex().gap_1()
                .child(Label::new(self.t("Memory — last minute")).text_size(px(10.5)).text_color(ink_faint()))
                .child(spark_bars(&mem_vec, accent())))
            .child(Label::new(self.t("Space toggles · Esc closes")).text_size(px(10.5)).text_color(ink_faint()));

        let card = click(card, "prev_card", cx.listener(|_this: &mut Pkiller, _, _, cx| {
            cx.stop_propagation();
        }));
        scrim.child(div().pt(px(64.)).child(card))
    }

    /// Phase-4 self-test card: enumeration vs tick-pipeline stats (median/p95/max), counts,
    /// working-set delta, and the live UI-pass time. Esc/scrim dismisses like the other cards.
    fn selftest_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let scrim = div().absolute().w_full().h_full()
            .bg(scrim_bg())
            .flex().justify_center().items_start();
        let scrim = click(scrim, "st_scrim", cx.listener(|this: &mut Pkiller, _, _, cx| {
            this.self_test_open = false;
            cx.notify();
        }));

        let row = |label: String, value: String| {
            div().flex().items_start().gap_3().py(px(2.))
                .child(div().w(px(150.)).child(Label::new(label).text_size(px(11.5)).text_color(ink_faint())))
                .child(div().flex_1().truncate().child(Label::new(value).text_size(px(12.))))
        };

        let mut card = div().v_flex().w(px(520.)).rounded(px(12.)).bg(card_bg()).p(px(14.)).gap_2()
            .child(
                div().flex().items_center().justify_between()
                    .child(Label::new(self.t("Self-test")).text_size(px(14.)))
                    .child(Label::new(self.t("10 bursts · exact tick pipeline")).text_size(px(11.5)).text_color(ink_faint())),
            );

        if self.self_test_running {
            card = card.child(row(self.t("Status"), "Measuring…".into()));
        } else if let Some(r) = &self.self_test {
            let (em, ep95, emax) = stats(&r.enum_ms);
            let (tm, tp95, tmax) = stats(&r.tick_ms);
            card = card
                .child(row(self.t("Enumeration"), format!("median {em:.1} ms · p95 {ep95:.1} ms · max {emax:.1} ms")))
                .child(row(self.t("Tick pipeline"), format!("median {tm:.1} ms · p95 {tp95:.1} ms · max {tmax:.1} ms")))
                .child(row(self.t("UI pass (last)"), format!("{:.0} µs", self.last_render_us)))
                .child(row(self.t("Snapshot"), format!("{} processes → {} app groups", r.procs, r.groups)))
                .child(row(self.t("Working set"), format!("{:.0} MB → {:.0} MB", r.ws_before_mb, r.ws_after_mb)));
        } else {
            card = card.child(row(self.t("Status"), "No results yet.".into()));
        }

        let card = click(card, "st_card", cx.listener(|_this: &mut Pkiller, _, _, cx| {
            cx.stop_propagation();
        }));
        scrim.child(div().pt(px(64.)).child(card))
    }
}

/// Stable command identifiers for the palette — filtering never renumbers what a click runs.
#[derive(Clone, Copy, Debug, PartialEq)]
enum PaletteCmd {
    EndSelected,
    TogglePause,
    SortByMemory,
    SessionLog,
    /// Apply built-in saved view (index into VIEW_PRESETS).
    View(usize),
    ClearView,
    RunSelfTest,
    LanguagePicker,
}

impl PaletteCmd {
    const ALL: [PaletteCmd; 10] = [
        PaletteCmd::EndSelected,
        PaletteCmd::TogglePause,
        PaletteCmd::SortByMemory,
        PaletteCmd::SessionLog,
        PaletteCmd::View(0),
        PaletteCmd::View(1),
        PaletteCmd::View(2),
        PaletteCmd::ClearView,
        PaletteCmd::RunSelfTest,
        PaletteCmd::LanguagePicker,
    ];

    fn label(self, paused: bool, l10n: &L10n) -> String {
        match self {
            PaletteCmd::EndSelected => l10n.t("End selected app(s)"),
            PaletteCmd::TogglePause => {
                if paused { l10n.t("Resume updates") } else { l10n.t("Pause updates") }
            }
            PaletteCmd::SortByMemory => l10n.t("Sort by memory"),
            PaletteCmd::SessionLog => l10n.t("Session log — what was closed this run"),
            PaletteCmd::View(i) => {
                l10n.t_fmt("View: {0}", &l10n.t(VIEW_PRESETS[i].name), "")
            }
            PaletteCmd::ClearView => l10n.t("Clear saved view"),
            PaletteCmd::RunSelfTest => l10n.t("Run self-test — measure tick, enumeration, UI pass"),
            PaletteCmd::LanguagePicker => l10n.t("Language"),
        }
    }

    fn enabled(self, has_selection: bool, view_active: bool) -> bool {
        match self {
            PaletteCmd::EndSelected => has_selection,
            PaletteCmd::ClearView => view_active,
            _ => true,
        }
    }
}

/// One entry per completed app-stop action — the session activity log ("can't un-kill;
/// log instead", PKiller-PLAN Phase 3). In-memory only; lives for the process run.
#[derive(Clone, Debug)]
struct LogEntry {
    time: String,
    name: String,
    detail: String,
}

/// Off-thread-fetched extras for the preview card (command line + owning account).
#[derive(Clone, Debug)]
struct PreviewExtra {
    cmd_line: Option<String>,
    owner: Option<String>,
}

/// Self-test measurements (Phase 4): enumeration vs tick-pipeline timing over N bursts,
/// process/group counts, and working-set before/after. UI-pass time comes from render().
#[derive(Clone, Debug)]
struct SelfTestResult {
    enum_ms: Vec<f64>,
    tick_ms: Vec<f64>,
    procs: usize,
    groups: usize,
    ws_before_mb: f64,
    ws_after_mb: f64,
}

/// (median, p95, max) of a sample vector — self-test summary stats.
fn stats(v: &[f64]) -> (f64, f64, f64) {
    if v.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let median = s[s.len() / 2];
    let p95 = s[((s.len() - 1) as f64 * 0.95).round() as usize];
    let max = s[s.len() - 1];
    (median, p95, max)
}

/// Built-in saved views (filter presets, PLAN line 96) — never destructive actions.
struct ViewPreset {
    name: &'static str,
    terms: &'static [&'static str],
}

const VIEW_PRESETS: [ViewPreset; 3] = [
    ViewPreset {
        name: "Browsers",
        terms: &["chrome", "firefox", "edge", "brave", "opera", "vivaldi"],
    },
    ViewPreset {
        name: "Dev tools",
        terms: &[
            "code", "node", "python", "git", "docker", "terminal", "devenv", "jetbrains", "pycharm",
        ],
    },
    ViewPreset {
        name: "Messaging",
        terms: &["teams", "slack", "discord", "whatsapp", "outlook", "thunderbird"],
    },
];

/// Saved-view membership mirrors matches_search: display name or any process name.
fn matches_view(g: &AppGroup, view: Option<&ViewPreset>) -> bool {
    let Some(v) = view else { return true };
    v.terms.iter().any(|t| {
        g.display_name.to_lowercase().contains(t)
            || g.processes.iter().any(|p| p.name.to_lowercase().contains(*t))
    })
}

/// Log detail text for a completed stop action (acted / skipped-by-revalidation / failed).
fn stop_detail(action: &str, acted: usize, skipped: usize) -> String {
    if acted > 0 {
        format!("{action} — closed")
    } else if skipped > 0 {
        format!("{action} — skipped (already exited)")
    } else {
        format!("{action} — failed")
    }
}

/// Sparkline bars: last ≤40 samples, height proportional to the series max, newest at right.
fn spark_bars(samples: &[f64], color: Rgba) -> impl IntoElement {
    let max = samples.iter().cloned().fold(0.0f64, f64::max).max(0.001);
    let start = samples.len().saturating_sub(40);
    let mut row = div().h(px(28.)).flex().items_end().gap(px(1.));
    for s in &samples[start..] {
        let h = ((*s / max).clamp(0.03, 1.0) * 26.0).max(1.5);
        row = row.child(div().w(px(3.)).h(px(h as f32)).rounded(px(1.)).bg(color));
    }
    row
}

impl Render for Pkiller {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let render_t0 = Instant::now(); // UI-pass timing for the self-test card
        if !self.tick_started {
            self.tick_started = true;
            self.start_tick_loop(window, cx);
        }

        // Search input entity — created once (needs window + cx; command_bar takes &self).
        if self.search_input.is_none() {
            let st = cx.new(|icx| InputState::new(window, icx));
            self.search_input = Some(st);
        }

        // Taskbar/alt-tab icon: applied once per process from the embedded original PKiller .ico.
        if !self.window_icon_set {
            self.window_icon_set = true;
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(handle) = window.window_handle() {
                if let RawWindowHandle::Win32(wh) = handle.as_raw() {
                    pk_win::icon::set_taskbar_icon(wh.hwnd.get(), TASKBAR_ICO);
                }
            }
        }

        // Palette input entity — created with the palette; focused once on open so typing
        // filters commands (input_preference then reads CharacterInput → shortcuts stand down).
        if self.palette_open && self.palette_input.is_none() {
            let st = cx.new(|icx| InputState::new(window, icx));
            self.palette_input = Some(st);
        }
        if self.palette_open && !self.palette_focused {
            if let Some(st) = &self.palette_input {
                cx.focus_view(st, window);
                self.palette_focused = true;
            }
        } else if !self.palette_open {
            self.palette_focused = false;
        }

        // Build the body first, then attach the dialog — a .map() closure here would hold the
        // &mut Context borrow alive across the rail/command-bar/content calls (E0501).
        // The right column gets an explicit width: gpui/taffy floors flex items at their
        // content size, so a basis-0 column still expands to the widest row's max-content and
        // pushes right-aligned columns (ENABLED / ACTIONS) past the window edge. Rail = 72 + 1 border.
        let content_w = (f32::from(window.bounds().size.width) - 73.0).max(240.0);
        // Manual-scroll viewport: fixed chrome is title 34 + command bar 54 + list header 34
        // + status bar 32; everything else in the list area is scrollable content.
        self.viewport_h = (f32::from(window.bounds().size.height) - 154.0).max(120.0);
        // Background-slider semantics: alpha scales the dark base from fully transparent
        // (0 = structural lines + desktop only) to solid (100 = classic dark theme look).
        // Adaptive wash (C): a bright wallpaper gets a stronger wash for row-text contrast,
        // a dark one a lighter wash so more of the glass shows — subtle, clamped either way.
        let luma_scale = match self.backdrop_lum {
            Some(l) => (1.0 + (l - 0.45).clamp(-0.45, 0.55) * 0.5).clamp(0.78, 1.28),
            None => 1.0,
        };
        let root_bg = Rgba {
            r: 0.086, g: 0.086, b: 0.117,
            a: (self.bg_opacity.clamp(0.0, 100.0) / 100.0 * luma_scale).clamp(0.0, 1.0),
        };
        let mut body = div().v_flex().size_full().bg(root_bg)
            .child(self.title_bar())
            .child(
                div().h_flex().flex_1()
                    .child(self.rail(cx))
                    .child(
                        // h_full: the h_flex row does not stretch this column on its own —
                        // without an explicit height the column is content-sized, so short
                        // tabs (Users) float mid-window and no list ever overflows (wheel
                        // scroll + scrollbar die with it). Probe-verified 2026-12-22.
                        div().v_flex().flex_1().h_full().w(px(content_w))
                            .child(self.command_bar(cx))
                            .child(self.content(cx))
                            .child(self.status_bar()),
                    ),
            );

        // Settings gear: body-level absolute, bottom-left of the rail (user request).
        self.gear_top = (f32::from(window.bounds().size.height) - 62.0).max(0.0);
        self.win_w = f32::from(window.bounds().size.width);
        self.win_h = f32::from(window.bounds().size.height);
        // Suggestion 7: apply persisted window style once per process (AOT/opacity survive restarts).
        if !self.win_style_applied {
            self.win_style_applied = true;
            let (aot, op, bg) = load_win_style();
            self.aot = aot;
            self.opacity_pct = op;
            self.bg_opacity = bg;
            // Persisted glass look goes to the engine at once (safe with no glass yet:
            // it applies to windows attached later).
            let look = load_look();
            self.look_frost = look[0];
            self.look_tint = look[1];
            self.look_refraction = look[2];
            self.look_saturation = look[3];
            rf_glass::set_look(rf_glass::LookParams {
                frost: look[0], tint: look[1], refraction: look[2], saturation: look[3],
            });
            // Persisted mini-window prefs; reopen the floating window if it was left on.
            let (mini_on, graphs) = load_mini();
            self.mini_on = mini_on;
            {
                let mut s = self.mini_snap.lock().unwrap();
                s.graphs = graphs;
            }
            if mini_on { self.open_mini_window(cx); }
            if self.aot || self.opacity_pct < 100.0 {
                self.apply_win_style(window);
            }
        }
        body = body.child(self.gear_button(cx));
        if self.ctx_menu.is_some() {
            body = body.child(self.ctx_menu_overlay(cx));
        }

        if let Some(ps) = self.pending_stop.as_ref() {
            body = body.child(self.stop_dialog(ps, cx));
        } else if let Some(PendingOp::ServiceStop { name }) = self.pending_op.as_ref() {
            body = body.child(self.op_dialog(name, cx));
        }

        if self.palette_open {
            body = body.child(self.palette_overlay(cx));
        }
        if self.session_log_open {
            body = body.child(self.log_overlay(cx));
        }
        if self.preview_open {
            body = body.child(self.preview_overlay(cx));
        }
        if self.self_test_open {
            body = body.child(self.selftest_overlay(cx));
        }
        if self.lang_picker_open {
            body = body.child(self.lang_picker_overlay(cx));
        }
        if self.settings_open {
            body = body.child(self.settings_overlay(cx));
        }
        self.last_render_us = render_t0.elapsed().as_secs_f64() * 1_000_000.0;
        body
    }
}

fn main() {
    gpui_kit::application()
        .with_assets(AppAssets)
        .run(move |cx| {
            // Must run before any GPUI Component feature is used.
            gpui_kit::init(cx);

            // theme::init forces LIGHT at startup (Theme::change(ThemeMode::Light, …)), which
            // paints component surfaces (TitleBar background, Label foreground) for a light UI —
            // over our dark base that means a bright title strip and invisible text. The UI plan
            // designs a dark Mica theme (§3.1), so switch to the built-in dark theme here.
            Theme::change(ThemeMode::Dark, None, cx);

            // TitleBar component base: transparent native titlebar + app-owned dragging, so the
            // custom strip (mark · PKiller · current view name) owns the top of the window.
            let mut opts = TitleBar::window_options();
            // Backdrop follows the persisted Background slider: translucent alpha => true
            // transparency (desktop shows through); near-solid => Mica depth. Legacy acrylic
            // blur (Blurred) is dead on current Win11 builds for this window class.
            opts.window_background = appearance_for_bg(load_win_style().2);
            opts.window_min_size = Some(size(px(640.), px(480.)));
            opts.window_bounds = Some(WindowBounds::Windowed(
                load_window_bounds().unwrap_or_else(default_window_bounds),
            ));
            if let Some(tb) = opts.titlebar.as_mut() {
                tb.title = Some("PKiller".into()); // taskbar / alt-tab label
            }

            gpui_kit::open_window(opts, cx, |_, cx| {
                let view = cx.new(|_| Pkiller::new());
                // Phase 3 keyboard-first control: intercept before action dispatch so global
                // shortcuts work regardless of focus. While a text field has focus the platform
                // reports CharacterInput preference — typing keys then pass through untouched.
                let v = view.clone();
                let sub = cx.intercept_keystrokes(move |event, window, cx| {
                    let ks = &event.keystroke;
                    let k = ks.key.to_ascii_lowercase();
                    let m = &ks.modifiers;
                    let typing = event.input_preference == InputPreference::CharacterInput;
                    let _ = v.update(cx, move |this: &mut Pkiller, cx| {
                        if m.control && m.shift && k == "p" {
                            if this.pending_stop.is_none() && this.pending_op.is_none() {
                                this.palette_open = !this.palette_open;
                                cx.notify();
                            }
                            return;
                        }
                        if this.palette_open {
                            match k.as_str() {
                                "escape" => {
                                    this.palette_open = false;
                                    cx.notify();
                                }
                                "enter" => this.run_first_palette_cmd(window, cx),
                                _ => {}
                            }
                            return;
                        }
                        if this.session_log_open && k == "escape" {
                            this.session_log_open = false;
                            cx.notify();
                            return;
                        }
                        if this.lang_picker_open && k == "escape" {
                            this.lang_picker_open = false;
                            cx.notify();
                            return;
                        }
                        if this.preview_open && k == "escape" {
                            this.preview_open = false;
                            cx.notify();
                            return;
                        }
                        if this.self_test_open && k == "escape" {
                            this.self_test_open = false;
                            cx.notify();
                            return;
                        }
                        if this.settings_open && k == "escape" {
                            this.settings_open = false;
                            cx.notify();
                            return;
                        }
                        if typing {
                            return; // text fields consume their own keys
                        }
                        // "/" focuses search — promised in the README but missing until now
                        // (user report 2026-12-22). gpui may name the key "slash" or "/".
                        if k == "/" || k == "slash" {
                            if let Some(st) = &this.search_input {
                                cx.focus_view(st, window);
                            }
                            return;
                        }
                        if k == "delete"
                            && !this.selected.is_empty()
                            && this.pending_stop.is_none()
                            && this.pending_op.is_none()
                        {
                            this.end_selected();
                            cx.notify();
                        }
                        if k == "space"
                            && !this.selected.is_empty()
                            && this.pending_stop.is_none()
                            && this.pending_op.is_none()
                        {
                            this.preview_open = !this.preview_open;
                            if this.preview_open {
                                // Deterministic target: topmost selected row in display order.
                                let sel = this.selected.clone();
                                let target = this.groups.iter().find(|g| sel.contains(&g.key)).cloned();
                                if let Some(g) = target {
                                    let pid = g.processes.first().map(|p| p.pid).unwrap_or(0);
                                    let key = g.key.clone();
                                    this.preview_key = Some(key.clone());
                                    this.preview_extra = None;
                                    if pid > 0 {
                                        // Command line + owner are per-process Win32 queries — off-thread.
                                        cx.spawn_in(window, async move |this, window| {
                                            let cl = pk_win::preview::command_line(pid);
                                            let ow = pk_win::preview::owner_name(pid);
                                            _ = this.update_in(window, move |view: &mut Pkiller, _, cx| {
                                                if view.preview_key.as_deref() == Some(key.as_str()) {
                                                    view.preview_extra = Some(PreviewExtra { cmd_line: cl, owner: ow });
                                                    cx.notify();
                                                }
                                            });
                                        })
                                        .detach();
                                    }
                                }
                            }
                            cx.notify();
                            return;
                        }
                    });
                });
                // Keep the subscription alive on the entity — a dropped Subscription unsubscribes.
                view.update(cx, |this: &mut Pkiller, _| this.shortcut_subs.push(sub));
                view
            })
            .detach_and_log_err(cx);
        });
}

/// Shared feed for the floating mini-window: the main tick writes, the mini view reads at 1 Hz.
#[derive(Default)]
struct MiniSnapshot {
    graphs: [bool; 5],       // CPU / Memory / GPU / Disk / Network visibility
    names: [String; 5],      // translated row labels (written by the main side)
    close_requested: bool,   // set by ✕ or the settings toggle-off; consumed by the main tick
    hwnd: Option<isize>,     // captured by the mini view on first render (glass + topmost)
    cpu: f64, mem_used: f64, mem_total: f64, gpu_mem: f64,
    disk_r: f64, disk_w: f64, net_rx: f64, net_tx: f64,
    hist_cpu: std::collections::VecDeque<f64>,
    hist_mem: std::collections::VecDeque<f64>,
    hist_gpu: std::collections::VecDeque<f64>,
    hist_disk: std::collections::VecDeque<f64>,
    hist_net: std::collections::VecDeque<f64>,
}

fn push_hist(dq: &mut std::collections::VecDeque<f64>, v: f64) {
    if dq.len() >= 40 { dq.pop_front(); }
    dq.push_back(v);
}

struct MiniView {
    snap: std::sync::Arc<std::sync::Mutex<MiniSnapshot>>,
    ticked: bool,
}

/// One sparkline (filled-free stroke over the last 40 samples), scaled to `scale`.
fn mini_spark(hist: &[f64], color: u32, scale: f64) -> impl IntoElement {
    let hist = hist.to_vec();
    canvas(|_, _, _| (), move |bounds, _, window, _| {
        let w = f32::from(bounds.size.width);
        let h = f32::from(bounds.size.height);
        let ox = f32::from(bounds.origin.x);
        let oy = f32::from(bounds.origin.y);
        if hist.len() < 2 || scale <= 0.0 { return; }
        let cw = w / hist.len() as f32;
        let mut builder = PathBuilder::stroke(px(1.2));
        for (i, v) in hist.iter().enumerate() {
            let x = ox + cw * (i as f32 + 0.5);
            let frac = (v / scale).clamp(0.0, 1.0) as f32;
            let y = oy + h - 1.5 - frac * (h - 3.0);
            if i == 0 { builder.move_to(point(px(x), px(y))); } else { builder.line_to(point(px(x), px(y))); }
        }
        if let Ok(path) = builder.build() { window.paint_path(path, rgb(color)); }
    })
}

impl Render for MiniView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.ticked {
            self.ticked = true;
            // Transparent base so the glass engine (when attached) shows through; on engine
            // failure the translucent card fill below remains a fine standalone backdrop.
            window.set_background_appearance(appearance_for_bg(50.0));
            // Own 1 Hz redraw loop — reads the shared snapshot, no cross-entity plumbing.
            cx.spawn_in(window, async move |this, window| {
                loop {
                    window.background_executor().timer(Duration::from_secs(1)).await;
                    _ = this.update_in(window, move |_mini: &mut MiniView, _w, cx| { cx.notify(); });
                }
            }).detach();
        }
        // Capture our HWND once — the main tick uses it for glass + always-on-top.
        if let Ok(wh) = HasWindowHandle::window_handle(window) {
            if let RawWindowHandle::Win32(w32) = wh.as_raw() {
                let mut s = self.snap.lock().unwrap();
                if s.hwnd.is_none() { s.hwnd = Some(w32.hwnd.get()); }
            }
        }
        let s = self.snap.lock().unwrap();
        if s.close_requested { return div(); }

        let auto = |h: &Vec<f64>| h.iter().cloned().fold(0.0f64, f64::max).max(1.0);
        let mut card = div().v_flex().w_full().h_full().rounded(px(12.))
            .bg(Rgba { r: 0.10, g: 0.10, b: 0.13, a: 0.55 })
            .p(px(8.)).gap_1();

        // Header: pure drag zone. The ✕ lives OUTSIDE it (absolute, top-right) — a mouse-down
        // on the header starts a window move and would swallow the close click.
        let header = div().h(px(20.)).flex().items_center().px(px(4.))
            .on_mouse_down(MouseButton::Left, cx.listener(|_this: &mut MiniView, _, window: &mut Window, _| {
                window.start_window_move();
            }))
            .child(Label::new("PKiller").text_size(px(10.)).text_color(ink_faint()));
        card = card.child(header);
        let close_el = div().absolute().top(px(6.)).left(px(238.)).w(px(18.)).h(px(18.))
            .flex().items_center().justify_center()
            .child(Label::new("✕").text_size(px(11.)).text_color(danger()));
        let close_el = click(close_el, "mini_close", cx.listener(|this: &mut MiniView, _, window: &mut Window, _| {
            this.snap.lock().unwrap().close_requested = true;
            window.remove_window();
        }));
        card = card.child(close_el);

        for i in 0..5usize {
            if !s.graphs[i] { continue; }
            let hist_cpu: Vec<f64> = s.hist_cpu.iter().copied().collect();
            let hist_mem: Vec<f64> = s.hist_mem.iter().copied().collect();
            let hist_gpu: Vec<f64> = s.hist_gpu.iter().copied().collect();
            let hist_disk: Vec<f64> = s.hist_disk.iter().copied().collect();
            let hist_net: Vec<f64> = s.hist_net.iter().copied().collect();
            let (value, hist, color, scale) = match i {
                0 => (format!("{:.0}%", s.cpu), hist_cpu, 0x30d158u32, 100.0),
                1 => (format!("{:.1}/{:.0} GB", s.mem_used / 1024.0, s.mem_total / 1024.0),
                      hist_mem, 0x0a84ffu32, s.mem_total.max(1.0)),
                // GPU: memory in use — whole-GPU utilization is ETW-only on Windows (no PDH counter).
                2 => { let sc = auto(&hist_gpu).max(4096.0); (format!("{:.1} GB", s.gpu_mem / 1024.0), hist_gpu, 0xbf5af9u32, sc) }
                3 => { let sc = auto(&hist_disk).max(10.0); (format!("R {:.1} · W {:.1}", s.disk_r, s.disk_w), hist_disk, 0xff9f0au32, sc) }
                _ => { let sc = auto(&hist_net).max(10.0); (format!("↓ {:.1} · ↑ {:.1} Mb/s", s.net_rx, s.net_tx), hist_net, 0x64d2ffu32, sc) }
            };
            let row = div().h(px(24.)).flex().items_center().gap_2().px(px(4.))
                .child(div().w(px(52.)).child(Label::new(s.names[i].clone()).text_size(px(10.)).text_color(ink_dim())))
                .child(div().w(px(84.)).flex().justify_end()
                    .child(Label::new(value).text_size(px(9.5)).text_color(ink())))
                .child(div().flex_1().h(px(18.)).child(mini_spark(&hist, color, scale)));
            card = card.child(row);
        }
        card
    }
}
