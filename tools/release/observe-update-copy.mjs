import { lstat, open, realpath } from "node:fs/promises";
import { win32 as path } from "node:path";
import { performance } from "node:perf_hooks";

export const COPY_OBSERVATION_ENV = "YICHEN_VERIFY_UPDATE_COPY";
const PROGRESS_BYTES = 4096;
const MAX_RECORDS = 32;
const SENTINELS = [
  "README.txt",
  "README-INTERCONNECT-TEST.txt",
  "docs/pixel-room/ARCHITECTURE.md",
  "runtime/file-worker/yichen-file-worker.exe",
  "runtime/file-worker/file-worker-manifest.json",
  "runtime/model-assets/models/ocr/pp-ocrv5/det/inference.yml",
  "runtime/ocr-runtime/python/Lib/site-packages/addict.py",
];

function localPath(value) {
  if (typeof value !== "string") return null;
  const plain = value.replace(/^\\\\\?\\(?=[a-z]:\\)/i, "").replaceAll("/", "\\");
  if (!/^[a-z]:\\[^\\]/i.test(plain) || plain.slice(3).split("\\").some((part) =>
    !part || part === "." || part === ".." || /[<>:"|?*\u0000-\u001f]|[. ]$/.test(part))) return null;
  return plain;
}

function pathEquals(left, right) {
  const a = localPath(left), b = localPath(right);
  return a !== null && b !== null && a.toLowerCase() === b.toLowerCase();
}

export function bindCopyObservationPaths({ candidateRoot, candidateBuildId, backupRoot, journalPath, sessionId, request }) {
  const source = localPath(candidateRoot), backup = localPath(backupRoot);
  const seal = (value) => typeof value === "string" && /^[a-f0-9]{64}$/.test(value);
  if (!source || !backup || !seal(sessionId) || !seal(candidateBuildId)
    || request?.session_id !== sessionId || request.expected_build_id !== candidateBuildId
    || !pathEquals(request.candidate_root, source) || !pathEquals(request.backup_root, backup)) return null;
  const plugin = path.dirname(source), session = path.join(backup, "yichen-upgrade-" + sessionId);
  if (!/^ns[a-z][a-f0-9]{1,8}\.tmp$/i.test(path.basename(plugin))
    || path.basename(source).toLowerCase() !== "payload"
    || !pathEquals(journalPath, path.join(session, "maintenance-journal.json"))) return null;
  return { source, plugin, progress: path.join(plugin, "update-progress-1.ini"), session, stage: path.join(session, "new-program") };
}

export function copyObservationExpectation(programFiles) {
  const index = new Map(programFiles.map((item) => [item.path, item.size_bytes]));
  return {
    program_files: programFiles.length,
    // The native copy inventory includes the top-level release manifest.
    minimum_copy_files: programFiles.length + 1,
    sentinels: SENTINELS.filter((name) => index.has(name)).map((name) => ({ name, bytes: index.get(name) })),
  };
}

const transient = () => ({ state: "transient", reason: "progress_incomplete_or_changing" });
const unknown = (reason) => ({ state: "unknown", reason });
const integer = (value) => /^\d{1,16}$/.test(value ?? "") && Number.isSafeInteger(Number(value)) ? Number(value) : null;

export function parseCopyProgress(bytes) {
  if (bytes.length !== PROGRESS_BYTES || bytes.readUInt16LE(0) !== 0xfeff) return transient();
  const [header, ...lines] = bytes.toString("utf16le", 2).trimEnd().split("\r\n");
  if (header !== "[progress]") return transient();
  const fields = new Map();
  for (const line of lines) {
    const match = /^([a-z_]+)=([a-z0-9_]+)$/.exec(line);
    if (!match || fields.has(match[1])) return transient();
    fields.set(match[1], match[2]);
  }
  const stage = fields.get("stage"), elapsed = integer(fields.get("elapsed_ms"));
  if (fields.get("schema_version") !== "1" || !/^[a-z][a-z_]{0,63}$/.test(stage ?? "") || elapsed === null) return transient();
  if (stage !== "staging" || fields.size === 3) return { state: "observed", stage, elapsed_ms: elapsed, counts: null };
  const files = integer(fields.get("files_total")), total = integer(fields.get("bytes_total"));
  const done = fields.has("files_done") || fields.has("bytes_done");
  if (fields.get("counts_scope") !== "current_copy_tree" || files === null || files < 1 || total === null
    || fields.size !== (done ? 8 : 6)
    || (done && (integer(fields.get("files_done")) !== files || integer(fields.get("bytes_done")) !== total))) return transient();
  return { state: "observed", stage, elapsed_ms: elapsed, counts: { files, bytes: total, completed: done } };
}

async function ordinaryDirectory(name) {
  const stat = await lstat(name);
  if (!stat.isDirectory() || stat.isSymbolicLink() || !pathEquals(await realpath(name), name)) throw new Error("unsafe observation directory");
}

const sameFile = (left, right) => left.ino !== 0n && left.ino === right.ino && left.dev === right.dev
  && left.size === right.size && left.mtimeNs === right.mtimeNs && left.ctimeNs === right.ctimeNs;

async function readCopyProgress(scope) {
  let handle;
  try {
    await ordinaryDirectory(scope.plugin);
    await ordinaryDirectory(scope.source);
    const selected = await lstat(scope.progress, { bigint: true });
    if (!selected.isFile() || selected.isSymbolicLink() || selected.nlink !== 1n || selected.size > BigInt(PROGRESS_BYTES)
      || !pathEquals(await realpath(scope.progress), scope.progress))
      return unknown("progress_object_outside_contract");
    if (selected.size !== BigInt(PROGRESS_BYTES)) return transient();
    handle = await open(scope.progress, "r");
    const before = await handle.stat({ bigint: true });
    if (!sameFile(selected, before) || before.nlink !== 1n) return transient();
    const bytes = Buffer.alloc(PROGRESS_BYTES), repeated = Buffer.alloc(PROGRESS_BYTES);
    if ((await handle.read(bytes, 0, bytes.length, 0)).bytesRead !== PROGRESS_BYTES
      || (await handle.read(repeated, 0, repeated.length, 0)).bytesRead !== PROGRESS_BYTES
      || !bytes.equals(repeated) || !sameFile(before, await handle.stat({ bigint: true }))) return transient();
    return parseCopyProgress(bytes);
  } catch (error) {
    return error.code === "EBUSY" || error.code === "EAGAIN" ? transient() : unknown("progress_unavailable");
  } finally {
    await handle?.close().catch(() => {});
  }
}

async function readSentinels(root, expectations) {
  try { await ordinaryDirectory(root); }
  catch (error) { return error.code === "ENOENT" ? { state: "not_found_at_sample" } : unknown("sentinel_root_unavailable"); }
  const entries = {};
  for (const { name, bytes } of expectations) {
    try {
      const parts = name.split("/"), leaf = parts.pop();
      let parent = root;
      for (const part of parts) { parent = path.join(parent, part); await ordinaryDirectory(parent); }
      const stat = await lstat(path.join(parent, leaf));
      entries[name] = stat.isFile() && !stat.isSymbolicLink() && stat.nlink === 1
        ? { state: "present", expected_size: stat.size === bytes } : unknown("sentinel_object_outside_contract");
    } catch (error) {
      entries[name] = error.code === "ENOENT" ? { state: "not_found_at_sample" } : unknown("sentinel_unavailable");
    }
  }
  return { state: "sampled", entries };
}

const progressKey = ({ elapsed_ms, ...value }) => JSON.stringify(value);

export function createCopyObservation(scope, expectation, {
  progress = readCopyProgress, sentinels = readSentinels, clock = () => performance.now(), timeoutMs = 500,
} = {}) {
  const receipt = {
    schema_version: 1,
    kind: "original_installer_copy_observation",
    scope: "Read-only program metadata. Not a commit verdict, full manifest validation, or deletion attribution.",
    status: "unknown",
    reason: scope ? "native_copy_counts_not_observed" : "payload_path_not_bound",
    ...(scope ? { source: scope.source, stage: scope.stage } : {}),
    ...expectation,
    max_records: MAX_RECORDS,
    records: [],
  };
  let lastPoll = -Infinity, lastSentinels = -Infinity, lastProgressKey, lastSignature, stopped = !scope;
  let lastSource = null, lastStage = null;
  return {
    receipt,
    async sample(phase) {
      const now = clock();
      if (stopped || (phase === "poll" && now - lastPoll < 750)) return;
      lastPoll = now;
      let timer;
      const take = async () => {
        const native = await progress(scope);
        const nextKey = progressKey(native);
        const readFiles = phase !== "poll" || nextKey !== lastProgressKey || now - lastSentinels >= 5000;
        const readSource = readFiles && phase !== "result_visible";
        const readStage = readFiles && (native.counts?.completed === true || phase === "result_visible");
        const source = readSource ? await sentinels(scope.source, expectation.sentinels) : lastSource;
        const stage = readStage ? await sentinels(scope.stage, expectation.sentinels) : lastStage;
        return { native, source, stage, nextKey, readSource, readStage };
      };
      const sample = await Promise.race([
        take().catch(() => null),
        new Promise((done) => { timer = setTimeout(() => done(null), timeoutMs); }),
      ]);
      clearTimeout(timer);
      if (!sample) {
        receipt.status = "unknown"; receipt.reason = "observation_io_incomplete"; stopped = true; return;
      }
      const { native, source, stage, nextKey, readSource, readStage } = sample;
      lastProgressKey = nextKey; lastSource = source; lastStage = stage;
      if (readSource) lastSentinels = now;
      const signature = JSON.stringify([phase, nextKey, source, stage]);
      if (signature === lastSignature) return;
      if (receipt.records.length === MAX_RECORDS) {
        receipt.status = "unknown"; receipt.reason = "observation_record_limit"; stopped = true; return;
      }
      lastSignature = signature;
      receipt.records.push({
        phase, observed_at_utc: new Date().toISOString(), native,
        source: readSource ? source : null, stage: readStage ? stage : null,
        source_count_short_in_native_snapshot: native.counts ? native.counts.files < expectation.minimum_copy_files : null,
      });
      if (native.counts) { receipt.status = "recorded"; delete receipt.reason; }
      if (phase === "result_visible") stopped = true;
    },
  };
}
