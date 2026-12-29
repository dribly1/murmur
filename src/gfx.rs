//! Drawing helpers: GDI for text and fills, GDI+ for smooth shapes and the cover image.
use crate::win::wide;
use std::ptr::null_mut;
use windows_sys::Win32::{Foundation::*, Graphics::{Gdi::*, GdiPlus::*}, UI::Shell::SHCreateMemStream};

pub const BG: u32 = 0x16171D;
pub const SIDE: u32 = 0x111217;
pub const BAR: u32 = 0x1D1E26;
pub const HOVER: u32 = 0x23242E;
pub const FIELD: u32 = 0x262833;
pub const TEXT: u32 = 0xECEAF2;
pub const DIM: u32 = 0x9A99A8;
pub const ACCENT: u32 = 0x9DA8FF;
pub const LINE: u32 = 0x3A3C4A;

pub fn colorref(c: u32) -> u32 { (c & 0xFF) << 16 | c & 0xFF00 | c >> 16 }
fn argb(c: u32) -> u32 { 0xFF00_0000 | c }

pub struct Fonts { pub small: HFONT, pub body: HFONT, pub bold: HFONT, pub title: HFONT }
impl Fonts {
    pub fn new(dpi: i32) -> Self {
        let f = |px: i32, w: i32| unsafe {
            CreateFontW(-px * dpi / 96, 0, 0, 0, w, 0, 0, 0, DEFAULT_CHARSET as _, 0, 0, CLEARTYPE_QUALITY as _, 0, wide("Segoe UI").as_ptr())
        };
        Fonts { small: f(12, 400), body: f(14, 400), bold: f(14, 600), title: f(26, 600) }
    }
}
impl Drop for Fonts { fn drop(&mut self) { for f in [self.small, self.body, self.bold, self.title] { unsafe { DeleteObject(f); } } } }

pub fn start() {
    unsafe {
        let (mut tok, mut inp): (usize, GdiplusStartupInput) = (0, std::mem::zeroed());
        inp.GdiplusVersion = 1;
        GdiplusStartup(&mut tok, &inp, null_mut());
    }
}

/// The current cover, kept only at the size it's shown.
pub struct Cover(pub HBITMAP);
impl Drop for Cover { fn drop(&mut self) { unsafe { DeleteObject(self.0); } } }
impl Cover {
    pub fn decode(bytes: &[u8], size: i32) -> Option<Cover> {
        unsafe {
            let st = SHCreateMemStream(bytes.as_ptr(), bytes.len() as u32) as *mut core::ffi::c_void;
            if st.is_null() { return None; }
            let mut img: *mut GpBitmap = null_mut();
            GdipCreateBitmapFromStream(st as _, &mut img);
            let mut out = None;
            if !img.is_null() {
                let screen = GetDC(null_mut());
                let (dc, bmp) = (CreateCompatibleDC(screen), CreateCompatibleBitmap(screen, size, size));
                let old = SelectObject(dc, bmp);
                let mut g: *mut GpGraphics = null_mut();
                GdipCreateFromHDC(dc, &mut g);
                GdipSetInterpolationMode(g, 7);
                GdipDrawImageRectI(g, img as *mut GpImage, 0, 0, size, size);
                GdipDeleteGraphics(g);
                GdipDisposeImage(img as *mut GpImage);
                SelectObject(dc, old);
                DeleteDC(dc);
                ReleaseDC(null_mut(), screen);
                out = Some(Cover(bmp));
            }
            // IUnknown::Release is the third entry of every COM vtable.
            let release: unsafe extern "system" fn(*mut core::ffi::c_void) -> u32 = std::mem::transmute(*(*(st as *const *const usize)).add(2));
            release(st);
            out
        }
    }
}

#[derive(Clone, Copy)]
pub enum Icon { Play, Pause, Prev, Next, Shuffle, Repeat, RepeatOne, Speaker, Search, Gear }

pub struct Canvas<'a> { pub dc: HDC, g: *mut GpGraphics, pub f: &'a Fonts, pub dpi: i32 }
impl<'a> Canvas<'a> {
    pub fn new(dc: HDC, f: &'a Fonts, dpi: i32) -> Self {
        let mut g = null_mut();
        unsafe { GdipCreateFromHDC(dc, &mut g); GdipSetSmoothingMode(g, 4); SetBkMode(dc, TRANSPARENT as _); }
        Canvas { dc, g, f, dpi }
    }
    pub fn fill(&self, r: RECT, c: u32) {
        unsafe { SetDCBrushColor(self.dc, colorref(c)); FillRect(self.dc, &r, GetStockObject(DC_BRUSH) as HBRUSH); }
    }
    pub fn round(&self, r: RECT, rad: i32, c: u32) {
        unsafe {
            let (mut p, mut b) = (null_mut(), null_mut());
            GdipCreatePath(0, &mut p);
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            let d = (rad * 2).min(w).min(h);
            for (x, y, a) in [(r.left, r.top, 180.0), (r.right - d - 1, r.top, 270.0), (r.right - d - 1, r.bottom - d - 1, 0.0), (r.left, r.bottom - d - 1, 90.0)] {
                GdipAddPathArcI(p, x, y, d, d, a, 90.0);
            }
            GdipClosePathFigure(p);
            GdipCreateSolidFill(argb(c), &mut b);
            GdipFillPath(self.g, b as *mut GpBrush, p);
            GdipDeleteBrush(b as *mut GpBrush);
            GdipDeletePath(p);
        }
    }
    pub fn text(&self, s: &str, r: RECT, font: HFONT, c: u32, flags: u32) {
        if s.is_empty() { return; }
        let w: Vec<u16> = s.encode_utf16().collect();
        let mut r = r;
        unsafe {
            SelectObject(self.dc, font);
            SetTextColor(self.dc, colorref(c));
            DrawTextW(self.dc, w.as_ptr(), w.len() as i32, &mut r, flags | DT_NOPREFIX);
        }
    }
    /// One line, vertically centred, cut with an ellipsis.
    pub fn line(&self, s: &str, r: RECT, font: HFONT, c: u32) { self.text(s, r, font, c, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS) }
    pub fn image(&self, c: &Cover, x: i32, y: i32, s: i32) {
        unsafe {
            let dc = CreateCompatibleDC(self.dc);
            let old = SelectObject(dc, c.0);
            BitBlt(self.dc, x, y, s, s, dc, 0, 0, SRCCOPY);
            SelectObject(dc, old);
            DeleteDC(dc);
        }
    }
    /// Draws an icon on a 20-unit grid centred at (cx, cy).
    pub fn icon(&self, i: Icon, cx: i32, cy: i32, c: u32) {
        let k = self.dpi as f32 / 96.0;
        let (ox, oy) = (cx as f32 - 10.0 * k, cy as f32 - 10.0 * k);
        unsafe {
            let (mut b, mut pen) = (null_mut(), null_mut());
            GdipCreateSolidFill(argb(c), &mut b);
            GdipCreatePen1(argb(c), 1.7 * k, 2, &mut pen);
            let poly = |pts: &[(f32, f32)]| {
                let v: Vec<PointF> = pts.iter().map(|p| PointF { X: ox + p.0 * k, Y: oy + p.1 * k }).collect();
                GdipFillPolygon(self.g, b as *mut GpBrush, v.as_ptr(), v.len() as i32, 0);
            };
            let path = |pts: &[(f32, f32)]| {
                let v: Vec<PointF> = pts.iter().map(|p| PointF { X: ox + p.0 * k, Y: oy + p.1 * k }).collect();
                GdipDrawLines(self.g, pen, v.as_ptr(), v.len() as i32);
            };
            let arc = |x: f32, y: f32, d: f32, a: f32, s: f32| {
                let v: Vec<_> = (0..=24).map(|i| { let t = (a + s * i as f32 / 24.0).to_radians(); (x + d / 2.0 * (1.0 + t.cos()), y + d / 2.0 * (1.0 + t.sin())) }).collect();
                path(&v)
            };
            match i {
                Icon::Play => poly(&[(6.0, 3.5), (17.0, 10.0), (6.0, 16.5)]),
                Icon::Pause => { poly(&[(5.0, 4.0), (8.5, 4.0), (8.5, 16.0), (5.0, 16.0)]); poly(&[(11.5, 4.0), (15.0, 4.0), (15.0, 16.0), (11.5, 16.0)]) }
                Icon::Prev => { poly(&[(16.0, 4.0), (16.0, 16.0), (6.5, 10.0)]); poly(&[(4.0, 4.0), (6.0, 4.0), (6.0, 16.0), (4.0, 16.0)]) }
                Icon::Next => { poly(&[(4.0, 4.0), (13.5, 10.0), (4.0, 16.0)]); poly(&[(14.0, 4.0), (16.0, 4.0), (16.0, 16.0), (14.0, 16.0)]) }
                Icon::Shuffle => {
                    path(&[(2.0, 5.5), (5.5, 5.5), (12.5, 14.5), (16.0, 14.5)]);
                    path(&[(2.0, 14.5), (5.5, 14.5), (7.5, 12.0)]);
                    path(&[(10.5, 8.0), (12.5, 5.5), (16.0, 5.5)]);
                    poly(&[(15.0, 2.8), (19.0, 5.5), (15.0, 8.2)]);
                    poly(&[(15.0, 11.8), (19.0, 14.5), (15.0, 17.2)]);
                }
                Icon::Repeat | Icon::RepeatOne => {
                    path(&[(3.0, 10.0), (3.0, 5.5), (14.0, 5.5)]);
                    path(&[(17.0, 10.0), (17.0, 14.5), (6.0, 14.5)]);
                    poly(&[(13.0, 2.6), (17.0, 5.5), (13.0, 8.4)]);
                    poly(&[(7.0, 11.6), (3.0, 14.5), (7.0, 17.4)]);
                    if let Icon::RepeatOne = i { poly(&[(9.2, 7.8), (10.8, 7.8), (10.8, 12.2), (9.2, 12.2)]) }
                }
                Icon::Speaker => { poly(&[(2.0, 7.5), (5.5, 7.5), (10.0, 3.5), (10.0, 16.5), (5.5, 12.5), (2.0, 12.5)]); arc(8.0, 6.0, 8.0, -50.0, 100.0) }
                Icon::Search => { arc(3.0, 3.0, 10.0, 0.0, 360.0); path(&[(11.8, 11.8), (17.0, 17.0)]) }
                Icon::Gear => for (y, x) in [(5.0, 13.0), (10.0, 6.0), (15.0, 11.0)] {
                    path(&[(2.5, y), (17.5, y)]);
                    poly(&[(x - 2.0, y - 2.5), (x + 2.0, y - 2.5), (x + 2.0, y + 2.5), (x - 2.0, y + 2.5)]);
                },
            }
            GdipDeletePen(pen);
            GdipDeleteBrush(b as *mut GpBrush);
        }
    }
}
impl Drop for Canvas<'_> { fn drop(&mut self) { unsafe { GdipDeleteGraphics(self.g); } } }
