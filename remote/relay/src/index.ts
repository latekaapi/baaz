// The relay's Worker: routes every /v1/m/<mac_id>/… request to that Mac's
// Durable Object, so one Mac's traffic and storage never touch another's.
import { MAC_ID } from "./ids";
import { vapidReady, type VapidEnv } from "./push";

export { MacRoom } from "./room";

export interface Env extends VapidEnv {
  MAC_ROOM: DurableObjectNamespace;
  RELAY_ENROLL_SECRET: string;
  /** Overrides the 10 s wait for a POST /cmd reply (tests only). */
  RELAY_CMD_TIMEOUT_MS?: string;
}

/**
 * The phone app lives on another origin, and its service worker posts to
 * /cmd with a bearer header: those routes answer browsers' CORS checks.
 * Any origin may ask; the bearer is the credential, not the origin.
 */
const CORS = {
  "Access-Control-Allow-Origin": "*",
  "Access-Control-Allow-Methods": "GET, POST",
  "Access-Control-Allow-Headers": "Authorization, Content-Type",
  "Access-Control-Max-Age": "600",
};
const CMD_ROUTE = /^\/v1\/m\/[a-z2-7]{26}\/phone\/[A-Za-z0-9_-]{1,64}\/cmd$/;

function withCors(response: Response): Response {
  const out = new Response(response.body, response);
  out.headers.set("Access-Control-Allow-Origin", "*");
  return out;
}

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const url = new URL(request.url);
    const cmd = CMD_ROUTE.test(url.pathname);
    if ((cmd || url.pathname === "/v1/vapid") && request.method === "OPTIONS") return new Response(null, { status: 204, headers: CORS });
    if (url.pathname === "/v1/vapid") {
      if (request.method !== "GET") return withCors(new Response("method not allowed", { status: 405, headers: { Allow: "GET" } }));
      if (!vapidReady(env)) return withCors(new Response("no push key", { status: 503 }));
      return withCors(Response.json({ key: env.VAPID_PUBLIC }));
    }
    if (cmd) {
      const parts = url.pathname.split("/");
      const room = env.MAC_ROOM.get(env.MAC_ROOM.idFromName(parts[3]!));
      return withCors(await room.fetch(request));
    }
    const parts = url.pathname.split("/");
    // ["", "v1", "m", mac_id, …]
    if (parts[1] === "v1" && parts[2] === "m" && MAC_ID.test(parts[3] ?? "")) {
      const room = env.MAC_ROOM.get(env.MAC_ROOM.idFromName(parts[3]!));
      return room.fetch(request);
    }
    return new Response("not found", { status: 404 });
  },
} satisfies ExportedHandler<Env>;
