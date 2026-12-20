//! Shared, bounded host telemetry. Values are observations, not reservations.
#[cfg(any(target_os = "macos", target_os = "windows"))]
#[path = "resource_telemetry_native.rs"]
mod native;

use serde::Serialize;
use std::{
    path::PathBuf,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Metric {
    pub value: Option<u64>,
    pub source: String,
    pub reason: Option<String>,
}
impl Metric {
    fn known(value: u64, source: &str) -> Self {
        Self {
            value: Some(value),
            source: source.into(),
            reason: None,
        }
    }
    fn missing(source: &str, reason: &str) -> Self {
        Self {
            value: None,
            source: source.into(),
            reason: Some(reason.into()),
        }
    }
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuSample {
    pub device_id: String,
    pub vram_available: Metric,
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostSample {
    pub cpu_total: Metric,
    pub cpu_available: Metric,
    pub memory_total: Metric,
    pub memory_available: Metric,
    pub swap_total: Metric,
    pub swap_available: Metric,
    pub disk_total: Metric,
    pub disk_available: Metric,
    pub process_count: Metric,
    pub gpus: Vec<GpuSample>,
    pub gpu_status: Metric,
    pub sampled_at: u64,
    pub cpu_estimate: bool,
}
struct Cached {
    at: Instant,
    sample: HostSample,
}
#[derive(Default)]
struct State {
    cached: Option<Cached>,
    cpu: Option<(u64, u64)>,
}
pub struct ResourceSampler {
    profile: PathBuf,
    state: Mutex<State>,
}
impl ResourceSampler {
    pub fn new(profile: PathBuf) -> Self {
        Self {
            profile,
            state: Mutex::new(State::default()),
        }
    }
    /// Coalesce callers; filesystem and OS reads run off the async executor.
    pub async fn sample(&self) -> HostSample {
        let mut state = self.state.lock().await;
        if let Some(cached) = &state.cached {
            if cached.at.elapsed() < Duration::from_secs(2) {
                return cached.sample.clone();
            }
        }
        let profile = self.profile.clone();
        let previous = state
            .cached
            .as_ref()
            .filter(|cached| cached.at.elapsed() <= Duration::from_secs(30))
            .and(state.cpu);
        let (sample, counters) = tokio::task::spawn_blocking(move || collect(profile, previous))
            .await
            .unwrap_or_else(|_| (unavailable_sample(), None));
        state.cpu = counters;
        state.cached = Some(Cached {
            at: Instant::now(),
            sample: sample.clone(),
        });
        sample
    }
}
fn timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}
fn unavailable_sample() -> HostSample {
    let m = || Metric::missing("host", "measurement unavailable");
    HostSample {
        cpu_total: m(),
        cpu_available: m(),
        memory_total: m(),
        memory_available: m(),
        swap_total: m(),
        swap_available: m(),
        disk_total: m(),
        disk_available: m(),
        process_count: m(),
        gpus: vec![],
        gpu_status: Metric::missing("gpu", "dedicated GPU memory is not measured"),
        sampled_at: timestamp(),
        cpu_estimate: true,
    }
}
fn collect(profile: PathBuf, previous: Option<(u64, u64)>) -> (HostSample, Option<(u64, u64)>) {
    let mut s = unavailable_sample();
    if let Ok(n) = std::thread::available_parallelism() {
        s.cpu_total = Metric::known((n.get() as u64).saturating_mul(1000), "logical CPU count");
    }
    s.disk_total = fs2::total_space(&profile)
        .map(|v| Metric::known(v, "profile filesystem"))
        .unwrap_or_else(|_| Metric::missing("profile filesystem", "space unavailable"));
    s.disk_available = fs2::available_space(&profile)
        .map(|v| Metric::known(v, "profile filesystem, current user"))
        .unwrap_or_else(|_| Metric::missing("profile filesystem", "space unavailable"));
    #[cfg(target_os = "linux")]
    {
        if let Ok(mem) = std::fs::read_to_string("/proc/meminfo") {
            let value = |key: &str| {
                mem.lines().find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    (k == key)
                        .then(|| {
                            v.split_whitespace()
                                .next()?
                                .parse::<u64>()
                                .ok()?
                                .checked_mul(1024)
                        })
                        .flatten()
                })
            };
            let metric = |key| {
                value(key)
                    .map(|v| Metric::known(v, "Linux /proc/meminfo"))
                    .unwrap_or_else(|| Metric::missing("Linux /proc/meminfo", "metric unavailable"))
            };
            s.memory_total = metric("MemTotal");
            s.memory_available = metric("MemAvailable");
            s.swap_total = metric("SwapTotal");
            s.swap_available = metric("SwapFree");
        }
        let count = std::fs::read_dir("/proc").ok().map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|e| {
                    e.file_name()
                        .to_str()
                        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                })
                .count() as u64
        });
        s.process_count = count
            .map(|v| Metric::known(v, "Linux /proc"))
            .unwrap_or_else(|| Metric::missing("Linux /proc", "process count unavailable"));
        let counters = std::fs::read_to_string("/proc/stat").ok().and_then(|text| {
            let line = text.lines().next()?;
            let mut parts = line.split_whitespace();
            if parts.next()? != "cpu" {
                return None;
            };
            let values: Vec<u64> = parts.map(str::parse).collect::<Result<_, _>>().ok()?;
            if values.len() < 4 {
                return None;
            };
            let total = values
                .iter()
                .take(8)
                .try_fold(0u64, |a, v| a.checked_add(*v))?;
            let idle = values[3].checked_add(*values.get(4).unwrap_or(&0))?;
            Some((total, idle))
        });
        if let (Some((total, idle)), Some((pt, pi)), Some(capacity)) =
            (counters, previous, s.cpu_total.value)
        {
            if let (Some(dt), Some(di)) = (total.checked_sub(pt), idle.checked_sub(pi)) {
                if dt > 0 && di <= dt {
                    s.cpu_available = Metric::known(
                        ((capacity as u128) * (di as u128) / (dt as u128)) as u64,
                        "Linux CPU counter interval estimate",
                    );
                }
            }
        }
        // DRM exposes dedicated VRAM on supported devices without invoking drivers or tools.
        if let Ok(entries) = std::fs::read_dir("/sys/class/drm") {
            let mut devices = Vec::new();
            for entry in entries.flatten().take(128) {
                let name = entry.file_name().to_string_lossy().into_owned();
                let Some(index) = name.strip_prefix("card") else {
                    continue;
                };
                if index.is_empty() || !index.bytes().all(|b| b.is_ascii_digit()) {
                    continue;
                }
                let device = entry.path().join("device");
                let parse = |file: &str| {
                    std::fs::read_to_string(device.join(file))
                        .ok()?
                        .trim()
                        .parse::<u64>()
                        .ok()
                };
                let total = parse("mem_info_vram_total");
                let used = parse("mem_info_vram_used");
                let available = match (total, used) {
                    (Some(total), Some(used)) if used <= total => {
                        Metric::known(total - used, "Linux DRM dedicated VRAM")
                    }
                    _ => Metric::missing(
                        "Linux DRM dedicated VRAM",
                        "dedicated VRAM availability is unavailable",
                    ),
                };
                devices.push(GpuSample {
                    device_id: name,
                    vram_available: available,
                });
            }
            devices.sort_by(|a, b| a.device_id.cmp(&b.device_id));
            s.gpu_status = Metric::known(devices.len() as u64, "Linux DRM devices");
            s.gpus = devices;
        }
        // NVIDIA's proc driver directory identifies devices even when DRM does not
        // expose dedicated-memory counters. Avoid duplicating DRM devices.
        if s.gpus.is_empty() {
            if let Ok(entries) = std::fs::read_dir("/proc/driver/nvidia/gpus") {
                let count = entries.flatten().take(64).count();
                if count > 0 {
                    s.gpus = (0..count)
                        .map(|index| GpuSample {
                            device_id: format!("nvidia{index}"),
                            vram_available: Metric::missing(
                                "NVIDIA proc driver",
                                "dedicated VRAM counters are unavailable",
                            ),
                        })
                        .collect();
                    s.gpu_status = Metric::known(count as u64, "NVIDIA proc driver devices");
                }
            }
        }
        return (s, counters);
    }
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        let counters = native::update(&mut s, previous);
        (s, counters)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = previous;
        (s, None)
    }
}
