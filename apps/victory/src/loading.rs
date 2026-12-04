//! `VICTORY_LOADING_WINDOW=1` with `VICTORY_PRELOAD=1`: the shader preload before the game starts
//! shows a window of its own in place of console lines: the step it is at (1 of 2: translating
//! shaders, 2 of 2: building pipelines), a bar, how many of how many, the time left, and two
//! buttons. **Quit** stops the preload and does not start the game. **Play now** stops the preload
//! and starts the game, which makes what is left as it needs it. Either way what the preload did is
//! kept (as when its console window is closed), and the next preload goes on from there. Closing
//! the window is Quit; Enter is Play now.
//!
//! The preload is the same `victory preload` process as without the window, started with
//! `VICTORY_PRELOAD_PROGRESS=1` so that it says where it is (`progress`), in a job object, so that
//! stopping it also stops the pipeline processes it started. Its other lines go where the run's
//! lines go. The window is drawn with GDI on a thread of its own, per-monitor DPI aware on that
//! thread only (the game's own window, made later, is left as it was).

use std::io::{BufRead, BufReader};
use std::os::windows::io::AsRawHandle;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreateSolidBrush,
    DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER,
    DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, GetMonitorInfoW, GetStockObject, HDC,
    HFONT, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, NULL_PEN,
    PAINTSTRUCT, RoundRect, SRCCOPY, SelectObject, SetBkMode, SetTextColor,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
    SetThreadDpiAwarenessContext,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_RETURN,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, GetClientRect, GetMessageW, HTCLIENT, IDC_ARROW, IDC_HAND, LoadCursorW, MSG,
    PostQuitMessage, RegisterClassExW, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER, SetCursor,
    SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow, TranslateMessage, WM_CLOSE,
    WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_PAINT, WM_SETCURSOR, WM_TIMER, WNDCLASSEXW, WS_CAPTION, WS_EX_APPWINDOW,
    WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU,
};

/// How the preload ended.
pub enum Outcome {
    /// On its own: done, or stopped by itself.
    Finished(std::io::Result<ExitStatus>),
    /// Play now: stopped, the game starts.
    PlayNow,
    /// Quit (or the window closed): stopped, no game.
    Quit,
}

/// Runs `command` (the preload) with the loading window up until it ends or a button is pressed;
/// its lines other than the window's go to `say`.
pub fn run(mut command: Command, say: &dyn Fn(&str)) -> Outcome {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command
        .env("VICTORY_PRELOAD_PROGRESS", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);
    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(e) => return Outcome::Finished(Err(e)),
    };
    // (Before its first step starts a process of its own: those go in the job too.)
    let job = Job::new();
    if let Some(job) = &job {
        job.add(&child);
    }
    lock(&VIEW).began = Some(Instant::now());
    let window = std::thread::Builder::new()
        .name("loading window".into())
        .spawn(window_thread)
        .ok();
    // Lines are read on threads of their own and said here. (They are not waited for at the
    // end: a pipeline process the preload started holds its output open until it ends.)
    let (lines, heard) = mpsc::channel::<String>();
    if let Some(out) = child.stdout.take() {
        let lines = lines.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if !progress_line(&line) && lines.send(line).is_err() {
                    break;
                }
            }
        });
    }
    if let Some(err) = child.stderr.take() {
        let lines = lines.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                if lines.send(line).is_err() {
                    break;
                }
            }
        });
    }
    drop(lines);
    let outcome = loop {
        while let Ok(line) = heard.try_recv() {
            say(&line);
        }
        match CHOICE.load(Ordering::Acquire) {
            PLAY_NOW => break Outcome::PlayNow,
            QUIT => break Outcome::Quit,
            _ => {}
        }
        match child.try_wait() {
            Ok(Some(status)) => break Outcome::Finished(Ok(status)),
            Ok(None) => {}
            Err(e) => break Outcome::Finished(Err(e)),
        }
        std::thread::sleep(Duration::from_millis(30));
    };
    if !matches!(outcome, Outcome::Finished(_)) {
        stop(&mut child, job.as_ref());
    }
    // The last lines (the step's summary), briefly.
    let until = Instant::now() + Duration::from_millis(300);
    while let Ok(line) = heard.recv_timeout(until.saturating_duration_since(Instant::now())) {
        say(&line);
    }
    OVER.store(true, Ordering::Release);
    if let Some(window) = window {
        let _ = window.join();
    }
    // (Dropping the job ends whatever is left in it.)
    drop(job);
    outcome
}

fn stop(child: &mut Child, job: Option<&Job>) {
    if let Some(job) = job {
        job.terminate();
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A job object that ends its processes when it is closed.
struct Job(HANDLE);

impl Job {
    fn new() -> Option<Self> {
        // SAFETY: plain calls; the handle is ours and closed on drop.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return None;
            }
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            Some(Self(job))
        }
    }

    fn add(&self, child: &Child) {
        // SAFETY: the child's handle is open while `child` is.
        unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle()) };
    }

    fn terminate(&self) {
        // SAFETY: our handle.
        unsafe { TerminateJobObject(self.0, 1) };
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: our handle, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

// ---- What the window shows ----

const NONE: u8 = 0;
const PLAY_NOW: u8 = 1;
const QUIT: u8 = 2;
/// The button pressed (or Quit for the window closed).
static CHOICE: AtomicU8 = AtomicU8::new(NONE);
/// The preload ended or was stopped: the window goes.
static OVER: AtomicBool = AtomicBool::new(false);
static VIEW: Mutex<View> = Mutex::new(View::new());

struct View {
    step: u32,
    steps: u32,
    label: String,
    done: u64,
    total: u64,
    /// The share of the step done, 0..1; below 0 = not known.
    fraction: f64,
    began: Option<Instant>,
    step_began: Option<Instant>,
    /// Seconds left in the step when last reckoned, and when.
    left: Option<(f64, Instant)>,
}

impl View {
    const fn new() -> Self {
        Self {
            step: 0,
            steps: 0,
            label: String::new(),
            done: 0,
            total: 0,
            fraction: -1.0,
            began: None,
            step_began: None,
            left: None,
        }
    }

    /// Seconds left in the step now.
    fn seconds_left(&self) -> Option<f64> {
        self.left
            .map(|(s, at)| (s - at.elapsed().as_secs_f64()).max(0.0))
    }
}

/// A `progress` line of the preload's, taken into the view; false for any other line.
fn progress_line(line: &str) -> bool {
    if let Some(rest) = line.strip_prefix("@step ") {
        let mut words = rest.splitn(3, ' ');
        let (Some(n), Some(of)) = (
            words.next().and_then(|w| w.parse().ok()),
            words.next().and_then(|w| w.parse().ok()),
        ) else {
            return false;
        };
        let mut view = lock(&VIEW);
        view.step = n;
        view.steps = of;
        view.label = words.next().unwrap_or("").to_owned();
        view.done = 0;
        view.total = 0;
        view.fraction = -1.0;
        view.step_began = Some(Instant::now());
        view.left = None;
        return true;
    }
    if let Some(rest) = line.strip_prefix("@count ") {
        let mut words = rest.split(' ');
        let (Some(done), Some(total), Some(fraction)) = (
            words.next().and_then(|w| w.parse::<u64>().ok()),
            words.next().and_then(|w| w.parse::<u64>().ok()),
            words.next().and_then(|w| w.parse::<f64>().ok()),
        ) else {
            return false;
        };
        let mut view = lock(&VIEW);
        view.done = done;
        view.total = total;
        view.fraction = fraction;
        // The time left: the step's pace so far, smoothed so that it does not jump about.
        let spent = view.step_began.map_or(0.0, |t| t.elapsed().as_secs_f64());
        if fraction > 0.02 && spent > 1.5 {
            let raw = spent * (1.0 - fraction.min(1.0)) / fraction;
            let smooth = match view.seconds_left() {
                Some(was) => was + (raw - was) * 0.15,
                None => raw,
            };
            view.left = Some((smooth, Instant::now()));
        }
        return true;
    }
    false
}

// ---- The window ----

/// The client area at 96 DPI.
const WIDTH: i32 = 520;
const HEIGHT: i32 = 250;
const PAD: i32 = 28;

const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}
const BACK: u32 = rgb(20, 22, 27);
const TEXT: u32 = rgb(240, 242, 245);
const SOFT: u32 = rgb(170, 175, 186);
const DIM: u32 = rgb(118, 124, 136);
const ACCENT: u32 = rgb(88, 166, 255);
const ACCENT_HOVER: u32 = rgb(122, 186, 255);
const ACCENT_DOWN: u32 = rgb(66, 138, 222);
const TRACK: u32 = rgb(40, 44, 53);
const BUTTON: u32 = rgb(44, 48, 57);
const BUTTON_HOVER: u32 = rgb(60, 65, 76);
const BUTTON_DOWN: u32 = rgb(36, 39, 47);

const NO_BUTTON: u8 = 0;

std::thread_local! {
    /// The button under the mouse, the one held down, and whether leaving is watched.
    static MOUSE: std::cell::Cell<(u8, u8, bool)> = const { std::cell::Cell::new((NO_BUTTON, NO_BUTTON, false)) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn window_thread() {
    // SAFETY: Win32 calls on this thread's own window; strings outlive the calls.
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let instance = GetModuleHandleW(std::ptr::null());
        let class = wide("NezonLoadingWindow");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(window_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: std::ptr::null_mut(),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class.as_ptr(),
            hIconSm: std::ptr::null_mut(),
        };
        RegisterClassExW(&wc);
        let title = wide("Nezon: preparing shaders");
        let window = CreateWindowExW(
            WS_EX_APPWINDOW,
            class.as_ptr(),
            title.as_ptr(),
            STYLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            WIDTH,
            HEIGHT,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        );
        if window.is_null() {
            return;
        }
        // A dark title bar to match (Windows 11 colours it; older ones ignore what they lack).
        let dark: i32 = 1;
        DwmSetWindowAttribute(
            window,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&raw const dark).cast(),
            4,
        );
        let caption: u32 = BACK;
        DwmSetWindowAttribute(
            window,
            DWMWA_CAPTION_COLOR as u32,
            (&raw const caption).cast(),
            4,
        );
        // Sized for the monitor's DPI and centred on it.
        let dpi = GetDpiForWindow(window).max(96);
        let mut frame = RECT {
            left: 0,
            top: 0,
            right: scale(WIDTH, dpi),
            bottom: scale(HEIGHT, dpi),
        };
        AdjustWindowRectExForDpi(&mut frame, STYLE, 0, WS_EX_APPWINDOW, dpi);
        let (w, h) = (frame.right - frame.left, frame.bottom - frame.top);
        let mut monitor: MONITORINFO = std::mem::zeroed();
        monitor.cbSize = size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(
            MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST),
            &mut monitor,
        ) != 0
        {
            let work = monitor.rcWork;
            let x = work.left + (work.right - work.left - w) / 2;
            let y = work.top + (work.bottom - work.top - h) / 2;
            SetWindowPos(
                window,
                std::ptr::null_mut(),
                x,
                y,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        // Twice: a process started hidden (the launcher's runs, STARTF_USESHOWWINDOW) has its
        // first ShowWindow taken as that, the second as asked.
        ShowWindow(window, SW_SHOWNORMAL);
        ShowWindow(window, SW_SHOWNORMAL);
        SetForegroundWindow(window);
        SetTimer(window, 1, 33, None);
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

const STYLE: u32 = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;

fn scale(v: i32, dpi: u32) -> i32 {
    (v as i64 * dpi as i64 / 96) as i32
}

/// The Quit and Play now buttons, in client pixels.
fn buttons(dpi: u32) -> (RECT, RECT) {
    let s = |v| scale(v, dpi);
    let play = RECT {
        left: s(WIDTH - PAD - 120),
        top: s(HEIGHT - PAD - 32),
        right: s(WIDTH - PAD),
        bottom: s(HEIGHT - PAD),
    };
    let quit = RECT {
        left: s(WIDTH - PAD - 120 - 10 - 92),
        top: play.top,
        right: s(WIDTH - PAD - 130),
        bottom: play.bottom,
    };
    (quit, play)
}

fn button_at(dpi: u32, x: i32, y: i32) -> u8 {
    let (quit, play) = buttons(dpi);
    let inside = |r: &RECT| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
    if inside(&play) {
        PLAY_NOW
    } else if inside(&quit) {
        QUIT
    } else {
        NO_BUTTON
    }
}

fn choose(choice: u8) {
    let _ = CHOICE.compare_exchange(NONE, choice, Ordering::AcqRel, Ordering::Acquire);
}

unsafe extern "system" fn window_proc(
    window: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Win32 calls on this window, from its own thread.
    unsafe {
        let point = || {
            (
                (lparam & 0xffff) as i16 as i32,
                ((lparam >> 16) & 0xffff) as i16 as i32,
            )
        };
        match msg {
            WM_TIMER => {
                if OVER.load(Ordering::Acquire) {
                    DestroyWindow(window);
                } else {
                    InvalidateRect(window, std::ptr::null(), 0);
                }
                0
            }
            WM_ERASEBKGND => 1,
            WM_PAINT => {
                paint(window);
                0
            }
            WM_MOUSEMOVE => {
                let (x, y) = point();
                let over = button_at(GetDpiForWindow(window), x, y);
                let (_, down, watched) = MOUSE.get();
                if !watched {
                    let mut track = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: window,
                        dwHoverTime: 0,
                    };
                    TrackMouseEvent(&mut track);
                }
                MOUSE.set((over, down, true));
                0
            }
            WM_MOUSELEAVE => {
                let (_, down, _) = MOUSE.get();
                MOUSE.set((NO_BUTTON, down, false));
                0
            }
            WM_SETCURSOR if (lparam & 0xffff) as u32 == HTCLIENT => {
                let hand = MOUSE.get().0 != NO_BUTTON && CHOICE.load(Ordering::Acquire) == NONE;
                SetCursor(LoadCursorW(
                    std::ptr::null_mut(),
                    if hand { IDC_HAND } else { IDC_ARROW },
                ));
                1
            }
            WM_LBUTTONDOWN => {
                let (x, y) = point();
                let at = button_at(GetDpiForWindow(window), x, y);
                let (over, _, watched) = MOUSE.get();
                MOUSE.set((over, at, watched));
                if at != NO_BUTTON {
                    SetCapture(window);
                }
                0
            }
            WM_LBUTTONUP => {
                let (x, y) = point();
                let at = button_at(GetDpiForWindow(window), x, y);
                let (over, down, watched) = MOUSE.get();
                MOUSE.set((over, NO_BUTTON, watched));
                ReleaseCapture();
                if at != NO_BUTTON && at == down {
                    choose(at);
                }
                0
            }
            WM_KEYDOWN if wparam == VK_RETURN as usize => {
                choose(PLAY_NOW);
                0
            }
            WM_CLOSE => {
                // Closing it is Quit; the window goes once the preload has stopped.
                choose(QUIT);
                0
            }
            WM_DPICHANGED => {
                let to = &*(lparam as *const RECT);
                SetWindowPos(
                    window,
                    std::ptr::null_mut(),
                    to.left,
                    to.top,
                    to.right - to.left,
                    to.bottom - to.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                0
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(window, msg, wparam, lparam),
        }
    }
}

const WM_MOUSELEAVE: u32 = 0x02A3;

/// 12,345.
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn time_left(view: &View) -> String {
    let in_step = if view.step < view.steps {
        " in this step"
    } else {
        ""
    };
    match view.seconds_left() {
        _ if view.fraction >= 1.0 => "Done".to_owned(),
        None => "Working out the time left\u{2026}".to_owned(),
        Some(s) if s < 5.0 => format!("Almost done{in_step}"),
        Some(s) if s < 60.0 => format!("About {} s left{in_step}", ((s / 5.0).ceil() * 5.0) as u64),
        Some(s) => format!("About {} min left{in_step}", (s / 60.0).ceil() as u64),
    }
}

fn clock(d: Duration) -> String {
    let s = d.as_secs();
    format!("{}:{:02}", s / 60, s % 60)
}

/// What the window shows, drawn into a bitmap and copied to it.
unsafe fn paint(window: HWND) {
    // SAFETY: GDI objects made here are selected out and deleted before returning.
    unsafe {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let screen = BeginPaint(window, &mut ps);
        let mut client = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        GetClientRect(window, &mut client);
        let (w, h) = (client.right.max(1), client.bottom.max(1));
        let dc = CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, w, h);
        let old_bitmap = SelectObject(dc, bitmap);
        draw(dc, &client, GetDpiForWindow(window).max(96));
        BitBlt(screen, 0, 0, w, h, dc, 0, 0, SRCCOPY);
        SelectObject(dc, old_bitmap);
        DeleteObject(bitmap);
        DeleteDC(dc);
        EndPaint(window, &ps);
    }
}

struct Fonts {
    brand: HFONT,
    title: HFONT,
    body: HFONT,
    small: HFONT,
    button: HFONT,
}

impl Fonts {
    unsafe fn new(dpi: u32) -> Self {
        let face = wide("Segoe UI");
        // SAFETY: a NUL-terminated face name.
        let font = |px: i32, weight: i32| unsafe {
            CreateFontW(
                -scale(px, dpi),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                1,
                0,
                0,
                5,
                0,
                face.as_ptr(),
            )
        };
        Self {
            brand: font(12, 700),
            title: font(22, 600),
            body: font(14, 400),
            small: font(12, 400),
            button: font(14, 600),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for f in [self.brand, self.title, self.body, self.small, self.button] {
            // SAFETY: fonts made in `new`, no longer selected.
            unsafe { DeleteObject(f) };
        }
    }
}

unsafe fn fill(dc: HDC, r: &RECT, color: u32) {
    // SAFETY: a brush made and deleted here.
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(dc, r, brush);
        DeleteObject(brush);
    }
}

unsafe fn rounded(dc: HDC, r: &RECT, radius: i32, color: u32) {
    // SAFETY: a brush made here, selected out and deleted.
    unsafe {
        let brush = CreateSolidBrush(color);
        let old_brush = SelectObject(dc, brush);
        let old_pen = SelectObject(dc, GetStockObject(NULL_PEN));
        // (With no pen the fill stops one short of right and bottom.)
        RoundRect(dc, r.left, r.top, r.right + 1, r.bottom + 1, radius, radius);
        SelectObject(dc, old_pen);
        SelectObject(dc, old_brush);
        DeleteObject(brush);
    }
}

unsafe fn text(dc: HDC, s: &str, r: RECT, font: HFONT, color: u32, flags: u32) {
    // (DrawTextW reads an empty string's first character: none is drawn, and the text ends in a NUL.)
    if s.is_empty() {
        return;
    }
    let line = wide(s);
    let mut r = r;
    // SAFETY: the text and rectangle live across the call.
    unsafe {
        SelectObject(dc, font);
        SetTextColor(dc, color);
        DrawTextW(
            dc,
            line.as_ptr(),
            line.len() as i32 - 1,
            &mut r,
            flags | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
        );
    }
}

unsafe fn draw(dc: HDC, client: &RECT, dpi: u32) {
    let s = |v: i32| scale(v, dpi);
    let view = lock(&VIEW);
    let choice = CHOICE.load(Ordering::Acquire);
    let (over, down, _) = MOUSE.get();
    let row = |top: i32, height: i32| RECT {
        left: s(PAD),
        top: s(top),
        right: s(WIDTH - PAD),
        bottom: s(top + height),
    };
    // SAFETY: GDI drawing into our bitmap; fonts are selected out before they are dropped.
    unsafe {
        fill(dc, client, BACK);
        SetBkMode(dc, 1); // TRANSPARENT
        let fonts = Fonts::new(dpi);
        let old_font = SelectObject(dc, fonts.body);

        text(dc, "NEZON", row(18, 16), fonts.brand, ACCENT, DT_LEFT);
        let title = match choice {
            PLAY_NOW => "Starting the game\u{2026}",
            QUIT => "Stopping\u{2026}",
            _ => "Preparing shaders",
        };
        text(
            dc,
            title,
            row(36, 32),
            fonts.title,
            TEXT,
            DT_LEFT | DT_END_ELLIPSIS,
        );
        let step = if view.step == 0 {
            "Getting started\u{2026}".to_owned()
        } else {
            format!(
                "Step {} of {}  \u{00b7}  {}",
                view.step, view.steps, view.label
            )
        };
        text(
            dc,
            &step,
            row(70, 20),
            fonts.body,
            SOFT,
            DT_LEFT | DT_END_ELLIPSIS,
        );

        // The bar: the share done, or, not known yet, a piece that goes to and fro.
        let bar = row(102, 10);
        let radius = bar.bottom - bar.top;
        rounded(dc, &bar, radius, TRACK);
        let span = bar.right - bar.left;
        if view.fraction >= 0.0 {
            let filled = (span as f64 * view.fraction.min(1.0)) as i32;
            if filled > 0 {
                let r = RECT {
                    right: bar.left + filled.max(radius),
                    ..bar
                };
                rounded(dc, &r, radius, ACCENT);
            }
        } else if view.step > 0 {
            let t = view.began.map_or(0.0, |b| b.elapsed().as_secs_f64());
            let piece = span * 28 / 100;
            let at = bar.left + (((t * 0.7) % 1.4 - 0.4) * span as f64) as i32;
            let r = RECT {
                left: at.max(bar.left),
                right: (at + piece).min(bar.right),
                ..bar
            };
            if r.right - r.left > radius {
                rounded(dc, &r, radius, ACCENT);
            }
        }

        let unit = view
            .label
            .split_whitespace()
            .last()
            .unwrap_or("")
            .to_lowercase();
        let count = match (view.step, view.total) {
            (0, _) => String::new(),
            (_, 0) if view.done == 0 => format!("Counting {unit}\u{2026}"),
            (_, 0) => format!("{} {unit}", thousands(view.done)),
            (_, total) => format!(
                "{} of {} {unit}",
                thousands(view.done.min(total)),
                thousands(total)
            ),
        };
        text(
            dc,
            &count,
            row(122, 20),
            fonts.body,
            TEXT,
            DT_LEFT | DT_END_ELLIPSIS,
        );
        if view.fraction >= 0.0 && view.step > 0 {
            let percent = format!("{}%", (view.fraction.min(1.0) * 100.0).floor() as u32);
            text(dc, &percent, row(122, 20), fonts.body, TEXT, DT_RIGHT);
        }
        if view.step > 0 {
            text(
                dc,
                &time_left(&view),
                row(144, 18),
                fonts.small,
                SOFT,
                DT_LEFT | DT_END_ELLIPSIS,
            );
        }
        if let Some(began) = view.began {
            text(
                dc,
                &format!("Elapsed {}", clock(began.elapsed())),
                row(144, 18),
                fonts.small,
                DIM,
                DT_RIGHT,
            );
        }

        let (quit, play) = buttons(dpi);
        let hint = RECT {
            left: s(PAD),
            top: quit.top,
            right: quit.left - s(10),
            bottom: quit.bottom,
        };
        text(
            dc,
            "Progress is kept if you stop early.",
            hint,
            fonts.small,
            DIM,
            DT_LEFT | DT_END_ELLIPSIS,
        );
        let idle = choice == NONE;
        let (quit_color, play_color) = (
            match (idle, over == QUIT, down == QUIT) {
                (false, ..) => BUTTON_DOWN,
                (_, true, true) => BUTTON_DOWN,
                (_, true, false) => BUTTON_HOVER,
                _ => BUTTON,
            },
            match (idle, over == PLAY_NOW, down == PLAY_NOW) {
                (false, ..) => ACCENT_DOWN,
                (_, true, true) => ACCENT_DOWN,
                (_, true, false) => ACCENT_HOVER,
                _ => ACCENT,
            },
        );
        rounded(dc, &quit, s(8), quit_color);
        rounded(dc, &play, s(8), play_color);
        text(
            dc,
            "Quit",
            quit,
            fonts.button,
            if idle { TEXT } else { DIM },
            DT_CENTER,
        );
        text(
            dc,
            "Play now",
            play,
            fonts.button,
            if idle { rgb(255, 255, 255) } else { SOFT },
            DT_CENTER,
        );

        SelectObject(dc, old_font);
        drop(fonts);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thousands_groups() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1000), "1,000");
        assert_eq!(thousands(1_702_345), "1,702,345");
    }

    #[test]
    fn reads_progress_lines() {
        assert!(!progress_line("12000 shaders in the cache, 31 s"));
        assert!(progress_line("@step 2 2 Building pipelines"));
        assert!(progress_line("@count 850 1700 0.5000"));
        let view = lock(&VIEW);
        assert_eq!(
            (view.step, view.steps, view.label.as_str()),
            (2, 2, "Building pipelines")
        );
        assert_eq!((view.done, view.total), (850, 1700));
        assert!((view.fraction - 0.5).abs() < 1e-9);
    }
}
