//! An unguessable client capability is returned once per connection. Store only its digest.
//! Reserve capacity before dispatch; never hold the hub database lock during SSH or Git.
use super::*;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

const LIMIT: i64 = 16;
// Keep the page's 100 results plus a private floor per retained owner.
const OWNERS: i64 = 256;
const PRIVATE: i64 = 8;
const PER_OWNER: i64 = 2;
const STORE: &str = "Forge receipts unavailable. Repeat the same call when storage recovers.";

pub(super) struct Owner {
    handle: String,
    pub digest: String,
    attached: bool,
    pin: Option<fs::File>,
}

pub(super) struct Receipt {
    pub id: i64,
    pub repo: String,
    pub recipe: String,
    pub commit: String,
    pub snapshot: String,
    pub created_ms: i64,
    pub until: i64,
    pub key: String,
}

impl Receipt {
    pub fn matches(&self, j: &JobStatus) -> bool {
        j.origin == Origin::Mcp
            && j.id == self.id
            && j.created_ms == self.created_ms
            && j.repo == self.repo
            && j.recipe == self.recipe
            && j.snapshot == self.snapshot
    }

    fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: r.get(0)?,
            repo: r.get(1)?,
            recipe: r.get(2)?,
            commit: r.get(3)?,
            snapshot: r.get(4)?,
            created_ms: r.get(5)?,
            until: r.get(6)?,
            key: r.get(7)?,
        })
    }
}

const COLS: &str = "id,repo,recipe,revision,snapshot,created_ms,until_ms,request_key";

pub(crate) fn schema(db: &Connection) -> rusqlite::Result<()> {
    for (name, ty) in [
        ("owner", "TEXT"),
        ("request_key", "TEXT"),
        ("repo", "TEXT"),
        ("recipe", "TEXT"),
        ("revision", "TEXT"),
        ("active", "INTEGER NOT NULL DEFAULT 0"),
        ("until_ms", "INTEGER"),
        ("run_no", "INTEGER"),
        ("retired", "INTEGER NOT NULL DEFAULT 0"),
        ("outcome", "TEXT"),
        ("seen_ms", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        crate::mcp::add_column(db, "forge_clients", name, ty)?;
    }
    db.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS forge_request ON forge_clients(request_key);
        CREATE INDEX IF NOT EXISTS forge_owner ON forge_clients(owner,id);",
    )
}

fn owner_lock(file: &fs::File, digest: &str, attach: bool) -> Result<bool, String> {
    use std::os::fd::AsRawFd;
    // OFD locks are scoped to this open file, not the server PID. Probe with
    // a conflicting write lock without acquiring it or delaying the client.
    let mut lock = libc::flock {
        l_type: if attach { libc::F_RDLCK } else { libc::F_WRLCK } as _,
        l_whence: libc::SEEK_SET as _,
        l_start: i64::from_str_radix(digest.get(..15).ok_or(STORE)?, 16).map_err(|_| STORE)?,
        l_len: 1,
        l_pid: 0,
    };
    let op = if attach { libc::F_OFD_SETLK } else { libc::F_OFD_GETLK };
    // SAFETY: the file descriptor and flock are live for the duration of fcntl.
    if unsafe { libc::fcntl(file.as_raw_fd(), op, &mut lock) } < 0 {
        return Err(STORE.into());
    }
    Ok(lock.l_type != libc::F_UNLCK as i16)
}

impl Owner {
    pub fn new() -> Option<Self> {
        let mut bytes = [0; 16];
        fs::File::open("/dev/urandom").ok()?.read_exact(&mut bytes).ok()?;
        Some(Self::from(hex(&bytes), false))
    }

    fn from(handle: String, attached: bool) -> Self {
        Self { digest: hex(&Sha256::digest(handle.as_bytes())), handle, attached, pin: None }
    }

    pub fn handle(&self) -> &str {
        &self.handle
    }

    pub fn resume(&mut self, db: &Connection, handle: &str) -> Result<(), String> {
        if handle == self.handle {
            return Ok(());
        }
        let err = "Invalid or expired resume handle. Use only your private handle from forge_submit.";
        if handle.len() != 32 || !handle.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(err.into());
        }
        let mut next = Self::from(handle.to_owned(), true);
        let tx =
            rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate).map_err(|_| STORE)?;
        if !next.known(&tx).map_err(|_| STORE)? {
            return Err(err.into());
        }
        next.pin(&tx)?;
        tx.commit().map_err(|_| STORE)?;
        *self = next;
        Ok(())
    }

    fn known(&self, db: &Connection) -> rusqlite::Result<bool> {
        db.query_row("SELECT EXISTS(SELECT 1 FROM forge_clients WHERE owner=?1)", [&self.digest], |r| r.get(0))
    }

    // Each attached session holds a shared lock on one byte in a single
    // empty file. Socket and stdio clients can live in different processes.
    // The kernel releases pins on disconnect or crash, including concurrent
    // resumes. Only a database transaction can add or reclaim an owner.
    fn pin(&mut self, db: &Connection) -> Result<(), String> {
        use std::os::unix::fs::OpenOptionsExt;
        if self.pin.is_none()
            && let Some(path) = db.path().filter(|s| !s.is_empty())
        {
            let file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(format!("{path}.forge-locks"))
                .map_err(|_| STORE)?;
            owner_lock(&file, &self.digest, true)?;
            self.pin = Some(file);
        }
        Ok(())
    }

    fn make_room(&self, db: &Connection) -> Result<(), String> {
        let mut q = db
            .prepare(
                "SELECT owner FROM forge_clients WHERE owner IS NOT NULL GROUP BY owner
            HAVING max(active)=0 ORDER BY max(seen_ms),max(rowid)",
            )
            .map_err(|_| STORE)?;
        let mut rows = q.query([]).map_err(|_| STORE)?;
        let mut oldest = None;
        while let Some(row) = rows.next().map_err(|_| STORE)? {
            let owner: String = row.get(0).map_err(|_| STORE)?;
            if !self.pin.as_ref().map(|f| owner_lock(f, &owner, false)).transpose()?.unwrap_or(false) {
                oldest = Some(owner);
                break;
            }
            oldest.get_or_insert(owner);
        }
        drop(rows);
        let owner = oldest.ok_or("All Forge owners have active builds. Nothing submitted. Wait for a build to finish, then retry the same run.")?;
        db.execute("DELETE FROM forge_clients WHERE owner=?1", [owner]).map_err(|_| STORE)?;
        Ok(())
    }

    pub fn touch(&self, db: &Connection) -> Result<(), String> {
        if self.attached {
            db.execute(
                "UPDATE forge_clients SET seen_ms=?2 WHERE rowid=(
                SELECT max(rowid) FROM forge_clients WHERE owner=?1) AND seen_ms<?2-60000",
                params![self.digest, forge::now_ms()],
            )
            .map_err(|_| STORE)?;
        }
        Ok(())
    }

    pub fn cached(&self, db: &Connection, receipt: &Receipt) -> Result<Option<JobStatus>, String> {
        let value: Option<String> = db
            .query_row(
                "SELECT outcome FROM forge_clients WHERE owner=?1 AND request_key=?2",
                params![self.digest, receipt.key],
                |r| r.get(0),
            )
            .map_err(|_| STORE)?;
        value.map(|s| serde_json::from_str(&s).map(redact).map_err(|_| STORE.to_owned())).transpose()
    }

    pub fn list(&self, db: &Connection) -> Result<Vec<Value>, String> {
        let mut q = db
            .prepare(
                "SELECT id,repo,recipe,revision FROM forge_clients WHERE owner=?1 AND id>0 ORDER BY id DESC LIMIT 100",
            )
            .map_err(|_| STORE)?;
        q.query_map([&self.digest], |r| {
            Ok(json!({"job_id":r.get::<_,i64>(0)?,"repo":r.get::<_,String>(1)?,
            "recipe":r.get::<_,String>(2)?,"commit":r.get::<_,String>(3)?}))
        })
        .and_then(Iterator::collect)
        .map_err(|_| STORE.into())
    }

    pub fn get(&self, db: &Connection, id: i64) -> Result<Receipt, String> {
        db.query_row(
            &format!("SELECT {COLS} FROM forge_clients WHERE owner=?1 AND id=?2 AND id>0"),
            params![self.digest, id],
            Receipt::row,
        )
        .optional()
        .map_err(|_| STORE)?
        .ok_or_else(|| {
            "No such build here. After reconnect pass your private resume from forge_submit, or call forge_list.".into()
        })
    }

    pub fn existing(&self, db: &Connection, key: &str) -> Result<Option<Receipt>, String> {
        db.query_row(
            &format!("SELECT {COLS} FROM forge_clients WHERE owner=?1 AND request_key=?2"),
            params![self.digest, key],
            Receipt::row,
        )
        .optional()
        .map_err(|_| STORE.into())
    }

    pub fn reserve(
        &mut self,
        db: &Connection,
        jobs: &Jobs,
        req: &Receipt,
        run: u32,
        agent: Option<&str>,
    ) -> Result<(), String> {
        // Recheck outside the transaction. Check other owners too before
        // worker history rolls over, even if no one polled their last job.
        let pending: Vec<Receipt> = db
            .prepare(&format!(
                "SELECT {COLS} FROM forge_clients WHERE active=1 AND id>0
            AND (owner=?1 OR (SELECT count(*) FROM forge_clients WHERE active=1)>=?2
                OR until_ms<=?3 OR rowid<=(SELECT max(rowid)-?4 FROM forge_clients))"
            ))
            .and_then(|mut q| {
                q.query_map(params![self.digest, LIMIT, forge::now_ms(), forge::HISTORY / 2], Receipt::row)?.collect()
            })
            .map_err(|_| STORE)?;
        for r in pending {
            if let Ok(j) = jobs.status(r.id)
                && r.matches(&j)
                && !matches!(j.state, JobState::Queued | JobState::Running)
            {
                let job = if j.state == JobState::Failed { jobs.detail(j) } else { j };
                complete(db, &r.key, Some(&job))?;
            }
        }
        let tx = db.unchecked_transaction().map_err(|_| STORE)?;
        tx.execute("UPDATE forge_clients SET active=0 WHERE active=1 AND until_ms<=?1", [forge::now_ms()])
            .map_err(|_| STORE)?;
        let known = self.known(&tx).map_err(|_| STORE)?;
        if self.attached && !known {
            return Err("Receipt history expired. Start a fresh connection for new work.".into());
        }
        self.pin(&tx)?;
        if !known {
            let count: i64 =
                tx.query_row("SELECT count(DISTINCT owner) FROM forge_clients", [], |r| r.get(0)).map_err(|_| STORE)?;
            if count >= OWNERS {
                self.make_room(&tx)?;
            }
        }
        if self.existing(&tx, &req.key)?.is_some() {
            return Err("Submission already reserved. Repeat the identical call to check it.".into());
        }
        let (total, mine, retired): (i64, i64, u32) = tx
            .query_row(
                "SELECT coalesce(sum(active),0),coalesce(sum(active) FILTER(WHERE owner=?1),0),
            coalesce(max(retired) FILTER(WHERE owner=?1),0) FROM forge_clients",
                [&self.digest],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(|_| STORE)?;
        if run <= retired {
            return Err(format!("Earlier receipt expired. For a deliberate new build use run greater than {retired}."));
        }
        if mine >= PER_OWNER {
            return Err(self.wait_for_room(&tx, "Your limit is two active builds."));
        }
        if total >= LIMIT {
            return Err(self.wait_for_room(&tx, "Forge queue full (16 active MCP builds)."));
        }
        tx.execute("INSERT INTO forge_clients (id,created_ms,snapshot,agent,owner,request_key,repo,recipe,revision,active,until_ms,run_no,retired,seen_ms)
            VALUES(0,?1,?2,?3,?4,?2,?5,?6,?7,1,?8,?9,?10,?1)",
            params![req.created_ms,req.key,agent.unwrap_or("MCP"),self.digest,req.repo,req.recipe,req.commit,req.until,run,retired]).map_err(|_|STORE)?;
        prune(&tx).map_err(|_| STORE)?;
        tx.commit().map_err(|_| STORE)?;
        self.attached = true;
        Ok(())
    }

    pub fn wait_for_room(&self, db: &Connection, reason: &str) -> String {
        let ids = db
            .query_row(
                "SELECT group_concat(id, ', ') FROM forge_clients WHERE owner=?1 AND active=1 AND id>0",
                [&self.digest],
                |r| r.get::<_, Option<String>>(0),
            )
            .ok()
            .flatten();
        let wait = ids.map_or_else(
            || "Wait for capacity and check forge_list.".to_owned(),
            |ids| format!("Wait with forge_status for one of your active jobs ({ids}) to finish."),
        );
        format!("{reason} Nothing submitted. {wait} Retry the identical request. Do not change run.")
    }

    pub fn reject(&mut self, db: &Connection, key: &str) {
        if db.execute("DELETE FROM forge_clients WHERE request_key=?1 AND id=0", [key]).is_ok() {
            self.attached = self.known(db).unwrap_or(true);
        }
    }

    pub fn confirm(&self, db: &Connection, key: &str, j: &JobStatus) -> Result<(), String> {
        db.execute(
            "UPDATE forge_clients SET id=?1,snapshot=?2,created_ms=?3 WHERE owner=?4 AND request_key=?5 AND id=0",
            params![j.id, j.snapshot, j.created_ms, self.digest, key],
        )
        .map_err(|_| STORE)?;
        Ok(())
    }
}

pub(super) fn complete(db: &Connection, key: &str, job: Option<&JobStatus>) -> Result<(), String> {
    // The worker can recycle its snapshot and raw log. Only retain the
    // screened outcome needed to replay the private receipt.
    let outcome = job
        .map(|job| {
            let mut saved = job.clone();
            saved.output = None;
            serde_json::to_string(&redact(saved)).map_err(|_| STORE)
        })
        .transpose()?;
    let tx = db.unchecked_transaction().map_err(|_| STORE)?;
    if tx
        .execute(
            "UPDATE forge_clients SET active=0,outcome=coalesce(?2,outcome),seen_ms=?3
        WHERE request_key=?1 AND (active=1 OR outcome IS NULL)",
            params![key, outcome, forge::now_ms()],
        )
        .map_err(|_| STORE)?
        > 0
    {
        prune(&tx).map_err(|_| STORE)?;
    }
    tx.commit().map_err(|_| STORE.into())
}

fn prune(db: &Connection) -> rusqlite::Result<()> {
    // A previously acknowledged run must never silently turn into new work after eviction.
    let mut q = db.prepare(
        "SELECT id,owner,run_no FROM (
            SELECT rowid AS id, owner,run_no,
              row_number() OVER (PARTITION BY owner ORDER BY rowid DESC) AS mine,
              row_number() OVER (ORDER BY rowid DESC) AS recent
            FROM forge_clients WHERE active=0
        ) WHERE recent>?1 AND (owner IS NULL OR mine>?2)",
    )?;
    let old = q
        .query_map([forge::HISTORY, PRIVATE], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<u32>>(2)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, owner, run) in old {
        db.execute("UPDATE forge_clients SET retired=max(retired,?1) WHERE owner=?2", params![run, owner])?;
        db.execute("DELETE FROM forge_clients WHERE rowid=?1", [id])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_table_with_only_active_owners_is_not_a_storage_failure() {
        let db = Connection::open_in_memory().unwrap();
        crate::mcp::init_schema(&db).unwrap();
        for id in 1..=OWNERS {
            db.execute(
                "INSERT INTO forge_clients(id,created_ms,snapshot,agent,owner,active)
                VALUES(?1,0,'fixture','fixture',?2,1)",
                params![id, format!("{id:064x}")],
            )
            .unwrap();
        }
        let newcomer = Owner::new().unwrap();
        let refusal = newcomer.make_room(&db).unwrap_err();
        assert!(refusal.contains("active") && refusal.contains("Wait") && refusal.contains("same run"), "{refusal}");
        assert_eq!(
            db.query_row("SELECT count(*) FROM forge_clients WHERE active=1", [], |r| r.get::<_, i64>(0)).unwrap(),
            OWNERS
        );
        db.execute("UPDATE forge_clients SET active=0 WHERE id=1", []).unwrap();
        newcomer.make_room(&db).unwrap();
        assert_eq!(db.query_row("SELECT count(*) FROM forge_clients", [], |r| r.get::<_, i64>(0)).unwrap(), OWNERS - 1);
    }
}
