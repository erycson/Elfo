//! Regions of the SHAPE and XFIXES extensions: sets of pixels kept as rectangles that do not
//! overlap.

use crate::gui::server::Rect;

/// Most rectangles a region keeps; what a program builds past this is dropped.
const MAX_RECTS: usize = 1 << 16;

#[derive(Clone, Default, PartialEq)]
pub struct Region(Vec<Rect>);

fn empty(r: Rect) -> bool {
    r.w <= 0 || r.h <= 0
}

/// What of `a` is outside `b`: up to four rectangles.
fn outside(a: Rect, b: Rect, out: &mut Vec<Rect>) {
    let i = a.intersect(b);
    if empty(i) {
        out.push(a);
        return;
    }
    let (right, bottom) = (a.x + a.w, a.y + a.h);
    for r in [
        Rect { h: i.y - a.y, ..a },
        Rect {
            y: i.y + i.h,
            h: bottom - (i.y + i.h),
            ..a
        },
        Rect {
            x: a.x,
            y: i.y,
            w: i.x - a.x,
            h: i.h,
        },
        Rect {
            x: i.x + i.w,
            y: i.y,
            w: right - (i.x + i.w),
            h: i.h,
        },
    ] {
        if !empty(r) {
            out.push(r);
        }
    }
}

impl Region {
    pub fn rect(r: Rect) -> Region {
        Region(if empty(r) { Vec::new() } else { vec![r] })
    }

    pub fn new(rects: impl IntoIterator<Item = Rect>) -> Region {
        let mut out = Region::default();
        for r in rects {
            out.add(r);
        }
        out
    }

    /// The pixels set in a bitmap, row by row; equal runs of rows that follow become one
    /// rectangle.
    pub fn from_bitmap(width: i32, height: i32, set: impl Fn(i32, i32) -> bool) -> Region {
        let mut done: Vec<Rect> = Vec::new();
        // The rectangles that reach the row above.
        let mut open: Vec<Rect> = Vec::new();
        for y in 0..height {
            let mut runs = Vec::new();
            let mut x = 0;
            while x < width {
                if set(x, y) {
                    let start = x;
                    while x < width && set(x, y) {
                        x += 1;
                    }
                    runs.push((start, x - start));
                }
                x += 1;
            }
            let mut next = Vec::with_capacity(runs.len());
            for (x, w) in runs {
                match open.iter().position(|r| r.x == x && r.w == w) {
                    Some(k) => {
                        let mut r = open.swap_remove(k);
                        r.h += 1;
                        next.push(r);
                    }
                    None => next.push(Rect { x, y, w, h: 1 }),
                }
            }
            done.append(&mut open);
            open = next;
            if done.len() + open.len() > MAX_RECTS {
                break;
            }
        }
        done.append(&mut open);
        done.sort_by_key(|r| (r.y, r.x));
        Region(done)
    }

    pub fn rects(&self) -> &[Rect] {
        &self.0
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        self.0
            .iter()
            .any(|r| x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h)
    }

    /// The smallest rectangle that has the region.
    pub fn extents(&self) -> Rect {
        let none = Rect {
            x: 0,
            y: 0,
            w: 0,
            h: 0,
        };
        self.0.iter().fold(none, |a, &b| a.union(b))
    }

    /// Adds a rectangle: only what is not there yet.
    fn add(&mut self, r: Rect) {
        if empty(r) || self.0.len() >= MAX_RECTS {
            return;
        }
        let mut parts = vec![r];
        for &have in &self.0 {
            let mut left = Vec::with_capacity(parts.len());
            for p in parts {
                outside(p, have, &mut left);
            }
            parts = left;
            if parts.is_empty() {
                return;
            }
        }
        self.0.append(&mut parts);
    }

    pub fn offset(&self, x: i32, y: i32) -> Region {
        Region(
            self.0
                .iter()
                .map(|r| Rect {
                    x: r.x.saturating_add(x),
                    y: r.y.saturating_add(y),
                    ..*r
                })
                .collect(),
        )
    }

    pub fn union(&self, o: &Region) -> Region {
        let mut out = self.clone();
        for &r in &o.0 {
            out.add(r);
        }
        out
    }

    pub fn intersect(&self, o: &Region) -> Region {
        let mut out = Vec::new();
        for &a in &self.0 {
            for &b in &o.0 {
                let i = a.intersect(b);
                if !empty(i) && out.len() < MAX_RECTS {
                    out.push(i);
                }
            }
        }
        Region(out)
    }

    pub fn subtract(&self, o: &Region) -> Region {
        let mut parts = self.0.clone();
        for &b in &o.0 {
            let mut left = Vec::with_capacity(parts.len());
            for p in parts {
                outside(p, b, &mut left);
            }
            left.truncate(MAX_RECTS);
            parts = left;
        }
        Region(parts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    fn area(r: &Region) -> i32 {
        r.rects().iter().map(|r| r.w * r.h).sum()
    }

    #[test]
    fn regions_are_sets_of_pixels() {
        let a = Region::rect(rect(0, 0, 10, 10));
        let b = Region::rect(rect(5, 5, 10, 10));
        assert_eq!(area(&a.union(&b)), 175);
        assert_eq!(area(&a.intersect(&b)), 25);
        assert_eq!(area(&a.subtract(&b)), 75);
        assert!(a.subtract(&a).rects().is_empty());
        assert!(!a.subtract(&b).contains(7, 7));
        assert!(a.union(&b).offset(1, 1).contains(15, 15));
    }

    #[test]
    fn a_bitmap_becomes_rectangles() {
        // A ring of one pixel around a 4x4 square.
        let ring = Region::from_bitmap(4, 4, |x, y| x == 0 || y == 0 || x == 3 || y == 3);
        assert_eq!(area(&ring), 12);
        assert_eq!(ring.rects().len(), 4);
        assert!(ring.contains(0, 2) && !ring.contains(1, 1));
    }
}
