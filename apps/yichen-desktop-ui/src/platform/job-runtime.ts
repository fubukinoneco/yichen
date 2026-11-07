import type {
  JobControlRequest,
  JobListRequest,
  JobListResult,
  JobRecord,
  LlmWorkbenchDefaultRouteSnapshot,
  SystemActivitySnapshot,
  SystemResourceSnapshot,
  YichenCapabilityRegistrySnapshot,
} from "../../../../.tmp/yichen-contracts/index.js";
import type { BeichenLlmRoleStatus } from "./beichen-role-status.js";
import { invokeDesktopCommand } from "./ipc-client.js";

export const jobRuntime = {
  observeList(request: JobListRequest): Promise<JobListResult> {
    return invokeDesktopCommand(
      "job_status_observe_jobs",
      "system_job_status.jobs",
      request,
    );
  },
  observeResources(): Promise<SystemResourceSnapshot> {
    return invokeDesktopCommand(
      "system_job_status_observe_resources",
      "system_job_status.resources",
      {},
    );
  },
  observeBeichen(): Promise<BeichenLlmRoleStatus> {
    return invokeDesktopCommand(
      "system_job_status_observe_beichen",
      "system_job_status.beichen",
      {},
    );
  },
  observeCapabilityRegistry(): Promise<YichenCapabilityRegistrySnapshot> {
    return invokeDesktopCommand(
      "system_job_status_observe_capability_registry",
      "system_job_status.capability_registry",
      {},
    );
  },
  list(request: JobListRequest): Promise<JobListResult> {
    return invokeDesktopCommand("job_list", "job.list", request);
  },
  control(request: JobControlRequest): Promise<JobRecord> {
    return invokeDesktopCommand("job_control", "job.control", request);
  },
  systemResources(): Promise<SystemResourceSnapshot> {
    return invokeDesktopCommand(
      "system_resource_snapshot",
      "system.resource_snapshot",
      {},
    );
  },
  activitySnapshot(): Promise<SystemActivitySnapshot> {
    return invokeDesktopCommand(
      "system_job_status_activity_snapshot",
      "system_job_status.activity_snapshot",
      {},
    );
  },
  workbenchDefaultRoute(): Promise<LlmWorkbenchDefaultRouteSnapshot> {
    return invokeDesktopCommand(
      "system_job_status_workbench_default_route",
      "system_job_status.workbench_default_route",
      {},
    );
  },
};
