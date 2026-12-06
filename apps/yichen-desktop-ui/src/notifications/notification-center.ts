export type NotificationLevel = "info" | "success" | "warning" | "error";

export type NotificationDismissal = "auto" | "acknowledge";

export type SystemNotification = Readonly<{
  id: string;
  source: string;
  message: string;
  level: NotificationLevel;
  createdAtUnixMs: number;
  durationMs: number;
  dismissal: NotificationDismissal;
  acknowledgedAtUnixMs: number | null;
}>;

export type NotificationInput = Readonly<{
  source: string;
  message: string;
  level?: NotificationLevel;
  durationMs?: number;
  dismissal?: NotificationDismissal;
  onAcknowledge?: () => void | Promise<void>;
}>;

const DEFAULT_DURATION_MS = 2_000;
const MAX_HISTORY = 500;
let sequence = 0;
let notifications: ReadonlyArray<SystemNotification> = [];
const listeners = new Set<() => void>();
const acknowledgementHandlers = new Map<string, () => void | Promise<void>>();
const acknowledgementsInFlight = new Set<string>();

export function publishNotification(input: NotificationInput): string {
  const source = normalizedText(input.source, "易辰", 80);
  const message = normalizedText(input.message, "操作已完成", 500);
  const createdAtUnixMs = Date.now();
  const id = `notification-${createdAtUnixMs}-${sequence++}`;
  const durationMs = clampDuration(input.durationMs ?? DEFAULT_DURATION_MS);
  const dismissal = input.dismissal ?? "auto";
  notifications = [
    {
      id,
      source,
      message,
      level: input.level ?? "info",
      createdAtUnixMs,
      durationMs,
      dismissal,
      acknowledgedAtUnixMs: null,
    },
    ...notifications,
  ].slice(0, MAX_HISTORY);
  if (dismissal === "acknowledge" && input.onAcknowledge !== undefined) {
    acknowledgementHandlers.set(id, input.onAcknowledge);
  }
  pruneAcknowledgementHandlers();
  emit();
  return id;
}

export async function acknowledgeNotification(id: string): Promise<boolean> {
  const notification = notifications.find((item) => item.id === id);
  if (
    notification === undefined ||
    notification.dismissal !== "acknowledge" ||
    notification.acknowledgedAtUnixMs !== null ||
    acknowledgementsInFlight.has(id)
  ) {
    return false;
  }
  acknowledgementsInFlight.add(id);
  try {
    const handler = acknowledgementHandlers.get(id);
    if (handler !== undefined) await handler();
    acknowledgementHandlers.delete(id);
    const acknowledgedAtUnixMs = Date.now();
    notifications = notifications.map((item) =>
      item.id === id ? { ...item, acknowledgedAtUnixMs } : item,
    );
    emit();
    return true;
  } finally {
    acknowledgementsInFlight.delete(id);
  }
}

export function getNotificationSnapshot(): ReadonlyArray<SystemNotification> {
  return notifications;
}

export function captureNotificationHistory(): ReadonlyArray<SystemNotification> {
  return [...notifications];
}

export function subscribeNotifications(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function clearNotificationHistory(): void {
  if (notifications.length === 0) return;
  notifications = [];
  acknowledgementHandlers.clear();
  acknowledgementsInFlight.clear();
  emit();
}

function emit(): void {
  for (const listener of listeners) listener();
}

function pruneAcknowledgementHandlers(): void {
  const retained = new Set(notifications.map((item) => item.id));
  for (const id of acknowledgementHandlers.keys()) {
    if (!retained.has(id)) acknowledgementHandlers.delete(id);
  }
  for (const id of acknowledgementsInFlight) {
    if (!retained.has(id)) acknowledgementsInFlight.delete(id);
  }
}

function normalizedText(
  value: string,
  fallback: string,
  maxChars: number,
): string {
  const text = value.trim().replace(/\s+/g, " ");
  return (text || fallback).slice(0, maxChars);
}

function clampDuration(value: number): number {
  if (!Number.isFinite(value)) return DEFAULT_DURATION_MS;
  return Math.min(30_000, Math.max(800, Math.round(value)));
}
