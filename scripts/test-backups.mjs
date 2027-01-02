// Info: (20261231 - Luphia) FR-ENV-06 以本機正式資產與合成 API 測試，不啟動登入或連接儲存服務。
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import assert from "node:assert/strict";

async function verifyBackups() {
  const check = (ok, name) => { if (!ok) throw Error(name); };
  const waitFor = async (test, name) => {
    for (let i = 0; i < 50; i++) {
      if (test()) return;
      await new Promise(resolve => setTimeout(resolve, 10));
    }
    throw Error("timeout " + name);
  };
  try {
    const box = document.createElement("section");
    box.className = "c-card__body l-stack";
    document.body.replaceChildren(box);
    const viewport = Number(document.documentElement.dataset.viewport);
    box.style.maxWidth = viewport + "px";
    check(box.getBoundingClientRect().width <= viewport, "test frame width");
    const el = s => UI.$(s, box);
    const calls = [];
    const revision = "b".repeat(40);
    const point = { checkpoint: {height:1201, audit_count:26, hash:"0x"+"e".repeat(64)}, id:"new-check", origin:"first", phase:"verified", can_verify:true, same_deployment:true, revision, receipt:"c".repeat(64),
      captured_at:1700000000, created_at:1700023000, finished_at:1700023099, volumes:3, entries:55, logical_bytes:4194304 };
    const d = { ready:true, enabled:true, interval_hours:6, next_at:1700000100, volume_count:3,
      revision, checks:[point], points:[point], latest:point, overdue:true };
    const admin = { ready:false, message:"先設定復原鑰", issue:"RECOVERY_KEY" };
    let fail = false;
    window.fetch = async (url, opts) => {
      const method = opts.method || "GET";
      if (method !== "GET") calls.push({url, method, body:JSON.parse(opts.body)});
      const value = fail ? {error:"不允許 <svg onload=boom()>"} : url === "/api/admin/backups" ? admin : d;
      return new Response(JSON.stringify(value), {
        status: fail ? 409 : 200, headers: { "Content-Type":"application/json" }
      });
    };
    await VolumeBackups.admin(box);
    check(!el("form") && box.textContent.includes(admin.message), "recovery guard");
    Object.assign(admin, {issue:"UNCONFIGURED", message:"尚無目的地"});
    await VolumeBackups.admin(box);
    el("details").open = true;
    let f = el("form");
    check(f.querySelectorAll('[type="password"]').length === 6, "three roles");
    for (const field of f.querySelectorAll("input")) {
      if (field.type === "checkbox") field.checked = true;
      else field.value = "demo-" + field.name;
    }
    check(box.scrollWidth <= box.clientWidth + 1, "admin overflow");
    fail = true;
    f.requestSubmit(); f.requestSubmit();
    check(!f.elements.readSecret.value && !f.elements.writeId.value && !f.elements.retireSecret.value, "credentials retained");
    await waitFor(() => el('[role="alert"]').textContent, "bad host");
    check(calls.length === 1 && calls[0].body.retire.access === "demo-retireId" && calls[0].body.offsite, "admin double submit");
    check(!el("svg[onload]"), "admin escape");
    Object.assign(admin, {ready:true,bucket:"vault",endpoint:"https://s3.example.org",region:"eu-west-1",pending_cleanup:1});
    fail = false;
    await VolumeBackups.admin(box);
    check(el('input[name="bucket"]').readOnly && box.textContent.includes("等待清理"), "locked target");
    admin.can_rotate = false;
    await VolumeBackups.admin(box);
    check(!el("form") && box.textContent.includes("不能輪替平台憑證"), "limited permission cannot rotate");
    box.replaceChildren();
    VolumeBackups.project(box,"p1");
    await waitFor(() => el("#backup-create"), "project");
    el("details").open = true;
    check(box.textContent.includes("一個備份週期") && box.textContent.includes("4.0 MiB"), "coverage");
    check(box.textContent.includes("雙節點一致 · 第 1201 塊 · 稽核 26 筆") && box.textContent.includes(point.checkpoint.hash), "live chain checkpoint");
    check(box.textContent.includes("最近通過的跨卷備份") && box.textContent.includes("30 筆部署收據") && !box.textContent.includes("或鏈上狀態"), "scope matches checkpoint");
    check(box.scrollWidth <= box.clientWidth + 1, "project overflow");
    el("#backup-hours").focus();
    el("#backup-hours").value = 12;
    el("#backup-hours").dispatchEvent(new Event("input",{bubbles:true}));
    const old = el("#backup-hours");
    el("#backup-refresh").click();
    await waitFor(() => el("#backup-hours") !== old, "refresh");
    check(el("details").open && el("#backup-hours").value === "12", "form draft");
    check(document.activeElement === el("#backup-hours"), "keyboard focus");
    f = el("form");
    f.requestSubmit(); f.requestSubmit();
    await waitFor(() => f !== el("form"), "schedule");
    check(calls.length === 2 && calls[1].body.enabled && calls[1].body.interval_hours === 12, "schedule double submit");
    el("#backup-create").click();
    check(UI.$("dialog").textContent.includes("3 個卷"), "fee notice");
    UI.$('dialog [data-v="0"]').click();
    await waitFor(() => !UI.$("dialog"), "cancel");
    check(calls.length === 2, "cancel must not post");
    el("#backup-create").click();
    d.checks.unshift({id:"active",phase:"uploading",revision,bytes_done:12345678,created_at:1700024000});
    UI.$('dialog [data-v="1"]').click();
    await waitFor(() => box.textContent.includes("加密上傳中"), "upload");
    check(calls[2].url === "/api/projects/p1/backups/checks" && calls[2].body.revision === revision, "revision");
    check(el("#backup-create").disabled && el("[data-verify]").disabled, "active lock");
    Object.assign(d.checks[0],{finished_at:1700024045, phase:"failed", message:"來源有變動"});
    el("#backup-refresh").click();
    await waitFor(() => box.textContent.includes("來源有變動"), "failure");
    check(!el("[data-verify]").disabled && box.textContent.includes("最近通過"), "old verified retained");
    d.ready = false;
    point.same_deployment = false;
    el("#backup-refresh").click();
    await waitFor(() => box.textContent.includes("歷史復原點"), "historical point");
    check(el("#backup-create").disabled && !el("[data-verify]").disabled, "independent recheck");
    el("[data-verify]").click();
    UI.$('dialog [data-v="1"]').click();
    await waitFor(() => calls.length === 4, "recheck");
    check(calls[3].url === "/api/projects/p1/backups/checks/first/verify" &&
      calls[3].body.request_id && calls[3].body.request_id !== calls[2].body.request_id, "original point binding");
    // Info: (20270101 - Luphia) FR-ENV-06 容量檢查不要求憑證，限額操作不能從舊表單啟用排程。
    Object.assign(admin, {ready:false, issue:"SCOPE_DENIED", message:"尚未授權"});
    await VolumeBackups.admin(box);
    check(!el("form"), "no credential form before authorization");
    Object.assign(d,{latest:null, points:[], checks:[], enabled:false, can_measure:true,
      issue:"SCOPE_DENIED", message:"尚未授權", can_schedule:false, source_pin:"a".repeat(64), schedule_paused:true, overdue:false});
    VolumeBackups.project(box,"p1");
    await waitFor(() => el("#backup-measure"), "capacity button");
    check(!el("#backup-schedule") && !el("#backup-create"), "no upload in inspect mode");
    check(box.textContent.includes("僅授權容量預檢") && !box.textContent.includes("尚未授權"), "inspect mode explained");
    el("details").open = true;
    check(el("code").textContent === d.source_pin && box.textContent.includes("已暫停"), "owner pin");
    check(box.scrollWidth <= box.clientWidth + 1, "pin overflow");
    d.checks.unshift({id:"size",measurement:true,phase:"measuring",revision,created_at:1700024099});
    el("#backup-measure").click();
    await waitFor(() => box.textContent.includes("量測具名卷容量"),"measure");
    check(calls.length === 5 && calls[4].url === "/api/projects/p1/backups/preflight" &&
      calls[4].body.request_id && calls[4].body.revision === revision, "preflight only");
    check(el("#backup-measure").disabled, "busy");
    Object.assign(d.checks[0],{phase:"measured",volumes:16,entries:22,logical_bytes:536870912,
      stream_upper:536874905,stable:false,finished_at:1700024100,
      estimate:{objects:130,encrypted_bytes:724227763,read_twice_bytes:1448455526}});
    el("#backup-refresh").click();
    await waitFor(() => box.textContent.includes("串流上限"), "bounds");
    check(box.textContent.includes("尚無通過還原") && box.textContent.includes("仍在變動"), "partial evidence");
    check(box.textContent.includes("最多 130 個物件") && box.textContent.includes("讀回兩次"), "wire costs");
    check(!el("[data-verify]") && box.scrollWidth <= box.clientWidth + 1, "preflight cannot restore");
    // Info: (20270101 - Luphia) FR-ENV-06 未設定外部政策時，僅管理員能針對畫面所列的單一部署逐次確認。
    Object.assign(admin,{admin_preflight:true,recovery_loaded:false});
    await VolumeBackups.admin(box);
    check(!el("form") && box.textContent.includes("單次預檢") && box.textContent.includes("復原鑰尚未載入"), "capacity without credentials");
    admin.recovery_loaded = true;
    await VolumeBackups.admin(box);
    check(!el("form") && box.textContent.includes("仍須以驗證紀錄確認"), "loaded key is not proof");
    delete admin.admin_preflight;
    Object.assign(d,{checks:[],can_measure:false,volume_count:16,schedule_paused:false});
    const draw = async () => {
      const current = el("#backup-refresh");
      if (current) current.click();
      else VolumeBackups.project(box,"p1");
      await waitFor(() => el("#backup-refresh") && el("#backup-refresh") !== current, "refresh preflight");
    };
    const button = () => el("#backup-admin-measure");
    await draw();
    check(!button() && !el("#backup-measure") && !el("form"), "owner cannot approve");
    const scope = {ready:true,project:"CAFECA <svg onload=boom()>",hostname:"pilot.example.org",
      node:"lab-004",deployed_at:1700001000,deployment_id:crypto.randomUUID()};
    d.admin_preflight = {...scope,node:null,ready:false};
    d.measure_message = "節點尚未就緒";
    await draw();
    check(button().disabled && box.textContent.includes(d.measure_message), "missing node");
    d.admin_preflight = {...scope,deployment_id:null};
    d.measure_message = null;
    await draw();
    check(button().disabled, "unverified deployment");
    d.admin_preflight = scope;
    d.source_pin = "a".repeat(63);
    await draw();
    check(button().disabled, "partial fingerprint");
    d.source_pin += "a";
    await draw();
    check(!button().disabled && !el("#backup-measure") && !el("#backup-create") && !el("form"), "admin review only");
    check(box.scrollWidth <= box.clientWidth + 1, "review overflow");
    button().focus();
    button().click(); button().click();
    const modal = UI.$("dialog");
    check(document.querySelectorAll("dialog").length === 1 && document.activeElement === UI.$('dialog [data-v="0"]'), "one dialog, default cancel");
    for (const item of [scope.project,scope.node,scope.hostname,scope.deployment_id,revision,d.source_pin,"16 個具名卷","不上傳"]) {
      check(modal.textContent.includes(item), "review scope " + item);
    }
    check(!UI.$("svg[onload]",modal) && modal.scrollWidth <= modal.clientWidth + 1, "safe dialog layout");
    UI.$('dialog [data-v="0"]').click();
    await waitFor(() => document.activeElement === button(), "cancel restores focus");
    check(calls.length === 5, "cancel must not measure");
    button().click();
    await draw();
    UI.$('dialog [data-v="1"]').click();
    await Promise.resolve();
    check(calls.length === 5, "stale dialog must not measure");
    fail = true;
    button().click();
    UI.$('dialog [data-v="1"]').click();
    await waitFor(() => el('[role="alert"]').textContent.includes("請先更新狀態"), "failed review");
    check(button().disabled && document.activeElement === el("#backup-refresh") && !el("svg[onload]"), "readback required");
    button().click();
    check(calls.length === 6 && !UI.$("dialog"), "never retry after error");
    fail = false;
    await draw();
    button().click();
    d.checks = [{id:"one",measurement:true,phase:"measuring",revision,created_at:1700024099}];
    UI.$('dialog [data-v="1"]').click();
    await waitFor(() => box.textContent.includes("作業進行中"), "confirmed once");
    const req = calls.at(-1);
    check(calls.length === 7 && req.method === "POST" && req.url === "/api/admin/projects/p1/backups/preflight", "dedicated route");
    check(req.body.source_pin === d.source_pin && req.body.revision === revision && req.body.deployment_id === scope.deployment_id &&
      req.body.request_id !== calls.at(-2).body.request_id &&
      Object.keys(req.body).sort().join() === "deployment_id,request_id,revision,source_pin", "exact confirmed payload");
    check(button().disabled, "no second job");
    Object.assign(d.checks[0],{phase:"measured",volumes:16,entries:22,logical_bytes:1024,stream_upper:8192,stable:true,finished_at:1700024100});
    await draw();
    check(!button().disabled && !el("[data-verify]") && box.textContent.includes("兩次列舉相符") &&
      box.textContent.includes("尚無通過還原驗證的備份"), "measurement never becomes backup");
    // Info: (20270102 - Luphia) FR-ENV-06 No authority, pricing or site changes are inferred from a large measurement.
    d.capacity_gib = 2;
    d.capacity_options = [{gib:6, memory_bytes:7247757312, issue:"MEMORY_LIMIT", message:"節點資源不足。"}];
    Object.assign(d.checks[0],{revision, same_deployment:true, logical_bytes:5819931302,stream_upper:5820081498,
      estimate:{objects:1389,encrypted_bytes:7768555104,read_twice_bytes:15537110208},required_gib:6});
    await draw();
    check(box.textContent.includes("目前上限 2 GiB") && box.textContent.includes("6.75 GiB 記憶體") &&
      box.textContent.includes("節點資源不足") && box.textContent.includes("15,537,110,208") &&
      !el("[data-verify]") && !el("#backup-create") && box.scrollWidth<=box.clientWidth+1, "capacity alone cannot authorize");
    d.capacity_gib=6;
    d.capacity_options[0].issue=null;
    await draw();
    check(box.textContent.includes("目前資源檢查通過") && box.textContent.includes("仍須核對儲存"), "resource vs permission");
    d.checks[0].same_deployment = false;
    await draw();
    check(box.textContent.includes("歷史量測") && !box.textContent.includes("目前資源檢查通過"), "no stale measurement");
    Object.assign(admin, {auth:"sts",ready:false,sts:"e".repeat(64),issue:"STORE_UNSET",limited:true,
      region:"ap-east-2",endpoint:"https://s3.ap-east-2.amazonaws.com",probe_spent:false});
    await VolumeBackups.admin(box);
    el("details").open=true;
    f=el("form");
    check(!el('[type="password"]') && f.elements.region.readOnly && f.elements.bucket.readOnly && f.elements.endpoint.readOnly,
      "STS role settings must come from control");
    check(box.textContent.includes(admin.sts) && box.scrollWidth<=box.clientWidth+1,"STS pin");
    f.elements.bucket.focus();
    check(document.activeElement===f.elements.bucket,"STS keyboard");
    el('[type="checkbox"]').checked=true;
    f.requestSubmit();
    await waitFor(()=>calls.at(-1).body.sts===admin.sts,"submit bound STS profile");
    check(Object.keys(calls.at(-1).body).sort().join()==="bucket,endpoint,offsite,region,sts","no credentials");
    Object.assign(admin,{probe_spent:true});
    await VolumeBackups.admin(box);
    check(!el("form") && box.textContent.includes("首次儲存測試已使用"),"one marker");
    document.body.textContent = "BACKUP_UI_OK";
  } catch (error) {
    document.body.textContent = "BACKUP_UI_FAILED " + error.message;
  }
}

const chrome = process.env.CHROME_BIN || (process.platform === "darwin"
  ? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" : "google-chrome");
const dir = mkdtempSync(join(tmpdir(), "caloud-backup-ui-"));
try {
  const html = readFileSync(new URL("../web/index.html", import.meta.url), "utf8")
    .replaceAll('"/assets/', '"' + new URL("../web/", import.meta.url).href)
    .replace("\nboot();", () => `\n(${verifyBackups})();`);
  const file = join(dir, "backups.html");
  for (const width of [360, 1440]) for (const theme of ["light","dark"]) {
    writeFileSync(file, html.replace("<html ", '<html data-viewport="' + width + '" data-theme="' + theme + '" '));
    const output = execFileSync(chrome, ["--headless", "--disable-background-networking",
      "--no-first-run", "--user-data-dir=" + dir, "--window-size=" + width + ",900",
      "--virtual-time-budget=2500","--dump-dom", pathToFileURL(file).href],
      {encoding:"utf8", timeout:30000, stdio:["ignore","pipe","pipe"]});
    assert.ok(output.includes("<body>BACKUP_UI_OK"), output.match(/BACKUP_UI_FAILED [^<]*/)?.[0] || output.slice(-250));
    console.log("Backup UI OK", width, theme);
  }
} finally {
  rmSync(dir, {recursive:true,force:true});
}
