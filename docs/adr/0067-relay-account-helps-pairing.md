# ADR 0067 — The relay account helps pairing; the host still confirms it

**Date:** 2026-11-29
**Status:** Accepted
**Relates to:** [ADR-0057](0057-remote-access.md), [ADR-0065](0065-hosts-tell-devices-where-they-are.md),
the [relay pass contract](../superpowers/specs/2026-11-13-relay-pass-contract.md)

## Context

Testing our relay on BisBig staging showed how many steps a person takes before a phone
reaches their computer through it. On the computer: sign in (browser), then turn the relay
on, then subscribe in another browser tab. On the phone: pair by QR code, then sign in again
in the phone's browser with the same email and password. Each step is a place to give up.

The person asked for one-tap sign-in, and asked whether signing in could itself pair the
account's devices.

Pairing gives a device control of the person's terminals. If an account alone paired devices,
anyone who got into the BisBig account, or into BisBig, could control every computer on it.
Today only the person, in front of the host, can trust a device, and BisBig can never grant
access. That has to stay true.

## Decision

- **Turning the relay on is one action.** "Set up our relay" signs in, registers this device
  and turns the relay on. With no active subscription it opens the subscribe page and turns
  the relay on by itself once `/status` says active (checked when the app comes back to the
  front, and every 15 s for 10 minutes after "Subscribe").
- **Device sign-in is made easy, not replaced.** The code is filled in on the page (the
  `verification_uri_complete`), can be copied, and the page can be opened again; an expired
  code offers "Get a new code"; the app comes to the front when the sign-in is approved;
  refusals are said in plain words.
- **A paired phone is signed in by its computer.** Right after pairing (or later, from the
  phone), a phone that is not signed in starts a device sign-in and sends its user code to the
  host over the paired [Remote link] (`RelaySignInAsk`). A host that is signed in asks the
  person once ("Sign Jane's iPhone in to our relay?", showing the code the phone shows, which
  BisBig asks for too) and approves the code with its own token. The phone gets its own token
  from the normal poll. No browser or password on the phone. Only a [Controller] may ask; a
  Viewer can't. The phone offers it right after pairing, and in its relay settings while a
  computer it controls is connected; the browser stays as the other way.
- **The relay account can start pairing; the host still finishes it.** A device signed in to
  the same [Relay account] as a host sees the host in `/status` `devices` and may dial it
  through our relay with `kriyon/pair/1` and an `AccountPairAsk` instead of the QR secret.
  The host accepts it only while [Remote access] is on, only from a device key `/status`
  lists for its own account right now, and only one at a time. It then shows "Jane's iPhone
  asks to pair" and the person types the [Pairing code] the phone shows, as in QR pairing.
  The code comes from the connection's keying material, so a device that isn't the person's
  can't show the code their own phone shows. A request nobody answers ends when the pairing
  does (5 minutes). It pairs as a Controller (the person's own device on their own account);
  Settings changes the role after, as for any device. Kriyon comes to the front to ask, with
  "Not mine" to turn it down.
- **An ask can't push another pairing aside or keep asking.** An ask takes the place of a QR
  code nobody scanned yet, as a new QR code would, but never of a pairing another device
  holds and is still connected: the person may be typing that device's code. (A device that
  hung up has no code left to type.) The host takes up at most five asks a minute from one
  device and thirty from all, counted before it asks the relay account; the rest are refused
  and recorded. One device asking too often uses up only its own. (Added 2026-12-06.)
- **A Shared sign-in's yes is for the code the person saw.** The answer names the code. If a
  newer ask took its place, nothing is approved and the newer one waits for its own answer.
  An ask goes when its device disconnects or is made a Viewer. (Added 2026-12-06.)
- **BisBig never pairs anything.** It lists the account's devices; Kriyon uses that only to
  let a device ask. Removing a device on BisBig still doesn't unpair it.

## Consequences

- A phone far from its computer can ask to pair from anywhere; the pairing finishes the next
  time the person is at the computer, with no QR code.
- The account can cause a pairing prompt on the host, never a pairing. A prompt from a device
  the person doesn't know is answered with "Not mine" (or by not typing a code). Removing it
  from the relay account is done in the relay section, as for any device.
- While signed in with the relay on, the host offers `kriyon/pair/1` all the time, not only
  while a QR code is up. Each ask costs one `/status` call and counts toward the per-address
  limit when refused; the pairing-connection cap (4) still holds.
- `/device/approve` already accepts a Kriyon device-grant token (checked on BisBig staging,
  29 Nov 2026). Since 27 Dec 2026 the code must be looked up with the same token first; the
  relay pass contract has both calls. A host too old to know the ask
  refuses it as an unknown message, and the phone offers the browser.
- The glossary's "an account can't do it" stays true: the account starts, the person trusts.
