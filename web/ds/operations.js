// Info: (20261225 - Luphia) FR-UI-19 專案維運。保留同專案選取，切換專案即清除。
"use strict";
const ServiceOps=(()=>{
 let local;
 function reset(){local={drafts:new Map(),scope:0,filter:0,pin:null,tool:0,stages:new Map(),expanded:false,period:false};}
 reset();
 const button=(label,attrs,primary=false)=>`<button type="button" class="c-btn c-btn--sm${primary?" c-btn--primary":""}" ${attrs}>${label}</button>`;
 const link=(tab,label,attrs="")=>`<a href="#projects/${esc(pj.id)}/${tab}" ${attrs}>${label}</a>`;
 const path=()=>"/api/projects/"+encodeURIComponent(pj.id);
 const marks={healthy:"✓",degraded:"!",down:"×",unknown:"?"};
 const tones={healthy:"success",degraded:"warning",down:"danger",unknown:""};
 const fresh=()=>!pj.failed&&!pj.sampleError&&pj.monitor?.at>Date.now()/1000-90&&pj.monitor.live===pj.data.operations?.live&&pj.data.deployment?.status==="running";
 const rows=()=>pj.monitor?.matrix||[];
 function history(m){
  if(!m?.history)return "";
  return `<div class="c-mini-history" aria-label="近 24 小時">${m.history.map((s,i)=>`<span data-s="${s}" title="${24-i} 至 ${23-i} 小時前 · ${healthNames[s]}">${s==="down"?"×":s==="degraded"?"!":""}</span>`).join("")}</div>${m.last_incident?"<small>最近異常 "+relTime(m.last_incident)+"</small>":""}`;
 }
 function initialStage(r){
  if(!r)return "";
  return local.stages.get(r.id)??(fault(r)&&r.stage!=null?String(groupOf(r.stage,r.deploy)):"");
 }
 function saveStage(id,value){if(id)local.stages.set(id,value)}

 const name=x=>x.service??"服務入口";
 const current=x=>fresh()?x.current:"unknown";
 const fault=r=>["failure","failed","error"].includes(r?.status);
 function segments(names,key,index){
  return `<div class="c-segmented">${names.map((n,i)=>`<button class="c-segmented__item${i===index?" is-active":""}" aria-pressed="${i===index}" data-${key}="${i}">${esc(n)}</button>`).join("")}</div>`;
 }
 function recommendations(){
  if(!fresh())return [];
  return rows().filter(x=>x.service&&x.current!=="unknown"&&x.recent_count>=24&&x.recent_peak>=90&&pj.data.limits?.services?.some(y=>y.service===x.service));
 }
 const slowEntry=()=>fresh()&&pj.monitor.summary?.requests>0&&pj.monitor.summary.p95>5000;
 function findings(){
  const h=healthKey(pj.data.operations),r=pj.data.operations?.release,m=pj.monitor,items=[];
  const problem=rows().filter(x=>x.service&&["down","degraded"].includes(current(x)));
  const add=(type,key,tone,title,body,actions)=>items.push({type,key,tone,title,body,actions});
  for(const x of problem.sort((a,b)=>Number(b.current==="down")-Number(a.current==="down"))){
   const first=x.transitions?.at(-1)?.at;
   const clue=[x.reason,first?"本時段首次 "+opDate(first):"",x.last?"最近 "+opDate(x.last):"",x.memory!=null?"記憶體 "+opsPct(x.memory):""].filter(Boolean);
   add(1,["live",m.live,x.service,x.reason].join("."),x.current==="down"?"danger":"warning",name(x)+" · "+healthNames[x.current],clue.join(" · "),
    link("logs","服務 log",`data-service-log="${esc(x.service)}"`)+"　"+opsLink("monitor","資源趨勢")+(recommendations().includes(x)?"　"+opsLink("parameters","調整記憶體"):""));
  }
  if((["down","degraded","unknown"].includes(h)&&(!problem.length||rows()[0]?.current!=="healthy"))||pj.sampleError){
   const stats=m?.summary||{};
   const facts=rows()[0]?.reason;
   const metrics=stats.requests?`${pj.hours} 小時 · P95 上界 ${stats.p95>5000?">5 s":stats.p95+" ms"} · 5xx ${opsPct(stats.error_rate)}`:"此範圍無入口流量樣本";
   add(1,"live-"+h,h==="down"?"danger":"warning",pj.sampleError?"監控讀取失敗":"正式服務 · "+healthNames[h],!fresh()?"檢查節點連線與最新探測時間。":(facts||"請確認入口探測")+"。"+metrics,
    opsLink("monitor","監控趨勢")+"　"+link("logs","即時 log",problem.length?`data-service-log="${esc(problem[0].service)}"`:""));
  }
  if(slowEntry()&&h==="healthy")add(1,"slow-"+m.live,"warning","入口回應緩慢",`近 ${m.hours} 小時 · ${m.summary.requests} 次 HTTP 請求 · P95 回應標頭超過 5 秒`,opsLink("monitor","監控趨勢")+"　"+opsLink("parameters","資源與診斷"));
  if(m?.recovery?.state==="failed")add(1,"repair-"+m.recovery.attempted,"danger","單次復原未成功","請檢查退出紀錄與依賴。已停止重試。",opsLink("logs","查看紀錄"));
  if(fault(r)||r?.eta?.delayed||r?.issue){
   const i=r.issue,reason=i?.rule==="infra/network_pool_overlap"?"Docker 網段重疊，請檢查 Runner 可用網段":i?.rule||(r.deploy?pj.deps:pj.runs).find(x=>x.id===r.id)?.error;
   add(2,"run-"+(i?.rule||r.id)+r.commit,activeRun(r)?"warning":"danger",short(r.commit)+" · "+runLabel(r),[reason||"查閱該次發布階段與輸出",i?`累計 ${i.count} 次 · 首次 ${opDate(i.first)} · 最近 ${opDate(i.last)}`:""].filter(Boolean).join(" · "),runLink(i||r,i||fault(r)?"查看失敗步驟":"查看發布階段")+(i?"　"+opsLink("verifications/"+i.id,"異常報告"):""));
  }
  // Info: (20261226 - Luphia) FR-CI-10 待處理、概況及選單共用同一份發布事項。
  const s=projectState(),d=s.d,missing=missingVars(pj.vars);
  const todo=(key,title,body,actions,tone="warning")=>add(2,key,tone,title,body,actions);
  if(d?.status==="paused")todo("paused","專案已暫停",d.error||"恢復後才能部署。",button("恢復專案","data-resume"));
  if(s.p.status!=="analyzing"){
   if(s.legacy||s.p.status==="error")todo("analysis","請重新解析儲存庫",s.p.error||"舊版可能漏讀驗證設定，重新解析後才能發布。",button("重新解析","data-reanalyze"));
   else if(!s.ready)todo("config","確認解析結果",s.a?.result?.errors?.[0]||"檢查服務、驗證計畫及設定差異。",opsLink("settings","檢查設定"));
   else if(!s.running&&!s.deploying&&!s.paused&&!missing.length&&!fault(r)&&!r?.issue){
    if(s.waiting)todo("deploy-"+s.next,short(s.next)+(s.first?" · 等待首次部署":" · 尚未部署"),s.waiting.deploy_note||runLabel(s.waiting)+"。手動驗證不會自動上線。",button(s.first?"首次部署":"部署新版","data-redeploy",true));
    else if(s.first)todo("first","尚未首次部署","可先單獨驗證，或授權通過後部署。",button("僅驗證","data-verify-only")+" "+button("驗證並部署","data-redeploy",true));
   }
  }
  if(missing.length)todo("missing",missing.length+" 個必填變數未設定",missing.slice(0,6).map(x=>x.name).join("、"),opsLink("vars","環境變數"));
  volumeFixes().forEach((f,i)=>todo("volume-"+f.volume.service+f.volume.target,f.volume.service+" · "+f.volume.target+" 有資料遺失風險",f.message,button("加上 volume…","data-vfix="+i),"danger"));
  if(d&&!d.in_progress&&!s.paused){
   const odd=(d.services||[]).filter(x=>x.commit&&d.running_commit&&!d.running_commit.startsWith(x.commit)&&!d.error);
   if(d.vars_pending||odd.length)todo("redeploy",odd.length?"容器版本與線上版本不同":"環境變數已變更",odd.map(x=>x.name+" · "+short(x.commit)).join("、")||"重新部署後生效。",button("重新部署","data-redeploy"));
  }
  return items.sort((a,b)=>a.type-b.type||Number(b.tone==="danger")-Number(a.tone==="danger"));
 }
 function menu(id){
  const health=healthKey(pj.data.operations),r=pj.data.operations?.release;
  const active=({monitor:"",logs:"events",history:"events",settings:"parameters",vars:"parameters"})[projectTab()]??projectTab();
  const counts=["",findings().length,"",recommendations().length,r?runLabel(r):""];
  const el=$("#pj-tabs");
  const html=PROJECT_TABS.map(([key,label],i)=>{
   const tone=i===4?(fault(r)?"danger":activeRun(r)?"accent":r?.status==="success"||r?.status==="passed"?"success":""):i===1&&health==="down"?"danger":"warning";
   const count=counts[i];
   const counter=count?`<span class="c-badge${tone?" c-badge--"+tone:""}">${i===4?`<span data-long>${esc(count)}</span><span data-short>${fault(r)?"×":activeRun(r)?"…":tone==="success"?"✓":"–"}</span>`:count}</span>`:"";
   return `<a href="#projects/${esc(id)}${key?"/"+key:""}" aria-label="${label} ${esc(count||"")}" ${key===active?'aria-current="page"':""}>${icon(["home","info","clock","cpu","upload"][i])}<span data-long>${label}</span><span data-short>${["概況","待處理","紀錄","參數","發布"][i]}</span>${counter}</a>`
  }).join("");
  const focused=el.contains(document.activeElement)?document.activeElement.href:null;
  if(setChangedHtml(el,html)&&focused)Array.from(el.children).find(a=>a.href===focused)?.focus({preventScroll:true});
 }
 function interval(start,end){
  const fmt=t=>new Date(t*1000).toLocaleString("sv-SE",{timeZone:"Asia/Taipei",month:"2-digit",day:"2-digit",hour:"2-digit",minute:"2-digit",second:end-start<3600?"2-digit":undefined,hour12:false}).replace("-","/");
  const a=fmt(start),b=fmt(end);
  return a+" – "+(a.slice(0,5)===b.slice(0,5)?b.slice(6):b)+" · UTC+8";
 }
 function point(i,j){
  const m=pj.monitor,x=rows()[i],span=m.hours*150,start=m.window_start+j*span;
  return {service:x.service,title:name(x),start,end:start+span,time:interval(start,start+span),cell:x.cells[j],i,j};
 }
 function showSelection(area){
  const pin=local.pin;
  const panel=$("[data-selection]",area);
  if(!pin){setChangedHtml(panel,"");return}
  const c=pin.cell;
  setChangedHtml(panel,`<div class="l-row"><div><strong>${esc(pin.title)} · ${healthNames[c.health]}</strong><p>${esc(pin.time)} · ${c.samples} 筆 · 覆蓋 ${c.coverage}%</p><small>${esc(c.reason)}${c.first?" · 首次 "+opDate(c.first)+" · 最近 "+opDate(c.last):""}${c.mixed?" · 跨版本":c.revision?" · "+esc(short(c.revision)):""}</small></div><span class="l-spacer"></span>${link("events","查看該時段","data-period")}${button("取消選取","data-clear")}</div>`);
 }
 function map(area){
  const m=pj.monitor;
  if(!area.firstChild){
   area.innerHTML=card("服務健康",`<div class="c-service-map"><div data-grid></div><div data-expand-rows></div><small>入口檢查 HTTP 可達性 · 微服務檢查程序與容器 · 業務功能未驗證</small><div class="l-row">${Object.keys(marks).map(k=>opsBadge(tones[k],marks[k]+" "+healthNames[k])).join("")}<small data-span></small></div><div data-selection aria-live="polite"></div><div data-tip hidden aria-hidden="true"></div></div><details><summary>健康判定與鍵盤操作</summary><p>入口檢查 HTTP 可達性。程序及容器健康狀態不保證業務成功。每格取最差狀態，無異常且覆蓋不足 80% 標為未知。方向鍵移動，Enter 固定，Esc 離開。</p></details>`,`<div id="map-hours"></div>`);
   area.onclick=e=>{
    const b=e.target.closest("button");if(!b)return;
    if(b.hasAttribute("data-range")){
     const h=[1,24,168][+b.dataset.range];if(h===pj.hours)return;
     pj.hours=h;local.pin=null;local.period=false;refreshProject(pj.id,"");return;
    }
    if(b.hasAttribute("data-clear")){
     const last=$('[aria-pressed=true][data-slot]',area);local.pin=null;local.period=false;
     last?.setAttribute("aria-pressed","false");last?.focus({preventScroll:true});showSelection(area);preview(area,null);return;
    }
    if(b.hasAttribute("data-more")){local.expanded=!local.expanded;map(area);return}
    if(!b.dataset.slot)return;
    const [i,j]=b.dataset.slot.split(":").map(Number);
    local.pin=point(i,j);
    $$("[data-slot]",area).forEach(x=>{x.setAttribute("aria-pressed",x===b);x.tabIndex=x===b?0:-1});
    showSelection(area);preview(area,b);
   };
   area.onpointerover=e=>{if(e.target.dataset.slot)preview(area,e.target)};
   area.onpointerout=e=>{if(e.pointerType!=="touch"&&e.target.dataset.slot)preview(area,null)};
   area.addEventListener("focusin",e=>{if(e.target.dataset.slot)preview(area,e.target)});
   area.addEventListener("focusout",e=>{if(e.target.dataset.slot)preview(area,null)});
   area.onkeydown=e=>{
    if(!e.target.dataset.slot)return;
    const [i,j]=e.target.dataset.slot.split(":").map(Number);
    const xy={ArrowUp:[i-1,j],ArrowDown:[i+1,j],ArrowLeft:[i,j-1],ArrowRight:[i,j+1],Home:[i,0],End:[i,23]}[e.key];
    if(xy){e.preventDefault();if(xy[0]!==i)while($('[data-slot="'+xy.join(":")+'"]',area)?.closest("[data-service]").hidden)xy[0]+=Math.sign(xy[0]-i);$('[data-slot="'+xy.join(":")+'"]',area)?.focus()}
    if(e.key==="Escape")$("#pj-tabs [aria-current]").focus();
   };
  }
  setChangedHtml($("#map-hours"),segments(["1 小時","24 小時","7 天"],"range",[1,24,168].indexOf(pj.hours)));
  const grid=$("[data-grid]",area);
  $("[data-span]",area).textContent="每格 "+({1:"2 分 30 秒",24:"1 小時",168:"7 小時"})[pj.hours]+" · 取最差狀態";
  if(!rows().length){
   setChangedHtml($("[data-expand-rows]",area),"");grid.shape=null;grid.textContent=pj.sampleError?"監控讀取失敗，稍後重試。":"尚無此時段的服務樣本。";
   showSelection(area);preview(area,null);return;
  }
  const shape=JSON.stringify(rows().map(x=>x.service));
  if(grid.shape!==shape){
   grid.shape=shape;
   grid.innerHTML=`<div data-service="axis"><small>服務</small><small>目前</small><small data-axis></small><small>CPU 核</small><small>記憶體</small></div>`+rows().map((x,i)=>`<div data-service><code>${esc(name(x))}</code><div></div><div data-track>${x.cells.map((_,j)=>`<button data-slot="${i}:${j}" tabindex="-1"></button>`).join("")}</div><code></code><code></code></div>`).join("");
  }
  setChangedHtml($("[data-axis]",grid),[0,6,12,18,24].map(j=>`<span>${j===24?"現在":interval(m.window_start+j*m.hours*150,m.window_start+(j+1)*m.hours*150).slice(m.hours===168?0:6,m.hours===168?5:11)}</span>`).join(""));
  let pinned,hidden=0,normal=0;
  const times=rows()[0].cells.map((_,j)=>point(0,j));
  rows().forEach((x,i)=>{
   const row=grid.children[i+1],s=current(x);
   row.hidden=i>0&&s==="healthy"&&++normal>6&&!local.expanded&&local.pin?.service!==x.service&&!row.contains(document.activeElement);
   if(row.hidden)hidden++;
   setChangedHtml(row.children[1],opsBadge(tones[s],marks[s]+" "+healthNames[s]));
   setChangedHtml(row.children[3],fresh()&&x.cpu!=null?(x.cpu/100).toFixed(2):"—");
   setChangedHtml(row.children[4],fresh()?opsPct(x.memory):"—");
   x.cells.forEach((c,j)=>{
    const b=row.children[2].children[j],pt=times[j];
    const match=local.pin&&x.service===local.pin.service&&pt.start<=(local.pin.start+local.pin.end)/2&&pt.end>(local.pin.start+local.pin.end)/2;
    if(match)pinned=b;
    b.setAttribute("aria-pressed",!!match);b.dataset.s=c.health;
    b.setAttribute("aria-label",name(x)+" "+pt.time+" "+healthNames[c.health]);
    const mark=c.health==="healthy"?"":marks[c.health];if(b.textContent!==mark)b.textContent=mark;
   })
  });
  setChangedHtml($("[data-expand-rows]",area),normal>6?button(local.expanded?"收合正常服務":"另外 "+hidden+" 個正常服務","data-more"):"");
  const target=pinned||$('[data-slot="0:23"]',grid);
  $$("[data-slot]",grid).forEach(b=>b.tabIndex=b===target?0:-1);
  showSelection(area);preview(area,$("[data-preview]",area));
 }
 function preview(area,b){
  const map=$(".c-service-map",area),tip=$("[data-tip]",area);
  $$("[data-preview],[data-lit],[data-col]",area).forEach(x=>{delete x.dataset.preview;delete x.dataset.lit;delete x.dataset.col});
  const cur=b||$('[data-slot][aria-pressed=true]',area);
  tip.hidden=!b;
  if(!cur)return;
  const [i,j]=cur.dataset.slot.split(":").map(Number);
  cur.closest("[data-service]").dataset.lit="";
  $$("[data-track] button:nth-child("+(j+1)+")",area).forEach(x=>x.dataset.col="");
  if(!b)return;
  b.dataset.preview="";
  const pt=point(i,j);
  tip.innerHTML=`<div><strong>${esc(pt.title)}</strong><span>${marks[pt.cell.health]} ${healthNames[pt.cell.health]}</span></div>${pt.time}`;
  const bounds=map.getBoundingClientRect(),r=b.getBoundingClientRect(),center=r.left+r.width/2-bounds.left;
  const left=Math.max(4,Math.min(center-tip.offsetWidth/2,map.clientWidth-tip.offsetWidth-4));
  const below=r.top<tip.offsetHeight+85;
  tip.toggleAttribute("data-below",below);
  tip.style.left=left+"px";tip.style.top=((below?r.bottom+9:r.top-tip.offsetHeight-9)-bounds.top)+"px";
  tip.style.setProperty("--arrow",(center-left)+"px");
 }
 const runLink=(r,label)=>link("release/"+encodeURIComponent(r.id),esc(label));
 const liveRun=()=>pj.deps.find(d=>d.status==="success"&&sameCommit(d.commit,pj.data.deployment?.running_commit));
 function overview(){
  map($("#op-map"));
  const items=findings(),live=liveRun();
  setChangedHtml($("#op-issues"),card("待處理 · "+items.length,items.map(i=>`<div>${opsBadge(i.tone,i.type===1?"線上":"發布")} <strong>${esc(i.title)}</strong></div>`).join("")||"目前沒有待處理議題",opsLink("issues","診斷與處置 →"))+
   (live?`<div class="l-row">${runLink(live,"線上版本 · "+short(live.commit))} ${opsLink("logs","即時 log")}</div>`:""));
 }
 function issues(id,box){
  const items=findings(),rec=pj.monitor?.recovery,revision=pj.monitor?.live;
  const key=i=>opsPrefs(id,"track."+i.key);
  const filters=["全部","線上服務","發布"].map((n,k)=>n+" "+items.filter(i=>!k||i.type===k).length);
  const active=items.filter(i=>!local.scope||i.type===local.scope);
  const cooldown=rec?.attempted>Date.now()/1000-1800;
  const policy=rec&&revision?card("自動修復 · "+esc(rec.service),
   `<p>僅限本版正式入口。連續三次探測失敗、依賴正常且原容器異常退出時，可啟動一次。排除掛載、記憶體耗盡及手動停止。兩分鐘內須連續通過三次，處置後冷卻 30 分鐘。</p>
   <div class="l-row">${rec.attempted?"上次處置 "+opDate(rec.attempted):""}${isAdmin()?button(rec.enabled?"撤銷授權":cooldown?"冷卻中":"授權一次復原","data-policy"+(!rec.enabled&&(cooldown||!fresh())?" disabled":"")):"需管理員授權"}</div>`,
   opsBadge(rec.state==="failed"?"danger":"",({armed:"已授權一次",failed:"復原失敗",checking:"確認中",recovered:"已復原"})[rec.state]||"僅診斷")):"";
  setChangedHtml(box,segments(filters,"scope",local.scope)+(active.map((i,k)=>card(esc(i.title),`<p>${esc(i.body)}</p><small>專案負責人 · ${esc(pj.data.project.owner||"—")}</small><div class="l-row">${i.actions}<span class="l-spacer"></span>${button(localStorage.getItem(key(i))?"取消追蹤":"追蹤","data-track-item="+k)}</div>`,opsBadge(i.tone,i.type===1?"正式環境":"發布"))).join("")||card("待處理","目前沒有符合條件的議題"))+policy);
  box.onclick=async e=>{
   const b=e.target.closest("button");if(!b)return;
   if(b.matches("[data-vfix]"))return openVolumeFix(id,volumeFixes()[+b.dataset.vfix].volume);
   if(b.matches("[data-redeploy]"))return deployProject(id,b);
   if(b.matches("[data-resume],[data-reanalyze],[data-verify-only]")){
    const act=b.hasAttribute("data-resume")?"resume":b.hasAttribute("data-reanalyze")?"reanalyze":"verify";
    return $(`#pj-head [data-act="${act}"]`)?.click();
   }
   if(b.dataset.scope){local.scope=+b.dataset.scope;issues(id,box)}
   if(b.dataset.trackItem){
    const k=key(active[+b.dataset.trackItem]);if(localStorage.getItem(k))localStorage.removeItem(k);else localStorage.setItem(k,"1");
    issues(id,box);toast("已更新此瀏覽器的追蹤狀態");
   }
   if(!b.hasAttribute("data-policy"))return;
   const enabled=!rec.enabled;
   if(enabled&&!await confirmDialog({title:"授權一次復原？",body:`我確認 ${rec.service} 是無狀態服務，授權在 ${short(revision)} 異常退出時啟動原容器一次。`,confirmText:"確認授權"}))return;
   if(!stillHere(id,"issues"))return;
   try{await busy(b,api(path()+"/recovery",{method:"PUT",body:{enabled,revision,service:rec.service}}));pj.sampled=0;refreshProject(id,"issues")}
   catch(err){toast(err.message,"danger")}
  };
 }
 function runs(){
  return [...pj.deps.map(x=>({...x,deploy:true})),...branchRuns().map(x=>({...x,deploy:false}))].map(x=>({...x,started:x.started_at||x.created_at,auto:x.deploy||x.deploy_after})).sort((a,b)=>b.created_at-a.created_at);
 }
 document.addEventListener("click",e=>{
  const a=e.target.closest("#pj-tab a,#pj-tabs a");if(!a)return;
  if(a.hash.endsWith("/events"))local.period=a.hasAttribute("data-period");
 });
 async function period(area,pin){
  area.innerHTML=card(esc(pin.title)+" · "+esc(pin.time),`<p>僅查詢現存正式容器，最多最近 5,000 行，已移除的容器無法回查。</p><div class="c-period-log"></div>`,button("關閉","data-close-period"));
  const viewer=mountLogView($(".c-period-log",area),{stream:true,fixed:true,name:"history-"+pin.start,title:pin.title+" · "+pin.time});
  try{
   const q=new URLSearchParams({env:"production",tail:5000,since:pin.start});
   if(pin.service)q.set("service",pin.service);
   const data=await api(path()+"/logs?"+q);
   const lines=data.lines.filter(x=>x.at>pin.start*1000&&x.at<=pin.end*1000&&(!pin.service||x.service===pin.service));
   viewer.update(lines,{truncated:data.truncated||data.lines.length>=5000});
  }catch(err){viewer.update([],{error:err.message})}
 }
 function events(id,box){
  if(!$("#op-feed",box))box.innerHTML='<div id="op-period"></div><div id="op-feed"></div>';
  const area=$("#op-period",box),m=pj.monitor;
  if(local.period&&local.pin&&!area.firstChild)period(area,local.pin);
  const entries=[
   ...rows().filter(x=>x.service).flatMap(x=>(x.transitions||[]).map(v=>[v.at,1,x.service+" · "+healthNames[v.health]+" · "+v.reason,short(v.revision),link("logs","服務 log",`data-service-log="${esc(x.service)}"`)])),
   ...(m?.events||[]).map(x=>[x.at,1,(x.previous?healthNames[x.previous]+" → ":"首次觀測 ")+healthNames[x.health],short(x.commit||""),opsLink("monitor","監控")]),
   ...runs().map(x=>[x.finished_at||x.started,2,(x.deploy?"部署":"驗證")+" · "+runLabel(x),short(x.commit),runLink(x,"階段輸出")]),
   ...(m?.actions||[]).map(([at,k])=>[at,3,k,"",""])
  ].filter(([at,k])=>(!local.filter||local.filter===k)&&at>=(m?.window_start||Date.now()/1000-pj.hours*3600)).sort((a,b)=>b[0]-a[0]);
  setChangedHtml($("#op-feed"),card("事件與紀錄 · 近 "+pj.hours+" 小時",segments(["全部","服務","發布","操作"],"filter",local.filter)+(entries.map(([at,k,title,sha,a])=>`<div class="l-row"><small>${opDate(at)}</small>${opsBadge("",["","服務","發布","操作"][k])}<strong>${esc(title)}</strong><code>${esc(sha)}</code><span class="l-spacer"></span>${a}</div>`).join("")||"無符合條件的事件"),`<div class="l-row">${opsLink("history","完整發布紀錄")} ${opsLink("logs","即時 log →")}</div>`));
  box.onclick=e=>{
   const b=e.target.closest("button");if(!b)return;
   if(b.dataset.filter){local.filter=+b.dataset.filter;events(id,box)}
   if(b.hasAttribute("data-close-period")){local.period=false;area.replaceChildren()}
  };
 }
 // Info: (20261225 - Luphia) FR-UI-21 以精確容量計算單次試驗。每個草稿獨立使用正式設定為基準。
 const memoryLabel=mb=>!Number.isFinite(mb)?"—":mb>=1024&&mb%128===0?mb/1024+" GiB":mb+" MiB";
 function tuning(s){
  const lim=pj.data.limits,from=s.memory_mb;
  const cap=Math.min(131072,lim.memory_mb?lim.memory_mb-lim.total_memory_mb+from:1024);
  const x=fresh()?rows().find(r=>r.service===s.service):null;
  const enough=x&&x.current!=="unknown"&&x.recent_count>=24&&Number.isFinite(x.recent_peak);
  const target=enough&&x.recent_peak>=90?Math.ceil(from*x.recent_peak/80/64)*64:null;
  const status=x?.current||"unknown";
  const rank=status==="down"?4:status==="degraded"?3:target?2:status==="unknown"?1:0;
  const note=target&&target>cap?"配額不足":target?"建議調整":!enough?"樣本不足":"維持現值";
  return {cap,x,target,status,rank,note};
 }
 function parameters(id,box){
  const {limits:lim,deployment:d,staging:st,gpu}=pj.data,services=lim?.services||[];
  const commit=d?.running_commit,m=pj.monitor,summary=m?.summary;
  const drafts=local.drafts;
  if(!$("#op-tuning",box))box.innerHTML='<div class="c-tuning l-stack" id="op-tuning"></div><div id="op-staging"></div>';
  if(pj.data.confirmed)drawOpsStaging(id);
  const area=$("#op-tuning",box),get=q=>$(q,area);
  if(!services.length){
   area.service=null;
   setChangedHtml(area,card("資源與參數","確認設定後可檢視資源。"+link("settings","專案設定")));
   return;
  }
  const data=new Map(services.map(s=>[s.service,tuning(s)]));
  const ordered=[...services].sort((a,b)=>data.get(b.service).rank-data.get(a.service).rank);
  const s=services.find(v=>v.service===local.service)||ordered[0];
  const {service,memory_mb:from_mb}=s;
  local.service=service;
  const {cap,x,target,note}=data.get(service);
  const draft=drafts.get(service);
  const outdated=draft&&(draft.commit!==commit||draft.from_mb!==from_mb);
  const shell=card("專案資源",`<div data-diagnosis></div><div class="c-ops-metrics" data-quota></div>
   <div class="l-row">${link("settings","管理配額與 GPU")} ${link("monitor","完整監控")}</div>`)+
   `<div class="c-tuning__grid">${card("微服務",'<div data-services></div>')}
   ${card('<span data-title></span>',`<div data-current></div>
    <div data-advice></div>
    <div class="l-row">${button("套用建議","data-apply")}${button("調整記憶體","data-edit")}</div>
    <details data-editor><summary>預備環境試驗</summary>
     <div class="l-stack"><label class="c-field">主機記憶體上限（MiB）<input class="c-input" type="number" required min="64" step="1" aria-describedby="ram-range ram-problem"></label>
     <small id="ram-range"></small><div id="ram-problem" role="alert" class="c-field__error"></div>
     <div class="l-row">${button("還原現值","data-undo")}${button("預覽差異","data-trial",true)}</div></div>
    </details>
    <details><summary>進階設定</summary><div class="l-stack">
     <div data-extra></div><div class="l-row">${link("settings","CPU、GPU 與 Compose 設定")} ${link("vars","環境變數")} ${link("issues","復原授權")}</div>
     <small>健康檢查與重啟策略請在版本庫的 Compose 調整，正式環境依原確認流程部署。</small>
    </div></details>`, '<div data-period></div>')}</div>
   <div data-diffs></div><div data-check></div>`;
  const init=setChangedHtml(area,shell);
  const slow=slowEntry();
  setChangedHtml(get("[data-diagnosis]"),(!fresh()?"監控資料不足或版本已變更，暫停容量建議。":
   slow?opsBadge("warning","效能待診斷")+` 近 ${m.hours} 小時 HTTP P95 回應標頭超過 5 秒，5xx ${opsPct(summary.error_rate)}。請比對慢請求、推論排隊、資料庫及上游等待時間。延遲本身不足以判斷需要擴容。 ${link("events","查看事件")} ${link("logs","查詢 log")}`:
   summary?.requests?`近 ${m.hours} 小時 · HTTP P95 上界 ${summary.p95??"—"} ms · 5xx ${opsPct(summary.error_rate)}`:"尚無 HTTP 流量樣本")+`<div class="u-small u-muted">最近採樣 ${opDate(m?.at)} · 下方為配置額度，非主機剩餘資源</div>`);
  const cores=n=>+n.toFixed(3)+" 核";
  function quota(label,used,max,fmt,def){
   return `<div>${label}<strong>${fmt(used)}</strong>${max?`<meter min="0" max="${max}" value="${used}" aria-label="${label}已配置"></meter>上限 ${fmt(max)} · ${used>max?"超額":"剩餘"} ${fmt(Math.abs(max-used))}`:"每服務上限 "+def}</div>`;
  }
  const cards=gpu?.assigned?.filter(a=>a.env==="production")||[];
  setChangedHtml(get("[data-quota]"),quota("CPU",lim.total_cpus,lim.cpus,cores,"1 核")+quota("主機記憶體",lim.total_memory_mb,lim.memory_mb,memoryLabel,"1 GiB")+
   `<div>GPU 服務<strong>${gpu?.services?.length||0} 個</strong>${cards.map(a=>esc(a.card||"GPU")+" · "+memoryLabel(a.memory_mb)).join("<br>")||"尚未分配"}</div>`);
  const list=get("[data-services]");
  if(init||area.names!==JSON.stringify(services.map(v=>v.service))){
   area.names=JSON.stringify(services.map(v=>v.service));
   list.innerHTML=ordered.map(v=>button("",`data-pick="${esc(v.service)}"`)).join("");
  }
  const editor=get("[data-editor]"),field=get("input");
  const redraw=()=>parameters(id,box);
  for(const b of $$("[data-pick]",list)){
   const v=services.find(r=>r.service===b.dataset.pick),info=data.get(v.service);
   b.setAttribute("aria-pressed",String(v===s));
   setChangedHtml(b,`<strong>${esc(v.service)}${drafts.has(v.service)?" · 草稿":""}</strong>${opsBadge(tones[info.status],healthNames[info.status])}<small>${cores(v.cpus)} · ${memoryLabel(v.memory_mb)} · ${info.note}</small>`);
   b.onclick=()=>{local.service=v.service;redraw()};
  }
  const period=get("[data-period]");
  if(init)period.innerHTML=segments(["1 小時","24 小時","7 天"],"hours",[1,24,168].indexOf(pj.hours));
  $$("button",period).forEach((b,i)=>{
   const hours=[1,24,168][i],active=hours===pj.hours;
   b.classList.toggle("is-active",active);b.setAttribute("aria-pressed",String(active));
   b.onclick=()=>{if(!active){pj.hours=hours;local.pin=null;local.period=false;refreshProject(id,"parameters")}};
  });
  get("[data-title]").textContent=service+" · 正式環境";
  const containers=(m?.containers||[]).filter(c=>c.service===service);
  const points=containers[0]?.points||[];
  const restarts=containers.length&&containers.every(c=>Number.isFinite(c.restart_delta))?containers.reduce((n,c)=>n+c.restart_delta,0):"—";
  setChangedHtml(get("[data-current]"),`<div class="c-ops-metrics">${[["cpu","CPU"],["memory","記憶體"]].map(([key,label])=>`<div>${label}<strong>${opsPct(x?.[key])}</strong>${trend(points,key,label)}</div>`).join("")}<div>重啟增量<strong>${restarts}</strong>${link("logs","服務 log",`data-service-log="${esc(service)}"`)}</div></div><small>${containers.length>1?"趨勢取首個副本 · ":""}CPU 單核為 100% · 記憶體依容器上限 · 折線缺口為缺樣</small>`);
  const reason=target?(`以 80% 為目標，估計需要 ${memoryLabel(target)}。`+(target>cap?`尚缺 ${memoryLabel(target-cap)}，請先檢查配額。`:"可先在預備環境驗證。")):
   note==="樣本不足"?"需同版至少 24 筆有效用量。":"峰值未達 90%，目前無需擴容。";
  setChangedHtml(get("[data-advice]"),`${opsBadge(target?"warning":"",note)} 近 15 分鐘峰值 ${opsPct(x?.recent_peak)} · ${x?.recent_count??0} 筆。${reason}<div class="l-row"><span>現值 ${memoryLabel(from_mb)}</span><span>最高可配置 ${memoryLabel(Math.max(0,cap))}</span><span>可再增加 ${memoryLabel(Math.max(0,cap-from_mb))}</span></div>`);
  setChangedHtml(get("[data-extra]"),`CPU ${cores(s.cpus)} · 顯示記憶體 ${memoryLabel(cards.find(a=>a.service===service)?.memory_mb)} · 專案環境變數 ${pj.vars?.items?.length??"—"} 項`);
  const switching=init||area.service!==service;
  if(switching){
   area.service=service;editor.open=!!draft;
  }
  if(switching||document.activeElement!==field)field.value=draft?.value??from_mb;
  field.max=cap;
  get("#ram-range").textContent=cap<64?"其他服務占用過多配額，請先調整配置。":"64 至 "+cap+" MiB · 1024 MiB = 1 GiB";
  field.oninput=()=>{
   if(+field.value===from_mb&&!outdated)drafts.delete(service);
   else drafts.set(service,{commit:draft?draft.commit:commit,from_mb:draft?.from_mb??from_mb,value:field.value});
   redraw();
  };
  const edit=value=>{editor.open=true;field.focus();if(value!=null){field.value=value;field.oninput()}};
  get("[data-edit]").hidden=editor.open;
  editor.ontoggle=()=>{get("[data-edit]").hidden=editor.open};
  get("[data-edit]").onclick=()=>edit();
  get("[data-apply]").hidden=!target||target>cap||!!outdated;
  get("[data-apply]").onclick=()=>edit(target);
  get("[data-undo]").onclick=()=>{drafts.delete(service);field.value=from_mb;redraw()};
  const blocked=pj.failed||!commit||d.status!=="running"||d.in_progress||st?.in_progress||["destroying","waking"].includes(st?.status)||local.sending;
  const error=cap<64?"無可用配額。":outdated?"版本或原值已變更，請先還原現值。":!field.validity.valid?`請輸入 64 至 ${cap} 之間的整數 MiB。`:blocked?"請等待正式版本運行、資料更新與部署完成。":"";
  get("#ram-problem").textContent=error;
  const preview=get("[data-trial]");
  preview.disabled=!!error||!draft;
  const diffs=get("[data-diffs]");
  setChangedHtml(diffs,drafts.size?card("待試驗差異 · "+drafts.size,[...drafts].map(([key,v])=>`<div class="l-row"><strong>${esc(key)}</strong> ${memoryLabel(v.from_mb)} → ${v.value?memoryLabel(+v.value):"未填寫"} ${services.some(r=>r.service===key)&&v.commit===commit&&services.find(r=>r.service===key).memory_mb===v.from_mb?"":" · 已過期"}</div>`).join("")+"<small>每次只部署選取的服務變更，其餘草稿留在本頁。離開專案會清除草稿。</small>"+button("捨棄全部草稿","data-clear")):"");
  if(drafts.size)get("[data-clear]").onclick=async()=>{
   if(await confirmDialog({title:"捨棄全部草稿？",body:"正式設定及預備環境不受影響。",confirmText:"捨棄"})&&area.isConnected){drafts.clear();redraw()}
  };
  const stageKey=a=>JSON.stringify([a?.subdomain,a?.status,a?.running_commit,a?.commit,a?.deployed_at,a?.in_progress]);
  const before=stageKey(st);
  async function submit(b,restore){
   const sha=restore?st.running_commit:commit;
   const trial=restore?undefined:{service,from_mb,memory_mb:+draft.value};
   const effect=!st?"首次建立預備環境。":st.status==="running"?"將先停止目前預備服務再啟動，期間會中斷。":"將重新部署既有預備環境。";
   const body=(restore?"移除本次試驗覆寫，重新部署原設定。":service+" · "+memoryLabel(from_mb)+" → "+memoryLabel(trial.memory_mb)+"。僅套用此項，重新部署同版原設定可還原。")+effect+"沿用正式變數與預備環境覆寫，正式設定不變。";
   if(!await confirmDialog({title:(restore?"還原預備環境":"預備環境試驗")+" · "+short(sha),body,confirmText:restore?"確認還原":"部署到 staging",tone:"primary"}))return;
   if(!stillHere(id,"parameters")||!area.isConnected||local.sending)return;
   const latest=pj.data.limits?.services?.find(v=>v.service===service);
   if(pj.failed||before!==stageKey(pj.data.staging)||(!restore&&(!latest||latest.memory_mb!==from_mb||commit!==pj.data.deployment?.running_commit||drafts.get(service)!==draft||trial.memory_mb>tuning(latest).cap)))return toast("環境或設定已變更，請重新確認");
   const session=local;
   session.sending=true;
   try{
    if(await postDeploy(path()+"/staging",{commit:sha,trial},b)===MIGRATION_CANCELLED)return;
    if(!restore&&drafts.get(service)===draft)drafts.delete(service);
    toast(restore?"已開始還原預備環境":"已開始預備環境試驗");
   }catch(err){toast(err.message,"danger")}
   finally{session.sending=false;if(area.isConnected)refreshProject(id,"parameters")}
  }
  preview.onclick=()=>submit(preview,false);
  const check=get("[data-check]");
  if(!st?.running_commit||st.status!=="running"||st.in_progress){check.replaceChildren();check.key=null;return}
  const key=JSON.stringify([before,service,commit]);
  if(check.key!==key){
   check.key=key;
   check.innerHTML=card("比較容器 · "+esc(service),`<small>正式 ${esc(short(commit))} / 預備 ${esc(short(st.running_commit))} · 各容器自啟動起計數，負載和運行時間可能不同。</small><div data-result role="status"></div><div class="l-row">${button("比較目前狀態","data-compare")}${button("重新部署同版原設定","data-restore")}</div>`);
  }
  const restore=get("[data-restore]"),compare=get("[data-compare]");
  restore.disabled=!!local.sending||!!pj.failed;
  restore.onclick=()=>submit(restore,true);
  compare.onclick=async()=>{
   const result=get("[data-result]");
   compare.disabled=true;result.textContent="正在讀取兩個環境…";
   try{
    const states=await Promise.all(["production","staging"].map(async env=>{
     const r=await api(path()+"/logs?env="+env+"&tail=1&service="+encodeURIComponent(service));
     return (env==="production"?"正式":"預備")+" · "+(r.containers.filter(c=>c.service===service).map(c=>`${c.state} · 重啟 ${c.restarts} 次${c.oom_killed?" · 記憶體不足終止":""}`).join(" / ")||"無容器樣本");
    }));
    result.textContent=opDate(Date.now()/1000)+" · "+states.join(" ｜ ");
   }catch(err){result.textContent=err.message}
   finally{compare.disabled=false}
  };
 }
 function selected(){
  const id=location.hash.split("/")[3],latest=pj.data.operations?.release;
  if(!id||id===latest?.id)return latest;
  const run=runs().find(x=>x.id===id);
  if(run&&!run.stage)run.stage=Object.keys(run.stages||{}).find(k=>run.stages[k]==="failed");
  return run||null;
 }
 function release(box,{r,steps,elapsed}){
  const all=runs(),live=liveRun(),failed=all.find(fault),latest=pj.data.operations?.release;
  const list=[["最新",latest],["線上版本",live],["最近失敗",failed],["歷史",r]].filter(([,v])=>v);
  const links=list.filter(([,v],i)=>list.findIndex(([,x])=>x.id===v.id)===i).map(([,v])=>link("release/"+encodeURIComponent(v.id),esc(list.filter(([,x])=>x.id===v.id).map(([n])=>n).filter(n=>n!=="歷史").join(" · ")||"歷史")+" "+esc(short(v.commit)),`class="c-btn c-btn--sm" ${v.id===r?.id?'aria-current="page"':""}`)).join("");
  setChangedHtml($("#op-versions"),`<div class="c-release-tools l-row">${links}${!r&&location.hash.split("/")[3]?"找不到此執行紀錄":""}</div>`);
  const area=$("#op-tools");
  if(!r){setChangedHtml(area,"");return}
  const target=live&&pj.deps.find(x=>x.rollback&&x.status==="success"&&!sameCommit(x.commit,live.commit)&&(x.id===r.id||r.id===live.id));
  const baseline=pj.data.deployment?.running_commit,confirmed=pj.data.confirmed?.commit;
  const repo=/^https:\/\/github\.com\/([\w.-]+\/[\w.-]+?)(?:\.git)?\/?$/.exec(pj.data.project.repo_url);
  const diff=repo&&[baseline,r.commit].every(x=>/^[a-f0-9]{7,64}$/i.test(x))?`<a href="https://github.com/${repo[1]}/compare/${baseline}...${r.commit}" target="_blank" rel="noopener">查看程式碼差異 ↗</a>`:"";
  const tools=[
   baseline?(sameCommit(baseline,r.commit)?"與線上版本相同":`線上 ${esc(short(baseline))} → ${esc(short(r.commit))}　${diff}`):"尚無線上版本",
   confirmed&&sameCommit(confirmed,r.commit)?button("重新驗證 "+esc(short(confirmed)),"data-recheck"+(activeRun(latest)?" disabled":"")):"僅可重驗目前已確認的版本。"+opsLink("settings","查看設定"),
   target?`環境變數與資料不會回退。${button("確認回滾至 "+esc(short(target.commit)),"data-revert")}`:"沒有可直接回滾的舊版。"+opsLink("history","檢視歷史版本"),
   "合計 "+elapsed+" · "+steps.map(s=>s.label+" "+s.elapsed).join("　")
  ];
  setChangedHtml(area,card("發布工具",`<div class="c-release-tools">${segments(["版本差異","重新驗證","回滾預檢","執行耗時"],"tool",local.tool)}</div><div>${tools[local.tool]}</div>`));
  area.onclick=async e=>{
   const b=e.target.closest("button");if(!b)return;
   if(b.dataset.tool){local.tool=+b.dataset.tool;release(box,{r,steps,elapsed});$("[data-tool][aria-pressed=true]",area).focus({preventScroll:true})}
   if(b.hasAttribute("data-revert"))deployCommit(pj.id,b,target.commit,true);
   if(b.hasAttribute("data-recheck")){
    try{await busy(b,api(path()+"/verify",{method:"POST",body:{}}));toast("已開始驗證");location.hash="projects/"+pj.id+"/release";refreshProject(pj.id,"release")}
    catch(err){toast(err.message,"danger")}
   }
  };
 }
 document.addEventListener("keydown",e=>{
  if(!e.target.matches(".c-project-menu a,.c-release-tools a,.c-ops-rail button,#pj-tab .c-segmented__item"))return;
  const group=Array.from(e.target.parentElement.children),i=group.indexOf(e.target);
  const next={...(e.target.closest(".c-ops-rail")?{ArrowUp:i-1,ArrowDown:i+1}:{}),ArrowLeft:i-1,ArrowRight:i+1,Home:0,End:group.length-1}[e.key];
  if(next!==undefined){e.preventDefault();group[(next+group.length)%group.length].focus()}
 });
 return {memoryLabel,history,initialStage,saveStage,reset,menu,overview,issues,events,parameters,release,selected};
})();
