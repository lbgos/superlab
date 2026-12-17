use super::config::{Accent, Appearance, Background, Theme};

// Same order as the scoped preview tokens in web/theme.css.
impl Theme {
    pub fn swatch(self, light: bool) -> [u32; 6] {
        use Theme::*;
        match (self, light) {
            (Obsidian, false) => [0x0d0f12, 0x14171b, 0xf2f4f7, 0x68ebc1, 0xa4b0ff, 0xffb078],
            (Obsidian, true) => [0xffffff, 0xeff3f5, 0x18222e, 0x00755b, 0x4952af, 0x9b461b],
            (Dusk, false) => [0x19181f, 0x262130, 0xf2eff7, 0xc4a8fb, 0x81ceff, 0xf79aba],
            (Dusk, true) => [0xfcfbff, 0xece6f5, 0x281e46, 0x7043aa, 0x005e92, 0x992854],
            (Marine, false) => [0x111b23, 0x1b2c39, 0xe6f4ff, 0x8ccff7, 0x6bdfcb, 0xc9adff],
            (Marine, true) => [0xf9fcff, 0xdfeef9, 0x102c49, 0x196192, 0x00645a, 0x6841a4],
            (Pine, false) => [0x131d1a, 0x1d302a, 0xecf6e7, 0x9ad6b4, 0x70ddd5, 0xffb782],
            (Pine, true) => [0xfbfffc, 0xe0f0e8, 0x152b23, 0x266548, 0x006466, 0x93491b],
            (Rose, false) => [0x1e141b, 0x2b1c27, 0xffeef6, 0xff99c9, 0xc0adff, 0xffbd84],
            (Rose, true) => [0xfff8fa, 0xf6e3eb, 0x351c31, 0xa21459, 0x5b459e, 0x8a4a14],
            (Ember, false) => [0x1f1713, 0x2d211b, 0xfff1df, 0xffab70, 0xf1d076, 0x83d9c6],
            (Ember, true) => [0xfffaf2, 0xf5e5d1, 0x392219, 0x9e380e, 0x775400, 0x00665e],
        }
    }
}

impl Accent {
    pub fn color(self, light: bool, tint: u32) -> u32 {
        use Accent::*;
        let [dark, day] = match self {
            Theme => return tint,
            Mint => [0x68ebc1, 0x00755b],
            Blue => [0x83c9ff, 0x0057ae],
            Violet => [0xc0aaff, 0x5d37b8],
            Pink => [0xff99c9, 0xa21459],
            Orange => [0xffab70, 0xa23a0e],
            Gold => [0xf9d567, 0x745301],
        };
        if light { day } else { dark }
    }
}

impl Appearance {
    pub fn swatch(self, light: bool) -> [u32; 6] {
        use Background::*;
        let mut swatch = self.theme.swatch(light);
        let base = match (self.canvas, light) {
            (Tinted, _) => return swatch,
            (Neutral, false) => [0x121212, 0x1a1a1a, 0xf1f1f1],
            (Neutral, true) => [0xffffff, 0xf2f2f2, 0x1f1f1f],
            (Pure, false) => [0x000000, 0x0c0c0c, 0xffffff],
            (Pure, true) => [0xffffff, 0xf4f4f4, 0x000000],
        };
        swatch[..3].copy_from_slice(&base);
        swatch
    }
}
