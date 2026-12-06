# ADR 0070 — Remote access keeps an audit log on the host

**Date:** 2026-12-06
**Status:** Accepted
**Relates to:** [ADR-0057](0057-remote-access.md), [ADR-0067](0067-relay-account-helps-pairing.md),
the [remote protocol](../superpowers/specs/2026-11-13-remote-protocol.md) (§8)

## Context

ADR-0057 says a refusal is "answered and logged on the host". In the code that log was a line
on stderr, which a released app shows to nobody, and it covered refused messages only. Nothing
recorded a pairing, a wrong pairing code, a device connecting, a role change, a removal, a
dial from a device that isn't paired, or a relay sign-in. A person who wondered whether a
device they don't know had tried to get in, or what a paired device had done, had nothing to
look at.

Remote access is Kriyon's one network path, and a Controller has full shell access. What
happens on that path should leave a record the person can read.

## Decision

- **The host keeps a [Remote audit log]:** one file, `remote-audit.log`, in the app data
  folder, owner-only like everything else there. Each record is one line of JSON: the time in
  UTC, the event's name, and the event's own fields.
- **What is recorded:** Remote access on and off; a pairing started, taken by a device, a wrong
  code, burned, paired, stopped; a paired device's link opening and closing; a device renamed,
  its role changed, removed; a dial that wasn't let in and why; a refused message (reason and
  stream); a session started and a project added from a device; this computer's relay sign-in
  starting and ending, its sign-out, a device removed from the relay account; a shared sign-in
  asked and how it ended.
- **What is never recorded:** a pairing code or invite, a relay pass or token, a sign-in code,
  typed text, screen bytes, session titles, folder paths, addresses. A device is named by the
  first 8 hex digits of its id and the name it was paired under.
- **One path.** `kriyon_remote::audit::AuditEvent` is the closed list of events and makes each
  record's line, so what may be written is decided and tested in one pure place. The link crate
  hands events to a sink (`HostSetup::audit`, `ServeHost::audit`); the app's
  `remote_audit::RemoteAudit` appends the line to the file and prints it on stderr. There is no
  logging framework and no second format.
- **It can't be flooded.** Refused messages are recorded up to the answer limit (20 in 10
  seconds a device), refused dials up to 20 a minute for the whole host, a device's links up to
  30 a minute, and each limit says once that it was reached. The file is capped at about 1 MB; a full one is kept as
  `remote-audit.log.1` and a new one starts.
- **It never leaves the host** and nothing reads it but the person. A log that can't be written
  never fails what it records: the reason goes to stderr.

## Consequences

- The log is as trustworthy as the account it sits in: someone with the person's own access to
  the computer can change or delete it. It is a record for the person, not proof against them.
- The phone keeps no log. What matters about a phone is what its hosts saw it do.
- Taking and giving back [Typing control] is not recorded: it happens on every keystroke
  hand-off and would bury the rest.
- A pairing that runs out its five minutes leaves no record of its end; the next record shows
  the pairing was never completed.
- Renewals of the [Relay pass] and a relay sign-in dropped because the relay's API refused the
  token are not recorded yet; they are the relay client's, which has no sink.
- New events are added to `AuditEvent`, with a test that their line carries no payload.
