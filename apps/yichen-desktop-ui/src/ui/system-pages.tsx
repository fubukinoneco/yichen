import { effectAttributes } from "../design/effects.js";

export function SystemLoadingPage({
  title,
  detail,
}: Readonly<{ title: string; detail: string }>) {
  return (
    <section className="system-state-page" aria-live="polite" aria-busy="true">
      <span className="system-progress" aria-hidden="true" />
      <h1>{title}</h1>
      <p>{detail}</p>
    </section>
  );
}

export function SystemErrorPage({
  message,
  onRetry,
}: Readonly<{ message: string; onRetry: () => void }>) {
  return (
    <section className="system-state-page" role="alert">
      <h1>易辰暂时无法继续</h1>
      <p>{message}</p>
      <button
        type="button"
        onClick={onRetry}
        {...effectAttributes("press_feedback")}
      >
        重新连接
      </button>
    </section>
  );
}
