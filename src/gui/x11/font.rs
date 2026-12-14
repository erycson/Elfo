//! The core fonts of X, rendered by Windows from its monospace font: the window server sends
//! the coverage of every character of a size once, and text is drawn from it here.

use super::draw::Painter;
use super::*;
use x11rb_protocol::protocol::xproto;

/// The names listed by `ListFonts`, besides the aliases.
const SIZES: [u32; 8] = [10, 12, 13, 14, 16, 18, 20, 24];
const ALIASES: [&str; 6] = ["fixed", "cursor", "6x13", "7x13", "8x16", "9x15"];

pub struct Font {
    pub ascent: i32,
    pub descent: i32,
    /// Every character has the same.
    pub width: i32,
    /// The coverage of each character, `width` by `ascent + descent`.
    glyphs: HashMap<u16, Vec<u8>>,
    cursor: bool,
}

impl Font {
    /// The `cursor` font, whose characters are cursor shapes.
    pub fn is_cursor(&self) -> bool {
        self.cursor
    }

    /// From the reply to `FONT`: ascent, descent, width, count, then each character.
    fn read(data: &[u8]) -> Option<Font> {
        let word = |at: usize| {
            let b = data.get(at..at + 4)?;
            Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        };
        let side = |at| word(at).filter(|&v| v <= 1024).map(|v| v as i32);
        let (ascent, descent, width) = (side(0)?, side(4)?, side(8)?);
        let size = width as usize * (ascent + descent) as usize;
        let mut glyphs = HashMap::new();
        let mut at = 16;
        for _ in 0..word(12)? {
            let code = u16::try_from(word(at)?).ok()?;
            glyphs.insert(code, data.get(at + 4..at + 4 + size)?.to_vec());
            at += 4 + size;
        }
        Some(Font {
            ascent,
            descent,
            width,
            glyphs,
            cursor: false,
        })
    }
}

/// What a font name asks for.
#[derive(Debug, PartialEq)]
struct Wanted {
    height: u32,
    /// 0: what the height gives.
    width: u32,
    /// 1 bold, 2 italic.
    style: u32,
}

/// Parses an XLFD name, an alias like `9x15`, or `fixed`.
fn parse(name: &str) -> Option<Wanted> {
    let name = name.to_ascii_lowercase();
    let wanted = |height: u32, width, style| {
        Some(Wanted {
            height: height.clamp(6, 96),
            width,
            style,
        })
    };
    if let Some(fields) = name.strip_prefix('-') {
        let fields: Vec<&str> = fields.split('-').collect();
        let number = |k: usize| fields.get(k).and_then(|f| f.parse::<u32>().ok());
        let mut style = 0;
        if fields.get(2).is_some_and(|w| w.contains("bold")) {
            style |= 1;
        }
        if fields.get(3).is_some_and(|&s| s == "i" || s == "o") {
            style |= 2;
        }
        // The pixel size, or the point size in tenths, at 96 dots an inch.
        let height = number(6)
            .filter(|&p| p > 0)
            .or_else(|| number(7).filter(|&p| p > 0).map(|p| p * 96 / 720))
            .unwrap_or(13);
        return wanted(height, 0, style);
    }
    if let Some((w, h)) = name.split_once('x')
        && let (Ok(w), Ok(h)) = (w.parse::<u32>(), h.trim_end_matches('b').parse::<u32>())
    {
        return wanted(h, w.clamp(3, 48), u32::from(name.ends_with('b')));
    }
    matches!(name.as_str(), "fixed" | "variable" | "*").then_some(Wanted {
        height: 13,
        width: 7,
        style: 0,
    })
}

/// Whether a name matches a pattern with `*` and `?`, ignoring case.
fn matches(pattern: &[u8], name: &[u8]) -> bool {
    let (mut p, mut n) = (0, 0);
    let mut star = None;
    while n < name.len() {
        if p < pattern.len() && pattern[p] == b'*' {
            star = Some((p, n));
            p += 1;
        } else if p < pattern.len()
            && (pattern[p] == b'?' || pattern[p].eq_ignore_ascii_case(&name[n]))
        {
            p += 1;
            n += 1;
        } else if let Some((sp, sn)) = star {
            (p, n) = (sp + 1, sn + 1);
            star = Some((sp, sn + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == b'*')
}

fn names(pattern: &[u8], max: u16) -> Vec<String> {
    let mut list: Vec<String> = ALIASES.iter().map(|a| a.to_string()).collect();
    for size in SIZES {
        for (weight, slant) in [("medium", "r"), ("bold", "r"), ("medium", "i")] {
            let (points, width) = (size * 10 * 72 / 96, size * 11 / 2);
            // Programs of a locale without UTF-8 ask for Latin-1, the first 256 characters.
            for registry in ["iso10646-1", "iso8859-1"] {
                list.push(format!(
                    "-misc-fixed-{weight}-{slant}-normal--{size}-{points}-96-96-c-{width}-{registry}"
                ));
            }
        }
    }
    list.retain(|n| matches(pattern, n.as_bytes()));
    list.truncate(max.into());
    list
}

fn char_info(font: &Font) -> xproto::Charinfo {
    xproto::Charinfo {
        left_side_bearing: 0,
        right_side_bearing: font.width as i16,
        character_width: font.width as i16,
        ascent: font.ascent as i16,
        descent: font.descent as i16,
        attributes: 0,
    }
}

impl X11 {
    pub(super) fn open_font(&mut self, name: &str) -> Option<Rc<Font>> {
        if name.eq_ignore_ascii_case("cursor") {
            return Some(Rc::new(Font {
                ascent: 12,
                descent: 4,
                width: 16,
                glyphs: HashMap::new(),
                cursor: true,
            }));
        }
        let wanted = parse(name)?;
        let key = (wanted.height << 8 | wanted.width, wanted.style);
        if let Some(font) = self.fonts.get(&key) {
            return Some(font.clone());
        }
        let data = server::request(FONT, &[wanted.height, wanted.width, wanted.style], &[])?;
        let font = Rc::new(Font::read(&data)?);
        self.fonts.insert(key, font.clone());
        Some(font)
    }

    /// The font of a request that takes a font or a GC.
    pub(super) fn fontable(&mut self, id: u32) -> Result<Rc<Font>> {
        let id = match self.resources.get(&id) {
            Some(Resource::Gc(gc)) => gc.font,
            _ => id,
        };
        match self.resources.get(&id) {
            Some(Resource::Font(f)) => Ok(f.clone()),
            // A GC that was given no font.
            _ if id == 0 => self.open_font("fixed").ok_or(Error(FONT_ERROR, id)),
            _ => Err(Error(FONT_ERROR, id)),
        }
    }

    pub(super) fn query_font(&mut self, i: usize, font: &Font) {
        let bounds = char_info(font);
        self.reply(
            i,
            &xproto::QueryFontReply {
                sequence: 0,
                length: 0,
                min_bounds: bounds,
                max_bounds: bounds,
                min_char_or_byte2: 0,
                max_char_or_byte2: 0xff,
                default_char: 32,
                draw_direction: xproto::FontDraw::LEFT_TO_RIGHT,
                min_byte1: 0,
                max_byte1: if font.cursor { 0 } else { 0x25 },
                all_chars_exist: true,
                font_ascent: font.ascent as i16,
                font_descent: font.descent as i16,
                properties: Vec::new(),
                // Without them, all characters have the metrics of the bounds.
                char_infos: Vec::new(),
            },
        );
    }

    pub(super) fn list_fonts(&mut self, i: usize, pattern: &[u8], max: u16) {
        let names = names(pattern, max)
            .into_iter()
            .map(|n| xproto::Str {
                name: n.into_bytes(),
            })
            .collect();
        self.reply(
            i,
            &xproto::ListFontsReply {
                sequence: 0,
                length: 0,
                names,
            },
        );
    }

    pub(super) fn list_fonts_with_info(&mut self, i: usize, pattern: &[u8], max: u16) {
        let list = names(pattern, max);
        // One reply for each font, then one with an empty name.
        for name in list.into_iter().map(Some).chain([None]) {
            let font = name.as_deref().and_then(|n| self.open_font(n));
            if name.is_some() && font.is_none() {
                continue;
            }
            let bounds = font.as_deref().map(char_info).unwrap_or_default();
            let (ascent, descent) = font.map_or((0, 0), |f| (f.ascent, f.descent));
            self.reply(
                i,
                &xproto::ListFontsWithInfoReply {
                    sequence: 0,
                    length: 0,
                    min_bounds: bounds,
                    max_bounds: bounds,
                    min_char_or_byte2: 0,
                    max_char_or_byte2: if name.is_some() { 0xff } else { 0 },
                    default_char: 0,
                    draw_direction: xproto::FontDraw::LEFT_TO_RIGHT,
                    min_byte1: 0,
                    max_byte1: 0,
                    all_chars_exist: name.is_some(),
                    font_ascent: ascent as i16,
                    font_descent: descent as i16,
                    replies_hint: 0,
                    properties: Vec::new(),
                    name: name.unwrap_or_default().into_bytes(),
                },
            );
        }
    }

    /// The items of a `PolyText` request: strings with their shifts, and font changes.
    pub(super) fn poly_text(
        &mut self,
        drawable: u32,
        gc: u32,
        mut x: i32,
        y: i32,
        items: &[u8],
        wide: bool,
    ) -> Result {
        let mut font = self.fontable(gc)?;
        let size = if wide { 2 } else { 1 };
        let mut at = 0;
        while at + 1 < items.len() {
            let n = items[at];
            if n == 255 {
                let Some(id) = items.get(at + 1..at + 5) else {
                    break;
                };
                let id = u32::from_be_bytes([id[0], id[1], id[2], id[3]]);
                font = self.fontable(id)?;
                let mut changed = self.gc(gc)?.clone();
                changed.font = id;
                self.resources.insert(gc, Resource::Gc(Box::new(changed)));
                at += 5;
                continue;
            }
            x = x.saturating_add(i32::from(items[at + 1] as i8));
            let Some(bytes) = items.get(at + 2..at + 2 + usize::from(n) * size) else {
                break;
            };
            let text: Vec<u16> = bytes
                .chunks_exact(size)
                .map(|c| c.iter().fold(0, |v, &b| v << 8 | u16::from(b)))
                .collect();
            self.paint(drawable, gc, |p| glyphs(p, &font, x, y, &text))?;
            x = x.saturating_add(text.len() as i32 * font.width);
            at += 2 + bytes.len();
        }
        Ok(())
    }

    /// `ImageText`: the background of the cells, then the text over it, without the GC's
    /// function and fill style.
    pub(super) fn image_text(
        &mut self,
        drawable: u32,
        gc: u32,
        x: i32,
        y: i32,
        text: &[u16],
    ) -> Result {
        let font = self.fontable(gc)?;
        let mut plain = self.gc(gc)?.clone();
        (plain.function, plain.fill_style) = (3, 0);
        let mut back = plain.clone();
        back.fg = back.bg;
        let cells = Rect {
            x,
            y: y - font.ascent,
            w: text.len() as i32 * font.width,
            h: font.ascent + font.descent,
        };
        let image = self.image_mut(drawable)?;
        if image.depth != plain.depth {
            return Err(Error(MATCH, 0));
        }
        Painter::new(image, &back).fill_rect(cells);
        glyphs(&mut Painter::new(image, &plain), &font, x, y, text);
        self.damage(drawable, cells);
        Ok(())
    }
}

fn glyphs(painter: &mut Painter<'_>, font: &Font, x: i32, y: i32, text: &[u16]) {
    for (k, code) in text.iter().enumerate() {
        if let Some(coverage) = font.glyphs.get(code) {
            let at = x.saturating_add(k as i32 * font.width);
            painter.glyph(at, y - font.ascent, font.width, coverage);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Wanted, matches, parse};

    #[test]
    fn font_names_give_sizes_and_styles() {
        let size = |height, width, style| {
            Some(Wanted {
                height,
                width,
                style,
            })
        };
        assert_eq!(parse("fixed"), size(13, 7, 0));
        assert_eq!(parse("9x15"), size(15, 9, 0));
        assert_eq!(
            parse("-*-helvetica-bold-o-normal--18-*-*-*-*-*-*-*"),
            size(18, 0, 3)
        );
        assert_eq!(parse("-*-*-*-*-*--*-120-*-*-*-*-*-*"), size(16, 0, 0));
        assert_eq!(parse("nonesuch"), None);
        assert!(matches(b"-*-FIXED-*", b"-misc-fixed-medium"));
        assert!(matches(b"?x1*", b"6x13"));
        assert!(!matches(b"fix", b"fixed"));
    }
}
