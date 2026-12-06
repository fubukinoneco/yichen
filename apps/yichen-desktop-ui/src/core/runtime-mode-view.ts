import type { RuntimeMode } from "../../../../.tmp/yichen-contracts/index.js";

export function runtimeModeLabel(mode: RuntimeMode): string {
  switch (mode) {
    case "personal":
      return "个人模式";
    case "server":
      return "服务器模式";
    case "hybrid":
      return "混合模式";
  }
}
