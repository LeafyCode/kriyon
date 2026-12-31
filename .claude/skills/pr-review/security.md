# Security check

What the security finder works from. It runs on every pass that touches code, packages, workflows,
app permissions or agent files.

`repo-rules.md` lists rules a change can break. This page asks a different question: **what would
someone do with this change if they wanted to cause harm?**

## What makes it a finding

Name three things, from the code:

1. **Who**: a paired Viewer, a Controller whose phone was stolen, a device that isn't paired, someone
   on the same network, a web page or file shown in the app, a `claude` nested inside a session,
   another program on the computer, whoever wrote the repository the person opened, a hijacked
   package.
2. **The way in**: the message, command argument, file, link, socket or field they control.
3. **What they get**: typing in someone's terminal, files outside the project, a key or token, what
   a session shows, a crash that ends sessions.

If one is missing, read on until you have it, or drop it. Follow the value from where they set it to
where it does harm. The check that stops them may live in a caller or in the core, so look first.

A Controller already has a full shell, and so does any program running as the person. What they can
do anyway is not a finding. What outlives their removal is.

## Where to look

Read the parts the change touches. The names are the ones that already do it right: check that the
change uses them.

**Remote access** (`crates/kriyon-remote`, `kriyon-remote-link`, `src-tauri/src/remote_*`)
- Every message from a device passes `authorize`, and a write to a terminal is checked again by
  `recheck_at_write`. A new message needs its own arm there, and a test for what a Viewer gets:
  refused, if it types, starts or changes anything.
- **Access ends when it should.** After a device is removed or made a Viewer, or Remote access is
  turned off, check its open streams, waiting asks, push token and anything queued for it.
- An account, a relay or BisBig can ask to pair. Only the person at the host can say yes, and the yes
  is for the code they saw (ADR 0067).
- Text from a device is shown to a person only after `check_shown_text`.
- Lengths, counts and sizes from a device have a limit before anything is allocated or unpacked.
- Something a stranger can repeat (a dial, a code, an ask) is counted and slowed, and one device
  can't use up another's share.

**The window** (`src-tauri/src/*_cmd.rs`, `src-tauri/capabilities`, the CSP)
- Assume any script in the window can call every command with any argument.
- Transcript text, file contents, branch names and Markdown are written by others. Look for raw HTML,
  and for a link opened without checking its scheme.

**The computer**
- A path is checked and then used in the same spelling, and a symlink can't lead it outside.
- A program is started with a list of arguments, never a shell string built from a name. A value that
  starts with `-` can't become an option.
- Files and sockets holding session content are readable by the owner only
  (`kriyon_core::private_fs`).
- A post to the Companion bridge counts only when `check_poster` proves who sent it (ADR 0061).
- Opening a repository runs nothing from it that the person didn't agree to.

**Secrets**
- A device key, relay pass or access token stays in the keychain or keyring, or sealed by the
  system where that is a file: never in the clear in a file, a log, an error, a debug print or the
  frontend.
- Activity, readable entries and digests go through `kriyon_core::redact`. The screen does not: a
  Viewer sees what is printed there, and the consent page says so (ADR 0057).
- The push sender keeps nothing and logs no token or address.
- A missing setting stops the feature. It never turns a check off.

**Packages, workflows, updates and agent files**
- A new package: is the name right, is it maintained, does it run an install script?
- A workflow that gives a stranger's pull request a secret or a write token, or puts a title, branch
  or typed value straight into `run:`.
- Anything that changes how an update is signed, checked or fetched.
- A change to `.claude/`, an `AGENTS.md`, a hook, `lefthook.yml` or an install script: what can it now
  make an agent or a developer's machine do? Say so in your `notes:` line even when it is fine, so a
  person looks.

## How to report it

- Say who gets what in one or two plain sentences. No working exploit: the repository is public.
- **A live secret, or a hole this change makes or touches that is already in a released version:**
  tell the user first, and don't post the round or push a fix. `SECURITY.md` keeps those private
  until a fix ships. The user decides. The script can't count what it wasn't given, so a round
  posted without it could read "ready to merge" over a hole.
- When the hole is half in this change and half in an older file, put the finding on the changed line
  and cite the other as evidence.
- **An older hole this change has nothing to do with** is not a finding here. Put it in your `notes:`
  line. The user hears of it in chat, and the round goes ahead without a word about it.
