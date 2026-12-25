use std::{collections::HashMap, sync::Arc, time::Duration};
use sysinfo::{Components, Disk, Pid, Process, System};

use super::{AppEntry, BatteryItem, DiskItem, GpuId, GpuItem};

#[cfg(target_os = "linux")]
mod linux;

#[cfg(feature = "nvml")]
mod nvml;

pub trait Platform: Send + Sync {
    fn refresh(&mut self, _refresh_processes: bool, _components: &Components) {}

    fn disk_item(&self, disk: &Disk, refresh: Duration, _components: &Components) -> DiskItem {
        DiskItem::new(disk, refresh)
    }

    /// Whether the temperatures of all sensors are of use
    fn needs_components(&self) -> bool {
        true
    }

    fn battery(&self) -> Option<BatteryItem> {
        None
    }

    fn cpu_temp(&self) -> Option<f32> {
        None
    }

    fn gpus(&self) -> Vec<GpuItem> {
        Vec::new()
    }

    fn process_app(&self, _process: &Process, _sys: &System) -> Option<Arc<AppEntry>> {
        None
    }

    fn process_gpu_usage(&self, _pid: Pid) -> HashMap<GpuId, (f32, u64)> {
        HashMap::new()
    }
}

pub struct FallbackPlatform;

impl Platform for FallbackPlatform {
    /// On Linux this is only used for the sample that the window waits for, and reading every sensor would
    /// keep it waiting. The worker reads them soon after.
    fn needs_components(&self) -> bool {
        cfg!(not(target_os = "linux"))
    }
}

#[allow(unreachable_code)]
pub fn default_platform() -> Box<dyn Platform> {
    #[cfg(target_os = "linux")]
    return Box::new(linux::LinuxPlatform::new());

    #[cfg(feature = "nvml")]
    return Box::new(nvml::NvmlPlatform::new());

    #[allow(unreachable_code)]
    Box::new(FallbackPlatform)
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn first_sample_reads_no_sensors() {
    assert!(!FallbackPlatform.needs_components());
}
