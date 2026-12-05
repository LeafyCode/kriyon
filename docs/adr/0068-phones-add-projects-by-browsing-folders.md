# ADR 0068 — A phone adds a project by browsing its computer's folders

**Date:** 2026-12-02
**Status:** Accepted
**Relates to:** [ADR-0057](0057-remote-access.md), [ADR-0058](0058-one-folder-check-against-approved-roots.md),
the [remote protocol](../superpowers/specs/2026-11-13-remote-protocol.md)

## Context

A [Controller] can start a session from the phone, but only in a project the desktop already
has (`StartSession` names a `project_id` from `ProjectList`). Away from the computer, a person
who wants to work in another repository has no way to reach it. The plan put "existing projects
first, cloning last"; the person now asks for folder browsing, so a phone can open any folder on
the computer as a new project and start a session in it.

ADR-0058 says a project's folder must be exactly a [Chosen folder]: one the person picked in the
computer's native folder dialog, or the home folder. A phone has no native dialog on the
computer, so it needs its own way to choose, held to the same checks.

A Controller can already do anything the person can in a terminal, including in the Home
project's session, which runs in the home folder. Browsing folder names under the home folder
gives it nothing it can't already reach. A Viewer must get none of it.

## Decision

- **Three messages are appended to `kriyon/remote/1`** (append-only, tags pinned by test):
  - `FromDevice::ListFolders { request, path }`: the folders inside `path`, or inside the home
    folder when `path` is `None`. Control stream.
  - `FromDevice::AddProject { request, path, new_folder }`: save `path` as a project, or first
    make the one folder `new_folder` inside it and save that. Control stream.
  - `ToDevice::Folders { request, path, folders, more }`, `ToDevice::ProjectAdded { request,
    project_id }` and `ToDevice::FolderRefused { request, reason }` answer them, named by the
    device's `request` number.
- **Controller only.** A Viewer is refused `NotAllowed`, like `StartSession`.
- **One browse root: the home folder.** Every path is checked on the host by `authorize` and
  `kriyon_core::folder::check_folder` against the home folder alone: absolute, no `.` or `..`
  parts, a directory, and its canonical form (symlinks resolved) inside the home folder. A
  symlink that leads out is refused or left out of a listing. Anything else is
  `FolderNotAllowed`.
- **A listing is small.** Folders only (no files), hidden folders left out, sorted by name, at
  most 500 with `more: true` past that, each name cut to 255 bytes, plus whether it is a git
  repository and whether it is a project already. Nothing is sent until the phone asks.
- **Adding is safe to repeat.** A folder that is a project already answers that project's id. A
  new folder's name is one plain part (no `/`, no leading `.`, at most 255 bytes, no control
  characters), made with a single `create_dir`, never recursively.
- **The desktop shows what happened.** The new project appears in the sidebar at once (the same
  event a local add sends), and devices get the new `ProjectList`.
- **Cloning stays out** for now.

## Consequences

- A person away from the computer can open any of their own folders as a project and start a
  session there from the phone.
- Folder names under the home folder reach a Controller only when it asks, end to end encrypted
  as every other message; they never reach the relay or BisBig.
- A project saved from a phone is held to the same folder check as one saved on the desktop;
  the "exactly a Chosen folder" rule of ADR-0058 gains one more way to choose: a Controller's
  `AddProject` inside the home folder.
- Older phones never send the new messages; an older host answers them `UnknownMessage`, and
  the phone hides its folder picker.
