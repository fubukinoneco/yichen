import { createContext, useContext, type ReactElement } from "react";
import type { DeliveredReadingImages } from "../delivered-images.js";

export type FormulaRenderer = (source: string, displayMode?: boolean) => ReactElement;
export const FormulaContext = createContext<FormulaRenderer | null>(null);
export type ImageRenderer = (source: string, alt: string, className?: string) => ReactElement;
export const ImageContext = createContext<ImageRenderer | null>(null);
export const DeliveredImageContext = createContext<DeliveredReadingImages>({});

export function ReadingImage({ source, alt, className }: { source: string; alt: string; className?: string }) {
  const render = useContext(ImageContext);
  return render ? render(source, alt, className) : null;
}

export function Formula({ latex, label }: { latex: string; label: string }) {
  const render = useContext(FormulaContext);
  return <div className="rr-math" aria-label={label}>{render ? render(latex, true) : <span>{label}</span>}</div>;
}
