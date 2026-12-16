//! The raster of the X server: drawables are arrays of 32-bit pixels (`0xAARRGGBB`, the low
//! bits for depths 1 and 8), and the core drawing requests work on them.

use super::region::Region;
use crate::gui::server::Rect;
use std::rc::Rc;

/// Largest side of a window or pixmap.
pub const MAX_SIDE: i32 = 16384;
/// Largest drawable, in pixels.
pub const MAX_PIXELS: usize = 64 << 20;

#[derive(Clone)]
pub struct Image {
    pub w: i32,
    pub h: i32,
    pub depth: u8,
    pub px: Vec<u32>,
}

impl Image {
    pub fn new(w: i32, h: i32, depth: u8) -> Option<Image> {
        let (w, h) = (w.clamp(0, MAX_SIDE), h.clamp(0, MAX_SIDE));
        let n = w as usize * h as usize;
        (n <= MAX_PIXELS).then(|| Image {
            w,
            h,
            depth,
            px: vec![0; n],
        })
    }

    pub fn bounds(&self) -> Rect {
        Rect {
            x: 0,
            y: 0,
            w: self.w,
            h: self.h,
        }
    }

    pub fn get(&self, x: i32, y: i32) -> u32 {
        if x >= 0 && y >= 0 && x < self.w && y < self.h {
            self.px[y as usize * self.w as usize + x as usize]
        } else {
            0
        }
    }

    pub fn row(&self, y: i32) -> &[u32] {
        &self.px[y as usize * self.w as usize..][..self.w as usize]
    }

    pub fn row_mut(&mut self, y: i32) -> &mut [u32] {
        &mut self.px[y as usize * self.w as usize..][..self.w as usize]
    }

    /// Resizes, keeping the content at the top left.
    pub fn resize(&mut self, w: i32, h: i32) {
        let Some(mut new) = Image::new(w, h, self.depth) else {
            return;
        };
        let keep = self.w.min(new.w) as usize;
        for y in 0..self.h.min(new.h) {
            new.row_mut(y)[..keep].copy_from_slice(&self.row(y)[..keep]);
        }
        *self = new;
    }

    /// A copy of `r`; what is outside the image reads as zero.
    pub fn crop(&self, r: Rect) -> Option<Image> {
        let mut out = Image::new(r.w, r.h, self.depth)?;
        let inside = r.intersect(self.bounds());
        for y in inside.y..inside.y + inside.h {
            let from = &self.row(y)[inside.x as usize..(inside.x + inside.w) as usize];
            out.row_mut(y - r.y)[(inside.x - r.x) as usize..][..from.len()].copy_from_slice(from);
        }
        Some(out)
    }

    /// The bits of a pixel of this depth.
    pub fn mask(depth: u8) -> u32 {
        match depth {
            32 => u32::MAX,
            d => (1u32 << d) - 1,
        }
    }
}

/// The region a clip lets through.
pub fn clip_region(clip: &Clip, origin: (i32, i32)) -> Option<Region> {
    let region = match clip {
        Clip::None => return None,
        Clip::Rects(r) => Region::new(r.iter().copied()),
        Clip::Mask(m) => Region::from_bitmap(m.w, m.h, |x, y| m.get(x, y) & 1 != 0),
    };
    Some(region.offset(origin.0, origin.1))
}

#[derive(Clone, Default)]
pub enum Clip {
    #[default]
    None,
    /// Relative to the clip origin.
    Rects(Vec<Rect>),
    Mask(Rc<Image>),
}

#[derive(Clone)]
pub struct Gc {
    pub depth: u8,
    pub function: u8,
    pub plane_mask: u32,
    pub fg: u32,
    pub bg: u32,
    pub line_width: u32,
    /// 0 solid, 1 tiled, 2 stippled, 3 opaque stippled.
    pub fill_style: u8,
    pub winding: bool,
    pub tile: Option<Rc<Image>>,
    pub stipple: Option<Rc<Image>>,
    pub ts: (i32, i32),
    pub font: u32,
    pub exposures: bool,
    pub clip_origin: (i32, i32),
    pub clip: Clip,
    /// Arcs fill the pie slice, else the chord.
    pub pie: bool,
}

impl Gc {
    pub fn new(depth: u8) -> Gc {
        Gc {
            depth,
            function: 3,
            plane_mask: u32::MAX,
            fg: 0,
            bg: 1,
            line_width: 0,
            fill_style: 0,
            winding: false,
            tile: None,
            stipple: None,
            ts: (0, 0),
            font: 0,
            exposures: true,
            clip_origin: (0, 0),
            clip: Clip::None,
            pie: true,
        }
    }

    /// The clip as a region, if the context has one.
    pub fn clip_region(&self) -> Option<Region> {
        clip_region(&self.clip, self.clip_origin)
    }

    /// Where the clip lets through.
    fn passes(&self, x: i32, y: i32) -> bool {
        let (x, y) = (x - self.clip_origin.0, y - self.clip_origin.1);
        match &self.clip {
            Clip::None => true,
            Clip::Rects(r) => r
                .iter()
                .any(|r| x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h),
            Clip::Mask(m) => m.get(x, y) & 1 != 0,
        }
    }

    fn rop(&self, src: u32, dst: u32) -> u32 {
        let v = match self.function {
            0 => 0,
            1 => src & dst,
            2 => src & !dst,
            3 => src,
            4 => !src & dst,
            5 => dst,
            6 => src ^ dst,
            7 => src | dst,
            8 => !(src | dst),
            9 => !(src ^ dst),
            10 => !dst,
            11 => src | !dst,
            12 => !src,
            13 => !src | dst,
            14 => !(src & dst),
            _ => u32::MAX,
        };
        let planes = self.plane_mask & Image::mask(self.depth);
        (v & planes) | (dst & !planes)
    }

    /// The plain case, done with `fill`.
    fn plain(&self) -> bool {
        self.function == 3
            && self.fill_style == 0
            && matches!(self.clip, Clip::None)
            && self.plane_mask & Image::mask(self.depth) == Image::mask(self.depth)
    }
}

/// Draws on an image with a GC, adding up what changed.
pub struct Painter<'a> {
    pub img: &'a mut Image,
    pub gc: &'a Gc,
    pub damage: Rect,
}

impl<'a> Painter<'a> {
    pub fn new(img: &'a mut Image, gc: &'a Gc) -> Painter<'a> {
        Painter {
            img,
            gc,
            damage: Rect::default(),
        }
    }

    fn touched(&mut self, r: Rect) {
        self.damage = self.damage.union(r);
    }

    /// The color the fill style gives at a point: none where a stipple has a hole.
    fn source(&self, x: i32, y: i32) -> Option<u32> {
        let gc = self.gc;
        let at = |i: &Image| {
            i.get(
                (x - gc.ts.0).rem_euclid(i.w.max(1)),
                (y - gc.ts.1).rem_euclid(i.h.max(1)),
            )
        };
        match gc.fill_style {
            1 => Some(gc.tile.as_deref().map_or(gc.fg, at)),
            2 => gc
                .stipple
                .as_deref()
                .is_none_or(|s| at(s) & 1 != 0)
                .then_some(gc.fg),
            3 => Some(if gc.stipple.as_deref().is_none_or(|s| at(s) & 1 != 0) {
                gc.fg
            } else {
                gc.bg
            }),
            _ => Some(gc.fg),
        }
    }

    fn put(&mut self, x: i32, y: i32, src: u32) {
        if x < 0 || y < 0 || x >= self.img.w || y >= self.img.h || !self.gc.passes(x, y) {
            return;
        }
        let at = y as usize * self.img.w as usize + x as usize;
        self.img.px[at] = self.gc.rop(src, self.img.px[at]);
    }

    /// `[x0, x1)` on row `y`.
    fn span(&mut self, y: i32, x0: i32, x1: i32) {
        if y < 0 || y >= self.img.h {
            return;
        }
        let (x0, x1) = (x0.max(0), x1.min(self.img.w));
        if x1 <= x0 {
            return;
        }
        if self.gc.plain() {
            let color = self.gc.fg & Image::mask(self.gc.depth);
            self.img.row_mut(y)[x0 as usize..x1 as usize].fill(color);
            return;
        }
        for x in x0..x1 {
            if let Some(c) = self.source(x, y) {
                self.put(x, y, c);
            }
        }
    }

    pub fn fill_rect(&mut self, r: Rect) {
        let r = r.intersect(self.img.bounds());
        for y in r.y..r.y + r.h {
            self.span(y, r.x, r.x + r.w);
        }
        self.touched(r);
    }

    pub fn point(&mut self, x: i32, y: i32) {
        if let Some(c) = self.source(x, y) {
            self.put(x, y, c);
            self.touched(Rect { x, y, w: 1, h: 1 });
        }
    }

    pub fn line(&mut self, a: (i32, i32), b: (i32, i32)) {
        let width = self.gc.line_width as i32;
        if width > 1 {
            let (dx, dy) = (f64::from(b.0 - a.0), f64::from(b.1 - a.1));
            let len = dx.hypot(dy);
            if len == 0.0 {
                return;
            }
            let half = f64::from(width) / 2.0;
            let (nx, ny) = (-dy / len * half, dx / len * half);
            let p = |x: i32, y: i32, s: f64| (f64::from(x) + s * nx, f64::from(y) + s * ny);
            let quad = [
                p(a.0, a.1, 1.0),
                p(b.0, b.1, 1.0),
                p(b.0, b.1, -1.0),
                p(a.0, a.1, -1.0),
            ];
            self.polygon(&quad);
            return;
        }
        // Only the part near the image is walked: coordinates come from the program.
        if a.0.max(b.0) < 0
            || a.1.max(b.1) < 0
            || a.0.min(b.0) >= self.img.w
            || a.1.min(b.1) >= self.img.h
        {
            return;
        }
        if a.1 == b.1 {
            self.span(a.1, a.0.min(b.0), a.0.max(b.0) + 1);
        } else {
            let (dx, dy) = ((b.0 - a.0).abs(), -(b.1 - a.1).abs());
            let (sx, sy) = ((b.0 - a.0).signum(), (b.1 - a.1).signum());
            let (mut x, mut y, mut err) = (a.0, a.1, dx + dy);
            loop {
                if let Some(c) = self.source(x, y) {
                    self.put(x, y, c);
                }
                if x == b.0 && y == b.1 {
                    break;
                }
                let e2 = 2 * err;
                if e2 >= dy {
                    err += dy;
                    x += sx;
                }
                if e2 <= dx {
                    err += dx;
                    y += sy;
                }
            }
        }
        self.touched(
            Rect {
                x: a.0.min(b.0),
                y: a.1.min(b.1),
                w: (a.0 - b.0).abs() + 1,
                h: (a.1 - b.1).abs() + 1,
            }
            .intersect(self.img.bounds()),
        );
    }

    /// Fills a polygon, sampling at the centres of the pixels.
    pub fn polygon(&mut self, points: &[(f64, f64)]) {
        if points.len() < 3 {
            return;
        }
        let top = points.iter().fold(f64::MAX, |m, p| m.min(p.1));
        let bottom = points.iter().fold(f64::MIN, |m, p| m.max(p.1));
        let y0 = (top.floor() as i32).max(0);
        let y1 = (bottom.ceil() as i32).min(self.img.h);
        let mut crossings: Vec<(f64, i32)> = Vec::new();
        let (mut left, mut right) = (i32::MAX, i32::MIN);
        for y in y0..y1 {
            let at = f64::from(y) + 0.5;
            crossings.clear();
            for (k, &p) in points.iter().enumerate() {
                let q = points[(k + 1) % points.len()];
                if (p.1 <= at) != (q.1 <= at) {
                    let x = p.0 + (at - p.1) / (q.1 - p.1) * (q.0 - p.0);
                    crossings.push((x, if q.1 > p.1 { 1 } else { -1 }));
                }
            }
            crossings.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut winding = 0;
            for pair in crossings.windows(2) {
                winding += pair[0].1;
                let inside = if self.gc.winding {
                    winding != 0
                } else {
                    winding % 2 != 0
                };
                if inside {
                    let (a, b) = (
                        (pair[0].0 - 0.5).ceil() as i32,
                        (pair[1].0 - 0.5).ceil() as i32,
                    );
                    self.span(y, a, b);
                    (left, right) = (left.min(a), right.max(b));
                }
            }
        }
        if right > left {
            self.touched(
                Rect {
                    x: left,
                    y: y0,
                    w: right - left,
                    h: y1 - y0,
                }
                .intersect(self.img.bounds()),
            );
        }
    }

    /// The points of an elliptical arc; angles in 64ths of a degree, counterclockwise.
    fn arc_points(x: i32, y: i32, w: i32, h: i32, from: i32, sweep: i32) -> Vec<(f64, f64)> {
        let (rx, ry) = (f64::from(w) / 2.0, f64::from(h) / 2.0);
        let (cx, cy) = (f64::from(x) + rx, f64::from(y) + ry);
        let sweep = f64::from(sweep.clamp(-360 * 64, 360 * 64)) / 64.0;
        let from = f64::from(from) / 64.0;
        let steps = ((rx.max(ry) * sweep.abs().to_radians()) as usize).clamp(8, 4096);
        (0..=steps)
            .map(|k| {
                let a = (from + sweep * k as f64 / steps as f64).to_radians();
                (cx + rx * a.cos(), cy - ry * a.sin())
            })
            .collect()
    }

    pub fn arc(&mut self, x: i32, y: i32, w: i32, h: i32, from: i32, sweep: i32) {
        let points = Self::arc_points(x, y, w, h, from, sweep);
        let round = |p: (f64, f64)| (p.0.round() as i32, p.1.round() as i32);
        for pair in points.windows(2) {
            self.line(round(pair[0]), round(pair[1]));
        }
    }

    pub fn fill_arc(&mut self, x: i32, y: i32, w: i32, h: i32, from: i32, sweep: i32) {
        let mut points = Self::arc_points(x, y, w, h, from, sweep);
        if self.gc.pie && sweep.abs() < 360 * 64 {
            points.push((
                f64::from(x) + f64::from(w) / 2.0,
                f64::from(y) + f64::from(h) / 2.0,
            ));
        }
        self.polygon(&points);
    }

    /// `src` (already cut out of its drawable) at (`x`, `y`), through the GC.
    pub fn blit(&mut self, src: &Image, x: i32, y: i32) {
        let r = Rect {
            x,
            y,
            w: src.w,
            h: src.h,
        }
        .intersect(self.img.bounds());
        let plain = self.gc.function == 3
            && matches!(self.gc.clip, Clip::None)
            && self.gc.plane_mask & Image::mask(self.gc.depth) == Image::mask(self.gc.depth);
        for row in r.y..r.y + r.h {
            let from = &src.row(row - y)[(r.x - x) as usize..][..r.w as usize];
            if plain {
                self.img.row_mut(row)[r.x as usize..][..r.w as usize].copy_from_slice(from);
            } else {
                for (k, &c) in from.iter().enumerate() {
                    self.put(r.x + k as i32, row, c);
                }
            }
        }
        self.touched(r);
    }

    /// A glyph of 8-bit coverage in the foreground color, blended on the drawables with color.
    pub fn glyph(&mut self, x: i32, y: i32, w: i32, coverage: &[u8]) {
        if w <= 0 {
            return;
        }
        for (k, &a) in coverage.iter().enumerate() {
            let (px, py) = (x + k as i32 % w, y + k as i32 / w);
            if a == 0 || px < 0 || py < 0 || px >= self.img.w || py >= self.img.h {
                continue;
            }
            if self.img.depth < 24 || self.gc.function != 3 {
                if a >= 128 {
                    self.put(px, py, self.gc.fg);
                }
                continue;
            }
            if a == 255 {
                self.put(px, py, self.gc.fg);
                continue;
            }
            let under = self.img.get(px, py);
            let a = u32::from(a);
            let mix = |shift: u32| {
                let (f, b) = ((self.gc.fg >> shift) & 0xff, (under >> shift) & 0xff);
                ((f * a + b * (255 - a)) / 255) << shift
            };
            let color =
                mix(0) | mix(8) | mix(16) | (under & 0xff00_0000) | (self.gc.fg & 0xff00_0000);
            self.put(px, py, color);
        }
        self.touched(
            Rect {
                x,
                y,
                w,
                h: (coverage.len() as i32 + w - 1) / w,
            }
            .intersect(self.img.bounds()),
        );
    }
}

/// Bytes of a row of `width` pixels of an image of this depth on the wire.
pub fn stride(width: usize, depth: u8) -> usize {
    match depth {
        1 => width.div_ceil(32) * 4,
        4 | 8 => width.div_ceil(4) * 4,
        15 | 16 => (width * 2).div_ceil(4) * 4,
        _ => width * 4,
    }
}

/// Pixels from the wire. `bitmap`: one bit per pixel, after `left_pad` bits.
pub fn from_wire(data: &[u8], w: usize, h: usize, depth: u8, left_pad: usize) -> Option<Image> {
    let row = if depth == 1 {
        stride(w + left_pad, 1)
    } else {
        stride(w, depth)
    };
    if w > MAX_SIDE as usize || h > MAX_SIDE as usize || data.len() < row.checked_mul(h)? {
        return None;
    }
    let mut img = Image::new(w as i32, h as i32, depth)?;
    if w == 0 {
        return Some(img);
    }
    for (y, from) in data.chunks_exact(row).take(h).enumerate() {
        let to = img.row_mut(y as i32);
        match depth {
            1 => {
                for (x, p) in to.iter_mut().enumerate() {
                    let bit = x + left_pad;
                    *p = u32::from(from[bit / 8] >> (bit % 8) & 1);
                }
            }
            4 | 8 => {
                for (p, &b) in to.iter_mut().zip(from) {
                    *p = u32::from(b);
                }
            }
            15 | 16 => {
                for (p, b) in to.iter_mut().zip(from.as_chunks::<2>().0) {
                    *p = u32::from(u16::from_le_bytes(*b));
                }
            }
            _ => {
                let mask = Image::mask(depth);
                for (p, b) in to.iter_mut().zip(from.as_chunks::<4>().0) {
                    *p = u32::from_le_bytes(*b) & mask;
                }
            }
        }
    }
    Some(img)
}

/// The pixels of an image as the wire has them, added to `out`.
pub fn to_wire(img: &Image, out: &mut Vec<u8>) {
    let row = stride(img.w as usize, img.depth);
    out.reserve(row * img.h as usize);
    for y in 0..img.h {
        let start = out.len();
        let from = img.row(y);
        match img.depth {
            1 => {
                out.resize(start + row, 0);
                for (x, &p) in from.iter().enumerate() {
                    out[start + x / 8] |= ((p & 1) as u8) << (x % 8);
                }
            }
            4 | 8 => out.extend(from.iter().map(|&p| p as u8)),
            15 | 16 => from
                .iter()
                .for_each(|&p| out.extend_from_slice(&(p as u16).to_le_bytes())),
            _ => from
                .iter()
                .for_each(|&p| out.extend_from_slice(&p.to_le_bytes())),
        }
        out.resize(start + row, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_go_to_the_wire_and_back() {
        for depth in [1, 8, 24, 32] {
            let mut img = Image::new(33, 3, depth).unwrap();
            for (k, p) in img.px.iter_mut().enumerate() {
                *p = (k as u32).wrapping_mul(0x0101_4107) & Image::mask(depth);
            }
            let mut wire = Vec::new();
            to_wire(&img, &mut wire);
            assert_eq!(wire.len(), stride(33, depth) * 3);
            assert_eq!(from_wire(&wire, 33, 3, depth, 0).unwrap().px, img.px);
        }
    }

    #[test]
    fn rectangles_lines_and_polygons() {
        let mut img = Image::new(8, 8, 24).unwrap();
        let mut gc = Gc::new(24);
        gc.fg = 0xff0000;
        let mut p = Painter::new(&mut img, &gc);
        p.fill_rect(Rect {
            x: -2,
            y: 6,
            w: 4,
            h: 10,
        });
        p.line((0, 0), (7, 0));
        p.polygon(&[(2.0, 2.0), (6.0, 2.0), (6.0, 6.0), (2.0, 6.0)]);
        assert_eq!(img.get(1, 7), 0xff0000);
        assert_eq!(img.get(2, 7), 0);
        assert_eq!(img.get(7, 0), 0xff0000);
        assert_eq!(img.px.iter().filter(|&&c| c != 0).count(), 4 + 8 + 16);
        // xor twice gives back what was there.
        gc.function = 6;
        let before = img.px.clone();
        for _ in 0..2 {
            Painter::new(&mut img, &gc).fill_rect(Rect {
                x: 0,
                y: 0,
                w: 8,
                h: 8,
            });
        }
        assert_eq!(img.px, before);
    }
}
