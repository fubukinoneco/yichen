import { createContext, useContext, useEffect, useRef } from "react";

// Null while credentials are being restored. Keep the current view and let
// the owner's existing catalog listener invalidate reads once per projection.
export const IndexCatalogVersion = createContext<string | null>(null);

export function useIndexCatalogRefresh(refresh: () => void) {
  const version = useContext(IndexCatalogVersion);
  const previous = useRef(version ?? "");
  useEffect(() => {
    if (version === null || previous.current === version) return;
    previous.current = version;
    refresh();
  }, [version, refresh]);
}
