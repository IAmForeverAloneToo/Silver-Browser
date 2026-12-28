// What Chrome paints behind the selected text of each case of paint.html:
// by line, the columns with the selection's blue. Headless, on a
// throwaway profile, removed after.
//   node paint.mjs <out.json>
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import zlib from "node:zlib";
import { spawn } from "node:child_process";
import { fileURLToPath, pathToFileURL } from "node:url";

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const page = path.join(path.dirname(fileURLToPath(import.meta.url)), "paint.html");
const exe = "C:/Program Files/Google/Chrome/Application/chrome.exe";
const profile = fs.mkdtempSync(path.join(os.tmpdir(), "select-chrome-"));
const chrome = spawn(exe, ["--headless=new", "--remote-debugging-port=0", `--user-data-dir=${profile}`,
  "--no-first-run", "--no-default-browser-check", "--disable-extensions", "--disable-sync",
  "--host-resolver-rules=MAP * ~NOTFOUND", "about:blank"], { stdio: "ignore", windowsHide: true });
const portFile = path.join(profile, "DevToolsActivePort");
for (let i = 0; i < 200 && !fs.existsSync(portFile); i++) await sleep(50);
await sleep(100);
const [port, wsPath] = fs.readFileSync(portFile, "utf8").split("\n");
const ws = new WebSocket(`ws://127.0.0.1:${port}${wsPath}`);
await new Promise((res) => ws.addEventListener("open", res, { once: true }));
let next = 1;
const waiting = new Map();
ws.addEventListener("message", (event) => {
  const m = JSON.parse(event.data);
  const w = waiting.get(m.id);
  if (w) { waiting.delete(m.id); w(m.result || m.error); }
});
const send = (method, params = {}, sessionId) => {
  const id = next++;
  ws.send(JSON.stringify({ id, method, params, sessionId }));
  return new Promise((res) => waiting.set(id, res));
};
const version = (await send("Browser.getVersion")).product;
const { targetId } = await send("Target.createTarget", { url: "about:blank" });
const { sessionId } = await send("Target.attachToTarget", { targetId, flatten: true });
await send("Page.navigate", { url: pathToFileURL(page).href }, sessionId);
await send("Emulation.setDeviceMetricsOverride", { width: 500, height: 2200, deviceScaleFactor: 1, mobile: false }, sessionId);
await send("Emulation.setFocusEmulationEnabled", { enabled: true }, sessionId);
const run = async (expression) => (await send("Runtime.evaluate", { expression, returnByValue: true }, sessionId)).result.value;

// A shot's pixels: 8 bits a channel, not interlaced, as Chrome writes it.
const pixels = (png) => {
  const parts = [];
  let width, height, size;
  for (let at = 8; at < png.length;) {
    const n = png.readUInt32BE(at), kind = png.toString("latin1", at + 4, at + 8), body = png.subarray(at + 8, at + 8 + n);
    if (kind === "IHDR") { width = body.readUInt32BE(0); height = body.readUInt32BE(4); size = body[9] === 6 ? 4 : 3; }
    if (kind === "IDAT") parts.push(body);
    at += 12 + n;
  }
  const raw = zlib.inflateSync(Buffer.concat(parts)), row = width * size, out = Buffer.alloc(row * height);
  for (let y = 0; y < height; y++) {
    const filter = raw[y * (row + 1)];
    for (let i = 0; i < row; i++) {
      const a = i < size ? 0 : out[y * row + i - size], b = y === 0 ? 0 : out[(y - 1) * row + i];
      const c = i < size || y === 0 ? 0 : out[(y - 1) * row + i - size], p = a + b - c;
      const [pa, pb, pc] = [Math.abs(p - a), Math.abs(p - b), Math.abs(p - c)];
      const guess = [0, a, b, (a + b) >> 1, pa <= pb && pa <= pc ? a : pb <= pc ? b : c][filter];
      out[y * row + i] = raw[y * (row + 1) + 1 + i] + guess;
    }
  }
  return (x, y) => out.readUIntBE((y * width + x) * size, 3);
};

const cases = {};
for (const id of await run("cases")) {
  const [, top, , bottom] = (await run(`pick(${JSON.stringify(id)})`)).map(Math.round);
  await sleep(100);
  const shot = await send("Page.captureScreenshot", { format: "png" }, sessionId);
  const pixel = pixels(Buffer.from(shot.data, "base64"));
  cases[id] = [];
  for (let line = top; line < bottom; line += 30) {
    const bands = [];
    for (let x = 0; x < 500; x++) {
      if (!Array.from({ length: 30 }, (_, y) => pixel(x, line + y)).includes(0x0000ff)) continue;
      if (bands.at(-1)?.[1] === x) bands.at(-1)[1] = x + 1;
      else bands.push([x, x + 1]);
    }
    cases[id].push(bands);
  }
}
fs.writeFileSync(process.argv[2], JSON.stringify({ version, cases }).replace(/"[a-z]+":\[\[/g, "\n $&") + "\n");
await send("Browser.close"); ws.close(); await sleep(500);
fs.rmSync(profile, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
