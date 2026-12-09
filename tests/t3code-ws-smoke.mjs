import { readFileSync } from "node:fs";

const session = JSON.parse(readFileSync(process.argv[2], "utf8"));
if (!session.token) throw new Error("synthetic bearer token missing");

const response = await fetch("http://127.0.0.1:3773/api/auth/ws-token", {
  method: "POST",
  headers: { Authorization: `Bearer ${session.token}` },
});
if (!response.ok) throw new Error(`WebSocket token request failed: ${response.status}`);
const { token } = await response.json();
if (!token) throw new Error("WebSocket token missing");

const socket = new WebSocket(`ws://127.0.0.1:3773/ws?wsToken=${encodeURIComponent(token)}`);
await Promise.race([
  new Promise((resolve, reject) => {
    socket.addEventListener("open", resolve, { once: true });
    socket.addEventListener("error", reject, { once: true });
  }),
  new Promise((_, reject) => setTimeout(() => reject(new Error("WebSocket handshake timed out")), 5000)),
]);
if (socket.readyState !== WebSocket.OPEN) throw new Error("WebSocket did not open");
socket.close();
console.log("authenticated WebSocket handshake passed");
