import { useMemo, useState } from "react";
import { createRoot } from "react-dom/client";
import type {
  ServerAuthorizationManagementRequest,
  ServerAuthorizationManagementResponse,
  ServerAuthorizationManagementSnapshot,
  ServerAuthorizationOverwritePreview,
  ServerAuthorizationWriteReceipt,
} from "../../../../.tmp/yichen-contracts/index.js";
import {
  AUTHORIZATION_MODIFY,
  copyAuthorization,
} from "../../src/components/server/server-authorization-model.js";
import { ServerAuthorizationPanel } from "../../src/components/server/server-authorization-panel.js";
import { DesktopRuntimeError } from "../../src/platform/ipc-client.js";
import { RemoteWorkspaceConnectionState } from "../../src/platform/remote-capability-runtime.js";
import {
  createLocalServerAuthorizationRuntime,
  createRemoteServerAuthorizationRuntime,
} from "../../src/platform/server-authorization-runtime.js";
import { ServerRegistrationDraftFixture } from "./server-registration-drafts-browser.js";

const grant = (permission_id: string) => ({
  permission_id,
  definition_version: 1,
  security_epoch: 1,
});
const empty = () => ({
  schema_version: 1,
  grants: [] as ReturnType<typeof grant>[],
  file_rules: [],
});
function fixtureSnapshot(
  local_owner: boolean,
  workspace_id: string,
): ServerAuthorizationManagementSnapshot {
  return {
    schema_version: 1,
    workspace_id,
    initialized: true,
    active: true,
    local_owner,
    groups: [
      {
        group_id: "core_administrator",
        display_name: "主人核心组可改中文名",
        revision: 1,
        template_revision: 1,
        template: { ...empty(), grants: [grant(AUTHORIZATION_MODIFY)] },
      },
      {
        group_id: "administrator",
        display_name: "管理员",
        revision: 1,
        template_revision: 1,
        template: empty(),
      },
      {
        group_id: "member",
        display_name: "普通用户",
        revision: 1,
        template_revision: 1,
        template: empty(),
      },
    ],
    members: [
      {
        member_id: "3".repeat(32),
        display_name: "有个人例外的成员甲",
        status: "active",
        devices: [
          {
            device_id: "7".repeat(32),
            device_name: "成员甲的设备",
            status: "allowed",
            last_interaction_at_unix_ms: null,
          },
        ],
        authorization: {
          member_id: "3".repeat(32),
          group_id: "member",
          revision: 1,
          snapshot: {
            ...empty(),
            grants: [grant("module:server.forum:manage")],
            file_rules: [
              {
                rule_id: "existing-rule",
                root_id: "published-root",
                directory_anchor: "opaque-anchor",
                root_security_generation: 1,
                definition_version: 1,
                include_descendants: true,
                allow: ["list", "download"],
                deny: ["delete"],
              },
            ],
          },
          copy_origin: {
            kind: "personal_edit",
            group_id: "member",
            template_revision: 1,
            operation_id: "1".repeat(32),
          },
        },
      },
      {
        member_id: "4".repeat(32),
        display_name: "受保护的授权管理者乙",
        status: "active",
        devices: [
          {
            device_id: "8".repeat(32),
            device_name: "管理者乙的设备",
            status: "allowed",
            last_interaction_at_unix_ms: null,
          },
        ],
        authorization: {
          member_id: "4".repeat(32),
          group_id: "administrator",
          revision: 1,
          snapshot: { ...empty(), grants: [grant(AUTHORIZATION_MODIFY)] },
          copy_origin: {
            kind: "personal_edit",
            group_id: "administrator",
            template_revision: 1,
            operation_id: "2".repeat(32),
          },
        },
      },
    ],
    permissions: [
      { ...grant(AUTHORIZATION_MODIFY), display_name: null, available: true },
      {
        ...grant("module:system.resource_manager:manage"),
        display_name: null,
        available: true,
      },
      {
        ...grant("module:server.forum:manage"),
        display_name: null,
        available: true,
      },
      {
        ...grant("module:system.download_center:view_owner"),
        display_name: null,
        available: true,
      },
      {
        ...grant("component:fixture-known:use"),
        display_name: "已发布的工作型组件",
        available: true,
      },
      {
        ...grant("component:fixture-unavailable:use"),
        display_name: "未接适配器的组件",
        available: false,
      },
    ],
  };
}

type FixtureControl = {
  snapshot: ServerAuthorizationManagementSnapshot;
  requests: ServerAuthorizationManagementRequest[];
  receipts: Map<string, ServerAuthorizationWriteReceipt>;
  previews: Map<string, ServerAuthorizationOverwritePreview>;
  failNext: "conflict" | "unavailable" | "uncertain" | "pause" | null;
  receiptMissing: boolean;
  managerDenied: boolean;
  holdNextResponse: boolean;
  bumpNextSnapshot: boolean;
  releaseResponse: () => void;
  switchSource: (remote: boolean, workspace?: string) => void;
  bumpTemplate: () => void;
  driftPreview: () => void;
  pauseConnection: () => Promise<void>;
  resumeConnection: () => void;
};
declare global {
  interface Window {
    authorizationTest: FixtureControl;
  }
}

const control: FixtureControl = {
  snapshot: fixtureSnapshot(false, "fixture-a"),
  requests: [],
  receipts: new Map(),
  previews: new Map(),
  failNext: null,
  receiptMissing: false,
  managerDenied: false,
  holdNextResponse: false,
  bumpNextSnapshot: false,
  releaseResponse: () => { throw new Error("No held authorization response"); },
  switchSource: () => undefined,
  pauseConnection: async () => undefined,
  resumeConnection: () => undefined,
  bumpTemplate() {
    const group = control.snapshot.groups.find(
      (value) => value.group_id === "member",
    );
    if (group !== undefined) {
      group.revision += 1;
      group.template_revision += 1;
    }
  },
  driftPreview() {
    const member = control.snapshot.members[0]?.authorization;
    if (member !== null && member !== undefined) member.revision += 1;
  },
};
window.authorizationTest = control;

async function dispatch(
  request: ServerAuthorizationManagementRequest,
): Promise<ServerAuthorizationManagementResponse> {
  control.requests.push(structuredClone(request));
  if (control.managerDenied) throw "server.authorization_denied";
  if (request.kind === "snapshot") {
    if (control.bumpNextSnapshot) {
      control.bumpNextSnapshot = false;
      control.bumpTemplate();
    }
    return { kind: "snapshot", snapshot: structuredClone(control.snapshot) };
  }
  if (request.kind === "operation_receipt")
    return {
      kind: "operation_receipt",
      operation_id: request.operation_id,
      receipt: control.receiptMissing
        ? null
        : (control.receipts.get(request.operation_id) ?? null),
    };
  if (request.kind === "preview_overwrite") {
    const group = control.snapshot.groups.find(
      (value) => value.group_id === request.group_id,
    );
    if (group === undefined) throw "server.authorization_not_found";
    const preview: ServerAuthorizationOverwritePreview = {
      preview_id: request.preview_id,
      group_id: group.group_id,
      group_revision: group.revision,
      template_revision: group.template_revision,
      template: copyAuthorization(group.template),
      members: control.snapshot.members
        .filter((member) => member.authorization?.group_id === group.group_id)
        .map((member) => ({
          member_id: member.member_id,
          revision: member.authorization?.revision ?? 0,
        })),
    };
    control.previews.set(preview.preview_id, preview);
    return { kind: "overwrite_preview", preview: structuredClone(preview) };
  }
  const operation_id =
    request.kind === "write"
      ? request.request.operation_id
      : "operation_id" in request
        ? request.operation_id
        : "";
  const existing = control.receipts.get(operation_id);
  if (existing !== undefined)
    return { kind: "receipt", receipt: structuredClone(existing) };
  const failure = control.failNext;
  control.failNext = null;
  if (failure === "conflict") throw "server.authorization_conflict";
  if (failure === "unavailable") throw "server.authorization_unavailable";
  const receipt: ServerAuthorizationWriteReceipt = {
    operation_id,
    changed: true,
    members: [],
    group: null,
  };
  if (request.kind === "write") {
    const mutation = request.request.mutation;
    const group =
      "group_id" in mutation
        ? control.snapshot.groups.find(
            (value) => value.group_id === mutation.group_id,
          )
        : undefined;
    const member =
      "member_id" in mutation
        ? control.snapshot.members.find(
            (value) => value.member_id === mutation.member_id,
          )
        : undefined;
    if (
      mutation.kind === "save_template" ||
      mutation.kind === "rename_group" ||
      mutation.kind === "delete_group"
    ) {
      if (group === undefined || group.revision !== mutation.expected_revision)
        throw "server.authorization_conflict";
      if (mutation.kind === "save_template") {
        if (group.template_revision !== mutation.expected_template_revision)
          throw "server.authorization_conflict";
        group.template = copyAuthorization(mutation.template);
        group.template_revision += 1;
      } else if (mutation.kind === "rename_group")
        group.display_name = mutation.display_name;
      else
        control.snapshot.groups = control.snapshot.groups.filter(
          (value) => value !== group,
        );
      group.revision += 1;
      receipt.group = structuredClone(group);
    } else if (mutation.kind === "create_group") {
      const created = {
        group_id: mutation.group_id,
        display_name: mutation.display_name,
        revision: 1,
        template_revision: 1,
        template: copyAuthorization(mutation.template),
      };
      control.snapshot.groups.push(created);
      receipt.group = structuredClone(created);
    } else if (mutation.kind === "edit_member") {
      if (member?.authorization?.revision !== mutation.expected_revision)
        throw "server.authorization_conflict";
      member.authorization.snapshot = copyAuthorization(mutation.snapshot);
      member.authorization.revision += 1;
      receipt.members = [
        {
          member_id: member.member_id,
          revision: member.authorization.revision,
        },
      ];
    } else if (mutation.kind === "transfer_member") {
      if (
        member?.authorization?.revision !== mutation.expected_revision ||
        group?.template_revision !== mutation.expected_template_revision
      )
        throw "server.authorization_conflict";
      member.authorization.group_id = group.group_id;
      member.authorization.revision += 1;
      receipt.members = [
        {
          member_id: member.member_id,
          revision: member.authorization.revision,
        },
      ];
    } else if (mutation.kind === "commit_overwrite") {
      const preview = control.previews.get(mutation.preview_id);
      const group = control.snapshot.groups.find(
        (value) => value.group_id === preview?.group_id,
      );
      if (
        preview === undefined ||
        group?.revision !== preview.group_revision ||
        group.template_revision !== preview.template_revision ||
        preview.members.some(
          (revision) =>
            control.snapshot.members.find(
              (value) => value.member_id === revision.member_id,
            )?.authorization?.revision !== revision.revision,
        )
      )
        throw "server.authorization_conflict";
      for (const target of preview.members) {
        const authorization = control.snapshot.members.find(
          (member) => member.member_id === target.member_id,
        )?.authorization;
        if (authorization != null) {
          authorization.snapshot = copyAuthorization(preview.template);
          authorization.revision += 1;
          receipt.members.push({
            member_id: target.member_id,
            revision: authorization.revision,
          });
        }
      }
    }
  } else if (
    request.kind === "set_member_status" ||
    request.kind === "revoke_member_device"
  ) {
    const member = control.snapshot.members.find(
      (value) => value.member_id === request.member_id,
    );
    if (member?.authorization?.revision !== request.expected_revision)
      throw "server.authorization_conflict";
    if (request.kind === "set_member_status") member.status = request.status;
    else {
      const device = member.devices.find(
        (device) => device.device_id === request.device_id,
      );
      if (device !== undefined) device.status = "revoked";
    }
    member.authorization.revision += 1;
    receipt.members.push({
      member_id: member.member_id,
      revision: member.authorization.revision,
    });
  }
  control.receipts.set(operation_id, structuredClone(receipt));
  if (failure === "pause") {
    await control.pauseConnection();
    throw new DesktopRuntimeError(
      "remote.mutation_effect_uncertain",
      "fixture",
    );
  }
  if (failure === "uncertain") throw "remote.mutation_effect_uncertain";
  if (control.holdNextResponse) {
    control.holdNextResponse = false;
    await new Promise<void>((resolve) => { control.releaseResponse = resolve; });
  }
  return { kind: "receipt", receipt };
}

function Fixture() {
  const [source, setSource] = useState({
    remote: false,
    workspace: "fixture-a",
    epoch: 1,
  });
  control.switchSource = (remote, workspace = "fixture-a") => {
    control.snapshot = fixtureSnapshot(!remote, workspace);
    control.requests = [];
    control.receipts.clear();
    control.previews.clear();
    control.failNext = null;
    control.receiptMissing = false;
    control.managerDenied = false;
    control.holdNextResponse = false;
    control.bumpNextSnapshot = false;
    setSource((current) => ({ remote, workspace, epoch: current.epoch + 1 }));
  };
  const runtime = useMemo(() => {
    control.snapshot = fixtureSnapshot(!source.remote, source.workspace);
    if (source.remote) {
      const state = new RemoteWorkspaceConnectionState();
      control.pauseConnection = async () => {
        await state
          .run(source.workspace, async () => {
            throw new DesktopRuntimeError(
              "remote.connection_refused",
              "fixture",
            );
          })
          .catch(() => undefined);
      };
      control.resumeConnection = () => state.resume(source.workspace);
      return createRemoteServerAuthorizationRuntime(
        source.workspace,
        `fixture-${source.epoch}`,
        state,
        async <TRequest, TResponse>(
          _command: string,
          _protocol: string,
          payload: TRequest,
        ) =>
          dispatch(
            (payload as { request: ServerAuthorizationManagementRequest })
              .request,
          ) as Promise<TResponse>,
      );
    }
    control.pauseConnection = async () => undefined;
    control.resumeConnection = () => undefined;
    return createLocalServerAuthorizationRuntime(
      `fixture-${source.epoch}`,
      async <T,>(_command: string, args: Record<string, unknown>) =>
        dispatch(
          args.request as ServerAuthorizationManagementRequest,
        ) as Promise<T>,
    );
  }, [source]);
  return (
    <main
      style={{
        maxWidth: 1050,
        margin: "0 auto",
        padding: 20,
        background: "#fff",
        fontFamily: "system-ui, sans-serif",
      }}
    >
      <ServerAuthorizationPanel runtime={runtime} />
    </main>
  );
}

createRoot(document.getElementById("root") as HTMLElement).render(
  new URLSearchParams(window.location.search).get("scene") === "registration"
    ? <ServerRegistrationDraftFixture />
    : <Fixture />,
);
