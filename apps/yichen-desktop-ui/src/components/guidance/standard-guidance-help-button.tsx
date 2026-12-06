import { BookOpen, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";

import type { StandardGuidanceRuntimePort } from "../../platform/standard-guidance-runtime.js";
import { StandardGuidanceView } from "./standard-guidance-view.js";

export function StandardGuidanceHelpButton({
  guideId,
  purpose,
  title,
  className,
  port,
}: Readonly<{ guideId: string; purpose?: string; title: string; className?: string; port?: StandardGuidanceRuntimePort }>) {
  const [open, setOpen] = useState(false);
  return <>
    <button type="button" className={className} title={title} aria-label={title} onClick={() => setOpen(true)}><BookOpen size={17} aria-hidden="true" /></button>
    {open ? <StandardGuidanceDialog guideId={guideId} {...(purpose === undefined ? {} : { purpose })} title={title} {...(port === undefined ? {} : { port })} onClose={() => setOpen(false)} /> : null}
  </>;
}

function StandardGuidanceDialog({ guideId, purpose, title, port, onClose }: Readonly<{
  guideId: string; purpose?: string; title: string; port?: StandardGuidanceRuntimePort; onClose: () => void;
}>) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const previous = document.activeElement;
    dialogRef.current?.showModal();
    return () => { if (previous instanceof HTMLElement && previous.isConnected) previous.focus(); };
  }, []);
  return <dialog ref={dialogRef} className="standard-guidance-dialog" aria-label={title} onCancel={(event) => { event.preventDefault(); onClose(); }}>
    <header className="standard-guidance-dialog-header"><h2>{title}</h2><button type="button" title="关闭指南" aria-label="关闭指南" onClick={onClose}><X size={18} aria-hidden="true" /></button></header>
    <StandardGuidanceView guideId={guideId} {...(purpose === undefined ? {} : { purpose })} {...(port === undefined ? {} : { port })} />
  </dialog>;
}
