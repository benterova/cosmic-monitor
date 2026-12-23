// SPDX-License-Identifier: GPL-3.0-only

//! What the kernel tells about a tablet or a phone: graphics that are part of the chip and not on a PCI bus, the
//! temperatures of the chip's parts, and the battery. The files are looked up once, since that is the slow part.

use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BatteryItem {
    /// Percent
    pub level: f32,
    pub charging: bool,
    /// Watts that go in or out
    pub power: Option<f32>,
    pub temp: Option<f32>,
}

#[derive(Debug, Default)]
pub struct Device {
    gpu: Option<PathBuf>,
    battery: Option<PathBuf>,
    cpu_zones: Vec<PathBuf>,
    gpu_zones: Vec<PathBuf>,
}

fn text(path: &Path) -> Option<String> {
    Some(fs::read_to_string(path).ok()?.trim().to_string())
}

fn number(path: &Path) -> Option<f64> {
    text(path)?.parse().ok()
}

fn entries(path: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<_> = fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .map(|x| x.path())
        .collect();
    paths.sort();
    paths
}

fn hottest(zones: &[PathBuf]) -> Option<f32> {
    zones
        .iter()
        .filter_map(|x| number(&x.join("temp")))
        .map(|x| (x / 1000.0) as f32)
        // A sensor that is asleep gives nonsense
        .filter(|x| (-40.0..200.0).contains(x))
        .reduce(f32::max)
}

impl Device {
    pub fn new() -> Self {
        Self::at(Path::new("/sys/class"))
    }

    fn at(root: &Path) -> Self {
        let zones = |part: &str| -> Vec<PathBuf> {
            entries(&root.join("thermal"))
                .into_iter()
                .filter(|x| text(&x.join("type")).is_some_and(|x| x.starts_with(part)))
                .collect()
        };
        Self {
            gpu: entries(&root.join("devfreq")).into_iter().find(|x| {
                let name = x.file_name().unwrap_or_default().to_string_lossy();
                name.contains("gpu") || name.contains("mali")
            }),
            battery: entries(&root.join("power_supply")).into_iter().find(|x| {
                // Pens and mice have batteries, too
                text(&x.join("type")).as_deref() == Some("Battery")
                    && text(&x.join("scope")).as_deref() != Some("Device")
                    && x.join("capacity").exists()
            }),
            cpu_zones: zones("cpu"),
            gpu_zones: zones("gpu"),
        }
    }

    pub fn has_gpu(&self) -> bool {
        self.gpu.is_some()
    }

    /// In MHz
    pub fn gpu_frequency(&self) -> Option<u64> {
        let hertz = number(&self.gpu.as_ref()?.join("cur_freq"))?;
        Some((hertz / 1_000_000.0) as u64)
    }

    /// In percent. Only some kernels tell; for others the sum of all programs has to do.
    pub fn gpu_usage(&self) -> Option<f32> {
        let gpu = self.gpu.as_ref()?;
        ["gpu_load", "load", "device/gpu_busy_percentage"]
            .into_iter()
            .find_map(|x| {
                let text = text(&gpu.join(x))?;
                // "37", "37 %", or "37@500000000Hz"
                let end = text.find(|x: char| !x.is_ascii_digit());
                text[..end.unwrap_or(text.len())].parse::<f32>().ok()
            })
            .map(|x| x.min(100.0))
    }

    pub fn gpu_temp(&self) -> Option<f32> {
        hottest(&self.gpu_zones)
    }

    pub fn cpu_temp(&self) -> Option<f32> {
        hottest(&self.cpu_zones)
    }

    pub fn battery(&self) -> Option<BatteryItem> {
        let path = self.battery.as_ref()?;
        let micro = |name: &str| number(&path.join(name)).map(|x| x / 1_000_000.0);
        let power = micro("power_now")
            .or_else(|| Some(micro("current_now")? * micro("voltage_now")?))
            .map(|x| x.abs() as f32);
        Some(BatteryItem {
            level: number(&path.join("capacity"))? as f32,
            charging: matches!(
                text(&path.join("status")).as_deref(),
                Some("Charging" | "Full")
            ),
            power,
            temp: number(&path.join("temp")).map(|x| (x / 10.0) as f32),
        })
    }
}

/// "6 × Cortex-A55, 2 × Cortex-A78" for a chip with two kinds of cores, and only the name for one kind
pub fn cpu_model<'a>(brands: impl Iterator<Item = &'a str>) -> String {
    let mut groups: Vec<(&str, usize)> = Vec::new();
    for brand in brands {
        match groups.iter_mut().find(|x| x.0 == brand) {
            Some(group) => group.1 += 1,
            None => groups.push((brand, 1)),
        }
    }
    if let [(brand, _)] = groups[..] {
        return brand.to_string();
    }
    let groups: Vec<_> = groups
        .into_iter()
        .map(|(brand, count)| format!("{count} × {brand}"))
        .collect();
    groups.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_every_kind_of_core() {
        let mut cores = vec!["Cortex-A55"; 6];
        assert_eq!(cpu_model(cores.iter().copied()), "Cortex-A55");
        cores.extend(["Cortex-A78"; 2]);
        assert_eq!(
            cpu_model(cores.into_iter()),
            "6 × Cortex-A55, 2 × Cortex-A78"
        );
        assert_eq!(cpu_model(std::iter::empty()), "");
    }

    #[test]
    fn reads_a_tablet() {
        let root = std::env::temp_dir().join(format!("monitor-device-{}", std::process::id()));
        let write = |path: &str, data: &str| {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, data).unwrap();
        };
        assert!(!Device::at(&root).has_gpu());
        assert_eq!(Device::at(&root).battery(), None);
        write("devfreq/1d84000.ufs/cur_freq", "1\n");
        write("devfreq/5900000.gpu/cur_freq", "650000000\n");
        write("thermal/thermal_zone0/type", "cpu0-thermal\n");
        write("thermal/thermal_zone0/temp", "41000\n");
        write("thermal/thermal_zone1/type", "cpu4-thermal\n");
        write("thermal/thermal_zone1/temp", "45500\n");
        write("thermal/thermal_zone2/type", "gpuss-thermal\n");
        write("thermal/thermal_zone2/temp", "39000\n");
        write("power_supply/battery/type", "Battery\n");
        write("power_supply/battery/capacity", "83\n");
        write("power_supply/battery/status", "Discharging\n");
        write("power_supply/battery/current_now", "-500000\n");
        write("power_supply/battery/voltage_now", "4000000\n");
        let device = Device::at(&root);
        assert_eq!(device.gpu_frequency(), Some(650));
        assert_eq!(device.gpu_usage(), None);
        assert_eq!(device.cpu_temp(), Some(45.5));
        assert_eq!(device.gpu_temp(), Some(39.0));
        let battery = device.battery().unwrap();
        assert_eq!((battery.level, battery.charging), (83.0, false));
        assert_eq!(battery.power, Some(2.0));
        write("devfreq/5900000.gpu/gpu_load", "37@650000000Hz\n");
        assert_eq!(device.gpu_usage(), Some(37.0));
        fs::remove_dir_all(root).unwrap();
    }
}
