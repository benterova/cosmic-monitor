use libc::c_uint;
use std::{collections::HashMap, fs, os::linux::fs::MetadataExt, path::Path};

use super::GpuId;

pub struct FdInfo {
    pub client_id: c_uint,
    pub gpu_id: GpuId,
    pub engines: Vec<(String, u64, f32)>,
    pub residents: Vec<(String, u64)>,
}

impl FdInfo {
    pub fn for_proc_path(proc_path: &Path) -> HashMap<(c_uint, c_uint), Self> {
        let mut fdinfos = HashMap::new();
        let proc_fd_path = proc_path.join("fd");
        let proc_fdinfo_path = proc_path.join("fdinfo");
        if let Ok(entries) = fs::read_dir(&proc_fd_path) {
            for entry_res in entries {
                let Ok(entry) = entry_res else { continue };
                let path = entry.path();
                // To follow the link of every open file is much slower than to look at it
                if !fs::read_link(&path).is_ok_and(|x| x.starts_with("/dev/dri")) {
                    continue;
                }
                let Ok(metadata) = fs::metadata(&path) else {
                    continue;
                };
                // DRI devices are character devices with major dev number 226
                // https://www.kernel.org/doc/Documentation/admin-guide/devices.txt
                if metadata.st_mode() & libc::S_IFMT == libc::S_IFCHR
                    && libc::major(metadata.st_rdev()) == 226
                {
                    let name = entry.file_name();
                    if let Ok(data) = fs::read_to_string(proc_fdinfo_path.join(&name)) {
                        let minor = libc::minor(metadata.st_rdev());
                        if let Some(fdinfo) = Self::new(&data, minor) {
                            // Only one (minor device number, drm client id) pair is inserted to avoid duplicates
                            fdinfos.entry((minor, fdinfo.client_id)).or_insert(fdinfo);
                        }
                    }
                }
            }
        }
        fdinfos
    }

    pub fn new(data: &str, minor: c_uint) -> Option<Self> {
        let mut client_id = None;
        let mut gpu_id = None;
        let mut residents = Vec::new();
        let mut engines = Vec::new();
        for line in data.lines() {
            let Some((key, value)) = line.split_once(":") else {
                continue;
            };
            // https://docs.kernel.org/gpu/drm-usage-stats.html
            if let Some(key) = key.strip_prefix("drm-") {
                let value = value.trim_start();
                if key == "client-id" {
                    client_id = value.parse().ok();
                } else if key == "pdev" {
                    gpu_id = GpuId::parse_pci(value);
                } else if let Some(key) = key.strip_prefix("engine-") {
                    if key.starts_with("capacity-") {
                        continue;
                    }
                    let mut parts = value.splitn(2, ' ');
                    let Ok(nanos) = parts.next().unwrap_or_default().parse::<u64>() else {
                        continue;
                    };
                    match parts.next().unwrap_or_default() {
                        "ns" => {
                            // Nanoseconds
                        }
                        // Other suffixes not defined
                        _ => {
                            continue;
                        }
                    }
                    engines.push((key.to_string(), nanos, 0.0));
                } else if let Some(key) = key.strip_prefix("resident-") {
                    let mut parts = value.splitn(2, ' ');
                    let Ok(mut bytes) = parts.next().unwrap_or_default().parse::<u64>() else {
                        continue;
                    };
                    match parts.next().unwrap_or_default() {
                        "KiB" => {
                            // Kilobytes
                            bytes *= 1024;
                        }
                        "MiB" => {
                            // Megabytes
                            bytes *= 1024 * 1024;
                        }
                        // Other suffixes not defined
                        _ => {
                            continue;
                        }
                    }
                    residents.push((key.to_string(), bytes))
                }
            }
        }

        // Graphics that are part of the chip have no PCI address. Their node renderD128 belongs to card0.
        Some(Self {
            client_id: client_id?,
            gpu_id: gpu_id.unwrap_or(GpuId::Other(minor % 64)),
            engines,
            residents,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graphics_without_pci() {
        let data = "pos:\t0\ndrm-driver:\tmsm\ndrm-client-id:\t7\ndrm-engine-gpu:\t123456 ns\n\
            drm-cycles-gpu:\t99\ndrm-maxfreq-gpu:\t650000000 Hz\ndrm-resident-memory:\t2 MiB\n";
        let info = FdInfo::new(data, 128).unwrap();
        assert_eq!(info.gpu_id, GpuId::Other(0));
        assert_eq!(info.engines.len(), 1);
        assert_eq!(info.engines[0].1, 123_456);
        assert_eq!(info.residents, [("memory".to_string(), 2 << 20)]);
    }
}
