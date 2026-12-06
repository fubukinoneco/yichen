import { createContext, useCallback, useContext, useRef, useState, type KeyboardEvent, type MouseEvent, type ReactNode } from "react";
import { createPortal } from "react-dom";
import {
  conversationWebAddress, openConversationExternalUrl, type ConversationAttachmentTarget, type ConversationFileAction,
  type NativeAttachmentTarget,
} from "../platform/conversation-desktop-targets.js";
import { ContextMenuLayer, type ContextMenuCommand } from "../ui/context-menu-layer.js";
import "./conversation-targets.css";
import { parseWorkbenchConversationLink, type WorkbenchConversationLink } from "../platform/workbench-conversation-link.js";

export const ConversationTargets = createContext<Readonly<{
  openLink?: (url: string) => Promise<void>;
  openConversation?: (target: WorkbenchConversationLink) => Promise<void>;
  openAttachment?: (attachment: NativeAttachmentTarget, save?: () => Promise<unknown>) => void;
  fileAction?: (attachment: ConversationAttachmentTarget, action: ConversationFileAction) => Promise<void>;
}> | null>(null);

type TextLink = Readonly<{ label: string; url: string; address: string; start: number; end: number; conversation?: WorkbenchConversationLink }>;
const linkPattern = /\[([^\]\n]{1,300})\]\((?=(?:https?|yichen):\/\/)|(?:https?|yichen):\/\/[^\s<>\x00-\x1f\x7f\u3000-\u303f\uff01\uff0c\uff1b\uff1f]+/giu;

function bareUrl(value: string): string {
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
    const conversation = parseWorkbenchConversationLink(url);
    const address = conversation === null ? conversationWebAddress(url) : url;
    if (address !== null) links.push({ label: match[1] ?? url, url, address, start,
      ...(conversation === null ? {} : { conversation }),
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
    if (link.conversation && targets.openConversation) {
      parts.push(<InternalConversationLink key={link.start} link={link} target={link.conversation} open={targets.openConversation} />);
    } else if (!link.conversation && targets.openLink) {
      parts.push(<ConversationLink key={link.start} link={link} open={targets.openLink} />);
    } else parts.push(text.slice(link.start, link.end));
    offset = link.end;
  }
  parts.push(text.slice(offset));
  return <>{parts}</>;
}

function InternalConversationLink({ link, target, open }: Readonly<{ link: TextLink; target: WorkbenchConversationLink;
  open: (value: WorkbenchConversationLink) => Promise<void> }>) {
  const menu = useTargetMenu(link.url);
  return <><button type="button" role="link" className="conversation-target-link" title={link.url}
    onClick={() => menu.run(() => open(target), "无法打开该对话：目标不存在、已变更或当前无权访问。")}>{link.label}</button>{menu.overlay}</>;
}

function ConversationLink({ link, open }: Readonly<{ link: TextLink; open: (url: string) => Promise<void> }>) {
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
      onKeyDown={(event) => target.onKeyDown(event, commands)}>{link.label}</button>
    {target.overlay}
  </>;
}

const attachmentCommands = [
  ["copy", "复制文件", "无法复制文件"],
  ["open", "用系统默认应用打开", "无法用系统默认应用打开此文件"],
  ["reveal", "在资源管理器中显示", "无法在资源管理器中显示此文件"],
] as const;

export function ConversationFileTarget({ attachment, name, children }: Readonly<{
  attachment: ConversationAttachmentTarget;
  name: string;
  children: ReactNode;
}>) {
  const act = useContext(ConversationTargets)?.fileAction;
  const target = useTargetMenu(name);
  if (act === undefined) return children;
  const commands = attachmentCommands.map(([action, label, failure]) => ({
    commandId: action, label, run: () => target.run(() => act(attachment, action), failure),
  }));
  return <div className="conversation-file-target" onContextMenu={(event) => target.onContextMenu(event, commands)}
    onKeyDown={(event) => target.onKeyDown(event, commands)}>
    {children}{target.overlay}
  </div>;
}

function useTargetMenu(label: string) {
  const [menu, setMenu] = useState<Readonly<{
    anchor: HTMLElement; x: number; y: number; commands: readonly ContextMenuCommand[];
  }> | null>(null);
  const close = useCallback(() => setMenu(null), []);
  const [error, setError] = useState<string | null>(null);
  const running = useRef(false);
  async function run(operation: () => Promise<void>, failure: string) {
    if (running.current) return;
    running.current = true;
    setError(null);
    try { await operation(); }
    catch { setError(failure); }
    finally { running.current = false; }
  }
  function open(event: MouseEvent<HTMLElement> | KeyboardEvent<HTMLElement>, commands: readonly ContextMenuCommand[], point?: { x: number; y: number }) {
    if (event.defaultPrevented) return;
    event.preventDefault();
    event.stopPropagation();
    const ElementClass = event.currentTarget.ownerDocument.defaultView?.Element;
    const anchor = ElementClass !== undefined && event.target instanceof ElementClass
      ? event.target.closest<HTMLElement>("button, [href], [tabindex]") ?? event.currentTarget : event.currentTarget;
    const rect = anchor.getBoundingClientRect();
    setMenu({ anchor, x: point?.x ?? rect.left, y: point?.y ?? rect.bottom, commands });
  }
  return {
    run: (operation: () => Promise<void>, failure: string) => { void run(operation, failure); },
    onContextMenu: (event: MouseEvent<HTMLElement>, commands: readonly ContextMenuCommand[]) =>
      open(event, commands, event.clientX || event.clientY ? { x: event.clientX, y: event.clientY } : undefined),
    onKeyDown: (event: KeyboardEvent<HTMLElement>, commands: readonly ContextMenuCommand[]) => {
      if (event.key === "ContextMenu" || event.shiftKey && event.key === "F10") open(event, commands);
    },
    overlay: <>{menu === null ? null : createPortal(<ContextMenuLayer keyboardAnchor={menu.anchor} onClose={close}
      state={{ x: menu.x, y: menu.y, commands: menu.commands, label }} />, menu.anchor.ownerDocument.body)}
      {error === null ? null : <span className="conversation-target-error" role="status">{error}</span>}</>,
  };
}
