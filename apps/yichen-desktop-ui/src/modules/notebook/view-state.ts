import {
  useCallback,
  useRef,
  useState,
  type Dispatch,
  type SetStateAction,
} from "react";

export interface NotebookViewStateOwner {
  getViewState<T>(): T | undefined;
  setViewState(value: unknown): void;
}

/** Presentation state stays with the instance when its renderer is handed off. */
export function useNotebookViewState<T>(
  owner: NotebookViewStateOwner,
  key: string,
  initial: T | (() => T),
): [T, Dispatch<SetStateAction<T>>] {
  const [value, setValue] = useState<T>(() => {
    const saved = owner.getViewState<Record<string, unknown>>();
    return saved && Object.hasOwn(saved, key)
      ? (saved[key] as T)
      : typeof initial === "function"
        ? (initial as () => T)()
        : initial;
  });
  const current = useRef(value);
  current.current = value;
  const update = useCallback<Dispatch<SetStateAction<T>>>(
    (next) => {
      const resolved =
        typeof next === "function"
          ? (next as (previous: T) => T)(current.current)
          : next;
      current.current = resolved;
      owner.setViewState({
        ...owner.getViewState<Record<string, unknown>>(),
        [key]: resolved,
      });
      setValue(resolved);
    },
    [owner, key],
  );
  return [value, update];
}
