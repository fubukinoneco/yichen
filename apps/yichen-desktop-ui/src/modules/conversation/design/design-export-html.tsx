import { renderToString } from "katex";
import type { ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server.browser";
import { designTextPalette } from "../../../ai/conversation-design-color.js";
import type { CopyBlock, CopyInline, CopyTable } from "./design-export-content.js";
import { type CopyMaterials, copyMaterialDataUrl, designCopyVideoMime, requireCopyMaterial } from "./design-export-material.js";

const heading = ["h1", "h2", "h3", "h4", "h5", "h6"] as const;
const policy = "default-src 'none'; script-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'";
const styles = `
  :root{color-scheme:light;--color-text-primary:#202a29;--color-text-secondary:#4b5b5a;--color-accent-border:#27776e}
  *{box-sizing:border-box}
  html{font:16px/1.65 system-ui,sans-serif;background:#f0f3f2;color:var(--color-text-primary)}
  body{margin:0} main{max-width:56rem;margin:0 auto;padding:clamp(1rem,5%,3rem);background:white;overflow-wrap:anywhere}
  header{border-bottom:1px solid #b8c7c3;margin-bottom:1.5rem}
  section.page+section.page{border-top:1px solid #b8c7c3;margin-top:2rem;padding-top:1rem}
  h1,h2,h3,h4,h5,h6{line-height:1.3;margin:.8em 0 .35em} p{margin:.45em 0;white-space:pre-wrap}
  ul,ol{padding-inline-start:1.5em} li p{margin:0} blockquote{border-left:3px solid #b0c4bd;margin:1em 0;padding:.15em .8em}
  pre{white-space:pre-wrap;overflow-wrap:anywhere;background:#f2f5f4;padding:.8em}
  hr{border:0;border-top:1px solid #b8c7c3} .label{color:var(--color-text-secondary);font-size:.875em}
  .table{overflow:auto} table{border-collapse:collapse;margin:.6em 0;width:100%} th,td{border:1px solid #bfccc8;padding:.35em .55em;text-align:left;white-space:pre-wrap}
  th{background:#f2f5f4} figure{margin:1em 0;padding:.6em 0} figcaption{font-weight:700} details{margin:.4em 0}
  .copy-video{display:block;width:100%;aspect-ratio:16/9;object-fit:contain;background:#202a29}
  .copy-media{margin:1em 0} .copy-media figure{margin:0;padding:0;min-width:0} .copy-media figcaption{margin:.3em 0}
  .copy-image{display:block;max-width:100%;max-height:29rem;width:auto;height:auto;object-fit:contain}
  .copy-media-pair{display:grid;grid-template-columns:minmax(0,2fr) minmax(0,3fr);align-items:start;gap:1.2rem}
  .copy-media-pair.right{grid-template-columns:minmax(0,3fr) minmax(0,2fr)} .copy-media-pair p{margin:0}
  .copy-source{font-size:.82em;color:var(--color-text-secondary)}
  @media(max-width:36rem){.copy-media-pair,.copy-media-pair.right{grid-template-columns:minmax(0,1fr);gap:.6rem}}
  .display-math{display:block;overflow:auto} .static-view :is(button,input,label,.yc-expression-visual__transport){display:none}
  .yc-expression-visual{--yc-chart-teal:#268377;--yc-chart-red:#bd6658;--yc-chart-blue:#507eb5;--yc-chart-violet:#8069ab;--yc-chart-amber:#a77534;--yc-chart-green:#587f52;--yc-chart-rose:#ae6382;--yc-chart-slate:#647783;--yc-chart-indigo:#5d65a0;--yc-chart-gold:#8b782b;--yc-chart-jade:#3c8568;--yc-chart-plum:#955c91}
  .yc-expression-visual__plane{display:grid;grid-template:". head" auto "yt plot" 12rem ". xt" 2.6rem ". xn" auto / 5ch minmax(0,1fr);gap:4px 9px;padding:.6rem .8rem;font-size:.83rem}
  .yc-expression-visual__plot-head{grid-area:head} .yc-expression-visual__x-name{grid-area:xn;text-align:right}
  .yc-expression-visual__plot{grid-area:plot;width:100%;height:100%;display:block}
  .yc-expression-visual__y-ticks{grid-area:yt} .yc-expression-visual__x-ticks{grid-area:xt} .yc-expression-visual__values{grid-area:plot}
  :is(.yc-expression-visual__y-ticks,.yc-expression-visual__x-ticks,.yc-expression-visual__values){position:relative;min-width:0;font-size:.72rem}
  :is(.yc-expression-visual__y-ticks,.yc-expression-visual__x-ticks,.yc-expression-visual__values)>span{position:absolute}
  .yc-expression-visual__y-ticks>span{right:0;transform:translateY(-50%)}
  .yc-expression-visual__x-ticks>span{transform:translateX(-50%);text-align:center;max-width:20%;overflow:hidden;text-overflow:ellipsis}
  .yc-expression-visual__x-ticks>span[data-edge=start]{transform:none}
  .yc-expression-visual__x-ticks>span[data-edge=end]{transform:translateX(-100%)}
  .yc-expression-visual__values>span{transform:translate(-50%,-100%);font-weight:650}
  .yc-expression-visual__values>span[data-below=true]{transform:translate(-50%,10%)}
  .yc-expression-visual__grid line{stroke:#d5dfdb;vector-effect:non-scaling-stroke}
  .yc-expression-visual__grid .yc-expression-visual__axis,.yc-expression-visual__cursor{stroke:#8a9d96}
  .yc-expression-visual__curve{fill:none;stroke:var(--yc-chart-tone,var(--yc-chart-teal));stroke-width:2.25;vector-effect:non-scaling-stroke}
  .yc-expression-visual__mark [data-plot-mark],.yc-expression-visual__dot{fill:var(--yc-chart-tone,var(--yc-chart-teal))}
  :is(.yc-expression-visual__mark-hit,.yc-expression-visual__bar-band){fill:none}
  .yc-expression-visual__pie-layout{display:flex;flex-wrap:wrap;align-items:center;gap:1em}
  .yc-expression-visual__pie{width:min(100%,12rem);aspect-ratio:1} .yc-expression-visual__pie-base{fill:#e9efec}
  .yc-expression-visual__pie text{fill:white;text-anchor:middle;dominant-baseline:middle;font-size:.85em}
  .yc-expression-visual__pie-key{list-style:none;padding:0} .yc-expression-visual__pie-key li>span+span{margin-left:.45em}
  .yc-expression-visual__swatch{display:inline-block;min-width:1.5em;text-align:center;color:white;background:var(--yc-chart-tone)}
  .yc-expression-visual__drawing{max-width:100%;height:auto}
  .yc-widget__scroll{overflow:auto} .yc-widget__plane{position:relative} .yc-widget__plane>svg{position:absolute;inset:0}
  .yc-widget__edge{stroke:#718982;stroke-width:1.5;fill:none} .yc-widget__arrow{fill:#718982}
  .yc-widget__node{position:absolute;display:grid;place-items:center;text-align:center;border:1px solid #9dafaa;background:#f2f5f4;padding:.3em;line-height:1.2}
  .yc-widget__timeline{list-style:none;padding-left:.75em;border-left:2px solid #a0b7af}
  .yc-widget__timeline>li{display:grid;grid-template-columns:minmax(5em,1fr) 3fr;gap:1em;padding:.45em}
  .yc-widget__columns{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(12rem,100%),1fr));gap:.8em}
  .yc-widget__columns dt{font-weight:700} .yc-widget__columns dd{margin:0}
  @media print{html,main{background:white} main{max-width:none;padding:0} h1,h2,h3,h4,h5,h6{break-after:avoid} tr,figure{break-inside:avoid}}
`;

function renderInline(run: CopyInline, index: number): ReactNode {
  if (run.math) {
    try {
      // Same restricted MathML rendering as the conversation surface. No source HTML crosses this boundary.
      const math = renderToString(run.math.tex, { displayMode: run.math.display, output: "mathml", trust: false,
        strict: "error", throwOnError: true, maxSize: 12, maxExpand: 100 });
      return <span key={index} className={run.math.display ? "display-math" : undefined} dangerouslySetInnerHTML={{ __html: math }} />;
    } catch { return <code key={index}>{run.text}</code>; }
  }
  let node: ReactNode = run.code ? <code>{run.text}</code> : run.text;
  if (run.bold) node = <strong>{node}</strong>;
  if (run.italic) node = <em>{node}</em>;
  if (run.strike) node = <del>{node}</del>;
  return <span key={index} style={run.tone ? { color: designTextPalette[run.tone].light } : undefined}>{node}</span>;
}

function Table({ table }: { table: CopyTable }) {
  return <div className="table"><table>
    <thead><tr>{table.header.map((cell, index) => <th key={index} scope="col" style={{ textAlign: table.align[index] ?? "left" }}>
      {cell.map(renderInline)}</th>)}</tr></thead>
    <tbody>{table.rows.map((row, index) => <tr key={index}>{row.map((cell, column) => <td key={column}
      style={{ textAlign: table.align[column] ?? "left" }}>{cell.map(renderInline)}</td>)}</tr>)}</tbody>
  </table></div>;
}

type MediaState = { materials: CopyMaterials; presentedVideos: Set<string> };

function blockNode(block: CopyBlock, index: number, state: MediaState): ReactNode {
  const render = (item: CopyBlock, i: number) => blockNode(item, i, state);
  switch (block.kind) {
    case "text": {
      const Tag = block.heading > 0 ? heading[block.heading - 1] ?? "h6" : "p";
      return <Tag key={index}>{block.runs.map(renderInline)}</Tag>;
    }
    case "code": return <div key={index}>{block.language && <span className="label">{block.language}</span>}
      <pre><code>{block.text}</code></pre></div>;
    case "quote": return <blockquote key={index}>{block.blocks.map(render)}</blockquote>;
    case "list": {
      const List = block.ordered ? "ol" : "ul";
      return <List key={index} start={block.ordered ? block.start : undefined}>
        {block.items.map((item, i) => <li key={i}>{item.map(render)}</li>)}
      </List>;
    }
    case "table": return <Table key={index} table={block} />;
    case "rule": return <hr key={index} />;
    case "media": {
      const media = requireCopyMaterial(state.materials, block.ref);
      const label = block.caption ?? media.name;
      let figure: ReactNode;
      if (media.mime === designCopyVideoMime) {
        const id = `design-video-${media.index}`;
        const shown = state.presentedVideos.has(block.ref);
        state.presentedVideos.add(block.ref);
        figure = <figure>
          <figcaption>{label}</figcaption>
          {shown ? <a href={`#${id}`}>查看同一视频：{media.name}</a>
            : <video id={id} className="copy-video" aria-label={label} controls playsInline preload="none" src={copyMaterialDataUrl(media)}>
              当前浏览器不支持播放此视频。
            </video>}
        </figure>;
      } else {
        figure = <figure>
          <img className="copy-image" width={media.width} height={media.height} alt={label} loading="lazy" src={copyMaterialDataUrl(media)} />
          {block.caption && <figcaption>{block.caption}</figcaption>}
        </figure>;
      }
      const body = block.narrative && <p>{block.narrative.map(renderInline)}</p>;
      return <div className="copy-media" key={index}>
        {body ? <div className={`copy-media-pair ${block.side === "right" ? "right" : "left"}`}>
          {block.side === "right" ? <>{body}{figure}</> : <>{figure}{body}</>}
        </div> : figure}
        {media.source && <p className="copy-source">来源：{media.source}</p>}
      </div>;
    }
    case "expression": return <figure key={index}>{block.title && <figcaption>{block.title}</figcaption>}
      {block.views.map((view, i) => <div className="static-view" key={i}>
        {view.plot ? view.plot() : view.data ? <Table table={view.data} /> : <p>{view.summary}</p>}
        {view.plot && view.showDataWithPlot && view.data && <details><summary>图表数据</summary><Table table={view.data} /></details>}
      </div>)}
    </figure>;
  }
}

export function renderDesignHtml(title: string, pages: readonly Readonly<{ title: string; blocks: readonly CopyBlock[] }>[],
  materials: CopyMaterials): string {
  const state: MediaState = { materials, presentedVideos: new Set() };
  const types = new Set([...materials.values()].map(material => material.mime));
  const mediaPolicy = [policy, ...(types.has("image/png") ? ["img-src data:"] : []),
    ...(types.has(designCopyVideoMime) ? ["media-src data:"] : [])].join("; ");
  return "<!doctype html>\n" + renderToStaticMarkup(<html lang="zh-CN">
    <head>
      <meta charSet="utf-8" />
      <meta httpEquiv="Content-Security-Policy" content={mediaPolicy} />
      <meta name="viewport" content="width=device-width,initial-scale=1" />
      <title>{title}</title>
      <style>{styles}</style>
    </head>
    <body><main><header><h1>{title}</h1></header>{pages.map((page, index) => <section className="page" key={index}>
      {page.title && <h2>{page.title}</h2>}{page.blocks.map((block, i) => blockNode(block, i, state))}
    </section>)}</main></body>
  </html>);
}
