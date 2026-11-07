import { invokeDesktopCommand } from "./ipc-client.js";

export type ComponentUserDataScope = Readonly<{
  componentId: string;
  instanceId: string;
}>;

export type ComponentUserDataEntry = Readonly<{
  name: string;
  kind: "file" | "directory";
  size_bytes: number | null;
}>;

export type ComponentUserDataHandle = Readonly<{
  list(relativePath: string): Promise<ReadonlyArray<ComponentUserDataEntry>>;
  read(relativePath: string): Promise<Uint8Array | null>;
  atomicReplace(
    relativePath: string,
    bytes: ReadonlyArray<number>,
  ): Promise<void>;
  delete(relativePath: string): Promise<void>;
}>;

type ComponentUserDataListResult = Readonly<{
  entries: ReadonlyArray<ComponentUserDataEntry>;
}>;

type ComponentUserDataReadResult = Readonly<{
  bytes: ReadonlyArray<number> | null;
}>;

const scopedPayload = (
  scope: ComponentUserDataScope,
  relativePath: string,
) => ({
  contract_version: 1,
  component_id: scope.componentId,
  instance_id: scope.instanceId,
  relative_path: relativePath,
});

export const componentUserDataRuntime = Object.freeze({
  async list(
    scope: ComponentUserDataScope,
    relativePath: string,
  ): Promise<ReadonlyArray<ComponentUserDataEntry>> {
    const result = await invokeDesktopCommand<
      unknown,
      ComponentUserDataListResult
    >(
      "component_user_data_list",
      "component.user_data.list",
      scopedPayload(scope, relativePath),
    );
    return Object.freeze(result.entries.map((entry) => Object.freeze(entry)));
  },

  async read(
    scope: ComponentUserDataScope,
    relativePath: string,
  ): Promise<Uint8Array | null> {
    const result = await invokeDesktopCommand<
      unknown,
      ComponentUserDataReadResult
    >(
      "component_user_data_read",
      "component.user_data.read",
      scopedPayload(scope, relativePath),
    );
    return result.bytes === null ? null : Uint8Array.from(result.bytes);
  },

  atomicReplace(
    scope: ComponentUserDataScope,
    relativePath: string,
    bytes: ReadonlyArray<number>,
  ): Promise<void> {
    return invokeDesktopCommand(
      "component_user_data_atomic_replace",
      "component.user_data.atomic_replace",
      {
        ...scopedPayload(scope, relativePath),
        bytes: [...bytes],
      },
    ).then(() => undefined);
  },

  delete(scope: ComponentUserDataScope, relativePath: string): Promise<void> {
    return invokeDesktopCommand(
      "component_user_data_delete",
      "component.user_data.delete",
      scopedPayload(scope, relativePath),
    ).then(() => undefined);
  },
});
