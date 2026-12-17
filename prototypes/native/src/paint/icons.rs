use super::{Canvas, Pixmap, Transform, raster, resolve};
use resvg::usvg;

macro_rules! icons {
    ($($icon:ident => $file:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Icon { $($icon),+ }

        impl Icon {
            fn svg(self) -> &'static str {
                match self {
                    $(Self::$icon => include_str!(concat!("../../assets/icons/", $file, ".svg"))),+
                }
            }

            #[cfg(test)]
            const ALL: &[Self] = &[$(Self::$icon),+];
        }
    };
}

icons! {
    Activity => "activity",
    Agent => "agent",
    Air => "air",
    Archive => "archive",
    Back => "back",
    Battery => "battery",
    Bulb => "bulb",
    Chat => "chat",
    Check => "check",
    Clock => "clock",
    Close => "close",
    Code => "code",
    Compute => "compute",
    Cube => "cube",
    Database => "database",
    Document => "document",
    Down => "down",
    Drive => "drive",
    Drop => "drop",
    Extensions => "extensions",
    External => "external",
    Eye => "eye",
    Fleet => "fleet",
    Folder => "folder",
    Forward => "forward",
    Globe => "globe",
    Grid => "grid",
    Home => "home",
    Laptop => "laptop",
    Layers => "layers",
    Left => "left",
    Mail => "mail",
    Maintenance => "maintenance",
    Menu => "menu",
    Minus => "minus",
    Network => "network",
    Pin => "pin",
    Pencil => "pencil",
    Play => "play",
    Plug => "plug",
    Plus => "plus",
    Power => "power",
    Rack => "rack",
    Reload => "reload",
    Right => "right",
    Search => "search",
    Server => "server",
    Settings => "settings",
    Share => "share",
    Sidebar => "sidebar",
    Sliders => "sliders",
    Star => "star",
    Starred => "starred",
    Stop => "stop",
    Success => "success",
    Sun => "sun",
    Thermometer => "thermometer",
    Toggle => "toggle",
    Tower => "tower",
    Warning => "warning",
}

impl Icon {
    fn render(self, width: u32, rgb: u32) -> Pixmap {
        let source = self.svg().replace("currentColor", &format!("#{:06x}", rgb));
        let tree = usvg::Tree::from_str(&source, &usvg::Options::default()).expect("embedded icon");
        let scale = width as f32 / tree.size().width();
        let height = (tree.size().height() * scale).ceil() as u32;
        let mut image = Pixmap::new(width, height).unwrap();
        resvg::render(&tree, Transform::from_scale(scale, scale), &mut image.as_mut());
        image
    }
}

impl Canvas {
    /// Logical centre and width. Snap the origin once, so moving a row never resamples its icons.
    pub fn icon(&mut self, icon: Icon, x: i32, y: i32, width: i32, ink: u32) {
        let scale = self.scale;
        let width = (width as f32 * scale).round() as u32;
        if width == 0 {
            return;
        }
        let bounds = self.bounds();
        let ink = resolve(ink);
        let image = self.icons.get((icon, width, ink), || icon.render(width, ink));
        let origin = |center: i32, size: u32| (center as f32 * scale - size as f32 * 0.5).round() as i32;
        let at = (origin(x, width), origin(y, image.height()));
        let stride = self.frame.width() as usize;
        raster::draw_over(self.frame.pixels_mut(), stride, at, image, bounds);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paint::{MINT, SUB};
    use crate::ui::Area;

    #[test]
    fn icons_are_nonempty_at_device_sizes() {
        for &icon in Icon::ALL {
            assert!(icon.svg().contains("currentColor"));
            for scale in [1.0_f32, 1.25, 1.37, 2.] {
                let sizes: Vec<_> = match icon {
                    Icon::Tower | Icon::Rack | Icon::Server | Icon::Laptop => (32..=100).collect(),
                    Icon::Cube => (25..=80).collect(),
                    _ => vec![16, 20, 24, 32, 40, 48],
                };
                for size in sizes {
                    let width = (size as f32 * scale).round() as u32;
                    let image = icon.render(width, 0x68ebc1);
                    assert_eq!(image.width(), width);
                    assert!(image.pixels().iter().any(|p| p.alpha() > 128), "{icon:?} at {width}");
                }
            }
        }
    }

    #[test]
    fn scrolling_reuses_pixels_but_zoom_and_colour_get_distinct_renders() {
        let mut c = Canvas::new();
        c.start(100, 100, 1.37);
        c.icon(Icon::Cube, 20, 20, 28, MINT);
        let first = c.icons.bytes();
        assert!(first > 0);
        c.start(100, 100, 1.37);
        let bg = c.frame.pixel(0, 0);
        c.set_clip(Some(Area { x: 0, y: 0, w: 30, h: 70 }));
        c.icon(Icon::Cube, 30, 30, 28, MINT);
        assert_eq!(c.icons.bytes(), first);
        assert_ne!(c.frame.pixel(37, 41), bg);
        assert_eq!(c.frame.pixel(44, 41), bg);
        c.set_clip(None);
        c.icon(Icon::Cube, 30, 30, 28, SUB);
        assert_eq!(c.icons.bytes(), first * 2);
        c.start(100, 100, 2.);
        c.icon(Icon::Cube, 30, 30, 28, SUB);
        assert!(c.icons.bytes() > first * 3);
    }
}
