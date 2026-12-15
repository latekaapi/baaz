declare namespace Cloudflare {
  interface Env {
    MAC_ROOM: DurableObjectNamespace<import("../src/room").MacRoom>;
    RELAY_ENROLL_SECRET: string;
    RELAY_CMD_TIMEOUT_MS: string;
    VAPID_PUBLIC: string;
    VAPID_PRIVATE: string;
    VAPID_SUBJECT: string;
  }
}
