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
 const BRANDS={claude:["Claude Code","24",[["M4.709 15.955l4.72-2.647.08-.23-.08-.128H9.2l-.79-.048-2.698-.073-2.339-.097-2.266-.122-.571-.121L0 11.784l.055-.352.48-.321.686.06 1.52.103 2.278.158 1.652.097 2.449.255h.389l.055-.157-.134-.098-.103-.097-2.358-1.596-2.552-1.688-1.336-.972-.724-.491-.364-.462-.158-1.008.656-.722.881.06.225.061.893.686 1.908 1.476 2.491 1.833.365.304.145-.103.019-.073-.164-.274-1.355-2.446-1.446-2.49-.644-1.032-.17-.619a2.97 2.97 0 01-.104-.729L6.283.134 6.696 0l.996.134.42.364.62 1.414 1.002 2.229 1.555 3.03.456.898.243.832.091.255h.158V9.01l.128-1.706.237-2.095.23-2.695.08-.76.376-.91.747-.492.584.28.48.685-.067.444-.286 1.851-.559 2.903-.364 1.942h.212l.243-.242.985-1.306 1.652-2.064.73-.82.85-.904.547-.431h1.033l.76 1.129-.34 1.166-1.064 1.347-.881 1.142-1.264 1.7-.79 1.36.073.11.188-.02 2.856-.606 1.543-.28 1.841-.315.833.388.091.395-.328.807-1.969.486-2.309.462-3.439.813-.042.03.049.061 1.549.146.662.036h1.622l3.02.225.79.522.474.638-.079.485-1.215.62-1.64-.389-3.829-.91-1.312-.329h-.182v.11l1.093 1.068 2.006 1.81 2.509 2.33.127.578-.322.455-.34-.049-2.205-1.657-.851-.747-1.926-1.62h-.128v.17l.444.649 2.345 3.521.122 1.08-.17.353-.608.213-.668-.122-1.374-1.925-1.415-2.167-1.143-1.943-.14.08-.674 7.254-.316.37-.729.28-.607-.461-.322-.747.322-1.476.389-1.924.315-1.53.286-1.9.17-.632-.012-.042-.14.018-1.434 1.967-2.18 2.945-1.726 1.845-.414.164-.717-.37.067-.662.401-.589 2.388-3.036 1.44-1.882.93-1.086-.006-.158h-.055L4.132 18.56l-1.13.146-.487-.456.061-.746.231-.243 1.908-1.312-.006.006z"]]],codex:["Codex","24",[["M9.205 8.658v-2.26c0-.19.072-.333.238-.428l4.543-2.616c.619-.357 1.356-.523 2.117-.523 2.854 0 4.662 2.212 4.662 4.566 0 .167 0 .357-.024.547l-4.71-2.759a.797.797 0 00-.856 0l-5.97 3.473zm10.609 8.8V12.06c0-.333-.143-.57-.429-.737l-5.97-3.473 1.95-1.118a.433.433 0 01.476 0l4.543 2.617c1.309.76 2.189 2.378 2.189 3.948 0 1.808-1.07 3.473-2.76 4.163zM7.802 12.703l-1.95-1.142c-.167-.095-.239-.238-.239-.428V5.899c0-2.545 1.95-4.472 4.591-4.472 1 0 1.927.333 2.712.928L8.23 5.067c-.285.166-.428.404-.428.737v6.898zM12 15.128l-2.795-1.57v-3.33L12 8.658l2.795 1.57v3.33L12 15.128zm1.796 7.23c-1 0-1.927-.332-2.712-.927l4.686-2.712c.285-.166.428-.404.428-.737v-6.898l1.974 1.142c.167.095.238.238.238.428v5.233c0 2.545-1.974 4.472-4.614 4.472zm-5.637-5.303l-4.544-2.617c-1.308-.761-2.188-2.378-2.188-3.948A4.482 4.482 0 014.21 6.327v5.423c0 .333.143.571.428.738l5.947 3.449-1.95 1.118a.432.432 0 01-.476 0zm-.262 3.9c-2.688 0-4.662-2.021-4.662-4.519 0-.19.024-.38.047-.57l4.686 2.71c.286.167.571.167.856 0l5.97-3.448v2.26c0 .19-.07.333-.237.428l-4.543 2.616c-.619.357-1.356.523-2.117.523zm5.899 2.83a5.947 5.947 0 005.827-4.756C22.287 18.339 24 15.84 24 13.296c0-1.665-.713-3.282-1.998-4.448.119-.5.19-.999.19-1.498 0-3.401-2.759-5.947-5.946-5.947-.642 0-1.26.095-1.88.31A5.962 5.962 0 0010.205 0a5.947 5.947 0 00-5.827 4.757C1.713 5.447 0 7.945 0 10.49c0 1.666.713 3.283 1.998 4.448-.119.5-.19 1-.19 1.499 0 3.401 2.759 5.946 5.946 5.946.642 0 1.26-.095 1.88-.309a5.96 5.96 0 004.162 1.713z","e"]]],agy:["Antigravity","24",[["M12 2.2C9.1 2.2 6.8 5.4 4.9 10.5C3.1 15.1 1.9 18.7 1.4 20.3C1.1 21.3 2.1 22.1 3.0 21.4C4.5 20.3 6.5 17.9 8.3 15.9C9.5 14.6 10.7 13.9 12 13.9C13.3 13.9 14.5 14.6 15.7 15.9C17.5 17.9 19.5 20.3 21.0 21.4C21.9 22.1 22.9 21.3 22.6 20.3C22.1 18.7 20.9 15.1 19.1 10.5C17.2 5.4 14.9 2.2 12 2.2Z"],["M12 2.2C9.7 2.2 7.8 4.4 6.1 8.0C7.8 6.7 9.8 6.0 12 6.0C14.2 6.0 16.2 6.7 17.9 8.0C16.2 4.4 14.3 2.2 12 2.2Z","layer"]]],cursor:["Cursor CLI","24",[["M12 1.75L20.88 6.88V17.12L12 22.25L3.12 17.12V6.88L12 1.75ZM5.4 8.2L12 12.0V19.6L18.6 8.2H5.4Z","e"],["M12 1.75L20.88 6.88L12 12.0L3.12 6.88L12 1.75Z","layer"]]],opencode:["OpenCode","512",[["M320 224V352H192V224H320Z","o0.28"],["M384 416H128V96H384V416ZM320 160H192V352H320V160Z","e"],["M320 224V352H192V224H320Z","layer"]]],pi:["Pi","800",[["M165.29 165.29 H517.36 V400 H400 V517.36 H282.65 V634.72 H165.29 Z M282.65 282.65 V400 H400 V282.65 Z","e"],["M517.36 400 H634.72 V634.72 H517.36 Z"]]],omp:["Oh My Pi","64",[["M10 14h44v9H43v33h-9V23h-9v22h-9V23H10z"]]],aider:["Aider","436",[["M0 218l0 218 218 0 218 0 0-218 0-218-218 0-218 0 0 218zm270.5-181.8c2 2 2.8 12.1 3 39.8l0.2 30.5 21.6 0.5c11.8 0.3 21.8 0.8 22.2 1.2 0.3 0.3 1 4.6 1.5 9.5 0.5 4.8 1.6 12.6 2.5 17.2 1.7 8.6 1.7 8.1-1.7 23.3-1.4 6.7-1.3 36.5 0.2 43.8 2.1 10 2.2 15.9 0.5 24.7-2.4 12.2-2.4 36.3 0.1 45.8 2.3 8.8 2.3 21.3 0.1 33-.9 4.9-1.7 10.9-1.7 13.2l0 4.3 20.3 0c11.1 0 20.8 0.4 21.6 0.9 1 0.6 1.8 5.1 2.7 14.8 0.8 7.6 1.6 15.2 2 16.8 0.7 3.9-2.3 36.1-3.7 38.7-1 1.8-2.1 1.9-21.4 1.6-13.5-.2-20.8-.7-21.5-1.4-2.2-2.2-3.3-30.1-2.1-50.1 0.6-10.2 0.8-18.9 0.5-19.4-.8-1.3-41.7-1.2-43.1 0.2-1.2 1.2-.8 14.6 0.8 26.1 0.8 5.5 0.8 9.5 0.1 14-.6 3.5-1.4 9.9-1.7 14.3-.9 12.3-1.4 14.1-4.1 15.4-1.8 0.8-21.7 1.1-67.9 1.1l-65.3 0-1.1-3.3c-3.1-9.7-4.3-33.6-2.7-53.3 0.5-5.6 0.6-11.3 0.2-12.8l-.6-2.6-19.4 0c-21.1 0-25.2-.4-26.1-2.8-1.2-3.3-1.7-39.2-.6-52.2 1.5-18.6-.2-17.4 26-18 11.5-.3 21.3-.8 21.7-1.2 0.4-.4 0.1-5.2-.5-10.5-.7-5.4-1.7-13-2.2-16.8-.7-5.6-.5-9.1 1.1-17.1 1-5.5 2.2-13 2.6-16.6 0.4-3.6 1-7.2 1.5-7.9 0.7-1.2 12.8-1.5 66.5-1.9l65.8-.5 0.8-3c0.5-1.8 0.4-7.2-.3-13-1.2-11.5-.7-34.6 1.1-45.4 1-6.1 1-7.5-.1-8.2-.8-.5-30-.9-65-.9l-63.6 0-2.7-2.5c-1.8-1.6-2.6-3.4-2.6-5.7 0-1.8-.5-8.7-1-15.3-1-12.8 0.5-44.9 2.2-47.2 0.5-.7 2.6-1.3 4.6-1.5 7.8-.6 128.1-.3 128.7 0.4z"],["M136 252.7c0 0.5-.1 16.4-.3 35.6l-.2 34.7 62.5 0.1c70.4 0.1 70.8 0.1 72.2-.7 0.5-.4 0.7-2 0.4-3.8-2.9-14.1-3.2-49.1-.6-59.5 0.9-3.8 0.8-4.5-.7-5.7-1.5-1.1-13.9-1.3-67.5-1.4-36.2 0-65.8 0.3-65.8 0.7z"]]],copilot:["GitHub Copilot","16",[["M7.998 15.035c-4.562 0-7.873-2.914-7.998-3.749V9.338c.085-.628.677-1.686 1.588-2.065.013-.07.024-.143.036-.218.029-.183.06-.384.126-.612-.201-.508-.254-1.084-.254-1.656 0-.87.128-1.769.693-2.484.579-.733 1.494-1.124 2.724-1.261 1.206-.134 2.262.034 2.944.765.05.053.096.108.139.165.044-.057.094-.112.143-.165.682-.731 1.738-.899 2.944-.765 1.23.137 2.145.528 2.724 1.261.566.715.693 1.614.693 2.484 0 .572-.053 1.148-.254 1.656.066.228.098.429.126.612.012.076.024.148.037.218.924.385 1.522 1.471 1.591 2.095v1.872c0 .766-3.351 3.795-8.002 3.795Zm0-1.485c2.28 0 4.584-1.11 5.002-1.433V7.862l-.023-.116c-.49.21-1.075.291-1.727.291-1.146 0-2.059-.327-2.71-.991A3.222 3.222 0 0 1 8 6.303a3.24 3.24 0 0 1-.544.743c-.65.664-1.563.991-2.71.991-.652 0-1.236-.081-1.727-.291l-.023.116v4.255c.419.323 2.722 1.433 5.002 1.433ZM6.762 2.83c-.193-.206-.637-.413-1.682-.297-1.019.113-1.479.404-1.713.7-.247.312-.369.789-.369 1.554 0 .793.129 1.171.308 1.371.162.181.519.379 1.442.379.853 0 1.339-.235 1.638-.54.315-.322.527-.827.617-1.553.117-.935-.037-1.395-.241-1.614Zm4.155-.297c-1.044-.116-1.488.091-1.681.297-.204.219-.359.679-.242 1.614.091.726.303 1.231.618 1.553.299.305.784.54 1.638.54.922 0 1.28-.198 1.442-.379.179-.2.308-.578.308-1.371 0-.765-.123-1.242-.37-1.554-.233-.296-.693-.587-1.713-.7Z"],["M6.25 9.037a.75.75 0 0 1 .75.75v1.501a.75.75 0 0 1-1.5 0V9.787a.75.75 0 0 1 .75-.75Zm4.25.75v1.501a.75.75 0 0 1-1.5 0V9.787a.75.75 0 0 1 1.5 0Z"]]]};
 BRANDS.opencode2=["OpenCode 2",...BRANDS.opencode.slice(1)];
 // The desktop's bundled PNG marks (krill-ui/src/ui/icons/orca), palette-reduced when that is smaller.
 const LOGOS={amp:"iVBORw0KGgoAAAANSUhEUgAAACAAAAAgCAMAAABEpIrGAAAAwFBMVEUAAADzTj/zTT7zTT7zTj7yTT74REHyTj3zTkD/AADyUEDzTj7zTkD5UzTxU0PyTUD1TDjzTUD/gAD/ZjPyUT3zTUAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAADrs5xtAAAAQHRSTlMA/Y6x0nAMMEgBK1SPDQ81EGsCBSeoAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAdy0G+wAAARRJREFUeNp9U9sWwiAMg3IdILip//+rrhRG2XR56YGGNUlVCAYF/ilu8JA7NHj7j+BlgzJh+UVIkkHFx3WET5pTeC+XrZEiHAyuZa2D28EZVQmFG5TkIGY6W7wwo7+MyTp5VBdnEVnJyUGmTLiPHAwjRSHQj68tgNLk5sMm7NdUWr4jurDihzTFqvGmjHxpURYPTjyx4A3IyYEly4ZERHxgPnLOd6WCLxPN3biDl3BYllr0sGn7Dgql5kh9ZmE2giERKxYN4dLHrxoSEd4syCWxJVvSMoHev1u+uoq49l3PN8277v1y5Hva9ehTvruI8csZBmhmz3cGMpphM/Ll2KBrPuV7RY0g3DH2mJW7I7j7//cPfAGJxwdfrCaQnAAAAABJRU5ErkJggg==",cline:"iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAMAAACdt4HsAAAAXVBMVEVHcEwzPEQzPEQzPUQzPEQzPEQzPEQzPEQzPEQzPEQzPEQzPEQzPETw9P/4/P8eKTIqND3y9v/0+P/n6/YVISrb4Ot7gorP1N7Cx9FzeYJMU1yboaqvtL5mbXWGjJWlMfC9AAAADHRSTlMAf/0an/bA1DznXq+mhVBZAAAC2UlEQVRYhaVX16KCMAwVRGZ3QRS5/v9n3lIoJqUFR95Acsw4WaeTJ+eyTrImL4qqulxSK5dLVRVF3mRJXZ7975HUWUUOpcrqMEqZHysvkublVr14W91K4UEkJP0MIE0TqJ99pj1LBv//K1ltKL/TJ6mLQzx+ghPCRfTn4sgAfu+17q88+sFsQjT/fGSSUsnGKEJuuRv7VVwZnUSyZ8yLdOJkHTWgk3RG0FET6j0O8NkAIyz2ieVCtH7EGwCVAQip8kla5wLVrX0RikQohpxcx9sknbOgs4/jk2xjcd6wQJAHZUpJI05fWlGKyZH4VpR+EsTQra5vRenBQ6g3haRlXN8YQz2ExMsi79WevkHocByyU4McuO/Yv6QU07LBlcD7XQdmExBA7tXykboRNUCFAgGIv0MPjA9/AgFUEQBDBWA3eGBXCFBFAJg2RHQPkvVjv0L4AJcQAHtMtfBUS9gG8zR0KgRwwQBLFtXY2pw8Zh3LHUH04tsTA8CB4rLoyldoizZTx8FRRKUUAqw00u38op0AHXNch6PsLiAAQGsdjRyAtcj5vMLLrgVKwIIXj/cBUBihCxx0oF0AWFAAQAwriw4AKHvVdArTSN8FoC8XIA+Ey9MRgHpwAACoLPSbFoAkoFoQD/cJ5IHa8AAYYABAOQuxNMS15INM1MAAvx8s5bPUQotrIRCBCQC2NFeNZqJPw2nRl3quRhlgsmlpTQDA/A293TToB7dYP2hwWwcdScL2qmSsI2VosLzXE5ELCRptYjgYKxYAzaYaD1fRHc4FqtFcKPF4f1EpKgqvXGdvwRD7s3US9D3xV5zDMOIQ2hXHG89PtWODxDSclyxvw+B/HYvkQrLujvXTOrBoCn41JAyIvj03e9Y5uOoK3s5rGRLzbrOm5T9t+8Qt2zvr/oEUPx4cZD28fj15fj+6vrIBnX2/H56nj05fEjh97fHz2/HtUPD5Px25u+f/P1jcvqfvoFhhAAAAAElFTkSuQmCC",continue:"iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAMAAACdt4HsAAAAWlBMVEVHcEz5+fn4+Pj39/f39/f39/f19fX5+fn29vb5+fkr9/3z8/MqKjP39/f9/f0yMjodHSgHBxdSUlWcnJ5sbG/Ly8ulpafn5+dbW164uLmOjpDZ2dl7e31DQ0gYH7DwAAAACnRSTlMAeqYwxd4QV++QtY9HiAAAAnhJREFUWIWlV4uygiAQ1dLSAQQURFH//zcvUM2VBRWHU2Mzwa77fhTFAV7v8lHVDUJNXT3K9+voXhzPtiHIA2naZzJ52aAomjKJvCVxcidHe0n+PiF3LN6n5K/6nNyiPrHn1eu/OBSiTSI3OLBElUqPUJVJH+Vwiz7CIVn/H4Ad3nfpgS9eaf7zQPbxEMRP5yHOoT5WgCxbv4NAUQF3UQ3PuwnTf/BlneMcjjxAZkYp/oGtitO4Fu2RAPa9wziM9jsOqKds6AgJpfiKUMK/B0yZ7MbhCzVhNs5arypg8akwsP4oRvGE9My/KgjFN8XN76Ihh8bSP6ECK6ZcCY56TO3HGlEKjDmauIIiPEMTkoVTrBeOxdJPDsaNyyTEODMsoDHbUIOup5R1m3mQ/0BSUkqljWQSKNEEUWxdaExmHp7vGWO0M87dgAgmnkEUEmxvwasHbJFNKd+JRDPMpRV28W46xYhVDBihLB4+A2m1NWYE5nKmXZ19/YMHqERkFWIixnXQYV/nYnhSgUwm0kSMlnwI49aFVyBbHXhRGCOoKRL3gzmYXZR7hwW8qPQwzLHkIyYtRpdnlwz0OYPNZ3BLBRlEY5NsRHVkxGw33ggkHQ0kGMo8pukulIFuZSyZwrw7S6bkdA5zFH3aU1BQ8E/YSEFZwoISLWmrLWkKlDTJ8BoraYdFdcKfqnpVVIOybvKO3inrYWMZrQl3jaW/aCzx1jb+YFsbPm1tYXOVXnMVl8012t7/P9ftPZyQkgaM/ZQERxxyc8QpXvErp/CGrOwxL3/QzB9184ft/HE/f+FI9sXJ3pW7dBXZa5+zRN7iaZG5+lpkLt8Oqev/H4hTnx3pq5ZxAAAAAElFTkSuQmCC",crush:"iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAMAAACdt4HsAAAAwFBMVEWe0uHbpPLm1Ohs2+GnaPagpe9dZ/je1KE8rfRxtfDQZf0SGAKXnWu57JuLloJYaTzLooY+SAlsU/3r+6rydf1sZftNo/zS/K5ulfxsd/rTe/5Wm/3r/Zmuhfuw/LCRi/xth/nNhPr5bPxuTfyFafbzhf7Y/pqMdviV98tYhvyW/rSHlfis9sq2lfb36fFKtvnr98PN9saLV/h1pPGKt+zu6rCs2NVbZ/etuffVxvD7+e/NtvX0lPfz58bM6cqy5tHhJNddAAAAQHRSTlP/////////////////////////////////////////////////////////////////////////////////////73leyQAABENJREFUeNrtl+ly6jgQhWVfG0KSOwu2IzsIo4CxMYtZzBJCCO//VtMtCVtmzdypmj8zXYEiVJ2vT3dLsiDNfxjkf8B/GdD7lwCeB3/w9qsleEX8GgCVAYRG8P4OAGSbwH+3RyUhakffB4j8Oal/EZsLhBdFE9OOFt8HBIFPxox+ER/LiKLE2plGFH0TgPk5CWPHYZT46CHp7LKPbGIJQu0OQPjn9mFOAeCQnAdRYpvZx0eWbat9IFfTBykUQAHgOHOwkCQTBHwowM2FJMfHfXKQesf5WkIRSXtiQglJdKcHnho/twmNGcoZc9a5nwZJx8yM5F4Tj3I/J3PKGJMAmETKg469s6KTZUkuVQ9yf7kW9pmswaHL3Od81Em82wAph/Q5gfTODAGiEWy+zjlEcBVg1TagrwUt7o+W67lzjKMFZ/ZFln6aCoJXLIOe5gC+hNkviTk/Nv8EQr/Wclk3Sxc6AOvnRGoZOyOIhoINQSj0JQAK2HiRvY6BMNOcO/W6+I/WlY133BhqIfV6TR3QjGC3jMfhsQJp489n8enn77MZficBkTwZdADEwnozzMEgPBIk4Ol5hZ9+exJF0DkeD8mk2BA6wHL7n5+H8XAY0jguml8AVgik0IMgsTMz8U4AvWb06vb77tYM0YIysVodAc9P9f1+NqfibLD3WQHowfiglFpv8ei6QPg01gOwEEIzQWYae8DszRU0tm6YjDY4AhLLKhZST53yC8tVgC0ARB8oE1LG6n/Uwf3K3NN1KmbglecSUQMR+RGgLIgqUIUzrMMosSQ6bkhAZSmjf5VfEcDCUABEFWpJwHtM5el4BgAPVrfbLQjGASz8VARtMVK65BcAQFhYjxUAQUA5yWI1H2zOg0u7EfSuW60BShAApmHowQ/O9jNOYfHYLQFu3/jcjQfhXJ5nGoDRtWxBhUBqUL/rloT+25uxO4gpyLTyA41nchWeHyiQ3+1qFhAwrgBixmLhRACSTlJxsLCEuOLgvQBQGXGMLQUHeLhvDf1gJo96dswvAbQCwFAlTLZZNtEIpNvVCa8SMAhVXkpDGZTCQYcAAx4uu3b5iCauDnhFwGSiABigHQ5xb4QSgI/IytORVBp4AhiPCfmBMYDFDWURDmdRYk8qPXD1FqC+LQGYFNXT6fQBEQAIl1xsxOrTWWugyN9ut0dLMgjHA/KjMX15eYDXC1AAIvRnVxxdjwQE2ISgd9SrABvT/PyxdA4AebszGuWNRiN/qUQrrQWXbntEl79C/k6nM/IhQNLSAWnt8m2xCsD8YEACinh4ANq12ybR5FIvDfgVfauVXr2pXtNXCkjx0X0HIPrfUQW0ZIjm4Yt7vZuAov8QvtJjE1GM9dduXbaPBhTALwHlADfN24BTvd/SCbf1TXKc/6m+ANzWK4Cqn18A8Jp2Lb0GOG2g5r+Ft5F7gLfr+jS9+7OvLMC/BNj07gD+AsTsZKzL/SteAAAAAElFTkSuQmCC",devin:"iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAMAAACdt4HsAAAAS1BMVEVHcEwOEBUOEBX///8OEBUOEBUOEBUOEBUOEBUOEBUAAAMGCQ8mKCtUVVf7+/zw8PFAQUOhoaLQ0NDe39+0tLVrbG6Sk5SGh4h8fX/5B65SAAAACnRSTlMAmv//NfyczF4i3263WgAAAaBJREFUWIXNl+2ugyAMhh045+oXioL3f6UHRJ0KBKQ7yd5fy2IfKLSlzbJdZfEkUXoWZWYpf8UZb3rlZ/vHPXOtx8H8fXP5dRPv3T7FXGsjJK2/7CHZ/03LOeTp9oTkGAe0tBMYe0JU/OEAZVbgAEUWGf8+PZFHoA7hnwAVKCEAUI90YFAlAgAE1RpJxCYcAJg6atTK8CZsAAz0I05CBAtQ1fSoJuSFA9D+JKDynmYIIBcAEFF7thICdDokYVb/9e7QDN0C7WQzc/NrciEccdBTnzizCa5IZFsodQO/IGyCA6AycQnmblbeT2eAfauebATRmkO7OBQL0Ahz88DSAcYfkujCxKVxQSYAKnMPvFHbYO19AJBx/XwYB0pvA0AeFj2vr2LR+jwYyrSfxVriRFQoX5KprXUy6WDwlNgQQJh0rsfGUxGiC4qvMv1kTQxcfAhA4FgDuvr2w6LOS+xO9OHX0fm4rrEc9T57spFxTw2NBKh8ZqgGQyOizL/RI6HbPHSjiW510c02vt1HDxzokQc/dOHHPvTgiR99vzB8p4//fwLlLMybayB1AAAAAElFTkSuQmCC",droid:"iVBORw0KGgoAAAANSUhEUgAAADAAAAAwCAMAAABg3Am1AAAAeFBMVEUCAgL6+voHBwf19fXt7e2wsLDz8/PY2Njk5OTn5+fq6uoiIiKmpqa7u7uXl5dCQkIYGBh+fn6MjIw6OjpjY2MSEhIqKirS0tJNTU0zMzOfn59HR0eEhISQkJB3d3cbGxvJyclubm7AwMBYWFjc3NxUVFRqamotLS0+ji7UAAAB8ElEQVRIie1U2ZKjMAx022BuAg7mCAQSksn8/x+uZDJbuzVOeN6t0QOooGW1WpKF+LH/xG7FuDlynMpxH38AgoreVR0DiPcDOoKdhTUB0gTodvE9ghjKpPe6FQsw7QaE6rikSBq5sTvu4StlhKifTEpgnYf3AY1ahLApWvJlgnnqEE3tC3BGNPKcPYOZnjdcmFcBhN6QHEHeBD27rYNecNiyAtrXjzvYJst+gYVKLp6ZA3y5f1kB1SkgmYnZBxrSy9VbTYQPfBlm5MI2IXX3KmUcZijp47HURMhUvhoWvToCJkF0O+siWOyV234JZh+crNSOv5DNhau55xo6bCoxx9YfkKnr07MhR0RmlO6A5NWAnCMGDPWqnGDl8vxughcpbHIdSxrqeKIpQqFVuDViQP2CE9eowl6KsyJhsxON94MOlzqRHvhSchdqVrBVuYguQnxSLVR3r9B/x8uIfs7bSSGN9Rnct8GVDxhPAJEPN/cA6sjoGifEpJTbwe82UIrSybHigw5It7YUxt5O/nGVjwipaWlL78zsBG5LhrcXx2AidPGm4hZnUp9AfxqL6QhY4CEyfdrBM5WI4TOJkPZfS/TGZIq4f+Q6uR5Zz/2LaXC6x7PlXGC99mqgBVvdtSSyBPsV0E4Ov2cz80zEj/2j9gueRxhppf839AAAAABJRU5ErkJggg==",dsh:"iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAMAAACdt4HsAAAAJFBMVEVHcExNa/5Na/5Nav1Na/5Na/5Na/5Na/5Na/5Na/5Na/5Na/5wJ/S4AAAAC3RSTlMAx94TQvSsdluSJwUKMW4AAAIOSURBVFiF7VZJgsQgCHTB/f//najRAGI6mTlOc0pUyqIAVamvfe2l2T/6xJLfOUMypRQz/01Jn51yhghw7ATelWoO5tTxcx9ETqY7HSvHB2IdKx2GAOgfTBFMXwtCG/BUFT8+rZbcsQIqnUOAIQcAyO6HRcagR2Vj8k2kdIW3s6n83MRPMqWED/u3KM6o7RhwKNxMZjY2MinIZHYTzGBHNBJxbqxL6flwT/ID/8GBlUpX5wmBiUCiPdUVC3CLcCXQ9QzWFnloEVWM8bPAQv9PXn+kkqaOuK39ZHfUp3e3CC5atwDUfXFPLkXhQljGMIAruL/U2tYVHRizyADw/5JYH456zxQBGECgAMoSEqaup8lSDMArbqhog2rzuOMNBzALAC4Y3RkiJcnh3NgK530qzAEFQUTXRRCBRcG63q07CTGQJtEZK0sl6+JIdxY5qHChg7BszYPaHrWcrt5SWE+gZqzsxoUjASiptxa9rIzbTDrvYVnVMy5fvGnxF274k4JeZ9R64IkJP7vvkiEWPYjyE09+IBjGruZP5+v7TgCyzYiiBxUIv73SeBt9MuzanW+Jqxpkmeg2AVEYt+qF4NL2nTYRTMjWJoqHo9AbGXY3XF8fcUlKvV+Nn7yTtk4paDS5VXL3zmpEbA7H3eWM9lv/ynR3u+1YP4Twrx7ZwO5HE96/0SHq0xL85oX/tX9oPzfJQBauYBFiAAAAAElFTkSuQmCC",goose:"iVBORw0KGgoAAAANSUhEUgAAACgAAAAoCAMAAAC7IEhfAAAAwFBMVEX+/v4AAAAAAAA/Pz+/v78YGBj////X19ckJCT////o6OimpqZ/f3////+YmJi3t7dISEhZWVl/f39kZGQ5OTm/v7+Hh4fIyMh3d3d/f38AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAADnmkheAAAAQHRSTlP+AP8Pb/+K//+t//9Qxv////9u//+B////DwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAtIYeRQAAAXlJREFUeNqdlduygyAMRdNEBJHiXev//+hBBIxa2s7ZD44Z1wSyAxEePwouMRnTl2VvDH0CqaggqSooA9IEF030DizgjYobSBW8VUlnkJ6Q0ZM4mOcSuYPbunLIkOUB+jpeOGfIIoLkwwGxzpAUwN0/3d5IK46UEBNK7AQi32ctxvpICdFpiV5qidziIrZL2Et2mtWOxiwutKnvG7iGoLHdTjY+bFE0xzZWB5rw/sIgoV00opJsv8aBfXiXEcQWpNrxpN6BZQy0DbtEJVDIi+cMhJ0b/VNe28hB6YxUs/A54Q6yAytFa8Pqnb4t3bNYNqkisVyLMSxekKm52ENHqAUHeUHEWsg9Dy7BqYWsmnNCdpYKdsy2c+W/2kUl8nzMUsrN6kF7P8WJLE5XATSONvppY4dmfhViyqNKrR2isHO3o2OX68HamKwfaueB7tp6K/nLAGgafR0AP4+U/JCq6L9jb0taZmfefTQ/fxnNXquZSqfJrF/+Cln9AfPvDLIok0ZtAAAAAElFTkSuQmCC",grok:"iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAMAAACdt4HsAAAAaVBMVEX///8AAABjY2M2Njb4+Pjy8vL7+/stLS0wMDCrq6tfX1+SkpKoqKiysrJPT0+EhITr6+vY2NjNzc0+Pj4fHx/l5eUoKCiMjIwMDAx7e3vExMSioqK9vb1XV1dGRkZpaWkVFRVxcXGamprh3+DVAAABoElEQVRYhe1V2ZaDIAwtreBSq9aKu7X1/z9yZAlgB1vry5wzh/sWws0lIYHDwcHB4a9B42w/2WvTAKFwJxtfIsRx3sPO4rtg3zq8RzsR7Dq97hBvR8FGSU++Z2dTKelPmzjBnsAKPT9KNprsmZOn9Ae2u7340lvE60dsQeLy4sATePxX1xJZAjmaeeAK6OV7OsMZtqoqaXrdbSl8/pDbO24SiIhQtVbdF3ii2A2vdKzo0RdTE849yjNo4dqRn2+nz7jy49NByU/8aO1XQQ46+Ttldl8s7+YDcl/xjeOUm8enUfQbl8eLaJ/la8WH94KoKdzwAqjOQTUvfsqjhLD4qZb0rvgDU7ueZlnWBPQkl9O3/F7RUcXszpCFyoi62JFqfs/s7GHKquhrQ+Ulmg8qIBuwBQz5jda5ooW+PV3sHFb5FwD99bC0RK7lIyZQlQHDTYUdPTPe9KZ8z9kkehQUCibrQUsMy5YI9b6G2UN5MgCtxWVhyGuzJTrNt90zgSeZdyL1TSmRf3KUiH7lJk8YCbd4WSphDc2O78XBwcHhX+MHkowR/Jk9Ot8AAAAASUVORK5CYII=",hermes:"iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAMAAACdt4HsAAAAPFBMVEVzc3Pn5+ccHBszMzMBAQH///8AAAAYGBgLCwscHBxLS0vGxsbX19dfX19+fn7z8/OgoKCysrKGhoaSkpIgp1CAAAAACnRSTlP9////ff//gICA//OAVQAABGdJREFUWIWll4uWnCAMQANUuiXh/f//2gRQAZ1te8rZs6MOXPNOBn7Af60f8Cse/7HUF/xUn76MmIJ3zodM/w6IRDml4uxYgO+CfgBQShnba1U6ESa9IV4BebxXB/lK+QuBfwXI2t6rypOy3n4PIGeX5eTbcN36PwGS3ZcWzS8tLHwLiP5xnDVnQtTnrU7fAJTZT2vtq5eX5v5Ae4v4EaBMe89N8c5mMaoccSKMNiGpED8BjNO6ndKDYUhsZsHwf7SWTVlEm/QBUCoTjE38KvBOGOnIKpJxSkKqpphTjCyQia8AQiJvTMrVGeRHThIgskLGuiL+0Zg0uMTo/ArI/KFqbW+jopTsihGaI8SVirXjS8cAH18AlChGRVB9CRokgkz1tQ5rdDNa/muGohcAeO0L6OGD0+1mXJRDEQe0k7BgQHkBaDf5z27xbD00J8hzPWJrA9Dlu+7AjaCT9m6A9VBpBdRL7H4grAC2CHuAwabvCw8AbAeSXm61JAmf1q4D3ANwZdE4CHUFdN3ZGONefQaMK1pFuFXpn/hZhVFHfbeCeRCGii9GPBd5KLaqI0EpIe+EISDsADo3tNJbsTifh7NXXYYO5hFIvlmqUE+U3EpRV3TIMOLktJHaAapJB1jbKRLRi4V4AQIi+UkH3AFcj0wSo41UKxyvQJMEdrjYd5XqA8AZn9Em0+I8YoYS6MUGLRjtHUprVVY2lO4gzmw1jLg7cujwCkBrpkztK34A0Bsg28f528GbI9MbILFt9hacd8AQwb8BqlUYt2Hi6qx6Beg3ANgY9xa+F6crHegF4Cwbf7Ph5sVWFScjrAAu+Rj6ZHLaYrehVIYugnsC+G2eG5yBSQ1c9Ze6IlkhUsQHgPPBqoQHTmr0PL8tKScF4Ec6LAARN6h1lmqVxuAsQasyeVTWBdC2TePG5YSibgmGQqh7TRiAPgS2+WadYboT6JpQWmltgNCN0AHU63yY/HsCesyco9M16VjM3QgdUHoKzO6Z7Gr9FUy3N5D1TQoHwIdrs+wnTuZcId9hkGEHEErL9QPgzGWCeeUB4CKVt/M2ZjFXyQ3A013oe/UauNRtQE+4kSrsj+SjABScRbfs25pnHW7P+eVChqOaLkEYhbOWtUlbsO8dzqIYJRyg1c9mg96Asmixpi88ClJbukV4OkyXgDVE5BxoVlgaPSxNbwK0/+wJPyLRW5e6q+rcDOvh1TuhUThw8gBcU/aUNrbyZJm5bOCjRfeV2JPxSibsfSvOJohovKYRDM61YdmFU0dNYoUpG8lRXGcldhN3Kw4iFwqbHZCUwlJ6j7TJSWWe09k6EGEnKyJVUSCTwrudkpFMlARxcQV09dMUNO5g/7KYMgVODVAn1038KGkVCh2zybR1dCiltJ2LteKR3obR1B+/2u5O5NhLKJ360GuRYLXc2QMfgLsPmNrV9px4e7cBNw0Y64/v4UbIPKy2ccenAx4tV10/hBnwBeFe47zj4V3rwg+8haJ92Fc5L+DrN9ijZSiX90rqAAAAAElFTkSuQmCC",kilo:"iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAMAAACdt4HsAAAAIVBMVEVHcEwjHx8jHx8jHh4jHx8iHh8iHh8jHh8iHh8iHh8iHyDjf9OoAAAACnRSTlMAsPEiEYbJOVyZGSk2swAAAb9JREFUWIXtl4FuwyAMRAMGbPL/HzzbEEozCoGoWqftIlVA6dOVmAvZ9pvaPgRgl/QAWLMkewCsQVgQKiEBYFsQ/AM+FeBEp6bLugJwngvMaw+lSfwrR6nu/NlmE2C4F1CaFPgbLwCfdk04E14B9heA3Z4ILQD0AHugyw4c//PA+1UBFERqwY0A6sBGz4ryqV4AEcHrKgwB6iDHBd+C6tbRhAMekItToppNEw4OPRGSg2t3oUmYcWA9sWI4/jRI1+s8aWEPAK1KpGD40kII3Cg2pisxy/QA/UrM9fhWB464/Eh7IE2UydKoRD1AM1BKopyC5Xdk4jSguYiJlh6obgBo1cGWcZwP0RP2Aa06UGG0ssM5bKALeOkAj21aEQYOMPLWoW+AKpYGDgB566bl5EykqMlqh6X8ABTpkykSU9CHid34AGggE9/JDYeApoMMkJVYd2AuApIDkmVTwZKDPRSRKwApZDI8FrsOYjq/6pOlTiRrhWcIAbuFtKXTZ1FK5TL0vDrtPEDxYGtAGroM4OnVcTqVMsR8Or8EqBPw2P7gW8ekmUg7DujPg58Zqn8YcPOl6/Zr3+KL514BbujnAV/7bDoRY90RwQAAAABJRU5ErkJggg==",kimi:"iVBORw0KGgoAAAANSUhEUgAAABwAAAAcCAMAAABF0y+mAAAAwFBMVEUHBwgUFRb+/v4jKi8sMzoAAAAcIScYHSFnaWp1d3jX2NjJysqFh4jm5ue2t7ioqalFR0iWl5gxOUEVFxlTVFQYGhsWGRoDBAQvOEECAgIUFBQHCAoFBQUxOkI0Q0M+QkYuNj+/wMF/gIE0OkZfX2BfYWIxNj8gICAhISEgICAhHx8NEBEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAB0Xk54AAAAQHRSTlP+/v///gH/////////////////lf/YMtCWlhCxMrER/9j//yz//zm/nBCkowAAAAAAAAAAAAAAAAAAAAAAAAAAX09ingAAAUJJREFUeNptk+mWgyAMhRNZJICitXs709nX93+/ISzanun95clHEpKLoKI+9k9SSsHSWrctbqYtx0Gpx4fV6paxpgQjk/8ZwukY4f4eg6iTgtcrJi4XMTOAM+xnNvRNlDVtYXCAek/q3EjEvDMF7qAwz1lN1xsabUOFQmammdUjrmvhxOTofW8zHGBRugvFoPOGnlPtMGemGUpS1/t3cvwVZqiFrQ1tjOA62AYL1FoGMqHLU4ocLZlxZytuScaninYcSksE3qeoUwyyHmDGMO7aNcsYuB5d45hFyD7I0rKvLQWk/SeLdBzihdIBG9IBXCCm9YW3Ibd0shhe/KO0BE4ZRktY4KZ4a3gRJPMMWRuYqu9gUkmPleEEW7xyQQpcEnEL6hduVRF+xdd33N1nn/w0lTrcYz/f6cUrdT7sbln5Hf4A2ckPZIfgHfYAAAAASUVORK5CYII=",kiro:"iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAMAAACdt4HsAAAAkFBMVEWQRv////8AAACMPf+NP/+PRP+JNv+GLv+OQv+IM/+KOf/07f/5+fn8+f+5kP+/m/+1i//Nzc2bWf/Xwf+xg/+dXf/cyf/59P/h0f/RuP+se/+qd//KrP+ncP/Osv+VTv/t4//o2v/BwcHX19eKioqioqJVVVXs7OwODg5dXV2urq5wcHDh4eGgY//Fo/+jaP/mgipuAAABt0lEQVRYhe1W23KCMBBlE5KQKKKAeMF6rfZm6f//XUGsgxSyi53pE+dliTPnwO7ZrOs4PXr8B4QnxMNkVyoTTqeukvwROtdxMoMC/nykTdfv8FTgQwUL6XZ7fTiAGpa6A9+kdXqOlaK//6mBD7CmKohNIx8gMDQBtW0RgNCj8N1xGx+2pCTULwMqVhDM9JorWGJH8NJEFgEg3IxaBvvJJRz25TFAr0XNw2fGjoUMY6fLOZGYQM0DliMPpzy8FOcBWgSzqvKHhcAQ4DUPZS6ogEzsAiFWRb1rSuHtJwVIsU7Q9yYcGXvPw4Sxj/KHESagasYfzpdwngDNR2HADkzA+/yjgOUq0gTu26ABY6SINRd/I7XPFCERPmzsjcQDTACZSWqG8Lf2u8BH2AdE9sGsfUzA3slujPHBsdaQZxgfKYGLlgDrQ12a0G4FR8aJ4Fm0jtubKUJHquDGyPZKIG14hZy38RPajqFb/xs92qLUKhATlzW5a+avqEvS3YVY3JaNjL4iqVsVB0u1vD6mqINVhezSSvNYuY4sJoS/Nt3WRKOc6UaVuyU3X6HqvKgWS/btmehejx6P4xuEtBQb41cVZgAAAABJRU5ErkJggg==","mistral-vibe":"iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAMAAACdt4HsAAAAWlBMVEVHcEzdBAb/ggPfBAT/hQP/lwLbAwjIABrLARf/rgHFABz/hAPGABzEAB37UA//rQH6UA/7Tw/7ggDEAB37UA//ggThBQD/rwH6TQ//gwPgAAD/ngLQAhTiBQB30kzeAAAAEnRSTlMA2XFnXaBUc5lzhNjrpnPc29q2zZkpAAAAvElEQVRYhe2SwQ6CMBBEgVYoBUUjIEX5/99U0mkPa1YNJgbJPi6d2c1rDySJIGwOXYKlC+UFcIId5o0I1iy4Aq11Nn9h8DjPja4w5wRZR4g3++ic84dqsaD7ThARwQuBI0QB6TnBYSC0HloPJ07QfshRBCsWFKOnDwXymCMb5JQT9CAUIUcB8s8FExFMG36Bmjz8C7BABbnxpDeAbBSwZKFGthDYM0O4Yc/MaxGsSJAXDMmbBfX8MwrCv3IHTWBri0Dy7JIAAAAASUVORK5CYII=",muse:"iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAMAAACdt4HsAAAAwFBMVEUAAAAAhP4AaOkAd/cAfv4AAP8A//8Ag/4AVf4Agv8Ag/4AZ+cAg/4Ag/4Ahv4Agv8Aqv8AZ+YAZ+cAZ+4AZucAevwAZ+YAaOoAd/YAd/YAZdEAWNUAP78AdPMAl/4AefkAf38Ac/EAV64Af78AP/8A/wAAv/8AbbYAAH8AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABJtDxRAAAAQHRSTlMA/Pz8BgEBzwOQT24wshZvAyqwEJIsSs6OzwsLBLMGTAJuBQQEAQQHAgAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAFk2YbQAAA3NJREFUeNrtV9mSozAMVIJsDIQbArmv2eP/v3BtbPnKUfuwT1ujmZohYDVSqyU7AN/2bf/efoh9fzjsj+zFM4ZnlL/sgztDe3mPn3Hk5spevHLfb4thGIptLz9f/WecAeZ1ltV5FbzIMxSwH6a1saEFdMvk5SZbGStHiffCH7BY+zb0QAgcRL3yLEMQT/FD261Dm1qTLkJVrgJLNxBlIaCd1k9WgOK8gSpdxZaHCAjt+pUVKjPPP/URhB//YVq/QWgATfxlvqnG3HLpZ4Hg8u+KovDY2AIYl/qsCd2YMFIE0tQRtta9Xe56hLa1pU0KEdFFlMnoiABKoBPA2EK9Kyml3JvaO06JSA4D+f8yUbEvh5DElAkYNUKJwIMKTAfLCxMBwhwUDSEPQxgsYXuvd+ztteKLh6rTIaT6Q0/aDfTJYG+ZvBBdVtq5K6WLdQ8sFFc/WTWISPemEqXK4TglJgAey/tmaxnNB2IhrVTN7SIexYlpYmjs7jH2hmiUFderpigDuUhK0G8KP4cGSiMmuJ4ShZDEeeLyksQlcQ2f1qRn3CXKZA0fIU9ab4TQhfgIo85hhHHxT3Z9GKSgHnJddQwjJBJuGuAUlhqJpXqbWJmyYIEmoYZZA8zQ+wkw8zzFe2d5DAEyw+JJA4RiI45UmWyr9z4CNytK0Bwmo08BpwSk0h62JwafBVJz+gag9Nqtdzw+nt8B2j9BL76GeiVTNxlJLfF5jABWPoAbw0tYri2l2K6e0N8ByApkFABGI7O1qzhU7wDsvJGthkZUg0miU/AxgP5vZw63CdTEq5s5MokvWma0DNGEtRJSI9OxQjwmrZ3EF1NGm+/ZjMLa7jzc27k6g3C669vUKyWtV33JmEADrBBFsPfKhpU/SvNCXFmDmJo8TTnlFZNGBC6AnrYfSxIL4Te58LcNVI5V2nGzTe8dQ/JoEAMzTSNjGHsYZ/seyNyxwe3edXyAYCoJst0usYkCbJ5PD1rDoTWwdQir5c+SgeSnfvK3EgoRbklgxDT3kvjgr7KYIwQtFbnNhAjla3/gPIxhdTIL5aEv93io8bW/RBBw2en8FQ2zPezJgyfm5YJR1hv4cBrm0F/mZQTt5tFf+JNBc66qSp5IefPpNP0l36XtR3jgRdItbz4f56+N9YhexBjnnP3NVwK1krHvr0b/lf0BgOcniCUtURoAAAAASUVORK5CYII=",openclaude:"iVBORw0KGgoAAAANSUhEUgAAABAAAAAQCAYAAAAf8/9hAAAACXBIWXMAAAsSAAALEgHS3X78AAACiElEQVQ4EaVTzU8TURCf2tJuS7tQtlRb6UKBIkQwkRRSEzkQgyEc6lkOKgcOph78Y+CgjXjDs2i44FXY9AMTlQRUELZapVlouy3d7kKtb0Zr0MSLTvL2zb75eL838xtTvV6H/xELBptMJojeXLCXyobnyog4YhzXYvmCFi6qVSfaeRdXdrfaU1areV5KykmX06rcvzumjY/1ggkR3Jh+bNf1mr8v1D5bLuvR3qDgFbvbBJYIrE1mCIoCrKxsHuzK+Rzvsi29+6DEbTZz9unijEYI8ObBgXOzlcrx9OAlXyDYKUCzwwrDQx1wVDGg089Dt+gR3mxmhcUnaWeoxwMbm/vzDFzmDEKMMNhquRqduT1KwXiGt0vre6iSeAUHNDE0d26NBtAXY9BACQyjFusKuL2Ry+IPb/Y9ZglwuVscdHaknUChqLF/O4jn3V5dP4mhgRJgwSYm+gV0Oi3XrvYB30yvhGa7BS70eGFHPoTJyQHhMK+F0ZesRVVznvXw5Ixv7/C10moEo6OZXbWvlFAF9FVZDOqEABUMRIkMd8GnLwVWg9/RkJF9sA4oDfYQAuzzjqzwvnaRUFxn/X2ZlmGLXAE7AL52B4xHgqAUqrC1nSNuoJkQtLkdqReszz/9aRvq90NOKdOS1nch8TpL555WDp49f3uAMXhACRjD5j4ykuCtf5PP7Fm1b0DIsl/VHGezzP1KwOiZQobFF9YyjSRYQETRENSlVzI8iK9mWlzckpSSCQHVALmN9Az1euDho9Xo8vKGd2rqooA8yBcrwHgCqYR0kMkWci08t/R+W4ljDCanWTg9TJGwGNaNk3vYZ7VUdeKsYJGFNkfSzjXNrSX20s4/h6kB81/271ghG17l+rPTAAAAAElFTkSuQmCC",qwen:"iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAMAAACdt4HsAAAAwFBMVEVHcEz+/v9lR/NmVvVnN/BpK+6kmfjq6P1zaPeEevh7cfiPh/nd2v3NyfxfIO9bRvRnRPJYMfLEv/uGavRdC+29svlkRfNxXvVmUfRmV/VsV/V+d/mWlPuCfPmNh/oAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACGcyiaAAAAQHRSTlMA///+//3//////v//////W///////xBKUvDhYVZjMAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA+mQ30gAAA2ZJREFUeNqdl+liqyAQhcMAKi4Ytyy2t+//mBcEZsAliZn+alq+HOYMR7lcdutZFMVQlqVSf/fLF3XlBTeI0iL+vgFwxYB7hJrPr3+0Ocs4Ek6vv0PGmJVgCQbxcxbwBLOe9ZbgECfXzzBZAOM8EP6d7OAigLG6RcQP1q+rV95eu8YBWAUkYpkJpSpTma0XBBj8ejZ5wB7ieDoeXR4AAgGBUHqCQcyHFlYMdwBEWIuosgPADQXkHewREPG7b6HIggAOkBLW+ziwsPYKmg5ghSiKZB/xdDxvvkTWeIIQAjYID/EqyMonV+azwRTPegeY+OCqDPteqnIdXHxQKGHmbR12DlOQ8K5yOmRWWvi4V33zGUCVFD+ctxNJ6D+S0BdzLIC34Q81NxI+IPAnzq4DoP9D9omEjAcP7t4fmkDRv+9jzh9koSsoEV69l1DxS9IBW6LBUzgof+oPiwT4FlgJZKUW0pUIBdCaIqri940EALJSiGgpTXSD1ZMJyxg4gEArxz2C6GusPOPzWoJRiVYquQW0iuVUJrMpAwIAKM1GIdeELnWmaa+X1En7JZinmZYrAiVNUEkS7gEAmOjMrJephM0stSsr03/rR5QAltD1KG47za6PbqNkZTQGZgM4JFOH2dGmVvpWkZVxFzStggJZqZWw6tUQ91Gh7hZabFRqpXdLk5W0Cc2ShwWqTKwM87ZjpURZ5TJS2a6VYeI0KtQoAb+ySxuVWIkjv7FSo4X+UIFq+r6xP5EEVCDk2kogC/FguII4GRFALXNWjmhht31WRclIAJlYKcnCKBz8+jgZCSBGDFgjYcSOadgA4hMdAWSwMq+0JjlxOjnCdXMWHECMzsq8bjQ2pIkFeECSam5112lTo1uWN/0QB+WaMG+Os5h8YtVewIQzNOkVILLQJcryWZIYRgCghRqjxb2KPG/P+N3OZ2KdAOo+o4MhA4DvvxstALUWIPGXEdNtPrii8HXuGgEVWYj5djt6w+bRKQ0dRAENPmng6CV5NgC2EkAWUkI/jm8ZbRY9eGrz/RmdQsrHV/ec1kyRLa3dLNEQUrhdX92Urusa/Xt3pcOjXp68vLlTaY+kf1CdvQFqjqGwSLidvsDaU9mMMtT5W7AU1kIpXRMe56+w8zhNJOCbS/RNUl2/AVxo/UEH/wOqnTraa+AMXgAAAABJRU5ErkJggg==",trae:"iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAMAAACdt4HsAAAAXVBMVEUAAAAAAAEy8Iwt2H40+JAz844XbkArzngFFw00+5Iae0gXcEEowXEnuWwz95EZeEYbg00WaT4TXjcgmFkv4YMio18IKBcx6ogKLxsdjVICCAUls2khnVwEFAsqyXU9E9qaAAAA+klEQVRYhe2VjQ6CIBCAL1TsCintv7T3f8zwdDYXKmfLmvG5CRvcNw7whIUb0MlEgu74/1nBDFL4/gp8Cr8gcN3EnnlOAljug0GSXgFGQ+i4XyCGiKYQ6PAVTbgJdCrlmp7yVbfEQTsJsPPENs6Cjpu0Ygqeg/VcpgCO28aUjxBAccLKABBjwhaY+EiQwcRrESZMAZxNvOlfgOKFCBVTcA3KMEzNlFtY9nJuCmAMmFEKxoA7/iZCQPFkoHj2MULWHKMccw/evkgtegRQjVJLFYn5MbUo7kqpeyrtpNbP2QJaCkpVVWwFxYJmlbSPCFhl3QLvx+LxeDzz4QGP6BL0jA91VAAAAABJRU5ErkJggg==",zcode:"iVBORw0KGgoAAAANSUhEUgAAADAAAAAwCAMAAABg3Am1AAABamlDQ1BJQ0MgUHJvZmlsZQAAeJx1kL1Lw1AUxU+rUtA6iA4dHDKJQ9TSCnZxaCsURTBUBatTmn4JbXwkKVJxE1cp+B9YwVlwsIhUcHFwEEQHEd2cOim4aHjel1TaIt7H5f04nHO5XMAbUBkr9gIo6ZaRTMSktdS65HuDh55TqmayqKIsCv79u+vz0fXeT4hZTbt2ENlPXJfOLpd2ngJTf/1d1Z/Jmhr939RBjRkW4JGJlW2LCd4lHjFoKeKq4LzLx4LTLp87npVknPiWWNIKaoa4SSynO/R8B5eKZa21g9jen9VXl8Uc6lHMYRMmGIpQUYEEBeF//NOOP44tcldgUC6PAizKREkRE7LE89ChYRIycQhB6pC4c+t+D637yW1t7xWYbXDOL9raQgM4naGT1dvaeAQYGgBu6kw1VEfqofbmcsD7CTCYAobvKLNh5sIhd3t/DOh74fxjDPAdAnaV868jzu0ahZ+BK/0HFylqvLiAv9gAAADAUExURQYGBxIUFP7+/uXl5QAAADU2NicoKJaXl9TV1Xd3eAEBARMVFri4uVdYWGpqaqmqqkdHRwAAAQECAoeIiAAAABQWFxMWFxQVFxIZGcfIyB4gIB4fIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAHKHjzMAAABAdFJOU/7+//8C///////S0v//////QZv/pqabQRT///8AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAxJbO+AAABLUlEQVR42r1Wa2+DMAy8jBAeKbS8of3//3Oh06bY6epYk3bfjO8wOWMrsAHb6o0Iv24nF9bui8nEsp+C3Zts+D0IFqPAYrEZFTasOsEKrxN4GCWQmYAouP+S+n6KqaBo4OoorB2YoPogqA0ucdzAvBeUaOLwkpyBCooeJYkfqcCVEcIH17Ggwwu7KEjBKjLsh0G965gB/H0UIV9QA97zQ/rKHJX4PXUUEt8RRx1EHMxRqcAU86/y+2/MUfEIpMU3uQBp8STzSYsPme9IizMcJUPTy/xG6SgdGtlR/MnRStti4BEP7f1Fi9nQdIVQkA2No2snFfChOQQB34s925zpX0WWBpJFjH9Eq6WPOsGIQScYYGcNfz7vGopTtM/LSX6N+es2Y+0wZlRpx+HkfgLiug1QIIL0pAAAAABJRU5ErkJggg=="};
 const PRESET_NAMES={grok:"Grok CLI",muse:"Muse CLI",hermes:"Hermes Agent",kimi:"Kimi CLI",qwen:"Qwen Code",droid:"Droid",kiro:"Kiro CLI",goose:"Goose",amp:"Amp","mistral-vibe":"Mistral Vibe",crush:"Crush",cline:"Cline",kilo:"Kilo CLI",continue:"Continue",devin:"Devin CLI",trae:"Trae CLI",zcode:"ZCode",dsh:"Deep Agents",openclaude:"OpenClaude"};
 const PRESET_ALIASES={antigravity:"agy","cursor-agent":"cursor","π":"pi","grok-cli":"grok","muse-cli":"muse","github-copilot":"copilot","oh-my-pi":"omp","kimi-cli":"kimi","qwen-code":"qwen","kiro-cli":"kiro",vibe:"mistral-vibe",kilocode:"kilo",cn:"continue","trae-cli":"trae",deepagents:"dsh","open-claude":"openclaude","open-code-2":"opencode2"};
 const agentKey=a=>{const id=String(a||"").trim(),name=id.split(/[\\/]/).pop().replace(/\.(?:exe|cmd|bat)$/i,"").toLowerCase();if(PRESET_ALIASES[name])return PRESET_ALIASES[name];if(name.startsWith("grok-"))return "grok";if(name.startsWith("muse-bin-"))return "muse";return ((BRANDS[name]||PRESET_NAMES[name])&&name)||(/^(?:sh|bash|zsh|fish|nu|pwsh|powershell|cmd|shell)$/.test(name)&&name)||id;};
 const agentName=a=>{const key=agentKey(a);return BRANDS[key]?.[0]||PRESET_NAMES[key]||key;};
 const cleanTitle=title=>String(title||"").replace(/^[\s\u2800-\u28ff\u2700-\u27bf\u25a0-\u25ff·*]+/u,"").trim();
 const sessionAgent=s=>{const id=agentKey(s.agent);if(id&&!/^(?:sh|bash|zsh|fish|nu|pwsh|powershell|cmd|shell)$/i.test(id))return id;const foreground=agentKey(s.foreground);if(BRANDS[foreground]||PRESET_NAMES[foreground])return foreground;const title=String(s.title||"").toLowerCase();return ["claude","codex","agy","opencode","cursor","grok","muse","copilot","hermes","kimi","qwen","droid","kiro","aider","goose","mistral-vibe","crush","cline","kilo","devin","trae","zcode","openclaude","opencode2"].find(a=>title.includes(a==="agy"?"antigravity":a))||(title.split(/[^\p{L}\p{N}_-]+/u).some(word=>word==="pi"||word==="π")&&"pi")||"";};
 M.agentKey=agentKey;M.agentName=agentName;M.sessionAgent=sessionAgent;M.cleanTitle=cleanTitle;
 M.agentIcon=(agent,{el,icon})=>{const id=agentKey(agent),brand=BRANDS[id];if(!id){const i=icon("terminal");i.setAttribute("class","agent-icon");return i;}if(LOGOS[id]){const b=el("img",undefined,`agent-icon logo ${id}`);b.src=`data:image/png;base64,${LOGOS[id]}`;b.alt="";b.setAttribute("aria-hidden","true");return b;}if(!brand){const b=el("span",[...id][0].toUpperCase(),"agent-icon custom");b.setAttribute("aria-hidden","true");return b;}const ns="http://www.w3.org/2000/svg",svg=document.createElementNS(ns,"svg");for(const [k,v] of [["viewBox",`0 0 ${brand[1]} ${brand[1]}`],["class",`agent-icon ${id}`],["aria-hidden","true"]])svg.setAttribute(k,v);for(const [d,...flags] of brand[2]){const path=document.createElementNS(ns,"path");path.setAttribute("d",d);path.setAttribute("fill","currentColor");if(flags.includes("e"))path.setAttribute("fill-rule","evenodd");const o=flags.find(f=>f[0]==="o");if(o)path.setAttribute("fill-opacity",o.slice(1));if(flags.includes("layer"))path.setAttribute("class","layer");svg.append(path);}return svg;};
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
  let latestDoneEntries=[];
  const doneClearBtn=button(t('Clear'),()=>{if(latestDoneEntries.length){clearEntries(latestDoneEntries);draw();}},'text-button agents-clear-btn');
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
     latestDoneEntries=sortEntries(buckets.done,false);
     renderSection('done',t('Done'),'done',latestDoneEntries,doneClearBtn);
    }else latestDoneEntries=[];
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
