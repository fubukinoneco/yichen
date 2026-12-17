import { Pause, Play, RotateCcw, Search, X } from "lucide-react";
import { type CSSProperties, type KeyboardEvent, type ReactNode, useEffect, useRef, useState } from "react";
import type { ExpressionEntry } from "./entry.js";
import { useExpressionMenu } from "./expression-menu.js";
import "./visual.css";

type RecordValue = Readonly<Record<string, unknown>>;
type Pair = readonly [number, number];
const scalarLimit = 1e12;
const coordinateLimit = 8_192;

function record(value: unknown): value is RecordValue {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function numberIn(value: unknown, min = -scalarLimit, max = scalarLimit): value is number {
  return typeof value === "number" && Number.isFinite(value) && value >= min && value <= max;
}

function pair(value: unknown, min?: number, max?: number): Pair | null {
  if (!Array.isArray(value) || value.length !== 2 || !numberIn(value[0], min, max) || !numberIn(value[1], min, max)) return null;
  return [value[0], value[1]];
}

function label(value: unknown, max = 80): value is string {
  return typeof value === "string" && value.length <= max && value.trim() !== "" && !/\p{Cc}/u.test(value);
}

const numberText = (value: number) => String(value);
const compactNumber = (value: number) => value === 0 ? "0" : String(Number(value.toPrecision(4)));
const fraction = (domain: Pair, value: number) => (value - domain[0]) / (domain[1] - domain[0]);
const percent = (value: number) => `${value * 100}%`;
const pointCoord = (value: number) => Number(value.toFixed(3));

const plotW = 480;
const plotH = 210;
type Tick = Readonly<{ at: number; text: string }>;
type PlotValue = Readonly<{ index: number; x: number; y: number; text: string; below: boolean }>;

function extent(values: readonly number[], zero = false, padding = 0.08): Pair {
  let min = Math.min(...values);
  let max = Math.max(...values);
  if (zero) { min = Math.min(0, min); max = Math.max(0, max); }
  if (min === max) {
    const pad = Math.max(Math.abs(min) * 0.1, min === 0 ? 1 : Number.MIN_VALUE);
    return zero && min === 0 ? [0, 1] : [min - pad, max + pad];
  }
  const pad = (max - min) * padding;
  return [zero && min === 0 ? 0 : min - pad, zero && max === 0 ? 0 : max + pad];
}

function ticks(domain: Pair): Tick[] {
  const span = domain[1] - domain[0];
  const magnitude = 10 ** Math.floor(Math.log10(span / 4));
  const spacing = magnitude * ([1, 2, 2.5, 5, 10].find((factor) => magnitude * factor >= span / 4) ?? 10);
  const start = Math.ceil(domain[0] / spacing);
  const stop = Math.floor(domain[1] / spacing);
  const values = spacing > 0 && Number.isSafeInteger(start) && Number.isSafeInteger(stop) && stop - start >= 1 && stop - start <= 5
    ? Array.from({ length: stop - start + 1 }, (_, index) => (start + index) * spacing)
    : Array.from(new Set(Array.from({ length: 3 }, (_, index) => index === 2 ? domain[1] : domain[0] + span * (index / 2))));
  const texts = values.map(compactNumber);
  return values.map((value, index) => ({ at: fraction(domain, value), text: texts.indexOf(texts[index]!) === texts.lastIndexOf(texts[index]!) ? texts[index]! : numberText(value) }));
}

function Plot({ label: name, xTicks, yDomain, xDomain, xName, yName, slotWidth, values, readout, interactive = false, children }: Readonly<{
  label: string; xTicks: readonly Tick[]; yDomain: Pair; xDomain?: Pair; xName?: string; yName?: string;
  slotWidth?: number; values?: readonly PlotValue[]; readout?: ReactNode; interactive?: boolean; children: ReactNode;
}>) {
  const yTicks = ticks(yDomain);
  const y0 = yDomain[0] <= 0 && yDomain[1] >= 0 ? plotH * (1 - fraction(yDomain, 0)) : null;
  const x0 = xDomain && xDomain[0] < 0 && xDomain[1] > 0 ? plotW * fraction(xDomain, 0) : null;
  return <div className="yc-expression-visual__plane" data-plot-frame>
    <div className="yc-expression-visual__plot-head">
      {yName && <span className="yc-expression-visual__y-name" data-plot-label title={yName}>{yName}</span>}
      {readout}
    </div>
    <div className="yc-expression-visual__y-ticks" aria-hidden="true">
      {yTicks.map((tick) => <span key={tick.at} title={tick.text} data-plot-label style={{ top: percent(1 - tick.at) }}>{tick.text}</span>)}
    </div>
    <svg className="yc-expression-visual__plot" viewBox={`0 0 ${plotW} ${plotH}`} preserveAspectRatio="none"
      data-expression-plot role={interactive ? "group" : "img"} aria-label={name}>
      <g className="yc-expression-visual__grid" aria-hidden="true">
        {yTicks.map((tick) => <line key={tick.at} x1="0" x2={plotW} y1={plotH * (1 - tick.at)} y2={plotH * (1 - tick.at)} />)}
        {xDomain && xTicks.map((tick) => <line key={tick.at} x1={plotW * tick.at} x2={plotW * tick.at} y1="0" y2={plotH} />)}
        {y0 !== null && <line className="yc-expression-visual__axis" x1="0" x2={plotW} y1={y0} y2={y0} />}
        {x0 !== null && <line className="yc-expression-visual__axis" x1={x0} x2={x0} y1="0" y2={plotH} />}
      </g>
      {children}
    </svg>
    {values && <div className="yc-expression-visual__values" aria-hidden="true">
      {values.map((value) => <span key={value.index} data-plot-label data-below={value.below}
        style={{ left: percent(value.x), top: percent(value.y), maxInlineSize: percent(slotWidth ?? 0.2) }}>{value.text}</span>)}
    </div>}
    <div className="yc-expression-visual__x-ticks" data-categorical={slotWidth !== undefined} aria-hidden="true">
      {xTicks.map((tick) => <span key={tick.at} title={tick.text} data-plot-label
        data-edge={slotWidth !== undefined ? undefined : tick.at < 0.08 ? "start" : tick.at > 0.92 ? "end" : undefined}
        style={{ left: percent(tick.at), maxInlineSize: slotWidth !== undefined ? percent(slotWidth) : undefined }}>{tick.text}</span>)}
    </div>
    {xName && <span className="yc-expression-visual__x-name" data-plot-label>{xName}</span>}
  </div>;
}

type ChartKind = "bar" | "line" | "pie" | "scatter";
type ChartDatum = Readonly<{ index: number; name: string; x: number; y: number }>;
type ChartRow = ChartDatum & Readonly<{ tone: ChartTone }>;
type ChartSpec = Readonly<{ kind: ChartKind; rows: readonly ChartRow[]; tone: ChartTone; unit: string; xName: string; yName: string }>;
const chartNames = { bar: "柱状图", line: "折线图", pie: "饼图", scatter: "散点图" } as const;
const chartTones = ["teal", "red", "blue", "violet", "amber", "green", "rose", "slate", "indigo", "gold", "jade", "plum"] as const;
type ChartTone = (typeof chartTones)[number];
const namedChartTones = new Map<string, ChartTone>([
  ["青", "teal"], ["青绿", "teal"], ["红", "red"], ["蓝", "blue"], ["紫", "violet"], ["橙", "amber"],
  ["绿", "green"], ["粉", "rose"], ["灰", "slate"], ["靛", "indigo"], ["黄", "gold"], ["翠", "jade"], ["紫红", "plum"],
]);
const limitChartRows = 96;
const limitPieRows = 12;

function chartTone(value: unknown): ChartTone | undefined {
  return chartTones.find((tone) => tone === value);
}

function toneStyle(tone: ChartTone): CSSProperties & Record<"--yc-chart-tone", string> {
  return { "--yc-chart-tone": `var(--yc-chart-${tone})` };
}

function categoryTones(rows: readonly ChartDatum[], overrides: unknown): ReadonlyMap<string, ChartTone> {
  // Resolve by category rather than visible position so filtering and reordering keep the same key.
  const names = [...new Set(rows.map((row) => row.name))].sort();
  const tones = new Map<string, ChartTone>();
  for (const name of names) {
    const short = name.trim().toLowerCase().replace(/[组队类]$/u, "").replace(/色$/u, "");
    const explicit = record(overrides) && Object.hasOwn(overrides, name) ? chartTone(overrides[name]) : undefined;
    const tone = explicit ?? namedChartTones.get(short) ?? chartTone(short);
    if (tone) tones.set(name, tone);
  }
  const reserved = new Set(tones.values());
  const palette = [...chartTones.filter((tone) => !reserved.has(tone)), ...chartTones.filter((tone) => reserved.has(tone))];
  let index = 0;
  for (const name of names) if (!tones.has(name)) tones.set(name, palette[index++ % palette.length]!);
  return tones;
}

function chartSpec(kind: ChartKind, input: RecordValue): ChartSpec | null {
  const { unit, xLabel, yLabel } = input;
  if ((unit !== undefined && !label(unit, 16)) || (xLabel !== undefined && !label(xLabel, 42)) || (yLabel !== undefined && !label(yLabel, 42))) return null;
  const names = { unit: unit ?? "", xName: xLabel ?? (kind === "scatter" ? "x" : ""), yName: yLabel ?? (kind === "scatter" ? "y" : "") };
  const rows: ChartDatum[] = [];
  if (kind === "scatter") {
    if (!Array.isArray(input.points) || input.points.length < 1 || input.points.length > limitChartRows) return null;
    for (const point of input.points) {
      if (!Array.isArray(point) || point.length < 2 || point.length > 3 || !numberIn(point[0]) || !numberIn(point[1]) ||
        (point.length === 3 && !label(point[2]))) return null;
      rows.push({ index: rows.length, name: point.length === 3 ? point[2] as string : `点 ${rows.length + 1}`, x: point[0], y: point[1] });
    }
  } else {
    const values = input.values;
    const entries = Array.isArray(values) ? values : record(values) ? Object.entries(values) : [];
    if (entries.length < 1 || entries.length > (kind === "pie" ? limitPieRows : limitChartRows)) return null;
    for (const entry of entries) {
      if (!Array.isArray(entry) || entry.length !== 2 || !label(entry[0]) || !numberIn(entry[1], kind === "pie" ? 0 : -scalarLimit)) return null;
      rows.push({ index: rows.length, name: entry[0], x: rows.length, y: entry[1] });
    }
    if (kind === "pie" && !rows.some((row) => row.y > 0)) return null;
  }
  const categorical = kind === "bar" || kind === "pie";
  const tone = (!categorical ? chartTone(input.color) : undefined) ?? chartTones[0];
  const tones = categorical ? categoryTones(rows, input.colors) : null;
  return { kind, rows: rows.map((row) => ({ ...row, tone: tones?.get(row.name) ?? tone })), tone, ...names };
}

function rowText(spec: ChartSpec, row: ChartRow): string {
  const value = `${numberText(row.y)}${spec.unit ? ` ${spec.unit}` : ""}`;
  return spec.kind === "scatter" ? `${row.name}：${spec.xName} ${numberText(row.x)}，${spec.yName} ${value}` : `${row.name}：${value}`;
}

function shareText(value: number, total: number): string {
  const share = value / total;
  if (value > 0 && share < 0.001) return "<0.1%";
  if (value < total && share > 0.999) return ">99.9%";
  return `${Number((share * 100).toFixed(1))}%`;
}

function ChartTable({ spec, rows, total, selected }: Readonly<{ spec: ChartSpec; rows: readonly ChartRow[]; total: number; selected: number | null }>) {
  const scatter = spec.kind === "scatter";
  const pie = spec.kind === "pie";
  return <div className="yc-expression-visual__table">
    <table aria-label={`${chartNames[spec.kind]}数据`}>
      <thead><tr><th scope="col">{scatter ? "点" : "项目"}</th>{scatter && <th scope="col">{spec.xName}</th>}
        <th scope="col">{spec.yName || "值"}{spec.unit && ` (${spec.unit})`}</th>{pie && <th scope="col">占比</th>}</tr></thead>
      <tbody>{rows.map((row) => <tr key={row.index} data-row-selected={selected === row.index}>
        <th scope="row">{(pie || spec.kind === "bar") && <span className="yc-expression-visual__key-dot" style={toneStyle(row.tone)} aria-hidden="true" />}{row.name}</th>
        {scatter && <td>{numberText(row.x)}</td>}
        <td>{numberText(row.y)}</td>{pie && <td>{shareText(row.y, total)}</td>}</tr>)}</tbody>
    </table>
  </div>;
}

function piePoint(turn: number): Pair {
  const angle = (turn - 0.25) * Math.PI * 2;
  return [110 + 94 * Math.cos(angle), 110 + 94 * Math.sin(angle)];
}

function Pie({ spec, visible, total, selected, readout, mark }: Readonly<{
  spec: ChartSpec; visible: ReadonlySet<number>; total: number; selected: number | null; readout: ReactNode;
  mark: (row: ChartRow, shape: ReactNode, name?: string) => ReactNode;
}>) {
  let turn = 0;
  return <div className="yc-expression-visual__pie-layout" data-plot-frame>
    {readout}
    <svg className="yc-expression-visual__pie" viewBox="0 0 220 220" data-expression-plot role="group" aria-label={chartNames.pie}>
      <circle className="yc-expression-visual__pie-base" cx="110" cy="110" r="94" aria-hidden="true" />
      {spec.rows.map((row) => {
        const share = row.y / total;
        const from = turn;
        turn += share;
        if (!visible.has(row.index) || share <= Number.EPSILON) return null;
        const [sx, sy] = piePoint(from);
        const [ex, ey] = piePoint(turn);
        const [lx, ly] = piePoint(from + share / 2);
        return mark(row, <>
          {share >= 1 ? <circle data-plot-mark cx="110" cy="110" r="94" /> :
            <path data-plot-mark d={`M 110 110 L ${sx} ${sy} A 94 94 0 ${share > 0.5 ? 1 : 0} 1 ${ex} ${ey} Z`} />}
          {share >= 0.04 && <text x={110 + (lx - 110) * 0.73} y={110 + (ly - 110) * 0.73} aria-hidden="true">{row.index + 1}</text>}
        </>, `${rowText(spec, row)}，${shareText(row.y, total)}`);
      })}
    </svg>
    <ol className="yc-expression-visual__pie-key" aria-label="项目与占比">
      {spec.rows.filter((row) => visible.has(row.index)).map((row) => <li key={row.index} data-row-selected={selected === row.index}>
        <span className="yc-expression-visual__swatch" data-plot-label data-plot-swatch style={toneStyle(row.tone)} aria-hidden="true">{row.index + 1}</span>
        <span data-plot-label>{row.name}</span><span data-plot-label>{shareText(row.y, total)}</span>
      </li>)}
    </ol>
  </div>;
}

function Cartesian({ spec, visible, readout, mark }: Readonly<{
  spec: ChartSpec; visible: ReadonlySet<number>; readout: ReactNode; mark: (row: ChartRow, shape: ReactNode) => ReactNode;
}>) {
  const { kind, rows } = spec;
  const scatter = kind === "scatter";
  const bar = kind === "bar";
  const shown = rows.filter((row) => visible.has(row.index));
  const slotWidth = rows.length <= 5 ? 0.94 / rows.length : undefined;
  const showValues = bar && slotWidth !== undefined;
  const xDomain = extent(rows.map(({ x }) => x));
  const yDomain = extent(rows.map(({ y }) => y), bar, showValues ? 0.18 : 0.08);
  const toX = (row: ChartRow) => scatter ? plotW * fraction(xDomain, row.x) : plotW * ((row.index + 0.5) / rows.length);
  const toY = (value: number) => plotH * (1 - fraction(yDomain, value));
  const zero = toY(0);
  const steps = slotWidth === undefined ? Math.ceil(rows.length / 4) : 1;
  const at = scatter ? ticks(xDomain) : shown.reduce<Tick[]>((labels, row) => {
    const position = toX(row) / plotW;
    const last = labels.at(-1);
    if (!last || position - last.at + 1e-9 >= steps / rows.length) labels.push({ at: position, text: row.name });
    return labels;
  }, []);
  let contiguous = false;
  const d = kind === "line" ? rows.map((row) => {
    if (!visible.has(row.index)) { contiguous = false; return ""; }
    const action = contiguous ? "L" : "M";
    contiguous = true;
    return `${action} ${pointCoord(toX(row))} ${pointCoord(toY(row.y))}`;
  }).join(" ") : "";
  const width = Math.min(78, plotW / rows.length * 0.62);
  const band = plotW / rows.length * 0.84;
  const values = showValues ? shown.map((row) => ({ index: row.index, x: toX(row) / plotW, y: toY(row.y) / plotH,
    text: numberText(row.y), below: row.y < 0 || (row.y === 0 && zero < plotH / 2) })) : undefined;
  return <Plot label={chartNames[kind]} xTicks={at} yDomain={yDomain}
    {...(scatter ? { xDomain } : slotWidth !== undefined ? { slotWidth } : {})} {...(values ? { values } : {})}
    xName={spec.xName} yName={spec.yName || spec.unit} readout={readout} interactive>
    {d.trim() && <path className="yc-expression-visual__curve" d={d.trim()} aria-hidden="true" />}
    {shown.map((row) => {
      const x = toX(row);
      const y = toY(row.y);
      return mark(row, bar
        ? <><rect className="yc-expression-visual__bar-band" x={x - band / 2} y="0" width={band} height={plotH} rx="5" aria-hidden="true" />
          <rect data-plot-mark x={x - width / 2} y={Math.min(y, zero) - (row.y === 0 && zero > 0 ? 1 : 0)} width={width}
            height={row.y === 0 ? 1 : Math.abs(y - zero)} rx={Math.min(5, width / 3)} /></>
        : <><circle className="yc-expression-visual__mark-hit" cx={x} cy={y} r="11" /><circle data-plot-mark cx={x} cy={y} r={scatter ? 5 : 4} /></>);
    })}
  </Plot>;
}

function DataChart({ spec }: Readonly<{ spec: ChartSpec }>) {
  const [mode, setMode] = useState<"chart" | "table">("chart");
  const [filtering, setFiltering] = useState(false);
  const [query, setQuery] = useState("");
  const [selected, setSelected] = useState<number | null>(null);
  const [focused, setFocused] = useState<number | null>(null);
  const [hovered, setHovered] = useState<number | null>(null);
  const chart = useRef<HTMLDivElement>(null);
  const searchField = useRef<HTMLInputElement>(null);
  useEffect(() => { if (filtering) searchField.current?.focus(); }, [filtering]);
  const closeFilter = () => { setFiltering(false); setQuery(""); chart.current?.focus({ preventScroll: true }); };
  const menu = useExpressionMenu([
    { commandId: "chart-data-mode", label: mode === "chart" ? "查看数据表" : "返回图表", run: () => {
      setMode(mode === "chart" ? "table" : "chart"); setHovered(null); chart.current?.focus({ preventScroll: true });
    } },
    { commandId: "chart-filter", label: filtering ? "结束筛选" : "筛选数据", run: () => {
      if (filtering) closeFilter(); else setFiltering(true);
    } },
  ]);
  const search = query.trim().toLowerCase();
  const rows = spec.rows.filter((row) => rowText(spec, row).toLowerCase().includes(search));
  const visible = new Set(rows.map((row) => row.index));
  const total = spec.kind === "pie" ? spec.rows.reduce((sum, row) => sum + row.y, 0) : 0;
  const marks = rows.filter((row) => spec.kind !== "pie" || row.y / total > Number.EPSILON);
  const active = marks.find((row) => row.index === focused) ?? marks[0];
  const detail = rows.find((row) => row.index === selected);
  const preview = detail ?? rows.find((row) => row.index === hovered);
  const readout = <output className="yc-expression-visual__readout" aria-live="polite" style={preview ? toneStyle(preview.tone) : undefined}
    title={preview ? rowText(spec, preview) : undefined}>{detail ? rowText(spec, detail) : preview ? <span aria-hidden="true">{rowText(spec, preview)}</span> : null}</output>;

  const mark = (row: ChartRow, shape: ReactNode, name = rowText(spec, row)) => {
    const toggle = () => setSelected((previous) => previous === row.index ? null : row.index);
    const onKeyDown = (event: KeyboardEvent<SVGGElement>) => {
      const key = event.key;
      if (key === "Enter" || key === " ") { event.preventDefault(); toggle(); return; }
      const offset = key === "ArrowRight" || key === "ArrowDown" ? 1 : key === "ArrowLeft" || key === "ArrowUp" ? -1 : 0;
      if (!offset && key !== "Home" && key !== "End") return;
      event.preventDefault();
      const index = marks.findIndex((item) => item.index === row.index);
      const target = marks[key === "Home" ? 0 : key === "End" ? marks.length - 1 : (index + marks.length + offset) % marks.length];
      event.currentTarget.ownerSVGElement?.querySelector<SVGGElement>(`[data-mark='${target?.index}']`)?.focus();
    };
    return <g key={row.index} className="yc-expression-visual__mark" data-mark={row.index} data-tone={row.tone} style={toneStyle(row.tone)}
      role="button" tabIndex={active === row ? 0 : -1} aria-label={name} aria-pressed={selected === row.index}
      onFocus={() => setFocused(row.index)} onPointerEnter={() => setHovered(row.index)} onPointerLeave={() => setHovered(null)}
      onClick={toggle} onKeyDown={onKeyDown}>
      <title>{name}</title>{shape}
    </g>;
  };

  return <div ref={chart} className="yc-expression-visual" data-visual={spec.kind} style={toneStyle(spec.tone)}
    role="group" aria-label={`${chartNames[spec.kind]}选项`} tabIndex={0} {...menu}>
    {filtering && <div className="yc-expression-visual__filter">
      <label className="yc-expression-visual__search"><Search size={15} aria-hidden="true" />
        <input ref={searchField} type="search" aria-label="筛选数据" placeholder="筛选" maxLength={80} value={query}
          onChange={(event) => { setQuery(event.currentTarget.value); setHovered(null); }}
          onKeyDown={(event) => {
            if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); closeFilter(); }
          }} />
      </label>
      <span className="yc-expression-visual__count" role="status" aria-label={`显示 ${rows.length} 项，共 ${spec.rows.length} 项`}>{rows.length} / {spec.rows.length}</span>
      <button type="button" title="结束筛选" aria-label="结束筛选" onClick={closeFilter}><X size={16} aria-hidden="true" /></button>
    </div>}
    {!rows.length ? <div className="yc-expression-visual__empty">无匹配数据</div> : mode === "table" ? <ChartTable spec={spec} rows={rows} total={total} selected={selected} /> :
      spec.kind === "pie" ? <Pie spec={spec} visible={visible} total={total} selected={selected} readout={readout} mark={mark} /> :
        <Cartesian spec={spec} visible={visible} readout={readout} mark={mark} />}
  </div>;
}

function chartEntry(kind: ChartKind): ExpressionEntry {
  return {
    type: kind,
    example: kind === "scatter" ? { type: kind, points: [[1, 2], [2, 4, "样本乙"]] } : { type: kind, values: { 甲: 3, 乙: 5 } },
    parse(input) {
      const spec = chartSpec(kind, input);
      if (!spec) return null;
      const rows = spec.rows.slice(0, 8).map((row) => rowText(spec, row)).join("；");
      return { summary: `${chartNames[kind]}：${rows}${spec.rows.length > 8 ? `；另有 ${spec.rows.length - 8} 项` : ""}`, render: () => <DataChart spec={spec} /> };
    },
  };
}

type Formula = Readonly<{ text: string; at: (x: number) => number }>;
const unary = new Map<string, (value: number) => number>([
  ["neg", (value) => -value], ["abs", Math.abs], ["sqrt", Math.sqrt], ["exp", Math.exp], ["ln", Math.log],
  ["log10", Math.log10], ["sin", Math.sin], ["cos", Math.cos], ["tan", Math.tan], ["floor", Math.floor], ["ceil", Math.ceil],
]);
const binary = new Map<string, (left: number, right: number) => number>([
  ["+", (a, b) => a + b], ["-", (a, b) => a - b], ["*", (a, b) => a * b], ["/", (a, b) => a / b],
  ["^", Math.pow], ["min", Math.min], ["max", Math.max],
]);

function formula(value: unknown, budget: { left: number }, depth = 0): Formula | null {
  if (--budget.left < 0 || depth > 12) return null;
  if (numberIn(value)) return { text: numberText(value), at: () => value };
  if (value === "x") return { text: "x", at: (x) => x };
  if (value === "pi" || value === "e") return { text: value === "pi" ? "π" : "e", at: () => value === "pi" ? Math.PI : Math.E };
  if (!Array.isArray(value) || (value.length !== 2 && value.length !== 3) || typeof value[0] !== "string") return null;
  const op = value[0];
  const one = value.length === 2 ? unary.get(op) : undefined;
  const two = value.length === 3 ? binary.get(op) : undefined;
  if (!one && !two) return null;
  const a = formula(value[1], budget, depth + 1);
  if (!a) return null;
  if (one) return { text: op === "neg" ? `−(${a.text})` : `${op}(${a.text})`, at: (x) => one(a.at(x)) };
  const b = formula(value[2], budget, depth + 1);
  if (!b || !two) return null;
  return { text: op === "min" || op === "max" ? `${op}(${a.text}, ${b.text})` : `(${a.text} ${op} ${b.text})`, at: (x) => two(a.at(x), b.at(x)) };
}

function interval(value: unknown): Pair | null {
  const bounds = pair(value);
  return bounds && bounds[1] > bounds[0] && bounds[1] - bounds[0] >= 1e-12 ? bounds : null;
}

type FunctionSpec = Readonly<{ expression: Formula; domain: Pair; range: Pair; paths: string; isolated: readonly Pair[] }>;

function functionSpec(input: RecordValue): FunctionSpec | null {
  const expression = formula(input.expression, { left: 64 });
  const domain: Pair | null = input.domain === undefined ? [-5, 5] : interval(input.domain);
  const bounds = input.range === undefined ? undefined : interval(input.range);
  if (!expression || !domain || bounds === null) return null;
  const sampleCount = 256;
  const step = (domain[1] - domain[0]) / sampleCount;
  const samples = Array.from({ length: sampleCount + 1 }, (_, index) => {
    const x = index === sampleCount ? domain[1] : domain[0] + index * step;
    return { x, y: expression.at(x) };
  });
  const finite = samples.filter(({ y }) => Number.isFinite(y)).map(({ y }) => Math.max(-scalarLimit, Math.min(scalarLimit, y)));
  const range = bounds ?? (finite.length ? extent(finite) : [-1, 1]);
  const inside = (y: number) => numberIn(y, range[0], range[1]);
  const projected = (x: number, y: number): Pair => [pointCoord(plotW * fraction(domain, x)), pointCoord(plotH * (1 - fraction(range, y)))];
  const spans: Pair[][] = [];
  let span: Pair[] | null = null;
  let previous: (typeof samples)[number] | undefined;
  for (const sample of samples) {
    if (!inside(sample.y)) { span = null; previous = undefined; continue; }
    if (span && previous) {
      // Don't bridge a skipped or discontinuous portion of a sampled curve.
      const mid = expression.at(previous.x + (sample.x - previous.x) / 2);
      const jump = Math.abs(fraction(range, previous.y) - fraction(range, sample.y));
      const curveError = Math.abs(fraction(range, mid) - (fraction(range, previous.y) + fraction(range, sample.y)) / 2);
      if (!inside(mid) || jump > 0.55 || curveError > 0.16) span = null;
    }
    if (!span) { span = []; spans.push(span); }
    span.push(projected(sample.x, sample.y));
    previous = sample;
  }
  return {
    expression, domain, range,
    paths: spans.filter((group) => group.length > 1).map((group) => group.map(([x, y], index) => `${index ? "L" : "M"} ${x} ${y}`).join(" ")).join(" "),
    isolated: spans.filter((group) => group.length === 1).map((group) => group[0]!),
  };
}

function FunctionPlot({ spec }: Readonly<{ spec: FunctionSpec }>) {
  const { domain, range, expression } = spec;
  const [cursor, setCursor] = useState(domain[0] <= 0 && 0 <= domain[1] ? 0 : domain[0] + (domain[1] - domain[0]) / 2);
  const x = Math.max(domain[0], Math.min(domain[1], cursor));
  const y = expression.at(x);
  const px = plotW * fraction(domain, x);
  const py = plotH * (1 - fraction(range, y));
  const hasValue = Number.isFinite(y);
  return <div className="yc-expression-visual" data-visual="function">
    <div className="yc-expression-visual__formula">y = {expression.text}</div>
    <Plot label={`函数图：y = ${expression.text}`} xTicks={ticks(domain)} xDomain={domain} yDomain={range} xName="x" yName="y">
      {spec.paths && <path className="yc-expression-visual__curve" d={spec.paths} />}
      {spec.isolated.map(([cx, cy], index) => <circle key={index} className="yc-expression-visual__dot" cx={cx} cy={cy} r="3" />)}
      <line className="yc-expression-visual__cursor" x1={px} x2={px} y1="0" y2={plotH} />
      {hasValue && y >= range[0] && y <= range[1] && <circle className="yc-expression-visual__dot" cx={px} cy={py} r="5" />}
    </Plot>
    {!spec.paths && !spec.isolated.length && <div className="yc-expression-visual__empty">当前范围无可绘制样本</div>}
    <label className="yc-expression-visual__on-axis"><span>x</span>
      <input type="range" aria-label="函数取样 x" min={domain[0]} max={domain[1]} step="any" value={x}
        onChange={(event) => { if (Number.isFinite(event.currentTarget.valueAsNumber)) setCursor(event.currentTarget.valueAsNumber); }} />
    </label>
    <output className="yc-expression-visual__readout">x = {numberText(x)}；y = {hasValue ? numberText(y) : "无有限值"}
      {hasValue && (y < range[0] || y > range[1]) ? "（超出纵轴范围）" : ""}</output>
  </div>;
}

const functionEntry: ExpressionEntry = {
  type: "function",
  example: { type: "function", expression: ["+", ["^", "x", 2], 1], domain: [-3, 3] },
  parse(input) {
    const spec = functionSpec(input);
    return spec ? { summary: `函数图：y = ${spec.expression.text}，x ∈ [${spec.domain.join(", ")}]`, render: () => <FunctionPlot spec={spec} /> } : null;
  },
};

type Motion = Readonly<{ dx: number; dy: number; rotate: number; origin: Pair; opacity?: number; start: number; end: number }>;
type Graphic = Readonly<{ node: ReactNode; caption?: string; cost: number; motion: Motion | null; opacity: number }>;
type DrawingSpec = Readonly<{ size: Pair; graphics: readonly Graphic[]; duration: number; animated: boolean; summary: string }>;
const paintNames = new Map<string, string>([
  ["accent", "var(--color-accent-border)"], ["ink", "var(--color-text-primary)"], ["muted", "var(--color-text-secondary)"],
  ["blue", "#4c80b9"], ["teal", "#26847c"], ["orange", "#b06540"], ["rose", "#b35776"], ["green", "#59805a"],
  ["red", "#ba554e"], ["yellow", "#ad8b39"], ["white", "#ffffff"], ["black", "#000000"], ["none", "none"],
]);

function paint(value: unknown, fallback: string): string | null {
  if (value === undefined) return fallback;
  if (typeof value !== "string") return null;
  return paintNames.get(value) ?? ((value.length === 4 || value.length === 7) && /^#(?:[0-9a-f]{3}|[0-9a-f]{6})$/iu.test(value) ? value : null);
}

function motionSpec(value: unknown): Motion | null {
  if (!record(value)) return null;
  const { rotate = 0, opacity, start = 0, end = 1 } = value;
  if (Object.keys(value).some((key) => !["translate", "rotate", "origin", "opacity", "start", "end"].includes(key)) ||
    !numberIn(rotate, -3_600, 3_600) || (opacity !== undefined && !numberIn(opacity, 0, 1)) ||
    !numberIn(start, 0, 1) || !numberIn(end, 0, 1) || end <= start) return null;
  const delta: Pair | null = value.translate === undefined ? [0, 0] : pair(value.translate, -coordinateLimit, coordinateLimit);
  const origin: Pair | null = value.origin === undefined ? [0, 0] : pair(value.origin, -coordinateLimit, coordinateLimit);
  if (!delta || !origin || (delta[0] === 0 && delta[1] === 0 && rotate === 0 && opacity === undefined)) return null;
  return { dx: delta[0], dy: delta[1], rotate, origin, start, end, ...(opacity === undefined ? {} : { opacity }) };
}

function pathData(value: unknown): string | null {
  if (!Array.isArray(value) || value.length < 2 || value.length > 96) return null;
  const pieces: string[] = [];
  let open = false;
  let drawn = false;
  for (const cmd of value) {
    if (!Array.isArray(cmd)) return null;
    const name: unknown = cmd[0];
    if (!open && name !== "M") return null;
    const count = name === "M" || name === "L" ? 2 : name === "Q" ? 4 : name === "C" ? 6 : name === "Z" ? 0 : -1;
    if (count < 0 || cmd.length !== count + 1) return null;
    for (let index = 1; index <= count; index++) if (!numberIn(cmd[index], -coordinateLimit, coordinateLimit)) return null;
    open = name !== "Z";
    drawn ||= name === "L" || name === "Q" || name === "C";
    pieces.push(cmd.join(" "));
  }
  return drawn ? pieces.join(" ") : null;
}

function graphic(value: unknown): Graphic | null {
  if (!record(value)) return null;
  const { type, opacity = 1, strokeWidth = 2 } = value;
  const moving = value.motion === undefined ? null : motionSpec(value.motion);
  if ((value.motion !== undefined && !moving) || !numberIn(opacity, 0, 1) || !numberIn(strokeWidth, 0, 24)) return null;
  const open = type === "line" || type === "polyline" || type === "path";
  const fill = paint(value.fill, open ? "none" : type === "text" ? "var(--color-text-primary)" : "var(--color-accent-border)");
  const stroke = paint(value.stroke, open ? "var(--color-text-primary)" : "none");
  if (fill === null || stroke === null) return null;
  const style = { fill, stroke, strokeWidth };
  const geometry = (keys: string[], sizes: string[] = []): number[] | null => {
    const numbers: number[] = [];
    for (const key of keys) {
      const n = value[key];
      if (!numberIn(n, sizes.includes(key) ? 0 : -coordinateLimit, coordinateLimit) || (sizes.includes(key) && n === 0)) return null;
      numbers.push(n);
    }
    return numbers;
  };
  const pack = (node: ReactNode, keys: string[], cost = 1, caption?: string): Graphic | null =>
    Object.keys(value).some((key) => !["type", "opacity", "fill", "stroke", "strokeWidth", "motion", ...keys].includes(key))
      ? null : { node, cost, motion: moving, opacity, ...(caption === undefined ? {} : { caption }) };
  switch (type) {
    case "line": {
      const keys = ["x1", "y1", "x2", "y2"];
      const points = geometry(keys);
      return points && pack(<line {...style} x1={points[0]} y1={points[1]} x2={points[2]} y2={points[3]} />, keys);
    }
    case "rect": {
      const keys = ["x", "y", "width", "height"];
      const dimensions = geometry(keys, ["width", "height"]);
      const radius = value.rx ?? 0;
      return dimensions && numberIn(radius, 0, coordinateLimit) ? pack(<rect {...style} x={dimensions[0]} y={dimensions[1]}
        width={dimensions[2]} height={dimensions[3]} rx={radius} />, [...keys, "rx"]) : null;
    }
    case "circle": {
      const keys = ["cx", "cy", "r"];
      const circle = geometry(keys, ["r"]);
      return circle && pack(<circle {...style} cx={circle[0]} cy={circle[1]} r={circle[2]} />, keys);
    }
    case "ellipse": {
      const keys = ["cx", "cy", "rx", "ry"];
      const ellipse = geometry(keys, ["rx", "ry"]);
      return ellipse && pack(<ellipse {...style} cx={ellipse[0]} cy={ellipse[1]} rx={ellipse[2]} ry={ellipse[3]} />, keys);
    }
    case "polyline":
    case "polygon": {
      const raw = value.points;
      if (!Array.isArray(raw) || raw.length < (type === "polygon" ? 3 : 2) || raw.length > 96) return null;
      const points: string[] = [];
      for (const point of raw) {
        const parsed = pair(point, -coordinateLimit, coordinateLimit);
        if (!parsed) return null;
        points.push(parsed.join(","));
      }
      const Shape = type === "polygon" ? "polygon" : "polyline";
      return pack(<Shape {...style} points={points.join(" ")} />, ["points"], points.length);
    }
    case "path": {
      const d = pathData(value.commands);
      return d && Array.isArray(value.commands) ? pack(<path {...style} d={d} />, ["commands"], value.commands.length) : null;
    }
    case "text": {
      const xy = geometry(["x", "y"]);
      const { text, size = 16, anchor = "start" } = value;
      if (!xy || !label(text, 160) || !numberIn(size, 6, 96) || (anchor !== "start" && anchor !== "middle" && anchor !== "end")) return null;
      return pack(<text {...style} x={xy[0]} y={xy[1]} fontSize={size} textAnchor={anchor}>{text}</text>, ["x", "y", "text", "size", "anchor"], 1, text);
    }
    default: return null;
  }
}

function drawingSpec(input: RecordValue): DrawingSpec | null {
  const size: Pair | null = input.size === undefined ? [400, 240] : pair(input.size, 32, 2_048);
  const { duration = 2_000, elements, description } = input;
  if (!size || size[0] / size[1] > 8 || size[1] / size[0] > 8 || !numberIn(duration, 100, 30_000) || !Number.isInteger(duration) ||
    (description !== undefined && !label(description, 240)) || !Array.isArray(elements) || elements.length < 1 || elements.length > 48) return null;
  const graphics: Graphic[] = [];
  let cost = 0;
  let moving = 0;
  for (const element of elements) {
    const parsed = graphic(element);
    if (!parsed) return null;
    cost += parsed.cost;
    moving += parsed.motion ? 1 : 0;
    if (cost > 576 || moving > 16) return null;
    graphics.push(parsed);
  }
  const captions = graphics.flatMap((shape) => shape.caption === undefined ? [] : [shape.caption]).slice(0, 5).join("；");
  const detail = [description, captions].filter(Boolean).join("；");
  const summary = `${moving ? "动态图" : "绘图"}（${graphics.length} 个图元${moving ? `，${duration / 1000} 秒` : ""}）${detail ? `：${detail}` : ""}`;
  return { size, graphics, duration, animated: moving > 0, summary };
}

function Drawing({ spec }: Readonly<{ spec: DrawingSpec }>) {
  const stage = useRef<HTMLDivElement>(null);
  const clock = useRef(0);
  const [elapsed, setElapsed] = useState(0);
  const [playing, setPlaying] = useState(false);
  const [inView, setInView] = useState(true);
  const [activeDocument, setActiveDocument] = useState(true);

  useEffect(() => {
    if (!spec.animated || !stage.current) return;
    const visibility = () => setActiveDocument(document.visibilityState === "visible");
    visibility();
    document.addEventListener("visibilitychange", visibility);
    const observer = typeof IntersectionObserver === "function" ? new IntersectionObserver((entries) => setInView(entries[0]?.isIntersecting ?? false)) : null;
    observer?.observe(stage.current);
    return () => { observer?.disconnect(); document.removeEventListener("visibilitychange", visibility); };
  }, [spec.animated]);

  useEffect(() => {
    if (!playing || !inView || !activeDocument) return;
    let last: number | undefined;
    let id: number;
    const tick = (timestamp: number) => {
      if (last !== undefined) {
        clock.current = Math.min(spec.duration, clock.current + Math.max(0, timestamp - last));
        setElapsed(clock.current);
      }
      last = timestamp;
      if (clock.current < spec.duration) id = window.requestAnimationFrame(tick);
      else setPlaying(false);
    };
    id = window.requestAnimationFrame(tick);
    return () => window.cancelAnimationFrame(id);
  }, [playing, inView, activeDocument, spec.duration]);

  const seek = (next: number) => { setPlaying(false); clock.current = next; setElapsed(next); };
  const [width, height] = spec.size;
  return <div ref={stage} className="yc-expression-visual" data-visual="drawing">
    <svg className="yc-expression-visual__drawing" viewBox={`0 0 ${width} ${height}`} width={width} height={height} data-expression-plot role="img" aria-label={spec.summary}>
      {spec.graphics.map(({ node, motion, opacity }, index) => {
        const local = motion ? Math.max(0, Math.min(1, (elapsed / spec.duration - motion.start) / (motion.end - motion.start))) : 0;
        const transform = motion && local > 0 ?
          `translate(${pointCoord(motion.dx * local)} ${pointCoord(motion.dy * local)}) rotate(${pointCoord(motion.rotate * local)} ${motion.origin.join(" ")})` : undefined;
        const alpha = motion?.opacity === undefined ? opacity : opacity + (motion.opacity - opacity) * local;
        return <g key={index} transform={transform} opacity={alpha === 1 ? undefined : alpha}>{node}</g>;
      })}
    </svg>
    {spec.animated && <div className="yc-expression-visual__tools yc-expression-visual__transport">
      <button type="button" aria-label={playing ? "暂停" : "播放"} title={playing ? "暂停" : "播放"} onClick={() => {
        if (!playing && clock.current >= spec.duration) { clock.current = 0; setElapsed(0); }
        setPlaying(!playing);
      }}>{playing ? <Pause size={16} aria-hidden="true" /> : <Play size={16} aria-hidden="true" />}</button>
      <button type="button" aria-label="复位" title="复位" disabled={!elapsed && !playing} onClick={() => seek(0)}><RotateCcw size={16} aria-hidden="true" /></button>
      <input type="range" min="0" max={spec.duration} step="any" value={elapsed} aria-label="动画进度"
        aria-valuetext={`${(elapsed / 1000).toFixed(1)} 秒`} onChange={(event) => {
          const next = event.currentTarget.valueAsNumber;
          if (numberIn(next, 0, spec.duration)) seek(next);
        }} />
      <span className="yc-expression-visual__time" aria-hidden="true">{(elapsed / 1000).toFixed(1)} / {spec.duration / 1000} 秒</span>
    </div>}
  </div>;
}

const drawingEntry: ExpressionEntry = {
  type: "drawing",
  example: { type: "drawing", size: [360, 180], elements: [{ type: "circle", cx: 60, cy: 90, r: 18, fill: "blue", motion: { translate: [240, 0] } }], duration: 1_800 },
  parse(input) {
    const spec = drawingSpec(input);
    return spec ? { summary: spec.summary, render: () => <Drawing spec={spec} /> } : null;
  },
};

export const visualEntries: readonly ExpressionEntry[] = [chartEntry("bar"), chartEntry("line"), chartEntry("pie"), chartEntry("scatter"), functionEntry, drawingEntry];
