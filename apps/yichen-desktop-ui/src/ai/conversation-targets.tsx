import { createContext, Fragment, useCallback, useContext, useEffect, useRef, useState, type KeyboardEvent, type MouseEvent, type ReactNode } from "react";
import { createPortal } from "react-dom";
import {
  conversationWebAddress, openConversationExternalUrl, type ConversationAttachmentTarget, type ConversationFileAction,
  type NativeAttachmentTarget,
} from "../platform/conversation-desktop-targets.js";
import { ContextMenuLayer, type ContextMenuCommand } from "../ui/context-menu-layer.js";
import "./conversation-targets.css";
import { looksLikeWorkbenchConversationLink, parseWorkbenchConversationLink, WORKBENCH_LINK_LIMIT,
  type WorkbenchConversationLink } from "../platform/workbench-conversation-link.js";

type ConversationTargetActions = Readonly<{
  openLink?: (url: string) => Promise<void>;
  openConversation?: (target: WorkbenchConversationLink, link: string) => Promise<void>;
  openNewConversation?: () => void;
  openAttachment?: (attachment: NativeAttachmentTarget, save?: () => Promise<unknown>) => void;
  fileAction?: (attachment: ConversationAttachmentTarget, action: ConversationFileAction) => Promise<void>;
}>;

export const ConversationTargets = createContext<ConversationTargetActions | null>(null);

type LinkTarget = Readonly<{ url: string; address: string; conversation?: WorkbenchConversationLink;
  conversationProblem?: "invalid" | "too_long" }>;
type TextLink = LinkTarget & Readonly<{ label: string; start: number; end: number }>;
const linkPattern = /\[([^\]\n]{1,300})\]\((?=(?:https?|yichen):\/\/)|(?:https?|yichen):\/\/[^\s<>\x00-\x1f\x7f\u3000-\u303f\uff01\uff0c\uff1b\uff1f]+/giu;

function linkTarget(url: string): LinkTarget | null {
  if (looksLikeWorkbenchConversationLink(url)) {
    if (url.length > WORKBENCH_LINK_LIMIT) return { url: "", address: "", conversationProblem: "too_long" };
    const conversation = parseWorkbenchConversationLink(url);
    return conversation === null ? { url, address: url, conversationProblem: "invalid" } : { url, address: url, conversation };
  }
  const address = conversationWebAddress(url);
  return address === null ? null : { url, address };
}

function bareUrl(value: string): string {
  if (value.length > WORKBENCH_LINK_LIMIT) return value;
  let result = value.replace(/[.,!?;:'"`\u2019\u201d]+$/u, "");
  const pairs = new Map<string, string>([[")", "("], ["]", "["], ["}", "{"]]);
  const balance = new Map<string, number>();
  for (const character of result) {
    const open = pairs.get(character);
    if (open !== undefined) balance.set(open, (balance.get(open) ?? 0) - 1);
    else if (character === "(" || character === "[" || character === "{") balance.set(character, (balance.get(character) ?? 0) + 1);
  }
  while (true) {
    const open = pairs.get(result.at(-1) ?? "");
    if (open === undefined || (balance.get(open) ?? 0) >= 0) return result;
    balance.set(open, (balance.get(open) ?? 0) + 1);
    result = result.slice(0, -1);
  }
}

export function conversationTextLinks(text: string): readonly TextLink[] {
  const links: TextLink[] = [];
  const scan = new RegExp(linkPattern);
  for (let match; (match = scan.exec(text)) !== null;) {
    const start = match.index;
    if (match[1] === undefined && start > 0 && /[A-Za-z0-9_+.:@/\\-]/u.test(text[start - 1]!)) continue;
    let url: string;
    if (match[1] !== undefined) {
      const from = scan.lastIndex;
      let depth = 0;
      let end = from;
      for (; end < text.length && !/[\s<>]/u.test(text[end]!); end++) {
        if (text[end] === "(") depth++;
        else if (text[end] === ")") {
          if (depth === 0) break;
          depth--;
        }
      }
      if (text[end] !== ")") continue;
      url = text.slice(from, end);
      scan.lastIndex = end + 1;
    } else {
      url = bareUrl(match[0]);
    }
    const target = linkTarget(url);
    if (target !== null) links.push({ ...target, label: match[1] ?? (target.conversationProblem === "too_long" ? "过长的对话链接" : url), start,
      end: match[1] === undefined ? start + url.length : scan.lastIndex });
  }
  return links;
}

export function isConversationTextAttachment(name: string, mimeType?: string | null): boolean {
  return mimeType?.startsWith("text/") === true ||
    mimeType === "application/json" || mimeType === "application/xml" || mimeType === "application/yaml" ||
    /\.(?:txt|text|log|md|markdown|html?|xhtml|url|csv|tsv|json|jsonl|xml|ya?ml|toml|ini|cfg|css|svg)$/iu.test(name);
}

export function ConversationText({ text }: Readonly<{ text: string }>) {
  const targets = useContext(ConversationTargets);
  if (!targets?.openLink && !targets?.openConversation) return text;
  const links = conversationTextLinks(text);
  if (links.length === 0) return text;
  let offset = 0;
  const parts: ReactNode[] = [];
  for (const link of links) {
    parts.push(text.slice(offset, link.start));
    parts.push(<Fragment key={link.start}>{renderTarget(link, link.label, targets) ?? text.slice(link.start, link.end)}</Fragment>);
    offset = link.end;
  }
  parts.push(text.slice(offset));
  return <>{parts}</>;
}

export function ConversationTextLink({ url, children, fallback }: Readonly<{ url: string; children: ReactNode; fallback: string }>) {
  const targets = useContext(ConversationTargets);
  if (!targets?.openLink && !targets?.openConversation) return fallback;
  const link = linkTarget(url);
  return (link === null ? null : renderTarget(link, children, targets)) ?? fallback;
}

function renderTarget(link: LinkTarget, label: ReactNode, targets: ConversationTargetActions): ReactNode {
  if (link.conversation !== undefined || link.conversationProblem !== undefined) return targets.openConversation === undefined ? null :
    <InternalConversationLink link={link} open={targets.openConversation} openNew={targets.openNewConversation}>{label}</InternalConversationLink>;
  return targets.openLink === undefined ? null : <ConversationLink link={link} open={targets.openLink}>{label}</ConversationLink>;
}

function InternalConversationLink({ link, open, openNew, children }: Readonly<{ link: LinkTarget;
  open: NonNullable<ConversationTargetActions["openConversation"]>; openNew: (() => void) | undefined; children: ReactNode }>) {
  const menu = useTargetMenu(link.url);
  const failure = link.conversationProblem === "too_long" ? "此对话链接过长，未打开。可以新建对话继续。"
    : link.conversationProblem === "invalid" ? "此对话链接不完整或已损坏，未打开。可以新建对话继续。"
    : "未能打开该对话。链接可能已失效，或当前无法读取该会话。可以新建对话继续。";
  const follow = () => menu.run(async () => {
    if (link.conversation === undefined) throw new Error("invalid_workbench_conversation_reference");
    await open(link.conversation, link.url);
  }, failure);
  const commands = link.conversation === undefined ? [] : [
    { commandId: "open-conversation", label: "打开对话", run: follow },
    { commandId: "copy-conversation-link", label: "复制对话链接", run: () =>
      menu.run(() => navigator.clipboard.writeText(link.url), "无法复制对话链接") },
  ];
  return <><button type="button" role="link" className="conversation-target-link" title={link.url || undefined}
    onClick={follow} onContextMenu={(event) => menu.onContextMenu(event, commands)}
    onKeyDown={(event) => menu.onKeyDown(event, commands)}>{children}</button>{menu.renderOverlay(commands)}
    {menu.error !== null && openNew !== undefined ? <button type="button" className="conversation-target-link" onClick={openNew}>新建对话</button> : null}</>;
}

function ConversationLink({ link, open, children }: Readonly<{ link: LinkTarget; open: (url: string) => Promise<void>; children: ReactNode }>) {
  const target = useTargetMenu(link.url);
  const inSidebar = () => target.run(() => open(link.address), "无法在侧栏打开网址");
  const commands = [
    { commandId: "sidebar", label: "在右侧栏浏览器打开", run: inSidebar },
    { commandId: "external", label: "用系统默认浏览器打开", run: () =>
      target.run(() => openConversationExternalUrl(link.address), "无法打开系统默认浏览器") },
    { commandId: "copy-url", label: "复制网址", run: () =>
      target.run(() => navigator.clipboard.writeText(link.url), "无法复制网址") },
  ];
  return <>
    <button type="button" role="link" className="conversation-target-link" title={link.url}
      onClick={inSidebar} onContextMenu={(event) => target.onContextMenu(event, commands)}
      onKeyDown={(event) => target.onKeyDown(event, commands)}>{children}</button>
    {target.renderOverlay(commands)}
  </>;
}

const attachmentCommands = [
  ["copy", "复制文件", "无法复制文件"],
  ["open", "用系统默认应用打开", "无法用系统默认应用打开此文件"],
  ["reveal", "在资源管理器中显示", "无法在资源管理器中显示此文件"],
] as const;

export function ConversationFileTarget({ attachment, name, children, save, open, reveal, preview, previewLabel = "预览",
  previewOriginal }: Readonly<{
  attachment?: ConversationAttachmentTarget | undefined;
  save?: (() => Promise<unknown>) | undefined;
  open?: (() => Promise<void>) | undefined;
  reveal?: (() => Promise<void>) | undefined;
  preview?: (() => void) | undefined;
  previewLabel?: string;
  previewOriginal?: (() => void) | undefined;
  name: string;
  children: ReactNode;
}>) {
  const act = useContext(ConversationTargets)?.fileAction;
  const identity = JSON.stringify([name, attachment?.kind, attachment?.id, attachment?.kind === "native" ? attachment.requestId : null,
    act !== undefined, open !== undefined, reveal !== undefined, save !== undefined, preview !== undefined, previewOriginal !== undefined]);
  const target = useTargetMenu(name, identity);
  const commands: ContextMenuCommand[] = act === undefined || attachment === undefined ? [] : attachmentCommands.map(([action, label, failure]) => ({
    commandId: action, label, run: () => target.run(() => act(attachment, action), failure),
  }));
  if (open && !attachment) commands.push({ commandId: "open", label: "用系统默认应用打开",
    run: () => target.run(open, "无法用系统默认应用打开此文件") });
  if (preview) commands.push({ commandId: "preview", label: previewLabel, run: preview });
  if (previewOriginal) commands.push({ commandId: "preview-original", label: "查看完整原件", run: previewOriginal });
  if (save) commands.push({ commandId: "save-as", label: "另存为",
    run: () => target.run(async () => { await save(); }, "未能确认保存结果，请先核对目标位置") });
  if (reveal && !attachment) commands.push({ commandId: "reveal", label: "在资源管理器中显示",
    run: () => target.run(reveal, "未能定位原件") });
  if (!commands.length) return children;
  return <div className="conversation-file-target" tabIndex={-1} onContextMenu={(event) => target.onContextMenu(event, commands)}
    onKeyDown={(event) => target.onKeyDown(event, commands)}>
    {children}{target.renderOverlay(commands)}
  </div>;
}

const menuAnchorSelector = "button:not(:disabled), [href], audio[controls], video[controls], [tabindex]";

export function useTargetMenu(label: string, identity = label) {
  const [menu, setMenu] = useState<Readonly<{
    identity: string; anchor: HTMLElement; x: number; y: number; commands: readonly ContextMenuCommand[];
  }> | null>(null);
  const close = useCallback(() => setMenu(null), []);
  const [failure, setFailure] = useState<Readonly<{ identity: string; message: string }> | null>(null);
  const error = failure?.identity === identity ? failure.message : null;
  const running = useRef(false);
  useEffect(() => {
    if (menu !== null && menu.identity !== identity) close();
  }, [close, identity, menu]);
  async function run(operation: () => Promise<void>, message: string) {
    if (running.current) return;
    running.current = true;
    setFailure(null);
    try { await operation(); }
    catch { setFailure({ identity, message }); }
    finally { running.current = false; }
  }
  function open(event: MouseEvent<HTMLElement> | KeyboardEvent<HTMLElement>, commands: readonly ContextMenuCommand[], point?: { x: number; y: number }) {
    if (event.defaultPrevented || commands.length === 0) return;
    const { currentTarget, target } = event;
    const ElementClass = currentTarget.ownerDocument.defaultView?.Element;
    // A menu item can bubble here through React's portal tree, but is not the target.
    if (ElementClass === undefined || !(target instanceof ElementClass) || !currentTarget.contains(target)) return;
    event.preventDefault();
    event.stopPropagation();
    const closest = target.closest<HTMLElement>(menuAnchorSelector);
    const anchor = closest !== null && currentTarget.contains(closest) ? closest : currentTarget;
    const rect = anchor.getBoundingClientRect();
    setMenu({ identity, anchor, x: point?.x ?? rect.left, y: point?.y ?? rect.bottom, commands });
  }
  function renderOverlay(commands = menu?.commands ?? []): ReactNode {
    const active = menu?.identity === identity && menu.anchor.isConnected && commands.length > 0 ? menu : null;
    return <>{active === null ? null : createPortal(<ContextMenuLayer keyboardAnchor={active.anchor} onClose={close}
      state={{ x: active.x, y: active.y, label, commands: commands.map((command) => ({
        ...command,
        run: () => {
          active.anchor.focus({ preventScroll: true });
          command.run();
        },
      })) }} />, active.anchor.ownerDocument.body)}
      {error === null ? null : <span className="conversation-target-error" role="status">{error}</span>}</>;
  }
  return {
    error,
    run: (operation: () => Promise<void>, failure: string) => { void run(operation, failure); },
    onContextMenu: (event: MouseEvent<HTMLElement>, commands: readonly ContextMenuCommand[]) =>
      open(event, commands, event.clientX || event.clientY ? { x: event.clientX, y: event.clientY } : undefined),
    onKeyDown: (event: KeyboardEvent<HTMLElement>, commands: readonly ContextMenuCommand[]) => {
      if (event.key === "ContextMenu" || event.shiftKey && event.key === "F10") open(event, commands);
    },
    get overlay() { return renderOverlay(); },
    renderOverlay,
  };
}
