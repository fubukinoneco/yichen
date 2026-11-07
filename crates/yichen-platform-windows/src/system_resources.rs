use std::collections::HashSet;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::{Mutex, TryLockError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
use yichen_contracts::{
    ApplicationResourceSummary, GpuMemorySampleSource, GpuMemorySummary, SystemResourceSnapshot,
};

const NVIDIA_QUERY_TIMEOUT: Duration = Duration::from_secs(2);
const TYPEPERF_QUERY_TIMEOUT: Duration = Duration::from_secs(4);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const MIB: u64 = 1024 * 1024;

pub struct WindowsSystemResourceSampler {
    system: Mutex<System>,
    sampling: Mutex<()>,
}

impl Default for WindowsSystemResourceSampler {
    fn default() -> Self {
        let mut system = System::new();
        system.refresh_memory();
        system.refresh_cpu_usage();
        system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().with_memory().with_cpu(),
        );
        Self {
            system: Mutex::new(system),
            sampling: Mutex::new(()),
        }
    }
}

impl WindowsSystemResourceSampler {
    pub fn sample(&self) -> Result<SystemResourceSnapshot, &'static str> {
        self.try_sample()
    }

    pub fn try_sample(&self) -> Result<SystemResourceSnapshot, &'static str> {
        let _sampling = self.sampling.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => "system_job_status.resources_busy",
            TryLockError::Poisoned(_) => "system.resources_unavailable",
        })?;
        let (
            cpu_usage_milli_percent,
            memory_used_bytes,
            memory_total_bytes,
            mut application_resources,
            application_process_ids,
        ) = {
            let mut system = self.system.try_lock().map_err(|error| match error {
                TryLockError::WouldBlock => "system_job_status.resources_busy",
                TryLockError::Poisoned(_) => "system.resources_unavailable",
            })?;
            system.refresh_memory();
            system.refresh_cpu_usage();
            system.refresh_processes_specifics(
                ProcessesToUpdate::All,
                true,
                ProcessRefreshKind::nothing().with_memory().with_cpu(),
            );
            let cpu = system.global_cpu_usage();
            let cpu_usage_milli_percent = if cpu.is_finite() && cpu >= 0.0 {
                (f64::from(cpu) * 1000.0).round().clamp(0.0, 100_000.0) as u32
            } else {
                0
            };
            let (application_resources, application_process_ids) =
                application_resources(&system).ok_or("system.resources_unavailable")?;
            (
                cpu_usage_milli_percent,
                system.used_memory(),
                system.total_memory(),
                application_resources,
                application_process_ids,
            )
        };
        let (gpu_memory, application_gpu_memory) = thread::scope(|scope| {
            let application_sample =
                scope.spawn(|| sample_process_gpu_memory(&application_process_ids));
            let machine_sample = sample_nvidia_memory();
            (machine_sample, application_sample.join().ok().flatten())
        });
        application_resources.gpu_memory_used_bytes = application_gpu_memory;
        let sampled_at_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "system.clock_unavailable")?
            .as_millis()
            .try_into()
            .map_err(|_| "system.clock_unavailable")?;
        let snapshot = SystemResourceSnapshot {
            cpu_usage_milli_percent,
            memory_used_bytes,
            memory_total_bytes,
            gpu_memory,
            application_resources,
            sampled_at_unix_ms,
        };
        snapshot
            .validate()
            .map_err(|_| "system.resources_unavailable")?;
        Ok(snapshot)
    }
}

fn application_resources(system: &System) -> Option<(ApplicationResourceSummary, HashSet<u32>)> {
    let root = Pid::from_u32(std::process::id());
    system.process(root)?;
    let mut included = HashSet::from([root]);
    loop {
        let before = included.len();
        for (pid, process) in system.processes() {
            if process
                .parent()
                .is_some_and(|parent| included.contains(&parent))
            {
                included.insert(*pid);
            }
        }
        if included.len() == before {
            break;
        }
    }

    let mut resident_memory_bytes = 0_u64;
    let mut cpu_usage_percent = 0_f64;
    for pid in &included {
        let process = system.process(*pid)?;
        resident_memory_bytes = resident_memory_bytes.saturating_add(process.memory());
        cpu_usage_percent += f64::from(process.cpu_usage());
    }
    let logical_cpu_count = u32::try_from(system.cpus().len())
        .ok()
        .filter(|count| *count > 0)
        .unwrap_or(1);
    let normalized_cpu = cpu_usage_percent / f64::from(logical_cpu_count);
    let cpu_usage_milli_percent = if normalized_cpu.is_finite() && normalized_cpu >= 0.0 {
        (normalized_cpu * 1_000.0).round().clamp(0.0, 100_000.0) as u32
    } else {
        0
    };
    let process_count = u32::try_from(included.len()).ok()?;
    let process_ids = included.into_iter().map(Pid::as_u32).collect();
    Some((
        ApplicationResourceSummary {
            process_count,
            cpu_usage_milli_percent,
            resident_memory_bytes,
            gpu_memory_used_bytes: None,
        },
        process_ids,
    ))
}

fn sample_nvidia_memory() -> Option<GpuMemorySummary> {
    let output = command_output_with_timeout(
        "nvidia-smi",
        &[
            "--query-gpu=memory.used,memory.total",
            "--format=csv,noheader,nounits",
        ],
        NVIDIA_QUERY_TIMEOUT,
    )?;
    parse_nvidia_memory(&output)
}

fn sample_process_gpu_memory(process_ids: &HashSet<u32>) -> Option<u64> {
    let output = command_output_with_timeout(
        "typeperf",
        &[r"\GPU Process Memory(*)\Dedicated Usage", "-sc", "1"],
        TYPEPERF_QUERY_TIMEOUT,
    )?;
    parse_typeperf_process_gpu_memory(&output, process_ids)
}

fn command_output_with_timeout(
    program: &str,
    arguments: &[&str],
    timeout: Duration,
) -> Option<String> {
    let mut command = Command::new(program);
    command
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    let mut child = command.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let output_reader = thread::Builder::new()
        .name("yichen-resource-output".to_owned())
        .spawn(move || {
            let mut output = String::new();
            stdout.read_to_string(&mut output).ok().map(|_| output)
        })
        .ok()?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = output_reader.join();
                return None;
            }
        }
    };
    if !status.success() {
        let _ = output_reader.join();
        return None;
    }
    output_reader.join().ok().flatten()
}

fn parse_nvidia_memory(output: &str) -> Option<GpuMemorySummary> {
    let mut adapter_count = 0_u32;
    let mut used_mib = 0_u64;
    let mut total_mib = 0_u64;
    for line in output.lines().filter(|line| !line.trim().is_empty()) {
        let mut fields = line.split(',').map(str::trim);
        let used = fields.next()?.parse::<u64>().ok()?;
        let total = fields.next()?.parse::<u64>().ok()?;
        if fields.next().is_some() || total == 0 || used > total {
            return None;
        }
        adapter_count = adapter_count.checked_add(1)?;
        used_mib = used_mib.checked_add(used)?;
        total_mib = total_mib.checked_add(total)?;
    }
    if adapter_count == 0 {
        return None;
    }
    Some(GpuMemorySummary {
        adapter_count,
        used_bytes: used_mib.checked_mul(MIB)?,
        total_bytes: total_mib.checked_mul(MIB)?,
        source: GpuMemorySampleSource::NvidiaSmi,
    })
}

fn parse_typeperf_process_gpu_memory(output: &str, process_ids: &HashSet<u32>) -> Option<u64> {
    let mut lines = output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let headers = lines.find_map(|line| {
        line.contains("(pid_")
            .then(|| quoted_csv_fields(line))
            .flatten()
    })?;
    let values = lines.find_map(quoted_csv_fields)?;
    if headers.len() != values.len() || headers.len() < 2 {
        return None;
    }

    let mut total = 0_u64;
    for (header, value) in headers.iter().zip(&values).skip(1) {
        let Some(process_id) = typeperf_counter_process_id(header) else {
            continue;
        };
        if !process_ids.contains(&process_id) {
            continue;
        }
        let bytes = value.parse::<f64>().ok()?;
        if !bytes.is_finite() || bytes < 0.0 || bytes > u64::MAX as f64 {
            return None;
        }
        total = total.saturating_add(bytes.round() as u64);
    }
    Some(total)
}

fn quoted_csv_fields(line: &str) -> Option<Vec<&str>> {
    let body = line.strip_prefix('"')?.strip_suffix('"')?;
    Some(body.split("\",\"").collect())
}

fn typeperf_counter_process_id(counter: &str) -> Option<u32> {
    counter
        .split_once("(pid_")?
        .1
        .split('_')
        .next()?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_observation_does_not_stack_resource_samplers() {
        let sampler = WindowsSystemResourceSampler {
            system: Mutex::new(System::new()),
            sampling: Mutex::new(()),
        };
        let _sampling = sampler.sampling.lock().expect("sampling lock");
        assert!(matches!(
            sampler.try_sample(),
            Err("system_job_status.resources_busy")
        ));
        assert!(matches!(
            sampler.sample(),
            Err("system_job_status.resources_busy")
        ));
        drop(_sampling);
        let _system = sampler.system.lock().expect("system lock");
        assert!(matches!(
            sampler.try_sample(),
            Err("system_job_status.resources_busy")
        ));
    }

    #[test]
    fn parses_and_aggregates_nvidia_memory_without_invoking_the_driver() {
        let summary = parse_nvidia_memory("512, 8192\n1024, 16384\n").expect("summary");
        assert_eq!(summary.adapter_count, 2);
        assert_eq!(summary.used_bytes, 1536 * MIB);
        assert_eq!(summary.total_bytes, 24576 * MIB);
    }

    #[test]
    fn rejects_unbounded_or_malformed_nvidia_memory() {
        assert!(parse_nvidia_memory("9000, 8192\n").is_none());
        assert!(parse_nvidia_memory("not-a-number, 8192\n").is_none());
        assert!(parse_nvidia_memory("").is_none());
    }

    #[test]
    fn sums_dedicated_gpu_memory_for_only_the_application_process_tree() {
        let output = concat!(
            "\"(PDH-CSV 4.0)\",",
            "\"\\\\HOST\\GPU Process Memory(pid_41_luid_0x1_phys_0)\\Dedicated Usage\",",
            "\"\\\\HOST\\GPU Process Memory(pid_42_luid_0x2_phys_0)\\Dedicated Usage\",",
            "\"\\\\HOST\\GPU Process Memory(pid_99_luid_0x3_phys_0)\\Dedicated Usage\"\n",
            "\"time\",\"1024.000000\",\"2048.000000\",\"8192.000000\"\n",
        );
        let process_ids = HashSet::from([41, 42]);
        assert_eq!(
            parse_typeperf_process_gpu_memory(output, &process_ids),
            Some(3072)
        );
    }

    #[test]
    fn reports_zero_when_the_application_has_no_gpu_allocation() {
        let output = concat!(
            "\"(PDH-CSV 4.0)\",",
            "\"\\\\HOST\\GPU Process Memory(pid_99_luid_0x3_phys_0)\\Dedicated Usage\"\n",
            "\"time\",\"8192.000000\"\n",
        );
        assert_eq!(
            parse_typeperf_process_gpu_memory(output, &HashSet::from([41])),
            Some(0)
        );
    }
}
