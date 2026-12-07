//! The stats panel, in every build: the run's numbers and the PC's parts on
//! the picture, hidden at start unless `VICTORY_PANEL=1`. A key, F3 unless
//! `VICTORY_PANEL_KEY` names another (F1-F24, PAUSE, SCROLL, INSERT, HOME,
//! END) or OFF, shows and hides it while our window has the focus.
//!
//! A box in the upper left corner of what is shown, so that a screenshot
//! carries it: sections of names and values (frame, picture, GPU and submit
//! thread, memory, CPU and shaders), the PC's parts (`specs.rs`), what the
//! panel costs, graphs of the last 30 seconds (frame rate, CPU, the PC's
//! memory, the card's memory) and a bar of where the submitting thread's
//! frame goes. Drawn as Darner's panel is (`font.rs`): anti-aliased text on
//! a dark box, scaled by the picture's height (`VICTORY_PANEL_PCT` sets the
//! scale itself).
//!
//! The numbers are taken twice a second from the counters of the frame-rate
//! line, memory and the CPU; the box is painted on a thread of its own, and
//! a frame itself only copies the newest box out of a buffer in the card's
//! memory onto the swap chain's buffer, behind the title's picture: saved
//! frames and the frame recorder see the title's own. Hidden it costs one
//! look at the key a frame. The time spent recording is counted in
//! diagnostics builds only.

use std::collections::VecDeque;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_F3};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use super::font::{self, Canvas, Face, Rgb, s, theme};
use super::specs;
use super::{Host, HostList, transition};

/// How often the numbers change.
const EVERY: Duration = Duration::from_millis(500);

/// Points a graph keeps: 30 seconds.
const HISTORY: usize = 60;

/// The box is painted into one of these in turn: the card reads the others,
/// at most half a second old.
const UPLOADS: usize = 4;

/// Measures at 100%, in pixels.
const WIDTH: u32 = 250;
const PAD: u32 = 8;
const ROW: u32 = 15;
const TEXT: u32 = 12;
const SMALL_ROW: u32 = 13;
const SMALL: u32 = 10;
const GAP: u32 = 9;
const BAR: u32 = 3;
const GRAPH: u32 = 13;
const GRAPH_GAP: u32 = 3;
const STAGE: u32 = 14;

fn asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_PANEL"))
}

/// Whether it is shown now.
fn shown() -> &'static AtomicBool {
    static SHOWN: OnceLock<AtomicBool> = OnceLock::new();
    SHOWN.get_or_init(|| AtomicBool::new(asked()))
}

/// The key that shows and hides it (`VICTORY_PANEL_KEY`, F3 without it),
/// none with OFF.
fn key() -> Option<u16> {
    static KEY: OnceLock<Option<u16>> = OnceLock::new();
    *KEY.get_or_init(|| {
        let asked = std::env::var("VICTORY_PANEL_KEY").ok();
        let key = match asked.as_deref().map(parse_key) {
            None => Some(VK_F3),
            Some(Some(key)) => key,
            Some(None) => {
                tracing::warn!("VICTORY_PANEL_KEY={:?} is no key the panel knows: F3 instead", asked.unwrap_or_default());
                Some(VK_F3)
            }
        };
        match key {
            Some(vk) => tracing::info!("stats panel: virtual key 0x{vk:02X} shows and hides it (VICTORY_PANEL_KEY)"),
            None => tracing::info!("stats panel: no key shows it (VICTORY_PANEL_KEY=OFF)"),
        }
        key
    })
}

/// A `VICTORY_PANEL_KEY` value's virtual key (inner none: OFF); none for a
/// name it does not know.
fn parse_key(value: &str) -> Option<Option<u16>> {
    let value = value.trim().to_ascii_uppercase();
    Some(Some(match value.as_str() {
        "" => VK_F3,
        "OFF" | "NONE" | "0" => return Some(None),
        "PAUSE" => 0x13,
        "SCROLL" | "SCROLLLOCK" => 0x91,
        "INSERT" | "INS" => 0x2D,
        "HOME" => 0x24,
        "END" => 0x23,
        _ => {
            let n: u16 = value.strip_prefix('F')?.parse().ok()?;
            if !(1..=24).contains(&n) {
                return None;
            }
            // VK_F1 is 0x70, and the others follow it.
            0x6F + n
        }
    }))
}

/// The key was pressed since the last call, with one of our windows in front.
fn pressed() -> bool {
    static DOWN: AtomicBool = AtomicBool::new(false);
    let Some(key) = key() else { return false };
    // SAFETY: a plain query.
    let down = unsafe { GetAsyncKeyState(i32::from(key)) } < 0;
    if DOWN.swap(down, Ordering::Relaxed) || !down {
        return false;
    }
    let mut process = 0;
    // SAFETY: plain queries; room for the answer.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut process) };
    process == std::process::id()
}

/// The counters read for it. They grow, and go back to 0 with the frame-rate
/// line (right behind a look of ours).
#[derive(Clone, Copy, Default)]
struct Counters([u64; COUNTERS]);

const COUNTERS: usize = 13;
/// What each of [`Counters`] is (microseconds, bytes or a count).
const WORKED: usize = 0;
const CARD_IDLE: usize = 1;
const IDLE_BEHIND: usize = 2;
const STOOD: usize = 3;
const HASHED: usize = 4;
const BACK_US: usize = 5;
const BACK_BYTES: usize = 6;
const UP_BYTES: usize = 7;
const DROPPED: usize = 8;
const RECORDING_NS: usize = 9;
const DRAWN: usize = 10;
const COPY_US: usize = 11;
const REFRESH_US: usize = 12;

impl Counters {
    fn now() -> Counters {
        use super::{CARD_CLOCK_US, COPY_BACK, PREPARING};
        let get = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        let recording = crate::copystat::peek(crate::copystat::C::RecordNs);
        #[cfg(not(feature = "diagnostics"))]
        let recording = 0;
        let mut c = [0; COUNTERS];
        c[WORKED] = super::worked();
        c[CARD_IDLE] = get(&CARD_CLOCK_US[0]);
        c[IDLE_BEHIND] = get(&CARD_CLOCK_US[1]);
        c[STOOD] = get(&CARD_CLOCK_US[2]);
        c[HASHED] = get(&PREPARING[3]);
        c[BACK_US] = get(&COPY_BACK[0]);
        c[BACK_BYTES] = get(&COPY_BACK[1]);
        c[UP_BYTES] = get(&crate::shadow::CARD_STATS[0]);
        c[DROPPED] = crate::draw::dropped_now();
        c[RECORDING_NS] = recording;
        c[DRAWN] = crate::draw::drawn();
        c[COPY_US] = get(&PREPARING[0]);
        c[REFRESH_US] = get(&PREPARING[2]);
        Counters(c)
    }

    /// What came since `before`, per frame.
    fn since(self, before: Counters, frames: f64) -> [f64; COUNTERS] {
        let mut out = [0.0; COUNTERS];
        for (i, out) in out.iter_mut().enumerate() {
            let (was, is) = (before.0[i], self.0[i]);
            *out = if is >= was { is - was } else { is } as f64 / frames;
        }
        out
    }
}

/// A name and its value.
#[derive(Clone, Debug)]
struct Row {
    label: &'static str,
    value: String,
    color: Rgb,
}

fn row(label: &'static str, value: String, color: Rgb) -> Row {
    Row { label, value, color }
}

/// A graph: its values, 0 to 1, the oldest first.
#[derive(Clone, Debug)]
struct Graph {
    label: &'static str,
    color: Rgb,
    values: Vec<f32>,
}

/// A part of the submitting thread's frame.
#[derive(Clone, Debug)]
struct Piece {
    name: &'static str,
    us: f64,
    color: Rgb,
}

/// What a box shows.
#[derive(Clone, Debug, Default)]
struct Snapshot {
    sections: Vec<Vec<Row>>,
    specs: Vec<String>,
    cost: String,
    graphs: Vec<Graph>,
    stages: Vec<Piece>,
    /// A frame's time, the stage bar's whole width.
    frame_us: f64,
}

/// The graphs' points.
#[derive(Default)]
struct History {
    fps: VecDeque<f32>,
    cpu: VecDeque<f32>,
    ram: VecDeque<f32>,
    vram: VecDeque<f32>,
}

impl History {
    fn push(&mut self, fps: f32, cpu: f32, ram: f32, vram: f32) {
        for (line, v) in [(&mut self.fps, fps), (&mut self.cpu, cpu), (&mut self.ram, ram), (&mut self.vram, vram)] {
            if line.len() == HISTORY {
                line.pop_front();
            }
            line.push_back(v.clamp(0.0, 1.0));
        }
    }
}

/// What the text is made of besides the counters.
struct Look {
    /// A frame's time and the longest frame's, in milliseconds.
    ms: f64,
    worst: f64,
    /// What this takes of a frame on the presenting thread, in microseconds,
    /// and what the last box took to paint, in milliseconds.
    cost: f64,
    paint: f64,
    /// Percent of the CPU in use, all and ours ([`specs::CpuUse`]).
    cpu: Option<(f64, f64)>,
    /// The picture's size.
    output: Option<(u32, u32)>,
}

/// The box's contents. `c`: [`Counters`] per frame.
fn snapshot(c: &[f64; COUNTERS], look: &Look, host: &Host, history: &mut History) -> Snapshot {
    let Look { ms, worst, cost, paint, cpu, output } = *look;
    let gb = |bytes: u64| bytes as f64 / (1u64 << 30) as f64;
    let (_, private) = specs::process_memory();
    let [budget, used, _, shared] = host.video_memory().unwrap_or_default();
    let (free, total, commit_left) = specs::pc_memory();
    let fps = 1e3 / ms.max(0.001);
    let idle = (c[CARD_IDLE] / 1e3).min(ms);
    let vram_share = if budget > 0 { used as f64 / budget as f64 } else { 0.0 };
    let vram_colour = match vram_share {
        v if v > 0.95 => theme::CORAL,
        v if v > 0.85 => theme::AMBER,
        _ => theme::TEXT,
    };
    let free_colour = match gb(free) {
        f if f < 2.0 => theme::CORAL,
        f if f < 4.0 => theme::AMBER,
        _ => theme::TEXT,
    };
    let making = crate::pipeline::making();
    let rays = std::env::var_os("VICTORY_BVH_BUILDER").is_some_and(|v| v == "1");

    let mut gpu = vec![
        row("GPU BUSY", format!("{:.1} MS", ms - idle), theme::TEXT),
        row("WAITS FOR GPU", format!("{:.1} MS", c[STOOD] / 1e3), theme::TEXT),
        row("SUBMIT BUSY", format!("{:.1} MS", c[WORKED] / 1e3), theme::TEXT),
        row("COPY BACK", format!("{:.1} MS", c[BACK_US] / 1e3), theme::TEXT),
        row("DRAWS", format!("{:.0}", c[DRAWN]), theme::TEXT),
        row("DROPPED", format!("{:.0}", c[DROPPED]), if c[DROPPED] < 0.5 { theme::MINT } else { theme::AMBER }),
    ];
    if cfg!(feature = "diagnostics") {
        gpu.insert(4, row("RECORDING", format!("{:.0} MS", c[RECORDING_NS] / 1e6), theme::TEXT));
    }
    let sections = vec![
        vec![
            row("FPS", format!("{fps:.1}"), theme::CYAN),
            row("FRAME", format!("{ms:.1} MS"), theme::TEXT),
            row("LONGEST", format!("{worst:.0} MS"), theme::TEXT),
        ],
        vec![
            row("OUTPUT", output.map_or_else(|| "-".to_owned(), |(w, h)| format!("{w}X{h}")), theme::TEXT),
            row("RAY TRACING", if rays { "FULL" } else { "OFF" }.to_owned(), if rays { theme::MINT } else { theme::MUTED }),
        ],
        gpu,
        vec![
            row("GAME RAM", format!("{:.1} GB", gb(private)), theme::TEXT),
            row("VRAM", format!("{:.1}/{:.1} GB", gb(used), gb(budget)), vram_colour),
            row("SHARED", format!("{:.1} GB", gb(shared)), theme::TEXT),
            row("UPLOADED", format!("{:.0} MB", c[UP_BYTES] / 1e6), theme::TEXT),
            row("TEXTURES HASHED", format!("{:.0} MB", c[HASHED] / 1e6), theme::TEXT),
        ],
        vec![
            row("CPU GAME", cpu.map_or_else(|| "-".to_owned(), |(_, ours)| format!("{ours:.0}%")), theme::TEXT),
            row("CPU PC", cpu.map_or_else(|| "-".to_owned(), |(all, _)| format!("{all:.0}%")), theme::TEXT),
            row("FREE RAM", format!("{:.1}/{:.0} GB", gb(free), gb(total)), free_colour),
            row("RAM + PAGE FILE LEFT", format!("{:.1} GB", gb(commit_left)), theme::TEXT),
            if making > 0 {
                row("SHADERS", format!("{making} COMPILING"), theme::AMBER)
            } else {
                row("SHADERS", "READY".to_owned(), theme::MUTED)
            },
        ],
    ];

    let ram_share = if total > 0 { 1.0 - free as f64 / total as f64 } else { 0.0 };
    history.push(
        (fps / 60.0) as f32,
        cpu.map_or(0.0, |(all, _)| all / 100.0) as f32,
        ram_share as f32,
        vram_share as f32,
    );
    let graph = |label, color, line: &VecDeque<f32>| Graph { label, color, values: line.iter().copied().collect() };
    let graphs = vec![
        graph("FPS/60", theme::CYAN, &history.fps),
        graph("CPU", theme::PINK, &history.cpu),
        graph("RAM/PC", theme::AMBER, &history.ram),
        graph("VRAM", (170, 140, 255), &history.vram),
    ];

    // Where the submitting thread's frame goes: the parts of its work the
    // counters name, the rest of its work, and its waits for the card.
    let named = c[COPY_US] + c[REFRESH_US] + c[BACK_US];
    let stages = vec![
        Piece { name: "MEM", us: c[COPY_US], color: theme::CYAN },
        Piece { name: "TEX", us: c[REFRESH_US], color: theme::MINT },
        Piece { name: "BCK", us: c[BACK_US], color: theme::AMBER },
        Piece { name: "OTH", us: (c[WORKED] - named).max(0.0), color: (150, 120, 255) },
        Piece { name: "GPU", us: c[STOOD], color: theme::CORAL },
    ];

    Snapshot {
        sections,
        specs: specs::lines(host, 48),
        cost: format!("THIS PANEL {cost:.0} US A FRAME  PAINT {paint:.1} MS"),
        graphs,
        stages,
        frame_us: ms * 1e3,
    }
}

/// The widths of the stage bar's pieces in a bar `room` pixels wide that is
/// a frame of `frame_us`; the pieces past its end are cut.
fn stage_widths(pieces: &[Piece], frame_us: f64, room: u32) -> Vec<u32> {
    let mut left = room;
    pieces
        .iter()
        .map(|p| {
            let w = if frame_us > 0.0 { (p.us / frame_us * f64::from(room)).round().max(0.0) as u32 } else { 0 };
            let w = w.min(left);
            left -= w;
            w
        })
        .collect()
}

/// Lays the box out at `pct` percent: its height, and with a canvas (as
/// wide as `s(WIDTH, pct)` and that high) draws it.
fn lay(snap: &Snapshot, pct: u32, mut canvas: Option<&mut Canvas>) -> u32 {
    let width = s(WIDTH, pct);
    let (pad, row_h, gap) = (s(PAD, pct), s(ROW, pct), s(GAP, pct));
    let (text, small) = (Face { px: s(TEXT, pct), bold: false }, Face { px: s(SMALL, pct), bold: false });
    let shadow = font::shadow(pct);
    let line = font::border(pct);
    let (left, right) = (pad as i32, (width - pad) as i32);
    let mut y = s(BAR, pct) + pad;
    let divider = |c: &mut Option<&mut Canvas>, y: &mut u32| {
        if let Some(c) = c.as_deref_mut() {
            let at = *y + gap / 2;
            c.fill_rect(pad, at, width - pad, at + line, theme::DIVIDER);
        }
        *y += gap;
    };
    for (i, section) in snap.sections.iter().enumerate() {
        if i > 0 {
            divider(&mut canvas, &mut y);
        }
        for r in section {
            if let Some(c) = canvas.as_deref_mut() {
                c.text(left, y as i32, r.label, text, theme::LABEL, shadow);
                let room = right - left - c.text_width(r.label, text) - s(8, pct) as i32;
                let value = c.fitted(&r.value, text, room).to_owned();
                c.text_right(right, y as i32, &value, text, r.color, shadow);
            }
            y += row_h;
        }
    }
    divider(&mut canvas, &mut y);
    let small_h = s(SMALL_ROW, pct);
    for l in snap.specs.iter().chain([&snap.cost]) {
        if let Some(c) = canvas.as_deref_mut() {
            let l = c.fitted(l, small, right - left).to_owned();
            c.text(left, y as i32, &l, small, theme::MUTED, shadow);
        }
        y += small_h;
    }
    divider(&mut canvas, &mut y);
    let graph_h = s(GRAPH, pct);
    for g in &snap.graphs {
        if let Some(c) = canvas.as_deref_mut() {
            c.fill_rect(pad, y, width - pad, y + graph_h, theme::GRAPH_BG);
            let room = width - 2 * pad;
            for (i, &v) in g.values.iter().enumerate() {
                // The newest point at the right edge.
                let slot = HISTORY - g.values.len() + i;
                let x0 = pad + room * slot as u32 / HISTORY as u32;
                let x1 = pad + room * (slot as u32 + 1) / HISTORY as u32;
                let h = (v * graph_h as f32).round() as u32;
                c.fill_rect(x0, y + graph_h - h, x1.max(x0 + 1), y + graph_h, g.color);
            }
            c.text(left + s(3, pct) as i32, y as i32 + 1, g.label, small, theme::TEXT, shadow.max(1));
        }
        y += graph_h + s(GRAPH_GAP, pct);
    }
    let stage_h = s(STAGE, pct);
    if let Some(c) = canvas.as_deref_mut() {
        let label = "SUBMIT";
        let label_w = c.text_width(label, small) as u32;
        let room = (width - 2 * pad).saturating_sub(label_w + s(4, pct));
        c.fill_rect(pad, y, pad + room, y + stage_h, theme::GRAPH_BG);
        let mut x = pad;
        for (p, w) in snap.stages.iter().zip(stage_widths(&snap.stages, snap.frame_us, room)) {
            if w == 0 {
                continue;
            }
            c.fill_rect(x, y, x + w, y + stage_h, p.color);
            if c.text_width(p.name, small) + 2 <= w as i32 {
                c.text(x as i32 + 1, y as i32 + 1, p.name, small, theme::SHADOW, 0);
            }
            x += w;
        }
        c.text_right(right, y as i32 + 1, label, small, theme::LABEL, shadow);
    }
    y += stage_h;
    y + pad
}

/// A painted box in a swap chain's format, rows of `pitch` bytes.
struct Picture {
    bytes: Vec<u8>,
    width: u32,
    height: u32,
    pitch: u32,
    format: DXGI_FORMAT,
    took: Duration,
}

/// What the painting thread is asked for: a box for a picture that high.
struct Request {
    snap: Snapshot,
    height: u32,
    format: DXGI_FORMAT,
}

/// Paints a box.
fn paint(req: &Request, canvas: &mut Option<Canvas>) -> Option<Picture> {
    let began = Instant::now();
    let pct = font::ui_scale(req.height);
    let width = s(WIDTH, pct);
    let height = lay(&req.snap, pct, None);
    if canvas.as_ref().is_none_or(|c| (c.width, c.height) != (width, height)) {
        *canvas = Canvas::new(width, height);
    }
    let c = canvas.as_mut()?;
    c.clear(theme::BG);
    lay(&req.snap, pct, Some(c));
    c.stroke_border(font::border(pct), theme::BORDER);
    c.top_gradient_bar(s(BAR, pct), theme::PINK, theme::CYAN);
    let pitch = (width * font::bpp(req.format)?).next_multiple_of(256);
    let bytes = c.pack(req.format, pitch as usize)?;
    Some(Picture { bytes, width, height, pitch, format: req.format, took: began.elapsed() })
}

/// Starts the painting thread: it paints the newest request and sends the box back.
fn painter() -> Option<(Sender<Request>, Receiver<Picture>)> {
    let (ask, asked) = channel::<Request>();
    let (give, given) = channel::<Picture>();
    std::thread::Builder::new()
        .name("victory-panel".to_owned())
        .spawn(move || {
            let mut canvas = None;
            while let Ok(mut req) = asked.recv() {
                while let Ok(newer) = asked.try_recv() {
                    req = newer;
                }
                if let Some(picture) = paint(&req, &mut canvas)
                    && give.send(picture).is_err()
                {
                    break;
                }
            }
        })
        .ok()?;
    Some((ask, given))
}

/// The buffers of a box that size and format.
struct Buffers {
    format: DXGI_FORMAT,
    width: u32,
    height: u32,
    pitch: u32,
    uploads: Vec<(ID3D12Resource, *mut u8)>,
    card: ID3D12Resource,
    /// The upload written last.
    turn: usize,
    /// It is not in the card's buffer yet.
    fresh: bool,
}

// SAFETY: free-threaded resources, and memory only written under the presenter's lock.
unsafe impl Send for Buffers {}

impl Buffers {
    fn new(host: &Host, p: &Picture) -> Option<Buffers> {
        let bytes = u64::from(p.pitch) * u64::from(p.height);
        let uploads = (0..UPLOADS).map(|_| host.upload_buffer(bytes)).collect::<Option<Vec<_>>>()?;
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut card: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a buffer.
        unsafe {
            host.device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut card)
                .ok()?;
        }
        Some(Buffers {
            format: p.format,
            width: p.width,
            height: p.height,
            pitch: p.pitch,
            uploads,
            card: card?,
            turn: 0,
            fresh: false,
        })
    }

    fn fits(&self, p: &Picture) -> bool {
        (self.format, self.width, self.height, self.pitch) == (p.format, p.width, p.height, p.pitch)
    }

    fn write(&mut self, p: &Picture) {
        self.turn = (self.turn + 1) % UPLOADS;
        let len = p.bytes.len().min(self.pitch as usize * self.height as usize);
        // SAFETY: a mapped upload buffer of the picture's size, which the card read a second or more ago.
        unsafe { std::ptr::copy_nonoverlapping(p.bytes.as_ptr(), self.uploads[self.turn].1, len) };
        self.fresh = true;
    }
}

/// The panel of a presenter.
pub(super) struct Panel {
    since: Instant,
    frames: u32,
    last: Instant,
    worst: f64,
    /// What this took on the presenting thread since the last look.
    cost: Duration,
    before: Counters,
    cpu: specs::CpuUse,
    history: History,
    /// The size and format of the picture drawn on last.
    output: Option<(u32, u32, DXGI_FORMAT)>,
    painter: Option<(Sender<Request>, Receiver<Picture>)>,
    /// What the last box took to paint.
    paint_took: Duration,
    buffers: Option<Buffers>,
    failed: bool,
}

impl Panel {
    pub(super) fn new() -> Panel {
        let now = Instant::now();
        Panel {
            since: now,
            frames: 0,
            last: now,
            worst: 0.0,
            cost: Duration::ZERO,
            before: Counters::default(),
            cpu: specs::CpuUse::default(),
            history: History::default(),
            output: None,
            painter: None,
            paint_took: Duration::ZERO,
            buffers: None,
            failed: false,
        }
    }

    /// A frame was presented; `line`: the counters go back to 0 right behind
    /// this call. (Not shown it asks for the key's state and no more.)
    pub(super) fn frame(&mut self, line: bool) {
        if pressed() {
            shown().fetch_xor(true, Ordering::Relaxed);
        }
        if !shown().load(Ordering::Relaxed) {
            self.frames = 0;
            return;
        }
        let now = Instant::now();
        if self.frames == 0 && now - self.last > 2 * EVERY {
            // (Shown from here on.)
            (self.since, self.last, self.worst, self.before) = (now, now, 0.0, Counters::now());
            self.frames = 0;
            self.cpu.sample();
        }
        self.frames += 1;
        self.worst = self.worst.max((now - self.last).as_secs_f64() * 1e3);
        self.last = now;
        let elapsed = now - self.since;
        if elapsed < EVERY && !(line && elapsed * 2 >= EVERY) {
            return;
        }
        let Some(host) = super::host() else { return };
        let Some((width, height, format)) = self.output else { return };
        if self.painter.is_none() {
            self.painter = painter();
            if self.painter.is_none() {
                self.failed = true;
                return;
            }
        }
        let frames = f64::from(self.frames);
        let counters = Counters::now();
        let c = counters.since(self.before, frames);
        self.before = counters;
        let look = Look {
            ms: elapsed.as_secs_f64() * 1e3 / frames,
            worst: self.worst,
            cost: self.cost.as_secs_f64() * 1e6 / frames,
            paint: self.paint_took.as_secs_f64() * 1e3,
            cpu: self.cpu.sample(),
            output: Some((width, height)),
        };
        let snap = snapshot(&c, &look, host, &mut self.history);
        if let Some((ask, _)) = &self.painter {
            let _ = ask.send(Request { snap, height, format });
        }
        (self.since, self.frames, self.worst) = (now, 0, 0.0);
        self.cost = now.elapsed();
    }

    /// Records the copy of the box onto `back`, a buffer of the swap chain of
    /// that size and format in the state to be copied into.
    pub(super) fn draw(
        &mut self,
        host: &Host,
        list: &HostList,
        back: &ID3D12Resource,
        (width, height): (u32, u32),
        format: DXGI_FORMAT,
    ) {
        if !shown().load(Ordering::Relaxed) || self.failed {
            return;
        }
        let began = Instant::now();
        self.output = Some((width, height, format));
        // The newest box painted, if one came.
        let mut newest = None;
        if let Some((_, given)) = &self.painter {
            while let Ok(p) = given.try_recv() {
                newest = Some(p);
            }
        }
        if let Some(p) = newest.filter(|p| p.format == format) {
            self.paint_took = p.took;
            if self.buffers.as_ref().is_none_or(|b| !b.fits(&p)) {
                // (What the card may still read stays: a box's size changes once or twice in a run.)
                std::mem::forget(self.buffers.take());
                self.buffers = Buffers::new(host, &p);
                self.failed = self.buffers.is_none();
            }
            if let Some(b) = &mut self.buffers {
                b.write(&p);
            }
        }
        let Some(buffers) = &mut self.buffers else { return };
        if buffers.format != format {
            return;
        }
        // Not the title's: the frame recorder leaves it out.
        #[cfg(feature = "diagnostics")]
        let _ours = crate::replay::record::unrecorded();
        let margin = (height / 90).max(4);
        if margin >= width || margin >= height {
            return;
        }
        let (w, h) = (buffers.width, buffers.height);
        let list = &list.list;
        // SAFETY: an open list and live resources; the box is cut to the picture.
        unsafe {
            if std::mem::take(&mut buffers.fresh) {
                list.CopyResource(&buffers.card, &buffers.uploads[buffers.turn].0);
                list.ResourceBarrier(&[transition(
                    &buffers.card,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
            }
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&buffers.card),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: format,
                            Width: w,
                            Height: h,
                            Depth: 1,
                            RowPitch: buffers.pitch,
                        },
                    },
                },
            };
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(back),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let part = D3D12_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: w.min(width - margin),
                bottom: h.min(height - margin),
                back: 1,
            };
            list.CopyTextureRegion(&to, margin, margin, 0, &from, Some(&part));
        }
        self.cost += began.elapsed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_keys_by_name() {
        assert_eq!(parse_key("f3"), Some(Some(VK_F3)));
        assert_eq!(parse_key(" F1 "), Some(Some(0x70)));
        assert_eq!(parse_key("F12"), Some(Some(0x7B)));
        assert_eq!(parse_key("pause"), Some(Some(0x13)));
        assert_eq!(parse_key("OFF"), Some(None));
        assert_eq!(parse_key("F0"), None);
        assert_eq!(parse_key("F25"), None);
        assert_eq!(parse_key("CTRL"), None);
    }

    #[test]
    fn counters_that_went_back_to_nothing_count_from_there() {
        let (mut a, mut b) = (Counters::default(), Counters::default());
        (a.0[0], b.0[0]) = (10, 30);
        (a.0[1], b.0[1]) = (50, 20);
        let c = b.since(a, 10.0);
        assert_eq!((c[0], c[1]), (2.0, 2.0));
    }

    #[test]
    fn stage_pieces_share_the_bar() {
        let piece = |us| Piece { name: "X", us, color: theme::CYAN };
        // A 40 ms frame in 200 pixels: 10 ms is 50 of them.
        let pieces = [piece(10_000.0), piece(4_000.0), piece(0.0), piece(30_000.0)];
        assert_eq!(stage_widths(&pieces, 40_000.0, 200), [50, 20, 0, 130]);
        assert_eq!(stage_widths(&pieces, 0.0, 200), [0, 0, 0, 0]);
    }

    fn sample() -> Snapshot {
        let rows = |n: usize| (0..n).map(|i| row("NAME", format!("{i}.0 MS"), theme::TEXT)).collect::<Vec<_>>();
        let values: Vec<f32> = (0..HISTORY).map(|i| i as f32 / HISTORY as f32).collect();
        Snapshot {
            sections: vec![rows(3), rows(2), rows(6), rows(5), rows(5)],
            specs: vec!["CPU INTEL CORE I9-14900KF".to_owned(), "RAM 64 GB  5600 MT/S  2 STICKS".to_owned()],
            cost: "THIS PANEL 9 US A FRAME  PAINT 1.2 MS".to_owned(),
            graphs: vec![Graph { label: "FPS/60", color: theme::CYAN, values: values.clone() }, Graph {
                label: "CPU",
                color: theme::PINK,
                values: values[..10].to_vec(),
            }],
            stages: vec![Piece { name: "MEM", us: 9_000.0, color: theme::CYAN }, Piece {
                name: "GPU",
                us: 40_000.0,
                color: theme::CORAL,
            }],
            frame_us: 45_000.0,
        }
    }

    /// A box is painted at every scale, as high as it was laid out, in the
    /// size and format asked for, with its accents and text in it.
    #[test]
    fn a_box_is_painted_at_every_scale() {
        let mut canvas = None;
        for height in [720, 1080, 1440, 2160] {
            let req = Request { snap: sample(), height, format: DXGI_FORMAT_R10G10B10A2_UNORM };
            let p = paint(&req, &mut canvas).expect("painted");
            let pct = font::ui_scale(height);
            assert_eq!(p.width, s(WIDTH, pct));
            assert_eq!(p.height, lay(&req.snap, pct, None));
            assert_eq!(p.bytes.len(), p.pitch as usize * p.height as usize);
            assert!(p.height < height / 2 + 200, "{height}: {}", p.height);
            let c = canvas.as_ref().unwrap();
            assert_eq!(c.pixel(c.width / 2, s(BAR, pct) + 1), theme::BG);
            assert_ne!(c.pixel(0, 0), theme::BG, "the gradient bar and border");
            let lit = (0..c.width).any(|x| (s(BAR + PAD, pct)..s(BAR + PAD + ROW, pct)).any(|y| c.pixel(x, y) == theme::TEXT));
            assert!(lit, "the first row's value");
        }
        let req = Request { snap: sample(), height: 1080, format: DXGI_FORMAT_R8_UNORM };
        assert!(paint(&req, &mut canvas).is_none());
    }

    /// `VICTORY_PANEL_SHOT=<file.bmp>`: a box of made-up numbers as a picture
    /// (`VICTORY_PANEL_SHOT_HEIGHT` lines high, 1080 without it), to see the
    /// look without a run.
    #[test]
    #[ignore = "writes a picture; run with VICTORY_PANEL_SHOT"]
    fn picture_of_a_box() {
        let Some(path) = std::env::var_os("VICTORY_PANEL_SHOT") else { return };
        let height = std::env::var("VICTORY_PANEL_SHOT_HEIGHT").ok().and_then(|v| v.parse().ok()).unwrap_or(1080);
        let r = |label, value: &str, color| row(label, value.to_owned(), color);
        let wave = |base: f32, swing: f32| (0..HISTORY).map(|i| base + swing * ((i as f32) * 0.45).sin()).collect::<Vec<_>>();
        let snap = Snapshot {
            sections: vec![
                vec![r("FPS", "22.1", theme::CYAN), r("FRAME", "45.2 MS", theme::TEXT), r("LONGEST", "61 MS", theme::TEXT)],
                vec![r("OUTPUT", "2560X1440", theme::TEXT), r("RAY TRACING", "OFF", theme::MUTED)],
                vec![
                    r("GPU BUSY", "18.4 MS", theme::TEXT),
                    r("WAITS FOR GPU", "1.2 MS", theme::TEXT),
                    r("SUBMIT BUSY", "36.6 MS", theme::TEXT),
                    r("COPY BACK", "2.1 MS", theme::TEXT),
                    r("DRAWS", "5238", theme::TEXT),
                    r("DROPPED", "0", theme::MINT),
                ],
                vec![
                    r("GAME RAM", "21.4 GB", theme::TEXT),
                    r("VRAM", "13.1/22.5 GB", theme::TEXT),
                    r("SHARED", "0.6 GB", theme::TEXT),
                    r("UPLOADED", "174 MB", theme::TEXT),
                    r("TEXTURES HASHED", "38 MB", theme::TEXT),
                ],
                vec![
                    r("CPU GAME", "18%", theme::TEXT),
                    r("CPU PC", "31%", theme::TEXT),
                    r("FREE RAM", "31.2/64 GB", theme::TEXT),
                    r("RAM + PAGE FILE LEFT", "48.0 GB", theme::TEXT),
                    r("SHADERS", "READY", theme::MUTED),
                ],
            ],
            specs: vec![
                "CPU INTEL CORE I9-14900KF".to_owned(),
                "CPU 32 THREADS  5.68 GHZ".to_owned(),
                "RAM 64 GB  5600 MT/S  2 STICKS".to_owned(),
                "GPU GEFORCE RTX 4090  24 GB".to_owned(),
            ],
            cost: "THIS PANEL 14 US A FRAME  PAINT 1.4 MS".to_owned(),
            graphs: vec![
                Graph { label: "FPS/60", color: theme::CYAN, values: wave(0.37, 0.05) },
                Graph { label: "CPU", color: theme::PINK, values: wave(0.31, 0.08) },
                Graph { label: "RAM/PC", color: theme::AMBER, values: wave(0.51, 0.01) },
                Graph { label: "VRAM", color: (170, 140, 255), values: wave(0.58, 0.02) },
            ],
            stages: vec![
                Piece { name: "MEM", us: 11_000.0, color: theme::CYAN },
                Piece { name: "TEX", us: 6_000.0, color: theme::MINT },
                Piece { name: "BCK", us: 2_100.0, color: theme::AMBER },
                Piece { name: "OTH", us: 17_500.0, color: (150, 120, 255) },
                Piece { name: "GPU", us: 1_200.0, color: theme::CORAL },
            ],
            frame_us: 45_200.0,
        };
        let mut canvas = None;
        let p = paint(&Request { snap, height, format: DXGI_FORMAT_B8G8R8A8_UNORM }, &mut canvas).expect("painted");
        // A 32-bit BMP, the bottom row first.
        let row_bytes = p.width as usize * 4;
        let mut bmp = Vec::new();
        let size = 54 + row_bytes * p.height as usize;
        bmp.extend(b"BM");
        bmp.extend((size as u32).to_le_bytes());
        bmp.extend([0u8; 4]);
        bmp.extend(54u32.to_le_bytes());
        bmp.extend(40u32.to_le_bytes());
        bmp.extend((p.width as i32).to_le_bytes());
        bmp.extend((p.height as i32).to_le_bytes());
        bmp.extend(1u16.to_le_bytes());
        bmp.extend(32u16.to_le_bytes());
        bmp.extend([0u8; 24]);
        for y in (0..p.height as usize).rev() {
            bmp.extend(&p.bytes[y * p.pitch as usize..][..row_bytes]);
        }
        std::fs::write(path, bmp).expect("written");
    }
}
