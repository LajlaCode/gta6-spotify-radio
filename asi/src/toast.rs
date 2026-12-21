//! A Spotify-style now-playing card on the right side of the game window (`toast = true` in vi_radio.toml, the
//! default). When the Spotify station starts playing, or the song changes while it plays, a dark rounded card with the
//! album cover, a green equalizer, the title, the artists and the song's progress slides in from the right edge, stays
//! `toast_seconds` (default 6), and slides out. Leaving the station hides it.
//!
//! It is a window of our own (layered, topmost, click-through, never focused) over the game, drawn on one thread of
//! ours with GDI; the game's own rendering is not touched. So it shows while the game runs windowed or borderless,
//! not in exclusive full screen. It only shows while the game window is in front.
//!
//! link.rs feeds it (show / text / cover / time / hide); art.rs ToastCover reads the cover for it.
use crate::log;
use crate::toast_paint::{self as paint, Layout, Look};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    ClientToScreen, CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW, GdiFlush,
    GetTextExtentPoint32W,
    SelectObject, SetBkMode, SetTextColor, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, HBITMAP, HDC, HFONT, HGDIOBJ,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EnumWindows, GetClientRect, GetForegroundWindow,
    GetSystemMetrics, GetWindowThreadProcessId, IsIconic, IsWindowVisible, PeekMessageW, RegisterClassW, SetWindowPos,
    ShowWindow, TranslateMessage, UnregisterClassW, UpdateLayeredWindow, HWND_TOPMOST, MSG, WNDCLASSW,
};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Place { Top, Middle, Bottom }

#[derive(Clone, Copy, Debug)]
pub struct Cfg {
    pub on: bool,
    pub seconds: f32,
    pub place: Place,
    pub scale: f32,
    pub hints: bool, // the key-hint strip under the first card of a game session (`toast_hints`)
}

static CFG: OnceLock<Cfg> = OnceLock::new();

/// What the card shows; written by the link thread, read by ours each frame.
struct Now {
    title: String,
    artist: String,
    cover: Option<Arc<Vec<u8>>>, // 256x256 RGBA (art.rs decode)
    pos_ms: u64,
    len_ms: u64,
    playing: bool,
    time_at: Option<Instant>,
    note: String,           // a short message in place of the header (station volume), with a level for the bar
    note_level: f32,
    note_at: Option<Instant>,
    show: u64, // +1: slide in (or stay and start the wait again)
    hide: u64, // +1: slide out
}

static NOW: Mutex<Now> = Mutex::new(Now {
    title: String::new(), artist: String::new(), cover: None, pos_ms: 0, len_ms: 0, playing: false, time_at: None,
    note: String::new(), note_level: 0.0, note_at: None, show: 0, hide: 0,
});
static STOP: AtomicBool = AtomicBool::new(false);
static THREAD: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

pub fn enabled() -> bool { CFG.get().is_some_and(|c| c.on) }

/// Read the settings and start the card's thread (once).
pub fn start(cfg: Cfg) {
    let _ = CFG.set(cfg);
    if !cfg.on { log("toast: toast = false: no now-playing card"); return; }
    let mut t = match THREAD.lock() { Ok(t) => t, Err(_) => return };
    if t.is_some() { return; }
    STOP.store(false, Ordering::SeqCst);
    match std::thread::Builder::new().name("vi_radio toast".into()).spawn(run) {
        Ok(h) => {
            *t = Some(h);
            log(&format!("toast: now-playing card on the right ({:?}), {} s per song", cfg.place, cfg.seconds));
        }
        Err(e) => log(&format!("toast: thread spawn failed: {e}")),
    }
}

/// Stop the thread (its window goes with it). False = it did not stop within 2 s.
pub fn stop() -> bool {
    STOP.store(true, Ordering::SeqCst);
    let h = match THREAD.lock() { Ok(mut t) => t.take(), Err(_) => return false };
    let Some(h) = h else { return true };
    let t0 = Instant::now();
    while !h.is_finished() {
        if t0.elapsed() > Duration::from_secs(2) {
            log("toast: thread did not stop within 2 s");
            if let Ok(mut t) = THREAD.lock() { *t = Some(h); }
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = h.join();
    true
}

fn with<F: FnOnce(&mut Now)>(f: F) { if let Ok(mut n) = NOW.lock() { f(&mut n); } }

/// A new song (or the station just tuned): slide the card in with this text.
pub fn show(title: &str, artist: &str) {
    if !enabled() { return; }
    with(|n| { n.title = title.to_string(); n.artist = artist.to_string(); n.show += 1; });
}
/// The same song's text got better (all its artists found): change it in place.
pub fn text(title: &str, artist: &str) {
    if !enabled() { return; }
    with(|n| if n.title != title || n.artist != artist { n.title = title.to_string(); n.artist = artist.to_string(); });
}
pub fn cover(px: Option<Arc<Vec<u8>>>) {
    if !enabled() { return; }
    with(|n| n.cover = px);
}
pub fn time(pos_ms: u64, len_ms: u64, playing: bool) {
    if !enabled() { return; }
    with(|n| { n.pos_ms = pos_ms; n.len_ms = len_ms; n.playing = playing; n.time_at = Some(Instant::now()); });
}
/// A short message on the card for a few seconds (the header, and `level` 0..1 on the bar): shows the card.
pub fn note(text: &str, level: f32) {
    if !enabled() { return; }
    with(|n| { n.note = text.to_string(); n.note_level = level; n.note_at = Some(Instant::now()); n.show += 1; });
}
pub fn hide() {
    if !enabled() { return; }
    with(|n| n.hide += 1);
}

const SLIDE_IN: f32 = 0.32;
/// How long a note (station volume) replaces the header.
const NOTE_FOR: Duration = Duration::from_millis(2500);
const SLIDE_OUT: f32 = 0.26;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase { Hidden, In(Instant), Hold(Instant), Out(Instant) }

fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() }

unsafe extern "system" fn wndproc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT { DefWindowProcW(h, msg, w, l) }

/// The game's window: the biggest visible top-level window of this process that is not ours.
struct Find { pid: u32, skip: HWND, best: HWND, area: i64 }
unsafe extern "system" fn find_cb(h: HWND, l: LPARAM) -> BOOL {
    let f = &mut *(l as *mut Find);
    let mut pid = 0u32;
    GetWindowThreadProcessId(h, &mut pid);
    if pid == f.pid && h != f.skip && IsWindowVisible(h) != 0 {
        let mut r: RECT = std::mem::zeroed();
        GetClientRect(h, &mut r);
        let a = (r.right - r.left) as i64 * (r.bottom - r.top) as i64;
        if a > f.area { f.area = a; f.best = h; }
    }
    1
}
unsafe fn game_window(skip: HWND) -> HWND {
    let mut f = Find { pid: GetCurrentProcessId(), skip, best: std::ptr::null_mut(), area: 0 };
    EnumWindows(Some(find_cb), &mut f as *mut Find as LPARAM);
    f.best
}

/// The game's client area on screen, and whether the card may show (the game in front, not minimized).
unsafe fn target(game: HWND) -> (RECT, bool) {
    if game.is_null() {
        let r = RECT { left: 0, top: 0, right: GetSystemMetrics(0), bottom: GetSystemMetrics(1) };
        return (r, true);
    }
    let mut r: RECT = std::mem::zeroed();
    GetClientRect(game, &mut r);
    let mut p = POINT { x: 0, y: 0 };
    ClientToScreen(game, &mut p);
    let r = RECT { left: p.x, top: p.y, right: p.x + r.right, bottom: p.y + r.bottom };
    let fg = GetForegroundWindow();
    let mut pid = 0u32;
    if !fg.is_null() { GetWindowThreadProcessId(fg, &mut pid); }
    let front = pid == GetCurrentProcessId() && IsIconic(game) == 0;
    (r, front && r.right - r.left > 100 && r.bottom - r.top > 100)
}

struct Fonts { scale: f32, header: HFONT, title: HFONT, artist: HFONT, time: HFONT, key: HFONT, label: HFONT }
impl Fonts {
    unsafe fn new(l: &Layout) -> Fonts {
        let face = wide("Segoe UI");
        let mk = |h: i32, weight: i32| CreateFontW(-h, 0, 0, 0, weight, 0, 0, 0, 1 /*DEFAULT_CHARSET*/, 0, 0,
                                                   4 /*ANTIALIASED_QUALITY*/, 0, face.as_ptr());
        Fonts { scale: l.s, header: mk(l.f_header, 700), title: mk(l.f_title, 700), artist: mk(l.f_artist, 400), time: mk(l.f_time, 400),
                key: mk(l.f_hint, 700), label: mk(l.f_hint, 400) }
    }
    unsafe fn free(&self) {
        for f in [self.header, self.title, self.artist, self.time, self.key, self.label] { if !f.is_null() { DeleteObject(f as HGDIOBJ); } }
    }
}

struct Surface { dc: HDC, bmp: HBITMAP, old: HGDIOBJ, bits: *mut u32, w: i32, h: i32 }
impl Surface {
    unsafe fn new(w: i32, h: i32) -> Option<Surface> {
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        if dc.is_null() { return None; }
        let mut bi: BITMAPINFO = std::mem::zeroed();
        bi.bmiHeader = BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h,
                                          biPlanes: 1, biBitCount: 32, ..std::mem::zeroed() };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let bmp = CreateDIBSection(dc, &bi, 0 /*DIB_RGB_COLORS*/, &mut bits, std::ptr::null_mut(), 0);
        if bmp.is_null() || bits.is_null() { DeleteDC(dc); return None; }
        let old = SelectObject(dc, bmp as HGDIOBJ);
        Some(Surface { dc, bmp, old, bits: bits as *mut u32, w, h })
    }
    unsafe fn free(&self) {
        SelectObject(self.dc, self.old);
        DeleteObject(self.bmp as HGDIOBJ);
        DeleteDC(self.dc);
    }
    unsafe fn pixels(&mut self) -> &mut [u32] { std::slice::from_raw_parts_mut(self.bits, (self.w * self.h) as usize) }
}

unsafe fn draw_text(dc: HDC, font: HFONT, color: (u8, u8, u8), r: paint::Rect, s: &str, right: bool) {
    if s.is_empty() { return; }
    SelectObject(dc, font as HGDIOBJ);
    SetTextColor(dc, color.0 as u32 | (color.1 as u32) << 8 | (color.2 as u32) << 16);
    let w: Vec<u16> = s.encode_utf16().collect();
    let mut rc = RECT { left: r.x0, top: r.y0, right: r.x1, bottom: r.y1 };
    // DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX (| DT_RIGHT)
    let flags: u32 = 0x20 | 0x4 | 0x8000 | 0x800 | if right { 0x2 } else { 0 };
    DrawTextW(dc, w.as_ptr(), w.len() as i32, &mut rc, flags as _);
}

/// Text width in px with this font.
unsafe fn text_w(dc: HDC, font: HFONT, s: &str) -> i32 {
    SelectObject(dc, font as HGDIOBJ);
    let w: Vec<u16> = s.encode_utf16().collect();
    let mut sz = SIZE { cx: 0, cy: 0 };
    GetTextExtentPoint32W(dc, w.as_ptr(), w.len() as i32, &mut sz);
    sz.cx
}

/// The strip's content: key chips (their box and text) and labels (where, and the text).
struct Hints { chips: Vec<paint::Rect>, keys: Vec<String>, labels: Vec<(paint::Rect, &'static str)> }

unsafe fn lay_out_hints(dc: HDC, f: &Fonts, l: &Layout) -> Hints {
    let k = crate::pad::key_names(); // next, previous, louder, quieter
    let groups: [(Vec<&str>, &'static str); 3] = [
        (vec![k[0].as_str()], "Next"),
        (vec![k[1].as_str()], "Previous"),
        (vec![k[3].as_str(), k[2].as_str()], "Volume"),
    ];
    let px = |v: f32| (v * l.s).round() as i32;
    let mut h = Hints { chips: Vec::new(), keys: Vec::new(), labels: Vec::new() };
    let mut x = l.strip.x0 + px(12.0);
    for (keys, label) in groups {
        let keys: Vec<&str> = keys.into_iter().filter(|s| !s.is_empty()).collect();
        if keys.is_empty() { continue; }
        for (i, key) in keys.iter().enumerate() {
            if i > 0 { x += px(4.0); }
            let w = (text_w(dc, f.key, key) + px(12.0)).max(px(20.0));
            if x + w > l.strip.x1 - px(8.0) { return h; }
            h.chips.push(l.chip(x, w));
            h.keys.push(key.to_string());
            x += w;
        }
        x += px(6.0);
        let lw = text_w(dc, f.label, label);
        if x + lw > l.strip.x1 - px(8.0) { return h; }
        h.labels.push((paint::Rect { x0: x, y0: l.strip.y0, x1: x + lw + px(2.0), y1: l.strip.y1 }, label));
        x += lw + px(16.0);
    }
    h
}

unsafe fn draw_centered(dc: HDC, font: HFONT, color: (u8, u8, u8), r: paint::Rect, s: &str) {
    SelectObject(dc, font as HGDIOBJ);
    SetTextColor(dc, color.0 as u32 | (color.1 as u32) << 8 | (color.2 as u32) << 16);
    let w: Vec<u16> = s.encode_utf16().collect();
    let mut rc = RECT { left: r.x0, top: r.y0, right: r.x1, bottom: r.y1 };
    // DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX
    DrawTextW(dc, w.as_ptr(), w.len() as i32, &mut rc, (0x1u32 | 0x4 | 0x20 | 0x800) as _);
}

/// How long the key hints stay (from the first card's slide-in), and their fade at the end.
const HINTS_FOR: Duration = Duration::from_secs(7);
const HINTS_FADE: f32 = 0.35;

fn run() {
    let cfg = *CFG.get().expect("toast cfg");
    unsafe {
        let cls = wide("vi_radio_toast");
        let inst = GetModuleHandleW(std::ptr::null());
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(wndproc);
        wc.hInstance = inst;
        wc.lpszClassName = cls.as_ptr();
        RegisterClassW(&wc);
        // WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST; WS_POPUP
        let ex: u32 = 0x80000 | 0x20 | 0x80 | 0x0800_0000 | 0x8;
        let title = wide("vi_radio now playing");
        let hwnd = CreateWindowExW(ex as _, cls.as_ptr(), title.as_ptr(), 0x8000_0000u32 as _, 0, 0, 1, 1,
                                   std::ptr::null_mut(), std::ptr::null_mut(), inst, std::ptr::null());
        if hwnd.is_null() { log("toast: window not created"); return; }
        let mut game: HWND = std::ptr::null_mut();
        let mut next_find = Instant::now();
        let mut phase = Phase::Hidden;
        let (mut seen_show, mut seen_hide) = match NOW.lock() { Ok(n) => (n.show, n.hide), Err(_) => (0, 0) };
        let mut visible = false;
        let mut fonts: Option<Fonts> = None;
        let mut surf: Option<Surface> = None;
        let mut cover_cache: Option<(usize, usize, Vec<[u8; 3]>, (u8, u8, u8))> = None; // (Arc ptr, side, px, tint)
        let t0 = Instant::now();
        let mut said_shown = false;
        let mut hints_until: Option<Instant> = None;
        let mut hints_used = !cfg.hints;
        while !STOP.load(Ordering::SeqCst) {
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, 1 /*PM_REMOVE*/) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            // the game's window can come late or be replaced: look again now and then
            if Instant::now() >= next_find {
                let g = game_window(hwnd);
                if g != game { game = g; }
                next_find = Instant::now() + Duration::from_secs(if game.is_null() { 1 } else { 5 });
            }
            // what the link thread asked for
            let (title, artist, cover, progress, time_text, playing, show, hidecount, header) = match NOW.lock() {
                Ok(n) => {
                    let pos = match n.time_at {
                        Some(at) if n.playing => n.pos_ms + at.elapsed().as_millis() as u64,
                        _ => n.pos_ms,
                    }.min(n.len_ms);
                    let (p, tt) = if n.len_ms > 0 {
                        (Some(pos as f32 / n.len_ms as f32), format!("{} / {}", paint::clock(pos), paint::clock(n.len_ms)))
                    } else { (None, String::new()) };
                    let note = n.note_at.is_some_and(|t| t.elapsed() < NOTE_FOR);
                    let (p, tt) = if note { (Some(n.note_level), String::new()) } else { (p, tt) };
                    let header = if note { n.note.clone() } else { "NOW PLAYING ON SPOTIFY".to_string() };
                    (n.title.clone(), n.artist.clone(), n.cover.clone(), p, tt, n.playing || n.time_at.is_none(), n.show, n.hide, header)
                }
                Err(_) => break,
            };
            let now = Instant::now();
            if show != seen_show {
                seen_show = show;
                if matches!(phase, Phase::Hidden | Phase::Out(_)) && !hints_used {
                    hints_used = true;
                    hints_until = Some(now + HINTS_FOR);
                }
                phase = match phase {
                    Phase::Hidden | Phase::Out(_) => Phase::In(now),
                    Phase::In(t) => Phase::In(t),
                    Phase::Hold(_) => Phase::Hold(now),
                };
            } else if hidecount != seen_hide {
                phase = match phase {
                    Phase::In(_) | Phase::Hold(_) => Phase::Out(now),
                    p => p,
                };
            }
            seen_hide = hidecount;
            // the timeline
            let hold = Duration::from_secs_f32(cfg.seconds.max(1.0));
            let (dx, alpha) = match phase {
                Phase::Hidden => (1.0, 0.0),
                Phase::In(t) => {
                    let k = t.elapsed().as_secs_f32() / SLIDE_IN;
                    if k >= 1.0 { phase = Phase::Hold(now); (0.0, 1.0) } else { let e = paint::ease_out(k); (1.0 - e, e) }
                }
                Phase::Hold(t) => { if t.elapsed() >= hold { phase = Phase::Out(now); } (0.0, 1.0) }
                Phase::Out(t) => {
                    let k = t.elapsed().as_secs_f32() / SLIDE_OUT;
                    if k >= 1.0 { phase = Phase::Hidden; (1.0, 0.0) } else { let e = k * k; (e, 1.0 - e) }
                }
            };
            let (area, front) = target(game);
            if phase == Phase::Hidden || !front {
                if visible { ShowWindow(hwnd, 0 /*SW_HIDE*/); visible = false; }
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            // size: the card scales with the game's height (380 x 92 at 1080p)
            let (aw, ah) = (area.right - area.left, area.bottom - area.top);
            let s = (ah as f32 / 1080.0 * cfg.scale).clamp(0.6, 3.0);
            let l = Layout::new(s);
            if fonts.as_ref().map_or(true, |f| (f.scale - l.s).abs() > 0.001) {
                if let Some(f) = fonts.take() { f.free(); }
                fonts = Some(Fonts::new(&l));
            }
            if surf.as_ref().map_or(true, |x| x.w != l.w || x.h != l.h) {
                if let Some(x) = surf.take() { x.free(); }
                surf = Surface::new(l.w, l.h);
            }
            let (Some(sf), Some(f)) = (surf.as_mut(), fonts.as_ref()) else {
                std::thread::sleep(Duration::from_millis(200)); continue;
            };
            // the cover at the card's size (scaled once per cover and size)
            let side = l.cover_side();
            let key = cover.as_ref().map(|c| Arc::as_ptr(c) as usize).unwrap_or(0);
            if cover_cache.as_ref().map_or(true, |c| c.0 != key || c.1 != side) {
                cover_cache = Some(match &cover {
                    Some(c) => (key, side, paint::scale_cover(c, crate::icon::W, side), paint::tint(c)),
                    None => (0, side, Vec::new(), paint::BASE),
                });
            }
            let (cpx, tint) = match &cover_cache { Some(c) if c.0 != 0 => (Some(&c.2[..]), c.3), _ => (None, paint::BASE) };
            let t = t0.elapsed().as_secs_f32();
            // the key hints: the first card of the session, fading out at the end
            let hints = match hints_until {
                Some(u) => {
                    let left = u.saturating_duration_since(Instant::now()).as_secs_f32();
                    if left <= 0.0 { hints_until = None; }
                    (left / HINTS_FADE).clamp(0.0, 1.0)
                }
                None => 0.0,
            };
            let hl = if hints > 0.0 { Some(lay_out_hints(sf.dc, f, &l)) } else { None };
            let chips: &[paint::Rect] = hl.as_ref().map_or(&[], |h| &h.chips[..]);
            let look = Look { cover: cpx, tint, progress, bars: paint::bars(t, playing), hints, chips };
            paint::paint(sf.pixels(), &l, &look);
            SetBkMode(sf.dc, 1 /*TRANSPARENT*/);
            if let Some(h) = &hl {
                for (c, k) in h.chips.iter().zip(&h.keys) { draw_centered(sf.dc, f.key, paint::WHITE, *c, k); }
                for (r, label) in &h.labels { draw_text(sf.dc, f.label, paint::GREY, *r, label, false); }
            }
            draw_text(sf.dc, f.header, paint::GREEN, l.header, &header, false);
            draw_text(sf.dc, f.title, paint::WHITE, l.title, if title.is_empty() { "Spotify" } else { &title }, false);
            draw_text(sf.dc, f.artist, paint::GREY, l.artist, &artist, false);
            draw_text(sf.dc, f.time, paint::GREY, l.time, &time_text, true);
            GdiFlush();
            paint::finish(sf.pixels(), &l, hints);
            // place: right edge of the game, 28 px in (at 1080p); slides from beyond the edge
            let margin = (28.0 * s) as i32;
            let card_x = area.right - margin - l.w + l.m as i32;
            let x = card_x + ((aw.min(l.w + margin) as f32) * dx) as i32;
            let y = match cfg.place {
                Place::Top => area.top + (ah as f32 * 0.10) as i32,
                Place::Middle => area.top + (ah - l.h) / 2,
                Place::Bottom => area.bottom - (ah as f32 * 0.20) as i32 - l.h,
            } - l.m as i32;
            let dst = POINT { x, y };
            let size = SIZE { cx: l.w, cy: l.h };
            let src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION { BlendOp: 0, BlendFlags: 0, SourceConstantAlpha: (alpha * 255.0) as u8, AlphaFormat: 1 };
            UpdateLayeredWindow(hwnd, std::ptr::null_mut(), &dst, &size, sf.dc, &src, 0, &blend, 2 /*ULW_ALPHA*/);
            if !visible {
                ShowWindow(hwnd, 4 /*SW_SHOWNOACTIVATE*/);
                // over the game: topmost again each time it shows (SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE)
                SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, (0x2 | 0x1 | 0x10) as _);
                visible = true;
                if !said_shown { log(&format!("toast: first card shown at {x},{y} ({}x{}, scale {s:.2})", l.w, l.h)); said_shown = true; }
            }
            std::thread::sleep(Duration::from_millis(match phase { Phase::Hold(_) => 33, _ => 15 }));
        }
        if let Some(x) = surf.take() { x.free(); }
        if let Some(f) = fonts.take() { f.free(); }
        DestroyWindow(hwnd);
        UnregisterClassW(cls.as_ptr(), inst);
    }
}
