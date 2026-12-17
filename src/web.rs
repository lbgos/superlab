//! Web console files compiled into the binary from `web/`. Same-origin files only,
//! so the console runs under `default-src 'self'`.

pub struct Asset {
    pub path: &'static str,
    pub content_type: &'static str,
    pub body: &'static [u8],
}

const HTML: &str = "text/html; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const JS: &str = "text/javascript; charset=utf-8";
const SVG: &str = "image/svg+xml";
const WOFF2: &str = "font/woff2";
const TEXT: &str = "text/plain; charset=utf-8";

macro_rules! assets {
    ($($path:literal => $ty:expr),* $(,)?) => {
        &[$(Asset { path: concat!("/", $path), content_type: $ty, body: include_bytes!(concat!("../web/", $path)) }),*]
    };
}

pub const ASSETS: &[Asset] = assets![
    "index.html" => HTML,
    "theme.css" => CSS,
    "app.css" => CSS,
    "jobs.css" => CSS,
    "details.css" => CSS,
    "storage.css" => CSS,
    "bots.css" => CSS,
    "search.css" => CSS,
    "agents.css" => CSS,
    "icon.svg" => SVG,
    "fonts/inter.woff2" => WOFF2,
    "fonts/OFL.txt" => TEXT,
    "js/api.js" => JS,
    "js/theme.js" => JS,
    "js/appearance.js" => JS,
    "js/app.js" => JS,
    "js/desktop.js" => JS,
    "js/dom.js" => JS,
    "js/flow.js" => JS,
    "js/markdown.js" => JS,
    "js/search.js" => JS,
    "js/store.js" => JS,
    "js/target.js" => JS,
    "js/visuals.js" => JS,
    "js/views/agents.js" => JS,
    "js/views/activity.js" => JS,
    "js/views/backups.js" => JS,
    "js/views/bots.js" => JS,
    "js/views/browser.js" => JS,
    "js/views/code.js" => JS,
    "js/views/common.js" => JS,
    "js/views/fleet.js" => JS,
    "js/views/jobs.js" => JS,
    "js/views/maintenance.js" => JS,
    "js/views/notes.js" => JS,
    "js/views/settings.js" => JS,
    "js/views/shutdown.js" => JS,
    "js/views/storage.js" => JS,
];

/// The file at `path`, or `index.html` for any other path so client routes load the app.
/// `/` is the app itself.
pub fn asset(path: &str) -> &'static Asset {
    ASSETS.iter().find(|a| a.path == path).unwrap_or(&ASSETS[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serves_files_with_their_type_and_falls_back_to_index() {
        assert_eq!(asset("/js/app.js").content_type, JS);
        assert_eq!(asset("/app.css").content_type, CSS);
        assert_eq!(asset("/theme.css").content_type, CSS);
        assert_eq!(asset("/js/theme.js").content_type, JS);
        assert_eq!(asset("/js/views/settings.js").content_type, JS);
        assert_eq!(asset("/icon.svg").content_type, SVG);
        for path in ["/", "/index.html", "/jobs", "/js/missing.js"] {
            assert_eq!(asset(path).path, "/index.html", "{path}");
        }
    }

    #[test]
    fn every_page_and_stylesheet_reference_is_embedded() {
        let text = |a: &Asset| std::str::from_utf8(a.body).unwrap();
        let refs = |src: &'static str, open: &'static str, close: char| {
            src.split(open).skip(1).filter_map(move |rest| rest.split_once(close).map(|(r, _)| r))
        };
        let index = text(asset("/index.html"));
        let mut found: Vec<&str> = refs(index, "href=\"", '"').chain(refs(index, "src=\"", '"')).collect();
        for css in ASSETS.iter().filter(|a| a.content_type == CSS) {
            found.extend(refs(text(css), "url(", ')'));
        }
        for css in ["details.css", "storage.css", "bots.css", "search.css", "agents.css"] {
            assert!(found.contains(&css), "{css} is not linked");
        }
        for r in found {
            assert!(ASSETS.iter().any(|a| a.path.strip_prefix('/') == Some(r)), "missing {r}");
        }
    }

    #[test]
    fn every_console_file_is_embedded() {
        let web = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web");
        let mut dirs = vec![web.clone()];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                let rel = path.strip_prefix(&web).unwrap().to_str().unwrap().replace('\\', "/");
                if rel == "test" || rel == "package.json" {
                    continue;
                }
                if path.is_dir() {
                    dirs.push(path);
                } else {
                    assert!(
                        ASSETS.iter().any(|a| a.path.strip_prefix('/') == Some(rel.as_str())),
                        "web/{rel} is not embedded"
                    );
                }
            }
        }
    }

    #[test]
    fn every_module_import_is_embedded() {
        for a in ASSETS.iter().filter(|a| a.content_type == JS) {
            let src = std::str::from_utf8(a.body).unwrap();
            let dir = a.path.rsplit_once('/').unwrap().0;
            let imports = src.lines().filter(|l| l.starts_with("import ")).filter_map(|l| l.split_once(" from '"));
            for spec in imports.filter_map(|(_, rest)| rest.split_once('\'')).map(|(spec, _)| spec) {
                let mut parts: Vec<&str> = dir.split('/').collect();
                for seg in spec.split('/') {
                    match seg {
                        "." => {}
                        ".." => drop(parts.pop()),
                        s => parts.push(s),
                    }
                }
                let target = parts.join("/");
                assert!(ASSETS.iter().any(|x| x.path == target), "{} imports missing {target}", a.path);
            }
        }
    }
}
