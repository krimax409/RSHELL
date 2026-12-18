//! Power state for deciding whether window previews may run live.
//!
//! The sysfs state is enough to tell "on battery" from "on AC" without UPower or TLP.
use std::path::Path;

const SYSFS: &str = "/sys/class/power_supply";

/// True when the machine has a battery and currently runs from it.
pub fn on_battery() -> bool {
    power_state_from(Path::new(SYSFS))
}

/// Pure backend with an injectable sysfs root.
///
/// Entries are aggregated independently of read_dir order. A single external source
/// with online=1 means AC. A laptop is on battery only when its external sources are
/// known and all offline, or when a discharging battery has no external source at all.
/// Unknown or unreadable entries are treated conservatively as AC/desktop.
pub(crate) fn power_state_from(root: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    let mut has_battery = false;
    let mut battery_discharging = false;
    let mut external_present = false;
    let mut external_offline = false;
    let mut external_online = false;
    let mut uncertain = false;

    for entry in entries.flatten() {
        let path = entry.path();
        // Device-scoped supplies (e.g. Bluetooth peripherals) do not power the PC.
        if read_trim(&path.join("scope")).as_deref() == Some("Device") {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        let kind = read_trim(&path.join("type")).map(|t| t.to_ascii_lowercase());
        let is_battery = match kind.as_deref() {
            Some("battery") => true,
            Some(_) => false,
            None => name.starts_with("bat"),
        };
        if is_battery {
            // A system battery bay can exist without a battery installed.
            if read_trim(&path.join("present")).as_deref() == Some("0") {
                continue;
            }
            has_battery = true;
            if read_trim(&path.join("status")).as_deref() == Some("Discharging") {
                battery_discharging = true;
            }
            continue;
        }
        let known_external = match kind.as_deref() {
            Some(t) => matches!(
                t,
                "ac" | "adp" | "mains" | "usb" | "usb_c" | "usb_pd"
                    | "ucsi_source" | "ucsi-source" | "cros"
            ),
            None => is_external_name(&name),
        };
        if !known_external {
            uncertain = true;
            continue;
        }
        external_present = true;
        match read_trim(&path.join("online")).as_deref() {
            Some("1") => external_online = true,
            Some("0") => external_offline = true,
            _ => uncertain = true,
        }
    }

    if external_online {
        return false;
    }
    if !has_battery || uncertain {
        return false;
    }
    if external_present {
        return external_offline;
    }
    battery_discharging
}

fn is_external_name(name: &str) -> bool {
    name.starts_with("ac")
        || name.starts_with("adp")
        || name.starts_with("usb")
        || name.starts_with("ucsi")
        || name.starts_with("cros")
}

fn read_trim(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok().map(|text| text.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    fn fixture(files: &[(&str, &str)]) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "rshell-power-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create fixture");
        for (rel, body) in files {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).expect("parent");
            std::fs::write(&path, body).expect("write fixture");
        }
        root
    }

    fn cleanup(root: &Path) {
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn peripheral_and_absent_batteries_do_not_count_as_system_batteries() {
        let root = fixture(&[
            ("BAT0/type", "Battery\n"),
            ("BAT0/present", "0\n"),
            ("gamepad/type", "Battery\n"),
            ("gamepad/scope", "Device\n"),
            ("gamepad/status", "Discharging\n"),
            ("AC/type", "Mains\n"),
            ("AC/online", "0\n"),
        ]);
        assert!(!power_state_from(&root));
        cleanup(&root);
    }

    #[test]
    fn desktop_without_battery_is_not_on_battery() {
        let root = fixture(&[("AC/type", "Mains\n"), ("AC/online", "1\n")]);
        assert!(!power_state_from(&root));
        cleanup(&root);
    }

    #[test]
    fn discharging_battery_without_ac_is_on_battery() {
        let root = fixture(&[("BAT0/type", "Battery\n"), ("BAT0/status", "Discharging\n")]);
        assert!(power_state_from(&root));
        cleanup(&root);
    }

    #[test]
    fn charging_on_ac_is_not_on_battery() {
        let root = fixture(&[
            ("BAT0/type", "Battery\n"),
            ("BAT0/status", "Charging\n"),
            ("ADP1/type", "Mains\n"),
            ("ADP1/online", "1\n"),
        ]);
        assert!(!power_state_from(&root));
        cleanup(&root);
    }

    #[test]
    fn unplugged_external_source_wins_over_battery_status() {
        let root = fixture(&[
            ("BAT0/type", "Battery\n"),
            ("BAT0/status", "Charging\n"),
            ("ADP1/type", "Mains\n"),
            ("ADP1/online", "0\n"),
        ]);
        assert!(power_state_from(&root));
        cleanup(&root);
    }

    #[test]
    fn any_online_source_aggregates_independently_of_order() {
        for pair in [("AC/online", "1\n"), ("ADP/online", "1\n")] {
            let mut files = vec![
                ("BAT0/type", "Battery\n"),
                ("BAT0/status", "Discharging\n"),
                ("USB_C/type", "USB_C\n"),
                ("USB_C/online", "1\n"),
                ("AC/type", "Mains\n"),
                ("ADP/type", "Mains\n"),
            ];
            files.push((pair.0, pair.1));
            let root = fixture(&files);
            assert!(!power_state_from(&root));
            cleanup(&root);
        }
    }

    #[test]
    fn usb_and_cros_sources_are_recognized() {
        for kind in ["USB", "USB_C", "USB_PD", "ucsi_source", "CROS"] {
            let type_file = "EXT/type";
            let root = fixture(&[
                ("BAT0/type", "Battery\n"),
                ("BAT0/status", "Discharging\n"),
                (type_file, &format!("{kind}\n")),
                ("EXT/online", "1\n"),
            ]);
            assert!(!power_state_from(&root));
            cleanup(&root);
        }
    }

    #[test]
    fn uncertain_entries_do_not_claim_battery() {
        let root = fixture(&[
            ("BAT0/type", "Battery\n"),
            ("BAT0/status", "Discharging\n"),
            ("AC/type", "Mains\n"),
        ]);
        assert!(!power_state_from(&root));
        cleanup(&root);

        let root = fixture(&[
            ("BAT0/type", "Battery\n"),
            ("BAT0/status", "Discharging\n"),
            ("AC/type", "Mains\n"),
            ("AC/online", "1\n"),
            ("MYSTERY/type", "Other\n"),
        ]);
        assert!(!power_state_from(&root));
        cleanup(&root);
    }

    #[test]
    fn battery_without_external_confirmation_is_not_on_battery() {
        let root = fixture(&[("BAT0/type", "Battery\n"), ("BAT0/status", "Charging\n")]);
        assert!(!power_state_from(&root));
        cleanup(&root);
    }

    #[test]
    fn empty_and_missing_root_are_not_on_battery() {
        let root = fixture(&[]);
        assert!(!power_state_from(&root));
        cleanup(&root);
        assert!(!power_state_from(Path::new("/nonexistent-rshell-power-sysfs")));
    }
}
