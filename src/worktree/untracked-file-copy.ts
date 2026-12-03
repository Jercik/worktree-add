import { isUtf8 } from "node:buffer";
import * as fs from "node:fs/promises";
import path from "node:path";
import { gitNulRecords } from "../git/git.js";
import type { StatusLogger } from "../output/create-status-logger.js";
import { fallbackStatusLogger } from "../output/create-status-logger.js";
import { copyLocalEntry } from "./copy-local-entry.js";
import { isGeneratedPath } from "./is-generated-path.js";
import { isPathInside } from "./is-path-inside.js";

const hasErrorCode = (error: unknown, ...codes: string[]): boolean =>
  error instanceof Error && "code" in error && codes.includes(String(error.code));

// Git collapses a valid nested repo into one entry but lists the files of one with a broken `.git` individually.
function createNestedRepositoryFinder(
  repoRoot: string,
): (relativePath: Buffer) => Promise<Buffer | undefined> {
  const hasGitEntry = new Map<string, boolean>();

  async function containsGitEntry(directory: Buffer): Promise<boolean> {
    const key = directory.toString("hex");
    const known = hasGitEntry.get(key);
    if (known !== undefined) {
      return known;
    }
    const found = await fs
      .lstat(Buffer.concat([Buffer.from(`${repoRoot}/`), directory, Buffer.from("/.git")]))
      .then(() => true)
      .catch((error: unknown) => {
        if (hasErrorCode(error, "ENOENT")) {
          return false;
        }
        throw error;
      });
    hasGitEntry.set(key, found);
    return found;
  }

  return async (relativePath) => {
    const slash = 0x2f;
    for (
      let end = relativePath.indexOf(slash, 1);
      end !== -1;
      end = relativePath.indexOf(slash, end + 1)
    ) {
      const directory = relativePath.subarray(0, end);
      if (await containsGitEntry(directory)) {
        return directory;
      }
    }
    return undefined;
  };
}

function listLocalPaths(repoRoot: string, ignoreOptions: string[]): Buffer[] {
  return gitNulRecords(
    ["ls-files", "--others", ...ignoreOptions, "--exclude-standard", "--full-name", "-z"],
    { cwd: repoRoot },
  );
}

function quotePathBytes(bytes: Buffer): string {
  let quoted = "";
  for (const byte of bytes) {
    quoted +=
      byte < 0x20 || byte > 0x7e || byte === 0x22 || byte === 0x5c
        ? `\\${byte.toString(8).padStart(3, "0")}`
        : String.fromCodePoint(byte);
  }
  return `"${quoted}"`;
}

function displayPath(bytes: Buffer): string {
  return isUtf8(bytes) ? bytes.toString("utf8") : quotePathBytes(bytes);
}

export async function copyUntrackedFiles(
  repoRoot: string,
  destinationDirectory: string,
  options?: { dryRun?: boolean; logger?: StatusLogger },
): Promise<void> {
  const logger = options?.logger ?? fallbackStatusLogger;
  const dryRun = options?.dryRun ?? false;

  const findNestedRepository = createNestedRepositoryFinder(repoRoot);
  const skippedNestedRepositories = new Set<string>();
  const skipsPath = async (relativePath: Buffer): Promise<boolean> => {
    if (!isPathInside(repoRoot, path.resolve(repoRoot, relativePath.toString("utf8")))) {
      logger.warn(`Skipping ${displayPath(relativePath)} (path escapes repo root).`);
      return true;
    }
    if (isGeneratedPath(relativePath.toString("utf8"))) {
      return true;
    }
    const nestedRepository = await findNestedRepository(relativePath);
    if (nestedRepository === undefined) {
      return false;
    }
    const nestedName = displayPath(nestedRepository);
    if (!skippedNestedRepositories.has(nestedName)) {
      skippedNestedRepositories.add(nestedName);
      logger.warn(`Skipping ${nestedName} (nested git repository).`);
    }
    return true;
  };

  const listedPaths = new Map<string, Buffer>();
  for (const ignoreOptions of [[], ["--ignored"]]) {
    for (const entry of listLocalPaths(repoRoot, ignoreOptions)) {
      listedPaths.set(entry.toString("hex"), entry);
    }
  }

  const copies: string[] = [];
  const undecodableNames: string[] = [];
  for (const entry of listedPaths.values()) {
    if (await skipsPath(entry)) {
      continue;
    }
    if (isUtf8(entry)) {
      copies.push(entry.toString("utf8"));
    } else {
      undecodableNames.push(quotePathBytes(entry));
    }
  }
  if (undecodableNames.length > 0) {
    throw new Error(
      `Cannot copy local files whose names are not valid UTF-8: ${undecodableNames.join(", ")}. Rename them, or re-run with --no-copy.`,
    );
  }

  for (const relativePath of copies) {
    const sourcePath = path.resolve(repoRoot, relativePath);
    const destinationPath = path.join(destinationDirectory, relativePath);
    const destinationExists = await fs
      .lstat(destinationPath)
      .then(() => true)
      .catch((error: unknown) => {
        if (hasErrorCode(error, "ENOENT")) {
          return false;
        }
        throw error;
      });
    if (destinationExists) {
      logger.detail(`Skipped ${relativePath} (destination already exists).`);
      continue;
    }
    if (dryRun) {
      logger.detail(`Would copy ${relativePath}`);
      continue;
    }
    if ((await copyLocalEntry(sourcePath, destinationPath)) === "exists") {
      logger.detail(`Skipped ${relativePath} (destination already exists).`);
      continue;
    }
    logger.detail(`Copied ${relativePath}`);
  }
}
