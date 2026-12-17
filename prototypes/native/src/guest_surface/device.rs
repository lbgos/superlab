//! The compositor may name a primary node or a render node. Compare the
//! physical devices behind those nodes, never the order of /dev/dri entries.
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

#[derive(Debug)]
pub struct Node {
    pub path: PathBuf,
    device: PathBuf,
    ids: Option<(u32, u32)>,
    ambiguous: bool,
}

fn number(path: &Path) -> Option<u32> {
    u32::from_str_radix(fs::read_to_string(path).ok()?.trim().trim_start_matches("0x"), 16).ok()
}

pub(super) fn main_node(main: Option<libc::dev_t>) -> Option<Node> {
    let mut nodes = Vec::new();
    for entry in fs::read_dir("/dev/dri").ok()?.flatten() {
        let path = entry.path();
        if !entry.file_name().as_encoded_bytes().starts_with(b"renderD") {
            continue;
        }
        let dev = entry.metadata().ok()?.rdev();
        let device = sysfs(dev)?;
        let ids = number(&device.join("vendor")).zip(number(&device.join("device")));
        nodes.push(Node { path, device, ids, ambiguous: false });
    }
    let node = select(
        nodes,
        match main {
            Some(id) => Some(sysfs(id)?),
            None => None,
        },
    )?;
    fs::OpenOptions::new().read(true).write(true).open(&node.path).ok()?;
    Some(node)
}

fn sysfs(dev: libc::dev_t) -> Option<PathBuf> {
    fs::canonicalize(format!("/sys/dev/char/{}:{}/device", libc::major(dev), libc::minor(dev))).ok()
}

fn select(mut nodes: Vec<Node>, main: Option<PathBuf>) -> Option<Node> {
    let index = match main {
        Some(path) => nodes.iter().position(|n| n.device == path)?,
        None if nodes.len() == 1 => 0,
        None => return None,
    };
    let mut node = nodes.swap_remove(index);
    node.ambiguous = nodes.iter().any(|other| other.ids == node.ids || node.ids.is_none());
    Some(node)
}

impl Node {
    pub fn configure(&self, process: &mut std::process::Command) {
        // Chromium probes VA-API on this node too. A separate decoder GPU can
        // produce NV12 frames that the renderer cannot import into GBM.
        process.arg(format!("--render-node-override={}", self.path.display()));
    }

    pub fn nvidia(&self) -> bool {
        !self.ambiguous && matches!(self.ids, Some((0x10de, _)))
    }

    pub fn matches(&self, gpu: &serde_json::Value, renderer: &str) -> bool {
        if self.ambiguous {
            return false;
        }
        let Some((vendor, device)) = self.ids else {
            return true;
        };
        let primary = &gpu["devices"][0];
        let renderer = renderer.to_ascii_lowercase();
        let vendor_matches = match vendor {
            0x10de => renderer.contains("nvidia"),
            0x1002 => renderer.contains("amd") || renderer.contains("radeon"),
            0x8086 => renderer.contains("intel"),
            _ => true,
        };
        vendor_matches
            && primary["vendorId"].as_f64() == Some(f64::from(vendor))
            && primary["deviceId"].as_f64() == Some(f64::from(device))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nodes() -> Vec<Node> {
        vec![
            Node {
                path: "/dev/dri/renderD128".into(),
                device: "65:00.0".into(),
                ids: Some((0x1002, 0x15bf)),
                ambiguous: false,
            },
            Node {
                path: "/dev/dri/renderD129".into(),
                device: "01:00.0".into(),
                ids: Some((0x10de, 0x28a0)),
                ambiguous: false,
            },
        ]
    }

    #[test]
    fn main_device_wins_on_hybrid() {
        let n = select(nodes(), Some("01:00.0".into())).unwrap();
        assert_eq!(n.path, Path::new("/dev/dri/renderD129"));
        let gpu = serde_json::json!({"devices":[{"vendorId":0x10de,"deviceId":0x28a0}]});
        assert!(n.nvidia());
        assert!(!select(nodes(), Some("65:00.0".into())).unwrap().nvidia());
        assert!(n.matches(&gpu, "ANGLE (NVIDIA)"));
        assert!(!n.matches(&gpu, "ANGLE (AMD Radeon 780M)"));
        assert!(select(nodes(), None).is_none());
        assert!(select(nodes(), Some("81:00.0".into())).is_none());
    }

    #[test]
    fn hybrid_video_uses_the_compositors_render_node() {
        let nvidia = select(nodes(), Some("01:00.0".into())).unwrap();
        let mut process = std::process::Command::new("chromium");
        nvidia.configure(&mut process);
        assert_eq!(process.get_args().collect::<Vec<_>>(), ["--render-node-override=/dev/dri/renderD129"]);
    }
}
