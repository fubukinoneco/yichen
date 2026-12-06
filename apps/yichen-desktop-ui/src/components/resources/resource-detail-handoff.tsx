import { Eye } from "lucide-react";
import { useCallback, useRef, useState } from "react";
import "./resource-detail-handoff.css";

export function useResourceDetailHandoff(binding: string) {
  const bindingRef = useRef(binding);
  bindingRef.current = binding;
  const [suspendedBinding, setSuspendedBinding] = useState<string | null>(null);
  const suppressedCloseEvents = useRef(0);
  const suspend = useCallback((expectedBinding: string, dialog?: HTMLDialogElement | null): boolean => {
    if (bindingRef.current !== expectedBinding) return false;
    setSuspendedBinding(expectedBinding);
    if (dialog?.open) {
      // Native close events may arrive after React has rendered the suspended state.
      suppressedCloseEvents.current += 1;
      try {
        dialog.close();
      } catch (error) {
        suppressedCloseEvents.current -= 1;
        setSuspendedBinding(null);
        throw error;
      }
    }
    return true;
  }, []);
  const restore = useCallback((expectedBinding: string, dialog?: HTMLDialogElement | null): boolean => {
    if (bindingRef.current !== expectedBinding) return false;
    setSuspendedBinding(null);
    if (dialog !== undefined && dialog !== null && !dialog.open) dialog.showModal();
    return true;
  }, []);
  const consumeCloseEvent = useCallback((): boolean => {
    if (suppressedCloseEvents.current === 0) return false;
    suppressedCloseEvents.current -= 1;
    return true;
  }, []);
  return { suspended: suspendedBinding === binding, suspend, restore, consumeCloseEvent };
}

export function ResourceDetailResumeButton({ onRestore }: Readonly<{ onRestore: () => void }>) {
  return (
    <div className="resource-detail-resume">
      <button type="button" title="恢复资源详情" onClick={onRestore}>
        <Eye size={15} aria-hidden="true" />
        恢复资源详情
      </button>
    </div>
  );
}
