// A stand-in phone: connects to a Mac's room as the sim's probe pairing,
// the way a browser does (token as a subprotocol), and exits 0 once the
// relay says that Mac is online.
// usage: node probe-phone.mjs <ws://relay> <mac_id> <token>
const [relay, macId, token] = process.argv.slice(2);
if (!relay || !macId || !token) {
  console.error("usage: probe-phone.mjs <ws://relay> <mac_id> <token>");
  process.exit(2);
}
const ws = new WebSocket(`${relay}/v1/m/${macId}/phone/probe`, ["baaz-relay.1", `bearer.${token}`]);
const timer = setTimeout(() => {
  console.error(`${macId}: no presence within 10 s`);
  process.exit(1);
}, 10_000);
ws.addEventListener("message", (e) => {
  const msg = JSON.parse(String(e.data));
  if (msg.t !== "presence") return;
  clearTimeout(timer);
  console.log(`${macId}: ${msg.mac_online ? "online" : "offline"}`);
  ws.close(1000);
  process.exit(msg.mac_online ? 0 : 1);
});
ws.addEventListener("close", (e) => {
  console.error(`${macId}: closed ${e.code}`);
  process.exit(1);
});
ws.addEventListener("error", () => {
  console.error(`${macId}: socket error`);
  process.exit(1);
});
