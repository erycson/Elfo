//! The extensions that carry what programs draw themselves: MIT-SHM, images in memory shared
//! with the server, and RENDER, compositing with alpha, antialiased shapes and glyphs.
//! Pixels are premultiplied `0xAARRGGBB`.

use super::draw::{self, Clip};
use super::input::Shape;
use super::*;
use crate::sysv;
use std::cell::{Ref, RefCell};
use x11rb_protocol::protocol::{render, shm};

const ARGB32: u32 = 0x30;
const RGB24: u32 = 0x31;
const A8: u32 = 0x32;
const A1: u32 = 0x33;

const PICTFORMAT_ERROR: u8 = RENDER_ERROR;
const PICTURE_ERROR: u8 = RENDER_ERROR + 1;
const GLYPHSET_ERROR: u8 = RENDER_ERROR + 3;

const SHM_RDONLY: u64 = 0o10000;
/// Vertical samples of a row for the antialiased edges.
const SUBROWS: i32 = 8;
const MAX_GLYPHS: usize = 1 << 16;

/// A System V segment of a program, attached to this process.
pub struct Segment {
    address: u64,
    size: u64,
    read_only: bool,
}

impl Segment {
    fn bytes(&self, offset: u32, length: usize) -> Option<*mut u8> {
        let end = u64::from(offset).checked_add(length as u64)?;
        (end <= self.size).then(|| (self.address + u64::from(offset)) as *mut u8)
    }
}

impl Drop for Segment {
    fn drop(&mut self) {
        sysv::shmdt(self.address);
    }
}

struct Stop {
    at: f64,
    /// Red, green, blue, alpha, not premultiplied, from 0 to 1.
    color: [f64; 4],
}

enum Gradient {
    Linear {
        from: (f64, f64),
        to: (f64, f64),
    },
    Radial {
        inner: (f64, f64, f64),
        outer: (f64, f64, f64),
    },
    Conical {
        center: (f64, f64),
        angle: f64,
    },
}

enum Source {
    Drawable(u32),
    /// The pixmap was freed; the pictures over it keep it.
    Kept(Rc<RefCell<Image>>),
    Solid(u32),
    Gradient(Gradient, Vec<Stop>),
}

pub struct Picture {
    source: Source,
    format: u32,
    /// 0 none, 1 tiled, 2 the edge continues, 3 mirrored.
    repeat: u32,
    clip_origin: (i32, i32),
    clip: Clip,
    component_alpha: bool,
    /// From the destination's space to the source's.
    transform: Option<[f64; 9]>,
    bilinear: bool,
}

impl Picture {
    fn new(source: Source, format: u32) -> Picture {
        Picture {
            source,
            format,
            repeat: 0,
            clip_origin: (0, 0),
            clip: Clip::None,
            component_alpha: false,
            transform: None,
            bilinear: false,
        }
    }

    pub(super) fn clip_region(&self) -> Option<super::region::Region> {
        draw::clip_region(&self.clip, self.clip_origin)
    }

    /// Whether the clip lets a pixel of the destination be written.
    fn allows(&self, x: i32, y: i32) -> bool {
        let (x, y) = (x - self.clip_origin.0, y - self.clip_origin.1);
        match &self.clip {
            Clip::None => true,
            Clip::Rects(list) => list
                .iter()
                .any(|r| x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h),
            Clip::Mask(m) => m.get(x, y) != 0,
        }
    }
}

struct Glyph {
    info: render::Glyphinfo,
    /// Coverage as premultiplied pixels: alpha only, or one for each channel.
    pixels: Vec<u32>,
}

pub struct GlyphSet {
    format: u32,
    glyphs: HashMap<u32, Glyph>,
}

// ───────────── pixels ─────────────

/// `a * b / 255`, rounded.
#[inline]
fn mul(a: u32, b: u32) -> u32 {
    let t = a * b + 128;
    (t + (t >> 8)) >> 8
}

/// `src` over `dst`, both premultiplied.
#[inline]
pub fn over(src: u32, dst: u32) -> u32 {
    let keep = 255 - (src >> 24);
    match keep {
        0 => src,
        255 if src == 0 => dst,
        _ => {
            let channel = |s: u32| (((src >> s) & 0xff) + mul((dst >> s) & 0xff, keep)).min(255);
            channel(0) | channel(8) << 8 | channel(16) << 16 | channel(24) << 24
        }
    }
}

/// The source times the mask: by its alpha, or channel by channel.
#[inline]
fn masked(src: u32, mask: u32) -> u32 {
    let a = mask >> 24;
    match a {
        255 => src,
        0 => 0,
        _ => {
            let channel = |s: u32| mul((src >> s) & 0xff, a) << s;
            channel(0) | channel(8) | channel(16) | channel(24)
        }
    }
}

/// The Porter-Duff operator `op` on premultiplied pixels, through a mask.
fn combine(op: u8, src: u32, mask: Option<u32>, component: bool, dst: u32) -> u32 {
    let (sa, da) = (src >> 24, dst >> 24);
    let mut out = 0;
    for s in [0, 8, 16, 24] {
        let m = match mask {
            None => 255,
            Some(m) if component => (m >> s) & 0xff,
            Some(m) => m >> 24,
        };
        let source = mul((src >> s) & 0xff, m);
        // The source's alpha as this channel sees it.
        let alpha = mul(sa, m);
        let (fa, fb) = match op {
            0 => (0, 0),
            1 => (255, 0),
            2 => (0, 255),
            4 => (255 - da, 255),
            5 => (da, 0),
            6 => (0, alpha),
            7 => (255 - da, 0),
            8 => (0, 255 - alpha),
            9 => (da, 255 - alpha),
            10 => (255 - da, alpha),
            11 => (255 - da, 255 - alpha),
            12 => (255, 255),
            13 => (
                ((255 - da) * 255)
                    .checked_div(alpha)
                    .unwrap_or(255)
                    .min(255),
                255,
            ),
            _ => (255, 255 - alpha),
        };
        let d = (dst >> s) & 0xff;
        out |= (mul(source, fa) + mul(d, fb)).min(255) << s;
    }
    out
}

/// A stored pixel as a premultiplied one.
#[inline]
fn load(format: u32, p: u32) -> u32 {
    match format {
        ARGB32 => p,
        RGB24 => p | 0xff00_0000,
        A8 => p << 24,
        _ => (p & 1) * 0xff00_0000,
    }
}

#[inline]
fn store(format: u32, p: u32) -> u32 {
    match format {
        ARGB32 => p,
        RGB24 => p & 0x00ff_ffff,
        A8 => p >> 24,
        _ => p >> 31,
    }
}

fn depth_of(format: u32) -> u8 {
    match format {
        ARGB32 => 32,
        RGB24 => 24,
        A8 => 8,
        _ => 1,
    }
}

fn premultiplied(c: &render::Color) -> u32 {
    let byte = |v: u16| u32::from(v >> 8);
    byte(c.alpha) << 24 | byte(c.red) << 16 | byte(c.green) << 8 | byte(c.blue)
}

fn fixed(v: i32) -> f64 {
    f64::from(v) / 65536.0
}

/// A position along a gradient or a picture's side brought inside by the repeat mode.
fn wrap(t: f64, repeat: u32) -> Option<f64> {
    match repeat {
        0 => (0.0..=1.0).contains(&t).then_some(t),
        1 => Some(t - t.floor()),
        2 => Some(t.clamp(0.0, 1.0)),
        _ => {
            let t = t.rem_euclid(2.0);
            Some(if t > 1.0 { 2.0 - t } else { t })
        }
    }
}

fn gradient_color(stops: &[Stop], t: f64) -> u32 {
    let Some(last) = stops.last() else {
        return 0;
    };
    let k = stops.iter().position(|s| s.at >= t);
    let color = match k {
        Some(0) => stops[0].color,
        Some(k) => {
            let (a, b) = (&stops[k - 1], &stops[k]);
            let f = if b.at > a.at {
                (t - a.at) / (b.at - a.at)
            } else {
                1.0
            };
            std::array::from_fn(|c| a.color[c] + (b.color[c] - a.color[c]) * f)
        }
        None => last.color,
    };
    let [r, g, b, a] = color;
    let byte = |v: f64| (v * 255.0).round().clamp(0.0, 255.0) as u32;
    byte(a) << 24 | byte(r * a) << 16 | byte(g * a) << 8 | byte(b * a)
}

/// Where on a gradient a point is.
fn gradient_position(g: &Gradient, x: f64, y: f64) -> Option<f64> {
    match *g {
        Gradient::Linear { from, to } => {
            let (dx, dy) = (to.0 - from.0, to.1 - from.1);
            let length = dx * dx + dy * dy;
            Some(if length == 0.0 {
                0.0
            } else {
                ((x - from.0) * dx + (y - from.1) * dy) / length
            })
        }
        Gradient::Radial { inner, outer } => {
            // The circle through the point, of those between the two.
            let (cx, cy, cr) = (outer.0 - inner.0, outer.1 - inner.1, outer.2 - inner.2);
            let (px, py) = (x - inner.0, y - inner.1);
            let a = cx * cx + cy * cy - cr * cr;
            let b = px * cx + py * cy + inner.2 * cr;
            let c = px * px + py * py - inner.2 * inner.2;
            let t = if a.abs() < 1e-9 {
                (b != 0.0).then_some(c / (2.0 * b))?
            } else {
                let root = (b * b - a * c).sqrt();
                if root.is_nan() {
                    return None;
                }
                let (one, two) = ((b + root) / a, (b - root) / a);
                let larger = one.max(two);
                if inner.2 + larger * cr >= 0.0 {
                    larger
                } else {
                    one.min(two)
                }
            };
            (inner.2 + t * cr >= 0.0).then_some(t)
        }
        Gradient::Conical { center, angle } => {
            let turn =
                ((y - center.1).atan2(x - center.0) + angle.to_radians()) / std::f64::consts::TAU;
            Some(turn - turn.floor())
        }
    }
}

/// What a source picture gives at each point.
struct Sampler<'a> {
    picture: &'a Picture,
    image: Option<Pixels<'a>>,
}

/// The pixels a picture reads: a drawable's, or those of a pixmap that was freed.
enum Pixels<'a> {
    Drawable(&'a Image),
    Kept(Ref<'a, Image>),
}

impl std::ops::Deref for Pixels<'_> {
    type Target = Image;

    fn deref(&self) -> &Image {
        match self {
            Pixels::Drawable(image) => image,
            Pixels::Kept(image) => image,
        }
    }
}

impl Sampler<'_> {
    fn texel(&self, image: &Image, x: i32, y: i32) -> u32 {
        let side = |v: i32, n: i32| match self.picture.repeat {
            _ if v >= 0 && v < n => Some(v),
            1 => Some(v.rem_euclid(n)),
            2 => Some(v.clamp(0, n - 1)),
            3 => {
                let v = v.rem_euclid(2 * n);
                Some(if v < n { v } else { 2 * n - 1 - v })
            }
            _ => None,
        };
        match (side(x, image.w), side(y, image.h)) {
            (Some(x), Some(y)) => load(self.picture.format, image.get(x, y)),
            _ => 0,
        }
    }

    fn at(&self, x: i32, y: i32) -> u32 {
        let point = self.picture.transform.map(|m| {
            let (x, y) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
            let w = m[6] * x + m[7] * y + m[8];
            let w = if w == 0.0 { 1.0 } else { w };
            (
                (m[0] * x + m[1] * y + m[2]) / w,
                (m[3] * x + m[4] * y + m[5]) / w,
            )
        });
        match &self.picture.source {
            Source::Solid(c) => *c,
            Source::Gradient(g, stops) => {
                let (x, y) = point.unwrap_or((f64::from(x) + 0.5, f64::from(y) + 0.5));
                gradient_position(g, x, y)
                    .and_then(|t| wrap(t, self.picture.repeat))
                    .map_or(0, |t| gradient_color(stops, t))
            }
            _ => {
                let Some(image) = self.image.as_deref().filter(|i| i.w > 0 && i.h > 0) else {
                    return 0;
                };
                let Some((x, y)) = point else {
                    return self.texel(image, x, y);
                };
                if !self.picture.bilinear {
                    return self.texel(image, x.floor() as i32, y.floor() as i32);
                }
                let (x, y) = (x - 0.5, y - 0.5);
                let (left, top) = (x.floor() as i32, y.floor() as i32);
                let fx = ((x - x.floor()) * 255.0) as u32;
                let fy = ((y - y.floor()) * 255.0) as u32;
                let p = [
                    self.texel(image, left, top),
                    self.texel(image, left + 1, top),
                    self.texel(image, left, top + 1),
                    self.texel(image, left + 1, top + 1),
                ];
                let mut out = 0;
                for s in [0, 8, 16, 24] {
                    let c = |k: usize| (p[k] >> s) & 0xff;
                    let upper = mul(c(0), 255 - fx) + mul(c(1), fx);
                    let lower = mul(c(2), 255 - fx) + mul(c(3), fx);
                    out |= (mul(upper.min(255), 255 - fy) + mul(lower.min(255), fy)).min(255) << s;
                }
                out
            }
        }
    }

    /// The row as stored, when reading it is only a copy.
    fn row(&self, x: i32, y: i32, n: i32) -> Option<&[u32]> {
        let p = self.picture;
        let image = self.image.as_deref()?;
        (p.transform.is_none() && x >= 0 && y >= 0 && x + n <= image.w && y < image.h)
            .then(|| &image.row(y)[x as usize..(x + n) as usize])
    }
}

/// Coverage of a set of shapes over a box, built from horizontal spans of sub-rows.
struct Coverage {
    area: Rect,
    /// In 256ths of a pixel times `SUBROWS`.
    sum: Vec<u32>,
}

impl Coverage {
    fn span(&mut self, row: i32, left: f64, right: f64) {
        let width = f64::from(self.area.w);
        let (left, right) = (
            (left - f64::from(self.area.x)).clamp(0.0, width),
            (right - f64::from(self.area.x)).clamp(0.0, width),
        );
        if right <= left {
            return;
        }
        let start = row as usize * self.area.w as usize;
        let line = &mut self.sum[start..start + self.area.w as usize];
        let (first, last) = (left as usize, (right as usize).min(line.len() - 1));
        for (x, cell) in line.iter_mut().enumerate().take(last + 1).skip(first) {
            let covered = right.min(x as f64 + 1.0) - left.max(x as f64);
            *cell += (covered.max(0.0) * 256.0) as u32;
        }
    }

    /// Adds what is between `left` and `right` of each sub-row from `top` to `bottom`.
    fn add(&mut self, top: f64, bottom: f64, span: impl Fn(f64) -> Option<(f64, f64)>) {
        let first = ((top - f64::from(self.area.y)) * f64::from(SUBROWS)).floor() as i32;
        let last = ((bottom - f64::from(self.area.y)) * f64::from(SUBROWS)).ceil() as i32;
        for k in first.max(0)..last.min(self.area.h * SUBROWS) {
            let y = f64::from(self.area.y) + (f64::from(k) + 0.5) / f64::from(SUBROWS);
            if y >= top
                && y < bottom
                && let Some((left, right)) = span(y)
            {
                self.span(k / SUBROWS, left, right);
            }
        }
    }

    fn alpha(&self, x: i32, y: i32) -> u32 {
        let at = (y - self.area.y) as usize * self.area.w as usize + (x - self.area.x) as usize;
        (self.sum[at] * 255 / (256 * SUBROWS as u32)).min(255)
    }
}

/// The x of the line through two points at a height.
fn x_at(line: &render::Linefix, y: f64) -> f64 {
    let (x1, y1, x2, y2) = (
        fixed(line.p1.x),
        fixed(line.p1.y),
        fixed(line.p2.x),
        fixed(line.p2.y),
    );
    if y2 == y1 {
        x1
    } else {
        x1 + (x2 - x1) * (y - y1) / (y2 - y1)
    }
}

/// The span of a triangle at a height.
fn triangle_span(p: &[(f64, f64); 3], y: f64) -> Option<(f64, f64)> {
    let mut ends: Option<(f64, f64)> = None;
    for k in 0..3 {
        let (a, b) = (p[k], p[(k + 1) % 3]);
        if (a.1 <= y && y < b.1) || (b.1 <= y && y < a.1) {
            let x = a.0 + (b.0 - a.0) * (y - a.1) / (b.1 - a.1);
            ends = Some(ends.map_or((x, x), |(l, r)| (l.min(x), r.max(x))));
        }
    }
    ends
}

impl X11 {
    pub(super) fn extension_request(&mut self, i: usize, request: Request<'_>) -> Result {
        use Request as R;
        match request {
            R::ShmQueryVersion(_) => self.reply(
                i,
                &shm::QueryVersionReply {
                    shared_pixmaps: false,
                    sequence: 0,
                    length: 0,
                    major_version: 1,
                    minor_version: 1,
                    uid: 0,
                    gid: 0,
                    pixmap_format: 2,
                },
            ),
            R::ShmAttach(r) => {
                self.free_id(i, r.shmseg)?;
                let size = sysv::shm_size(r.shmid.into()).ok_or(Error(VALUE, r.shmid))?;
                let flags = if r.read_only { SHM_RDONLY } else { 0 };
                let address = sysv::shmat(r.shmid.into(), 0, flags);
                let address = u64::try_from(address).map_err(|_| Error(ACCESS, r.shmid))?;
                let segment = Segment {
                    address,
                    size,
                    read_only: r.read_only,
                };
                self.resources
                    .insert(r.shmseg, Resource::Segment(Rc::new(segment)));
            }
            R::ShmDetach(r) => {
                self.segment(r.shmseg)?;
                self.resources.remove(&r.shmseg);
            }
            R::ShmPutImage(r) => self.shm_put(i, &r)?,
            R::ShmGetImage(r) => {
                let segment = self.segment(r.shmseg)?;
                let area = Rect {
                    x: r.x.into(),
                    y: r.y.into(),
                    w: r.width.into(),
                    h: r.height.into(),
                };
                let visual = match self.resources.get(&r.drawable) {
                    Some(Resource::Window(w)) => w.visual,
                    _ => 0,
                };
                let mut piece = self.snapshot(r.drawable, area)?;
                piece.px.iter_mut().for_each(|p| *p &= r.plane_mask);
                let mut data = Vec::new();
                draw::to_wire(&piece, &mut data);
                let to = segment
                    .bytes(r.offset, data.len())
                    .filter(|_| !segment.read_only)
                    .ok_or(Error(ACCESS, r.shmseg))?;
                // SAFETY: inside the segment attached for writing.
                unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), to, data.len()) };
                self.reply(
                    i,
                    &shm::GetImageReply {
                        depth: piece.depth,
                        sequence: 0,
                        length: 0,
                        visual,
                        size: data.len() as u32,
                    },
                );
            }
            R::RenderQueryVersion(_) => self.reply(
                i,
                &render::QueryVersionReply {
                    sequence: 0,
                    length: 0,
                    major_version: 0,
                    minor_version: 11,
                },
            ),
            R::RenderQueryPictFormats(_) => self.query_formats(i),
            R::RenderCreatePicture(r) => {
                self.free_id(i, r.pid)?;
                let depth = self.image(r.drawable)?.depth;
                if !(ARGB32..=A1).contains(&r.format) {
                    return Err(Error(PICTFORMAT_ERROR, r.format));
                }
                if depth_of(r.format) != depth {
                    return Err(Error(MATCH, r.format));
                }
                let v = &r.value_list;
                let mut picture = Picture::new(Source::Drawable(r.drawable), r.format);
                picture.repeat = v.repeat.map_or(0, u32::from);
                picture.component_alpha = v.componentalpha.is_some_and(|c| c != 0);
                picture.clip_origin = (
                    v.clipxorigin.unwrap_or_default(),
                    v.clipyorigin.unwrap_or_default(),
                );
                if let Some(mask) = v.clipmask.filter(|&m| m != 0) {
                    picture.clip = Clip::Mask(Rc::new(self.image(mask)?.clone()));
                }
                self.resources
                    .insert(r.pid, Resource::Picture(Box::new(picture)));
            }
            R::RenderChangePicture(r) => {
                let v = &r.value_list;
                let mask = match v.clipmask {
                    None => None,
                    Some(0) => Some(Clip::None),
                    Some(m) => Some(Clip::Mask(Rc::new(self.image(m)?.clone()))),
                };
                let p = self.picture_mut(r.picture)?;
                if let Some(x) = v.repeat {
                    p.repeat = x.into();
                }
                if let Some(x) = v.componentalpha {
                    p.component_alpha = x != 0;
                }
                if let Some(x) = v.clipxorigin {
                    p.clip_origin.0 = x;
                }
                if let Some(x) = v.clipyorigin {
                    p.clip_origin.1 = x;
                }
                if let Some(m) = mask {
                    p.clip = m;
                }
            }
            R::RenderSetPictureClipRectangles(r) => {
                let p = self.picture_mut(r.picture)?;
                p.clip_origin = (r.clip_x_origin.into(), r.clip_y_origin.into());
                p.clip = Clip::Rects(
                    r.rectangles
                        .iter()
                        .map(|c| Rect {
                            x: c.x.into(),
                            y: c.y.into(),
                            w: c.width.into(),
                            h: c.height.into(),
                        })
                        .collect(),
                );
            }
            R::RenderSetPictureTransform(r) => {
                let t = &r.transform;
                let m = [
                    t.matrix11, t.matrix12, t.matrix13, t.matrix21, t.matrix22, t.matrix23,
                    t.matrix31, t.matrix32, t.matrix33,
                ]
                .map(fixed);
                let identity = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
                self.picture_mut(r.picture)?.transform = (m != identity).then_some(m);
            }
            R::RenderSetPictureFilter(r) => {
                let bilinear = matches!(&r.filter[..], b"bilinear" | b"good" | b"best");
                self.picture_mut(r.picture)?.bilinear = bilinear;
            }
            R::RenderQueryFilters(_) => {
                let filters = ["nearest", "bilinear", "fast", "good", "best"]
                    .iter()
                    .map(|n| xproto::Str {
                        name: n.as_bytes().to_vec(),
                    })
                    .collect();
                self.reply(
                    i,
                    &render::QueryFiltersReply {
                        sequence: 0,
                        length: 0,
                        aliases: Vec::new(),
                        filters,
                    },
                );
            }
            R::RenderFreePicture(r) => {
                self.picture_mut(r.picture)?;
                self.resources.remove(&r.picture);
            }
            R::RenderCreateSolidFill(r) => {
                self.new_source(i, r.picture, Source::Solid(premultiplied(&r.color)))?;
            }
            R::RenderCreateLinearGradient(r) => {
                let gradient = Gradient::Linear {
                    from: (fixed(r.p1.x), fixed(r.p1.y)),
                    to: (fixed(r.p2.x), fixed(r.p2.y)),
                };
                self.new_gradient(i, r.picture, gradient, &r.stops, &r.colors)?;
            }
            R::RenderCreateRadialGradient(r) => {
                let gradient = Gradient::Radial {
                    inner: (fixed(r.inner.x), fixed(r.inner.y), fixed(r.inner_radius)),
                    outer: (fixed(r.outer.x), fixed(r.outer.y), fixed(r.outer_radius)),
                };
                self.new_gradient(i, r.picture, gradient, &r.stops, &r.colors)?;
            }
            R::RenderCreateConicalGradient(r) => {
                let gradient = Gradient::Conical {
                    center: (fixed(r.center.x), fixed(r.center.y)),
                    angle: fixed(r.angle),
                };
                self.new_gradient(i, r.picture, gradient, &r.stops, &r.colors)?;
            }
            R::RenderComposite(r) => {
                let area = Rect {
                    x: r.dst_x.into(),
                    y: r.dst_y.into(),
                    w: r.width.into(),
                    h: r.height.into(),
                };
                let mask = (r.mask != 0).then_some((
                    r.mask,
                    i32::from(r.mask_x) - area.x,
                    i32::from(r.mask_y) - area.y,
                ));
                self.composite(
                    u8::from(r.op),
                    (
                        r.src,
                        i32::from(r.src_x) - area.x,
                        i32::from(r.src_y) - area.y,
                    ),
                    mask,
                    r.dst,
                    area,
                )?;
            }
            R::RenderFillRectangles(r) => {
                let color = premultiplied(&r.color);
                let op = u8::from(r.op);
                let rects: Vec<Rect> = r
                    .rects
                    .iter()
                    .map(|c| Rect {
                        x: c.x.into(),
                        y: c.y.into(),
                        w: c.width.into(),
                        h: c.height.into(),
                    })
                    .collect();
                self.draw_on(r.dst, &[], |_, image, p| {
                    let mut damage = Rect::default();
                    for r in rects {
                        let r = r.intersect(image.bounds());
                        if r.w <= 0 || r.h <= 0 {
                            continue;
                        }
                        damage = damage.union(r);
                        let plain = matches!(p.clip, Clip::None);
                        // Nothing of what is under stays.
                        let replace = op == 1 || (op == 3 && color >> 24 == 255);
                        for y in r.y..r.y + r.h {
                            let row = &mut image.row_mut(y)[r.x as usize..(r.x + r.w) as usize];
                            if plain && replace {
                                row.fill(store(p.format, color));
                                continue;
                            }
                            for (x, to) in (r.x..).zip(row) {
                                if p.allows(x, y) {
                                    let under = load(p.format, *to);
                                    *to = store(p.format, combine(op, color, None, false, under));
                                }
                            }
                        }
                    }
                    damage
                })?;
            }
            R::RenderTrapezoids(r) => {
                let Some(first) = r.traps.first() else {
                    return Ok(());
                };
                let origin = (fixed(first.left.p1.x), fixed(first.left.p1.y));
                let mut bounds: Option<[f64; 4]> = None;
                for t in r.traps.iter() {
                    let (top, bottom) = (fixed(t.top), fixed(t.bottom));
                    let xs = [
                        x_at(&t.left, top),
                        x_at(&t.left, bottom),
                        x_at(&t.right, top),
                        x_at(&t.right, bottom),
                    ];
                    let left = xs.iter().copied().fold(f64::MAX, f64::min);
                    let right = xs.iter().copied().fold(f64::MIN, f64::max);
                    let b = bounds.get_or_insert([left, top, right, bottom]);
                    *b = [
                        b[0].min(left),
                        b[1].min(top),
                        b[2].max(right),
                        b[3].max(bottom),
                    ];
                }
                let (op, src) = (u8::from(r.op), r.src);
                let offset = (r.src_x, r.src_y);
                self.shapes(op, src, offset, origin, r.dst, bounds, |c| {
                    for t in r.traps.iter() {
                        c.add(fixed(t.top), fixed(t.bottom), |y| {
                            Some((x_at(&t.left, y), x_at(&t.right, y)))
                        });
                    }
                })?;
            }
            R::RenderTriangles(r) => {
                let list: Vec<[render::Pointfix; 3]> =
                    r.triangles.iter().map(|t| [t.p1, t.p2, t.p3]).collect();
                self.triangles(u8::from(r.op), r.src, (r.src_x, r.src_y), r.dst, &list)?;
            }
            R::RenderTriStrip(r) => {
                let list: Vec<[render::Pointfix; 3]> =
                    r.points.windows(3).map(|w| [w[0], w[1], w[2]]).collect();
                self.triangles(u8::from(r.op), r.src, (r.src_x, r.src_y), r.dst, &list)?;
            }
            R::RenderTriFan(r) => {
                let list: Vec<[render::Pointfix; 3]> = match r.points.split_first() {
                    Some((&hub, rest)) => rest.windows(2).map(|w| [hub, w[0], w[1]]).collect(),
                    None => Vec::new(),
                };
                self.triangles(u8::from(r.op), r.src, (r.src_x, r.src_y), r.dst, &list)?;
            }
            R::RenderCreateGlyphSet(r) => {
                self.free_id(i, r.gsid)?;
                if !(ARGB32..=A1).contains(&r.format) {
                    return Err(Error(PICTFORMAT_ERROR, r.format));
                }
                let set = GlyphSet {
                    format: r.format,
                    glyphs: HashMap::new(),
                };
                self.resources
                    .insert(r.gsid, Resource::GlyphSet(Rc::new(RefCell::new(set))));
            }
            R::RenderReferenceGlyphSet(r) => {
                self.free_id(i, r.gsid)?;
                let set = self.glyph_set(r.existing)?;
                self.resources.insert(r.gsid, Resource::GlyphSet(set));
            }
            R::RenderFreeGlyphSet(r) => {
                self.glyph_set(r.glyphset)?;
                self.resources.remove(&r.glyphset);
            }
            R::RenderAddGlyphs(r) => {
                let set = self.glyph_set(r.glyphset)?;
                let mut set = set.borrow_mut();
                let format = set.format;
                let depth = depth_of(format);
                let mut at = 0;
                for (&id, info) in r.glyphids.iter().zip(r.glyphs.iter()) {
                    let (w, h) = (usize::from(info.width), usize::from(info.height));
                    let length = draw::stride(w, depth) * h;
                    let data = r.data.get(at..at + length).ok_or(Error(LENGTH, 0))?;
                    at += length.next_multiple_of(4);
                    let image = draw::from_wire(data, w, h, depth, 0).ok_or(Error(LENGTH, 0))?;
                    if set.glyphs.len() >= MAX_GLYPHS {
                        return Err(Error(ALLOC, 0));
                    }
                    let pixels = image.px.iter().map(|&p| load(format, p)).collect();
                    set.glyphs.insert(
                        id,
                        Glyph {
                            info: *info,
                            pixels,
                        },
                    );
                }
            }
            R::RenderFreeGlyphs(r) => {
                let set = self.glyph_set(r.glyphset)?;
                for id in r.glyphs.iter() {
                    set.borrow_mut().glyphs.remove(id);
                }
            }
            R::RenderCompositeGlyphs8(r) => self.composite_glyphs(
                u8::from(r.op),
                (r.src, r.src_x.into(), r.src_y.into()),
                r.dst,
                r.glyphset,
                &r.glyphcmds,
                1,
            )?,
            R::RenderCompositeGlyphs16(r) => self.composite_glyphs(
                u8::from(r.op),
                (r.src, r.src_x.into(), r.src_y.into()),
                r.dst,
                r.glyphset,
                &r.glyphcmds,
                2,
            )?,
            R::RenderCompositeGlyphs32(r) => self.composite_glyphs(
                u8::from(r.op),
                (r.src, r.src_x.into(), r.src_y.into()),
                r.dst,
                r.glyphset,
                &r.glyphcmds,
                4,
            )?,
            R::RenderCreateCursor(r) => {
                self.free_id(i, r.cid)?;
                let shape = {
                    let p = self.picture(r.source)?;
                    let sampler = self.sampler(p)?;
                    let Some(image) = sampler.image.as_deref() else {
                        return Err(Error(MATCH, r.source));
                    };
                    let (w, h) = (image.w.min(256), image.h.min(256));
                    let pixels = (0..h)
                        .flat_map(|y| (0..w).map(move |x| (x, y)))
                        .map(|(x, y)| sampler.at(x, y))
                        .collect();
                    Shape::Image {
                        w: w as u32,
                        h: h as u32,
                        hot: (r.x.into(), r.y.into()),
                        pixels,
                    }
                };
                self.resources
                    .insert(r.cid, Resource::Cursor(Rc::new(shape)));
            }
            R::RenderCreateAnimCursor(r) => {
                self.free_id(i, r.cid)?;
                // The first frame.
                let first = r.cursors.first().map(|c| c.cursor);
                let shape = match first.and_then(|c| self.resources.get(&c)) {
                    Some(Resource::Cursor(shape)) => shape.clone(),
                    _ => return Err(Error(CURSOR_ERROR, first.unwrap_or(0))),
                };
                self.resources.insert(r.cid, Resource::Cursor(shape));
            }
            _ => return Err(Error(IMPLEMENTATION, 0)),
        }
        Ok(())
    }

    // ───────────── MIT-SHM ─────────────

    fn segment(&self, id: u32) -> Result<Rc<Segment>> {
        match self.resources.get(&id) {
            Some(Resource::Segment(s)) => Ok(s.clone()),
            _ => Err(Error(SHM_ERROR, id)),
        }
    }

    fn shm_put(&mut self, i: usize, r: &shm::PutImageRequest) -> Result {
        let segment = self.segment(r.shmseg)?;
        let depth = self.image(r.drawable)?.depth;
        let (total_w, total_h) = (usize::from(r.total_width), usize::from(r.total_height));
        let (sx, sy) = (usize::from(r.src_x), usize::from(r.src_y));
        let (w, h) = (usize::from(r.src_width), usize::from(r.src_height));
        if sx + w > total_w || sy + h > total_h {
            return Err(Error(VALUE, 0));
        }
        // ZPixmap of the drawable's depth.
        if r.format != 2 || r.depth != depth {
            return Err(Error(MATCH, 0));
        }
        let stride = draw::stride(total_w, depth);
        let from = segment
            .bytes(r.offset, stride * total_h)
            .ok_or(Error(ACCESS, r.shmseg))?;
        // SAFETY: the rows asked for are inside the segment.
        let rows = unsafe { std::slice::from_raw_parts(from.add(sy * stride), h * stride) };
        let at = (i32::from(r.dst_x), i32::from(r.dst_y));
        let gc = self.gc(r.gc)?;
        let plain = depth >= 24
            && gc.depth == depth
            && gc.function == 3
            && gc.plane_mask == u32::MAX
            && matches!(gc.clip, Clip::None);
        if plain {
            // The path of video and games: rows of memory straight into the window.
            let image = self.image_mut(r.drawable)?;
            let area = Rect {
                x: at.0,
                y: at.1,
                w: w as i32,
                h: h as i32,
            }
            .intersect(image.bounds());
            for y in area.y..area.y + area.h {
                let row = (y - at.1) as usize * stride + (sx + (area.x - at.0) as usize) * 4;
                let out = &mut image.row_mut(y)[area.x as usize..(area.x + area.w) as usize];
                let bytes = &rows[row..row + out.len() * 4];
                for (to, from) in out.iter_mut().zip(bytes.as_chunks::<4>().0) {
                    *to = u32::from_le_bytes(*from);
                }
            }
            self.damage(r.drawable, area);
        } else {
            let all = draw::from_wire(rows, total_w, h, depth, 0).ok_or(Error(LENGTH, 0))?;
            let piece = all
                .crop(Rect {
                    x: sx as i32,
                    y: 0,
                    w: w as i32,
                    h: h as i32,
                })
                .ok_or(Error(ALLOC, 0))?;
            self.paint(r.drawable, r.gc, |p| p.blit(&piece, at.0, at.1))?;
        }
        if r.send_event {
            let event = shm::CompletionEvent {
                response_type: SHM_EVENT,
                sequence: 0,
                drawable: r.drawable,
                // PutImage.
                minor_event: 3,
                major_event: SHM,
                shmseg: r.shmseg,
                offset: r.offset,
            };
            self.event(i, event.into());
        }
        Ok(())
    }

    // ───────────── pictures ─────────────

    fn query_formats(&mut self, i: usize) {
        let format = |id, depth, shifts: [u16; 4], masks: [u16; 4]| render::Pictforminfo {
            id,
            type_: render::PictType::DIRECT,
            depth,
            direct: render::Directformat {
                red_shift: shifts[0],
                red_mask: masks[0],
                green_shift: shifts[1],
                green_mask: masks[1],
                blue_shift: shifts[2],
                blue_mask: masks[2],
                alpha_shift: shifts[3],
                alpha_mask: masks[3],
            },
            colormap: 0,
        };
        let formats = vec![
            format(ARGB32, 32, [16, 8, 0, 24], [255; 4]),
            format(RGB24, 24, [16, 8, 0, 0], [255, 255, 255, 0]),
            format(A8, 8, [0; 4], [0, 0, 0, 255]),
            format(A1, 1, [0; 4], [0, 0, 0, 1]),
        ];
        let depth = |depth, visuals| render::Pictdepth { depth, visuals };
        let visual = |visual, format| vec![render::Pictvisual { visual, format }];
        let screens = vec![render::Pictscreen {
            fallback: RGB24,
            depths: vec![
                depth(24, visual(VISUAL, RGB24)),
                depth(32, visual(VISUAL_ARGB, ARGB32)),
                depth(1, Vec::new()),
                depth(8, Vec::new()),
            ],
        }];
        self.reply(
            i,
            &render::QueryPictFormatsReply {
                sequence: 0,
                length: 0,
                num_depths: 4,
                num_visuals: 2,
                formats,
                screens,
                subpixels: vec![render::SubPixel::UNKNOWN],
            },
        );
    }

    /// Gives a picture a clip of rectangles (none: no clip).
    pub(super) fn set_picture_clip(
        &mut self,
        id: u32,
        origin: (i32, i32),
        rects: Option<Vec<Rect>>,
    ) -> Result {
        let p = self.picture_mut(id)?;
        p.clip_origin = origin;
        p.clip = rects.map_or(Clip::None, Clip::Rects);
        Ok(())
    }

    pub(super) fn picture(&self, id: u32) -> Result<&Picture> {
        match self.resources.get(&id) {
            Some(Resource::Picture(p)) => Ok(p),
            _ => Err(Error(PICTURE_ERROR, id)),
        }
    }

    fn picture_mut(&mut self, id: u32) -> Result<&mut Picture> {
        match self.resources.get_mut(&id) {
            Some(Resource::Picture(p)) => Ok(p),
            _ => Err(Error(PICTURE_ERROR, id)),
        }
    }

    fn glyph_set(&self, id: u32) -> Result<Rc<RefCell<GlyphSet>>> {
        match self.resources.get(&id) {
            Some(Resource::GlyphSet(s)) => Ok(s.clone()),
            _ => Err(Error(GLYPHSET_ERROR, id)),
        }
    }

    fn new_source(&mut self, i: usize, id: u32, source: Source) -> Result {
        self.free_id(i, id)?;
        let picture = Picture::new(source, ARGB32);
        self.resources
            .insert(id, Resource::Picture(Box::new(picture)));
        Ok(())
    }

    fn new_gradient(
        &mut self,
        i: usize,
        id: u32,
        gradient: Gradient,
        stops: &[i32],
        colors: &[render::Color],
    ) -> Result {
        if stops.is_empty() || stops.len() != colors.len() {
            return Err(Error(VALUE, 0));
        }
        let stops = stops
            .iter()
            .zip(colors)
            .map(|(&at, c)| Stop {
                at: fixed(at),
                color: [c.red, c.green, c.blue, c.alpha].map(|v| f64::from(v) / 65535.0),
            })
            .collect();
        self.new_source(i, id, Source::Gradient(gradient, stops))
    }

    /// A pixmap is being freed: the pictures over it keep its pixels.
    pub(super) fn keep_for_pictures(&mut self, id: u32, image: Image) {
        let shared = Rc::new(RefCell::new(image));
        for r in self.resources.values_mut() {
            if let Resource::Picture(p) = r
                && matches!(p.source, Source::Drawable(d) if d == id)
            {
                p.source = Source::Kept(shared.clone());
            }
        }
    }

    fn sampler<'a>(&'a self, picture: &'a Picture) -> Result<Sampler<'a>> {
        let image = match &picture.source {
            Source::Drawable(id) => Some(Pixels::Drawable(self.image(*id)?)),
            Source::Kept(image) => Some(Pixels::Kept(image.borrow())),
            _ => None,
        };
        Ok(Sampler { picture, image })
    }

    /// Runs `f` with the destination's pixels taken out, so that the pictures in `reads`
    /// can be read while it is written; marks the area `f` returns as changed.
    fn draw_on(
        &mut self,
        dst: u32,
        reads: &[u32],
        f: impl FnOnce(&X11, &mut Image, &Picture) -> Rect,
    ) -> Result {
        let Some(Resource::Picture(picture)) = self.resources.remove(&dst) else {
            return Err(Error(PICTURE_ERROR, dst));
        };
        // A source that is the destination reads what was there before.
        let again = |target: &Source| {
            reads.iter().any(|&id| {
                id == dst
                    || self.picture(id).is_ok_and(|p| match (&p.source, target) {
                        (Source::Drawable(a), Source::Drawable(b)) => a == b,
                        (Source::Kept(a), Source::Kept(b)) => Rc::ptr_eq(a, b),
                        _ => false,
                    })
            })
        };
        let again = again(&picture.source);
        let empty = |depth| Image {
            w: 0,
            h: 0,
            depth,
            px: Vec::new(),
        };
        let take = |slot: &mut Image| {
            let depth = slot.depth;
            let image = std::mem::replace(slot, empty(depth));
            if again {
                *slot = image.clone();
            }
            image
        };
        let result = match &picture.source {
            &Source::Drawable(id) => match self.image_mut(id).map(take) {
                Ok(mut image) => {
                    let damage = f(self, &mut image, &picture);
                    if let Ok(slot) = self.image_mut(id) {
                        *slot = image;
                    }
                    self.damage(id, damage);
                    Ok(())
                }
                Err(e) => Err(e),
            },
            Source::Kept(shared) => {
                let shared = shared.clone();
                let mut image = take(&mut shared.borrow_mut());
                f(self, &mut image, &picture);
                *shared.borrow_mut() = image;
                Ok(())
            }
            _ => Err(Error(MATCH, dst)),
        };
        self.resources.insert(dst, Resource::Picture(picture));
        result
    }

    /// `src` (with its offset from the destination) through `mask` onto `area` of `dst`.
    fn composite(
        &mut self,
        op: u8,
        src: (u32, i32, i32),
        mask: Option<(u32, i32, i32)>,
        dst: u32,
        area: Rect,
    ) -> Result {
        // The destination as a source too is legal: it must be there to be found.
        self.sampler(self.picture(src.0)?)?;
        if let Some(m) = mask {
            self.sampler(self.picture(m.0)?)?;
        }
        let reads = [src.0, mask.map_or(src.0, |m| m.0)];
        self.draw_on(dst, &reads, |x, image, target| {
            let area = area.intersect(image.bounds());
            if area.w <= 0 || area.h <= 0 {
                return Rect::default();
            }
            let open = |id: u32| {
                let picture = if id == dst {
                    target
                } else {
                    x.picture(id).ok()?
                };
                x.sampler(picture).ok()
            };
            let Some(source) = open(src.0) else {
                return Rect::default();
            };
            let mask = mask.map(|m| (open(m.0), m.1, m.2));
            let component = mask
                .as_ref()
                .and_then(|m| m.0.as_ref())
                .is_some_and(|m| m.picture.component_alpha);
            let plain = matches!(target.clip, Clip::None);
            for y in area.y..area.y + area.h {
                let row = &mut image.row_mut(y)[area.x as usize..(area.x + area.w) as usize];
                // Whole rows of a window or pixmap, without a mask: the common copies.
                if plain
                    && mask.is_none()
                    && (op == 1 || op == 3)
                    && let Some(from) = source.row(area.x + src.1, y + src.2, area.w)
                {
                    let (format, onto) = (source.picture.format, target.format);
                    if op == 1 || format == RGB24 {
                        if format == onto {
                            row.copy_from_slice(from);
                        } else {
                            for (to, &p) in row.iter_mut().zip(from) {
                                *to = store(onto, load(format, p));
                            }
                        }
                    } else {
                        for (to, &p) in row.iter_mut().zip(from) {
                            *to = store(onto, over(load(format, p), load(onto, *to)));
                        }
                    }
                    continue;
                }
                for (dx, to) in (area.x..).zip(row) {
                    if !plain && !target.allows(dx, y) {
                        continue;
                    }
                    let s = source.at(dx + src.1, y + src.2);
                    let m = mask
                        .as_ref()
                        .map(|m| m.0.as_ref().map_or(0, |p| p.at(dx + m.1, y + m.2)));
                    let under = load(target.format, *to);
                    let out = match (op, m) {
                        (3, None) => over(s, under),
                        (3, Some(m)) if !component => over(masked(s, m), under),
                        _ => combine(op, s, m, component, under),
                    };
                    *to = store(target.format, out);
                }
            }
            area
        })
    }

    /// Composites `src` through the antialiased coverage of shapes.
    #[allow(clippy::too_many_arguments)]
    fn shapes(
        &mut self,
        op: u8,
        src: u32,
        offset: (i16, i16),
        origin: (f64, f64),
        dst: u32,
        bounds: Option<[f64; 4]>,
        fill: impl FnOnce(&mut Coverage),
    ) -> Result {
        let Some([left, top, right, bottom]) = bounds else {
            return Ok(());
        };
        self.sampler(self.picture(src)?)?;
        // The first point of the first shape takes the source's (src_x, src_y).
        let shift = (
            i32::from(offset.0) - origin.0.floor() as i32,
            i32::from(offset.1) - origin.1.floor() as i32,
        );
        self.draw_on(dst, &[src], |x, image, target| {
            let edge = |v: f64| v.clamp(-32768.0, 32768.0);
            let (x0, y0) = (edge(left).floor() as i32, edge(top).floor() as i32);
            let area = Rect {
                x: x0,
                y: y0,
                w: edge(right).ceil() as i32 - x0,
                h: edge(bottom).ceil() as i32 - y0,
            }
            .intersect(image.bounds());
            if area.w <= 0 || area.h <= 0 {
                return Rect::default();
            }
            let from = if src == dst {
                Ok(target)
            } else {
                x.picture(src)
            };
            let Ok(source) = from.and_then(|p| x.sampler(p)) else {
                return Rect::default();
            };
            let mut coverage = Coverage {
                area,
                sum: vec![0; area.w as usize * area.h as usize],
            };
            fill(&mut coverage);
            for y in area.y..area.y + area.h {
                let row = &mut image.row_mut(y)[area.x as usize..(area.x + area.w) as usize];
                for (dx, to) in (area.x..).zip(row) {
                    let a = coverage.alpha(dx, y);
                    // Operators that clear act on the whole box, as with a mask.
                    if (a == 0 && matches!(op, 2..=4 | 8 | 9 | 11..=13)) || !target.allows(dx, y) {
                        continue;
                    }
                    let s = source.at(dx + shift.0, y + shift.1);
                    let under = load(target.format, *to);
                    let out = if op == 3 {
                        over(masked(s, a << 24), under)
                    } else {
                        combine(op, s, Some(a << 24), false, under)
                    };
                    *to = store(target.format, out);
                }
            }
            area
        })
    }

    fn triangles(
        &mut self,
        op: u8,
        src: u32,
        offset: (i16, i16),
        dst: u32,
        list: &[[render::Pointfix; 3]],
    ) -> Result {
        let Some(first) = list.first() else {
            return Ok(());
        };
        let origin = (fixed(first[0].x), fixed(first[0].y));
        let list: Vec<[(f64, f64); 3]> = list
            .iter()
            .map(|t| t.map(|p| (fixed(p.x), fixed(p.y))))
            .collect();
        let mut bounds = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
        for &(x, y) in list.iter().flatten() {
            bounds = [
                bounds[0].min(x),
                bounds[1].min(y),
                bounds[2].max(x),
                bounds[3].max(y),
            ];
        }
        self.shapes(op, src, offset, origin, dst, Some(bounds), |c| {
            for t in &list {
                let top = t.iter().map(|p| p.1).fold(f64::MAX, f64::min);
                let bottom = t.iter().map(|p| p.1).fold(f64::MIN, f64::max);
                c.add(top, bottom, |y| triangle_span(t, y));
            }
        })
    }

    fn composite_glyphs(
        &mut self,
        op: u8,
        src: (u32, i32, i32),
        dst: u32,
        set: u32,
        commands: &[u8],
        id_size: usize,
    ) -> Result {
        self.sampler(self.picture(src.0)?)?;
        let mut set = self.glyph_set(set)?;
        // Each glyph with its set and where it goes.
        let mut placed: Vec<(Rc<RefCell<GlyphSet>>, u32, i32, i32)> = Vec::new();
        let (mut pen_x, mut pen_y) = (0i32, 0i32);
        let mut first = None;
        let mut at = 0;
        while at + 8 <= commands.len() {
            let n = commands[at];
            let delta = |k: usize| i32::from(i16::from_le_bytes([commands[k], commands[k + 1]]));
            if n == 255 {
                let Some(id) = commands.get(at + 8..at + 12) else {
                    break;
                };
                set = self.glyph_set(u32::from_le_bytes([id[0], id[1], id[2], id[3]]))?;
                at += 12;
                continue;
            }
            pen_x = pen_x.saturating_add(delta(at + 4));
            pen_y = pen_y.saturating_add(delta(at + 6));
            first.get_or_insert((pen_x, pen_y));
            let length = usize::from(n) * id_size;
            let Some(ids) = commands.get(at + 8..at + 8 + length) else {
                break;
            };
            for id in ids.chunks_exact(id_size) {
                let id = id.iter().rev().fold(0u32, |v, &b| v << 8 | u32::from(b));
                if let Some(g) = set.borrow().glyphs.get(&id) {
                    placed.push((
                        set.clone(),
                        id,
                        pen_x.saturating_sub(g.info.x.into()),
                        pen_y.saturating_sub(g.info.y.into()),
                    ));
                    pen_x = pen_x.saturating_add(g.info.x_off.into());
                    pen_y = pen_y.saturating_add(g.info.y_off.into());
                }
            }
            at += 8 + length.next_multiple_of(4);
        }
        let first = first.unwrap_or_default();
        let shift = (src.1 - first.0, src.2 - first.1);
        let source_id = src.0;
        self.draw_on(dst, &[source_id], |x, image, target| {
            let from = if source_id == dst {
                Ok(target)
            } else {
                x.picture(source_id)
            };
            let Ok(source) = from.and_then(|p| x.sampler(p)) else {
                return Rect::default();
            };
            let solid = match source.picture.source {
                Source::Solid(c) => Some(c),
                Source::Drawable(_) | Source::Kept(_) => source
                    .image
                    .as_deref()
                    .filter(|i| i.w == 1 && i.h == 1 && source.picture.repeat != 0)
                    .map(|i| load(source.picture.format, i.px[0])),
                Source::Gradient(..) => None,
            };
            let mut damage = Rect::default();
            for (set, id, gx, gy) in &placed {
                let set = set.borrow();
                let Some(g) = set.glyphs.get(id) else {
                    continue;
                };
                let (gw, gh) = (i32::from(g.info.width), i32::from(g.info.height));
                let area = Rect {
                    x: *gx,
                    y: *gy,
                    w: gw,
                    h: gh,
                }
                .intersect(image.bounds());
                if area.w <= 0 || area.h <= 0 {
                    continue;
                }
                damage = damage.union(area);
                let component = set.format == ARGB32;
                for y in area.y..area.y + area.h {
                    let from =
                        &g.pixels[((y - gy) * gw + area.x - gx) as usize..][..area.w as usize];
                    let row = &mut image.row_mut(y)[area.x as usize..(area.x + area.w) as usize];
                    for ((dx, to), &m) in (area.x..).zip(row).zip(from) {
                        if m == 0 && op == 3 {
                            continue;
                        }
                        if !target.allows(dx, y) {
                            continue;
                        }
                        let s = solid.unwrap_or_else(|| source.at(dx + shift.0, y + shift.1));
                        let under = load(target.format, *to);
                        let out = if op == 3 && !component {
                            over(masked(s, m), under)
                        } else {
                            combine(op, s, Some(m), component, under)
                        };
                        *to = store(target.format, out);
                    }
                }
            }
            damage
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operators_on_premultiplied_pixels() {
        let red_half = 0x8080_0000;
        let blue = 0xff00_00ff;
        assert_eq!(over(red_half, blue), 0xff80_007f);
        assert_eq!(
            combine(3, red_half, None, false, blue),
            over(red_half, blue)
        );
        assert_eq!(combine(1, red_half, None, false, blue), red_half);
        assert_eq!(combine(0, red_half, None, false, blue), 0);
        assert_eq!(combine(1, blue, Some(0x8000_0000), false, 0), 0x8000_0080);
        assert_eq!(combine(12, blue, None, false, blue), blue);
    }

    #[test]
    fn coverage_of_a_half_pixel() {
        let area = Rect {
            x: 0,
            y: 0,
            w: 2,
            h: 1,
        };
        let mut c = Coverage {
            area,
            sum: vec![0; 2],
        };
        c.add(0.0, 1.0, |_| Some((0.0, 1.5)));
        assert_eq!((c.alpha(0, 0), c.alpha(1, 0)), (255, 127));
    }
}
