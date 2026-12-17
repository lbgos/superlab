use super::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Item {
    path: String,
    title: Option<String>,
    modified: Option<u64>,
    snippet: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Saved {
    entries: Vec<Item>,
    collapsed: std::collections::HashSet<String>,
    list_scroll: i32,
    preview_scroll: i32,
    editor_scroll: i32,
    mode: Mode,
    document: Option<(String, String, String)>,
    received: u64,
}

impl crate::shell::restore::Valid for Saved {
    fn valid(&self) -> bool {
        use crate::shell::restore::offset;
        offset(self.list_scroll)
            && offset(self.preview_scroll)
            && offset(self.editor_scroll)
            && self.entries.iter().all(|e| !e.path.is_empty())
            && self.document.as_ref().is_none_or(|(path, revision, _)| !path.is_empty() && !revision.is_empty())
    }
}

impl Notes {
    pub fn snapshot(&self) -> Saved {
        // Only the last server copy of the open document. Drafts, pending
        // proposals, search terms, redactions and conflict text stay in memory.
        let doc = self.doc.as_ref().filter(|d| d.lock.is_empty());
        let editor_scroll = doc.as_ref().map_or(0, |d| d.body.scroll);
        Saved {
            entries: self.entries.iter().cloned().filter_map(|v| serde_json::from_value(v).ok()).collect(),
            collapsed: self.collapsed.clone(),
            list_scroll: self.list_scroll,
            preview_scroll: self.preview_scroll,
            editor_scroll,
            mode: self.mode,
            document: doc.and_then(|d| Some((d.path.clone(), d.revision.clone()?, d.base.clone()))),
            received: self.received,
        }
    }

    pub fn restore(&mut self, saved: Saved) {
        self.entries = saved.entries.into_iter().filter_map(|v| serde_json::to_value(v).ok()).collect();
        self.collapsed = saved.collapsed;
        self.group_rows();
        self.list_scroll = saved.list_scroll;
        self.preview_scroll = saved.preview_scroll;
        self.mode = saved.mode;
        self.doc = saved.document.map(|(path, revision, base)| {
            let mut body = Editor::document(base.clone());
            body.scroll = saved.editor_scroll;
            Document { path, revision: Some(revision), base, body, ..Default::default() }
        });
        self.received = saved.received;
        self.cached = true;
    }

    pub(super) fn revalidate(&mut self) -> Vec<Effect> {
        self.request = "/api/notes?limit=200".into();
        let mut effects = vec![Effect::Get(self.request.clone())];
        if let Some(d) = &self.doc {
            effects.extend(self.read(d.path.clone(), Read::Resume));
        }
        effects
    }
}
