//! What this machine can run: memory, CPU, and any GPU a local runtime can use.

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Gpu {
    pub name: String,
    /// Memory a model can be loaded into, in bytes.
    pub memory_bytes: u64,
    /// True when the GPU shares system RAM (Apple Silicon).
    pub unified: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hardware {
    pub os: String,
    pub arch: String,
    pub cpu: String,
    pub cpu_threads: usize,
    pub ram_total_bytes: u64,
    pub ram_available_bytes: u64,
    /// GPUs a local runtime is known to accelerate on. Empty means CPU only.
    pub gpus: Vec<Gpu>,
}

impl Hardware {
    /// The GPU with the most memory, if any.
    pub fn best_gpu(&self) -> Option<&Gpu> {
        self.gpus.iter().max_by_key(|g| g.memory_bytes)
    }
}

/// Reads the hardware. Blocking: it may run `nvidia-smi` and read the registry or sysfs.
pub fn detect() -> Result<Hardware, String> {
    let mut sys = sysinfo::System::new().map_err(|e| format!("cannot read system information: {e}"))?;
    sys.refresh_memory();
    sys.refresh_cpu_all();
    let cpu = sys
        .cpus()
        .first()
        .map(|c| c.brand().trim().to_owned())
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| "unknown CPU".to_owned());
    // Under x64 emulation on Windows on Arm, CPUID reports a "Virtual CPU":
    // ask Windows for the real one.
    #[cfg(windows)]
    let cpu = windows::cpu_name().unwrap_or(cpu);
    let ram_total_bytes = sys.total_memory();

    let mut gpus = nvidia_gpus();
    let have_nvidia = !gpus.is_empty();
    gpus.extend(other_gpus().into_iter().filter_map(|a| classify_adapter(a, have_nvidia)));
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        // Metal may use about three quarters of unified memory by default.
        gpus.push(Gpu {
            name: "Apple Silicon GPU (unified memory)".to_owned(),
            memory_bytes: ram_total_bytes / 4 * 3,
            unified: true,
        });
    }

    Ok(Hardware {
        os: std::env::consts::OS.to_owned(),
        arch: native_arch().to_owned(),
        cpu,
        cpu_threads: sys.cpus().len(),
        ram_total_bytes,
        ram_available_bytes: sys.available_memory(),
        gpus,
    })
}

/// The machine's architecture, even when this binary runs under emulation.
fn native_arch() -> &'static str {
    #[cfg(windows)]
    if let Some(arch) = windows::native_arch() {
        return arch;
    }
    std::env::consts::ARCH
}

#[cfg(windows)]
mod windows {
    use windows_sys::Win32::{
        Foundation::ERROR_SUCCESS,
        System::{
            Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_ANY, RRF_RT_REG_SZ},
            SystemInformation::{
                IMAGE_FILE_MACHINE, IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64, IMAGE_FILE_MACHINE_I386,
            },
            Threading::{GetCurrentProcess, IsWow64Process2},
        },
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn native_arch() -> Option<&'static str> {
        let mut process: IMAGE_FILE_MACHINE = 0;
        let mut native: IMAGE_FILE_MACHINE = 0;
        // SAFETY: both out-pointers are valid for the duration of the call.
        let ok = unsafe { IsWow64Process2(GetCurrentProcess(), &mut process, &mut native) };
        if ok == 0 {
            return None;
        }
        match native {
            IMAGE_FILE_MACHINE_ARM64 => Some("aarch64"),
            IMAGE_FILE_MACHINE_AMD64 => Some("x86_64"),
            IMAGE_FILE_MACHINE_I386 => Some("x86"),
            _ => None,
        }
    }

    pub fn cpu_name() -> Option<String> {
        string(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", "ProcessorNameString")
    }

    /// A value's raw bytes, whatever its type.
    fn raw(key: &str, value: &str) -> Option<Vec<u8>> {
        let (key, value) = (wide(key), wide(value));
        let mut buf = vec![0u8; 1024];
        let mut len = buf.len() as u32;
        // SAFETY: key and value are NUL-terminated; buf and len describe a valid buffer.
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_ANY,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut len,
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        buf.truncate(len as usize);
        Some(buf)
    }

    /// A 4- or 8-byte number, stored as DWORD, QWORD or binary.
    fn number(key: &str, value: &str) -> Option<u64> {
        let b = raw(key, value)?;
        match b.len() {
            8 => Some(u64::from_le_bytes(b.try_into().ok()?)),
            4 => Some(u32::from_le_bytes(b.try_into().ok()?) as u64),
            _ => None,
        }
    }

    /// Display adapters from the driver registry: name, vendor and dedicated
    /// memory (qwMemorySize is exact past 4 GB; MemorySize stops there).
    pub fn display_adapters() -> Vec<super::Adapter> {
        const CLASS: &str = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
        (0..32)
            .filter_map(|i| {
                let key = format!(r"{CLASS}\{i:04}");
                let name = string(&key, "DriverDesc")?;
                let id = string(&key, "MatchingDeviceId").unwrap_or_default().to_ascii_lowercase();
                let vendor = id
                    .split_once("ven_")
                    .and_then(|(_, rest)| u32::from_str_radix(rest.get(..4)?, 16).ok())
                    .unwrap_or(0);
                let dedicated_bytes = number(&key, "HardwareInformation.qwMemorySize")
                    .or_else(|| number(&key, "HardwareInformation.MemorySize"))
                    .unwrap_or(0);
                Some(super::Adapter { name, vendor, dedicated_bytes })
            })
            .collect()
    }

    fn string(key: &str, value: &str) -> Option<String> {
        let key = wide(key);
        let value = wide(value);
        let mut buf = [0u16; 256];
        let mut len = std::mem::size_of_val(&buf) as u32;
        // SAFETY: key and value are NUL-terminated; buf and len describe a valid buffer.
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut len,
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        let chars = (len as usize / 2).min(buf.len());
        let name = String::from_utf16_lossy(&buf[..chars]);
        let name = name.trim_end_matches('\0').trim();
        (!name.is_empty()).then(|| name.to_owned())
    }
}

/// A display adapter as the operating system lists it.
#[derive(Debug, Clone, Default)]
pub(crate) struct Adapter {
    pub name: String,
    /// PCI vendor id, e.g. 0x1002 for AMD.
    pub vendor: u32,
    /// Memory of its own, not shared with the CPU.
    pub dedicated_bytes: u64,
}

const AMD: u32 = 0x1002;
const INTEL: u32 = 0x8086;
const NVIDIA: u32 = 0x10de;
/// Less than this is an integrated GPU's reserved slice of system RAM.
const MIN_DEDICATED: u64 = 2 << 30;

/// Keeps adapters a local runtime can load a model onto: AMD (ROCm or
/// Vulkan), Intel Arc (Vulkan), and NVIDIA when nvidia-smi did not already
/// report it. Integrated GPUs share system RAM and are counted as CPU.
pub(crate) fn classify_adapter(a: Adapter, have_nvidia: bool) -> Option<Gpu> {
    if a.dedicated_bytes < MIN_DEDICATED {
        return None;
    }
    let note = match a.vendor {
        AMD => " (ROCm or Vulkan)",
        INTEL => " (Vulkan)",
        NVIDIA if !have_nvidia => " (driver without nvidia-smi)",
        _ => return None,
    };
    Some(Gpu { name: format!("{}{note}", a.name.trim()), memory_bytes: a.dedicated_bytes, unified: false })
}

#[cfg(windows)]
fn other_gpus() -> Vec<Adapter> {
    windows::display_adapters()
}

/// amdgpu reports its VRAM in sysfs.
#[cfg(target_os = "linux")]
fn other_gpus() -> Vec<Adapter> {
    let Ok(cards) = std::fs::read_dir("/sys/class/drm") else { return Vec::new() };
    let read = |p: std::path::PathBuf| std::fs::read_to_string(p).ok().map(|s| s.trim().to_owned());
    cards
        .flatten()
        .filter(|c| {
            let name = c.file_name().to_string_lossy().into_owned();
            name.strip_prefix("card").is_some_and(|n| !n.is_empty() && n.chars().all(|ch| ch.is_ascii_digit()))
        })
        .filter_map(|c| {
            let dev = c.path().join("device");
            let vendor = u32::from_str_radix(read(dev.join("vendor"))?.trim_start_matches("0x"), 16).ok()?;
            let dedicated_bytes = read(dev.join("mem_info_vram_total"))?.parse().ok()?;
            let name = read(dev.join("product_name")).filter(|n| !n.is_empty()).unwrap_or_else(|| "AMD GPU".to_owned());
            Some(Adapter { name, vendor, dedicated_bytes })
        })
        .collect()
}

#[cfg(not(any(windows, target_os = "linux")))]
fn other_gpus() -> Vec<Adapter> {
    Vec::new()
}

fn nvidia_gpus() -> Vec<Gpu> {
    let mut cmd = std::process::Command::new("nvidia-smi");
    cmd.args(["--query-gpu=name,memory.total", "--format=csv,noheader,nounits"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let Ok(out) = cmd.output() else { return Vec::new() };
    if !out.status.success() {
        return Vec::new();
    }
    parse_nvidia_smi(&String::from_utf8_lossy(&out.stdout))
}

/// Parses `name, memory MiB` lines.
pub(crate) fn parse_nvidia_smi(text: &str) -> Vec<Gpu> {
    text.lines()
        .filter_map(|line| {
            let (name, mib) = line.rsplit_once(',')?;
            let mib: u64 = mib.trim().parse().ok()?;
            Some(Gpu { name: name.trim().to_owned(), memory_bytes: mib * 1024 * 1024, unified: false })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nvidia_smi() {
        let gpus = parse_nvidia_smi("NVIDIA GeForce RTX 4090, 24564\nNVIDIA RTX A2000, 6138\n");
        assert_eq!(gpus.len(), 2);
        assert_eq!(gpus[0].name, "NVIDIA GeForce RTX 4090");
        assert_eq!(gpus[0].memory_bytes, 24564 * 1024 * 1024);
        assert!(parse_nvidia_smi("garbage").is_empty());
    }

    #[test]
    fn keeps_discrete_gpus_only() {
        let a = |name: &str, vendor, gb: u64| Adapter { name: name.into(), vendor, dedicated_bytes: gb << 30 };
        let amd = classify_adapter(a("AMD Radeon RX 7800 XT", AMD, 16), false).unwrap();
        assert_eq!(amd.name, "AMD Radeon RX 7800 XT (ROCm or Vulkan)");
        assert_eq!(amd.memory_bytes, 16 << 30);
        assert!(classify_adapter(a("Intel Arc A770", INTEL, 16), false).is_some());
        // Integrated: a small reserved slice of RAM.
        assert!(classify_adapter(a("Intel UHD Graphics", INTEL, 0), false).is_none());
        assert!(classify_adapter(a("Qualcomm Adreno", 0x5143, 0), false).is_none());
        // NVIDIA is reported by nvidia-smi when it is there.
        assert!(classify_adapter(a("NVIDIA GeForce RTX 4070", NVIDIA, 12), true).is_none());
        assert!(classify_adapter(a("NVIDIA GeForce RTX 4070", NVIDIA, 12), false).is_some());
    }

    #[test]
    fn detects_something() {
        let hw = detect().unwrap();
        assert!(hw.ram_total_bytes > 0);
        assert!(hw.cpu_threads > 0);
    }
}
