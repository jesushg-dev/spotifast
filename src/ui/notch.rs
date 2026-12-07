//! Floating synced-lyrics overlay with two modes, isolated in `src/ui/notch.rs`:
//!
//! 1. **Pinned Notch** (`free_mode == false`, default):
//!    Centered at the top edge (`Y = 0`), shows current + upcoming lyric line
//!    at rest and reveals playback controls on hover.
//! 2. **Mini Lyrics Player** (`free_mode == true`):
//!    Movable, resizable 3-row Spotify-style lyrics window. It is a port of
//!    `lyrics-window.html` (the visual reference). Every constant below carries
//!    the CSS value it mirrors, so if the HTML changes, change the same number here.
//!    On top of the HTML it adds: header / controls / progress bar that fade out
//!    when the pointer is not over the window, and a slightly translucent
//!    background while idle. It also diverges from the HTML in the stage itself:
//!    there is no history — only the active line plus however many upcoming
//!    ones fit in the remaining stage height are ever drawn (capped at
//!    `MAX_FUTURE_LINES` for very tall windows), and the active line's size is driven by the
//!    stage width alone, so a short-but-wide window never shrinks it just to
//!    make room for what follows (see `lyric_font_size` / `draw_lyrics_stage`).
//!
//!    | HTML / CSS                                         | Here                          |
//!    |----------------------------------------------------|-------------------------------|
//!    | `linear-gradient(170deg, c*75%, c*28%)`            | [`Backdrop`] (`GRADIENT_*`)   |
//!    | `transition: --c .8s`                              | `TINT_S` + [`Tween`]          |
//!    | `border-radius: 12px` + `overflow: hidden`         | `WIN_RADIUS` + [`clip_poly`]  |
//!    | grid rows `30px 1fr 40px` (36px bar if h <= 160)   | `HEADER_H`, `BAR_H*`          |
//!    | `font-size: clamp(15px, min(10cqw, 20cqh), 64px)`  | [`lyric_font_size`]           |
//!    | `.ln` opacity (active/future/hover), scale             | `ALPHA_*`, `INACTIVE_SCALE`   |
//!    | `.ln { transition: opacity, transform .35s }`      | `LINE_S` + [`Tween`]          |
//!    | `mask-image` 10px top / 56px bottom                | `FADE_*` + [`edge_mask`]      |
//!    | reel `transform .5s cubic-bezier(.2,.8,.2,1)`      | `SCROLL_S` + [`css_ease`]     |
//!    | 3px progress bar flush with the bottom edge        | `SEEK_*`                      |
//!    | SVG icons (prev / play / next / pin)               | [`paint_icon`]                |
//!    | `font-weight: 800`                                 | [`register_bold_font`]        |
//!
//! **Window transparency.** The overlay is created with `with_transparent(true)`,
//! but the idle translucency only shows if your app clears the framebuffer with a
//! transparent colour (`eframe::App::clear_color` → `[0.0; 4]`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::{
    Align, Color32, CornerRadius, CursorIcon, FontFamily, FontId, Frame, Id, Layout, Margin,
    Painter, Pos2, Rect, ResizeDirection, Response, RichText, Sense, Shape, Stroke, Ui, Vec2,
    ViewportBuilder, ViewportCommand, ViewportId, pos2,
    text::{LayoutJob, TextFormat, TextWrapping},
    vec2,
};

use crate::app::{App, NowPlaying};
use crate::lyrics::{Line, Lyrics};
use crate::model::{Action, Loadable};

const COLLAPSED_SIZE: Vec2 = vec2(440.0, 54.0);
const EXPANDED_SIZE: Vec2 = vec2(480.0, 108.0);
const MINI_DEFAULT_SIZE: Vec2 = vec2(360.0, 420.0);
const MINI_MIN_SIZE: Vec2 = vec2(160.0, 90.0);
const MINI_MAX_SIZE: Vec2 = vec2(1200.0, 1000.0);
const COLLAPSE_GRACE: Duration = Duration::from_millis(220);
const SYNC_REPAINT_INTERVAL: Duration = Duration::from_millis(100);
const ANIM_REPAINT_INTERVAL: Duration = Duration::from_millis(16);
const SPOTIFY_GREEN: Color32 = Color32::from_rgb(30, 215, 96);
const DEFAULT_TINT: Color32 = Color32::from_rgb(75, 63, 184);

// ── Mini player: values copied from lyrics-window.html ───────────────────────
/// `.win { border-radius: 12px }`
const WIN_RADIUS: f32 = 12.0;
/// `.win { background: linear-gradient(170deg, …) }`
const GRADIENT_ANGLE_DEG: f32 = 170.0;
/// `color-mix(in srgb, var(--c) 75%, #000)` → channel * 0.75
const GRADIENT_TOP_WEIGHT: f32 = 0.75;
/// `color-mix(in srgb, var(--c) 28%, #000)` → channel * 0.28
const GRADIENT_BOTTOM_WEIGHT: f32 = 0.28;
/// `grid-template-rows: 30px 1fr 40px`
const HEADER_H: f32 = 30.0;
const BAR_H: f32 = 40.0;
/// `@media (max-height: 160px) { rows: 1fr 36px; header hidden }`
const BAR_H_COMPACT: f32 = 36.0;
const HIDE_HEADER_AT_H: f32 = 160.0;
/// `@media (max-width: 300px) { .t { display: none } }`
const HIDE_TIMES_AT_W: f32 = 300.0;
/// Higher contrast opacities so lyrics stay crisp over translucent/busy backgrounds.
const ALPHA_FUTURE: f32 = 0.58 * 255.0;
const ALPHA_ACTIVE: f32 = 255.0;
const ALPHA_HOVER: f32 = 0.85 * 255.0;
/// `.ln { transform: scale(...) }` for every line that is not active. Lower
/// than the HTML's `.9` on purpose: upcoming lines should read as a clearly
/// smaller preview, not as a near-full-size line competing with the active one.
const INACTIVE_SCALE: f32 = 0.62;
/// Safety ceiling on how many lines after the active one we'll ever draw, no
/// matter how tall the window is. The *actual* count shown each frame is
/// computed from real, already-measured slot heights (see the `hi` bound in
/// `draw_lyrics_stage`): a tall window fills up with upcoming lines, a short
/// one shows fewer (down to zero). This constant only guards against a huge
/// window rendering an absurd number of tiny lines. Nothing before the
/// active line is ever drawn.
const MAX_FUTURE_LINES: isize = 10;
/// `.ln { line-height: 1.18; padding: .2em 0 }`
const LINE_HEIGHT_EM: f32 = 1.18;
const LINE_PAD_EM: f32 = 0.20;
/// `mask-image: linear-gradient(transparent, #000 10px, #000 calc(100% - 56px), transparent)`
const FADE_TOP: f32 = 10.0;
const FADE_BOTTOM: f32 = 56.0;
/// `.seek` hit area is 10px tall, the visible track is the bottom 3px, edge to edge.
const SEEK_HIT_H: f32 = 10.0;
const SEEK_TRACK_H: f32 = 3.0;
/// `.icon { width/height: 30px }`, `.play { 34px }`, `.ctrl { gap: 6px }`
const ICON_BTN: f32 = 30.0;
const PLAY_BTN: f32 = 34.0;
const CTRL_GAP: f32 = 6.0;
/// `.icon svg { width: 16px }`
const ICON_GLYPH: f32 = 16.0;

// ── Mini player: transitions (all `cubic-bezier(.2, .8, .2, 1)`, in seconds) ──
/// `transition: --c .8s`
const TINT_S: f32 = 0.8;
/// `.reel { transition: transform .5s }`
const SCROLL_S: f32 = 0.5;
/// `.ln { transition: opacity .35s, transform .35s }`
const LINE_S: f32 = 0.35;

// ── Mini player: additions that are not in the HTML ──────────────────────────
/// Fade-in / fade-out of header + controls + progress bar.
const CHROME_IN_S: f32 = 0.22;
const CHROME_OUT_S: f32 = 0.45;
/// How long the controls stay visible after the pointer leaves the window.
const HOVER_GRACE: Duration = Duration::from_millis(450);
/// Background opacity while the pointer is outside (1.0 = opaque).
const IDLE_BG_ALPHA: f32 = 0.78;
/// Controls only react to clicks once they are at least this visible.
const CHROME_LIVE_AT: f32 = 0.3;
/// Below this visibility the controls are not even painted.
const CHROME_HIDDEN_AT: f32 = 0.01;

/// Whether a bold font was registered through [`register_bold_font`].
static BOLD_FONT_READY: AtomicBool = AtomicBool::new(false);
const BOLD_FAMILY: &str = "lyrics-bold";

/// The HTML uses `font-weight: 800` (Circular/Inter ExtraBold). egui has no
/// synthetic bold, so without this the lyrics look thin and nothing like the
/// reference. Call it once while building your fonts, before `ctx.set_fonts`:
///
/// ```ignore
/// let mut fonts = egui::FontDefinitions::default();
/// ui::notch::register_bold_font(&mut fonts, include_bytes!("../../assets/Inter-ExtraBold.ttf"));
/// ctx.set_fonts(fonts);
/// ```
///
/// If you never call it, the overlay falls back to the regular proportional font.
pub fn register_bold_font(fonts: &mut egui::FontDefinitions, ttf: &'static [u8]) {
    fonts.font_data.insert(
        BOLD_FAMILY.to_owned(),
        std::sync::Arc::new(egui::FontData::from_static(ttf)),
    );
    fonts.families.insert(
        FontFamily::Name(BOLD_FAMILY.into()),
        vec![BOLD_FAMILY.to_owned()],
    );
    BOLD_FONT_READY.store(true, Ordering::Relaxed);
}

fn bold_family() -> FontFamily {
    if BOLD_FONT_READY.load(Ordering::Relaxed) {
        FontFamily::Name(BOLD_FAMILY.into())
    } else {
        FontFamily::Proportional
    }
}

// ═════════════════════════════════════════════════════════════════════════════
//  Time-based transitions
// ═════════════════════════════════════════════════════════════════════════════

/// `cubic-bezier(.2, .8, .2, 1)`: maps linear time `t` in 0..=1 to eased progress.
/// Solves `x(u) = t` by bisection (x is monotonic for these control points) and
/// returns `y(u)`.
pub fn css_ease(t: f32) -> f32 {
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let bez = |u: f32, a: f32, b: f32| {
        let v = 1.0 - u;
        3.0 * v * v * u * a + 3.0 * v * u * u * b + u * u * u
    };
    let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
    for _ in 0..20 {
        let mid = (lo + hi) * 0.5;
        if bez(mid, 0.2, 0.2) < t {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    bez((lo + hi) * 0.5, 0.8, 1.0)
}

/// A CSS-like `transition` on one `f32`. Wall-clock based (not frame-rate based),
/// so it plays at the same speed whether the UI repaints at 60 Hz or 10 Hz.
///
/// * Retargeting to the value it is already heading to does nothing (so calling
///   it every frame never restarts the animation).
/// * Retargeting to a different value starts from the *current* value, like CSS.
#[derive(Clone, Copy, Debug)]
struct Tween {
    from: f32,
    to: f32,
    start: Instant,
    dur: f32,
}

impl Tween {
    fn new(v: f32) -> Self {
        Self {
            from: v,
            to: v,
            start: Instant::now(),
            dur: 0.0,
        }
    }

    fn progress(&self, now: Instant) -> f32 {
        if self.dur <= 0.0 {
            1.0
        } else {
            (now.duration_since(self.start).as_secs_f32() / self.dur).clamp(0.0, 1.0)
        }
    }

    fn value(&self, now: Instant) -> f32 {
        self.from + (self.to - self.from) * css_ease(self.progress(now))
    }

    fn done(&self, now: Instant) -> bool {
        self.progress(now) >= 1.0
    }

    fn retarget(&mut self, to: f32, dur: f32, now: Instant) {
        if (to - self.to).abs() < 1e-3 {
            return;
        }
        self.from = self.value(now);
        self.to = to;
        self.start = now;
        self.dur = dur;
    }

    /// Jump to `v` without animating.
    fn snap(&mut self, v: f32) {
        *self = Self::new(v);
    }
}

/// `mask-image` on the lyrics row: 0 at the edges, 1 in the middle.
/// `y` is a screen Y; `top` / `bottom` are the row's edges. `fade_top` /
/// `fade_bottom` are the fade distances in pixels — pass `FADE_TOP` /
/// `FADE_BOTTOM` directly for the reference (HTML) sizing, or a pair scaled
/// down for a short stage (see `draw_lyrics_stage`). The HTML's fixed 56px
/// bottom fade assumes the ~350px-tall default stage; used as-is on a stage
/// that's only, say, 50px tall it swallows almost the entire thing, fading
/// the text out to near-invisible instead of just softening one edge of it.
fn edge_mask(y: f32, top: f32, bottom: f32, fade_top: f32, fade_bottom: f32) -> f32 {
    let fade_in = ((y - top) / fade_top.max(1.0)).clamp(0.0, 1.0);
    let fade_out = ((bottom - y) / fade_bottom.max(1.0)).clamp(0.0, 1.0);
    fade_in.min(fade_out)
}

/// The parts of the overlay worth remembering between runs: whether it was in
/// free (mini-player) mode, pinned on top, and — while in free mode — its
/// last size & position. Loaded/saved through egui's own persisted-data
/// mechanism (`get_persisted` / `insert_persisted` below), which `eframe`
/// autosaves to disk for you by default — as long as `App::persist_egui_memory()`
/// returns `true` (the default) and the app has a `storage` backend, which is
/// the normal case for a native eframe app.
///
/// Needs `egui`'s `serde` feature enabled, and `serde` (with the `derive`
/// feature) as a direct dependency of this crate, for `Pos2`/`Vec2` and this
/// struct itself to be `Serialize`/`Deserialize`.
const FONT_SCALE_MIN: f32 = 0.55;
const FONT_SCALE_MAX: f32 = 2.20;
const FONT_SCALE_STEP: f32 = 0.10;
const GROQ_ENDPOINT: &str = "https://api.groq.com/openai/v1/chat/completions";
const GROQ_MODELS_ENDPOINT: &str = "https://api.groq.com/openai/v1/models";
const GROQ_MODELS: &[&str] = &["openai/gpt-oss-120b", "openai/gpt-oss-20b"];
const TRANSLATE_LANGS: &[&str] = &["es", "en", "nl", "pt", "fr", "de", "it", "ja"];

fn default_font_scale() -> f32 {
    1.0
}

fn default_translate_lang() -> String {
    "es".to_string()
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct NotchPrefs {
    free_mode: bool,
    always_on_top: bool,
    mini_size: Vec2,
    mini_pos: Pos2,
    #[serde(default = "default_font_scale")]
    font_scale: f32,
    #[serde(default)]
    translate_enabled: bool,
    #[serde(default = "default_translate_lang")]
    translate_lang: String,
}

fn prefs_id() -> Id {
    Id::new("spotifast-lyrics-notch-prefs")
}

#[derive(Clone, Debug)]
struct NotchUiState {
    free_mode: bool,
    always_on_top: bool,
    font_scale: f32,
    expanded: bool,
    hover_leave_at: Option<Instant>,
    last_size: Option<Vec2>,
    last_pos: Option<Pos2>,
    last_free_mode: bool,
    last_always_on_top: bool,
    // Mini-player reel state
    cached_uri: Option<String>,
    cached_max_chars: usize,
    cached_synced: bool,
    chunks: Vec<LyricChunk>,
    /// `(offset_y, height)` of every chunk at full size; depends only on
    /// `chunks`, the font size and the wrap width, so it is cached.
    slots: Vec<(f32, f32)>,
    slots_key: Option<(u32, u32)>,
    last_active_idx: isize,
    scroll_tw: Tween,
    scroll_initialized: bool,
    last_stage_w: f32,
    last_stage_h: f32,
    /// Animated background tint (`transition: --c .8s`), one tween per RGB channel.
    tint_tw: Option<[Tween; 3]>,
    /// Per-line animated opacity / scale (`.ln { transition: opacity, transform }`).
    line_alpha: Vec<Tween>,
    line_scale: Vec<Tween>,
    /// 0 = header / controls hidden, 1 = fully visible.
    chrome: Tween,
    /// Last instant the pointer was over the mini player.
    last_hover: Option<Instant>,
    /// The progress bar is being dragged (keeps the controls visible even if the
    /// pointer leaves the window while dragging).
    seek_dragging: bool,
    /// Latest known on-screen size & position of the free-mode window, seeded
    /// from `NotchPrefs` on load and refreshed every frame from the OS while
    /// it's open (see `draw_mini_player`). This is what gets written back to
    /// `NotchPrefs` so the mini player reopens exactly where it was left.
    mini_geometry: Option<(Vec2, Pos2)>,
    // Groq AI translation state
    translate_enabled: bool,
    translate_lang: String,
    lyrics_cache_dir: std::path::PathBuf,
    groq_key_file: std::path::PathBuf,
    show_key_input: bool,
    key_draft: String,
    translated_uri: Option<String>,
    translated_lines: Option<Vec<String>>,
    translate_in_flight: Option<String>,
    translate_error: Option<String>,
    translate_rx: Arc<Mutex<Option<(String, Result<Vec<String>, String>)>>>,
}

impl Default for NotchUiState {
    fn default() -> Self {
        Self {
            free_mode: false,
            always_on_top: true,
            font_scale: 1.0,
            expanded: false,
            hover_leave_at: None,
            last_size: None,
            last_pos: None,
            last_free_mode: false,
            last_always_on_top: true,
            cached_uri: None,
            cached_max_chars: 0,
            cached_synced: false,
            chunks: Vec::new(),
            slots: Vec::new(),
            slots_key: None,
            last_active_idx: -2,
            scroll_tw: Tween::new(0.0),
            scroll_initialized: false,
            last_stage_w: 0.0,
            last_stage_h: 0.0,
            tint_tw: None,
            line_alpha: Vec::new(),
            line_scale: Vec::new(),
            chrome: Tween::new(0.0),
            last_hover: None,
            seek_dragging: false,
            mini_geometry: None,
            translate_enabled: false,
            translate_lang: default_translate_lang(),
            lyrics_cache_dir: std::env::temp_dir().join("spotifast-lyrics"),
            groq_key_file: std::env::temp_dir().join("spotifast-groq-key"),
            show_key_input: false,
            key_draft: String::new(),
            translated_uri: None,
            translated_lines: None,
            translate_in_flight: None,
            translate_error: None,
            translate_rx: Arc::new(Mutex::new(None)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LyricChunk {
    at_ms: u32,
    text: String,
}

/// Computes the top-center screen position (`Y = 0`) for the pinned notch.
pub fn centered_top_position(monitor_size: Vec2, window_size: Vec2) -> Pos2 {
    let x = ((monitor_size.x - window_size.x) * 0.5).max(0.0);
    pos2(x, 0.0)
}

/// Formats milliseconds as `m:ss`.
pub fn format_ms(ms: u32) -> String {
    let secs = ms / 1000;
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// Font size of the ACTIVE lyric line. Driven mainly by the stage width; the
/// height only acts as a ceiling for genuinely squat windows (so the active
/// line itself is never clipped) — it is no longer used to reserve room for
/// the line(s) that follow. Whether those show at all, and how many, is
/// decided separately in `draw_lyrics_stage` by how much space is actually
/// left over once the active line has taken what it needs.
pub fn lyric_font_size(stage_w: f32, stage_h: f32, font_scale: f32) -> f32 {
    let base = (stage_w * 0.10).min(stage_h * 0.24).clamp(15.0, 64.0);
    (base * font_scale.clamp(FONT_SCALE_MIN, FONT_SCALE_MAX)).clamp(12.0, 72.0)
}

/// Computes the maximum characters per chunk (~2 lines) for a stage of `(w, h)`.
/// Must use the same font-size formula as [`lyric_font_size`].
pub fn max_chars(stage_w: f32, stage_h: f32, font_scale: f32) -> usize {
    let fs = lyric_font_size(stage_w, stage_h, font_scale);
    let chars = ((stage_w * 0.88) / (fs * 0.56)).floor() as usize * 2;
    chars.max(14)
}

/// Recursively splits a long lyric line near its midpoint, distributing `at_ms`
/// proportionally up to `end_ms`.
fn split_chunk(at_ms: u32, text: &str, end_ms: u32, max_len: usize, out: &mut Vec<LyricChunk>) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        out.push(LyricChunk {
            at_ms,
            text: "♪".to_string(),
        });
        return;
    }
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    if trimmed.chars().count() <= max_len || words.len() < 2 {
        out.push(LyricChunk {
            at_ms,
            text: trimmed.to_string(),
        });
        return;
    }

    let half = trimmed.len() / 2;
    let mut best_k = 1;
    let mut best_diff = usize::MAX;
    let mut running = 0;
    for (i, w) in words.iter().enumerate().take(words.len() - 1) {
        if i > 0 {
            running += 1;
        }
        running += w.len();
        let diff = running.abs_diff(half);
        if diff < best_diff {
            best_diff = diff;
            best_k = i + 1;
        }
    }

    let left = words[..best_k].join(" ");
    let right = words[best_k..].join(" ");
    let span = end_ms.saturating_sub(at_ms) as f64;
    let ratio = (left.len() as f64 / trimmed.len().max(1) as f64).clamp(0.1, 0.9);
    let mid_ms = at_ms.saturating_add((span * ratio).round() as u32);

    split_chunk(at_ms, &left, mid_ms, max_len, out);
    split_chunk(mid_ms, &right, end_ms, max_len, out);
}

fn build_chunks(lines: &[Line], max_len: usize) -> Vec<LyricChunk> {
    let mut out = Vec::with_capacity(lines.len());
    for (i, line) in lines.iter().enumerate() {
        let start = line.at_ms.unwrap_or(0);
        let end = lines
            .get(i + 1)
            .and_then(|next| next.at_ms)
            .unwrap_or_else(|| start.saturating_add(4_000));
        split_chunk(start, &line.text, end, max_len, &mut out);
    }
    out
}

fn active_chunk_index(chunks: &[LyricChunk], position_ms: u32) -> isize {
    let started = chunks.partition_point(|c| c.at_ms <= position_ms);
    started as isize - 1
}

/// Resolves `(primary_text, upcoming_or_subtitle)` for the compact pinned notch.
pub fn resolve_display_text(
    now: Option<&NowPlaying>,
    lyrics: &Loadable<Option<Lyrics>>,
) -> (String, Option<String>) {
    let Some(now) = now else {
        return ("Spotifast".to_string(), None);
    };

    let artist = now
        .artists
        .iter()
        .map(|a| a.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let track_label = if artist.is_empty() {
        now.title.clone()
    } else {
        format!("{} — {}", now.title, artist)
    };

    if !now.is_episode
        && let Loadable::Loaded(Some(lyrics)) = lyrics
        && lyrics.synced
    {
        if let Some(idx) = lyrics.active_line(now.position_ms) {
            let current = lyrics
                .lines
                .get(idx)
                .map(|l| l.text.trim())
                .filter(|t| !t.is_empty())
                .unwrap_or("♪")
                .to_string();
            let upcoming = lyrics
                .lines
                .get(idx + 1..)
                .and_then(|rest| rest.iter().find(|l| !l.text.trim().is_empty()))
                .map(|l| l.text.clone());
            return (current, upcoming);
        }
        let first_upcoming = lyrics
            .lines
            .iter()
            .find(|l| !l.text.trim().is_empty())
            .map(|l| l.text.clone());
        return ("♪".to_string(), first_upcoming);
    }

    (track_label, None)
}

/// Renders the floating synced-lyrics overlay when `app.show_lyrics_notch` is active.
pub fn show(app: &mut App, ctx: &egui::Context) {
    if !app.show_lyrics_notch {
        return;
    }

    let now_instant = Instant::now();
    let state_id = Id::new("spotifast-lyrics-notch-state");
    let mut ui_state = ctx
        .data(|data| data.get_temp::<NotchUiState>(state_id))
        .unwrap_or_else(|| {
            // First frame this run: seed from whatever was saved last time
            // (free/pinned mode, pin state, mini-player geometry) instead of
            // always starting pinned with the hardcoded default size.
            let mut st = NotchUiState::default();
            if let Some(prefs) = ctx.data_mut(|d| d.get_persisted::<NotchPrefs>(prefs_id())) {
                st.free_mode = prefs.free_mode;
                st.always_on_top = prefs.always_on_top;
                st.font_scale = prefs.font_scale.clamp(FONT_SCALE_MIN, FONT_SCALE_MAX);
                st.translate_enabled = prefs.translate_enabled;
                if TRANSLATE_LANGS.contains(&prefs.translate_lang.as_str()) {
                    st.translate_lang = prefs.translate_lang;
                }
                st.mini_geometry = Some((prefs.mini_size, prefs.mini_pos));
            }
            st
        });
    ui_state.lyrics_cache_dir = app.dirs.lyrics_cache_dir();
    ui_state.groq_key_file = app.dirs.state.join("groq_api_key");

    let monitor_size = ctx
        .input(|i| i.viewport().monitor_size)
        .unwrap_or(vec2(1440.0, 900.0));

    let pinned_size = if ui_state.expanded {
        EXPANDED_SIZE
    } else {
        COLLAPSED_SIZE
    };
    let pinned_pos = centered_top_position(monitor_size, pinned_size);

    let level = if ui_state.free_mode && !ui_state.always_on_top {
        egui::WindowLevel::Normal
    } else {
        egui::WindowLevel::AlwaysOnTop
    };

    let mut builder = ViewportBuilder::default()
        .with_title("Spotifast Lyrics")
        .with_decorations(false)
        .with_transparent(true)
        .with_resizable(ui_state.free_mode)
        .with_taskbar(false)
        .with_window_level(level);

    if ui_state.free_mode {
        builder = builder
            .with_min_inner_size(MINI_MIN_SIZE)
            .with_max_inner_size(MINI_MAX_SIZE);
    } else {
        builder = builder
            .with_inner_size(pinned_size)
            .with_position(pinned_pos);
    }

    let now_playing = app.now_playing();
    let tint = app.now_playing_tint().unwrap_or(DEFAULT_TINT);
    let mut emitted_actions: Vec<Action> = Vec::new();
    let mut next_hovered = false;
    let mut toggle_free_mode = false;
    let mut toggle_pin = false;
    let mut animating = false;

    ctx.show_viewport_immediate(
        ViewportId::from_hash_of("spotifast-lyrics-notch"),
        builder,
        |ui, _class| {
            let v_ctx = ui.ctx().clone();
            if v_ctx.input(|i| i.viewport().close_requested()) {
                emitted_actions.push(Action::ToggleLyricsNotch);
            }

            if ui_state.last_free_mode != ui_state.free_mode {
                v_ctx.send_viewport_cmd(ViewportCommand::Resizable(ui_state.free_mode));
                if ui_state.free_mode {
                    v_ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(MINI_MIN_SIZE));
                    v_ctx.send_viewport_cmd(ViewportCommand::MaxInnerSize(MINI_MAX_SIZE));
                    // Reopen wherever the user last left it — this session, or
                    // (saved to disk by `eframe`) a previous one. Only the very
                    // first time the mini player is ever opened does
                    // `mini_geometry` come up empty and fall back to a centred
                    // default size/position.
                    let (size, pos) = ui_state.mini_geometry.unwrap_or_else(|| {
                        (
                            MINI_DEFAULT_SIZE,
                            centered_top_position(monitor_size, MINI_DEFAULT_SIZE)
                                + vec2(0.0, 40.0),
                        )
                    });
                    v_ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));
                    v_ctx.send_viewport_cmd(ViewportCommand::OuterPosition(pos));
                    ui_state.scroll_initialized = false;
                    ui_state.last_hover = Some(now_instant);
                } else {
                    ui_state.last_size = None;
                    ui_state.last_pos = None;
                }
                ui_state.last_free_mode = ui_state.free_mode;
            }

            if ui_state.last_always_on_top != ui_state.always_on_top || !ui_state.free_mode {
                let target_level = if ui_state.free_mode && !ui_state.always_on_top {
                    egui::WindowLevel::Normal
                } else {
                    egui::WindowLevel::AlwaysOnTop
                };
                if ui_state.last_always_on_top != ui_state.always_on_top {
                    v_ctx.send_viewport_cmd(ViewportCommand::WindowLevel(target_level));
                    ui_state.last_always_on_top = ui_state.always_on_top;
                }
            }

            if ui_state.free_mode {
                animating = draw_mini_player(
                    ui,
                    &v_ctx,
                    now_instant,
                    now_playing.as_ref(),
                    &app.lyrics,
                    tint,
                    &mut ui_state,
                    &mut emitted_actions,
                    &mut toggle_free_mode,
                    &mut toggle_pin,
                );
                if animating {
                    // Vsync-paced repaint of the overlay itself; the timer-based
                    // request below stays as a fallback.
                    v_ctx.request_repaint();
                }
                // Keep `mini_geometry` in lockstep with what the OS actually
                // reports this frame (a user drag or a corner-resize), not just
                // the commands we last sent — so the moment the window closes
                // (or the app does) the geometry we persist below is the real,
                // current one. `inner_rect` is `None` for the first frame or two
                // right after the viewport is created, so this only overwrites
                // it once the backend has reported back.
                if let Some(rect) = v_ctx.input(|i| i.viewport().inner_rect) {
                    ui_state.mini_geometry = Some((rect.size(), rect.min));
                }
            } else {
                if ui_state.last_size != Some(pinned_size) {
                    v_ctx.send_viewport_cmd(ViewportCommand::InnerSize(pinned_size));
                    ui_state.last_size = Some(pinned_size);
                }
                if ui_state.last_pos != Some(pinned_pos) {
                    v_ctx.send_viewport_cmd(ViewportCommand::OuterPosition(pinned_pos));
                    ui_state.last_pos = Some(pinned_pos);
                }
                next_hovered =
                    v_ctx.pointer_hover_pos().is_some() || ui.rect_contains_pointer(ui.max_rect());

                draw_pinned_notch(
                    ui,
                    now_playing.as_ref(),
                    &app.lyrics,
                    ui_state.expanded,
                    &mut emitted_actions,
                    &mut toggle_free_mode,
                );
            }
        },
    );

    if toggle_free_mode {
        ui_state.free_mode = !ui_state.free_mode;
        ui_state.hover_leave_at = None;
    }
    if toggle_pin {
        ui_state.always_on_top = !ui_state.always_on_top;
    }

    if !ui_state.free_mode {
        if next_hovered {
            ui_state.expanded = true;
            ui_state.hover_leave_at = None;
        } else if ui_state.expanded {
            match ui_state.hover_leave_at {
                None => ui_state.hover_leave_at = Some(now_instant + COLLAPSE_GRACE),
                Some(until) if now_instant >= until => {
                    ui_state.expanded = false;
                    ui_state.hover_leave_at = None;
                }
                Some(_) => {}
            }
        }
    }

    let is_playing = now_playing.as_ref().is_some_and(|n| n.playing);
    let keep_repainting = is_playing || ui_state.hover_leave_at.is_some();

    // Save what's worth remembering next run: mode, pin, and the mini
    // player's last known geometry (falls back to the default spot if it has
    // never been opened yet). `insert_persisted` is just a cheap write into
    // egui's in-memory store — `eframe` is what actually flushes it to disk,
    // on its own autosave timer — so doing this every frame costs nothing.
    let prefs = NotchPrefs {
        free_mode: ui_state.free_mode,
        always_on_top: ui_state.always_on_top,
        font_scale: ui_state.font_scale,
        translate_enabled: ui_state.translate_enabled,
        translate_lang: ui_state.translate_lang.clone(),
        mini_size: ui_state
            .mini_geometry
            .map_or(MINI_DEFAULT_SIZE, |(size, _)| size),
        mini_pos: ui_state.mini_geometry.map_or_else(
            || centered_top_position(monitor_size, MINI_DEFAULT_SIZE) + vec2(0.0, 40.0),
            |(_, pos)| pos,
        ),
    };
    ctx.data_mut(|data| data.insert_persisted(prefs_id(), prefs));

    ctx.data_mut(|data| data.insert_temp(state_id, ui_state));
    app.actions.extend(emitted_actions);

    if animating {
        ctx.request_repaint_after(ANIM_REPAINT_INTERVAL);
    } else if keep_repainting {
        ctx.request_repaint_after(SYNC_REPAINT_INTERVAL);
    }
}

fn draw_pinned_notch(
    ui: &mut egui::Ui,
    now_playing: Option<&NowPlaying>,
    lyrics: &Loadable<Option<Lyrics>>,
    expanded: bool,
    emitted_actions: &mut Vec<Action>,
    toggle_free_mode: &mut bool,
) {
    let (primary_text, upcoming_text) = resolve_display_text(now_playing, lyrics);
    let is_playing = now_playing.is_some_and(|n| n.playing);
    let can_control = now_playing.is_some_and(|n| n.can_control);
    let progress = now_playing
        .filter(|n| n.duration_ms > 0)
        .map(|n| (n.position_ms as f32 / n.duration_ms as f32).clamp(0.0, 1.0))
        .unwrap_or(0.0);

    let frame = Frame::new()
        .fill(Color32::from_rgba_unmultiplied(15, 16, 20, 240))
        .stroke(Stroke::new(
            1.0,
            Color32::from_rgba_unmultiplied(255, 255, 255, 28),
        ))
        .corner_radius(CornerRadius {
            nw: 0,
            ne: 0,
            sw: 18,
            se: 18,
        })
        .inner_margin(Margin::symmetric(16, 8));

    frame.show(ui, |ui| {
        ui.set_min_size(ui.available_size());
        ui.with_layout(Layout::top_down(Align::Center), |ui| {
            ui.add(
                egui::Label::new(
                    RichText::new(&primary_text)
                        .size(14.5)
                        .strong()
                        .color(Color32::from_rgb(245, 246, 250)),
                )
                .truncate(),
            );

            if let Some(next_line) = &upcoming_text {
                ui.add_space(3.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(next_line)
                            .size(11.5)
                            .color(Color32::from_rgb(156, 162, 174)),
                    )
                    .truncate(),
                );
            }

            if expanded {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let controls_width = 172.0;
                    let pad = ((ui.available_width() - controls_width) * 0.5).max(0.0);
                    ui.add_space(pad);

                    ui.add_enabled_ui(can_control, |ui| {
                        if notch_button(ui, "⏮").clicked() {
                            emitted_actions.push(Action::Previous);
                        }
                        let play_glyph = if is_playing { "⏸" } else { "▶" };
                        if notch_button(ui, play_glyph).clicked() {
                            emitted_actions.push(Action::TogglePlay);
                        }
                        if notch_button(ui, "⏭").clicked() {
                            emitted_actions.push(Action::Next);
                        }
                    });

                    if notch_button(ui, "⤢")
                        .on_hover_text(
                            "Abrir mini reproductor de letras (movible y redimensionable)",
                        )
                        .clicked()
                    {
                        *toggle_free_mode = true;
                    }
                });

                ui.add_space(6.0);
                let (bar_rect, _) =
                    ui.allocate_exact_size(vec2(ui.available_width(), 3.0), Sense::hover());
                let painter = ui.painter();
                painter.rect_filled(
                    bar_rect,
                    1.5,
                    Color32::from_rgba_unmultiplied(255, 255, 255, 36),
                );
                if progress > 0.0 {
                    let mut filled = bar_rect;
                    filled.set_width(bar_rect.width() * progress);
                    painter.rect_filled(filled, 1.5, SPOTIFY_GREEN);
                }
            }
        });
    });
}

// ═════════════════════════════════════════════════════════════════════════════
//  Mini player — drawing helpers
// ═════════════════════════════════════════════════════════════════════════════

/// Background colours of the window: the `linear-gradient(170deg, …)` of `.win`.
#[derive(Clone, Copy)]
struct Backdrop {
    win: Rect,
    top: Color32,
    bottom: Color32,
}

impl Backdrop {
    /// `tint` is the album colour (`--c`), channels in 0..=255.
    /// `alpha` is the window opacity, 0..=1.
    fn new(win: Rect, tint: [f32; 3], alpha: f32) -> Self {
        let a = (alpha * 255.0).round().clamp(0.0, 255.0) as u8;
        let mix = |w: f32| {
            Color32::from_rgba_unmultiplied(
                (tint[0] * w).round().clamp(0.0, 255.0) as u8,
                (tint[1] * w).round().clamp(0.0, 255.0) as u8,
                (tint[2] * w).round().clamp(0.0, 255.0) as u8,
                a,
            )
        };
        Self {
            win,
            top: mix(GRADIENT_TOP_WEIGHT),
            bottom: mix(GRADIENT_BOTTOM_WEIGHT),
        }
    }

    /// CSS gradient maths: 170deg points down and slightly right; the gradient
    /// line length is `|w·sin a| + |h·cos a|`, so corners land exactly on 0 % / 100 %.
    fn at(&self, p: Pos2) -> Color32 {
        let a = GRADIENT_ANGLE_DEG.to_radians();
        let dir = vec2(a.sin(), -a.cos());
        let len = self.win.width() * a.sin().abs() + self.win.height() * a.cos().abs();
        let t = (0.5 + (p - self.win.center()).dot(dir) / len.max(1.0)).clamp(0.0, 1.0);
        lerp_color(self.top, self.bottom, t)
    }
}

/// Interpolates two colours. `Color32` stores premultiplied alpha, and
/// interpolating premultiplied components is the correct way to blend them.
fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_premultiplied(
        l(a.r(), b.r()),
        l(a.g(), b.g()),
        l(a.b(), b.b()),
        l(a.a(), b.a()),
    )
}

fn with_alpha(c: Color32, alpha: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), alpha.round().clamp(0.0, 255.0) as u8)
}

fn white(alpha: f32) -> Color32 {
    with_alpha(Color32::WHITE, alpha)
}

/// Clockwise outline of a rounded rectangle (`border-radius`), `seg` points per corner.
fn rounded_outline(r: Rect, radius: f32, seg: usize) -> Vec<Pos2> {
    let radius = radius.min(r.width() * 0.5).min(r.height() * 0.5);
    let corners = [
        (pos2(r.min.x + radius, r.min.y + radius), 180.0_f32),
        (pos2(r.max.x - radius, r.min.y + radius), 270.0),
        (pos2(r.max.x - radius, r.max.y - radius), 0.0),
        (pos2(r.min.x + radius, r.max.y - radius), 90.0),
    ];
    let mut pts = Vec::with_capacity((seg + 1) * 4);
    for (center, start_deg) in corners {
        for i in 0..=seg {
            let a = (start_deg + 90.0 * i as f32 / seg as f32).to_radians();
            pts.push(pos2(
                center.x + radius * a.cos(),
                center.y + radius * a.sin(),
            ));
        }
    }
    pts
}

/// Sutherland–Hodgman: clips a convex polygon to an axis-aligned rectangle.
/// This is how `overflow: hidden` on a rounded `.win` is reproduced for strips
/// that touch the window corners (the progress bar).
fn clip_poly(poly: &[Pos2], clip: Rect) -> Vec<Pos2> {
    fn pass(
        input: Vec<Pos2>,
        inside: impl Fn(Pos2) -> bool,
        cross: impl Fn(Pos2, Pos2) -> Pos2,
    ) -> Vec<Pos2> {
        let mut out = Vec::with_capacity(input.len() + 2);
        for (i, &cur) in input.iter().enumerate() {
            let prev = input[(i + input.len() - 1) % input.len()];
            match (inside(prev), inside(cur)) {
                (true, true) => out.push(cur),
                (true, false) => out.push(cross(prev, cur)),
                (false, true) => {
                    out.push(cross(prev, cur));
                    out.push(cur);
                }
                (false, false) => {}
            }
        }
        out
    }
    let at_x = |x: f32, a: Pos2, b: Pos2| pos2(x, a.y + (b.y - a.y) * (x - a.x) / (b.x - a.x));
    let at_y = |y: f32, a: Pos2, b: Pos2| pos2(a.x + (b.x - a.x) * (y - a.y) / (b.y - a.y), y);

    let mut out = poly.to_vec();
    if out.is_empty() {
        return out;
    }
    out = pass(out, |p| p.x >= clip.min.x, |a, b| at_x(clip.min.x, a, b));
    if out.is_empty() {
        return out;
    }
    out = pass(out, |p| p.x <= clip.max.x, |a, b| at_x(clip.max.x, a, b));
    if out.is_empty() {
        return out;
    }
    out = pass(out, |p| p.y >= clip.min.y, |a, b| at_y(clip.min.y, a, b));
    if out.is_empty() {
        return out;
    }
    pass(out, |p| p.y <= clip.max.y, |a, b| at_y(clip.max.y, a, b))
}

/// Fills a convex polygon with a per-vertex colour (triangle fan from the centroid).
/// A linear gradient is linear in position, so vertex colours interpolate it exactly.
///
/// `Shape::Mesh` (what this produces) is raw GPU geometry: unlike egui's own shapes
/// (`Shape::Path`, `convex_polygon`, `circle_filled`, a rounded `rect_filled`, …) it
/// never goes through the tessellator's automatic edge anti-aliasing. Left as a bare
/// triangle fan, the window's rounded corners — the single biggest shape on screen —
/// come out visibly jagged, which is most of why the mini player can read as
/// "hand-drawn" rather than smooth. We add a thin feather ring by hand instead: a
/// twin of each boundary vertex, pushed outward and faded to alpha 0, which is the
/// same trick epaint's tessellator uses internally for its own shapes.
fn fill_gradient(painter: &Painter, poly: &[Pos2], color_at: impl Fn(Pos2) -> Color32) {
    if poly.len() < 3 {
        return;
    }
    let n = poly.len();
    let sum = poly.iter().fold(Vec2::ZERO, |acc, p| acc + p.to_vec2());
    let centroid = (sum / n as f32).to_pos2();

    let mut mesh = egui::Mesh::default();

    // Interior: triangle fan from the centroid (vertex 0; poly[i] lands at 1 + i).
    mesh.colored_vertex(centroid, color_at(centroid));
    for &p in poly {
        mesh.colored_vertex(p, color_at(p));
    }
    for i in 0..n {
        mesh.add_triangle(0, 1 + i as u32, 1 + ((i + 1) % n) as u32);
    }

    // Feather ring: push a faded twin of every boundary vertex outward (indices
    // n+1..=2n) and stitch a quad strip between the two rings, so the edge fades
    // over roughly a point instead of cutting off hard.
    const FEATHER_PT: f32 = 1.0;
    for &p in poly {
        let outward = (p - centroid).normalized();
        mesh.colored_vertex(p + outward * FEATHER_PT, color_at(p).gamma_multiply(0.0));
    }
    for i in 0..n {
        let j = (i + 1) % n;
        let (inner_a, inner_b) = (1 + i as u32, 1 + j as u32);
        let (outer_a, outer_b) = ((n + 1 + i) as u32, (n + 1 + j) as u32);
        mesh.add_triangle(inner_a, inner_b, outer_b);
        mesh.add_triangle(inner_a, outer_b, outer_a);
    }

    painter.add(Shape::mesh(mesh));
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Icon {
    Prev,
    Next,
    Play,
    Pause,
    Pin,
    Collapse,
}

/// Draws the same SVG shapes the HTML uses (24×24 viewBox), scaled to `size`.
/// `rotate` is in radians (the unpinned pin is tilted 45°, like `#pin svg`).
fn paint_icon(p: &Painter, icon: Icon, center: Pos2, size: f32, color: Color32, rotate: f32) {
    let s = size / 24.0;
    let (sin, cos) = rotate.sin_cos();
    let map = |x: f32, y: f32| {
        let (dx, dy) = ((x - 12.0) * s, (y - 12.0) * s);
        pos2(
            center.x + dx * cos - dy * sin,
            center.y + dx * sin + dy * cos,
        )
    };
    let poly = |pts: &[(f32, f32)]| {
        Shape::convex_polygon(
            pts.iter().map(|&(x, y)| map(x, y)).collect(),
            color,
            Stroke::NONE,
        )
    };
    match icon {
        // "M6 5h2v14H6z" + "M20 5v14L9.5 12z"
        Icon::Prev => {
            p.add(poly(&[(6.0, 5.0), (8.0, 5.0), (8.0, 19.0), (6.0, 19.0)]));
            p.add(poly(&[(20.0, 5.0), (20.0, 19.0), (9.5, 12.0)]));
        }
        // "M16 5h2v14h-2z" + "M4 5l10.5 7L4 19z"
        Icon::Next => {
            p.add(poly(&[
                (16.0, 5.0),
                (18.0, 5.0),
                (18.0, 19.0),
                (16.0, 19.0),
            ]));
            p.add(poly(&[(4.0, 5.0), (14.5, 12.0), (4.0, 19.0)]));
        }
        // "M7 4v16l13-8z"
        Icon::Play => {
            p.add(poly(&[(7.0, 4.0), (7.0, 20.0), (20.0, 12.0)]));
        }
        // "M6 4h4v16H6zM14 4h4v16h-4z"
        Icon::Pause => {
            p.add(poly(&[(6.0, 4.0), (10.0, 4.0), (10.0, 20.0), (6.0, 20.0)]));
            p.add(poly(&[
                (14.0, 4.0),
                (18.0, 4.0),
                (18.0, 20.0),
                (14.0, 20.0),
            ]));
        }
        // Material "push_pin": cap, body, needle.
        Icon::Pin => {
            p.add(poly(&[(6.0, 2.0), (18.0, 2.0), (18.0, 4.0), (6.0, 4.0)]));
            p.add(poly(&[
                (8.0, 4.0),
                (16.0, 4.0),
                (16.0, 9.0),
                (19.0, 12.0),
                (19.0, 14.0),
                (5.0, 14.0),
                (5.0, 12.0),
                (8.0, 9.0),
            ]));
            p.add(poly(&[
                (10.97, 14.0),
                (12.97, 14.0),
                (12.97, 21.0),
                (11.97, 22.0),
                (10.97, 21.0),
            ]));
        }
        // Two arrows pointing inward ("back to the notch").
        Icon::Collapse => {
            let st = Stroke::new(1.7, color);
            for seg in [
                [(4.0, 4.0), (10.0, 10.0)],
                [(10.0, 4.5), (10.0, 10.0)],
                [(4.5, 10.0), (10.0, 10.0)],
                [(20.0, 20.0), (14.0, 14.0)],
                [(14.0, 19.5), (14.0, 14.0)],
                [(19.5, 14.0), (14.0, 14.0)],
            ] {
                p.line_segment([map(seg[0].0, seg[0].1), map(seg[1].0, seg[1].1)], st);
            }
        }
    }
}

/// `.icon`: 30px circle, `rgba(255,255,255,.16)` on hover, `scale(.92)` on press.
/// `fade` (0..=1) is the visibility of the whole controls group; the button only
/// reacts to the pointer once it is visible enough (`CHROME_LIVE_AT`).
#[allow(clippy::too_many_arguments)]
fn icon_button(
    ui: &Ui,
    rect: Rect,
    id: Id,
    icon: Icon,
    color: Color32,
    rotate: f32,
    enabled: bool,
    fade: f32,
) -> Response {
    let active = enabled && fade > CHROME_LIVE_AT;
    let resp = ui.interact(
        rect,
        id,
        if active {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    if active && resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        ui.painter().circle_filled(
            rect.center(),
            rect.width() * 0.5,
            white(0.16 * 255.0).gamma_multiply(fade),
        );
    }
    let pressed = active && resp.is_pointer_button_down_on();
    let glyph = ICON_GLYPH * if pressed { 0.92 } else { 1.0 };
    let color = if enabled {
        color
    } else {
        color.gamma_multiply(0.35)
    };
    paint_icon(
        ui.painter(),
        icon,
        rect.center() + vec2(0.0, 1.5),
        glyph,
        Color32::BLACK.gamma_multiply(0.80 * fade),
        rotate,
    );
    paint_icon(
        ui.painter(),
        icon,
        rect.center(),
        glyph,
        color.gamma_multiply(fade),
        rotate,
    );
    resp
}

/// `.play`: 34px white circle with a black glyph; `scale(1.07)` hover, `scale(.95)` press.
fn play_button(ui: &Ui, rect: Rect, id: Id, playing: bool, enabled: bool, fade: f32) -> Response {
    let active = enabled && fade > CHROME_LIVE_AT;
    let resp = ui.interact(
        rect,
        id,
        if active {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let scale = if active && resp.is_pointer_button_down_on() {
        0.95
    } else if active && resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        1.07
    } else {
        1.0
    };
    let base = if enabled { 1.0 } else { 0.43 };
    ui.painter().circle_filled(
        rect.center() + vec2(0.0, 2.0),
        rect.width() * 0.53 * scale,
        Color32::BLACK.gamma_multiply(0.45 * fade),
    );
    ui.painter().circle_filled(
        rect.center(),
        rect.width() * 0.5 * scale,
        Color32::WHITE.gamma_multiply(base * fade),
    );
    let icon = if playing { Icon::Pause } else { Icon::Play };
    paint_icon(
        ui.painter(),
        icon,
        rect.center(),
        ICON_GLYPH * scale,
        Color32::BLACK.gamma_multiply(fade),
        0.0,
    );
    resp
}

fn lyric_galley(
    painter: &Painter,
    text: &str,
    font_size: f32,
    color: Color32,
    wrap_w: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = LayoutJob::single_section(
        text.to_owned(),
        TextFormat {
            font_id: FontId::new(font_size, bold_family()),
            color,
            line_height: Some(font_size * LINE_HEIGHT_EM),
            ..Default::default()
        },
    );
    job.wrap.max_width = wrap_w;
    job.halign = Align::Center;
    painter.layout_job(job)
}

#[allow(clippy::too_many_arguments)]
fn draw_mini_player(
    ui: &mut egui::Ui,
    v_ctx: &egui::Context,
    now: Instant,
    now_playing: Option<&NowPlaying>,
    lyrics: &Loadable<Option<Lyrics>>,
    tint: Color32,
    ui_state: &mut NotchUiState,
    emitted_actions: &mut Vec<Action>,
    toggle_free_mode: &mut bool,
    toggle_pin: &mut bool,
) -> bool {
    // `now` is the frame clock: every transition advances in lockstep, and tests
    // can drive time without sleeping.
    let win_rect = ui.max_rect();
    let win_w = win_rect.width();
    let win_h = win_rect.height();
    let mut animating = false;

    // ── Hover: header / controls / progress bar and window opacity ───────────
    // `PointerGone` clears `hover_pos`, and `any_down()` can get stuck after a
    // native `StartDrag`, so only the position (plus an active seek drag) counts.
    let pointer_in = v_ctx.input(|i| i.pointer.hover_pos().is_some_and(|p| win_rect.contains(p)))
        || ui_state.seek_dragging;
    if pointer_in {
        ui_state.last_hover = Some(now);
    }
    let in_grace = ui_state
        .last_hover
        .is_some_and(|t| now.duration_since(t) < HOVER_GRACE);
    let hovered = pointer_in || in_grace;
    if in_grace && !pointer_in {
        animating = true; // keep frames coming until the grace period ends
    }
    ui_state.chrome.retarget(
        if hovered { 1.0 } else { 0.0 },
        if hovered { CHROME_IN_S } else { CHROME_OUT_S },
        now,
    );
    let chrome = ui_state.chrome.value(now);
    animating |= !ui_state.chrome.done(now);
    let live = chrome > CHROME_LIVE_AT;
    let show_chrome = chrome > CHROME_HIDDEN_AT;
    let bg_alpha = IDLE_BG_ALPHA + (1.0 - IDLE_BG_ALPHA) * chrome;

    // ── `transition: --c .8s` — ease the shown tint towards the album colour ─
    let target_tint = [tint.r() as f32, tint.g() as f32, tint.b() as f32];
    let mut shown = target_tint;
    {
        let tws = ui_state
            .tint_tw
            .get_or_insert_with(|| target_tint.map(Tween::new));
        for (c, tw) in tws.iter_mut().enumerate() {
            tw.retarget(target_tint[c], TINT_S, now);
            shown[c] = tw.value(now);
            animating |= !tw.done(now);
        }
    }
    let backdrop = Backdrop::new(win_rect, shown, bg_alpha);

    // `.win { background: linear-gradient(…); border-radius: 12px; overflow: hidden }`
    let outline = rounded_outline(win_rect, WIN_RADIUS, 8);
    fill_gradient(ui.painter(), &outline, |p| backdrop.at(p));

    // `draw_pinned_notch` gives its frame a subtle light stroke so it reads as a
    // defined card against whatever is behind it; the mini player only ever
    // painted the fill, never an edge, so its boundary looked soft/undefined —
    // especially while idle and translucent. This matches that same treatment.
    // Goes through `Shape::Path`, so unlike `fill_gradient` above it is already
    // anti-aliased by egui's own tessellator — no manual feathering needed here.
    ui.painter().add(Shape::convex_polygon(
        outline.clone(),
        Color32::TRANSPARENT,
        Stroke::new(1.0, white(0.16 * 255.0)),
    ));

    // Grid rows: tall windows reserve header/bar space smoothly on hover;
    // short windows keep the lyrics full-height and float header + controls as
    // a dark-scrimmed overlay on top so lyrics remain visible behind them.
    let tall_window = win_h > HIDE_HEADER_AT_H;
    let show_header = tall_window || show_chrome;
    let show_times = win_w > HIDE_TIMES_AT_W;
    let full_header_h = if show_header { HEADER_H } else { 0.0 };
    let full_bar_h = if tall_window { BAR_H } else { BAR_H_COMPACT };
    let header_h = if tall_window { full_header_h * chrome } else { 0.0 };
    let bar_h = if tall_window { full_bar_h * chrome } else { 0.0 };
    let idle_pad_y = if tall_window { 6.0 * (1.0 - chrome) } else { 6.0 };
    let stage_h = (win_h - header_h - bar_h - idle_pad_y * 2.0).max(24.0);

    let header_rect = Rect::from_min_size(win_rect.min, vec2(win_w, full_header_h));
    let stage_rect = Rect::from_min_size(
        pos2(win_rect.min.x, win_rect.min.y + header_h + idle_pad_y),
        vec2(win_w, stage_h),
    );
    let bar_rect = Rect::from_min_size(
        pos2(win_rect.min.x, win_rect.max.y - full_bar_h),
        vec2(win_w, full_bar_h),
    );

    // When idle (`!live`) or without a header, dragging the stage moves the window.
    if !show_header || !live {
        let drag_resp = ui.interact(stage_rect, Id::new("mini-stage-drag"), Sense::drag());
        if drag_resp.drag_started() {
            v_ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }
    }
    // Always draw the lyrics stage so lyrics remain visible behind the overlay.
    animating |= draw_lyrics_stage(
        ui,
        stage_rect,
        now,
        now_playing,
        lyrics,
        ui_state,
        emitted_actions,
    );

    // ── Row 1: header overlay (drawn after scrim so title & buttons sit on top) ─
    if show_header {
        let header_btn_step = 24.0;
        let btn = |i: f32| {
            Rect::from_center_size(
                pos2(
                    header_rect.max.x - 4.0 - header_btn_step * 0.5 - i * header_btn_step,
                    header_rect.center().y,
                ),
                vec2(header_btn_step, ICON_BTN),
            )
        };
        let lang_rect = btn(5.0);
        let trans_rect = btn(4.0);
        let dec_rect = btn(3.0);
        let inc_rect = btn(2.0);
        let pin_rect = btn(1.0);
        let collapse_rect = btn(0.0);

        let drag_right = if live {
            lang_rect.min.x
        } else {
            header_rect.max.x
        };
        let drag_rect = Rect::from_min_max(header_rect.min, pos2(drag_right, header_rect.max.y));
        let drag_resp = ui.interact(drag_rect, Id::new("mini-header-drag"), Sense::drag());
        if drag_resp.drag_started() {
            v_ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }

        if show_chrome {
            let title = now_playing.map(|n| n.title.as_str()).unwrap_or("Spotifast");
            let artist = now_playing
                .map(|n| {
                    n.artists
                        .iter()
                        .map(|a| a.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            let meta_color = white(0.88 * 255.0).gamma_multiply(chrome);
            let mut job = LayoutJob::default();
            job.append(
                title,
                0.0,
                TextFormat {
                    font_id: FontId::new(12.0, bold_family()),
                    color: meta_color,
                    ..Default::default()
                },
            );
            if !artist.is_empty() {
                job.append(
                    &format!(" · {artist}"),
                    0.0,
                    TextFormat {
                        font_id: FontId::proportional(12.0),
                        color: meta_color,
                        ..Default::default()
                    },
                );
            }
            job.wrap = TextWrapping::truncate_at_width(
                (lang_rect.min.x - header_rect.min.x - 18.0).max(20.0),
            );
            let galley = ui.painter().layout_job(job);
            let text_pos = pos2(
                header_rect.min.x + 12.0,
                header_rect.center().y - galley.size().y * 0.5,
            );
            ui.painter().galley_with_override_text_color(
                text_pos + vec2(0.0, 1.5),
                galley.clone(),
                Color32::BLACK.gamma_multiply(0.80 * chrome),
            );
            ui.painter().galley(text_pos, galley, meta_color);

            let lang_label = ui_state.translate_lang.to_ascii_uppercase();
            if header_text_button_colored(
                ui,
                lang_rect,
                Id::new("mini-translate-lang"),
                &lang_label,
                white(220.0),
                chrome,
            )
            .on_hover_text("Cambiar idioma de traducción (ES / EN / NL / PT / FR / DE / IT / JA)")
            .clicked()
            {
                let cur_idx = TRANSLATE_LANGS
                    .iter()
                    .position(|&l| l == ui_state.translate_lang)
                    .unwrap_or(0);
                ui_state.translate_lang =
                    TRANSLATE_LANGS[(cur_idx + 1) % TRANSLATE_LANGS.len()].to_string();
                ui_state.translated_uri = None;
                ui_state.translated_lines = None;
                ui_state.translate_in_flight = None;
                ui_state.translate_error = None;
                ui_state.cached_max_chars = 0;
            }

            let (trans_glyph, trans_color) = if ui_state.translate_error.is_some() {
                ("T!", Color32::from_rgb(255, 110, 90))
            } else if ui_state.translate_in_flight.is_some() {
                ("…", Color32::from_rgb(255, 200, 80))
            } else if ui_state.translate_enabled {
                ("T", SPOTIFY_GREEN)
            } else {
                ("T", white(220.0))
            };
            let trans_tip = if let Some(err) = &ui_state.translate_error {
                err.as_str()
            } else if ui_state.translate_in_flight.is_some() {
                "Traduciendo con Groq…"
            } else if ui_state.translate_enabled {
                "Traducción IA (Groq) activa — clic para ver original"
            } else {
                "Traducir letra con Groq (GROQ_API_KEY)"
            };
            let trans_resp = header_text_button_colored(
                ui,
                trans_rect,
                Id::new("mini-translate"),
                trans_glyph,
                trans_color,
                chrome,
            )
            .on_hover_text(trans_tip);
            if trans_resp.secondary_clicked() {
                ui_state.show_key_input = !ui_state.show_key_input;
            }
            if trans_resp.clicked() {
                if resolve_groq_api_key(&ui_state.groq_key_file).is_none() {
                    ui_state.show_key_input = true;
                    ui_state.translate_enabled = true;
                    ui_state.translate_error = None;
                } else {
                    ui_state.translate_enabled = !ui_state.translate_enabled;
                    ui_state.translate_error = None;
                    ui_state.cached_max_chars = 0;
                }
            }

            if header_text_button(ui, dec_rect, Id::new("mini-font-dec"), "−", chrome)
                .on_hover_text("Reducir tamaño de letra")
                .clicked()
            {
                ui_state.font_scale =
                    (ui_state.font_scale - FONT_SCALE_STEP).clamp(FONT_SCALE_MIN, FONT_SCALE_MAX);
            }
            if header_text_button(ui, inc_rect, Id::new("mini-font-inc"), "+", chrome)
                .on_hover_text("Aumentar tamaño de letra")
                .clicked()
            {
                ui_state.font_scale =
                    (ui_state.font_scale + FONT_SCALE_STEP).clamp(FONT_SCALE_MIN, FONT_SCALE_MAX);
            }

            let pinned = ui_state.always_on_top;
            let (pin_color, pin_rot) = if pinned {
                (SPOTIFY_GREEN, 0.0)
            } else {
                (white(0.75 * 255.0), 45.0_f32.to_radians())
            };
            let pin_resp = icon_button(
                ui,
                pin_rect,
                Id::new("mini-pin"),
                Icon::Pin,
                pin_color,
                pin_rot,
                true,
                chrome,
            )
            .on_hover_text(if pinned {
                "Fijada siempre encima (clic para soltar)"
            } else {
                "Fijar siempre encima"
            });
            if pin_resp.clicked() {
                *toggle_pin = true;
            }
            if icon_button(
                ui,
                collapse_rect,
                Id::new("mini-collapse"),
                Icon::Collapse,
                white(230.0),
                0.0,
                true,
                chrome,
            )
            .on_hover_text("Volver a la muesca fija arriba")
            .clicked()
            {
                *toggle_free_mode = true;
            }
        }
    }

    // Inline Groq API key prompt when requested (missing key or right-click on T)
    if ui_state.show_key_input {
        let prompt_rect = Rect::from_min_size(
            pos2(win_rect.min.x + 10.0, header_rect.max.y + 4.0),
            vec2((win_w - 20.0).max(120.0), 30.0),
        );
        ui.painter().rect_filled(
            prompt_rect,
            CornerRadius::same(8),
            Color32::from_rgba_unmultiplied(15, 16, 20, 235),
        );
        let mut p_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(prompt_rect.shrink2(vec2(6.0, 3.0)))
                .layout(Layout::left_to_right(Align::Center)),
        );
        let save_w = 54.0;
        let close_w = 22.0;
        let edit_w = (p_ui.available_width() - save_w - close_w - 12.0).max(50.0);
        let edit_resp = p_ui.add_sized(
            vec2(edit_w, 22.0),
            egui::TextEdit::singleline(&mut ui_state.key_draft)
                .password(true)
                .hint_text("Pega GROQ_API_KEY (gsk_...)"),
        );
        let enter_pressed =
            edit_resp.lost_focus() && p_ui.input(|i| i.key_pressed(egui::Key::Enter));
        if (p_ui.button("OK").clicked() || enter_pressed)
            && !ui_state.key_draft.trim().is_empty()
        {
            let key_to_save = ui_state.key_draft.trim().to_string();
            let path = ui_state.groq_key_file.clone();
            std::thread::spawn(move || {
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = std::fs::write(path, key_to_save);
            });
            ui_state.show_key_input = false;
            ui_state.translate_enabled = true;
            ui_state.translate_error = None;
            ui_state.translated_uri = None;
            ui_state.translate_in_flight = None;
            ui_state.cached_max_chars = 0;
        }
        if p_ui.button("✕").clicked() {
            ui_state.show_key_input = false;
        }
    }

    // ── Row 3: controls bar (`.bar`: transparent, no backing) ────────────────
    let position_ms = now_playing.map(|n| n.position_ms).unwrap_or(0);
    let duration_ms = now_playing.map(|n| n.duration_ms).unwrap_or(0);
    let is_playing = now_playing.is_some_and(|n| n.playing);
    let can_control = now_playing.is_some_and(|n| n.can_control);
    let progress = if duration_ms > 0 {
        (position_ms as f32 / duration_ms as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };

    if show_chrome {
        // `.bar { padding: 0 12px 3px }`
        let bar_inner = Rect::from_min_max(
            pos2(bar_rect.min.x + 12.0, bar_rect.min.y),
            pos2(bar_rect.max.x - 12.0, bar_rect.max.y - 3.0),
        );
        let cy = bar_inner.center().y;
        if show_times {
            // `.t { font-size: 11px; opacity: .7 }`
            let time_color = white(0.78 * 255.0).gamma_multiply(chrome);
            let shadow_color = Color32::BLACK.gamma_multiply(0.80 * chrome);
            let cur_str = format_ms(position_ms);
            let dur_str = format_ms(duration_ms);
            ui.painter().text(
                pos2(bar_inner.min.x, cy + 1.0),
                egui::Align2::LEFT_CENTER,
                &cur_str,
                FontId::proportional(11.0),
                shadow_color,
            );
            ui.painter().text(
                pos2(bar_inner.min.x, cy),
                egui::Align2::LEFT_CENTER,
                cur_str,
                FontId::proportional(11.0),
                time_color,
            );
            ui.painter().text(
                pos2(bar_inner.max.x, cy + 1.0),
                egui::Align2::RIGHT_CENTER,
                &dur_str,
                FontId::proportional(11.0),
                shadow_color,
            );
            ui.painter().text(
                pos2(bar_inner.max.x, cy),
                egui::Align2::RIGHT_CENTER,
                dur_str,
                FontId::proportional(11.0),
                time_color,
            );
        }

        // `.ctrl { gap: 6px }` → prev(30) · play(34) · next(30), centred.
        let cx = bar_inner.center().x;
        let side = PLAY_BTN * 0.5 + CTRL_GAP + ICON_BTN * 0.5;
        let rect_at = |x: f32, d: f32| Rect::from_center_size(pos2(x, cy), vec2(d, d));
        if icon_button(
            ui,
            rect_at(cx - side, ICON_BTN),
            Id::new("mini-prev"),
            Icon::Prev,
            Color32::WHITE,
            0.0,
            can_control,
            chrome,
        )
        .clicked()
        {
            emitted_actions.push(Action::Previous);
        }
        if play_button(
            ui,
            rect_at(cx, PLAY_BTN),
            Id::new("mini-play"),
            is_playing,
            can_control,
            chrome,
        )
        .clicked()
        {
            emitted_actions.push(Action::TogglePlay);
        }
        if icon_button(
            ui,
            rect_at(cx + side, ICON_BTN),
            Id::new("mini-next"),
            Icon::Next,
            Color32::WHITE,
            0.0,
            can_control,
            chrome,
        )
        .clicked()
        {
            emitted_actions.push(Action::Next);
        }
    }

    // ── `.seek`: 3px track flush with the bottom edge, full width, clipped by the
    //    window's rounded corners (that is what `overflow: hidden` does in CSS). ──
    let seek_hit = Rect::from_min_max(
        pos2(win_rect.min.x, win_rect.max.y - SEEK_HIT_H),
        pos2(win_rect.max.x - 14.0, win_rect.max.y), // keep the resize grip reachable
    );
    let seek_resp = ui.interact(seek_hit, Id::new("mini-seek-bar"), Sense::click_and_drag());
    ui_state.seek_dragging = seek_resp.dragged();
    let active_seek = live && (seek_resp.hovered() || seek_resp.dragged());
    if show_chrome {
        let track = Rect::from_min_max(
            pos2(win_rect.min.x, win_rect.max.y - SEEK_TRACK_H),
            win_rect.max,
        );
        let fill_x = win_rect.min.x + win_w * progress;
        let fill_color = if active_seek {
            SPOTIFY_GREEN
        } else {
            Color32::WHITE
        };
        let painter = ui.painter();
        let track_poly = clip_poly(&outline, track);
        if track_poly.len() >= 3 {
            painter.add(Shape::convex_polygon(
                track_poly,
                white(0.25 * 255.0).gamma_multiply(chrome),
                Stroke::NONE,
            ));
        }
        if progress > 0.0 {
            let fill_rect = Rect::from_min_max(track.min, pos2(fill_x, track.max.y));
            let fill_poly = clip_poly(&outline, fill_rect);
            if fill_poly.len() >= 3 {
                painter.add(Shape::convex_polygon(
                    fill_poly,
                    fill_color.gamma_multiply(chrome),
                    Stroke::NONE,
                ));
            }
        }
        if active_seek && duration_ms > 0 {
            // `.seek:hover::-webkit-slider-thumb { 12px white circle }`
            painter.circle_filled(
                pos2(
                    fill_x.clamp(win_rect.min.x + 6.0, win_rect.max.x - 6.0),
                    win_rect.max.y - 1.5,
                ),
                6.0,
                Color32::WHITE.gamma_multiply(chrome),
            );
        }
    }
    if live
        && can_control
        && duration_ms > 0
        && (seek_resp.clicked() || seek_resp.dragged())
        && let Some(pointer) = seek_resp.interact_pointer_pos()
    {
        let frac = ((pointer.x - win_rect.min.x) / win_w.max(1.0)).clamp(0.0, 1.0);
        emitted_actions.push(Action::Seek((duration_ms as f32 * frac).round() as u32));
    }

    // Bottom-right resize grip (needed because the window is frameless). It stays
    // active even while hidden, so resizing always works; it is only painted
    // together with the rest of the controls.
    let grip_rect = Rect::from_min_size(
        pos2(win_rect.max.x - 14.0, win_rect.max.y - 14.0),
        vec2(14.0, 14.0),
    );
    let grip_resp = ui.interact(grip_rect, Id::new("mini-resize-grip"), Sense::drag());
    if grip_resp.hovered() || grip_resp.dragged() {
        v_ctx.set_cursor_icon(CursorIcon::ResizeNwSe);
    }
    if grip_resp.drag_started() {
        v_ctx.send_viewport_cmd(ViewportCommand::BeginResize(ResizeDirection::SouthEast));
    }
    if show_chrome {
        let grip_color = if grip_resp.hovered() {
            white(175.0)
        } else {
            white(75.0)
        }
        .gamma_multiply(chrome);
        let p = ui.painter();
        p.line_segment(
            [
                pos2(grip_rect.max.x - 9.0, grip_rect.max.y - 2.0),
                pos2(grip_rect.max.x - 2.0, grip_rect.max.y - 9.0),
            ],
            Stroke::new(1.2, grip_color),
        );
        p.line_segment(
            [
                pos2(grip_rect.max.x - 5.0, grip_rect.max.y - 2.0),
                pos2(grip_rect.max.x - 2.0, grip_rect.max.y - 5.0),
            ],
            Stroke::new(1.2, grip_color),
        );
    }

    animating
}

fn draw_lyrics_stage(
    ui: &mut egui::Ui,
    stage_rect: Rect,
    now: Instant,
    now_playing: Option<&NowPlaying>,
    lyrics: &Loadable<Option<Lyrics>>,
    ui_state: &mut NotchUiState,
    emitted_actions: &mut Vec<Action>,
) -> bool {
    let stage_w = stage_rect.width();
    let stage_h = stage_rect.height();
    let cur_max = max_chars(stage_w, stage_h, ui_state.font_scale);
    let cur_uri = now_playing.map(|n| n.uri.clone());

    let (synced, raw_lines): (bool, &[Line]) = match lyrics {
        Loadable::Loaded(Some(l)) if !now_playing.is_some_and(|n| n.is_episode) => {
            (l.synced, &l.lines)
        }
        _ => (false, &[]),
    };

    // Poll background Groq translation result (if any).
    let mut translation_arrived = false;
    if let Ok(mut slot) = ui_state.translate_rx.try_lock()
        && let Some((done_uri, res)) = slot.take()
    {
        if ui_state.translate_in_flight.as_deref() == Some(done_uri.as_str()) {
            ui_state.translate_in_flight = None;
        }
        if cur_uri.as_deref() == Some(done_uri.as_str()) {
            match res {
                Ok(lines) => {
                    ui_state.translated_uri = Some(done_uri);
                    ui_state.translated_lines = Some(lines);
                    ui_state.translate_error = None;
                    translation_arrived = true;
                }
                Err(err) => {
                    ui_state.translate_error = Some(err);
                }
            }
        }
    }

    // Trigger background translation (disk cache first, then Groq) once per track+lang.
    if ui_state.translate_enabled
        && !raw_lines.is_empty()
        && let Some(uri) = cur_uri.as_ref()
        && ui_state.translated_uri.as_ref() != Some(uri)
        && ui_state.translate_in_flight.as_ref() != Some(uri)
        && ui_state.translate_error.is_none()
    {
        let target_lang = ui_state.translate_lang.clone();
        let cache_path =
            translation_cache_path(&ui_state.lyrics_cache_dir, uri, &target_lang);
        let key_file = ui_state.groq_key_file.clone();
        let draft_key = ui_state.key_draft.trim().to_string();
        let source_lines: Vec<String> = raw_lines.iter().map(|l| l.text.clone()).collect();
        let uri_clone = uri.clone();
        let rx = Arc::clone(&ui_state.translate_rx);
        let ctx_wake = ui.ctx().clone();
        ui_state.translate_in_flight = Some(uri.clone());
        std::thread::spawn(move || {
            let api_key = resolve_groq_api_key(&key_file).or_else(|| {
                (!draft_key.is_empty()).then_some(draft_key)
            });
            let res = if let Some(cached) = load_cached_translation(&cache_path, source_lines.len())
            {
                Ok(cached)
            } else if let Some(key) = api_key {
                let tr = translate_lines_groq(&key, &source_lines, &target_lang);
                if let Ok(ref lines) = tr {
                    save_cached_translation(&cache_path, lines);
                }
                tr
            } else {
                Err("Falta GROQ_API_KEY (clic en T para pegarla)".to_string())
            };
            if let Ok(mut slot) = rx.lock() {
                *slot = Some((uri_clone, res));
            }
            ctx_wake.request_repaint();
        });
    }

    let needs_rebuild = translation_arrived
        || ui_state.cached_uri != cur_uri
        || ui_state.cached_max_chars != cur_max
        || ui_state.cached_synced != synced
        || (ui_state.chunks.is_empty() && !raw_lines.is_empty());

    let mut snap = false;
    if needs_rebuild {
        let owned_lines: Option<Vec<Line>> = if ui_state.translate_enabled
            && cur_uri.is_some()
            && ui_state.translated_uri == cur_uri
            && let Some(tr) = &ui_state.translated_lines
            && tr.len() == raw_lines.len()
        {
            Some(
                raw_lines
                    .iter()
                    .zip(tr.iter())
                    .map(|(orig, translated)| Line {
                        at_ms: orig.at_ms,
                        text: translated.clone(),
                    })
                    .collect(),
            )
        } else {
            None
        };
        let active_lines = owned_lines.as_deref().unwrap_or(raw_lines);
        ui_state.cached_uri = cur_uri;
        ui_state.cached_max_chars = cur_max;
        ui_state.cached_synced = synced;
        ui_state.chunks = build_chunks(active_lines, cur_max);
        ui_state.slots_key = None;
        ui_state.last_active_idx = -2;
        snap = true;
    }
    // Resizing the window must follow the pointer, not ease towards it.
    if (ui_state.last_stage_h - stage_h).abs() > 1.0
        || (ui_state.last_stage_w - stage_w).abs() > 1.0
    {
        ui_state.last_stage_h = stage_h;
        ui_state.last_stage_w = stage_w;
        snap = true;
    }

    let mut stage_ui = ui.new_child(egui::UiBuilder::new().max_rect(stage_rect));
    stage_ui.set_clip_rect(stage_rect);
    let stage_painter = stage_ui.painter().with_clip_rect(stage_rect);

    // `.empty`: centred message, 700 weight, 5cqw clamped to 13–22px, 70 % opacity.
    if ui_state.chunks.is_empty() {
        let msg = match lyrics {
            Loadable::Loading => "Buscando letra…",
            _ => "Esta canción no tiene letra sincronizada.",
        };
        let empty_fs = (stage_w * 0.05).clamp(13.0, 22.0);
        stage_painter.text(
            stage_rect.center(),
            egui::Align2::CENTER_CENTER,
            msg,
            FontId::new(empty_fs, bold_family()),
            white(0.7 * 255.0),
        );
        return false;
    }

    let position_ms = now_playing.map(|n| n.position_ms).unwrap_or(0);
    let active_idx = if synced {
        active_chunk_index(&ui_state.chunks, position_ms)
    } else {
        0
    };
    if (active_idx - ui_state.last_active_idx).abs() > 2 {
        snap = true;
    }
    ui_state.last_active_idx = active_idx;

    let n = ui_state.chunks.len();
    if ui_state.line_alpha.len() != n {
        ui_state.line_alpha = vec![Tween::new(ALPHA_FUTURE); n];
        ui_state.line_scale = vec![Tween::new(INACTIVE_SCALE); n];
        snap = true;
    }

    // `.ln` geometry. `.reel { padding: 0 5cqw }`
    let font_size = lyric_font_size(stage_w, stage_h, ui_state.font_scale);
    let pad_x = (stage_w * 0.05).max(8.0);
    let wrap_w = (stage_w - pad_x * 2.0).max(40.0);
    let line_pad = font_size * LINE_PAD_EM;
    // `FADE_TOP`/`FADE_BOTTOM` are sized for the ~350px default stage; scaled
    // by stage height instead of used as fixed pixels, so a short window
    // doesn't lose most of its height to the fade band (the ratios below land
    // on ~`FADE_TOP`/`FADE_BOTTOM` exactly at the default size, and shrink
    // from there).
    let fade_top = (stage_h * 0.03).clamp(3.0, FADE_TOP);
    let fade_bottom = (stage_h * 0.16).clamp(6.0, FADE_BOTTOM);

    // Pass 1: slot of every line at full size (like the DOM: `transform: scale`
    // does not change layout, so a dimmed line still reserves its full height).
    // Only recomputed when the font size / wrap width / chunks change.
    let slots_key = (font_size.to_bits(), wrap_w.to_bits());
    if ui_state.slots_key != Some(slots_key) || ui_state.slots.len() != n {
        ui_state.slots.clear();
        let mut cursor_y = 0.0_f32;
        for ch in &ui_state.chunks {
            let g = lyric_galley(&stage_painter, &ch.text, font_size, Color32::WHITE, wrap_w);
            let h = g.size().y + line_pad * 2.0;
            ui_state.slots.push((cursor_y, h));
            cursor_y += h;
        }
        ui_state.slots_key = Some(slots_key);
        snap = true; // layout changed: jump instead of scrolling to the new offsets
    }

    // The active line always sits near the TOP of the stage. Nothing before it
    // is ever drawn (see the loop bounds in pass 2 below), and whatever room is
    // left underneath is exactly what decides, frame by frame, whether the next
    // line(s) fit — instead of shrinking the active line's font to make them fit.
    let top_anchor = (stage_h * 0.04).max(8.0);
    let target_y = if active_idx >= 0 && (active_idx as usize) < n {
        let (top_y, _line_h) = ui_state.slots[active_idx as usize];
        top_anchor - top_y
    } else {
        top_anchor
    };

    // `.reel { transition: transform .5s cubic-bezier(.2,.8,.2,1) }`
    if snap || !ui_state.scroll_initialized {
        ui_state.scroll_tw.snap(target_y);
        ui_state.scroll_initialized = true;
    } else if (target_y - ui_state.scroll_tw.to).abs() > 0.5 {
        ui_state.scroll_tw.retarget(target_y, SCROLL_S, now);
    }
    let scroll_y = ui_state.scroll_tw.value(now);
    let mut animating = !ui_state.scroll_tw.done(now);
    let can_seek = synced && now_playing.is_some_and(|nw| nw.can_control);

    // Pass 2: animate and paint the active line plus however many upcoming
    // ones actually fit in what's left of the stage — not a fixed count.
    // `ui_state.slots` already holds each chunk's real, full-size height
    // (pass 1 above), so we walk forward from the active line accumulating
    // real heights and stop once we'd overflow the stage. The active line is
    // always included even if it alone doesn't fully fit (better to show it
    // dimmed at the edges than to show nothing); `MAX_FUTURE_LINES` is only a
    // safety ceiling for very tall windows. Nothing before the active line is
    // ever drawn — there is no "previous lyric" state any more.
    let lo = active_idx.max(0) as usize;
    let mut hi = lo;
    if lo < n {
        let active_top = ui_state.slots[lo].0;
        let budget = (stage_h - top_anchor).max(0.0);
        let hard_cap = (lo as isize + 1 + MAX_FUTURE_LINES).clamp(0, n as isize) as usize;
        for i in lo..hard_cap {
            let (offset_y, slot_h) = ui_state.slots[i];
            let rel_bottom = offset_y - active_top + slot_h;
            if i == lo || rel_bottom <= budget {
                hi = i + 1;
            } else {
                break;
            }
        }
    }
    for i in lo..hi {
        let (offset_y, slot_h) = ui_state.slots[i];
        let y = stage_rect.min.y + scroll_y + offset_y;
        let is_active = i as isize == active_idx;

        let mut target_alpha = if is_active { ALPHA_ACTIVE } else { ALPHA_FUTURE };
        let target_scale = if is_active { 1.0 } else { INACTIVE_SCALE };

        let visible = !(y + slot_h < stage_rect.min.y - 20.0 || y > stage_rect.max.y + 20.0);
        if !visible {
            ui_state.line_alpha[i].snap(target_alpha);
            ui_state.line_scale[i].snap(target_scale);
            continue;
        }

        if can_seek {
            let line_rect = Rect::from_min_size(pos2(stage_rect.min.x, y), vec2(stage_w, slot_h));
            let resp =
                stage_ui.interact(line_rect, Id::new(("mini-lyric-line", i)), Sense::click());
            if resp.hovered() {
                stage_ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                // `.ln:hover { opacity: .6 }` — only for the upcoming line(s).
                if !is_active {
                    target_alpha = ALPHA_HOVER;
                }
            }
            if resp.clicked() {
                emitted_actions.push(Action::Seek(ui_state.chunks[i].at_ms));
            }
        }

        if snap {
            ui_state.line_alpha[i].snap(target_alpha);
            ui_state.line_scale[i].snap(target_scale);
        } else {
            ui_state.line_alpha[i].retarget(target_alpha, LINE_S, now);
            ui_state.line_scale[i].retarget(target_scale, LINE_S, now);
        }
        animating |= !ui_state.line_alpha[i].done(now) || !ui_state.line_scale[i].done(now);

        let alpha = ui_state.line_alpha[i].value(now);
        let s = ui_state.line_scale[i].value(now);
        // Quantising the size to 0.25 px keeps the galley cache hot during the
        // scale transition instead of laying the text out again every frame.
        let fs = ((font_size * s) * 4.0).round() / 4.0;
        let s_q = fs / font_size;

        // `transform: scale(s)`: lay the text out at s·font with s·wrap so the
        // wrapping is identical to the full-size layout, then centre it in the
        // slot. The galley is always white; opacity is applied when painting, so
        // alpha changes never invalidate the cached layout.
        let galley = lyric_galley(
            &stage_painter,
            &ui_state.chunks[i].text,
            fs,
            Color32::WHITE,
            wrap_w * s_q,
        );
        let gh = galley.size().y;
        let text_y = y + (slot_h - gh) * 0.5;

        // `mask-image`: `fade_top`/`fade_bottom` px at each edge, applied to
        // the opacity of the line (sampled at its top, middle and bottom).
        let (edge_top, edge_bottom) = (stage_rect.min.y, stage_rect.max.y);
        let mask = (edge_mask(text_y, edge_top, edge_bottom, fade_top, fade_bottom)
            + edge_mask(text_y + gh * 0.5, edge_top, edge_bottom, fade_top, fade_bottom)
            + edge_mask(text_y + gh, edge_top, edge_bottom, fade_top, fade_bottom))
            / 3.0;
        if mask <= 0.001 {
            continue;
        }

        let shadow_alpha = (alpha * mask * 0.65).round().clamp(0.0, 255.0) as u8;
        if shadow_alpha > 0 {
            stage_painter.galley_with_override_text_color(
                pos2(stage_rect.center().x, text_y + 1.0),
                galley.clone(),
                Color32::from_rgba_unmultiplied(0, 0, 0, shadow_alpha),
            );
        }
        stage_painter.galley_with_override_text_color(
            pos2(stage_rect.center().x, text_y),
            galley,
            white(alpha * mask),
        );
    }

    animating
}

fn header_text_button(
    ui: &mut egui::Ui,
    rect: Rect,
    id: Id,
    glyph: &str,
    chrome: f32,
) -> egui::Response {
    header_text_button_colored(ui, rect, id, glyph, white(220.0), chrome)
}

fn header_text_button_colored(
    ui: &mut egui::Ui,
    rect: Rect,
    id: Id,
    glyph: &str,
    color: Color32,
    chrome: f32,
) -> egui::Response {
    let sense = if chrome > CHROME_LIVE_AT {
        Sense::click()
    } else {
        Sense::hover()
    };
    let resp = ui.interact(rect, id, sense);
    if resp.hovered() && chrome > CHROME_LIVE_AT {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        ui.painter().circle_filled(
            rect.center(),
            rect.width() * 0.45,
            white(0.16 * 255.0).gamma_multiply(chrome),
        );
    }
    ui.painter().text(
        rect.center() + vec2(0.0, 1.5),
        egui::Align2::CENTER_CENTER,
        glyph,
        FontId::new(15.0, bold_family()),
        Color32::BLACK.gamma_multiply(0.80 * chrome),
    );
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        glyph,
        FontId::new(15.0, bold_family()),
        color.gamma_multiply(chrome),
    );
    resp
}

#[derive(serde::Deserialize)]
struct GroqResponse {
    choices: Vec<GroqChoice>,
}

#[derive(serde::Deserialize)]
struct GroqChoice {
    message: GroqMessage,
}

#[derive(serde::Deserialize)]
struct GroqMessage {
    content: String,
}

#[derive(serde::Deserialize)]
struct TranslationOutput {
    lines: Vec<String>,
}

#[derive(serde::Deserialize)]
struct GroqModelsResponse {
    data: Vec<GroqModelEntry>,
}

#[derive(serde::Deserialize)]
struct GroqModelEntry {
    id: String,
    #[serde(default = "default_true")]
    active: bool,
}

fn default_true() -> bool {
    true
}

fn fetch_groq_chat_models(client: &reqwest::blocking::Client, api_key: &str) -> Vec<String> {
    let Ok(resp) = client
        .get(GROQ_MODELS_ENDPOINT)
        .bearer_auth(api_key)
        .send()
    else {
        return Vec::new();
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let Ok(parsed) = resp.json::<GroqModelsResponse>() else {
        return Vec::new();
    };
    parsed
        .data
        .into_iter()
        .filter(|m| {
            let id = m.id.to_ascii_lowercase();
            m.active
                && !id.contains("whisper")
                && !id.contains("guard")
                && !id.contains("safety")
                && !id.contains("orpheus")
                && !id.contains("tts")
                && !id.contains("playai")
        })
        .map(|m| m.id)
        .collect()
}

/// Translates synced lyric lines in one batch using Groq's OpenAI-compatible API.
/// Falls back to querying `/openai/v1/models` if preset models return 404. Never logs credentials.
pub fn translate_lines_groq(
    api_key: &str,
    lines: &[String],
    target_lang: &str,
) -> Result<Vec<String>, String> {
    if lines.is_empty() {
        return Ok(Vec::new());
    }
    let non_empty: Vec<(usize, &str)> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, l)| {
            let t = l.trim();
            (!t.is_empty()).then_some((i, t))
        })
        .collect();
    if non_empty.is_empty() {
        return Ok(lines.to_vec());
    }
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(25))
        .build()
        .map_err(|e| format!("Error creando cliente HTTP: {e}"))?;

    let mut result = vec![String::new(); lines.len()];
    for batch in non_empty.chunks(25) {
        let translated = translate_batch_groq(&client, api_key, batch, target_lang)?;
        for ((orig_idx, _), text) in batch.iter().zip(translated.into_iter()) {
            result[*orig_idx] = text;
        }
    }
    Ok(result)
}

fn translate_batch_groq(
    client: &reqwest::blocking::Client,
    api_key: &str,
    batch: &[(usize, &str)],
    target_lang: &str,
) -> Result<Vec<String>, String> {
    let numbered: Vec<String> = batch
        .iter()
        .enumerate()
        .map(|(i, (_, text))| format!("{i}: {text}"))
        .collect();
    let prompt = format!(
        "Traduce estas {n} líneas de canción al idioma '{target_lang}', adaptando modismos y jerga de forma natural.\n\
         Responde SOLO con un objeto JSON válido {{\"lines\": [...]}} con exactamente {n} strings en el mismo orden. No fusiones ni omitas líneas.\n\n{body}",
        n = batch.len(),
        body = numbered.join("\n"),
    );

    let mut candidates: Vec<String> = GROQ_MODELS.iter().map(|s| (*s).to_string()).collect();
    let mut fetched_live = false;
    let mut last_err = String::new();
    let mut idx = 0;

    while idx < candidates.len() {
        let model = &candidates[idx];
        idx += 1;
        let mut req_body = serde_json::json!({
            "model": model,
            "temperature": 0.2,
            "max_tokens": 4096,
            "messages": [
                {
                    "role": "system",
                    "content": "Eres un traductor de letras de canciones. Responde únicamente con JSON válido {\"lines\": [...]} sin markdown ni texto adicional."
                },
                { "role": "user", "content": prompt }
            ]
        });
        if model.contains("gpt-oss") {
            req_body["reasoning_effort"] = serde_json::json!("low");
        }
        let resp = client
            .post(GROQ_ENDPOINT)
            .bearer_auth(api_key)
            .json(&req_body)
            .send()
            .map_err(|e| format!("Error de red con Groq: {e}"))?;
        let status = resp.status();
        if status.as_u16() == 429 {
            return Err("Groq rate-limit (429): intenta en unos segundos".to_string());
        }
        if status.as_u16() == 401 {
            return Err("GROQ_API_KEY inválida (401)".to_string());
        }
        if status.as_u16() == 404 {
            let body = resp.text().unwrap_or_default();
            last_err = format!("404 ({model}): {}", body.chars().take(120).collect::<String>());
            if !fetched_live && idx >= candidates.len() {
                fetched_live = true;
                for live_id in fetch_groq_chat_models(client, api_key) {
                    if !candidates.contains(&live_id) {
                        candidates.push(live_id);
                    }
                }
            }
            continue;
        }
        if !status.is_success() {
            let body = resp.text().unwrap_or_default();
            last_err = format!(
                "Groq HTTP {} ({model}): {}",
                status.as_u16(),
                body.chars().take(120).collect::<String>()
            );
            continue;
        }
        let parsed_resp: GroqResponse = match resp.json() {
            Ok(r) => r,
            Err(e) => {
                last_err = format!("Respuesta inválida ({model}): {e}");
                continue;
            }
        };
        let content = parsed_resp
            .choices
            .first()
            .map(|c| c.message.content.as_str())
            .unwrap_or_default();
        let json_slice = extract_json_object(content);
        let out: TranslationOutput = match serde_json::from_str(json_slice) {
            Ok(o) => o,
            Err(e) => {
                last_err = format!("JSON inválido ({model}): {e}");
                continue;
            }
        };
        if out.lines.len() != batch.len() {
            last_err = format!(
                "{model} devolvió {} líneas en lugar de {}",
                out.lines.len(),
                batch.len()
            );
            continue;
        }
        return Ok(out.lines);
    }
    Err(last_err)
}

fn extract_json_object(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}'))
        && start <= end
    {
        return &trimmed[start..=end];
    }
    trimmed
}

fn resolve_groq_api_key(key_file: &std::path::Path) -> Option<String> {
    std::env::var("GROQ_API_KEY")
        .or_else(|_| std::env::var("SPOTIFAST_GROQ_API_KEY"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::fs::read_to_string(key_file)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
}

fn translation_cache_path(
    lyrics_cache_dir: &std::path::Path,
    uri: &str,
    lang: &str,
) -> std::path::PathBuf {
    let safe_uri: String = uri
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    let safe_lang: String = lang
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    lyrics_cache_dir
        .join("translations")
        .join(format!("{safe_uri}_{safe_lang}.json"))
}

fn load_cached_translation(path: &std::path::Path, expected_len: usize) -> Option<Vec<String>> {
    let data = std::fs::read_to_string(path).ok()?;
    let lines: Vec<String> = serde_json::from_str(&data).ok()?;
    (lines.len() == expected_len).then_some(lines)
}

fn save_cached_translation(path: &std::path::Path, lines: &[String]) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string(lines) {
        let _ = std::fs::write(path, json);
    }
}

fn notch_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.add_sized(
        vec2(36.0, 26.0),
        egui::Button::new(RichText::new(label).size(14.0).color(Color32::WHITE))
            .fill(Color32::from_rgba_unmultiplied(255, 255, 255, 18))
            .corner_radius(8.0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::models::ArtistRef;
    use crate::player::RepeatMode;

    fn sample_now_playing(position_ms: u32) -> NowPlaying {
        NowPlaying {
            local: true,
            device_name: None,
            device_kind: None,
            uri: "spotify:track:test".into(),
            id: Some("test".into()),
            title: "Track Title".into(),
            artists: vec![ArtistRef {
                id: None,
                name: "Artist Name".into(),
                uri: None,
            }],
            subtitle: String::new(),
            album_name: "Album".into(),
            album_id: None,
            show_id: None,
            art_url: None,
            art_small: None,
            duration_ms: 180_000,
            position_ms,
            playing: true,
            loading: false,
            shuffle: false,
            repeat: RepeatMode::Off,
            volume_percent: 80,
            can_control: true,
            can_set_volume: true,
            is_episode: false,
            resuming: false,
        }
    }

    #[test]
    fn centered_top_position_centers_horizontally_at_y_zero() {
        let pos = centered_top_position(vec2(1920.0, 1080.0), vec2(440.0, 54.0));
        assert_eq!(pos, pos2(740.0, 0.0));

        let narrow = centered_top_position(vec2(300.0, 600.0), vec2(440.0, 54.0));
        assert_eq!(narrow, pos2(0.0, 0.0));
    }

    #[test]
    fn resolve_display_text_shows_current_and_upcoming_lyric_line() {
        let now = sample_now_playing(12_500);
        let lyrics = Loadable::Loaded(Some(Lyrics {
            lines: vec![
                Line {
                    at_ms: Some(5_000),
                    text: "First line".into(),
                },
                Line {
                    at_ms: Some(12_000),
                    text: "Second active line".into(),
                },
                Line {
                    at_ms: Some(18_000),
                    text: "Third upcoming line".into(),
                },
            ],
            synced: true,
            instrumental: false,
        }));

        let (primary, upcoming) = resolve_display_text(Some(&now), &lyrics);
        assert_eq!(primary, "Second active line");
        assert_eq!(upcoming.as_deref(), Some("Third upcoming line"));
    }

    #[test]
    fn split_lines_breaks_long_lines_proportionally() {
        let lines = vec![
            Line {
                at_ms: Some(1_000),
                text: "A very long line that keeps going just to show how the text splits cleanly"
                    .into(),
            },
            Line {
                at_ms: Some(11_000),
                text: "Next".into(),
            },
        ];
        let chunks = build_chunks(&lines, 30);
        assert!(chunks.len() >= 3);
        assert_eq!(chunks[0].at_ms, 1_000);
        assert!(chunks[1].at_ms > 1_000 && chunks[1].at_ms < 11_000);
        assert_eq!(chunks.last().unwrap().at_ms, 11_000);
    }

    #[test]
    fn format_ms_formats_minutes_and_seconds() {
        assert_eq!(format_ms(0), "0:00");
        assert_eq!(format_ms(65_000), "1:05");
    }

    #[test]
    fn font_size_scales_with_stage_bounds() {
        assert!((lyric_font_size(350.0, 130.0, 1.0) - 31.2).abs() < 1e-3);
        assert!((lyric_font_size(350.0, 1100.0, 1.0) - 35.0).abs() < 1e-3);
        assert!((lyric_font_size(390.0, 60.0, 1.0) - 15.0).abs() < 1e-3);
        assert_eq!(lyric_font_size(50.0, 50.0, 1.0), 15.0);
        assert_eq!(lyric_font_size(2000.0, 2000.0, 1.0), 64.0);
        assert!((lyric_font_size(350.0, 1100.0, 1.5) - 52.5).abs() < 1e-3);
    }

    #[test]
    fn gradient_runs_from_top_colour_to_bottom_colour() {
        let win = Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 420.0));
        let bd = Backdrop::new(win, [100.0, 80.0, 200.0], 1.0);
        assert_eq!(bd.top, Color32::from_rgb(75, 60, 150));
        assert_eq!(bd.bottom, Color32::from_rgb(28, 22, 56));
        // 170deg: the top-left corner is 0 %, the bottom-right corner is 100 %.
        assert_eq!(bd.at(win.left_top()), bd.top);
        assert_eq!(bd.at(win.right_bottom()), bd.bottom);
    }

    #[test]
    fn idle_backdrop_is_translucent_and_keeps_its_hue() {
        let win = Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 420.0));
        let opaque = Backdrop::new(win, [100.0, 80.0, 200.0], 1.0);
        let idle = Backdrop::new(win, [100.0, 80.0, 200.0], IDLE_BG_ALPHA);
        assert_eq!(opaque.top.a(), 255);
        let expected = (IDLE_BG_ALPHA * 255.0).round() as u8;
        assert_eq!(idle.top.a(), expected);
        assert_eq!(idle.bottom.a(), expected);
        // Premultiplied colour channels scale with alpha (same hue, less opaque).
        assert!(idle.top.r() < opaque.top.r());
        // Blending two translucent colours keeps the alpha constant.
        let mid = lerp_color(idle.top, idle.bottom, 0.5);
        assert_eq!(mid.a(), expected);
    }

    #[test]
    fn clip_poly_keeps_only_the_requested_strip() {
        let win = Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 100.0));
        let outline = rounded_outline(win, 12.0, 8);
        let strip = Rect::from_min_max(pos2(0.0, 97.0), pos2(100.0, 100.0));
        let poly = clip_poly(&outline, strip);
        assert!(poly.len() >= 3);
        for p in &poly {
            assert!(p.y >= 97.0 - 1e-3 && p.y <= 100.0 + 1e-3);
            // the strip never pokes out of the rounded bottom corners
            assert!(p.x >= 0.0 && p.x <= 100.0);
        }
        // At the very bottom the rounded corners are cut in by (almost) the full radius.
        let min_x = poly.iter().map(|p| p.x).fold(f32::MAX, f32::min);
        assert!(
            min_x > 3.0,
            "strip must be inset by the corner arc, got {min_x}"
        );
    }

    #[test]
    fn css_ease_is_a_monotonic_ease_out() {
        assert_eq!(css_ease(0.0), 0.0);
        assert_eq!(css_ease(1.0), 1.0);
        assert_eq!(css_ease(-1.0), 0.0);
        assert_eq!(css_ease(2.0), 1.0);
        // Strong ease-out: well past the halfway mark at t = 0.5.
        assert!(css_ease(0.5) > 0.9, "got {}", css_ease(0.5));
        let mut prev = 0.0;
        for i in 1..=100 {
            let v = css_ease(i as f32 / 100.0);
            assert!(v >= prev - 1e-4, "not monotonic at {i}: {v} < {prev}");
            prev = v;
        }
    }

    #[test]
    fn tween_runs_in_wall_clock_time() {
        let t0 = Instant::now();
        let mut tw = Tween::new(0.0);
        tw.retarget(10.0, 1.0, t0);
        assert!((tw.value(t0) - 0.0).abs() < 1e-3);
        assert!(!tw.done(t0 + Duration::from_millis(500)));
        let mid = tw.value(t0 + Duration::from_millis(500));
        assert!(mid > 5.0 && mid < 10.0, "got {mid}");
        assert!(tw.done(t0 + Duration::from_secs(1)));
        assert!((tw.value(t0 + Duration::from_secs(2)) - 10.0).abs() < 1e-3);
    }

    #[test]
    fn tween_retarget_to_same_value_does_not_restart() {
        let t0 = Instant::now();
        let mut tw = Tween::new(0.0);
        tw.retarget(1.0, 1.0, t0);
        // Calling it again every frame with the same target must be a no-op.
        tw.retarget(1.0, 1.0, t0 + Duration::from_millis(600));
        assert!(tw.done(t0 + Duration::from_secs(1)));
    }

    #[test]
    fn tween_retarget_is_continuous_mid_flight() {
        let t0 = Instant::now();
        let mut tw = Tween::new(0.0);
        tw.retarget(1.0, 1.0, t0);
        let t1 = t0 + Duration::from_millis(300);
        let before = tw.value(t1);
        tw.retarget(0.0, 0.5, t1);
        let after = tw.value(t1);
        assert!((before - after).abs() < 1e-4, "jumped: {before} -> {after}");
        assert!(tw.value(t1 + Duration::from_millis(500)).abs() < 1e-3);
    }

    // ── Headless runs of the mini player (no window, synthetic clock) ────────────

    const WIN: Vec2 = vec2(360.0, 420.0);

    fn sample_lyrics() -> Loadable<Option<Lyrics>> {
        let lines = (0..30)
            .map(|i| Line {
                at_ms: Some(i * 4_000),
                text: format!("Lyric line number {i} with some words"),
            })
            .collect();
        Loadable::Loaded(Some(Lyrics {
            lines,
            synced: true,
            instrumental: false,
        }))
    }

    /// Runs one frame of `draw_mini_player` at synthetic time `now`.
    /// Returns `(animating, painted_vertices, actions)`.
    fn run_mini(
        ctx: &egui::Context,
        st: &mut NotchUiState,
        now: Instant,
        events: Vec<egui::Event>,
        np: &NowPlaying,
        lyrics: &Loadable<Option<Lyrics>>,
    ) -> (bool, usize, Vec<Action>) {
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, WIN)),
            events,
            ..Default::default()
        };
        let mut animating = false;
        let mut actions = Vec::new();
        let (mut free, mut pin) = (false, false);
        let mut out = ctx.run_ui(raw, |ui| {
            let v_ctx = ui.ctx().clone();
            animating = draw_mini_player(
                ui,
                &v_ctx,
                now,
                Some(np),
                lyrics,
                DEFAULT_TINT,
                st,
                &mut actions,
                &mut free,
                &mut pin,
            );
        });
        out.textures_delta.clear(); // no renderer here: nothing to upload
        let verts: usize = ctx
            .tessellate(out.shapes, out.pixels_per_point)
            .iter()
            .map(|p| match &p.primitive {
                egui::epaint::Primitive::Mesh(m) => m.vertices.len(),
                _ => 0,
            })
            .sum();
        (animating, verts, actions)
    }

    fn moved(x: f32, y: f32) -> egui::Event {
        egui::Event::PointerMoved(pos2(x, y))
    }

    #[test]
    fn controls_are_hidden_without_hover_and_fade_in_on_hover() {
        let ctx = egui::Context::default();
        let mut st = NotchUiState::default();
        let np = sample_now_playing(30_000);
        let lyrics = sample_lyrics();
        let t0 = Instant::now();
        let ms = |m: u64| t0 + Duration::from_millis(m);

        // Pointer never entered: controls fully hidden, background translucent.
        let (_, hidden_verts, _) = run_mini(&ctx, &mut st, ms(0), vec![], &np, &lyrics);
        assert!(st.chrome.value(ms(0)) < 1e-3);

        // Pointer enters: fade-in starts and the window is animating.
        let (anim, _, _) = run_mini(
            &ctx,
            &mut st,
            ms(16),
            vec![moved(180.0, 200.0)],
            &np,
            &lyrics,
        );
        assert!(anim);
        // After the fade-in has finished everything is painted.
        let (_, _, _) = run_mini(
            &ctx,
            &mut st,
            ms(500),
            vec![moved(181.0, 200.0)],
            &np,
            &lyrics,
        );
        let (_, shown_verts, _) = run_mini(&ctx, &mut st, ms(520), vec![], &np, &lyrics);
        assert!((st.chrome.value(ms(520)) - 1.0).abs() < 1e-3);
        assert!(
            shown_verts > hidden_verts,
            "controls must add geometry: hidden={hidden_verts} shown={shown_verts}"
        );
    }

    #[test]
    fn controls_stay_for_the_grace_period_then_fade_out() {
        let ctx = egui::Context::default();
        let mut st = NotchUiState::default();
        let np = sample_now_playing(30_000);
        let lyrics = sample_lyrics();
        let t0 = Instant::now();
        let ms = |m: u64| t0 + Duration::from_millis(m);

        run_mini(
            &ctx,
            &mut st,
            ms(0),
            vec![moved(180.0, 200.0)],
            &np,
            &lyrics,
        );
        run_mini(&ctx, &mut st, ms(400), vec![], &np, &lyrics);
        assert!((st.chrome.value(ms(400)) - 1.0).abs() < 1e-3);

        // Pointer leaves the window.
        run_mini(
            &ctx,
            &mut st,
            ms(410),
            vec![egui::Event::PointerGone],
            &np,
            &lyrics,
        );

        // Inside the grace period: still fully visible, but frames keep coming.
        let (anim, _, _) = run_mini(&ctx, &mut st, ms(410 + 300), vec![], &np, &lyrics);
        assert!(anim, "must keep repainting during the grace period");
        assert!((st.chrome.value(ms(710)) - 1.0).abs() < 1e-3);

        // Grace over: fade-out starts, and finishes CHROME_OUT_S later.
        let (anim, _, _) = run_mini(&ctx, &mut st, ms(410 + 500), vec![], &np, &lyrics);
        assert!(anim);
        run_mini(&ctx, &mut st, ms(410 + 500 + 600), vec![], &np, &lyrics);
        assert!(st.chrome.value(ms(1510)) < 1e-3);

        // Fully hidden and idle (only the timeline of the lyrics may animate).
        let np_paused = NowPlaying {
            playing: false,
            ..sample_now_playing(30_000)
        };
        let (anim, _, _) = run_mini(&ctx, &mut st, ms(2000), vec![], &np_paused, &lyrics);
        assert!(!anim, "idle window must not request continuous repaints");
    }

    #[test]
    fn hidden_controls_ignore_clicks_but_visible_ones_work() {
        let ctx = egui::Context::default();
        let mut st = NotchUiState::default();
        let np = sample_now_playing(30_000);
        let lyrics = sample_lyrics();
        let t0 = Instant::now();
        let ms = |m: u64| t0 + Duration::from_millis(m);
        let play = pos2(WIN.x * 0.5, WIN.y - BAR_H * 0.5 - 1.5);

        let click = |p: Pos2| {
            let btn = egui::PointerButton::Primary;
            let mods = egui::Modifiers::NONE;
            [
                egui::Event::PointerButton {
                    pos: p,
                    button: btn,
                    pressed: true,
                    modifiers: mods,
                },
                egui::Event::PointerButton {
                    pos: p,
                    button: btn,
                    pressed: false,
                    modifiers: mods,
                },
            ]
        };

        // Hidden: a click on the (invisible) play button does nothing.
        run_mini(&ctx, &mut st, ms(0), vec![], &np, &lyrics);
        let (_, _, actions) = run_mini(&ctx, &mut st, ms(5), click(play).to_vec(), &np, &lyrics);
        assert!(
            !actions.iter().any(|a| matches!(a, Action::TogglePlay)),
            "click on hidden controls must be ignored: {actions:?}"
        );

        // Visible: hover first, wait for the fade-in, then click.
        run_mini(
            &ctx,
            &mut st,
            ms(100),
            vec![moved(play.x, play.y)],
            &np,
            &lyrics,
        );
        run_mini(
            &ctx,
            &mut st,
            ms(600),
            vec![moved(play.x, play.y)],
            &np,
            &lyrics,
        );
        let mut got = Vec::new();
        for (i, ev) in click(play).into_iter().enumerate() {
            let (_, _, a) = run_mini(
                &ctx,
                &mut st,
                ms(620 + i as u64 * 16),
                vec![ev],
                &np,
                &lyrics,
            );
            got.extend(a);
        }
        assert!(
            got.iter().any(|a| matches!(a, Action::TogglePlay)),
            "click on visible controls must work: {got:?}"
        );
    }

    #[test]
    fn edge_mask_fades_only_at_the_edges() {
        let (top, bottom) = (100.0, 300.0);
        assert_eq!(edge_mask(top, top, bottom, FADE_TOP, FADE_BOTTOM), 0.0);
        assert_eq!(edge_mask(bottom, top, bottom, FADE_TOP, FADE_BOTTOM), 0.0);
        assert_eq!(
            edge_mask(top + FADE_TOP, top, bottom, FADE_TOP, FADE_BOTTOM),
            1.0
        );
        assert_eq!(edge_mask(200.0, top, bottom, FADE_TOP, FADE_BOTTOM), 1.0);
        let half_bottom = edge_mask(bottom - FADE_BOTTOM * 0.5, top, bottom, FADE_TOP, FADE_BOTTOM);
        assert!((half_bottom - 0.5).abs() < 1e-3);
    }
}