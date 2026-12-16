//! The core requests.

use super::draw::{self, Clip, Painter};
use super::selection::color;
use super::*;
use x11rb_protocol::protocol::{bigreq, xproto};

/// Makes a reply, whose sequence and length are filled in when it is sent.
macro_rules! reply {
    ($self:ident, $i:expr, $($kind:ident)::+ { $($field:tt)* }) => {
        $self.reply($i, &$($kind)::+ { sequence: 0, length: 0, $($field)* })
    };
}
pub(super) use reply;

const STRUCTURE_NOTIFY: u32 = 1 << 17;
pub(super) const SUBSTRUCTURE_NOTIFY: u32 = 1 << 19;
pub(super) const SUBSTRUCTURE_REDIRECT: u32 = 1 << 20;
const EXPOSURE: u32 = 1 << 15;
const VISIBILITY: u32 = 1 << 16;
const PROPERTY_CHANGE: u32 = 1 << 22;

/// The GC attributes that requests carry, applied to a GC.
macro_rules! apply_gc {
    ($self:ident, $gc:ident, $v:expr) => {{
        let v = $v;
        if let Some(x) = v.function {
            $gc.function = u32::from(x) as u8;
        }
        if let Some(x) = v.plane_mask {
            $gc.plane_mask = x;
        }
        if let Some(x) = v.foreground {
            $gc.fg = x;
        }
        if let Some(x) = v.background {
            $gc.bg = x;
        }
        if let Some(x) = v.line_width {
            $gc.line_width = x.min(0x7fff);
        }
        if let Some(x) = v.fill_style {
            $gc.fill_style = u32::from(x) as u8;
        }
        if let Some(x) = v.fill_rule {
            $gc.winding = u32::from(x) == 1;
        }
        if let Some(x) = v.tile {
            $gc.tile = Some(Rc::new($self.image(x)?.clone()));
        }
        if let Some(x) = v.stipple {
            $gc.stipple = Some(Rc::new($self.image(x)?.clone()));
        }
        if let Some(x) = v.tile_stipple_x_origin {
            $gc.ts.0 = x;
        }
        if let Some(x) = v.tile_stipple_y_origin {
            $gc.ts.1 = x;
        }
        if let Some(x) = v.font {
            $gc.font = x;
        }
        if let Some(x) = v.graphics_exposures {
            $gc.exposures = u32::from(x) != 0;
        }
        if let Some(x) = v.clip_x_origin {
            $gc.clip_origin.0 = x;
        }
        if let Some(x) = v.clip_y_origin {
            $gc.clip_origin.1 = x;
        }
        if let Some(x) = v.clip_mask {
            $gc.clip = if x == 0 {
                Clip::None
            } else {
                Clip::Mask(Rc::new($self.image(x)?.clone()))
            };
        }
        if let Some(x) = v.arc_mode {
            $gc.pie = u32::from(x) == 1;
        }
    }};
}

fn rect(x: i16, y: i16, w: u16, h: u16) -> Rect {
    Rect {
        x: x.into(),
        y: y.into(),
        w: w.into(),
        h: h.into(),
    }
}

impl X11 {
    pub(super) fn request(&mut self, i: usize, request: Request<'_>) -> Result {
        use Request as R;
        match request {
            R::CreateWindow(r) => self.create_window(i, &r)?,
            R::ChangeWindowAttributes(r) => {
                self.need_window(r.window)?;
                self.set_attributes(i, r.window, &r.value_list)?;
            }
            R::GetWindowAttributes(r) => {
                let w = self.need_window(r.window)?;
                let viewable = w.mapped && self.viewable(w.parent);
                let (all, yours) = (
                    w.mask(),
                    w.masks.iter().find(|m| m.0 == i).map_or(0, |m| m.1),
                );
                reply!(
                    self,
                    i,
                    xproto::GetWindowAttributesReply {
                        backing_store: xproto::BackingStore::NOT_USEFUL,
                        visual: w.visual,
                        class: if w.input_only {
                            xproto::WindowClass::INPUT_ONLY
                        } else {
                            xproto::WindowClass::INPUT_OUTPUT
                        },
                        bit_gravity: (w.bit_gravity as u8).into(),
                        win_gravity: 1u8.into(),
                        backing_planes: u32::MAX,
                        backing_pixel: 0,
                        save_under: false,
                        map_is_installed: true,
                        map_state: match (w.mapped, viewable) {
                            (false, _) => xproto::MapState::UNMAPPED,
                            (true, false) => xproto::MapState::UNVIEWABLE,
                            (true, true) => xproto::MapState::VIEWABLE,
                        },
                        override_redirect: w.override_redirect,
                        colormap: COLORMAP,
                        all_event_masks: all.into(),
                        your_event_mask: yours.into(),
                        do_not_propagate_mask: (w.dont_propagate as u16).into(),
                    }
                );
            }
            R::DestroyWindow(r) => {
                self.need_window(r.window)?;
                self.destroy(r.window);
            }
            R::DestroySubwindows(r) => {
                for child in self.need_window(r.window)?.children.clone() {
                    self.destroy(child);
                }
            }
            R::ChangeSaveSet(_) => {}
            R::ReparentWindow(r) => {
                self.need_window(r.parent)?;
                self.reparent(r.window, r.parent, r.x.into(), r.y.into())?;
            }
            R::MapWindow(r) => {
                self.need_window(r.window)?;
                if !self.map_requested(i, r.window) {
                    self.map(r.window);
                }
            }
            R::MapSubwindows(r) => {
                for child in self.need_window(r.window)?.children.clone() {
                    if !self.map_requested(i, child) {
                        self.map(child);
                    }
                }
            }
            R::UnmapWindow(r) => {
                self.need_window(r.window)?;
                self.unmap(r.window);
            }
            R::UnmapSubwindows(r) => {
                for child in self.need_window(r.window)?.children.clone() {
                    self.unmap(child);
                }
            }
            R::ConfigureWindow(r) => {
                self.need_window(r.window)?;
                if !self.configure_requested(i, r.window, &r.value_list) {
                    self.configure_window(r.window, &r.value_list);
                }
            }
            R::CirculateWindow(r) => {
                let mut children = self.need_window(r.window)?.children.clone();
                if children.len() > 1 {
                    if u8::from(r.direction) == 0 {
                        children.rotate_left(1);
                    } else {
                        children.rotate_right(1);
                    }
                }
                if let Some(w) = self.window_mut(r.window) {
                    w.children = children;
                }
                self.damage_all(r.window);
            }
            R::GetGeometry(r) => {
                let (depth, x, y, w, h, border) = match self.resources.get(&r.drawable) {
                    Some(Resource::Window(w)) => (w.img.depth, w.x, w.y, w.w, w.h, w.border),
                    Some(Resource::Pixmap(p)) => (p.depth, 0, 0, p.w, p.h, 0),
                    _ => return Err(Error(DRAWABLE, r.drawable)),
                };
                reply!(
                    self,
                    i,
                    xproto::GetGeometryReply {
                        depth,
                        root: ROOT,
                        x: x as i16,
                        y: y as i16,
                        width: w as u16,
                        height: h as u16,
                        border_width: border as u16,
                    }
                );
            }
            R::QueryTree(r) => {
                let w = self.need_window(r.window)?;
                let (parent, children) = (w.parent, w.children.clone());
                reply!(
                    self,
                    i,
                    xproto::QueryTreeReply {
                        root: ROOT,
                        parent,
                        children,
                    }
                );
            }
            R::InternAtom(r) => {
                let name = String::from_utf8_lossy(&r.name);
                let atom = match self.atom_ids.get(name.as_ref()) {
                    Some(&a) => a,
                    None if r.only_if_exists => 0,
                    None if self.atoms.len() < 1 << 20 => self.intern(&name),
                    None => return Err(Error(ALLOC, 0)),
                };
                reply!(self, i, xproto::InternAtomReply { atom });
            }
            R::GetAtomName(r) => {
                let name = self.atom_name(r.atom).ok_or(Error(ATOM, r.atom))?;
                let name = name.as_bytes().to_vec();
                reply!(self, i, xproto::GetAtomNameReply { name });
            }
            R::ChangeProperty(r) => {
                self.change_property(
                    r.window,
                    r.property,
                    r.type_,
                    r.format,
                    u8::from(r.mode),
                    &r.data,
                )?;
            }
            R::DeleteProperty(r) => {
                self.need_window(r.window)?;
                self.delete_property(r.window, r.property);
            }
            R::GetProperty(r) => self.get_property(i, &r)?,
            R::ListProperties(r) => {
                let atoms = self
                    .need_window(r.window)?
                    .properties
                    .keys()
                    .copied()
                    .collect();
                reply!(self, i, xproto::ListPropertiesReply { atoms });
            }
            R::RotateProperties(r) => {
                let w = self.need_window(r.window)?;
                if !r.atoms.iter().all(|a| w.properties.contains_key(a)) {
                    return Err(Error(MATCH, 0));
                }
                let n = r.atoms.len();
                if n > 1 {
                    let mut values: Vec<_> = match self.window_mut(r.window) {
                        Some(w) => r
                            .atoms
                            .iter()
                            .filter_map(|a| w.properties.remove(a))
                            .collect(),
                        None => Vec::new(),
                    };
                    let shift = i32::from(r.delta).rem_euclid(n as i32) as usize;
                    let shift = shift.min(values.len());
                    values.rotate_right(shift);
                    if let Some(w) = self.window_mut(r.window) {
                        w.properties.extend(r.atoms.iter().copied().zip(values));
                    }
                }
            }
            R::SetSelectionOwner(r) => self.set_selection_owner(i, r.selection, r.owner, r.time)?,
            R::GetSelectionOwner(r) => {
                let owner = self.selection_owner(r.selection);
                reply!(self, i, xproto::GetSelectionOwnerReply { owner });
            }
            R::ConvertSelection(r) => {
                self.need_window(r.requestor)?;
                self.convert_selection(i, r.requestor, r.selection, r.target, r.property, r.time);
            }
            R::SendEvent(r) => self.send_event(
                r.propagate,
                r.destination,
                u32::from(r.event_mask),
                *r.event,
            )?,
            R::GrabPointer(r) => {
                self.need_window(r.grab_window)?;
                let status = self.grab_pointer(
                    i,
                    r.grab_window,
                    r.owner_events,
                    u32::from(r.event_mask),
                    r.cursor,
                    r.confine_to,
                );
                reply!(self, i, xproto::GrabPointerReply { status });
            }
            R::UngrabPointer(_) => self.ungrab_pointer(i),
            R::GrabButton(r) => {
                self.need_window(r.grab_window)?;
                self.grab_button(
                    i,
                    r.grab_window,
                    u8::from(r.button),
                    u16::from(r.modifiers),
                    r.owner_events,
                    u32::from(r.event_mask),
                    r.cursor,
                    r.pointer_mode == xproto::GrabMode::SYNC,
                );
            }
            R::UngrabButton(r) => {
                self.ungrab_button(r.grab_window, u8::from(r.button), u16::from(r.modifiers));
            }
            R::ChangeActivePointerGrab(r) => {
                self.change_grab(i, r.cursor, u32::from(r.event_mask));
            }
            R::GrabKeyboard(r) => {
                self.need_window(r.grab_window)?;
                let status = self.grab_keyboard(i, r.grab_window, r.owner_events);
                reply!(self, i, xproto::GrabKeyboardReply { status });
            }
            R::UngrabKeyboard(_) => self.ungrab_keyboard(i),
            R::GrabKey(r) => {
                self.need_window(r.grab_window)?;
                self.grab_key(
                    i,
                    r.grab_window,
                    r.key,
                    u16::from(r.modifiers),
                    r.owner_events,
                );
            }
            R::UngrabKey(r) => self.ungrab_key(r.grab_window, r.key, u16::from(r.modifiers)),
            // Modes 0 to 2 are of the pointer: go on, go on to the next event, replay.
            R::AllowEvents(r) => self.allow_events(i, u8::from(r.mode)),
            R::GrabServer(_) | R::UngrabServer(_) => {}
            R::QueryPointer(r) => {
                self.need_window(r.window)?;
                self.query_pointer(i, r.window);
            }
            R::GetMotionEvents(_) => {
                reply!(self, i, xproto::GetMotionEventsReply { events: Vec::new() });
            }
            R::TranslateCoordinates(r) => {
                self.need_window(r.src_window)?;
                self.need_window(r.dst_window)?;
                let (sx, sy) = self.origin(r.src_window);
                let (dx, dy) = self.origin(r.dst_window);
                let (x, y) = (i32::from(r.src_x) + sx - dx, i32::from(r.src_y) + sy - dy);
                let child = self.child_at(r.dst_window, x, y);
                reply!(
                    self,
                    i,
                    xproto::TranslateCoordinatesReply {
                        same_screen: true,
                        child,
                        dst_x: x as i16,
                        dst_y: y as i16,
                    }
                );
            }
            // The pointer is Windows'.
            R::WarpPointer(r) => {
                if r.src_window != 0 {
                    let w = self.need_window(r.src_window)?;
                    let (width, height) = (
                        match r.src_width {
                            0 => w.w - i32::from(r.src_x),
                            v => v.into(),
                        },
                        match r.src_height {
                            0 => w.h - i32::from(r.src_y),
                            v => v.into(),
                        },
                    );
                    let at = self.origin(r.src_window);
                    let area = Rect {
                        x: at.0 + i32::from(r.src_x),
                        y: at.1 + i32::from(r.src_y),
                        w: width,
                        h: height,
                    };
                    if !self.pointer_in(area) {
                        return Ok(());
                    }
                }
                let base = match r.dst_window {
                    0 => self.input.root,
                    id => {
                        self.need_window(id)?;
                        self.origin(id)
                    }
                };
                self.warp((base.0 + i32::from(r.dst_x), base.1 + i32::from(r.dst_y)));
            }
            R::SetInputFocus(r) => {
                if r.focus > 1 {
                    self.need_window(r.focus)?;
                }
                self.set_focus(r.focus, u8::from(r.revert_to));
            }
            R::GetInputFocus(_) => {
                let (focus, revert_to) = self.focus();
                reply!(
                    self,
                    i,
                    xproto::GetInputFocusReply {
                        focus,
                        revert_to: revert_to.into(),
                    }
                );
            }
            R::QueryKeymap(_) => {
                let keys = self.keys_down();
                reply!(self, i, xproto::QueryKeymapReply { keys });
            }
            R::OpenFont(r) => {
                self.free_id(i, r.fid)?;
                let name = String::from_utf8_lossy(&r.name).into_owned();
                let font = self.open_font(&name).ok_or(Error(NAME, 0))?;
                self.resources.insert(r.fid, Resource::Font(font));
            }
            R::CloseFont(r) => match self.resources.get(&r.font) {
                Some(Resource::Font(_)) => {
                    self.resources.remove(&r.font);
                }
                _ => return Err(Error(FONT_ERROR, r.font)),
            },
            R::QueryFont(r) => {
                let font = self.fontable(r.font)?;
                self.query_font(i, &font);
            }
            R::QueryTextExtents(r) => {
                let font = self.fontable(r.font)?;
                let width = r.string.len() as i32 * font.width;
                reply!(
                    self,
                    i,
                    xproto::QueryTextExtentsReply {
                        draw_direction: xproto::FontDraw::LEFT_TO_RIGHT,
                        font_ascent: font.ascent as i16,
                        font_descent: font.descent as i16,
                        overall_ascent: font.ascent as i16,
                        overall_descent: font.descent as i16,
                        overall_width: width,
                        overall_left: 0,
                        overall_right: width,
                    }
                );
            }
            R::ListFonts(r) => self.list_fonts(i, &r.pattern, r.max_names),
            R::ListFontsWithInfo(r) => self.list_fonts_with_info(i, &r.pattern, r.max_names),
            R::SetFontPath(_) => {}
            R::GetFontPath(_) => {
                reply!(self, i, xproto::GetFontPathReply { path: Vec::new() });
            }
            R::CreatePixmap(r) => {
                self.free_id(i, r.pid)?;
                if !matches!(r.depth, 1 | 4 | 8 | 15 | 16 | 24 | 32)
                    || r.width == 0
                    || r.height == 0
                {
                    return Err(Error(VALUE, r.depth.into()));
                }
                let pixmap =
                    Image::new(r.width.into(), r.height.into(), r.depth).ok_or(Error(ALLOC, 0))?;
                self.resources.insert(r.pid, Resource::Pixmap(pixmap));
            }
            R::FreePixmap(r) => match self.resources.get(&r.pixmap) {
                Some(Resource::Pixmap(_)) => {
                    if let Some(Resource::Pixmap(image)) = self.resources.remove(&r.pixmap) {
                        self.keep_for_pictures(r.pixmap, image);
                    }
                }
                _ => return Err(Error(PIXMAP, r.pixmap)),
            },
            R::CreateGC(r) => {
                self.free_id(i, r.cid)?;
                let mut gc = Gc::new(self.image(r.drawable)?.depth);
                apply_gc!(self, gc, &*r.value_list);
                self.resources.insert(r.cid, Resource::Gc(Box::new(gc)));
            }
            R::ChangeGC(r) => {
                let mut gc = self.gc(r.gc)?.clone();
                apply_gc!(self, gc, &*r.value_list);
                self.resources.insert(r.gc, Resource::Gc(Box::new(gc)));
            }
            R::CopyGC(r) => {
                let from = self.gc(r.src_gc)?.clone();
                let mut to = self.gc(r.dst_gc)?.clone();
                let mask = u32::from(r.value_mask);
                let has = |bit: u32| mask & (1 << bit) != 0;
                macro_rules! copy {
                    ($($bit:expr => $field:ident),*) => {$(
                        if has($bit) {
                            to.$field = from.$field.clone();
                        }
                    )*};
                }
                copy!(0 => function, 1 => plane_mask, 2 => fg, 3 => bg, 4 => line_width,
                    8 => fill_style, 9 => winding, 10 => tile, 11 => stipple, 12 => ts,
                    14 => font, 16 => exposures, 17 => clip_origin, 19 => clip, 22 => pie);
                self.resources.insert(r.dst_gc, Resource::Gc(Box::new(to)));
            }
            // Dashed lines are drawn solid.
            R::SetDashes(r) => {
                self.gc(r.gc)?;
            }
            R::SetClipRectangles(r) => {
                let mut gc = self.gc(r.gc)?.clone();
                gc.clip_origin = (r.clip_x_origin.into(), r.clip_y_origin.into());
                gc.clip = Clip::Rects(
                    r.rectangles
                        .iter()
                        .map(|c| rect(c.x, c.y, c.width, c.height))
                        .collect(),
                );
                self.resources.insert(r.gc, Resource::Gc(Box::new(gc)));
            }
            R::FreeGC(r) => {
                self.gc(r.gc)?;
                self.resources.remove(&r.gc);
            }
            R::ClearArea(r) => {
                let w = self.need_window(r.window)?;
                let mut area = rect(r.x, r.y, r.width, r.height);
                if area.w == 0 {
                    area.w = w.w - area.x;
                }
                if area.h == 0 {
                    area.h = w.h - area.y;
                }
                let area = area.intersect(w.rect());
                let viewable = self.viewable(r.window);
                self.clear(r.window, area);
                self.damage(r.window, area);
                if r.exposures && viewable {
                    self.expose(r.window, area);
                }
            }
            R::CopyArea(r) => {
                let from = self.image(r.src_drawable)?;
                let area = rect(r.src_x, r.src_y, r.width, r.height);
                // Only what the source has is copied.
                let had = area.intersect(from.bounds());
                if from.depth != self.image(r.dst_drawable)?.depth {
                    return Err(Error(MATCH, 0));
                }
                let piece = from.crop(had).ok_or(Error(ALLOC, 0))?;
                let at = (
                    i32::from(r.dst_x) + had.x - area.x,
                    i32::from(r.dst_y) + had.y - area.y,
                );
                let exposures = self.gc(r.gc)?.exposures;
                self.paint(r.dst_drawable, r.gc, |p| p.blit(&piece, at.0, at.1))?;
                if exposures {
                    self.no_exposure(i, r.dst_drawable, 62);
                }
            }
            R::CopyPlane(r) => {
                let area = rect(r.src_x, r.src_y, r.width, r.height);
                let mut piece = self
                    .image(r.src_drawable)?
                    .crop(area)
                    .ok_or(Error(ALLOC, 0))?;
                let gc = self.gc(r.gc)?;
                let (fg, bg, exposures) = (gc.fg, gc.bg, gc.exposures);
                for p in &mut piece.px {
                    *p = if *p & r.bit_plane != 0 { fg } else { bg };
                }
                self.paint(r.dst_drawable, r.gc, |p| {
                    p.blit(&piece, r.dst_x.into(), r.dst_y.into());
                })?;
                if exposures {
                    self.no_exposure(i, r.dst_drawable, 63);
                }
            }
            R::PolyPoint(r) => {
                let points = points(&r.points, u8::from(r.coordinate_mode) == 1);
                self.paint(r.drawable, r.gc, |p| {
                    points.iter().for_each(|&(x, y)| p.point(x, y));
                })?;
            }
            R::PolyLine(r) => {
                let points = points(&r.points, u8::from(r.coordinate_mode) == 1);
                self.paint(r.drawable, r.gc, |p| {
                    for pair in points.windows(2) {
                        p.line(pair[0], pair[1]);
                    }
                })?;
            }
            R::PolySegment(r) => {
                self.paint(r.drawable, r.gc, |p| {
                    for s in r.segments.iter() {
                        p.line((s.x1.into(), s.y1.into()), (s.x2.into(), s.y2.into()));
                    }
                })?;
            }
            R::PolyRectangle(r) => {
                self.paint(r.drawable, r.gc, |p| {
                    for c in r.rectangles.iter() {
                        let (x0, y0) = (i32::from(c.x), i32::from(c.y));
                        let (x1, y1) = (x0 + i32::from(c.width), y0 + i32::from(c.height));
                        p.line((x0, y0), (x1, y0));
                        p.line((x1, y0), (x1, y1));
                        p.line((x1, y1), (x0, y1));
                        p.line((x0, y1), (x0, y0));
                    }
                })?;
            }
            R::PolyArc(r) => {
                self.paint(r.drawable, r.gc, |p| {
                    for a in r.arcs.iter() {
                        p.arc(
                            a.x.into(),
                            a.y.into(),
                            a.width.into(),
                            a.height.into(),
                            a.angle1.into(),
                            a.angle2.into(),
                        );
                    }
                })?;
            }
            R::FillPoly(r) => {
                let points: Vec<(f64, f64)> = points(&r.points, u8::from(r.coordinate_mode) == 1)
                    .iter()
                    .map(|&(x, y)| (x.into(), y.into()))
                    .collect();
                self.paint(r.drawable, r.gc, |p| p.polygon(&points))?;
            }
            R::PolyFillRectangle(r) => {
                self.paint(r.drawable, r.gc, |p| {
                    for c in r.rectangles.iter() {
                        p.fill_rect(rect(c.x, c.y, c.width, c.height));
                    }
                })?;
            }
            R::PolyFillArc(r) => {
                self.paint(r.drawable, r.gc, |p| {
                    for a in r.arcs.iter() {
                        p.fill_arc(
                            a.x.into(),
                            a.y.into(),
                            a.width.into(),
                            a.height.into(),
                            a.angle1.into(),
                            a.angle2.into(),
                        );
                    }
                })?;
            }
            R::PutImage(r) => {
                let format = u8::from(r.format);
                let depth = self.image(r.drawable)?.depth;
                let source_depth = if format == 2 { r.depth } else { 1 };
                if format != 0 && r.depth != depth {
                    return Err(Error(MATCH, 0));
                }
                // XYPixmap of more than one plane is not drawn.
                if format == 1 && r.depth != 1 {
                    return Err(Error(IMPLEMENTATION, 0));
                }
                let mut piece = draw::from_wire(
                    &r.data,
                    r.width.into(),
                    r.height.into(),
                    source_depth,
                    r.left_pad.into(),
                )
                .ok_or(Error(LENGTH, 0))?;
                if format == 0 {
                    let gc = self.gc(r.gc)?;
                    let (fg, bg) = (gc.fg, gc.bg);
                    for p in &mut piece.px {
                        *p = if *p != 0 { fg } else { bg };
                    }
                }
                self.paint(r.drawable, r.gc, |p| {
                    p.blit(&piece, r.dst_x.into(), r.dst_y.into());
                })?;
            }
            R::GetImage(r) => {
                let visual = match self.resources.get(&r.drawable) {
                    Some(Resource::Window(w)) => w.visual,
                    _ => 0,
                };
                let area = rect(r.x, r.y, r.width, r.height);
                let mut piece = self.snapshot(r.drawable, area)?;
                piece.px.iter_mut().for_each(|p| *p &= r.plane_mask);
                let mut data = Vec::new();
                draw::to_wire(&piece, &mut data);
                let depth = piece.depth;
                self.reply(
                    i,
                    &xproto::GetImageReply {
                        depth,
                        visual,
                        sequence: 0,
                        data,
                    },
                );
            }
            R::PolyText8(r) => {
                self.poly_text(r.drawable, r.gc, r.x.into(), r.y.into(), &r.items, false)?;
            }
            R::PolyText16(r) => {
                self.poly_text(r.drawable, r.gc, r.x.into(), r.y.into(), &r.items, true)?;
            }
            R::ImageText8(r) => {
                let text: Vec<u16> = r.string.iter().map(|&b| b.into()).collect();
                self.image_text(r.drawable, r.gc, r.x.into(), r.y.into(), &text)?;
            }
            R::ImageText16(r) => {
                let text: Vec<u16> = r
                    .string
                    .iter()
                    .map(|c| u16::from_be_bytes([c.byte1, c.byte2]))
                    .collect();
                self.image_text(r.drawable, r.gc, r.x.into(), r.y.into(), &text)?;
            }
            R::CreateColormap(r) => {
                self.free_id(i, r.mid)?;
                self.resources.insert(r.mid, Resource::Colormap);
            }
            R::FreeColormap(r) => {
                if r.cmap != COLORMAP {
                    self.resources.remove(&r.cmap);
                }
            }
            R::CopyColormapAndFree(r) => {
                self.free_id(i, r.mid)?;
                self.resources.insert(r.mid, Resource::Colormap);
            }
            R::InstallColormap(_) | R::UninstallColormap(_) => {}
            R::ListInstalledColormaps(_) => {
                reply!(
                    self,
                    i,
                    xproto::ListInstalledColormapsReply {
                        cmaps: vec![COLORMAP],
                    }
                );
            }
            R::AllocColor(r) => {
                let [red, green, blue] = [r.red, r.green, r.blue].map(|c| (c >> 8) * 0x101);
                let pixel =
                    u32::from(red >> 8) << 16 | u32::from(green >> 8) << 8 | u32::from(blue >> 8);
                reply!(
                    self,
                    i,
                    xproto::AllocColorReply {
                        red,
                        green,
                        blue,
                        pixel,
                    }
                );
            }
            R::AllocNamedColor(r) => {
                let pixel = color(&r.name).ok_or(Error(NAME, 0))?;
                let [red, green, blue] = wide_channels(pixel);
                reply!(
                    self,
                    i,
                    xproto::AllocNamedColorReply {
                        pixel,
                        exact_red: red,
                        exact_green: green,
                        exact_blue: blue,
                        visual_red: red,
                        visual_green: green,
                        visual_blue: blue,
                    }
                );
            }
            R::LookupColor(r) => {
                let [red, green, blue] = wide_channels(color(&r.name).ok_or(Error(NAME, 0))?);
                reply!(
                    self,
                    i,
                    xproto::LookupColorReply {
                        exact_red: red,
                        exact_green: green,
                        exact_blue: blue,
                        visual_red: red,
                        visual_green: green,
                        visual_blue: blue,
                    }
                );
            }
            R::QueryColors(r) => {
                let colors = r
                    .pixels
                    .iter()
                    .map(|&p| {
                        let [red, green, blue] = wide_channels(p);
                        xproto::Rgb { red, green, blue }
                    })
                    .collect();
                reply!(self, i, xproto::QueryColorsReply { colors });
            }
            // A TrueColor screen has no cells to allocate or store in.
            R::AllocColorCells(_) | R::AllocColorPlanes(_) => return Err(Error(ALLOC, 0)),
            R::FreeColors(_) | R::StoreColors(_) | R::StoreNamedColor(_) => {}
            R::CreateCursor(r) => self.create_cursor(i, &r)?,
            R::CreateGlyphCursor(r) => self.create_glyph_cursor(i, &r)?,
            R::FreeCursor(r) => match self.resources.get(&r.cursor) {
                Some(Resource::Cursor(_)) => {
                    self.resources.remove(&r.cursor);
                }
                _ => return Err(Error(CURSOR_ERROR, r.cursor)),
            },
            R::RecolorCursor(_) => {}
            R::QueryBestSize(r) => {
                let (width, height) = if u8::from(r.class) == 0 {
                    (r.width.min(64), r.height.min(64))
                } else {
                    (r.width, r.height)
                };
                reply!(self, i, xproto::QueryBestSizeReply { width, height });
            }
            R::QueryExtension(r) => {
                let found = EXTENSIONS.iter().find(|e| e.0.as_bytes() == &r.name[..]);
                reply!(
                    self,
                    i,
                    xproto::QueryExtensionReply {
                        present: found.is_some(),
                        major_opcode: found.map_or(0, |e| e.1),
                        first_event: found.map_or(0, |e| e.2),
                        first_error: found.map_or(0, |e| e.3),
                    }
                );
            }
            R::ListExtensions(_) => {
                let names = EXTENSIONS
                    .iter()
                    .map(|e| xproto::Str {
                        name: e.0.as_bytes().to_vec(),
                    })
                    .collect();
                reply!(self, i, xproto::ListExtensionsReply { names });
            }
            R::ChangeKeyboardMapping(r) => {
                self.change_keyboard_mapping(
                    r.first_keycode,
                    r.keycode_count,
                    r.keysyms_per_keycode,
                    &r.keysyms,
                );
            }
            R::GetKeyboardMapping(r) => {
                let keysyms = self.keyboard_mapping(r.first_keycode, r.count);
                self.reply(
                    i,
                    &xproto::GetKeyboardMappingReply {
                        keysyms_per_keycode: 4,
                        sequence: 0,
                        keysyms,
                    },
                );
            }
            R::GetModifierMapping(_) => {
                let keycodes = self.modifier_mapping();
                reply!(self, i, xproto::GetModifierMappingReply { keycodes });
            }
            R::SetModifierMapping(_) => {
                reply!(
                    self,
                    i,
                    xproto::SetModifierMappingReply {
                        status: xproto::MappingStatus::SUCCESS,
                    }
                );
            }
            R::GetPointerMapping(_) => {
                reply!(
                    self,
                    i,
                    xproto::GetPointerMappingReply {
                        map: (1..=9).collect(),
                    }
                );
            }
            R::SetPointerMapping(_) => {
                reply!(
                    self,
                    i,
                    xproto::SetPointerMappingReply {
                        status: xproto::MappingStatus::SUCCESS,
                    }
                );
            }
            R::ChangeKeyboardControl(_) | R::Bell(_) | R::ChangePointerControl(_) => {}
            R::GetKeyboardControl(_) => {
                reply!(
                    self,
                    i,
                    xproto::GetKeyboardControlReply {
                        global_auto_repeat: xproto::AutoRepeatMode::ON,
                        led_mask: 0,
                        key_click_percent: 0,
                        bell_percent: 50,
                        bell_pitch: 400,
                        bell_duration: 100,
                        auto_repeats: [0xff; 32],
                    }
                );
            }
            R::GetPointerControl(_) => {
                reply!(
                    self,
                    i,
                    xproto::GetPointerControlReply {
                        acceleration_numerator: 2,
                        acceleration_denominator: 1,
                        threshold: 4,
                    }
                );
            }
            R::GetScreenSaver(_) => {
                reply!(
                    self,
                    i,
                    xproto::GetScreenSaverReply {
                        timeout: 0,
                        interval: 0,
                        prefer_blanking: xproto::Blanking::NOT_PREFERRED,
                        allow_exposures: xproto::Exposures::NOT_ALLOWED,
                    }
                );
            }
            R::SetScreenSaver(_) | R::ForceScreenSaver(_) | R::ChangeHosts(_) => {}
            R::SetAccessControl(_) | R::SetCloseDownMode(_) | R::NoOperation(_) => {}
            r @ (R::RandrQueryVersion(_)
            | R::RandrSelectInput(_)
            | R::RandrGetScreenSizeRange(_)
            | R::RandrSetScreenSize(_)
            | R::RandrGetScreenResources(_)
            | R::RandrGetScreenResourcesCurrent(_)
            | R::RandrGetOutputInfo(_)
            | R::RandrGetCrtcInfo(_)
            | R::RandrSetCrtcConfig(_)
            | R::RandrGetScreenInfo(_)
            | R::RandrSetScreenConfig(_)
            | R::RandrCreateMode(_)
            | R::RandrDestroyMode(_)
            | R::RandrAddOutputMode(_)
            | R::RandrDeleteOutputMode(_)
            | R::RandrGetOutputPrimary(_)
            | R::RandrSetOutputPrimary(_)
            | R::RandrGetMonitors(_)
            | R::RandrSetMonitor(_)
            | R::RandrDeleteMonitor(_)
            | R::RandrListOutputProperties(_)
            | R::RandrQueryOutputProperty(_)
            | R::RandrConfigureOutputProperty(_)
            | R::RandrChangeOutputProperty(_)
            | R::RandrDeleteOutputProperty(_)
            | R::RandrGetOutputProperty(_)
            | R::RandrGetCrtcGammaSize(_)
            | R::RandrGetCrtcGamma(_)
            | R::RandrSetCrtcGamma(_)
            | R::RandrSetCrtcTransform(_)
            | R::RandrGetCrtcTransform(_)
            | R::RandrGetPanning(_)
            | R::RandrSetPanning(_)
            | R::RandrGetProviders(_)
            | R::RandrGetProviderInfo(_)
            | R::RandrSetProviderOffloadSink(_)
            | R::RandrSetProviderOutputSource(_)
            | R::RandrListProviderProperties(_)
            | R::RandrQueryProviderProperty(_)
            | R::RandrConfigureProviderProperty(_)
            | R::RandrChangeProviderProperty(_)
            | R::RandrDeleteProviderProperty(_)
            | R::RandrGetProviderProperty(_)) => self.randr_request(i, r)?,
            r @ (R::XfixesQueryVersion(_)
            | R::XfixesChangeSaveSet(_)
            | R::XfixesSelectSelectionInput(_)
            | R::XfixesSelectCursorInput(_)
            | R::XfixesGetCursorImage(_)
            | R::XfixesGetCursorImageAndName(_)
            | R::XfixesSetCursorName(_)
            | R::XfixesGetCursorName(_)
            | R::XfixesChangeCursor(_)
            | R::XfixesChangeCursorByName(_)
            | R::XfixesHideCursor(_)
            | R::XfixesShowCursor(_)
            | R::XfixesCreateRegion(_)
            | R::XfixesCreateRegionFromBitmap(_)
            | R::XfixesCreateRegionFromWindow(_)
            | R::XfixesCreateRegionFromGC(_)
            | R::XfixesCreateRegionFromPicture(_)
            | R::XfixesDestroyRegion(_)
            | R::XfixesSetRegion(_)
            | R::XfixesCopyRegion(_)
            | R::XfixesUnionRegion(_)
            | R::XfixesIntersectRegion(_)
            | R::XfixesSubtractRegion(_)
            | R::XfixesInvertRegion(_)
            | R::XfixesTranslateRegion(_)
            | R::XfixesRegionExtents(_)
            | R::XfixesExpandRegion(_)
            | R::XfixesFetchRegion(_)
            | R::XfixesSetGCClipRegion(_)
            | R::XfixesSetPictureClipRegion(_)
            | R::XfixesSetWindowShapeRegion(_)
            | R::XfixesCreatePointerBarrier(_)
            | R::XfixesDeletePointerBarrier(_)
            | R::XfixesSetClientDisconnectMode(_)
            | R::XfixesGetClientDisconnectMode(_)) => self.xfixes_request(i, r)?,
            r @ (R::ShapeQueryVersion(_)
            | R::ShapeRectangles(_)
            | R::ShapeMask(_)
            | R::ShapeCombine(_)
            | R::ShapeOffset(_)
            | R::ShapeQueryExtents(_)
            | R::ShapeSelectInput(_)
            | R::ShapeInputSelected(_)
            | R::ShapeGetRectangles(_)) => self.shape_request(i, r)?,
            R::ListHosts(_) => {
                reply!(
                    self,
                    i,
                    xproto::ListHostsReply {
                        mode: xproto::AccessControl::DISABLE,
                        hosts: Vec::new(),
                    }
                );
            }
            R::KillClient(r) => {
                if let Some(other) = self.client_of(r.resource) {
                    if other == i {
                        if let Some(c) = self.clients[i].as_mut() {
                            c.dead = true;
                        }
                    } else {
                        self.disconnect(other);
                    }
                }
            }
            R::BigreqEnable(_) => {
                if let Some(c) = self.clients[i].as_mut() {
                    c.big = true;
                }
                reply!(
                    self,
                    i,
                    bigreq::EnableReply {
                        maximum_request_length: (MAX_REQUEST / 4) as u32,
                    }
                );
            }
            other => return self.extension_request(i, other),
        }
        Ok(())
    }

    // ───────────── windows ─────────────

    fn create_window(&mut self, i: usize, r: &xproto::CreateWindowRequest<'_>) -> Result {
        self.free_id(i, r.wid)?;
        let parent = self.need_window(r.parent)?;
        let input_only = match u16::from(r.class) {
            2 => true,
            0 => parent.input_only,
            _ => false,
        };
        let depth = match r.depth {
            0 => parent.img.depth,
            d => d,
        };
        let visual = match r.visual {
            0 => parent.visual,
            v => v,
        };
        if !input_only && !matches!(depth, 24 | 32) {
            return Err(Error(MATCH, depth.into()));
        }
        if r.width == 0 || r.height == 0 {
            return Err(Error(VALUE, 0));
        }
        let mut w = Win::new(
            r.parent,
            if input_only { 24 } else { depth },
            r.width.into(),
            r.height.into(),
            input_only,
        )
        .ok_or(Error(ALLOC, 0))?;
        (w.x, w.y, w.border) = (r.x.into(), r.y.into(), r.border_width.into());
        w.visual = visual;
        self.resources.insert(r.wid, Resource::Window(Box::new(w)));
        if let Some(parent) = self.window_mut(r.parent) {
            parent.children.push(r.wid);
        }
        self.set_attributes(
            i,
            r.wid,
            &xproto::ChangeWindowAttributesAux {
                background_pixmap: r.value_list.background_pixmap,
                background_pixel: r.value_list.background_pixel,
                border_pixmap: r.value_list.border_pixmap,
                border_pixel: r.value_list.border_pixel,
                bit_gravity: r.value_list.bit_gravity,
                override_redirect: r.value_list.override_redirect,
                event_mask: r.value_list.event_mask,
                do_not_propogate_mask: r.value_list.do_not_propogate_mask,
                cursor: r.value_list.cursor,
                ..Default::default()
            },
        )?;
        let override_redirect = self.need_window(r.wid)?.override_redirect;
        let event = xproto::CreateNotifyEvent {
            response_type: xproto::CREATE_NOTIFY_EVENT,
            sequence: 0,
            parent: r.parent,
            window: r.wid,
            x: r.x,
            y: r.y,
            width: r.width,
            height: r.height,
            border_width: r.border_width,
            override_redirect,
        };
        self.deliver(r.parent, SUBSTRUCTURE_NOTIFY, event.into());
        Ok(())
    }

    fn set_attributes(
        &mut self,
        i: usize,
        id: u32,
        v: &xproto::ChangeWindowAttributesAux,
    ) -> Result {
        if let Some(mask) = v.event_mask {
            let mask = u32::from(mask);
            // One window manager for the children of a window.
            if mask & SUBSTRUCTURE_REDIRECT != 0
                && self
                    .need_window(id)?
                    .masks
                    .iter()
                    .any(|m| m.0 != i && m.1 & SUBSTRUCTURE_REDIRECT != 0)
            {
                return Err(Error(ACCESS, id));
            }
        }
        let background = match (v.background_pixmap, v.background_pixel) {
            (_, Some(pixel)) => Some(Background::Pixel(pixel)),
            (Some(0), None) => Some(Background::None),
            (Some(1), None) => Some(Background::Parent),
            (Some(p), None) => Some(Background::Pixmap(Rc::new(self.image(p)?.clone()))),
            (None, None) => None,
        };
        if let Some(c) = v.cursor.filter(|&c| c != 0)
            && !matches!(self.resources.get(&c), Some(Resource::Cursor(_)))
        {
            return Err(Error(CURSOR_ERROR, c));
        }
        let Some(w) = self.window_mut(id) else {
            return Err(Error(WINDOW, id));
        };
        if let Some(b) = background {
            w.background = b;
        }
        if let Some(g) = v.bit_gravity {
            w.bit_gravity = u32::from(g);
        }
        if let Some(p) = v.border_pixel {
            w.border_pixel = p;
        }
        if let Some(o) = v.override_redirect {
            w.override_redirect = o != 0;
        }
        if let Some(mask) = v.event_mask {
            let mask = u32::from(mask);
            w.masks.retain(|m| m.0 != i);
            if mask != 0 {
                w.masks.push((i, mask));
            }
        }
        if let Some(mask) = v.do_not_propogate_mask {
            w.dont_propagate = u32::from(mask);
        }
        if let Some(c) = v.cursor {
            w.cursor = c;
            self.cursor_changed();
        }
        if id == ROOT {
            self.check_window_manager();
        }
        Ok(())
    }

    pub(super) fn viewable(&self, id: u32) -> bool {
        id == ROOT || self.toplevel(id).is_some()
    }

    /// Fills an area of a window with its background.
    pub(super) fn clear(&mut self, id: u32, area: Rect) {
        let Some(w) = self.window(id) else {
            return;
        };
        let area = area.intersect(w.img.bounds());
        let (mut background, mut origin) = (w.background.clone(), (0, 0));
        let mut up = id;
        for _ in 0..16 {
            if !matches!(background, Background::Parent) {
                break;
            }
            let Some(w) = self.window(up) else {
                return;
            };
            origin = (origin.0 + w.x + w.border, origin.1 + w.y + w.border);
            up = w.parent;
            let Some(p) = self.window(up) else {
                return;
            };
            background = p.background.clone();
        }
        let mut gc = Gc::new(32);
        match background {
            Background::Pixel(p) => gc.fg = p,
            Background::Pixmap(tile) => {
                gc.fill_style = 1;
                gc.tile = Some(tile);
                gc.ts = (-origin.0, -origin.1);
            }
            Background::None | Background::Parent => return,
        }
        if let Some(w) = self.window_mut(id) {
            Painter::new(&mut w.img, &gc).fill_rect(area);
        }
    }

    /// Paints the background after the window went from the size `had` to its current one. A
    /// program that asked for NorthWest (or Static) gravity keeps its content and gets only
    /// the new strips painted; for the others it is discarded, as the protocol allows, so that
    /// what is drawn again on the Expose does not land on top of the old picture.
    pub(super) fn clear_resized(&mut self, id: u32, had: (i32, i32)) {
        let Some(w) = self.window(id) else {
            return;
        };
        let (width, height) = (w.w, w.h);
        if !matches!(w.bit_gravity, 1 | 10) {
            let all = w.rect();
            if let Some(w) = self.window_mut(id) {
                w.discard();
            }
            self.clear(id, all);
            return;
        }
        for area in [
            Rect {
                x: had.0,
                y: 0,
                w: width - had.0,
                h: height,
            },
            Rect {
                x: 0,
                y: had.1,
                w: width.min(had.0),
                h: height - had.1,
            },
        ] {
            if area.w > 0 && area.h > 0 {
                self.clear(id, area);
            }
        }
    }

    pub(super) fn expose(&mut self, window: u32, area: Rect) {
        if area.w <= 0 || area.h <= 0 {
            return;
        }
        let event = xproto::ExposeEvent {
            response_type: xproto::EXPOSE_EVENT,
            sequence: 0,
            window,
            x: area.x as u16,
            y: area.y as u16,
            width: area.w as u16,
            height: area.h as u16,
            count: 0,
        };
        self.deliver(window, EXPOSURE, event.into());
    }

    /// A window and its children came into view: background, then the programs draw.
    fn shown_first(&mut self, id: u32, depth: u32) {
        let Some(w) = self.window(id) else {
            return;
        };
        let (area, children, input_only) = (w.rect(), w.children.clone(), w.input_only);
        if !input_only {
            self.clear(id, area);
            let visibility = xproto::VisibilityNotifyEvent {
                response_type: xproto::VISIBILITY_NOTIFY_EVENT,
                sequence: 0,
                window: id,
                state: xproto::Visibility::UNOBSCURED,
            };
            self.deliver(id, VISIBILITY, visibility.into());
            self.expose(id, area);
        }
        if depth < 32 {
            for child in children {
                if self.window(child).is_some_and(|c| c.mapped) {
                    self.shown_first(child, depth + 1);
                }
            }
        }
    }

    /// Tells the window and its parent's watchers of a change to it.
    fn structure<E>(&mut self, window: u32, event: impl Fn(u32) -> E)
    where
        E: Into<[u8; 32]>,
    {
        let Some(parent) = self.window(window).map(|w| w.parent) else {
            return;
        };
        self.deliver(window, STRUCTURE_NOTIFY, event(window).into());
        self.deliver(parent, SUBSTRUCTURE_NOTIFY, event(parent).into());
    }

    pub(super) fn map(&mut self, id: u32) {
        let Some(w) = self.window_mut(id) else {
            return;
        };
        if w.mapped || id == ROOT {
            return;
        }
        w.mapped = true;
        let (parent, override_redirect) = (w.parent, w.override_redirect);
        let toplevel = parent == ROOT;
        // What a window manager does, when the server is the one.
        let manage = toplevel && !override_redirect && !self.desktop;
        if manage {
            self.set_wm_state(id, 1);
        }
        self.structure(id, |event| xproto::MapNotifyEvent {
            response_type: xproto::MAP_NOTIFY_EVENT,
            sequence: 0,
            event,
            window: id,
            override_redirect,
        });
        if manage {
            self.tell_position(id);
        }
        if self.viewable(id) {
            self.shown_first(id, 0);
            self.damage_all(id);
        }
        self.pointer_moved_under();
    }

    pub(super) fn unmap(&mut self, id: u32) {
        let Some(w) = self.window_mut(id) else {
            return;
        };
        if !w.mapped || id == ROOT {
            return;
        }
        let (parent, x, y, border) = (w.parent, w.x, w.y, w.border);
        let area = Rect {
            x,
            y,
            w: w.w + 2 * border,
            h: w.h + 2 * border,
        };
        if parent == ROOT && !self.desktop {
            self.hide(id);
        } else {
            self.damage(parent, area);
        }
        self.structure(id, |event| xproto::UnmapNotifyEvent {
            response_type: xproto::UNMAP_NOTIFY_EVENT,
            sequence: 0,
            event,
            window: id,
            from_configure: false,
        });
        if let Some(w) = self.window_mut(id) {
            w.mapped = false;
        }
        if parent == ROOT && !self.desktop {
            self.set_wm_state(id, 0);
        }
        self.unviewable(id);
    }

    pub(super) fn destroy(&mut self, id: u32) {
        if id == ROOT || id == CLIP_WINDOW || self.window(id).is_none() {
            return;
        }
        self.unmap(id);
        let children = self
            .window(id)
            .map_or_else(Vec::new, |w| w.children.clone());
        for child in children {
            self.destroy(child);
        }
        self.structure(id, |event| xproto::DestroyNotifyEvent {
            response_type: xproto::DESTROY_NOTIFY_EVENT,
            sequence: 0,
            event,
            window: id,
        });
        if let Some(Resource::Window(w)) = self.resources.remove(&id)
            && let Some(parent) = self.window_mut(w.parent)
        {
            parent.children.retain(|&c| c != id);
        }
        self.window_destroyed(id);
    }

    pub(super) fn reparent(&mut self, id: u32, parent: u32, x: i32, y: i32) -> Result {
        let w = self.need_window(id)?;
        let (mapped, old, override_redirect) = (w.mapped, w.parent, w.override_redirect);
        // Not under itself.
        let mut up = parent;
        for _ in 0..64 {
            if up == id {
                return Err(Error(MATCH, parent));
            }
            up = self.window(up).map_or(0, |w| w.parent);
        }
        if id == ROOT {
            return Err(Error(MATCH, id));
        }
        self.unmap(id);
        let event = |event| xproto::ReparentNotifyEvent {
            response_type: xproto::REPARENT_NOTIFY_EVENT,
            sequence: 0,
            event,
            window: id,
            parent,
            x: x as i16,
            y: y as i16,
            override_redirect,
        };
        self.deliver(old, SUBSTRUCTURE_NOTIFY, event(old).into());
        if let Some(p) = self.window_mut(old) {
            p.children.retain(|&c| c != id);
        }
        if let Some(p) = self.window_mut(parent) {
            p.children.push(id);
        }
        if let Some(w) = self.window_mut(id) {
            (w.parent, w.x, w.y) = (parent, x, y);
        }
        self.structure(id, event);
        if mapped {
            self.map(id);
        }
        Ok(())
    }

    fn configure_window(&mut self, id: u32, v: &xproto::ConfigureWindowAux) {
        if id == ROOT {
            return;
        }
        let Some(w) = self.window(id) else {
            return;
        };
        let (parent, mapped) = (w.parent, w.mapped);
        // A normal window of the screen is placed by the user.
        let managed = parent == ROOT && !w.override_redirect && !self.desktop;
        let x = v.x.filter(|_| !managed).unwrap_or(w.x);
        let y = v.y.filter(|_| !managed).unwrap_or(w.y);
        let width = v.width.map_or(w.w, |v| v.clamp(1, 32767) as i32);
        let height = v.height.map_or(w.h, |v| v.clamp(1, 32767) as i32);
        let border = v.border_width.map_or(w.border, |v| v.min(1024) as i32);
        let old = Rect {
            x: w.x,
            y: w.y,
            w: w.w + 2 * w.border,
            h: w.h + 2 * w.border,
        };
        let resized = (width, height) != (w.w, w.h);
        let moved = (x, y) != (w.x, w.y);
        let had = (w.w, w.h);
        if let Some(mode) = v.stack_mode {
            self.restack(id, u32::from(mode), v.sibling);
        }
        if let Some(w) = self.window_mut(id) {
            (w.x, w.y, w.w, w.h, w.border) = (x, y, width, height, border);
            if resized && !w.input_only {
                w.img.resize(width, height);
            }
        }
        if resized {
            self.clear_resized(id, had);
        }
        if managed {
            self.tell_position(id);
        } else {
            self.configure_notify(id, false);
        }
        if mapped {
            if parent == ROOT && !self.desktop {
                if moved {
                    self.moved_toplevel(id);
                }
            } else {
                self.damage(parent, old);
            }
            self.damage_all(id);
            if resized && self.viewable(id) {
                let area = Rect {
                    x: 0,
                    y: 0,
                    w: width,
                    h: height,
                };
                self.expose(id, area);
            }
        }
        self.pointer_moved_under();
    }

    fn restack(&mut self, id: u32, mode: u32, sibling: Option<u32>) {
        let Some(parent) = self.window(id).map(|w| w.parent) else {
            return;
        };
        let Some(p) = self.window_mut(parent) else {
            return;
        };
        p.children.retain(|&c| c != id);
        let at = sibling.and_then(|s| p.children.iter().position(|&c| c == s));
        // Above, Below; TopIf, BottomIf and Opposite as if the window were covered.
        let at = match mode {
            1 => at.unwrap_or(0),
            3 => 0,
            _ => at.map_or(p.children.len(), |k| k + 1),
        };
        p.children.insert(at, id);
        self.damage_all(id);
    }

    /// ConfigureNotify of a window: `synthetic`, as a window manager sends, has the position
    /// on the screen.
    pub(super) fn configure_notify(&mut self, id: u32, synthetic: bool) {
        let Some(w) = self.window(id) else {
            return;
        };
        let parent = w.parent;
        let above = self.window(parent).map_or(0, |p| {
            let at = p.children.iter().position(|&c| c == id).unwrap_or(0);
            at.checked_sub(1).map_or(0, |k| p.children[k])
        });
        let Some(w) = self.window(id) else {
            return;
        };
        let mut event = xproto::ConfigureNotifyEvent {
            response_type: xproto::CONFIGURE_NOTIFY_EVENT,
            sequence: 0,
            event: id,
            window: id,
            above_sibling: above,
            x: w.x as i16,
            y: w.y as i16,
            width: w.w as u16,
            height: w.h as u16,
            border_width: w.border as u16,
            override_redirect: w.override_redirect,
        };
        if synthetic {
            event.response_type |= 0x80;
            self.deliver(id, STRUCTURE_NOTIFY, event.into());
        } else {
            self.structure(id, |to| {
                let mut e = event;
                e.event = to;
                e
            });
        }
    }

    /// Where a normal window of the screen is, told as the window manager does.
    pub(super) fn tell_position(&mut self, id: u32) {
        self.configure_notify(id, false);
        self.configure_notify(id, true);
    }

    fn no_exposure(&mut self, i: usize, drawable: u32, major: u8) {
        let event = xproto::NoExposureEvent {
            response_type: xproto::NO_EXPOSURE_EVENT,
            sequence: 0,
            drawable,
            minor_opcode: 0,
            major_opcode: major,
        };
        self.event(i, event.into());
    }

    // ───────────── properties ─────────────

    pub(super) fn change_property(
        &mut self,
        window: u32,
        property: u32,
        kind: u32,
        format: u8,
        mode: u8,
        data: &[u8],
    ) -> Result {
        if self.atom_name(property).is_none() {
            return Err(Error(ATOM, property));
        }
        if !matches!(format, 8 | 16 | 32) || mode > 2 {
            return Err(Error(VALUE, format.into()));
        }
        let w = self.window_mut(window).ok_or(Error(WINDOW, window))?;
        let p = w.properties.entry(property).or_insert(Property {
            kind,
            format,
            data: Vec::new(),
        });
        if mode != 0 && !p.data.is_empty() && (p.kind != kind || p.format != format) {
            return Err(Error(MATCH, 0));
        }
        if p.data.len() + data.len() > MAX_REQUEST {
            return Err(Error(ALLOC, 0));
        }
        (p.kind, p.format) = (kind, format);
        match mode {
            0 => p.data = data.to_vec(),
            1 => {
                p.data.splice(0..0, data.iter().copied());
            }
            _ => p.data.extend_from_slice(data),
        }
        self.property_notify(window, property, false);
        self.property_changed(window, property);
        Ok(())
    }

    pub(super) fn delete_property(&mut self, window: u32, property: u32) {
        if self
            .window_mut(window)
            .is_some_and(|w| w.properties.remove(&property).is_some())
        {
            self.property_notify(window, property, true);
            self.property_changed(window, property);
        }
    }

    pub(super) fn property_notify(&mut self, window: u32, atom: u32, deleted: bool) {
        let event = xproto::PropertyNotifyEvent {
            response_type: xproto::PROPERTY_NOTIFY_EVENT,
            sequence: 0,
            window,
            atom,
            time: self.now(),
            state: if deleted {
                xproto::Property::DELETE
            } else {
                xproto::Property::NEW_VALUE
            },
        };
        self.deliver(window, PROPERTY_CHANGE, event.into());
    }

    fn get_property(&mut self, i: usize, r: &xproto::GetPropertyRequest) -> Result {
        let w = self.need_window(r.window)?;
        let Some(p) = w.properties.get(&r.property) else {
            reply!(
                self,
                i,
                xproto::GetPropertyReply {
                    format: 0,
                    type_: 0,
                    bytes_after: 0,
                    value_len: 0,
                    value: Vec::new(),
                }
            );
            return Ok(());
        };
        let (kind, format, total) = (p.kind, p.format, p.data.len());
        let (value, after) = if r.type_ != 0 && r.type_ != kind {
            (Vec::new(), total)
        } else {
            let start = (r.long_offset as usize).saturating_mul(4);
            if start > total {
                return Err(Error(VALUE, r.long_offset));
            }
            let length = (total - start).min((r.long_length as usize).saturating_mul(4));
            (
                p.data[start..start + length].to_vec(),
                total - start - length,
            )
        };
        let delete = r.delete && after == 0 && (r.type_ == 0 || r.type_ == kind);
        reply!(
            self,
            i,
            xproto::GetPropertyReply {
                format,
                type_: kind,
                bytes_after: after as u32,
                value_len: (value.len() / usize::from(format / 8)) as u32,
                value,
            }
        );
        if delete {
            self.delete_property(r.window, r.property);
        }
        Ok(())
    }

    fn send_event(
        &mut self,
        propagate: bool,
        destination: u32,
        mask: u32,
        mut event: [u8; 32],
    ) -> Result {
        let mut to = match destination {
            0 => self.pointer_window(),
            1 => self.focus().0,
            w => w,
        };
        if self.window(to).is_none() {
            return Err(Error(WINDOW, destination));
        }
        let code = event[0] & 0x7f;
        event[0] = code | 0x80;
        if to == ROOT && code == xproto::CLIENT_MESSAGE_EVENT && !self.desktop {
            self.message_to_manager(&event);
        }
        if to == CLIP_WINDOW && code == xproto::SELECTION_NOTIFY_EVENT {
            self.selection_arrived(&event);
            return Ok(());
        }
        if to == CLIP_WINDOW && code == xproto::CLIENT_MESSAGE_EVENT {
            self.drag_answer(&event);
            return Ok(());
        }
        if to == dnd::PROXY && code == xproto::CLIENT_MESSAGE_EVENT {
            self.proxy_message(&event);
            return Ok(());
        }
        if mask == 0 {
            // To the client that made the window.
            if let Some(i) = self.client_of(to) {
                self.event(i, event);
            }
            return Ok(());
        }
        for _ in 0..64 {
            let Some(w) = self.window(to) else {
                break;
            };
            if w.masks.iter().any(|m| m.1 & mask != 0) || !propagate {
                self.deliver(to, mask, event);
                break;
            }
            to = w.parent;
        }
        Ok(())
    }

    /// Runs a drawing on a drawable through a GC, and marks what it changed.
    pub(super) fn paint(
        &mut self,
        drawable: u32,
        gc: u32,
        f: impl FnOnce(&mut Painter<'_>),
    ) -> Result {
        let gc = self.gc(gc)?.clone();
        let image = self.image_mut(drawable)?;
        if image.depth != gc.depth {
            return Err(Error(MATCH, 0));
        }
        let mut painter = Painter::new(image, &gc);
        f(&mut painter);
        let damage = painter.damage;
        self.damage(drawable, damage);
        Ok(())
    }
}

/// The points of a request, absolute.
fn points(list: &[xproto::Point], relative: bool) -> Vec<(i32, i32)> {
    let mut at = (0i32, 0i32);
    list.iter()
        .map(|p| {
            let p = (i32::from(p.x), i32::from(p.y));
            at = if relative {
                (at.0.saturating_add(p.0), at.1.saturating_add(p.1))
            } else {
                p
            };
            at
        })
        .collect()
}

/// The channels of a pixel in the 16 bits of the protocol.
fn wide_channels(pixel: u32) -> [u16; 3] {
    [pixel >> 16, pixel >> 8, pixel].map(|c| (c & 0xff) as u16 * 0x101)
}
