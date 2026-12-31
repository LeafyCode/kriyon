# ADR 0071 — Reviews ask who could abuse a change, and "ready" counts everything open

**Date:** 2026-12-31
**Status:** Accepted
**Updates:** ADR 0044 (agent governance: the guard's rules, the default model)

## Context

`pr-review` and `pr-fix` checked a pull request against rules already written down. Three gaps
showed when we read them again:

- Security was one of several areas handed to one finder, and nothing asked what somebody could
  do with the change. The written rules did not cover remote access, the relay, the push sender
  or the phone app at all, although a paired Controller has a full shell.
- The verdict could say "Ready to merge" over another reviewer's open thread, over parts of a
  large pull request nobody had read, and over commits that landed during the pass. A `pr-fix`
  pass could say it about its own fixes.
- The guard hook stopped `git push --force` but not `git push -fu` or `+branch`, and not
  `LEFTHOOK=0`, a push straight to `dev`, `git restore` or `git clean -f`.

## Decision

1. **Security is a review of its own.** `.claude/skills/pr-review/security.md` asks who could
   abuse the change, how they get in and what they get. Its finder may also take the Boundary
   area and nothing else. `post-review.mjs` refuses a pass over code, packages, workflows or
   agent files that ran without it.
2. **A live secret, or a hole already in a released version, goes to the user first** and not
   into a public comment, as `SECURITY.md` asks of everyone else.
3. **One finding covers the whole rule,** and `pr-fix` fixes every case with the smallest change.
4. **"Ready" also needs** no open thread from another reviewer, nothing in `notReviewed`, and no
   commit after the one that was read. Unread parts are in scope for the next pass, under the
   same checks. A `pr-fix` pass says at best "Ready for review", and so do
   later passes from the same account. This is on purpose: a review from another account is what
   gets to "Ready to merge".
5. **A change to the review skills is judged by the version on the base branch,** checked out
   beside the pull request for the pass. The `pr-finder` and `pr-scorer` agent files are a
   likely exception: Claude Code should load those from the folder it runs in. We have not tested it.
6. **The guard also refuses** the usual spellings of a plain force push, switching the git hooks off,
   a push that names `dev`, `main` or `master`, and throwing away uncommitted or stashed work.
   `--force-with-lease` stays allowed, and so does `core.hooksPath` on `git worktree`, which is
   how a review checks out a stranger's code without running it.
7. **The team default is Opus 5.6** at medium effort, high for hard bugs and reviews.

## Consequences

- A small pull request now runs two finders instead of one, so a pass costs a little more.
- A thread from any other reviewer holds the verdict until somebody resolves it.
- The guard catches mistakes. It is not a wall: a shell has endless ways to spell a command.
