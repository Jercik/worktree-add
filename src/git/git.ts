import type { SpawnSyncReturns } from "node:child_process";
import { spawnSync } from "node:child_process";
import * as fs from "node:fs/promises";
import * as readline from "node:readline/promises";
import type { BranchConfig } from "./parse-branch-config.js";
import { parseBranchConfig } from "./parse-branch-config.js";

interface GitOptions {
  cwd?: string;
  input?: string;
}

export function runGitRaw(args: string[], options: GitOptions): SpawnSyncReturns<Buffer> {
  return spawnSync("git", args, {
    maxBuffer: 100 * 1024 * 1024,
    stdio: [options.input === undefined ? "ignore" : "pipe", "pipe", "pipe"],
    env: { ...process.env, GIT_TERMINAL_PROMPT: "0" },
    ...(options.cwd && { cwd: options.cwd }),
    ...(options.input !== undefined && { input: options.input }),
  });
}

export function git(...arguments_: [...string[], GitOptions] | string[]): string {
  let options: GitOptions = {};
  let gitArguments: string[];

  const lastArgument = arguments_.at(-1);
  if (lastArgument && typeof lastArgument === "object") {
    options = lastArgument;
    gitArguments = arguments_.slice(0, -1) as string[];
  } else {
    gitArguments = arguments_ as string[];
  }

  return gitBytes(gitArguments, options).toString("utf8").trim();
}

function gitBytes(gitArguments: string[], options: GitOptions): Buffer {
  const result = runGitRaw(gitArguments, options);
  if (result.error) {
    throw result.error;
  }
  if (result.status !== 0) {
    throw new Error(
      result.stderr?.toString("utf8") || `git ${gitArguments[0] ?? "command"} failed`,
    );
  }
  return result.stdout;
}

export function gitNulRecords(gitArguments: string[], options: GitOptions): Buffer[] {
  const output = gitBytes(gitArguments, options);
  if (output.length > 0 && output.at(-1) !== 0) {
    throw new Error(
      `git ${gitArguments[0] ?? "command"} returned -z output whose last record is not NUL-terminated.`,
    );
  }
  const records: Buffer[] = [];
  for (let start = 0; start < output.length;) {
    const end = output.indexOf(0, start);
    records.push(output.subarray(start, end));
    start = end + 1;
  }
  return records;
}

export function normalizeBranchName(name: string): string {
  const trimmed = name.trim();
  return trimmed
    .replace(/^refs\/heads\//u, "")
    .replace(/^refs\/remotes\/origin\//u, "")
    .replace(/^remotes\/origin\//u, "")
    .replace(/^origin\//u, "");
}

export function localBranchExists(branch: string): boolean {
  try {
    const normalized = normalizeBranchName(branch);
    git("show-ref", "--verify", "--quiet", `refs/heads/${normalized}`);
    return true;
  } catch {
    return false;
  }
}

// Network/auth failures surface so callers must choose whether offline fallback is allowed.
export function remoteBranchExists(branch: string): boolean {
  return getRemoteBranchCommit(branch) !== undefined;
}

/** The commit origin's branch points at right now, or undefined when origin has no such branch. */
export function getRemoteBranchCommit(branch: string): string | undefined {
  const normalized = normalizeBranchName(branch);
  // Use a fully-qualified ref to avoid option-parsing ambiguity for branch
  // names starting with '-'.
  const output = git("ls-remote", "--heads", "origin", `refs/heads/${normalized}`);
  const commit = output.split(/\s+/u)[0];
  return commit === undefined || commit === "" ? undefined : commit;
}

/** The checked-out branch, or undefined when `HEAD` is detached. */
export function getCurrentBranch(): string | undefined {
  try {
    return git("symbolic-ref", "--quiet", "--short", "HEAD");
  } catch {
    return undefined;
  }
}

export function isAncestor(ancestor: string, descendant: string): boolean {
  try {
    git("merge-base", "--is-ancestor", ancestor, descendant);
    return true;
  } catch {
    return false;
  }
}

// Fetch only refreshes the remote-tracking ref; local branch heads stay untouched.
export function fetchOriginBranch(branch: string): void {
  const normalized = normalizeBranchName(branch);
  const refspec = `+refs/heads/${normalized}:refs/remotes/origin/${normalized}`;
  git("fetch", "origin", "--", refspec);
}

export function resolveCommit(revision: string): string | undefined {
  try {
    return git("rev-parse", "--verify", "--quiet", `${revision}^{commit}`);
  } catch {
    return undefined;
  }
}

export function readBranchConfig(branchName: string): BranchConfig {
  return parseBranchConfig(git("config", "--local", "--null", "--list"), branchName);
}

export function getLocalBranchHead(branch: string): string | undefined {
  try {
    const normalized = normalizeBranchName(branch);
    return git("rev-parse", `refs/heads/${normalized}`);
  } catch {
    return undefined;
  }
}

export function getRemoteBranchHead(branch: string): string | undefined {
  try {
    const normalized = normalizeBranchName(branch);
    return git("rev-parse", `refs/remotes/origin/${normalized}`);
  } catch {
    return undefined;
  }
}

export function getAheadBehindCounts(
  localHead: string,
  remoteHead: string,
): { ahead: number; behind: number } {
  const output = git("rev-list", "--left-right", "--count", `${localHead}...${remoteHead}`);
  const [aheadRaw, behindRaw] = output.split(/\s+/u);
  const ahead = Math.trunc(Number(aheadRaw ?? "0"));
  const behind = Math.trunc(Number(behindRaw ?? "0"));
  return {
    ahead: Number.isNaN(ahead) ? 0 : ahead,
    behind: Number.isNaN(behind) ? 0 : behind,
  };
}

export function toSafePathSegment(input: string): string {
  return input
    .trim()
    .replaceAll(/[\\/:*?"<>|]/gu, "-")
    .replaceAll(/\s+/gu, "-")
    .replaceAll(/\.+$/gu, "")
    .replaceAll(/-+/gu, "-");
}

export async function fileExists(p: string): Promise<boolean> {
  try {
    await fs.access(p);
    return true;
  } catch {
    return false;
  }
}

async function prompt(message: string): Promise<string> {
  const rl = readline.createInterface({
    input: process.stdin,
    output: process.stderr,
  });

  try {
    return await rl.question(message);
  } finally {
    rl.close();
  }
}

export async function confirm(message: string): Promise<boolean> {
  const answer = await prompt(`${message} [y/N] `);
  const normalized = answer.trim().toLowerCase();
  return normalized === "y" || normalized === "yes";
}
