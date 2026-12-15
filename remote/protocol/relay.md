# Relay protocol (`baaz-relay/1`)

What the Mac and the phone say to the relay itself. Everything between
them is a sealed frame (`{"s":"…"}`, spec §2.4) the relay routes by the
pair id in its clear header and never opens. Byte strings are base64url
without padding unless named *hex*. Token hashes are hex SHA-256 of the
token's UTF-8 text.

## Routes (one Durable Object per `mac_id`)

| Route | Who | Auth |
|---|---|---|
| `GET /v1/vapid` | phone | none: the VAPID public key |
| WS `/v1/m/<mac_id>/mac` | Mac | challenge, below |
| WS `/v1/m/<mac_id>/phone/<pair_id>` | phone | bearer `relay_token`, by hash against the allow-list |
| WS `/v1/m/<mac_id>/pair/<slot_id>` | phone, while pairing | bearer slot token, once, before `exp` |
| `POST /v1/m/<mac_id>/phone/<pair_id>/cmd` | service worker | bearer `relay_token` |

A bearer goes in `Authorization: Bearer <token>`, or, from a browser
WebSocket (which cannot set headers), as the subprotocol `bearer.<token>`
next to `baaz-relay.1`; the relay answers with `baaz-relay.1`. A refused
upgrade is HTTP 401 (bad or missing token), 403 (an unclaimed Mac id
without the enrollment secret), 410 (slot used, expired or gone) or 404
(no such route).

`POST …/cmd` carries one sealed frame for the bearer's own pairing (400
otherwise, 413 over 128 KiB). The relay hands it to the Mac and answers
200 with the Mac's sealed reply, 409 `{"error":"mac_offline"}` when no
Mac is connected, or 504 `{"error":"timeout"}` after 10 s.

`/v1/vapid` and `POST …/cmd` answer CORS preflights (any origin; methods
GET and POST; headers `Authorization`, `Content-Type`) and label every
answer `Access-Control-Allow-Origin: *`: the phone app is served from
another origin, and the bearer, not the origin, is the credential. The
socket routes are not opened to other origins.

## Mac authentication

0. The first claim of a `mac_id` sends the owner's enrollment secret in
   the upgrade header `X-Baaz-Enroll`; without it the upgrade is refused
   403 and nothing is stored.
1. Relay → Mac: `{"t":"challenge","c":<32 bytes>}`.
2. Mac → relay: `{"t":"auth","mac_pub":<Ed25519 public key>,"sig":<sig>}`,
   `sig` over `"baaz-relay/1" ‖ mac_id ‖ challenge` (UTF-8, UTF-8, raw bytes).
   `mac_pub`'s id must be `mac_id`; once claimed, only that `mac_pub`.
3. Relay → Mac: `{"t":"authed"}`, or close 4401.

Until authenticated, any other frame closes the socket with 4401; so does
taking more than 10 s. At most 4 sockets wait unauthenticated; a fifth
closes the oldest.

## Mac control frames (Mac → relay)

- `{"t":"open_slot","slot_id":…,"token_hash":<hex>,"exp":<unix ms>}`: one
  open slot at a time; a new one replaces the old; `exp` in the future and
  at most 10 min ahead (`relay_error bad_slot`).
- `{"t":"close_slot"}`. Opening or closing a slot closes any pairing socket
  the old slot let in; a pairing socket also closes 4401 at its slot's `exp`.
- `{"t":"set_allow","version":n,"entries":[{"pair_id":…,"token_hash":<hex>}],"sig":<sig>}`:
  at most 16 entries; `version` must be above the current one
  (`relay_error stale_allow`); `sig` is the Mac's Ed25519 signature over
  `"baaz-allow/1\n" ‖ mac_id ‖ "\n" ‖ version ‖ "\n"` followed by one
  `"<pair_id> <token_hash>\n"` per entry, sorted by pair id. A phone whose
  entry goes away or changes is closed with 4401, and the frames waiting
  for or from it are dropped.
- `{"t":"pair","slot":<slot_id>,"m":<text>}`: to the pairing phone.
- `{"t":"push","id":…?,"pair_id":…,"endpoint":…,"ttl":s,"urgency":"high","topic":…?,"body":<RFC 8291 body>}`:
  the relay adds a VAPID JWT (ES256, `aud` = the endpoint's origin, 12 h)
  and posts the body unchanged, only to `fcm.googleapis.com`,
  `*.push.services.mozilla.com`, `web.push.apple.com` or
  `*.notify.windows.com` over https; `ttl` is capped at 600, the body at
  4096 bytes. Answer: `{"t":"push_result","id":…,"status":<HTTP status>}`,
  or `status` 0 with `error` `endpoint_not_allowed`, `bad_push`,
  `unreachable` or `no_vapid` (the relay has no usable VAPID key pair and
  `mailto:`/`https:` subject; `/v1/vapid` is then 503). 404/410 mean the
  subscription is gone.
- `{"t":"cmd_http_reply","req":…,"frame":<sealed>}`: the answer to a
  `cmd_http`.
- `{"t":"ping"}` → `{"t":"pong"}`: a barrier; the relay has applied every
  frame sent before it.

## Relay → phone

- `{"t":"presence","mac_online":bool,"last_seen":<unix ms>?}`: on connect
  and whenever the Mac comes or goes (`last_seen` only while offline).
- `{"t":"mac_offline"}`: a frame waited 60 s and the Mac did not come back.
- sealed frames from the Mac, verbatim, including those queued while the
  phone was away.

## Keep-alive

A bare text `ping` on any socket is answered `pong` by the runtime without
waking the room; send one every 30 s or so to keep NATs open.

## Limits and close codes

| | |
|---|---|
| Frame over 128 KiB | close 1009 |
| Over 50 messages/s per socket (burst 200) | close 4429 |
| Not (or no longer) authorised | close 4401 |
| A newer socket for the same Mac or pairing | close 4409 |
| Mac → absent phone | queued, newest 64 frames or 1 MiB per pairing, 10 min |
| Phone → absent Mac | held 60 s (newest 64 frames or 1 MiB per pairing), then `mac_offline` |
| Pairing socket → Mac | only `p1`, `p3`, `p4`, each at most 8 KiB |

## Relay → Mac

- `{"t":"pair","slot":<slot_id>,"m":<text>}`: from the pairing phone.
- `{"t":"pair_closed","slot":<slot_id>}`
- `{"t":"cmd_http","req":…,"pair_id":…,"frame":<sealed>}`: a phone's
  `POST …/cmd`; reply with `cmd_http_reply` within 10 s.
- `{"t":"relay_error","code":…}`: a refused control frame.
- sealed frames from phones, verbatim.
