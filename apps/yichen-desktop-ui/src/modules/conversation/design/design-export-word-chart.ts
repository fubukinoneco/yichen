import type { CopyChart } from "./design-export-content.js";

export async function wordChartPng(spec: CopyChart) {
  const canvas = globalThis.document?.createElement?.("canvas");
  if (!canvas) return null;
  const width = 960;
  const height = 416;
  canvas.width = width;
  canvas.height = height;
  const ctx = canvas.getContext("2d");
  if (!ctx) return null;
  const { default: Chart, BasicPlatform } = await import("chart.js/auto");
  const { type, rows, colors, xLabel, yLabel } = spec;
  const points = type === "scatter" ? rows.map(({ x, y }) => ({ x, y })) : rows.map(({ y }) => y);
  const font = { family: "'Microsoft YaHei', sans-serif", size: 17 };
  const ticks = { color: "#314140", font };
  const axis = (label: string) => ({ title: { text: label, display: true, font }, ticks });
  const chart = new Chart<typeof type, typeof points>(ctx, {
    type, platform: BasicPlatform,
    data: { labels: rows.map(row => row.name), datasets: [{
      data: points, label: yLabel, backgroundColor: type === "bar" || type === "pie" ? [...colors] : colors[0]!,
      borderColor: colors[0]!, borderWidth: type === "pie" ? 0 : 2, pointRadius: type === "scatter" ? 5 : 3,
    }] },
    options: {
      responsive: false, animation: false, devicePixelRatio: 1,
      layout: { padding: 16 },
      plugins: { legend: { display: type === "pie", position: "right", labels: { font, color: "#314140" } } },
      ...(type === "pie" ? {} : {
        scales: { x: { ...axis(xLabel), ticks: { ...ticks, maxRotation: 0, autoSkip: true } },
          y: { ...axis(yLabel), beginAtZero: type === "bar" } },
      }),
    },
  });
  try {
    const data = chart.toBase64Image("image/png");
    return data.startsWith("data:image/png;base64,") ? { data, width, height } : null;
  } finally {
    chart.destroy();
  }
}
