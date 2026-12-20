//! Data for the optional native control center. No threads, timers, or I/O on
//! construction. The UI schedules only a visible tab and may run each ticket
//! on a worker; only a still-current reply can mutate the model.
use std::{
    cell::OnceCell,
    collections::{BTreeMap, VecDeque},
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

#[path = "classic_system_gpu.rs"]
mod gpu;
pub(crate) use gpu::Gpu;

const PERIOD: Duration = Duration::from_secs(1);
const MAX_CORES: usize = 1024;
const MAX_PROC_ENTRIES: usize = 8192;
const MAX_TASK_ROWS: usize = 64;
const MAX_SENSORS: usize = 32;
const GRAPH_SAMPLES: usize = 60;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Tab {
    System,
    Tasks,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Ticket {
    tab: Tab,
    sequence: u64,
}

pub(crate) struct Sampler {
    proc: PathBuf,
    hwmon: PathBuf,
    drm: PathBuf,
    page_bytes: u64,
    cpu_model: OnceCell<Option<Arc<str>>>,
}

impl Sampler {
    pub fn linux() -> Self {
        // SAFETY: sysconf takes a constant and does not dereference a pointer.
        let page_bytes = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap_or(0);
        Self::new(
            "/proc".into(),
            "/sys/class/hwmon".into(),
            "/sys/class/drm".into(),
            page_bytes,
        )
    }

    pub fn new(proc: PathBuf, hwmon: PathBuf, drm: PathBuf, page_bytes: u64) -> Self {
        Self {
            proc,
            hwmon,
            drm,
            page_bytes,
            cpu_model: OnceCell::new(),
        }
    }

    pub fn sample(&self, ticket: Ticket) -> Sample {
        self.sample_until(ticket, || false)
            .expect("ordinary sample is not cancelled")
    }

    pub fn sample_until(&self, ticket: Ticket, cancelled: impl Fn() -> bool) -> Option<Sample> {
        if cancelled() {
            return None;
        }
        let cpus = text(&self.proc.join("stat"), 512 * 1024)
            .ok()
            .map_or_else(Cpus::default, |s| parse_cpus(&s, ticket.tab));
        let (memory, temperatures, gpus, tasks) = match ticket.tab {
            Tab::System => (
                text(&self.proc.join("meminfo"), 64 * 1024)
                    .ok()
                    .and_then(|s| parse_memory(&s)),
                self.temperatures(&cancelled),
                gpu::sample(&self.drm, &cancelled),
                None,
            ),
            Tab::Tasks => (None, Vec::new(), Vec::new(), self.tasks(&cancelled).ok()),
        };
        let cpu_model = if !cancelled() && ticket.tab == Tab::System {
            self.cpu_model
                .get_or_init(|| {
                    text(&self.proc.join("cpuinfo"), 512 * 1024)
                        .ok()
                        .as_deref()
                        .and_then(parse_cpu_model)
                        .map(Arc::from)
                })
                .clone()
        } else {
            None
        };
        (!cancelled()).then_some(Sample {
            ticket,
            cpus,
            cpu_model,
            memory,
            temperatures,
            gpus,
            tasks,
        })
    }

    fn tasks(&self, cancelled: &impl Fn() -> bool) -> io::Result<Tasks> {
        let mut rows = Vec::new();
        let mut entries = fs::read_dir(&self.proc)?;
        for entry in entries.by_ref().take(MAX_PROC_ENTRIES).flatten() {
            if cancelled() {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            let name = entry.file_name();
            let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            // /proc/<pid>/cmdline, environ, and other private process files
            // are deliberately never opened.
            if let Ok(stat) = text(&entry.path().join("stat"), 4096)
                && let Some(row) = parse_task(pid, &stat, self.page_bytes)
            {
                rows.push(row);
            }
        }
        Ok(Tasks {
            rows,
            truncated: entries.next().is_some(),
        })
    }

    fn temperatures(&self, cancelled: &impl Fn() -> bool) -> Vec<Temperature> {
        let mut temperatures = Vec::new();
        let Ok(chips) = fs::read_dir(&self.hwmon) else {
            return temperatures;
        };
        for chip in chips.take(64).flatten() {
            if cancelled() {
                break;
            }
            let path = chip.path();
            let name = text(&path.join("name"), 256)
                .unwrap_or_else(|_| chip.file_name().to_string_lossy().into_owned());
            let Ok(entries) = fs::read_dir(&path) else {
                continue;
            };
            for entry in entries.take(256).flatten() {
                if cancelled() {
                    break;
                }
                let name_os = entry.file_name();
                let Some(stem) = name_os
                    .to_str()
                    .and_then(|s| s.strip_prefix("temp"))
                    .and_then(|s| s.strip_suffix("_input"))
                    .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                else {
                    continue;
                };
                let Some(milli_c) = text(&entry.path(), 64)
                    .ok()
                    .and_then(|s| s.trim().parse::<i32>().ok())
                    .filter(|v| (-273_150..=300_000).contains(v))
                else {
                    continue;
                };
                let label = text(&path.join(format!("temp{stem}_label")), 256)
                    .map(|s| clean_label(s.trim(), 48))
                    .ok()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("Temp {stem}"));
                temperatures.push(Temperature {
                    chip: clean_label(name.trim(), 48),
                    label,
                    milli_c,
                });
                if temperatures.len() == MAX_SENSORS {
                    break;
                }
            }
            if temperatures.len() == MAX_SENSORS {
                break;
            }
        }
        temperatures.sort_by(|a, b| (&a.chip, &a.label).cmp(&(&b.chip, &b.label)));
        temperatures
    }
}

fn text(path: &Path, max: usize) -> io::Result<String> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(max as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "system sample too large",
        ));
    }
    Ok(String::from_utf8(bytes)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
}

// Only retain the model field, not machine IDs, serials or other proc details.
fn parse_cpu_model(cpuinfo: &str) -> Option<String> {
    for key in ["model name", "Hardware", "Processor"] {
        if let Some(value) = cpuinfo
            .lines()
            .filter_map(|line| line.split_once(':'))
            .filter(|(label, _)| label.trim() == key)
            .map(|(_, value)| clean_label(value.trim(), 96))
            .find(|value| !value.is_empty() && !value.bytes().all(|b| b.is_ascii_digit()))
        {
            return Some(value);
        }
    }
    None
}

fn clean_label(text: &str, max_chars: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Counters {
    busy: u64,
    idle: u64,
}

impl Counters {
    fn delta(self, previous: Self) -> Option<(u64, u64)> {
        let busy = self.busy.checked_sub(previous.busy)?;
        let idle = self.idle.checked_sub(previous.idle)?;
        let total = busy.checked_add(idle)?;
        (total != 0).then_some((busy, total))
    }

    fn percent(self, previous: Self) -> Option<f32> {
        let (busy, total) = self.delta(previous)?;
        Some((100. * busy as f64 / total as f64) as f32)
    }
}

#[derive(Default)]
struct Cpus {
    aggregate: Option<Counters>,
    cores: BTreeMap<u32, Counters>,
    core_count: usize,
}

fn parse_cpus(s: &str, tab: Tab) -> Cpus {
    let mut result = Cpus::default();
    for line in s.lines() {
        let mut values = line.split_ascii_whitespace();
        let Some(label) = values.next().and_then(|label| label.strip_prefix("cpu")) else {
            // Linux groups CPU lines first. Don't parse interrupts or task counters.
            break;
        };
        let mut fields = [0u64; 8];
        let mut valid = 0;
        for (i, field) in values.take(fields.len()).enumerate() {
            let Ok(value) = field.parse() else { break };
            fields[i] = value;
            valid += 1;
        }
        if valid < 4 {
            continue;
        }
        let [user, nice, system, idle, iowait, irq, softirq, steal] = fields;
        // guest and guest_nice are already included in user/nice.
        let Some(busy) = [user, nice, system, irq, softirq, steal]
            .into_iter()
            .try_fold(0u64, u64::checked_add)
        else {
            continue;
        };
        let Some(idle) = idle.checked_add(iowait) else {
            continue;
        };
        let counters = Counters { busy, idle };
        if label.is_empty() {
            result.aggregate = Some(counters);
        } else if let Ok(id) = label.parse::<u32>() {
            result.core_count += 1;
            if tab == Tab::System && result.cores.len() < MAX_CORES {
                result.cores.insert(id, counters);
            }
        }
    }
    result
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Memory {
    pub used_bytes: u64,
    pub total_bytes: u64,
}

impl Memory {
    pub fn percent(self) -> f32 {
        (100. * self.used_bytes as f64 / self.total_bytes as f64) as f32
    }
}

fn parse_memory(s: &str) -> Option<Memory> {
    let value = |key| {
        let mut fields = s
            .lines()
            .find_map(|line| line.strip_prefix(key))?
            .split_ascii_whitespace();
        let kib = fields.next()?.parse::<u64>().ok()?;
        (fields.next()? == "kB").then_some(())?;
        kib.checked_mul(1024)
    };
    let total_bytes = value("MemTotal:").filter(|&n| n != 0)?;
    let available = value("MemAvailable:")?.min(total_bytes);
    Some(Memory {
        used_bytes: total_bytes - available,
        total_bytes,
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Temperature {
    pub chip: String,
    pub label: String,
    pub milli_c: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct TaskId {
    pub pid: u32,
    pub start_time: u64,
}

struct TaskCounters {
    id: TaskId,
    name: String,
    ticks: u64,
    rss_bytes: Option<u64>,
}

fn parse_task(pid: u32, text: &str, page_bytes: u64) -> Option<TaskCounters> {
    // comm can contain spaces, parenthesis, and newlines; the numeric suffix
    // can't contain ')', so start scanning fields after the final ')'.
    let (begin, text) = text.split_once(" (")?;
    if begin.parse::<u32>().ok()? != pid {
        return None;
    }
    let (name, suffix) = text.rsplit_once(')')?;
    let mut fields = suffix.split_ascii_whitespace();
    // Starts at stat field 3 (state), not field 1 (pid).
    let utime: u64 = fields.nth(11)?.parse().ok()?;
    let stime: u64 = fields.next()?.parse().ok()?;
    let start_time = fields.nth(6)?.parse().ok()?;
    let rss_pages: i64 = fields.nth(1)?.parse().ok()?;
    let rss_bytes = (page_bytes > 0 && rss_pages >= 0)
        .then(|| (rss_pages as u64).checked_mul(page_bytes))
        .flatten();
    Some(TaskCounters {
        id: TaskId { pid, start_time },
        name: clean_label(name, 64),
        ticks: utime.checked_add(stime)?,
        rss_bytes,
    })
}

struct Tasks {
    rows: Vec<TaskCounters>,
    truncated: bool,
}

#[derive(Debug)]
pub(crate) struct TaskRow {
    pub id: TaskId,
    pub name: String,
    /// Percent of one logical CPU; multi-threaded tasks can exceed 100%.
    pub cpu_percent: Option<f32>,
    pub rss_bytes: Option<u64>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct GraphPoint {
    pub cpu_percent: Option<f32>,
    pub memory_percent: Option<f32>,
}

pub(crate) struct Sample {
    ticket: Ticket,
    cpus: Cpus,
    cpu_model: Option<Arc<str>>,
    memory: Option<Memory>,
    temperatures: Vec<Temperature>,
    gpus: Vec<Gpu>,
    tasks: Option<Tasks>,
}

#[derive(Default)]
pub(crate) struct Model {
    tab: Option<Tab>,
    sequence: u64,
    due: Option<Instant>,
    pending: Option<Ticket>,
    previous_cpus: Cpus,
    previous_tasks: BTreeMap<TaskId, u64>,
    pub cpu_percent: Option<f32>,
    pub cpu_model: Option<Arc<str>>,
    pub per_core: Vec<(u32, Option<f32>)>,
    pub memory: Option<Memory>,
    pub temperatures: Vec<Temperature>,
    pub gpus: Vec<Gpu>,
    pub tasks: Vec<TaskRow>,
    pub tasks_available: bool,
    pub tasks_truncated: bool,
    pub graph: VecDeque<GraphPoint>,
}

impl Model {
    pub fn set_visible_tab(&mut self, tab: Option<Tab>, now: Instant) {
        if self.tab != tab {
            *self = Self {
                sequence: self.sequence,
                tab,
                due: tab.map(|_| now),
                ..Self::default()
            };
        }
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        self.due
    }

    pub fn take_due(&mut self, now: Instant) -> Option<Ticket> {
        let tab = self.tab?;
        if self.due? > now {
            return None;
        }
        self.due = None;
        self.sequence = self.sequence.wrapping_add(1);
        let ticket = Ticket {
            tab,
            sequence: self.sequence,
        };
        self.pending = Some(ticket);
        Some(ticket)
    }

    pub fn accept(&mut self, sample: Sample, now: Instant) -> bool {
        if self.pending != Some(sample.ticket) {
            return false;
        }
        self.pending = None;
        self.due = Some(now + PERIOD);
        let current = sample.cpus.aggregate;
        let previous = self.previous_cpus.aggregate;
        let delta = current.zip(previous).and_then(|(c, p)| c.delta(p));
        self.cpu_percent = current.zip(previous).and_then(|(c, p)| c.percent(p));
        self.per_core = sample
            .cpus
            .cores
            .iter()
            .map(|(&id, &c)| {
                (
                    id,
                    self.previous_cpus
                        .cores
                        .get(&id)
                        .and_then(|&p| c.percent(p)),
                )
            })
            .collect();

        match sample.ticket.tab {
            Tab::System => {
                self.cpu_model = sample.cpu_model;
                self.memory = sample.memory;
                self.temperatures = sample.temperatures;
                self.gpus = sample.gpus;
                if self.graph.len() == GRAPH_SAMPLES {
                    self.graph.pop_front();
                }
                self.graph.push_back(GraphPoint {
                    cpu_percent: self.cpu_percent,
                    memory_percent: self.memory.map(Memory::percent),
                });
            }
            Tab::Tasks => {
                self.tasks_available = sample.tasks.is_some();
                self.tasks_truncated = false;
                self.tasks.clear();
                let mut next = BTreeMap::new();
                // CPU hotplug between samples invalidates per-task normalization,
                // though aggregate percentage can still be displayed on System.
                let task_capacity = delta.map(|(_, total)| total as f64).filter(|_| {
                    sample.cpus.core_count != 0
                        && sample.cpus.core_count == self.previous_cpus.core_count
                });
                if let Some(tasks) = sample.tasks {
                    self.tasks_truncated = tasks.truncated || tasks.rows.len() > MAX_TASK_ROWS;
                    for row in tasks.rows {
                        let cpu_percent = task_capacity
                            .zip(self.previous_tasks.get(&row.id))
                            .and_then(|(total, &was)| {
                                row.ticks.checked_sub(was).map(|ticks| {
                                    (100. * ticks as f64 * sample.cpus.core_count as f64 / total)
                                        as f32
                                })
                            });
                        next.insert(row.id, row.ticks);
                        self.tasks.push(TaskRow {
                            id: row.id,
                            name: row.name,
                            cpu_percent,
                            rss_bytes: row.rss_bytes,
                        });
                    }
                    self.tasks.sort_unstable_by(|a, b| {
                        b.cpu_percent
                            .unwrap_or(-1.)
                            .total_cmp(&a.cpu_percent.unwrap_or(-1.))
                            .then_with(|| b.rss_bytes.cmp(&a.rss_bytes))
                            .then_with(|| a.id.cmp(&b.id))
                    });
                    // Don't retain the full transient ranking capacity in the UI model.
                    self.tasks.truncate(MAX_TASK_ROWS);
                    self.tasks.shrink_to(MAX_TASK_ROWS);
                }
                self.previous_tasks = if current.is_some() {
                    next
                } else {
                    BTreeMap::new()
                };
            }
        }
        self.previous_cpus = sample.cpus;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardware_model_never_uses_an_identifier_or_core_number() {
        assert_eq!(
            parse_cpu_model("processor : 2\nSerial: private\nmodel name: Demo Processor 2"),
            Some("Demo Processor 2".into())
        );
        assert_eq!(
            parse_cpu_model("Processor: 7\nHardware: Demo board"),
            Some("Demo board".into())
        );
        assert!(parse_cpu_model("Processor: 7\nSerial: private").is_none());
    }
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "rshell-system-fixture-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }

        fn write(&self, path: &str, data: impl AsRef<[u8]>) {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, data).unwrap();
        }

        fn sampler(&self) -> Sampler {
            Sampler::new(
                self.0.join("proc"),
                self.0.join("hwmon"),
                self.0.join("drm"),
                4096,
            )
        }

        fn task(&self, pid: u32, name: &str, start: u64, ticks: u64, rss: i64) {
            let mut field = vec!["0".to_owned(); 22];
            field[0] = "S".into();
            field[11] = ticks.to_string();
            field[19] = start.to_string();
            field[21] = rss.to_string();
            self.write(
                &format!("proc/{pid}/stat"),
                format!("{pid} ({name}) {}\n", field.join(" ")),
            );
        }

        fn cpu(&self, busy: u64, idle: u64) {
            self.write("proc/stat", format!(
                "cpu {busy} 0 0 {idle} 0 0 0 0 999 999\ncpu0 {busy} 0 0 {idle}\n                 cpu1 0 0 0 0\nintr 12\n"
            ));
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn gpu_sysfs_samples_are_bounded_device_local_and_hotplug_safe() {
        use std::os::unix::fs::symlink;
        let f = Fixture::new();
        let card = "drm/card2/device";
        f.write(
            &format!("{card}/vendor"),
            "0x1002\n",
        );
        f.write(
            &format!("{card}/device"),
            "0x164e\n",
        );
        f.write(
            &format!("{card}/product_name"),
            "Radeon Fixture\n",
        );
        f.write(
            &format!("{card}/gpu_busy_percent"),
            "37\n",
        );
        f.write(
            &format!("{card}/mem_info_vram_used"),
            "536870912\n",
        );
        f.write(
            &format!("{card}/mem_info_vram_total"),
            "2147483648\n",
        );
        f.write(
            &format!("{card}/hwmon/hwmon0/temp1_input"),
            "46000\n",
        );
        f.write(
            &format!("{card}/hwmon/hwmon0/temp2_input"),
            "47875\n",
        );
        f.write(
            &format!("{card}/hwmon/hwmon0/temp_bad_input"),
            "90000\n",
        );
        f.write(
            &format!("{card}/hwmon/hwmon0/temp3_input"),
            "400001\n",
        );
        f.write(
            "drm/card5/device/vendor",
            "0x10de\n",
        );
        f.write(
            "drm/card5/device/device",
            "0x2705\n",
        );
        f.write(
            "drm/card5/device/gpu_busy_percent",
            "101\n",
        );
        f.write(
            "drm/card5/device/mem_info_vram_total",
            "1024\n",
        );
        f.write(
            "drm/card5/device/mem_info_vram_used",
            "2048\n",
        );
        f.write("drm/card2-DP-1/device/vendor", "0x8086");
        f.write("drm/renderD128/device/vendor", "0x8086");
        f.write("outside/vendor", "0x8086");
        fs::create_dir(f.0.join("drm/card6")).unwrap();
        symlink(f.0.join(card), f.0.join("drm/card6/device")).unwrap();
        fs::create_dir(f.0.join("drm/card8")).unwrap();
        symlink(f.0.join("outside"), f.0.join("drm/card8/device")).unwrap();

        let sampler = f.sampler();
        let now = Instant::now();
        let mut model = Model::default();
        model.set_visible_tab(Some(Tab::System), now);
        let ticket = model.take_due(now).unwrap();
        assert!(model.accept(sampler.sample(ticket), now));
        assert_eq!(
            model.gpus.iter().map(|g| g.card).collect::<Vec<_>>(),
            [2, 5]
        );
        let amd = &model.gpus[0];
        assert_eq!(amd.label(), "AMD · Radeon Fixture");
        assert_eq!(amd.load_percent, Some(37));
        assert_eq!(amd.vram_used_bytes, Some(512 * 1024 * 1024));
        assert_eq!(amd.vram_total_bytes, Some(2 * 1024 * 1024 * 1024));
        assert_eq!(amd.temp_milli_c, Some(47875));
        let nv = &model.gpus[1];
        assert_eq!(nv.label(), "NVIDIA · PCI 2705");
        assert_eq!(
            (nv.load_percent, nv.vram_used_bytes, nv.temp_milli_c),
            (None, None, None)
        );
        assert_eq!(nv.vram_total_bytes, Some(1024));

        f.write(&format!("{card}/power/runtime_status"), "suspended");
        fs::remove_dir_all(f.0.join("drm/card5")).unwrap();
        f.write(
            "drm/card7/device/vendor",
            "0x8086\n",
        );
        let later = model.next_deadline().unwrap();
        let ticket = model.take_due(later).unwrap();
        assert!(model.accept(sampler.sample(ticket), later));
        assert_eq!(
            model.gpus.iter().map(|g| g.card).collect::<Vec<_>>(),
            [2, 7]
        );
        let suspended = &model.gpus[0];
        assert_eq!(
            (
                suspended.load_percent,
                suspended.vram_total_bytes,
                suspended.temp_milli_c
            ),
            (None, None, None)
        );
        model.set_visible_tab(Some(Tab::Tasks), later);
        let tasks = sampler.sample(model.take_due(later).unwrap());
        assert!(tasks.gpus.is_empty());
        assert!(model.gpus.is_empty());
    }

    #[test]
    fn system_fixtures_measure_deltas_and_bound_history() {
        let f = Fixture::new();
        f.cpu(20, 80);
        f.write("proc/meminfo", "MemTotal: 1000 kB\nMemAvailable: 600 kB\n");
        f.write("hwmon/hwmon0/name", "chip\n");
        f.write("hwmon/hwmon0/temp1_input", "42500\n");
        f.write("hwmon/hwmon0/temp1_label", "CPU package\n");
        f.write("hwmon/hwmon0/temp2_input", "invalid");
        f.write("hwmon/hwmon0/temp3_input", "400001");
        f.write("hwmon/hwmon0/temp_bad_input", "30000");
        let sampler = f.sampler();
        let now = Instant::now();
        let mut model = Model::default();
        model.set_visible_tab(Some(Tab::System), now);
        let ticket = model.take_due(now).unwrap();
        assert!(model.accept(sampler.sample(ticket), now));
        assert_eq!(model.cpu_percent, None);
        assert_eq!(model.memory.unwrap().used_bytes, 400 * 1024);
        assert_eq!(
            model.temperatures,
            vec![Temperature {
                chip: "chip".into(),
                label: "CPU package".into(),
                milli_c: 42_500,
            }]
        );

        f.cpu(35, 115);
        let next = model.next_deadline().unwrap();
        let ticket = model.take_due(next).unwrap();
        assert!(model.accept(sampler.sample(ticket), next));
        assert_eq!(model.cpu_percent, Some(30.));
        assert_eq!(model.per_core, vec![(0, Some(30.)), (1, None)]);
        assert_eq!(model.graph.back().unwrap().memory_percent, Some(40.));

        for i in 0..(GRAPH_SAMPLES as u64 + 2) {
            f.cpu(40 + i, 120 + i);
            let next = model.next_deadline().unwrap();
            let ticket = model.take_due(next).unwrap();
            assert!(model.accept(sampler.sample(ticket), next));
        }
        assert_eq!(model.graph.len(), GRAPH_SAMPLES);
        assert_eq!(model.graph.back().unwrap().cpu_percent, Some(50.));
    }

    #[test]
    fn task_fixtures_validate_pid_reuse_names_and_unreadable_or_bad_rows() {
        let f = Fixture::new();
        f.cpu(20, 80);
        f.task(42, "a ) weird\nprocess", 15, 20, 4);
        f.task(43, "other", 16, 5, 1);
        f.task(44, "unknown RSS", 17, 0, -1);
        f.write("proc/44/cmdline", "never exposed");
        f.write("proc/45/stat", "45 (bad) S 0");
        f.write("proc/46/stat", vec![b'x'; 4097]);
        fs::create_dir_all(f.0.join("proc/47/stat")).unwrap();
        f.write("proc/48/stat", "49 (mismatched) S 0");
        let sampler = f.sampler();
        let now = Instant::now();
        let mut model = Model::default();
        model.set_visible_tab(Some(Tab::Tasks), now);
        let ticket = model.take_due(now).unwrap();
        model.accept(sampler.sample(ticket), now);
        assert!(model.tasks_available);
        assert_eq!(model.tasks.len(), 3);
        assert_eq!(model.tasks[0].name, "a ) weirdprocess");
        assert_eq!(model.tasks[0].rss_bytes, Some(4 * 4096));
        assert_eq!(model.tasks[0].cpu_percent, None);
        assert_eq!(model.tasks[2].rss_bytes, None);
        assert!(model.graph.is_empty());

        f.cpu(40, 160);
        f.task(42, "reused", 150, 500, 4);
        f.task(43, "other", 16, 30, 1);
        let next = model.next_deadline().unwrap();
        let ticket = model.take_due(next).unwrap();
        model.accept(sampler.sample(ticket), next);
        assert_eq!(model.tasks[0].id.pid, 43);
        assert_eq!(model.tasks[0].cpu_percent, Some(50.));
        let reused = model.tasks.iter().find(|row| row.id.pid == 42).unwrap();
        assert_eq!(reused.id.start_time, 150);
        assert_eq!(reused.cpu_percent, None);

        for i in 100..180 {
            f.task(i, "bound", 17, 0, 1);
        }
        let next = model.next_deadline().unwrap();
        let ticket = model.take_due(next).unwrap();
        model.accept(sampler.sample(ticket), next);
        assert_eq!(model.tasks.len(), MAX_TASK_ROWS);
        assert!(model.tasks_truncated);
    }

    #[test]
    fn visible_tab_is_the_only_scheduler_and_stale_or_duplicate_reply_cannot_rearm() {
        let f = Fixture::new();
        let sampler = f.sampler();
        let t = Instant::now();
        let mut model = Model::default();
        assert_eq!(model.next_deadline(), None);
        assert_eq!(model.take_due(t), None);
        model.set_visible_tab(Some(Tab::System), t);
        let old = model.take_due(t).unwrap();
        assert_eq!(model.next_deadline(), None);
        model.set_visible_tab(Some(Tab::Tasks), t);
        let active = model.take_due(t).unwrap();
        assert!(!model.accept(sampler.sample(old), t));
        assert_eq!(model.next_deadline(), None);
        assert!(model.accept(sampler.sample(active), t));
        assert!(!model.tasks_available);
        assert_eq!(model.next_deadline(), Some(t + PERIOD));
        assert!(!model.accept(sampler.sample(active), t));
        assert_eq!(model.take_due(t), None);
        let active = model.take_due(t + PERIOD).unwrap();
        model.set_visible_tab(None, t + PERIOD);
        assert!(!model.accept(sampler.sample(active), t + PERIOD));
        assert_eq!(model.next_deadline(), None);
        assert!(model.tasks.is_empty() && model.previous_tasks.is_empty());
    }

    #[test]
    fn corrupt_or_decreasing_kernel_counters_do_not_wrap() {
        assert_eq!(parse_memory("MemTotal: 5 kB\n"), None);
        assert_eq!(
            parse_memory("MemTotal: 4 kB\nMemAvailable: 5 kB\n")
                .unwrap()
                .used_bytes,
            0
        );
        let prev = Counters { busy: 20, idle: 30 };
        assert_eq!(Counters { busy: 19, idle: 99 }.percent(prev), None);
        assert_eq!(prev.percent(prev), None);
    }
}
