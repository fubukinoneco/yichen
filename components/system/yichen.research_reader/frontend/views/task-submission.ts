export function readerTaskSubmissionError(cause: unknown): string {
  const code = cause instanceof Error ? cause.message : "";
  if (code === "reader.task.already_submitting") return "上次提交尚未确认，本次未重复提交。";
  if (code === "reader.task.not_admitted") return "工作台未受理本次提交，草稿和已记录的任务材料仍保留。";
  if (code === "reader.task_owner.pending_limit") return "当前未结清任务已达上限，本次未新建任务。";
  if (code === "reader.task_owner.history_limit") return "当前任务记录已达上限，本次未新建任务。已有材料仍保留。";
  if (code === "reader.task.owner_inactive") return "当前视窗暂不能提交任务，草稿仍保留。";
  if (code === "reader.task.private_tools_unavailable") return "研究工具当前不可用，草稿和已记录的任务材料仍保留。";
  return "本次任务提交未能确认，草稿和已记录的任务材料仍保留；未自动重试，也未确认任务已回滚或释放。";
}

export async function presentReaderTaskSubmission(work: () => Promise<void>, present: (message: string | null) => void): Promise<void> {
  present(null);
  try { await work(); }
  catch (cause) { present(readerTaskSubmissionError(cause)); }
}
