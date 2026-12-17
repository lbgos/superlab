use super::*;
use crate::paint::*;
use serde::Serialize;

/// Pins are ordered. Directional roles state the positive sign convention
/// explicitly, since HA's power device class doesn't distinguish the two ends.
#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Highlight {
    pub(crate) entity_id: String,
    role: Role,
}

#[derive(Deserialize, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Role {
    Battery,
    Grid,
    Load,
    Solar,
    GridImport,
    GridExport,
    BatteryDischarge,
    BatteryCharge,
    #[serde(other)]
    Reading,
}

impl Highlight {
    pub(crate) fn reading(entity_id: String) -> Self {
        Self { entity_id, role: Role::Reading }
    }

    pub(crate) fn label(&self) -> &'static str {
        match self.role {
            Role::Reading => "Reading",
            Role::Grid => "Grid",
            Role::Battery => "Battery",
            Role::Solar => "Solar",
            Role::Load => "Load",
            Role::GridImport => "Import",
            Role::GridExport => "Export",
            Role::BatteryCharge => "Charge",
            Role::BatteryDischarge => "Discharge",
        }
    }

    pub(crate) fn next_role(&mut self) {
        use Role::*;
        self.role = match self.role {
            Reading => Battery,
            Battery => Grid,
            Grid => Load,
            Load => Solar,
            Solar => GridImport,
            GridImport => GridExport,
            GridExport => BatteryDischarge,
            BatteryDischarge => BatteryCharge,
            BatteryCharge => Reading,
        };
    }
}

fn power(e: &Entity) -> bool {
    e.domain() == "sensor" && matches!(e.unit(), "W" | "kW" | "MW" | "mW")
}

fn priority(e: &Entity) -> Option<u8> {
    match (e.domain(), e.class(), e.unit()) {
        ("sensor", "battery", "%") => Some(0),
        ("binary_sensor", "power" | "connectivity", _) => Some(1),
        ("sensor", "power", _) if power(e) => Some(2),
        ("sensor", _, _) if power(e) => Some(3),
        ("sensor", "voltage" | "temperature" | "humidity" | "energy", _) => Some(4),
        ("sensor", _, u) if !u.is_empty() => Some(5),
        _ => None,
    }
}

pub(super) struct Figure<'a> {
    pub entity: &'a Entity,
    pub label: String,
    role: Role,
}

impl Figure<'_> {
    pub fn icon(&self) -> (Icon, u32) {
        match self.role {
            Role::Battery | Role::BatteryCharge | Role::BatteryDischarge => (Icon::Battery, MINT),
            Role::Grid | Role::GridImport | Role::GridExport => (Icon::Plug, SERIES[4]),
            Role::Solar => (Icon::Sun, SERIES[2]),
            Role::Load => (Icon::Home, SERIES[1]),
            Role::Reading => draw::symbol(self.entity),
        }
    }

    pub fn short_label(&self) -> &str {
        match self.role {
            Role::Battery => "Battery",
            Role::Solar => "Solar",
            Role::Grid => "Grid",
            Role::Load => "Load",
            _ => &self.label,
        }
    }

    pub fn caption(&self, samples: &[Sample]) -> (String, Option<String>) {
        let e = self.entity;
        if !e.available() || e.state == "unknown" {
            return (display(&e.state), None);
        }
        let caption = match self.role {
            Role::Solar if power(e) && e.state.parse::<f64>().is_ok_and(|v| v > 0.) => "Generating".into(),
            Role::Battery if e.unit() == "%" && samples.len() > 1 => {
                let change = samples[samples.len() - 1].value - samples[samples.len() - 2].value;
                if change > 0. {
                    "Charge rising"
                } else if change < 0. {
                    "Charge falling"
                } else {
                    "Charge steady"
                }
                .into()
            }
            _ if power(e) && samples.len() > 1 => {
                let peak = samples.iter().map(|s| s.value).fold(f64::NEG_INFINITY, f64::max);
                return (format!("Peak {peak:.2} {}", e.unit()), Some(format!("Peak {peak} {}", e.unit())));
            }
            _ => e.area().to_owned(),
        };
        (caption, None)
    }
}

// HA calls production, demand and grid meters "power". Use whole words only
// to rank candidates. Direction and sign still require an explicit pin.
fn automatic_role(e: &Entity) -> Option<Role> {
    if e.domain() != "sensor" || !(power(e) || e.unit() == "%") {
        return Some(Role::Reading);
    }
    let name = format!("{} {}", e.name(), e.entity_id).to_lowercase();
    let has = |words: &[&str]| name.split(|c: char| !c.is_alphanumeric()).any(|w| words.contains(&w));
    if e.unit() == "%" {
        if e.class() == "battery" || has(&["soc", "battery"]) {
            // Peripheral batteries belong in their rooms until pinned. Don't select
            // them again as generic readings when there are spare headline slots.
            return has(&["inverter", "storage", "stationary", "pack", "soc"]).then_some(Role::Battery);
        }
        return Some(Role::Reading);
    }
    if has(&["grid", "mains"]) {
        Some(Role::Grid)
    } else if has(&["solar", "pv", "production", "generation"]) {
        Some(Role::Solar)
    } else if has(&["load", "demand", "consumption", "house", "home"]) {
        Some(Role::Load)
    } else {
        Some(Role::Reading)
    }
}

pub(super) fn figures<'a>(s: &'a Snapshot, pins: &[Highlight]) -> Vec<Figure<'a>> {
    let mut out = Vec::new();
    if !pins.is_empty() {
        for pin in pins.iter().take(12) {
            let Some(e) = s.entities.iter().find(|e| e.entity_id == pin.entity_id) else { continue };
            if !e.is_reading() {
                continue;
            }
            let label = match pin.role {
                Role::Grid => "Grid",
                Role::Battery => "Battery",
                Role::Solar => "Solar",
                Role::Load => "Load",
                _ => "",
            };
            out.push(Figure {
                entity: e,
                role: pin.role,
                label: if label.is_empty() { e.name() } else { label.into() },
            });
        }
    } else {
        let mut choices: Vec<_> = s
            .entities
            .iter()
            .filter(|e| {
                e.available()
                    && (matches!(e.state.as_str(), "on" | "off") || e.state.parse::<f64>().is_ok_and(f64::is_finite))
            })
            .filter_map(|e| Some((priority(e)?, e, automatic_role(e)?)))
            .collect();
        for role in [Role::Battery, Role::Solar, Role::Load, Role::Grid] {
            if let Some(&(_, e, _)) = choices.iter().filter(|c| c.2 == role).max_by_key(|(_, e, _)| {
                let label = e.name().to_lowercase();
                let storage = ["inverter", "storage", "stationary", "soc"].iter().any(|word| label.contains(word));
                (role == Role::Battery && storage, e.class() == "power", std::cmp::Reverse(label.len()))
            }) {
                out.push(Figure { entity: e, label: e.name(), role });
            }
        }
        if out.len() == 4 {
            return out;
        }
        choices.sort_by_key(|p| p.0);
        // Among equally ranked sensors, spread the few headline slots
        // across different label prefixes before repeating one.
        for group in choices.chunk_by(|a, b| a.0 == b.0) {
            for repeat in [false, true] {
                for &(_, e, _) in group {
                    let label = e.name();
                    let prefix = label.split_whitespace().next();
                    if out.iter().any(|f| f.label == label || !repeat && f.label.split_whitespace().next() == prefix) {
                        continue;
                    }
                    out.push(Figure { entity: e, label, role: Role::Reading });
                    if out.len() == 4 {
                        return out;
                    }
                }
            }
        }
    }
    out
}

pub(super) fn flow(figures: &[Figure]) -> Option<(Vec<String>, Vec<String>)> {
    let (mut sources, mut sinks) = (vec![], vec![]);
    let mut seen = HashSet::new();
    let mut meters = HashSet::new();
    for f in figures {
        let (name, source) = match f.role {
            Role::Solar => ("Solar", true),
            Role::Load => ("Load", false),
            Role::GridImport => ("Grid", true),
            Role::GridExport => ("Grid", false),
            Role::BatteryDischarge => ("Battery", true),
            Role::BatteryCharge => ("Battery", false),
            _ => continue,
        };
        let e = f.entity;
        if !power(e) || !seen.insert(name) || !meters.insert(&e.entity_id) {
            return None;
        }
        let n = e.state.parse::<f64>().ok()?;
        if !n.is_finite() || n < 0. && matches!(f.role, Role::Load | Role::Solar) {
            return None;
        }
        if n != 0. {
            let side = if source == (n > 0.) { &mut sources } else { &mut sinks };
            side.push(format!("{name}  {} {}", n.abs(), e.unit()));
        }
    }
    (seen.len() == 4 && !sources.is_empty() && !sinks.is_empty()).then_some((sources, sinks))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn reading(id: &str, label: &str, class: &str, value: &str, unit: &str) -> Entity {
        Entity {
            entity_id: id.into(),
            area: None,
            state: value.into(),
            disabled: false,
            limited: false,
            attributes: json!({"friendly_name":label,"device_class":class,"unit_of_measurement":unit}),
        }
    }

    #[test]
    fn metadata_prioritizes_charge_and_connectivity_and_keeps_distinct_power_meters() {
        let s = Snapshot {
            revision: 1,
            stale: false,
            outage: None,
            entities: vec![
                reading("sensor.a", "Pack watts", "power", "120", "W"),
                reading("sensor.b", "Feed watts", "power", "140", "W"),
                reading("sensor.c", "Consumer", "power", "260", "W"),
                reading("sensor.d", "Panel", "power", "0", "W"),
                reading("binary_sensor.e", "Feed connected", "connectivity", "on", ""),
                reading("sensor.f", "Pack level", "battery", "80", "%"),
            ],
        };
        let selected = figures(&s, &[]);
        assert_eq!(
            selected.iter().map(|f| f.label.as_str()).collect::<Vec<_>>(),
            ["Pack level", "Feed connected", "Consumer", "Panel"]
        );
        assert_eq!(flow(&selected), None);
    }

    #[test]
    fn distinct_energy_roles_beat_peripheral_batteries_and_pins_override_them() {
        let s = Snapshot {
            revision: 1,
            stale: false,
            outage: None,
            entities: vec![
                reading("sensor.cell", "Phone", "battery", "72", "%"),
                reading("sensor.pv_power", "Roof", "power", "2.4", "kW"),
                reading("sensor.grid", "Mains", "power", "0", "W"),
                reading("sensor.load", "House", "power", "1.8", "kW"),
                reading("sensor.soc", "Inverter battery", "battery", "81", "%"),
                reading("sensor.solar", "Solar", "power", "unavailable", "W"),
            ],
        };
        let auto = figures(&s, &[]);
        assert_eq!(
            auto.iter().map(|f| f.label.as_str()).collect::<Vec<_>>(),
            ["Inverter battery", "Roof", "House", "Mains"]
        );
        assert!(flow(&auto).is_none());
        let pinned = figures(&s, &[Highlight::reading("sensor.cell".into())]);
        assert_eq!(pinned.len(), 1);
        assert_eq!(pinned[0].label, "Phone");
    }

    #[test]
    fn flow_requires_distinct_directional_readings_and_reverses_negative_values() {
        let mut s = Snapshot {
            revision: 1,
            stale: false,
            outage: None,
            entities: vec![
                reading("sensor.a", "Roof", "power", "500", "W"),
                reading("sensor.b", "Mains", "power", "-120", "W"),
                reading("sensor.c", "Storage", "power", "-80", "W"),
                reading("sensor.d", "Home", "power", "300", "W"),
            ],
        };
        let pins: Vec<_> = s
            .entities
            .iter()
            .zip([Role::Solar, Role::GridImport, Role::BatteryDischarge, Role::Load])
            .map(|(e, role)| Highlight { entity_id: e.entity_id.clone(), role })
            .collect();
        let (sources, sinks) = flow(&figures(&s, &pins)).unwrap();
        assert_eq!(sources, ["Solar  500 W"]);
        assert_eq!(sinks, ["Grid  120 W", "Battery  80 W", "Load  300 W"]);
        s.entities[0].state = "unavailable".into();
        assert!(flow(&figures(&s, &pins)).is_none());
    }
}
