import { Check, RotateCcw, Search, X } from "lucide-react";
import { useId, useRef, useState } from "react";
import type { ExpressionEntry } from "./entry.js";
import "./widgets.css";

type Data = Readonly<Record<string, unknown>>;

function record(value: unknown): value is Data {
  if (value === null || typeof value !== "object") return false;
  const prototype = Object.getPrototypeOf(value);
  return prototype === Object.prototype || prototype === null;
}

function label(value: unknown, max = 96): string | null {
  return typeof value === "string" && value.length <= max && value.trim()
    ? value.trim()
    : null;
}

function list<T>(
  value: unknown,
  min: number,
  max: number,
  parse: (item: unknown, position: number) => T | null,
): T[] | null {
  if (!Array.isArray(value) || value.length < min || value.length > max)
    return null;
  const result: T[] = [];
  for (const [position, item] of value.entries()) {
    const parsed = parse(item, position);
    if (parsed === null) return null;
    result.push(parsed);
  }
  return result;
}

function integer(value: unknown, min: number, max: number): value is number {
  return (
    typeof value === "number" &&
    Number.isInteger(value) &&
    value >= min &&
    value <= max
  );
}

function finite(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value);
}

const idPattern = /^[a-zA-Z][a-zA-Z0-9_-]{0,31}$/u;
function identifier(value: unknown): value is string {
  return typeof value === "string" && idPattern.test(value);
}

// Up to six decimal places. The input count and magnitude keep totals and differences in safe integers.
const scale = 1_000_000;
function fixed(value: unknown): number | null {
  return finite(value) &&
    Math.abs(value) <= 100_000_000 &&
    Number(value.toFixed(6)) === value
    ? Math.round(value * scale)
    : null;
}

type BoundedValue = Readonly<{
  name: string;
  initial: number;
  min: number;
  max: number;
}>;

function boundedValue(
  name: unknown,
  initial: unknown,
  lower: unknown,
  upper: unknown,
): BoundedValue | null {
  const nameText = label(name);
  const start = fixed(initial);
  const min = fixed(lower);
  const max = fixed(upper);
  if (
    !nameText ||
    start === null ||
    min === null ||
    max === null ||
    start < min ||
    start > max
  )
    return null;
  return { name: nameText, initial: start, min, max };
}

function resetButton(onClick: () => void) {
  return (
    <button
      type="button"
      className="yc-widget__icon"
      aria-label="重置"
      title="重置"
      onClick={onClick}
    >
      <RotateCcw size={15} aria-hidden="true" />
    </button>
  );
}

function amount(value: number, unit: string): string {
  return unit ? `${value / scale} ${unit}` : String(value / scale);
}

function targetText(total: number, target: number, unit: string): string {
  const delta = total - target;
  return `目标 ${amount(target, unit)} · ${delta === 0 ? "已达目标" : `${delta < 0 ? "还差" : "超出"} ${amount(Math.abs(delta), unit)}`}`;
}

function Sum({
  inputs,
  target,
  unit,
}: {
  inputs: readonly BoundedValue[];
  target: number | null;
  unit: string;
}) {
  const inputPrefix = useId();
  const initialDrafts = () => inputs.map((input) => amount(input.initial, ""));
  const [drafts, setDrafts] = useState(initialDrafts);
  const values = inputs.map((input, index) => {
    const draft = drafts[index];
    const next = draft ? fixed(Number(draft)) : null;
    return next !== null && next >= input.min && next <= input.max
      ? next
      : null;
  });
  const validValues = values.filter((value) => value !== null);
  const total =
    validValues.length === inputs.length
      ? validValues.reduce((sum, value) => sum + value, 0)
      : null;
  return (
    <div className="yc-widget yc-widget--sum">
      <div className="yc-widget__controls">
        {inputs.map((input, index) => {
          const id = `${inputPrefix}-${index}`;
          const invalid = values[index] === null;
          return (
            <div className="yc-widget__field" key={input.name}>
              <label htmlFor={id}>{input.name}</label>
              <input
                id={id}
                type="number"
                step="any"
                min={input.min / scale}
                max={input.max / scale}
                readOnly={input.min === input.max}
                value={drafts[index] ?? ""}
                aria-invalid={invalid}
                aria-describedby={invalid ? `${id}-error` : undefined}
                onInput={(event) => {
                  const next = event.currentTarget.value;
                  setDrafts((current) =>
                    current.map((value, position) =>
                      position === index ? next : value,
                    ),
                  );
                }}
              />
              {invalid && (
                <span id={`${id}-error`} className="yc-widget__error">
                  {amount(input.min, "")} 至 {amount(input.max, "")}
                  ，最多六位小数
                </span>
              )}
            </div>
          );
        })}
      </div>
      <div className="yc-widget__result">
        <output aria-live="polite">
          <strong>
            合计 {total === null ? "未计算" : amount(total, unit)}
          </strong>
          {total !== null && target !== null && (
            <span>{targetText(total, target, unit)}</span>
          )}
        </output>
        {resetButton(() => setDrafts(initialDrafts()))}
      </div>
    </div>
  );
}

const sum: ExpressionEntry = {
  type: "sum",
  example: {
    type: "sum",
    inputs: [
      ["政治", 75, 0, 100],
      ["英语", 55, 0, 100],
      ["教育学311", 240, 0, 300],
    ],
    target: 370,
    unit: "分",
  },
  parse(input) {
    const inputs = list(input.inputs, 1, 12, (item) =>
      Array.isArray(item) && item.length === 4
        ? boundedValue(item[0], item[1], item[2], item[3])
        : null,
    );
    const target = fixed(input.target);
    const unit = input.unit === undefined ? "" : label(input.unit, 20);
    if (
      !inputs ||
      new Set(inputs.map((item) => item.name)).size !== inputs.length ||
      unit === null ||
      (input.target !== undefined && target === null)
    )
      return null;
    const total = inputs.reduce((acc, item) => acc + item.initial, 0);
    const summary = [
      ...inputs.map((item) => `${item.name}：${amount(item.initial, unit)}`),
      `合计 ${amount(total, unit)}`,
      ...(target === null ? [] : [targetText(total, target, unit)]),
    ].join("\n");
    return {
      summary,
      render: () => <Sum inputs={inputs} target={target} unit={unit} />,
    };
  },
};

type QuizData = Readonly<{
  question: string;
  options: readonly string[];
  answer: number | null;
  explanation: string | null;
}>;

function Quiz({ question, options, answer, explanation }: QuizData) {
  const radioName = useId();
  const [selection, setSelection] = useState<number | null>(null);
  const [checked, setChecked] = useState(false);
  return (
    <div className="yc-widget yc-widget--quiz">
      <fieldset className="yc-widget__options">
        <legend>{question}</legend>
        {options.map((option, index) => (
          <label key={option}>
            <input
              type="radio"
              name={radioName}
              checked={selection === index}
              onChange={() => {
                setSelection(index);
                setChecked(false);
              }}
            />
            <span>{option}</span>
          </label>
        ))}
      </fieldset>
      <div className="yc-widget__actions">
        {answer !== null && (
          <button
            type="button"
            className="yc-widget__command"
            disabled={selection === null || checked}
            onClick={() => setChecked(true)}
          >
            <Check size={15} aria-hidden="true" />
            核对
          </button>
        )}
        {resetButton(() => {
          setSelection(null);
          setChecked(false);
        })}
      </div>
      <div className="yc-widget__feedback" aria-live="polite">
        {checked &&
          (selection === answer ? (
            <>
              <strong>符合预设答案</strong>
              {explanation && <div>{explanation}</div>}
            </>
          ) : (
            <strong>与预设答案不符</strong>
          ))}
      </div>
    </div>
  );
}

const quiz: ExpressionEntry = {
  type: "quiz",
  example: {
    type: "quiz",
    question: "2 + 2 等于多少？",
    options: ["3", "4", "5"],
    answer: 1,
    explanation: "两个 2 相加得到 4。",
  },
  parse(input) {
    const question = label(input.question, 360);
    const options = list(input.options, 2, 8, (item) => label(item, 240));
    if (!question || !options || new Set(options).size !== options.length)
      return null;
    const answer = integer(input.answer, 0, options.length - 1)
      ? input.answer
      : null;
    const explanation = label(input.explanation, 800);
    if (
      (input.answer !== undefined && answer === null) ||
      (input.explanation !== undefined && (!explanation || answer === null))
    )
      return null;
    return {
      summary: [question, ...options].join("\n"),
      render: () => <Quiz {...{ question, options, answer, explanation }} />,
    };
  },
};

type Slider = BoundedValue & Readonly<{ id: string; step: number }>;
type UnaryOp = "abs" | "neg";
type BinaryOp = "add" | "sub" | "mul" | "div" | "min" | "max";
type Operand =
  | number
  | Readonly<{ op: "var"; id: string }>
  | Readonly<{ op: UnaryOp; arg: Operand }>
  | Readonly<{ op: BinaryOp; lhs: Operand; rhs: Operand }>;
type ExperimentView =
  | Readonly<{
      type: "number";
      key: string;
      name: string;
      value: Operand;
      unit: string;
    }>
  | Readonly<{
      type: "dots";
      key: string;
      rows: number;
      columns: number;
      rowGap: Operand;
      columnGap: Operand;
    }>;

function parseSlider(value: unknown): Slider | null {
  if (
    !Array.isArray(value) ||
    value.length < 5 ||
    value.length > 6 ||
    !identifier(value[0])
  )
    return null;
  const bound = boundedValue(value[1], value[2], value[3], value[4]);
  const step = value.length === 5 ? scale : fixed(value[5]);
  if (
    !bound ||
    step === null ||
    step <= 0 ||
    bound.min === bound.max ||
    (bound.max - bound.min) % step !== 0 ||
    (bound.initial - bound.min) % step !== 0
  )
    return null;
  return { ...bound, id: value[0], step };
}

function parseOperand(
  value: unknown,
  ids: ReadonlySet<string>,
  budget: { remaining: number },
  depth = 0,
): Operand | null {
  if (depth > 8 || --budget.remaining < 0) return null;
  if (finite(value)) return value;
  if (!Array.isArray(value)) return null;
  const op: unknown = value[0];
  if (
    op === "var" &&
    value.length === 2 &&
    identifier(value[1]) &&
    ids.has(value[1])
  )
    return { op, id: value[1] };
  if ((op === "abs" || op === "neg") && value.length === 2) {
    const arg = parseOperand(value[1], ids, budget, depth + 1);
    return arg === null ? null : { op, arg };
  }
  if (
    (op === "add" ||
      op === "sub" ||
      op === "mul" ||
      op === "div" ||
      op === "min" ||
      op === "max") &&
    value.length === 3
  ) {
    const lhs = parseOperand(value[1], ids, budget, depth + 1);
    const rhs = parseOperand(value[2], ids, budget, depth + 1);
    return lhs === null || rhs === null ? null : { op, lhs, rhs };
  }
  return null;
}

function evaluate(
  operand: Operand,
  values: ReadonlyMap<string, number>,
): number | null {
  if (typeof operand === "number") return operand;
  if (operand.op === "var") {
    const value = values.get(operand.id);
    return value === undefined ? null : value / scale;
  }
  if ("arg" in operand) {
    const value = evaluate(operand.arg, values);
    return value === null
      ? null
      : operand.op === "abs"
        ? Math.abs(value)
        : -value;
  }
  const a = evaluate(operand.lhs, values);
  const b = evaluate(operand.rhs, values);
  if (a === null || b === null) return null;
  let result: number;
  switch (operand.op) {
    case "add":
      result = a + b;
      break;
    case "sub":
      result = a - b;
      break;
    case "mul":
      result = a * b;
      break;
    case "div":
      if (b === 0) return null;
      result = a / b;
      break;
    case "min":
      result = Math.min(a, b);
      break;
    case "max":
      result = Math.max(a, b);
      break;
  }
  return Number.isFinite(result) ? result : null;
}

function calculatedText(value: number | null, unit = ""): string {
  if (value === null) return "未定义";
  const shown = String(Number(value.toPrecision(12)));
  return unit ? `${shown} ${unit}` : shown;
}

function parseView(
  value: unknown,
  ids: ReadonlySet<string>,
  budget: { remaining: number },
  position: number,
): ExperimentView | null {
  if (!record(value)) return null;
  if (value.type === "number") {
    const name = label(value.label);
    const operand = parseOperand(value.value, ids, budget);
    const unit = value.unit === undefined ? "" : label(value.unit, 20);
    return !name || operand === null || unit === null
      ? null
      : {
          type: "number",
          key: `number-${position}`,
          name,
          value: operand,
          unit,
        };
  }
  if (
    value.type === "dots" &&
    integer(value.rows, 1, 12) &&
    integer(value.columns, 1, 12)
  ) {
    const rowGap = parseOperand(value.rowGap, ids, budget);
    const columnGap = parseOperand(value.columnGap, ids, budget);
    return rowGap === null || columnGap === null
      ? null
      : {
          type: "dots",
          key: `dots-${position}`,
          rows: value.rows,
          columns: value.columns,
          rowGap,
          columnGap,
        };
  }
  return null;
}

const minGap = 8;
const maxGap = 64;
function gap(value: number | null): value is number {
  return value !== null && value >= minGap && value <= maxGap;
}

function dotText(
  rows: number,
  columns: number,
  rowGap: number | null,
  columnGap: number | null,
) {
  return `${rows} 行 ${columns} 列，行距 ${calculatedText(rowGap)}，列距 ${calculatedText(columnGap)}`;
}

function Dots({
  rows,
  columns,
  rowGap,
  columnGap,
}: {
  rows: number;
  columns: number;
  rowGap: number | null;
  columnGap: number | null;
}) {
  // Stay on the same coordinate grid when a slider changes; autoscaling would hide changes in spacing.
  const width = 24 + Math.max(2, columns - 1) * maxGap;
  const height = 24 + Math.max(2, rows - 1) * maxGap;
  const valid = gap(rowGap) && gap(columnGap);
  return (
    <figure className="yc-widget__dots">
      {valid ? (
        <svg viewBox={`0 0 ${width} ${height}`} aria-hidden="true">
          {Array.from({ length: rows * columns }, (_, index) => {
            const column = index % columns;
            const row = Math.floor(index / columns);
            const x = width / 2 + (column - (columns - 1) / 2) * columnGap;
            const y = height / 2 + (row - (rows - 1) / 2) * rowGap;
            return <circle key={`${column}:${row}`} cx={x} cy={y} r={3.5} />;
          })}
        </svg>
      ) : (
        <div className="yc-widget__error">
          点距超出绘图区间（{minGap} 至 {maxGap}）或未定义
        </div>
      )}
      <figcaption>{dotText(rows, columns, rowGap, columnGap)}</figcaption>
    </figure>
  );
}

function Experiment({
  inputs,
  views,
}: {
  inputs: readonly Slider[];
  views: readonly ExperimentView[];
}) {
  const initial = () =>
    new Map(inputs.map((input) => [input.id, input.initial]));
  const [values, setValues] = useState(initial);
  return (
    <div className="yc-widget yc-widget--experiment">
      <div className="yc-widget__controls">
        {inputs.map((input) => {
          const current = values.get(input.id) ?? input.initial;
          return (
            <label className="yc-widget__field" key={input.id}>
              <span>
                {input.name}
                <span className="yc-widget__slider-value" aria-hidden="true">
                  {amount(current, "")}
                </span>
              </span>
              <input
                type="range"
                min={input.min / scale}
                max={input.max / scale}
                step={input.step / scale}
                value={current / scale}
                onInput={(event) => {
                  const next = fixed(event.currentTarget.valueAsNumber);
                  if (
                    next === null ||
                    next < input.min ||
                    next > input.max ||
                    (next - input.min) % input.step !== 0
                  )
                    return;
                  setValues((prior) => new Map(prior).set(input.id, next));
                }}
              />
            </label>
          );
        })}
      </div>
      <div className="yc-widget__views">
        {views.map((view) =>
          view.type === "number" ? (
            <output className="yc-widget__readout" key={view.key}>
              <span>{view.name}</span>
              <strong>
                {calculatedText(evaluate(view.value, values), view.unit)}
              </strong>
            </output>
          ) : (
            <Dots
              key={view.key}
              rows={view.rows}
              columns={view.columns}
              rowGap={evaluate(view.rowGap, values)}
              columnGap={evaluate(view.columnGap, values)}
            />
          ),
        )}
      </div>
      <div className="yc-widget__actions">
        {resetButton(() => setValues(initial()))}
      </div>
    </div>
  );
}

const experiment: ExpressionEntry = {
  type: "experiment",
  example: {
    type: "experiment",
    inputs: [
      ["row", "行距", 20, 12, 64, 1],
      ["col", "列距", 52, 12, 64, 1],
    ],
    views: [
      {
        type: "dots",
        rows: 4,
        columns: 5,
        rowGap: ["var", "row"],
        columnGap: ["var", "col"],
      },
      {
        type: "number",
        label: "行列间距比",
        value: ["div", ["var", "row"], ["var", "col"]],
      },
    ],
  },
  parse(input) {
    const inputs = list(input.inputs, 1, 8, parseSlider);
    if (!inputs) return null;
    const ids = new Set(inputs.map((item) => item.id));
    if (ids.size !== inputs.length) return null;
    const budget = { remaining: 160 };
    const views = list(input.views, 1, 6, (view, position) =>
      parseView(view, ids, budget, position),
    );
    if (!views) return null;
    const defaults = new Map(inputs.map((item) => [item.id, item.initial]));
    const summary = [
      ...inputs.map((item) => `${item.name}：${amount(item.initial, "")}`),
      ...views.map((view) =>
        view.type === "number"
          ? `${view.name}：${calculatedText(evaluate(view.value, defaults), view.unit)}`
          : dotText(
              view.rows,
              view.columns,
              evaluate(view.rowGap, defaults),
              evaluate(view.columnGap, defaults),
            ),
      ),
    ].join("\n");
    return {
      summary,
      render: () => <Experiment inputs={inputs} views={views} />,
    };
  },
};

type TimelineItem = Readonly<{
  key: string;
  when: string;
  name: string;
  detail: string | null;
}>;
const timeline: ExpressionEntry = {
  type: "timeline",
  example: {
    type: "timeline",
    items: [
      ["1881", "费里法案", "初等教育免费"],
      ["1882", "义务教育"],
    ],
  },
  parse(input) {
    const items = list<TimelineItem>(input.items, 1, 32, (item, position) => {
      if (!Array.isArray(item) || item.length < 2 || item.length > 3)
        return null;
      const when = label(item[0], 48);
      const name = label(item[1], 160);
      const detail = label(item[2], 600);
      return !when || !name || (item.length === 3 && !detail)
        ? null
        : { key: `${position}-${when}`, when, name, detail };
    });
    if (!items) return null;
    return {
      summary: items
        .map(
          ({ when, name, detail }) =>
            `${when} ${name}${detail ? `：${detail}` : ""}`,
        )
        .join("\n"),
      render: () => (
        <ol className="yc-widget yc-widget__timeline">
          {items.map(({ key, when, name, detail }) => (
            <li key={key}>
              <span>{when}</span>
              <div>
                <strong>{name}</strong>
                {detail && <div>{detail}</div>}
              </div>
            </li>
          ))}
        </ol>
      ),
    };
  },
};

type Branch = Readonly<{
  key: string;
  name: string;
  detail: string | null;
  children: readonly Branch[];
}>;

function parseBranch(
  value: unknown,
  budget: { remaining: number },
  depth: number,
  position: number,
): Branch | null {
  if (!record(value) || depth > 6 || --budget.remaining < 0) return null;
  const name = label(value.label, 160);
  const detail = label(value.detail, 480);
  if (!name || (value.detail !== undefined && !detail)) return null;
  const children =
    value.children === undefined
      ? []
      : list(value.children, 0, 24, (item, child) =>
          parseBranch(item, budget, depth + 1, child),
        );
  return children
    ? { key: `${position}-${name}`, name, detail, children }
    : null;
}

function branchSummary(nodes: readonly Branch[], depth = 0): string {
  return nodes
    .map(
      ({ name, detail, children }) =>
        `${"  ".repeat(depth)}- ${name}${detail ? `：${detail}` : ""}` +
        (children.length ? `\n${branchSummary(children, depth + 1)}` : ""),
    )
    .join("\n");
}

function TreeList({
  nodes,
  root = false,
}: {
  nodes: readonly Branch[];
  root?: boolean;
}) {
  return (
    <ul className={root ? "yc-widget yc-widget__tree" : "yc-widget__branches"}>
      {nodes.map(({ key, name, detail, children }) => (
        <li key={key}>
          <span>{name}</span>
          {detail && <div className="yc-widget__muted">{detail}</div>}
          {children.length > 0 && <TreeList nodes={children} />}
        </li>
      ))}
    </ul>
  );
}

const tree: ExpressionEntry = {
  type: "tree",
  example: {
    type: "tree",
    nodes: [
      { label: "学习", children: [{ label: "尝试与错误" }, { label: "顿悟" }] },
    ],
  },
  parse(input) {
    const budget = { remaining: 64 };
    const nodes = list(input.nodes, 1, 24, (item, position) =>
      parseBranch(item, budget, 0, position),
    );
    return nodes
      ? {
          summary: branchSummary(nodes),
          render: () => <TreeList nodes={nodes} root />,
        }
      : null;
  },
};

type GraphNode = Readonly<{ id: string; name: string }>;
type GraphEdge = Readonly<{ from: number; to: number; name: string | null }>;
type Point = Readonly<{ x: number; y: number }>;
type Layout = Readonly<{
  width: number;
  height: number;
  nodeHeight: number;
  points: readonly Point[];
}>;
const nodeWidth = 152;

function graphNodeHeight(nodes: readonly GraphNode[]): number {
  // Reserve room for wrapped labels without resizing the graph on focus or relying on truncated node names.
  const longest = Math.max(...nodes.map(({ name }) => [...name].length));
  return Math.max(44, 10 + Math.ceil(longest / 8) * 17);
}

function ringLayout(count: number, nodeHeight: number): Layout {
  const paddingX = nodeWidth / 2 + 12;
  const paddingY = nodeHeight / 2 + 28;
  if (count === 1)
    return {
      width: paddingX * 2,
      height: paddingY * 2,
      nodeHeight,
      points: [{ x: paddingX, y: paddingY }],
    };
  const radius = Math.ceil(
    Math.max(
      85,
      (Math.hypot(nodeWidth, nodeHeight) + 12) /
        (2 * Math.sin(Math.PI / count)),
    ),
  );
  const cx = radius + paddingX;
  const cy = radius + paddingY;
  return {
    width: cx * 2,
    height: cy * 2,
    nodeHeight,
    points: Array.from({ length: count }, (_, index) => {
      const angle = -Math.PI / 2 + (index * 2 * Math.PI) / count;
      return {
        x: cx + radius * Math.cos(angle),
        y: cy + radius * Math.sin(angle),
      };
    }),
  };
}

function flowLayout(
  count: number,
  edges: readonly GraphEdge[],
  nodeHeight: number,
): Layout {
  const incoming = Array<number>(count).fill(0);
  const ranks = Array<number>(count).fill(0);
  for (const edge of edges) incoming[edge.to] = (incoming[edge.to] ?? 0) + 1;
  const ready = incoming.flatMap((degree, index) => (degree ? [] : [index]));
  for (let index = 0; index < ready.length; index += 1) {
    const from = ready[index];
    if (from === undefined) continue;
    for (const edge of edges)
      if (edge.from === from) {
        ranks[edge.to] = Math.max(ranks[edge.to] ?? 0, (ranks[from] ?? 0) + 1);
        incoming[edge.to] = (incoming[edge.to] ?? 0) - 1;
        if (!incoming[edge.to]) ready.push(edge.to);
      }
  }
  if (ready.length !== count) return ringLayout(count, nodeHeight);
  const layers = Array.from({ length: Math.max(...ranks) + 1 }, (_, rank) =>
    ranks.flatMap((value, node) => (value === rank ? [node] : [])),
  );
  const largest = Math.max(...layers.map((layer) => layer.length));
  const spaceX = nodeWidth + 34;
  const spaceY = nodeHeight + 20;
  const points: Point[] = [];
  layers.forEach((layer, col) => {
    layer.forEach((node, row) => {
      points[node] = {
        x: (col + 0.5) * spaceX,
        y: (row + 0.5 + (largest - layer.length) / 2) * spaceY,
      };
    });
  });
  return {
    width: layers.length * spaceX,
    height: largest * spaceY,
    nodeHeight,
    points,
  };
}

function anchor(from: Point, to: Point, nodeHeight: number): Point {
  const dx = to.x - from.x;
  const dy = to.y - from.y;
  const shrink =
    1 /
    Math.max(
      Math.abs(dx) / (nodeWidth / 2 + 3),
      Math.abs(dy) / (nodeHeight / 2 + 3),
    );
  return { x: from.x + dx * shrink, y: from.y + dy * shrink };
}

function edgePath(
  from: Point,
  to: Point,
  curved: boolean,
  nodeHeight: number,
): string {
  if (from === to) {
    const { x, y } = from;
    const top = y - nodeHeight / 2;
    return `M ${x - 18} ${top - 3} C ${x - 26} ${top - 25} ${x + 26} ${top - 25} ${x + 18} ${top - 3}`;
  }
  const a = anchor(from, to, nodeHeight);
  const b = anchor(to, from, nodeHeight);
  if (!curved) return `M ${a.x} ${a.y} L ${b.x} ${b.y}`;
  const dx = to.x - from.x;
  const dy = to.y - from.y;
  const bend = 18 / Math.hypot(dx, dy);
  return `M ${a.x} ${a.y} Q ${(a.x + b.x) / 2 - dy * bend} ${(a.y + b.y) / 2 + dx * bend} ${b.x} ${b.y}`;
}

function Graph({
  nodes,
  edges,
  layout,
  directed,
}: {
  nodes: readonly GraphNode[];
  edges: readonly GraphEdge[];
  layout: Layout;
  directed: boolean;
}) {
  const arrow = useId();
  return (
    <div className="yc-widget yc-widget--graph">
      <section
        className="yc-widget__scroll"
        aria-label={directed ? "流程图" : "关系图"}
        // biome-ignore lint/a11y/noNoninteractiveTabindex: The graph scrolls by keyboard when its full plane does not fit.
        tabIndex={0}
      >
        <div
          className="yc-widget__plane"
          style={{ inlineSize: layout.width, blockSize: layout.height }}
        >
          <svg width={layout.width} height={layout.height} aria-hidden="true">
            {directed && (
              <defs>
                <marker
                  id={arrow}
                  viewBox="0 0 8 8"
                  refX={7}
                  refY={4}
                  markerWidth={7}
                  markerHeight={7}
                  orient="auto"
                >
                  <path d="M 0 0 L 8 4 L 0 8 Z" className="yc-widget__arrow" />
                </marker>
              </defs>
            )}
            {edges.map(({ from, to }) => {
              const start = layout.points[from];
              const end = layout.points[to];
              return start && end ? (
                <path
                  key={`${from}:${to}`}
                  d={edgePath(
                    start,
                    end,
                    from !== to &&
                      edges.some(
                        (edge) => edge.from === to && edge.to === from,
                      ),
                    layout.nodeHeight,
                  )}
                  className="yc-widget__edge"
                  markerEnd={directed ? `url(#${arrow})` : undefined}
                />
              ) : null;
            })}
          </svg>
          {nodes.map(({ id, name }, index) => {
            const point = layout.points[index];
            return (
              point && (
                <div
                  key={id}
                  className="yc-widget__node"
                  title={name}
                  style={{
                    left: point.x - nodeWidth / 2,
                    top: point.y - layout.nodeHeight / 2,
                    inlineSize: nodeWidth,
                    blockSize: layout.nodeHeight,
                  }}
                >
                  <span>{name}</span>
                </div>
              )
            );
          })}
        </div>
      </section>
      {edges.length > 0 && (
        <ul className="yc-widget__relations" aria-label="关系">
          {edges.map(({ from, to, name }) => (
            <li key={`${from}:${to}`}>
              {nodes[from]?.name} {directed ? "→" : "↔"} {nodes[to]?.name}
              {name && <span> · {name}</span>}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

function graphEntry(
  type: "flow" | "network",
  title: string,
  relation: string,
): ExpressionEntry {
  const directed = type === "flow";
  return {
    type,
    example: {
      type,
      nodes: [
        ["a", "输入"],
        ["b", title],
      ],
      edges: [["a", "b", relation]],
    },
    parse(input) {
      const nodes = list<GraphNode>(input.nodes, 1, 16, (item) => {
        if (!Array.isArray(item) || item.length !== 2 || !identifier(item[0]))
          return null;
        const name = label(item[1]);
        return name ? { id: item[0], name } : null;
      });
      if (!nodes) return null;
      const indexes = new Map(nodes.map(({ id }, index) => [id, index]));
      if (indexes.size !== nodes.length) return null;
      const seen = new Set<string>();
      const edges = list<GraphEdge>(input.edges, 0, 36, (edge) => {
        if (
          !Array.isArray(edge) ||
          edge.length < 2 ||
          edge.length > 3 ||
          !identifier(edge[0]) ||
          !identifier(edge[1])
        )
          return null;
        const from = indexes.get(edge[0]);
        const to = indexes.get(edge[1]);
        const name = label(edge[2], 120);
        if (
          from === undefined ||
          to === undefined ||
          (edge.length === 3 && !name)
        )
          return null;
        const key = directed || from <= to ? `${from}:${to}` : `${to}:${from}`;
        if (seen.has(key)) return null;
        seen.add(key);
        return { from, to, name };
      });
      if (!edges) return null;
      const nodeHeight = graphNodeHeight(nodes);
      const layout = directed
        ? flowLayout(nodes.length, edges, nodeHeight)
        : ringLayout(nodes.length, nodeHeight);
      return {
        summary: [
          ...nodes.map(({ name }) => name),
          ...edges.map(
            ({ from, to, name }) =>
              `${nodes[from]?.name} ${directed ? "→" : "↔"} ${nodes[to]?.name}${name ? `：${name}` : ""}`,
          ),
        ].join("\n"),
        render: () => <Graph {...{ nodes, edges, layout, directed }} />,
      };
    },
  };
}

const columns: ExpressionEntry = {
  type: "columns",
  example: {
    type: "columns",
    columns: [
      ["桑代克", "渐进的尝试与错误"],
      ["苛勒", "重组问题情境后的顿悟"],
    ],
  },
  parse(input) {
    const items = list(input.columns, 2, 4, (item, position) => {
      if (!Array.isArray(item) || item.length !== 2) return null;
      const name = label(item[0], 120);
      const text = label(item[1], 800);
      return name && text ? { key: `${position}-${name}`, name, text } : null;
    });
    if (!items) return null;
    return {
      summary: items.map(({ name, text }) => `${name}：${text}`).join("\n"),
      render: () => (
        <dl className="yc-widget yc-widget__columns">
          {items.map(({ key, name, text }) => (
            <div key={key}>
              <dt>{name}</dt>
              <dd>{text}</dd>
            </div>
          ))}
        </dl>
      ),
    };
  },
};

type Cell = string | number | boolean | null;
type TableData = Readonly<{
  headers: readonly string[];
  rows: readonly (readonly Cell[])[];
}>;

function cell(value: unknown): value is Cell {
  return (
    value === null ||
    typeof value === "boolean" ||
    finite(value) ||
    (typeof value === "string" && value.length <= 400)
  );
}

function cellText(value: Cell) {
  if (value === null) return "空值";
  if (typeof value === "boolean") return value ? "是" : "否";
  return String(value);
}

function tableLine(fields: readonly string[]): string {
  return fields
    .map((field) =>
      /[\r\n\t"]/u.test(field) ? `"${field.replaceAll('"', '""')}"` : field,
    )
    .join("\t");
}

function parseTable(input: Data): TableData | null {
  if (input.values !== undefined) {
    if (
      !record(input.values) ||
      input.columns !== undefined ||
      input.rows !== undefined
    )
      return null;
    const entries = Object.entries(input.values);
    if (entries.length === 0 || entries.length > 120) return null;
    const rows: Cell[][] = [];
    for (const [name, value] of entries) {
      if (!label(name) || !finite(value)) return null;
      rows.push([name, value]);
    }
    return { headers: ["名称", "数值"], rows };
  }
  const headers = list(input.columns, 1, 12, (item) => label(item));
  if (!headers || new Set(headers).size !== headers.length) return null;
  const rows = list<readonly Cell[]>(
    input.rows,
    0,
    Math.min(120, Math.floor(600 / headers.length)),
    (row) => {
      if (
        !Array.isArray(row) ||
        row.length !== headers.length ||
        !row.every(cell)
      )
        return null;
      return [...row];
    },
  );
  return rows ? { headers, rows } : null;
}

function filterText(text: string) {
  return text.normalize("NFKC").toLowerCase();
}

function Table({ headers, rows }: TableData) {
  const searchInput = useRef<HTMLInputElement>(null);
  const [filter, setFilter] = useState("");
  const query = filterText(filter.trim());
  const visible = rows
    .map((row, index) => ({ row, index }))
    .filter(
      ({ row }) =>
        !query ||
        row.some(
          (value) =>
            filterText(cellText(value)).includes(query) ||
            (typeof value === "boolean" && String(value).includes(query)),
        ),
    );
  return (
    <div className="yc-widget yc-widget--table">
      <div className="yc-widget__filter">
        <label>
          <Search size={15} aria-hidden="true" />
          <input
            ref={searchInput}
            type="search"
            maxLength={120}
            value={filter}
            aria-label="筛选表格"
            placeholder="筛选"
            onInput={(event) => setFilter(event.currentTarget.value)}
          />
        </label>
        <button
          type="button"
          className="yc-widget__icon yc-widget__clear"
          aria-label="清除筛选"
          title="清除筛选"
          disabled={!filter}
          onClick={() => {
            setFilter("");
            searchInput.current?.focus();
          }}
        >
          <X size={15} aria-hidden="true" />
        </button>
        <output className="yc-widget__count" aria-live="polite">
          {visible.length} / {rows.length} 行
        </output>
      </div>
      <section
        className="yc-widget__scroll"
        aria-label="数据表格"
        // biome-ignore lint/a11y/noNoninteractiveTabindex: The table must scroll by keyboard at narrow widths.
        tabIndex={0}
      >
        <table className="yc-widget__table">
          <thead>
            <tr>
              {headers.map((value) => (
                <th key={value} scope="col">
                  {value}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {visible.length === 0 ? (
              <tr>
                <td colSpan={headers.length}>
                  {rows.length === 0 ? "暂无数据" : "无匹配行"}
                </td>
              </tr>
            ) : (
              visible.map(({ row, index }) => (
                <tr key={`row-${index}`}>
                  {row.map((value, column) => (
                    <td
                      key={headers[column]}
                      data-value-kind={value === null ? "empty" : typeof value}
                    >
                      {cellText(value)}
                    </td>
                  ))}
                </tr>
              ))
            )}
          </tbody>
        </table>
      </section>
    </div>
  );
}

const table: ExpressionEntry = {
  type: "table",
  example: { type: "table", values: { 甲: 3, 乙: 5 } },
  parse(input) {
    const data = parseTable(input);
    if (!data) return null;
    const summary = [data.headers, ...data.rows.map((row) => row.map(cellText))]
      .map(tableLine)
      .join("\n");
    return { summary, render: () => <Table {...data} /> };
  },
};

export const widgetEntries: readonly ExpressionEntry[] = [
  sum,
  quiz,
  experiment,
  timeline,
  tree,
  graphEntry("flow", "完成", "核准后"),
  graphEntry("network", "输出", "转换"),
  columns,
  table,
];
