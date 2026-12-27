// Presses, drags and keys on select.html in Chrome, and what the page
// says after each. Headless, on a throwaway profile, removed after.
//   node select.mjs <out.json>
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawn } from "node:child_process";
import { fileURLToPath, pathToFileURL } from "node:url";

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const page = path.join(path.dirname(fileURLToPath(import.meta.url)), "select.html");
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
await sleep(1000);

const run = async (expression) =>
  (await send("Runtime.evaluate", { expression, returnByValue: true }, sessionId)).result.value;
const middle = (id) => run(`(() => { const r = ${id}.getBoundingClientRect(); return [r.x + r.width / 2, r.y + r.height / 2]; })()`);
const mouse = (type, [x, y]) => send("Input.dispatchMouseEvent",
  { type, x, y, button: "left", buttons: type === "mouseReleased" ? 0 : 1, clickCount: 1 }, sessionId);
const drag = async (from, to) => {
  await mouse("mousePressed", from);
  for (const part of [0.25, 0.5, 0.75, 1])
    await mouse("mouseMoved", [from[0] + (to[0] - from[0]) * part, from[1] + (to[1] - from[1]) * part]);
  await mouse("mouseReleased", to);
};
const click = (at) => drag(at, at);
const selectAll = async () => {
  for (const type of ["rawKeyDown", "keyUp"])
    await send("Input.dispatchKeyEvent", { type, key: "a", code: "KeyA", windowsVirtualKeyCode: 65, modifiers: 2 }, sessionId);
};

const said = {};
const say = async (step, does) => {
  await does();
  await sleep(100);
  said[step] = await run("state()");
};
const [start, end] = [[45, 35], [200, 35]];
await say("a drag over text", () => drag(start, end));
await say("a drag that begins where the selection ends", () => drag(end, start));
await say("a press on a canvas", async () => click(await middle("canvas")));
await say("a drag from a canvas", async () => drag(await middle("canvas"), start));
await say("a drag whose pointerdown is refused", async () => drag(await middle("refused"), start));
await say("a press on the selection", () => click([100, 35]));
await say("Ctrl+A with nothing selected", selectAll);
await say("Ctrl+A over a selection", selectAll);
await say("a press in an editable box", async () => click(await middle("box")));
await say("Ctrl+A in the box", selectAll);
await say("Ctrl+A in the box over a selection", selectAll);
fs.writeFileSync(process.argv[2], JSON.stringify({ version, said }, null, 1) + "\n");
await send("Browser.close").catch(() => {});
await sleep(1500);
chrome.kill();
try { fs.rmSync(profile, { recursive: true, force: true }); } catch {}
process.exit(0);
