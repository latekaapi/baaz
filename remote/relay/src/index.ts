// The relay's Worker: routes every /v1/m/<mac_id>/… request to that Mac's
// Durable Object, so one Mac's traffic and storage never touch another's.
import { MAC_ID } from "./ids";

export { MacRoom } from "./room";

export interface Env {
  MAC_ROOM: DurableObjectNamespace;
  RELAY_ENROLL_SECRET: string;
  VAPID_PUBLIC?: string;
}

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const url = new URL(request.url);
    const parts = url.pathname.split("/");
    // ["", "v1", "m", mac_id, …]
    if (parts[1] === "v1" && parts[2] === "m" && MAC_ID.test(parts[3] ?? "")) {
      const room = env.MAC_ROOM.get(env.MAC_ROOM.idFromName(parts[3]!));
      return room.fetch(request);
    }
    return new Response("not found", { status: 404 });
  },
} satisfies ExportedHandler<Env>;
