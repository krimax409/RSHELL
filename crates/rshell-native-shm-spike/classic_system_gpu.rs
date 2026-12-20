//! Read only DRM device attributes documented by the kernel. No subprocesses,
//! DRM ioctl, debugfs, device serials, or proxy metrics from the CPU.
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, OpenOptions},
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

const MAX_DRM_ENTRIES: usize = 256;
const MAX_GPUS: usize = 8;
const MAX_HWMON: usize = 8;
const MAX_TEMP_ENTRIES: usize = 48;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Gpu {
    pub card: u32,
    pub vendor: Option<u16>,
    pub device: Option<u16>,
    pub product: Option<String>,
    pub load_percent: Option<u8>,
    pub vram_used_bytes: Option<u64>,
    pub vram_total_bytes: Option<u64>,
    /// Hottest valid temperature entry on this device, not a CPU temperature.
    pub temp_milli_c: Option<i32>,
}

impl Gpu {
    pub fn label(&self) -> String {
        let vendor = match self.vendor {
            Some(0x1002) => Some("AMD"),
            Some(0x10de) => Some("NVIDIA"),
            Some(0x8086) => Some("Intel"),
            _ => None,
        };
        match (&self.product, vendor, self.vendor.zip(self.device)) {
            (Some(p), Some(v), _) if !p.to_ascii_lowercase().contains(&v.to_ascii_lowercase()) => {
                format!("{v} · {p}")
            }
            (Some(p), _, _) => p.clone(),
            (None, Some(v), Some((_, id))) => format!("{v} · PCI {id:04X}"),
            (None, Some(v), None) => v.into(),
            (None, None, Some((v, id))) => format!("PCI {v:04X}:{id:04X}"),
            _ => format!("DRM card{}", self.card),
        }
    }
}

fn indexed(name: &str, prefix: &str) -> Option<u32> {
    let n = name.strip_prefix(prefix)?;
    (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        .then(|| n.parse().ok())
        .flatten()
}

fn attr(device: &Path, path: &Path, max: usize) -> Option<String> {
    let path = path.canonicalize().ok()?;
    if !path.starts_with(device) {
        return None;
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(&path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(max as u64 + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= max)
        .then(|| String::from_utf8(bytes).ok())
        .flatten()
}

fn pci_id(device: &Path, field: &str) -> Option<u16> {
    let value = attr(device, &device.join(field), 32)?;
    let hex = value.trim().strip_prefix("0x")?;
    (hex.len() == 4)
        .then(|| u16::from_str_radix(hex, 16).ok())
        .flatten()
}

fn temp(device: &Path, stop: &impl Fn() -> bool) -> Option<i32> {
    let hwmon = device.join("hwmon").canonicalize().ok()?;
    if !hwmon.starts_with(device) {
        return None;
    }
    let mut hottest = None;
    for chip in fs::read_dir(hwmon).ok()?.take(MAX_HWMON).flatten() {
        if stop() {
            return None;
        }
        let name = chip.file_name();
        if name.to_str().and_then(|s| indexed(s, "hwmon")).is_none() {
            continue;
        }
        let path = chip.path().canonicalize().ok();
        let Some(path) = path.filter(|p| p.starts_with(device)) else {
            continue;
        };
        let Ok(entries) = fs::read_dir(path) else {
            continue;
        };
        for entry in entries.take(MAX_TEMP_ENTRIES).flatten() {
            if stop() {
                return None;
            }
            let name = entry.file_name();
            if name
                .to_str()
                .and_then(|s| s.strip_suffix("_input"))
                .and_then(|s| indexed(s, "temp"))
                .is_none_or(|n| n == 0)
            {
                continue;
            }
            if let Some(value) = attr(device, &entry.path(), 64)
                .and_then(|s| s.trim().parse::<i32>().ok())
                .filter(|t| (-273_150..=300_000).contains(t))
            {
                hottest = hottest.map(|old: i32| old.max(value)).or(Some(value));
            }
        }
    }
    hottest
}

fn read_card(card: u32, device: &Path, stop: &impl Fn() -> bool) -> Gpu {
    let get = |field, limit| attr(device, &device.join(field), limit);
    let product = get("product_name", 256)
        .map(|s| {
            s.trim()
                .chars()
                .filter(|c| !c.is_control())
                .take(72)
                .collect::<String>()
        })
        .filter(|s| !s.is_empty() && !matches!(s.as_str(), "N/A" | "Unknown" | "unknown"));
    let mut gpu = Gpu {
        card,
        vendor: pci_id(device, "vendor"),
        device: pci_id(device, "device"),
        product,
        load_percent: None,
        vram_used_bytes: None,
        vram_total_bytes: None,
        temp_milli_c: None,
    };
    // Do not request telemetry from a GPU already known to be runtime suspended.
    if stop() || get("power/runtime_status", 32).is_some_and(|s| s.trim() == "suspended") {
        return gpu;
    }
    // AMDGPU documents busy in percent and VRAM totals/usage in bytes. Other
    // drivers can expose the same files; do not infer missing telemetry.
    gpu.load_percent = get("gpu_busy_percent", 32)
        .and_then(|s| s.trim().parse::<u8>().ok())
        .filter(|&p| p <= 100);
    gpu.vram_total_bytes = get("mem_info_vram_total", 32).and_then(|s| s.trim().parse().ok());
    gpu.vram_used_bytes = get("mem_info_vram_used", 32)
        .and_then(|s| s.trim().parse().ok())
        .filter(|&used| gpu.vram_total_bytes.is_none_or(|total| used <= total));
    gpu.temp_milli_c = temp(device, stop);
    gpu
}

pub(super) fn sample(drm: &Path, stopped: &impl Fn() -> bool) -> Vec<Gpu> {
    let Ok(drm_path) = drm.canonicalize() else {
        return Vec::new();
    };
    // Real class entries link into /sys/devices; fixture links must stay under
    // the supplied fixture tree and cannot fall back to the real machine.
    let scope = if drm == Path::new("/sys/class/drm") {
        Path::new("/sys/devices")
    } else {
        drm_path.as_path()
    };
    let Ok(entries) = fs::read_dir(&drm_path) else {
        return Vec::new();
    };
    let mut cards = BTreeMap::new();
    for entry in entries.take(MAX_DRM_ENTRIES).flatten() {
        if stopped() {
            return Vec::new();
        }
        // Reject connector nodes, render nodes, and duplicate aliases.
        if let Some(id) = entry.file_name().to_str().and_then(|s| indexed(s, "card")) {
            cards.insert(id, entry.path());
        }
    }
    let mut seen = HashSet::new();
    let mut gpus = Vec::new();
    for (id, path) in cards {
        if stopped() || gpus.len() == MAX_GPUS {
            break;
        }
        let Ok(device) = path.join("device").canonicalize() else {
            continue;
        };
        if !device.starts_with(scope) || !device.is_dir() {
            continue;
        }
        // Firmware framebuffers expose DRM, but are not independent GPUs.
        if fs::read_link(device.join("driver"))
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_owned()))
            .is_some_and(|n| n == "simple-framebuffer" || n == "simpledrm")
        {
            continue;
        }
        if seen.insert(device.clone()) {
            gpus.push(read_card(id, &device, stopped));
        }
    }
    gpus
}
