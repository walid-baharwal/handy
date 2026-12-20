use super::{
    tcp_owner::ProcessIdentity, ContainerRuntime, InstanceKey, ProcessStatus, RuntimeManager,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

const FRESH_FOR: Duration = Duration::from_secs(2);
const MAX_SAMPLE_ROWS: usize = 128;
const MAX_CACHED_GENERATIONS: usize = 1024;
const SAMPLE_CONCURRENCY: usize = 8;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedUsage {
    pub instance_id: String,
    pub lab_id: String,
    pub service_id: String,
    pub generation_id: String,
    pub coverage: &'static str,
    pub sampled_at: u64,
    pub cpu_millicores: Option<u64>,
    pub memory_bytes: Option<u64>,
    pub peak_cpu_millicores: Option<u64>,
    pub peak_memory_bytes: Option<u64>,
    pub unavailable_reason: Option<&'static str>,
}

#[derive(Default)]
pub(super) struct UsageState {
    rows: HashMap<(InstanceKey, String), Sample>,
}

struct Sample {
    completed: Instant,
    process_ticks: Option<(Instant, u64, u64)>,
    view: ManagedUsage,
}

enum Target {
    Process(ProcessIdentity),
    Container(ContainerRuntime),
    Unavailable,
}

enum Reading {
    Process(u64, u64, u64),
    Container(u64, u64),
    Unavailable(&'static str),
}

impl RuntimeManager {
    pub(crate) async fn sample_usage(&self, lab_id: &str) -> Vec<ManagedUsage> {
        // Only samplers use this lock. Lifecycle never waits for process or Docker sampling.
        let mut usage = self.usage.lock().await;
        let targets = {
            let state = self.state.lock().unwrap();
            usage.rows.retain(|(key, generation), _| {
                state.entries.get(key).is_some_and(|entry| {
                    entry.managed && entry.generation_id.as_ref() == Some(generation)
                })
            });
            let mut targets = state
                .entries
                .iter()
                .filter_map(|(key, entry)| {
                    if key.lab_id() != lab_id || !entry.managed {
                        return None;
                    }
                    let generation = entry.generation_id.clone()?;
                    let target = if entry.status != ProcessStatus::Running
                        || state.releasing.contains(key)
                    {
                        Target::Unavailable
                    } else if let Some(container) = state.containers.get(key) {
                        Target::Container(container.clone())
                    } else if let Some(control) = state.controls.get(key) {
                        Target::Process(control.identity.clone())
                    } else {
                        Target::Unavailable
                    };
                    Some((key.clone(), generation, target))
                })
                .collect::<Vec<_>>();
            targets
                .sort_by(|(left, _, _), (right, _, _)| left.command_id().cmp(right.command_id()));
            targets.truncate(MAX_SAMPLE_ROWS);
            targets
        };
        let mut rows = Vec::new();
        let mut jobs = tokio::task::JoinSet::new();
        let slots = Arc::new(tokio::sync::Semaphore::new(SAMPLE_CONCURRENCY));
        for (key, generation, target) in targets {
            let sample_key = (key.clone(), generation.clone());
            if !matches!(&target, Target::Unavailable) {
                if let Some(sample) = usage
                    .rows
                    .get(&sample_key)
                    .filter(|sample| sample.completed.elapsed() < FRESH_FOR)
                {
                    rows.push((key, sample.view.clone()));
                    continue;
                }
            }
            let slots = slots.clone();
            jobs.spawn(async move {
                let sampled = tokio::time::timeout(Duration::from_secs(5), async {
                    let _slot = slots.acquire().await.ok();
                    read_target(target).await
                })
                .await
                .unwrap_or((
                    "unavailable",
                    Reading::Unavailable("samplingBudgetExceeded"),
                ));
                (sample_key, sampled.0, sampled.1)
            });
        }
        while let Some(result) = jobs.join_next().await {
            let Ok((sample_key, coverage, reading)) = result else {
                continue;
            };
            let previous = usage.rows.get(&sample_key);
            let sample = sample(&sample_key.0, &sample_key.1, coverage, reading, previous);
            rows.push((sample_key.0.clone(), sample.view.clone()));
            if usage.rows.len() < MAX_CACHED_GENERATIONS || previous.is_some() {
                usage.rows.insert(sample_key, sample);
            }
        }
        let state = self.state.lock().unwrap();
        rows.retain(|(key, row)| {
            state.entries.get(key).is_some_and(|entry| {
                entry.managed
                    && entry.generation_id.as_deref() == Some(row.generation_id.as_str())
                    && (row.cpu_millicores.is_none() && row.memory_bytes.is_none()
                        || entry.status == ProcessStatus::Running && !state.releasing.contains(key))
            })
        });
        rows.sort_by(|(_, left), (_, right)| left.service_id.cmp(&right.service_id));
        rows.into_iter().map(|(_, row)| row).collect()
    }
}

async fn read_target(target: Target) -> (&'static str, Reading) {
    match target {
        Target::Container(container) => {
            let stats =
                tokio::time::timeout(Duration::from_secs(4), container.sample_stats()).await;
            let reading = stats
                .ok()
                .flatten()
                .and_then(|(id, bytes)| parse_docker_stats(&id, &bytes))
                .map_or(
                    Reading::Unavailable("containerStatsUnavailable"),
                    |(cpu, memory)| Reading::Container(cpu, memory),
                );
            ("container", reading)
        }
        Target::Process(identity) => {
            let counters = tokio::task::spawn_blocking(move || identity.usage_counters())
                .await
                .ok()
                .flatten();
            let reading = counters.map_or(
                Reading::Unavailable(if cfg!(target_os = "linux") {
                    "processIdentityUnavailable"
                } else {
                    "processMetricsUnsupported"
                }),
                |(ticks, rate, memory)| Reading::Process(ticks, rate, memory),
            );
            ("processOnly", reading)
        }
        Target::Unavailable => ("unavailable", Reading::Unavailable("generationNotRunning")),
    }
}

fn sample(
    key: &InstanceKey,
    generation: &str,
    coverage: &'static str,
    reading: Reading,
    previous: Option<&Sample>,
) -> Sample {
    let completed = Instant::now();
    let mut process_ticks = None;
    let (cpu, memory, unavailable) = match reading {
        Reading::Container(cpu, memory) => (Some(cpu), Some(memory), None),
        Reading::Process(ticks, rate, memory) => {
            process_ticks = Some((completed, ticks, rate));
            let cpu = previous
                .and_then(|sample| sample.process_ticks)
                .and_then(|old| millicores(old, completed, ticks, rate));
            (
                cpu,
                Some(memory),
                cpu.is_none().then_some("cpuIntervalUnavailable"),
            )
        }
        Reading::Unavailable(reason) => (None, None, Some(reason)),
    };
    let peak_cpu = cpu.max(previous.and_then(|sample| sample.view.peak_cpu_millicores));
    let peak_memory = memory.max(previous.and_then(|sample| sample.view.peak_memory_bytes));
    Sample {
        completed,
        process_ticks,
        view: ManagedUsage {
            instance_id: key.encoded(),
            lab_id: key.lab_id().to_owned(),
            service_id: key.command_id().to_owned(),
            generation_id: generation.to_owned(),
            coverage,
            sampled_at: super::now(),
            cpu_millicores: cpu,
            memory_bytes: memory,
            peak_cpu_millicores: peak_cpu,
            peak_memory_bytes: peak_memory,
            unavailable_reason: unavailable,
        },
    }
}

fn millicores(old: (Instant, u64, u64), now: Instant, ticks: u64, rate: u64) -> Option<u64> {
    let elapsed = now.checked_duration_since(old.0)?;
    if old.2 != rate || elapsed > Duration::from_secs(30) {
        return None;
    }
    let total = u128::from(ticks.checked_sub(old.1)?).checked_mul(1_000_000_000_000)?;
    u64::try_from(total.checked_div(u128::from(rate).checked_mul(elapsed.as_nanos())?)?).ok()
}

#[derive(Deserialize)]
struct DockerStats {
    #[serde(rename = "ID")]
    id: Option<String>,
    #[serde(rename = "Container")]
    container: Option<String>,
    #[serde(rename = "CPUPerc")]
    cpu: String,
    #[serde(rename = "MemUsage")]
    memory: String,
}

fn parse_docker_stats(id: &str, output: &[u8]) -> Option<(u64, u64)> {
    let line: DockerStats = serde_json::from_slice(output).ok()?;
    if line.id.as_deref() != Some(id) && line.container.as_deref() != Some(id) {
        return None;
    }
    let cpu = scaled_decimal(line.cpu.strip_suffix('%')?, 10)?;
    let used = line.memory.split_once('/')?.0.trim();
    let unit_start = used.find(|character: char| character.is_ascii_alphabetic())?;
    let (number, unit) = used.split_at(unit_start);
    let scale = match unit {
        "B" => 1,
        "kB" => 1_000,
        "MB" => 1_000_000,
        "GB" => 1_000_000_000,
        "TB" => 1_000_000_000_000,
        "KiB" => 1 << 10,
        "MiB" => 1 << 20,
        "GiB" => 1 << 30,
        "TiB" => 1 << 40,
        _ => return None,
    };
    Some((cpu, scaled_decimal(number.trim(), scale)?))
}

fn scaled_decimal(value: &str, multiplier: u64) -> Option<u64> {
    let (whole, decimal) = value.split_once('.').unwrap_or((value, ""));
    if whole.is_empty()
        || decimal.len() > 9
        || !whole
            .bytes()
            .chain(decimal.bytes())
            .all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let whole = whole.parse::<u64>().ok()?.checked_mul(multiplier)?;
    if decimal.is_empty() {
        return Some(whole);
    }
    let fraction = u128::from(decimal.parse::<u64>().ok()?) * u128::from(multiplier)
        / 10_u128.pow(decimal.len() as u32);
    whole.checked_add(u64::try_from(fraction).ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docker_stats_require_exact_identity_and_keep_zero_distinct() {
        let sample = br#"{"ID":"abcdef", "Container":"abcdef012345", "CPUPerc":"125.50%", "MemUsage":"0B / 1GiB"}"#;
        assert_eq!(parse_docker_stats("abcdef012345", sample), Some((1255, 0)));
        assert_eq!(parse_docker_stats("different", sample), None);
        assert_eq!(scaled_decimal("1.5", 1 << 20), Some(1_572_864));
    }

    #[test]
    fn process_cpu_sample_handles_reset_and_long_gap() {
        let start = Instant::now();
        assert_eq!(
            millicores((start, 10, 100), start + Duration::from_secs(2), 60, 100),
            Some(250)
        );
        assert_eq!(
            millicores((start, 10, 100), start + Duration::from_secs(2), 2, 100),
            None
        );
        assert_eq!(
            millicores((start, 10, 100), start + Duration::from_secs(31), 60, 100),
            None
        );
    }

    #[test]
    fn peaks_are_kept_only_for_the_supplied_generation_record() {
        let key = InstanceKey::default_for("api");
        let old = sample(&key, "old", "container", Reading::Container(300, 500), None);
        let next = sample(
            &key,
            "old",
            "container",
            Reading::Container(100, 200),
            Some(&old),
        );
        assert_eq!(next.view.peak_memory_bytes, Some(500));
        let replaced = sample(&key, "new", "container", Reading::Container(100, 200), None);
        assert_eq!(replaced.view.peak_memory_bytes, Some(200));
    }
}
