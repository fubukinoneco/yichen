import { Check, Copy, Square, SquareCheck } from "lucide-react";
import { Marked, type MarkedToken, type Token, Tokenizer, type TokenizerExtension, type Tokens } from "marked";
import { type CSSProperties, Fragment, memo, type ReactNode, useEffect, useRef, useState } from "react";
import { designTextPalette, type DesignTextTone } from "./conversation-design-color.js";
import { ConversationText, ConversationTextLink } from "./conversation-targets.js";
import { ConversationExpression, ConversationMath, type ExpressionScope } from "./expression/document.js";
import "./conversation-markdown.css";

const headings = ["h1", "h2", "h3", "h4", "h5", "h6"] as const;
const richTextLimit = 32_768;
const richTokenBudget = 2_048;
const literalWindowsPath = /^(?:[A-Za-z]:[\\/]|\\\\[A-Za-z0-9.-]+\\)[^\r\n<>:"|?*]*$/u;

const inlineMath: TokenizerExtension = {
  name: "ycMath", level: "inline",
  start(source) { return source.search(/\\(?:\(|\[)/u); },
  tokenizer(source) {
    if (this.lexer.state.inLink || this.lexer.state.inRawBlock) return undefined;
    const match = /^\\(?:\(([^\n]{1,1024}?)\\\)|\[([\s\S]{1,1024}?)\\\])/u.exec(source);
    return match ? { type: "ycMath", raw: match[0], text: match[1] ?? match[2], display: match[2] !== undefined } : undefined;
  },
};

export const conversationCitationMarkerPrefix = "[[cite:web-source:";
const citationPattern = /^\[\[cite:(web-source:[0-9a-f]{64})\]\]/u;
type CitationToken = Readonly<{ type: "conversationCitation"; raw: string; sourceRef: string }>;

function insideUnparsedLinkLabel(tokens: readonly Token[], suffix: string): boolean {
  // Deeply nested brackets can make Marked leave a would-be link label as plain text.
  if (!/^[^\r\n]*\][ \t]*(?:\(|\[)/u.test(suffix)) return false;
  let closing = 0;
  for (let index = tokens.length - 1; index >= 0; index--) {
    const token = tokens[index]!;
    if (token.type === "br") break;
    if (token.type !== "text") continue;
    for (let offset = token.raw.length - 1; offset >= 0; offset--) {
      switch (token.raw[offset]) {
        case "\n": return false;
        case "]": closing++; break;
        case "[": if (closing === 0) return true; closing--; break;
      }
    }
  }
  return false;
}

const tightCjkLabel = /^\*\*([\p{L}\p{N}][\p{L}\p{M}\p{N}\p{Zs}（）()、，：；。！？·.-]{0,126}[：；，。！？、])\*\*(?=[\p{L}\p{N}])/u;
const hasHan = /\p{Script=Han}/u;

function insideUnparsedCodeOrMath(tokens: readonly Token[]): boolean {
  let sameLine = true;
  let inlineClosings = 0;
  let displayClosings = 0;
  for (let index = tokens.length - 1; index >= 0; index--) {
    const token = tokens[index]!;
    // Complete code spans and formulas are consumed as their own tokens.
    if (token.type === "text" && token.raw.includes("`")) return true;
    if (token.raw.includes("\n")) sameLine = false;
    if (token.type !== "escape") continue;
    if (token.raw === "\\]") displayClosings++;
    else if (token.raw === "\\[" && displayClosings-- === 0) return true;
    else if (sameLine && token.raw === "\\)") inlineClosings++;
    else if (sameLine && token.raw === "\\(" && inlineClosings-- === 0) return true;
  }
  return false;
}

const inlineCjkStrong: TokenizerExtension = {
  name: "conversationCjkStrong",
  level: "inline",
  tokenizer(source, tokens): Tokens.Strong | undefined {
    if (!source.startsWith("**") || this.lexer.state.inLink || this.lexer.state.inRawBlock ||
        tokens.at(-1)?.raw.endsWith("*")) return undefined;
    // CommonMark cannot close this punctuation-adjacent run without a space before the next word.
    const match = tightCjkLabel.exec(source);
    if (match === null || match[1] === undefined || !hasHan.test(match[1]) || insideUnparsedCodeOrMath(tokens) ||
        insideUnparsedLinkLabel(tokens, source.slice(match[0].length))) return undefined;
    const label = match[1];
    return { type: "strong", raw: match[0], text: label, tokens: this.lexer.inlineTokens(label) };
  },
};

const inlineCitation: TokenizerExtension = {
  name: "conversationCitation",
  level: "inline",
  start(source) {
    if (!this.lexer.state.inLink && !this.lexer.state.inRawBlock) return source.indexOf(conversationCitationMarkerPrefix);
  },
  tokenizer(source, tokens): CitationToken | undefined {
    if (this.lexer.state.inLink || this.lexer.state.inRawBlock) return undefined;
    const match = citationPattern.exec(source);
    if (match?.[1] === undefined || insideUnparsedLinkLabel(tokens, source.slice(match[0].length))) return undefined;
    return { type: "conversationCitation", raw: match[0], sourceRef: match[1] };
  },
};

type DesignTextColorToken = Readonly<{ type: "designTextColor"; raw: string; text: string; tone: DesignTextTone }>;
const designTextToneStart = new RegExp(`:(?:${Object.keys(designTextPalette).join("|")})\\[`, "u");
const designTextColorMarker = /^:([a-z]{3,6})\[([\p{L}\p{M}\p{N}\p{Zs}·、，。；：！？（）.,;:!?()+%-]{1,32})\](?![ \t]*[\[(])/u;

function isDesignTextTone(value: string): value is DesignTextTone {
  return Object.hasOwn(designTextPalette, value);
}

export function isDesignTextColorToken(token: Token): token is DesignTextColorToken {
  return token.type === "designTextColor";
}

const inlineDesignTextColor: TokenizerExtension = {
  name: "designTextColor",
  level: "inline",
  start(source) { return source.search(designTextToneStart); },
  tokenizer(source, tokens): DesignTextColorToken | undefined {
    if (!source.startsWith(":") || this.lexer.state.inLink || this.lexer.state.inRawBlock) return undefined;
    const match = designTextColorMarker.exec(source);
    const tone = match?.[1], text = match?.[2];
    if (!match || !tone || text === undefined || !isDesignTextTone(tone) || text !== text.trim() || !/[\p{L}\p{N}]/u.test(text)) return undefined;
    if (Object.hasOwn(this.lexer.tokens.links, text.toLowerCase().replace(/\s+/gu, " ")) || insideUnparsedCodeOrMath(tokens) ||
        insideUnparsedLinkLabel(tokens, source.slice(match[0].length))) return undefined;
    return { type: "designTextColor", raw: match[0], text, tone };
  },
};

export type ConversationCitationProjection = Readonly<{
  references: ReadonlyMap<string, number>;
  open: (sourceRef: string) => Promise<void>;
}>;
type RenderTargets = Readonly<{
  links: boolean;
  citations: ConversationCitationProjection | undefined;
  streaming?: boolean;
  shared?: boolean;
}>;

type SharedTextProjection = Readonly<{ complete: boolean; expressionIdentity?: string }>;

export const ConversationMarkdown = memo(function ConversationMarkdown({
  text,
  linkTargets,
  citations,
  expression,
  shared,
  designTextColors,
}: Readonly<{ text: string; linkTargets?: boolean; citations?: ConversationCitationProjection | undefined;
  expression?: ExpressionScope | undefined; shared?: SharedTextProjection; designTextColors?: boolean }>) {
  if (text === "") return null;
  if (shared !== undefined) {
    if (!shared.complete || literalWindowsPath.test(text)) return <p>{text}</p>;
    const targets = { links: linkTargets === true, citations: undefined, shared: true } as const;
    if (shared.expressionIdentity !== undefined && /^```yc1[ \t]*\r?$/mu.test(text)) {
      const scope = { identity: shared.expressionIdentity, streaming: false, shared: true } as const;
      return <ExpressionDocument key={scope.identity} text={text} scope={scope} {...targets} />;
    }
    return renderSharedConversationMarkdown(text, targets);
  }
  const links = linkTargets !== false;
  if (expression) {
    return <ExpressionDocument key={expression.identity} text={text} scope={expression} links={links} citations={citations}
      designTextColors={designTextColors === true} />;
  }
  return <div className="conversation-markdown">{renderConversationMarkdown(text, { links, citations })}</div>;
});

export function conversationMarkdownCitationRefs(text: string): readonly string[] {
  if (text.length > richTextLimit || !text.includes(conversationCitationMarkerPrefix)) return [];
  const refs = new Set<string>();
  try {
    lexConversationMarkdown(text, (token) => { if (isCitationToken(token)) refs.add(token.sourceRef); });
    return [...refs];
  } catch {
    return [];
  }
}

function isCitationToken(token: Token): token is CitationToken {
  return token.type === "conversationCitation";
}

function renderConversationMarkdown(text: string, targets: RenderTargets): ReactNode {
  const { links } = targets;
  if (text.length > richTextLimit) return <p>{displayText(text, links)}</p>;
  try {
    // Only lexer tokens cross the boundary. The renderer never installs HTML or resource URLs.
    return renderBlocks(lexConversationMarkdown(text), targets);
  } catch {
    return <p>{displayText(text, links)}</p>;
  }
}

function hasSharedFormatting(tokens: readonly Token[], links: boolean): boolean {
  return tokens.some((value) => {
    if (value.type === "ycMath") return true;
    const token = value as MarkedToken;
    switch (token.type) {
      case "paragraph":
      case "text":
        return token.tokens !== undefined && hasSharedFormatting(token.tokens, links);
      case "link":
      case "image":
      case "html":
        return links;
      case "heading":
      case "blockquote":
      case "list":
      case "code":
      case "table":
      case "hr":
      case "strong":
      case "em":
      case "del":
      case "codespan":
      case "escape":
        return true;
      default:
        return false;
    }
  });
}

function renderSharedConversationMarkdown(text: string, targets: RenderTargets): ReactNode {
  if (text.length <= richTextLimit) {
    try {
      const tokens = lexConversationMarkdown(text, undefined, { math: true });
      if (hasSharedFormatting(tokens, targets.links)) {
        return <div className="conversation-markdown">{renderBlocks(tokens, targets)}</div>;
      }
    } catch {
      // Keep the original text when the lexer or its budgets reject a network message.
    }
  }
  return <p>{displayText(text, targets.links)}</p>;
}

export function lexConversationMarkdown(text: string, visit?: (token: Token) => void,
  { math = false, designTextColors = false }: Readonly<{ math?: boolean; designTextColors?: boolean }> = {}): Token[] {
  let tableBudget = richTokenBudget;
  const markdown = new Marked({
    gfm: true,
    breaks: true,
    extensions: [inlineCjkStrong, ...(text.includes(conversationCitationMarkerPrefix) ? [inlineCitation] : []),
      ...(math ? [inlineMath] : []), ...(designTextColors ? [inlineDesignTextColor] : [])],
    tokenizer: {
      table(source) {
        const matched = this.rules.block.table.exec(source)?.[0];
        if (matched !== undefined) {
          const lines = matched.trimEnd().split("\n");
          const columns = 1 + (lines[0]?.match(/\|/gu)?.length ?? 0);
          // Marked pads short rows to the header width. Bound that expansion before it allocates cells.
          tableBudget -= columns * lines.length;
          if (tableBudget < 0) throw new RangeError("Conversation Markdown table budget");
        }
        return false;
      },
    },
  });
  const tokens = markdown.lexer(text);
  let remaining = richTokenBudget;
  markdown.walkTokens(tokens, (value) => {
    const token = value as MarkedToken;
    remaining -= token.type === "table" ? (token.header.length + 1) * (token.rows.length + 1) : 1;
    if (remaining < 0) throw new RangeError("Conversation Markdown token budget");
    visit?.(value);
  });
  return tokens;
}

type SealedPrefix = { text: string; tokens: Token[]; designTextColors: boolean };

// Only top-level, explicitly closed versioned fences can end a stable streaming prefix.
// A final snapshot is lexed afresh: later reference definitions may affect earlier Markdown.
function expressionTokens(source: string, previous: SealedPrefix | null, designTextColors = false) {
  const text = source.replace(/\r\n?/gu, "\n");
  const prefix = previous && previous.designTextColors === designTextColors && text.startsWith(previous.text)
    ? previous : { text: "", tokens: [], designTextColors };
  const tokens = [...prefix.tokens];
  let offset = prefix.text.length;
  let sealed = prefix;
  let count = tokens.filter(token => token.type === "code" && token.lang === "yc1").length;
  while (offset < text.length && count < 16 && offset < 160 * 1024) {
    const page = text.slice(offset, offset + richTextLimit);
    const last = offset + page.length === text.length;
    const start = offset;
    let batch: Token[];
    try { batch = lexConversationMarkdown(page, undefined, { math: true, designTextColors }); }
    catch { break; }
    for (const token of batch) {
      if (!text.startsWith(token.raw, offset)) break;
      const end = offset + token.raw.length;
      tokens.push(token);
      offset = end;
      if (token.type !== "code" || token.lang !== "yc1" || !/^```yc1[ \t]*\n/u.test(token.raw)) continue;
      if (++count > 16) break;
      if (/\n```[ \t]*\n*$/u.test(token.raw) && (token.raw.endsWith("\n") || text[end] === "\n")) {
        sealed = { text: text.slice(0, end), tokens: [...tokens], designTextColors };
      }
    }
    if (last) break;
    // Never interpret the second half of a cut Markdown block as a fresh document.
    offset = sealed.text.length;
    tokens.length = sealed.tokens.length;
    if (offset <= start) break;
  }
  return { sealed, tokens, rest: text.slice(offset) };
}

export type DeliverySpec = Readonly<{
  ref: string; side?: "left" | "right"; text?: string; caption?: string;
}>;

// The marker positions an existing delivery. Neither the source URL nor a path is model-supplied here.
export function deliverySpec(source: string): DeliverySpec | null {
  if (source.length > 8192 || !source.includes('"media"')) return null;
  try {
    const item = JSON.parse(source);
    if (item?.type !== "media" || typeof item.ref !== "string" ||
        !/^(?:att_[0-9a-f]{32}|artifact:[0-9a-f]{64})$/u.test(item.ref) ||
        (item.version !== undefined && item.version !== 1) ||
        !Object.keys(item).every(key => ["type", "ref", "version", "side", "text", "caption"].includes(key))) return null;
    const { ref, side, text, caption } = item;
    if (caption !== undefined && (typeof caption !== "string" || !caption.trim() ||
        [...caption].length > 120 || /[\p{Cc}\p{Cs}\u2028\u2029]/u.test(caption))) return null;
    if (side !== undefined || text !== undefined) {
      if ((side !== "left" && side !== "right") || typeof text !== "string" || !text.trim() ||
          [...text].length > 600 || /[\p{Cc}\p{Cs}]/u.test(text.replace(/\r?\n/gu, ""))) return null;
    }
    return { ref, ...(side ? { side, text: text.trim() } : {}), ...(caption ? { caption: caption.trim() } : {}) };
  } catch { return null; }
}

export function deliveryRef(source: string): string | null {
  return deliverySpec(source)?.ref ?? null;
}

const mediaNarrativeMarkdown = new Marked({
  gfm: false,
  extensions: [inlineCjkStrong],
  tokenizer: {
    // Underscores in classroom questions are answer blanks, not emphasis delimiters.
    emStrong(source) { return source.startsWith("_") ? undefined : false; },
  },
});

const designMediaNarrativeMarkdown = new Marked({
  gfm: true,
  extensions: [inlineCjkStrong, inlineMath, inlineDesignTextColor],
  tokenizer: {
    emStrong(source, masked, previous) {
      if (source.startsWith("_")) return undefined;
      // Scan links, code and formulas across lines, while keeping emphasis itself line-local.
      const end = source.indexOf("\n");
      return end === -1 ? false : Tokenizer.prototype.emStrong.call(this, source.slice(0, end),
        masked.slice(-source.length, end - source.length), previous);
    },
  },
});

export type MediaNarrativeRun = Readonly<{ text: string; bold?: true; italic?: true; tone?: DesignTextTone }>;

function mediaEmphasis(tokens: readonly Token[], style: Omit<MediaNarrativeRun, "text"> = {}): MediaNarrativeRun[] {
  return tokens.flatMap((value) => {
    if (isDesignTextColorToken(value)) return [{ ...style, text: value.text, tone: value.tone }];
    const token = value as MarkedToken;
    if (token.type === "strong") return mediaEmphasis(token.tokens, { ...style, bold: true });
    if (token.type === "em") return mediaEmphasis(token.tokens, { ...style, italic: true });
    return [{ ...style, text: token.type === "escape" && token.text === "*" ? token.text : token.raw }];
  });
}

// A media narrative has no block grammar or active targets. Keep each authored line boundary.
export function mediaNarrativeRuns(text: string, designTextColors = false): readonly MediaNarrativeRun[] {
  const source = text.replace(/\r\n/gu, "\n");
  try {
    if (designTextColors) {
      const { Lexer, defaults } = designMediaNarrativeMarkdown;
      return mediaEmphasis(Lexer.lexInline(source, defaults));
    }
    const { Lexer, defaults } = mediaNarrativeMarkdown;
    return source.split(/(\n)/u).flatMap(line => line === "\n" ? [{ text: line }] : mediaEmphasis(Lexer.lexInline(line, defaults)));
  } catch { return [{ text: source }]; }
}

function DesignTextColor({ text, tone }: Readonly<{ text: string; tone: DesignTextTone }>) {
  const { light, dark } = designTextPalette[tone];
  return <span className="conversation-design-text-color" style={{
    "--design-ink-light": light, "--design-ink-dark": dark,
  } as CSSProperties}>{text}</span>;
}

function MediaNarrative({ text, designTextColors }: Readonly<{ text: string; designTextColors: boolean }>) {
  return <p className="conversation-media-narrative">{mediaNarrativeRuns(text, designTextColors).map((run, index) => {
    let node: ReactNode = run.tone ? <DesignTextColor text={run.text} tone={run.tone} /> : run.text;
    if (run.bold) node = <strong>{node}</strong>;
    if (run.italic) node = <em>{node}</em>;
    return <Fragment key={index}>{node}</Fragment>;
  })}</p>;
}

function InlineDelivery({ spec, narrative, children }: Readonly<{ spec: DeliverySpec; narrative: ReactNode; children: ReactNode }>) {
  return <div className="conversation-inline-delivery">
    {narrative || spec.caption ? <div className="conversation-media-pair" data-side={spec.side}>
      <div className="conversation-media-pair__visual">{children}
        {spec.caption && <div className="conversation-media-pair__caption">{spec.caption}</div>}
      </div>
      {narrative}
    </div> : children}
  </div>;
}

// A marker may move an existing delivery, never fetch one. The same top-level
// lexer and budgets govern placement and rendering, including quoted examples.
export function conversationMediaSlots(texts: readonly string[]) {
  const placements = new Map<string, Map<string, ReactNode>>();
  const slots = texts.map(text => {
    const nodes = new Map<string, ReactNode>();
    if (text.includes("```yc1") && text.includes('"media"')) {
      let count = 0;
      for (const token of expressionTokens(text, null).tokens) {
        if (token.type !== "code" || token.lang !== "yc1" || !/^```yc1[ \t]*\n/u.test(token.raw)) continue;
        if (++count > 16) break;
        if (!/\n```[ \t]*\n*$/u.test(token.raw)) continue;
        const ref = deliveryRef(token.text);
        if (ref && !placements.has(ref)) placements.set(ref, nodes);
      }
    }
    return nodes;
  });
  return { slots, place(ref: string, node: ReactNode) {
    const target = placements.get(ref);
    if (!target || target.has(ref)) return false;
    target.set(ref, node);
    return true;
  } };
}

function ExpressionDocument({ text, scope, designTextColors = false, ...targets }: RenderTargets & {
  text: string; scope: ExpressionScope; designTextColors?: boolean;
}) {
  const cache = useRef<SealedPrefix | null>(null);
  const { sealed, tokens, rest } = expressionTokens(text, scope.streaming ? cache.current : null, designTextColors);
  useEffect(() => { cache.current = scope.streaming ? sealed : null; }, [sealed, scope.streaming]);
  const renderTargets = scope.streaming ? { links: false, citations: undefined, streaming: true } : targets;
  let index = 0;
  const shown = new Set<string>();
  return <div className="conversation-markdown">{tokens.map((token, i) => {
    if (token.type === "code" && token.lang === "yc1" && /^```yc1[ \t]*\n/u.test(token.raw) && ++index <= 16) {
      if (/\n```[ \t]*\n*$/u.test(token.raw)) {
        const spec = deliverySpec(token.text);
        if (spec) {
          const { ref } = spec;
          if (scope.shared) return <ConversationCodeBlock key={i} language="yc1" text={token.raw} />;
          const narrative = spec.text ? <MediaNarrative text={spec.text} designTextColors={designTextColors} /> : null;
          // In a document the same asset can illustrate several different explanations.
          // A chat attachment, in contrast, is delivered only once.
          const repeat = shown.has(ref);
          if (repeat && !scope.identity.startsWith("design/")) return narrative ? <Fragment key={i}>{narrative}</Fragment> : null;
          shown.add(ref);
          const key = repeat ? ref + "/" + i : ref;
          const node = scope.streaming ? undefined : scope.media?.get(ref);
          if (node) return <InlineDelivery key={key} spec={spec} narrative={narrative}>{node}</InlineDelivery>;
          return <Fragment key={key}>
            {narrative}
            <small>{scope.streaming ? "等待附件" : scope.identity.startsWith("design/") ?
              "这份课件的素材不可用，请核对素材列表。" : "附件未确认，请查看本轮交付记录。"}</small>
          </Fragment>;
        }
        return <ConversationExpression key={"yc1/" + index + "/" + token.text} index={index}
          scope={scope} source={token.text} fallback={scope.streaming ? null :
            <ConversationCodeBlock language="yc1" text={scope.shared ? token.raw : token.text} />} />;
      }
      if (scope.streaming && !rest && i === tokens.length - 1 && token.text.length <= 16_384 && !/\n`{3,}/u.test(token.raw)) {
        return <span key={i} role="status">正在接收内容…</span>;
      }
    }
    return <Fragment key={i}>{renderBlock(token as MarkedToken, renderTargets, false)}</Fragment>;
  })}{rest && (!scope.streaming || !/(?:`{3,}|~{3,})\s*yc1\b/iu.test(rest)) && <p>{rest}</p>}</div>;
}

function renderBlocks(tokens: readonly Token[], targets: RenderTargets, tight = false): ReactNode {
  return tokens.map((value, index) => (
    <Fragment key={index}>{renderBlock(value as MarkedToken, targets, tight)}</Fragment>
  ));
}

function renderBlock(token: MarkedToken, targets: RenderTargets, tight: boolean): ReactNode {
  switch (token.type) {
    case "space":
      return null;
    case "def":
      return targets.shared ? <p>{token.raw}</p> : null;
    case "paragraph":
      return <p>{renderInline(token.tokens, targets)}</p>;
    case "text": {
      const body = token.tokens === undefined ? displayText(token.text, targets.links) : renderInline(token.tokens, targets);
      return tight ? body : <p>{body}</p>;
    }
    case "heading": {
      const Heading = headings[token.depth - 1] ?? "h6";
      return <Heading>{renderInline(token.tokens, targets)}</Heading>;
    }
    case "blockquote":
      return <blockquote>{renderBlocks(token.tokens, targets)}</blockquote>;
    case "list": {
      const items = token.items.map((item, index) => <li key={index}>{renderBlocks(item.tokens, targets, !token.loose)}</li>);
      return token.ordered ? <ol start={token.start === "" ? undefined : token.start}>{items}</ol> : <ul>{items}</ul>;
    }
    case "checkbox": {
      const Mark = token.checked ? SquareCheck : Square;
      return <span className="conversation-markdown__task" role="img" aria-label={token.checked ? "已完成" : "未完成"}>
        <Mark size={14} aria-hidden="true" />
      </span>;
    }
    case "code": {
      const language = token.lang?.trim().split(/\s+/u, 1)[0];
      if (targets.streaming && language?.toLowerCase() === "yc1") return null;
      const text = targets.shared && language?.toLowerCase() === "yc1" ? token.raw : token.text;
      return <ConversationCodeBlock text={text} language={language} streaming={targets.streaming === true} />;
    }
    case "table":
      return <div className="conversation-markdown__table" role="region" aria-label="回复表格" tabIndex={0}>
        <table>
          <thead><tr>{token.header.map((cell, index) => <th key={index} scope="col" data-align={cell.align ?? undefined}>
            {renderInline(cell.tokens, targets)}
          </th>)}</tr></thead>
          <tbody>{token.rows.map((row, index) => <tr key={index}>
            {row.map((cell, column) => <td key={column} data-align={cell.align ?? undefined}>
              {renderInline(cell.tokens, targets)}
            </td>)}
          </tr>)}</tbody>
        </table>
      </div>;
    case "hr":
      return <hr />;
    default:
      return tight ? renderInlineToken(token, targets) : <p>{renderInlineToken(token, targets)}</p>;
  }
}

function displayText(text: string, links: boolean) {
  return links ? <ConversationText text={text} /> : text;
}

function renderInline(tokens: readonly Token[], targets: RenderTargets): ReactNode {
  const nodes: ReactNode[] = [];
  let text = "";
  const flushText = () => {
    if (text === "") return;
    nodes.push(<Fragment key={nodes.length}>{displayText(text, targets.links)}</Fragment>);
    text = "";
  };
  for (const value of tokens) {
    const token = value as MarkedToken;
    // Scan bare URLs with their surrounding text and the existing punctuation and URL rules.
    if (token.type === "text" && token.tokens === undefined) {
      text += token.text;
    } else if (isCitationToken(value) && (!targets.links || !targets.citations?.references.has(value.sourceRef))) {
      text += value.raw;
    } else if (token.type === "link" && !token.raw.startsWith("[") && !token.raw.startsWith("<")) {
      text += token.raw;
    } else {
      flushText();
      nodes.push(<Fragment key={nodes.length}>{renderInlineToken(value, targets)}</Fragment>);
    }
  }
  flushText();
  return nodes;
}

function renderInlineToken(value: Token, targets: RenderTargets): ReactNode {
  if (isDesignTextColorToken(value)) return <DesignTextColor text={value.text} tone={value.tone} />;
  if (value.type === "ycMath") {
    if (typeof value.text !== "string" || typeof value.display !== "boolean") return value.raw;
    return <ConversationMath tex={value.text} display={value.display} raw={value.raw} />;
  }
  const { links, citations } = targets;
  if (isCitationToken(value)) {
    const ordinal = links ? citations?.references.get(value.sourceRef) : undefined;
    return ordinal === undefined || citations === undefined ? value.raw :
      <ConversationCitation ordinal={ordinal} sourceRef={value.sourceRef} open={citations.open} />;
  }
  const token = value as MarkedToken;
  switch (token.type) {
    case "text":
      return token.tokens === undefined ? displayText(token.text, links) : renderInline(token.tokens, targets);
    case "escape":
      return token.text;
    case "br":
      return targets.shared ? "\n" : <br />;
    case "strong":
      return <strong>{renderInline(token.tokens, targets)}</strong>;
    case "em":
      return <em>{renderInline(token.tokens, targets)}</em>;
    case "del":
      return <del>{renderInline(token.tokens, targets)}</del>;
    case "codespan":
      return <code>{token.text}</code>;
    case "link":
      return links ? <ConversationTextLink url={token.href} fallback={token.raw}>
        {renderInline(token.tokens, { links: false, citations: undefined })}
      </ConversationTextLink> : token.raw;
    default:
      return token.raw;
  }
}

function ConversationCitation({ ordinal, sourceRef, open }: Readonly<{
  ordinal: number; sourceRef: string; open: ConversationCitationProjection["open"];
}>) {
  const flight = useRef(false);
  const [state, setState] = useState<"ready" | "opening" | "failed">("ready");
  const label = `查看来源 ${ordinal}`;
  async function activate() {
    if (flight.current) return;
    flight.current = true;
    setState("opening");
    try { await open(sourceRef); setState("ready"); }
    catch { setState("failed"); }
    finally { flight.current = false; }
  }
  return <><button type="button" className="conversation-markdown__citation" aria-label={label} title={label}
    aria-busy={state === "opening"} disabled={state === "opening"} onClick={() => { void activate(); }}>{ordinal}</button>
    {state === "failed" ? <span className="conversation-target-error" role="status">未能打开来源</span> : null}</>;
}

function ConversationCodeBlock({ text, language, streaming = false }: Readonly<{ text: string; language: string | undefined; streaming?: boolean }>) {
  const [result, setResult] = useState<Readonly<{ text: string; copied: boolean }> | null>(null);
  const copied = result?.text === text ? result.copied : undefined;
  useEffect(() => {
    if (copied !== true) return;
    const timeout = window.setTimeout(() => setResult(null), 1_600);
    return () => window.clearTimeout(timeout);
  }, [copied, result]);

  async function copy() {
    try {
      await navigator.clipboard.writeText(text);
      setResult({ text, copied: true });
    } catch {
      setResult({ text, copied: false });
    }
  }

  return <div className="conversation-markdown__code">
    <div className="conversation-markdown__code-bar">
      <span className="conversation-markdown__language">{language || "代码"}</span>
      {!streaming && copied === false ? <span className="conversation-markdown__copy-error" role="alert">复制失败</span> : null}
      {streaming ? null : <button type="button" className="conversation-markdown__copy" aria-label="复制代码" disabled={text.length === 0}
        title={copied === true ? "已复制" : "复制代码"} onClick={() => { void copy(); }}>
        {copied === true ? <Check size={14} aria-hidden="true" /> : <Copy size={14} aria-hidden="true" />}
      </button>}
      {streaming ? null : <span className="visually-hidden" role="status">{copied === true ? "已复制代码" : ""}</span>}
    </div>
    <pre tabIndex={0} aria-label="代码"><code>{text}</code></pre>
  </div>;
}
