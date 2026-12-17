//! Reduce bounded projections at the owner boundary. Do not retain tool payloads.
use super::upstream::{Failure::Changed, Reply, Roster};
use super::*;

const WINDOW_BYTES: usize = 1 << 20;

pub(super) struct Timeline {
    pub items: Vec<Value>,
    pub meta: Value,
    pub run: Option<String>,
}

pub(super) fn timeline(raw: &Value, id: &str, roster: &Roster) -> Reply<Timeline> {
    timeline_at(raw, id, roster, crate::now() * 1000)
}

fn timeline_at(raw: &Value, id: &str, roster: &Roster, now: u64) -> Reply<Timeline> {
    let bot = roster.bot(id)?;
    let start = bot.history_from.as_ref().map_err(|_| Changed)?;
    let p = &raw["projection"];
    if p["thread"]["id"] != id || !raw["idTable"].is_null() || !raw["turnItemsOmitLocalVisible"].is_null() {
        return Err(Changed);
    }
    let rows = p["visibleTurnItems"].as_array().ok_or(Changed)?;
    let own = rows
        .iter()
        .filter(|r| r["visibility"] == "local" && r["sourceThreadId"] == id && r["item"]["threadId"] == id)
        .map(|r| &r["item"]);
    let upkeep: HashSet<_> = own
        .clone()
        .filter(|i| UPKEEP_PREFIXES.iter().any(|p| message_id(i).starts_with(*p)))
        .filter_map(|i| i["runId"].as_str())
        .collect();
    let run = items(&p["runs"])
        .filter(|r| r["threadId"] == id && active(&r["status"]))
        .filter_map(|r| ident(&r["id"]))
        .find(|r| !upkeep.contains(r.as_str()));
    let force_stop = run.as_ref().is_some_and(|id| {
        own.clone()
            .any(|i| i["type"] == "run_interrupt_request" && i["runId"] == *id && i["unresponsiveAt"].is_string())
    });
    let mut earlier = raw["hasMoreHistory"].as_bool().ok_or(Changed)?;
    let mut cursor = cursor(&raw["historyCursor"]).ok_or(Changed)?;
    let mut remaining = WINDOW_BYTES;
    let mut out = Vec::new();
    let mut offered = false;
    let mut latest = None;
    let mut tips = true;
    let mut reaction = None;
    let mut seen = HashSet::new();
    'rows: for i in own.rev() {
        if (message_id(i).starts_with(INTERNAL_PREFIX) && !message_id(i).starts_with("bots:share:"))
            || i["runId"].as_str().is_some_and(|r| upkeep.contains(r))
            || (i["inputIntent"] == "queued_turn" && i["status"] == "pending")
        {
            continue;
        }
        let at = i.get("startedAt").filter(|a| !a.is_null()).unwrap_or(&i["updatedAt"]);
        if let Some(start) = start {
            let Some(t) = stamp(at) else { continue };
            if t < *start {
                earlier = false;
                continue;
            }
        }
        if i["type"] == "user_message" {
            offered = true;
            tips = false;
        }
        if i["type"] == "assistant_message" && *latest.get_or_insert(&i["runId"]) != &i["runId"] {
            offered = true;
        }
        let allow_offer = !offered && latest.is_none_or(|r| r == &i["runId"]);
        let Some(key) = i["id"].as_str().filter(|s| !s.is_empty() && s.len() <= 512) else { continue };
        let mut group = project(i, &roster.bots, allow_offer);
        if group.iter().any(|v| v["kind"] == "chip" || v["card"] == "show_ui" || v["card"] == "propose_bots") {
            let Some(expiry) = expires(at).filter(|end| *end > now) else { continue };
            for v in &mut group {
                if v["card"] == "show_ui" && !tips {
                    continue 'rows;
                }
                v["expiresAt"] = json!(expiry);
            }
        }
        if i["type"] == "dynamic_tool" && i["status"] == "completed" && tool_name(i, "") == "react" {
            reaction = reaction.or_else(|| i["input"]["emoji"].as_str().filter(|s| s.len() <= 64));
        }
        let bot_reaction = if i["type"] == "user_message" { reaction.take() } else { None };
        if group.iter().any(|v| v["kind"] == "chip" || v["card"] == "propose_bots") {
            offered = true;
        }
        for (n, mut v) in group.drain(..).enumerate().rev() {
            if let Some(reference) = v["ref"].as_str()
                && matches!(v["kind"].as_str(), Some("image" | "file" | "html_render"))
                && !seen.insert(reference.to_owned())
            {
                continue;
            }
            if matches!(i["type"].as_str(), Some("user_message" | "assistant_message")) {
                if let Some(message) = i["messageId"].as_str().filter(|m| !m.is_empty() && m.len() <= 512) {
                    v["messageId"] = json!(message);
                    v["reaction"] = json!(roster.reactions.get(message));
                }
                if let Some(emoji) = bot_reaction {
                    v["botReaction"] = json!(emoji);
                }
            }
            v["id"] = json!(message_key(id, &format!("{key}:{}:{n}", v["kind"])));
            v["turnId"] = json!(ident(&i["runId"]));
            v["at"] = json!(time(at));
            let bytes = serde_json::to_vec(&v).map_err(|_| Changed)?.len() + 1;
            if out.len() == MAX_MESSAGES || bytes > remaining {
                earlier = true;
                cursor = None;
                break 'rows;
            }
            remaining -= bytes;
            out.push(v);
        }
    }
    out.reverse();
    let running = run.is_some() || out.iter().any(|v| v["streaming"] == true || v["status"] == "running");
    let sequence = raw["snapshotSequence"].as_u64().ok_or(Changed)?;
    let meta = json!({"v":1,"bot":id,"runId":run,"forceStopAvailable":force_stop,"running":running,"sequence":sequence,"earlier":earlier,
        "cursor":cursor.filter(|_| earlier)});
    Ok(Timeline { items: out, meta, run })
}

fn expires(at: &Value) -> Option<u64> {
    let Stamp(date, nanos) = stamp(at)?;
    let date = std::ffi::CString::new(date).ok()?;
    // SAFETY: both strings are NUL terminated and the UTC calendar is writable.
    let mut tm = unsafe { std::mem::zeroed::<libc::tm>() };
    let end = unsafe { libc::strptime(date.as_ptr(), c"%Y-%m-%dT%H:%M:%S".as_ptr(), &mut tm) };
    if end != date.as_ptr().wrapping_add(19).cast_mut() {
        return None;
    }
    let day = tm.tm_mday;
    // SAFETY: strptime initialized the calendar fields.
    let seconds = u64::try_from(unsafe { libc::timegm(&mut tm) }).ok()?;
    (tm.tm_mday == day).then_some((seconds + 1800) * 1000 + u64::from(nanos / 1_000_000))
}

fn active(status: &Value) -> bool {
    matches!(status.as_str(), Some("preparing" | "starting" | "running" | "waiting"))
}

fn project(i: &Value, bots: &[Bot], allow_offer: bool) -> Vec<Value> {
    let streaming = i["streaming"] == true;
    let kind = i["type"].as_str().unwrap_or_default();
    match kind {
        "user_message" | "assistant_message" => {
            let Some((from, via, sender)) = author(i, kind == "assistant_message", bots) else { return vec![] };
            let mut rows = Vec::new();
            let client = (from == "owner").then(|| send::client_message_id(message_id(i))).flatten();
            if let Some(text) = i["text"].as_str().filter(|s| !s.is_empty() && i["textOmitted"] != true) {
                let mut name = sender.as_deref();
                let mut body = text;
                if from == "agent"
                    && let Some((label, rest)) = text.strip_prefix("[From bot ").and_then(|s| s.split_once("]\n"))
                    && !label.is_empty()
                    && label.len() <= 240
                    && !label.contains('\n')
                    && name.is_none_or(|n| n == label)
                {
                    name = Some(label);
                    body = rest;
                }
                rows.push(json!({"kind":"text","text":body,"streaming":streaming,"from":from,"via":via,
                    "sender":name,"senderId":ident(&i["senderThreadId"]),"clientMessageId":client}));
            }
            let attachments = i["attachments"].as_array().map(Vec::as_slice).unwrap_or_default();
            for a in &attachments[attachments.len().saturating_sub(MAX_MESSAGES + 1)..] {
                let Some(reference) = ident(&a["id"]) else { continue };
                if matches!(a["type"].as_str(), Some("image" | "file")) {
                    rows.push(json!({"kind":a["type"],"from":from,"clientMessageId":client,"ref":reference,"name":a["name"].as_str(),
                        "mime":a["mimeType"].as_str(),"size":a["sizeBytes"].as_u64()}));
                }
            }
            rows
        }
        "reasoning" => i["text"]
            .as_str()
            .map(|text| vec![json!({"kind":"thinking","text":text,"streaming":streaming})])
            .unwrap_or_default(),
        "dynamic_tool" | "command_execution" | "file_search" | "web_search" | "file_change" => {
            tool(i, kind, allow_offer)
        }
        _ => vec![],
    }
}

fn tool_name<'a>(i: &'a Value, kind: &'a str) -> &'a str {
    let name = i["toolName"].as_str().unwrap_or(kind);
    if let Some((server, tool)) = name.strip_prefix("mcp__").and_then(|s| s.split_once("__")) {
        if matches!(server, "t3-code" | "t3_code" | "t3code" | "t3-code-direct" | "t3_code_direct") {
            tool
        } else {
            name
        }
    } else {
        name.split_once(['.', ':', '/'])
            .filter(|(server, _)| {
                matches!(*server, "t3-code" | "t3_code" | "t3code" | "t3-code-direct" | "t3_code_direct")
            })
            .map_or(name, |(_, tool)| tool)
    }
}

fn images(output: &Value) -> impl Iterator<Item = String> {
    output
        .as_array()
        .or_else(|| output["content"].as_array())
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(output))
        .iter()
        .filter_map(|b| {
            if b["type"] != "image" {
                return None;
            }
            let mime = match b.get("source") {
                None => b["mimeType"].as_str()?,
                Some(source) if source["type"] == "base64" => source["media_type"].as_str()?,
                _ => return None,
            }
            .to_ascii_lowercase();
            matches!(mime.as_str(), "image/png" | "image/jpeg" | "image/gif" | "image/webp").then_some(mime)
        })
        .take(8)
}

pub(super) fn viewed_image(item: &Value) -> Option<(String, &str, &'static str)> {
    if item["type"] != "dynamic_tool" || item["status"] != "completed" {
        return None;
    }
    let path = item["viewedImagePath"].as_str()?;
    if path.len() > 1024
        || path.contains(char::is_control)
        || path.starts_with("//")
        || path.contains("://")
        || path.contains('\\')
        || path.split('/').any(|p| p == "..")
    {
        return None;
    }
    let mime = match path.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => return None,
    };
    Some((format!("view/{}", message_key(item["threadId"].as_str()?, path)), path, mime))
}

fn tool(i: &Value, kind: &str, allow_offer: bool) -> Vec<Value> {
    let tool = tool_name(i, kind);
    let label = i["title"].as_str().filter(|s| !s.is_empty()).unwrap_or(tool);
    if i["status"] == "completed" {
        match tool {
            "html_render" => {
                let html = &i["output"]["htmlRender"];
                if let Some(reference) = ident(&html["attachmentId"]) {
                    return vec![json!({"kind":"html_render","ref":reference,"name":html["title"].as_str(),
                            "mime":if reference.ends_with("-html") {"text/html"} else {"image/png"}})];
                }
            }
            "offer_replies" if allow_offer => {
                return items(&i["input"]["replies"])
                    .filter_map(Value::as_str)
                    .take(4)
                    .map(|s| json!({"kind":"chip","text":s,"value":s}))
                    .collect();
            }
            "offer_replies" | "react" => return vec![],
            "propose_bots" if !allow_offer => return vec![],
            "show_ui" => {
                let Some(text) = i["input"]["text"].as_str().filter(|s| !s.is_empty() && s.chars().count() <= 200)
                else {
                    return vec![];
                };
                let Some(target) = ident(&i["input"]["target"]) else {
                    return vec![];
                };
                return vec![json!({"kind":"card","card":"show_ui","target":target,"text":text,"label":text})];
            }
            "propose_bots" | "ask_secret" | "request_login" | "connect_account" => {
                return vec![json!({"kind":"card","card":tool,"label":label,"ref":ident(&i["output"]["proposalId"])})];
            }
            _ => {}
        }
    }
    let status = match i["status"].as_str() {
        Some("failed" | "interrupted" | "cancelled") => "failed",
        Some("completed") => "completed",
        _ => "running",
    };
    let command = (kind == "command_execution").then(|| i["id"].as_str()).flatten();
    let mut rows = vec![json!({"kind":"tool","tool":tool,"label":label,"status":status,"commandId":command})];
    if kind == "dynamic_tool"
        && status == "completed"
        && let Some(id) = i["id"].as_str()
    {
        if let Some((reference, _, mime)) = viewed_image(i) {
            rows.push(json!({"kind":"image","ref":reference,"mime":mime,"from":"bot"}));
            return rows;
        }
        for (index, mime) in images(&i["output"]).enumerate() {
            rows.push(json!({"kind":"image","ref":format!("tool/{index}/{id}"),"mime":mime,"from":"bot"}));
        }
    }
    rows
}

// Store packed rows so the byte limit bounds retained memory even for sparse JSON.
struct Row {
    key: String,
    data: Box<[u8]>,
}

pub(super) struct Window {
    bot: String,
    pub dirty: bool,
    sequence: Option<u64>,
    cursor: Option<String>,
    more: bool,
    rows: Vec<Row>,
    bytes: usize,
    run: Option<String>,
    shell: HashMap<String, (bool, bool)>,
}

impl Window {
    pub fn new(bot: &str) -> Self {
        Self {
            bot: bot.into(),
            dirty: true,
            sequence: None,
            cursor: None,
            more: false,
            rows: Vec::new(),
            bytes: 0,
            run: None,
            shell: HashMap::new(),
        }
    }

    fn upsert(&mut self, item: &Value) -> Reply<()> {
        if item["threadId"] != self.bot {
            return Err(Changed);
        }
        let key = item["id"].as_str().filter(|s| !s.is_empty() && s.len() <= 512).ok_or(Changed)?;
        let mut row = item.clone();
        if let Some(fields) = row.as_object_mut() {
            // Tool inputs and outputs can contain the entire transcript. Keep only rendered references.
            // Strip provider metadata, work output, command bodies and file diffs before retention.
            fields.retain(|key, _| {
                matches!(
                    key.as_str(),
                    "id" | "type"
                        | "threadId"
                        | "messageId"
                        | "runId"
                        | "title"
                        | "toolName"
                        | "viewedImagePath"
                        | "createdBy"
                        | "creationSource"
                        | "senderThreadId"
                        | "scheduledTaskId"
                        | "linkedSender"
                        | "status"
                        | "unresponsiveAt"
                        | "streaming"
                        | "text"
                        | "textOmitted"
                        | "inputIntent"
                        | "attachments"
                        | "startedAt"
                        | "updatedAt"
                        | "input"
                        | "output"
                )
            });
            let input = fields.remove("input");
            let output = fields.remove("output");
            if tool_name(item, "") == "show_ui" {
                fields.insert(
                    "input".into(),
                    json!({"target":ident(&item["input"]["target"]),"text":item["input"]["text"].as_str()}),
                );
            } else if tool_name(item, "") == "react" {
                fields.insert("input".into(), json!({"emoji":item["input"]["emoji"].as_str()}));
            } else if let Some(i) = input
                && let Some(replies) = i["replies"].as_array()
            {
                fields.insert(
                    "input".into(),
                    json!({"replies":replies.iter().filter_map(Value::as_str).take(4).collect::<Vec<_>>()}),
                );
            }
            if let Some(o) = output {
                fields.insert(
                    "output".into(),
                    json!({"content":images(&o).map(|mime| json!({"type":"image","mimeType":mime})).collect::<Vec<_>>(),
                    "proposalId":ident(&o["proposalId"]),"htmlRender":{
                    "attachmentId":ident(&o["htmlRender"]["attachmentId"]),"title":o["htmlRender"]["title"].as_str()}}),
                );
            }
        }
        let data = serde_json::to_vec(&row).map_err(|_| Changed)?.into_boxed_slice();
        self.bytes += data.len();
        let next = Row { key: key.to_owned(), data };
        if let Some(old) = self.rows.iter_mut().find(|r| r.key == key) {
            self.bytes -= old.data.len();
            *old = next;
        } else {
            self.rows.push(next);
        }
        while self.rows.len() > MAX_MESSAGES || self.bytes > WINDOW_BYTES {
            self.bytes -= self.rows.remove(0).data.len();
            self.more = true;
            self.cursor = None;
        }
        Ok(())
    }

    fn run(&mut self, run: &Value) {
        if run["threadId"] != self.bot {
            return;
        }
        if active(&run["status"]) {
            self.run = ident(&run["id"]);
        } else if self.run.as_deref() == run["id"].as_str() {
            self.run = None;
        }
    }

    fn shell_update(&mut self, t: &Value) {
        if let Some(id) = ident(&t["id"]) {
            if !t["activeRunId"].is_string() && !t["pendingRuntimeRequest"].is_object() {
                self.shell.remove(&id);
            } else if self.shell.len() < MAX_BOTS || self.shell.contains_key(&id) {
                self.shell.insert(id, (t["activeRunId"].is_string(), t["pendingRuntimeRequest"].is_object()));
            }
        }
    }

    pub fn apply(&mut self, request: &str, item: &Value) -> Reply<()> {
        let kind = item["kind"].as_str().ok_or(Changed)?;
        self.dirty = true;
        if request == "2" {
            match kind {
                "snapshot" => {
                    self.shell.clear();
                    for thread in items(&item["snapshot"]["threads"]) {
                        self.shell_update(thread);
                    }
                }
                "thread.updated" => self.shell_update(&item["thread"]),
                "thread.removed" => {
                    if let Some(id) = item["threadId"].as_str() {
                        self.shell.remove(id);
                    }
                }
                _ => {}
            }
            return Ok(());
        }
        match kind {
            "snapshot" => {
                let p = &item["projection"];
                if p["thread"]["id"] != self.bot
                    || !item["idTable"].is_null()
                    || !item["turnItemsOmitLocalVisible"].is_null()
                {
                    return Err(Changed);
                }
                self.rows.clear();
                self.bytes = 0;
                self.run = None;
                self.sequence = Some(item["snapshotSequence"].as_u64().ok_or(Changed)?);
                self.more = item["hasMoreHistory"].as_bool().ok_or(Changed)?;
                self.cursor = cursor(&item["historyCursor"]).ok_or(Changed)?;
                for run in items(&p["runs"]) {
                    self.run(run);
                }
                for row in p["visibleTurnItems"].as_array().ok_or(Changed)? {
                    if row["sourceThreadId"] == self.bot && row["visibility"] == "local" {
                        self.upsert(&row["item"])?;
                    }
                }
            }
            "event" => {
                let seq = item["sequence"].as_u64().ok_or(Changed)?;
                if seq <= self.sequence.ok_or(Changed)? {
                    return Ok(());
                }
                let event = &item["event"];
                if event["threadId"] != self.bot {
                    return Err(Changed);
                }
                match event["type"].as_str() {
                    Some("turn-item.updated") => self.upsert(&event["payload"])?,
                    Some("run.created" | "run.updated") => self.run(&event["payload"]),
                    Some("thread.deleted" | "checkpoint.rollback-requested") => return Err(Changed),
                    _ => {}
                }
                self.sequence = Some(seq);
            }
            "synchronized" => {}
            _ => return Err(Changed),
        }
        Ok(())
    }

    pub fn ready(&self) -> bool {
        self.sequence.is_some()
    }

    pub fn snapshot(&mut self, roster: &mut Roster) -> Reply<Value> {
        self.dirty = false;
        if let Some(rows) = roster.body["bots"].as_array_mut() {
            for bot in rows {
                let id = bot["id"].as_str().ok_or(Changed)?;
                let (running, pending) = self.shell.get(id).copied().unwrap_or_default();
                if bot["stopped"] != true {
                    bot["state"] = json!(if running { "working" } else { "idle" });
                }
                bot["pendingRequests"] = json!(u32::from(pending));
            }
        }
        let mut rows = Vec::with_capacity(self.rows.len());
        for r in &self.rows {
            let item: Value = serde_json::from_slice(&r.data).map_err(|_| Changed)?;
            let mut row = json!({"sourceThreadId":self.bot,"visibility":"local"});
            row["item"] = item;
            rows.push(row);
        }
        let runs =
            self.run.iter().map(|id| json!({"threadId":self.bot,"id":id,"status":"running"})).collect::<Vec<_>>();
        let mut raw = json!({"snapshotSequence":self.sequence.ok_or(Changed)?,"historyCursor":self.cursor,"hasMoreHistory":self.more,
            "projection":{"thread":{"id":self.bot},"runs":runs}});
        raw["projection"]["visibleTurnItems"] = Value::Array(rows);
        Ok(raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reduce_rows(rows: Vec<Value>) -> Timeline {
        let bots = reduce(
            &json!([{"threadId":"a","name":"Main","historyFrom":"2026-01-01T00:00:00Z"},
            {"threadId":"b","name":"Blue"}]),
            None,
            None,
            None,
        )
        .bots;
        let rows: Vec<_> = rows
            .into_iter()
            .map(|mut item| {
                item["threadId"] = json!("a");
                item["updatedAt"] = json!("2026-12-12T00:00:00Z");
                json!({"item":item,"sourceThreadId":"a","visibility":"local"})
            })
            .collect();
        let raw = json!({"projection":{"thread":{"id":"a"},"visibleTurnItems":rows,"runs":[{"threadId":"a","id":"r","status":"running"}]},
            "hasMoreHistory":true,"historyCursor":"opaque","snapshotSequence":7});
        timeline_at(
            &raw,
            "a",
            &Roster { bots, reactions: HashMap::new(), body: Value::Null },
            expires(&json!("2026-12-12T00:00:00Z")).unwrap() - 1,
        )
        .unwrap()
    }

    #[test]
    fn projects_markdown_sender_thinking_tools_references_cards_and_chips() {
        let t = reduce_rows(vec![
            json!({"id":"1","type":"user_message","createdBy":"agent","senderThreadId":"b","text":"[From bot Blue]\n**hi**\n  code",
                "attachments":[{"id":"one","type":"image","name":"x.png","mimeType":"image/png","sizeBytes":19},
                    {"id":"two","type":"file","name":"a.pdf","mimeType":"application/pdf","sizeBytes":100}]}),
            json!({"id":"2","type":"reasoning","text":"plan","streaming":true}),
            json!({"id":"3","type":"command_execution","input":"omit-input","output":"omit-output","status":"running","title":"Compile"}),
            json!({"id":"4","type":"dynamic_tool","toolName":"html_render","status":"completed","output":{"htmlRender":{"attachmentId":"a1","title":"Report"}}}),
            json!({"id":"5","type":"dynamic_tool","toolName":"request_login","status":"completed","input":{"secret":"omit-input"}}),
            json!({"id":"6","type":"dynamic_tool","toolName":"mcp__t3_code_direct__offer_replies","status":"completed","input":{"replies":["Yes","No"]}}),
        ]);
        let v = &t.items;
        assert_eq!(
            v.iter().map(|r| r["kind"].as_str().unwrap()).collect::<Vec<_>>(),
            ["text", "image", "file", "thinking", "tool", "html_render", "card", "chip", "chip"]
        );
        assert!(v[0]["text"] == "**hi**\n  code" && v[0]["sender"] == "Blue" && v[0]["senderId"] == "b");
        assert!(v[1]["ref"] == "one" && v[2]["size"] == 100 && v[3]["streaming"] == true);
        assert!(v[4]["commandId"] == "3" && v[4]["label"] == "Compile" && v[5]["ref"] == "a1");
        assert!(v[6]["card"] == "request_login" && v[7]["value"] == "Yes" && v[8]["value"] == "No");
        assert!(!serde_json::to_string(v).unwrap().contains("omit-"));
        assert!(t.meta["running"] == true && t.run.as_deref() == Some("r"));
    }

    #[test]
    fn viewed_images_are_deduplicated_and_only_the_opaque_reference_leaves_the_hub() {
        let read =
            |id: &str, path: &str| json!({"id":id,"type":"dynamic_tool","status":"completed","viewedImagePath":path});
        let t = reduce_rows(vec![
            read("1", "/work/private.PNG"),
            read("2", "/work/private.PNG"),
            read("3", "../other.png"),
            read("4", "https://host/file.gif"),
            read("5", "file.svg"),
        ]);
        assert_eq!(t.items.iter().filter(|v| v["kind"] == "image").count(), 1);
        assert!(!json!(t.items).to_string().contains("private"));
    }

    #[test]
    fn offers_expire_and_only_follow_the_current_question() {
        assert_eq!(expires(&json!("1970-01-01T00:00:00.125Z")), Some(1800125));
        let offer = |id: &str, run: &str| json!({"id":id,"runId":run,"type":"dynamic_tool","toolName":"offer_replies","status":"completed","input":{"replies":["A","B","C","D","E"]}});
        let tip = |id: &str| json!({"id":id,"type":"dynamic_tool","toolName":"show_ui","status":"completed","input":{"target":"accounts","text":"Open"}});
        let mut old = offer("old", "r");
        old["startedAt"] = json!("2026-12-11T23:59:59.999Z");
        let answer = json!({"id":"reply","type":"assistant_message","runId":"r","text":"Question"});
        let t = reduce_rows(vec![
            tip("past"),
            json!({"id":"owner","type":"user_message","createdBy":"user","text":"Hi"}),
            offer("stale", "other"),
            answer.clone(),
            old,
            tip("tip"),
        ]);
        assert!(t.items.len() == 3 && t.items[2]["target"] == "accounts" && t.items[2]["text"] == "Open");
        assert!(t.items[2]["expiresAt"].is_u64());
        let t = reduce_rows(vec![offer("1", "r"), offer("2", "r"), answer]);
        assert!(t.items.len() == 5 && t.items[3]["value"] == "D");
    }

    #[test]
    fn live_projection_retains_only_image_references_and_exposes_stuck_run_and_reactions() {
        let mut w = Window::new("a");
        w.sequence = Some(1);
        w.run = Some("r".into());
        for mut item in [
            json!({"id":"1","type":"user_message","messageId":"mine","text":"question","createdBy":"user","creationSource":"web"}),
            json!({"id":"2","type":"dynamic_tool","toolName":"react","input":{"emoji":"👀"},"status":"completed"}),
            json!({"id":"3","type":"assistant_message","messageId":"bots:share:reply","attachments":[{"type":"file","id":"item"}]}),
            json!({"id":"4","type":"dynamic_tool","toolName":"read","status":"completed","output":{"content":[
                {"type":"image","mimeType":"image/png","data":"omit-bytes"},{"type":"image","mimeType":"image/svg+xml"}]}}),
            json!({"id":"5","type":"run_interrupt_request","runId":"r","unresponsiveAt":"2026-12-12T00:00:00Z"}),
        ] {
            item["threadId"] = json!("a");
            w.upsert(&item).unwrap();
        }
        let mut roster = Roster {
            bots: reduce(&json!([{"threadId":"a","name":"Main"}]), None, None, None).bots,
            reactions: HashMap::from([("bots:share:reply".into(), "👍".into())]),
            body: Value::Null,
        };
        let raw = w.snapshot(&mut roster).unwrap();
        assert!(!raw.to_string().contains("omit-bytes"));
        let t = timeline(&raw, "a", &roster).unwrap();
        assert!(t.meta["runId"] == "r" && t.meta["forceStopAvailable"] == true);
        assert!(t.items.len() == 4 && t.items[0]["botReaction"] == "👀" && t.items[1]["reaction"] == "👍");
        assert!(t.items[3]["ref"] == "tool/0/4" && t.items[3]["mime"] == "image/png");
    }

    #[test]
    fn hides_cleared_and_upkeep_content_and_old_offers() {
        let t = reduce_rows(vec![
            json!({"id":"0","type":"assistant_message","startedAt":"2025-12-31T23:00:00Z","text":"before"}),
            json!({"id":"1","type":"user_message","messageId":"bots:keepwarm:r:1","runId":"r"}),
            json!({"id":"2","type":"assistant_message","text":"ok","runId":"r"}),
            json!({"id":"3","type":"dynamic_tool","toolName":"offer_replies","status":"completed","input":{"replies":["Yes"]}}),
            json!({"id":"4","type":"user_message","createdBy":"user","creationSource":"mobile","text":"after"}),
        ]);
        assert!(
            t.items.len() == 1
                && t.items[0]["from"] == "owner"
                && t.meta["earlier"] == false
                && t.meta["cursor"].is_null()
        );
        assert!(t.run.is_none());
    }

    #[test]
    fn drops_oldest_at_both_limits_without_skipping_history() {
        for (count, len, kept) in [(MAX_MESSAGES + 1, 5, MAX_MESSAGES), (3, WINDOW_BYTES / 2, 1)] {
            let t = reduce_rows(
                (0..count)
                    .map(|n| {
                        json!({"id":n.to_string(),"type":"assistant_message",
                "text":format!("{n}{}", "a".repeat(len))})
                    })
                    .collect(),
            );
            assert_eq!(t.items.len(), kept);
            assert!(t.items[0]["text"].as_str().unwrap().starts_with(&(count - kept).to_string()));
            assert!(t.meta["cursor"].is_null() && t.meta["earlier"] == true);
        }
    }
    #[test]
    fn subscription_replaces_rows_ignores_replay_and_bounds_retained_bytes() {
        let mut w = Window::new("a");
        w.apply(
            "1",
            &json!({"kind":"snapshot","snapshotSequence":8,"hasMoreHistory":false,
            "projection":{"thread":{"id":"a"},"visibleTurnItems":[]}}),
        )
        .unwrap();
        let change = |seq, text: &str| {
            json!({"kind":"event","sequence":seq,"event":{"threadId":"a","type":"turn-item.updated",
            "payload":{"id":"item","threadId":"a","type":"assistant_message","text":text}}})
        };
        w.apply("1", &change(9, "a")).unwrap();
        w.apply("1", &change(10, "abc")).unwrap();
        w.apply("1", &change(9, "a")).unwrap();
        w.apply("2", &json!({"kind":"thread.updated","thread":{"id":"b","activeRunId":"r"}})).unwrap();
        let mut roster = Roster { bots: vec![], reactions: HashMap::new(), body: json!({"bots":[{"id":"b"}]}) };
        let snapshot = w.snapshot(&mut roster).unwrap();
        assert!(
            w.rows.len() == 1 && !w.dirty && snapshot["projection"]["visibleTurnItems"][0]["item"]["text"] == "abc"
        );
        assert!(roster.body["bots"][0]["state"] == "working");
        assert!(w.upsert(&json!({"threadId":"b","id":"item"})).is_err());
        for n in 0..=MAX_MESSAGES {
            w.upsert(&json!({"threadId":"a","id":n.to_string()})).unwrap();
        }
        assert!(w.rows.len() == MAX_MESSAGES && w.rows[0].key == "1");
        for key in ["large", "latest"] {
            w.upsert(&json!({"threadId":"a","id":key,"text":"x".repeat(WINDOW_BYTES/2)})).unwrap();
        }
        assert!(
            w.rows.len() == 1 && w.rows[0].key == "latest" && w.bytes <= WINDOW_BYTES && w.more && w.cursor.is_none()
        );
    }
}
