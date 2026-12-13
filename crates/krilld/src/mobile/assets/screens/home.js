// Orca mobile layout reference: MIT, Copyright (c) 2026 Lovecast Inc.
(()=>{const M=globalThis.KrillMobile||={};M.screens||={};
 // Store locators only. Session numbers are local to one paired desktop.
 const RECENT='krill-mobile-last-session-v1';
 let recentRaw,recentCache=[];
 const recentEntries=()=>{try{const raw=localStorage.getItem(RECENT)||'null';if(raw===recentRaw)return recentCache;const v=JSON.parse(raw);recentCache=(Array.isArray(v?.entries)?v.entries:v?.device?[v]:[]).filter(e=>typeof e?.device==='string'&&Number.isSafeInteger(e.id)&&e.id>0&&typeof e.groupKey==='string');recentRaw=raw;return recentCache;}catch{recentRaw=undefined;return [];}};
 globalThis.addEventListener?.('storage',event=>{if(event.key===RECENT||event.key===null){recentRaw=undefined;recentCache=[];}});
 M.recentSession={list(device){return device?recentEntries().filter(e=>e.device===device):[];},read(device){return this.list(device)[0]||null;},write(device,session,group){if(!device||session.exited||session.state==='Exited'||!group)return null;const v={device,id:session.id,groupKey:group.key,at:Date.now()};try{localStorage.setItem(RECENT,JSON.stringify({entries:[v,...recentEntries().filter(e=>e.device!==device||e.id!==v.id||e.groupKey!==v.groupKey)].slice(0,64)}));}catch{}return v;},clear(){try{localStorage.removeItem(RECENT);}catch{}},resolve(state){const v=state.lastSession,s=v&&state.sessions.get(v.id);return s&&!s.exited&&s.state!=='Exited'&&s.groupKey===v.groupKey?s:null;}};
 // Share one inbox projection across Home, workspace badges and old-server detail views.
 M.confirmationRequests=store=>{const o=store||{},runs=new Map((o.runs||[]).map(r=>[r.id,r])),tasks=new Map((o.tasks||[]).map(t=>[t.id,t])),active=id=>runs.get(id)?.status==='active',current=item=>(!item.run_id||active(item.run_id))&&(!item.task_id||(()=>{const task=tasks.get(item.task_id);return task&&task.status!=='completed'&&active(task.run_id)&&(!item.run_id||task.run_id===item.run_id);})());return {runs:(o.runs||[]).filter(r=>r.status==='active'),tasks:(o.tasks||[]).filter(t=>active(t.run_id)),gates:(o.gates||[]).filter(g=>g.status==='pending'&&current(g)),questions:(o.questions||[]).filter(q=>['user','mobile'].includes(q.to)&&!q.acked&&current(q))};};
 M.needsYou=state=>{const rank=s=>s.state==='Waiting'?0:1,sessions=[...state.sessions.values()].filter(s=>!s.exited&&['Waiting','Blocked'].includes(s.state)).sort((a,b)=>rank(a)-rank(b)),o=M.confirmationRequests(state.snapshot?.orchestration),decisions=o.gates.length+o.questions.length;return {sessions,decisions,total:sessions.length+decisions};};
 // 호스트 플랫폼을 우선하며, 구버전 호스트는 절대 드라이브·UNC 경로만 Windows로 판정한다.
 M.pathBasename=(path,platform)=>{if(typeof path!=='string')return '';const windows=platform?platform==='windows':/^(?:[a-z]:[\\/]|\\\\[^\\]+\\[^\\]+)/i.test(path),trimmed=path.replace(windows?/[\\/]+$/:/\/+$/,'');return trimmed.split(windows?/[\\/]/:/\//).pop()||'';};
 M.sessionPathLabel=(session,platform)=>session.group_label||M.pathBasename(session.cwd,platform);
 const groupKey=s=>s.worktree_key||(s.cwd?`cwd:${s.cwd}`:`unknown:${s.id}`),urgent=s=>s.state==='Waiting'||s.state==='Blocked'?1:0;
 // Use the same catalog/session projection for desktop counts and workspace rows.
 M.workspaceGroups=(snapshot,source)=>{
  const catalog=new Map((snapshot?.workspaces||[]).map(w=>[w.key,w]));let groups=source;
  if(!groups){groups=new Map([...catalog].map(([key,w])=>[key,{...w,repoKey:w.repo_key,sessions:[]} ]));for(const session of snapshot?.sessions||[]){const key=groupKey(session);let g=groups.get(key);if(!g){g={key,path:session.group_path||session.cwd,repoKey:session.repo_key,sessions:[]};groups.set(key,g);}g.sessions.push(session);}}
  const result=[];for(const g of groups.values()){
   const sessions=g.sessions||[],kept=sessions.filter(s=>!s.exited&&s.state!=='Exited');
   // Path-backed legacy groups remain usable without the newer workspace catalog.
   if(!kept.length&&!catalog.has(g.key)&&(sessions.length||!g.path&&!g.repoKey&&!g.pinned))continue;
   result.push(kept.length===sessions.length?g:{...g,sessions:kept});
  }return result;
 };
 M.workspaceVisible=(snapshot,g,v={})=>{const repos=snapshot?.repositories||[],picked=new Set(v.repos||[]),selected=repos.some(r=>!r.removed&&picked.has(r.key)),repo=repos.find(r=>r.key===g.repoKey);if(repo&&(repo.removed||selected&&!picked.has(repo.key)))return false;const f=g.visibility;if(!f)return true;if(v.hide_automation&&f.automation||f.external&&(v.hide_cli||!f.external_shown))return false;return !v.hide_sleeping||v.always_show_default_branch!==false&&f.default_branch||!f.asleep;};
 M.homeRecents=hosts=>hosts.flatMap(host=>{const sessions=(host.snapshot?.sessions||[]).filter(s=>!s.exited&&s.state!=='Exited');return sessions.map(session=>{const key=groupKey(session),recent=host.recent?.find(r=>r.id===session.id&&r.groupKey===key);return {host,session,locator:{id:session.id,groupKey:key},at:recent?.at||Number(session.state_since_unix_ns||0)/1e6};});}).sort((a,b)=>urgent(b.session)-urgent(a.session)||b.at-a.at).slice(0,6);
 M.todoCounts=hosts=>{let botNeeds=0,botAccess=0,gates=0,questions=0,sessions=0;for(const host of hosts||[]){const snap=host?.snapshot;if(!snap)continue;if(snap.capabilities?.bots&&!host.cached&&host.connection?.phase==='ready'){botNeeds+=snap.bots?.needs_you||0;botAccess+=snap.bots?.pending_access||0;}const o=M.confirmationRequests(snap.orchestration);gates+=o.gates.length;questions+=o.questions.length;sessions+=(snap.sessions||[]).filter(s=>!s.exited&&['Waiting','Blocked'].includes(s.state)).length;}const projects=gates+questions,bots=botNeeds+botAccess;return {botNeeds,botAccess,gates,questions,sessions,bots,agents:sessions,projects,total:bots+projects+sessions};};
 M.normalizeTab=value=>{const v=String(value||'').trim().toLowerCase();if(v==='projects'||v==='workspaces')return 'projects';if(v==='agents'||v==='todo'||v==='up-next')return 'agents';if(v==='usage'||v==='accounts')return 'usage';if(v==='settings'||v==='me')return 'settings';return 'bots';};
 M.legacyNoBots=hosts=>{const list=hosts||[];if(!list.length)return false;if(list.some(h=>h.snapshot?.capabilities?.bots))return false;const live=list.filter(h=>h.connection?.phase==='ready'&&!h.cached&&h.snapshot);return live.length>0;};
 const sync=(parent,nodes)=>{const active=document.activeElement,scroll=[];for(let p=parent;p;p=p.parentElement)scroll.push([p,p.scrollTop,p.scrollLeft]);const wanted=new Set(nodes);for(const n of [...parent.children])if(!wanted.has(n))n.remove();let before=null;for(const n of [...nodes].reverse()){if(n.parentElement!==parent||n.nextSibling!==before&&n!==active&&!n.contains(active))parent.insertBefore(n,before);before=n;}if(active&&parent.contains(active)&&document.activeElement!==active)active.focus({preventScroll:true});for(const [p,top,left] of scroll){p.scrollTop=top;p.scrollLeft=left;}};

 const AGENTS_KEY='krill-mobile-agents-v1';
 const loadAgentsPrefs=()=>{try{const raw=typeof localStorage!=='undefined'?localStorage.getItem(AGENTS_KEY):null,v=raw?JSON.parse(raw):null;if(!v||typeof v!=='object')return {groupBy:'status',unreadOnly:false,read:{},unread:{},cleared:{}};return {groupBy:['status','workspace','project','agent'].includes(v.groupBy)?v.groupBy:'status',unreadOnly:!!v.unreadOnly,read:v.read&&typeof v.read==='object'&&!Array.isArray(v.read)?{...v.read}:{},unread:v.unread&&typeof v.unread==='object'&&!Array.isArray(v.unread)?{...v.unread}:{},cleared:v.cleared&&typeof v.cleared==='object'&&!Array.isArray(v.cleared)?{...v.cleared}:{}};}catch{return {groupBy:'status',unreadOnly:false,read:{},unread:{},cleared:{}};}};
 const trimMap=obj=>{const keys=Object.keys(obj);if(keys.length<=256)return obj;const out={};for(const k of keys.slice(-256))out[k]=obj[k];return out;};
 const saveAgentsPrefs=prefs=>{try{if(typeof localStorage!=='undefined')localStorage.setItem(AGENTS_KEY,JSON.stringify({groupBy:prefs.groupBy,unreadOnly:!!prefs.unreadOnly,read:trimMap(prefs.read),unread:trimMap(prefs.unread),cleared:trimMap(prefs.cleared)}));}catch{}};
 const lastMeaningfulLine=lines=>{if(!Array.isArray(lines))return '';for(let i=lines.length-1;i>=0;i--){const l=String(lines[i]??'').trim();if(l&&!/^[$❯>#%\s]+$/.test(l))return l;}return '';};
 const formatAge=(atMs,t)=>{if(!Number.isFinite(atMs)||atMs<=0)return '';const sec=Math.max(0,Math.floor((Date.now()-atMs)/1000));if(sec<60)return t('just now');if(sec<3600)return t('{0}m',Math.floor(sec/60));if(sec<86400)return t('{0}h',Math.floor(sec/3600));return t('{0}d',Math.floor(sec/86400));};

 M.screens.agents=(root,ctx)=>{
  const {el,button}=ctx,t=(s,...v)=>v.reduce((out,value,i)=>out.replaceAll(`{${i}}`,String(value)),ctx.t?.(s,...v)??s);
  const screen=el('section',undefined,'details agents screen');
  const header=ctx.header('Agents','/');header.classList.add('title-header');
  const filterPill=ctx.deviceFilterPill?ctx.deviceFilterPill():null;
  const optBtn=button(t('Options'),()=>openOptionsSheet(),'icon-button agents-options-btn','sliders'),optDot=el('span',undefined,'agents-options-dot');
  optDot.setAttribute('aria-hidden','true');optBtn.append(optDot);
  let refreshing=false;
  const refreshAgents=async()=>{const targets=currentHosts().filter(h=>h.connection?.phase==='ready'&&!h.cached);if(!targets.length||refreshing)return;refreshing=true;refreshBtn.disabled=true;try{await Promise.allSettled(targets.map(h=>h.id&&ctx.refreshHost?ctx.refreshHost(h.id):ctx.refresh?.()));}finally{refreshing=false;if(!ctx.signal.aborted)draw();}};
  const refreshBtn=button(t('Refresh'),refreshAgents,'icon-button refresh-button','activity');
  if(filterPill)header.append(filterPill);header.append(optBtn,refreshBtn);

  const searchWrap=el('div',undefined,'agents-search-wrap'),searchBar=el('div',undefined,'agents-search-bar'),searchInput=el('input',undefined,'agents-search-input'),searchClear=button(t('Clear search'),()=>{query='';searchInput.value='';draw();searchInput.focus();},'icon-button agents-search-clear','close');
  searchInput.type='search';searchInput.placeholder=t('Search agents');searchInput.setAttribute('aria-label',t('Search agents'));
  searchBar.append(ctx.icon('search'),searchInput,searchClear);searchWrap.append(searchBar);
  let query='',prefs=loadAgentsPrefs();
  searchInput.addEventListener('input',()=>{query=searchInput.value;draw();},{signal:ctx.signal});
  searchInput.addEventListener('keydown',ev=>{if(ev.key==='Escape'&&query){ev.preventDefault();query='';searchInput.value='';draw();}},{signal:ctx.signal});

  const list=el('div',undefined,'detail-list agents-list');
  screen.append(header,searchWrap,list);root.append(screen);

  const allHosts=()=>ctx.getConnections?.()||[];
  const currentHosts=()=>{const f=ctx.filteredConnections?ctx.filteredConnections():allHosts();if(f.length)return f;return ctx.state.snapshot?[{id:null,name:ctx.state.snapshot?.host?.display_name||t('This computer'),active:true,connection:ctx.state.connection,snapshot:ctx.state.snapshot,cached:!!ctx.state.cached}]:[];};
  const multiHost=()=>allHosts().length>1;
  const isFinished=state=>!['Waiting','Blocked','Working'].includes(state);
  const isUnread=(key,stamp,state)=>{if(prefs.unread[key]===stamp)return true;if(prefs.read[key]===stamp)return false;return ['Waiting','Blocked','Done'].includes(state);};
  const markRead=entry=>{prefs.read[entry.key]=entry.stamp;delete prefs.unread[entry.key];saveAgentsPrefs(prefs);};
  const markUnread=entry=>{prefs.unread[entry.key]=entry.stamp;delete prefs.read[entry.key];saveAgentsPrefs(prefs);};
  const clearEntries=entries=>{for(const e of entries)if(isFinished(e.state))prefs.cleared[e.key]=e.stamp;saveAgentsPrefs(prefs);};

  const collectEntries=()=>{
   const hosts=currentHosts(),out=[];
   for(const h of hosts){
    const snap=h?.snapshot;if(!snap)continue;
    const offline=h.connection?.phase!=='ready'||!!h.cached;
    const repos=new Map((snap.repositories||[]).map(r=>[r.key,r])),wsMap=new Map((snap.workspaces||[]).map(w=>[w.key,w]));
    const platform=snap.host?.platform||h.platform;
    for(const s of snap.sessions||[]){
     if(s.exited||s.state==='Exited')continue;
     const gKey=groupKey(s),ws=wsMap.get(gKey),repoKey=ws?.repo_key||s.repo_key||'',repo=repoKey?repos.get(repoKey):null;
     const pathLabel=M.sessionPathLabel(s,platform),workspace=ws?.label||pathLabel||t('Workspace'),project=repo?.label||'';
     const agentId=M.sessionAgent?.(s)??(s.agent||''),agentName=agentId?(M.agentName?.(agentId)||agentId):t('Terminal');
     const title=(M.cleanTitle?.(s.title)??s.title)||(h.active?ctx.state.titles?.get?.(s.id):null)||ws?.label||pathLabel||(agentId?agentName:'')||t('Terminal #{0}',s.id);
     const state=s.state||'Unknown',stamp=String(s.state_since_unix_ns||state||'0'),key=`${h.id||'local'}:${s.id}`;
     if(isFinished(state)&&prefs.cleared[key]===stamp)continue;
     const atMs=Math.floor(Number(s.state_since_unix_ns||0)/1e6),lastLine=lastMeaningfulLine(s.lines);
     const bucket=offline?'offline':(state==='Waiting'||state==='Blocked')?'needs_you':state==='Working'?'working':'done';
     out.push({key,stamp,host:h,hostId:h.id??null,hostName:h.name||t('Desktop'),session:s,groupKey:gKey,workspace,project,agentId,agentName,title,state,atMs,lastLine,offline,bucket,unread:isUnread(key,stamp,state)});
    }
   }
   return out;
  };

  const urgencyRank=e=>e.offline?5:e.state==='Waiting'?0:e.state==='Blocked'?1:e.state==='Working'?2:e.state==='Done'?3:4;
  const sortEntries=(arr,byNeedsFirst=true)=>arr.slice().sort((a,b)=>{
   if(byNeedsFirst){const ra=urgencyRank(a),rb=urgencyRank(b);if(ra!==rb)return ra-rb;}
   if(b.atMs!==a.atMs)return b.atMs-a.atMs;
   return (b.session.id||0)-(a.session.id||0);
  });

  const openEntry=entry=>{
   if(entry.offline){ctx.toast?.(t('{0} is offline — Reconnect it to open this agent.',entry.hostName||t('Desktop')));return;}
   markRead(entry);
   if(entry.hostId&&ctx.openRecent){ctx.openRecent(entry.hostId,{id:entry.session.id,groupKey:entry.groupKey});return;}
   const grp=ctx.state.groups?.get?.(entry.groupKey)||{key:entry.groupKey,sessions:[entry.session]};
   ctx.go(ctx.groupRoute(grp,entry.session.id));
  };
  const goToWorkspace=entry=>{
   if(entry.hostId&&ctx.setDeviceFilter&&ctx.state?.ui?.deviceFilter&&ctx.state.ui.deviceFilter!=='all'&&ctx.state.ui.deviceFilter!==entry.hostId)ctx.setDeviceFilter(entry.hostId);
   ctx.go('/projects',true);
  };
  const copyTitle=async value=>{
   try{if(navigator.clipboard?.writeText){await navigator.clipboard.writeText(value);ctx.toast?.(t('Copied'));return;}}catch{}
   try{const ta=el('textarea');ta.value=value;ta.className='copy-buffer';document.body.append(ta);ta.select();const ok=document.execCommand?.('copy');ta.remove();ctx.toast?.(t(ok?'Copied':'Could not copy title'));}catch{ctx.toast?.(t('Could not copy title'));}
  };
  const statusCopy=state=>state==='Waiting'?t('Waiting for you'):state==='Blocked'?t('Blocked'):state==='Working'?t('Working'):state==='Done'?t('Done'):t('Idle');
  const dotClass=e=>e.offline?'unknown':e.state==='Waiting'?'waiting':e.state==='Blocked'?'blocked':e.state==='Working'?'working':e.state==='Done'?'done':'unknown';

  const openAgentActions=entry=>{
   const meta=[entry.project&&entry.project!==entry.workspace?`${entry.project} / ${entry.workspace}`:entry.workspace,entry.agentName,multiHost()?entry.hostName:null].filter(Boolean).join(' · ');
   const actions=[];
   if(!entry.offline)actions.push({label:t('Open'),primary:true,action:()=>openEntry(entry)});
   actions.push({label:t('Go to workspace'),action:()=>goToWorkspace(entry)});
   actions.push({label:t(entry.unread?'Mark as read':'Mark as unread'),action:()=>{if(entry.unread)markRead(entry);else markUnread(entry);draw();}});
   actions.push({label:t('Copy title'),action:()=>copyTitle(entry.title)});
   if(isFinished(entry.state))actions.push({label:t('Clear from list'),action:()=>{clearEntries([entry]);draw();}});
   ctx.sheet(entry.title,actions,entry.offline?t("This agent's desktop is offline."):meta);
  };

  const openOptionsSheet=()=>{
   ctx.sheet(t('Options'),[],undefined,body=>{
    body.append(el('p',t('Group by'),'eyebrow sheet-section-label'));
    const grp=el('div',undefined,'sheet-group');
    for(const [id,lbl] of [['status','Status'],['workspace','Workspace'],['project','Project'],['agent','Agent']]){
     const active=prefs.groupBy===id,row=button('',()=>{prefs.groupBy=id;saveAgentsPrefs(prefs);ctx.closeSheet?.();draw();},'sheet-action agents-opt-row');
     row.dataset.groupBy=id;row.setAttribute('aria-label',t(lbl));row.setAttribute('aria-pressed',String(active));
     row.append(el('span',t(lbl),'agents-opt-label'));
     if(active){const chk=el('span',undefined,'device-sheet-check');chk.append(ctx.icon('check'));row.append(chk);}
     grp.append(row);
    }
    body.append(grp);
    const toggleGrp=el('div',undefined,'sheet-group');
    const unreadBtn=button('',()=>{prefs.unreadOnly=!prefs.unreadOnly;saveAgentsPrefs(prefs);unreadBtn.setAttribute('aria-checked',String(prefs.unreadOnly));draw();},'sheet-action agents-opt-row agents-opt-switch');
    unreadBtn.setAttribute('role','switch');unreadBtn.setAttribute('aria-checked',String(prefs.unreadOnly));unreadBtn.setAttribute('aria-label',t('Unread only'));
    unreadBtn.append(el('span',t('Unread only'),'agents-opt-label'),el('span',undefined,'ios-switch-track'));
    toggleGrp.append(unreadBtn);
    body.append(toggleGrp);
    const actGrp=el('div',undefined,'sheet-group');
    actGrp.append(
     button(t('Mark all as read'),()=>{for(const e of collectEntries()){prefs.read[e.key]=e.stamp;delete prefs.unread[e.key];}saveAgentsPrefs(prefs);ctx.closeSheet?.();draw();},'sheet-action'),
     button(t('Clear finished agents'),()=>{clearEntries(collectEntries().filter(e=>!e.offline));ctx.closeSheet?.();draw();},'sheet-action'),
    );
    body.append(actGrp);
   });
  };

  const captureAnchor=()=>{if(!(list.clientHeight>0))return null;const nodes=Array.from(list.querySelectorAll('.agent-list-row'));const focused=nodes.filter(n=>n.contains(document.activeElement)).at(-1);if(!focused&&!(list.scrollTop>0))return null;const top=list.getBoundingClientRect().top,node=focused||nodes.find(n=>n.getBoundingClientRect().bottom>top);return node?{node,top:node.getBoundingClientRect().top}:null;};
  const restoreAnchor=a=>{if(a&&a.node.isConnected!==false&&list.contains(a.node))list.scrollTop+=a.node.getBoundingClientRect().top-a.top;};
  const rowPool=new Map(),secPool=new Map();
  const buildRow=(entry,showDev)=>{
   let rec=rowPool.get(entry.key);
   if(!rec){
    const row=el('div',undefined,'agent-list-row');
    const main=button('',()=>openEntry(rec.entry),'agent-row-main');
    const badge=el('span',undefined,'agent-row-badge'),dot=el('span',undefined,'agent-row-dot');
    badge.append(dot);
    const body=el('span',undefined,'agent-row-body'),head=el('span',undefined,'agent-row-head');
    const titleEl=el('span',undefined,'agent-row-title'),unreadDot=el('span',undefined,'agent-unread-dot'),ageEl=el('span',undefined,'agent-row-age');
    unreadDot.setAttribute('aria-label',t('Unread'));
    head.append(titleEl,unreadDot,ageEl);
    const subEl=el('span',undefined,'agent-row-sub'),metaEl=el('span',undefined,'agent-row-meta');
    body.append(head,subEl,metaEl);main.append(badge,body);
    ctx.longPress?.(main,()=>openAgentActions(rec.entry));
    const more=button('',()=>openAgentActions(rec.entry),'icon-button agent-more-btn','more');
    row.append(main,more);
    rec={row,main,badge,dot,titleEl,unreadDot,ageEl,subEl,metaEl,more,agentKey:undefined,entry};
    rowPool.set(entry.key,rec);
   }
   rec.entry=entry;
   const age=formatAge(entry.atMs,t);
   rec.main.className=`agent-row-main${entry.offline?' is-offline':''}`;
   rec.main.dataset.agentKey=entry.key;rec.main.dataset.session=String(entry.session.id);
   if(entry.hostId)rec.main.dataset.host=entry.hostId;else delete rec.main.dataset.host;
   if(entry.unread&&!entry.offline)rec.main.dataset.unread='true';else delete rec.main.dataset.unread;
   if(rec.agentKey!==entry.agentId){rec.agentKey=entry.agentId;rec.badge.replaceChildren(M.agentIcon?.(entry.agentId,ctx)||ctx.icon('terminal'),rec.dot);}
   rec.dot.className=`agent-row-dot ${dotClass(entry)}`;
   rec.titleEl.textContent=entry.title;
   rec.titleEl.className=`agent-row-title${entry.unread||entry.bucket==='needs_you'?' is-unread':''}`;
   rec.unreadDot.hidden=!(entry.unread&&!entry.offline);
   rec.ageEl.textContent=age;rec.ageEl.hidden=!age;
   const subText=entry.offline?(age?`${t('Offline')} · ${age}`:t('Offline')):(entry.lastLine||statusCopy(entry.state));
   const subTone=entry.offline?'':entry.state==='Waiting'?' is-waiting':entry.state==='Blocked'?' is-blocked':'';
   rec.subEl.textContent=subText;rec.subEl.className=`agent-row-sub${subTone}`;
   const wsLabel=entry.project&&entry.project!==entry.workspace?`${entry.project} / ${entry.workspace}`:entry.workspace;
   const metaText=[wsLabel,entry.agentName,showDev?entry.hostName:null].filter(Boolean).join(' · ');
   rec.metaEl.textContent=metaText;
   rec.main.setAttribute('aria-label',[entry.title,subText,metaText].filter(Boolean).join(' · '));
   rec.more.setAttribute('aria-label',t('Actions for {0}',entry.title));
   return rec.row;
  };

  function draw(){
   if(ctx.signal.aborted)return;
   const anchor=captureAnchor();
   const hosts=allHosts(),filtered=currentHosts(),hasHosts=hosts.length>0||!!ctx.state.snapshot;
   const hasReady=filtered.some(h=>h.connection?.phase==='ready'&&!h.cached);
   refreshBtn.disabled=refreshing||!hasReady;
   optDot.hidden=prefs.groupBy==='status'&&!prefs.unreadOnly;
   searchWrap.hidden=!hasHosts;
   searchClear.hidden=!query;
   const nodes=[],seenRows=new Set(),seenSecs=new Set();
   if(!hasHosts){
    const empty=el('section',undefined,'home-hero');
    const logo=el('img',undefined,'krill-logo');logo.src='icon.svg';logo.alt='';logo.setAttribute('aria-hidden','true');
    empty.append(logo,el('h1',t('Connect your desktop')),el('p',t('Open Krill desktop → Settings → Mobile, then scan the QR code.'),'muted'),button(t('Scan QR code'),()=>ctx.scanQr(),'primary'),button(t('Paste pairing link'),()=>ctx.pasteLink(),'text-button'));
    nodes.push(empty);sync(list,nodes);rowPool.clear();secPool.clear();return;
   }
   const rawEntries=collectEntries(),q=query.trim().toLowerCase();
   const entries=rawEntries.filter(e=>{
    if(prefs.unreadOnly&&(!e.unread||e.offline))return false;
    if(!q)return true;
    return `${e.title}\n${e.workspace}\n${e.project}\n${e.agentName}\n${e.hostName}\n${e.lastLine}`.toLowerCase().includes(q);
   });
   const showDev=multiHost();
   if(!entries.length){
    const card=el('div',undefined,'agents-empty-card inset-group');
    if(q||prefs.unreadOnly){
     card.append(
      el('p',q?t('No agents match "{0}"',query.trim()):t('No unread agents'),'empty'),
      button(t('Reset filters'),()=>{query='';searchInput.value='';prefs.unreadOnly=false;saveAgentsPrefs(prefs);draw();},'secondary'),
     );
    }else{
     const glyph=el('span',undefined,'agents-empty-icon');glyph.append(ctx.icon('sparkles'));
     card.append(glyph,el('strong',t('No running agents'),'agents-empty-title'),el('p',t('Start an agent in any workspace and it will appear here.'),'muted agents-empty-body'),button(t('Projects'),()=>ctx.go('/projects',true),'secondary'));
    }
    nodes.push(card);sync(list,nodes);rowPool.clear();secPool.clear();return;
   }
   const renderSection=(secKey,title,dotCls,items,extraAction)=>{
    seenSecs.add(secKey);
    let rec=secPool.get(secKey);
    if(!rec){
     const sec=el('section',undefined,'agents-section'),head=el('div',undefined,'agents-section-head'),titleWrap=el('h2',undefined,'agents-section-title'),dotEl=el('span',undefined,'agents-sec-dot'),titleEl=el('span'),countEl=el('span',undefined,'agents-sec-count'),box=el('div',undefined,'inset-group agents-group');
     sec.dataset.agentsSection=secKey;titleWrap.append(dotEl,titleEl,countEl);head.append(titleWrap);sec.append(head,box);
     rec={sec,head,titleWrap,dotEl,titleEl,countEl,box};secPool.set(secKey,rec);
    }
    rec.dotEl.hidden=!dotCls;if(dotCls)rec.dotEl.className=`agents-sec-dot ${dotCls}`;
    rec.titleEl.textContent=title;rec.countEl.textContent=String(items.length);
    sync(rec.head,extraAction?[rec.titleWrap,extraAction]:[rec.titleWrap]);
    const rowNodes=[];for(const item of items){seenRows.add(item.key);rowNodes.push(buildRow(item,showDev));}
    sync(rec.box,rowNodes);nodes.push(rec.sec);
   };
   if(prefs.groupBy==='status'){
    const buckets={needs_you:[],working:[],done:[],offline:[]};
    for(const e of entries)buckets[e.bucket].push(e);
    if(buckets.needs_you.length)renderSection('needs_you',t('Needs you'),'needs',sortEntries(buckets.needs_you,true));
    if(buckets.working.length)renderSection('working',t('Working'),'working',sortEntries(buckets.working,false));
    if(buckets.done.length){
     const doneSorted=sortEntries(buckets.done,false);
     const clrBtn=button(t('Clear'),()=>{clearEntries(doneSorted);draw();},'text-button agents-clear-btn');
     renderSection('done',t('Done'),'done',doneSorted,clrBtn);
    }
    if(buckets.offline.length)renderSection('offline',t('Offline'),'offline',sortEntries(buckets.offline,false));
   }else{
    const map=new Map();
    for(const e of entries){
     const gLabel=prefs.groupBy==='workspace'?e.workspace:prefs.groupBy==='project'?(e.project||t('Folders')):e.agentName;
     const gId=prefs.groupBy==='workspace'?`${e.hostId||''}:${e.groupKey}`:gLabel;
     let g=map.get(gId);if(!g){g={id:gId,label:gLabel,items:[]};map.set(gId,g);}
     g.items.push(e);
    }
    const groups=[...map.values()].map(g=>({...g,items:sortEntries(g.items,true),rank:Math.min(...g.items.map(urgencyRank)),latest:Math.max(...g.items.map(x=>x.atMs))})).sort((a,b)=>a.rank-b.rank||b.latest-a.latest||a.label.localeCompare(b.label));
    for(const g of groups)renderSection(`${prefs.groupBy}:${g.id}`,g.label,null,g.items);
   }
   for(const k of [...rowPool.keys()])if(!seenRows.has(k))rowPool.delete(k);
   for(const k of [...secPool.keys()])if(!seenSecs.has(k))secPool.delete(k);
   sync(list,nodes);
   restoreAnchor(anchor);
  }
  draw();
  return {update:draw};
 };

 M.screens.home=(root,ctx)=>{const {el,button}=ctx,t=(s,...v)=>v.reduce((out,value,i)=>out.replaceAll(`{${i}}`,String(value)),ctx.t?.(s,...v)??s);
  let activeKind=null,delegate=null,pairingMsg=null;
  const mount=kind=>{activeKind=kind;delegate?.cleanup?.();delegate=null;pairingMsg=null;root.replaceChildren();if(kind==='workspaces'&&M.screens.workspaces){delegate=M.screens.workspaces(root,ctx);return;}if(kind==='bots'&&M.screens.bots){delegate=M.screens.bots(root,ctx);return;}const screen=el('section',undefined,'home screen'),bar=el('header',undefined,'home-topbar'),logo=el('img',undefined,'krill-logo');logo.src='icon.svg';logo.alt='';logo.setAttribute('aria-hidden','true');bar.append(el('h1',t('Bots'),'page-title'));const list=el('div',undefined,'home-list'),empty=el('section',undefined,kind==='pairing'?'home-hero home-connecting':'home-hero');if(kind==='pairing'){const statusRow=el('p',undefined,'home-connecting-status muted'),spin=el('span',undefined,'spinner');spin.setAttribute('aria-hidden','true');pairingMsg=el('span',t('Authenticating securely…'));statusRow.append(spin,pairingMsg);empty.append(logo,el('h1',t('Connecting to desktop…')),statusRow,button(t('Scan QR code'),()=>ctx.scanQr(),'text-button'));}else{empty.append(logo,el('h1',t('Connect your desktop')),el('p',t('Open Krill desktop → Settings → Mobile, then scan the QR code.'),'muted'),button(t('Scan QR code'),()=>ctx.scanQr(),'primary'),button(t('Paste pairing link'),()=>ctx.pasteLink(),'text-button'));}list.append(empty);screen.append(bar,list);root.append(screen);};
  const pick=()=>{const hosts=ctx.getConnections?.()||[];if(!hosts.length)return ctx.state?.pairing&&!ctx.state?.connection?.blocked?'pairing':'empty';return M.legacyNoBots(hosts)?'workspaces':'bots';};
  const syncPairing=()=>{if(activeKind!=='pairing'||!pairingMsg)return;const c=ctx.state?.connection,text=c?.phase==='disconnected'&&c?.message?t(c.message):t('Authenticating securely…');if(pairingMsg.textContent!==text)pairingMsg.textContent=text;};
  mount(pick());syncPairing();
  return {update(){const next=pick();if(next!==activeKind)mount(next);else delegate?.update?.();syncPairing();},cleanup(){delegate?.cleanup?.();}};};})();
