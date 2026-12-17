import labels from "./interactive-tool-labels.json" with { type: "json" };

const labelByRef = new Map(Object.entries(labels));

export function interactiveToolLabel(descriptorRef: string): string {
  return labelByRef.get(descriptorRef) ?? (/^tool-package:[a-f0-9]{64}$/u.test(descriptorRef) ? "工具包工具" : "工具调用");
}
