import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

// Input the script refuses before it calls GitHub, so no `gh` is needed.

const SCRIPT = fileURLToPath(new URL("post-review.mjs", import.meta.url));
const NEEDS_PARTS = /input needs "notReviewed"/;
const OTHER_PULL_REQUEST = /context file is for pull request 6, not 5/;

function post(round) {
  return spawnSync(process.execPath, [SCRIPT], {
    encoding: "utf8",
    input: JSON.stringify({
      prNumber: 5,
      reviewedSha: "aaa",
      round: 1,
      summary: "No new findings.",
      dryRun: true,
      ...round,
    }),
  });
}

test("notReviewed holds folder paths and nothing else", () => {
  for (const notReviewed of [
    undefined,
    "website/",
    [{ path: "website/" }],
    [null],
    [42],
    [" "],
  ]) {
    const result = post({ notReviewed });
    assert.equal(result.status, 1, JSON.stringify(notReviewed));
    assert.match(result.stderr, NEEDS_PARTS);
  }
});

test("a context file from another pull request is refused", () => {
  const folder = mkdtempSync(join(tmpdir(), "post-review-"));
  try {
    const contextFile = join(folder, "context.json");
    writeFileSync(contextFile, JSON.stringify({ pr: { number: 6 } }));
    const result = post({ notReviewed: ["website/"], contextFile });
    assert.equal(result.status, 1);
    assert.match(result.stderr, OTHER_PULL_REQUEST);
  } finally {
    rmSync(folder, { recursive: true, force: true });
  }
});
