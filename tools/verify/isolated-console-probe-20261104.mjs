import { createHash } from "node:crypto";
import { createInterface } from "node:readline";

const input = createInterface({ input: process.stdin, terminal: false, crlfDelay: Infinity });
let sequence = 0;
console.log(JSON.stringify({ event: "console_probe_ready", stdin_is_tty: process.stdin.isTTY === true, credentials_used: false }));
for await (const line of input) {
  let value;
  try { value = JSON.parse(line); } catch { console.log(JSON.stringify({ event: "console_probe_rejected", code: "probe.invalid_json" })); continue; }
  if (value?.stage === "exit" && Object.keys(value).length === 1) {
    console.log(JSON.stringify({ event: "console_probe_normal_exit", receipts: sequence }));
    input.close(); break;
  }
  if (value?.stage !== "probe" || value.sequence !== sequence + 1 || typeof value.text !== "string"
    || !Object.keys(value).every((key) => ["stage", "sequence", "text"].includes(key))) {
    console.log(JSON.stringify({ event: "console_probe_rejected", code: "probe.invalid_command" })); continue;
  }
  sequence++;
  console.log(JSON.stringify({ event: "console_probe_receipt", sequence, characters: value.text.length,
    text_sha256: createHash("sha256").update(value.text).digest("hex") }));
}
