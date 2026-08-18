//! Windows host agent (spec section 22). Runs in-process on the machine the tool
//! is started from, so it reports real numbers only for a local Redis.

use crate::metrics::{now_secs, MetricStore};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use sysinfo::{Disks, Networks, Pid, ProcessesToUpdate, System};

#[derive(Clone, Debug, Default)]
pub struct ProcessSnapshot {
    pub pid: u32,
    pub name: String,
    pub exe: String,
    pub cpu_percent: f32,
    pub memory_bytes: u64,
    pub virtual_bytes: u64,
    pub uptime_secs: u64,
    pub disk_read_bytes: u64,
    pub disk_write_bytes: u64,
    /// Windows-only, filled in by the PowerShell probe.
    pub handles: Option<u32>,
    pub threads: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct DiskSnapshot {
    pub mount: String,
    pub total_bytes: u64,
    pub available_bytes: u64,
}

impl DiskSnapshot {
    pub fn used_ratio(&self) -> f64 {
        if self.total_bytes == 0 {
            return 0.0;
        }
        1.0 - (self.available_bytes as f64 / self.total_bytes as f64)
    }
}

#[derive(Clone, Debug, Default)]
pub struct ServiceSnapshot {
    pub name: String,
    pub state: String,
    pub start_type: String,
    pub found: bool,
}

#[derive(Clone, Debug, Default)]
pub struct EventLogEntry {
    pub time: String,
    pub level: String,
    pub source: String,
    pub message: String,
}

#[derive(Clone, Debug, Default)]
pub struct HostSnapshot {
    pub hostname: String,
    pub os: String,
    pub cpu_percent: f32,
    pub cpu_cores: usize,
    pub memory_total: u64,
    pub memory_used: u64,
    pub swap_total: u64,
    pub swap_used: u64,
    pub uptime_secs: u64,
    pub disks: Vec<DiskSnapshot>,
    /// Bytes per second across all interfaces since the previous sample.
    pub net_in_rate: f64,
    pub net_out_rate: f64,
    pub process: Option<ProcessSnapshot>,
    pub service: Option<ServiceSnapshot>,
    pub events: Vec<EventLogEntry>,
    pub updated_at: Option<chrono::DateTime<chrono::Local>>,
}

pub enum HostCmd {
    /// Track this Redis PID (from `INFO server:process_id`).
    TrackPid(Option<u32>),
    /// Query a Windows service by name.
    TrackService(Option<String>),
    FetchEvents { source: String, max: u32 },
    Quit,
}

pub struct HostAgent {
    pub snapshot: Arc<Mutex<HostSnapshot>>,
    pub metrics: Arc<Mutex<MetricStore>>,
    tx: Sender<HostCmd>,
    running: Arc<AtomicBool>,
}

impl HostAgent {
    pub fn spawn(history_points: usize, interval: Duration) -> Self {
        let snapshot = Arc::new(Mutex::new(HostSnapshot::default()));
        let metrics = Arc::new(Mutex::new(MetricStore::new(history_points)));
        let running = Arc::new(AtomicBool::new(true));
        let (tx, rx) = channel::<HostCmd>();

        {
            let snapshot = Arc::clone(&snapshot);
            let metrics = Arc::clone(&metrics);
            let running = Arc::clone(&running);
            std::thread::Builder::new()
                .name("host-agent".into())
                .spawn(move || {
                    let mut sys = System::new_all();
                    let mut networks = Networks::new_with_refreshed_list();
                    let mut disks = Disks::new_with_refreshed_list();
                    let mut tracked_pid: Option<u32> = None;
                    let mut service_name: Option<String> = None;
                    let mut ticks: u64 = 0;

                    while running.load(Ordering::Relaxed) {
                        while let Ok(cmd) = rx.try_recv() {
                            match cmd {
                                HostCmd::TrackPid(pid) => tracked_pid = pid,
                                HostCmd::TrackService(name) => service_name = name,
                                HostCmd::FetchEvents { source, max } => {
                                    let events = read_event_log(&source, max);
                                    if let Ok(mut snap) = snapshot.lock() {
                                        snap.events = events;
                                    }
                                }
                                HostCmd::Quit => return,
                            }
                        }

                        ticks += 1;
                        sys.refresh_cpu_usage();
                        sys.refresh_memory();
                        networks.refresh(true);
                        disks.refresh(true);

                        let elapsed = interval.as_secs_f64().max(0.001);
                        let net_in: u64 = networks.values().map(|n| n.received()).sum();
                        let net_out: u64 = networks.values().map(|n| n.transmitted()).sum();

                        let mut snap = HostSnapshot {
                            hostname: System::host_name().unwrap_or_default(),
                            os: System::long_os_version().unwrap_or_default(),
                            cpu_percent: sys.global_cpu_usage(),
                            cpu_cores: sys.cpus().len(),
                            memory_total: sys.total_memory(),
                            memory_used: sys.used_memory(),
                            swap_total: sys.total_swap(),
                            swap_used: sys.used_swap(),
                            uptime_secs: System::uptime(),
                            disks: disks
                                .iter()
                                .map(|d| DiskSnapshot {
                                    mount: d.mount_point().to_string_lossy().to_string(),
                                    total_bytes: d.total_space(),
                                    available_bytes: d.available_space(),
                                })
                                .collect(),
                            net_in_rate: net_in as f64 / elapsed,
                            net_out_rate: net_out as f64 / elapsed,
                            process: None,
                            service: None,
                            events: Vec::new(),
                            updated_at: Some(chrono::Local::now()),
                        };

                        if let Some(pid) = tracked_pid {
                            let pid = Pid::from_u32(pid);
                            sys.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
                            if let Some(p) = sys.process(pid) {
                                let usage = p.disk_usage();
                                let mut process = ProcessSnapshot {
                                    pid: pid.as_u32(),
                                    name: p.name().to_string_lossy().to_string(),
                                    exe: p
                                        .exe()
                                        .map(|e| e.to_string_lossy().to_string())
                                        .unwrap_or_default(),
                                    cpu_percent: p.cpu_usage(),
                                    memory_bytes: p.memory(),
                                    virtual_bytes: p.virtual_memory(),
                                    uptime_secs: p.run_time(),
                                    disk_read_bytes: usage.read_bytes,
                                    disk_write_bytes: usage.written_bytes,
                                    handles: None,
                                    threads: None,
                                };
                                // Handle and thread counts are not exposed by sysinfo;
                                // probe them at a slower cadence to keep this cheap.
                                if ticks % 5 == 1 {
                                    let (handles, threads) = probe_handles_threads(process.pid);
                                    process.handles = handles;
                                    process.threads = threads;
                                } else if let Ok(previous) = snapshot.lock()
                                    && let Some(old) = &previous.process {
                                        process.handles = old.handles;
                                        process.threads = old.threads;
                                    }
                                snap.process = Some(process);
                            }
                        }

                        if let Some(name) = &service_name {
                            if ticks % 5 == 1 {
                                snap.service = Some(query_service(name));
                            } else if let Ok(previous) = snapshot.lock() {
                                snap.service = previous.service.clone();
                            }
                        }

                        let t = now_secs();
                        if let Ok(mut m) = metrics.lock() {
                            m.push("host_cpu", t, snap.cpu_percent as f64);
                            m.push("host_mem_used", t, snap.memory_used as f64);
                            m.push("host_net_in", t, snap.net_in_rate);
                            m.push("host_net_out", t, snap.net_out_rate);
                            if let Some(p) = &snap.process {
                                m.push("proc_cpu", t, p.cpu_percent as f64);
                                m.push("proc_mem", t, p.memory_bytes as f64);
                            }
                            if let Some(disk) = snap.disks.first() {
                                m.push("host_disk_used", t, disk.used_ratio() * 100.0);
                            }
                        }

                        if let Ok(mut shared) = snapshot.lock() {
                            // Event log entries are fetched on demand; keep them.
                            snap.events = std::mem::take(&mut shared.events);
                            *shared = snap;
                        }

                        std::thread::sleep(interval);
                    }
                })
                .ok();
        }

        Self { snapshot, metrics, tx, running }
    }

    pub fn send(&self, cmd: HostCmd) {
        let _ = self.tx.send(cmd);
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::Relaxed);
        let _ = self.tx.send(HostCmd::Quit);
    }
}

#[cfg(windows)]
fn powershell(script: &str) -> Option<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let output = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&output.stdout).to_string())
}

#[cfg(not(windows))]
fn powershell(_script: &str) -> Option<String> {
    None
}

/// Handle and thread counts for a process, via `Get-Process`.
fn probe_handles_threads(pid: u32) -> (Option<u32>, Option<u32>) {
    let script = format!(
        "$p = Get-Process -Id {pid} -ErrorAction SilentlyContinue; if ($p) {{ \"$($p.HandleCount) $($p.Threads.Count)\" }}"
    );
    let Some(out) = powershell(&script) else { return (None, None) };
    let mut parts = out.split_whitespace();
    (
        parts.next().and_then(|v| v.parse().ok()),
        parts.next().and_then(|v| v.parse().ok()),
    )
}

/// Windows service state and startup type via `sc.exe`.
pub fn query_service(name: &str) -> ServiceSnapshot {
    let mut snapshot = ServiceSnapshot { name: name.to_string(), ..Default::default() };
    let script = format!(
        "$s = Get-Service -Name '{name}' -ErrorAction SilentlyContinue; if ($s) {{ \"$($s.Status)|$($s.StartType)\" }}"
    );
    if let Some(out) = powershell(&script) {
        let line = out.trim();
        if let Some((state, start)) = line.split_once('|') {
            snapshot.state = state.trim().to_string();
            snapshot.start_type = start.trim().to_string();
            snapshot.found = !snapshot.state.is_empty();
        }
    }
    if !snapshot.found {
        snapshot.state = "not found".into();
    }
    snapshot
}

/// Lists Windows services whose name looks like a Redis service.
pub fn discover_redis_services() -> Vec<String> {
    let script = "Get-Service | Where-Object { $_.Name -like '*redis*' -or $_.DisplayName -like '*Redis*' } | ForEach-Object { $_.Name }";
    powershell(script)
        .map(|out| out.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
        .unwrap_or_default()
}

/// Recent Windows Application event log entries for a source.
pub fn read_event_log(source: &str, max: u32) -> Vec<EventLogEntry> {
    let script = format!(
        "Get-WinEvent -FilterHashtable @{{LogName='Application'; ProviderName='{source}'}} -MaxEvents {max} -ErrorAction SilentlyContinue | ForEach-Object {{ \"$($_.TimeCreated.ToString('yyyy-MM-dd HH:mm:ss'))|$($_.LevelDisplayName)|$($_.ProviderName)|$($_.Message -replace '\\r?\\n',' ')\" }}"
    );
    let Some(out) = powershell(&script) else { return Vec::new() };
    out.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|line| {
            let mut parts = line.splitn(4, '|');
            Some(EventLogEntry {
                time: parts.next()?.to_string(),
                level: parts.next()?.to_string(),
                source: parts.next()?.to_string(),
                message: parts.next().unwrap_or("").to_string(),
            })
        })
        .collect()
}

/// True when the Redis endpoint points at this machine, which is the only case
/// where local host metrics describe the Redis process.
pub fn is_local_endpoint(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "0.0.0.0")
        || System::host_name().is_some_and(|h| h.eq_ignore_ascii_case(host))
}
