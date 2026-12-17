//! One face per machine: the same art and hue on every page and in every drawer.
use crate::paint::*;
use crate::settings::machines::{ICONS, Override};
use std::cell::RefCell;
use tiny_skia::{FilterQuality, Pixmap, PixmapPaint, Transform};

struct Custom {
    key: String,
    name: String,
    icon: Option<Icon>,
    image: Option<Pixmap>,
}

thread_local! {
    static CUSTOM:RefCell<Vec<Custom>>=const{RefCell::new(vec![])};
    static TENANTS:RefCell<Vec<(String,String)>>=const{RefCell::new(vec![])};
}

pub fn install(hub: &str, overrides: &[Override]) {
    CUSTOM.set(
        overrides
            .iter()
            .filter(|item| item.hub == hub)
            .map(|item| Custom {
                key: item.key.clone(),
                name: item.name.clone(),
                icon: item.icon.and_then(|i| ICONS.get(i).copied()),
                image: item.image(),
            })
            .collect(),
    );
}

pub fn guest_key(host: &str, vmid: Option<u32>, name: &str) -> String {
    format!("guest/{host}/{}", vmid.map_or_else(|| format!("name/{name}"), |n| n.to_string()))
}

pub fn route(key: &str) -> String {
    url::form_urlencoded::Serializer::new(String::new()).append_pair("machine", key).finish()
}

/// Resolve only at display time. Never use an override to route a command.
pub fn lookup(key: &str, default: &str) -> (String, Face) {
    let mut face = if key.starts_with("guest/") { Face { art: Art::Guest, hue: hue(default) } } else { original(key) };
    let name = CUSTOM.with_borrow(|list| {
        let (i, item) = list.iter().enumerate().find(|(_, item)| item.key == key)?;
        if let Some(icon) = item.icon {
            face.art = Art::Icon(icon);
        } else if item.image.is_some() {
            face.art = Art::Image(i);
        }
        (!item.name.is_empty()).then(|| item.name.clone())
    });
    (name.unwrap_or_else(|| default.into()), face)
}

pub fn face(id: &str) -> Face {
    lookup(id, "").1
}

pub fn display(id: &str) -> String {
    lookup(id, &crate::storage::shared::title_case(id)).0
}

// Workload hover labels contain only a guest name. Never alias ambiguous names.
pub fn guest_label(name: &str) -> String {
    TENANTS.with_borrow(|list| {
        let mut entries = list.iter().filter(|(label, _)| label == name);
        if let Some((_, key)) = entries.next()
            && entries.next().is_none()
        {
            lookup(key, name).0
        } else {
            name.into()
        }
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Art {
    /// Tower, rack or server illustration.
    Hardware(usize),
    Icon(Icon),
    Image(usize),
    Laptop,
    /// A VM or container monitored as a host is not hardware.
    Guest,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Face {
    art: Art,
    pub hue: u32,
}

/// A guest as the status report lists it under its hypervisor. Templates are left out by the caller.
#[derive(Clone, Copy)]
pub struct Tenant<'a> {
    pub host: &'a str,
    pub vmid: Option<u32>,
    pub name: Option<&'a str>,
    pub kind: &'a str,
}

/// Hues machines take in fleet order. Yellow stays out: beside an amber reading it is a warning.
const HUES: [u32; 6] = [SERIES[0], SERIES[1], SERIES[2], SERIES[3], SERIES[4], 0x9bd798];

thread_local! {
    static ROSTER: RefCell<Vec<(String, Face)>> = const { RefCell::new(Vec::new()) };
}

fn portable(id: &str, kind: &str) -> bool {
    let id = id.to_ascii_lowercase();
    kind == "macos" || ["laptop", "notebook", "macbook", "thinkpad"].iter().any(|s| id.contains(s))
}

/// `ct726`, `vm-230`, `lxc101`: whether a VM, and the VMID.
fn guest_id(id: &str) -> Option<(bool, u32)> {
    let id = id.to_ascii_lowercase();
    ["vm", "ct", "lxc"].into_iter().find_map(|prefix| {
        let tail = id.strip_prefix(prefix)?;
        Some((prefix == "vm", tail.strip_prefix('-').unwrap_or(tail).parse().ok()?))
    })
}

/// The hypervisor a separately monitored VM or container runs on.
/// Ambiguous names and VMIDs must not hide a physical host.
pub fn parent<'a>(id: &str, kind: &str, hosts: &[(&str, &str)], guests: &[Tenant<'a>]) -> Option<&'a str> {
    if kind == "proxmox" {
        return None;
    }
    let live = guests.iter().filter(|g| hosts.iter().any(|(id, kind)| *id == g.host && *kind == "proxmox"));
    if let Some((vm, n)) = guest_id(id) {
        let container = |g: &&Tenant| matches!(g.kind, "container" | "ct");
        let mut matches = live.clone().filter(|g| g.vmid == Some(n) && if vm { g.kind == "vm" } else { container(g) });
        if let Some(first) = matches.next() {
            return matches.next().is_none().then_some(first.host);
        }
    }
    let mut named = live.filter(|g| g.name.is_some_and(|name| name.eq_ignore_ascii_case(id)));
    let first = named.next()?;
    named.next().is_none().then_some(first.host)
}

/// Records the fleet from a status report. Faces follow a fixed order of the whole fleet, never a
/// page's own sorting or filtering, and a host keeps its hue while it is offline.
pub fn learn(hosts: &[(&str, &str)], guests: &[Tenant]) {
    let mut order: Vec<_> =
        hosts.iter().map(|&(id, kind)| (parent(id, kind, hosts, guests).is_some(), kind, id)).collect();
    order.sort_by_cached_key(|&(guest, kind, id)| (guest, kind != "proxmox", id.to_lowercase()));
    let mut hardware = 0;
    let roster = order
        .into_iter()
        .enumerate()
        .map(|(i, (guest, kind, id))| {
            let art = if guest {
                Art::Guest
            } else if portable(id, kind) {
                Art::Laptop
            } else {
                hardware += 1;
                Art::Hardware((hardware - 1) % 3)
            };
            (id.to_owned(), Face { art, hue: HUES[i % HUES.len()] })
        })
        .collect();
    ROSTER.set(roster);
    TENANTS.set(
        guests
            .iter()
            .filter_map(|g| {
                let name = g.name?;
                Some((name.to_owned(), guest_key(g.host, g.vmid, name)))
            })
            .collect(),
    );
}

/// The face of a machine by its host id. A name the fleet does not list gets a face from the name alone.
fn original(id: &str) -> Face {
    if let Some(face) = ROSTER.with_borrow(|r| r.iter().find(|(known, _)| known.eq_ignore_ascii_case(id)).map(|r| r.1))
    {
        return face;
    }
    let digits = id.len() - id.bytes().rev().take_while(u8::is_ascii_digit).count();
    let seed = id[digits..].parse::<usize>().map_or_else(|_| identity_seed(&id.to_lowercase()), |n| n.max(1) - 1);
    let art = if portable(id, "") {
        Art::Laptop
    } else if guest_id(id).is_some() {
        Art::Guest
    } else {
        Art::Hardware(seed % 3)
    };
    Face { art, hue: HUES[seed % HUES.len()] }
}

/// A hue for anything that is not a machine.
pub fn hue(key: &str) -> u32 {
    [SERIES[0], SERIES[1], SERIES[3], SERIES[4]][identity_seed(key) % 4]
}

pub fn draw_image(c: &mut Canvas, image: &Pixmap, x: i32, mid: i32, size: i32) {
    let scale = size as f32 * c.scale / 128.;
    let transform =
        Transform::from_scale(scale, scale).post_translate(x as f32 * c.scale, (mid - size / 2) as f32 * c.scale);
    c.frame.draw_pixmap(
        0,
        0,
        image.as_ref(),
        &PixmapPaint { quality: FilterQuality::Bilinear, ..Default::default() },
        transform,
        None,
    );
}

impl Face {
    #[cfg(test)]
    fn guest(self) -> bool {
        self.art == Art::Guest
    }

    pub fn custom(self) -> bool {
        matches!(self.art, Art::Icon(_) | Art::Image(_))
    }

    /// Draws the art `size` wide, centred on `mid`.
    pub fn draw(self, c: &mut Canvas, x: i32, mid: i32, size: i32) {
        let (icon, width) = match self.art {
            Art::Icon(icon) => (icon, size),
            Art::Image(i) => {
                CUSTOM.with_borrow(|list| {
                    if let Some(image) = list.get(i).and_then(|item| item.image.as_ref()) {
                        draw_image(c, image, x, mid, size);
                    }
                });
                return;
            }
            Art::Guest => (Icon::Cube, size * 4 / 5),
            Art::Hardware(art) => ([Icon::Tower, Icon::Rack, Icon::Server][art], size),
            Art::Laptop => (Icon::Laptop, size),
        };
        c.icon(icon, x + size / 2, mid, width, self.hue);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_machine_keeps_its_face_whatever_order_a_page_lists_it_in() {
        let guests = [
            Tenant { host: "hvx2", vmid: Some(726), name: Some("mirror"), kind: "container" },
            Tenant { host: "hvx1", vmid: Some(101), name: Some("media"), kind: "container" },
        ];
        let hosts = [("hvx1", "proxmox"), ("hvx2", "proxmox"), ("hvx3", "proxmox"), ("laptop", "linux")];
        let mut all = hosts.to_vec();
        all.extend([("ct726", "linux"), ("macbook", "macos")]);
        learn(&all, &guests);
        let first: Vec<_> = all.iter().map(|(id, _)| face(id)).collect();
        all.reverse();
        learn(&all, &guests);
        let second: Vec<_> = all.iter().rev().map(|(id, _)| face(id)).collect();
        assert_eq!(first, second);
        // The approved hues: mint, periwinkle and orange for the three hypervisors.
        assert_eq!(first[..3].iter().map(|f| f.hue).collect::<Vec<_>>(), SERIES[..3]);
        assert_eq!(first[..3].iter().map(|f| f.art).collect::<Vec<_>>(), [0, 1, 2].map(Art::Hardware));
        assert_eq!((first[3].art, first[5].art), (Art::Laptop, Art::Laptop));
        // A container is an emblem, not a rack, and is the only one.
        assert!(first[4].guest() && first.iter().filter(|f| f.guest()).count() == 1);
        let hues: std::collections::HashSet<_> = first.iter().map(|f| f.hue).collect();
        assert!(hues.len() == 6 && !hues.contains(&SERIES[5]));
        // Before any report, the name alone gives the hypervisors the same faces.
        ROSTER.set(vec![]);
        assert_eq!(["hvx1", "hvx2", "hvx3"].map(face).to_vec(), first[..3]);
        assert!(face("CT726").guest() && !face("hvx1").guest());
        assert_eq!(parent("media", "linux", &hosts, &guests), Some("hvx1"));
        assert_eq!(parent("hvx1", "proxmox", &hosts, &guests), None);
    }

    #[test]
    fn hues_for_other_things_never_read_as_a_warning() {
        for key in ["offhost", "vm-ssd", "validate", "a", "b", "c", "d", "e", "f"] {
            assert!(![SERIES[2], SERIES[5], WARN].contains(&hue(key)));
        }
    }
}
