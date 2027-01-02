// Info: (20261231 - Luphia) FR-ENV-06 管理員設定異地位置，專案只能排程、建立和重驗。
"use strict";
const VolumeBackups = (() => {
  const { $, esc, api, ts, busy, toast, confirmDialog, icon } = UI;
  const phases = { queued: "等待查核", capturing: "掃描並比對來源檔案", uploading: "加密上傳中", reading: "讀回遠端指定版本",
    measuring: "量測具名卷容量", measured: "容量預檢完成", restoring: "在空白空間還原並核對", verified: "檔案還原通過", failed: "驗證未通過" };
  const when = value => value ? esc(ts(value)) : "尚無紀錄";
  const message = (box, error) => {
    const field = $('[role="alert"]', box);
    if (field) field.textContent = error.message;
    else box.innerHTML = `<p class="c-field__error" role="alert">${esc(error.message)}</p>`;
  };
  const input = (name, label, value = "", secret = false, locked = false) => `
    <label class="c-field"><span class="c-field__label">${esc(label)}</span>
      <input class="c-input" name="${name}" type="${secret ? "password" : "text"}" required
        value="${esc(value)}" ${locked ? "readonly" : ""} autocapitalize="none" spellcheck="false"
        autocomplete="${secret ? "new-password" : "off"}" maxlength="256">
    </label>`;
  const roles = [["write", "新增物件"], ["read", "讀取指定版本"], ["retire", "清除到期版本"]];

  async function admin(box) {
    if (!box) return;
    const url = "/api/admin/backups";
    try {
      const d = await api(url);
      if (!box.isConnected) return;
      const locked = d.ready && d.can_rotate === false;
      // Info: (20270101 - Luphia) FR-ENV-06 角色只取自控制面，首次測試額度已扣時禁止再次送出。
      const sts = d.auth === "sts";
      const spent = d.probe_spent && !d.ready;
      const unavailable = d.admin_preflight || locked || spent || d.issue === "RECOVERY_KEY" || d.issue === "SCOPE_DENIED";
      box.innerHTML = `<p>${d.admin_preflight ? "異地備份尚未開放。可到「專案 → 設定 → 正式環境備份」單次預檢容量。" : d.ready ? `已確認版本讀回 · ${esc(d.bucket)}（${esc(d.region)}）` : esc(d.message)}</p>
        ${typeof d.recovery_loaded === "boolean" ? `<p class="u-small">復原鑰${d.recovery_loaded ? "已載入，還原能力仍須以驗證紀錄確認。" : "尚未載入，不影響容量預檢。"}</p>` : ""}
        ${sts ? `<p class="u-small">STS 短期角色 · 分開寫入、讀回及清理，存取前自動續期</p>
          <p class="u-small">政策摘要 <code class="c-code">${esc(d.sts)}</code></p>` : ""}
        ${spent ? '<p class="u-small" role="status">首次儲存測試已使用。請由平台核對原紀錄與費用，避免重複測試。</p>' : ""}
        ${locked ? '<p class="u-small">首次備份沿用已核准的目的地，不能輪替平台憑證。</p>' : ""}
        ${d.pending_cleanup ? `<p class="u-small" role="status">${Number(d.pending_cleanup)} 份封存等待清理，請核對儲存保留鎖及刪除權限。</p>` : ""}
        ${unavailable ? "" : `<details><summary>${d.ready ? "輪替儲存憑證" : "設定 S3 相容儲存"}</summary>
        <form class="l-stack" autocomplete="off">
          <p class="u-small u-muted">使用已啟用版本控管的私有儲存桶。權限限於 caloud/v1/，${sts ? "三個短期角色由控制面指定" : "三組帳號分開設定"}。儲存前會新增、讀回並刪除一個測試物件，可能產生費用。</p>
          ${input("endpoint", "HTTPS 端點（只填 https:// 與完整主機名）", d.endpoint, false, d.ready || sts)}
          <div class="l-grid">${input("region", "區域", d.region, false, d.ready || sts)}${input("bucket", "儲存桶", d.bucket, false, d.ready || sts)}</div>
          ${d.probe_spent === false && d.limited ? '<p class="u-small">確認後會使用唯一一次儲存測試額度，失敗時也會保留紀錄。</p>' : ""}
          ${sts ? "" : roles.map(([key, title]) => `<div class="l-grid">${input(key + "Id", title + " · 存取代號", "", true)}${input(key + "Secret", title + " · 密鑰", "", true)}</div>`).join("")}
          <label class="c-check"><input type="checkbox" required><span>已確認異地保存位置、復原鑰保管、費用與保留政策。</span></label>
          <div class="l-row"><button class="c-btn" type="submit">測試並儲存</button></div>
        </form></details>`}
        <span class="c-field__error" role="alert"></span>`;
      const f = $("form", box);
      if (!f) return;
      f.onsubmit = async e => {
        e.preventDefault();
        const btn = $("button", f);
        if (btn.disabled) return;
        const val = name => f.elements.namedItem(name).value.trim();
        const body = { endpoint: val("endpoint"), region: val("region"), bucket: val("bucket"), offsite: true };
        if (sts) body.sts = d.sts;
        else for (const [role] of roles) {
          body[role] = { access: val(role + "Id"), secret: val(role + "Secret") };
          f.elements.namedItem(role + "Id").value = "";
          f.elements.namedItem(role + "Secret").value = "";
        }
        try {
          await busy(btn, api(url, { method: "PUT", body }));
          toast("儲存測試通過，已更新目的地");
          await admin(box);
        } catch (err) {
          if (d.limited) {
            btn.disabled = true;
            await admin(box);
          }
          message(box, err);
        }
      };
    } catch (err) { message(box, err); }
  }

  // Info: (20270101 - Luphia) FR-ENV-06 畫面只呈現伺服器認定的部署，送出時不自行選擇節點或卷。
  function adminReview(d) {
    const a = d.admin_preflight;
    const wrap = (value, size) => [value.slice(0, size), value.slice(size)].map(esc).join("<wbr>");
    return confirmDialog({
      title: "確認本次容量預檢", tone: "primary", confirmText: "開始預檢",
      html: `<p>這次只統計 <strong>${Number(d.volume_count)} 個具名卷</strong> 的容量，不讀取檔案內容、不上傳，也不建立備份。</p>
        <p class="u-small">專案 <code class="c-code">${esc(a.project)}</code><br>
          正式環境 <code class="c-code">${esc(a.hostname)}</code><br>
          節點 <code class="c-code">${esc(a.node)}</code><br>部署時間 ${when(a.deployed_at)}</p>
        <p class="u-small">部署編號<br><code class="c-code">${esc(a.deployment_id)}</code></p>
        <p class="u-small">版本<br><code class="c-code">${wrap(d.revision, 20)}</code></p>
        <p class="u-small">來源指紋<br><code class="c-code">${wrap(d.source_pin, 32)}</code></p>`
    });
  }

  function project(box, id) {
    if (!box) return;
    const url = `/api/projects/${encodeURIComponent(id)}/backups`;
    let timer, generation = 0, writing = false;
    const refresh = async () => {
      if (!box.isConnected || writing) return;
      clearTimeout(timer);
      const seq = ++generation;
      const stale = $("#backup-admin-measure", box);
      if (stale) stale.disabled = true;
      try {
        const d = await api(url);
        if (!box.isConnected || seq !== generation) return;
        const latest = d.latest, current = d.checks[0], running = current && !current.finished_at;
        const limited = d.can_schedule === false;
        const review = d.admin_preflight;
        const valid = review?.ready === true && [review.project, review.hostname, review.node].every(v => typeof v === "string" && v.trim())
          && /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/.test(review.deployment_id)
          && Number.isInteger(review.deployed_at) && review.deployed_at > 0
          && /^[0-9a-f]{64}$/.test(d.source_pin) && /^[0-9a-f]{40}$/i.test(d.revision)
          && Number.isInteger(d.volume_count) && d.volume_count > 0 && d.volume_count <= 64;
        const verifiedChain = latest?.phase === "verified" && latest.checkpoint;
        const size = bytes => Number(bytes).toLocaleString("zh-TW") + " 位元組";
        const label = j => `${j.volumes} 個卷 · ${j.entries} 個項目 · ${(j.logical_bytes / 1048576).toFixed(1)} MiB`;
        // Info: (20270102 - Luphia) FR-ENV-06 只比較相符部署，保留舊預檢的原始結果。
        const capacity = [2, 6, 8].includes(d.capacity_gib) ? d.capacity_gib : 2;
        const sizing = j => {
          if (!j.measurement || !j.estimate || ![6,8].includes(j.required_gib)) return "";
          const need = j.required_gib;
          const hint = `<br>本次量測至少需要 ${need} GiB 規格。`;
          if (j.same_deployment !== true || j.revision !== d.revision || !j.stable) return hint + "請重新預檢。";
          const tier = Math.max(capacity, need);
          const option = d.capacity_options?.find(o => o.gib === tier);
          if (!option) return hint + "請重新核對站台與節點。";
          const policy = capacity < need
            ? `目前上限 ${capacity} GiB，需由平台管理員核對鏈備份政策與費用。`
            : `目前上限 ${capacity} GiB，仍須核對儲存與備份授權。`;
          const resource = option.issue ? esc(option.message || "請核對節點容量。") : "目前資源檢查通過。";
          return hint + policy + `<br>${tier} GiB 規格需預留 1 CPU 和 ${Number(option.memory_bytes)/1073741824} GiB 記憶體。${resource}`;
        };
        const summary = j => `<p class="u-small">${esc(phases[j.phase] || "查核中")}${j.origin ? " · 重新驗證" : ""} · ${when(j.created_at)}
          ${j.measurement && j.finished_at && j.same_deployment === false ? "<br>歷史量測，尚未確認適用目前部署。" : ""}
          ${j.message ? `<br>${esc(j.message)}` : ""}${j.entries ? `<br>${label(j)}` : ""}
          ${j.checkpoint && j.phase === "verified" ? `<br>雙節點一致 · 第 ${Number(j.checkpoint.height)} 塊 · 稽核 ${Number(j.checkpoint.audit_count)} 筆<br><code class="c-code">${esc(j.checkpoint.hash)}</code>` : ""}
          ${j.measurement && j.stream_upper ? `<br>邏輯容量 ${size(j.logical_bytes)}<br>串流上限 ${size(j.stream_upper)}<br>${j.stable ? "兩次列舉相符" : "來源仍在變動"}，尚未傳出檔案。` : ""}
          ${j.measurement && j.estimate ? `<br>依本次量測估算，最多 ${Number(j.estimate.objects)} 個物件<br>一份密文 ${size(j.estimate.encrypted_bytes)}<br>讀回兩次 ${size(j.estimate.read_twice_bytes)}` : ""}
          ${sizing(j)}
          ${!j.finished_at && j.bytes_done ? ` · 已傳輸 ${(j.bytes_done / 1048576).toFixed(1)} MiB` : ""}</p>`;
        const open = $("details", box)?.open;
        const focus = document.activeElement?.id;
        const previous = $("#backup-schedule", box);
        const draft = previous?.dataset.dirty ? { enabled: previous.elements.enabled.checked, hours: previous.elements.hours.value } : null;
        const points = (d.points || []).map(j => `<div class="l-row">
          <div class="l-spacer"><p class="u-small">資料時間 ${when(j.captured_at)} · ${esc(j.revision.slice(0, 12))}</p>
            <span class="u-small u-muted">${j.phase === "verified" ? "還原通過" : "待重新查核"} · ${when(j.finished_at)}</span></div>
          <button class="c-btn c-btn--sm" data-verify="${esc(j.origin || j.id)}" ${running || !j.can_verify ? "disabled" : ""}>重新驗證</button>
        </div>`).join("");
        const history = d.checks.slice(0, 10).map(j => `<div class="l-row">
          <div class="l-spacer">${summary(j)}<span class="u-small u-muted">${j.measurement ? "僅預檢" : "資料時間 " + when(j.captured_at)} · 版本 ${esc(j.revision.slice(0, 12))}${j.receipt ? " · 回執 " + esc(j.receipt.slice(0, 12)) : ""}</span></div>
        </div>`).join("");
        box.innerHTML = `<div role="status" aria-live="polite">
          <strong>${verifiedChain ? "最近通過的跨卷備份" : latest ? "最近通過的檔案備份" : "尚無通過還原驗證的備份"}</strong>
          ${latest ? `<p class="u-small">資料時間 ${when(latest.captured_at)}<br>還原完成 ${when(latest.finished_at)} · ${label(latest)}<br>${latest.same_deployment ? "部署設定相符，後續寫入仍需新備份。" : "歷史復原點，尚未確認涵蓋目前的部署設定。"}</p>` : ""}
          ${d.overdue ? '<p class="u-small">已有一個備份週期未取得新的驗證副本，請檢查最近作業。</p>' : ""}
          ${current && (current.id !== latest?.id || running) ? summary(current) : ""}
        </div>
        ${review && !latest ? "" : `<p class="u-small u-muted">${verifiedChain ? "已從還原副本比對雙節點區塊、24 個合約、30 筆部署收據、領獎及站台稽核。仍需另驗應用啟動及外部金鑰。" : "一般備份只比對具名卷檔案，未驗證資料庫交易、應用程式、外部金鑰或鏈上狀態。"}演練不覆寫原卷，也不會自動接管流量。</p>`}
        ${review ? `<div class="c-admin-zone">
          <div class="c-admin-zone__title">${icon("shield")}<span>平台管理員 · 容量預檢</span></div>
          <p id="backup-scope" class="u-small">${running ? "作業進行中，結果會自動更新。" : valid
            ? `本次只統計正式環境的 ${Number(d.volume_count)} 個具名卷。不會上傳檔案或開啟異地備份。`
            : esc(d.measure_message || "尚無可核對的部署，請更新狀態。")}</p>
          <div class="l-row"><button class="c-btn c-btn--primary" id="backup-admin-measure" aria-describedby="backup-scope" ${!valid || running ? "disabled" : ""}>單次預檢</button></div>
        </div>` : ""}
        ${d.can_measure ? '<p class="u-small">容量預檢只讀取檔案屬性，不會上傳檔案或建立復原點。</p>' : ""}
        ${!review && d.measure_message && d.message !== d.measure_message ? `<p class="u-small">${esc(d.measure_message)}</p>` : ""}
        ${review ? "" : d.issue === "SCOPE_DENIED" && d.can_measure ? '<p class="u-small">目前僅授權容量預檢，不能建立備份。</p>' :
          d.message ? `<p class="u-small">${esc(d.message)}</p>` : ""}
        ${limited && d.ready ? '<p class="u-small">限一次備份與一次重驗。失敗後請先核對作業紀錄。</p>' : ""}
        <div class="l-row">
          ${d.can_measure ? `<button class="c-btn${d.ready ? "" : " c-btn--primary"}" id="backup-measure" ${running ? "disabled" : ""}>預檢容量</button>` : ""}
          ${limited && !d.ready ? "" : `<button class="c-btn c-btn--primary" id="backup-create" ${!d.ready || running ? "disabled" : ""}>建立備份並驗證還原</button>`}
          <button class="c-btn" id="backup-refresh">更新狀態</button>
        </div>
        <span class="c-field__error" role="alert"></span>
        ${d.revision ? `<details ${open ? "open" : ""}><summary>${limited ? "作業紀錄" : "排程與紀錄"} · ${d.enabled ? `下次 ${when(d.next_at)}` : d.schedule_paused ? "既有排程已暫停" : "未啟用排程"}</summary>
          <div class="l-stack">
          ${d.source_pin && /^[0-9a-f]{64}$/.test(d.source_pin) ? `<p class="u-small">本次部署來源指紋<br><code>${d.source_pin.match(/.{16}/g).map(esc).join("<wbr>")}</code></p>` : ""}
          ${limited ? "" : `<form id="backup-schedule" class="l-row">
            <label class="c-check"><input id="backup-enabled" name="enabled" type="checkbox" ${d.enabled ? "checked" : ""}><span>啟用定期備份</span></label>
            <label class="c-field"><span class="c-field__label">間隔（小時）</span>
              <input id="backup-hours" class="c-input" name="hours" type="number" required min="1" max="24" step="1" value="${Number(d.interval_hours)}"></label>
            <button id="backup-save" type="submit" class="c-btn">儲存排程</button>
          </form>
          <p class="u-small u-muted">保留最近 7 份通過的備份。重驗沿用原資料時間。</p>`}
          ${points ? `<strong>保留的復原點</strong>${points}` : ""}
          <strong>最近作業</strong>${history || '<p class="u-small">尚無紀錄</p>'}</div>
        </details>` : ""}`;
        $("#backup-refresh", box).onclick = refresh;
        const mutate = async (btn, path, method, body) => {
          if (writing || !btn.isConnected || !box.isConnected || seq !== generation) return;
          writing = true;
          clearTimeout(timer);
          try {
            await busy(btn, api(path, { method, body }));
            if (method === "PUT" && $("#backup-schedule", box)) delete $("#backup-schedule", box).dataset.dirty;
            toast(method === "PUT" ? "已更新排程" : btn === adminMeasure ? "已送出容量預檢" : "已建立作業");
          } catch (err) {
            if (btn === adminMeasure) {
              btn.disabled = true;
              message(box, { message: err.message + " 請先更新狀態，查看作業是否已建立。" });
              $("#backup-refresh", box)?.focus();
            } else message(box, err);
            return;
          } finally { writing = false; }
          await refresh();
        };
        const adminMeasure = $("#backup-admin-measure", box);
        let reviewing = false;
        if (adminMeasure) adminMeasure.onclick = async () => {
          if (!valid || running || reviewing || writing || seq !== generation) return;
          reviewing = true;
          try {
            if (!await adminReview(d)) return;
            await mutate(adminMeasure, `/api/admin/projects/${encodeURIComponent(id)}/backups/preflight`, "POST",
              { request_id: crypto.randomUUID(), deployment_id: review.deployment_id, revision: d.revision, source_pin: d.source_pin });
          } finally { reviewing = false; }
        };
        const measure = $("#backup-measure", box);
        if (measure) measure.onclick = () => mutate(measure, url + "/preflight", "POST",
          {request_id: crypto.randomUUID(), revision: d.revision});
        const create = $("#backup-create", box);
        if (create) create.onclick = async e => {
          const btn = e.currentTarget;
          if (!await confirmDialog({ title: "建立異地備份", body: `將加密保存版本 ${d.revision.slice(0, 12)} 的 ${Number(d.volume_count)} 個卷，並從異地讀回驗證。${latest ? `前次通過的資料為 ${(latest.logical_bytes/1048576).toFixed(1)} MiB。` : ""}本輪邏輯資料上限為 ${capacity} GiB，實際傳輸量依內容而異，可能產生儲存與流量費用。${limited ? "本次會使用唯一的擷取名額。" : ""}`, tone: "primary", confirmText: "建立並驗證" })) return;
          await mutate(btn, url + "/checks", "POST", { request_id: crypto.randomUUID(), revision: d.revision });
        };
        box.querySelectorAll("[data-verify]").forEach(btn => {
          btn.onclick = async () => {
            if (!await confirmDialog({ title: "重新驗證還原", body: "將從異地讀回這份備份，可能產生傳輸費用。資料時間維持不變。", tone: "primary", confirmText: "重新驗證" })) return;
            await mutate(btn, `${url}/checks/${encodeURIComponent(btn.dataset.verify)}/verify`, "POST", { request_id: crypto.randomUUID() });
          };
        });
        const form = $("#backup-schedule", box);
        if (form) {
          form.oninput = () => { form.dataset.dirty = "1"; };
          if (draft) {
            form.elements.enabled.checked = draft.enabled;
            form.elements.hours.value = draft.hours;
            form.dataset.dirty = "1";
          }
          form.onsubmit = e => {
            e.preventDefault();
            mutate($("button", form), url, "PUT", { enabled: form.elements.enabled.checked, interval_hours: Number(form.elements.hours.value) });
          };
        }
        if (focus?.startsWith("backup-")) box.querySelector("#" + CSS.escape(focus))?.focus({preventScroll:true});
        if (running) timer = setTimeout(refresh, 5000);
      } catch (err) {
        message(box, err);
        if (!$("#backup-refresh", box)) {
          box.insertAdjacentHTML("beforeend", '<div><button class="c-btn" id="backup-refresh">重新讀取</button></div>');
          $("#backup-refresh", box).onclick = refresh;
        }
      }
    };
    refresh();
  }
  return { project, admin };
})();
