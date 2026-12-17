//! Session checks and the Superlab palette for app pages, in the page's isolated world.
use super::{Browser, Event, Page, Profile, Result, SESSION};
use serde_json::{Value, json};

impl Page {
    pub(super) fn check_session(&mut self, browser: &mut Browser, profile: &Profile) -> Result<()> {
        if profile.origin().is_none()
            || !self.committed
            || self.loading
            || self.check.is_some()
            || self.check_world.is_some()
        {
            return Err(SESSION);
        }
        match self.world {
            Some(context) => self.evaluate_session(browser, profile, context),
            // The renderer may be busy. Never wait for it on the profile's actor thread.
            None => {
                self.check_world = Some(self.world(browser)?);
                Ok(())
            }
        }
    }

    pub(super) fn evaluate_session(&mut self, browser: &mut Browser, profile: &Profile, context: u64) -> Result<()> {
        let origin = profile.origin().ok_or(SESSION)?;
        // Never call a guest function or accept a postMessage. Isolated worlds have
        // separate globals and prototypes. The page cannot replace fetch or JSON.
        let expression = format!(
            r#"(async (origin, t3, verifier, pinned) => {{
            if (self.origin !== origin || self !== top) throw Error();
            const get = async path => {{
                const r = await fetch(origin + path, {{mode:'same-origin', credentials:'same-origin',
                    cache:'no-store', redirect:'error', referrerPolicy:'no-referrer', signal:AbortSignal.timeout(5000)}});
                if (!r.ok || r.redirected || r.url !== origin + path) throw Error();
                return r.json();
            }};
            const session = get('/api/auth/session');
            const descriptor = () => get('/.well-known/t3/environment');
            const [s, env] = verifier ? await Promise.all([session, descriptor()]) :
                [await session, t3 ? await descriptor() : null];
            if (typeof s.authenticated !== 'boolean') throw Error();
            if (verifier) {{
                // Keep the session identifier inside this isolated world. A new
                // document, server, login or missing identifier invalidates the snapshot.
                if (s.authenticated && (typeof s.sessionId !== 'string' || !s.sessionId)) throw Error();
                const key = JSON.stringify([env.environmentId, s.authenticated, s.authenticated ? s.sessionId : null]);
                if (!pinned) Object.defineProperty(self, 'superlabSession', {{value:key}});
                else if (self.superlabSession !== key) throw Error();
            }}
            const methods = s.auth?.bootstrapMethods;
            return [s.authenticated, !s.authenticated && Array.isArray(methods) && methods.includes('one-time-token'),
                env?.environmentId];
        }})({}, {}, {}, {})"#,
            json!(origin),
            matches!(profile, Profile::T3(_)),
            self.verifier,
            self.session_pinned,
        );
        self.check = Some(browser.send(
            &self.session,
            "Runtime.evaluate",
            json!({"expression":expression,"contextId":context,"returnByValue":true,"awaitPromise":true,"silent":true}),
        )?);
        Ok(())
    }

    pub(super) fn apply_palette(&self, browser: &mut Browser, profile: &Profile) {
        if let (Profile::T3(origin), Some(context), Some(palette)) = (profile, self.theme_world, self.palette)
            && self.committed
            && !self.pairing
            && self.world == Some(context)
        {
            let _ = self.evaluate(browser, context, &palette.expression(origin));
        }
    }

    pub(super) fn checked(&mut self, browser: &mut Browser, profile: &Profile, result: &Value) -> Result<()> {
        let value = &result["result"]["value"];
        let authenticated = value[0].as_bool().ok_or(SESSION)?;
        let one_time_token = value[1].as_bool().ok_or(SESSION)?;
        let environment_id = if matches!(profile, Profile::T3(_)) {
            let id = value[2].as_str().ok_or(SESSION)?;
            if !(1..=200).contains(&id.len()) || !id.bytes().all(|c| c.is_ascii_graphic()) {
                return Err(SESSION);
            }
            Some(id.to_string())
        } else {
            None
        };
        self.session_pinned = self.verifier;
        // The palette script itself checks that this T3 shows what it writes.
        let world = self.world.filter(|_| authenticated && !self.pairing);
        if self.theme_world != world {
            self.theme_world = world;
            self.apply_palette(browser, profile);
        }
        self.emit(Event::Session { authenticated, one_time_token, environment_id });
        Ok(())
    }
}
