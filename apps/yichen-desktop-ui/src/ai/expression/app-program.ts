export const appRuntime = "yc-app-1";

const maxVariables = 12;
const maxControls = 12;
const maxAssignments = 6;
const maxNodes = 192;
const maxDepth = 8;
const maxMagnitude = 1_000_000_000;
const sliderScale = 1_000_000;

type Data = Readonly<Record<string, unknown>>;
type Value = number | boolean | string;
type Kind = "number" | "boolean" | "string";
export type AppValues = readonly Value[];
type Expression = Readonly<{
  kind: Kind;
  read: (values: AppValues) => Value | null;
}>;
type Variable = Readonly<{ index: number; kind: Kind }>;
type Field = Readonly<{ variable: number; label: string }>;
type Input =
  | (Field &
      Readonly<{ type: "slider"; min: number; max: number; step: number }>)
  | (Field & Readonly<{ type: "checkbox" }>)
  | (Field & Readonly<{ type: "choice"; options: readonly string[] }>);
export type AppControl =
  | Input
  | Readonly<{
      type: "button";
      label: string;
      when: Expression | null;
      assignments: readonly Readonly<{ index: number; value: Expression }>[];
    }>
  | Readonly<{ type: "output"; label: string; value: Expression }>;
type Program = Readonly<{
  initial: AppValues;
  controls: readonly AppControl[];
  domains: ReadonlyMap<number, Input>;
}>;

function record(value: unknown): value is Data {
  return (
    value !== null &&
    typeof value === "object" &&
    Object.getPrototypeOf(value) === Object.prototype
  );
}

function keys(value: Data, ...allowed: string[]) {
  return Object.keys(value).every((key) => allowed.includes(key));
}

function boundedNumber(value: unknown): value is number {
  return (
    typeof value === "number" &&
    Number.isFinite(value) &&
    Math.abs(value) <= maxMagnitude
  );
}

function text(value: unknown, max: number) {
  return typeof value === "string" && value.length <= max && value.trim()
    ? value.trim()
    : null;
}

export function appPreview(input: Data) {
  return text(input.preview, 480);
}

function literal(value: unknown): value is Value {
  return (
    boundedNumber(value) ||
    typeof value === "boolean" ||
    (typeof value === "string" && value.length <= 128)
  );
}

function fixed(value: unknown) {
  if (!boundedNumber(value)) return null;
  const scaled = Math.round(value * sliderScale);
  return scaled / sliderScale === value ? scaled : null;
}

function numeric(op: string, a: number, b: number): Value | null {
  let result: number;
  switch (op) {
    case "lt":
      return a < b;
    case "le":
      return a <= b;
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
      result = a / b;
      break;
    case "min":
      result = Math.min(a, b);
      break;
    case "max":
      result = Math.max(a, b);
      break;
    default:
      return null;
  }
  return boundedNumber(result) ? result : null;
}

function parseExpression(
  value: unknown,
  variables: ReadonlyMap<string, Variable>,
  budget: { nodes: number },
  depth = 0,
): Expression | null {
  if (depth > maxDepth || --budget.nodes < 0) return null;
  if (literal(value)) return { kind: typeof value as Kind, read: () => value };
  if (!Array.isArray(value)) return null;
  const op: unknown = value[0];
  if (op === "var" && value.length === 2 && typeof value[1] === "string") {
    const variable = variables.get(value[1]);
    return variable
      ? {
          kind: variable.kind,
          read: (values) => values[variable.index] ?? null,
        }
      : null;
  }
  const child = (index: number) =>
    parseExpression(value[index], variables, budget, depth + 1);
  if (op === "not" && value.length === 2) {
    const condition = child(1);
    return condition?.kind === "boolean"
      ? {
          kind: "boolean",
          read: (values) => {
            const flag = condition.read(values);
            return flag === null ? null : !flag;
          },
        }
      : null;
  }
  if (op === "if" && value.length === 4) {
    const condition = child(1),
      yes = child(2),
      no = child(3);
    return condition?.kind === "boolean" && yes && no?.kind === yes.kind
      ? {
          kind: yes.kind,
          read: (values) => {
            const flag = condition.read(values);
            return flag === null ? null : (flag ? yes : no).read(values);
          },
        }
      : null;
  }
  if (
    value.length !== 3 ||
    typeof op !== "string" ||
    !["add", "sub", "mul", "div", "min", "max", "eq", "lt", "le"].includes(op)
  )
    return null;
  const lhs = child(1),
    rhs = child(2);
  if (!lhs || lhs.kind !== rhs?.kind || (op !== "eq" && lhs.kind !== "number"))
    return null;
  return {
    kind: op === "eq" || op === "lt" || op === "le" ? "boolean" : "number",
    read: (values) => {
      const a = lhs.read(values),
        b = rhs.read(values);
      if (a === null || b === null) return null;
      if (op === "eq") return a === b;
      return typeof a === "number" && typeof b === "number"
        ? numeric(op, a, b)
        : null;
    },
  };
}

function sliderValue(
  control: Extract<Input, { type: "slider" }>,
  value: unknown,
) {
  const number = fixed(value);
  return (
    number !== null &&
    number >= control.min &&
    number <= control.max &&
    (number - control.min) % control.step === 0
  );
}

function inputValue(control: Input, value: Value) {
  switch (control.type) {
    case "slider":
      return sliderValue(control, value);
    case "checkbox":
      return typeof value === "boolean";
    case "choice":
      return typeof value === "string" && control.options.includes(value);
  }
}

export function parseAppProgram(input: Data): Program | null {
  if (
    !keys(
      input,
      "type",
      "version",
      "runtime",
      "title",
      "preview",
      "state",
      "controls",
    ) ||
    input.type !== "app" ||
    (input.version !== undefined && input.version !== 1) ||
    input.runtime !== appRuntime ||
    !appPreview(input) ||
    !record(input.state) ||
    !Array.isArray(input.controls) ||
    input.controls.length < 1 ||
    input.controls.length > maxControls
  )
    return null;
  const entries = Object.entries(input.state);
  if (entries.length > maxVariables) return null;
  const variables = new Map<string, Variable>();
  const initial: Value[] = [];
  for (const [name, value] of entries) {
    if (!/^[a-zA-Z][a-zA-Z0-9_-]{0,31}$/u.test(name) || !literal(value))
      return null;
    variables.set(name, { index: initial.length, kind: typeof value as Kind });
    initial.push(value);
  }
  const budget = { nodes: maxNodes };
  const read = (value: unknown) => parseExpression(value, variables, budget);
  const controls: AppControl[] = [];
  const domains = new Map<number, Input>();
  for (const item of input.controls as unknown[]) {
    if (!record(item)) return null;
    const label = text(item.label, 96);
    if (!label) return null;
    if (item.type === "output" && keys(item, "type", "label", "value")) {
      const value = read(item.value);
      if (!value) return null;
      controls.push({ type: "output", label, value });
      continue;
    }
    if (
      item.type === "button" &&
      keys(item, "type", "label", "set", "when") &&
      record(item.set)
    ) {
      const changes = Object.entries(item.set);
      if (changes.length === 0 || changes.length > maxAssignments) return null;
      const assignments = [];
      const when = item.when === undefined ? null : read(item.when);
      if (item.when !== undefined && when?.kind !== "boolean") return null;
      for (const [name, change] of changes) {
        const variable = variables.get(name),
          value = read(change);
        if (!variable || !value || variable.kind !== value.kind) return null;
        assignments.push({ index: variable.index, value });
      }
      controls.push({ type: "button", label, when, assignments });
      continue;
    }
    const field =
      typeof item.var === "string" ? variables.get(item.var) : undefined;
    if (!field || domains.has(field.index)) return null;
    const variable = field.index;
    let control: Input;
    if (
      item.type === "slider" &&
      field.kind === "number" &&
      keys(item, "type", "label", "var", "min", "max", "step")
    ) {
      const min = fixed(item.min),
        max = fixed(item.max),
        step = fixed(item.step === undefined ? 1 : item.step);
      if (
        min === null ||
        max === null ||
        step === null ||
        min >= max ||
        step <= 0 ||
        (max - min) % step !== 0
      )
        return null;
      control = { type: "slider", label, variable, min, max, step };
    } else if (
      item.type === "checkbox" &&
      field.kind === "boolean" &&
      keys(item, "type", "label", "var")
    ) {
      control = { type: "checkbox", label, variable };
    } else if (
      item.type === "choice" &&
      field.kind === "string" &&
      keys(item, "type", "label", "var", "options") &&
      Array.isArray(item.options) &&
      item.options.length >= 2 &&
      item.options.length <= 8
    ) {
      const options: string[] = [];
      for (const option of item.options as unknown[]) {
        const name = text(option, 64);
        if (!name || options.includes(name)) return null;
        options.push(name);
      }
      control = { type: "choice", label, variable, options };
    } else return null;
    const value = initial[variable];
    if (value === undefined || !inputValue(control, value)) return null;
    domains.set(variable, control);
    controls.push(control);
  }
  return { initial, controls, domains };
}

export const sliderNumber = (value: number) => value / sliderScale;

export function startApp(program: Program): AppValues {
  return program.initial.slice();
}

export function canRunAppAction(
  control: Extract<AppControl, { type: "button" }>,
  values: AppValues,
) {
  return control.when === null || control.when.read(values) === true;
}

// One local gesture can only update its own state. Every assignment sees the same prior frame.
export function stepApp(
  program: Program,
  values: AppValues,
  position: number,
  changed?: Value,
): AppValues | null {
  const control = program.controls[position];
  if (!control || control.type === "output") return values;
  if (control.type === "button") {
    if (changed !== undefined || !canRunAppAction(control, values))
      return values;
    const next = values.slice();
    for (const { index, value } of control.assignments) {
      const result = value.read(values);
      const domain = program.domains.get(index);
      if (
        result === null ||
        (domain !== undefined && !inputValue(domain, result))
      )
        return null;
      next[index] = result;
    }
    return next;
  }
  if (
    changed === undefined ||
    !inputValue(control, changed) ||
    values[control.variable] === changed
  )
    return values;
  const next = values.slice();
  next[control.variable] = changed;
  return next;
}
