import { Chart, PieController, ArcElement, BarController, BarElement, LineController, LineElement, PointElement, CategoryScale, LinearScale, Tooltip, Legend } from "chart.js";
import { useEffect, useRef, useState } from "react";
import type { PlanningFinanceChartData, PlanningFinanceChartKind } from "./finance-projection-model.js";

Chart.register(PieController, ArcElement, BarController, BarElement, LineController, LineElement, PointElement, CategoryScale, LinearScale, Tooltip, Legend);
const PALETTE = ["#287f79", "#b86843", "#467fb2", "#9962a2", "#94913e", "#b44f6c", "#648267", "#757780"];

export default function PlanningFinanceChart({ kind, currency, data, title }: Readonly<{
  kind: PlanningFinanceChartKind; currency: string; data: PlanningFinanceChartData; title: string;
}>) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const [error, setError] = useState(false);
  useEffect(() => {
    const node = canvas.current;
    if (node === null) return;
    let chart: Chart | null = null;
    try {
      setError(false);
      const foreground = getComputedStyle(node).color;
      // Only chart geometry uses Numbers; tooltips and all financial facts retain exact decimal strings.
      chart = new Chart(node, {
        type: kind,
        data: { labels: [...data.labels], datasets: data.series.map((series, index) => ({ label: series.label,
          data: series.amounts.map((amount) => { const value = Number(amount); if (!Number.isFinite(value)) throw new Error("Nonfinite chart amount"); return value; }),
          backgroundColor: kind === "pie" ? data.labels.map((_, category) => PALETTE[category % PALETTE.length]!) : PALETTE[index]!,
          borderColor: kind === "pie" ? "transparent" : PALETTE[index]!, borderWidth: kind === "line" ? 2 : 0,
          pointRadius: kind === "line" ? 1 : 0, pointHitRadius: 6,
        })) },
        options: { responsive: true, maintainAspectRatio: false, animation: false,
          plugins: { legend: { display: kind !== "pie", labels: { color: foreground, boxWidth: 12 } },
            tooltip: { callbacks: { label: (context) => `${data.series[context.datasetIndex]?.label ?? ""}: ${currency} ${data.series[context.datasetIndex]?.amounts[context.dataIndex] ?? "0"}` } } },
          ...(kind === "pie" ? {} : { scales: { x: { ticks: { color: foreground, maxTicksLimit: 8 }, grid: { display: false } },
            y: { beginAtZero: true, ticks: { color: foreground, maxTicksLimit: 5 }, grid: { color: "rgba(128,128,128,0.18)" } } } }),
        },
      });
    } catch { setError(true); }
    return () => chart?.destroy();
  }, [kind, currency, data]);
  return <div className="planning-chart-canvas">
    <canvas ref={canvas} role="img" aria-label={`${title} · ${currency}`} />
    {error ? <p className="planning-error" role="alert">图表暂不可用，金额仍可在列表和汇总中查看。</p> : null}
  </div>;
}
