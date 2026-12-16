//! The SHAPE extension: windows that are not rectangles. Each window may have a bounding
//! region (what of it exists), a clip region (where its content shows) and an input region
//! (where it takes the pointer), all in its own coordinates.

use super::region::Region;
use super::requests::reply;
use super::*;
use x11rb_protocol::protocol::shape;

pub const SHAPE: u8 = 133;
pub const SHAPE_EVENT: u8 = 64;

pub const BOUNDING: usize = 0;
pub const CLIP: usize = 1;
pub const INPUT: usize = 2;

impl Win {
    /// The region of a window that was given none.
    fn whole(&self, kind: usize) -> Region {
        let b = if kind == CLIP { 0 } else { self.border };
        Region::rect(Rect {
            x: -b,
            y: -b,
            w: self.w + 2 * b,
            h: self.h + 2 * b,
        })
    }

    pub(super) fn region(&self, kind: usize) -> Region {
        self.shape[kind].clone().unwrap_or_else(|| self.whole(kind))
    }

    /// Where the content of the window and its children show, if not everywhere.
    pub(super) fn visible(&self) -> Option<Region> {
        match (&self.shape[BOUNDING], &self.shape[CLIP]) {
            (None, None) => None,
            (Some(b), None) => Some(b.clone()),
            (None, Some(c)) => Some(c.clone()),
            (Some(b), Some(c)) => Some(b.intersect(c)),
        }
    }

    /// Whether a point of the window (its border included) takes the pointer.
    pub(super) fn takes_input(&self, x: i32, y: i32) -> bool {
        [BOUNDING, INPUT]
            .iter()
            .all(|&k| self.shape[k].as_ref().is_none_or(|r| r.contains(x, y)))
    }
}

fn rects(list: &[xproto::Rectangle]) -> Region {
    Region::new(list.iter().map(|r| Rect {
        x: r.x.into(),
        y: r.y.into(),
        w: r.width.into(),
        h: r.height.into(),
    }))
}

/// Rectangles as the protocol writes them.
pub(super) fn wire_rects(region: &Region) -> Vec<xproto::Rectangle> {
    let short = |v: i32| v.clamp(i16::MIN.into(), i16::MAX.into()) as i16;
    region
        .rects()
        .iter()
        .map(|r| xproto::Rectangle {
            x: short(r.x),
            y: short(r.y),
            width: r.w.clamp(0, u16::MAX.into()) as u16,
            height: r.h.clamp(0, u16::MAX.into()) as u16,
        })
        .collect()
}

fn kind(k: shape::SK) -> Result<usize> {
    let k = u8::from(k);
    if usize::from(k) <= INPUT {
        Ok(k.into())
    } else {
        Err(Error(VALUE, k.into()))
    }
}

impl X11 {
    pub(super) fn shape_request(&mut self, i: usize, request: Request<'_>) -> Result {
        use Request as R;
        match request {
            R::ShapeQueryVersion(_) => reply!(
                self,
                i,
                shape::QueryVersionReply {
                    major_version: 1,
                    minor_version: 1,
                }
            ),
            R::ShapeRectangles(r) => {
                let region = rects(&r.rectangles).offset(r.x_offset.into(), r.y_offset.into());
                self.combine_shape(
                    r.destination_window,
                    kind(r.destination_kind)?,
                    r.operation,
                    Some(region),
                )?;
            }
            R::ShapeMask(r) => {
                let region = match r.source_bitmap {
                    0 => None,
                    bitmap => Some(
                        self.bitmap_region(bitmap)?
                            .offset(r.x_offset.into(), r.y_offset.into()),
                    ),
                };
                self.combine_shape(
                    r.destination_window,
                    kind(r.destination_kind)?,
                    r.operation,
                    region,
                )?;
            }
            R::ShapeCombine(r) => {
                let region = self
                    .need_window(r.source_window)?
                    .region(kind(r.source_kind)?)
                    .offset(r.x_offset.into(), r.y_offset.into());
                self.combine_shape(
                    r.destination_window,
                    kind(r.destination_kind)?,
                    r.operation,
                    Some(region),
                )?;
            }
            R::ShapeOffset(r) => {
                let k = kind(r.destination_kind)?;
                let moved = self.need_window(r.destination_window)?.shape[k]
                    .as_ref()
                    .map(|s| s.offset(r.x_offset.into(), r.y_offset.into()));
                if moved.is_some() {
                    self.set_shape(r.destination_window, k, moved)?;
                }
            }
            R::ShapeQueryExtents(r) => {
                let w = self.need_window(r.destination_window)?;
                let (b, c) = (w.region(BOUNDING).extents(), w.region(CLIP).extents());
                let (bounding_shaped, clip_shaped) =
                    (w.shape[BOUNDING].is_some(), w.shape[CLIP].is_some());
                reply!(
                    self,
                    i,
                    shape::QueryExtentsReply {
                        bounding_shaped,
                        clip_shaped,
                        bounding_shape_extents_x: b.x as i16,
                        bounding_shape_extents_y: b.y as i16,
                        bounding_shape_extents_width: b.w as u16,
                        bounding_shape_extents_height: b.h as u16,
                        clip_shape_extents_x: c.x as i16,
                        clip_shape_extents_y: c.y as i16,
                        clip_shape_extents_width: c.w as u16,
                        clip_shape_extents_height: c.h as u16,
                    }
                );
            }
            R::ShapeSelectInput(r) => {
                self.need_window(r.destination_window)?;
                if let Some(w) = self.window_mut(r.destination_window) {
                    w.shape_watchers.retain(|&c| c != i);
                    if r.enable {
                        w.shape_watchers.push(i);
                    }
                }
            }
            R::ShapeInputSelected(r) => {
                let enabled = self
                    .need_window(r.destination_window)?
                    .shape_watchers
                    .contains(&i);
                reply!(self, i, shape::InputSelectedReply { enabled });
            }
            R::ShapeGetRectangles(r) => {
                let region = self.need_window(r.window)?.region(kind(r.source_kind)?);
                reply!(
                    self,
                    i,
                    shape::GetRectanglesReply {
                        ordering: xproto::ClipOrdering::UNSORTED,
                        rectangles: wire_rects(&region),
                    }
                );
            }
            _ => return Err(Error(IMPLEMENTATION, 0)),
        }
        Ok(())
    }

    /// The pixels set in a pixmap of depth 1.
    pub(super) fn bitmap_region(&self, pixmap: u32) -> Result<Region> {
        let img = self.image(pixmap)?;
        if img.depth != 1 {
            return Err(Error(MATCH, pixmap));
        }
        Ok(Region::from_bitmap(img.w, img.h, |x, y| {
            img.px[(y * img.w + x) as usize] & 1 != 0
        }))
    }

    fn combine_shape(
        &mut self,
        window: u32,
        k: usize,
        operation: shape::SO,
        source: Option<Region>,
    ) -> Result {
        let w = self.need_window(window)?;
        let region = match (u8::from(operation), source) {
            (0, source) => source,
            (op, source) => {
                let have = w.region(k);
                let source = source.unwrap_or_else(|| w.whole(k));
                Some(match op {
                    1 => have.union(&source),
                    2 => have.intersect(&source),
                    3 => have.subtract(&source),
                    4 => source.subtract(&have),
                    _ => return Err(Error(VALUE, op.into())),
                })
            }
        };
        self.set_shape(window, k, region)
    }

    /// Gives a window a region (none: all of it), shows it and tells who asked.
    pub(super) fn set_shape(&mut self, window: u32, k: usize, region: Option<Region>) -> Result {
        // The screen keeps its shape.
        if window == ROOT {
            return Ok(());
        }
        let Some(w) = self.window_mut(window) else {
            return Err(Error(WINDOW, window));
        };
        w.shape[k] = region;
        let parent = w.parent;
        let shaped = w.shape[k].is_some();
        let extents = w.region(k).extents();
        let watchers = w.shape_watchers.clone();
        // The window itself, or what it left uncovered.
        self.damage_all(window);
        if parent != ROOT || self.desktop {
            self.damage_all(parent);
        }
        let event = shape::NotifyEvent {
            response_type: SHAPE_EVENT,
            shape_kind: (k as u8).into(),
            sequence: 0,
            affected_window: window,
            extents_x: extents.x as i16,
            extents_y: extents.y as i16,
            extents_width: extents.w as u16,
            extents_height: extents.h as u16,
            server_time: self.now(),
            shaped,
        };
        for i in watchers {
            self.event(i, event.into());
        }
        Ok(())
    }
}
