use cosmic::iced::{
    futures::{SinkExt, Stream},
    stream,
};
use std::{
    collections::HashMap,
    sync::{
        Condvar, LazyLock, Mutex,
        atomic::{AtomicU8, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use sysinfo::{
    Components, CpuRefreshKind, DiskRefreshKind, Disks, InterfaceOperationalState,
    MemoryRefreshKind, Networks, ProcessRefreshKind, RefreshKind, System, UpdateKind, Users,
};
use tokio::sync::mpsc;

use crate::{
    Message,
    graph::{GraphKind, ProcGraphKind},
};

mod app;
pub use self::app::*;

mod cpu;
pub use self::cpu::*;

pub mod device;
pub use self::device::{BatteryItem, cpu_model};

mod disk;
pub use self::disk::*;

mod gpu;
pub use self::gpu::*;

mod memory;
pub use self::memory::*;

mod network;
pub use self::network::*;

mod platform;
pub use self::platform::*;

mod process;
pub use self::process::*;

#[derive(Clone, Debug)]
pub struct GraphItem {
    pub time: Instant,
    /// Whether there was an earlier sample to compare with. Without one there is no usage and no speed.
    pub rates: bool,
    pub battery: Option<BatteryItem>,
    pub cpus: Vec<CpuItem>,
    pub disks: Vec<DiskItem>,
    pub gpus: Vec<GpuItem>,
    pub memory: MemoryItem,
    pub networks: Vec<NetworkItem>,
}

impl GraphItem {
    pub fn new(
        time: Instant,
        sys: &System,
        components: &Components,
        disks: &Disks,
        networks: &Networks,
        platform: &Box<dyn Platform>,
        refresh: Option<Duration>,
    ) -> Self {
        // Bytes since the machine started are not a speed
        let rates = refresh.is_some();
        let refresh = refresh.unwrap_or(Duration::MAX);
        let cpus = sys.cpus();
        let cpu_temp = platform.cpu_temp();
        let mut cpu_items = Vec::with_capacity(cpus.len());
        for cpu in cpus {
            let mut item = CpuItem::new(cpu, components);
            item.temp = item.temp.or(cpu_temp);
            cpu_items.push(item);
        }

        let disk_list = disks.list();
        let mut disk_items = Vec::with_capacity(disk_list.len());
        for disk in disk_list {
            disk_items.push(platform.disk_item(disk, refresh, &components));
        }

        let network_list = networks.list();
        let mut network_items = Vec::with_capacity(network_list.len());
        for (name, data) in network_list.iter() {
            network_items.push(NetworkItem::new(name, data, refresh));
        }
        network_items.sort_by(|a, b| {
            let weight = |state| match state {
                InterfaceOperationalState::Up => 0,
                InterfaceOperationalState::Dormant => 1,
                InterfaceOperationalState::Unknown => 2,
                _ => 3,
            };
            weight(a.state).cmp(&weight(b.state))
        });

        Self {
            time,
            rates,
            battery: platform.battery(),
            cpus: cpu_items,
            disks: disk_items,
            gpus: platform.gpus(),
            memory: MemoryItem::new(&sys),
            networks: network_items,
        }
    }

    pub fn max_cpu_temp(&self) -> Option<f32> {
        let mut max = None;
        for cpu in self.cpus.iter() {
            if let Some(temp) = cpu.temp {
                max = Some(max.map_or(temp, |x| temp.max(x)));
            }
        }
        max
    }

    pub fn max_cpu_frequency(&self) -> u64 {
        let mut max = 0;
        for cpu in self.cpus.iter() {
            max = cpu.frequency.max(max);
        }
        max
    }

    pub fn total_cpu_usage(&self) -> f32 {
        let mut total = 0.0;
        for cpu in self.cpus.iter() {
            total += cpu.usage;
        }
        total / (self.cpus.len() as f32)
    }

    pub fn total_disk_io(&self) -> (f64, f64) {
        let mut total = (0.0, 0.0);
        for disk in self.disks.iter() {
            total.0 += disk.read;
            total.1 += disk.write;
        }
        total
    }

    pub fn total_network_io(&self) -> (f64, f64) {
        let mut total = (0.0, 0.0);
        for network in self.networks.iter() {
            total.0 += network.rx;
            total.1 += network.tx;
        }
        total
    }

    pub fn value(&self, graph_kind: GraphKind) -> f32 {
        match graph_kind {
            GraphKind::Cpu(proc_kind) => match proc_kind {
                ProcGraphKind::Utilization => self.total_cpu_usage(),
                ProcGraphKind::Frequency => self.max_cpu_frequency() as f32,
                ProcGraphKind::Power => 0.0, //TODO: CPU POWER
                ProcGraphKind::Temperature => self.max_cpu_temp().unwrap_or(0.0),
            },
            GraphKind::Battery => self.battery.as_ref().and_then(|x| x.power).unwrap_or(0.0),
            GraphKind::Memory => 100.0 * (self.memory.used as f32) / (self.memory.total as f32),
            GraphKind::Swap => {
                100.0 * (self.memory.swap_used as f32) / (self.memory.swap_total as f32)
            }
            GraphKind::Gpu(gpu_id, proc_kind) => match proc_kind {
                ProcGraphKind::Utilization => {
                    let mut total = 0.0;
                    for gpu in self.gpus.iter().filter(|x| x.id == gpu_id) {
                        total += gpu.usage.unwrap_or_default();
                    }
                    total
                }
                ProcGraphKind::Frequency => {
                    let mut max = 0;
                    for gpu in self.gpus.iter().filter(|x| x.id == gpu_id) {
                        max = gpu.frequency.unwrap_or_default().max(max);
                    }
                    max as f32
                }
                ProcGraphKind::Power => {
                    let mut max = 0.0;
                    for gpu in self.gpus.iter().filter(|x| x.id == gpu_id) {
                        max = gpu.power.unwrap_or_default().max(max);
                    }
                    max
                }
                ProcGraphKind::Temperature => {
                    let mut max = 0.0;
                    for gpu in self.gpus.iter().filter(|x| x.id == gpu_id) {
                        max = gpu.temp.unwrap_or_default().max(max);
                    }
                    max
                }
            },
            GraphKind::GpuVram(gpu_id) => {
                let mut total = 0.0;
                for gpu in self.gpus.iter().filter(|x| x.id == gpu_id) {
                    total += 100.0 * (gpu.vram_used.unwrap_or_default() as f32)
                        / (gpu.vram_total.unwrap_or_default() as f32);
                }
                total
            }
            GraphKind::DiskRead(disk_name) => {
                let mut total = 0.0;
                for disk in self.disks.iter().filter(|x| x.name == disk_name) {
                    total += disk.read as f32;
                }
                total
            }
            GraphKind::DiskWrite(disk_name) => {
                let mut total = 0.0;
                for disk in self.disks.iter().filter(|x| x.name == disk_name) {
                    total += disk.write as f32;
                }
                total
            }
            GraphKind::DiskTotal => {
                let disk_io = self.total_disk_io();
                (disk_io.0 + disk_io.1) as f32
            }
            GraphKind::NetworkRx(network_name) => {
                let mut total = 0.0;
                for network in self.networks.iter().filter(|x| x.name == network_name) {
                    total += network.rx as f32;
                }
                total
            }
            GraphKind::NetworkTx(network_name) => {
                let mut total = 0.0;
                for network in self.networks.iter().filter(|x| x.name == network_name) {
                    total += network.tx as f32;
                }
                total
            }
            GraphKind::NetworkTotal => {
                let network_io = self.total_network_io();
                (network_io.0 + network_io.1) as f32
            }
        }
    }
}

/// How often to look: seldom enough on a tablet that the monitor is not what drains its battery
fn intervals() -> (Duration, Duration) {
    if cosmic::config::tablet_mode() {
        (Duration::from_secs(2), Duration::from_secs(6))
    } else {
        (
            sysinfo::MINIMUM_CPU_UPDATE_INTERVAL,
            Duration::from_millis(3000),
        )
    }
}

/// The time between the first two samples, which are the least that speeds need
const FIRST_INTERVAL: Duration = Duration::from_millis(300);

/// Counts how often the window was drawn. The compositor does not ask a window that nobody sees to draw, so waiting
/// for this number to change is what stops the work while the window is hidden.
#[derive(Default)]
struct Drawn {
    count: Mutex<u64>,
    changed: Condvar,
}

static DRAWN: LazyLock<Drawn> = LazyLock::new(Drawn::default);

/// To be called whenever the window is drawn
pub fn window_was_drawn() {
    *DRAWN.count.lock().unwrap() += 1;
    DRAWN.changed.notify_all();
}

/// Whether the wait took long, so that the numbers of before are old
fn wait_until_drawn(since: u64) -> bool {
    let count = DRAWN.count.lock().unwrap();
    let (count, result) = DRAWN
        .changed
        .wait_timeout_while(count, Duration::from_secs(1), |x| *x == since)
        .unwrap();
    if result.timed_out() {
        drop(DRAWN.changed.wait_while(count, |x| *x == since).unwrap());
    }
    result.timed_out()
}

/// Processor time of this thread
fn worked() -> Duration {
    rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime)
        .try_into()
        .unwrap_or_default()
}

/// What the page that is open shows, to leave out work that nobody sees
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Shown {
    /// Graphs and the busiest programs
    Graphs,
    /// A list of programs, with no graph that would have to move
    List,
    /// Nothing about programs
    Network,
}

static SHOWN: AtomicU8 = AtomicU8::new(Shown::Graphs as u8);

/// To be called when the page changes
pub fn set_shown(shown: Shown) {
    SHOWN.store(shown as u8, Ordering::Relaxed);
}

fn shown() -> Shown {
    match SHOWN.load(Ordering::Relaxed) {
        x if x == Shown::List as u8 => Shown::List,
        x if x == Shown::Network as u8 => Shown::Network,
        _ => Shown::Graphs,
    }
}

/// The numbers that are cheap to get
struct Meters {
    sys: System,
    components: Components,
    disks: Disks,
    networks: Networks,
    last: Option<Instant>,
}

impl Meters {
    fn new() -> Self {
        Self {
            sys: System::new(),
            components: Components::new(),
            disks: Disks::new(),
            networks: Networks::new(),
            last: None,
        }
    }

    fn sample(&mut self, platform: &mut Box<dyn Platform>, processes: bool) -> GraphItem {
        let time = Instant::now();
        let start = worked();
        self.sys.refresh_specifics(
            RefreshKind::nothing()
                .with_cpu(CpuRefreshKind::nothing().with_cpu_usage().with_frequency())
                .with_memory(MemoryRefreshKind::nothing().with_ram().with_swap()),
        );
        if platform.needs_components() {
            self.components.refresh(true);
        }
        let system = worked();
        // How full they are changes slowly
        self.disks.refresh_specifics(
            true,
            if processes {
                DiskRefreshKind::everything()
            } else {
                DiskRefreshKind::nothing().with_io_usage()
            },
        );
        self.networks.refresh(true);
        let disks = worked();
        platform.refresh(processes, &self.components);
        log::debug!(
            "work for the meters: system {:?}, disks and networks {:?}, graphics and device {:?}{}",
            system - start,
            disks - system,
            worked() - disks,
            if processes { " with all programs" } else { "" }
        );
        let elapsed = self.last.replace(time).map(|x| time - x);
        GraphItem::new(
            time,
            &self.sys,
            &self.components,
            &self.disks,
            &self.networks,
            platform,
            elapsed,
        )
    }
}

/// All programs, and the applications that they belong to
struct Programs {
    sys: System,
    users: Users,
    last: Option<Instant>,
}

impl Programs {
    /// The first look gives nothing, since the use of the processor is a difference
    fn sample(
        &mut self,
        platform: &Box<dyn Platform>,
        gpus: &[GpuItem],
    ) -> Option<(Vec<ProcessItem>, Vec<ProcessItem>)> {
        let time = Instant::now();
        let start = worked();
        self.sys.refresh_specifics(
            RefreshKind::nothing()
                .with_cpu(CpuRefreshKind::nothing().with_cpu_usage())
                .with_processes(
                    ProcessRefreshKind::nothing()
                        // They would all be read, and thrown away below. A process counts for its threads.
                        .without_tasks()
                        .with_cmd(UpdateKind::OnlyIfNotSet)
                        .with_cpu()
                        .with_disk_usage()
                        .with_exe(UpdateKind::OnlyIfNotSet)
                        .with_memory()
                        .with_user(UpdateKind::OnlyIfNotSet),
                ),
        );
        let read = worked();
        let refresh = self.last.replace(time).map(|x| time - x)?;

        let processes = self.sys.processes();
        let mut apps = HashMap::new();
        let mut process_items = Vec::with_capacity(processes.len());
        for process in processes.values() {
            // Do not show threads
            if process.thread_kind().is_some() {
                continue;
            }
            let item = ProcessItem::new(process, &self.sys, gpus, platform, &self.users, refresh);
            if let Some(app) = &item.app {
                let app_item = apps
                    .entry((app.id.clone(), item.username.clone()))
                    .or_insert_with(|| ProcessItem {
                        app: Some(app.clone()),
                        name: app.name.clone().unwrap_or_default(),
                        username: item.username.clone(),
                        ..ProcessItem::default()
                    });
                app_item.cpu_usage += item.cpu_usage;
                app_item.disk_read += item.disk_read;
                app_item.disk_write += item.disk_write;
                app_item.disk_total += item.disk_total;
                for (gpu_id, info) in item.gpu_usages.iter() {
                    app_item
                        .gpu_usages
                        .entry(*gpu_id)
                        .or_insert(ProcessGpuInfo::default())
                        .add(info);
                }
                app_item.gpu_total.add(&item.gpu_total);
                app_item.memory += item.memory;
            }
            process_items.push(item);
        }
        let mut app_items: Vec<_> = apps.into_values().collect();
        for app in &mut app_items {
            app.generate_strings();
        }
        log::debug!(
            "work for {} programs: read {:?}, grouped {:?}",
            process_items.len(),
            read - start,
            worked() - read
        );
        Some((app_items, process_items))
    }
}

/// What can be told at once, so that the window does not open empty
pub fn first_sample() -> GraphItem {
    let mut platform: Box<dyn Platform> = Box::new(FallbackPlatform);
    Meters::new().sample(&mut platform, false)
}

fn work(tx: &mpsc::Sender<Message>) -> Result<(), mpsc::error::SendError<Message>> {
    let mut platform = default_platform();
    let mut meters = Meters::new();
    // The programs' share of the graphics comes with the first sample, too
    meters.sample(&mut platform, true);
    let mut programs = Programs {
        sys: System::new(),
        users: Users::new_with_refreshed_list(),
        last: None,
    };
    programs.sample(&platform, &[]);
    thread::sleep(FIRST_INTERVAL);
    let mut next_programs = Instant::now();
    let mut last_shown = shown();
    // Whether the programs were left out, so that a difference with the last look would be an old average
    let mut programs_old = false;
    // Samples that wait for the next list, since a message of their own would only redraw the window
    let mut waiting = Vec::new();
    loop {
        let (graph_interval, programs_interval) = intervals();
        let shown = shown();
        if shown != last_shown {
            last_shown = shown;
            // A list is never old, and nothing waits any longer
            next_programs = Instant::now();
        }
        let since = *DRAWN.count.lock().unwrap();
        let with_programs = Instant::now() >= next_programs;
        if with_programs && programs_old && shown != Shown::Network {
            programs.sample(&platform, &[]);
            thread::sleep(FIRST_INTERVAL);
            programs_old = false;
        }
        // Graphics of a chip are counted from the files of all programs, so these are read on every page
        let graph_item = meters.sample(&mut platform, with_programs);
        let message = if with_programs {
            next_programs = Instant::now() + programs_interval;
            let lists = if shown == Shown::Network {
                programs_old = true;
                None
            } else {
                programs.sample(&platform, &graph_item.gpus)
            };
            Some(Message::Snapshot(
                std::mem::take(&mut waiting),
                graph_item,
                lists,
            ))
        } else if shown == Shown::List {
            waiting.push(graph_item);
            None
        } else {
            Some(Message::Graph(graph_item))
        };
        let sent = message.is_some();
        if let Some(message) = message {
            tx.blocking_send(message)?;
        }
        thread::sleep(graph_interval);
        // Without a message there is nothing to draw, which would look like a hidden window
        if sent && wait_until_drawn(since) {
            // The average of the time in which the window was hidden would only confuse
            meters.sample(&mut platform, true);
            programs.sample(&platform, &[]);
            programs_old = false;
            thread::sleep(FIRST_INTERVAL);
            next_programs = Instant::now();
        }
    }
}

pub fn worker() -> impl Stream<Item = Message> {
    stream::channel(16, async |mut output| {
        let (tx, mut rx) = mpsc::channel(1);
        // It ends when the window does
        thread::spawn(move || drop(work(&tx)));
        while let Some(msg) = rx.recv().await {
            if output.send(msg).await.is_err() {
                break;
            }
        }
    })
}
