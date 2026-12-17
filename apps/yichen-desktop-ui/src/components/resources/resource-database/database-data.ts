import { useCallback, useEffect, useRef, useState } from "react";

import {
  type DatabaseWorkspaceCommand,
  failureCode,
  IndexWorkspaceError,
  invalidWorkspaceResponse,
  isRecord,
  requestIndexWorkspace,
} from "../../../platform/resource-index-workspace-runtime.js";
import { useIndexCatalogRefresh } from "../index-workspace/catalog-change.js";

export type DatabaseTarget = Readonly<{
  entry_id: string;
  resource_id: number;
  item_id: string;
}>;
export type NamedDatabaseTarget = DatabaseTarget &
  Readonly<{ package_name: string; item_name: string }>;

export function isDatabaseTarget(value: unknown): value is DatabaseTarget {
  return (
    isRecord(value) &&
    typeof value.entry_id === "string" &&
    typeof value.item_id === "string" &&
    Number.isSafeInteger(value.resource_id)
  );
}

export function isNamedDatabaseTarget(
  value: unknown,
): value is NamedDatabaseTarget {
  return (
    isRecord(value) &&
    typeof value.package_name === "string" &&
    typeof value.item_name === "string" &&
    isDatabaseTarget(value)
  );
}

export function targetKey({
  entry_id,
  resource_id,
  item_id,
}: DatabaseTarget): string {
  return JSON.stringify([entry_id, resource_id, item_id]);
}

export function targetArgs({
  entry_id,
  resource_id,
  item_id,
}: DatabaseTarget): DatabaseTarget {
  return { entry_id, resource_id, item_id };
}

export function targetName({
  package_name,
  item_name,
}: NamedDatabaseTarget): string {
  return package_name ? `${package_name} · ${item_name}` : item_name;
}

export async function databaseReply<T>(
  command: DatabaseWorkspaceCommand,
  args: Record<string, unknown> = {},
  arrays: readonly string[] = [],
): Promise<T> {
  const value = await requestIndexWorkspace(command, args);
  if (
    !isRecord(value) ||
    arrays.some((field) => !Array.isArray(value[field]))
  ) {
    throw new IndexWorkspaceError(invalidWorkspaceResponse);
  }
  return value as unknown as T;
}

export function databaseReadError(error: string, fallback: string) {
  switch (error) {
    case "resource.index_workspace.worker_unavailable":
      return "数据库索引服务未连接，请点击刷新重新连接";
    case "resource.index_workspace.busy":
    case "resource.database_index.admission_busy":
      return "资源服务正忙，请稍后刷新";
    default:
      return fallback;
  }
}

type ReadState<T> = Readonly<{
  data: T | null;
  error: string | null;
  reading: boolean;
}>;

export function useDatabaseRead<T>(
  load: () => Promise<T>,
  hasActiveWork?: (data: T) => boolean,
) {
  const [view, setView] = useState<ReadState<T>>({
    data: null,
    error: null,
    reading: true,
  });
  const generation = useRef(0);
  const mounted = useRef(false);
  const reconnecting = useRef<number | null>(null);

  const refresh = useCallback(
    async (mode: "read" | "reconnect" = "read") => {
      if (!mounted.current || reconnecting.current !== null) return;
      const request = ++generation.current;
      if (mode === "reconnect") reconnecting.current = request;
      setView((previous) => ({ ...previous, reading: true }));
      try {
        if (mode === "reconnect") {
          const response = await requestIndexWorkspace("database_reconnect");
          if (!isRecord(response) || response.connected !== true) {
            throw new IndexWorkspaceError(invalidWorkspaceResponse);
          }
          if (request !== generation.current) return;
        }
        const data = await load();
        if (request === generation.current)
          setView({ data, error: null, reading: false });
      } catch (cause) {
        if (request === generation.current) {
          setView((previous) => ({
            ...previous,
            error: failureCode(cause),
            reading: false,
          }));
        }
      } finally {
        if (reconnecting.current === request) reconnecting.current = null;
      }
    },
    [load],
  );

  useEffect(() => {
    mounted.current = true;
    void refresh();
    function onVisibilityChange() {
      if (!document.hidden) void refresh();
    }
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => {
      mounted.current = false;
      generation.current += 1;
      reconnecting.current = null;
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }, [refresh]);

  useIndexCatalogRefresh(refresh);

  useEffect(() => {
    if (
      view.data === null ||
      view.error ||
      view.reading ||
      !hasActiveWork?.(view.data) ||
      document.hidden
    )
      return;
    const timeout = window.setTimeout(() => {
      if (!document.hidden) void refresh();
    }, 3_000);
    return () => window.clearTimeout(timeout);
  }, [view, hasActiveWork, refresh]);

  return { ...view, refresh };
}
