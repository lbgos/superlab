use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(in crate::bots) struct Input {
    pub(super) thread_id: String,
    id: Option<String>,
    title: String,
    prompt: String,
    enabled: bool,
    schedule: Value,
    #[serde(default, deserialize_with = "expires")]
    expires_at: Option<Value>,
}

// Absent preserves the current expiry, explicit null removes it.
fn expires<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(d).map(Some)
}

fn writable(schedule: &Value) -> bool {
    match schedule["type"].as_str() {
        Some("once") => only(schedule, &["type", "runAt"]) && time(&schedule["runAt"]).is_some(),
        Some("interval") => {
            only(schedule, &["type", "everyMs"]) && schedule["everyMs"].as_u64().is_some_and(|n| n >= 300_000)
        }
        Some("fixed_time") => {
            only(schedule, &["type", "timeOfDay", "weekdays"])
                && schedule["timeOfDay"].as_str().and_then(|s| s.split_once(':')).is_some_and(|(h, m)| {
                    (1..=2).contains(&h.len())
                        && m.len() == 2
                        && h.bytes().chain(m.bytes()).all(|c| c.is_ascii_digit())
                        && h.parse::<u8>().is_ok_and(|n| n <= 23)
                        && m.parse::<u8>().is_ok_and(|n| n <= 59)
                })
                && schedule.get("weekdays").is_none_or(|days| {
                    days.as_array().is_some_and(|a| a.iter().all(|d| matches!(d.as_u64(), Some(0..=6))))
                })
        }
        _ => false,
    }
}

fn bound(t: &Value, thread_id: &str) -> bool {
    t["threadId"] == thread_id && matches!(t["schedule"]["type"].as_str(), Some("once" | "fixed_time" | "interval"))
}

pub(super) fn wakes(v: &Value, bot: &str) -> Reply<Value> {
    let automations = array(&v["automations"])?
        .iter()
        .filter(|a| {
            a["botThreadId"] == bot
                && a["kind"] == "schedule"
                && matches!(a["schedule"]["type"].as_str(), Some("once" | "fixed_time" | "interval"))
        })
        .collect::<Vec<_>>();
    Ok(json!({"automations":automations}))
}

fn tasks(v: &Value, bot: &str) -> Reply<Value> {
    let tasks = array(&v["tasks"])?
        .iter()
        .filter(|t| bound(t, bot))
        .map(|t| {
            pick(
                t,
                &[
                    "id",
                    "threadId",
                    "title",
                    "prompt",
                    "enabled",
                    "schedule",
                    "nextRunAt",
                    "lastRunAt",
                    "lastRunStatus",
                    "runCount",
                    "lastRunError",
                    "lastRunOutput",
                    "expiresAt",
                    "blockedByPolicy",
                    "createdAt",
                    "updatedAt",
                ],
            )
        })
        .collect::<Vec<_>>();
    Ok(json!({"timeZone":v["timeZone"],"tasks":tasks}))
}

fn upsert(input: Input, bot: &Value, existing: Option<&Value>) -> Reply<Value> {
    valid(
        writable(&input.schedule)
            && !input.title.trim().is_empty()
            && !input.prompt.trim().is_empty()
            && input.expires_at.as_ref().is_none_or(|v| v.is_null() || time(v).is_some()),
    )?;
    let mut payload = if let Some(t) = existing {
        let mut p = pick(
            t,
            &["id", "threadMode", "workspaceStrategy", "projectId", "modelSelection", "runtimeMode", "interactionMode"],
        );
        p["requireExisting"] = json!(true);
        p
    } else {
        if !bot["projectId"].is_string() || !bot["modelSelection"].is_object() {
            return Err(Changed);
        }
        json!({"projectId":bot["projectId"],"modelSelection":bot["modelSelection"],"workspaceStrategy":{"type":"root"},
            "runtimeMode":"full-access","interactionMode":"default","threadMode":"continue"})
    };
    payload["threadId"] = Value::String(input.thread_id);
    payload["title"] = Value::String(input.title);
    payload["prompt"] = Value::String(input.prompt);
    payload["enabled"] = json!(input.enabled);
    payload["schedule"] = input.schedule;
    if let Some(expiry) = input.expires_at {
        payload["expiresAt"] = expiry;
    }
    Ok(payload)
}

pub(super) fn dispatch(bots: &Bots, call: Panel) -> Reply<Value> {
    let (thread, id) = match &call {
        ScheduledTasks { thread_id } => (thread_id, None),
        TaskUpsert(input) => (&input.thread_id, input.id.clone()),
        TaskSetEnabled { thread_id, id, .. } | TaskRunNow { thread_id, id } | TaskDelete { thread_id, id } => {
            (thread_id, Some(id.clone()))
        }
        _ => return Err(Invalid),
    };
    if !matches!(call, ScheduledTasks { .. }) && !bots.can_stop() {
        return Err(Off);
    }
    let thread = thread.clone();
    let bot = bots.listed(&thread)?;
    if bot["standalone"] == true {
        return Err(Off);
    }
    let list = || bots.exchange("scheduledTasks.subscribe", json!({}));
    if matches!(call, ScheduledTasks { .. }) {
        return tasks(&list()?, &thread);
    }
    // Recheck ownership on a read socket before minting a single-use operate ticket.
    let snapshot;
    let existing = if let Some(id) = &id {
        valid(text(id, 1, 512))?;
        snapshot = list()?;
        Some(array(&snapshot["tasks"])?.iter().find(|t| t["id"] == *id && bound(t, &thread)).ok_or(Conflict)?)
    } else {
        None
    };
    let (tag, payload) = action(call, &bot, existing)?;
    let result = bots.exchange(tag, payload)?;
    let returned = if tag == "scheduledTasks.delete" {
        &result["id"]
    } else {
        if !bound(&result["task"], &thread) {
            return Err(Changed);
        }
        &result["task"]["id"]
    };
    if !returned.is_string() || id.is_some_and(|id| *returned != id) {
        return Err(Changed);
    }
    Ok(json!({"ok":true}))
}

fn action(call: Panel, bot: &Value, existing: Option<&Value>) -> Reply<(&'static str, Value)> {
    Ok(match call {
        TaskUpsert(input) => ("scheduledTasks.upsert", upsert(input, bot, existing)?),
        TaskSetEnabled { id, enabled, .. } => ("scheduledTasks.setEnabled", json!({"id":id,"enabled":enabled})),
        TaskRunNow { id, .. } => ("scheduledTasks.runNow", json!({"id":id})),
        TaskDelete { id, .. } => ("scheduledTasks.delete", json!({"id":id})),
        _ => return Err(Invalid),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn panel(endpoint: &str, body: Value) -> Panel {
        let call: Panel = serde_json::from_value(json!({"endpoint":endpoint,"body":body})).unwrap();
        assert!(matches!(call.read_ticket(), Ok(Some(Some("t")))));
        call
    }

    #[test]
    fn schedules_exclude_other_threads_and_webhooks_and_dispatch_only_the_bound_id() {
        panel("scheduledTasks", json!({"threadId":"t"}));
        let row =
            json!({"id":"a","threadId":"t","schedule":{"type":"interval","everyMs":300000},"webhook":{"url":"omit"}});
        let list = json!({"tasks":[row,{"threadId":"other","schedule":{"type":"once"}},{"threadId":"t","schedule":{"type":"webhook"}}],"timeZone":"UTC"});
        let visible = tasks(&list, "t").unwrap();
        assert!(
            visible["timeZone"] == "UTC"
                && visible["tasks"].as_array().unwrap().len() == 1
                && visible["tasks"][0].get("webhook").is_none()
        );
        for (endpoint, tag, payload) in [
            ("taskSetEnabled", "scheduledTasks.setEnabled", json!({"id":"a","enabled":false})),
            ("taskRunNow", "scheduledTasks.runNow", json!({"id":"a"})),
            ("taskDelete", "scheduledTasks.delete", json!({"id":"a"})),
        ] {
            let mut body = payload.clone();
            body["threadId"] = json!("t");
            let (method, wire) = action(panel(endpoint, body), &Value::Null, Some(&row)).unwrap();
            assert!(method == tag && wire == payload);
        }
    }

    #[test]
    fn new_tasks_use_the_bot_while_edits_preserve_target_settings_and_explicit_expiry_removal() {
        let bot = json!({"projectId":"p","modelSelection":{"instanceId":"p","model":"m"}});
        let mut body = json!({"threadId":"t","title":"Wake","prompt":"Go","enabled":true,
            "schedule":{"type":"fixed_time","timeOfDay":"09:00","weekdays":[0,6]}});
        let (method, mut row) = action(panel("taskUpsert", body.clone()), &bot, None).unwrap();
        assert!(
            method == "scheduledTasks.upsert"
                && row["projectId"] == "p"
                && row["threadId"] == "t"
                && row["modelSelection"] == bot["modelSelection"]
                && row["runtimeMode"] == "full-access"
                && row.get("expiresAt").is_none()
                && row.get("id").is_none()
        );
        row["modelSelection"]["model"] = json!("old");
        row["id"] = json!("a");
        body["id"] = json!("a");
        body["expiresAt"] = Value::Null;
        body["schedule"] = json!({"type":"once","runAt":"2027-01-01T00:00:00Z"});
        let (_, edited) = action(panel("taskUpsert", body.clone()), &bot, Some(&row)).unwrap();
        assert!(
            edited["modelSelection"] == row["modelSelection"]
                && edited["requireExisting"] == true
                && edited.get("expiresAt") == Some(&Value::Null)
        );
        for schedule in [
            json!({"type":"webhook"}),
            json!({"type":"interval","everyMs":299999}),
            json!({"type":"fixed_time","timeOfDay":"24:00"}),
            json!({"type":"fixed_time","timeOfDay":"09:00","weekdays":[7]}),
        ] {
            body["schedule"] = schedule;
            assert!(action(panel("taskUpsert", body.clone()), &bot, Some(&row)).is_err());
        }
    }
}
