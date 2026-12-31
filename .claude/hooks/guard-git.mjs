/**
 * The git rules for the AI assistant's Bash calls, run by guard-bash.mjs.
 *
 * Blocks what an assistant should never do on its own:
 *   1. Switch the git hooks off: `--no-verify`, `LEFTHOOK=0`, `core.hooksPath`.
 *   2. Rewrite shared history with a plain force push (`--force-with-lease` is
 *      allowed: it refuses to clobber work it hasn't seen).
 *   3. Push straight to a branch that only changes through a pull request.
 *   4. Throw away uncommitted or stashed work: `reset --hard`, `clean -f`,
 *      `restore`, `checkout -- <path>`, `switch -f`, `stash drop`.
 *   5. Delete a branch, local or remote. Unmerged commits on it are gone.
 *
 * Each rule reads the words of one git command, as shell-words.mjs splits them:
 * the subcommand and its arguments, quotes removed. So `rm -f` in another
 * command is never a force push, a branch called `push-fix` is not a push, and
 * `--hard` inside a commit message is not a flag.
 *
 * It catches mistakes. It is not a wall: a shell has endless ways to spell a
 * command. Team-wide git policy lives in lefthook.yml; this guards the
 * assistant itself, because a git hook cannot guard against its own bypass.
 */
import { existsSync } from "node:fs";
import { commands, programName } from "./shell-words.mjs";

// git's own options that take the next word as their value: `git -C dir reset`.
const GLOBAL_OPTIONS_WITH_VALUE = new Set([
  "-C",
  "-c",
  "--git-dir",
  "--work-tree",
  "--namespace",
  "--config-env",
]);
const PUSH_OPTIONS_WITH_VALUE = new Set([
  "-o",
  "--push-option",
  "--repo",
  "--receive-pack",
  "--exec",
]);

// The branches lefthook's `protect-base-branches` refuses a commit on.
const PROTECTED_BRANCHES = new Set(["dev", "main", "master"]);

const ENV_ASSIGNMENT = /^\w+=/;
const LEFTHOOK_OFF = /^LEFTHOOK(?:=(?:0|false)$|_EXCLUDE=.)/;
const HOOKS_PATH = /^core\.hookspath(?:=|$)/i;
const REDIRECTION = /^(?:\d*|&)[<>]/;
// `> file`: the target is the next word.
const REDIRECTION_ALONE = /^(?:\d*|&)[<>]+$/;
const LOOKS_LIKE_A_FILE = /\*|\.[a-z]{1,5}$/i;
const SHORT_FLAGS = /^-[A-Za-z]/;
const HEADS_PREFIX = /^refs\/heads\//;

const HOOKS_OFF_MESSAGE =
  "Blocked: this switches the git hooks off (lint, commit format, tests). Fix what the hook reports instead of skipping it.";
const NO_VERIFY_MESSAGE =
  "Blocked: --no-verify bypasses the git hooks (lint, commit format, tests). Fix what the hook reports instead of skipping it.";
const FORCE_PUSH_MESSAGE =
  "Blocked: `git push --force` can erase teammates' commits. Use `--force-with-lease`, or push a new commit.";
const PROTECTED_PUSH_MESSAGE =
  "Blocked: `dev`, `main` and `master` change through a pull request, never a direct push. Push your own branch by name.";
const HARD_RESET_MESSAGE =
  "Blocked: `git reset --hard` destroys uncommitted work. Use `git stash`, `git reset --soft`, or a new branch.";
const DISCARD_MESSAGE =
  "Blocked: this throws away uncommitted or stashed work for good. Edit the file back, set the work aside with `git stash push`, or ask the person to run it.";
const BRANCH_DELETE_MESSAGE =
  "Blocked: deleting a branch can lose unmerged commits. Leave branch deletion to the person.";

/** `{ before, globals, subcommand, args }` of the git call in `words`, or null. */
function gitCall(words) {
  const start = words.findIndex((word) => programName(word) === "git");
  if (start === -1) {
    return null;
  }
  let i = start + 1;
  while (i < words.length && words[i].startsWith("-")) {
    i += GLOBAL_OPTIONS_WITH_VALUE.has(words[i]) ? 2 : 1;
  }
  return {
    before: words.slice(0, start),
    globals: words.slice(start + 1, i),
    subcommand: words[i] ?? "",
    args: words.slice(i + 1),
  };
}

/**
 * Whether `args` has the one-letter flag, alone or in a bundle: `-fu`.
 * `takesValue` lists the letters whose value is the rest of the word, so the
 * `n` in `-mfinal` is part of a message.
 */
function hasShortFlag(args, letter, takesValue = "") {
  return args.some((arg) => {
    if (!SHORT_FLAGS.test(arg)) {
      return false;
    }
    for (const flag of arg.slice(1)) {
      if (flag === letter) {
        return true;
      }
      if (takesValue.includes(flag)) {
        return false;
      }
    }
    return false;
  });
}

/** Whether the words that set the environment turn lefthook off. */
function turnsLefthookOff(words) {
  const program = words.findIndex(
    (word) => !(ENV_ASSIGNMENT.test(word) || word === "export")
  );
  const settings = program === -1 ? words : words.slice(0, program);
  return settings.some((word) => LEFTHOOK_OFF.test(word));
}

/** Whether `git config` is given a new value for `core.hooksPath`. */
function setsHooksPath({ subcommand, args }) {
  const at = args.findIndex((arg) => HOOKS_PATH.test(arg));
  const value = args[at + 1];
  return (
    subcommand === "config" &&
    at !== -1 &&
    value !== undefined &&
    !(value.startsWith("-") || REDIRECTION.test(value))
  );
}

function hooksOffReason(call) {
  const { before, globals, subcommand, args } = call;
  // A checkout with hooks off is how pr-review reads a stranger's code safely.
  const overridesHooksPath =
    subcommand !== "worktree" && globals.some((word) => HOOKS_PATH.test(word));
  if (
    before.some((word) => LEFTHOOK_OFF.test(word)) ||
    overridesHooksPath ||
    setsHooksPath(call)
  ) {
    return HOOKS_OFF_MESSAGE;
  }
  // `git commit -n` is the short form of `--no-verify`.
  const skipsVerify =
    args.includes("--no-verify") ||
    (subcommand === "commit" && hasShortFlag(args, "n", "mFCctuS"));
  return skipsVerify ? NO_VERIFY_MESSAGE : null;
}

/** The words of `args` that are no option, option value or redirection. */
function plainWords(args, optionsWithValue = new Set()) {
  return args.filter((arg, i) => {
    const previous = args[i - 1] ?? "";
    return !(
      arg.startsWith("-") ||
      REDIRECTION.test(arg) ||
      REDIRECTION_ALONE.test(previous) ||
      optionsWithValue.has(previous)
    );
  });
}

/** The refspecs of a push: its plain words after the remote. */
function pushRefspecs(args) {
  return plainWords(args, PUSH_OPTIONS_WITH_VALUE).slice(1);
}

function pushesProtectedBranch(refspec) {
  const target = refspec.slice(refspec.lastIndexOf(":") + 1);
  return PROTECTED_BRANCHES.has(target.replace(HEADS_PREFIX, ""));
}

function pushReason(args) {
  const refspecs = pushRefspecs(args);
  if (
    args.some((arg) => arg === "--force" || arg.startsWith("--force=")) ||
    hasShortFlag(args, "f", "o") ||
    refspecs.some((ref) => ref.startsWith("+"))
  ) {
    return FORCE_PUSH_MESSAGE;
  }
  if (
    args.some((arg) => arg === "--delete" || arg === "--prune") ||
    hasShortFlag(args, "d", "o") ||
    args.some((arg) => arg.startsWith(":") && arg.length > 1)
  ) {
    return BRANCH_DELETE_MESSAGE;
  }
  const pushesAll = args.some((arg) =>
    ["--all", "--branches", "--mirror"].includes(arg)
  );
  return pushesAll || refspecs.some(pushesProtectedBranch)
    ? PROTECTED_PUSH_MESSAGE
    : null;
}

/**
 * Whether a checkout names files, not only a branch: `-- a.ts`, `HEAD a.ts`,
 * `a.ts`. A lone word can be either, so it is a file when it looks like one or
 * is there on disk.
 */
function checksOutFiles(args) {
  const separator = args.indexOf("--");
  if (separator !== -1) {
    return separator < args.length - 1;
  }
  const makesBranch =
    args.some((arg) => arg === "--track" || arg === "--orphan") ||
    hasShortFlag(args, "b") ||
    hasShortFlag(args, "B") ||
    hasShortFlag(args, "t");
  if (makesBranch) {
    return false;
  }
  const words = plainWords(args);
  return (
    words.length > 1 ||
    words.some((word) => LOOKS_LIKE_A_FILE.test(word) || existsSync(word))
  );
}

/** Whether the call replaces files in the working tree with older ones. */
function discardsFiles({ subcommand, args }) {
  // Picking a side of a merge conflict is not discarding work.
  if (args.includes("--ours") || args.includes("--theirs")) {
    return false;
  }
  const forced = args.includes("--force") || hasShortFlag(args, "f", "bBcC");
  if (subcommand === "restore") {
    const staged = args.includes("--staged") || hasShortFlag(args, "S", "s");
    const worktree =
      args.includes("--worktree") || hasShortFlag(args, "W", "s");
    return worktree || !staged;
  }
  if (subcommand === "checkout") {
    return forced || checksOutFiles(args);
  }
  return (
    subcommand === "switch" && (forced || args.includes("--discard-changes"))
  );
}

function discardReason(call) {
  const { subcommand, args } = call;
  if (subcommand === "reset") {
    return args.includes("--hard") ? HARD_RESET_MESSAGE : null;
  }
  const cleans =
    subcommand === "clean" &&
    (args.includes("--force") || hasShortFlag(args, "f", "e")) &&
    !(args.includes("--dry-run") || hasShortFlag(args, "n", "e"));
  const dropsStash =
    subcommand === "stash" && ["drop", "clear"].includes(args[0]);
  return cleans || dropsStash || discardsFiles(call) ? DISCARD_MESSAGE : null;
}

function deletesBranch({ subcommand, args }) {
  return (
    subcommand === "branch" &&
    (args.includes("--delete") ||
      hasShortFlag(args, "d", "u") ||
      hasShortFlag(args, "D", "u"))
  );
}

function callReason(call) {
  return (
    hooksOffReason(call) ??
    (call.subcommand === "push" ? pushReason(call.args) : null) ??
    discardReason(call) ??
    (deletesBranch(call) ? BRANCH_DELETE_MESSAGE : null)
  );
}

export function denialReason(command) {
  for (const words of commands(command)) {
    if (turnsLefthookOff(words)) {
      return HOOKS_OFF_MESSAGE;
    }
    const call = gitCall(words);
    const reason = call && callReason(call);
    if (reason) {
      return reason;
    }
  }
  return null;
}
