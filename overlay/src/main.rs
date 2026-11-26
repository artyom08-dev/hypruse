mod cursor;
mod draw;
mod font;

use std::{
    collections::{hash_map::DefaultHasher, VecDeque},
    f32::consts::PI,
    fs::{self, File, OpenOptions, TryLockError},
    hash::{Hash, Hasher},
    os::unix::net::UnixDatagram,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use cursor::{CursorKind, LoadedCursor};
use draw::{Edge, CURSOR_SIZE};
use serde::{Deserialize, Serialize};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, Region},
    delegate_registry,
    dispatch2::Dispatch2,
    output::{OutputHandler, OutputState},
    reexports::{
        calloop::{
            generic::Generic,
            timer::{TimeoutAction, Timer},
            EventLoop, Interest, LoopHandle, Mode, PostAction,
        },
        calloop_wayland_source::WaylandSource,
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    shell::{
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use tiny_skia::{Color, Pixmap};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_output::WlOutput, wl_shm, wl_surface::WlSurface},
    Connection, QueueHandle,
};
use wayland_protocols::wp::{
    fractional_scale::v1::client::{
        wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
        wp_fractional_scale_v1::{self, WpFractionalScaleV1},
    },
    viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
};

const BIN: &str = "hypruse-overlay";
const VERSION: &str = env!("CARGO_PKG_VERSION");

const IDLE_BEFORE_FADE: Duration = Duration::from_secs(6);
const EXIT_AFTER_IDLE: Duration = Duration::from_secs(600);
const HIDE_SETTLE: Duration = Duration::from_millis(55);
const HOLD_POLL: Duration = Duration::from_millis(35);
const FRAME: Duration = Duration::from_millis(16);
const RESTING_FRAME: Duration = Duration::from_millis(250);

const FADE_IN: f32 = 0.24;
const FADE_OUT: f32 = 0.55;
const PULSE_DURATION: f32 = 0.42;
const SCROLL_DURATION: f32 = 0.60;
const HIGHLIGHT_DURATION: f32 = 2.20;
const TETHER_DURATION: f32 = 0.85;
const KEYS_SHOWN: f32 = 2.60;
const TYPE_REVEAL_SECS: f32 = 0.80;
const TRAIL_TTL: f32 = 0.30;
const SETTLE: f32 = 3.00;
const HIGHLIGHT_PAD: f32 = 20.0;
const TETHER_PAD: f32 = 30.0;

const EDGE: u32 = 28;
const LABEL_BOX_SIZE: (u32, u32) = (320, 34);
const BUBBLE_SIZE: (u32, u32) = (380, 44);
const MAX_QUEUE: usize = 48;
const MAX_BUTTON_HIGHLIGHTS: usize = 6;

const CAPTURE_REPLY_SHOWN: &[u8] = b"shown";
const CAPTURE_REPLY_EMPTY: &[u8] = b"empty";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Capture {
    Begin,
    End,
}

#[derive(Debug, Default, Clone, Deserialize, Serialize)]
#[serde(default)]
struct OverlayEvent {
    capture: Option<Capture>,
    agent: String,
    tool: String,
    state: Option<String>,
    label: Option<String>,
    x: Option<f32>,
    y: Option<f32>,
    from_x: Option<f32>,
    from_y: Option<f32>,
    rect: Option<[f32; 4]>,
    points: Vec<[f32; 2]>,
    scroll: Option<[f32; 2]>,
    keys: Vec<String>,
    text: Option<String>,
    double: bool,
    background: bool,
    glide_ms: Option<u64>,
    demo_done: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum EdgeKind {
    Top,
    Bottom,
    Left,
    Right,
}

impl EdgeKind {
    const ALL: [Self; 4] = [Self::Top, Self::Bottom, Self::Left, Self::Right];

    fn edge(self) -> Edge {
        match self {
            Self::Top => Edge::Top,
            Self::Bottom => Edge::Bottom,
            Self::Left => Edge::Left,
            Self::Right => Edge::Right,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Edge(EdgeKind),
    Buttons,
    Highlight,
    Tether,
    Cursor,
    CursorLabel,
    Bubble,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Rect {
    fn contains(&self, (px, py): (f32, f32)) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }

    fn distance(&self, (px, py): (f32, f32)) -> f32 {
        let dx = (self.x - px).max(0.0).max(px - (self.x + self.w));
        let dy = (self.y - py).max(0.0).max(py - (self.y + self.h));
        dx.hypot(dy)
    }
}

struct Panel {
    kind: Kind,
    output: WlOutput,
    layer: LayerSurface,
    viewport: Option<WpViewport>,
    #[allow(dead_code)]
    fractional: Option<WpFractionalScaleV1>,
    size: (u32, u32),
    scale: f32,
    configured: bool,
    margin: (i32, i32),
    drawn: Option<u64>,
}

struct Glide {
    from: (f32, f32),
    control: (f32, f32),
    to: (f32, f32),
    started: Instant,
    duration: Duration,
    press: bool,
    double: bool,
    is_drag: bool,
}

impl Glide {
    fn new(
        from: (f32, f32),
        to: (f32, f32),
        press: bool,
        double: bool,
        is_drag: bool,
        realtime: bool,
        glide_ms: Option<u64>,
        speed: f32,
    ) -> Self {
        let dx = to.0 - from.0;
        let dy = to.1 - from.1;
        let dist = dx.hypot(dy);
        let duration = if realtime {
            let base = glide_ms.unwrap_or_else(|| {
                let min_ms = if is_drag { 110.0 } else { 55.0 };
                let span = if is_drag { 130.0 } else { 115.0 };
                let rate = if is_drag { 0.14 } else { 0.09 };
                (min_ms + (dist * rate).min(span)).round() as u64
            });
            Duration::from_millis(base.clamp(40, 240))
        } else {
            let base_ms = glide_ms.unwrap_or_else(|| {
                let min_ms = if press || is_drag { 420.0 } else { 340.0 };
                let ms = min_ms + (dist * 0.62).min(780.0);
                ms.round() as u64
            });
            let scaled_ms = ((base_ms as f32) / speed.max(0.5)).round() as u64;
            Duration::from_millis(scaled_ms.clamp(160, 1500))
        };

        let arch_ratio = if is_drag {
            0.05
        } else if realtime {
            0.09
        } else {
            0.14
        };
        let arch = (dist * arch_ratio).clamp(4.0, if realtime { 42.0 } else { 84.0 });
        let (nx, ny) = if dist > 1.0 {
            (-dy / dist, dx / dist)
        } else {
            (0.0, -1.0)
        };
        let sign = if dx >= 0.0 { -1.0 } else { 1.0 };
        let mid = ((from.0 + to.0) * 0.5, (from.1 + to.1) * 0.5);
        let control = (mid.0 + nx * arch * sign, mid.1 + ny * arch * sign);

        Self {
            from,
            control,
            to,
            started: Instant::now(),
            duration,
            press,
            double,
            is_drag,
        }
    }

    fn raw_t(&self) -> f32 {
        let secs = self.duration.as_secs_f32().max(0.001);
        (self.started.elapsed().as_secs_f32() / secs).clamp(0.0, 1.0)
    }

    fn eased_t(&self) -> f32 {
        let t = self.raw_t();
        if t < 0.5 {
            4.0 * t * t * t
        } else {
            1.0 - (-2.0 * t + 2.0).powi(3) * 0.5
        }
    }

    fn position_at(&self, t: f32) -> (f32, f32) {
        let u = 1.0 - t;
        (
            u * u * self.from.0 + 2.0 * u * t * self.control.0 + t * t * self.to.0,
            u * u * self.from.1 + 2.0 * u * t * self.control.1 + t * t * self.to.1,
        )
    }

    fn position(&self) -> (f32, f32) {
        self.position_at(self.eased_t())
    }

    fn bank_deg(&self) -> f32 {
        let t = self.eased_t();
        if t >= 0.99 {
            return 0.0;
        }
        let vx = 2.0 * (1.0 - t) * (self.control.0 - self.from.0)
            + 2.0 * t * (self.to.0 - self.control.0);
        let vy = 2.0 * (1.0 - t) * (self.control.1 - self.from.1)
            + 2.0 * t * (self.to.1 - self.control.1);
        let speed = vx.hypot(vy);
        if speed < 5.0 {
            return 0.0;
        }
        let envelope = (t * PI).sin();
        (vx / speed * 9.0 * envelope).clamp(-10.0, 10.0)
    }

    fn done(&self) -> bool {
        self.raw_t() >= 1.0
    }
}

struct PendingDrag {
    from: (f32, f32),
    to: (f32, f32),
    glide_ms: Option<u64>,
    speed: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TraceStyle {
    Button,
    Inspect,
    Zoom,
    Window,
}

struct Highlight {
    rect: [f32; 4],
    started: Instant,
    duration: Duration,
    style: TraceStyle,
    focus_point: Option<(f32, f32)>,
    points: Vec<[f32; 2]>,
    trace_from: (f32, f32),
    trace_cursor: bool,
    color: Color,
}

impl Highlight {
    fn progress(&self) -> f32 {
        let secs = self.duration.as_secs_f32().max(0.001);
        (self.started.elapsed().as_secs_f32() / secs).clamp(0.0, 1.0)
    }

    fn traced_rect(&self) -> (f32, f32, f32, f32) {
        draw::inset_rect((self.rect[0], self.rect[1], self.rect[2], self.rect[3]))
    }

    fn perimeter_cursor_pos(&self) -> Option<(f32, f32)> {
        if !self.trace_cursor {
            return None;
        }
        let t = self.progress();
        let (rx, ry, rw, rh) = self.traced_rect();
        let corner = (rx, ry);
        match self.style {
            TraceStyle::Zoom => {
                if t < 0.16 {
                    let k = ease_in_out(t / 0.16);
                    Some(lerp2(self.trace_from, corner, k))
                } else if t < 0.70 {
                    let k = ease_in_out((t - 0.16) / 0.54);
                    let total = 2.0 * (rw + rh);
                    Some(draw::rect_perimeter_point((rx, ry, rw, rh), k * total))
                } else {
                    let target = self.focus_point.unwrap_or((rx + rw * 0.5, ry + rh * 0.5));
                    let k = ease_in_out(((t - 0.70) / 0.26).clamp(0.0, 1.0));
                    Some(lerp2(corner, target, k))
                }
            }
            TraceStyle::Inspect => {
                if t < 0.15 {
                    let k = ease_in_out(t / 0.15);
                    Some(lerp2(self.trace_from, corner, k))
                } else {
                    let k = ease_in_out(((t - 0.15) / 0.80).clamp(0.0, 1.0));
                    let total = 2.0 * (rw + rh);
                    Some(draw::rect_perimeter_point((rx, ry, rw, rh), k * total))
                }
            }
            TraceStyle::Window => {
                if t < 0.16 {
                    let k = ease_in_out(t / 0.16);
                    Some(lerp2(self.trace_from, corner, k))
                } else if t < 0.72 {
                    let k = ease_in_out((t - 0.16) / 0.56);
                    let total = 2.0 * (rw + rh);
                    Some(draw::rect_perimeter_point((rx, ry, rw, rh), k * total))
                } else {
                    let center = (rx + rw * 0.5, ry + rh * 0.5);
                    let k = ease_in_out(((t - 0.72) / 0.24).clamp(0.0, 1.0));
                    Some(lerp2(corner, center, k))
                }
            }
            TraceStyle::Button => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum MotionKind {
    TypeLine,
    KeyNudge,
    ScrollSweep([f32; 2]),
    Wander {
        ctrl1: (f32, f32),
        ctrl2: (f32, f32),
        to: (f32, f32),
    },
}

struct ActionMotion {
    kind: MotionKind,
    anchor: (f32, f32),
    started: Instant,
    duration: Duration,
}

impl ActionMotion {
    fn progress(&self) -> f32 {
        let secs = self.duration.as_secs_f32().max(0.001);
        (self.started.elapsed().as_secs_f32() / secs).clamp(0.0, 1.0)
    }

    fn done(&self) -> bool {
        self.progress() >= 1.0
    }

    fn position(&self) -> (f32, f32) {
        let t = self.progress();
        match self.kind {
            MotionKind::TypeLine => {
                let sweep = if t < 0.78 {
                    ease_in_out(t / 0.78)
                } else {
                    1.0 - ease_in_out((t - 0.78) / 0.22)
                };
                let wave = (t * PI * 6.0).sin() * 2.2;
                (self.anchor.0 + sweep * 46.0 - 12.0, self.anchor.1 + wave)
            }
            MotionKind::KeyNudge => {
                let s = (t * PI).sin();
                (self.anchor.0 + 12.0 * s, self.anchor.1 - 10.0 * s)
            }
            MotionKind::ScrollSweep(delta) => {
                let len = delta[0].hypot(delta[1]).max(1.0);
                let ux = delta[0] / len;
                let uy = -delta[1] / len;
                let s = (t * PI).sin();
                (self.anchor.0 + ux * 20.0 * s, self.anchor.1 + uy * 24.0 * s)
            }
            MotionKind::Wander { ctrl1, ctrl2, to } => {
                let k = ease_in_out(t);
                let u = 1.0 - k;
                let x = u * u * u * self.anchor.0
                    + 3.0 * u * u * k * ctrl1.0
                    + 3.0 * u * k * k * ctrl2.0
                    + k * k * k * to.0;
                let y = u * u * u * self.anchor.1
                    + 3.0 * u * u * k * ctrl1.1
                    + 3.0 * u * k * k * ctrl2.1
                    + k * k * k * to.1;
                (x, y)
            }
        }
    }
}

fn rand_unit(seed: &mut u64) -> f32 {
    *seed = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    ((*seed >> 40) as f32) / 16_777_216.0
}

fn ease_in_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) * 0.5
    }
}

fn lerp2(a: (f32, f32), b: (f32, f32), t: f32) -> (f32, f32) {
    (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)
}

enum Keyboard {
    Keys(Vec<String>),
    Text(String),
}

struct Pulse {
    started: Instant,
    point: (f32, f32),
    double: bool,
}

struct ScrollFx {
    started: Instant,
    point: (f32, f32),
    delta: [f32; 2],
}

struct Tether {
    started: Instant,
    from: (f32, f32),
    to: (f32, f32),
    active_drag: bool,
}

fn is_ru_locale() -> bool {
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_ascii_lowercase().starts_with("ru");
            }
        }
    }
    false
}

fn is_realtime_tool(tool: &str) -> bool {
    matches!(
        tool,
        "click" | "double_click" | "click_ui" | "move" | "drag" | "scroll"
    )
}

fn tool_color(tool: &str, state: &str, background: bool) -> Color {
    if background {
        return draw::royal_indigo();
    }
    if state == "waiting" {
        return draw::google_yellow();
    }
    if state == "done" {
        return draw::google_green();
    }
    match tool {
        "click" | "click_ui" | "double_click" | "move" => draw::vivid_blue(),
        "screenshot" | "zoom" | "ui" | "marks" | "desktop" => draw::emerald(),
        "type" => draw::amber(),
        "key" | "use_bind" => draw::google_red(),
        "scroll" => draw::google_blue(),
        "drag" | "hypr" => draw::royal_indigo(),
        "launch" => draw::google_green(),
        _ => draw::google_blue(),
    }
}

fn tool_cursor_kind(tool: &str, dragging: bool) -> CursorKind {
    if dragging {
        return CursorKind::Grab;
    }
    match tool {
        "click" | "click_ui" | "double_click" => CursorKind::Hand,
        "type" => CursorKind::Text,
        "zoom" => CursorKind::Cross,
        "drag" => CursorKind::Grab,
        _ => CursorKind::Arrow,
    }
}

fn normalize_agent_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "Agent".to_string()
    } else if trimmed.eq_ignore_ascii_case("antigravity") {
        "Antigravity".to_string()
    } else if trimmed.to_ascii_lowercase().contains("claude") {
        "Claude".to_string()
    } else if trimmed.eq_ignore_ascii_case("codex") {
        "Codex".to_string()
    } else if trimmed.eq_ignore_ascii_case("hypruse") {
        "Hypruse".to_string()
    } else {
        let mut chars = trimmed.chars();
        match chars.next() {
            Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
            None => "Agent".to_string(),
        }
    }
}

fn action_caption(tool: &str, state: &str, label: Option<&str>, background: bool) -> String {
    action_caption_lang(tool, state, label, background, is_ru_locale())
}

fn action_caption_lang(
    tool: &str,
    state: &str,
    label: Option<&str>,
    background: bool,
    ru: bool,
) -> String {
    if let Some(custom) = label {
        let clean = custom.trim();
        if !clean.is_empty() {
            return clean.to_string();
        }
    }
    let verb = if ru {
        match tool {
            "click" => "Клик",
            "double_click" => "Двойной клик",
            "drag" => "Перетаскиваю",
            "scroll" => "Листаю",
            "move" => "Навожу курсор",
            "click_ui" => "Нажимаю элемент",
            "type" => "Печатаю",
            "key" | "use_bind" => "Нажимаю клавиши",
            "ui" => "Изучаю интерфейс",
            "marks" => "Размечаю элементы",
            "desktop" => "Осматриваю экран",
            "screenshot" => "Делаю скриншот",
            "zoom" => "Приближаю область",
            "launch" => "Открываю приложение",
            "wait_for" if state == "done" => "Событие произошло",
            "wait_for" => "Жду событие…",
            "hypr" => "Управляю окном",
            "sequence" => "Выполняю шаги",
            other => other,
        }
    } else {
        match tool {
            "click" => "Click",
            "double_click" => "Double click",
            "drag" => "Dragging",
            "scroll" => "Scrolling",
            "move" => "Moving cursor",
            "click_ui" => "Clicking control",
            "type" => "Typing",
            "key" | "use_bind" => "Pressing keys",
            "ui" => "Reading UI",
            "marks" => "Marking controls",
            "desktop" => "Checking screen",
            "screenshot" => "Capturing screen",
            "zoom" => "Zooming in",
            "launch" => "Opening app",
            "wait_for" if state == "done" => "Event ready",
            "wait_for" => "Waiting…",
            "hypr" => "Window op",
            "sequence" => "Running steps",
            other => other,
        }
    };
    if background {
        let prefix = if ru { "В фоне" } else { "Background" };
        format!("{prefix} · {verb}")
    } else {
        verb.to_string()
    }
}

fn white(alpha: f32) -> Color {
    Color::from_rgba(1.0, 1.0, 1.0, alpha.clamp(0.0, 1.0)).unwrap_or(Color::WHITE)
}

fn lock_held(lock: &File) -> bool {
    match lock.try_lock() {
        Ok(()) => {
            let _ = lock.unlock();
            false
        }
        Err(TryLockError::WouldBlock) | Err(TryLockError::Error(_)) => true,
    }
}

fn runtime_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR").map(|d| PathBuf::from(d).join("hypruse"))
}

fn capture_lock_path(sock: &Path) -> PathBuf {
    sock.with_extension("capture")
}

struct App {
    registry: RegistryState,
    outputs: OutputState,
    compositor: CompositorState,
    layer_shell: LayerShell,
    shm: Shm,
    pool: SlotPool,
    viewporter: Option<WpViewporter>,
    fractional: Option<WpFractionalScaleManagerV1>,
    fonts: Arc<OnceLock<font::Fonts>>,
    handle: LoopHandle<'static, App>,
    qh: QueueHandle<App>,
    panels: Vec<Panel>,

    active: bool,
    agent: String,
    tool: String,
    state: String,
    label: Option<String>,
    background: bool,

    queue: VecDeque<OverlayEvent>,
    action_hold_until: Option<Instant>,
    pending_drag: Option<PendingDrag>,

    cursor: Option<(f32, f32)>,
    glide: Option<Glide>,
    motion: Option<ActionMotion>,
    trail: VecDeque<(Instant, (f32, f32))>,
    pulse: Option<Pulse>,
    scroll_fx: Option<ScrollFx>,
    highlight: Option<Highlight>,
    button_highlights: Vec<Highlight>,
    tether: Option<Tether>,
    keyboard: Option<(Instant, Keyboard)>,

    last_action: Instant,
    shown_at: Instant,
    fading: Option<Instant>,
    removed_at: Option<Instant>,
    capture_lock: File,
    watching_hold: bool,
    sprite: Option<(u64, LoadedCursor)>,
    motion_seq: u64,
    animating: bool,
    exit: bool,
}

impl App {
    fn qh(&self) -> QueueHandle<Self> {
        self.qh.clone()
    }

    fn output_rects(&self) -> Vec<(WlOutput, Rect)> {
        self.outputs
            .outputs()
            .filter_map(|output| {
                let info = self.outputs.info(&output)?;
                let (x, y) = info.logical_position?;
                let (w, h) = info.logical_size?;
                Some((
                    output,
                    Rect {
                        x: x as f32,
                        y: y as f32,
                        w: w as f32,
                        h: h as f32,
                    },
                ))
            })
            .collect()
    }

    fn output_for(&self, point: (f32, f32)) -> Option<(WlOutput, Rect)> {
        let rects = self.output_rects();
        rects
            .iter()
            .find(|(_, rect)| rect.contains(point))
            .or_else(|| {
                rects.iter().min_by(|a, b| {
                    a.1.distance(point)
                        .partial_cmp(&b.1.distance(point))
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
            })
            .cloned()
    }

    fn rect_of(&self, output: &WlOutput) -> Option<Rect> {
        self.output_rects()
            .into_iter()
            .find(|(candidate, _)| candidate == output)
            .map(|(_, rect)| rect)
    }

    fn visible(&self) -> bool {
        self.active
    }

    fn on_screen(&self) -> bool {
        !self.panels.is_empty() || self.removed_at.is_some_and(|at| at.elapsed() < HIDE_SETTLE)
    }

    fn capture_held(&self) -> bool {
        lock_held(&self.capture_lock)
    }

    fn suspend(&mut self) {
        if !self.panels.is_empty() {
            self.removed_at = Some(Instant::now());
        }
        self.panels.clear();
        if self.watching_hold {
            return;
        }
        self.watching_hold = true;
        let started = self
            .handle
            .insert_source(Timer::from_duration(HOLD_POLL), |_, _, app| {
                if app.capture_held() {
                    return TimeoutAction::ToDuration(HOLD_POLL);
                }
                app.watching_hold = false;
                let qh = app.qh();
                app.resume(&qh);
                TimeoutAction::Drop
            });
        if started.is_err() {
            self.watching_hold = false;
        }
    }

    fn resume(&mut self, qh: &QueueHandle<Self>) {
        if self.visible() {
            self.sync_panels(qh);
            self.render_all();
            self.ensure_animation();
        }
    }

    fn base_cursor_position(&self) -> Option<(f32, f32)> {
        if let Some(glide) = &self.glide {
            return Some(glide.position());
        }
        if let Some(hl) = &self.highlight {
            if let Some(pos) = hl.perimeter_cursor_pos() {
                return Some(pos);
            }
        }
        if let Some(motion) = &self.motion {
            return Some(motion.position());
        }
        self.cursor
    }

    fn cursor_position(&self) -> Option<(f32, f32)> {
        let base = self.base_cursor_position()?;
        if self.glide.is_some()
            || self.motion.is_some()
            || self
                .highlight
                .as_ref()
                .is_some_and(|h| h.trace_cursor && h.progress() < 0.96)
        {
            return Some(base);
        }
        if matches!(self.state.as_str(), "waiting" | "thinking") {
            let t = self.shown_at.elapsed().as_secs_f32();
            let ox = (t * 1.45).sin() * 18.0;
            let oy = (t * 2.90).sin() * 8.5;
            Some((base.0 + ox, base.1 + oy))
        } else {
            Some(base)
        }
    }

    fn action_in_flight(&self) -> bool {
        if self.glide.is_some() || self.pending_drag.is_some() || self.motion.is_some() {
            return true;
        }
        if let Some(hl) = &self.highlight {
            if hl.trace_cursor && hl.progress() < 0.94 {
                return true;
            }
        }
        if let Some(until) = self.action_hold_until {
            if Instant::now() < until {
                return true;
            }
        }
        false
    }

    fn queue_speed(&self) -> f32 {
        let extra = self.queue.len().saturating_sub(2) as f32;
        (1.0 + extra * 0.14).min(1.85)
    }

    fn settling(&self) -> bool {
        let glide_secs = self
            .glide
            .as_ref()
            .map_or(0.0, |g| g.duration.as_secs_f32());
        self.last_action.elapsed().as_secs_f32() < SETTLE + glide_secs
    }

    fn spinner_active(&self) -> bool {
        matches!(self.state.as_str(), "thinking" | "reading" | "waiting")
            || self.glide.is_some()
            || self.pulse.is_some()
            || self.scroll_fx.is_some()
            || self.tether.is_some()
            || self
                .highlight
                .as_ref()
                .is_some_and(|h| h.progress() < 0.95)
            || !self.queue.is_empty()
    }

    fn busy(&self) -> bool {
        self.glide.is_some()
            || self.motion.is_some()
            || self.pending_drag.is_some()
            || self.pulse.is_some()
            || self.scroll_fx.is_some()
            || self.tether.is_some()
            || self.highlight.is_some()
            || !self.button_highlights.is_empty()
            || self.fading.is_some()
            || self.keyboard.is_some()
            || !self.trail.is_empty()
            || !self.queue.is_empty()
            || self.settling()
            || self.shown_at.elapsed().as_secs_f32() < FADE_IN
            || matches!(self.state.as_str(), "thinking" | "reading" | "waiting")
    }

    fn opacity(&self) -> f32 {
        let fade_in = (self.shown_at.elapsed().as_secs_f32() / FADE_IN).min(1.0);
        let fade_out = self.fading.map_or(1.0, |at| {
            1.0 - (at.elapsed().as_secs_f32() / FADE_OUT).min(1.0)
        });
        (fade_in * fade_out).clamp(0.0, 1.0)
    }

    fn accent_color(&self) -> Color {
        tool_color(&self.tool, &self.state, self.background)
    }

    fn on_event(&mut self, event: OverlayEvent, qh: &QueueHandle<Self>) {
        if !event.demo_done && is_realtime_tool(&event.tool) {
            let decorative_only = self.glide.is_none()
                && self.pending_drag.is_none()
                && (self.motion.is_some()
                    || self.highlight.as_ref().is_some_and(|h| h.trace_cursor));
            if decorative_only {
                if let Some(pos) = self.base_cursor_position() {
                    self.cursor = Some(pos);
                }
                self.motion = None;
                self.highlight = None;
                self.action_hold_until = None;
                self.start_action(event, qh);
                return;
            }
        }

        if self.visible()
            && self.fading.is_none()
            && (self.action_in_flight() || !self.queue.is_empty())
        {
            if self.queue.len() < MAX_QUEUE {
                self.queue.push_back(event);
            }
            self.ensure_animation();
            return;
        }
        self.start_action(event, qh);
    }

    fn start_action(&mut self, event: OverlayEvent, qh: &QueueHandle<Self>) {
        if event.demo_done {
            if self.visible() && self.fading.is_none() {
                self.fading = Some(Instant::now());
            }
            self.ensure_animation();
            return;
        }

        if let Some(pos) = self.base_cursor_position() {
            self.cursor = Some(pos);
        }
        self.glide = None;
        self.motion = None;
        self.pending_drag = None;

        let speed = self.queue_speed();
        self.agent = normalize_agent_name(&event.agent);
        self.tool = event.tool.clone();
        self.state = event.state.unwrap_or_else(|| "acting".to_string());
        self.label = event.label;
        self.background = event.background;
        self.last_action = Instant::now();
        self.fading = None;

        let fallback_rect = self
            .cursor
            .and_then(|pt| self.output_for(pt))
            .or_else(|| self.output_rects().into_iter().next())
            .map(|(_, r)| r);
        let fallback_center = fallback_rect.map(|r| (r.x + r.w * 0.5, r.y + r.h * 0.45));

        if self.cursor.is_none() {
            self.cursor = fallback_center;
        }

        if !event.keys.is_empty() {
            self.keyboard = Some((Instant::now(), Keyboard::Keys(event.keys)));
        } else if let Some(text) = event.text {
            if !text.is_empty() {
                self.keyboard = Some((Instant::now(), Keyboard::Text(text)));
            }
        }

        let is_inspect = matches!(
            self.tool.as_str(),
            "screenshot" | "zoom" | "ui" | "marks" | "desktop"
        );
        let is_window_op = matches!(self.tool.as_str(), "launch" | "hypr");
        let trace_style = if self.tool == "zoom" {
            TraceStyle::Zoom
        } else if is_inspect {
            TraceStyle::Inspect
        } else if is_window_op {
            TraceStyle::Window
        } else {
            TraceStyle::Button
        };

        let effective_rect = event
            .rect
            .filter(|r| r[2] > 2.0 && r[3] > 2.0)
            .or_else(|| {
                if is_inspect || is_window_op {
                    fallback_rect.map(|r| [r.x, r.y, r.w, r.h])
                } else {
                    None
                }
            });

        let mut trace_holds_cursor = false;
        let mut hold_ms: u64 = 40;
        let action_color = self.accent_color();

        if let Some(rect) = effective_rect {
            if rect[2] > 2.0 && rect[3] > 2.0 {
                let trace_cursor = matches!(
                    trace_style,
                    TraceStyle::Inspect | TraceStyle::Zoom | TraceStyle::Window
                ) && event.from_x.is_none();
                let perim = 2.0 * (rect[2] + rect[3]);
                let dur_ms = match trace_style {
                    TraceStyle::Inspect => ((1250.0 + (perim * 0.28).min(1350.0)) / speed).round() as u64,
                    TraceStyle::Zoom => ((1250.0 + (perim * 0.18).min(650.0)) / speed).round() as u64,
                    TraceStyle::Window => ((1050.0 + (perim * 0.15).min(550.0)) / speed).round() as u64,
                    TraceStyle::Button => (HIGHLIGHT_DURATION * 1000.0) as u64,
                };
                let start_pos = self.cursor.unwrap_or((rect[0], rect[1]));
                let hl = Highlight {
                    rect,
                    started: Instant::now(),
                    duration: Duration::from_millis(dur_ms),
                    style: trace_style,
                    focus_point: event.x.zip(event.y),
                    points: event.points,
                    trace_from: start_pos,
                    trace_cursor,
                    color: action_color,
                };
                if trace_style == TraceStyle::Button {
                    self.button_highlights.push(hl);
                    while self.button_highlights.len() > MAX_BUTTON_HIGHLIGHTS {
                        self.button_highlights.remove(0);
                    }
                } else {
                    self.highlight = Some(hl);
                    if trace_cursor {
                        trace_holds_cursor = true;
                        hold_ms = dur_ms + 200;
                    }
                }
            }
        }

        if !trace_holds_cursor {
            if let (Some(tx), Some(ty)) = (event.x, event.y) {
                let to = (tx, ty);
                let is_drag =
                    self.tool == "drag" && event.from_x.is_some() && event.from_y.is_some();
                let realtime = is_realtime_tool(&self.tool);

                if is_drag {
                    let from = (event.from_x.unwrap(), event.from_y.unwrap());
                    let cur = self.cursor.unwrap_or((from.0 + 90.0, from.1 + 90.0));
                    let dist_to_start = (from.0 - cur.0).hypot(from.1 - cur.1);
                    if dist_to_start > 12.0 {
                        let g = Glide::new(cur, from, false, false, false, true, None, speed);
                        hold_ms = g.duration.as_millis() as u64;
                        self.glide = Some(g);
                        self.pending_drag = Some(PendingDrag {
                            from,
                            to,
                            glide_ms: event.glide_ms,
                            speed,
                        });
                    } else {
                        self.cursor = Some(from);
                        self.tether = Some(Tether {
                            started: Instant::now(),
                            from,
                            to,
                            active_drag: true,
                        });
                        let g = Glide::new(from, to, true, false, true, true, event.glide_ms, speed);
                        hold_ms = g.duration.as_millis() as u64;
                        self.glide = Some(g);
                    }
                } else {
                    let from = self
                        .cursor_position()
                        .unwrap_or((to.0 + 100.0, to.1 + 110.0));
                    let dist = (to.0 - from.0).hypot(to.1 - from.1);
                    let press = matches!(
                        self.tool.as_str(),
                        "click" | "double_click" | "click_ui" | "drag"
                    );
                    let double = event.double || self.tool == "double_click";

                    if dist > 2.5 {
                        let g = Glide::new(
                            from,
                            to,
                            press,
                            double,
                            false,
                            realtime,
                            event.glide_ms,
                            speed,
                        );
                        hold_ms = g.duration.as_millis() as u64;
                        self.glide = Some(g);
                    } else {
                        self.cursor = Some(to);
                        self.glide = None;
                        if press {
                            self.pulse = Some(Pulse {
                                started: Instant::now(),
                                point: to,
                                double,
                            });
                        }
                        hold_ms = if double { 90 } else { 40 };
                    }
                }

                if let Some(delta) = event.scroll {
                    self.scroll_fx = Some(ScrollFx {
                        started: Instant::now(),
                        point: to,
                        delta,
                    });
                    if self.glide.is_none() {
                        self.motion = Some(ActionMotion {
                            kind: MotionKind::ScrollSweep(delta),
                            anchor: to,
                            started: Instant::now(),
                            duration: Duration::from_millis(240),
                        });
                        hold_ms = 240;
                    }
                }
            } else if let Some(delta) = event.scroll {
                if let Some(pt) = self.cursor_position() {
                    self.scroll_fx = Some(ScrollFx {
                        started: Instant::now(),
                        point: pt,
                        delta,
                    });
                    self.motion = Some(ActionMotion {
                        kind: MotionKind::ScrollSweep(delta),
                        anchor: pt,
                        started: Instant::now(),
                        duration: Duration::from_millis(240),
                    });
                }
                hold_ms = 240;
            } else if self.tool == "type" {
                if let Some(pt) = self.cursor {
                    self.motion = Some(ActionMotion {
                        kind: MotionKind::TypeLine,
                        anchor: pt,
                        started: Instant::now(),
                        duration: Duration::from_millis((900.0 / speed) as u64),
                    });
                }
                hold_ms = 900;
            } else if self.tool == "key" || self.tool == "use_bind" {
                if let Some(pt) = self.cursor {
                    self.motion = Some(ActionMotion {
                        kind: MotionKind::KeyNudge,
                        anchor: pt,
                        started: Instant::now(),
                        duration: Duration::from_millis((520.0 / speed) as u64),
                    });
                }
                hold_ms = 520;
            } else if self.state == "waiting" {
                hold_ms = 260;
            } else if let Some(pt) = self.cursor {
                self.motion_seq = self.motion_seq.wrapping_add(1);
                let mut seed = self.shown_at.elapsed().as_nanos() as u64
                    ^ self.motion_seq.wrapping_mul(0x9E37_79B9_7F4A_7C15);
                let bounds = fallback_rect.unwrap_or(Rect {
                    x: pt.0 - 300.0,
                    y: pt.1 - 200.0,
                    w: 600.0,
                    h: 400.0,
                });
                let pad_x = 80.0_f32.min(bounds.w * 0.2);
                let pad_y = 70.0_f32.min(bounds.h * 0.2);
                let clamp_pt = |(x, y): (f32, f32)| -> (f32, f32) {
                    (
                        x.clamp(bounds.x + pad_x, (bounds.x + bounds.w - pad_x).max(bounds.x + pad_x)),
                        y.clamp(bounds.y + pad_y, (bounds.y + bounds.h - pad_y).max(bounds.y + pad_y)),
                    )
                };
                let angle = rand_unit(&mut seed) * 2.0 * PI;
                let dist = 190.0 + rand_unit(&mut seed) * 230.0;
                let mut to = clamp_pt((pt.0 + angle.cos() * dist, pt.1 + angle.sin() * dist * 0.75));
                if (to.0 - pt.0).hypot(to.1 - pt.1) < 120.0 {
                    to = clamp_pt((pt.0 - angle.cos() * dist, pt.1 - angle.sin() * dist * 0.75));
                }
                let perp = angle + PI * 0.5;
                let sign1 = if rand_unit(&mut seed) > 0.5 { 1.0 } else { -1.0 };
                let sign2 = if rand_unit(&mut seed) > 0.35 { -sign1 } else { sign1 };
                let arch1 = 75.0 + rand_unit(&mut seed) * 110.0;
                let arch2 = 65.0 + rand_unit(&mut seed) * 100.0;
                let ctrl1 = clamp_pt((
                    lerp2(pt, to, 0.33).0 + perp.cos() * arch1 * sign1,
                    lerp2(pt, to, 0.33).1 + perp.sin() * arch1 * sign1,
                ));
                let ctrl2 = clamp_pt((
                    lerp2(pt, to, 0.67).0 + perp.cos() * arch2 * sign2,
                    lerp2(pt, to, 0.67).1 + perp.sin() * arch2 * sign2,
                ));
                self.motion = Some(ActionMotion {
                    kind: MotionKind::Wander { ctrl1, ctrl2, to },
                    anchor: pt,
                    started: Instant::now(),
                    duration: Duration::from_millis((980.0 / speed) as u64),
                });
                hold_ms = 980;
            }
        }

        let scaled_hold = if is_realtime_tool(&self.tool) {
            hold_ms
        } else {
            ((hold_ms as f32) / speed.max(0.5)).round() as u64
        };
        self.action_hold_until = Some(Instant::now() + Duration::from_millis(scaled_hold));

        if !self.visible() {
            self.active = true;
            self.shown_at = Instant::now();
        }
        self.sync_panels(qh);
        self.render_all();
        self.ensure_animation();
    }

    fn hide(&mut self) {
        if let Some(glide) = self.glide.take() {
            self.cursor = Some(glide.to);
        }
        self.queue.clear();
        self.motion = None;
        self.pending_drag = None;
        self.action_hold_until = None;
        self.trail.clear();
        self.pulse = None;
        self.scroll_fx = None;
        self.highlight = None;
        self.button_highlights.clear();
        self.tether = None;
        self.keyboard = None;
        self.fading = None;
        self.active = false;
        if !self.panels.is_empty() {
            self.removed_at = Some(Instant::now());
        }
        self.panels.clear();
    }

    fn ensure_edges(&mut self, qh: &QueueHandle<Self>) {
        for (output, _) in self.output_rects() {
            if self
                .panels
                .iter()
                .any(|p| p.output == output && matches!(p.kind, Kind::Edge(_)))
            {
                continue;
            }
            for edge in EdgeKind::ALL {
                let (anchor, size) = match edge {
                    EdgeKind::Top => (Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, EDGE)),
                    EdgeKind::Bottom => (Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT, (0, EDGE)),
                    EdgeKind::Left => (Anchor::LEFT | Anchor::TOP | Anchor::BOTTOM, (EDGE, 0)),
                    EdgeKind::Right => (Anchor::RIGHT | Anchor::TOP | Anchor::BOTTOM, (EDGE, 0)),
                };
                self.create_panel(qh, Kind::Edge(edge), &output, anchor, size, (0, 0));
            }
        }
    }

    fn create_panel(
        &mut self,
        qh: &QueueHandle<Self>,
        kind: Kind,
        output: &WlOutput,
        anchor: Anchor,
        size: (u32, u32),
        margin: (i32, i32),
    ) {
        let surface = self.compositor.create_surface(qh);
        if let Ok(region) = Region::new(&self.compositor) {
            surface.set_input_region(Some(region.wl_region()));
        }
        let layer = self.layer_shell.create_layer_surface(
            qh,
            surface,
            Layer::Overlay,
            Some("hypruse-overlay"),
            Some(output),
        );
        layer.set_anchor(anchor);
        layer.set_size(size.0, size.1);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer.set_margin(margin.0, 0, 0, margin.1);
        let viewport = self
            .viewporter
            .as_ref()
            .map(|vp| vp.get_viewport(layer.wl_surface(), qh, Quiet));
        let fractional = self.fractional.as_ref().map(|mgr| {
            mgr.get_fractional_scale(layer.wl_surface(), qh, ScaleOf(layer.wl_surface().clone()))
        });
        let scale = self
            .outputs
            .info(output)
            .map_or(1, |info| info.scale_factor.max(1)) as f32;
        layer.commit();
        self.panels.push(Panel {
            kind,
            output: output.clone(),
            layer,
            viewport,
            fractional,
            size,
            scale,
            configured: false,
            margin,
            drawn: None,
        });
    }

    fn place(
        &mut self,
        qh: &QueueHandle<Self>,
        kind: Kind,
        size: (u32, u32),
        top_left: (f32, f32),
        on: (f32, f32),
    ) -> Option<(f32, f32)> {
        let (output, rect) = self.output_for(on)?;
        let left = (top_left.0 - rect.x)
            .clamp(0.0, (rect.w - size.0 as f32).max(0.0))
            .round();
        let top = (top_left.1 - rect.y)
            .clamp(0.0, (rect.h - size.1 as f32).max(0.0))
            .round();
        let margin = (top as i32, left as i32);
        match self.panels.iter().position(|p| p.kind == kind) {
            Some(index)
                if self.panels[index].output != output
                    || (self.panels[index].size != size
                        && matches!(kind, Kind::Highlight | Kind::Buttons | Kind::Tether)) =>
            {
                self.panels.remove(index);
                self.create_panel(qh, kind, &output, Anchor::TOP | Anchor::LEFT, size, margin);
            }
            Some(index) => {
                let panel = &mut self.panels[index];
                if panel.margin != margin {
                    panel.margin = margin;
                    panel.layer.set_margin(margin.0, 0, 0, margin.1);
                    if panel.configured {
                        panel.layer.commit();
                    }
                }
            }
            None => self.create_panel(qh, kind, &output, Anchor::TOP | Anchor::LEFT, size, margin),
        }
        Some((top_left.0 - (rect.x + left), top_left.1 - (rect.y + top)))
    }

    fn sync_panels(&mut self, qh: &QueueHandle<Self>) {
        if !self.visible() {
            return;
        }
        if self.capture_held() {
            self.suspend();
            return;
        }
        self.ensure_edges(qh);

        if let Some(hl) = &self.highlight {
            let [rx, ry, rw, rh] = hl.rect;
            let cx = rx + rw * 0.5;
            let cy = ry + rh * 0.5;
            if let Some((_, out_rect)) = self.output_for((cx, cy)) {
                let x0 = (rx - HIGHLIGHT_PAD).max(out_rect.x);
                let y0 = (ry - HIGHLIGHT_PAD).max(out_rect.y);
                let x1 = (rx + rw + HIGHLIGHT_PAD).min(out_rect.x + out_rect.w);
                let y1 = (ry + rh + HIGHLIGHT_PAD).min(out_rect.y + out_rect.h);
                let w = ((x1 - x0).ceil() as u32).clamp(32, out_rect.w as u32);
                let h = ((y1 - y0).ceil() as u32).clamp(32, out_rect.h as u32);
                self.place(qh, Kind::Highlight, (w, h), (x0, y0), (cx, cy));
            }
        } else {
            self.panels.retain(|p| p.kind != Kind::Highlight);
        }

        if !self.button_highlights.is_empty() {
            let mut min_x = f32::INFINITY;
            let mut min_y = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let mut max_y = f32::NEG_INFINITY;
            for hl in &self.button_highlights {
                min_x = min_x.min(hl.rect[0]);
                min_y = min_y.min(hl.rect[1]);
                max_x = max_x.max(hl.rect[0] + hl.rect[2]);
                max_y = max_y.max(hl.rect[1] + hl.rect[3]);
            }
            let cx = (min_x + max_x) * 0.5;
            let cy = (min_y + max_y) * 0.5;
            if let Some((_, out_rect)) = self.output_for((cx, cy)) {
                let x0 = (min_x - HIGHLIGHT_PAD).max(out_rect.x);
                let y0 = (min_y - HIGHLIGHT_PAD).max(out_rect.y);
                let x1 = (max_x + HIGHLIGHT_PAD).min(out_rect.x + out_rect.w);
                let y1 = (max_y + HIGHLIGHT_PAD).min(out_rect.y + out_rect.h);
                let w = ((x1 - x0).ceil() as u32).clamp(32, out_rect.w as u32);
                let h = ((y1 - y0).ceil() as u32).clamp(32, out_rect.h as u32);
                self.place(qh, Kind::Buttons, (w, h), (x0, y0), (cx, cy));
            }
        } else {
            self.panels.retain(|p| p.kind != Kind::Buttons);
        }

        if let Some(tether) = &self.tether {
            let min_x = tether.from.0.min(tether.to.0) - TETHER_PAD;
            let min_y = tether.from.1.min(tether.to.1) - TETHER_PAD;
            let max_x = tether.from.0.max(tether.to.0) + TETHER_PAD;
            let max_y = tether.from.1.max(tether.to.1) + TETHER_PAD;
            let cx = (min_x + max_x) * 0.5;
            let cy = (min_y + max_y) * 0.5;
            if let Some((_, out_rect)) = self.output_for((cx, cy)) {
                let x0 = min_x.max(out_rect.x);
                let y0 = min_y.max(out_rect.y);
                let x1 = max_x.min(out_rect.x + out_rect.w);
                let y1 = max_y.min(out_rect.y + out_rect.h);
                let w = ((x1 - x0).ceil() as u32).clamp(24, out_rect.w as u32);
                let h = ((y1 - y0).ceil() as u32).clamp(24, out_rect.h as u32);
                self.place(qh, Kind::Tether, (w, h), (x0, y0), (cx, cy));
            }
        } else {
            self.panels.retain(|p| p.kind != Kind::Tether);
        }

        let half = CURSOR_SIZE * 0.5;
        let cursor = self.cursor_position();
        match cursor {
            Some((x, y)) => {
                let size = (CURSOR_SIZE as u32, CURSOR_SIZE as u32);
                self.place(qh, Kind::Cursor, size, (x - half, y - half), (x, y));
            }
            None => self.panels.retain(|p| p.kind != Kind::Cursor),
        }

        let label_target = cursor.or_else(|| {
            self.output_rects()
                .into_iter()
                .next()
                .map(|(_, r)| (r.x + r.w * 0.5, r.y + r.h * 0.45))
        });
        if let Some((cx, cy)) = label_target {
            if let Some((_, out_rect)) = self.output_for((cx, cy)) {
                let lw = LABEL_BOX_SIZE.0 as f32;
                let lh = LABEL_BOX_SIZE.1 as f32;
                let above_y = cy - lh - 8.0;
                let ly = if above_y >= out_rect.y + 8.0 {
                    above_y
                } else {
                    (cy + 28.0).min(out_rect.y + out_rect.h - lh - 6.0)
                };
                let lx = (cx - lw * 0.5).clamp(out_rect.x + 8.0, out_rect.x + out_rect.w - lw - 8.0);
                self.place(qh, Kind::CursorLabel, LABEL_BOX_SIZE, (lx, ly), (cx, cy));
            }
        } else {
            self.panels.retain(|p| p.kind != Kind::CursorLabel);
        }

        match (&self.keyboard, cursor) {
            (Some(_), Some((x, y))) => {
                let by = if let Some((_, out_rect)) = self.output_for((x, y)) {
                    if y + 32.0 + BUBBLE_SIZE.1 as f32 > out_rect.y + out_rect.h - 10.0 {
                        y - BUBBLE_SIZE.1 as f32 - 42.0
                    } else {
                        y + 28.0
                    }
                } else {
                    y + 28.0
                };
                self.place(qh, Kind::Bubble, BUBBLE_SIZE, (x + 14.0, by), (x, y));
            }
            _ => self.panels.retain(|p| p.kind != Kind::Bubble),
        }
    }

    fn tick(&mut self, qh: &QueueHandle<Self>) {
        if let Some(motion) = &self.motion {
            if motion.done() {
                self.cursor = Some(motion.position());
                self.motion = None;
            }
        }

        if let Some(pos) = self.base_cursor_position() {
            let moving = self.glide.is_some()
                || self.motion.is_some()
                || self
                    .highlight
                    .as_ref()
                    .is_some_and(|h| h.trace_cursor && h.progress() < 0.94);
            if moving {
                let push = self
                    .trail
                    .back()
                    .is_none_or(|(_, last)| (pos.0 - last.0).hypot(pos.1 - last.1) >= 3.0);
                if push {
                    self.trail.push_back((Instant::now(), pos));
                    while self.trail.len() > 16 {
                        self.trail.pop_front();
                    }
                }
            }
        }

        if let Some(glide) = &self.glide {
            if glide.done() {
                let to = glide.to;
                let press = glide.press;
                let double = glide.double;
                self.cursor = Some(to);
                self.glide = None;

                if let Some(drag) = self.pending_drag.take() {
                    self.tether = Some(Tether {
                        started: Instant::now(),
                        from: drag.from,
                        to: drag.to,
                        active_drag: true,
                    });
                    let g = Glide::new(
                        drag.from,
                        drag.to,
                        true,
                        false,
                        true,
                        true,
                        drag.glide_ms,
                        drag.speed,
                    );
                    self.action_hold_until = Some(Instant::now() + g.duration);
                    self.glide = Some(g);
                    self.pulse = Some(Pulse {
                        started: Instant::now(),
                        point: drag.from,
                        double: false,
                    });
                } else {
                    if let Some(t) = &mut self.tether {
                        t.active_drag = false;
                    }
                    if press {
                        self.pulse = Some(Pulse {
                            started: Instant::now(),
                            point: to,
                            double,
                        });
                    }
                }
            }
        }

        while self
            .trail
            .front()
            .is_some_and(|(at, _)| at.elapsed().as_secs_f32() > TRAIL_TTL)
        {
            self.trail.pop_front();
        }

        if self
            .pulse
            .as_ref()
            .is_some_and(|p| p.started.elapsed().as_secs_f32() > PULSE_DURATION)
        {
            self.pulse = None;
        }
        if self
            .scroll_fx
            .as_ref()
            .is_some_and(|s| s.started.elapsed().as_secs_f32() > SCROLL_DURATION)
        {
            self.scroll_fx = None;
        }
        if let Some(hl) = &self.highlight {
            let max_dur = if hl.trace_cursor {
                hl.duration.as_secs_f32() + 0.35
            } else {
                hl.duration.as_secs_f32()
            };
            if hl.started.elapsed().as_secs_f32() > max_dur {
                if hl.trace_cursor {
                    self.cursor = hl.perimeter_cursor_pos().or(self.cursor);
                }
                self.highlight = None;
            }
        }
        self.button_highlights
            .retain(|hl| hl.started.elapsed() <= hl.duration);
        if self
            .tether
            .as_ref()
            .is_some_and(|t| !t.active_drag && t.started.elapsed().as_secs_f32() > TETHER_DURATION)
        {
            self.tether = None;
        }
        if self
            .keyboard
            .as_ref()
            .is_some_and(|(at, _)| at.elapsed().as_secs_f32() > KEYS_SHOWN)
        {
            self.keyboard = None;
        }

        if !self.action_in_flight() {
            if let Some(next_ev) = self.queue.pop_front() {
                self.start_action(next_ev, qh);
                return;
            }
        }

        let hold_idle = matches!(self.state.as_str(), "waiting" | "thinking") || !self.queue.is_empty();
        if !hold_idle && self.fading.is_none() && self.last_action.elapsed() >= IDLE_BEFORE_FADE {
            self.fading = Some(Instant::now());
        }
        if self
            .fading
            .is_some_and(|at| at.elapsed().as_secs_f32() >= FADE_OUT)
        {
            self.hide();
        } else if self.visible() {
            self.sync_panels(qh);
            self.render_all();
        }
    }

    fn ensure_animation(&mut self) {
        if self.animating || !self.visible() {
            return;
        }
        self.animating = true;
        let _ = self
            .handle
            .insert_source(Timer::from_duration(FRAME), |_, _, app| {
                let qh = app.qh();
                app.tick(&qh);
                if app.visible() {
                    let next = if app.busy() { FRAME } else { RESTING_FRAME };
                    TimeoutAction::ToDuration(next)
                } else {
                    app.animating = false;
                    TimeoutAction::Drop
                }
            });
    }

    fn render_all(&mut self) {
        for i in 0..self.panels.len() {
            self.render(i);
        }
    }

    fn sprite(&mut self, kind: CursorKind, color: Color, scale: f32) -> Option<(Pixmap, (f32, f32))> {
        let mut hasher = DefaultHasher::new();
        kind.hash(&mut hasher);
        let c8 = color.to_color_u8();
        (c8.red(), c8.green(), c8.blue()).hash(&mut hasher);
        ((scale * 120.0).round() as u32).hash(&mut hasher);
        let key = hasher.finish();
        if self.sprite.as_ref().map(|(k, _)| *k) != Some(key) {
            self.sprite = cursor::build_cursor(kind, color, scale).map(|c| (key, c));
        }
        self.sprite
            .as_ref()
            .map(|(_, c)| (c.pixmap.clone(), c.hotspot))
    }

    fn render(&mut self, index: usize) {
        let Some(panel) = self.panels.get(index) else {
            return;
        };
        if !panel.configured || panel.size.0 == 0 || panel.size.1 == 0 {
            return;
        }
        let (kind, size, scale, margin) = (panel.kind, panel.size, panel.scale, panel.margin);
        let Some(rect) = self.rect_of(&panel.output) else {
            return;
        };

        let alpha = self.opacity();
        let color = self.accent_color();
        let elapsed_total = self.shown_at.elapsed().as_secs_f32();
        let panel_origin = (rect.x + margin.1 as f32, rect.y + margin.0 as f32);
        let cursor_pt = self.cursor_position();

        let dragging_now = self.glide.as_ref().is_some_and(|g| g.is_drag)
            || self.tether.as_ref().is_some_and(|t| t.active_drag);
        let cursor_kind = tool_cursor_kind(&self.tool, dragging_now);

        let bank = self.glide.as_ref().map_or(0.0, Glide::bank_deg);

        let press_scale = self.pulse.as_ref().map_or(1.0, |p| {
            let age = p.started.elapsed().as_secs_f32();
            if age < 0.09 {
                0.84
            } else if age < 0.17 {
                1.05 - 0.05 * ((age - 0.09) / 0.08)
            } else if p.double && age > 0.18 && age < 0.28 {
                0.85
            } else {
                1.0
            }
        });

        let pulse_t = self.pulse.as_ref().map(|p| {
            (
                (p.started.elapsed().as_secs_f32() / PULSE_DURATION).clamp(0.0, 1.0),
                (p.point.0 - panel_origin.0, p.point.1 - panel_origin.1),
                p.double,
            )
        });

        let scroll_t = self.scroll_fx.as_ref().map(|s| {
            (
                (s.started.elapsed().as_secs_f32() / SCROLL_DURATION).clamp(0.0, 1.0),
                (s.point.0 - panel_origin.0, s.point.1 - panel_origin.1),
                s.delta,
            )
        });

        let edge_phase = (elapsed_total * 0.11) % 1.0;
        let breath = if self.settling() || self.spinner_active() {
            0.78 + 0.22 * (elapsed_total * PI * 0.8).sin().abs()
        } else {
            0.78
        };

        let spin_phase = if self.spinner_active() {
            (elapsed_total * 0.90) % 1.0
        } else {
            0.0
        };

        let blink = self
            .keyboard
            .as_ref()
            .is_some_and(|(at, _)| ((at.elapsed().as_secs_f32() * 2.5) as u32).is_multiple_of(2));
        let keyboard_alpha = self.keyboard.as_ref().map_or(0.0, |(at, _)| {
            let age = at.elapsed().as_secs_f32();
            (age / 0.12).min(1.0) * ((KEYS_SHOWN - age) / 0.3).clamp(0.0, 1.0)
        });
        let typing_reveal = self
            .keyboard
            .as_ref()
            .map_or(1.0, |(at, _)| (at.elapsed().as_secs_f32() / TYPE_REVEAL_SECS).clamp(0.0, 1.0));

        let mut signature = DefaultHasher::new();
        kind.hash(&mut signature);
        size.hash(&mut signature);
        ((scale * 120.0).round() as u32).hash(&mut signature);
        ((alpha * 100.0).round() as u32).hash(&mut signature);
        let c8 = color.to_color_u8();
        (c8.red(), c8.green(), c8.blue()).hash(&mut signature);
        self.background.hash(&mut signature);
        self.state.hash(&mut signature);

        match kind {
            Kind::Edge(_) => {
                ((edge_phase * 72.0) as u32, (breath * 20.0) as u32).hash(&mut signature);
            }
            Kind::Cursor => {
                let Some(point) = cursor_pt else { return };
                let tip = (point.0 - panel_origin.0, point.1 - panel_origin.1);
                cursor_kind.hash(&mut signature);
                ((tip.0 * 4.0) as i32, (tip.1 * 4.0) as i32).hash(&mut signature);
                ((bank * 10.0) as i32, (press_scale * 100.0) as i32).hash(&mut signature);
                self.trail.len().hash(&mut signature);
                if let Some((_, p_last)) = self.trail.back() {
                    ((p_last.0 * 2.0) as i32, (p_last.1 * 2.0) as i32).hash(&mut signature);
                }
                pulse_t.map(|(t, _, d)| ((t * 60.0) as u32, d)).hash(&mut signature);
                scroll_t.map(|(t, _, _)| (t * 45.0) as u32).hash(&mut signature);
            }
            Kind::Buttons => {
                self.button_highlights.len().hash(&mut signature);
                for hl in &self.button_highlights {
                    let age = (hl.started.elapsed().as_secs_f32() * 35.0) as u32;
                    (
                        age,
                        hl.rect[0] as i32,
                        hl.rect[1] as i32,
                        hl.rect[2] as i32,
                        hl.rect[3] as i32,
                    )
                        .hash(&mut signature);
                }
            }
            Kind::Highlight => {
                if let Some(hl) = &self.highlight {
                    let hz = if hl.rect[2] * hl.rect[3] > 800_000.0 { 30.0 } else { 55.0 };
                    let age = (hl.started.elapsed().as_secs_f32() * hz) as u32;
                    (age, hl.style as u8).hash(&mut signature);
                }
            }
            Kind::Tether => {
                if let Some(t) = &self.tether {
                    let age = (t.started.elapsed().as_secs_f32() * 50.0) as u32;
                    let cur = cursor_pt.unwrap_or(t.to);
                    (age, (cur.0 * 2.0) as i32, (cur.1 * 2.0) as i32).hash(&mut signature);
                }
            }
            Kind::CursorLabel => {
                (
                    self.tool.as_str(),
                    self.label.as_deref(),
                    (spin_phase * 40.0) as u32,
                    self.spinner_active(),
                )
                    .hash(&mut signature);
                self.fonts.get().is_some().hash(&mut signature);
            }
            Kind::Bubble => {
                (
                    (keyboard_alpha * 50.0) as u32,
                    (typing_reveal * 40.0) as u32,
                    blink,
                )
                    .hash(&mut signature);
                self.fonts.get().is_some().hash(&mut signature);
                match self.keyboard.as_ref().map(|(_, k)| k) {
                    Some(Keyboard::Keys(keys)) => keys.hash(&mut signature),
                    Some(Keyboard::Text(text)) => text.hash(&mut signature),
                    None => {}
                }
            }
        }

        let signature = signature.finish();
        if self.panels[index].drawn == Some(signature) {
            return;
        }

        let (pw, ph) = (
            (size.0 as f32 * scale).round().max(1.0) as u32,
            (size.1 as f32 * scale).round().max(1.0) as u32,
        );
        let Some(mut pixmap) = Pixmap::new(pw, ph) else {
            return;
        };

        match kind {
            Kind::Edge(edge) => {
                draw::edge_google_border(&mut pixmap, edge.edge(), edge_phase, alpha * breath);
            }
            Kind::Buttons => {
                for hl in &self.button_highlights {
                    let age = hl.started.elapsed().as_secs_f32();
                    let dur = hl.duration.as_secs_f32();
                    let fade = (age / 0.10).min(1.0) * ((dur - age) / 0.35).clamp(0.0, 1.0);
                    let pulse = 0.78 + 0.22 * (age * 4.5).sin();
                    let local_rect = (
                        hl.rect[0] - panel_origin.0,
                        hl.rect[1] - panel_origin.1,
                        hl.rect[2],
                        hl.rect[3],
                    );
                    draw::highlight_box(
                        &mut pixmap,
                        scale,
                        local_rect,
                        draw::with_alpha(hl.color, pulse),
                        alpha * fade,
                    );
                }
            }
            Kind::Highlight => {
                if let Some(hl) = &self.highlight {
                    let t = hl.progress();
                    let age = hl.started.elapsed().as_secs_f32();
                    let max_dur = if hl.trace_cursor {
                        hl.duration.as_secs_f32() + 0.35
                    } else {
                        hl.duration.as_secs_f32()
                    };
                    let fade = (age / 0.12).min(1.0) * ((max_dur - age) / 0.28).clamp(0.0, 1.0);
                    let local_rect = (
                        hl.rect[0] - panel_origin.0,
                        hl.rect[1] - panel_origin.1,
                        hl.rect[2],
                        hl.rect[3],
                    );
                    match hl.style {
                        TraceStyle::Button => {
                            let pulse = 0.78 + 0.22 * (age * 4.5).sin();
                            draw::highlight_box(
                                &mut pixmap,
                                scale,
                                local_rect,
                                draw::with_alpha(hl.color, pulse),
                                alpha * fade,
                            );
                        }
                        TraceStyle::Inspect | TraceStyle::Window => {
                            let traced = draw::inset_rect(local_rect);
                            let trace_p = if matches!(hl.style, TraceStyle::Inspect) {
                                ((t - 0.15) / 0.80).clamp(0.0, 1.0)
                            } else {
                                ((t - 0.16) / 0.56).clamp(0.0, 1.0)
                            };
                            draw::inspection_trace(
                                &mut pixmap,
                                scale,
                                traced,
                                ease_in_out(trace_p),
                                0.0,
                                edge_phase,
                                hl.color,
                                matches!(hl.style, TraceStyle::Inspect),
                                alpha * fade,
                            );
                            for (idx, pt) in hl.points.iter().enumerate() {
                                let delay = 0.25 + (idx as f32 / hl.points.len().max(1) as f32) * 0.45;
                                if t > delay {
                                    let p_age = ((t - delay) / 0.25).clamp(0.0, 1.0);
                                    let pip_col = draw::google_color_at(idx as f32 * 0.25);
                                    let lx = pt[0] - panel_origin.0;
                                    let ly = pt[1] - panel_origin.1;
                                    draw::circle(
                                        &mut pixmap,
                                        scale,
                                        (lx, ly),
                                        3.2 * (1.0 - p_age * 0.25),
                                        draw::with_alpha(pip_col, 0.9 * (1.0 - p_age * 0.35) * alpha * fade),
                                    );
                                }
                            }
                        }
                        TraceStyle::Zoom => {
                            let traced = draw::inset_rect(local_rect);
                            let trace_p = ((t - 0.16) / 0.54).clamp(0.0, 1.0);
                            draw::inspection_trace(
                                &mut pixmap,
                                scale,
                                traced,
                                ease_in_out(trace_p),
                                0.0,
                                edge_phase,
                                hl.color,
                                true,
                                alpha * fade,
                            );
                            if let Some(fp) = hl.focus_point {
                                let snap = ((t - 0.55) / 0.35).clamp(0.0, 1.0);
                                if snap > 0.0 {
                                    let rad = 26.0 - 14.0 * ease_in_out(snap);
                                    draw::zoom_reticle(
                                        &mut pixmap,
                                        scale,
                                        (fp.0 - panel_origin.0, fp.1 - panel_origin.1),
                                        rad,
                                        draw::with_alpha(draw::google_blue(), 0.92 * snap * alpha * fade),
                                    );
                                }
                            }
                        }
                    }
                }
            }
            Kind::Tether => {
                if let Some(t) = &self.tether {
                    let age = t.started.elapsed().as_secs_f32();
                    let fade = if t.active_drag {
                        1.0
                    } else {
                        ((TETHER_DURATION - age) / 0.30).clamp(0.0, 1.0)
                    };
                    let to = cursor_pt.unwrap_or(t.to);
                    let from_local = (t.from.0 - panel_origin.0, t.from.1 - panel_origin.1);
                    let to_local = (to.0 - panel_origin.0, to.1 - panel_origin.1);
                    let phase = (age * 1.9) % 1.0;
                    draw::drag_tether(
                        &mut pixmap,
                        scale,
                        from_local,
                        to_local,
                        phase,
                        color,
                        alpha * fade,
                    );
                }
            }
            Kind::Cursor => {
                if self.trail.len() >= 2 {
                    let local_pts: Vec<((f32, f32), f32)> = self
                        .trail
                        .iter()
                        .filter_map(|(at, pt)| {
                            let age_fade =
                                (1.0 - at.elapsed().as_secs_f32() / TRAIL_TTL).clamp(0.0, 1.0);
                            let lx = pt.0 - panel_origin.0;
                            let ly = pt.1 - panel_origin.1;
                            if lx >= 0.0 && lx <= size.0 as f32 && ly >= 0.0 && ly <= size.1 as f32
                            {
                                Some(((lx, ly), age_fade))
                            } else {
                                None
                            }
                        })
                        .collect();
                    draw::trail_ribbon(&mut pixmap, scale, &local_pts, color, alpha);
                }

                if let Some((t, center, double)) = pulse_t {
                    let ease1 = 1.0 - (1.0 - t).powi(3);
                    let r1 = 5.0 + 21.0 * ease1;
                    draw::ring(
                        &mut pixmap,
                        scale,
                        center,
                        r1,
                        2.0,
                        draw::with_alpha(color, 0.90 * (1.0 - t) * alpha),
                    );
                    if t < 0.28 {
                        let flash = 1.0 - (t / 0.28);
                        draw::circle(
                            &mut pixmap,
                            scale,
                            center,
                            4.5 * (1.0 - flash * 0.35),
                            draw::with_alpha(color, 0.35 * flash * alpha),
                        );
                    }
                    if double && t > 0.18 {
                        let t2 = ((t - 0.18) / 0.82).clamp(0.0, 1.0);
                        let ease2 = 1.0 - (1.0 - t2).powi(2);
                        let r2 = 5.0 + 17.0 * ease2;
                        draw::ring(
                            &mut pixmap,
                            scale,
                            center,
                            r2,
                            1.8,
                            draw::with_alpha(draw::google_red(), 0.88 * (1.0 - t2) * alpha),
                        );
                    }
                }

                if let Some((t, center, delta)) = scroll_t {
                    let fade = (t / 0.12).min(1.0) * (1.0 - t).clamp(0.0, 1.0);
                    let offset_center = (center.0 + 16.0, center.1 + 16.0);
                    draw::scroll_chevrons(
                        &mut pixmap,
                        scale,
                        offset_center,
                        (delta[0], delta[1]),
                        (t * 2.5) % 1.0,
                        draw::with_alpha(color, 0.92 * fade * alpha),
                    );
                }

                if let Some(point) = cursor_pt {
                    let tip = (point.0 - panel_origin.0, point.1 - panel_origin.1);
                    if let Some((cursor_pm, hotspot)) = self.sprite(cursor_kind, color, scale) {
                        draw::draw_cursor_pixmap(
                            &mut pixmap,
                            &cursor_pm,
                            hotspot,
                            scale,
                            tip,
                            bank,
                            press_scale,
                            alpha,
                        );
                    }
                }
            }
            Kind::CursorLabel => {
                self.draw_cursor_label(&mut pixmap, scale, size, color, alpha, spin_phase)
            }
            Kind::Bubble => self.draw_bubble(
                &mut pixmap,
                scale,
                color,
                alpha * keyboard_alpha,
                blink,
                typing_reveal,
            ),
        }

        let panel = &mut self.panels[index];
        let Ok((buffer, canvas)) = self.pool.create_buffer(
            pw as i32,
            ph as i32,
            pw as i32 * 4,
            wl_shm::Format::Argb8888,
        ) else {
            return;
        };
        draw::to_argb8888(&pixmap, canvas);
        let surface = panel.layer.wl_surface();
        match &panel.viewport {
            Some(viewport) => viewport.set_destination(size.0 as i32, size.1 as i32),
            None => surface.set_buffer_scale(scale.round().max(1.0) as i32),
        }
        surface.damage_buffer(0, 0, pw as i32, ph as i32);
        if buffer.attach_to(surface).is_ok() {
            panel.layer.commit();
            panel.drawn = Some(signature);
        }
    }

    fn draw_cursor_label(
        &self,
        pixmap: &mut Pixmap,
        scale: f32,
        size: (u32, u32),
        color: Color,
        alpha: f32,
        spin_phase: f32,
    ) {
        let caption = action_caption(
            &self.tool,
            &self.state,
            self.label.as_deref(),
            self.background,
        );
        let h = 24.0;
        let y = (size.1 as f32 - h) * 0.5;

        let Some(fonts) = self.fonts.get() else {
            let w = 44.0;
            let x = (size.0 as f32 - w) * 0.5;
            draw::panel(
                pixmap,
                scale,
                (x, y, w, h),
                h * 0.5,
                Color::from_rgba(0.07, 0.08, 0.11, 0.92 * alpha).unwrap_or(Color::BLACK),
                white(0.14 * alpha),
                0.30 * alpha,
            );
            let (start, sweep) = draw::spinner_angles(spin_phase);
            draw::spinner_arc(
                pixmap,
                scale,
                (x + w * 0.5, y + h * 0.5),
                4.8,
                1.7,
                start,
                sweep,
                draw::with_alpha(color, alpha),
            );
            return;
        };

        let font_size = 11.5;
        let (ascent, line_h) = font::line_metrics(&fonts.semibold, font_size);
        let max_text_w = size.0 as f32 - 42.0;
        let mut shown = caption;
        let mut text_w = font::measure(&fonts.semibold, font_size, &shown);
        if text_w > max_text_w {
            let mut chars: Vec<char> = shown.chars().collect();
            while chars.len() > 3 {
                chars.pop();
                let cand: String = chars.iter().collect::<String>() + "…";
                let cw = font::measure(&fonts.semibold, font_size, &cand);
                if cw <= max_text_w {
                    shown = cand;
                    text_w = cw;
                    break;
                }
            }
        }

        let pad_left = 10.0;
        let indicator_w = 14.0;
        let pad_right = 11.0;
        let w = (pad_left + indicator_w + text_w + pad_right).min(size.0 as f32 - 4.0);
        let x = (size.0 as f32 - w) * 0.5;

        draw::panel(
            pixmap,
            scale,
            (x, y, w, h),
            h * 0.5,
            Color::from_rgba(0.07, 0.08, 0.11, 0.92 * alpha).unwrap_or(Color::BLACK),
            draw::mix_color(white(0.16), color, 0.35),
            0.32 * alpha,
        );

        let dot_center = (x + pad_left + 4.5, y + h * 0.5);
        if self.spinner_active() {
            let (start, sweep) = draw::spinner_angles(spin_phase);
            let spin_col = if self.state == "waiting" {
                draw::google_color_at(spin_phase)
            } else {
                color
            };
            draw::spinner_arc(
                pixmap,
                scale,
                dot_center,
                4.2,
                1.6,
                start,
                sweep,
                draw::with_alpha(spin_col, 0.95 * alpha),
            );
        } else {
            draw::circle(
                pixmap,
                scale,
                dot_center,
                3.2,
                draw::with_alpha(color, 0.96 * alpha),
            );
        }

        let baseline = y + (h - line_h) * 0.5 + ascent;
        font::draw(
            pixmap,
            &fonts.semibold,
            font_size * scale,
            ((x + pad_left + indicator_w) * scale, baseline * scale),
            &shown,
            white(0.94 * alpha),
        );
    }

    fn draw_bubble(
        &self,
        pixmap: &mut Pixmap,
        scale: f32,
        color: Color,
        alpha: f32,
        blink: bool,
        typing_reveal: f32,
    ) {
        let Some((_, keyboard)) = &self.keyboard else {
            return;
        };
        let Some(fonts) = self.fonts.get() else {
            return;
        };
        let font_size = 12.0;
        let (ascent, line) = font::line_metrics(&fonts.regular, font_size);
        let pad = 8.0;
        let h = line + pad * 2.0;
        let (x, y) = (4.0, 4.0);

        match keyboard {
            Keyboard::Keys(keys) => {
                let cap_pad = 7.0;
                let plus_w = font::measure(&fonts.regular, 11.0, "+");
                let widths: Vec<f32> = keys
                    .iter()
                    .map(|k| font::measure(&fonts.semibold, font_size, k) + cap_pad * 2.0)
                    .collect();
                let gaps = keys.len().saturating_sub(1) as f32 * (plus_w + 8.0);
                let w = pad * 2.0 + widths.iter().sum::<f32>() + gaps;
                self.bubble_frame(pixmap, scale, (x, y, w, h), color, alpha);

                let mut cx = x + pad;
                let cap_h = line + 3.0;
                let cap_y = y + (h - cap_h) * 0.5;
                for (i, (key, width)) in keys.iter().zip(&widths).enumerate() {
                    if i > 0 {
                        cx += 4.0;
                        font::draw(
                            pixmap,
                            &fonts.regular,
                            11.0 * scale,
                            (cx * scale, (cap_y + 1.5 + ascent) * scale),
                            "+",
                            white(0.50 * alpha),
                        );
                        cx += plus_w + 4.0;
                    }
                    draw::fill_rounded(
                        pixmap,
                        scale,
                        (cx, cap_y + 1.5, *width, cap_h),
                        5.0,
                        Color::from_rgba(0.0, 0.0, 0.0, 0.55 * alpha).unwrap_or(Color::BLACK),
                    );
                    draw::fill_rounded(
                        pixmap,
                        scale,
                        (cx, cap_y, *width, cap_h),
                        5.0,
                        Color::from_rgba(1.0, 1.0, 1.0, 0.10 * alpha).unwrap_or(Color::WHITE),
                    );
                    draw::stroke_rounded(
                        pixmap,
                        scale,
                        (cx, cap_y, *width, cap_h),
                        5.0,
                        1.0,
                        draw::with_alpha(color, 0.50 * alpha),
                    );
                    font::draw(
                        pixmap,
                        &fonts.semibold,
                        font_size * scale,
                        ((cx + cap_pad) * scale, (cap_y + 1.5 + ascent) * scale),
                        key,
                        white(0.95 * alpha),
                    );
                    cx += width;
                }
            }
            Keyboard::Text(text) => {
                let chars: Vec<char> = text.chars().collect();
                let visible_count = ((chars.len() as f32 * typing_reveal).ceil() as usize)
                    .max(1)
                    .min(chars.len());
                let partial: &[char] = &chars[..visible_count];
                let shown: String = if partial.len() > 36 {
                    std::iter::once('…')
                        .chain(partial[partial.len() - 36..].iter().copied())
                        .collect()
                } else {
                    partial.iter().collect()
                };
                let text_w = font::measure(&fonts.regular, font_size, &shown);
                let w = (pad + text_w + 8.0 + pad).min(BUBBLE_SIZE.0 as f32 - 8.0);
                self.bubble_frame(pixmap, scale, (x, y, w, h), color, alpha);
                let baseline = y + pad + ascent;
                let tx = x + pad;
                font::draw(
                    pixmap,
                    &fonts.regular,
                    font_size * scale,
                    (tx * scale, baseline * scale),
                    &shown,
                    white(0.95 * alpha),
                );
                if blink {
                    draw::fill_rounded(
                        pixmap,
                        scale,
                        (tx + text_w + 2.5, y + pad, 2.0, line),
                        1.0,
                        draw::with_alpha(color, alpha),
                    );
                }
            }
        }
    }

    fn bubble_frame(
        &self,
        pixmap: &mut Pixmap,
        scale: f32,
        rect: (f32, f32, f32, f32),
        color: Color,
        alpha: f32,
    ) {
        draw::panel(
            pixmap,
            scale,
            rect,
            9.0,
            Color::from_rgba(0.07, 0.08, 0.11, 0.92 * alpha).unwrap_or(Color::BLACK),
            draw::mix_color(white(0.16), color, 0.35),
            0.30 * alpha,
        );
    }

    fn panel_for_surface(&self, surface: &WlSurface) -> Option<usize> {
        self.panels
            .iter()
            .position(|p| p.layer.wl_surface() == surface)
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &WlSurface,
        factor: i32,
    ) {
        if self.fractional.is_some() {
            return;
        }
        if let Some(index) = self.panel_for_surface(surface) {
            self.panels[index].scale = factor.max(1) as f32;
            self.panels[index].drawn = None;
            self.render(index);
        }
    }

    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: wayland_client::protocol::wl_output::Transform,
    ) {
    }

    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlSurface, _: u32) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlSurface, _: &WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlSurface, _: &WlOutput) {}
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, output: WlOutput) {
        self.panels.retain(|panel| panel.output != output);
    }
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        self.panels.retain(|panel| &panel.layer != layer);
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        let Some(index) = self.panels.iter().position(|panel| &panel.layer == layer) else {
            return;
        };
        let panel = &mut self.panels[index];
        let (w, h) = configure.new_size;
        if w > 0 {
            panel.size.0 = w;
        }
        if h > 0 {
            panel.size.1 = h;
        }
        panel.configured = true;
        panel.drawn = None;
        self.render(index);
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState];
}

struct Quiet;

impl Dispatch2<WpViewporter, App> for Quiet {
    fn event(
        &self,
        _: &mut App,
        _: &WpViewporter,
        _: <WpViewporter as wayland_client::Proxy>::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
    }
}

impl Dispatch2<WpViewport, App> for Quiet {
    fn event(
        &self,
        _: &mut App,
        _: &WpViewport,
        _: <WpViewport as wayland_client::Proxy>::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
    }
}

impl Dispatch2<WpFractionalScaleManagerV1, App> for Quiet {
    fn event(
        &self,
        _: &mut App,
        _: &WpFractionalScaleManagerV1,
        _: <WpFractionalScaleManagerV1 as wayland_client::Proxy>::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
    }
}

struct ScaleOf(WlSurface);

impl Dispatch2<WpFractionalScaleV1, App> for ScaleOf {
    fn event(
        &self,
        app: &mut App,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            if let Some(index) = app.panel_for_surface(&self.0) {
                app.panels[index].scale = scale as f32 / 120.0;
                app.panels[index].drawn = None;
                app.render(index);
            }
        }
    }
}

delegate_registry!(App);
smithay_client_toolkit::delegate_dispatch2!(App);

fn send_demo_sequence(sock_path: PathBuf) {
    let Ok(sock) = UnixDatagram::unbound() else {
        return;
    };
    let emit = |ev: OverlayEvent| {
        if let Ok(bytes) = serde_json::to_vec(&ev) {
            let _ = sock.send_to(&bytes, &sock_path);
        }
    };
    let ru = is_ru_locale();

    std::thread::sleep(Duration::from_millis(120));

    emit(OverlayEvent {
        agent: "Antigravity".into(),
        tool: "screenshot".into(),
        state: Some("reading".into()),
        label: Some(if ru { "Снимаю область окна" } else { "Capturing window" }.into()),
        rect: Some([340.0, 200.0, 820.0, 520.0]),
        ..Default::default()
    });
    std::thread::sleep(Duration::from_millis(1900));

    emit(OverlayEvent {
        agent: "Antigravity".into(),
        tool: "zoom".into(),
        state: Some("reading".into()),
        label: Some(if ru { "Приближаю кнопку" } else { "Zooming in" }.into()),
        x: Some(680.0),
        y: Some(360.0),
        rect: Some([460.0, 240.0, 440.0, 260.0]),
        ..Default::default()
    });
    std::thread::sleep(Duration::from_millis(1600));

    for (label_ru, label_en, cx, cy, dbl) in [
        ("Нажимаю «Файл»", "Clicking «File»", 480.0, 260.0, false),
        ("Нажимаю «Открыть»", "Clicking «Open»", 640.0, 340.0, false),
        ("Выбираю проект", "Opening project", 820.0, 440.0, true),
    ] {
        emit(OverlayEvent {
            agent: "Antigravity".into(),
            tool: if dbl { "double_click" } else { "click_ui" }.into(),
            state: Some("acting".into()),
            label: Some(if ru { label_ru } else { label_en }.into()),
            x: Some(cx),
            y: Some(cy),
            rect: Some([cx - 56.0, cy - 18.0, 112.0, 36.0]),
            double: dbl,
            ..Default::default()
        });
        std::thread::sleep(Duration::from_millis(240));
    }

    emit(OverlayEvent {
        agent: "Antigravity".into(),
        tool: "type".into(),
        state: Some("acting".into()),
        label: Some(if ru { "Печатаю команду" } else { "Typing command" }.into()),
        x: Some(980.0),
        y: Some(500.0),
        text: Some("cargo test --release".into()),
        ..Default::default()
    });

    emit(OverlayEvent {
        agent: "Antigravity".into(),
        tool: "key".into(),
        state: Some("acting".into()),
        label: Some(if ru { "Жму Ctrl + Enter" } else { "Pressing Ctrl + Enter" }.into()),
        keys: vec!["Ctrl".into(), "Enter".into()],
        ..Default::default()
    });

    emit(OverlayEvent {
        agent: "Antigravity".into(),
        tool: "drag".into(),
        state: Some("acting".into()),
        label: Some(if ru { "Перетаскиваю панель" } else { "Dragging panel" }.into()),
        from_x: Some(520.0),
        from_y: Some(600.0),
        x: Some(1180.0),
        y: Some(420.0),
        ..Default::default()
    });

    emit(OverlayEvent {
        agent: "Antigravity".into(),
        tool: "scroll".into(),
        state: Some("acting".into()),
        label: Some(if ru { "Листаю вниз" } else { "Scrolling down" }.into()),
        x: Some(1180.0),
        y: Some(420.0),
        scroll: Some([0.0, -5.0]),
        ..Default::default()
    });

    emit(OverlayEvent {
        demo_done: true,
        ..Default::default()
    });
}

fn run(demo: bool) -> Result<(), String> {
    let dir = runtime_dir().ok_or("XDG_RUNTIME_DIR is not set")?;
    fs::create_dir_all(&dir).map_err(|e| format!("create runtime dir {}: {e}", dir.display()))?;
    let path = if demo {
        dir.join(format!("overlay-demo-{}.sock", std::process::id()))
    } else {
        dir.join("overlay.sock")
    };

    let _instance_lock = if !demo {
        let lock = File::create(path.with_extension("lock"))
            .map_err(|e| format!("lock file: {e}"))?;
        if lock.try_lock().is_err() {
            return Ok(());
        }
        Some(lock)
    } else {
        None
    };

    let capture_lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(capture_lock_path(&path))
        .map_err(|e| format!("capture lock file: {e}"))?;

    let conn = Connection::connect_to_env().map_err(|e| format!("no Wayland session: {e}"))?;
    let (globals, mut queue) = registry_queue_init(&conn).map_err(|e| e.to_string())?;
    let qh = queue.handle();
    let compositor = CompositorState::bind(&globals, &qh).map_err(|e| e.to_string())?;
    let layer_shell =
        LayerShell::bind(&globals, &qh).map_err(|_| "the compositor has no wlr-layer-shell")?;
    let shm = Shm::bind(&globals, &qh).map_err(|e| e.to_string())?;
    let pool = SlotPool::new(512 * 512 * 4, &shm).map_err(|e| e.to_string())?;
    let viewporter = globals.bind::<WpViewporter, _, _>(&qh, 1..=1, Quiet).ok();
    let fractional = viewporter.as_ref().and_then(|_| {
        globals
            .bind::<WpFractionalScaleManagerV1, _, _>(&qh, 1..=1, Quiet)
            .ok()
    });

    let mut event_loop: EventLoop<'static, App> =
        EventLoop::try_new().map_err(|e| e.to_string())?;
    let handle = event_loop.handle();
    let fonts = Arc::new(OnceLock::new());
    {
        let fonts = Arc::clone(&fonts);
        std::thread::spawn(move || {
            if let Some(loaded) = font::Fonts::load() {
                let _ = fonts.set(loaded);
            }
        });
    }

    let mut app = App {
        registry: RegistryState::new(&globals),
        outputs: OutputState::new(&globals, &qh),
        compositor,
        layer_shell,
        shm,
        pool,
        viewporter,
        fractional,
        fonts,
        handle: handle.clone(),
        qh: qh.clone(),
        panels: Vec::new(),
        active: false,
        agent: "Antigravity".to_string(),
        tool: String::new(),
        state: "acting".to_string(),
        label: None,
        background: false,
        queue: VecDeque::new(),
        action_hold_until: None,
        pending_drag: None,
        cursor: None,
        glide: None,
        motion: None,
        trail: VecDeque::new(),
        pulse: None,
        scroll_fx: None,
        highlight: None,
        button_highlights: Vec::new(),
        tether: None,
        keyboard: None,
        last_action: Instant::now(),
        shown_at: Instant::now(),
        fading: None,
        removed_at: None,
        capture_lock,
        watching_hold: false,
        sprite: None,
        motion_seq: 0,
        animating: false,
        exit: false,
    };

    for _ in 0..2 {
        queue.roundtrip(&mut app).map_err(|e| e.to_string())?;
    }
    WaylandSource::new(conn, queue)
        .insert(handle.clone())
        .map_err(|e| e.to_string())?;

    let _ = fs::remove_file(&path);
    let socket = UnixDatagram::bind(&path)
        .map_err(|e| format!("bind {}: {e}", path.display()))?;
    socket.set_nonblocking(true).map_err(|e| e.to_string())?;

    handle
        .insert_source(
            Generic::new(socket, Interest::READ, Mode::Level),
            |_, socket, app| {
                let mut buf = [0u8; 8192];
                let qh = app.qh();
                while let Ok((len, sender)) = socket.recv_from(&mut buf) {
                    let Ok(event) = serde_json::from_slice::<OverlayEvent>(&buf[..len]) else {
                        continue;
                    };
                    match event.capture {
                        Some(Capture::Begin) => {
                            let shown = app.on_screen();
                            app.suspend();
                            let reply = if shown {
                                CAPTURE_REPLY_SHOWN
                            } else {
                                CAPTURE_REPLY_EMPTY
                            };
                            let _ = socket.send_to_addr(reply, &sender);
                        }
                        Some(Capture::End) if !app.capture_held() => app.resume(&qh),
                        Some(Capture::End) => {}
                        None if event.demo_done => app.on_event(event, &qh),
                        None if !event.tool.is_empty() => app.on_event(event, &qh),
                        None => {}
                    }
                }
                Ok(PostAction::Continue)
            },
        )
        .map_err(|e| e.to_string())?;

    if demo {
        let demo_sock = path.clone();
        std::thread::spawn(move || send_demo_sequence(demo_sock));
        handle
            .insert_source(Timer::from_duration(Duration::from_millis(200)), |_, _, app| {
                if !app.visible() && app.shown_at.elapsed() > Duration::from_secs(2) {
                    app.exit = true;
                    return TimeoutAction::Drop;
                }
                if app.last_action.elapsed() > Duration::from_secs(26) {
                    app.exit = true;
                    return TimeoutAction::Drop;
                }
                TimeoutAction::ToDuration(Duration::from_millis(120))
            })
            .map_err(|e| e.to_string())?;
    } else {
        handle
            .insert_source(Timer::from_duration(EXIT_AFTER_IDLE), |_, _, app| {
                if !app.visible() && app.last_action.elapsed() >= EXIT_AFTER_IDLE {
                    app.exit = true;
                    return TimeoutAction::Drop;
                }
                TimeoutAction::ToDuration(
                    EXIT_AFTER_IDLE
                        .saturating_sub(app.last_action.elapsed())
                        .max(Duration::from_secs(1)),
                )
            })
            .map_err(|e| e.to_string())?;
    }

    while !app.exit {
        if let Err(err) = event_loop.dispatch(None, &mut app) {
            let _ = fs::remove_file(&path);
            return Err(err.to_string());
        }
    }
    let _ = fs::remove_file(&path);
    if demo {
        let _ = fs::remove_file(capture_lock_path(&path));
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum Invocation {
    Run { demo: bool },
    Help,
    Version,
}

fn parse_invocation(args: &[String]) -> Result<Invocation, String> {
    let mut demo = false;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Invocation::Help),
            "-V" | "--version" => return Ok(Invocation::Version),
            "--demo" => demo = true,
            other if other.starts_with('-') => return Err(format!("unknown option '{other}'")),
            other => return Err(format!("unexpected argument '{other}'")),
        }
    }
    Ok(Invocation::Run { demo })
}

const HELP: &str = "\
hypruse-overlay: click-through Wayland layer-shell cursor & activity HUD for hypruse.

Usage:
  hypruse-overlay [OPTIONS]

Options:
      --demo     Run a live visual showcase on the current desktop and exit
  -V, --version  Print version and exit
  -h, --help     Print this help and exit
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    let demo = match parse_invocation(&args) {
        Ok(Invocation::Run { demo }) => demo,
        Ok(Invocation::Help) => {
            print!("{HELP}");
            return ExitCode::SUCCESS;
        }
        Ok(Invocation::Version) => {
            println!("{BIN} {VERSION}");
            return ExitCode::SUCCESS;
        }
        Err(msg) => {
            eprintln!("{BIN}: {msg}\nRun '{BIN} --help' for details.");
            return ExitCode::from(2);
        }
    };

    match run(demo) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("[{BIN}] {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invocation_flags() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(parse_invocation(&v(&[])), Ok(Invocation::Run { demo: false }));
        assert_eq!(
            parse_invocation(&v(&["--demo"])),
            Ok(Invocation::Run { demo: true })
        );
        assert_eq!(parse_invocation(&v(&["--help"])), Ok(Invocation::Help));
        assert_eq!(parse_invocation(&v(&["--version"])), Ok(Invocation::Version));
        assert!(parse_invocation(&v(&["--bogus"])).is_err());
    }

    #[test]
    fn glide_curve_endpoints_and_bank() {
        let g = Glide::new((100.0, 200.0), (500.0, 220.0), true, false, false, true, Some(120), 1.0);
        assert_eq!(g.position_at(0.0), (100.0, 200.0));
        let end = g.position_at(1.0);
        assert!((end.0 - 500.0).abs() < 1e-3 && (end.1 - 220.0).abs() < 1e-3);
        let mid = g.position_at(0.5);
        assert!(mid.1 < 210.0, "expected upward arc midpoint: {mid:?}");
    }

    #[test]
    fn capture_lock_semantics() {
        let path = std::env::temp_dir().join(format!("hypruse-cap-test-{}.capture", std::process::id()));
        let open = || {
            OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&path)
                .unwrap()
        };
        let overlay = open();
        assert!(!lock_held(&overlay));
        let (a, b) = (open(), open());
        a.try_lock_shared().unwrap();
        b.try_lock_shared().unwrap();
        assert!(lock_held(&overlay));
        drop(a);
        assert!(lock_held(&overlay));
        drop(b);
        assert!(!lock_held(&overlay));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn agent_naming_and_action_captions() {
        assert_eq!(normalize_agent_name("antigravity"), "Antigravity");
        assert_eq!(normalize_agent_name("claude-code"), "Claude");
        assert_eq!(
            action_caption_lang("click_ui", "acting", None, false, true),
            "Нажимаю элемент"
        );
        assert_eq!(
            action_caption_lang("click_ui", "acting", None, true, true),
            "В фоне · Нажимаю элемент"
        );
        assert_eq!(
            action_caption_lang("click_ui", "acting", None, false, false),
            "Clicking control"
        );
        assert_eq!(
            action_caption_lang("click_ui", "acting", None, true, false),
            "Background · Clicking control"
        );
        assert_eq!(
            action_caption_lang("type", "acting", Some("Custom"), true, false),
            "Custom"
        );
    }
}
