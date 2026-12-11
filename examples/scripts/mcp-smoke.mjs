#!/usr/bin/env node
/**
 * Zero-dependency Node.js (ESM) smoke client for `mgo mcp` (stdio JSON-RPC 2.0).
 *
 * Usage:
 *   node examples/scripts/mcp-smoke.mjs [device_id] [daemon_url]
 *   MGO_BIN=./target/debug/mgo node examples/scripts/mcp-smoke.mjs mock-desktop-01 http://127.0.0.1:17320
 */

import { spawn } from "node:child_process";
import { createInterface } from "node:readline";

const deviceId = process.argv[2] || "mock-desktop-01";
const daemonUrl = process.argv[3] || "http://127.0.0.1:17320";
const mgoBin = process.env.MGO_BIN || "mgo";

const child = spawn(mgoBin, ["--daemon-url", daemonUrl, "mcp"], {
  stdio: ["pipe", "pipe", "inherit"],
});

const rl = createInterface({ input: child.stdout });
const pending = new Map();

rl.on("line", (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  const resolve = pending.get(msg.id);
  if (resolve) {
    pending.delete(msg.id);
    resolve(msg);
  }
});

let nextId = 1;
function rpc(method, params = {}) {
  const id = nextId++;
  return new Promise((resolve, reject) => {
    pending.set(id, resolve);
    child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
    setTimeout(() => {
      if (pending.delete(id)) reject(new Error(`timeout waiting for ${method}`));
    }, 5000);
  });
}

async function callTool(name, args = {}) {
  const res = await rpc("tools/call", { name, arguments: args });
  if (res.result?.isError) {
    throw new Error(`tool ${name} failed: ${JSON.stringify(res.result)}`);
  }
  return res.result.structuredContent;
}

try {
  const init = await rpc("initialize");
  if (init.result.serverInfo.name !== "mgo-mcp") throw new Error("bad serverInfo");

  const list = await rpc("tools/list");
  if (list.result.tools.length !== 17) throw new Error(`expected 17 tools, got ${list.result.tools.length}`);

  const sess = await callTool("mgo_open_session", { device_id: deviceId });
  const sid = sess.session_id;
  const obsRes = await rpc("tools/call", { name: "mgo_observe", arguments: { session_id: sid } });
  if (obsRes.result?.isError) throw new Error(`mgo_observe failed: ${JSON.stringify(obsRes.result)}`);
  const imgBlock = (obsRes.result?.content || []).find(
    (c) => c && c.type === "image" && c.mimeType === "image/png" && typeof c.data === "string" && c.data.length > 0,
  );
  if (!imgBlock) throw new Error(`expected native MCP image/png content block: ${JSON.stringify(obsRes.result)}`);
  if (obsRes.result?.structuredContent?.png_base64 !== undefined) {
    throw new Error("mgo_observe structuredContent must omit png_base64");
  }
  const acq = await callTool("mgo_ai_acquire", { session_id: sid, actor: "mcp-smoke-mjs" });
  const act = await callTool("mgo_action", {
    session_id: sid,
    lease_id: acq.owner.lease_id,
    expected_fence_epoch: acq.fence_epoch,
    action: { kind: "tap", x: 180, y: 120 },
  });
  if (act.outcome.status !== "sent" || act.outcome.verified_effect !== "confirmed") {
    throw new Error(`unexpected action outcome: ${JSON.stringify(act)}`);
  }
  const status = await callTool("mgo_session_status", { session_id: sid });
  if (status.owner.kind !== "ai") throw new Error("expected ai owner");

  console.log(`OK: mcp-smoke.mjs drove ${deviceId} via 17-tool mgo mcp (effect=${act.outcome.verified_effect})`);
} finally {
  child.stdin.end();
  rl.close();
}
