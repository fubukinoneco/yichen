import { createContext, useCallback, useContext, useMemo, useState, type ReactNode } from "react";

type Dock = Readonly<{ instanceId: string; element: HTMLElement }>;
const WorkbenchDockContext = createContext<Readonly<{
  target: Dock | null;
  attach: (target: Dock) => () => void;
  openInspiration?: (() => Promise<string>) | undefined;
}> | null>(null);

export function ComponentWorkbenchDockProvider({ children, openInspiration }: Readonly<{
  children: ReactNode; openInspiration?: () => Promise<string>;
}>) {
  const [target, setTarget] = useState<Dock | null>(null);
  const attach = useCallback((next: Dock) => {
    setTarget(next);
    return () => setTarget((current) => current === next ? null : current);
  }, []);
  const value = useMemo(() => ({ target, attach, openInspiration }), [target, attach, openInspiration]);
  return <WorkbenchDockContext.Provider value={value}>{children}</WorkbenchDockContext.Provider>;
}

export function useComponentWorkbenchDock() { return useContext(WorkbenchDockContext); }
