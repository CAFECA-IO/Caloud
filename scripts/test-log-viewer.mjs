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
    click("bottom");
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
  writeFileSync(file, html);
  for (const width of [360, 1440]) {
    const output = execFileSync(chrome, ["--headless", "--disable-background-networking",
      "--no-first-run", "--user-data-dir=" + dir, "--window-size=" + width + ",900",
      "--dump-dom", pathToFileURL(file).href], { encoding: "utf8", timeout: 30000, stdio: ["ignore", "pipe", "pipe"] });
    assert.ok(output.includes("<body>LOG_VIEWER_OK"), output.match(/LOG_VIEWER_FAILED [^<]*/)?.[0] || output.slice(-330));
    console.log("Log Viewer OK", width);
  }
} finally {
  rmSync(dir, { recursive: true, force: true });
}
