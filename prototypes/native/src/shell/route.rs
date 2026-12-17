use url::form_urlencoded;

pub use super::mods::Page;
use super::mods::{PAGES, Place};

pub const RAIL: [Page; 10] = {
    let mut pages = [Page::Hosts; 10];
    let mut i = 0;
    while i < PAGES.len() {
        let e = &PAGES[i];
        if matches!(e.place, Place::Core | Place::Rail)
            && let Some(n @ '0'..='9') = e.alt
        {
            pages[(n as usize - '0' as usize + 9) % 10] = e.page;
        }
        i += 1;
    }
    pages
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    pub page: Page,
    pub query: String,
}

impl From<Page> for Route {
    fn from(page: Page) -> Self {
        let query = page.entry().route.split_once('?').map_or("", |p| p.1);
        Self { page, query: query.into() }
    }
}

pub fn param(query: &str, key: &str) -> String {
    form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.trim().to_owned())
        .unwrap_or_default()
}

impl Route {
    pub fn parse(hash: &str) -> Option<Self> {
        let path = hash.trim_start_matches('#').trim_start_matches('/');
        let (id, query) = path.split_once('?').unwrap_or((path, ""));
        let mut page = PAGES.iter().find(|e| e.id == id || e.aliases.contains(&id))?.page;
        if id == "jobs" {
            let job = param(query, "job");
            if param(query, "view") == "queue"
                || !param(query, "repo").is_empty()
                || ((1..=15).contains(&job.len()) && job.bytes().all(|b| b.is_ascii_digit()))
            {
                page = Page::Forge;
            }
        }
        if !page.enabled() {
            return None;
        }
        Some(Self { page, query: query.to_owned() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deep_links_select_a_single_rail_section() {
        for (link, section) in [("#/jobs?group=net", Page::Hosts), ("#/bots?bot=test", Page::Bots)] {
            let page = Route::parse(link).unwrap().page;
            assert_eq!(page.section(), section);
            assert_eq!(RAIL.iter().filter(|&&item| item == section).count(), 1);
            assert!(!page.guest());
        }
        for link in ["#/approvals?proposal=4", "#/activity"] {
            assert_eq!(Route::parse(link).unwrap().page.section(), Page::Activity);
        }
        assert!(!RAIL.contains(&Page::Activity));
    }

    #[test]
    fn hash_links_keep_the_query_and_select_the_right_jobs_screen() {
        for path in ["#/jobs?repo=a%2Fb", "/jobs?view=queue", "jobs?job=125", "/forge"] {
            assert_eq!(Route::parse(path).unwrap().page, Page::Forge);
        }
        let route = Route::parse("#/jobs?group=net&host=hvx+3").unwrap();
        assert_eq!(route.page, Page::Workloads);
        assert_eq!(route.query, "group=net&host=hvx+3");
        assert_eq!(param(&route.query, "host"), "hvx 3");
        assert!(Route::parse("https://example.org/code").is_none());
    }
}
