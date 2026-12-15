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
upgrade is HTTP 401 (bad or missing token), 410 (slot used, expired or
gone) or 404 (no such route).

## Mac authentication

1. Relay → Mac: `{"t":"challenge","c":<32 bytes>}`.
2. Mac → relay: `{"t":"auth","mac_pub":<Ed25519 public key>,"sig":<sig>,"enroll":<secret>?}`,
   `sig` over `"baaz-relay/1" ‖ mac_id ‖ challenge` (UTF-8, UTF-8, raw bytes).
   The first claim of a `mac_id` must carry the enrollment secret and a
   `mac_pub` whose id is `mac_id`; later claims must use the same `mac_pub`.
3. Relay → Mac: `{"t":"authed"}`, or close 4401.

Until authenticated, any other frame closes the socket with 4401.

## Mac control frames (Mac → relay)

- `{"t":"open_slot","slot_id":…,"token_hash":<hex>,"exp":<unix ms>}`: one
  open slot at a time; a new one replaces the old; `exp` at most 10 min ahead.
- `{"t":"close_slot"}`
- `{"t":"set_allow","version":n,"entries":[{"pair_id":…,"token_hash":<hex>}],"sig":<sig>}`:
  at most 16 entries; `version` must be above the current one
  (`relay_error stale_allow`); `sig` is the Mac's Ed25519 signature over
  `"baaz-allow/1\n" ‖ mac_id ‖ "\n" ‖ version ‖ "\n"` followed by one
  `"<pair_id> <token_hash>\n"` per entry, sorted by pair id. A phone whose
  entry goes away or changes is closed with 4401 and its queue dropped.
- `{"t":"pair","slot":<slot_id>,"m":<text>}`: to the pairing phone.
- `{"t":"push","id":…?,"pair_id":…,"endpoint":…,"ttl":s,"urgency":"high","topic":…?,"body":<RFC 8291 body>}`:
  the relay adds a VAPID JWT (ES256, `aud` = the endpoint's origin, 12 h)
  and posts the body unchanged, only to `fcm.googleapis.com`,
  `*.push.services.mozilla.com`, `web.push.apple.com` or
  `*.notify.windows.com` over https; `ttl` is capped at 600, the body at
  4096 bytes. Answer: `{"t":"push_result","id":…,"status":<HTTP status>}`,
  or `status` 0 with `error` `endpoint_not_allowed`, `bad_push` or
  `unreachable`. 404/410 mean the subscription is gone.
- `{"t":"ping"}` → `{"t":"pong"}`: a barrier; the relay has applied every
  frame sent before it.

## Relay → phone

- `{"t":"presence","online":bool,"since":<unix ms>?}`: on connect and
  whenever the Mac comes or goes (`since`: when it was last seen).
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
| Phone → absent Mac | held 60 s, then `mac_offline` |

## Relay → Mac

- `{"t":"pair","slot":<slot_id>,"m":<text>}`: from the pairing phone.
- `{"t":"pair_closed","slot":<slot_id>}`
- `{"t":"relay_error","code":…}`: a refused control frame.
- sealed frames from phones, verbatim.
