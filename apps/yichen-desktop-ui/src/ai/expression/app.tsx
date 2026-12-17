import { Play, RotateCcw, Square } from "lucide-react";
import { useId, useState } from "react";
import {
  type AppControl,
  type AppValues,
  appPreview,
  appRuntime,
  canRunAppAction,
  parseAppProgram,
  sliderNumber,
  startApp,
  stepApp,
} from "./app-program.js";
import type { ExpressionEntry } from "./entry.js";
import "./app.css";
import "./widgets.css";

type Program = NonNullable<ReturnType<typeof parseAppProgram>>;

function readable(value: number | boolean | string | null) {
  if (value === null) return "未定义";
  if (typeof value === "boolean") return value ? "是" : "否";
  return typeof value === "number"
    ? String(Number(value.toPrecision(12)))
    : value;
}

function Preview({
  text,
  unavailable = false,
}: {
  text: string;
  unavailable?: boolean;
}) {
  return (
    <>
      <p className="yc-application__preview">{text}</p>
      {unavailable && (
        <small className="yc-application__status">仅有静态预览</small>
      )}
    </>
  );
}

function AppRunner({
  preview,
  program,
}: {
  preview: string;
  program: Program;
}) {
  const prefix = useId();
  const [session, setSession] = useState<AppValues | null | "failed">(null);
  const values = session === "failed" ? null : session;
  const running = values !== null;

  function change(position: number, value?: AppValues[number]) {
    setSession((current) =>
      current === null || current === "failed"
        ? current
        : (stepApp(program, current, position, value) ?? "failed"),
    );
  }

  function renderControl(
    control: AppControl,
    position: number,
    values: AppValues,
  ) {
    const id = `${prefix}-${position}`;
    switch (control.type) {
      case "button":
        return (
          <button
            key={id}
            type="button"
            className="yc-widget__command yc-application__action"
            disabled={!canRunAppAction(control, values)}
            onClick={() => change(position)}
          >
            {control.label}
          </button>
        );
      case "output":
        return (
          <div key={id} className="yc-widget__field">
            <label htmlFor={id}>{control.label}</label>
            <output id={id} aria-live="polite">
              {readable(control.value.read(values))}
            </output>
          </div>
        );
      case "slider": {
        const value = Number(values[control.variable]);
        return (
          <div key={id} className="yc-widget__field">
            <span>
              <label htmlFor={id}>{control.label}</label>
              <span className="yc-widget__slider-value" aria-hidden="true">
                {value}
              </span>
            </span>
            <input
              id={id}
              type="range"
              min={sliderNumber(control.min)}
              max={sliderNumber(control.max)}
              step={sliderNumber(control.step)}
              value={value}
              onInput={(event) =>
                change(position, event.currentTarget.valueAsNumber)
              }
            />
          </div>
        );
      }
      case "checkbox":
        return (
          <label key={id} className="yc-application__check">
            <input
              type="checkbox"
              checked={values[control.variable] === true}
              onChange={(event) =>
                change(position, event.currentTarget.checked)
              }
            />
            <span>{control.label}</span>
          </label>
        );
      case "choice":
        return (
          <div key={id} className="yc-widget__field">
            <label htmlFor={id}>{control.label}</label>
            <select
              id={id}
              value={String(values[control.variable])}
              onChange={(event) => change(position, event.currentTarget.value)}
            >
              {control.options.map((option) => (
                <option value={option} key={option}>
                  {option}
                </option>
              ))}
            </select>
          </div>
        );
    }
  }

  return (
    <div className="yc-application yc-widget">
      <Preview text={preview} />
      <div className="yc-application__commands">
        <button
          type="button"
          className="yc-widget__command"
          onClick={() => setSession(running ? null : startApp(program))}
        >
          {running ? (
            <Square size={14} aria-hidden="true" />
          ) : (
            <Play size={14} aria-hidden="true" />
          )}
          {running ? "停止应用" : "运行应用"}
        </button>
        {running && (
          <button
            type="button"
            className="yc-widget__icon"
            title="重置应用"
            aria-label="重置应用"
            onClick={() => setSession(startApp(program))}
          >
            <RotateCcw size={15} aria-hidden="true" />
          </button>
        )}
        {session === "failed" && (
          <small className="yc-application__status" role="status">
            当前操作超出应用范围，已停止
          </small>
        )}
      </div>
      {values !== null && (
        <div className="yc-widget__controls yc-application__controls">
          {program.controls.map((control, position) =>
            renderControl(control, position, values),
          )}
        </div>
      )}
    </div>
  );
}

export const appEntry: ExpressionEntry = {
  type: "app",
  example: {
    type: "app",
    runtime: appRuntime,
    title: "步数实验",
    preview: "改变每次步数，逐步观察累计距离。",
    state: { step: 2, total: 0 },
    controls: [
      { type: "slider", label: "每次步数", var: "step", min: 1, max: 5 },
      {
        type: "button",
        label: "前进一步",
        set: { total: ["add", ["var", "total"], ["var", "step"]] },
      },
      { type: "output", label: "总步数", value: ["var", "total"] },
    ],
  },
  parse(input) {
    const preview = appPreview(input);
    if (!preview) return null;
    const program = parseAppProgram(input);
    return {
      summary: preview,
      render: (context) =>
        program && context?.allowRun ? (
          <AppRunner preview={preview} program={program} />
        ) : (
          <Preview text={preview} unavailable={!program} />
        ),
    };
  },
};
