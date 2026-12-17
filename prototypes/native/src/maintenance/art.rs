use super::{Action, Entry, layout::Page};
use crate::paint::*;

type Ui<'a> = Page<'a, Action>;

impl Entry {
    pub(super) fn glyph(&self, p: &mut Ui, x: i32, mid: i32) {
        if !p.visible(mid - 13, 26) {
            return;
        }
        let archive = matches!(self.rel_path.rsplit_once('.'), Some((_, "tar" | "gz" | "xz" | "zip" | "zst")));
        p.c.icon(if archive { Icon::Archive } else { Icon::Document }, x + 11, mid, 24, SUB);
    }
}
