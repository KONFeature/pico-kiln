// Needs playwright-core (PW_MODULES=<dir containing node_modules/playwright-core>; browsers from
// ~/Library/Caches/ms-playwright). See ../../CSP.md.
// Usage: node run.mjs <browser: chromium|webkit> <distDir> <cspFile> [variant]
import http from "node:http";
import fs from "node:fs";
import path from "node:path";
import { createRequire } from "node:module";
const require = createRequire(process.env.PW_MODULES ?? `${process.cwd()}/`);
const pw = require("playwright-core");
const [browserName, dist, cspFile, variant = "final"] = process.argv.slice(2);
let csp = fs.readFileSync(cspFile, "utf8").trim();
if (variant === "nonce-style") csp = csp.replace("style-src 'self' 'unsafe-inline'", "style-src 'self' 'nonce-abc123' 'unsafe-inline'");
const mime = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".json": "application/json", ".png": "image/png", ".ico": "image/x-icon", ".svg": "image/svg+xml", ".woff2": "font/woff2" };

const app = http.createServer((req, res) => {
  const u = new URL(req.url, "http://x").pathname;
  if (u === "/__neg.js") { res.writeHead(200, { "content-type": "text/javascript", "content-security-policy": csp }); return res.end("try { new Function('return 1')(); window.__evalAllowed = true } catch (e) { window.__evalAllowed = false }"); }
  let f = path.join(dist, u);
  if (!fs.existsSync(f) || fs.statSync(f).isDirectory()) f = path.join(dist, "index.html");
  res.writeHead(200, { "content-type": mime[path.extname(f)] ?? "application/octet-stream", "content-security-policy": csp });
  fs.createReadStream(f).pipe(res);
}).listen(0);

let temp = 20;
const hits = [];
const pico = http.createServer((req, res) => {
  hits.push(`${req.method} ${req.url}`);
  const cors = { "access-control-allow-origin": "*", "access-control-allow-headers": "*", "access-control-allow-methods": "*" };
  if (req.method === "OPTIONS") { res.writeHead(204, cors); return res.end(); }
  const u = req.url.split("?")[0];
  let body = {};
  if (u === "/api/status") { temp += 7; body = { state: "RUNNING", current_temp: temp, target_temp: 600, ssr_on: true, ssr_output: 55, elapsed: 600, step_elapsed: 100, profile_name: "bisque", step_index: 1, total_steps: 3, step_name: "ramp", measured_rate: 100, desired_rate: 120 }; }
  else if (u === "/api/logs") { res.writeHead(200, { ...cors, "content-type": "text/plain" }); return res.end("timestamp,temp\n1,20\n2,21\n"); }
  else if (u.startsWith("/api/files/profiles/")) body = { name: "bisque", temp_units: "c", description: "d", steps: [{ type: "ramp", target_temp: 300, desired_rate: 100, min_rate: 50 }, { type: "ramp", target_temp: 600, desired_rate: 120, min_rate: 50 }, { type: "hold", target_temp: 600, duration: 600 }] };
  else if (u.startsWith("/api/files/logs/")) { res.writeHead(200, { ...cors, "content-type": "text/csv" }); return res.end("timestamp,current_temp,target_temp,ssr_output,state\n1,20,25,50,RUNNING\n2,25,30,50,RUNNING\n"); }
  else if (u.startsWith("/api/files")) body = { directory: u.endsWith("logs") ? "logs" : "profiles", count: 1, files: [{ name: u.endsWith("logs") ? "run.csv" : "bisque.json", size: 100 }] };
  else if (u === "/api/config") body = { config: {} };
  res.writeHead(200, { ...cors, "content-type": "application/json" });
  res.end(JSON.stringify(body));
}).listen(0);

const appPort = app.address().port, picoPort = pico.address().port;
const picoURL = `http://127.0.0.1:${picoPort}`;
const launchOpts = browserName === "chromium"
  ? { executablePath: `${process.env.HOME}/Library/Caches/ms-playwright/chromium-${process.env.PW_CHROMIUM_REV ?? "1254"}/chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing` }
  : {};
const browser = await pw[browserName].launch(launchOpts);
const ctx = await browser.newContext({ viewport: { width: 1200, height: 900 } });
await ctx.addInitScript(([url]) => {
  localStorage.setItem("pico-kiln-url", url);
  window.__csp = [];
  document.addEventListener("securitypolicyviolation", (e) => window.__csp.push(`${e.violatedDirective} blocked ${e.blockedURI} @${(e.sourceFile||"").slice(-30)}:${e.lineNumber}`));
}, [picoURL]);

const violations = new Set(), consoleErrors = new Set();
const routes = ["/", "/config", "/files", "/logs", "/analyze", "/visualizer", "/editor"];
for (const r of routes) {
  const page = await ctx.newPage();
  page.on("console", (m) => {
    const t = m.text();
    if (/content security policy|refused to/i.test(t)) violations.add(`${r}: console: ${t.slice(0, 220)}`);
    else if (m.type() === "error") consoleErrors.add(`${r}: ${t.slice(0, 160)}`);
  });
  page.on("pageerror", (e) => consoleErrors.add(`${r}: pageerror ${String(e).slice(0, 160)}`));
  await page.goto(`http://localhost:${appPort}${r}`);
  await page.waitForTimeout(r === "/" ? 14000 : 2500); // charts need a few polls on "/"
  // Open Radix selects/dialogs/popovers (they inject <style> for scroll-lock at runtime).
  let opened = 0; const trig = await page.$$('button,[role=combobox],[aria-haspopup]');
  for (const t of trig.slice(0, 30)) { try { await t.click({ timeout: 500 }); await page.waitForTimeout(150); if ((await page.$$('[role=dialog],[role=listbox],[role=alertdialog]')).length) opened++; await page.keyboard.press("Escape"); } catch {} }
  console.log(`[${browserName}] ${r}: buttons=${trig.length} overlays-opened=${opened} <style>-elements=${await page.$$eval("style", (e) => e.length)}`);
  const svgs = await page.$$eval("svg", (n) => n.length);
  if (r === "/") {
    const chart = await page.$$eval("svg path", (n) => n.length);
    console.log(`[${browserName}] / rendered: svg=${svgs} path=${chart} text=${(await page.textContent("body")).includes("°C")}`);
  }
  (await page.evaluate(() => window.__csp)).forEach((v) => violations.add(`${r}: ${v}`));
  await page.close();
}

// Control POST + GET to the Pico-like http origin straight from the page.
const page = await ctx.newPage();
await page.goto(`http://localhost:${appPort}/`);
const post = await page.evaluate(async (u) => { try { const r = await fetch(`${u}/api/stop`, { method: "POST", headers: { "content-type": "application/json" }, body: "{}" }); return r.status; } catch (e) { return String(e); } }, picoURL);
console.log(`[${browserName}] POST ${picoURL}/api/stop ->`, post, "| pico saw POST:", hits.some((h) => h.startsWith("POST /api/stop")));
// Negative controls: the harness must see violations the CSP really blocks.
const neg = await page.evaluate(async () => {
  const s = document.createElement("script"); s.textContent = "window.__inline = 1"; document.head.appendChild(s);
  const e = document.createElement("script"); e.src = "/__neg.js"; document.head.appendChild(e);
  await new Promise((r) => setTimeout(r, 500));
  return { evalAllowed: window.__evalAllowed, inlineRan: window.__inline === 1, events: window.__csp.slice(-4) };
});
console.log(`[${browserName}] negative controls:`, JSON.stringify(neg));
console.log(`[${browserName}] variant=${variant} CSP violations on real routes: ${violations.size}`);
[...violations].forEach((v) => console.log("  VIOLATION", v));
console.log(`[${browserName}] other console errors: ${consoleErrors.size}`);
[...consoleErrors].slice(0, 8).forEach((v) => console.log("  err", v));
await browser.close(); app.close(); pico.close(); process.exit(0);
