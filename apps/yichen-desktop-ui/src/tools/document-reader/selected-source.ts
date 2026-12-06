export type SelectedDocumentSourceReference = Readonly<{
  referenceId: string;
  sizeBytes: number;
  maxRangeBytes: number;
  maxBytes: number;
  renewBeforeRead: boolean;
}>;

const selectedSources = new WeakMap<object, SelectedDocumentSourceReference>();

/** Transport hints only. The host still checks its captured picker scope. */
export function registerSelectedDocumentSource<T extends object>(
  source: T,
  reference: SelectedDocumentSourceReference,
): T {
  selectedSources.set(source, Object.freeze({ ...reference }));
  return source;
}

export function inheritSelectedDocumentSource<T extends object>(
  selected: object,
  wrapper: T,
  options: Readonly<{ renewBeforeRead: boolean }>,
): T {
  const reference = selectedSources.get(selected);
  if (reference !== undefined) selectedSources.set(wrapper, Object.freeze({ ...reference, ...options }));
  return wrapper;
}

export function selectedDocumentSourceReference(source: object): SelectedDocumentSourceReference | undefined {
  return selectedSources.get(source);
}
