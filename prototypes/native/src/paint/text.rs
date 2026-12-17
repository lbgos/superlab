use super::STYLE;
use super::cache::{Cache, Map, Weigh};
use crate::settings::config::Face;
use ab_glyph::{Font, FontVec, GlyphId, PxScale, VariableFont, point};

// Resolve fonts once at startup. Only load faces from OS-managed directories.
fn load_font(path: &str) -> Option<FontVec> {
    FontVec::try_from_vec(std::fs::read(path).ok()?).ok()
}

fn system_font(bold: bool) -> Option<FontVec> {
    #[cfg(target_os = "windows")]
    let paths = [[r"C:\Windows\Fonts\segoeui.ttf", r"C:\Windows\Fonts\segoeuib.ttf"]];
    #[cfg(target_os = "macos")]
    let paths = [["/System/Library/Fonts/SFNS.ttf"; 2]];
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let paths = [
        ["/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf"],
        ["/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf", "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans-Bold.ttf"],
        ["/usr/share/fonts/TTF/DejaVuSans.ttf", "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf"],
        ["/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf", "/usr/share/fonts/truetype/noto/NotoSans-Bold.ttf"],
        ["/usr/share/fonts/noto/NotoSans-Regular.ttf", "/usr/share/fonts/noto/NotoSans-Bold.ttf"],
        [
            "/usr/share/fonts/truetype/liberation2/LiberationSans-Regular.ttf",
            "/usr/share/fonts/truetype/liberation2/LiberationSans-Bold.ttf",
        ],
    ];
    let mut font = paths.into_iter().find_map(|pair| load_font(pair[usize::from(bold)]))?;
    font.set_variation(b"wght", if bold { 620. } else { 450. });
    Some(font)
}

fn symbols() -> Option<FontVec> {
    #[cfg(target_os = "windows")]
    let paths = [r"C:\Windows\Fonts\seguisym.ttf"];
    #[cfg(target_os = "macos")]
    let paths = ["/System/Library/Fonts/Apple Symbols.ttf"];
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let paths = [
        "/usr/share/fonts/truetype/noto/NotoSansSymbols2-Regular.ttf",
        "/usr/share/fonts/noto/NotoSansSymbols2-Regular.ttf",
    ];
    paths.into_iter().find_map(load_font)
}

/// Horizontal subpixel positions per pixel. Glyphs land within 1/8 px of their exact pen position.
const SUBPIXEL: f32 = 4.;
/// Coverage bytes kept per cache generation. Two generations bound the cache near 8 MiB.
const GENERATION: usize = 4 << 20;
const LOOKUPS: usize = 1 << 16;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextStyle {
    Normal,
    Strong,
    Display,
    Emphasis,
    Mono,
}

fn alternate(style: TextStyle) -> Option<FontVec> {
    #[cfg(target_os = "windows")]
    let paths = [[r"C:\Windows\Fonts\consola.ttf", r"C:\Windows\Fonts\segoeuii.ttf"]];
    #[cfg(target_os = "macos")]
    let paths = [["/System/Library/Fonts/Monaco.ttf", "/System/Library/Fonts/Supplemental/Arial Italic.ttf"]];
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let paths = [
        [
            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Oblique.ttf",
        ],
        [
            "/usr/share/fonts/truetype/liberation2/LiberationMono-Regular.ttf",
            "/usr/share/fonts/truetype/liberation2/LiberationSans-Italic.ttf",
        ],
        [
            "/usr/share/fonts/truetype/liberation/LiberationMono-Regular.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Italic.ttf",
        ],
    ];
    paths.into_iter().find_map(|pair| load_font(pair[usize::from(style == TextStyle::Emphasis)]))
}

const FACES: usize = 7;
const MONO: u8 = 5;
const ITALIC: u8 = 6;
const INTER: u8 = 0;
const SYSTEM: u8 = 2;
const SYMBOLS: u8 = 4;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    face: u8,
    id: u16,
    px: u32,
    sub: u8,
}

pub(super) struct Bitmap {
    pub left: i32,
    pub top: i32,
    pub width: usize,
    pub coverage: Box<[u8]>,
}

impl Weigh for Bitmap {
    fn bytes(&self) -> usize {
        self.coverage.len()
    }
}

#[derive(Clone, Copy)]
pub(super) struct Glyph {
    face: u8,
    id: GlyphId,
}

pub(super) struct Text {
    faces: [Option<FontVec>; FACES],
    tried: [bool; FACES],
    chars: Map<(char, u8, bool), (u8, GlyphId)>,
    advances: Map<(u8, u16), f32>,
    glyphs: Cache<Key, Bitmap>,
}

/// Per-call layout state: the face order and pixel scale of each face at this size.
pub(super) struct Run {
    tracking: f32,
    order: [Option<u8>; 4],
    system_first: bool,
    px: [Option<PxScale>; FACES],
}

impl Text {
    pub fn new(inter: &[u8]) -> Self {
        let [regular, bold] = [450., 620.].map(|weight| {
            let mut font = FontVec::try_from_vec(inter.to_vec()).unwrap();
            font.set_variation(b"wght", weight);
            Some(font)
        });
        let [system, system_bold] = [false, true].map(system_font);
        Self {
            faces: [regular, bold, system, system_bold, symbols(), None, None],
            tried: [false; FACES],
            chars: Map::default(),
            advances: Map::default(),
            glyphs: Cache::new(GENERATION),
        }
    }

    pub fn run(&mut self, scale: f32, size: i32, style: TextStyle) -> Run {
        let bold = u8::from(
            matches!(style, TextStyle::Strong | TextStyle::Display) || (style == TextStyle::Normal && size >= 17),
        );
        let system = if self.faces[(SYSTEM + bold) as usize].is_some() {
            Some(SYSTEM + bold)
        } else {
            self.faces[SYSTEM as usize].as_ref().map(|_| SYSTEM)
        };
        let symbols = self.faces[SYMBOLS as usize].as_ref().map(|_| SYMBOLS);
        let mut order = [Some(INTER + bold), system, symbols, None];
        let system_first = STYLE.get().appearance.font == Face::System && system.is_some();
        if system_first {
            order.swap(0, 1);
        }
        if matches!(style, TextStyle::Mono | TextStyle::Emphasis) {
            let face = if style == TextStyle::Mono { MONO } else { ITALIC };
            let i = face as usize;
            if !self.tried[i] {
                self.faces[i] = alternate(style);
                self.tried[i] = true;
            }
            if self.faces[i].is_some() {
                order.rotate_right(1);
                order[0] = Some(face);
            }
        }
        let px = std::array::from_fn(|face| {
            let font = self.faces[face].as_ref()?;
            font.pt_to_px_scale(size as f32 * scale * 0.75)
        });
        let tracking = if style == TextStyle::Display { -0.042 * size as f32 * scale } else { 0. };
        Run { order, system_first, px, tracking }
    }

    fn font(&self, face: u8) -> &FontVec {
        self.faces[face as usize].as_ref().expect("a placed glyph names a loaded face")
    }

    /// The first face in fallback order that has the character, else the primary face's notdef.
    fn place(&mut self, run: &Run, ch: char) -> (u8, GlyphId) {
        let primary = run.order[0].expect("Inter is always loaded");
        let key = (ch, primary, run.system_first);
        if let Some(&placed) = self.chars.get(&key) {
            return placed;
        }
        let mut placed = (primary, self.font(primary).glyph_id(ch));
        if placed.1.0 == 0 {
            for face in run.order[1..].iter().flatten() {
                let id = self.font(*face).glyph_id(ch);
                if id.0 != 0 {
                    placed = (*face, id);
                    break;
                }
            }
        }
        if self.chars.len() >= LOOKUPS {
            self.chars.clear();
        }
        self.chars.insert(key, placed);
        placed
    }

    /// The same advance ab_glyph's PxScaleFont::h_advance computes, from a cached unscaled value.
    fn advance(&mut self, run: &Run, face: u8, id: GlyphId) -> f32 {
        let font = self.faces[face as usize].as_ref().unwrap();
        let unscaled = match self.advances.get(&(face, id.0)) {
            Some(&v) => v,
            None => {
                let v = font.h_advance_unscaled(id);
                if self.advances.len() >= LOOKUPS {
                    self.advances.clear();
                }
                self.advances.insert((face, id.0), v);
                v
            }
        };
        let px = run.px[face as usize].unwrap();
        (px.x / font.height_unscaled() * unscaled + run.tracking).max(0.)
    }

    /// Advances of each character in device pixels.
    pub fn advances<'a>(&'a mut self, run: &'a Run, text: &'a str) -> impl Iterator<Item = f32> + 'a {
        text.chars().map(move |ch| {
            let (face, id) = self.place(run, ch);
            self.advance(run, face, id)
        })
    }

    /// The face, glyph and device-pixel advance of one character.
    pub fn layout(&mut self, run: &Run, ch: char) -> (Glyph, f32) {
        let (face, id) = self.place(run, ch);
        (Glyph { face, id }, self.advance(run, face, id))
    }

    /// The coverage of a glyph whose pen sits at device x, and the integer pen pixel it was cut for.
    pub fn bitmap(&mut self, run: &Run, glyph: Glyph, x: f32) -> Option<(i32, &Bitmap)> {
        let px = run.px[glyph.face as usize].unwrap();
        let mut pen = x.floor();
        let mut sub = ((x - pen) * SUBPIXEL).round();
        if sub >= SUBPIXEL {
            pen += 1.;
            sub = 0.;
        }
        let key = Key { face: glyph.face, id: glyph.id.0, px: px.x.to_bits(), sub: sub as u8 };
        let font = self.faces[glyph.face as usize].as_ref().expect("a placed glyph names a loaded face");
        let bitmap = self.glyphs.get(key, || rasterize(font, glyph.id, px, sub / SUBPIXEL));
        (!bitmap.coverage.is_empty()).then_some((pen as i32, bitmap))
    }

    #[cfg(test)]
    pub fn faces(&self) -> &[Option<FontVec>; FACES] {
        &self.faces
    }

    #[cfg(test)]
    pub fn cached_bytes(&self) -> usize {
        self.glyphs.bytes()
    }
}

fn rasterize(font: &FontVec, id: GlyphId, px: PxScale, offset: f32) -> Bitmap {
    let glyph = id.with_scale_and_position(px, point(offset, 0.));
    let Some(outline) = font.outline_glyph(glyph) else {
        return Bitmap { left: 0, top: 0, width: 0, coverage: Box::new([]) };
    };
    let bounds = outline.px_bounds();
    let width = bounds.width() as usize;
    let mut coverage = vec![0u8; width * bounds.height() as usize];
    outline.draw(|x, y, a| {
        coverage[y as usize * width + x as usize] = (a.min(1.) * 255. + 0.5) as u8;
    });
    Bitmap { left: bounds.min.x as i32, top: bounds.min.y as i32, width, coverage: coverage.into() }
}

#[test]
fn styled_prefixes_match_painted_text() {
    use super::{Canvas, WHITE};
    let mut c = Canvas::new();
    for scale in [1., 1.25, 1.75, 2.] {
        c.start(600, 100, scale);
        for style in [TextStyle::Display, TextStyle::Strong, TextStyle::Mono, TextStyle::Emphasis, TextStyle::Normal] {
            let font = (15, style);
            let text = "Café Київ abc_d → 23";
            for max in [0, 35, 83, 260] {
                let (n, w) = c.fit_text(font, text, max);
                assert!(text.is_char_boundary(n) && w <= max);
                assert_eq!(c.styled_text(4, 28, font, WHITE, text, max), 4 + w);
                assert_eq!(c.fit_text(font, &text[..n], max), (n, w));
            }
        }
    }
}
