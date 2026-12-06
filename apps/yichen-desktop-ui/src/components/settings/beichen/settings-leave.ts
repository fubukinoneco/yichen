import { type RefObject, useLayoutEffect, useRef, useState } from "react";
import {
  type XingshiFormalDisplayScope,
  xingshiFormalBridgeOrigin,
} from "../../../platform/xingshi-formal-runtime.js";
import { createBeichenSettingsLeaveClient } from "./settings-leave-client.js";

type LeaveGuard = () => Promise<boolean>;
export type RegisterBeichenSettingsLeaveGuard = (guard: LeaveGuard | null) => void;

export function useBeichenSettingsLeaveGuard(
  frame: RefObject<HTMLIFrameElement | null>,
  url: string | null,
  scope: XingshiFormalDisplayScope | null,
  register: RegisterBeichenSettingsLeaveGuard | undefined,
) {
  const registration = useRef<LeaveGuard | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [confirmation, setConfirmation] = useState<((leave: boolean) => void) | null>(null);
  useLayoutEffect(() => {
    setNotice(null);
    setConfirmation(null);
    const element = frame.current;
    if (!element || url === null || register === undefined) return;
    const client = scope === null ? null : createBeichenSettingsLeaveClient(
      window, element, xingshiFormalBridgeOrigin(url), scope,
    );
    let active = true;
    let checking = false;
    let revision = 0;
    let settleConfirmation: ((leave: boolean) => void) | null = null;
    const onLoad = () => {
      revision++;
      client?.invalidate();
      settleConfirmation?.(false);
      setNotice(null);
    };
    element.addEventListener("load", onLoad);
    const guard: LeaveGuard = async () => {
      if (!active || checking || frame.current !== element) return false;
      checking = true;
      setNotice(null);
      const started = revision, wasInert = element.inert;
      const isCurrent = () => active && revision === started && frame.current === element;
      const report = (state: "blocked" | "unavailable") => {
        setNotice(state === "blocked"
          ? "北辰中枢仍在处理当前操作。请等待结果后再切换。"
          : "无法确认北辰中枢当前页面的状态，已保留页面。请稍后再试。");
        return false;
      };
      element.inert = true;
      try {
        const first = await client?.read();
        if (!isCurrent()) return false;
        if (!first) return report("unavailable");
        if (first.state === "blocked") return report("blocked");
        if (first.state === "clean") return true;
        const discard = await new Promise<boolean>(resolve => {
          settleConfirmation = leave => {
            settleConfirmation = null;
            if (active) setConfirmation(null);
            resolve(leave);
          };
          setConfirmation(() => settleConfirmation);
        });
        if (!discard || !isCurrent()) return false;
        const confirmed = await client?.read(first);
        if (!isCurrent()) return false;
        if (!confirmed) return report("unavailable");
        if (confirmed.state === "blocked") return report("blocked");
        return true;
      } finally {
        checking = false;
        element.inert = wasInert;
      }
    };
    registration.current = guard;
    register(guard);
    return () => {
      active = false;
      element.removeEventListener("load", onLoad);
      client?.dispose();
      settleConfirmation?.(false);
      if (registration.current === guard) {
        registration.current = null;
        register(null);
      }
    };
  }, [frame, register, scope, url]);
  return { notice, confirmation };
}
