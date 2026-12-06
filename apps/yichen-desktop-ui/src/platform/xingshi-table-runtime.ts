import type {
  CollectionQueryRequest,
  CollectionQueryResult,
  XingshiKnowledgeReviewBatchResult,
  XingshiKnowledgeReviewConfirmRequest,
  XingshiKnowledgeReviewPlan,
  XingshiKnowledgeReviewPlanRequest,
} from "../../../../.tmp/yichen-contracts/index.js";

import { invokeDesktopCommand } from "./ipc-client.js";
import { XINGSHI_FORMAL_COMMANDS, type XingshiExternalAccessStatus } from "./xingshi-formal-runtime.js";

export interface XingshiTableRuntimePort {
  externalAccessStatus(): Promise<XingshiExternalAccessStatus>;
  pending(request: CollectionQueryRequest): Promise<CollectionQueryResult>;
  knowledge(request: CollectionQueryRequest): Promise<CollectionQueryResult>;
  reviewPlan(
    request: XingshiKnowledgeReviewPlanRequest,
  ): Promise<XingshiKnowledgeReviewPlan>;
  reviewConfirm(
    request: XingshiKnowledgeReviewConfirmRequest,
  ): Promise<XingshiKnowledgeReviewBatchResult>;
}

export const xingshiTableRuntime: XingshiTableRuntimePort = {
  externalAccessStatus() {
    const command = XINGSHI_FORMAL_COMMANDS.external_access_status;
    return invokeDesktopCommand(command.tauriCommand, command.protocolCommand, {});
  },
  async pending(request) {
    return invokeDesktopCommand(
      "xingshi_pending_knowledge_query",
      "xingshi.pending_knowledge_query",
      request,
    );
  },
  async knowledge(request) {
    return invokeDesktopCommand(
      "xingshi_knowledge_base_query",
      "xingshi.knowledge_base_query",
      request,
    );
  },
  async reviewPlan(request) {
    return invokeDesktopCommand(
      "xingshi_knowledge_review_plan",
      "xingshi.knowledge_review_plan",
      request,
    );
  },
  async reviewConfirm(request) {
    return invokeDesktopCommand(
      "xingshi_knowledge_review_confirm",
      "xingshi.knowledge_review_confirm",
      request,
    );
  },
};
