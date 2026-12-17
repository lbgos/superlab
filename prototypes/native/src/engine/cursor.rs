//! The cursor under the pointer. Headless Chromium reports none, so a script in the page's isolated
//! world resolves it and calls a binding that exists only in that world, and only on changes.
//! A page can choose its own cursor but cannot see or call the binding.
use super::{
    Event, Result,
    cdp::Browser,
    page::{Page, WORLD},
};
use serde_json::{Value, json};
use winit::window::CursorIcon;

const BINDING: &str = "superlabCursor";

impl Page {
    /// Observes the current document and every later one, including same-origin frames.
    pub(super) fn observe_cursor(&self, browser: &mut Browser) -> Result<()> {
        browser.send(
            &self.session,
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"source":include_str!("cursor.js"), "worldName":WORLD, "runImmediately":true}),
        )?;
        self.bind_cursor(browser)
    }

    /// Without Runtime.enable, and its stream of console and context events, Chromium adds a
    /// binding only to worlds that exist. Each navigated frame has a new world.
    pub(super) fn bind_cursor(&self, browser: &mut Browser) -> Result<()> {
        browser.send(&self.session, "Runtime.addBinding", json!({"name":BINDING, "executionContextName":WORLD}))?;
        Ok(())
    }

    pub(super) fn cursor(&mut self, params: &Value) {
        if params["name"] == BINDING
            && let Some(name) = params["payload"].as_str()
        {
            match name {
                "window-blur" => self.document_blurred = true,
                "window-focus" => self.document_blurred = false,
                "media:on" | "media:off" => {
                    self.emit(Event::TabIndicator(super::TabIndicator::Playing(name == "media:on")))
                }
                s if s.starts_with("icon:") && s.len() == 5 + 3072 => {
                    self.emit(Event::TabIndicator(super::TabIndicator::Icon(s[5..].into())))
                }
                _ => self.emit(Event::Cursor(icon(name))),
            }
        }
    }
}

/// A CSS cursor keyword. Anything else, such as `none`, shows the arrow.
fn icon(name: &str) -> CursorIcon {
    name.parse().unwrap_or(CursorIcon::Default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn css_keywords_map_to_native_cursors() {
        assert_eq!(icon("text"), CursorIcon::Text);
        assert_eq!(icon("pointer"), CursorIcon::Pointer);
        assert_eq!(icon("col-resize"), CursorIcon::ColResize);
        assert_eq!(icon("not-allowed"), CursorIcon::NotAllowed);
        assert_eq!(icon("grabbing"), CursorIcon::Grabbing);
        for name in ["none", "auto", "", "dnd-ask", "url(x.png)", "Pointer"] {
            assert_eq!(icon(name), CursorIcon::Default, "{name}");
        }
    }
}
