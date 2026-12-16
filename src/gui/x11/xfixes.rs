//! The XFIXES extension: regions, notices of who owns a selection and of the cursor, hiding the
//! cursor and barriers the pointer does not cross.

use super::region::Region;
use super::requests::reply;
use super::shape::{BOUNDING, CLIP, wire_rects};
use super::*;
use x11rb_protocol::protocol::xfixes;

pub const XFIXES: u8 = 134;
pub const XFIXES_EVENT: u8 = 70;
pub const XFIXES_ERROR: u8 = 152;

/// Why a selection changed owner.
pub const SET_OWNER: u8 = 0;
pub const OWNER_DESTROYED: u8 = 1;
pub const OWNER_CLOSED: u8 = 2;

/// Directions a barrier lets the pointer through.
const POSITIVE_X: u32 = 1;
const POSITIVE_Y: u32 = 2;
const NEGATIVE_X: u32 = 4;
const NEGATIVE_Y: u32 = 8;

/// A horizontal or vertical line the pointer does not cross.
#[derive(Clone, Copy)]
pub struct Barrier {
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
    allowed: u32,
}

impl Barrier {
    /// Where a move from `from` to `to` ends.
    fn stop(&self, from: (i32, i32), mut to: (i32, i32)) -> (i32, i32) {
        let between = |v: i32, a: i32, b: i32| v >= a.min(b) && v <= a.max(b);
        if self.x1 == self.x2 && between(to.1, self.y1, self.y2) {
            if from.0 < self.x1 && to.0 >= self.x1 && self.allowed & POSITIVE_X == 0 {
                to.0 = self.x1 - 1;
            } else if from.0 >= self.x1 && to.0 < self.x1 && self.allowed & NEGATIVE_X == 0 {
                to.0 = self.x1;
            }
        }
        if self.y1 == self.y2 && between(to.0, self.x1, self.x2) {
            if from.1 < self.y1 && to.1 >= self.y1 && self.allowed & POSITIVE_Y == 0 {
                to.1 = self.y1 - 1;
            } else if from.1 >= self.y1 && to.1 < self.y1 && self.allowed & NEGATIVE_Y == 0 {
                to.1 = self.y1;
            }
        }
        to
    }
}

/// Who asked to be told of the owners of a selection.
struct Watch {
    client: usize,
    window: u32,
    selection: u32,
    mask: u32,
}

#[derive(Default)]
pub struct State {
    selections: Vec<Watch>,
    /// (client, window) told when the cursor changes.
    cursors: Vec<(usize, u32)>,
    /// Clients hiding the cursor, once for each time they asked.
    pub(super) hidden: Vec<usize>,
    pub(super) barriers: HashMap<u32, (usize, Barrier)>,
    names: HashMap<u32, u32>,
    disconnect: HashMap<usize, u32>,
    /// The cursor shown: its number, which grows as it changes, and its resource.
    serial: u32,
    shown: u32,
}

impl State {
    pub(super) fn forget_client(&mut self, client: usize, mine: impl Fn(u32) -> bool) {
        self.selections.retain(|w| w.client != client);
        self.cursors.retain(|c| c.0 != client);
        self.hidden.retain(|&c| c != client);
        self.barriers.retain(|_, b| b.0 != client);
        self.names.retain(|&id, _| !mine(id));
        self.disconnect.remove(&client);
    }

    pub(super) fn forget_window(&mut self, window: u32) {
        self.selections.retain(|w| w.window != window);
        self.cursors.retain(|c| c.1 != window);
    }

    /// Where the barriers let a move of the pointer end.
    pub(super) fn barred(&self, from: (i32, i32), to: (i32, i32)) -> (i32, i32) {
        self.barriers.values().fold(to, |to, b| b.1.stop(from, to))
    }
}

/// The arrow given for the cursors of Windows, which have no image here.
fn arrow() -> (u16, u16, Vec<u32>) {
    const ROWS: [&str; 12] = [
        "#.......", "##......", "#o#.....", "#oo#....", "#ooo#...", "#oooo#..", "#ooooo#.",
        "#oooooo#", "#ooo####", "#o#o#...", "##.#o#..", "....##..",
    ];
    let pixels = ROWS
        .iter()
        .flat_map(|r| r.bytes())
        .map(|b| match b {
            b'#' => 0xff00_0000,
            b'o' => 0xffff_ffff,
            _ => 0,
        })
        .collect();
    (8, 12, pixels)
}

fn area(r: xproto::Rectangle) -> Rect {
    Rect {
        x: r.x.into(),
        y: r.y.into(),
        w: r.width.into(),
        h: r.height.into(),
    }
}

impl X11 {
    fn x_region(&self, id: u32) -> Result<&Region> {
        match self.resources.get(&id) {
            Some(Resource::Region(r)) => Ok(r),
            _ => Err(Error(XFIXES_ERROR, id)),
        }
    }

    fn new_region(&mut self, i: usize, id: u32, region: Region) -> Result {
        self.free_id(i, id)?;
        self.resources.insert(id, Resource::Region(region));
        Ok(())
    }

    fn put_region(&mut self, id: u32, region: Region) -> Result {
        self.x_region(id)?;
        self.resources.insert(id, Resource::Region(region));
        Ok(())
    }

    /// Tells who asked that a selection has another owner.
    pub(super) fn selection_changed(&mut self, selection: u32, owner: u32, time: u32, why: u8) {
        let told: Vec<(usize, u32)> = self
            .fixes
            .selections
            .iter()
            .filter(|w| w.selection == selection && w.mask & (1 << why) != 0)
            .map(|w| (w.client, w.window))
            .collect();
        for (client, window) in told {
            let event = xfixes::SelectionNotifyEvent {
                response_type: XFIXES_EVENT,
                subtype: why.into(),
                sequence: 0,
                window,
                owner,
                selection,
                timestamp: self.now(),
                selection_timestamp: time,
            };
            self.event(client, event.into());
        }
    }

    /// The pointer shows another cursor.
    pub(super) fn cursor_shown(&mut self, cursor: u32) {
        if self.fixes.shown == cursor && self.fixes.serial != 0 {
            return;
        }
        self.fixes.shown = cursor;
        self.fixes.serial += 1;
        let name = self.fixes.names.get(&cursor).copied().unwrap_or(0);
        for (client, window) in self.fixes.cursors.clone() {
            let event = xfixes::CursorNotifyEvent {
                response_type: XFIXES_EVENT + 1,
                subtype: xfixes::CursorNotify::DISPLAY_CURSOR,
                sequence: 0,
                window,
                cursor_serial: self.fixes.serial,
                timestamp: self.now(),
                name,
            };
            self.event(client, event.into());
        }
    }

    /// The image of the cursor shown, and its hot spot.
    fn cursor_image(&self) -> (u16, u16, u16, u16, Vec<u32>) {
        match self.resources.get(&self.fixes.shown) {
            Some(Resource::Cursor(shape)) => match &**shape {
                input::Shape::Image { w, h, hot, pixels } => (
                    *w as u16,
                    *h as u16,
                    hot.0 as u16,
                    hot.1 as u16,
                    pixels.clone(),
                ),
                input::Shape::System(_) => {
                    let (w, h, pixels) = arrow();
                    (w, h, 0, 0, pixels)
                }
            },
            _ => {
                let (w, h, pixels) = arrow();
                (w, h, 0, 0, pixels)
            }
        }
    }

    /// Gives the cursor `destination` the image of `source`.
    fn change_cursor(&mut self, source: u32, destination: &[u32]) -> Result {
        let Some(Resource::Cursor(shape)) = self.resources.get(&source) else {
            return Err(Error(CURSOR_ERROR, source));
        };
        let shape = shape.clone();
        for &d in destination {
            if let Some(Resource::Cursor(old)) = self.resources.get_mut(&d) {
                *old = shape.clone();
            }
        }
        self.cursor_changed();
        Ok(())
    }

    pub(super) fn xfixes_request(&mut self, i: usize, request: Request<'_>) -> Result {
        use Request as R;
        match request {
            R::XfixesQueryVersion(r) => {
                let (major_version, minor_version) = if r.client_major_version < 5 {
                    (r.client_major_version, r.client_minor_version)
                } else {
                    (5, 0)
                };
                reply!(
                    self,
                    i,
                    xfixes::QueryVersionReply {
                        major_version,
                        minor_version,
                    }
                );
            }
            // Windows are not saved past the client that moved them.
            R::XfixesChangeSaveSet(r) => {
                self.need_window(r.window)?;
            }
            R::XfixesSelectSelectionInput(r) => {
                self.need_window(r.window)?;
                if self.atom_name(r.selection).is_none() {
                    return Err(Error(ATOM, r.selection));
                }
                self.fixes.selections.retain(|w| {
                    w.client != i || w.window != r.window || w.selection != r.selection
                });
                let mask = u32::from(r.event_mask);
                if mask != 0 {
                    self.fixes.selections.push(Watch {
                        client: i,
                        window: r.window,
                        selection: r.selection,
                        mask,
                    });
                }
            }
            R::XfixesSelectCursorInput(r) => {
                self.need_window(r.window)?;
                self.fixes.cursors.retain(|&c| c != (i, r.window));
                if u32::from(r.event_mask) != 0 {
                    self.fixes.cursors.push((i, r.window));
                }
            }
            R::XfixesGetCursorImage(_) => {
                let (width, height, xhot, yhot, cursor_image) = self.cursor_image();
                let (x, y) = self.input.root;
                reply!(
                    self,
                    i,
                    xfixes::GetCursorImageReply {
                        x: x as i16,
                        y: y as i16,
                        width,
                        height,
                        xhot,
                        yhot,
                        cursor_serial: self.fixes.serial,
                        cursor_image,
                    }
                );
            }
            R::XfixesGetCursorImageAndName(_) => {
                let (width, height, xhot, yhot, cursor_image) = self.cursor_image();
                let (x, y) = self.input.root;
                let atom = self.fixes.names.get(&self.fixes.shown).copied();
                let name = atom
                    .and_then(|a| self.atom_name(a))
                    .unwrap_or_default()
                    .as_bytes()
                    .to_vec();
                reply!(
                    self,
                    i,
                    xfixes::GetCursorImageAndNameReply {
                        x: x as i16,
                        y: y as i16,
                        width,
                        height,
                        xhot,
                        yhot,
                        cursor_serial: self.fixes.serial,
                        cursor_atom: atom.unwrap_or(0),
                        cursor_image,
                        name,
                    }
                );
            }
            R::XfixesSetCursorName(r) => {
                if !matches!(self.resources.get(&r.cursor), Some(Resource::Cursor(_))) {
                    return Err(Error(CURSOR_ERROR, r.cursor));
                }
                let atom = self.intern(&String::from_utf8_lossy(&r.name));
                self.fixes.names.insert(r.cursor, atom);
            }
            R::XfixesGetCursorName(r) => {
                let atom = self.fixes.names.get(&r.cursor).copied().unwrap_or(0);
                let name = self.atom_name(atom).unwrap_or_default().as_bytes().to_vec();
                reply!(self, i, xfixes::GetCursorNameReply { atom, name });
            }
            R::XfixesChangeCursor(r) => self.change_cursor(r.source, &[r.destination])?,
            R::XfixesChangeCursorByName(r) => {
                let name = String::from_utf8_lossy(&r.name);
                let atom = self.atom_ids.get(&*name).copied();
                let named: Vec<u32> = self
                    .fixes
                    .names
                    .iter()
                    .filter(|n| Some(*n.1) == atom)
                    .map(|n| *n.0)
                    .collect();
                self.change_cursor(r.src, &named)?;
            }
            R::XfixesHideCursor(r) => {
                self.need_window(r.window)?;
                self.fixes.hidden.push(i);
                self.cursor_changed();
            }
            R::XfixesShowCursor(r) => {
                self.need_window(r.window)?;
                match self.fixes.hidden.iter().position(|&c| c == i) {
                    Some(k) => self.fixes.hidden.swap_remove(k),
                    None => return Err(Error(MATCH, r.window)),
                };
                self.cursor_changed();
            }
            R::XfixesCreateRegion(r) => {
                let region = Region::new(r.rectangles.iter().map(|&r| area(r)));
                self.new_region(i, r.region, region)?;
            }
            R::XfixesCreateRegionFromBitmap(r) => {
                let region = self.bitmap_region(r.bitmap)?;
                self.new_region(i, r.region, region)?;
            }
            R::XfixesCreateRegionFromWindow(r) => {
                let kind = match u8::from(r.kind) {
                    0 => BOUNDING,
                    1 => CLIP,
                    k => return Err(Error(VALUE, k.into())),
                };
                let region = self.need_window(r.window)?.region(kind);
                self.new_region(i, r.region, region)?;
            }
            R::XfixesCreateRegionFromGC(r) => {
                let Some(Resource::Gc(gc)) = self.resources.get(&r.gc) else {
                    return Err(Error(GC, r.gc));
                };
                let region = gc.clip_region().ok_or(Error(MATCH, r.gc))?;
                self.new_region(i, r.region, region)?;
            }
            R::XfixesCreateRegionFromPicture(r) => {
                let region = self
                    .picture(r.picture)?
                    .clip_region()
                    .ok_or(Error(MATCH, r.picture))?;
                self.new_region(i, r.region, region)?;
            }
            R::XfixesDestroyRegion(r) => {
                self.x_region(r.region)?;
                self.resources.remove(&r.region);
            }
            R::XfixesSetRegion(r) => {
                let region = Region::new(r.rectangles.iter().map(|&r| area(r)));
                self.put_region(r.region, region)?;
            }
            R::XfixesCopyRegion(r) => {
                let region = self.x_region(r.source)?.clone();
                self.put_region(r.destination, region)?;
            }
            R::XfixesUnionRegion(r) => {
                let region = self.x_region(r.source1)?.union(self.x_region(r.source2)?);
                self.put_region(r.destination, region)?;
            }
            R::XfixesIntersectRegion(r) => {
                let region = self
                    .x_region(r.source1)?
                    .intersect(self.x_region(r.source2)?);
                self.put_region(r.destination, region)?;
            }
            R::XfixesSubtractRegion(r) => {
                let region = self
                    .x_region(r.source1)?
                    .subtract(self.x_region(r.source2)?);
                self.put_region(r.destination, region)?;
            }
            R::XfixesInvertRegion(r) => {
                let region = Region::rect(area(r.bounds)).subtract(self.x_region(r.source)?);
                self.put_region(r.destination, region)?;
            }
            R::XfixesTranslateRegion(r) => {
                let region = self.x_region(r.region)?.offset(r.dx.into(), r.dy.into());
                self.put_region(r.region, region)?;
            }
            R::XfixesRegionExtents(r) => {
                let region = Region::rect(self.x_region(r.source)?.extents());
                self.put_region(r.destination, region)?;
            }
            R::XfixesExpandRegion(r) => {
                let (left, right) = (i32::from(r.left), i32::from(r.right));
                let (top, bottom) = (i32::from(r.top), i32::from(r.bottom));
                let region = Region::new(self.x_region(r.source)?.rects().iter().map(|a| Rect {
                    x: a.x - left,
                    y: a.y - top,
                    w: a.w + left + right,
                    h: a.h + top + bottom,
                }));
                self.put_region(r.destination, region)?;
            }
            R::XfixesFetchRegion(r) => {
                let region = self.x_region(r.region)?;
                let e = region.extents();
                let rectangles = wire_rects(region);
                self.reply(
                    i,
                    &xfixes::FetchRegionReply {
                        sequence: 0,
                        extents: xproto::Rectangle {
                            x: e.x as i16,
                            y: e.y as i16,
                            width: e.w as u16,
                            height: e.h as u16,
                        },
                        rectangles,
                    },
                );
            }
            R::XfixesSetGCClipRegion(r) => {
                let region = match r.region {
                    0 => None,
                    id => Some(self.x_region(id)?.clone()),
                };
                let Some(Resource::Gc(gc)) = self.resources.get_mut(&r.gc) else {
                    return Err(Error(GC, r.gc));
                };
                gc.clip_origin = (r.x_origin.into(), r.y_origin.into());
                gc.clip = match region {
                    None => draw::Clip::None,
                    Some(region) => draw::Clip::Rects(region.rects().to_vec()),
                };
            }
            R::XfixesSetPictureClipRegion(r) => {
                let region = match r.region {
                    0 => None,
                    id => Some(self.x_region(id)?.clone()),
                };
                self.set_picture_clip(
                    r.picture,
                    (r.x_origin.into(), r.y_origin.into()),
                    region.map(|r| r.rects().to_vec()),
                )?;
            }
            R::XfixesSetWindowShapeRegion(r) => {
                let region = match r.region {
                    0 => None,
                    id => Some(
                        self.x_region(id)?
                            .offset(r.x_offset.into(), r.y_offset.into()),
                    ),
                };
                let kind = u8::from(r.dest_kind);
                if kind > 2 {
                    return Err(Error(VALUE, kind.into()));
                }
                self.set_shape(r.dest, kind.into(), region)?;
            }
            R::XfixesCreatePointerBarrier(r) => {
                self.need_window(r.window)?;
                self.free_id(i, r.barrier)?;
                let barrier = Barrier {
                    x1: r.x1.into(),
                    y1: r.y1.into(),
                    x2: r.x2.into(),
                    y2: r.y2.into(),
                    allowed: r.directions.into(),
                };
                if barrier.x1 != barrier.x2 && barrier.y1 != barrier.y2 {
                    return Err(Error(VALUE, r.barrier));
                }
                self.fixes.barriers.insert(r.barrier, (i, barrier));
            }
            R::XfixesDeletePointerBarrier(r) => {
                if self.fixes.barriers.remove(&r.barrier).is_none() {
                    return Err(Error(XFIXES_ERROR + 1, r.barrier));
                }
            }
            R::XfixesSetClientDisconnectMode(r) => {
                self.fixes.disconnect.insert(i, r.disconnect_mode.into());
            }
            R::XfixesGetClientDisconnectMode(_) => {
                let mode = self.fixes.disconnect.get(&i).copied().unwrap_or(0);
                reply!(
                    self,
                    i,
                    xfixes::GetClientDisconnectModeReply {
                        disconnect_mode: mode.into(),
                    }
                );
            }
            _ => return Err(Error(IMPLEMENTATION, 0)),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_barrier_stops_the_pointer_from_one_side() {
        let wall = Barrier {
            x1: 100,
            y1: 0,
            x2: 100,
            y2: 50,
            allowed: NEGATIVE_X,
        };
        assert_eq!(wall.stop((90, 10), (120, 10)), (99, 10));
        assert_eq!(wall.stop((120, 10), (90, 10)), (90, 10));
        // Past the end of the barrier.
        assert_eq!(wall.stop((90, 60), (120, 60)), (120, 60));
    }
}
