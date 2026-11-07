use std::collections::HashSet;

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
use yichen_contracts::ProcessResourceSummary;

use crate::cluster::{PostgresRuntimeError, PostgresRuntimeErrorKind};

pub struct PostgresResourceSampler {
    system: System,
}

impl Default for PostgresResourceSampler {
    fn default() -> Self {
        Self {
            system: System::new(),
        }
    }
}

impl PostgresResourceSampler {
    pub fn sample(
        &mut self,
        root_process_id: u32,
    ) -> Result<ProcessResourceSummary, PostgresRuntimeError> {
        self.system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing()
                .with_memory()
                .with_cpu()
                .with_disk_usage(),
        );
        let root = Pid::from_u32(root_process_id);
        if self.system.process(root).is_none() {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::ResourceSampleFailed,
            ));
        }

        let mut included = HashSet::from([root]);
        loop {
            let before = included.len();
            for (pid, process) in self.system.processes() {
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

        let mut memory = 0_u64;
        let mut cpu = 0_f64;
        let mut disk_read = 0_u64;
        let mut disk_written = 0_u64;
        for pid in &included {
            let Some(process) = self.system.process(*pid) else {
                continue;
            };
            memory = memory.saturating_add(process.memory());
            cpu += f64::from(process.cpu_usage());
            let disk = process.disk_usage();
            disk_read = disk_read.saturating_add(disk.total_read_bytes);
            disk_written = disk_written.saturating_add(disk.total_written_bytes);
        }
        let cpu_usage_milli_percent = if cpu.is_finite() && cpu >= 0.0 {
            (cpu * 1000.0).round().min(f64::from(u32::MAX)) as u32
        } else {
            0
        };
        let process_count = u32::try_from(included.len()).map_err(|_| {
            PostgresRuntimeError::new(PostgresRuntimeErrorKind::ResourceSampleFailed)
        })?;
        Ok(ProcessResourceSummary {
            process_count,
            resident_memory_bytes: memory,
            cpu_usage_milli_percent,
            disk_read_bytes: disk_read,
            disk_written_bytes: disk_written,
        })
    }
}
