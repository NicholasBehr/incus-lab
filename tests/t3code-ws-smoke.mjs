import { readFileSync } from "node:fs";
import assert from "node:assert/strict";

const { token } = JSON.parse(readFileSync(process.argv[2], "utf8"));
const baseUrl = process.env.T3_TEST_URL ?? "http://127.0.0.1:3773";
const cwd = process.argv[3];
if (!token || !cwd) {
  throw new Error("usage: node t3code-ws-smoke.mjs SYNTHETIC_SESSION_JSON TEST_PROJECT_PATH");
}
const deadline = setTimeout(() => {
  console.error("terminal smoke timed out");
  process.exit(1);
}, 10000);
const response = await fetch(`${baseUrl}/api/auth/websocket-ticket/rpc`, {
  method: "POST",
  headers: { Authorization: `Bearer ${token}` },
});
assert.equal(response.status, 200);
const { ticket } = await response.json();
const socketUrl = new URL("/ws", baseUrl);
socketUrl.protocol = socketUrl.protocol === "https:" ? "wss:" : "ws:";
socketUrl.searchParams.set("orchestrationProtocol", "2");
socketUrl.searchParams.set("wsTicket", ticket);
const socket = new WebSocket(socketUrl);
const pending = new Map();
let nextId = 0;
socket.onmessage = (event) => {
  for (const line of event.data.trim().split("\n")) {
    const message = JSON.parse(line);
    if (message._tag !== "Exit") continue;
    const request = pending.get(message.requestId);
    if (!request) continue;
    pending.delete(message.requestId);
    if (message.exit._tag === "Success") request.resolve(message.exit.value);
    else request.reject(new Error(JSON.stringify(message.exit)));
  }
};
await new Promise((resolve, reject) => {
  socket.onopen = resolve;
  socket.onerror = reject;
});
const rpc = (tag, payload) => new Promise((resolve, reject) => {
  const id = String(nextId++);
  pending.set(id, { resolve, reject });
  socket.send(JSON.stringify({ _tag: "Request", id, tag, payload, headers: [] }) + "\n");
});
const identity = { threadId: `terminal-smoke-${process.pid}`, terminalId: "bash" };
try {
  const opened = await rpc("terminal.open", { ...identity, cwd, cols: 100, rows: 24 });
  assert.equal(opened.status, "running");
  // Encode underscores so the expected output cannot match the echoed command.
  await rpc("terminal.write", {
    ...identity,
    data: "printf '\\137\\137T3_PTY_OK\\137\\137\\n'\r",
  });
  await new Promise((resolve) => setTimeout(resolve, 1200));
  const attached = await rpc("terminal.open", { ...identity, cwd, cols: 100, rows: 24 });
  assert.equal(attached.status, "running");
  assert.equal(attached.pid, opened.pid);
  assert.match(attached.history, /__T3_PTY_OK__/);
  console.log("authenticated terminal: shell stays alive, executes command, reconnects to same PTY");
} finally {
  await rpc("terminal.close", identity);
  socket.close();
  clearTimeout(deadline);
}
