//! A moving readout only changes the pixels under its marker and label.
//! Preserve those pixels so scrubbing doesn't repaint a page or its dialog.
use super::*;
use crate::ui::Area;
use softbuffer::Rect;

#[derive(Default)]
pub(super) struct Layer {
    highlight: Option<Area>,
    saved: Vec<(Rect, Vec<[u8; 4]>)>,
    pub(super) damage: Vec<Rect>,
}

impl Canvas {
    // The first saved patch is the row wash. Keep it while moving
    // between samples on the same chart.
    pub fn begin_readout(&mut self, highlight: Option<Area>) {
        let keep = highlight.is_some() && highlight == self.layer.highlight;
        self.layer.damage.clear();
        let stride = self.frame.width() as usize;
        let pixels = self.frame.data_mut().as_chunks_mut::<4>().0;
        for (rect, saved) in self.layer.saved.drain(usize::from(keep)..).rev() {
            let width = rect.width.get() as usize;
            for (i, row) in saved.chunks_exact(width).enumerate() {
                let start = (rect.y as usize + i) * stride + rect.x as usize;
                pixels[start..start + width].copy_from_slice(row);
            }
            self.layer.damage.push(rect);
        }
        if !keep {
            self.layer.highlight = None;
            if let Some(a) = highlight {
                self.save_readout(Area { x: a.x - 2, y: a.y - 2, w: a.w + 4, h: a.h + 4 });
                if !self.layer.saved.is_empty() {
                    self.layer.highlight = Some(a);
                    self.wash(a, 5, Feedback::Hover);
                }
            }
        }
    }

    pub fn save_readout(&mut self, a: Area) {
        let Some(rect) = self.device_area(a) else { return };
        let stride = self.frame.width() as usize;
        let width = rect.width.get() as usize;
        let mut saved = Vec::with_capacity(width * rect.height.get() as usize);
        let pixels = self.frame.data().as_chunks::<4>().0;
        for y in rect.y..rect.y + rect.height.get() {
            let start = y as usize * stride + rect.x as usize;
            saved.extend_from_slice(&pixels[start..start + width]);
        }
        self.layer.saved.push((rect, saved));
        self.layer.damage.push(rect);
    }

    // Include the shadow, offset two pixels below the panel, in the damage to restore.
    fn panel_bounds(a: Area) -> Area {
        Area { x: a.x - 6, y: a.y - 4, w: a.w + 12, h: a.h + 12 }
    }

    pub fn readout_panel(&mut self, a: Area) {
        self.save_readout(Self::panel_bounds(a));
        self.floating_panel(a);
    }

    pub fn floating_panel(&mut self, a: Area) {
        let Area { x, y, w, h } = a;
        self.path_clip(Self::panel_bounds(a));
        let mut paint = Paint::default();
        let transform = Transform::from_scale(self.scale, self.scale);
        for (pad, alpha) in [(5, 12), (3, 18), (1, 32)] {
            if let Some(path) = rounded_path(x - pad, y + 2 - pad, w + 2 * pad, h + 2 * pad, 8 + pad) {
                paint.set_color_rgba8(0, 0, 0, alpha);
                self.frame.fill_path(&path, &paint, Default::default(), transform, self.clip.as_ref());
            }
        }
        self.rounded(x, y, w, h, 8, PANEL);
        self.outline(a, 8, mix(PANEL, WHITE, 0.28));
    }
}
