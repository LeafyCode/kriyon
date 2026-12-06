# ADR 0069 — The phone app has no lock of its own

**Date:** 2026-12-06
**Status:** Accepted
**Relates to:** [ADR-0057](0057-remote-access.md), the
[remote protocol](../superpowers/specs/2026-11-13-remote-protocol.md) ("Open")

## Context

The remote protocol spec decided an app lock for the phone: Kriyon asked for Face ID, Touch
ID, the fingerprint or the phone's passcode before any session showed, on opening and after a
set time away. It was on by default once a computer made the phone a Controller, and the app
switcher showed a plain cover while it was on.

On a real Android phone it got in the way. It asked again after every short trip out of the
app, the prompt could be dropped by the system when the app went to the background, and then
the Unlock button did nothing. The person testing it judged the whole feature to be more than
the app needs: the phone already has its own lock, and a person who wants more can lock apps
with the phone's own settings.

## Decision

The phone app has no lock of its own. Remove the lock screen, its setting, the switcher cover,
the Face ID / fingerprint package (`expo-local-authentication`) and the kept setting in
`kriyon-mobile`'s store. The phone's own screen lock guards the app, as it guards every other
app on it.

## Consequences

- A stolen phone that is unlocked, or has no screen lock, can reach the sessions of every
  computer that paired it, and a Controller phone can type into them. The person cuts a lost
  phone off from the computer (Settings › Remote access, remove the phone), as before.
- The phone keeps its device key readable only while the phone is unlocked (spec §2), so a
  locked phone still can't connect in the background with it.
- A phone that kept a lock setting under `app-lock` keeps those few bytes unread; nothing
  reads them again.
