import { ArrowUpRight, FileImage, Quote } from "lucide-react";
import { useContext, useState, type ReactNode } from "react";
import type { CheckLevel, ContentBlock, EpistemicKind, ReadingMode } from "../domain/types.js";
import { DeliveredImageContext, Formula, ReadingImage } from "./formula.js";
import { getDeliveredReadingImage } from "../delivered-images.js";

function ReadingFigure({ block }: { block: Extract<ContentBlock, { kind: "figure" }> }) {
  const image = getDeliveredReadingImage(useContext(DeliveredImageContext), block.assetRef);
  const [failedSha, setFailedSha] = useState<string | null>(null);
  if (image?.status === "available" && failedSha !== image.sha256) return <figure className="rr-figure">
    <div className="rr-delivered-image-frame" onErrorCapture={() => setFailedSha(image.sha256)}>
      <ReadingImage source={`data:image/png;base64,${image.dataBase64}`} alt={block.alt} className="rr-delivered-image" />
    </div><figcaption>{block.caption}</figcaption>
  </figure>;
  return <figure className="rr-figure-unavailable"><FileImage size={28} aria-hidden="true" /><strong>{block.caption}</strong><p>{block.alt}</p>
    <figcaption>图像未能载入，已保留替代说明。{image?.status === "unavailable" ? `（${image.errorCode}）` : null}</figcaption></figure>;
}

export const MODE_LABELS = new Map<ReadingMode, string>([["academic", "学术文章"], ["textbook", "教科书"], ["novel", "小说"]]);
export const CHECK_LABELS = new Map<CheckLevel, string>([
  ["fulltext_checked", "已核对全文"], ["abstract_checked", "仅核对摘要"], ["metadata_checked", "仅核对元数据"], ["supplied_only", "仅据所附材料"], ["unresolved", "尚未核实"],
]);
export const KIND_LABELS = new Map<EpistemicKind, string>([
  ["source_statement", "原文陈述"], ["interpretation", "研究解释"], ["analogy", "教学类比"], ["hypothesis", "待证假设"], ["adaptation", "假设改编"],
]);

export function StatusTag({ children, tone = "neutral" }: { children: ReactNode; tone?: "neutral" | "accent" | "warning" | "success" }) {
  return <span className={`rr-tag rr-tag-${tone}`}>{children}</span>;
}

export function EvidenceLinks({ ids, onEvidence }: { ids: readonly string[]; onEvidence(id: string): void }) {
  if (!ids.length) return null;
  return <span className="rr-evidence-links" aria-label="原文证据">
    {ids.map((id, index) => <button key={id} className="rr-cite" type="button" title={`定位证据 ${index + 1}`} onClick={() => onEvidence(id)}><Quote size={12} aria-hidden="true" />证据 {index + 1}</button>)}
  </span>;
}

export function ContentBlocks({ blocks, onEvidence, className = "" }: { blocks: readonly ContentBlock[]; onEvidence(id: string): void; className?: string }) {
  return <div className={`rr-content-blocks ${className}`}>{blocks.map((block) => {
    switch (block.kind) {
      case "text":
        return <div key={block.id} className="rr-content-part"><p>{block.text}</p><EvidenceLinks ids={block.evidenceIds} onEvidence={onEvidence} /></div>;
      case "list": {
        const items = block.items.map((item, index) => <li key={`${block.id}-${index}`}>{item}</li>);
        return <div key={block.id} className="rr-content-part">{block.ordered ? <ol>{items}</ol> : <ul>{items}</ul>}<EvidenceLinks ids={block.evidenceIds} onEvidence={onEvidence} /></div>;
      }
      case "quote":
        return <blockquote key={block.id}><Quote size={18} aria-hidden="true" /><p>{block.exactText}</p><cite>{block.attribution}</cite></blockquote>;
      case "formula":
        return <figure key={block.id} className="rr-formula"><Formula latex={block.latex} label={block.spokenText} /><figcaption>{block.spokenText}</figcaption><EvidenceLinks ids={block.evidenceIds} onEvidence={onEvidence} /></figure>;
      case "figure":
        return <ReadingFigure key={`${block.id}-${block.assetRef}`} block={block} />;
      case "table":
        return <div key={block.id} className="rr-content-part"><div className="rr-table-scroll"><table><thead><tr>{block.columns.map((column, index) => <th key={`${block.id}-c${index}`} scope="col">{column}{block.units.at(index) ? <small>（{block.units.at(index)}）</small> : null}</th>)}</tr></thead><tbody>{block.rows.map((row, rowIndex) => <tr key={`${block.id}-r${rowIndex}`}>{row.map((cell, cellIndex) => <td key={`${block.id}-${rowIndex}-${cellIndex}`}>{cell}</td>)}</tr>)}</tbody></table></div><EvidenceLinks ids={block.evidenceIds} onEvidence={onEvidence} /></div>;
      case "comparison":
        return <div key={block.id} className="rr-comparison"><div className="rr-table-scroll"><table><thead><tr><th scope="col">比较项</th>{block.items.map((item, index) => <th key={`${block.id}-i${index}`} scope="col">{item.label}</th>)}</tr></thead><tbody>{block.dimensions.map((dimension, index) => <tr key={`${block.id}-d${index}`}><th scope="row">{dimension}</th>{block.items.map((item, itemIndex) => <td key={`${block.id}-${index}-${itemIndex}`}>{item.values.at(index) ?? "未提供"}</td>)}</tr>)}</tbody></table></div>{block.conditions.length ? <p className="rr-caption">比较条件：{block.conditions.join("；")}</p> : null}<EvidenceLinks ids={block.evidenceIds} onEvidence={onEvidence} /></div>;
      case "worked_steps":
        return <ol key={block.id} className="rr-worked-steps">{block.steps.map((step) => <li key={step.id}><strong>{step.instruction}</strong><p>{step.result}</p><span className="rr-caption">{step.reason}</span><EvidenceLinks ids={step.evidenceIds} onEvidence={onEvidence} /></li>)}</ol>;
    }
  })}</div>;
}

export function EmptyState({ title, children }: { title: string; children: ReactNode }) {
  return <div className="rr-empty"><ArrowUpRight size={24} aria-hidden="true" /><h3>{title}</h3><p>{children}</p></div>;
}
