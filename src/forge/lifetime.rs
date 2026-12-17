//! Queue limits and time fences are enforced by the durable queue, even without another claim.
use super::*;

pub(crate) const MAX_ACTIVE: i64 = 32;
pub(crate) const HISTORY: i64 = 100;

pub(crate) fn deadline(origin: Origin, created: i64, timeout: u64) -> i64 {
    // MCP has a single budget from admission. Interactive/CLI jobs get separate queue time.
    let queue = if origin == Origin::Mcp { 0 } else { 600_000 };
    created.saturating_add(queue).saturating_add(timeout.min(i64::MAX as u64) as i64)
}

impl Forge {
    pub(crate) fn settle(&self) -> Result<()> {
        let mut db = self.conn()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        self.expire(&tx, self.now_ms(), None)?;
        tx.commit()?;
        self.prune(&db)
    }

    pub(super) fn expire(&self, db: &Connection, now: i64, id: Option<i64>) -> Result<()> {
        db.execute(
            "UPDATE forge_jobs SET state='queued',worker=NULL,lease_until=NULL,started_ms=NULL,updated_ms=?1
            WHERE state='running' AND lease_until<=?1 AND deadline_ms>?1
            AND retry_safe=1 AND cancel_requested=0 AND attempts<?2 AND (?3 IS NULL OR id=?3)",
            params![now, MAX_ATTEMPTS, id],
        )?;
        // Record the actual boundary, even when the first reader arrives much later.
        db.execute(
            "UPDATE forge_jobs SET state=CASE WHEN cancel_requested THEN 'cancelled' ELSE 'failed' END,
            error=CASE WHEN cancel_requested THEN 'cancelled' ELSE 'lease expired before completion; not retried' END,
            worker=NULL,updated_ms=lease_until,lease_until=NULL
            WHERE state='running' AND lease_until<=?1 AND lease_until<deadline_ms AND (?2 IS NULL OR id=?2)",
            params![now, id],
        )?;
        db.execute(
            "UPDATE forge_jobs SET state=CASE WHEN cancel_requested THEN 'cancelled' ELSE 'failed' END,
            error=CASE WHEN cancel_requested THEN 'cancelled' ELSE 'recipe deadline elapsed' END,
            worker=NULL,lease_until=NULL,updated_ms=deadline_ms
            WHERE state IN ('running','queued') AND deadline_ms<=?1 AND (?2 IS NULL OR id=?2)",
            params![now, id],
        )?;
        Ok(())
    }
}

impl Forge {
    // A committed deletion leaves a durable GC entry. Remove a file only while holding
    // the writer lock and after checking every remaining snapshot reference.
    pub(super) fn prune(&self, db: &Connection) -> Result<()> {
        let tx = db.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM forge_jobs WHERE id IN
          (SELECT id FROM forge_jobs WHERE state NOT IN ('queued','running') ORDER BY id DESC LIMIT -1 OFFSET ?1)",
            [HISTORY],
        )?;
        tx.commit()?;
        self.collect(db)
    }

    fn collect(&self, db: &Connection) -> Result<()> {
        let tx = db.unchecked_transaction()?;
        let garbage: Vec<String> = tx
            .prepare("DELETE FROM forge_gc RETURNING digest")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for digest in garbage {
            digest_hex(&digest)?;
            let referenced: bool =
                tx.query_row("SELECT EXISTS(SELECT 1 FROM forge_jobs WHERE snapshot=?1)", [&digest], |r| r.get(0))?;
            if !referenced
                && let Err(e) = fs::remove_file(self.snapshot_path(&digest))
                && e.kind() != ErrorKind::NotFound
            {
                return Err(e.into());
            }
        }
        tx.commit()?;
        Ok(())
    }
}
