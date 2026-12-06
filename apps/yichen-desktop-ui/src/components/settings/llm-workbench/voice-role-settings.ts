import { useEffect, useRef, useState } from "react";
import { DesktopRuntimeError } from "../../../platform/ipc-client.js";
import { workbenchVoiceRoles, type WorkbenchVoiceDefaultModelRefs, type WorkbenchVoiceModelChoices,
  type WorkbenchVoiceRole, type WorkbenchVoiceSettingsRuntime, type WorkbenchVoiceSettingsSnapshot,
  type WorkbenchVoiceSwitches } from "../../../platform/workbench-voice-settings.js";

const off: WorkbenchVoiceSwitches = { speech_to_text: false, text_to_speech: false };
const unbound: WorkbenchVoiceDefaultModelRefs = { speech_to_text: null, text_to_speech: null };

export type WorkbenchVoiceRoleEditor = Readonly<{
  values: WorkbenchVoiceSwitches;
  defaultModelRefs: WorkbenchVoiceDefaultModelRefs;
  modelChoices: WorkbenchVoiceModelChoices;
  ready: boolean;
  loading: boolean;
  saving: boolean;
  dirty: boolean;
  canSave: boolean;
  message: string | null;
  update: (role: WorkbenchVoiceRole, enabled: boolean) => void;
  updateModel: (role: WorkbenchVoiceRole, ref: string | null | undefined) => void;
  reload: () => void;
  reset: () => void;
  save: () => Promise<boolean>;
}>;

export function useWorkbenchVoiceRoleSettings(
  runtime: WorkbenchVoiceSettingsRuntime | undefined, visible: boolean, refresh: number,
): WorkbenchVoiceRoleEditor | undefined {
  const [snapshot, setSnapshot] = useState<WorkbenchVoiceSettingsSnapshot | null>(null);
  const [switchEdits, setSwitchEdits] = useState<Readonly<Partial<WorkbenchVoiceSwitches>>>({});
  const [modelEdits, setModelEdits] = useState<ReadonlyMap<WorkbenchVoiceRole, string | null | undefined>>(new Map());
  const [loading, setLoading] = useState(false);
  const [saving, setSaving] = useState(false);
  const [message, setMessage] = useState<string | null>(null);
  const [retry, setRetry] = useState(0);
  const flight = useRef(false);
  const generation = useRef(0);
  const reloadRequired = useRef(false);

  const values = { ...(snapshot?.enabled ?? off), ...switchEdits };
  const modelChoices: Partial<Record<WorkbenchVoiceRole, string | null>> = { ...snapshot?.model_overrides };
  for (const [role, ref] of modelEdits) {
    if (ref === undefined) delete modelChoices[role];
    else modelChoices[role] = ref;
  }
  const ready = snapshot !== null && !loading && !saving;
  const dirty = Object.keys(switchEdits).length > 0 || modelEdits.size > 0;
  const canSave = ready && dirty && !reloadRequired.current;
  const dirtyRef = useRef(dirty);
  dirtyRef.current = dirty;
  const handledRetry = useRef(0);

  function reconcile(next: WorkbenchVoiceSettingsSnapshot) {
    setSnapshot(next);
    setSwitchEdits((old) => {
      const reduced = { ...old };
      for (const role of workbenchVoiceRoles) if (reduced[role] === next.enabled[role]) delete reduced[role];
      return reduced;
    });
    setModelEdits((old) => new Map([...old].filter(([role, ref]) => next.model_overrides[role] !== ref)));
  }

  useEffect(() => () => { generation.current += 1; }, []);
  useEffect(() => {
    const explicit = retry !== handledRetry.current;
    // Keep the original compare-and-swap revision until the user deliberately reloads.
    if (runtime === undefined || !visible || flight.current || (!explicit && dirtyRef.current)) return;
    handledRetry.current = retry;
    let current = true;
    setLoading(true);
    void runtime.read().then((next) => {
      if (!current || (!explicit && dirtyRef.current)) return;
      reconcile(next);
      reloadRequired.current = false;
      setMessage(null);
    }, () => {
      if (!current) return;
      reloadRequired.current = true;
      setMessage("暂时无法读取工作台语音设置。");
    }).finally(() => { if (current) setLoading(false); });
    return () => { current = false; setLoading(false); };
  }, [runtime, visible, refresh, retry]);

  async function save() {
    if (runtime === undefined || snapshot === null || !canSave || flight.current) return false;
    const started = generation.current;
    flight.current = true;
    setSaving(true);
    try {
      const next = await runtime.save(snapshot.revision, values, modelChoices);
      if (started !== generation.current) return false;
      if (next.revision !== snapshot.revision + 1 || workbenchVoiceRoles.some((role) =>
        next.enabled[role] !== values[role] || next.model_overrides[role] !== modelChoices[role])) {
        throw new Error("unconfirmed-workbench-voice-settings");
      }
      reconcile(next);
      setMessage(null);
      return true;
    } catch (cause) {
      if (started !== generation.current) return false;
      const code = cause instanceof DesktopRuntimeError ? cause.code : null;
      const modelUnavailable = code === "llm.interactive.voice.settings_model_unavailable";
      reloadRequired.current = !modelUnavailable;
      setMessage(modelUnavailable ? "所选语音模型暂不可用，请重新选择。"
        : code === "llm.interactive.voice.settings_conflict" ? "工作台语音设置已有新版，请重新读取后保存。"
          : "保存结果未确认。请重新读取，修改已保留。");
      return false;
    } finally {
      flight.current = false;
      if (started === generation.current) setSaving(false);
    }
  }

  if (runtime === undefined) return undefined;
  return {
    values, defaultModelRefs: snapshot?.shared_model_refs ?? unbound, modelChoices,
    ready, loading, saving, dirty, canSave, message, save,
    update: (role, enabled) => {
      if (!ready || flight.current || snapshot === null) return;
      setSwitchEdits((old) => {
        const next = { ...old };
        if (enabled === snapshot.enabled[role]) delete next[role];
        else next[role] = enabled;
        return next;
      });
      if (!reloadRequired.current) setMessage(null);
    },
    updateModel: (role, ref) => {
      if (!ready || flight.current || snapshot === null) return;
      setModelEdits((old) => {
        const next = new Map(old);
        if (ref === snapshot.model_overrides[role]) next.delete(role);
        else next.set(role, ref);
        return next;
      });
      if (!reloadRequired.current) setMessage(null);
    },
    reload: () => { if (!flight.current) setRetry((value) => value + 1); },
    reset: () => {
      if (flight.current) return;
      setSwitchEdits({});
      setModelEdits(new Map());
      if (!reloadRequired.current) setMessage(null);
    },
  };
}
