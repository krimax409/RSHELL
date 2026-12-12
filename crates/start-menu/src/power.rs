//! Power state for deciding whether window previews may run live.
//!
//! TLP is not queried directly: on this machine it runs only on the laptop, and the
//! sysfs state is enough to tell "on battery" from "on AC". No UPower/TLP command, no
//! extra process, and previews can react to a charger being unplugged.
use std::path::Path;

const SYSFS: &str = "/sys/class/power_supply";

/// True when the machine has a battery and currently runs from it (or has no AC data).
pub fn on_battery() -> bool {
    on_battery_in(Path::new(SYSFS))
}

/// Pure backend, with the sysfs root injectable for tests.
fn on_battery_in(root: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else {
        // A desktop has no power_supply directory at all.
        return false;
    };
    let mut battery = false;
    let mut ac: Option<bool> = None;
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        if name.starts_with("BAT") {
            battery = true;
            if let Some("Discharging") = read_trim(&entry.path().join("status")).as_deref() {
                return true;
            }
        } else if (name.starts_with("AC") || name.starts_with("ADP"))
            && let Some(online) = read_trim(&entry.path().join("online"))
        {
            ac = Some(online == "1");
        }
    }
    if !battery {
        return false;
    }
    // A battery with no AC reading is ambiguous; choose the conservative static mode.
    ac != Some(true)
}

fn read_trim(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok().map(|text| text.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("rshell-power-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        for (relative, content) in files {
            let path = root.join(relative);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(path, content).unwrap();
        }
        root
    }

    #[test]
    fn desktop_without_battery_is_not_on_battery() {
        let root = fixture("desktop", &[]);
        assert!(!on_battery_in(&root));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn discharging_battery_is_on_battery() {
        let root = fixture("discharging", &[("BAT0/status", "Discharging\n")]);
        assert!(on_battery_in(&root));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn charging_battery_on_ac_is_live_capable() {
        let root = fixture("charging", &[("BAT0/status", "Charging\n"), ("AC/online", "1\n")]);
        assert!(!on_battery_in(&root));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unplugged_charger_wins_over_charging_status() {
        let root = fixture("unplugged", &[("BAT0/status", "Full\n"), ("AC/online", "0\n")]);
        assert!(on_battery_in(&root));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn battery_without_ac_is_conservatively_static() {
        let root = fixture("no-ac", &[("BAT0/status", "Unknown\n")]);
        assert!(on_battery_in(&root));
        std::fs::remove_dir_all(root).unwrap();
    }
}
