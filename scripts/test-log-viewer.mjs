// Info: (20261225 - Luphia) FR-UI-20 直接使用正式頁面與樣式，離線替換登入啟動點。
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import assert from "node:assert/strict";

function verifyViewer() {
  const check = (condition, name) => { if (!condition) throw Error(name); };
  try {
    const root = document.createElement("div");
    document.body.replaceChildren(root);
    const viewer = mountLogView(root, { stream: true, title: "測試" });
    const rows = Array.from({ length: 180 }, (_, id) => ({
      id, stage: id % 2 ? "test" : "build", at: 1700000000000 + id,
      line: (id % 3 ? "INFO" : "ERROR") + " row-" + id + " " + "output ".repeat(25),
    }));
    const control = name => $(`[data-lv="${name}"]`, root);
    const click = name => control(name).click();
    const sc = $("[data-lines]", root);
    const first = () => Array.from(sc.children).find(el => el.getBoundingClientRect().bottom > sc.getBoundingClientRect().top + 1);
    viewer.update(rows);
    sc.scrollTop = Math.floor(sc.scrollHeight / 3);
    sc.dispatchEvent(new Event("scroll"));
    const anchor = first();
    check(anchor && anchor !== sc.firstChild, "fixture");
    for (const op of ["wide", "larger", "reset", "wide"]) {
      click(op);
      check(first() === anchor, "anchor " + op);
    }
    check(!$(".c-logview", root).matches(":modal"), "collapse");
    // Info: (20261225 - Luphia) FR-UI-20 接近底部時展開、縮放和收合，包含重排後的延遲 scroll 事件。
    const scroll = top => { sc.scrollTop = top; sc.dispatchEvent(new Event("scroll")); };
    scroll(sc.scrollHeight - sc.clientHeight - 40);
    const before = sc.scrollTop;
    const near = first();
    for (const op of ["wide", "smaller", "reset", "wide"]) {
      click(op);
      if (op === "smaller") viewer.update([...rows, { ...rows[0], id: 180, line: "buffered" }]);
      sc.dispatchEvent(new Event("scroll"));
    }
    check(!sc.textContent.includes("buffered"), "buffer during reflow");
    check(Math.abs(sc.scrollTop - before) <= 1 && first() === near, "near bottom");
    click("wide");
    scroll(sc.scrollHeight / 2);
    const moved = first();
    click("wide");
    check(first() === moved, "new reading position");
    click("bottom");
    click("wrap");
    sc.scrollLeft = sc.scrollWidth;
    const left = sc.scrollLeft;
    for (const op of ["wide","smaller","reset","wide"]) click(op);
    check(left > 0 && Math.abs(sc.scrollLeft - left) <= 1 && atLogEnd(sc), "horizontal follow");
    click("wrap");
    click("live");
    viewer.update([...rows, { ...rows[0], id: 181, line: "ERROR extra" }]);
    check(!sc.textContent.includes("extra"), "pause");
    click("live");
    check(sc.children.length === 181 && sc.textContent.includes("extra"), "resume");
    viewer.setScope("test");
    $('[data-v="error"]', root).click();
    check(sc.children.length === 30, "scope and severity");
    control("q").value = "row-123 ";
    control("q").dispatchEvent(new Event("input", { bubbles: true }));
    click("only");
    check(sc.children.length === 1 && $("mark", sc).textContent === "row-123", "search");
    viewer.stop();
    // Info: (20261225 - Luphia) FR-UI-21 驗證限額、草稿、預覽與資料更新，不連線部署。
    root.className = "c-ops l-stack";
    root.replaceChildren();
    const commit = "a".repeat(40);
    const services = [{ service:"db", memory_mb:3072, cpus:0.5 }, { service:"inference", memory_mb:12288, cpus:2 }];
    const limits = { services, total_memory_mb:15360, memory_mb:15872, total_cpus:2.5, cpus:3 };
    const sample = { service:"inference", current:"healthy", recent_count:24, recent_peak:90, memory:15, cpu:1 };
    pj.id = "fixture";
    pj.data = { limits, operations:{ live:commit }, deployment:{ running_commit:commit, status:"running" } };
    pj.hours = 24;
    pj.monitor = { at:Date.now()/1000, live:commit, hours:24, matrix:[sample], summary:{requests:400,p95:5001} };
    const draw = () => ServiceOps.parameters(pj.id,root);
    const act = key => $("[data-" + key + "]",root).click();
    const pick = key => $('[data-pick="' + key + '"]',root).click();
    const input = () => $("input",root);
    const change = n => { input().value = n; input().dispatchEvent(new Event("input")); };
    draw();
    check('正常' === $('[data-pick="inference"] .c-badge',root).textContent, "service health");
    pick("inference");
    check(root.textContent.includes("效能待診斷") && root.textContent.includes("可再增加 512 MiB"), "headroom");
    check($("[data-apply]",root).hidden && root.textContent.includes("配額不足"), "over cap");
    act("edit");
    const field = input();
    check(document.activeElement === field, "focus");
    change(16384);
    check($("[data-trial]",root).disabled, "reject over cap");
    change(12800);
    sample.memory = 22;
    draw();
    check(input() === field && document.activeElement === field && root.textContent.includes("22%"), "live while editing");
    pick("db");
    change(3000);
    pick("inference");
    check(input().value === "12800" && root.textContent.includes("待試驗差異 · 2"), "drafts");
    act("trial");
    check($("dialog:modal").textContent.includes("首次建立"), "first staging");
    $('dialog [data-v="0"]').click();
    pj.data.staging = { status:"running", running_commit:commit };
    draw();
    act("trial");
    check($("dialog:modal").textContent.includes("中斷"), "existing staging");
    $('dialog [data-v="0"]').click();
    pj.data.deployment.running_commit = "b".repeat(40);
    draw();
    check($("[data-trial]",root).disabled, "reject stale draft");
    act("undo");
    pj.data.deployment.running_commit = commit;
    limits.memory_mb = 18432;
    draw();
    act("apply");
    check(input().value === "13824", "apply within quota");
    sample.recent_count = 23;
    draw();
    check($("[data-apply]",root).hidden, "insufficient samples");
    check(root.scrollWidth <= root.clientWidth + 1, "responsive width");
    // Info: (20270101 - Luphia) FR-OPS-39、FR-ENV-21 顯存快照只在監控頁，刷新時保留區間按鈕焦點。
    root.replaceChildren();
    const gpu = {index:0,used_mib:48096,total_mib:49140,reserved_mib:40960,utilization_pct:100};
    pj.monitor.gpu_memory=[gpu];
    drawMonitor(pj.id,root);
    check(root.textContent.includes("剩餘 1,044 MiB") && $(".c-tile--warning",root),"gpu headroom");
    check(root.textContent.includes("本環境預留 40,960 MiB") && !healthCard(false).includes("顯存"),"gpu budget");
    check(root.scrollWidth <= root.clientWidth + 1,"gpu width");
    const selected = $('#op-range [aria-pressed="true"]');
    selected.focus();
    gpu.reserved_mib=49152;
    drawMonitor(pj.id,root);
    check(document.activeElement===selected && !$(".c-tile--warning",root),"gpu refresh focus");
    gpu.used_mib=null;
    drawMonitor(pj.id,root);
    check(root.textContent.includes("剩餘 未知"),"legacy runner");
    delete pj.monitor.gpu_memory;
    drawMonitor(pj.id,root);
    check(!$(".c-tile",root),"no assigned card");
    // Info: (20261226 - Luphia) FR-CI-10 首次部署只有一個待處理項目，舊報告不可放行。
    state.me={account:"fixture"};
    root.innerHTML='<nav class="c-project-menu" id="pj-tabs"></nav><div id="op-map"></div><div id="op-issues"></div><div id="pj-tab"></div>';
    const a={id:"a",commit,result:{verify_revision:1,findings:[]}};
    pj.monitor=null;
    pj.runs=[{id:"v",status:"passed",commit,stages:{test:"skipped"}}];
    pj.data={project:{status:"confirmed"},analysis:a,confirmed:a,verification:{verified:true},operations:{health:"none",release:pj.runs[0]}};
    const drawRelease=()=>{
      ServiceOps.menu(pj.id);
      ServiceOps.overview();
      ServiceOps.issues(pj.id,$("#pj-tab"));
    };
    drawRelease();
    check($("#op-issues").textContent.includes("待處理 · 1") && $("#pj-tabs a:nth-child(2)").ariaLabel.includes("1"),"pending count");
    check($("#pj-tab").textContent.includes("未執行專案測試") && $("[data-redeploy]"),"first release");
    $("#pj-tabs a").focus();
    document.activeElement.dispatchEvent(new KeyboardEvent("keydown",{key:"ArrowRight",bubbles:true}));
    check(document.activeElement===$("#pj-tabs a:nth-child(2)"),"keyboard navigation");
    pj.data.verification.verified=false;
    drawRelease();
    check(!projectState().waiting && $("[data-verify-only]"),"invalidate old verification");
    // Info: (20261226 - Luphia) FR-CI-11 待處理頁無工具列，動作仍送到共用處理函式。
    const calls=[];
    const original=projectAction;
    projectAction=(id,b,act)=>calls.push([id,act].join("/"));
    $("[data-verify-only]").click();
    check(releaseState().steps[4].word==="略過","skipped is not success");
    Object.assign(pj.runs[0],{status:"failed",stage:"start",stages:{start:"failed",test:"failed",smoke:"skipped"},issue:{id:"v",count:1,first:1,last:2,rule:"release/failed",causes:[{stage:"start",title:"migration",rule:"release/failed"},{stage:"test",title:"chromium",rule:"test/browser"}]}});
    drawRelease();
    check(releaseState().steps.slice(3,6).map(x=>x.word).join()==="失敗,失敗,略過","two failed stages");
    check($("#pj-tab").textContent.includes("migration") && $("#pj-tab").textContent.includes("chromium"),"all causes");
    $("[data-verify-only]").click();
    pj.data.operations.release=null;
    delete a.result.verify_revision;
    drawRelease();
    check($("[data-reanalyze]") && !$("[data-redeploy]"),"legacy analysis");
    $("[data-reanalyze]").click();
    projectAction=original;
    check(calls.join()==="fixture/verify,fixture/verify,fixture/reanalyze","shared project actions");
    document.body.textContent = "LOG_VIEWER_OK";
  } catch (error) {
    document.body.textContent = "LOG_VIEWER_FAILED " + error.message;
  }
}

const chrome = process.env.CHROME_BIN || (process.platform === "darwin"
  ? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" : "google-chrome");
const dir = mkdtempSync(join(tmpdir(), "caloud-log-test-"));
try {
  const html = readFileSync(new URL("../web/index.html", import.meta.url), "utf8")
    .replaceAll('"/assets/', '"' + new URL("../web/", import.meta.url).href)
    .replace("\nboot();", () => `\n(${verifyViewer})();`);
  const file = join(dir, "viewer.html");

  for (const width of [360, 1440]) for (const theme of ["light","dark"]) {
    writeFileSync(file, html.replace("<html ", '<html data-theme="' + theme + '" '));
    const output = execFileSync(chrome, ["--headless", "--disable-background-networking",
      "--no-first-run", "--user-data-dir=" + dir, "--window-size=" + width + ",900",
      "--dump-dom", pathToFileURL(file).href], { encoding: "utf8", timeout: 30000, stdio: ["ignore", "pipe", "pipe"] });
    assert.ok(output.includes("<body>LOG_VIEWER_OK"), output.match(/LOG_VIEWER_FAILED [^<]*/)?.[0] || output.slice(-330));
    console.log("Log Viewer & Parameters OK", width, theme);
  }
} finally {
  rmSync(dir, { recursive: true, force: true });
}
