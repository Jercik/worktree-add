import { describe, expect, it } from "vitest";

import { branchArgumentFor, normalizeBranchName } from "./git.js";

describe("normalizeBranchName", () => {
  it.each([
    ["feature/a", "feature/a"],
    [" feature/a ", "feature/a"],
    ["origin/feature/a", "feature/a"],
    ["remotes/origin/feature/a", "feature/a"],
    ["refs/remotes/origin/feature/a", "feature/a"],
    ["refs/heads/feature/a", "feature/a"],
  ])("reads %j as branch %j", (input, branch) => {
    expect(normalizeBranchName(input)).toBe(branch);
  });

  it("keeps the rest of the name after removing one prefix", () => {
    expect(normalizeBranchName("refs/heads/origin/feature/a")).toBe("origin/feature/a");
    expect(normalizeBranchName("origin/origin/feature/a")).toBe("origin/feature/a");
  });
});

describe("branchArgumentFor", () => {
  it.each(["feature/a", "origin/feature/a", "refs/heads/feature/a", "remotes/origin/feature/a"])(
    "names local branch %j in a form normalizeBranchName reads back",
    (branch) => {
      expect(normalizeBranchName(branchArgumentFor(branch))).toBe(branch);
    },
  );

  it("leaves a name without a stripped prefix as it is", () => {
    expect(branchArgumentFor("feature/a")).toBe("feature/a");
  });
});
