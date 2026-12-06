import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  readFileSync,
  readdirSync,
  statSync,
  writeFileSync,
} from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const toolRoot = path.dirname(fileURLToPath(import.meta.url));
const workspaceRoot = path.resolve(toolRoot, "../..");
const manifestPath = path.join(toolRoot, "Cargo.toml");
const targetTriple = "x86_64-pc-windows-msvc";
const publicNoticePath = path.join(
  workspaceRoot,
  "apps/yichen-desktop-ui/public/ai-avatar/VRM_RENDERER_THIRD_PARTY_LICENSES.txt",
);
const inventoryPath = path.join(toolRoot, "DEPENDENCY_LICENSES.md");
const metadataResult = spawnSync(
  "cargo",
  [
    "metadata",
    "--offline",
    "--format-version",
    "1",
    "--manifest-path",
    manifestPath,
  ],
  {
    cwd: workspaceRoot,
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    windowsHide: true,
  },
);
if (metadataResult.status !== 0) {
  throw new Error(
    `cargo metadata failed:\n${metadataResult.stderr || metadataResult.stdout}`,
  );
}

const metadata = JSON.parse(metadataResult.stdout);
const rootPackage = metadata.packages.find(
  (item) => item.name === "yichen-ai-avatar-renderer-probe",
);
if (rootPackage === undefined) {
  throw new Error("renderer package is missing from cargo metadata");
}
const treeResult = spawnSync(
  "cargo",
  [
    "tree",
    "--offline",
    "--manifest-path",
    manifestPath,
    "--target",
    targetTriple,
    "--edges",
    "normal,build",
    "--prefix",
    "none",
    "--format",
    "{p}",
  ],
  {
    cwd: workspaceRoot,
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    windowsHide: true,
  },
);
if (treeResult.status !== 0) {
  throw new Error(
    `cargo tree failed:\n${treeResult.stderr || treeResult.stdout}`,
  );
}
const activePackageKeys = new Set();
for (const line of treeResult.stdout.split(/\r?\n/u)) {
  const match = /^(\S+) v(\S+)/u.exec(line.trim());
  if (match !== null) activePackageKeys.add(`${match[1]}\0${match[2]}`);
}
if (!activePackageKeys.has(`${rootPackage.name}\0${rootPackage.version}`)) {
  throw new Error(`cargo tree did not include the renderer root for ${targetTriple}`);
}
const nodes = new Map(metadata.resolve.nodes.map((node) => [node.id, node]));
const reachable = new Set();
const pending = [rootPackage.id];
while (pending.length > 0) {
  const id = pending.pop();
  if (id === undefined || reachable.has(id)) continue;
  reachable.add(id);
  const node = nodes.get(id);
  if (node === undefined) continue;
  for (const dependency of node.dependencies) pending.push(dependency);
}

const packages = metadata.packages
  .filter(
    (item) =>
      reachable.has(item.id) &&
      item.id !== rootPackage.id &&
      activePackageKeys.has(`${item.name}\0${item.version}`),
  )
  .sort((left, right) =>
    `${left.name}\0${left.version}\0${left.id}`.localeCompare(
      `${right.name}\0${right.version}\0${right.id}`,
      "en",
    ),
  );

const licenseFilePattern =
  /^(?:license|licence|copying|copyright|notice|unlicense)(?:$|[._-])/iu;
const packageLicenseFiles = packages.map((item) => {
  const packageRoot = path.dirname(item.manifest_path);
  const candidates = new Set(
    readdirSync(packageRoot)
      .filter((name) => licenseFilePattern.test(name))
      .map((name) => path.join(packageRoot, name)),
  );
  if (typeof item.license_file === "string" && item.license_file !== "") {
    candidates.add(path.resolve(packageRoot, item.license_file));
  }
  const readable = [...candidates]
    .filter((candidate) => {
      try {
        return statSync(candidate).isFile();
      } catch {
        return false;
      }
    })
    .sort((left, right) => left.localeCompare(right, "en"));
  return { item, packageRoot, readable };
});
const apacheFallbackPath = packageLicenseFiles
  .flatMap(({ readable }) => readable)
  .find((candidate) => /apache/iu.test(path.basename(candidate)));
if (apacheFallbackPath === undefined) {
  throw new Error("resolved dependency graph has no Apache-2.0 license text");
}
const cc0FallbackPath = path.join(
  toolRoot,
  "license-fallbacks",
  "CC0-1.0.txt",
);
const licenseBlobs = new Map();
for (const { item, packageRoot, readable } of packageLicenseFiles) {
  const selected =
    readable.length > 0
      ? readable.map((candidate) => ({
          candidate,
          sourceName: path.basename(candidate),
        }))
      : item.license?.includes("Apache-2.0")
        ? [
            {
              candidate: apacheFallbackPath,
              sourceName:
                "Apache-2.0 selected from the package Cargo OR expression",
            },
          ]
        : item.license === "CC0-1.0"
          ? [
              {
                candidate: cc0FallbackPath,
                sourceName: "canonical CC0-1.0 fallback",
              },
            ]
          : [];
  if (selected.length === 0) {
    throw new Error(
      `${item.name} ${item.version} has no distributable license text in ${packageRoot}`,
    );
  }
  for (const { candidate, sourceName } of selected) {
    const bytes = readFileSync(candidate);
    if (bytes.length === 0 || bytes.length > 2 * 1024 * 1024) {
      throw new Error(`invalid license file size: ${candidate}`);
    }
    const digest = createHash("sha256").update(bytes).digest("hex");
    const existing = licenseBlobs.get(digest);
    const owner = `${item.name} ${item.version}`;
    if (existing === undefined) {
      licenseBlobs.set(digest, {
        owners: [owner],
        sourceNames: [sourceName],
        text: bytes.toString("utf8").replaceAll("\r\n", "\n").trimEnd(),
      });
    } else {
      if (!existing.owners.includes(owner)) existing.owners.push(owner);
      if (!existing.sourceNames.includes(sourceName)) {
        existing.sourceNames.push(sourceName);
      }
    }
  }
}

const generatedCommand =
  "node tools/ai-avatar-renderer-probe/generate-dependency-licenses.mjs";
const inventory = [
  "# VRM Renderer Dependency License Inventory",
  "",
  `This file is generated from the renderer's resolved Cargo dependency graph for \`${targetTriple}\`.`,
  `Regenerate it with \`${generatedCommand}\`. The same command writes the`,
  "license-text bundle shipped by the desktop frontend at",
  "`apps/yichen-desktop-ui/public/ai-avatar/VRM_RENDERER_THIRD_PARTY_LICENSES.txt`.",
  "",
  "| Crate | Resolved version | Cargo license expression | Source |",
  "| --- | --- | --- | --- |",
  ...packages.map(
    (item) =>
      `| \`${item.name}\` | ${item.version} | \`${item.license ?? item.license_file ?? "license file"}\` | ${item.repository ?? item.homepage ?? item.source ?? "local"} |`,
  ),
  "",
  `Resolved transitive packages: ${packages.length}.`,
  `Unique shipped license/notice texts: ${licenseBlobs.size}.`,
  "",
  "The default model has a separate source, checksum, embedded permission",
  "metadata, and asset-license record at",
  "`assets/ai-avatar/vrm/default/SOURCE.md`.",
  "",
].join("\n");
writeFileSync(inventoryPath, inventory, "utf8");

const notice = [
  "YICHEN VRM RENDERER THIRD-PARTY LICENSE TEXTS",
  "",
  `Generated by: ${generatedCommand}`,
  `Target: ${targetTriple}`,
  `Resolved transitive packages: ${packages.length}`,
  "",
  "PACKAGE INVENTORY",
  "",
  ...packages.map(
    (item) =>
      `${item.name} ${item.version} | ${item.license ?? item.license_file ?? "license file"} | ${item.repository ?? item.homepage ?? item.source ?? "local"}`,
  ),
  "",
  ...[...licenseBlobs.entries()]
    .sort(([left], [right]) => left.localeCompare(right, "en"))
    .flatMap(([digest, entry]) => [
      "=".repeat(79),
      `SHA-256: ${digest}`,
      `Used by: ${entry.owners.sort().join(", ")}`,
      `Source filenames: ${entry.sourceNames.sort().join(", ")}`,
      "-".repeat(79),
      entry.text,
      "",
    ]),
].join("\n");
writeFileSync(publicNoticePath, notice, "utf8");
