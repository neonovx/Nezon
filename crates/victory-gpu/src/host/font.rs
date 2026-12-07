//! What the stats panel (`panel.rs`) is drawn with: a canvas of Windows' own
//! text drawing (GDI, anti-aliased Consolas), each text with a drop shadow,
//! and its pixels in the bytes of the swap chain's format; the measures the
//! box is scaled by and its colours. After Darner's `font.rs`, written for
//! this tree: no HDR output, no see-through box, and its fonts made once per
//! canvas instead of at each text. A canvas lives on the panel's painting
//! thread only.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::Graphics::Dxgi::Common::*;

/// A colour (sRGB, 0 to 255 each).
pub(super) type Rgb = (u8, u8, u8);

/// The face every text is drawn in: its columns line up.
const MONO: &str = "Consolas";

/// The box's colours.
pub(super) mod theme {
    use super::Rgb;
    /// The background, the border, the line between parts, behind a graph.
    pub const BG: Rgb = (17, 13, 28);
    pub const BORDER: Rgb = (58, 43, 82);
    pub const DIVIDER: Rgb = (42, 32, 61);
    pub const GRAPH_BG: Rgb = (24, 18, 40);
    /// The two accents: the bar on top runs from one to the other.
    pub const PINK: Rgb = (255, 79, 163);
    pub const CYAN: Rgb = (92, 235, 255);
    /// Good; take care; bad.
    pub const MINT: Rgb = (92, 255, 184);
    pub const AMBER: Rgb = (255, 184, 92);
    pub const CORAL: Rgb = (255, 110, 140);
    /// A value, a label, and what matters less.
    pub const TEXT: Rgb = (232, 226, 244);
    pub const LABEL: Rgb = (198, 190, 218);
    pub const MUTED: Rgb = (146, 136, 172);
    /// The shadow under every text.
    pub const SHADOW: Rgb = (5, 3, 10);
}

/// The box's scale in percent for a picture `height` lines high: 117 at
/// 1080 lines, never under 95 nor over 275. `over` (`VICTORY_PANEL_PCT`, 50
/// or more) replaces it.
pub(super) fn scale_for(height: u32, over: Option<u32>) -> u32 {
    over.filter(|&pct| pct >= 50).map_or_else(|| (height * 117 / 1080).clamp(95, 275), |pct| pct.min(400))
}

/// [`scale_for`] with `VICTORY_PANEL_PCT` as it was at the start.
pub(super) fn ui_scale(height: u32) -> u32 {
    static OVER: OnceLock<Option<u32>> = OnceLock::new();
    scale_for(height, *OVER.get_or_init(|| std::env::var("VICTORY_PANEL_PCT").ok().and_then(|v| v.trim().parse().ok())))
}

/// `base` pixels (at 100%) at `pct` percent.
pub(super) const fn s(base: u32, pct: u32) -> u32 {
    (base * pct + 50) / 100
}

/// How thick a border or a dividing line is at `pct` percent.
pub(super) const fn border(pct: u32) -> u32 {
    if pct < 200 { 1 } else { pct / 100 }
}

/// How far a text's shadow lies from it at `pct` percent.
pub(super) const fn shadow(pct: u32) -> i32 {
    if pct < 220 { 1 } else { (pct / 110) as i32 }
}

#[repr(C)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_pels_per_meter: i32,
    y_pels_per_meter: i32,
    clr_used: u32,
    clr_important: u32,
}

#[repr(C)]
struct BitmapInfo {
    header: BitmapInfoHeader,
    colors: [u32; 1],
}

#[repr(C)]
struct GdiSize {
    cx: i32,
    cy: i32,
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
    fn DeleteDC(hdc: *mut c_void) -> i32;
    fn CreateDIBSection(
        hdc: *mut c_void,
        info: *const BitmapInfo,
        usage: u32,
        bits: *mut *mut c_void,
        section: *mut c_void,
        offset: u32,
    ) -> *mut c_void;
    fn SelectObject(hdc: *mut c_void, object: *mut c_void) -> *mut c_void;
    fn DeleteObject(object: *mut c_void) -> i32;
    #[allow(clippy::too_many_arguments)]
    fn CreateFontW(
        height: i32,
        width: i32,
        escapement: i32,
        orientation: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        strikeout: u32,
        charset: u32,
        out_precision: u32,
        clip_precision: u32,
        quality: u32,
        pitch_and_family: u32,
        face: *const u16,
    ) -> *mut c_void;
    fn SetBkMode(hdc: *mut c_void, mode: i32) -> i32;
    fn SetTextColor(hdc: *mut c_void, color: u32) -> u32;
    fn TextOutW(hdc: *mut c_void, x: i32, y: i32, text: *const u16, count: i32) -> i32;
    fn GetTextExtentPoint32W(hdc: *mut c_void, text: *const u16, count: i32, size: *mut GdiSize) -> i32;
    fn GdiFlush() -> i32;
}

const TRANSPARENT: i32 = 1;
const ANTIALIASED_QUALITY: u32 = 4;
const FW_NORMAL: i32 = 400;
const FW_BOLD: i32 = 700;
/// The smallest text drawn, in pixels.
const SMALLEST: u32 = 8;

fn colorref((r, g, b): Rgb) -> u32 {
    u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16)
}

/// A text's height in pixels and whether it is bold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Face {
    pub(super) px: u32,
    pub(super) bold: bool,
}

/// A picture in memory that GDI draws into: 32 bits a pixel (blue, green,
/// red, unused), the top row first.
pub(super) struct Canvas {
    hdc: *mut c_void,
    bitmap: *mut c_void,
    old_bitmap: *mut c_void,
    bits: *mut u8,
    fonts: HashMap<Face, *mut c_void>,
    pub(super) width: u32,
    pub(super) height: u32,
}

impl Canvas {
    pub(super) fn new(width: u32, height: u32) -> Option<Canvas> {
        if width == 0 || height == 0 {
            return None;
        }
        // SAFETY: a device context and a bitmap of our own, freed in `drop`;
        // the bitmap's memory is `width * height * 4` bytes while it lives.
        unsafe {
            let hdc = CreateCompatibleDC(std::ptr::null_mut());
            if hdc.is_null() {
                return None;
            }
            let info = BitmapInfo {
                header: BitmapInfoHeader {
                    size: size_of::<BitmapInfoHeader>() as u32,
                    width: width as i32,
                    // Negative: the top row first.
                    height: -(height as i32),
                    planes: 1,
                    bit_count: 32,
                    compression: 0,
                    size_image: 0,
                    x_pels_per_meter: 0,
                    y_pels_per_meter: 0,
                    clr_used: 0,
                    clr_important: 0,
                },
                colors: [0],
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(hdc, &info, 0, &mut bits, std::ptr::null_mut(), 0);
            if bitmap.is_null() || bits.is_null() {
                DeleteDC(hdc);
                return None;
            }
            let old_bitmap = SelectObject(hdc, bitmap);
            SetBkMode(hdc, TRANSPARENT);
            Some(Canvas { hdc, bitmap, old_bitmap, bits: bits.cast::<u8>(), fonts: HashMap::new(), width, height })
        }
    }

    fn pixels(&self) -> &[u8] {
        // SAFETY: the bitmap's memory (`new`), once GDI has drawn what it was asked to.
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts(self.bits, self.width as usize * self.height as usize * 4)
        }
    }

    fn pixels_mut(&mut self) -> &mut [u8] {
        // SAFETY: as `pixels`, and ours alone.
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, self.width as usize * self.height as usize * 4)
        }
    }

    pub(super) fn clear(&mut self, (r, g, b): Rgb) {
        let px = [b, g, r, 0xFF];
        for chunk in self.pixels_mut().chunks_exact_mut(4) {
            chunk.copy_from_slice(&px);
        }
    }

    /// Fills the pixels from `(x0, y0)` to before `(x1, y1)`, as far as they
    /// lie in the picture.
    pub(super) fn fill_rect(&mut self, x0: u32, y0: u32, x1: u32, y1: u32, (r, g, b): Rgb) {
        let (x0, x1) = (x0.min(self.width), x1.min(self.width));
        let (y0, y1) = (y0.min(self.height), y1.min(self.height));
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let w = self.width as usize;
        let px = [b, g, r, 0xFF];
        let buf = self.pixels_mut();
        for y in y0..y1 {
            let row = y as usize * w * 4;
            for chunk in buf[row + x0 as usize * 4..row + x1 as usize * 4].chunks_exact_mut(4) {
                chunk.copy_from_slice(&px);
            }
        }
    }

    /// A border `thickness` wide round the picture.
    pub(super) fn stroke_border(&mut self, thickness: u32, col: Rgb) {
        let t = thickness.max(1);
        let (w, h) = (self.width, self.height);
        self.fill_rect(0, 0, w, t, col);
        self.fill_rect(0, h.saturating_sub(t), w, h, col);
        self.fill_rect(0, 0, t, h, col);
        self.fill_rect(w.saturating_sub(t), 0, w, h, col);
    }

    /// A bar `bar_h` high along the top, `left`'s colour running into `right`'s.
    pub(super) fn top_gradient_bar(&mut self, bar_h: u32, left: Rgb, right: Rgb) {
        let w = self.width;
        let span = w.saturating_sub(1).max(1) as f32;
        let mix = |a: u8, b: u8, t: f32| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
        for x in 0..w {
            let t = x as f32 / span;
            self.fill_rect(x, 0, x + 1, bar_h, (mix(left.0, right.0, t), mix(left.1, right.1, t), mix(left.2, right.2, t)));
        }
    }

    /// Picks `face` into the device context, making its font the first time.
    fn pick(&mut self, face: Face) {
        let hdc = self.hdc;
        let font = *self.fonts.entry(face).or_insert_with(|| {
            let name: Vec<u16> = MONO.encode_utf16().chain(Some(0)).collect();
            // SAFETY: a terminated name that outlives the call; the font is
            // deleted in `drop`.
            unsafe {
                CreateFontW(
                    -(face.px.max(SMALLEST) as i32),
                    0,
                    0,
                    0,
                    if face.bold { FW_BOLD } else { FW_NORMAL },
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    ANTIALIASED_QUALITY,
                    0,
                    name.as_ptr(),
                )
            }
        });
        if !font.is_null() {
            // SAFETY: our own context and font.
            unsafe { SelectObject(hdc, font) };
        }
    }

    /// How wide `text` is in `face`, in pixels.
    pub(super) fn text_width(&mut self, text: &str, face: Face) -> i32 {
        let utf16: Vec<u16> = text.encode_utf16().collect();
        if utf16.is_empty() {
            return 0;
        }
        self.pick(face);
        let mut size = GdiSize { cx: 0, cy: 0 };
        // SAFETY: `utf16` holds the characters counted; room for the answer.
        unsafe { GetTextExtentPoint32W(self.hdc, utf16.as_ptr(), utf16.len() as i32, &mut size) };
        size.cx
    }

    /// As much of `text` from its start as is at most `room` pixels wide.
    pub(super) fn fitted<'a>(&mut self, text: &'a str, face: Face, room: i32) -> &'a str {
        let mut end = text.len();
        while end > 0 && self.text_width(&text[..end], face) > room {
            end = text[..end].char_indices().next_back().map_or(0, |(at, _)| at);
        }
        &text[..end]
    }

    /// Draws `text` with its upper left corner at `(x, y)` over a shadow
    /// `shadow` pixels down and to the right (0: none).
    pub(super) fn text(&mut self, x: i32, y: i32, text: &str, face: Face, color: Rgb, shadow: i32) {
        self.text_from(x, y, text, face, color, shadow, false);
    }

    /// [`Canvas::text`], its upper right corner at `(right, y)`.
    pub(super) fn text_right(&mut self, right: i32, y: i32, text: &str, face: Face, color: Rgb, shadow: i32) {
        self.text_from(right, y, text, face, color, shadow, true);
    }

    #[allow(clippy::too_many_arguments)]
    fn text_from(&mut self, x: i32, y: i32, text: &str, face: Face, color: Rgb, shadow: i32, from_right: bool) {
        let utf16: Vec<u16> = text.encode_utf16().collect();
        if utf16.is_empty() {
            return;
        }
        self.pick(face);
        let (hdc, count) = (self.hdc, utf16.len() as i32);
        // SAFETY: `utf16` holds the characters drawn; GDI clips to the picture.
        unsafe {
            let x = if from_right {
                let mut size = GdiSize { cx: 0, cy: 0 };
                GetTextExtentPoint32W(hdc, utf16.as_ptr(), count, &mut size);
                x - size.cx
            } else {
                x
            };
            if shadow > 0 {
                SetTextColor(hdc, colorref(theme::SHADOW));
                TextOutW(hdc, x + shadow, y + shadow, utf16.as_ptr(), count);
            }
            SetTextColor(hdc, colorref(color));
            TextOutW(hdc, x, y, utf16.as_ptr(), count);
        }
    }

    /// The colour of the pixel at `(x, y)`.
    #[cfg(test)]
    pub(super) fn pixel(&self, x: u32, y: u32) -> Rgb {
        let at = (y as usize * self.width as usize + x as usize) * 4;
        let px = &self.pixels()[at..at + 4];
        (px[2], px[1], px[0])
    }

    /// The picture as rows of `pitch` bytes in the pixels of `format`.
    pub(super) fn pack(&self, format: DXGI_FORMAT, pitch: usize) -> Option<Vec<u8>> {
        let each = bpp(format)? as usize;
        let (w, h) = (self.width as usize, self.height as usize);
        if pitch < w * each {
            return None;
        }
        let src = self.pixels();
        let mut out = vec![0u8; pitch * h];
        // A half float of linear light for each 8-bit value.
        let halves: Vec<u16> =
            if format == DXGI_FORMAT_R16G16B16A16_FLOAT { (0..=255).map(|c| half(linear(c))).collect() } else { Vec::new() };
        for y in 0..h {
            let from = &src[y * w * 4..(y + 1) * w * 4];
            let to = &mut out[y * pitch..y * pitch + w * each];
            for (s, d) in from.chunks_exact(4).zip(to.chunks_exact_mut(each)) {
                let (b, g, r) = (s[0], s[1], s[2]);
                match format {
                    DXGI_FORMAT_B8G8R8A8_UNORM => d.copy_from_slice(&[b, g, r, 0xFF]),
                    DXGI_FORMAT_R8G8B8A8_UNORM => d.copy_from_slice(&[r, g, b, 0xFF]),
                    DXGI_FORMAT_R10G10B10A2_UNORM => d.copy_from_slice(&ten_bit([r, g, b]).to_le_bytes()),
                    _ => {
                        let words = [halves[r as usize], halves[g as usize], halves[b as usize], 0x3C00];
                        for (i, v) in words.into_iter().enumerate() {
                            d[i * 2..i * 2 + 2].copy_from_slice(&v.to_le_bytes());
                        }
                    }
                }
            }
        }
        Some(out)
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: the objects `new` and `pick` made, given back in the order taken.
        unsafe {
            SelectObject(self.hdc, self.old_bitmap);
            DeleteObject(self.bitmap);
            DeleteDC(self.hdc);
            for (_, font) in self.fonts.drain() {
                if !font.is_null() {
                    DeleteObject(font);
                }
            }
        }
    }
}

/// An 8-bit value as 10 bits.
fn ten(c: u8) -> u32 {
    u32::from(c) * 1023 / 255
}

/// The R10G10B10A2 word of a colour (the 8-bit values as 10 bits).
fn ten_bit([r, g, b]: [u8; 3]) -> u32 {
    ten(r) | ten(g) << 10 | ten(b) << 20 | 3 << 30
}

/// An 8-bit sRGB value as linear light, 0 to 1.
fn linear(c: u8) -> f32 {
    let c = f32::from(c) / 255.0;
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

/// `v` (0 to 1) as a half float.
fn half(v: f32) -> u16 {
    let v = v.clamp(0.0, 1.0);
    if v < 6.1e-5 {
        return (v / 5.96e-8).round() as u16;
    }
    let bits = v.to_bits();
    let exp = ((bits >> 23) & 0xFF) as i32 - 127 + 15;
    let mant = (bits >> 13) & 0x3FF;
    ((exp as u32) << 10 | mant) as u16
}

/// The bytes of a pixel of `format`, if a box can be drawn in it.
pub(super) fn bpp(format: DXGI_FORMAT) -> Option<u32> {
    match format {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_R10G10B10A2_UNORM => Some(4),
        DXGI_FORMAT_R16G16B16A16_FLOAT => Some(8),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scale_follows_the_height_between_its_limits() {
        assert_eq!(scale_for(720, None), 95);
        assert_eq!(scale_for(1080, None), 117);
        assert_eq!(scale_for(1440, None), 156);
        assert_eq!(scale_for(2160, None), 234);
        assert_eq!(scale_for(4320, None), 275);
        assert_eq!(scale_for(1080, Some(49)), 117);
        assert_eq!(scale_for(1080, Some(200)), 200);
        assert_eq!((s(13, 100), s(13, 95), s(13, 275)), (13, 12, 36));
    }

    /// A filled picture packs to its colour in each format, and the rest of
    /// a row's pitch stays empty.
    #[test]
    fn a_picture_packs_to_the_bytes_of_its_format() {
        let mut c = Canvas::new(3, 2).expect("a canvas");
        c.clear((255, 0, 255));
        let want: [(DXGI_FORMAT, Vec<u8>); 4] = [
            (DXGI_FORMAT_B8G8R8A8_UNORM, vec![255, 0, 255, 255]),
            (DXGI_FORMAT_R8G8B8A8_UNORM, vec![255, 0, 255, 255]),
            (DXGI_FORMAT_R10G10B10A2_UNORM, ten_bit([255, 0, 255]).to_le_bytes().to_vec()),
            (DXGI_FORMAT_R16G16B16A16_FLOAT, vec![0, 0x3C, 0, 0, 0, 0x3C, 0, 0x3C]),
        ];
        for (format, px) in want {
            let picture = c.pack(format, 256).expect("packed");
            assert_eq!(picture.len(), 512);
            for y in 0..2 {
                for x in 0..3 {
                    assert_eq!(&picture[y * 256 + x * px.len()..][..px.len()], &px[..], "{format:?}");
                }
                assert!(picture[y * 256 + 3 * px.len()..(y + 1) * 256].iter().all(|&b| b == 0));
            }
        }
        assert!(c.pack(DXGI_FORMAT_R8_UNORM, 256).is_none());
        assert!(c.pack(DXGI_FORMAT_R16G16B16A16_FLOAT, 16).is_none());
    }

    /// Text is drawn where it is put, in its colour, and measured as wide as
    /// it is drawn; Consolas gives every character the same width.
    #[test]
    fn text_is_drawn_and_measured() {
        let mut c = Canvas::new(200, 40).expect("a canvas");
        c.clear(theme::BG);
        let face = Face { px: 16, bold: false };
        let w = c.text_width("HELLO 123", face);
        assert!(w > 40 && w < 120, "{w}");
        assert_eq!(c.text_width("MMMMM", face), c.text_width("iiiii", face));
        assert_eq!(c.fitted("HELLO 123", face, w), "HELLO 123");
        assert_eq!(c.fitted("HELLO 123", face, w - 1), "HELLO 12");
        c.text(10, 10, "HELLO 123", face, theme::TEXT, 0);
        let lit = |c: &Canvas, x0: u32, x1: u32| (x0..x1).any(|x| (0..40).any(|y| c.pixel(x, y) != theme::BG));
        assert!(lit(&c, 10, 10 + w as u32));
        assert!(!lit(&c, 0, 10) && !lit(&c, 11 + w as u32, 200));
        c.clear(theme::BG);
        c.text_right(190, 10, "HELLO 123", face, theme::CYAN, 0);
        assert!(lit(&c, 190 - w as u32, 190));
        assert!(!lit(&c, 0, 189 - w as u32) && !lit(&c, 191, 200));
    }
}
