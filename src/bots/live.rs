//! One serial viewer per session and install. Only the current revision needs hashes.
use super::timeline::{Timeline, timeline};
use super::upstream::{Failure::*, Reply, Roster, Transport};
use super::*;
use crate::Db;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant as Tick, MissedTickBehavior};

const MAX_VIEWERS: usize = 8;
const HEARTBEAT: Duration = Duration::from_secs(5);
const IDLE: Duration = Duration::from_secs(60);
static REVISION: AtomicU64 = AtomicU64::new(1);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Poll {
    pub bot: String,
    pub client: String,
    pub since: Option<u64>,
    pub time_zone: Option<String>,
    #[serde(default)]
    pub prefetch: bool,
    #[serde(default)]
    pub reactions: bool,
}

pub(super) fn valid_client(client: &str) -> bool {
    (1..=64).contains(&client.len()) && client.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
}

impl Poll {
    pub fn validate(&self) -> Reply<()> {
        if !plain_id(&self.bot)
            || !valid_client(&self.client)
            || self.time_zone.as_ref().is_some_and(|s| {
                s.is_empty() || s.len() > 64 || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_/+".contains(&b))
            })
        {
            return Err(Invalid);
        }
        Ok(())
    }
}

#[derive(Default)]
struct Revision {
    number: u64,
    hashes: Vec<[u8; 32]>,
    meta: [u8; 32],
    roster: [u8; 32],
}

fn hash(v: &Value) -> [u8; 32] {
    Sha256::digest(v.to_string()).into()
}

impl Revision {
    fn update(&mut self, since: Option<u64>, timeline: Timeline, roster: &Value) -> Option<Value> {
        let Timeline { mut items, mut meta, .. } = timeline;
        let hashes: Vec<_> = items.iter().map(hash).collect();
        let header = hash(&meta);
        let roster_key = hash(roster);
        let snapshot = self.number == 0 || Some(self.number) != since;
        let keep = self.hashes.iter().zip(&hashes).take_while(|(a, b)| a == b).count();
        let roster_changed = self.roster != roster_key;
        if !snapshot && !roster_changed && self.meta == header && self.hashes == hashes {
            return None;
        }
        *self = Self { number: REVISION.fetch_add(1, Ordering::Relaxed), hashes, meta: header, roster: roster_key };
        meta["snapshot"] = json!(snapshot);
        meta["revision"] = json!(self.number);
        if !snapshot {
            meta["since"] = json!(since);
            meta["keep"] = json!(keep);
            items.drain(..keep);
        }
        if snapshot || roster_changed {
            meta["roster"] = roster.clone();
        }
        meta["items"] = Value::Array(items);
        Some(meta)
    }
}

type Key = (Vec<u8>, String);
type Answer = Reply<Option<Value>>;
struct Job {
    poll: Poll,
    left: bool,
    answer: oneshot::Sender<Answer>,
}

#[derive(Default)]
pub(super) struct Viewers(Mutex<HashMap<Key, mpsc::Sender<Job>>>);

pub(super) async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Reply<T> + Send + 'static) -> Reply<T> {
    tokio::task::spawn_blocking(work).await.map_err(|_| Unreachable)?
}

impl Viewers {
    pub async fn request(&self, db: Db, session: &[u8], bots: Arc<Bots>, poll: Poll, left: bool) -> Answer {
        poll.validate()?;
        let send = bots.can_stop();
        if poll.prefetch && !left {
            return blocking(move || {
                let roster = Roster::load(&*bots, json!({}), send, Some(&poll.bot))?;
                snapshot(&*bots, &poll, roster, &mut Revision::default(), None)
            })
            .await;
        }
        let (answer, receive) = oneshot::channel();
        {
            let mut viewers = self.0.lock().unwrap_or_else(|p| p.into_inner());
            viewers.retain(|_, tx| !tx.is_closed());
            let key = (session.to_owned(), poll.client.clone());
            if !viewers.contains_key(&key) {
                if left {
                    return Ok(None);
                }
                if viewers.len() >= MAX_VIEWERS {
                    return Err(Busy);
                }
                let (tx, rx) = mpsc::channel(2);
                tokio::spawn(view(db, key.clone(), bots, send, rx));
                viewers.insert(key.clone(), tx);
            }
            viewers.get(&key).ok_or(Busy)?.try_send(Job { poll, left, answer }).map_err(|_| Busy)?;
        }
        receive.await.map_err(|_| Unreachable)?
    }
}

fn snapshot(
    source: &dyn Transport,
    poll: &Poll,
    mut roster: Roster,
    rev: &mut Revision,
    stream: Option<&upstream::Subscription>,
) -> Answer {
    roster.bot(&poll.bot)?;
    let projection = match stream {
        Some(sub) => sub.snapshot(&mut roster)?,
        None => source.thread(&poll.bot)?,
    };
    let timeline = timeline(&projection, &poll.bot, &roster)?;
    let mut body = roster.body;
    if let Some(row) = body["bots"].as_array_mut().and_then(|rows| rows.iter_mut().find(|b| b["id"] == poll.bot))
        && row["stopped"] != true
    {
        row["state"] = json!(if timeline.items.iter().any(|i| i["kind"] == "text" && i["streaming"] == true) {
            "typing"
        } else if timeline.meta["running"] == true {
            "working"
        } else {
            "idle"
        });
    }
    Ok(rev.update(poll.since, timeline, &body))
}

async fn signed_in(db: &Db, key: Vec<u8>) -> bool {
    db.call(move |conn| {
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions WHERE id_hash=?1 AND expires_at>?2)",
            rusqlite::params![key, crate::now()],
            |row| row.get(0),
        )?)
    })
    .await
    .unwrap_or(false)
}

async fn leave(source: Arc<dyn Transport>, bot: String, client: &str) -> Reply<()> {
    let signal = json!({"left":bot,"client":client});
    blocking(move || source.list(signal).map(|_| ())).await
}

async fn viewing(source: Arc<dyn Transport>, bot: &str, client: &str, send: bool) -> Reply<Roster> {
    let signal = json!({"viewing":bot,"client":client});
    blocking(move || Roster::load(&*source, signal, send, None)).await
}

// The shell stops polling when hidden. Release push suppression while the window is still warm.
fn wake_at(last: Tick, next_viewing: Option<Tick>) -> Tick {
    next_viewing.map_or(last + IDLE, |next| next.min(last + HEARTBEAT))
}

async fn view(db: Db, (session, client): Key, source: Arc<dyn Transport>, send: bool, mut rx: mpsc::Receiver<Job>) {
    let mut current = String::new();
    let mut roster = None;
    let mut stream = None;
    let mut rev = Revision::default();
    let mut sent_zone = None;
    let mut last = Tick::now();
    let mut next_viewing = None;
    let mut check_session = tokio::time::interval(Duration::from_secs(1));
    check_session.set_missed_tick_behavior(MissedTickBehavior::Skip);
    check_session.reset();
    let mut refresh = true;
    loop {
        let wake = if current.is_empty() { last + HEARTBEAT } else { wake_at(last, next_viewing) };
        let job = tokio::select! {
            _ = check_session.tick(), if !current.is_empty() => {
                if !signed_in(&db, session.clone()).await { break; }
                continue;
            }
            _ = tokio::time::sleep_until(wake) => {
                if current.is_empty() || last.elapsed() >= IDLE { break; }
                if last.elapsed() >= HEARTBEAT {
                    let _ = leave(source.clone(), current.clone(), &client).await;
                    next_viewing = None;
                    continue;
                }
                if !signed_in(&db, session.clone()).await { break; }
                next_viewing = Some(Tick::now() + HEARTBEAT);
                match viewing(source.clone(), &current, &client, send).await {
                    Ok(next) if next.bot(&current).is_ok() => roster = Some(Arc::new(next)),
                    _ => break,
                }
                refresh = true;
                continue;
            }
            job = rx.recv() => job,
        };
        let Some(Job { mut poll, left, answer }) = job else { break };
        if left && poll.bot != current {
            let _ = answer.send(Ok(None));
            continue;
        }
        if !current.is_empty() && (left || poll.bot != current) {
            stream = None;
            roster = None;
            rev = Revision::default();
            let old = std::mem::take(&mut current);
            let result = if next_viewing.take().is_some() { leave(source.clone(), old, &client).await } else { Ok(()) };
            if left {
                let _ = answer.send(result.map(|_| None));
                last = Tick::now();
                continue;
            }
        }
        if current.is_empty() {
            let s = source.clone();
            let id = poll.bot.clone();
            let check = blocking(move || {
                let list = s.list(json!({}))?;
                if !items(&list).take(MAX_BOTS).any(|b| b["threadId"] == id) {
                    return Err(Unknown);
                }
                Ok(())
            })
            .await;
            if let Err(e) = check {
                let _ = answer.send(Err(e));
                break;
            }
            current.clone_from(&poll.bot);
        }
        // Rejects stores owner reactions outside the thread projection. Refresh before the 204 shortcut.
        if next_viewing.is_none() || poll.reactions {
            next_viewing = Some(Tick::now() + HEARTBEAT);
            match viewing(source.clone(), &current, &client, send).await {
                Ok(next) if next.bot(&current).is_ok() => roster = Some(Arc::new(next)),
                Ok(_) => {
                    let _ = answer.send(Err(Unknown));
                    break;
                }
                Err(e) => {
                    let _ = answer.send(Err(e));
                    break;
                }
            }
            if answer.is_closed() || !signed_in(&db, session.clone()).await {
                let _ = answer.send(Err(Off));
                break;
            }
            refresh = true;
        }
        if stream.is_none() {
            let s = source.clone();
            let bot = current.clone();
            match blocking(move || s.subscribe(&bot)).await {
                Ok(sub) => stream = Some(Arc::new(sub)),
                Err(e) => {
                    let _ = answer.send(Err(e));
                    break;
                }
            }
            if answer.is_closed() || !signed_in(&db, session.clone()).await {
                let _ = answer.send(Err(Off));
                break;
            }
        }
        let (Some(rows), Some(sub)) = (roster.clone(), stream.clone()) else { break };
        if send && let Some(zone) = poll.time_zone.take().filter(|z| Some(z) != sent_zone.as_ref()) {
            let s = source.clone();
            // A failed optional preference update must not prevent reading the chat.
            if let Ok(zone) = blocking(move || s.set_time_zone(&zone).map(|()| zone)).await {
                sent_zone = Some(zone);
            }
        }
        if !refresh && poll.since == Some(rev.number) && !sub.changed() {
            let _ = answer.send(Ok(None));
            last = Tick::now();
            continue;
        }
        let s = source.clone();
        let mut previous = std::mem::take(&mut rev);
        let result = blocking(move || {
            let data = snapshot(&*s, &poll, (*rows).clone(), &mut previous, Some(&sub))?;
            Ok((previous, data))
        })
        .await;
        match result {
            Ok((next, data)) => {
                rev = next;
                refresh = false;
                let _ = answer.send(Ok(data));
                last = Tick::now();
            }
            Err(e) => {
                let _ = answer.send(Err(e));
                break;
            }
        }
    }
    rx.close();
    drop(stream);
    drop(roster);
    if next_viewing.is_some() {
        let _ = leave(source, current, &client).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_poll_lapse_releases_presence_before_expiring_the_window() {
        let start = Tick::now();
        let pulse = start + Duration::from_secs(5);
        let last = start + Duration::from_secs(2);
        assert_eq!(wake_at(last, Some(pulse)), pulse);
        assert_eq!(wake_at(last, Some(pulse + HEARTBEAT)), last + Duration::from_secs(5));
        assert_eq!(wake_at(last, None), last + Duration::from_secs(60));
    }

    #[test]
    fn reaction_changes_replace_the_message_without_a_thread_event_or_roster_delta() {
        let mut rev = Revision::default();
        let mut since = None;
        for reaction in [Value::Null, json!("👍"), json!("❤️"), Value::Null] {
            let timeline = Timeline {
                items: vec![json!({"id":"first"}), json!({"id":"reply","reaction":reaction})],
                meta: json!({"sequence":7}),
                run: None,
            };
            let body = rev.update(since, timeline, &json!({"bots":[]})).unwrap();
            if since.is_some() {
                assert!(body["keep"] == 1 && body["roster"].is_null());
                assert_eq!(body["items"], json!([{"id":"reply","reaction":reaction}]));
            }
            since = body["revision"].as_u64();
        }
    }

    #[test]
    fn revision_keeps_only_the_common_prefix_and_resets_on_a_gap() {
        let mut rev = Revision::default();
        let timeline = |items: &[&str]| Timeline {
            items: items.iter().map(|s| json!({"text":s})).collect(),
            meta: json!({"running":true}),
            run: None,
        };
        let roster = json!({"bots":[]});
        let start = rev.update(None, timeline(&["a", "b"]), &roster).unwrap();
        assert!(start["snapshot"] == true && start["roster"] == roster);
        let since = start["revision"].as_u64();
        assert!(rev.update(since, timeline(&["a", "b"]), &roster).is_none());
        let change = rev.update(since, timeline(&["a", "bc", "d"]), &roster).unwrap();
        assert!(change["keep"] == 1 && change["items"][0]["text"] == "bc" && change["roster"].is_null());
        let remove = rev.update(change["revision"].as_u64(), timeline(&["a"]), &roster).unwrap();
        assert!(remove["keep"] == 1 && remove["items"] == json!([]));
        assert!(rev.update(since, timeline(&["a"]), &roster).unwrap()["snapshot"] == true);
    }
}
