import type { ReactNode } from "react";
import { createContext, useContext, useLayoutEffect, useMemo } from "react";
import type { SceneAssetPort } from "./asset-runtime.js";
import { SceneAssetRuntime } from "./asset-runtime.js";
import { retainSceneAssetCaches } from "./assets.js";

const SceneAssetContext = createContext<SceneAssetRuntime | undefined>(
  undefined,
);

export function SceneAssetProvider({
  port,
  children,
}: {
  port: SceneAssetPort;
  children: ReactNode;
}) {
  const runtime = useMemo(() => new SceneAssetRuntime(port), [port]);
  useLayoutEffect(() => {
    runtime.activate();
    const release = retainSceneAssetCaches();
    return () => {
      runtime.dispose();
      release();
    };
  }, [runtime]);
  return (
    <SceneAssetContext.Provider value={runtime}>
      {children}
    </SceneAssetContext.Provider>
  );
}

export function useSceneAssets(): SceneAssetRuntime | undefined {
  return useContext(SceneAssetContext);
}

export type { SceneAssetLease, SceneAssetPort } from "./asset-runtime.js";
