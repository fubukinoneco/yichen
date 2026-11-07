import { generatedAuthorRendererDescriptors } from "../components/generated-author-renderers.js";
import { generatedModuleLifecycleDescriptors } from "../modules/generated-module-lifecycle-registrations.js";

export type RuntimeLifecycleSubjectKind = "component" | "module";

export type RuntimeLifecyclePolicy = Readonly<{
  executionOwner: "projection_leases" | "application" | "module";
  closeBehavior:
    | "freeze_retain"
    | "freeze_reload_surface"
    | "continue"
    | "module_controlled";
  inactiveDesktopBehavior: "freeze_retain" | "continue" | "module_controlled";
  minimizedBehavior: "continue";
}>;

export type RuntimeLifecycleFixedWindow = Readonly<{
  rendererId: string;
  title: string;
  minWidth: number;
  minHeight: number;
  instanceProjection?: Readonly<{
    bindingKinds: ReadonlyArray<"library" | "document" | "source" | "session">;
    styles: ReadonlyArray<Readonly<{
      id: "read" | "quick" | "full" | "page" | "compact" | "audio" | "study";
      label: string;
      minWidth: number;
      minHeight: number;
    }>>;
    fullPage: boolean;
  }>;
}>;

export type GeneratedModuleLifecycleDescriptor = Readonly<{
  moduleId: string;
  aliases: ReadonlyArray<string>;
  windowKinds: ReadonlyArray<string>;
  displayName: string;
  policy: RuntimeLifecyclePolicy;
  fixedWindow: RuntimeLifecycleFixedWindow | null;
}>;

export type RuntimeLifecycleRegistration = Readonly<{
  subjectKind: RuntimeLifecycleSubjectKind;
  subjectId: string;
  canonicalSubjectId: string;
  windowKinds: ReadonlyArray<string>;
  displayName: string;
  policy: RuntimeLifecyclePolicy;
  fixedWindow: RuntimeLifecycleFixedWindow | null;
}>;

export const STANDARD_COMPONENT_RUNTIME_LIFECYCLE_POLICY: RuntimeLifecyclePolicy =
  Object.freeze({
    executionOwner: "projection_leases",
    closeBehavior: "freeze_retain",
    inactiveDesktopBehavior: "freeze_retain",
    minimizedBehavior: "continue",
  });

const registrations = buildRegistrations();
const registrationByKey = new Map(
  registrations.map(
    (registration) =>
      [
        runtimeLifecycleRegistrationKey(
          registration.subjectKind,
          registration.subjectId,
        ),
        registration,
      ] as const,
  ),
);

if (registrationByKey.size !== registrations.length) {
  throw new Error("runtime.lifecycle.subject_ids_must_be_unique");
}
const componentRegistrations = Object.freeze(
  registrations.filter(
    (registration) => registration.subjectKind === "component",
  ),
);
const moduleRegistrations = Object.freeze(
  registrations.filter((registration) => registration.subjectKind === "module"),
);
const moduleRegistrationByWindowKind = buildModuleWindowKindMap();

export function registeredRuntimeLifecycleSubjects(): ReadonlyArray<RuntimeLifecycleRegistration> {
  return registrations;
}

export function registeredComponentLifecycleSubjects(): ReadonlyArray<RuntimeLifecycleRegistration> {
  return componentRegistrations;
}

export function registeredModuleLifecycleSubjects(): ReadonlyArray<RuntimeLifecycleRegistration> {
  return moduleRegistrations;
}

export function resolveRuntimeLifecycleRegistration(
  subjectKind: RuntimeLifecycleSubjectKind,
  subjectId: string,
): RuntimeLifecycleRegistration | null {
  return (
    registrationByKey.get(
      runtimeLifecycleRegistrationKey(subjectKind, subjectId),
    ) ?? null
  );
}

export function resolveModuleLifecycleRegistrationForWindowKind(
  windowKind: string,
): RuntimeLifecycleRegistration | null {
  return moduleRegistrationByWindowKind.get(windowKind) ?? null;
}

export function runtimeLifecycleRegistrationKey(
  subjectKind: RuntimeLifecycleSubjectKind,
  subjectId: string,
): string {
  if (subjectId.length === 0) {
    throw new Error("runtime.lifecycle.subject_id_required");
  }
  return `${subjectKind}\u0000${subjectId}`;
}

function buildRegistrations(): ReadonlyArray<RuntimeLifecycleRegistration> {
  const componentLabels = new Map<string, string>();
  for (const descriptor of generatedAuthorRendererDescriptors) {
    const existingLabel = componentLabels.get(descriptor.componentId);
    if (existingLabel !== undefined && existingLabel !== descriptor.label) {
      throw new Error("runtime.lifecycle.component_label_mismatch");
    }
    componentLabels.set(descriptor.componentId, descriptor.label);
  }

  const componentRegistrations = [...componentLabels]
    .sort(([left], [right]) => left.localeCompare(right))
    .map(([componentId, displayName]) =>
      freezeRegistration({
        subjectKind: "component",
        subjectId: componentId,
        canonicalSubjectId: componentId,
        windowKinds: Object.freeze([]),
        displayName,
        policy: STANDARD_COMPONENT_RUNTIME_LIFECYCLE_POLICY,
        fixedWindow: null,
      }),
    );

  const moduleRegistrations = generatedModuleLifecycleDescriptors.flatMap(
    (descriptor) =>
      [descriptor.moduleId, ...descriptor.aliases].map((subjectId) =>
        freezeRegistration({
          subjectKind: "module",
          subjectId,
          canonicalSubjectId: descriptor.moduleId,
          windowKinds: descriptor.windowKinds,
          displayName: descriptor.displayName,
          policy: descriptor.policy,
          fixedWindow: descriptor.fixedWindow,
        }),
      ),
  );

  return Object.freeze(
    [...componentRegistrations, ...moduleRegistrations].sort((left, right) => {
      const kindOrder = left.subjectKind.localeCompare(right.subjectKind);
      return kindOrder !== 0
        ? kindOrder
        : left.subjectId.localeCompare(right.subjectId);
    }),
  );
}

function buildModuleWindowKindMap(): ReadonlyMap<
  string,
  RuntimeLifecycleRegistration
> {
  const result = new Map<string, RuntimeLifecycleRegistration>();
  for (const descriptor of generatedModuleLifecycleDescriptors) {
    const registration = registrationByKey.get(
      runtimeLifecycleRegistrationKey("module", descriptor.moduleId),
    );
    if (registration === undefined) {
      throw new Error("runtime.lifecycle.canonical_module_missing");
    }
    for (const windowKind of descriptor.windowKinds) {
      if (result.has(windowKind)) {
        throw new Error("runtime.lifecycle.window_kind_must_be_unique");
      }
      result.set(windowKind, registration);
    }
  }
  return result;
}

function freezeRegistration(
  registration: RuntimeLifecycleRegistration,
): RuntimeLifecycleRegistration {
  return Object.freeze({
    ...registration,
    windowKinds: Object.freeze([...registration.windowKinds]),
    policy: Object.freeze({ ...registration.policy }),
    fixedWindow:
      registration.fixedWindow === null
        ? null
        : Object.freeze({ ...registration.fixedWindow }),
  });
}
