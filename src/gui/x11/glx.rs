//! GLX, as far as a program that renders on its own side needs it. Mesa draws with the processor
//! into its own memory and puts the picture with `PutImage` or MIT-SHM: the server only says which
//! configurations there are and accepts the ids of contexts and drawables. There is no indirect
//! rendering, as in the X servers of today.

use super::{Error, IMPLEMENTATION, LENGTH, Resource, Result, VALUE, VISUAL, VISUAL_ARGB, X11};
use std::collections::HashMap;

pub const GLX: u8 = 136;
pub const GLX_EVENT: u8 = 100;
pub const GLX_ERROR: u8 = 160;

const VENDOR: u32 = 1;
const VERSION: u32 = 2;
const EXTENSIONS: u32 = 3;

const SERVER_EXTENSIONS: &str = "GLX_ARB_create_context GLX_ARB_create_context_no_error \
    GLX_ARB_create_context_profile GLX_EXT_create_context_es_profile \
    GLX_EXT_create_context_es2_profile GLX_ARB_framebuffer_sRGB GLX_ARB_multisample \
    GLX_EXT_visual_info GLX_EXT_visual_rating GLX_SGIX_fbconfig GLX_SGI_make_current_read ";

// Attributes of a configuration and of a drawable.
const BUFFER_SIZE: u32 = 2;
const LEVEL: u32 = 3;
const DOUBLEBUFFER: u32 = 5;
const STEREO: u32 = 6;
const AUX_BUFFERS: u32 = 7;
const RED_SIZE: u32 = 8;
const DEPTH_SIZE: u32 = 12;
const STENCIL_SIZE: u32 = 13;
const ACCUM_RED_SIZE: u32 = 14;
const CONFIG_CAVEAT: u32 = 0x20;
const X_VISUAL_TYPE: u32 = 0x22;
const TRANSPARENT_TYPE: u32 = 0x23;
const NONE: u32 = 0x8000;
const TRUE_COLOR: u32 = 0x8002;
const VISUAL_ID: u32 = 0x800B;
const DRAWABLE_TYPE: u32 = 0x8010;
const RENDER_TYPE: u32 = 0x8011;
const X_RENDERABLE: u32 = 0x8012;
const FBCONFIG_ID: u32 = 0x8013;
const MAX_PBUFFER_WIDTH: u32 = 0x8016;
const MAX_PBUFFER_HEIGHT: u32 = 0x8017;
const MAX_PBUFFER_PIXELS: u32 = 0x8018;
const WIDTH: u32 = 0x801D;
const HEIGHT: u32 = 0x801E;
const FRAMEBUFFER_SRGB_CAPABLE: u32 = 0x20B2;
const PBUFFER_HEIGHT: u32 = 0x8040;
const PBUFFER_WIDTH: u32 = 0x8041;

/// The ids of the configurations start here.
const FIRST_CONFIG: u32 = 0x100;

struct Config {
    id: u32,
    visual: u32,
    alpha: u32,
    double: u32,
    depth: u32,
    stencil: u32,
}

fn configs() -> Vec<Config> {
    let mut list = Vec::new();
    for (visual, alpha) in [(VISUAL, 0), (VISUAL_ARGB, 8)] {
        for double in [1, 0] {
            for (depth, stencil) in [(24, 8), (16, 0), (0, 0)] {
                list.push(Config {
                    id: FIRST_CONFIG + list.len() as u32,
                    visual,
                    alpha,
                    double,
                    depth,
                    stencil,
                });
            }
        }
    }
    list
}

/// A GLX drawable: the X drawable it stands for, or the size of a buffer off screen.
#[derive(Clone, Copy)]
struct Drawable {
    of: u32,
    size: (u32, u32),
    config: u32,
}

#[derive(Default)]
pub struct State {
    drawables: HashMap<u32, Drawable>,
}

impl X11 {
    pub(super) fn glx(&mut self, i: usize, minor: u8, body: &[u8]) -> Result {
        let word = |n: usize| -> Result<u32> {
            let b = body.get(n * 4..n * 4 + 4).ok_or(Error(LENGTH, 0))?;
            Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        };
        match minor {
            // Requests that only name contexts and hints: the rendering is the program's.
            3 | 4 | 8 | 9 | 10 | 11 | 16 | 20 | 24 | 30 | 33 | 34 | 35 => {}
            // MakeCurrent and MakeContextCurrent: only indirect contexts send them.
            5 | 26 => self.reply_bytes(i, 0, &[1, 0, 0, 0]),
            // IsDirect.
            6 => self.reply_bytes(i, 0, &[1]),
            // QueryVersion.
            7 => self.reply_bytes(i, 0, &words(&[1, 4])),
            // GetVisualConfigs and GetFBConfigs.
            14 => {
                let list = configs();
                let mut props = Vec::new();
                for c in &list {
                    // The first 18 are by position.
                    props.extend([c.visual, 4, 1, 8, 8, 8, c.alpha, 0, 0, 0, 0, c.double, 0]);
                    props.extend([24 + c.alpha, c.depth, c.stencil, 0, 0]);
                }
                reply_configs(self, i, list.len(), 18, &props);
            }
            21 => {
                let list = configs();
                let mut props = Vec::new();
                for c in &list {
                    props.extend(attributes(c));
                }
                let pairs = props.len() / 2 / list.len();
                reply_configs(self, i, list.len(), pairs, &props);
            }
            // QueryExtensionsString and QueryServerString.
            18 => self.glx_string(i, SERVER_EXTENSIONS),
            19 => match word(1)? {
                VENDOR => self.glx_string(i, "Elfo"),
                VERSION => self.glx_string(i, "1.4"),
                EXTENSIONS => self.glx_string(i, SERVER_EXTENSIONS),
                name => return Err(Error(VALUE, name)),
            },
            // CreateGLXPixmap: screen, visual, pixmap, id.
            13 => self.glx_drawable(word(3)?, word(2)?, (0, 0), 0),
            // CreatePixmap and CreateWindow: screen, config, X drawable, id.
            22 | 31 => self.glx_drawable(word(3)?, word(2)?, (0, 0), word(1)?),
            // CreatePbuffer: screen, config, id, then attributes.
            27 => {
                let mut size = (0, 0);
                for n in 0..word(3)? as usize {
                    match word(4 + n * 2)? {
                        PBUFFER_WIDTH => size.0 = word(5 + n * 2)?,
                        PBUFFER_HEIGHT => size.1 = word(5 + n * 2)?,
                        _ => {}
                    }
                }
                self.glx_drawable(word(2)?, 0, size, word(1)?);
            }
            // DestroyGLXPixmap, DestroyPixmap, DestroyPbuffer and DeleteWindow.
            15 | 23 | 28 | 32 => {
                self.glx.drawables.remove(&word(0)?);
            }
            // QueryContext: nothing is known of a context.
            25 => self.reply_bytes(i, 0, &words(&[0])),
            // GetDrawableAttributes.
            29 => {
                let id = word(0)?;
                let known = self.glx.drawables.get(&id).copied();
                let of = known.map_or(id, |d| d.of);
                let size = match self.resources.get(&of) {
                    Some(Resource::Window(w)) => (w.w as u32, w.h as u32),
                    Some(Resource::Pixmap(p)) => (p.w as u32, p.h as u32),
                    _ => known.map_or((0, 0), |d| d.size),
                };
                let config = known.map_or(0, |d| d.config);
                let mut body = words(&[3]);
                body.resize(24, 0);
                body.extend(words(&[WIDTH, size.0, HEIGHT, size.1, FBCONFIG_ID, config]));
                self.reply_bytes(i, 0, &body);
            }
            // VendorPrivateWithReply and UseXFont, which no program that renders here needs.
            _ => return Err(Error(IMPLEMENTATION, u32::from(minor))),
        }
        Ok(())
    }

    fn glx_drawable(&mut self, id: u32, of: u32, size: (u32, u32), config: u32) {
        let d = Drawable { of, size, config };
        self.glx.drawables.insert(id, d);
    }

    fn glx_string(&mut self, i: usize, text: &str) {
        let mut body = words(&[0, text.len() as u32 + 1]);
        body.resize(24, 0);
        body.extend_from_slice(text.as_bytes());
        body.push(0);
        self.reply_bytes(i, 0, &body);
    }
}

fn words(list: &[u32]) -> Vec<u8> {
    list.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn reply_configs(x: &mut X11, i: usize, count: usize, per: usize, props: &[u32]) {
    let mut body = words(&[count as u32, per as u32]);
    body.resize(24, 0);
    body.extend(words(props));
    x.reply_bytes(i, 0, &body);
}

/// The attributes of a configuration, as pairs.
fn attributes(c: &Config) -> Vec<u32> {
    let mut list = vec![
        VISUAL_ID,
        c.visual,
        FBCONFIG_ID,
        c.id,
        X_RENDERABLE,
        1,
        // RGBA; windows, pixmaps and buffers off screen.
        RENDER_TYPE,
        1,
        DRAWABLE_TYPE,
        7,
        X_VISUAL_TYPE,
        TRUE_COLOR,
        CONFIG_CAVEAT,
        NONE,
        TRANSPARENT_TYPE,
        NONE,
        BUFFER_SIZE,
        24 + c.alpha,
        LEVEL,
        0,
        DOUBLEBUFFER,
        c.double,
        STEREO,
        0,
        AUX_BUFFERS,
        0,
        DEPTH_SIZE,
        c.depth,
        STENCIL_SIZE,
        c.stencil,
        FRAMEBUFFER_SRGB_CAPABLE,
        0,
        MAX_PBUFFER_WIDTH,
        4096,
        MAX_PBUFFER_HEIGHT,
        4096,
        MAX_PBUFFER_PIXELS,
        4096 * 4096,
    ];
    for (n, size) in [8, 8, 8, c.alpha].into_iter().enumerate() {
        list.extend([RED_SIZE + n as u32, size, ACCUM_RED_SIZE + n as u32, 0]);
    }
    list
}
