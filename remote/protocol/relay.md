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
- `{"t":"set_allow","version":n,"entries":[{"pair_id":…,"token_hash":<hex>}],"sig":<sig>}`
- `{"t":"pair","slot":<slot_id>,"m":<text>}`: to the pairing phone.
- `{"t":"push",…}`: spec §2.6.
- `{"t":"ping"}` → `{"t":"pong"}`: a barrier; the relay has applied every
  frame sent before it.

## Relay → Mac

- `{"t":"pair","slot":<slot_id>,"m":<text>}`: from the pairing phone.
- `{"t":"pair_closed","slot":<slot_id>}`
- `{"t":"relay_error","code":…}`: a refused control frame.
- sealed frames from phones, verbatim.
