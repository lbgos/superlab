// Hyprland applies the window radius to *each* subsurface, including
// Chromium's inner edges. Only the host window has a public toplevel.
use std::{env, process::Command};

pub fn available() -> bool {
    env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some_and(|s| !s.is_empty()) && env::var_os("LAB_RUN").is_none()
}

#[derive(Default)]
pub struct Corners {
    presented: bool,
}

impl Corners {
    fn should_apply(&mut self, enabled: bool, hyprland: bool) -> bool {
        !std::mem::replace(&mut self.presented, true) && enabled && hyprland
    }

    pub fn presented(&mut self, enabled: bool) {
        if self.presented || !self.should_apply(enabled, available()) {
            return;
        }
        let failed = || crate::code_timing::log("Hyprland could not set square corners on the Superlab window");
        if std::thread::Builder::new()
            .spawn(move || {
                if !set_square(std::process::id()) {
                    failed();
                }
            })
            .is_err()
        {
            failed();
        }
    }
}

fn setprop(pid: u32) -> Command {
    let mut command = Command::new("hyprctl");
    command.args(["setprop", &format!("pid:{pid}"), "rounding", "0"]);
    command
}

fn set_square(pid: u32) -> bool {
    let Ok(output) = setprop(pid).output() else { return false };
    let reply = String::from_utf8_lossy(&output.stdout);
    if reply.trim() != "unknown request" {
        return output.status.success() && reply.trim() == "ok";
    }
    // The Lua compositor moved setprop to the window dispatcher.
    let request = format!(r#"hl.dsp.window.set_prop({{window="pid:{pid}",prop="rounding",value="0"}})"#);
    Command::new("hyprctl")
        .args(["dispatch", &request])
        .output()
        .is_ok_and(|reply| reply.status.success() && String::from_utf8_lossy(&reply.stdout).trim() == "ok")
}

#[test]
fn only_the_first_direct_presentation_on_hyprland_can_set_window_rounding() {
    assert!(!Corners::default().should_apply(true, false));
    assert!(!Corners::default().should_apply(false, true));
    let mut window = Corners::default();
    assert!(window.should_apply(true, true));
    assert!(!window.should_apply(true, true));
    let cmd = setprop(42);
    assert_eq!(cmd.get_program(), "hyprctl");
    assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["setprop", "pid:42", "rounding", "0"]);
}
