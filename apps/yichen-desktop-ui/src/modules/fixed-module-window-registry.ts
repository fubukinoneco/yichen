import { registeredModuleLifecycleSubjects } from "../windows/runtime-lifecycle-registry.js";

export type FixedModuleWindowRendererId = string;

export type NotebookInstancePresentation = "read" | "quick" | "full";
export type MultimediaInstancePresentation = "page" | "compact" | "audio" | "study";
export type ModuleInstancePresentation = NotebookInstancePresentation | MultimediaInstancePresentation;
export type NotebookInstanceBinding =
  | Readonly<{ kind: "library" }>
  | Readonly<{ kind: "document"; documentId: string }>
  | Readonly<{ kind: "source"; sourceId: string }>;
export type ModuleInstanceBinding = NotebookInstanceBinding | Readonly<{ kind: "session" }>;
export type FixedModuleInstanceProjection = Readonly<{
  instanceId: string;
  binding: ModuleInstanceBinding;
  presentation: ModuleInstancePresentation;
}>;
export type NotebookModuleInstanceProjection = Readonly<{
  instanceId: string;
  binding: NotebookInstanceBinding;
  presentation: NotebookInstancePresentation;
}>;
export type MultimediaModuleInstanceProjection = Readonly<{
  instanceId: string;
  binding: Readonly<{ kind: "session" }>;
  presentation: MultimediaInstancePresentation;
}>;
export type NotebookModuleProjectionInput = Readonly<{
  moduleId: "system.notebook";
  instanceId: string;
  binding: NotebookInstanceBinding;
  presentation?: NotebookInstancePresentation;
  title?: string;
}>;

export function sameModuleInstanceBinding(left: ModuleInstanceBinding, right: ModuleInstanceBinding): boolean {
  if (left.kind !== right.kind) return false;
  if (left.kind === "document" && right.kind === "document") return left.documentId === right.documentId;
  if (left.kind === "source" && right.kind === "source") return left.sourceId === right.sourceId;
  return left.kind === "library" || left.kind === "session";
}

export type FixedModuleWindowDefinition = Readonly<{
  moduleId: string;
  title: string;
  minWidth: number;
  minHeight: number;
  rendererId: FixedModuleWindowRendererId;
  instanceProjection?: import("../windows/runtime-lifecycle-registry.js").RuntimeLifecycleFixedWindow["instanceProjection"];
}>;

const fixedModuleWindowDefinitions = new Map<
  string,
  FixedModuleWindowDefinition
>(
  registeredModuleLifecycleSubjects().flatMap((registration) => {
    const window = registration.fixedWindow;
    return window === null
      ? []
      : [
          [
            registration.subjectId,
            Object.freeze({
              moduleId: registration.subjectId,
              title: window.title,
              minWidth: window.minWidth,
              minHeight: window.minHeight,
              rendererId: window.rendererId,
              ...(window.instanceProjection === undefined ? {} : { instanceProjection: window.instanceProjection }),
            }),
          ] as const,
        ];
  }),
);

export function fixedModuleWindowDefinition(
  moduleId: string,
): FixedModuleWindowDefinition | null {
  return fixedModuleWindowDefinitions.get(moduleId) ?? null;
}

export function fixedModuleInstanceProjectionSupported(
  moduleId: string,
  projection: FixedModuleInstanceProjection | undefined,
): boolean {
  const capability = fixedModuleWindowDefinition(moduleId)?.instanceProjection;
  return capability !== undefined && projection !== undefined &&
    /^[A-Za-z0-9._:-]{1,128}$/.test(projection.instanceId) &&
    capability.bindingKinds.includes(projection.binding.kind) &&
    (projection.binding.kind === "library" || projection.binding.kind === "session" ||
      /^[A-Za-z0-9._:-]{1,128}$/.test(projection.binding.kind === "document" ? projection.binding.documentId : projection.binding.sourceId)) &&
    capability.styles.some(style => style.id === projection.presentation);
}

export function isNotebookModuleProjection(projection: FixedModuleInstanceProjection | undefined): projection is NotebookModuleInstanceProjection {
  return fixedModuleInstanceProjectionSupported("system.notebook", projection);
}

export function isMultimediaModuleProjection(projection: FixedModuleInstanceProjection | undefined): projection is MultimediaModuleInstanceProjection {
  return fixedModuleInstanceProjectionSupported("system.multimedia", projection);
}
