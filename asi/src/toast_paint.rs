//! Pixels of the Spotify-style now-playing card (toast.rs). No Windows calls here, so it is tested on any host.
//! The buffer is a top-down 32-bit DIB: one u32 per pixel, 0xAARRGGBB (bytes B, G, R, A). `paint` fills it opaque
//! (text is drawn over it by GDI after), `finish` then gives every pixel its alpha (the card's rounded shape and its
//! soft shadow) premultiplied, as UpdateLayeredWindow wants.

/// The card in layout units (1 unit = 1 px at 1080p); `Layout::new` scales them.
pub const CARD_W: f32 = 380.0;
pub const CARD_H: f32 = 92.0;
const SHADOW: f32 = 16.0;
const PAD: f32 = 14.0;
const COVER: f32 = 64.0;
const R_CARD: f32 = 10.0;
const R_COVER: f32 = 6.0;
const TEXT_X: f32 = PAD + COVER + 14.0;
const TIME_W: f32 = 74.0;
/// The key-hint strip under the card (first card of a game session).
const STRIP_GAP: f32 = 6.0;
const STRIP_H: f32 = 30.0;
const R_STRIP: f32 = 8.0;
pub const STRIP_BG: (u8, u8, u8) = (0x12, 0x12, 0x12);
pub const CHIP_BG: (u8, u8, u8) = (0x33, 0x33, 0x33);

/// Spotify's dark UI colours.
pub const BASE: (u8, u8, u8) = (0x18, 0x18, 0x18);
pub const GREEN: (u8, u8, u8) = (0x1e, 0xd7, 0x60);
pub const WHITE: (u8, u8, u8) = (0xff, 0xff, 0xff);
pub const GREY: (u8, u8, u8) = (0xb3, 0xb3, 0xb3);
const TRACK: (u8, u8, u8) = (0x4d, 0x4d, 0x4d);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect { pub x0: i32, pub y0: i32, pub x1: i32, pub y1: i32 }

#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    pub s: f32,
    pub w: i32, pub h: i32,           // the window (card + shadow room on every side)
    pub m: f32,                        // shadow room
    pub cover: Rect,
    pub bars: Rect,
    pub header: Rect,
    pub title: Rect,
    pub artist: Rect,
    pub track: Rect,
    pub time: Rect,
    pub strip: Rect,                   // the key-hint strip under the card
    // font heights in px
    pub f_header: i32, pub f_title: i32, pub f_artist: i32, pub f_time: i32, pub f_hint: i32,
}

impl Layout {
    pub fn new(s: f32) -> Layout {
        let s = s.clamp(0.5, 4.0);
        let m = (SHADOW * s).round();
        let r = |x0: f32, y0: f32, x1: f32, y1: f32| Rect {
            x0: (m + x0 * s).round() as i32, y0: (m + y0 * s).round() as i32,
            x1: (m + x1 * s).round() as i32, y1: (m + y1 * s).round() as i32,
        };
        let right = CARD_W - 16.0;
        Layout {
            s,
            w: (CARD_W * s + 2.0 * m).round() as i32, h: ((CARD_H + STRIP_GAP + STRIP_H) * s + 2.0 * m).round() as i32, m,
            cover: r(PAD, PAD, PAD + COVER, PAD + COVER),
            bars: r(TEXT_X, 16.0, TEXT_X + 11.0, 26.0),
            header: r(TEXT_X + 18.0, 13.0, right, 29.0),
            title: r(TEXT_X, 30.0, right, 51.0),
            artist: r(TEXT_X, 51.0, right, 68.0),
            track: r(TEXT_X, 76.0, right - TIME_W - 8.0, 80.0),
            time: r(right - TIME_W, 70.0, right, 86.0),
            strip: r(0.0, CARD_H + STRIP_GAP, CARD_W, CARD_H + STRIP_GAP + STRIP_H),
            f_header: (11.0 * s).round() as i32, f_title: (17.0 * s).round() as i32,
            f_artist: (14.0 * s).round() as i32, f_time: (11.5 * s).round() as i32, f_hint: (12.0 * s).round() as i32,
        }
    }
    pub fn cover_side(&self) -> usize { (self.cover.x1 - self.cover.x0).max(1) as usize }
    fn card(&self) -> (f32, f32, f32, f32) { (self.m, self.m, self.w as f32 - self.m, self.m + (CARD_H * self.s).round()) }
    fn strip_f(&self) -> (f32, f32, f32, f32) { (self.strip.x0 as f32, self.strip.y0 as f32, self.strip.x1 as f32, self.strip.y1 as f32) }
    /// One key chip's box in the strip, from x0 (px), `w` px wide.
    pub fn chip(&self, x0: i32, w: i32) -> Rect {
        let pad = (6.0 * self.s).round() as i32;
        Rect { x0, y0: self.strip.y0 + pad, x1: x0 + w, y1: self.strip.y1 - pad }
    }
}

/// What the card shows apart from text.
pub struct Look<'a> {
    pub cover: Option<&'a [[u8; 3]]>, // cover_side() x cover_side() RGB, from scale_cover
    pub tint: (u8, u8, u8),           // the cover's colour (dark enough for white text), BASE without a cover
    pub progress: Option<f32>,        // 0..1; None: the song's length is not known
    pub bars: [f32; 3],               // the equalizer's bar heights, 0..1
    pub hints: f32,                   // the key-hint strip's opacity, 0 (none) ..1
    pub chips: &'a [Rect],            // its key chips (toast.rs lays them out by the keys' text)
}

/// Distance from (px, py) to a rounded box (negative inside).
fn sd_round(px: f32, py: f32, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> f32 {
    let (cx, cy, hx, hy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0, (x1 - x0) / 2.0, (y1 - y0) / 2.0);
    let r = r.min(hx).min(hy).max(0.0);
    let qx = (px - cx).abs() - (hx - r);
    let qy = (py - cy).abs() - (hy - r);
    let out = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    out + qx.max(qy).min(0.0) - r
}

fn cov(d: f32) -> f32 { (0.5 - d).clamp(0.0, 1.0) }

fn px(c: (u8, u8, u8)) -> u32 { 0xff00_0000 | (c.0 as u32) << 16 | (c.1 as u32) << 8 | c.2 as u32 }

fn blend(dst: u32, c: (u8, u8, u8), a: f32) -> u32 {
    if a <= 0.0 { return dst; }
    if a >= 1.0 { return px(c); }
    let mix = |d: u32, s: u8| ((d as f32) * (1.0 - a) + (s as f32) * a + 0.5) as u32;
    0xff00_0000 | mix(dst >> 16 & 0xff, c.0) << 16 | mix(dst >> 8 & 0xff, c.1) << 8 | mix(dst & 0xff, c.2)
}

/// A rounded box blended over the buffer.
fn fill(buf: &mut [u32], w: i32, x0: f32, y0: f32, x1: f32, y1: f32, r: f32, c: (u8, u8, u8), alpha: f32) {
    let h = buf.len() as i32 / w;
    let (ix0, iy0) = ((x0.floor() as i32).max(0), (y0.floor() as i32).max(0));
    let (ix1, iy1) = ((x1.ceil() as i32).min(w), (y1.ceil() as i32).min(h));
    for y in iy0..iy1 {
        for x in ix0..ix1 {
            let a = cov(sd_round(x as f32 + 0.5, y as f32 + 0.5, x0, y0, x1, y1, r)) * alpha;
            let i = (y * w + x) as usize;
            buf[i] = blend(buf[i], c, a);
        }
    }
}

/// The cover's colour for the card's background, darkened until white text on it stays readable.
pub fn tint(cover: &[u8]) -> (u8, u8, u8) {
    let (mut r, mut g, mut b, mut n) = (0u64, 0u64, 0u64, 0u64);
    for p in cover.chunks_exact(4).step_by(7) { r += p[0] as u64; g += p[1] as u64; b += p[2] as u64; n += 1; }
    if n == 0 { return BASE; }
    let (r, g, b) = (r as f32 / n as f32, g as f32 / n as f32, b as f32 / n as f32);
    // never darker than a bit under the base, then no brighter than white text allows
    let f = |v: f32, base: u8| v.max(base as f32 * 0.6);
    let (r, g, b) = (f(r, BASE.0), f(g, BASE.1), f(b, BASE.2));
    let lum = 0.299 * r + 0.587 * g + 0.114 * b;
    let k = if lum > 72.0 { 72.0 / lum } else { 1.0 };
    ((r * k).min(255.0) as u8, (g * k).min(255.0) as u8, (b * k).min(255.0) as u8)
}

/// A 256x256 (or any square) RGBA cover scaled down to `n` x `n` RGB by area averaging.
pub fn scale_cover(rgba: &[u8], side: usize, n: usize) -> Vec<[u8; 3]> {
    let mut out = vec![[0u8; 3]; n * n];
    if side == 0 || rgba.len() < side * side * 4 || n == 0 { return out; }
    for dy in 0..n {
        let (sy0, sy1) = (dy * side / n, ((dy + 1) * side).div_ceil(n).min(side).max(dy * side / n + 1));
        for dx in 0..n {
            let (sx0, sx1) = (dx * side / n, ((dx + 1) * side).div_ceil(n).min(side).max(dx * side / n + 1));
            let (mut acc, mut cnt) = ([0u32; 3], 0u32);
            for sy in sy0..sy1 {
                for sx in sx0..sx1 {
                    let p = &rgba[(sy * side + sx) * 4..];
                    acc[0] += p[0] as u32; acc[1] += p[1] as u32; acc[2] += p[2] as u32; cnt += 1;
                }
            }
            out[dy * n + dx] = [(acc[0] / cnt) as u8, (acc[1] / cnt) as u8, (acc[2] / cnt) as u8];
        }
    }
    out
}

/// Everything but the text, opaque inside the card (and black outside it; `finish` makes that transparent).
pub fn paint(buf: &mut [u32], l: &Layout, look: &Look) {
    let w = l.w;
    let (x0, y0, x1, y1) = l.card();
    let r = R_CARD * l.s;
    for y in 0..l.h {
        for x in 0..w {
            let i = (y * w + x) as usize;
            if sd_round(x as f32 + 0.5, y as f32 + 0.5, x0, y0, x1, y1, r) > 0.5 {
                buf[i] = 0xff00_0000;
                if look.hints > 0.0 {
                    let (sx0, sy0, sx1, sy1) = l.strip_f();
                    let d = sd_round(x as f32 + 0.5, y as f32 + 0.5, sx0, sy0, sx1, sy1, R_STRIP * l.s);
                    if d <= 0.5 { buf[i] = px(STRIP_BG); }
                }
                continue;
            }
            // Spotify's colour wash: the cover's colour on the left, fading into the dark base
            let t = ((x as f32 - x0) / (x1 - x0)).clamp(0.0, 1.0);
            let t = t * t * (3.0 - 2.0 * t);
            let v = (y as f32 - y0) / (y1 - y0) * 0.15;
            let m = |a: u8, b: u8| ((a as f32 * (1.0 - t) + b as f32 * t) * (1.0 - v)) as u8;
            buf[i] = px((m(look.tint.0, BASE.0), m(look.tint.1, BASE.1), m(look.tint.2, BASE.2)));
        }
    }
    // a hairline edge, as on Spotify's popups
    for y in 0..l.h {
        for x in 0..w {
            let d = sd_round(x as f32 + 0.5, y as f32 + 0.5, x0, y0, x1, y1, r);
            let a = (cov(d) - cov(d + 1.0 * l.s.max(1.0))) * 0.10;
            if a > 0.0 { let i = (y * w + x) as usize; buf[i] = blend(buf[i], WHITE, a); }
        }
    }
    // the cover (or a placeholder), with rounded corners
    let c = l.cover;
    let n = l.cover_side();
    let rc = R_COVER * l.s;
    let (cx0, cy0, cx1, cy1) = (c.x0 as f32, c.y0 as f32, c.x1 as f32, c.y1 as f32);
    match look.cover {
        Some(px_) if px_.len() >= n * n => {
            for y in c.y0..c.y1 {
                for x in c.x0..c.x1 {
                    let a = cov(sd_round(x as f32 + 0.5, y as f32 + 0.5, cx0, cy0, cx1, cy1, rc));
                    if a <= 0.0 { continue; }
                    let p = px_[(y - c.y0) as usize * n + (x - c.x0) as usize];
                    let i = (y * w + x) as usize;
                    buf[i] = blend(buf[i], (p[0], p[1], p[2]), a);
                }
            }
        }
        _ => {
            fill(buf, w, cx0, cy0, cx1, cy1, rc, (0x28, 0x28, 0x28), 1.0);
            // a note-ish mark: three grey bars
            let u = (cx1 - cx0) / 64.0;
            for (k, hgt) in [18.0f32, 28.0, 12.0].iter().enumerate() {
                let bx = cx0 + 22.0 * u + k as f32 * 8.0 * u;
                fill(buf, w, bx, cy0 + 46.0 * u - hgt * u, bx + 4.0 * u, cy0 + 46.0 * u, 2.0 * u, (0x7f, 0x7f, 0x7f), 1.0);
            }
        }
    }
    // the playing equalizer, in Spotify green
    let b = l.bars;
    let bw = (b.x1 - b.x0) as f32 / 3.4;
    let gap = bw * 0.2;
    for (k, v) in look.bars.iter().enumerate() {
        let bx = b.x0 as f32 + k as f32 * (bw + gap);
        let top = b.y1 as f32 - (0.25 + 0.75 * v.clamp(0.0, 1.0)) * (b.y1 - b.y0) as f32;
        fill(buf, w, bx, top, bx + bw, b.y1 as f32, bw * 0.3, GREEN, 1.0);
    }
    // the key-hint strip's chips
    if look.hints > 0.0 {
        for c in look.chips {
            fill(buf, w, c.x0 as f32, c.y0 as f32, c.x1 as f32, c.y1 as f32, 4.0 * l.s, CHIP_BG, 1.0);
        }
    }
    // the progress bar
    let t = l.track;
    let (tx0, ty0, tx1, ty1) = (t.x0 as f32, t.y0 as f32, t.x1 as f32, t.y1 as f32);
    fill(buf, w, tx0, ty0, tx1, ty1, (ty1 - ty0) / 2.0, TRACK, 1.0);
    if let Some(p) = look.progress {
        let fx = tx0 + (tx1 - tx0) * p.clamp(0.0, 1.0);
        if fx > tx0 + 0.5 { fill(buf, w, tx0, ty0, fx, ty1, (ty1 - ty0) / 2.0, WHITE, 1.0); }
    }
}

/// Alpha for every pixel: the card's shape over its soft shadow, premultiplied. Call after the text is drawn.
pub fn finish(buf: &mut [u32], l: &Layout, hints: f32) {
    let w = l.w;
    let (x0, y0, x1, y1) = l.card();
    let (sx0, sy0, sx1, sy1) = l.strip_f();
    let rs = R_STRIP * l.s;
    let r = R_CARD * l.s;
    let off = 3.0 * l.s; // the shadow falls a little down
    for y in 0..l.h {
        for x in 0..w {
            let i = (y * w + x) as usize;
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let card0 = cov(sd_round(fx, fy, x0, y0, x1, y1, r));
            let d = sd_round(fx, fy - off, x0, y0, x1, y1, r).max(0.0);
            let mut sh = (1.0 - (d / l.m).min(1.0)).powi(2) * 0.45;
            let mut card = card0;
            if hints > 0.0 {
                let st = cov(sd_round(fx, fy, sx0, sy0, sx1, sy1, rs)) * hints;
                card = card0 + st * (1.0 - card0);
                let ds = sd_round(fx, fy - off, sx0, sy0, sx1, sy1, rs).max(0.0);
                sh = sh.max((1.0 - (ds / l.m).min(1.0)).powi(2) * 0.45 * hints);
            }
            let a = card + sh * (1.0 - card);
            if a <= 0.0 { buf[i] = 0; continue; }
            let p = buf[i];
            let k = card; // the shadow is black: only the card brings colour
            let ch = |v: u32| ((v as f32) * k + 0.5) as u32;
            buf[i] = ((a * 255.0 + 0.5) as u32) << 24 | ch(p >> 16 & 0xff) << 16 | ch(p >> 8 & 0xff) << 8 | ch(p & 0xff);
        }
    }
}

/// m:ss (h:mm:ss for an hour or more).
pub fn clock(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// Ease-out cubic.
pub fn ease_out(t: f32) -> f32 { let t = 1.0 - t.clamp(0.0, 1.0); 1.0 - t * t * t }

/// The equalizer's bar heights at `t` seconds (still when paused).
pub fn bars(t: f32, playing: bool) -> [f32; 3] {
    if !playing { return [0.15, 0.15, 0.15]; }
    let f = |speed: f32, ph: f32| 0.5 + 0.5 * ((t * speed + ph).sin() * 0.7 + (t * speed * 1.7 + ph * 2.3).sin() * 0.3);
    [f(7.1, 0.0), f(9.3, 1.9), f(6.2, 4.1)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_fits_the_window() {
        for s in [0.5f32, 0.75, 1.0, 1.333, 2.0, 4.0] {
            let l = Layout::new(s);
            for r in [l.cover, l.bars, l.header, l.title, l.artist, l.track, l.time, l.strip] {
                assert!(r.x0 >= 0 && r.y0 >= 0 && r.x1 <= l.w && r.y1 <= l.h && r.x0 < r.x1 && r.y0 < r.y1, "{s} {r:?}");
            }
            assert_eq!(l.cover.x1 - l.cover.x0, l.cover.y1 - l.cover.y0);
        }
    }

    #[test]
    fn corners_and_shadow_are_transparent_and_middle_opaque() {
        let l = Layout::new(1.0);
        let mut buf = vec![0u32; (l.w * l.h) as usize];
        paint(&mut buf, &l, &Look { cover: None, tint: BASE, progress: Some(0.4), bars: [0.5; 3], hints: 0.0, chips: &[] });
        finish(&mut buf, &l, 0.0);
        assert_eq!(buf[0] >> 24, 0);
        let mid = ((l.cover.y0 + l.cover.y1) / 2 * l.w + l.w / 2) as usize;
        assert_eq!(buf[mid] >> 24, 255);
        // no hints: the strip's place is clear
        let strip_mid = ((l.strip.y0 + l.strip.y1) / 2 * l.w + l.w / 2) as usize;
        assert!(buf[strip_mid] >> 24 < 40);
        // with hints: it is there
        let chips = [l.chip(l.strip.x0 + 10, 30)];
        paint(&mut buf, &l, &Look { cover: None, tint: BASE, progress: None, bars: [0.5; 3], hints: 1.0, chips: &chips });
        finish(&mut buf, &l, 1.0);
        assert_eq!(buf[strip_mid] >> 24, 255);
        // premultiplied: no channel above alpha
        for p in &buf { let a = p >> 24; assert!((p >> 16 & 0xff) <= a && (p >> 8 & 0xff) <= a && (p & 0xff) <= a); }
    }

    #[test]
    fn cover_scaling_and_tint() {
        let red: Vec<u8> = (0..256 * 256).flat_map(|_| [250u8, 10, 10, 255]).collect();
        let s = scale_cover(&red, 256, 64);
        assert!(s.iter().all(|p| *p == [250, 10, 10]));
        let t = tint(&red);
        assert!(0.299 * t.0 as f32 + 0.587 * t.1 as f32 + 0.114 * t.2 as f32 <= 73.0);
        assert_eq!(scale_cover(&red, 256, 300).len(), 300 * 300);
    }

    #[test]
    fn clock_text() {
        assert_eq!(clock(0), "0:00");
        assert_eq!(clock(83_000), "1:23");
        assert_eq!(clock(3_723_000), "1:02:03");
    }
}
