// Embedded by the adjacent Rust example, not loaded by product chats.
const worker = new Worker("./assets/html-vm-worker.js", { type: "module" });
let phase = 0;
const done = (result) => {
  worker.terminate();
  document.title = "qa:" + result;
};
worker.onerror = () => done("worker_error");
worker.onmessage = ({data}) => {
  if (data.type === "heartbeat") return;
  if (data.type === "error") return done(data.code);
  const button = data.frame?.root.children.find(node => node.tag === "button");
  if (button?.children[0] === "isolated" && phase === 0) {
    phase++;
    worker.postMessage({type:"event",event:{type:"click", id:button.id}});
  } else done(phase === 1 && button?.children[0] === "42" ? "complete" : "unexpected_frame");
};
worker.postMessage({ type:"start", html: `<button id="b">0</button><script>
const b = document.getElementById("b");
b.textContent = [typeof fetch,typeof window.__TAURI_INTERNALS__, typeof process, typeof require, typeof WebSocket].every(v => v === "undefined") ? "isolated" : "failed";
b.addEventListener("click", () => b.textContent = String(6 * 7));
</script>` });
