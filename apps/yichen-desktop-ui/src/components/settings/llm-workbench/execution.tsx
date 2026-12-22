import type { LlmWorkbenchSettingsDraft } from "./control-draft.js";

export type WorkbenchControlFieldsProps = Readonly<{
  draft: LlmWorkbenchSettingsDraft;
  saving: boolean;
  onUpdate: (patch: Partial<LlmWorkbenchSettingsDraft>) => void;
}>;

// Mirror the ranges validated by WorkbenchV2Settings.
const CAPACITY_FIELDS = [
  { key: "activeMainSlots", label: "同时运行的主智能体上限", min: 1, max: 1_000_000, boundary: "工作台运行时重建后生效" },
  { key: "childSlotsPerMain", label: "每个主智能体同时运行的子任务上限", min: 0, max: 1_000_000, boundary: "从新任务开始生效。启动子任务还需要获准使用的模型。" },
  { key: "compressionTargetTokens", label: "标准任务上下文上限（Token）", min: 1, max: 256_000, boundary: "最多 256,000 Token。从新任务开始生效，不影响对话或模型输出长度。" },
] as const;

function validCapacityValue(value: number, min: number, max: number): boolean {
  return Number.isSafeInteger(value) && value >= min && value <= max;
}

export function validExecutionCapacity(draft: LlmWorkbenchSettingsDraft): boolean {
  return CAPACITY_FIELDS.every(({ key, min, max }) => validCapacityValue(draft[key], min, max));
}

export function ExecutionSection({ draft, saving, onUpdate }: WorkbenchControlFieldsProps) {
  return (
    <div className="llm-settings__sections">
      <section className="settings-group llm-settings__section">
        <header><h3>任务容量与上下文</h3></header>
        <div className="settings-field-grid llm-settings__form-grid">
          {CAPACITY_FIELDS.map(({ key, label, min, max, boundary }) => {
            const value = draft[key];
            const valid = validCapacityValue(value, min, max);
            return (
              <label className="settings-field llm-settings__field" key={key}>
                <span>{label}</span>
                <input
                  type="number"
                  min={min}
                  max={max}
                  value={Number.isFinite(value) ? value : ""}
                  disabled={saving}
                  aria-invalid={valid ? undefined : true}
                  onChange={(event) => onUpdate({ [key]: event.currentTarget.valueAsNumber })}
                />
                {valid ? <small>{boundary}</small> : <small className="llm-settings__warning">
                  请输入 {min} 到 {max.toLocaleString("zh-CN")} 的整数。
                </small>}
              </label>
            );
          })}
        </div>
      </section>
    </div>
  );
}
