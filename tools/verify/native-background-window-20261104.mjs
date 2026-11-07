export const BACKGROUND_ARGUMENTS = Object.freeze(["--background"]);
const code = (value) => typeof value === "string" && /^[a-z][a-z0-9_.-]{0,159}$/.test(value) ? value : null;

export async function requireHiddenMainWindow(peer, report, phase, {
  persist = async () => {}, onVisible, timeoutMs = 10_000,
} = {}) {
  if (!["cdp_ready", "identity_confirmed"].includes(phase) || !Number.isInteger(timeoutMs) || timeoutMs < 1 || timeoutMs > 10_000)
    throw new Error("native_background.observation_arguments_invalid");
  const row = { phase, command: "plugin:window|is_visible", window_label: "main", readonly: true,
    started_at_utc: new Date().toISOString(), outcome: "unknown" };
  (report.background_window_observations ??= []).push(row);
  let timer, timedOut = false;
  const query = Promise.resolve().then(() => peer.page.evaluate(async () => {
    try {
      return { kind: "observed", visible: await window.__TAURI_INTERNALS__.invoke("plugin:window|is_visible", { label: "main" }) };
    } catch (error) {
      const value = typeof error === "string" ? error : error?.message;
      return { kind: "rejected", code: typeof value === "string" && /^[a-z][a-z0-9_.-]{0,159}$/.test(value) ? value : null };
    }
  }));
  // A read timeout is not cancellation; retain a late boolean without replaying the IPC or any exit.
  const observed = query.then((reply) => {
    if (timedOut) {
      row.late_result = { kind: reply?.kind === "observed" && typeof reply.visible === "boolean" ? "observed" : "unconfirmed",
        ...(typeof reply?.visible === "boolean" ? { visible: reply.visible } : {}) };
      Promise.resolve(persist()).catch(() => { row.observation_persist_failed = true; });
    }
    return reply;
  }, (error) => {
    if (timedOut) {
      row.late_result = { kind: "transport_unknown" };
      Promise.resolve(persist()).catch(() => { row.observation_persist_failed = true; });
    }
    throw error;
  });
  try {
    let reply;
    try {
      reply = await Promise.race([observed, new Promise((_, reject) => {
        timer = setTimeout(() => { timedOut = true; reject(new Error("native_background.visibility_timeout_unknown")); }, timeoutMs);
      })]);
    } catch (error) {
      throw new Error(timedOut ? "native_background.visibility_timeout_unknown" : "native_background.visibility_transport_unknown");
    }
    clearTimeout(timer);
    if (reply?.kind === "rejected") {
      row.outcome = "rejected"; row.native_code = code(reply.code);
      throw new Error("native_background.visibility_rejected");
    }
    if (reply?.kind !== "observed" || typeof reply.visible !== "boolean") throw new Error("native_background.visibility_reply_invalid");
    row.outcome = "observed"; row.visible = reply.visible;
    if (reply.visible) {
      row.code = "native_background.main_window_visible";
      await persist();
      if (typeof onVisible === "function") {
        row.normal_owned_exit = { attempted: true, outcome: "unknown" };
        try { await onVisible(); row.normal_owned_exit.outcome = "completed"; }
        catch (error) { row.normal_owned_exit.code = code(error?.message) ?? "native_background.normal_owned_exit_failed_or_unknown"; }
      }
      throw new Error(row.code);
    }
    return row;
  } catch (error) {
    row.code ??= code(error?.message) ?? "native_background.visibility_unconfirmed";
    throw error;
  } finally {
    clearTimeout(timer); row.finished_at_utc = new Date().toISOString(); await persist();
  }
}
