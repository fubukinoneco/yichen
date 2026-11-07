import { Pause, Play, Square } from "lucide-react";

import type {
  JobControlAction,
  JobRecord,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { effectAttributes } from "../../design/effects.js";

const stateLabels: Readonly<Record<JobRecord["state"], string>> = {
  created: "已创建",
  queued: "排队中",
  running: "运行中",
  pause_requested: "等待暂停",
  paused: "已暂停",
  cancel_requested: "等待取消",
  cancelled: "已取消",
  succeeded: "已完成",
  failed: "失败",
  interrupted: "已中断",
};

function canCancel(state: JobRecord["state"]): boolean {
  return ["queued", "running", "pause_requested", "paused"].includes(state);
}

export function JobRows({ jobs, busyJob, onControl }: Readonly<{
  jobs: ReadonlyArray<JobRecord>;
  busyJob: string | null;
  onControl: (job: JobRecord, action: JobControlAction) => void;
}>) {
  return <div className="job-center__table">
    {jobs.map((job) => (
      <article className="job-row" key={job.job_id}>
        <div className="job-row__identity">
          <strong>{job.job_type}</strong>
          <small>{job.job_id}</small>
        </div>
        <span className={`job-state job-state--${job.state}`}>{stateLabels[job.state]}</span>
        {job.progress.total_units == null || job.progress.total_units <= 0
          ? <progress aria-label={`${job.job_type}进度，总量未知`} />
          : <progress max={job.progress.total_units} value={job.progress.completed_units} aria-label={`${job.job_type}进度`} />}
        <div className="job-row__actions">
          {job.state === "running" ? <button type="button" title="暂停" aria-label="暂停"
            disabled={busyJob === job.job_id} onClick={() => onControl(job, "pause")} {...effectAttributes("press_feedback")}>
            <Pause size={16} />
          </button> : null}
          {job.state === "paused" ? <button type="button" title="继续" aria-label="继续"
            disabled={busyJob === job.job_id} onClick={() => onControl(job, "resume")} {...effectAttributes("press_feedback")}>
            <Play size={16} />
          </button> : null}
          {canCancel(job.state) ? <button type="button" title="取消" aria-label="取消"
            disabled={busyJob === job.job_id} onClick={() => onControl(job, "cancel")} {...effectAttributes("press_feedback")}>
            <Square size={15} />
          </button> : null}
        </div>
      </article>
    ))}
  </div>;
}

