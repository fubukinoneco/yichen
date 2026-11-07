import { createElement } from "react";
import type {
  DocumentReaderPageRendererProps,
  DocumentReaderProtocolAdapter,
  DocumentReaderProtocolCommand,
  DocumentReaderProtocolResult,
  DocumentReaderSession,
} from "../../tools/document-reader/index.js";
import {
  DOCUMENT_READER_MAX_SESSIONS,
  DocumentReaderError,
} from "../../tools/document-reader/index.js";
import {
  requireStandardDocumentReaderTool as requireHostDocumentReaderTool,
  type StandardDocumentReaderTool,
} from "../../tools/standard-tools/document-reader.js";
import type { ComponentAuthorRuntimePort } from "../component-authoring-api.js";
import {
  assertComponentStandardToolFeature,
  requireComponentStandardToolAuthorization,
} from "../component-standard-tool-authority.js";

const authorizedTools = new WeakMap<
  ComponentAuthorRuntimePort,
  StandardDocumentReaderTool
>();

export function requireStandardDocumentReaderTool(
  runtime: ComponentAuthorRuntimePort,
): StandardDocumentReaderTool {
  const existing = authorizedTools.get(runtime);
  if (existing !== undefined) return existing;
  const host = requireHostDocumentReaderTool();
  const authorization = requireComponentStandardToolAuthorization(
    runtime,
    host.packageId,
    host.featureSlices,
  );
  const budget = new ComponentReaderSessionBudget();
  const renderer: StandardDocumentReaderTool["renderer"] = (
    props: DocumentReaderPageRendererProps,
  ) => {
    assertComponentStandardToolFeature(authorization, "reader.render");
    return createElement(host.renderer, props);
  };
  const openTracked: StandardDocumentReaderTool["openTracked"] = (...args) => {
    assertComponentStandardToolFeature(authorization, "reader.open");
    const reservation = budget.reserve();
    if (reservation === null) throw componentReaderCapacityError();
    let tracked: ReturnType<StandardDocumentReaderTool["openTracked"]>;
    try {
      tracked = host.openTracked(...args);
    } catch (error) {
      budget.release(reservation);
      throw error;
    }
    const result = tracked.result.then(
      (session) => {
        budget.commit(reservation);
        return wrapSession(session, authorization, budget, reservation);
      },
      (error) => {
        budget.release(reservation);
        throw error;
      },
    );
    return Object.freeze({
      snapshot: tracked.snapshot,
      subscribe: tracked.subscribe,
      result,
      cancel: tracked.cancel,
    });
  };
  const openSourceTracked: StandardDocumentReaderTool["openSourceTracked"] = (
    ...args
  ) => {
    assertComponentStandardToolFeature(authorization, "reader.open");
    const reservation = budget.reserve();
    if (reservation === null) throw componentReaderCapacityError();
    let tracked: ReturnType<StandardDocumentReaderTool["openSourceTracked"]>;
    try {
      tracked = host.openSourceTracked(...args);
    } catch (error) {
      budget.release(reservation);
      throw error;
    }
    const result = tracked.result.then(
      (session) => {
        budget.commit(reservation);
        return wrapSession(session, authorization, budget, reservation);
      },
      (error) => {
        budget.release(reservation);
        throw error;
      },
    );
    return Object.freeze({
      snapshot: tracked.snapshot,
      subscribe: tracked.subscribe,
      result,
      cancel: tracked.cancel,
    });
  };
  const tool: StandardDocumentReaderTool = Object.freeze({
    ...host,
    featureSlices: authorization.featureSlices,
    createProtocol: () =>
      wrapProtocol(host.createProtocol(), authorization, budget),
    open: async (...args) => {
      assertComponentStandardToolFeature(authorization, "reader.open");
      const reservation = budget.reserve();
      if (reservation === null) throw componentReaderCapacityError();
      try {
        const session = await host.open(...args);
        budget.commit(reservation);
        return wrapSession(session, authorization, budget, reservation);
      } catch (error) {
        budget.release(reservation);
        throw error;
      }
    },
    openTracked,
    openSource: async (...args) => {
      assertComponentStandardToolFeature(authorization, "reader.open");
      const reservation = budget.reserve();
      if (reservation === null) throw componentReaderCapacityError();
      try {
        const session = await host.openSource(...args);
        budget.commit(reservation);
        return wrapSession(session, authorization, budget, reservation);
      } catch (error) {
        budget.release(reservation);
        throw error;
      }
    },
    openSourceTracked,
    renderer,
  });
  authorizedTools.set(runtime, tool);
  return tool;
}

function wrapProtocol(
  protocol: DocumentReaderProtocolAdapter,
  authorization: ReturnType<typeof requireComponentStandardToolAuthorization>,
  budget: ComponentReaderSessionBudget,
): DocumentReaderProtocolAdapter {
  const reservations = new Map<string, object>();
  const committedReservations = new Set<object>();
  const openTasks = new Set<Promise<DocumentReaderProtocolResult>>();
  let disposePromise: Promise<void> | null = null;
  return Object.freeze({
    execute: (command: DocumentReaderProtocolCommand) => {
      const operation =
        command !== null && typeof command === "object"
          ? (command as { operation?: unknown }).operation
          : undefined;
      if (
        operation !== "open" &&
        operation !== "read" &&
        operation !== "search" &&
        operation !== "close"
      ) {
        return protocol.execute(command);
      }
      const feature =
        operation === "open"
          ? "reader.open"
          : operation === "search"
            ? "reader.search"
            : operation === "close"
              ? "reader.lifecycle"
              : "reader.render";
      assertComponentStandardToolFeature(authorization, feature);
      if (operation === "open") {
        const reservation = budget.reserve();
        if (reservation === null) {
          return Promise.resolve(componentReaderCapacityResult());
        }
        const task = protocol.execute(command).then(
          (result) => {
            if (result.status === "opened" && result.session_id !== null) {
              budget.commit(reservation);
              committedReservations.add(reservation);
              reservations.set(result.session_id, reservation);
            } else if (isProtocolDisposalFailure(result)) {
              budget.commit(reservation);
              committedReservations.add(reservation);
            } else {
              budget.release(reservation);
            }
            return result;
          },
          (error) => {
            budget.release(reservation);
            throw error;
          },
        );
        openTasks.add(task);
        void task.then(
          () => openTasks.delete(task),
          () => openTasks.delete(task),
        );
        return task;
      }
      if (operation === "close") {
        const sessionId = (
          command as Extract<
            DocumentReaderProtocolCommand,
            { operation: "close" }
          >
        ).session_id;
        return protocol.execute(command).then((result) => {
          if (result.status === "closed") {
            const reservation = reservations.get(sessionId);
            if (reservation !== undefined) {
              reservations.delete(sessionId);
              committedReservations.delete(reservation);
              budget.release(reservation);
            }
          }
          return result;
        });
      }
      return protocol.execute(command);
    },
    dispose: () => {
      assertComponentStandardToolFeature(authorization, "reader.lifecycle");
      if (disposePromise !== null) return disposePromise;
      const teardown = protocol.dispose();
      const opening = [...openTasks];
      disposePromise = Promise.allSettled([teardown, ...opening])
        .then((results) => {
          const teardownResult = results[0];
          if (teardownResult?.status === "rejected") {
            throw teardownResult.reason;
          }
        })
        .then(() => {
          for (const reservation of committedReservations) {
            budget.release(reservation);
          }
          reservations.clear();
          committedReservations.clear();
        });
      return disposePromise;
    },
  });
}

function wrapSession(
  session: DocumentReaderSession,
  authorization: ReturnType<typeof requireComponentStandardToolAuthorization>,
  budget: ComponentReaderSessionBudget,
  reservation: object,
): DocumentReaderSession {
  let disposePromise: Promise<void> | null = null;
  const renderOfficeDocument = session.renderOfficeDocument?.bind(session);
  return Object.freeze({
    snapshot: () => session.snapshot(),
    read: (...args) => {
      assertComponentStandardToolFeature(authorization, "reader.render");
      return session.read(...args);
    },
    renderPdfPage: (...args) => {
      assertComponentStandardToolFeature(authorization, "reader.render");
      return session.renderPdfPage(...args);
    },
    ...(renderOfficeDocument === undefined
      ? {}
      : {
          renderOfficeDocument: (
            ...args: Parameters<typeof renderOfficeDocument>
          ) => {
            assertComponentStandardToolFeature(authorization, "reader.render");
            return renderOfficeDocument(...args);
          },
        }),
    search: (...args) => {
      assertComponentStandardToolFeature(authorization, "reader.search");
      return session.search(...args);
    },
    dispose: () => {
      assertComponentStandardToolFeature(authorization, "reader.lifecycle");
      if (disposePromise !== null) return disposePromise;
      disposePromise = session
        .dispose()
        .then(() => budget.release(reservation));
      return disposePromise;
    },
  });
}

class ComponentReaderSessionBudget {
  private readonly pending = new Set<object>();
  private readonly committed = new Set<object>();

  reserve(): object | null {
    if (
      this.pending.size + this.committed.size >=
      DOCUMENT_READER_MAX_SESSIONS
    ) {
      return null;
    }
    const reservation = {};
    this.pending.add(reservation);
    return reservation;
  }

  commit(reservation: object): void {
    if (!this.pending.delete(reservation)) {
      throw new Error("component.document_reader.reservation_invalid");
    }
    this.committed.add(reservation);
  }

  release(reservation: object): void {
    this.pending.delete(reservation);
    this.committed.delete(reservation);
  }
}

function componentReaderCapacityError(): DocumentReaderError {
  return new DocumentReaderError(
    "capacity_reached",
    "The component document-reader session limit has been reached.",
  );
}

function componentReaderCapacityResult(): DocumentReaderProtocolResult {
  const error = componentReaderCapacityError();
  return {
    status: "failed",
    session_id: null,
    result: { code: error.code, message: error.message },
  };
}

function isProtocolDisposalFailure(
  result: DocumentReaderProtocolResult,
): boolean {
  return (
    result.status === "failed" &&
    result.result !== null &&
    !Array.isArray(result.result) &&
    "code" in result.result &&
    result.result.code === "dispose_failed"
  );
}

export type {
  DocumentReaderAnchor,
  DocumentReaderByteSource,
  DocumentReaderErrorCode,
  DocumentReaderFormat,
  DocumentReaderOpenInput,
  DocumentReaderOpenOptions,
  DocumentReaderOutlineEntry,
  DocumentReaderPage,
  DocumentReaderPageRendererProps,
  DocumentReaderProtocolAdapter,
  DocumentReaderProtocolCommand,
  DocumentReaderProtocolResult,
  DocumentReaderSearchResult,
  DocumentReaderSession,
  DocumentReaderSnapshot,
  DocumentReaderTextExtraction,
  DocumentReaderSourceOpenInput,
  DocumentReaderTaskHandle,
  DocumentReaderTaskPhase,
  DocumentReaderTaskSnapshot,
  DocumentReaderTaskState,
} from "../../tools/document-reader/index.js";
export type { StandardDocumentReaderTool };
export { inheritSelectedDocumentSource } from "../../tools/document-reader/selected-source.js";
