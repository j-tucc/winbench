//! What this computer is, for reading the numbers later.

use crate::wire::Machine;
use std::time::Duration;
use sysinfo::{CpuRefreshKind, MemoryRefreshKind, RefreshKind, System};

/// Its name, without the network that it is on.
pub fn name() -> String {
    let full = System::host_name().unwrap_or_default();
    full.split('.').next().filter(|n| !n.is_empty()).unwrap_or("unnamed").to_owned()
}

fn look() -> Option<System> {
    let what = RefreshKind::nothing()
        .with_cpu(CpuRefreshKind::everything())
        .with_memory(MemoryRefreshKind::nothing().with_ram());
    System::new_with_specifics(what).ok()
}

pub fn machine() -> Machine {
    let system = look();
    let processors = system.as_ref().map(System::cpus).unwrap_or_default();
    Machine {
        os: System::long_os_version().unwrap_or_else(|_| std::env::consts::OS.to_owned())
            + &System::kernel_version().map(|v| format!(" ({v})")).unwrap_or_default(),
        processor: processors.first().map(|c| c.brand().trim().to_owned()).unwrap_or_default(),
        threads: processors.len(),
        #[allow(clippy::cast_precision_loss)]
        memory_gb: system.as_ref().map_or(0.0, |s| (s.total_memory() as f64 / f64::from(1 << 30) * 10.0).round() / 10.0),
        monitor: monitor(),
        power: power(),
    }
}

/// How busy the processor is in the next second, in percent.
pub async fn busy() -> f32 {
    let Some(mut system) = look() else { return 0.0 };
    system.refresh_cpu_usage();
    tokio::time::sleep(Duration::from_secs(1)).await;
    system.refresh_cpu_usage();
    system.global_cpu_usage()
}

#[cfg(windows)]
pub use crate::win::{awake, locked, monitor, power};

#[cfg(not(windows))]
mod elsewhere {
    use crate::wire::{Monitor, Power};
    pub fn monitor() -> Option<Monitor> {
        None
    }
    pub fn power() -> Option<Power> {
        None
    }
    pub fn locked() -> bool {
        false
    }
    /// Keeps the screen on for as long as it is held.
    pub struct Awake;
    pub fn awake() -> Awake {
        Awake
    }
}
#[cfg(not(windows))]
pub use elsewhere::{awake, locked, monitor, power};
