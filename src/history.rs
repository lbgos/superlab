//! Per-host time series: one row per host and minute from each completed collection
//! round, kept for 24 hours. Only hosts that answered in that round are written, so a
//! missing minute means no data, never a carried-over value.

use std::collections::BTreeMap;

use anyhow::Result;
use rusqlite::{Connection, params};
use serde::Serialize;

use crate::fleet::{GuestStatus, HostKind, HostReport, StorageStatus, is_network_share};
use crate::status::{Cache, Entry};

pub const RETENTION_SECS: u64 = 24 * 3600;
pub const MAX_MINUTES: u32 = 1440;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Sample {
    /// Start of the minute, unix seconds.
    pub t: u64,
    pub cpu_busy_pct: Option<f64>,
    pub mem_used_frac: Option<f64>,
    /// Highest used fraction across host pools, excluding Linux network mounts.
    pub storage_used_frac: Option<f64>,
    /// Proxmox storage id, or filesystem type for a mount point.
    pub storage_pool: Option<String>,
    pub iowait_pct: Option<f64>,
    /// Proxmox hosts only; templates excluded.
    pub guests_running: Option<u32>,
    pub guests_total: Option<u32>,
}

#[derive(Debug, Serialize)]
pub struct HostSeries {
    pub host: String,
    /// Oldest first.
    pub samples: Vec<Sample>,
}

#[derive(Debug, Serialize)]
pub struct History {
    pub from: u64,
    pub to: u64,
    /// Expected spacing between samples; a larger step between two samples is a gap.
    pub interval_secs: u64,
    pub hosts: Vec<HostSeries>,
}

pub fn init_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS host_history (
             host TEXT NOT NULL,
             minute INTEGER NOT NULL,
             cpu_busy_pct REAL, mem_used_frac REAL, storage_used_frac REAL, storage_pool TEXT,
             iowait_pct REAL, guests_running INTEGER, guests_total INTEGER,
             PRIMARY KEY (host, minute)
         ) WITHOUT ROWID;
         CREATE INDEX IF NOT EXISTS host_history_minute ON host_history (minute);",
    )
}

fn sample(r: &HostReport, at: u64) -> Sample {
    let storage = r
        .storage
        .iter()
        .filter(|p| p.status != StorageStatus::Unavailable && !is_network_share(r.kind, &p.kind))
        .filter_map(|p| {
            let label = if p.name.starts_with('/') { &p.kind } else { &p.name };
            Some((p.used_fraction()?, label))
        })
        .max_by(|a, b| a.0.total_cmp(&b.0));
    let guests = (r.kind == HostKind::Proxmox).then(|| {
        let live = r.guests.iter().filter(|g| !g.template);
        let running = live.clone().filter(|g| g.status == GuestStatus::Running).count();
        (running as u32, live.count() as u32)
    });
    let mem = r.memory.as_ref();
    Sample {
        t: at / 60 * 60,
        cpu_busy_pct: r.cpu.as_ref().map(|c| c.busy_pct),
        mem_used_frac: mem.filter(|m| m.total_bytes > 0).map(|m| m.used_bytes as f64 / m.total_bytes as f64),
        storage_used_frac: storage.as_ref().map(|s| s.0),
        storage_pool: storage.map(|s| s.1.clone()),
        iowait_pct: r.cpu.as_ref().and_then(|c| c.iowait_pct),
        guests_running: guests.map(|g| g.0),
        guests_total: guests.map(|g| g.1),
    }
}

/// Samples for hosts that answered in the latest round. Stale and failed hosts are skipped.
pub fn samples(cache: &Cache) -> Vec<(String, Sample)> {
    let Some(round) = cache.last_round else { return Vec::new() };
    let fresh = |e: &&Entry<HostReport>| e.error.is_none() && e.ok_at == Some(round.started_at);
    let hosts = cache.hosts.iter().filter(|(_, e)| fresh(e));
    hosts.filter_map(|(id, e)| Some((id.clone(), sample(e.data.as_ref()?, round.started_at)))).collect()
}

/// Writes the samples and drops rows older than the retention window.
pub fn record(conn: &mut Connection, samples: &[(String, Sample)], now: u64) -> Result<()> {
    let tx = conn.transaction()?;
    {
        let mut ins =
            tx.prepare_cached("INSERT OR REPLACE INTO host_history VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)")?;
        for (host, s) in samples {
            ins.execute(params![
                host,
                s.t as i64,
                s.cpu_busy_pct,
                s.mem_used_frac,
                s.storage_used_frac,
                s.storage_pool,
                s.iowait_pct,
                s.guests_running,
                s.guests_total
            ])?;
        }
        let cutoff = now.saturating_sub(RETENTION_SECS) as i64;
        tx.execute("DELETE FROM host_history WHERE minute < ?1", [cutoff])?;
    }
    tx.commit()?;
    Ok(())
}

/// The last `minutes` (clamped to 1..=1440) for the given hosts, in their order.
pub fn read(
    conn: &Connection,
    hosts: &[(String, HostKind)],
    minutes: u32,
    interval_secs: u64,
    now: u64,
) -> Result<History> {
    let from = now.saturating_sub(u64::from(minutes.clamp(1, MAX_MINUTES)) * 60) / 60 * 60;
    let mut stmt = conn.prepare_cached(
        "SELECT host, minute, cpu_busy_pct, mem_used_frac, storage_used_frac, storage_pool,
                iowait_pct, guests_running, guests_total
         FROM host_history WHERE minute >= ?1 ORDER BY minute",
    )?;
    let mut by_host: BTreeMap<_, _> = hosts.iter().map(|(id, kind)| (id.as_str(), (*kind, Vec::new()))).collect();
    let mut rows = stmt.query([from as i64])?;
    while let Some(r) = rows.next()? {
        let Some((kind, series)) = by_host.get_mut(r.get::<_, String>(0)?.as_str()) else { continue };
        let mut sample = Sample {
            t: r.get::<_, i64>(1)? as u64,
            cpu_busy_pct: r.get(2)?,
            mem_used_frac: r.get(3)?,
            storage_used_frac: r.get(4)?,
            storage_pool: r.get(5)?,
            iowait_pct: r.get(6)?,
            guests_running: r.get(7)?,
            guests_total: r.get(8)?,
        };
        // Old Linux rows only stored the winning filesystem type. Leave a gap
        // for a known share or full AppImage, preserving the other metrics.
        if *kind == HostKind::Linux
            && sample.storage_pool.as_deref().is_some_and(|fs| {
                is_network_share(*kind, fs)
                    || (fs.starts_with("fuse.") && fs.ends_with(".AppImage") && sample.storage_used_frac == Some(1.0))
            })
        {
            sample.storage_pool = None;
            sample.storage_used_frac = None;
        }
        series.push(sample);
    }
    let hosts = hosts.iter().map(|(id, _)| HostSeries {
        host: id.clone(),
        samples: by_host.remove(id.as_str()).map(|(_, samples)| samples).unwrap_or_default(),
    });
    Ok(History { from, to: now, interval_secs: interval_secs.div_ceil(60).max(1) * 60, hosts: hosts.collect() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::Round;

    fn report(kind: &str) -> HostReport {
        serde_json::from_value(serde_json::json!({
            "host": "h", "kind": kind, "collected_at": 0, "duration_ms": 1, "reachable": true, "uptime_secs": 1,
            "cpu": {"cores": 4, "busy_pct": 40.0, "iowait_pct": 3.0, "steal_pct": 0.0},
            "memory": {"total_bytes": 100, "available_bytes": 75, "used_bytes": 25},
            "load": null, "pressure": null, "backups": null, "errors": [],
            "storage": [
                {"name": "/srv/secret", "kind": "ext4", "status": "available", "shared": false,
                 "total_bytes": 10, "used_bytes": 9, "available_bytes": 1},
                {"name": "local-zfs", "kind": "zfspool", "status": "available", "shared": false,
                 "total_bytes": 10, "used_bytes": 5, "available_bytes": 5}
            ],
            "guests": [{"id": "h/1", "vmid": 1, "kind": "vm", "name": null, "node": null, "status": "running",
                "template": false, "cpu_pct": null, "cpus": null, "mem_used_bytes": null, "mem_total_bytes": null,
                "disk_used_bytes": null, "disk_total_bytes": null, "uptime_secs": null}]
        }))
        .unwrap()
    }

    #[test]
    fn records_only_fresh_hosts_and_hides_mount_paths() {
        let mut cache = Cache { last_round: Some(Round { started_at: 6_030, duration_ms: 1 }), ..Default::default() };
        let pve = Entry { data: Some(report("proxmox")), ok_at: Some(6_030), ..Default::default() };
        cache.hosts.insert("pve".into(), pve);
        let mut old = Entry { data: Some(report("linux")), ok_at: Some(5_970), ..Default::default() };
        cache.hosts.insert("old".into(), old.clone());
        old.ok_at = Some(6_030);
        old.error = Some("unreachable".into());
        cache.hosts.insert("down".into(), old);

        let got = samples(&cache);
        assert_eq!(got.len(), 1);
        let (host, s) = &got[0];
        assert_eq!((host.as_str(), s.t, s.storage_pool.as_deref()), ("pve", 6_000, Some("ext4")));
        assert_eq!((s.storage_used_frac, s.mem_used_frac, s.iowait_pct), (Some(0.9), Some(0.25), Some(3.0)));
        assert_eq!((s.guests_running, s.guests_total), (Some(1), Some(1)));
        assert_eq!(sample(&report("linux"), 0).guests_total, None);
    }

    #[test]
    fn linux_history_uses_only_host_disks() {
        let mut r = report("linux");
        r.storage[0].used_bytes = Some(84);
        r.storage[0].available_bytes = Some(16);
        r.storage[1].name = "/mnt/share".into();
        r.storage[1].used_bytes = Some(88);
        r.storage[1].available_bytes = Some(12);
        for fs in ["cifs", "NFS4", "fuse.sshfs", "smb3", "fuse.rclone"] {
            r.storage[1].kind = fs.into();
            let s = sample(&r, 0);
            assert_eq!((s.storage_used_frac, s.storage_pool.as_deref()), (Some(0.84), Some("ext4")));
        }
        r.storage.remove(0);
        let s = sample(&r, 0);
        assert_eq!((s.storage_used_frac, s.storage_pool), (None, None));
        r.storage[0].kind = "fuse.local".into();
        assert_eq!(sample(&r, 0).storage_used_frac, Some(0.88));
        r.kind = HostKind::Proxmox;
        r.storage[0].kind = "nfs".into();
        r.storage[0].name = "nas".into();
        r.storage[0].shared = true;
        assert_eq!(sample(&r, 0).storage_pool.as_deref(), Some("nas"));
    }

    #[test]
    fn old_linux_share_and_appimage_samples_have_disk_gaps_only_on_read() {
        let mut conn = Connection::open_in_memory().unwrap();
        init_schema(&conn).unwrap();
        let row = |host: &str, t, fs: &str| {
            let mut s = sample(&report("linux"), t);
            s.storage_pool = Some(fs.into());
            s.storage_used_frac = Some(1.0);
            (host.to_owned(), s)
        };
        let rows = [
            row("box", 60, "cifs"),
            row("box", 120, "fuse.Example.AppImage"),
            row("box", 180, "fuse.local"),
            row("box", 240, "ext4"),
            row("pve", 240, "cifs"),
        ];
        record(&mut conn, &rows, 240).unwrap();
        let hosts = [("box".into(), HostKind::Linux), ("pve".into(), HostKind::Proxmox)];
        let h = read(&conn, &hosts, 10, 60, 240).unwrap();
        let samples = &h.hosts[0].samples;
        for s in &samples[..2] {
            assert_eq!((s.storage_used_frac, s.storage_pool.as_deref(), s.cpu_busy_pct), (None, None, Some(40.0)));
        }
        assert_eq!(samples[2], rows[2].1);
        assert_eq!(samples[3], rows[3].1);
        assert_eq!(h.hosts[1].samples[0], rows[4].1);
        let full: i64 =
            conn.query_row("SELECT count(*) FROM host_history WHERE storage_used_frac = 1", [], |r| r.get(0)).unwrap();
        assert_eq!(full, 5);
    }

    #[test]
    fn prunes_after_a_day_and_groups_by_configured_host() {
        let mut conn = Connection::open_in_memory().unwrap();
        init_schema(&conn).unwrap();
        let day = RETENTION_SECS;
        let at = |t| sample(&report("linux"), t);
        let rows: Vec<(String, Sample)> =
            [("a", 60), ("a", day + 120), ("b", day + 180), ("gone", day + 180)].map(|(h, t)| (h.into(), at(t))).into();
        record(&mut conn, &rows, day + 120).unwrap();
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM host_history", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 3);

        let hosts = ["b", "a", "c"].map(|id| (id.to_owned(), HostKind::Linux));
        let h = read(&conn, &hosts, 0, 30, day + 200).unwrap();
        assert_eq!((h.from, h.interval_secs), (day + 120, 60));
        let got: Vec<_> = h.hosts.iter().map(|s| (s.host.as_str(), s.samples.len())).collect();
        assert_eq!(got, [("b", 1), ("a", 1), ("c", 0)]);
        assert_eq!(read(&conn, &hosts, 5000, 90, day + 200).unwrap().interval_secs, 120);
    }
}
