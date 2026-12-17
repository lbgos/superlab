//! Queue timestamps share a boot-time clock across short-lived receive, work
//! and status processes. Anchor it to civil time once for persisted timestamps.
use super::*;

fn boot_ms() -> i64 {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime writes one timespec to the provided reference.
    assert_eq!(unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut time) }, 0);
    time.tv_sec * 1000 + time.tv_nsec / 1_000_000
}

fn epoch() -> i64 {
    let wall = SystemTime::now().duration_since(UNIX_EPOCH).expect("system time before epoch");
    wall.as_millis() as i64 - boot_ms()
}

pub(super) struct Clock(i64);

impl Clock {
    pub(super) fn open(db: &mut Connection) -> Result<Self> {
        let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS forge_clock (boot TEXT PRIMARY KEY, epoch INTEGER NOT NULL)")?;
        // A reboot invalidates the old lease clock. No old executor can still
        // own a lease and we cannot bound time spent waiting across boots.
        if tx.execute("DELETE FROM forge_clock WHERE boot<>?1", [&boot])? > 0 {
            tx.execute(
                "UPDATE forge_jobs SET state=CASE WHEN cancel_requested THEN 'cancelled' ELSE 'failed' END,
                error='lease lost on worker restart', lease_until=NULL, worker=NULL
                WHERE state IN ('running','queued')",
                [],
            )?;
        }
        tx.execute("INSERT OR IGNORE INTO forge_clock VALUES(?1,?2)", params![boot, epoch()])?;
        let anchor = tx.query_row("SELECT epoch FROM forge_clock WHERE boot=?1", [&boot], |r| r.get(0))?;
        tx.commit()?;
        Ok(Self(anchor))
    }
}

impl Forge {
    pub(super) fn now_ms(&self) -> i64 {
        self.clock.0 + boot_ms()
    }
}

// The hub owns admission and routing timestamps. Only a remaining budget
// crosses the network, never an absolute cutoff on the other machine.
pub(crate) fn now_ms() -> i64 {
    static ANCHOR: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    ANCHOR.get_or_init(epoch) + boot_ms()
}

pub(crate) fn remaining_ms(deadline: i64) -> u64 {
    deadline.saturating_sub(now_ms()).max(0) as u64
}
