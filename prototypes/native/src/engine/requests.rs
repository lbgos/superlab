//! Every request a profile's Chromium pauses: redirects, new targets and out-of-process frames
//! included. A popup is never an owned main frame. Only registered frames may issue document loads.
//! WebSocket handshakes never pause here (Chromium 159), so they cannot be filtered at this layer.
use super::{Actor, Event, policy};
use serde_json::{Value, json};
use url::Url;

// T3 signs /api/assets/<payload>.<signature>/<name>. The issuing server
// verifies the signature. The path alone never establishes a linked origin.
fn inline_asset(url: &Url, params: &Value, main: bool) -> bool {
    if params["request"]["method"] != "GET" || params["redirectedRequestId"].is_string() || url.query().is_some() {
        return false;
    }
    let Some((token, name)) = url.path().strip_prefix("/api/assets/").and_then(|p| p.split_once('/')) else {
        return false;
    };
    let Some((payload, signature)) = token.split_once('.') else { return false };
    let encoded = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    let name = percent_encoding::percent_decode_str(name).decode_utf8_lossy();
    if !encoded(payload) || !encoded(signature) || name.is_empty() || name.contains(['/', '\\']) {
        return false;
    }
    match params["resourceType"].as_str() {
        Some("Image") => true,
        Some("Document") => !main && name.ends_with(".html"),
        _ => false,
    }
}

fn rpc_ticket(url: &Url, params: &Value) -> bool {
    let request = &params["request"];
    matches!(url.path(), "/api/auth/websocket-ticket" | "/api/auth/websocket-ticket/rpc")
        && matches!(params["resourceType"].as_str(), Some("Fetch" | "XHR"))
        && request["method"] == "POST"
        && !params["redirectedRequestId"].is_string()
        && request["headers"]
            .as_object()
            .is_some_and(|headers| headers.keys().any(|name| name.eq_ignore_ascii_case("authorization")))
}

impl Actor {
    pub(super) fn paused(&mut self, params: &Value) {
        let Some(browser) = &mut self.browser else { return };
        let request = &params["request"];
        let raw = request["url"].as_str().unwrap_or_default();
        let frame = params["frameId"].as_str().unwrap_or_default();
        let document = params["resourceType"] == "Document";
        let page = self.pages.values_mut().find(|p| p.target == frame || p.subframes.contains(frame));
        let owner = page.as_deref();
        // A local no-content navigation clears a pair of racing native
        // dialogs. Never allow this reserved address onto the network.
        if document && self.profile.extensions() && raw == super::page::dialogs::DISMISS {
            let _ = browser.send(
                "",
                "Fetch.fulfillRequest",
                json!({"requestId":params["requestId"],"responseCode":204,
                "responseHeaders":[{"name":"Cache-Control","value":"no-store"}],"body":""}),
            );
            return;
        }
        // Keep the verifier at the app origin without loading a second copy of
        // T3 or executing any server-provided script. Only its session GETs leave.
        if document && owner.is_some_and(|p| p.verifier) {
            let _ = browser.send(
                "",
                "Fetch.fulfillRequest",
                json!({
                    "requestId":params["requestId"], "responseCode":200,
                    "responseHeaders":[{"name":"Content-Type","value":"text/html"},
                        {"name":"Cache-Control","value":"no-store"}], "body":""
                }),
            );
            return;
        }
        let mut allow = false;
        let mut watch_ticket = false;
        if let Some(url) = policy::http(raw) {
            // A redirect can carry the credential to another endpoint, even
            // on the same origin. Chromium also inherits URL fragments.
            let redirect = params["redirectedRequestId"].is_string();
            if let Some(page) = owner.filter(|p| p.pairing && redirect) {
                self.out.send(page.id, Event::Error(policy::DENIED.into()));
            } else if owner.is_some_and(|p| {
                !p.pairing
                    && !p.asset_origins.is_empty()
                    && inline_asset(&url, params, p.target == frame)
                    && p.asset_origins.contains(&url.origin())
            }) {
                allow = true;
            } else if document {
                if let Some(page) = owner {
                    let main = page.target == frame;
                    // CDP separates the fragment from the request URL. A clean
                    // /pair is also the signed-out landing page in some apps.
                    let credential = policy::pair(&url)
                        && (url.query().is_some() || url.fragment().is_some() || request["urlFragment"].is_string());
                    allow = self.profile.allows(&url, main) && (!credential || page.pairing);
                    if main && !allow && !page.pairing {
                        page.external(url.as_str());
                    }
                }
            } else if let Some(origin) = self.profile.origin() {
                // Linked environments use CORS for data. Scripts and styles stay local.
                let data =
                    matches!(params["resourceType"].as_str(), Some("XHR" | "Fetch" | "EventSource" | "Preflight"));
                let same = url.origin().ascii_serialization() == origin;
                let pairing = owner.is_none_or(|p| p.pairing);
                allow = self.profile.allows(&url, false) || (data && !pairing && !same && !policy::pair(&url));
            }
            // Reject only this request. The page may still be usable (for example,
            // T3 posts diagnostics after its first paint).
            let path = percent_encoding::percent_decode_str(url.path()).decode_utf8_lossy();
            let logout = path.trim_end_matches('/').eq_ignore_ascii_case("/api/auth/logout");
            if allow && owner.is_some_and(|page| page.verifier) {
                allow = request["method"] == "GET"
                    && self.profile.origin() == Some(url.origin().ascii_serialization().as_str())
                    && matches!(url.path(), "/api/auth/session" | "/.well-known/t3/environment");
            }
            if allow && owner.is_some_and(|page| page.preloading) {
                allow = matches!(request["method"].as_str(), Some("GET" | "HEAD"))
                    && self.profile.origin() == Some(url.origin().ascii_serialization().as_str())
                    && !logout;
            }
            // Observe only the status of the main client's RPC ticket request.
            // Never read or store its credentials or the ticket itself.
            if allow
                && rpc_ticket(&url, params)
                && self.profile.origin().is_some_and(|origin| url.origin().ascii_serialization() != origin)
                && let Some(page) = page.filter(|p| p.target == frame && !p.pairing)
            {
                if params["responseStatusCode"] == 200 {
                    page.asset_origins.insert(url.origin());
                } else {
                    watch_ticket = params["responseStatusCode"].is_null() && params["responseErrorReason"].is_null();
                }
            }
            if allow
                && self.profile.origin().is_some_and(|origin| url.origin().ascii_serialization() == origin)
                && (logout || (url.path() == "/api/auth/session" && request["method"] == "DELETE"))
            {
                for page in self.pages.values_mut() {
                    page.signout();
                }
            }
        } else if self.profile.extensions() && policy::extension_page(raw).is_some() {
            allow = true;
        }
        let id = &params["requestId"];
        if allow && watch_ticket {
            let _ = browser.send("", "Fetch.continueRequest", json!({"requestId":id,"interceptResponse":true}));
        } else if allow {
            let _ = browser.send("", "Fetch.continueRequest", json!({"requestId":id}));
        } else {
            let _ = browser.send("", "Fetch.failRequest", json!({"requestId":id,"errorReason":"Aborted"}));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_direct_authorized_rpc_ticket_requests_identify_linked_hosts() {
        let url = |path: &str| policy::http(&format!("https://linked.test/api/auth/{path}")).unwrap();
        let mut p = json!({"resourceType":"XHR","request":{"method":"POST","headers":{"Authorization":""}}});
        assert!(rpc_ticket(&url("websocket-ticket"), &p));
        let rpc = url("websocket-ticket/rpc");
        assert!(rpc_ticket(&rpc, &p));
        assert!(!rpc_ticket(&url("websocket-ticket/other"), &p));
        p["redirectedRequestId"] = json!("old");
        assert!(!rpc_ticket(&rpc, &p));
        p["redirectedRequestId"] = Value::Null;
        p["request"]["headers"] = json!({});
        assert!(!rpc_ticket(&rpc, &p));
    }

    #[test]
    fn linked_assets_only_embed_html_and_images() {
        let asset = |path: &str| policy::http(&format!("https://linked.test/api/assets/{path}")).unwrap();
        let mut p = json!({"resourceType":"Document","request":{"method":"GET"}});
        let card = asset("payload.sig/Page%201.html#theme");
        let image = asset("payload.sig/reply.png");
        assert!(inline_asset(&card, &p, false));
        assert!(!inline_asset(&card, &p, true));
        assert!(!inline_asset(&image, &p, false));
        for path in ["page.html", "unsigned/page.html", "a.b/sub/page.html", "a.b/%2fpage.html", "a.b/page.html?q"] {
            assert!(!inline_asset(&asset(path), &p, false));
        }
        p["resourceType"] = json!("Script");
        assert!(!inline_asset(&card, &p, false));
        p["resourceType"] = json!("Image");
        assert!(inline_asset(&image, &p, true));
        p["redirectedRequestId"] = json!("old");
        assert!(!inline_asset(&image, &p, true));
        p["redirectedRequestId"] = Value::Null;
        p["request"]["method"] = json!("POST");
        assert!(!inline_asset(&image, &p, true));
    }
}
