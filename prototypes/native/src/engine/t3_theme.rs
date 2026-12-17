//! T3's v1 theme library stores ThemeDefinition (label, not the export file's
//! name). Use T3's own storage listener and two appearance halves so the base
//! selection and system/light/dark preference stay intact. A palette T3 does not
//! then show on <html data-theme-id> is removed again.
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq)]
pub struct Palette {
    pub dark: Colors,
    pub light: Colors,
}

#[derive(Clone, Copy, PartialEq)]
pub struct Colors {
    pub canvas: u32,
    pub panel: u32,
    pub text: u32,
    pub accent: u32,
    pub border: u32,
    pub muted: u32,
    pub hover: u32,
    pub selected: u32,
}

impl Colors {
    // The remaining semantic roles (errors, warnings, search) use T3's
    // defaults for each appearance. All supplied values are opaque RGB.
    fn roles(self) -> Value {
        let mut roles = json!({});
        let mut set = |color: u32, names: &str| {
            for name in names.split_ascii_whitespace() {
                roles[name] = json!(format!("#{:06x}", color & 0xffffff));
            }
        };
        set(self.canvas, "canvas chrome toolbar terminalBackground accentForeground messageActionForeground");
        set(
            self.panel,
            "surface surfaceRaised surfaceOverlay secondary muted messageSurface codeBackground
             sidebar toolbarControl",
        );
        set(
            self.text,
            "text toolbarForeground toolbarControlForeground secondaryForeground messageForeground
             codeForeground sidebarForeground terminalForeground accentSurfaceForeground",
        );
        set(
            self.muted,
            "textMuted mutedForeground placeholder secondaryLabel iconMuted sidebarMutedForeground
             terminalScrollbarHover",
        );
        set(self.border, "toolbarBorder border input sidebarBorder terminalScrollbar");
        set(self.hover, "toolbarControlHover sidebarControlSurface sidebarRowHover accentSurface");
        set(self.selected, "sidebarRowActive sidebarRowSelected terminalSelection updateSurface");
        set(self.accent, "focus accent messageAction messageActionHover terminalCursor update updateForeground");
        roles
    }
}

impl Palette {
    pub(super) fn expression(self, origin: &str) -> String {
        let theme = json!({
            "id": "superlab-embedded-v1", "label": "Superlab", "managed": true,
            "appearance": "dark", "colors": self.dark.roles(),
            "variants": {"light": self.light.roles()}
        });
        format!("({})({}, {theme})", include_str!("t3_theme.js"), json!(origin))
    }
}
