# Kick chat relay

Kick sends chat only to a public web address, and Rec runs on a Mac that has none. This Cloudflare
Worker takes Kick's events and passes them to the Mac that is listening.

1. Rec makes up a secret and keeps it in the Keychain. The SHA-256 of the secret names a room.
2. The person pastes `https://RELAY/kick/ROOM` into their Kick app as its webhook URL.
3. Rec opens a WebSocket to `wss://RELAY/listen` with the secret. Kick posts to the room, and the
   relay sends the event down that connection.

The webhook URL alone lets nobody read the chat, because the secret can't be worked out from it. The
relay checks Kick's signature on every event and drops events older than 10 minutes. It stores
nothing, has logging turned off, and holds no Kick tokens or app secrets. Chat sent while Rec isn't
connected is gone.

## Test

```sh
npm ci
npm run check
npm test      # in Cloudflare's runtime, with a stand-in for Kick's key
```

## Deploy

It needs a Cloudflare account. The free plan is enough, and when its daily limit is used up, requests
fail until the next day instead of costing money.

```sh
npx wrangler login
npm run deploy    # prints the address, https://rec-relay.NAME.workers.dev
```

Then build Rec with that address: `REC_RELAY_URL=https://rec-relay.NAME.workers.dev`. A build without
it says in the chat window that it can't show Kick chat. If the address changes, everyone has to
paste a new webhook URL into their Kick app.
