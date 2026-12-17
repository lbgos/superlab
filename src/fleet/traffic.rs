use super::{Guest, GuestStatus};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Bytes per second, as seen by the guest. Missing rates and measured zero
/// have different meanings. Raw counters live only until the next round.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Traffic {
    pub rx_bytes_s: Option<f64>,
    pub tx_bytes_s: Option<f64>,
    #[serde(skip)]
    received: Option<u64>,
    #[serde(skip)]
    sent: Option<u64>,
}

impl Traffic {
    pub(super) fn read(row: &Value) -> Self {
        let counter = |key: &str| {
            let n = row.get(key)?;
            n.as_u64().or_else(|| n.as_str()?.parse().ok())
        };
        Self { received: counter("netin"), sent: counter("netout"), ..Self::default() }
    }
}

// Both lists are sorted by VMID in parse_pve_resources. Walk them together
// so a migration or a removed guest cannot shift another guest's baseline.
pub(crate) fn sample(current: &mut [Guest], previous: &[Guest], elapsed: u64, interval: u64) {
    if elapsed == 0 || elapsed > interval + interval / 2 {
        return;
    }
    let mut prior = previous.iter().peekable();
    for guest in current {
        while prior.next_if(|old| old.vmid < guest.vmid).is_some() {}
        let Some(old) = prior.next_if(|old| old.vmid == guest.vmid) else { continue };
        if guest.status != GuestStatus::Running
            || old.status != GuestStatus::Running
            || guest.template
            || old.template
            || guest.kind != old.kind
            || guest.node != old.node
        {
            continue;
        }
        let Some((up, last)) = guest.uptime_secs.zip(old.uptime_secs) else { continue };
        if up <= last || up <= elapsed {
            continue;
        }
        let rate = |now: Option<u64>, before: Option<u64>| Some(now?.checked_sub(before?)? as f64 / elapsed as f64);
        let next = &mut guest.traffic;
        next.rx_bytes_s = rate(next.received, old.traffic.received);
        next.tx_bytes_s = rate(next.sent, old.traffic.sent);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn guest(id: u32, up: u64, rx: Value, tx: Value) -> Guest {
        let mut guest: Guest = serde_json::from_value(json!({
            "id":format!("lab/{id}"),"vmid":id,"node":"lab","status":"running",
            "template":false,"kind":"container","uptime_secs":up
        }))
        .unwrap();
        guest.traffic = Traffic::read(&json!({"netin":rx,"netout":tx}));
        guest
    }

    #[test]
    fn first_steady_burst_reset_restart_and_missing_round() {
        let mut old = vec![];
        for (up, rx, tx, dt, expected) in [
            (600, 1000, 1000, 60, (None, None)),
            (660, 1600, 1000, 60, (Some(10.), Some(0.))),
            (715, 551600, 1110, 55, (Some(10000.), Some(2.))),
            (775, 50, 1170, 60, (None, Some(1.))),
            (835, 110, 1230, 60, (Some(1.), Some(1.))),
            (20, 4000, 5000, 60, (None, None)),
            (140, 5000, 6000, 120, (None, None)),
            (200, 5000, 6000, 60, (Some(0.), Some(0.))),
            (200, 5000, 6000, 60, (None, None)),
        ] {
            let mut next = vec![guest(101, up, json!(rx), json!(tx.to_string()))];
            sample(&mut next, &old, dt, 60);
            let t = &next[0].traffic;
            assert_eq!((t.rx_bytes_s, t.tx_bytes_s), expected, "{up}");
            assert_eq!(serde_json::to_value(t).unwrap(), json!({"rx_bytes_s":expected.0,"tx_bytes_s":expected.1}));
            old = next;
        }
    }

    #[test]
    fn only_consecutive_samples_of_the_same_guest_contribute() {
        let old = [guest(1, 100, json!(15), json!(40)), guest(3, 150, json!(100), json!(50))];
        let mut new = [guest(2, 160, json!(135), json!(280)), guest(3, 210, json!(160), json!(-1))];
        sample(&mut new, &old, 60, 60);
        assert_eq!(new[0].traffic.rx_bytes_s, None);
        assert_eq!(new[1].traffic.rx_bytes_s, Some(1.));
        assert_eq!(new[1].traffic.tx_bytes_s, None);
        let mut moved = guest(3, 210, json!(170), json!(130));
        moved.node = Some("other".into());
        sample(std::slice::from_mut(&mut moved), &old, 60, 60);
        assert_eq!(moved.traffic.rx_bytes_s, None);
    }
}
