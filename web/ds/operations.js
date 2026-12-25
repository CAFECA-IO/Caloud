// Info: (20261225 - Luphia) FR-UI-19 專案維運。保留同專案選取，切換專案即清除。
"use strict";
const ServiceOps=(()=>{
 let local;
 function reset(){local={scope:0,filter:0,pin:null,tool:0,stages:new Map(),expanded:false,period:false};}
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
  if(m?.recovery?.state==="failed")add(1,"repair-"+m.recovery.attempted,"danger","單次復原未成功","請檢查退出紀錄與依賴。已停止重試。",opsLink("logs","查看紀錄"));
  if(fault(r)||r?.eta?.delayed||r?.issue){
   const i=r.issue,reason=i?.rule==="infra/network_pool_overlap"?"Docker 網段重疊，請檢查 Runner 可用網段":i?.rule||(r.deploy?pj.deps:pj.runs).find(x=>x.id===r.id)?.error;
   add(2,"run-"+(i?.rule||r.id)+r.commit,activeRun(r)?"warning":"danger",short(r.commit)+" · "+runLabel(r),[reason||"查閱該次發布階段與輸出",i?`累計 ${i.count} 次 · 首次 ${opDate(i.first)} · 最近 ${opDate(i.last)}`:""].filter(Boolean).join(" · "),runLink(i||r,i||fault(r)?"查看失敗步驟":"查看發布階段")+(i?"　"+opsLink("verifications/"+i.id,"異常報告"):""));
  }
  const missing=missingVars(pj.vars).length;
  if(missing||["needs_review","error"].includes(pj.data.project.status)){
   add(2,"config","warning","發布設定需確認",missing?"缺少 "+missing+" 項必填變數":"請檢查專案解析及設定差異",missing?opsLink("vars","環境變數"):opsLink("settings","檢查設定"));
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
  area.innerHTML=card(esc(pin.title)+" · "+esc(pin.time),`<p>僅查詢現存正式容器，最多最近 5,000 行，已移除的容器無法回查。</p><pre class="c-period-log">查詢中…</pre>`,button("關閉","data-close-period"));
  const pre=$("pre",area);
  try{
   const q=new URLSearchParams({env:"production",tail:5000,since:pin.start});
   if(pin.service)q.set("service",pin.service);
   const data=await api(path()+"/logs?"+q);
   const lines=data.lines.filter(x=>x.at>pin.start*1000&&x.at<=pin.end*1000&&(!pin.service||x.service===pin.service));
   pre.textContent=(data.truncated||data.lines.length>=5000?"部分紀錄已截斷\n":"")+(lines.map(x=>new Date(x.at).toLocaleTimeString("zh-TW",{timeZone:"Asia/Taipei",hour12:false})+" "+x.service+" "+x.line).join("\n")||"該時段無可讀取紀錄");
  }catch(err){pre.textContent=err.message}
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
 function parameters(id,box){
  const lim=pj.data.limits,services=lim?.services||[],commit=pj.data.deployment?.running_commit;
  if(!$("#op-tuning",box))box.innerHTML='<div id="op-tuning"></div><div id="op-staging"></div>';
  if(pj.data.confirmed)drawOpsStaging(id);
  const area=$("#op-tuning"),choices=recommendations(),sig=JSON.stringify([commit,lim,choices.map(x=>[x.service,x.recent_peak]),pj.vars?.items?.length]);
  if(area.sig===sig||area.contains(document.activeElement)||area.dirty)return;
  area.sig=sig;
  const sorted=[...services].sort((a,b)=>Number(choices.some(x=>x.service===b.service))-Number(choices.some(x=>x.service===a.service)));
  const advanced=`<details><summary>進階設定</summary>${sorted.map(s=>`<div class="l-row"><code>${esc(s.service)}</code><span class="l-spacer"></span>${s.cpus} 核 · ${s.memory_mb} MiB</div>`).join("")}<p>CPU ${lim?.total_cpus??"—"} 核 · GPU 服務 ${pj.data.gpu?.services?.length||0} 個 · 環境變數 ${pj.vars?.items?.length??"—"} 項</p><div class="l-row">${opsLink("settings","資源上限與專案設定")} ${opsLink("vars","環境變數")}</div></details>`;
  const open=$(":scope > section > .c-card__body > details[open]",area);
  area.innerHTML=card("資源與參數",(sorted.length?`<label class="c-field">正式服務<select class="c-select">${sorted.map((s,i)=>`<option value="${i}">${esc(s.service)}${choices.some(x=>x.service===s.service)?" · 建議調整":""}</option>`).join("")}</select></label><div id="op-ram"></div>`:"確認設定後可檢視資源。")+advanced,opsBadge(choices.length?"warning":"",choices.length?choices.length+" 項建議":"無建議"));
  if(open)$(".c-card__body > details",area).open=true;
  if(!sorted.length)return;
  const picker=$("select",area),panel=$("#op-ram");
  function edit(){
   const {service,memory_mb:from_mb}=sorted[+picker.value],x=choices.find(x=>x.service===service);
   const cap=lim.memory_mb?lim.memory_mb-lim.total_memory_mb+from_mb:1024;
   const suggested=x?Math.ceil(from_mb*x.recent_peak/80/64)*64:from_mb;
   panel.innerHTML=`<strong>主機記憶體 · ${from_mb} MiB</strong><p>${x?`近 15 分鐘峰值 ${opsPct(x.recent_peak)} · ${x.recent_count} 筆。以 80% 為目標，建議試用 ${suggested} MiB。`:"未取得需要擴容的充分證據，建議保留現值。"}</p>
    <details ${x?"open":""}><summary>預備環境試驗</summary><div class="l-stack"><label class="c-field">記憶體上限（MiB，可用 ${cap}）<input class="c-input" type="number" required min="64" max="${cap}" value="${suggested}"></label>
    <div class="l-row">${button("還原","data-undo")}${button("預覽差異","data-trial",true)}</div></div></details>`;
   const field=$("input",panel);
   field.oninput=()=>{area.dirty=true};
   $("[data-undo]",panel).onclick=()=>{field.value=from_mb;area.dirty=false};
   $("[data-trial]",panel).onclick=async e=>{
    const b=e.currentTarget,memory_mb=+field.value;
    if(!field.reportValidity())return;
    if(memory_mb===from_mb||!commit)return toast(!commit?"請先上線正式版本":"沒有變更");
    if(!await confirmDialog({title:"預備環境試驗 · "+service,body:`${short(commit)} · ${from_mb} → ${memory_mb} MiB。將取代目前 staging，先停後啟，沿用正式變數及 staging 覆寫。正式設定不變。重新部署原版本可移除試驗。`,confirmText:"部署到 staging",tone:"primary"})||!stillHere(id,"parameters"))return;
    try{
     if(await postDeploy(path()+"/staging",{commit,trial:{service,from_mb,memory_mb}},b)===MIGRATION_CANCELLED)return;
     toast("已開始預備環境試驗");area.dirty=false;refreshProject(id,"parameters");
    }catch(err){toast(err.message,"danger")}
   };
  }
  picker.onchange=()=>{area.dirty=true;edit()};edit();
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
 return {history,initialStage,saveStage,reset,menu,overview,issues,events,parameters,release,selected};
})();
