//! Controller skip: hold d-pad left (the radio wheel) and press B for Spotify's next song, X to go back (Circle and
//! Square on a DualSense or DualShock 4). Read straight from the controller, only while the game window is in front:
//! through XInput (as larp reads it), or, for those two, which are not XInput devices and which vodka reads over HID, from their HID
//! reports (hidpad.rs). link.rs acts on a press only while the game plays our station. `controller_skip = false` in
//! vi_radio.toml turns it off. The game sees the buttons too (with the wheel open X and B do nothing there).

use crate::log;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Threading::WaitForSingleObject;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

// XINPUT_GAMEPAD wButtons (hidpad.rs reports a DualSense or DualShock 4 in the same layout)
pub(crate) const DPAD_LEFT: u16 = 0x0004;
pub(crate) const B: u16 = 0x2000;
pub(crate) const X: u16 = 0x4000;
/// A press waits this long for link.rs (a busy tick can take a moment); older ones are dropped, never acted on late.
const FRESH: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(10);
/// An empty controller slot is slow to ask (XInput); empty ones are looked at this often.
const SCAN: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Skip { Next, Previous }

static STOP: AtomicBool = AtomicBool::new(false);
static THREAD: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);
static PRESSES: Mutex<Vec<(Instant, Skip)>> = Mutex::new(Vec::new());
/// Keyboard skip keys (virtual-key codes; 0 = none): `key_next` / `key_prev` in vi_radio.toml, End / Home by default.
static KEY_NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x23);
static KEY_PREV: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x24);

/// A key name from vi_radio.toml as a virtual-key code: END, HOME, PAGEUP, PAGEDOWN, INSERT, DELETE, F1-F24, a letter
/// or digit, a few symbols, or a hex code (0x23). Some(0) = off/none; None = not understood.
pub fn key_code(name: &str) -> Option<u32> {
    let n = name.trim().trim_matches(|c| c == '"' || c == '\'').to_ascii_uppercase();
    let named = match n.as_str() {
        "" | "OFF" | "NONE" => Some(0),
        "END" => Some(0x23), "HOME" => Some(0x24), "PAGEUP" | "PGUP" => Some(0x21), "PAGEDOWN" | "PGDN" => Some(0x22),
        "INSERT" | "INS" => Some(0x2d), "DELETE" | "DEL" => Some(0x2e), "PAUSE" => Some(0x13),
        "LEFT" => Some(0x25), "UP" => Some(0x26), "RIGHT" => Some(0x27), "DOWN" => Some(0x28),
        "[" => Some(0xdb), "]" => Some(0xdd), "," => Some(0xbc), "." => Some(0xbe), "-" => Some(0xbd), "=" => Some(0xbb),
        _ => None,
    };
    if named.is_some() { return named; }
    if let Some(h) = n.strip_prefix("0X") { return u32::from_str_radix(h, 16).ok().filter(|v| (1..=0xfe).contains(v)); }
    if let Some(f) = n.strip_prefix('F') { if let Ok(k) = f.parse::<u32>() { if (1..=24).contains(&k) { return Some(0x6f + k); } } }
    let mut c = n.chars();
    match (c.next(), c.next()) { (Some(ch), None) if ch.is_ascii_alphanumeric() => Some(ch as u32), _ => None }
}

/// Station volume keys (`key_louder` / `key_quieter`; = and - by default) and the steps pressed, not yet taken.
static KEY_UP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0xbb);
static KEY_DOWN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0xbd);
static VOL: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

pub fn set_volume_keys(up: u32, down: u32) {
    KEY_UP.store(up, Ordering::Relaxed);
    KEY_DOWN.store(down, Ordering::Relaxed);
}

/// Volume steps pressed since the last call (+ louder, - quieter); link.rs acts on them only while the station plays.
pub fn take_volume() -> i32 { VOL.swap(0, Ordering::SeqCst) }

/// A virtual-key code as a short name for the screen ("End", "Home", "=", "F9"); "" for none.
pub fn key_name(vk: u32) -> String {
    match vk {
        0 => String::new(),
        0x23 => "End".into(), 0x24 => "Home".into(), 0x21 => "PgUp".into(), 0x22 => "PgDn".into(),
        0x2d => "Ins".into(), 0x2e => "Del".into(), 0x13 => "Pause".into(),
        0x25 => "\u{2190}".into(), 0x26 => "\u{2191}".into(), 0x27 => "\u{2192}".into(), 0x28 => "\u{2193}".into(),
        0xdb => "[".into(), 0xdd => "]".into(), 0xbc => ",".into(), 0xbe => ".".into(), 0xbd => "-".into(), 0xbb => "=".into(),
        0x70..=0x87 => format!("F{}", vk - 0x6f),
        0x30..=0x39 | 0x41..=0x5a => char::from_u32(vk).map(|c| c.to_string()).unwrap_or_default(),
        _ => format!("0x{vk:02X}"),
    }
}

/// The keyboard keys' names, for the card's hints: next, previous, louder, quieter.
pub fn key_names() -> [String; 4] {
    [&KEY_NEXT, &KEY_PREV, &KEY_UP, &KEY_DOWN].map(|k| key_name(k.load(Ordering::Relaxed)))
}

/// Set the keyboard keys (before start()).
pub fn set_keys(next: u32, prev: u32) {
    KEY_NEXT.store(next, Ordering::Relaxed);
    KEY_PREV.store(prev, Ordering::Relaxed);
}

/// XINPUT_STATE
#[repr(C)]
#[derive(Default)]
struct State { packet: u32, buttons: u16, lt: u8, rt: u8, lx: i16, ly: i16, rx: i16, ry: i16 }
type GetState = unsafe extern "system" fn(u32, *mut State) -> u32;

fn presses() -> std::sync::MutexGuard<'static, Vec<(Instant, Skip)>> { PRESSES.lock().unwrap_or_else(|p| p.into_inner()) }

/// The presses waiting for link.rs, oldest first, with when each was made; each is handed out once.
pub fn take() -> Vec<(Instant, Skip)> {
    presses().drain(..).filter(|(t, _)| fresh(*t)).collect()
}

/// A press made at `t` may still be acted on (link.rs checks again right before it skips).
pub fn fresh(t: Instant) -> bool { t.elapsed() < FRESH }

/// A press is waiting (link.rs then ticks at once).
pub fn pending() -> bool { VOL.load(Ordering::Relaxed) != 0 || presses().iter().any(|(t, _)| fresh(*t)) }

pub fn start() {
    let mut t = match THREAD.lock() { Ok(t) => t, Err(_) => return };
    // an unload has begun (vi_link_stop): nothing new starts (checked under the lock stop() takes)
    if t.is_some() || crate::QUIT.load(Ordering::SeqCst) { return; }
    STOP.store(false, Ordering::SeqCst);
    match std::thread::Builder::new().name("vi_radio pad".into()).spawn(run) {
        Ok(h) => { *t = Some(h); }
        Err(e) => log(&format!("pad: thread spawn failed: {e}")),
    }
}

/// Stop the thread and wait for it (up to 5 s). true = gone.
pub fn stop() -> bool {
    STOP.store(true, Ordering::SeqCst);
    let h = match THREAD.lock() { Ok(mut t) => t.take(), Err(_) => return false };
    let Some(h) = h else { return true };
    use std::os::windows::io::AsRawHandle;
    if unsafe { WaitForSingleObject(h.as_raw_handle() as _, 5000) } != WAIT_OBJECT_0 {
        log("pad: thread did not stop within 5 s");
        if let Ok(mut t) = THREAD.lock() { *t = Some(h); }
        return false;
    }
    let _ = h.join();
    true
}

/// XInput, loaded here (no import of ours, so no load failure where it is missing); run() frees it when it ends.
fn xinput() -> Option<(HMODULE, GetState)> {
    for name in ["xinput1_4.dll", "xinput9_1_0.dll"] {
        let w: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        unsafe {
            let m = LoadLibraryW(w.as_ptr());
            if m.is_null() { continue; }
            if let Some(f) = GetProcAddress(m, b"XInputGetState\0".as_ptr()) {
                return Some((m, std::mem::transmute::<unsafe extern "system" fn() -> isize, GetState>(f)));
            }
            FreeLibrary(m);
        }
    }
    None
}

/// The foreground window belongs to this process (the game), so a press meant for another window is not taken.
fn game_in_front() -> bool {
    unsafe {
        let w = GetForegroundWindow();
        if w.is_null() { return false; }
        let mut pid = 0u32;
        GetWindowThreadProcessId(w, &mut pid);
        pid == std::process::id()
    }
}

/// The skips a controller's new reading asks for: X / B pressed since the last one (`last`), with d-pad left held.
fn skips(last: u16, now: u16) -> impl Iterator<Item = Skip> {
    let down = now & !last;
    let held = now & DPAD_LEFT != 0;
    [(B, Skip::Next), (X, Skip::Previous)].into_iter().filter(move |&(bit, _)| held && down & bit != 0).map(|(_, s)| s)
}

/// Queues the skips a new reading asks for (only while the game window is in front).
fn note(last: u16, now: u16, front: bool) {
    if !front { return; }
    let new: Vec<Skip> = skips(last, now).collect();
    if new.is_empty() { return; }
    let mut p = presses();
    p.retain(|(t, _)| t.elapsed() < FRESH); // none taken (the link thread gone): no pile-up
    p.extend(new.into_iter().map(|s| (Instant::now(), s)));
}

fn run() {
    let xi = xinput();
    match xi { Some(_) => log("pad: hold d-pad left (radio wheel) and press B = next song, X = previous"),
               None => log("pad: XInput not found (a DualSense or DualShock 4 is still read over HID)") }
    log("pad: a DualSense or DualShock 4: hold d-pad left and press Circle = next song, Square = previous");
    let mut last = [0u16; 4];
    let mut connected = [false; 4];
    // a DualSense or DualShock 4 is not an XInput device and vodka reads it over HID (hidpad.rs); read here only
    // while no XInput pad is connected, or a pad seen both ways would skip twice for one press
    let mut hid: Option<crate::hidpad::Hid> = None;
    let mut hid_last: Option<u16> = None; // None: the first reading is the baseline
    let mut hid_err = String::new();
    let mut next_scan = Instant::now();
    let (kn, kp) = (KEY_NEXT.load(Ordering::Relaxed), KEY_PREV.load(Ordering::Relaxed));
    let (ku, kd) = (KEY_UP.load(Ordering::Relaxed), KEY_DOWN.load(Ordering::Relaxed));
    if kn != 0 || kp != 0 { log(&format!("pad: keyboard: key 0x{kn:02x} = next song, 0x{kp:02x} = previous (key_next / key_prev)")); }
    if ku != 0 || kd != 0 { log(&format!("pad: keyboard: key 0x{ku:02x} = station louder, 0x{kd:02x} = quieter (key_louder / key_quieter)")); }
    let mut keys_down = [false; 4];
    while !STOP.load(Ordering::SeqCst) {
        let scan = Instant::now() >= next_scan;
        if scan { next_scan = Instant::now() + SCAN; }
        let front = game_in_front();
        // the keyboard: a key going down while the game is in front
        let keys = [(kn, Some(Skip::Next), 0), (kp, Some(Skip::Previous), 0), (ku, None, 1), (kd, None, -1)];
        for (i, (vk, skip, vol)) in keys.into_iter().enumerate() {
            if vk == 0 { continue; }
            let down = unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(vk as i32) } as u16 & 0x8000 != 0;
            if down && !keys_down[i] && front {
                match skip {
                    Some(skip) => {
                        let mut p = presses();
                        p.retain(|(t, _)| t.elapsed() < FRESH);
                        p.push((Instant::now(), skip));
                    }
                    None => { VOL.fetch_add(vol, Ordering::SeqCst); }
                }
            }
            keys_down[i] = down;
        }
        if let Some((_, get)) = xi {
            for i in 0..4 {
                if !connected[i] && !scan { continue; }
                let mut s = State::default();
                let ok = unsafe { get(i as u32, &mut s) } == 0;
                let now = if ok { s.buttons } else { 0 };
                if ok != connected[i] {
                    log(&format!("pad: controller {} {}", i + 1, if ok { "connected" } else { "gone" }));
                    connected[i] = ok;
                    // the first reading is the baseline: buttons already down then (held through a reconnect, or at
                    // start) are not new presses
                    last[i] = now;
                    continue;
                }
                note(last[i], now, front);
                last[i] = now;
            }
        }
        if connected.iter().any(|&c| c) {
            if let Some(h) = hid.take() { log(&format!("pad: an XInput controller is connected; the {} is no longer read over HID", h.name())); }
        } else {
            if hid.is_none() && scan {
                match crate::hidpad::Hid::open() {
                    Ok(Some(h)) => { hid = Some(h); hid_last = None; hid_err.clear(); }
                    Ok(None) => hid_err.clear(),
                    Err(e) => if e != hid_err { log(&format!("pad: controller found but not readable: {e}")); hid_err = e; },
                }
            }
            if let Some(h) = hid.as_mut() {
                match h.poll() {
                    Ok(Some(now)) => {
                        if let Some(prev) = hid_last { note(prev, now, front); }
                        hid_last = Some(now);
                    }
                    Ok(None) => {}
                    Err(()) => { log(&format!("pad: the {} is gone", h.name())); hid = None; }
                }
            }
        }
        std::thread::sleep(POLL);
    }
    drop(hid); // cancels its pending read and closes the device before the DLL can be unloaded
    if let Some((module, _)) = xi { unsafe { FreeLibrary(module); } }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_names_for_the_screen() {
        assert_eq!(key_name(0x23), "End");
        assert_eq!(key_name(0xbb), "=");
        assert_eq!(key_name(0x78), "F9");
        assert_eq!(key_name(0x4e), "N");
        assert_eq!(key_name(0), "");
    }

    #[test]
    fn key_codes() {
        assert_eq!(key_code("END"), Some(0x23));
        assert_eq!(key_code("\"home\""), Some(0x24));
        assert_eq!(key_code("pagedown"), Some(0x22));
        assert_eq!(key_code("F9"), Some(0x78));
        assert_eq!(key_code("n"), Some(0x4e));
        assert_eq!(key_code("0x2e"), Some(0x2e));
        assert_eq!(key_code("off"), Some(0));
        assert_eq!(key_code("banana"), None);
    }

    #[test]
    fn x_and_b_skip_only_with_dpad_left_held() {
        let v = |last, now| skips(last, now).collect::<Vec<_>>();
        assert_eq!(v(0, X), vec![]);                                   // X alone: the game's
        assert_eq!(v(DPAD_LEFT, DPAD_LEFT | X), vec![Skip::Previous]);
        assert_eq!(v(DPAD_LEFT, DPAD_LEFT | B), vec![Skip::Next]);
        assert_eq!(v(0, DPAD_LEFT | X), vec![Skip::Previous]);             // both in the same poll
        assert_eq!(v(DPAD_LEFT | X, DPAD_LEFT | X), vec![]);           // held: once, not every poll
        assert_eq!(v(X, DPAD_LEFT | X), vec![]);                       // X first, then the wheel: not a new press
        assert_eq!(v(DPAD_LEFT, DPAD_LEFT | X | B), vec![Skip::Next, Skip::Previous]);
    }
}
