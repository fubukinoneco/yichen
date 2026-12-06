import type { ModPendingInstallRecord } from "../../../../.tmp/yichen-contracts/index.js";
import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";

type Cancelled = Readonly<{ status: "cancelled" }>;
type Saved = Readonly<{ status: "saved"; name: string; original_sha256: string }>;
type Candidate = Readonly<{ status: "candidate"; pending_id: string; name: string; original_sha256: string }>;

function receipt(value: unknown, action: "import" | "export", expected?: string): Cancelled | Saved | Candidate {
  if (typeof value === "object" && value !== null && !Array.isArray(value)) {
    const r = value as Record<string, unknown>;
    if (r.status === "cancelled") return { status: "cancelled" };
    if (typeof r.name === "string" && r.name.trim() && r.name.length <= 512 &&
      typeof r.original_sha256 === "string" && /^[a-f0-9]{64}$/u.test(r.original_sha256)) {
      if (action === "export" && r.status === "saved" && r.original_sha256 === expected)
        return { status: "saved", name: r.name, original_sha256: r.original_sha256 };
      if (action === "import" && r.status === "candidate" && typeof r.pending_id === "string" &&
        /^(?:pending|archive)\.[a-f0-9]{64}$/u.test(r.pending_id))
        return { status: "candidate", name: r.name, pending_id: r.pending_id, original_sha256: r.original_sha256 };
    }
  }
  throw new DesktopRuntimeError("mod_store.distribution_result_unconfirmed", "");
}

export async function importModDistribution() {
  const value: unknown = await invokeDesktopCommand("mod_store_distribution_import", "mod_store.distribution.import", { contract_version: 1 });
  return receipt(value, "import");
}

export async function exportModDistribution(record: ModPendingInstallRecord) {
  if (record.package.package_kind !== "component" && record.package.package_kind !== "conversation_plugin") {
    throw new DesktopRuntimeError("mod_store.distribution_invalid", "");
  }
  const value: unknown = await invokeDesktopCommand("mod_store_distribution_export", "mod_store.distribution.export",
    { contract_version: 1, pending_id: record.pending_id, expected_zip_sha256: record.package.zip_sha256 });
  return receipt(value, "export", record.package.zip_sha256);
}
