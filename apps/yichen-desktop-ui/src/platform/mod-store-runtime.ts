import type {
  ModInstallHandbookListRequest,
  ModInstallHandbookListResult,
  ModInstallPlanDraft,
  ModInstallPlanDraftRequest,
  ModOfficialRepositoryHealthRequest,
  ModOfficialRepositoryHealthResult,
  ModPendingListRequest,
  ModPendingListResult,
  ModRepositoryDownloadRequest,
  ModRepositoryDownloadResult,
  ModRepositoryPackageListRequest,
  ModRepositoryPackageListResult,
} from "../../../../.tmp/yichen-contracts/index.js";
import { invokeDesktopCommand } from "./ipc-client.js";

const MOD_STORE_PENDING_LIST_COMMAND = "mod_store.pending_list";
const MOD_STORE_HANDBOOK_LIST_COMMAND = "mod_store.handbook_list";
const MOD_STORE_INSTALL_PLAN_DRAFT_COMMAND = "mod_store.install_plan_draft";
const MOD_STORE_REPOSITORY_PACKAGE_LIST_COMMAND =
  "mod_store.repository_package_list";
const MOD_STORE_REPOSITORY_PACKAGE_DOWNLOAD_COMMAND =
  "mod_store.repository_package_download";
const MOD_STORE_OFFICIAL_REPOSITORY_HEALTH_COMMAND =
  "mod_store.official_repository_health";

export interface ModStoreRuntimePort {
  pendingList(): Promise<ModPendingListResult>;
  handbookList(): Promise<ModInstallHandbookListResult>;
  installPlanDraft(pendingId: string): Promise<ModInstallPlanDraft>;
  repositoryPackageList(
    request: ModRepositoryPackageListRequest,
  ): Promise<ModRepositoryPackageListResult>;
  repositoryPackageDownload(
    request: ModRepositoryDownloadRequest,
  ): Promise<ModRepositoryDownloadResult>;
  officialRepositoryHealth(): Promise<ModOfficialRepositoryHealthResult>;
}

export const modStoreRuntime: ModStoreRuntimePort = {
  pendingList() {
    return invokeDesktopCommand<ModPendingListRequest, ModPendingListResult>(
      "mod_store_pending_list",
      MOD_STORE_PENDING_LIST_COMMAND,
      {},
    );
  },

  handbookList() {
    return invokeDesktopCommand<
      ModInstallHandbookListRequest,
      ModInstallHandbookListResult
    >("mod_store_handbook_list", MOD_STORE_HANDBOOK_LIST_COMMAND, {});
  },

  installPlanDraft(pendingId) {
    return invokeDesktopCommand<
      ModInstallPlanDraftRequest,
      ModInstallPlanDraft
    >("mod_store_install_plan_draft", MOD_STORE_INSTALL_PLAN_DRAFT_COMMAND, {
      pending_id: pendingId,
    });
  },

  repositoryPackageList(request) {
    return invokeDesktopCommand<
      ModRepositoryPackageListRequest,
      ModRepositoryPackageListResult
    >(
      "mod_store_repository_package_list",
      MOD_STORE_REPOSITORY_PACKAGE_LIST_COMMAND,
      request,
    );
  },

  repositoryPackageDownload(request) {
    return invokeDesktopCommand<
      ModRepositoryDownloadRequest,
      ModRepositoryDownloadResult
    >(
      "mod_store_repository_package_download",
      MOD_STORE_REPOSITORY_PACKAGE_DOWNLOAD_COMMAND,
      request,
    );
  },

  officialRepositoryHealth() {
    return invokeDesktopCommand<
      ModOfficialRepositoryHealthRequest,
      ModOfficialRepositoryHealthResult
    >(
      "mod_store_official_repository_health",
      MOD_STORE_OFFICIAL_REPOSITORY_HEALTH_COMMAND,
      {},
    );
  },
};
