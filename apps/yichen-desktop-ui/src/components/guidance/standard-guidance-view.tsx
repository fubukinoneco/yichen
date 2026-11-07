import createDOMPurify from "dompurify";
import { marked } from "marked";
import { useEffect, useMemo, useRef, useState } from "react";

import {
  standardGuidanceFailureMessage,
  standardGuidanceRuntime,
  type StandardGuidanceCatalog,
  type StandardGuidanceReading,
  type StandardGuidanceRuntimePort,
} from "../../platform/standard-guidance-runtime.js";
import "./standard-guidance.css";

type Selection = Readonly<{ locator: string; purpose?: string }>;
export function StandardGuidanceContent({ reading }: Readonly<{ reading: StandardGuidanceReading }>) {
  const html = useMemo(() => {
    if (typeof window === "undefined") return null;
    const source = marked.parse(reading.content, { async: false, gfm: true }) as string;
    return createDOMPurify(window).sanitize(source, {
      USE_PROFILES: { html: true },
      FORBID_TAGS: ["img", "iframe", "form", "input", "button", "style"],
      FORBID_ATTR: ["style"],
    });
  }, [reading.content]);
  return html === null ? (
    <pre className="standard-guidance-content">{reading.content}</pre>
  ) : (
    // The only HTML input is the same-source whole block, parsed and sanitized above.
    <div className="standard-guidance-content" dangerouslySetInnerHTML={{ __html: html }} />
  );
}

export function StandardGuidanceView({
  guideId,
  purpose,
  port = standardGuidanceRuntime,
}: Readonly<{ guideId: string; purpose?: string; port?: StandardGuidanceRuntimePort }>) {
  const [selection, setSelection] = useState<Selection>({ locator: guideId, ...(purpose === undefined ? {} : { purpose }) });
  const [catalog, setCatalog] = useState<StandardGuidanceCatalog | null>(null);
  const [reading, setReading] = useState<StandardGuidanceReading | null>(null);
  const [error, setError] = useState<unknown>(null);
  const [busy, setBusy] = useState(true);
  const [retry, setRetry] = useState(0);
  const contentRef = useRef<HTMLElement>(null);
  useEffect(() => {
    setSelection((current) => current.locator === guideId && current.purpose === purpose
      ? current
      : { locator: guideId, ...(purpose === undefined ? {} : { purpose }) });
  }, [guideId, purpose]);
  useEffect(() => {
    let active = true;
    void port.catalog().then((value) => { if (active) setCatalog(value); }, (failure: unknown) => { if (active) setError(failure); });
    return () => { active = false; };
  }, [port, retry]);
  useEffect(() => {
    let active = true;
    setBusy(true);
    setError(null);
    setReading(null);
    void port.read(selection.locator, selection.purpose).then((value) => {
      if (!active) return;
      setReading(value);
      setBusy(false);
      contentRef.current?.scrollTo(0, 0);
    }, (failure: unknown) => {
      if (!active) return;
      setError(failure);
      setBusy(false);
    });
    return () => { active = false; };
  }, [port, selection, retry]);
  const activeRoot = catalog?.roots.find((root) => root.guide_id === (reading?.guide_id ?? selection.locator));
  const activePurpose = reading?.purpose ?? selection.purpose ?? "index";
  return (
    <div className="standard-guidance-view">
      <nav className="standard-guidance-navigation" aria-label="标准指南">
        {catalog?.roots.map((root) => (
          <button key={root.guide_id} type="button" aria-current={activeRoot?.guide_id === root.guide_id ? "page" : undefined}
            onClick={() => setSelection({ locator: root.guide_id })}>{root.guide_name}</button>
        ))}
        {activeRoot ? (
          <label className="standard-guidance-purpose">
            <span>完整阅读块</span>
            <select aria-label="完整阅读块" value={activeRoot.purposes.some((item) => item.purpose === activePurpose) ? activePurpose : "index"}
              onChange={(event) => setSelection({ locator: activeRoot.guide_id, purpose: event.target.value })}>
              {activeRoot.purposes.map((item) => <option key={item.purpose} value={item.purpose}>{item.title}</option>)}
            </select>
          </label>
        ) : null}
      </nav>
      <article ref={contentRef} className="standard-guidance-reading" aria-label="指南阅读块" aria-busy={busy}>
        {error ? (
          <div className="standard-guidance-status" role="alert"><p>{standardGuidanceFailureMessage(error)}</p><button type="button" onClick={() => setRetry((value) => value + 1)}>重试读取</button></div>
        ) : busy ? <p className="standard-guidance-status" role="status">正在读取完整阅读块</p> : reading ? (
          <>
            <header><h3>{reading.guide_name}</h3><span>{reading.version} · 完整阅读块</span></header>
            {reading.resolution === "unknown_purpose_index" ? <p role="status">未识别所选目的，已返回完整短目录。</p> : null}
            <StandardGuidanceContent reading={reading} />
          </>
        ) : null}
      </article>
    </div>
  );
}
