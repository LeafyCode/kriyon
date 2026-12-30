# Relay pass contract (public part)

Status: **draft 3, 13 Nov 2026.** Kriyon's review of draft 1 is applied (see the end). Draft 3: sign-in is now device sign-in (the person chose it over an emailed code), and buying happens on the BisBig website.
This file is the part the apps need. It may be copied into the public Kriyon repo as is.
It names no BisBig hostname, key or server. The private part (block list, usage reports)
is in `relay-ops.md` and never goes in the Kriyon repo.

## What a pass is

A short signed string that lets one device use our relay. BisBig issues it. The relay checks
it by itself, with no call to BisBig.

- It names one **relay account** (16 random bytes, one per person; not the BisBig user id).
  A team that pays for many seats has no relay account of its own: each person on it has theirs,
  so the relay never joins two people's devices.
- It names one **device key**: the device's iroh endpoint id (its Ed25519 public key, 32 bytes).
  The relay only accepts the pass from the endpoint that proves it holds that key during the
  relay handshake. A copied pass is useless on another device.
- It has a start time and an expiry. Expiry is at most **3 days** after issue, and never later
  than **one hour** after the end of the paid period (time for the renewal to be charged).

To the app the pass is **opaque**. The app stores it, sends it, and reads `expires_at` and
`renew_after` from the API reply. It never parses or checks the pass itself.

## Format

```
kp1.<base64url(payload)>.<base64url(signature)>
```

- base64url without padding (RFC 4648 §5).
- `payload` is 65 bytes, fixed layout, integers big-endian:

| Bytes | Field | Meaning |
|---|---|---|
| 0 | `key_id` u8 | Which BisBig signing key signed it (for key rotation) |
| 1–16 | `account` [16] | Relay account id |
| 17–48 | `device` [32] | iroh endpoint id (Ed25519 public key) |
| 49–56 | `not_before` u64 | Unix seconds |
| 57–64 | `expires_at` u64 | Unix seconds |

- `signature` is Ed25519 (RFC 8032, strict verification) over
  `"kriyon-relay-pass-v1" || payload` (the 20 ASCII bytes, then the 65 payload bytes).
- A pass is about 180 characters. The relay refuses anything over 512 characters before
  decoding it.
- A new layout gets a new prefix (`kp2`). The relay may accept both during a change-over.

Test vector: the valid pass from BisBig's `test-vectors.json` (fixed test keys; never used anywhere
real) is kept in the app's tests, which check that the app carries it untouched.

## How the app gets a pass

All calls go to the BisBig API with the user's BisBig sign-in. The API base address comes
from app configuration at build time and the relay address from the pass reply — never
written in the apps' source. Kriyon's website may name BisBig's public API and website
addresses, because every visitor's browser shows them. It never holds a key or the relay's
address.

### Sign-in: device code (OAuth 2.0 device grant, RFC 8628)

The app never asks for a password or an emailed code. Paths are under the API's auth base,
`/api/v1/admin/auth`.

1. `POST /device/code` with `{ "client_id": "kriyon-desktop" }` (phone: `"kriyon-mobile"`).
   Reply: `device_code`, `user_code` (8 letters), `verification_uri`,
   `verification_uri_complete`, `expires_in` (600 s), `interval` (5 s).
2. Show `user_code` and open `verification_uri_complete` in the browser (on the phone: the
   phone's browser). The person signs in to BisBig there if needed and approves.
3. Poll `POST /device/token` every `interval` seconds with
   `{ "grant_type": "urn:ietf:params:oauth:grant-type:device_code", "device_code": "…",
   "client_id": "kriyon-desktop" }`. Errors while waiting: `authorization_pending`,
   `slow_down` (wait longer), then `access_denied` or `expired_token` (start again).
4. Success gives `access_token`. Store it in the keychain and send it as
   `Authorization: Bearer <access_token>` on every API call below. A 401 means sign in again.

These replies follow the OAuth spec, not BisBig's envelope.

A signed-in computer can approve a phone's code itself (Kriyon ADR 0067), with its own Bearer
token: `GET /device?user_code=<code>`, then `POST /device/approve` with
`{ "userCode": "<code>" }`. The look-up is needed: it ties the code to the account, and only
that account can approve it (since 27 Dec 2026). Look-ups are limited per network address.

### Buying

The apps don't take payments. The desktop app opens `<BisBig website>/subscriptions` in the
browser to subscribe, change or cancel, and reads the result from `/status`. The phone app
has no buy button (Apple's rules); it only shows the status.

A link can open the relay's buy page with choices already made. All are optional, and one
that doesn't fit is ignored. They survive the sign-in redirect.

`<BisBig website>/subscriptions?module=kriyon_relay&package=relay&interval=yearly`

| Parameter | Meaning |
| --- | --- |
| `module` | `kriyon_relay`. Without it the page lists every product. |
| `package` | A package code from the public prices list, such as `relay` or `relay_team`. |
| `interval` | `monthly` or `yearly`. |
| `seats` | Seats to start on, for a team package. |
| `coupon` | A coupon code to fill in. |
| `for` | `team`: the buyer wants a team package; the page picks their first team. |
| `org` | A team's id, when the link knows it. |

#### The public page and its prices (added 28 Dec 2026)

The relay's public page, with its prices, is on Kriyon's site: `https://kriyonapp.com/relay`.
BisBig's old page at `<BisBig website>/kriyon-relay` answers `301` to it. There is one page
to keep up to date.

The page reads its prices in the visitor's browser, never at build time or from a server:
BisBig prices the list from the visitor's own connection (rupees for a buyer in Sri Lanka,
dollars anywhere else), so only the visitor's browser gets the right answer.

`GET /api/v1/billing/kriyon_relay/packages` — public, no sign-in. Send a plain `fetch(url)`:
no cookies and no extra headers. Any website may read it that way; a request with cookies
or extra headers from a site that isn't BisBig's is refused by the browser.

- `?country=LK` is optional (a two-letter country code). Send it only when the device is on
  Sri Lankan time (`Asia/Colombo`); otherwise send nothing. Never offer a currency switch.
- Each package: `code`, `name`, `description` (or null), `audience` (`personal`, `team` or
  `any`), `currency` (`LKR` or `USD`), `monthlyCents` and `yearlyCents` (null: not sold for
  that interval), `limits` (`{ "devices": 10 }`, per person; null means no limit) and
  `trialDays` (null: no free trial). Ignore `features` and any key you don't know.
- An empty list means the relay isn't on sale to this visitor. Show no prices.
- Write amounts with the currency code and two decimals: `LKR 980.00`, `USD 5.00`.
- Prices, limits and the trial length always come from this list. Don't type them into
  the page.

`GET /api/v1/billing-currency` answers `{ "currency": "LKR" | "USD" }` for the same visitor,
open to any website in the same way.

Buy buttons lead to BisBig's sign-up with the buy page as the return address; someone
already signed in is sent straight on:

`<BisBig website>/sign-up?redirect=<the buy-page link above, without the host, URL-encoded>`

Replies use BisBig's envelope: success is `{ "data": …, "meta": { … } }` (the examples below
show `data` only); errors are `{ "error": { "code", "message", "details" } }`.

### `POST /api/v1/kriyon-relay/devices`

Registers this device for the signed-in user. Safe to repeat (same key, same result).

```json
{ "deviceKey": "<64 hex chars, the iroh endpoint id>", "name": "My MacBook", "platform": "macos" }
```

`platform`: `macos | windows | linux | ios | android`. `name`: 1–64 characters, shown to the
user and in admin.

Reply `200`: `{ "deviceId": "<uuid>", "deviceKey": "…", "name": "…", "platform": "…" }`.

One person can add at most 30 **new** devices in 24 hours (added 27 Dec 2026). Past that the
reply is `429 RATE_LIMITED` until the day has moved on. A device that was registered before
and comes back is not new and is never refused for this. Adding is also slowed to 30 calls an
hour per sign-in, and so is removing, each counted on its own, with the same reply. Asking for
a pass is slowed to 30 calls a minute per sign-in. BisBig's general limits, by the minute at
most, cover every call but sign-in, `/status` too. Sign-in has limits of its own, and its `429`
doesn't use BisBig's envelope: while polling, treat it as `slow_down`.

For the daily limit the reply's `message` is "You've added 30 devices today. Try again
tomorrow." (wording set 27 Dec 2026). Show it as it is. `/status` says the same ahead of
time with `newDeviceLimitReached`.

### `POST /api/v1/kriyon-relay/passes`

```json
{ "deviceKey": "<64 hex chars>" }
```

Reply `200`:

```json
{
  "pass": "kp1.…",
  "expiresAt": "2026-11-17T00:00:00.000Z",
  "renewAfter": "2026-11-15T00:00:00.000Z",
  "relayUrl": "https://<relay host>/"
}
```

### `GET /api/v1/kriyon-relay/status`

Reply `200`:

```json
{
  "subscription": { "state": "active", "plan": "monthly", "paidUntil": "2026-12-13T00:00:00.000Z" },
  "devices": [{ "deviceId": "…", "deviceKey": "…", "name": "…", "platform": "macos", "lastPassAt": "…" }],
  "deviceLimit": 10,
  "newDeviceLimitReached": false,
  "blocked": false
}
```

`subscription` is the subscription behind the person's relay seat: their own, or a team's that gave them a seat. It is `null` when they hold no seat (never subscribed, or a team took the seat back). A subscription an admin has suspended gives no seat, and nor does one in a suspended organisation. Otherwise `state` is one of:

| `state` | Meaning |
|---|---|
| `pending` | A first payment was started but not confirmed |
| `active` | Paid; renews automatically |
| `past_due` | A renewal was declined; we retry for a few days |
| `canceled` | Renewal stopped; paid time still counts |
| `expired` | Renewal failed for good, or the paid time ran out after cancelling |

`subscription.onTrial` (added 29 Dec 2026) is `true` during a free trial, cancelled or not:
nothing has been paid yet, and `paidUntil` is when the trial ends. Afterwards it is `false`,
whether the first payment was made or declined. Passes work the same. Say "Free trial until …",
not "Paid until …". An app that doesn't know the field can ignore it.

A pass is issued only while `paidUntil` + 1 hour is in the future; once the state is
`expired` there is no extra hour. A declined renewal therefore ends relay access until it is
paid. Passes already issued stop working when the seat goes: the relay
keeps a list of accounts to refuse.

Someone with seats in several organisations gets the highest `deviceLimit` among them.

`deviceLimit` comes from the person's package: how many devices they may register. It is
`null` when their package sets no limit. With no seat it is the default, 10.

`newDeviceLimitReached` (added 27 Dec 2026) is `true` once the person has added 30 new
devices in the last 24 hours: a new device would be refused until the day has moved on. An
app that doesn't know the field can ignore it.

**Show both limits** (decided 27 Dec 2026). Where the app lists devices, show how many are
used out of `deviceLimit`. At the total, show: "You've used all 10 devices in your
package. Remove one to add another. Need more than 10 devices per person? Contact us." At the daily
limit, show: "You've added 30 devices today. Try again tomorrow." Take the number from
`deviceLimit`, never a fixed 10: packages differ. The API's error `message` carries the same
words with the right number, so showing it is enough.

### `DELETE /api/v1/kriyon-relay/devices/{deviceId}`

Removes a device. Its passes stop working at the relay within about a minute.

It also ends the BisBig sign-in that device last registered or fetched a pass with, when one
is on record (added 27 Dec 2026), so a lost device can't add itself back. The removed app's
next call then gets `401 UNAUTHORIZED` and it must sign in again; only then can it see
`RELAY_DEVICE_REMOVED` or register again. No sign-in is on record for a device registered
before this change, or one that has signed in again and not yet fetched a pass.

Apart from that it only stops the device using **our relay**. It does not unpair it from any
host; unpairing is done on the host. Same Wi-Fi and Tailscale links keep working until then.

### Errors

Errors use BisBig's usual error body. The app branches on `code`:

| HTTP | `code` | What the app shows |
|---|---|---|
| 401 | `UNAUTHORIZED` | Sign in again |
| 402 | `RELAY_NO_SUBSCRIPTION` | "Our relay needs a subscription" + link to subscribe |
| 403 | `RELAY_ACCOUNT_BLOCKED` | "Relay access is suspended for this account" |
| 403 | `RELAY_DEVICE_REMOVED` | "This device was removed from your relay account" |
| 404 | `RELAY_DEVICE_UNKNOWN` | Register the device (`POST /devices`), then ask again |
| 409 | `RELAY_DEVICE_LIMIT` | The reply's `message`: "You've used all N devices in your package. Remove one to add another. Need more than N devices per person? Contact us." (N from the package; with a limit of 1 it reads "You've used the 1 device in your package. Remove it to add another. Need more than 1 device per person? Contact us.") |
| 429 | `RATE_LIMITED` | "Too many tries. Try again later" (do not retry in a loop). The `code` is the same for every limit, so keep which call was refused. From `POST /devices`, show the reply's `message` when it is the daily limit on new devices (see above) |
| 400 | `VALIDATION_ERROR` | Bug in the app; log it |

## When the app renews

- Fetch a pass when the device turns relay on, and again once `renewAfter` has passed
  (about daily), whenever the API is reachable.
- iroh reads the pass once, when the endpoint starts (`RelayConfig::with_auth_token`, iroh-relay
  1.4.1 `src/relay_map.rs:266`). A new pass only takes effect when the endpoint is rebuilt:
  in iroh 1.4.1 `Endpoint::insert_relay` with a new token updates the map but not the running
  relay connection (upstream issue n0-computer/iroh#4642, draft PR #4643, both open on 12 Nov).
  If that lands, a relay reconnect will be enough. So: phone — fetch at launch; desktop
  host — rebuild the endpoint at a quiet moment (no session being watched), and force it when
  under 1 day remains. The relay cuts a link when its pass runs out (changed 14 Dec 2026).
- If the API is down, keep using the pass you have. It has up to 3 days left; after that
  the relay can't be used until the API answers again.

## How the app presents it to the relay

- Set it as the relay auth token: `RelayConfig { url, .. }.with_auth_token(pass)`. iroh sends
  it as `Authorization: Bearer <pass>` on the relay connection.
- The relay checks: signature, `not_before - 60 s ≤ now ≤ expires_at + 60 s`, lifetime not
  over 4 days, `device` equals the endpoint id proved in the handshake, not on the block
  list, and the device limit.

### What the relay says when it refuses

A pass that isn't a signed pass, or whose time window runs backwards or is over 4 days long,
gets **HTTP 401** before the relay handshake (no reason text). A new pass would not help: it
is a bug at BisBig's end, so the app reports it and does not loop.

A relay that has just started and has not yet loaded its block list answers **HTTP 503**
before the handshake (added 27 Dec 2026; it used to say `pass-expired`). Nothing is wrong
with the pass, and a new one would not help. It lasts a moment: iroh tries again by itself,
and the app does nothing but wait, as for a relay that is briefly down.

Any other refusal comes after the handshake, because that is the only place a reason can be
sent. An expired pass is among them on purpose: the app must be told to fetch a new one, and
a 401 would tell it not to. They are readable in the app through
`RelayStatus::auth_denied_reason()` (iroh 1.4.1, `src/endpoint.rs:1990`; seen working in the
relay prototype on 12 Nov):

| Reason string | Meaning | What the app does |
|---|---|---|
| `pass-expired` | Pass is out of date | Fetch a new pass, rebuild the endpoint |
| `pass-wrong-device` | Pass belongs to another device key | Fetch a pass for this device |
| `account-blocked` | Account banned, or its subscription ended before the pass did (a refund or an early end) | Call `/status` and show what it says. If it shows nothing wrong, say that the relay hasn't let the device in yet, and let iroh keep trying |
| `device-removed` | This device was removed | Show "removed"; offer to register again |
| `device-limit` | Too many devices of this account are connected at once (the relay's ceiling, 100), or this device already has too many open links | Say so; retry later |

The relay reads its block list once a minute. A person who subscribes again gets a pass at
once, and the relay may still answer `account-blocked` until it next reads the list. So the
app never says "suspended" for this reason alone. It asks `/status` at most once in 10
minutes while the refusals repeat.

Reason strings are stable; new ones may be added. Treat an unknown one like `account-blocked`.

## Limits

- **New devices: 30 a day per person**, whatever the package (`POST /devices` above).
- **Device limit: from the person's package** (10 today; `deviceLimit` in `/status`). BisBig
  checks it when a device registers and each time it asks for a pass, so the number lives in
  one place. The relay only has a safety ceiling of its own, far above any package: at most
  100 different endpoint ids of one account connected at once (changed 27 Dec 2026; it used
  to repeat the 10).
- **Speed cap: about 200 KB a second per connection** (204,800 bytes a second, burst
  2 MiB, so a one-off load such as a long scrollback is not slowed). It slows the connection;
  it never cuts it. A terminal needs far less.
- **No monthly quota.**
- The relay only forwards between devices of the **same relay account**. A device of another
  account can't be reached through it (iroh shows a connect timeout). So the host and every
  device that reaches it through our relay must hold passes from **the same BisBig account**.
  The app should say "sign in with the same account on both".

## Decided in Kriyon's review (13 Nov)

1. Grace after the paid period ends: **3 days.** Changed on 6 Dec 2026 to **one hour**: a
   declined renewal must end access (BisBig's own decision record).
2. `deviceKey` is the iroh endpoint id on every platform, one key per install, kept in the
   keychain of that device only (Kriyon ADR 0057).
3. Apps sign in with a device code (above), then a Bearer token. (Changed from the emailed code
   in Kriyon's review: the person chose device sign-in as more secure.)
