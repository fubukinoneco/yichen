import type { LocalFileMediaSeed } from "./component-authoring-api.js";
import type { ComponentCatalogOpenResult } from "./component-catalog-model.js";

export type ComponentLocalFileInputs = Readonly<Record<string, LocalFileMediaSeed>>;
export type OpenLocalFileMedia = (componentId: string, seed: LocalFileMediaSeed) => Promise<ComponentCatalogOpenResult>;
export type ConsumeLocalFileMediaSeed = (componentId: string, instanceId: string, seed: LocalFileMediaSeed) => void;

export function componentLocalFileInputKey(componentId: string, instanceId: string): string {
  return JSON.stringify([componentId, instanceId]);
}

export function captureLocalFileMediaSeed(seed: LocalFileMediaSeed): LocalFileMediaSeed {
  return Object.freeze({ view: Object.freeze({ view_ref: seed.view.view_ref, page_generation: seed.view.page_generation }),
    entry_ref: seed.entry_ref, expected_revision: seed.expected_revision, kind: seed.kind });
}

export function consumeComponentLocalFileInput(inputs: ComponentLocalFileInputs, key: string,
  seed: LocalFileMediaSeed): ComponentLocalFileInputs {
  if (inputs[key] !== seed) return inputs;
  const next = { ...inputs };
  delete next[key];
  return next;
}

export function retainComponentLocalFileInputs(inputs: ComponentLocalFileInputs,
  instances: ReadonlyArray<Readonly<{ componentId: string; instanceId: string }>>): ComponentLocalFileInputs {
  const live = new Set(instances.map(value => componentLocalFileInputKey(value.componentId, value.instanceId)));
  const entries = Object.entries(inputs).filter(([key]) => live.has(key));
  return entries.length === Object.keys(inputs).length ? inputs : Object.fromEntries(entries);
}
