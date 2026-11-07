import { LoaderCircle } from "lucide-react";
import { useEffect, useState } from "react";

export function ServerNetworkOperationProgress({
  title,
  detail,
  durationSeconds,
}: Readonly<{
  title: string;
  detail: string;
  durationSeconds: number;
}>) {
  const [remainingSeconds, setRemainingSeconds] = useState(durationSeconds);

  useEffect(() => {
    const timer = globalThis.setInterval(() => {
      setRemainingSeconds((current) => Math.max(0, current - 1));
    }, 1_000);
    return () => globalThis.clearInterval(timer);
  }, []);

  return (
    <div className="server-network-operation-progress-layer">
      <section
        className="server-network-operation-progress-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="server-network-operation-progress-title"
      >
        <LoaderCircle className="spin" size={24} aria-hidden="true" />
        <div>
          <strong id="server-network-operation-progress-title">{title}</strong>
          <span>{detail}</span>
        </div>
        <time aria-live="polite">剩余 {remainingSeconds} 秒</time>
      </section>
    </div>
  );
}
