//! Owner-only, one-shot reads and actions. No panel data enters the chat window or send ledger.
use super::*;

#[path = "tasks.rs"]
mod tasks;

const SECRET_SAVE: &str = "/api/connections/secrets/save";

#[derive(Deserialize)]
#[serde(
    tag = "endpoint",
    content = "body",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(in crate::bots) enum Panel {
    Ui {},
    Editor { thread_id: String },
    ServerConfig {},
    SearchThreads { query: String, limit: Option<u8> },
    Create(Value),
    Update(Value),
    Accounts {},
    AccountGrant { site: String, bot_thread_id: String, granted: bool, scheduled_writes: Option<bool> },
    Notes(Value),
    EditNote(Value),
    SetNote(Value),
    Dreams {},
    SetDreams(Value),
    DreamNow {},
    UndoDream { id: String },
    ScheduledTasks { thread_id: String },
    TaskUpsert(tasks::Input),
    TaskSetEnabled { thread_id: String, id: String, enabled: bool },
    TaskDelete { thread_id: String, id: String },
    TaskRunNow { thread_id: String, id: String },
    Wakes { thread_id: String },
    BridgeState {},
    BridgeGrant { bot_thread_id: String, environment_id: String, access: Value },
    BridgeDecide { request_id: String, approve: bool },
    Secrets {},
    SecretSave { id: String, value: String },
    SecretRemove { id: String },
    SecretChoosePage { id: String },
    LoginRequests {},
    LoginDismiss { id: String },
    CheckDone { id: String },
    MailState {},
    MailDisconnect { id: String },
    MailSendDecide { id: String, approve: bool },
    LabState {},
    LabDecide { id: String, approve: bool },
    Replies { thread_id: String },
    DecideReply { id: String, action: String, version: String, text: Option<String> },
    Proposal {},
    ApproveProposal { proposal_id: String, nonce: String, client_message_id: String },
    ReleaseProposal { proposal_id: String },
    LinkPreview { url: String },
}

use Panel::*;

fn valid(ok: bool) -> Reply<()> {
    ok.then_some(()).ok_or(Invalid)
}

fn text(s: &str, min: usize, max: usize) -> bool {
    !s.contains('\0') && (min..=max).contains(&s.encode_utf16().count())
}

fn string(v: &Value, min: usize, max: usize) -> bool {
    v.as_str().is_some_and(|s| text(s, min, max))
}

fn only(v: &Value, keys: &[&str]) -> bool {
    v.as_object().is_some_and(|m| m.keys().all(|k| keys.contains(&k.as_str())))
}

fn pick(v: &Value, keys: &[&str]) -> Value {
    Value::Object(keys.iter().filter_map(|&k| v.get(k).map(|field| (k.to_owned(), field.clone()))).collect())
}

fn array(v: &Value) -> Reply<&[Value]> {
    v.as_array().map(Vec::as_slice).ok_or(Changed)
}

fn selection(v: &Value) -> bool {
    only(v, &["instanceId", "model", "options"])
        && string(&v["instanceId"], 1, 256)
        && string(&v["model"], 1, 512)
        && v.get("options").is_none_or(|opts| {
            opts.as_array().is_some_and(|opts| {
                opts.iter().all(|opt| {
                    only(opt, &["id", "value"])
                        && string(&opt["id"], 1, 256)
                        && (opt["value"].is_boolean() || string(&opt["value"], 1, 512))
                })
            })
        })
}

fn group_name(v: &Value) -> bool {
    v.as_str().is_some_and(|s| {
        s.len() <= 40
            && s.split('-')
                .all(|word| !word.is_empty() && word.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()))
    })
}

const BOT_INPUT: &[&str] = &[
    "name",
    "icon",
    "description",
    "persona",
    "modelSelection",
    "modelTemplate",
    "workerModel",
    "dailyTokenCap",
    "starters",
    "kind",
    "skills",
    "tools",
    "ownSkills",
];

fn bot_input(v: &Value, create: bool) -> Reply<()> {
    let fields = v.as_object().ok_or(Invalid)?;
    valid(
        fields.keys().all(|k| BOT_INPUT.contains(&k.as_str()) || k == if create { "standalone" } else { "threadId" }),
    )?;
    valid(if create { v.get("standalone").is_none_or(|b| b == true) } else { ident(&v["threadId"]).is_some() })?;
    let lines = |key: &str, count, len| {
        v.get(key)
            .is_none_or(|a| a.as_array().is_some_and(|a| a.len() <= count && a.iter().all(|line| string(line, 1, len))))
    };
    valid(
        string(&v["name"], 1, 60)
            && string(&v["persona"], 1, 16000)
            && v.get("icon").is_none_or(|i| string(i, 1, 64))
            && v.get("description").is_none_or(|d| string(d, 0, 200))
            && selection(&v["modelSelection"])
            && v.get("modelTemplate").is_none_or(|t| matches!(t.as_str(), Some("light" | "lead" | "opus")))
            && v.get("workerModel").is_none_or(selection)
            && (v["modelTemplate"] != "lead" || v.get("workerModel").is_some())
            && v["dailyTokenCap"].as_u64().is_some_and(|c| (1..=9007199254740991).contains(&c))
            && lines("starters", 4, 200)
            && lines("tools", 60, 60)
            && v.get("kind").is_none_or(|k| k == "music")
            && v.get("skills").is_none_or(|s| s.as_array().is_some_and(|a| a.iter().all(|v| v == "music")))
            && v.get("ownSkills").is_none_or(|a| {
                a.as_array().is_some_and(|a| {
                    a.len() <= 20
                        && a.iter().all(|s| {
                            only(s, &["name", "description", "body", "updatedAt"])
                                && group_name(&s["name"])
                                && string(&s["description"], 1, 160)
                                && string(&s["body"], 1, 4000)
                                && time(&s["updatedAt"]).is_some()
                        })
                })
            }),
    )
}

fn editor(row: &Value) -> Reply<Value> {
    if !row["persona"].is_string()
        || !row["modelSelection"].is_object()
        || !row["dailyTokenCap"].is_number()
        || !row["name"].is_string()
    {
        return Err(Changed);
    }
    let mut bot = pick(row, BOT_INPUT);
    for key in [
        "threadId",
        "projectId",
        "standalone",
        "main",
        "sharedMemory",
        "tokensToday",
        "usage",
        "stopped",
        "resumesAt",
        "stopReason",
        "dreams",
    ] {
        if let Some(value) = row.get(key) {
            bot[key] = value.clone();
        }
    }
    Ok(json!({"bot":bot}))
}

fn catalog(config: &Value) -> Reply<Value> {
    let mut providers = Vec::new();
    for p in array(&config["providers"])? {
        if p["enabled"] != true || p.get("supportedRuntimeModes").is_some_and(|m| !items(m).any(|v| v == "full-access"))
        {
            continue;
        }
        let mut provider = pick(p, &["instanceId", "driver", "displayName", "enabled", "supportedRuntimeModes"]);
        let mut models = Vec::new();
        for m in array(&p["models"])? {
            let mut model = pick(m, &["slug", "name", "isCustom", "isDefault", "isLegacy"]);
            if let Some(opts) = m["capabilities"]["optionDescriptors"].as_array() {
                let descriptors: Vec<_> = opts
                    .iter()
                    .map(|o| {
                        let mut descriptor = pick(o, &["id", "label", "type", "role", "currentValue"]);
                        if let Some(choices) = o["options"].as_array() {
                            descriptor["options"] =
                                Value::Array(choices.iter().map(|c| pick(c, &["id", "label", "isDefault"])).collect());
                        }
                        descriptor
                    })
                    .collect();
                model["capabilities"] = json!({"optionDescriptors":descriptors});
            }
            models.push(model);
        }
        provider["models"] = Value::Array(models);
        providers.push(provider);
    }
    Ok(json!({"providers":providers}))
}

fn matches(result: &Value, list: &Value) -> Reply<Value> {
    let mut found = Vec::new();
    for hit in array(&result["matches"])? {
        let Some(id) = ident(&hit["threadId"]) else { continue };
        let Some(bot) = array(list)?.iter().take(MAX_BOTS).find(|r| r["threadId"] == id) else { continue };
        if let Some(start) = bot.get("historyFrom").filter(|s| !s.is_null())
            && !matches!((stamp(&hit["messageCreatedAt"]),stamp(start)), (Some(at),Some(start)) if at>=start)
        {
            continue;
        }
        found.push(pick(hit, &["threadId", "source", "snippet", "messageCreatedAt", "messageId", "quality", "hits"]));
    }
    Ok(json!({"matches":found}))
}

fn scope(v: &Value) -> bool {
    match (v.get("threadId"), v.get("group")) {
        (Some(Value::Null), g) => g.is_none_or(group_name),
        (Some(id), None) => ident(id).is_some(),
        _ => false,
    }
}

fn note_page(v: &Value) -> bool {
    only(v, &["threadId", "group", "query", "retired", "offset", "limit"])
        && scope(v)
        && v.get("query").is_none_or(|q| string(q, 0, 200))
        && v.get("retired").is_none_or(Value::is_boolean)
        && v["offset"].is_u64()
        && matches!(v["limit"].as_u64(), Some(1..=100))
}

fn edit_note(v: &Value) -> bool {
    only(v, &["threadId", "group", "id", "text"])
        && scope(v)
        && v.get("id").is_some_and(|id| id.is_null() || string(id, 1, 256))
        && string(&v["text"], 0, 500)
}

fn set_note(v: &Value) -> bool {
    only(v, &["threadId", "group", "id", "pinned", "retired"])
        && scope(v)
        && string(&v["id"], 1, 256)
        && (v["pinned"].is_boolean() || v["retired"].is_boolean())
        && v.get("pinned").is_none_or(Value::is_boolean)
        && v.get("retired").is_none_or(Value::is_boolean)
}

fn set_dreams(v: &Value) -> bool {
    only(v, &["enabled", "modelSelection"])
        && (v.get("enabled").is_some() || v.get("modelSelection").is_some())
        && v.get("enabled").is_none_or(Value::is_boolean)
        && v.get("modelSelection").is_none_or(|s| s.is_null() || selection(s))
}

fn dreams(v: Value) -> Reply<Value> {
    if !v["enabled"].is_boolean() || !v["running"].is_boolean() || !v["changes"].is_array() {
        return Err(Changed);
    }
    Ok(pick(&v, &["enabled", "running", "changes", "lastRun", "nextRunAt", "modelSelection", "fallbackModelSelection"]))
}

fn ok(v: Value) -> Reply<Value> {
    if !v.as_object().is_some_and(|v| v.is_empty()) {
        return Err(Changed);
    }
    Ok(json!({"ok":true}))
}

fn decision(key: &str, id: &str, v: Value) -> Reply<Value> {
    if v["id"] != id || !v["status"].is_string() {
        return Err(Changed);
    }
    Ok(json!({(key):v}))
}

fn collection(v: Value, keys: &[&str]) -> Reply<Value> {
    for key in keys {
        array(&v[*key])?;
    }
    Ok(pick(&v, keys))
}

fn secrets(v: &Value) -> Reply<Value> {
    let rows = array(v)?
        .iter()
        .map(|s| {
            pick(
                s,
                &[
                    "id",
                    "botThreadId",
                    "name",
                    "label",
                    "reason",
                    "site",
                    "kind",
                    "request",
                    "requestedAt",
                    "savedAt",
                    "lastUsedAt",
                ],
            )
        })
        .collect::<Vec<_>>();
    Ok(json!({"secrets":rows}))
}

fn link_preview(v: &Value) -> Reply<Value> {
    if !v["url"].is_string() || !v["title"].is_string() || !v["site"].is_string() {
        return Err(Changed);
    }
    let mut preview = pick(v, &["url", "title", "description", "site", "image"]);
    if preview.get("image").is_some_and(|image| {
        !image.is_null()
            && !image.as_str().is_some_and(|s| {
                text(s, 1, 8192)
                    && s.strip_prefix("https://").is_some_and(|rest| {
                        let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
                        !host.is_empty() && !rest.contains(char::is_whitespace)
                    })
            })
    }) {
        preview.as_object_mut().unwrap().remove("image");
    }
    Ok(preview)
}

impl Bots {
    fn panel_post(&self, path: &'static str, body: &Value, write: bool) -> Reply<Value> {
        let file = if write { self.config.owner_header_file.as_deref().ok_or(Off)? } else { &self.config.header_file };
        let input = serde_json::to_vec(body).map_err(|_| Invalid)?;
        let raw = if path == SECRET_SAVE {
            // --fail discards the distinction between a refused value and a transport failure.
            let (mut cmd, body) = self.curl_request(file, Request::JsonPost(&input));
            cmd.args(["--write-out", "%{http_code}"]).arg(format!("{}{path}", self.base));
            let timeout = Duration::from_secs(self.config.timeout_secs) + GRACE;
            let mut raw = run_bounded(cmd, body, REPLY_BYTES + 3, timeout).map_err(|_| Unreachable)?;
            match raw.last_chunk::<3>() {
                Some([b'2', _, _]) => raw.truncate(raw.len() - 3),
                Some([b'4', _, _]) => return Err(Refused),
                _ => return Err(Unreachable),
            }
            raw
        } else {
            self.curl_with(file, path, Request::JsonPost(&input)).map_err(|_| Unreachable)?
        };
        let v: Value = serde_json::from_slice(&raw).map_err(|_| Changed)?;
        if v.get("error").is_some_and(|e| e.is_object()) {
            return Err(Changed);
        }
        Ok(v)
    }
}

impl Panel {
    // Session-wide reads allow a visible editor. Task reads always need the matching chat.
    pub(in crate::bots) fn read_ticket(&self) -> Reply<Option<Option<&str>>> {
        match self {
            ServerConfig {} | SearchThreads { .. } => Ok(Some(None)),
            ScheduledTasks { thread_id }
            | TaskSetEnabled { thread_id, .. }
            | TaskDelete { thread_id, .. }
            | TaskRunNow { thread_id, .. }
            | TaskUpsert(tasks::Input { thread_id, .. }) => {
                valid(plain_id(thread_id))?;
                Ok(Some(Some(thread_id)))
            }
            _ => Ok(None),
        }
    }

    pub(in crate::bots) fn dispatch(self, bots: &Bots) -> Reply<Value> {
        let read = |path| bots.panel_post(path, &json!({}), false);
        let write = |path, body: &Value| bots.panel_post(path, body, true);
        let by_id = |path, id: &str| {
            valid(text(id, 1, 512))?;
            ok(write(path, &json!({"id":id}))?)
        };
        let decide = |path, key, id: &str, approve| {
            valid(text(id, 1, 512))?;
            decision(key, id, write(path, &json!({"id":id,"approve":approve}))?)
        };
        let mut response = match self {
            Ui {} => json!({"ui":bots.ui.as_ref().unwrap_or(&bots.base)}),
            Editor { thread_id } => editor(&bots.listed(&thread_id)?)?,
            ServerConfig {} => catalog(&bots.exchange("server.getConfig", json!({}))?)?,
            SearchThreads { query, limit } => {
                let query = query.trim();
                valid(text(query, 2, 200) && limit.is_none_or(|l| (1..=50).contains(&l)))?;
                let list = bots.list(json!({}))?;
                let result =
                    bots.exchange("orchestration.searchThreads", json!({"query":query,"limit":limit.unwrap_or(50)}))?;
                matches(&result, &list)?
            }
            Create(ref input) | Update(ref input) => {
                let create = matches!(self, Create(_));
                bot_input(input, create)?;
                if !bots.can_stop() {
                    return Err(Off);
                }
                if !create {
                    bots.listed(input["threadId"].as_str().ok_or(Invalid)?)?;
                }
                let row = write(if create { "/api/bots/create" } else { "/api/bots/update" }, input)?;
                let id = ident(&row["threadId"]).ok_or(Changed)?;
                if !create && input["threadId"] != id {
                    return Err(Changed);
                }
                json!({"threadId":id})
            }
            Accounts {} => collection(read("/api/connections/state")?, &["accounts"])?,
            AccountGrant { site, bot_thread_id, granted, scheduled_writes } => {
                valid(plain_id(&bot_thread_id) && text(&site, 1, 256))?;
                let mut body = json!({"site":site,"botThreadId":bot_thread_id,"granted":granted});
                if let Some(b) = scheduled_writes {
                    body["scheduledWrites"] = json!(b);
                }
                ok(write("/api/connections/account/grant", &body)?)?
            }
            Notes(v) if note_page(&v) => {
                let page = bots.panel_post("/api/bots/memory/notes", &v, false)?;
                if !page["total"].is_u64() || !page["notes"].is_array() {
                    return Err(Changed);
                }
                pick(&page, &["notes", "total"])
            }
            EditNote(v) if edit_note(&v) => ok(write("/api/bots/memory/edit", &v)?)?,
            SetNote(v) if set_note(&v) => ok(write("/api/bots/memory/set", &v)?)?,
            Dreams {} => dreams(read("/api/bots/memory/dreams")?)?,
            SetDreams(v) if set_dreams(&v) => dreams(write("/api/bots/memory/dreams/set", &v)?)?,
            DreamNow {} => dreams(write("/api/bots/memory/dreams/run", &json!({}))?)?,
            UndoDream { id } if text(&id, 1, 512) => dreams(write("/api/bots/memory/dreams/undo", &json!({"id":id}))?)?,
            ScheduledTasks { .. } | TaskUpsert(_) | TaskSetEnabled { .. } | TaskDelete { .. } | TaskRunNow { .. } => {
                tasks::dispatch(bots, self)?
            }
            Wakes { thread_id } if plain_id(&thread_id) => tasks::wakes(&read("/api/automations/list")?, &thread_id)?,
            BridgeState {} => collection(read(BRIDGE)?, &["environments", "grants", "requests", "audit"])?,
            BridgeGrant { bot_thread_id, environment_id, access }
                if plain_id(&bot_thread_id)
                    && text(&environment_id, 1, 512)
                    && (access.is_null() || access == "read" || access == "operate") =>
            {
                ok(write(
                    "/api/bots/bridge/grant",
                    &json!({"botThreadId":bot_thread_id,"environmentId":environment_id,"access":access}),
                )?)?
            }
            BridgeDecide { request_id, approve } if text(&request_id, 1, 512) => decision(
                "request",
                &request_id,
                write("/api/bots/bridge/decide", &json!({"requestId":request_id,"approve":approve}))?,
            )?,
            Secrets {} => secrets(&read("/api/connections/secrets")?)?,
            SecretSave { id, value } if text(&id, 1, 512) && text(&value, 3, 4096) => {
                // Move the value into the request body. Never use it as a chat message or replay key.
                let mut body = json!({"id":id});
                body["value"] = Value::String(value);
                ok(write(SECRET_SAVE, &body)?)?
            }
            SecretRemove { id } => by_id("/api/connections/secrets/remove", &id)?,
            SecretChoosePage { id } if text(&id, 1, 512) => {
                let result = write("/api/connections/secrets/page", &json!({"id":id}))?;
                if !result["site"].is_string() || !result["requestId"].is_string() {
                    return Err(Changed);
                }
                pick(&result, &["site", "requestId"])
            }
            LoginRequests {} => {
                let rows = read("/api/connections/login-requests")?;
                json!({"requests":array(&rows)?})
            }
            LoginDismiss { id } => by_id("/api/connections/login-requests/dismiss", &id)?,
            CheckDone { id } => by_id("/api/connections/check/done", &id)?,
            MailState {} => collection(read("/api/connections/mail/state")?, &["accounts", "sends"])?,
            MailDisconnect { id } => by_id("/api/connections/mail/disconnect", &id)?,
            MailSendDecide { id, approve } => decide("/api/connections/mail/send", "send", &id, approve)?,
            LabState {} => collection(read("/api/lab/state")?, &["requests"])?,
            LabDecide { id, approve } => decide("/api/lab/decide", "request", &id, approve)?,
            Replies { thread_id } if plain_id(&thread_id) => {
                let rows = bots.panel_post("/api/connections/tg/replies", &json!({"threadId":thread_id}), false)?;
                json!({"replies":array(&rows)?})
            }
            DecideReply { id, action, version, text: edited }
                if text(&id, 1, 512)
                    && text(&version, 1, 512)
                    && matches!(action.as_str(), "send" | "skip")
                    && edited.as_ref().is_none_or(|s| text(s, 1, 4096)) =>
            {
                let mut body = json!({"id":id,"action":action,"version":version});
                if let Some(s) = edited {
                    body["text"] = Value::String(s);
                }
                decision("reply", &id, write("/api/connections/tg/replies/decide", &body)?)?
            }
            Proposal {} => {
                let p = read("/api/bots/proposal")?;
                if p.is_null() {
                    json!({"proposal":null})
                } else {
                    if !string(&p["id"], 1, 64) || !string(&p["nonce"], 1, 64) {
                        return Err(Changed);
                    }
                    json!({"proposal":pick(&p,&["id","nonce"])})
                }
            }
            ApproveProposal { proposal_id, nonce, client_message_id }
                if text(&proposal_id, 1, 64) && text(&nonce, 1, 64) && send::uuid(&client_message_id) =>
            {
                ok(write(
                    "/api/bots/proposal/approve",
                    &json!({"proposalId":proposal_id,"nonce":nonce,"messageId":format!("{}{client_message_id}",send::ID_PREFIX)}),
                )?)?
            }
            ReleaseProposal { proposal_id } if text(&proposal_id, 1, 64) => {
                ok(write("/api/bots/proposal/release", &json!({"proposalId":proposal_id}))?)?
            }
            LinkPreview { url }
                if text(&url, 1, 8192) && (url.starts_with("https://") || url.starts_with("http://")) =>
            {
                let v = bots.panel_post("/api/bots/link-preview", &json!({"url":url}), false)?;
                link_preview(&v)?
            }
            _ => return Err(Invalid),
        };
        response["v"] = json!(1);
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_projects_only_eligible_models_and_effort_choices() {
        let result = catalog(&json!({"settings":{},"auth":{},"providers":[
            {"enabled":false},{"enabled":true,"supportedRuntimeModes":["read-only"]},
            {"enabled":true,"instanceId":"p","driver":"d","runtimePaths":{},"models":[
                {"slug":"m","name":"M","capabilities":{"optionDescriptors":[{"id":"effort","type":"select",
                    "role":"reasoning","options":[{"id":"high","label":"High","description":"omit"}]}]}}
            ]}
        ]}))
        .unwrap();
        let provider = &result["providers"][0];
        assert!(result.as_object().unwrap().len() == 1 && result["providers"].as_array().unwrap().len() == 1);
        assert!(provider["instanceId"] == "p" && provider.get("runtimePaths").is_none());
        let descriptor = &provider["models"][0]["capabilities"]["optionDescriptors"][0];
        assert!(descriptor["role"] == "reasoning" && descriptor["options"][0] == json!({"id":"high","label":"High"}));
    }

    #[test]
    fn search_results_stay_inside_the_roster_and_clear_boundary() {
        let start = "2026-12-01T12:00:00Z";
        let list = json!([{"threadId":"t","historyFrom":start}]);
        let result = matches(
            &json!({"matches":[
                {"threadId":"other","snippet":"other"},
                {"threadId":"t","messageCreatedAt":"2026-12-01T11:59:59Z"},
                {"threadId":"t","messageCreatedAt":null},
                {"threadId":"t","messageCreatedAt":start,"snippet":"found","projectId":"omit"}
            ]}),
            &list,
        )
        .unwrap();
        assert!(result == json!({"matches":[{"threadId":"t","messageCreatedAt":start,"snippet":"found"}]}));
    }

    #[test]
    fn link_preview_keeps_only_safe_https_image_urls() {
        let base = json!({"url":"https://a.test","title":"T","site":"a.test","description":"D","extra":"omit"});
        let out = link_preview(&base).unwrap();
        assert!(out.get("image").is_none() && out.get("extra").is_none());
        assert!(
            link_preview(&json!({"url":"https://a.test","title":"T","site":"a.test","image":null})).unwrap()["image"]
                .is_null()
        );
        for image in ["http://cdn.test/a.png", "file:///a.png", "", "https://"] {
            let mut v = base.clone();
            v["image"] = json!(image);
            assert!(link_preview(&v).unwrap().get("image").is_none(), "{image}");
        }
        let mut v = base.clone();
        v["image"] = json!("https://cdn.test/a.png");
        assert!(link_preview(&v).unwrap()["image"] == "https://cdn.test/a.png");
        assert!(
            link_preview(&json!({"url":"https://a.test","title":"T","site":"a.test","image":7}))
                .unwrap()
                .get("image")
                .is_none()
        );
    }
}
