// Keep search vocabulary beside the controls. IDs are internal route fragments.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub(crate) enum Group {
    #[default]
    Appearance,
    Browser,
    Home,
    General,
    Voice,
    Code,
    Remote,
    Machines,
    Updates,
    Models,
    Threads,
    Git,
    Speech,
    Background,
    Environment,
    Access,
    LocalModels,
}
use Group::*;

pub(crate) const ROWS: &[(&str, &str, Group, &str)] = &[
    ("theme", "Theme", Appearance, "colors|obsidian|pine|rose|dusk|marine|ember"),
    ("mode", "Dark mode", Appearance, "light mode|system mode"),
    ("accent", "Accent color", Appearance, "tint"),
    ("background", "Background", Appearance, "canvas"),
    ("font", "Font", Appearance, "typeface|inter"),
    ("zoom", "Zoom", Appearance, "scale|size|larger"),
    ("corners", "Square window corners on Hyprland", Appearance, "rounding|direct|code|browser"),
    ("motion", "Motion", Appearance, "reduce motion|animations"),
    ("sidebar", "Sidebar", Appearance, "layout|rail|icons|hidden pages|restore pages|sidebar visibility"),
    ("blocking", "Block ads, trackers and cookie notices", Browser, "privacy|ublock origin lite"),
    ("tabs", "Browser tabs", Browser, "show tabs"),
    ("engine", "Search engine", Browser, "duckduckgo|default search"),
    ("degoog", "DeGoog address", Browser, "search url"),
    ("highlights", "Home highlights", Home, "sensors|home assistant|energy"),
    ("model-server", "Server runs on", LocalModels, "local models|model server|guest|container|virtual machine"),
    ("machines", "Machine names and icons", Machines, "rename|host icon|guest icon|change icon|machines"),
    ("updates", "Update on launch", Updates, "app updates|auto update|superlab updates"),
    ("version", "Superlab version", Updates, "rollback|undo update|roll forward|roll back"),
    ("startup", "Startup", General, "start page|resume|restore last page"),
    ("refresh", "Fleet refresh", General, "refresh fleet|automatic updates|polling"),
    ("cache", "Instant open", General, "cache|offline|note text"),
    ("clear", "Clear cache", General, "delete snapshot|clear instant open"),
    ("hub", "Hub address", General, "hub url|server|connect"),
    ("dictation", "Dictation", Voice, "microphone|speech to text"),
    ("speech", "Dictation address", Voice, "speech service|transcription url|whisper"),
    ("commands", "Voice commands", Voice, "voice control"),
    ("ask", "Model inside", Voice, "ask|ctrl i|lab questions"),
    ("address", "T3 Code address", Code, "code url|code server"),
    ("warm", "Keep Code warm", Code, "preload|performance|memory|drawing|direct|compatible"),
    ("open-code", "Open T3 Code", Code, "open code app"),
];

// Visible values and concepts that are not part of a control's title.
// The search index supplies shared synonyms, spelling variants and typo tolerance.
pub(crate) fn vocabulary(id: &str) -> String {
    let values = match id {
        "mods" => "features add ons manage enable",
        "sign-out" => "logout log out disconnect hub account",
        "theme" => "color",
        "mode" => "theme follow",
        "accent" => "button blue mint violet pink orange gold",
        "background" => "color pure black true flat oled tinted neutral",
        "font" => "system type face",
        "zoom" => "text font ui display reset shrink",
        "sidebar" => "collapse shrink show auto",
        "tabs" => "hide strip",
        "engine" => "duck go provider degoog",
        "startup" => "screen session left open fleet",
        "refresh" => "manual 10 30 s auto update",
        "cache" => "mode fast startup",
        "clear" => "local data",
        "hub" => "server",
        "dictation" => "speak type recognition right ctrl",
        "speech" => "server",
        "commands" => "shortcuts",
        "warm" => "540 mib",
        "updates" => "check updating",
        "version" => "previous last back",
        _ => "",
    };
    let mut terms = values.to_owned();
    use super::connected::Kind;
    if let Some(row) = super::connected::CODE.rows.iter().find(|row| row.id == id)
        && let Kind::Choice(options) | Kind::Retention(options) = row.kind
    {
        for (_, label) in options {
            terms.push(' ');
            terms.push_str(label);
        }
    }
    terms
}

thread_local! {
    static CODE_PRESENT:std::cell::Cell<bool>=const{std::cell::Cell::new(false)};
}

pub(crate) fn code_present(connected: bool) {
    CODE_PRESENT.set(connected);
}

pub(crate) fn rows() -> impl Iterator<Item = (&'static str, &'static str, Group, &'static str)> {
    let connected = CODE_PRESENT.get() && crate::shell::route::Page::Code.enabled();
    ROWS.iter()
        .copied()
        .filter(move |r| {
            crate::shell::mods::settings_allowed(r.0)
                && (r.2 != LocalModels || crate::shell::mods::Page::LocalModels.enabled())
                && (connected || r.0 != "open-code")
                && (r.0 != "updates" || crate::update::configured())
                && (r.0 != "corners" || crate::guest_surface::hyprland::available())
                && (r.0 != "motion" || super::config::MOTION_AVAILABLE)
        })
        .chain(
            super::connected::CODE
                .rows
                .iter()
                .filter(move |_| connected)
                .map(|row| (row.id, row.label, row.group, row.aliases)),
        )
}
