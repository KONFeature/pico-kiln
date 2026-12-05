// Needs playwright-core (PW_MODULES=<dir containing node_modules/playwright-core>; browsers from
// ~/Library/Caches/ms-playwright). See ../../CSP.md.
import http from "node:http"; import fs from "node:fs"; import path from "node:path"; import { createRequire } from "node:module";
const require = createRequire(process.env.PW_MODULES ?? `${process.cwd()}/`); const pw = require("playwright-core");
const [browserName, dist, cspFile] = process.argv.slice(2); const csp = fs.readFileSync(cspFile,"utf8").trim();
const app = http.createServer((req,res)=>{ const u=new URL(req.url,"http://x").pathname; let f=path.join(dist,u); if(!fs.existsSync(f)||fs.statSync(f).isDirectory()) f=path.join(dist,"index.html");
 res.writeHead(200,{"content-type":{".html":"text/html",".js":"text/javascript",".css":"text/css"}[path.extname(f)]??"application/octet-stream","content-security-policy":csp}); fs.createReadStream(f).pipe(res);}).listen(0);
const opts = browserName==="chromium"?{executablePath:`${process.env.HOME}/Library/Caches/ms-playwright/chromium-${process.env.PW_CHROMIUM_REV ?? "1254"}/chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing`}:{};
const b = await pw[browserName].launch(opts); const ctx = await b.newContext({viewport:{width:1200,height:900}});
await ctx.addInitScript(()=>{
  window.isTauri = true; window.__cbs = {}; window.__calls = []; window.__listeners = {}; let id = 1;
  const status = { state:"RUNNING", current_temp: 812.4, target_temp: 900, ssr_on:true, ssr_output:50, profile_name:"bisque", step_index:0, total_steps:2, step_name:"ramp" };
  window.__snap = { status, stale:false, ageMs: 1000 };
  window.__mon = { running:true, active:true, reachable:true, stale:false, url:"http://k", lastError:null, lastOk:1, lastOkAgeMs:0 };
  window.__TAURI_INTERNALS__ = {
    metadata: { currentWindow:{label:"main"}, currentWebview:{label:"main", windowLabel:"main"} },
    transformCallback(cb){ const i = id++; window.__cbs[i]=cb; return i; },
    unregisterCallback(i){ delete window.__cbs[i]; },
    convertFileSrc: (x)=>x,
    async invoke(cmd, args){
      window.__calls.push(cmd);
      switch(cmd){
        case "get_kiln_status": return window.__snap;
        case "monitoring_status": return window.__mon;
        case "get_kiln_history": return [];
        case "plugin:event|listen": window.__listeners[args.event] = args.handler; return id++;
        case "plugin:background-service|is_running": return { running:true };
        default: return null;
      }
    },
  };
  window.__emit = (event, payload) => window.__cbs[window.__listeners[event]]?.({ event, id: 0, payload });
  localStorage.setItem("pico-kiln-url","http://k");
});
const page = await ctx.newPage(); const viol=[]; page.on("console",m=>{ if(/content security policy|refused to/i.test(m.text())) viol.push(m.text()) });
await page.goto(`http://localhost:${app.address().port}/`); await page.waitForTimeout(2500);
const txt = async()=> (await page.textContent("body"));
const has = async(s)=> (await txt()).includes(s);
console.log(`[${browserName}] fresh: temp shown=${await has("812.4")} | connection-lost banner=${await has("Connection lost")} | bridge banner=${await has("Lost connection to the kiln")}`);
// outage: native snapshot becomes stale, monitoring event flips stale
await page.evaluate(()=>{ window.__snap = { ...window.__snap, stale:true, ageMs:20000 }; window.__mon = { ...window.__mon, reachable:false, stale:true }; window.__emit("kiln://monitoring", window.__mon); });
await page.waitForTimeout(9000);
console.log(`[${browserName}] stale : last temp still shown=${await has("812.4")} | connection-lost banner=${await has("Connection lost")} | bridge banner=${await has("Lost connection to the kiln while firing")}`);
// recovery: status event + monitoring event
await page.evaluate(()=>{ window.__snap = { ...window.__snap, stale:false, ageMs:100 }; window.__mon = { ...window.__mon, reachable:true, stale:false }; window.__emit("kiln://status", { ...window.__snap.status, current_temp: 850.1 }); window.__emit("kiln://monitoring", window.__mon); });
await page.waitForTimeout(1500);
console.log(`[${browserName}] recovered: new temp=${await has("850.1")} | connection-lost banner=${await has("Connection lost")} | bridge banner=${await has("Lost connection to the kiln while firing")}`);
// https notice
await page.evaluate(()=>{ window.__mon = { running:false, active:false, reachable:false, stale:false, url:"https://k", lastError:"Background monitoring only supports http:// kiln addresses (https:// is not supported).", lastOk:null }; window.__emit("kiln://monitoring", window.__mon); });
await page.waitForTimeout(800);
console.log(`[${browserName}] https notice shown=${await has("only supports http://")}`);
// resume: visibilitychange refetches
const before = await page.evaluate(()=>window.__calls.filter(c=>c==="monitoring_status").length);
await page.evaluate(()=>{ window.__mon = { ...window.__mon, running:true, lastError:null, url:"http://k", reachable:true }; window.dispatchEvent(new Event("focus")); });
await page.waitForTimeout(800);
const after = await page.evaluate(()=>window.__calls.filter(c=>c==="monitoring_status").length);
console.log(`[${browserName}] resume: monitoring_status calls ${before} -> ${after}; https notice gone=${!(await has("only supports http://"))}`);
console.log(`[${browserName}] CSP violations: ${viol.length}`, viol.slice(0,3));
await b.close(); app.close(); process.exit(0);
