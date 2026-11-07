import {
  Blocks,
  LoaderCircle,
  Pause,
  Pencil,
  Play,
  Plus,
  Trash2,
} from "lucide-react";

import type { ComponentInstanceControlAction } from "../../../../.tmp/yichen-contracts/index.js";
import {
  type InstanceManagementLayoutMode,
  InstanceManagementMenu,
  requestInstanceEdit,
} from "../ui/instance-management-menu.js";
import {
  type ComponentCatalogItem,
  componentInstanceCapacityMessage,
  componentInstanceLabel,
  componentInstanceStateLabel,
} from "./component-catalog-model.js";

export function ComponentInstanceMenu({
  x,
  y,
  item,
  busyInstanceId,
  layoutMode,
  onCreate,
  onOpen,
  onEdit,
  onEditUnavailable,
  onControl,
  onDestroy,
  onClose,
}: Readonly<{
  x: number;
  y: number;
  item: ComponentCatalogItem;
  busyInstanceId: string | null;
  layoutMode: InstanceManagementLayoutMode;
  onCreate: () => void;
  onOpen: (instanceId: string) => void;
  onEdit: (instanceId: string) => void;
  onEditUnavailable: () => void;
  onControl: (
    instanceId: string,
    expectedRevision: number,
    action: ComponentInstanceControlAction,
  ) => void;
  onDestroy: (instanceId: string) => void;
  onClose: () => void;
}>) {
  const capacityMessage = componentInstanceCapacityMessage(item);
  return (
    <InstanceManagementMenu
      x={x}
      y={y}
      label={`${item.displayName}实例菜单`}
      createLabel="新建实例"
      createIcon={<Plus size={15} aria-hidden="true" />}
      createDisabled={!item.mayCreateInstance || busyInstanceId !== null}
      createDisabledReason={capacityMessage}
      rows={item.instances.map((instance) => {
        const busy = busyInstanceId === instance.instance_id;
        const lifecycle =
          instance.state === "active"
            ? ({ action: "suspend", label: "挂起", icon: Pause } as const)
            : instance.state === "suspended"
              ? ({ action: "resume", label: "恢复", icon: Play } as const)
              : null;
        return {
          instanceId: instance.instance_id,
          label: componentInstanceLabel(item, instance),
          detail: `${componentInstanceStateLabel(instance.state)} · ${shortId(instance.instance_id)}`,
          icon: <Blocks size={15} aria-hidden="true" />,
          disabled: busyInstanceId !== null,
          open: () => onOpen(instance.instance_id),
          actions: [
            {
              label: "编辑",
              icon: <Pencil size={14} aria-hidden="true" />,
              disabled: busyInstanceId !== null,
              run: () =>
                requestInstanceEdit(
                  layoutMode,
                  () => onEdit(instance.instance_id),
                  onEditUnavailable,
                ),
            },
            ...(lifecycle === null
              ? []
              : [
                  {
                    label: lifecycle.label,
                    icon: busy ? (
                      <LoaderCircle
                        className="spin"
                        size={14}
                        aria-hidden="true"
                      />
                    ) : (
                      <lifecycle.icon size={14} aria-hidden="true" />
                    ),
                    disabled: busyInstanceId !== null,
                    run: () =>
                      onControl(
                        instance.instance_id,
                        instance.revision,
                        lifecycle.action,
                      ),
                  },
                ]),
            {
              label: "销毁",
              tone: "danger" as const,
              icon: <Trash2 size={14} aria-hidden="true" />,
              disabled: busyInstanceId !== null,
              run: () => onDestroy(instance.instance_id),
            },
          ],
        };
      })}
      emptyLabel="当前没有实例"
      onCreate={onCreate}
      onClose={onClose}
    />
  );
}

function shortId(value: string): string {
  return value.length <= 12 ? value : `${value.slice(0, 8)}…${value.slice(-4)}`;
}
