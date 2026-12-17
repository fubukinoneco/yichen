import type { ReactNode } from "react";

export type ExpressionEntry = Readonly<{
  type: string;
  example: Readonly<Record<string, unknown>>;
  parse: (input: Readonly<Record<string, unknown>>) => null | Readonly<{
    summary: string;
    render: (context?: Readonly<{ allowRun: boolean }>) => ReactNode;
  }>;
}>;
