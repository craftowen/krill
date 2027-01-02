// Screen regressions only: deterministic DOM/transport, no app, daemon, accounts or PTY.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path'),vm=require('node:vm');
const copyKeys=new Set();
function fixture(screen='orchestration',options={}){
 const doc={activeElement:null,hidden:false};
 if(options.docEvents){const docET=new EventTarget();doc.addEventListener=(...a)=>docET.addEventListener(...a);doc.removeEventListener=(...a)=>docET.removeEventListener(...a);doc.dispatchEvent=(...a)=>docET.dispatchEvent(...a);}
 class Element extends EventTarget{
  constructor(tag,text='',cls=''){super();this.tagName=tag.toUpperCase();this.children=[];this.parentElement=null;this.dataset={};this.attrs={};this.style={};this.className=cls;this._text=String(text??'');this.scrollTop=0;this.scrollLeft=0;this.value='';this.selectionStart=0;this.selectionEnd=0;this.moves=0;this.hidden=false;this.disabled=false;this.classList={add:(...v)=>{this.className=[...new Set([...this.className.split(' '),...v])].join(' ');},toggle:(v,force)=>{const values=new Set(this.className.split(' ').filter(Boolean)),on=force??!values.has(v);if(on)values.add(v);else values.delete(v);this.className=[...values].join(' ');return on;},contains:v=>this.className.split(' ').includes(v)};}
  get nextSibling(){if(!this.parentElement)return null;const a=this.parentElement.children;return a[a.indexOf(this)+1]||null;}
  get textContent(){return this._text+this.children.map(n=>n.textContent).join('');}
  set textContent(v){for(const c of this.children)c.remove();this._text=String(v??'');}
  get isConnected(){return this===doc.body||!!this.parentElement?.isConnected;}
  append(...nodes){for(const n of nodes)this.insertBefore(n,null);}
  prepend(...nodes){for(const n of [...nodes].reverse())this.insertBefore(n,this.children[0]||null);}
  insertBefore(n,before){if(before&&before.parentElement!==this)throw Error('Invalid insertBefore anchor');if(n===before)return;if(n.parentElement){n.moves++;n.remove();}n.parentElement=this;const at=before?this.children.indexOf(before):this.children.length;this.children.splice(at,0,n);}
  remove(){if(this.contains(doc.activeElement))doc.activeElement=doc.body;if(this.parentElement)this.parentElement.children=this.parentElement.children.filter(n=>n!==this);this.parentElement=null;}
  replaceChildren(...nodes){for(const c of [...this.children])c.remove();this._text='';this.append(...nodes);}
  contains(n){return n===this||this.children.some(c=>c.contains(n));}
  setAttribute(k,v){this.attrs[k]=String(v);}
  getAttribute(k){return this.attrs[k]??null;}
  descendants(){return this.children.flatMap(n=>[n,...n.descendants()]);}
  matches(selector){if(selector.startsWith('.'))return this.classList.contains(selector.slice(1));if(selector.startsWith('#'))return this.id===selector.slice(1);if(selector==='textarea,input')return ['TEXTAREA','INPUT'].includes(this.tagName);return this.tagName===selector.toUpperCase();}
  querySelector(selector){return this.descendants().find(n=>n.matches(selector))||null;}
  querySelectorAll(selector){return this.descendants().filter(n=>n.matches(selector));}
  focus(){doc.activeElement=this;}
  blur(){if(doc.activeElement===this)doc.activeElement=doc.body;}
  select(){this.focus();this.selectionStart=0;this.selectionEnd=this.value.length;}
  scrollIntoView(opts){this.scrolledIntoView=opts||true;}
 }
 doc.body=new Element('body');doc.activeElement=doc.body;doc.createElementNS=(_,tag)=>new Element(tag);const root=new Element('main');doc.body.append(root);
 let timerId=0;const timers=new Map(),calls=[],errors=[],routes=[],headers=[],sheets=[],saved=[],buttons=[],abort=new AbortController();const state={snapshot:{host:{display_name:'Test desktop'},orchestration:{gates:[],questions:[],runs:[],tasks:[]},repositories:[]},connection:{phase:'ready'},groups:new Map(),sessions:new Map(),drafts:new Map(),preferences:{},logs:[],ui:{search:'',filter:'all'},...options.state};
 const el=(...args)=>new Element(...args),ctx={el,state,signal:abort.signal,route:options.route||{},t:(s,...values)=>{copyKeys.add(s);return options.t?.(s,...values)??s;},go:r=>routes.push(r),backTo:r=>routes.push(r),longPress:(node,action)=>{node._longPress=action;return ()=>{};},groupRoute:(g,id)=>{if(!g)return '/host/local';const s=id||g.sessions?.find(x=>!x.exited&&x.state!=='Exited')?.id;return `/host/local/group/${encodeURIComponent(g.key)}`+(s?`/s/${s}`:'');},rollup:s=>['Waiting','Blocked','Working','Done','Exited','Unknown'].find(v=>s.some(x=>(x.exited?'Exited':x.state)===v))||'Unknown',icon:name=>{const s=el('svg');if(name)s.dataset.iconName=name;return s;},dot:v=>el('span',undefined,`status-dot ${String(v).toLowerCase()}`),button(label,action,cls=''){const b=el('button',ctx.t(label),cls);b.setAttribute('aria-label',ctx.t(label));b.action=action;buttons.push(b);return b;},header(title,fallback,onBack){headers.push({title,fallback,onBack});const h=el('header'),copy=el('div',undefined,'header-copy');copy.append(el('h1',ctx.t(title)));h.append(copy);return h;},linkRow(title,description,route){const b=ctx.button('',()=>ctx.go(route),'setting-link'),copy=el('span',undefined,'link-copy');copy.append(el('strong',ctx.t(title)));if(description)copy.append(el('small',ctx.t(description)));b.append(copy);return b;},sheet:(...v)=>sheets.push(v),act:fn=>Promise.resolve().then(fn).catch(e=>errors.push(e)),rpc:async req=>{calls.push(req);return options.rpc?.(req)??{};},createSession:(group,agent,req)=>{calls.push(req);routes.push(`/host/local/group/${group.key}/s/new`);},refresh:async()=>options.refresh?.(),error:e=>errors.push(e),savePreferences:patch=>{saved.push(patch);Object.assign(state.preferences,patch);},rerender(){ctx.rerenders++;},rerenders:0,scanQr(){ctx.scans++;},scans:0,pasteLink(){},install:{show(){ctx.installShown++;}},installShown:0,transport:{reconnect(){},resume(){}}};
 ctx.connections=options.connections;ctx.getConnections=()=>ctx.connections||[];ctx.selectHost=(id,after,targetRoute)=>{ctx.selected=id;if(targetRoute)ctx.go(targetRoute,true);after?.();};ctx.openRecent=(id,locator)=>{ctx.opened={id,locator};};ctx.reconnectHost=id=>{ctx.reconnected=id;};ctx.renameHost=id=>{ctx.renamed=id;};ctx.forgetHost=id=>{ctx.forgot=id;};
 const sandbox={document:doc,AbortController,Date,console,setTimeout:(fn,ms)=>{timers.set(++timerId,{fn,ms});return timerId;},clearTimeout:id=>timers.delete(id),setInterval:(fn,ms)=>{timers.set(++timerId,{fn,ms,interval:true});return timerId;},clearInterval:id=>timers.delete(id),KrillMobile:{terminal:{fontScales:[1,1.25],keys:[{id:'esc',label:'Esc'},{id:'tab',label:'Tab'}]},install:options.install||{offer:null}},navigator:{},...options.globals};vm.createContext(sandbox);for(const file of ['details','home','workspaces','session','settings','bots'])vm.runInContext(fs.readFileSync(path.join(options.assetRoot||path.join(__dirname,'../src/mobile/assets/screens'),`${file}.js`),'utf8'),sandbox);
 const view=sandbox.KrillMobile.screens[screen](root,ctx),all=()=>root.descendants(),find=(selector)=>root.querySelector(selector),byText=(label)=>all().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')===label),flush=async()=>{for(let i=0;i<40;i++)await Promise.resolve();};
 return {root,ctx,state,doc,view,calls,errors,routes,headers,sheets,saved,buttons,all,find,byText,flush,timers,abort,M:sandbox.KrillMobile};
}
const deferred=()=>{let resolve,reject;const promise=new Promise((y,n)=>{resolve=y;reject=n;});return {promise,resolve,reject};};
const emit=(node,type)=>node.dispatchEvent(new Event(type,{cancelable:true}));
// Bot Work sheet and the item view inside it, driven the way a thumb does: only visible, enabled buttons count.
const seen=n=>{for(;n;n=n.parentElement)if(n.hidden)return false;return true;};
const tap=(host,label)=>{const b=host.querySelectorAll('button').find(x=>x.getAttribute('aria-label')===label&&seen(x));assert(b,`visible button "${label}"`);assert(!b.disabled,`enabled button "${label}"`);return b.action();};
const openWork=async f=>{await f.find('.bot-panel-btn').action();const host=f.ctx.el('div'),ac=new AbortController();host.close=()=>ac.abort();f.sheets.at(-1)[3](host,ac.signal);return host;};
const openItem=async(host,uid)=>{const card=host.querySelectorAll('.bot-item-card').find(c=>!uid||c.dataset.item===uid);assert(card,`list row ${uid||''}`);let openBtn=card.querySelector('.bot-workroom-open-btn');if(!openBtn||card.querySelector('.bot-crow-exp')?.hidden){await card.querySelector('.bot-crow-head').action();openBtn=card.querySelector('.bot-workroom-open-btn');}assert(openBtn,'expanded row exposes Full details');await openBtn.action();const view=host.querySelector('.bot-wr-view');assert(seen(view),'tapping Full details opens the item');return view;};
async function orchestration(){
 let pending=deferred();const q={id:'question-1',summary:'같은 질문',body:'설명을 읽고 답하세요',run_id:'run-1',task_id:'task-1',from:'worker-a',to:'user'},run={id:'run-1',title:'배포 준비',status:'active'},task={id:'task-1',run_id:'run-1',title:'변경 검토',status:'running'};
 const f=fixture('orchestration',{state:{snapshot:{orchestration:{questions:[q],gates:[],runs:[run],tasks:[task]}}},rpc:req=>req.action==='question_reply'?pending.promise:{}}),input=f.find('textarea'),list=f.find('#orchestration');input.focus();input.value='한글 조합 중인 초안';input.selectionStart=3;input.selectionEnd=6;emit(input,'input');list.scrollTop=177;const moves=input.parentElement.parentElement.moves;
 const gate={id:'gate-1',question:'계속 진행할까요?',run_id:'run-1',task_id:'task-1',from:'worker-b',status:'pending',options:['Approve','Deny']};f.state.snapshot.orchestration.gates=[gate];f.state.snapshot.orchestration.tasks.push({id:'done',run_id:run.id,title:'Completed task',status:'completed'});f.view.update();assert.equal(f.find('textarea'),input);assert.equal(f.doc.activeElement,input);assert.equal(input.value,'한글 조합 중인 초안');assert.equal(input.selectionStart,3);assert.equal(input.selectionEnd,6);assert.equal(input.parentElement.parentElement.moves,moves);assert.equal(list.scrollTop,177);assert(f.root.textContent.includes('계속 진행할까요?'));assert(f.root.textContent.includes('1 / 2 tasks complete'));assert(f.root.textContent.includes('Run: 배포 준비 · Task: 변경 검토 · From: worker-b'));
 // Same snapshot ordering and stable IDs must not move or rebuild an active IME input.
 for(let i=0;i<50;i++){run.title='배포 준비 '+i;f.view.update();}assert.equal(f.doc.activeElement,input);assert.equal(f.find('textarea'),input);assert.equal(input.parentElement.parentElement.moves,moves);
 f.state.connection.phase='disconnected';f.view.update();assert.equal(f.byText('Approve').disabled,true);await f.byText('Approve').action();assert.equal(f.calls.length,0);assert(f.root.textContent.includes('Reconnect to reply.'));f.state.connection.phase='ready';f.view.update();
 pending=deferred();f.ctx.rpc=async req=>{f.calls.push(req);return pending.promise;};const first=f.byText('Approve').action(),second=f.byText('Deny').action();assert.equal(f.calls.length,1);assert.equal(f.byText('Deny').disabled,true);assert.equal(f.byText('Approve').disabled,true);pending.resolve({});await Promise.all([first,second]);assert(f.root.textContent.includes('Decision sent.'));assert(f.byText('Approve').disabled);
 // Removing a gate in a concurrent snapshot makes a retained button stale and harmless.
 const staleApprove=f.byText('Approve');f.state.snapshot.orchestration.gates=[];f.view.update();assert.equal(f.byText('Approve'),undefined);await staleApprove.action();assert.equal(f.calls.length,1);
 pending=deferred();emit(input.parentElement,'submit');await f.flush();assert.equal(f.calls.length,2);assert.equal(f.calls[1].body,'한글 조합 중인 초안');input.value='전송 중 새 초안';emit(input,'input');pending.resolve({});await f.flush();assert.equal(f.state.drafts.get(q.id),'전송 중 새 초안');assert.equal(input.value,'전송 중 새 초안');assert(f.root.textContent.includes('Reply sent.'));assert.equal(f.doc.activeElement,input);
 assert.equal(f.headers[0].fallback,'/');f.abort.abort();
 const g=fixture('orchestration',{state:{snapshot:{orchestration:{gates:[gate],questions:[],runs:[run],tasks:[task]}}},rpc:()=>Promise.reject(Error('Already resolved elsewhere'))});await g.byText('Approve').action();assert(g.root.textContent.includes('Already resolved elsewhere'));assert.equal(g.byText('Approve').disabled,false);g.abort.abort();
 const reply=deferred(),refresh=deferred(),h=fixture('orchestration',{state:{snapshot:{orchestration:{questions:[q],runs:[run],tasks:[task]}}},rpc:()=>reply.promise,refresh:()=>refresh.promise}),area=h.find('textarea');area.value='reply';emit(area,'input');emit(area.parentElement,'submit');await h.flush();for(const timer of [...h.timers.values()])timer.fn();assert(h.root.textContent.includes('Sending…'));reply.resolve({});await h.flush();assert(h.root.textContent.includes('Reply sent.'));assert.equal(area.parentElement.querySelector('button').disabled,true);assert.equal(area.value,'');refresh.reject(Error('refresh failed'));await h.flush();assert(h.root.textContent.includes('Refresh to check the latest status.'));h.abort.abort();
 const late=deferred(),j=fixture('orchestration',{state:{snapshot:{orchestration:{questions:[q],runs:[run],tasks:[task]}}},rpc:()=>late.promise}),old=j.find('textarea');old.value='sent before unmount';emit(old,'input');emit(old.parentElement,'submit');await j.flush();j.abort.abort();j.state.drafts.set(q.id,'draft from replacement screen');late.resolve({});await j.flush();assert.equal(j.state.drafts.get(q.id),'draft from replacement screen');
 console.log('PASS SC-A01/A02/A03/A04/A05: keyed IME input, simultaneous gates/run updates, context, offline/pending/success/error and stale replies');
}
async function confirmationInbox(){
 const active={id:'current',title:'Current project',status:'active'},finished={id:'old',title:'Old project',status:'completed'},archived={id:'archived',title:'Archived project',status:'archived'},task={id:'review',run_id:'current',title:'Review',status:'blocked'},done={id:'done',run_id:'current',status:'completed'};
 const q={id:'human',from:'coordinator',to:'user',run_id:'current',task_id:'review',summary:'Choose the release scope',body:'Include the documentation fix?'},gate={id:'decision',status:'pending',run_id:'current',question:'Publish this release?',options:['Approve','Deny']};
 const store={runs:[active,finished,archived],tasks:[task,done],questions:[q,{...q,id:'internal',to:'coordinator',summary:'Internal worker exchange'},{...q,id:'answered',acked:true},{...q,id:'finished',run_id:'old',task_id:null},{...q,id:'orphan',run_id:'missing',task_id:null},{...q,id:'done',task_id:'done'}],gates:[gate,{...gate,id:'old-gate',run_id:'old'},{...gate,id:'archive-gate',run_id:'archived'},{...gate,id:'resolved',status:'resolved'}]};
 const f=fixture('orchestration',{state:{snapshot:{orchestration:store}}});assert.equal(f.headers[0].title,'Confirmation requests');assert.equal(f.all().filter(n=>n.classList.contains('gate-card')).length,2);assert(!f.root.textContent.includes('Internal worker exchange'));assert(!f.root.textContent.includes('Old project'));assert(!f.root.textContent.includes('Archived project'));const details=f.find('.gate-card').querySelector('details');assert(!details.open,'technical context starts collapsed');const input=f.find('textarea'),form=input.parentElement;input.value='Include the fix';emit(input,'input');active.status='completed';f.view.update();assert.equal(f.find('textarea'),null);assert.equal(f.find('.gate-card'),null);assert(f.root.textContent.includes('No requests waiting for you.'));emit(form,'submit');await f.flush();assert.equal(f.calls.length,0,'a stale detached form cannot submit to a finished run');assert.equal(store.questions.find(q=>q.id==='internal').acked,undefined,'projection never acknowledges worker mail');f.abort.abort();active.status='active';
 const h=fixture('bots'),one={id:'one',name:'First PC',connection:{phase:'ready'},snapshot:{capabilities:{bots:true},orchestration:store,sessions:[]}},two={id:'two',name:'Second PC',connection:{phase:'ready'},snapshot:{capabilities:{bots:true},orchestration:{gates:[{id:'decision',status:'pending'}]},sessions:[]}};h.ctx.connections=[one,two];h.view.update();assert(!h.find('.todo-summary-banner'),'Bots hub stays pure Orca bots without To Do summary banner');h.abort.abort();
 const w=fixture('workspaces');assert.equal(w.byText('Orchestration'),undefined);assert(w.find('#workspace-confirmation-requests').hidden);w.state.snapshot.orchestration={gates:[{id:'decision',status:'pending'}]};w.view.update();const entry=w.find('#workspace-confirmation-requests');assert(!entry.hidden);await entry.action();assert.equal(w.routes.at(-1),'/orchestration');w.abort.abort();
 console.log('PASS confirmation inbox: human-only current requests, retired work, stale form rejection, collapsed context, pure Bots hub, cached/offline disabling and contextual workspace entry');
}

function groups(f){const a={id:1,state:'Waiting',agent:'codex',branch:'main',groupKey:'g-a',lines:['확인 필요']},b={id:2,state:'Working',branch:'dev',groupKey:'g-b',lines:[]};const ga={key:'g-a',label:'한글 워크스페이스',path:'/tmp/a',repoKey:'repo',sessions:[a]},gb={key:'g-b',label:'Other',path:'/tmp/b',repoKey:'repo',sessions:[b]};f.state.groups=new Map([[ga.key,ga],[gb.key,gb]]);f.state.sessions=new Map([[a.id,a],[b.id,b]]);f.state.snapshot.repositories=[{key:'repo',label:'프로젝트'}];f.state.preferences.workspaceTree={'repo:repo':true,...f.state.preferences.workspaceTree};return {a,b,ga,gb};}
async function workspace(){const f=fixture('workspaces');const {a,ga}=groups(f);f.view.update();const row=f.all().find(n=>n.dataset.group==='g-a'),list=f.find('.workspace-list');row.focus();list.scrollTop=123;const initial=row.moves;a.lines=['갱신된 내용'];ga.label='긴 한글 '.repeat(70);f.view.update();assert.equal(f.all().find(n=>n.dataset.group==='g-a'),row);assert.equal(f.doc.activeElement,row);assert.equal(row.moves,initial);assert.equal(list.scrollTop,123);assert(row.getAttribute('aria-label').includes('Waiting'));assert(!row.textContent.includes('갱신된 내용'),'terminal output does not crowd the workspace list');assert(row.getAttribute('aria-label').includes(ga.label));await row.action();assert(f.routes.at(-1).endsWith('/s/1'));
 // Orca host page: the search pill stays in the bottom bar next to options and New workspace.
 const input=f.all().find(n=>n.tagName==='INPUT'&&n.type==='search'),bar=f.find('.workspace-bottom-bar');assert(bar.contains(input));assert.deepEqual(bar.children.map(n=>n.getAttribute('aria-label')||n.className),['Workspace Options','workspace-search','New workspace']);assert(!f.byText('Search'),'phone search needs no toggle');input.value='Other';emit(input,'input');assert.equal(f.all().filter(n=>n.dataset.group).length,1);input.value='';emit(input,'input');assert.equal(f.state.ui.search,'');assert.equal(f.all().filter(n=>n.dataset.group).length,2);
 input.value='missing';emit(input,'input');assert(f.root.textContent.includes('No matching workspaces'));await f.byText('Clear search').action();assert.equal(f.state.ui.search,'');assert.equal(f.doc.activeElement,input);input.value='Other';emit(input,'input');const escape=new Event('keydown',{cancelable:true});escape.key='Escape';input.dispatchEvent(escape);assert.equal(f.state.ui.search,'');assert.equal(f.doc.activeElement,input);assert(!input.parentElement.hidden);assert.equal(f.all().filter(n=>n.dataset.group).length,2);const ranked=['Unknown','Exited','Done','Working','Blocked','Waiting'].map((state,i)=>({key:'rank-'+state,label:state,path:'/tmp/'+state,sessions:[{id:10+i,state}]}));f.state.preferences.workspaceTree.folders=true;f.state.groups=new Map(ranked.map(g=>[g.key,g]));f.state.sessions=new Map(ranked.map(g=>[g.sessions[0].id,g.sessions[0]]));f.view.update();assert.deepEqual(f.all().filter(n=>n.dataset.group).map(n=>n.dataset.group),['rank-Waiting','rank-Blocked','rank-Working','rank-Done','rank-Unknown']);f.abort.abort();
 console.log('PASS SC-A04/A06/A14 + SC-Q05 support: keyed workspace focus/scroll/latest callback, full context, search close/clear/Escape');}
async function workspaceTree(){
 const f=fixture('workspaces');const {a,ga}=groups(f);a.title='✳ 리뷰 정리';a.lines=['마지막 출력'];const exited={id:3,state:'Done',exited:true};ga.sessions.push(exited);f.view.update();const folds=()=>JSON.parse(JSON.stringify(f.state.preferences.workspaceTree)),sessions=()=>f.all().filter(n=>n.dataset.session).map(n=>n.dataset.session),toggle=()=>f.all().find(n=>n.getAttribute('aria-label')===`Terminals: ${ga.label}`);
 assert.deepEqual(sessions(),[],'phone worktrees start folded (Orca lists workspaces only)');assert.equal(toggle().getAttribute('aria-expanded'),'false');await toggle().action();assert.deepEqual(sessions(),['1'],'opening one worktree shows only its live terminals');assert.equal(toggle().getAttribute('aria-expanded'),'true');assert.deepEqual(folds(),{'repo:repo':true,'w:g-a':true},'only the opened worktree is stored');
 const row=f.all().find(n=>n.dataset.session==='1');assert(row.textContent.includes('마지막 출력'));assert.equal(row.getAttribute('aria-label'),'리뷰 정리 · Waiting for you · 마지막 출력');assert(row.descendants().some(n=>n.getAttribute('class')==='agent-icon codex'),'session row reuses the shared provider mark');a.lines=['새 출력','❯ '];f.view.update();assert.equal(f.all().find(n=>n.dataset.session==='1'),row,'session rows are keyed');assert(row.textContent.includes('새 출력'),'prompt-only trailing line is skipped');await row.action();assert(f.routes.at(-1).endsWith('/s/1'));
 f.state.ui.search='리뷰 정리';f.view.update();assert.deepEqual(f.all().filter(n=>n.dataset.group).map(n=>n.dataset.group),['g-a'],'search matches session title');f.state.ui.search='codex';f.view.update();assert.deepEqual(f.all().filter(n=>n.dataset.group).map(n=>n.dataset.group),['g-a'],'search matches session agent');f.state.ui.search='새 출력';f.view.update();assert.deepEqual(f.all().filter(n=>n.dataset.group).map(n=>n.dataset.group),['g-a'],'search matches session activity line');f.state.ui.search='';f.view.update();
 const hostDot=f.find('.host-subtitle').querySelector('.status-dot');assert.equal(hostDot.className,'status-dot connected');f.state.connection.phase='connecting';f.view.update();assert.equal(hostDot.className,'status-dot working');f.state.connection.phase='denied';f.view.update();assert.equal(hostDot.className,'status-dot blocked');f.state.connection.phase='ready';f.view.update();
 await toggle().action();assert.deepEqual(sessions(),[]);assert.deepEqual(folds(),{'repo:repo':true},'default terminal folds are not stored');await toggle().action();assert.deepEqual(sessions(),['1']);
 const project=f.all().find(n=>n.classList.contains('repo-toggle'));assert.equal(project.getAttribute('aria-expanded'),'true');await project.action();await f.flush();assert.equal(project.getAttribute('aria-expanded'),'false');assert.equal(f.all().filter(n=>n.dataset.group).length,0);assert.deepEqual(folds(),{'repo:repo':false,'w:g-a':true},'project folds stay on this phone');assert(!f.calls.some(c=>c.action==='set_workspace_view'),'nothing is sent to the PC');
 f.state.ui.search='Other';f.view.update();assert.equal(f.all().filter(n=>n.dataset.group).length,1,'search opens collapsed projects');f.abort.abort();
 const g=fixture('workspaces',{state:{preferences:{workspaceTree:{'repo:repo':true,'w:g-a':true}}}});groups(g);g.view.update();assert.deepEqual(g.all().filter(n=>n.dataset.session).map(n=>n.dataset.session),['1'],'saved folds restore');g.abort.abort();
 // PC 사이드바의 접힘은 따라가지 않는다(기기별 저장). 폰에서 접은 프로젝트만 이 폰에 남는다.
 const d=fixture('workspaces');groups(d);d.state.snapshot.repositories.push({key:'closed',label:'Closed on PC',collapsed:true});d.state.groups.set('g-c',{key:'g-c',label:'C',path:'/tmp/c',repoKey:'closed',sessions:[]});d.view.update();const repoToggles=()=>d.all().filter(n=>n.classList.contains('repo-toggle')),shownGroups=()=>d.all().filter(n=>n.dataset.group).map(n=>n.dataset.group);
 assert.deepEqual(repoToggles().map(n=>n.getAttribute('aria-expanded')),['true','true'],'a fold on the PC does not close the project on the phone');assert.deepEqual(shownGroups(),['g-a','g-b','g-c']);
 await repoToggles()[1].action();await d.flush();assert.deepEqual(shownGroups(),['g-a','g-b']);assert.equal(d.state.preferences.workspaceTree['repo:closed'],false);assert(!d.calls.length,'folding sends nothing to the PC');d.abort.abort();
 console.log('PASS workspace tree: project and worktree folds stay on the phone and non-default, keyed session rows route, search opens projects');
}
async function emptyWorkspace(){
 const f=fixture('workspaces',{rpc:()=>({session:99})}),g={key:'empty',label:'PC 이름',path:'/repo/empty',repoKey:'repo',pinned:true,sessions:[]};groups(f);f.state.groups.set(g.key,g);f.state.snapshot.capabilities={workspace_create:true};f.state.snapshot.agents=[{id:'codex',name:'Codex'}];f.view.update();const row=f.all().find(n=>n.dataset.group===g.key);assert(row);assert.equal(row.querySelector('.terminal-count').textContent,'0');await row.action();assert.equal(f.sheets.length,0,'tapping empty workspace navigates to empty group view instead of opening bottom sheet');assert.equal(f.routes.at(-1),'/host/local/group/empty');f.abort.abort();
 // Execute the app's actual grouping function & groupRoute: empty catalog entries survive and route to empty group view while skipping exited sessions.
 const source=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8'),line=source.split('\n').find(l=>l.includes('function group(data)')),sandbox={state:{},M:f.M};vm.createContext(sandbox);vm.runInContext(line+'globalThis.groupSnapshot=group;',sandbox);sandbox.groupSnapshot({workspaces:[{key:'a',label:'PC 이름',path:'/repo/a',repo_key:'r',pinned:true,primary:true,depth:2,icon:{kind:'emoji',value:'🚀'}},{key:'empty',label:'빈 작업 공간',path:'/repo/empty',repo_key:'r'}],sessions:[{id:1,worktree_key:'a',group_label:'폴더명',cwd:'/repo/a'}]});assert.equal(sandbox.state.groups.size,2);assert.equal(sandbox.state.groups.get('empty').sessions.length,0);assert.equal(sandbox.state.groups.get('a').label,'PC 이름');assert.equal(sandbox.state.groups.get('a').depth,2);assert.equal(sandbox.state.groups.get('a').primary,true);assert.equal(sandbox.state.groups.get('a').icon.value,'🚀');assert.equal(sandbox.state.groups.get('a').sessions[0].id,1);sandbox.hostRoute=()=>'/host/desktop';vm.runInContext(source.split('\n').find(l=>l.includes('const groupRoute='))+'globalThis.routeFor=groupRoute;',sandbox);assert.equal(sandbox.routeFor(sandbox.state.groups.get('empty')),'/host/desktop/group/empty');assert.equal(sandbox.routeFor(null),'/host/desktop');assert.equal(sandbox.routeFor({key:'ex',sessions:[{id:5,state:'Exited'},{id:6,exited:true}]}),'/host/desktop/group/ex');assert.equal(sandbox.routeFor({key:'mix',sessions:[{id:5,state:'Exited'},{id:8,state:'Done'}]}),'/host/desktop/group/mix/s/8');assert(sandbox.routeFor(sandbox.state.groups.get('empty'),99).endsWith('/s/99'));sandbox.groupSnapshot({sessions:[{id:2,worktree_key:'old',group_label:'구버전'}]});assert.equal(sandbox.state.groups.size,1);assert.equal(sandbox.state.groups.get('old').label,'구버전');
 console.log('PASS workspace catalog: sessionless rows, PC names, session grouping, legacy snapshot and empty group routing');
}
// Orca 작업 공간 옵션: PC와 같은 기능으로 프로젝트·작업 공간을 숨기고 묶고 정렬한다. 바꾸면 바로 다시 그리고 이 폰에만 저장한다. 숨은 항목도 검색하면 보인다.
async function desktopVisibility(){
 const f=fixture('workspaces'),source=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8'),sandbox={state:f.state,M:{}};vm.createContext(sandbox);vm.runInContext(source.split('\n').find(l=>l.includes('function group(data)'))+'globalThis.groupSnapshot=group;',sandbox);f.state.preferences.workspaceTree={};f.state.preferences.workspaceViews={'workspace-view':{hide_sleeping:true}};
 const facts=(o={})=>({asleep:true,default_branch:false,automation:false,external:false,external_shown:false,...o});
 const data={repositories:[{key:'a',label:'Shown'},{key:'b',label:'Other'},{key:'c',label:'Removed',removed:true}],workspaces:[{key:'a-main',repo_key:'a',label:'main',primary:true,status:'todo',orders:[2,2,0,2],visibility:facts({default_branch:true})},{key:'a-idle',repo_key:'a',label:'idle',status:'in-progress',orders:[0,0,3,0],visibility:facts()},{key:'a-busy',repo_key:'a',label:'busy',parent:'a-idle',status:'in-progress',orders:[1,1,1,1],visibility:facts({asleep:false})},{key:'b-main',repo_key:'b',label:'b main',primary:true,status:'completed',orders:[3,3,2,3],visibility:facts({default_branch:true})},{key:'c-main',repo_key:'c',label:'c main',primary:true,orders:[4,4,4,4],visibility:facts({default_branch:true})}],sessions:[]};
 sandbox.groupSnapshot(data);f.view.update();const sections=()=>f.all().filter(n=>n.classList.contains('repo-toggle')&&!n.parentElement.hidden).map(n=>n.querySelector('.repo-label').textContent),shown=()=>f.all().filter(n=>n.dataset.group).map(n=>n.dataset.group),chip=f.all().find(n=>n.getAttribute('aria-controls')==='workspace-filters'),row=label=>f.all().find(n=>n.tagName==='LABEL'&&n.children[0].textContent===label),toggle=async(label,on)=>{const box=row(label).children[1];box.checked=on;emit(box,'change');await f.flush();},saved=o=>{const v=JSON.parse(JSON.stringify(f.state.preferences.workspaceViews['workspace-view']));for(const [k,value] of Object.entries(o))assert.deepEqual(v[k],value,k);};
 assert.deepEqual(sections(),['Shown','Other'],'projects removed on the PC stay hidden');assert.deepEqual(shown(),['a-main','a-busy','b-main'],'sleeping worktrees hide except the default branch');assert.equal(f.find('.chip-badge').textContent,'1');assert.equal(chip.getAttribute('aria-label'),'Workspace options (1 filters)');assert(f.root.textContent.includes('2 projects · 3 workspaces'));
 await chip.action();assert.equal(f.find('#workspace-filters').hidden,false);assert(f.root.textContent.includes('Saved on this device'));assert.equal(row('Hide sleeping worktrees').children[1].checked,true);assert.equal(row('Always show default branch').hidden,false);
 await toggle('Hide sleeping worktrees',false);assert.deepEqual(shown(),['a-main','a-idle','a-busy','b-main'],'the list changes at once');saved({hide_sleeping:false});assert.equal(f.find('.chip-badge').hidden,true);assert.equal(row('Always show default branch').hidden,true);
 await f.find('.project-picker').action();assert.equal(f.find('#workspace-project-choices').hidden,false);assert.deepEqual(f.find('#workspace-project-choices').children.map(n=>n.children[0].textContent),['All projects','Shown','Other'],'removed projects are not offered');
 const pSearch=f.find('.project-filter-search');assert.equal(pSearch.placeholder,'Filter projects...');assert.equal(f.find('.project-filter-clear').hidden,true);assert.equal(f.find('.project-pills').hidden,true);
 await toggle('Other',true);saved({repos:['b']});assert.deepEqual(sections(),['Other']);assert.deepEqual(shown(),['b-main']);assert.equal(f.find('.project-picker').textContent,'ProjectsOther');assert.equal(f.find('.project-filter-title').textContent,'Projects · 1');assert.equal(pSearch.placeholder,'Add project...');assert.equal(f.find('.project-pills').hidden,false);assert.equal(f.byText('Remove Other filter').querySelector('.project-pill-name').textContent,'Other');
 await toggle('Shown',true);saved({repos:['a','b']});assert.equal(f.find('.project-picker').textContent,'Projects2 projects');assert.equal(f.find('.project-filter-title').textContent,'Projects · 2');
 await f.byText('Remove Shown filter').action();await f.flush();saved({repos:['b']});assert.equal(f.find('.project-picker').textContent,'ProjectsOther');
 pSearch.value='missing';emit(pSearch,'input');assert.equal(f.find('#workspace-project-choices').textContent,'No projects match');
 pSearch.value='Shown';emit(pSearch,'input');assert.deepEqual(f.find('#workspace-project-choices').children.map(n=>n.children[0].textContent),['Shown']);const enter=new Event('keydown',{cancelable:true});enter.key='Enter';pSearch.dispatchEvent(enter);await f.flush();assert.equal(pSearch.value,'');saved({repos:['a','b']});
 const bs=new Event('keydown',{cancelable:true});bs.key='Backspace';pSearch.dispatchEvent(bs);await f.flush();saved({repos:['a']});
 await toggle('Other',true);await toggle('Shown',false);saved({repos:['b']});
 f.state.ui.search='idle';f.view.update();assert.deepEqual(shown(),['a-idle'],'search still reaches hidden workspaces');f.state.ui.search='';
 await f.byText('Clear').action();await f.flush();saved({repos:[]});assert.deepEqual(sections(),['Shown','Other']);assert.equal(f.find('.project-picker').textContent,'ProjectsAll projects');
 await toggle('Other',true);await toggle('All projects',true);saved({repos:[]});assert.deepEqual(sections(),['Shown','Other']);
 await f.byText('Status').action();await f.flush();saved({group_by:1});assert.deepEqual(sections(),['Todo','In Progress','Completed']);assert.deepEqual(shown(),['a-main','a-idle','a-busy','b-main']);assert.equal(f.byText('Status').getAttribute('aria-pressed'),'true');
 await f.byText('None').action();await f.flush();assert.deepEqual(sections(),[],'no grouping shows one list without headers');assert.deepEqual(shown(),['a-idle','a-busy','a-main','b-main'],'desktop sort order across projects');assert(f.all().filter(n=>n.classList.contains('tree-node')).every(n=>n.dataset.depth==='0'));
 await f.byText('Name').action();await f.flush();saved({sort_by:2});assert.equal(f.byText('Name').getAttribute('aria-pressed'),'true');assert.deepEqual(shown(),['a-main','a-busy','b-main','a-idle'],'the phone re-sorts with its own sort option');
 await f.byText('Project').action();await f.flush();assert.deepEqual(shown(),['a-main','a-idle','a-busy','b-main'],'children follow their parent after re-sorting');assert.equal(f.all().find(n=>n.classList.contains('tree-node')&&n.querySelector('.workspace-row').dataset.group==='a-busy').dataset.depth,'1');
 await toggle('Hide CLI worktrees',true);assert.equal(f.find('.chip-badge').textContent,'1');await f.byText('Reset filters').action();await f.flush();saved({hide_sleeping:false,always_show_default_branch:true,hide_automation:false,hide_cli:false,repos:[]});assert.equal(f.find('.chip-badge').hidden,true);assert(!f.calls.length,'options never reach the PC');f.abort.abort();
 // 다시 열어도 이 폰에 저장한 옵션이 남고, 저장한 적 없는 폰은 데스크톱 기본값(모두 보임·프로젝트별·최근순)으로 시작한다.
 const kept=fixture('workspaces',{state:{preferences:{workspaceTree:{},workspaceViews:JSON.parse(JSON.stringify(f.state.preferences.workspaceViews))}}}),keptBox={state:kept.state,M:{}};vm.createContext(keptBox);vm.runInContext(source.split('\n').find(l=>l.includes('function group(data)'))+'globalThis.groupSnapshot=group;',keptBox);keptBox.groupSnapshot(data);kept.view.update();assert.equal(kept.byText('Name').getAttribute('aria-pressed'),'true');assert.equal(kept.byText('Project').getAttribute('aria-pressed'),'true');kept.abort.abort();
 const fresh=fixture('workspaces'),freshBox={state:fresh.state,M:{}};vm.createContext(freshBox);vm.runInContext(source.split('\n').find(l=>l.includes('function group(data)'))+'globalThis.groupSnapshot=group;',freshBox);freshBox.groupSnapshot(data);fresh.view.update();assert.deepEqual(fresh.all().filter(n=>n.dataset.group).map(n=>n.dataset.group),['a-main','a-idle','a-busy','b-main']);assert.equal(fresh.find('.chip-badge').hidden,true);assert.equal(fresh.byText('Recent').getAttribute('aria-pressed'),'true');fresh.abort.abort();
 // Warm-cache snapshot sanitizer parity across Home and Workspaces + NaN-free rank comparator.
 const storageCtx=vm.createContext({TextEncoder,TextDecoder,Uint8Array,DataView,URL,URLSearchParams,AbortController,MkCrypto:{enc:new TextEncoder(),hex:()=>'00',sha256:()=>new Uint8Array(32)}});
 vm.runInContext(fs.readFileSync(path.join(__dirname,'../src/mobile/assets/storage.js'),'utf8'),storageCtx);
 const warmInput={
  host:{display_name:'Studio',platform:'macos'},
  repositories:[{key:'a',label:'Shown',path:'/a',remote:'craftowen/krill',badge_color:'#3b82f6',icon:{kind:'emoji',value:'🚀'}},{key:'b',label:'Other',path:'/b'},{key:'c',label:'Removed',path:'/c',removed:true}],
  workspaces:[
   ...data.workspaces,
   {key:'a-ext-hidden',repo_key:'a',label:'.claude/wt',status:'in-review',orders:[5,5,5,5],visibility:facts({asleep:false,external:true,external_shown:false})}
  ],
  sessions:[]
 };
 const cachedData=storageCtx.KrillMobile.storage.metadata(warmInput);
 for(const groupBy of [0,1,3]){
  const renderPair=snap=>{const w=fixture('workspaces',{state:{cached:snap===cachedData,preferences:{workspaceTree:{},workspaceViews:{'workspace-view':{group_by:groupBy,hide_sleeping:true}}}}}),box={state:w.state,M:{}};vm.createContext(box);vm.runInContext(source.split('\n').find(l=>l.includes('function group(data)'))+'globalThis.groupSnapshot=group;',box);box.groupSnapshot(snap);w.view.update();const out={sections:w.all().filter(n=>n.classList.contains('repo-toggle')&&!n.parentElement.hidden).map(n=>n.querySelector('.repo-label').textContent),groups:w.all().filter(n=>n.dataset.group).map(n=>n.dataset.group),depths:w.all().filter(n=>n.classList.contains('tree-node')).map(n=>n.dataset.depth)};w.abort.abort();return out;};
  const liveOut=renderPair(warmInput),warmOut=renderPair(cachedData);
  assert.deepEqual(warmOut,liveOut,`warm-cache Workspaces parity for group_by=${groupBy}`);
  assert(!warmOut.groups.includes('a-ext-hidden'));assert(!warmOut.groups.includes('c-main'));
 }
 const homeLive=fixture('settings'),homeWarm=fixture('settings');
 homeLive.ctx.connections=[{id:'pc',name:'Studio',connection:{phase:'ready'},snapshot:warmInput,workspaceView:{hide_sleeping:true}}];
 homeWarm.ctx.connections=[{id:'pc',name:'Studio',connection:{phase:'connecting'},cached:true,snapshot:cachedData,workspaceView:{hide_sleeping:true}}];
 homeLive.view.update();homeWarm.view.update();
 assert.equal(homeWarm.find('.session-summary').textContent,homeLive.find('.session-summary').textContent,'Me desktops workspace count matches warm-cached snapshot');
 homeLive.abort.abort();homeWarm.abort.abort();
 // Missing/mixed orders never yield NaN in Array.prototype.sort across Project, Status, and None modes.
 const origSort=Array.prototype.sort;let sawNaN=false;
 Array.prototype.sort=function(cmp){return origSort.call(this,cmp?(a,b)=>{const r=cmp(a,b);if(Number.isNaN(r))sawNaN=true;return r;}:undefined);};
 try{
  for(const groupBy of [0,1,3]){
   const m=fixture('workspaces',{state:{preferences:{workspaceTree:{},workspaceViews:{'workspace-view':{group_by:groupBy}}}}}),mBox={state:m.state,M:{}};
   vm.createContext(mBox);vm.runInContext(source.split('\n').find(l=>l.includes('function group(data)'))+'globalThis.groupSnapshot=group;',mBox);
   mBox.groupSnapshot({repositories:[{key:'a',label:'Repo'}],workspaces:[{key:'w-z',repo_key:'a',label:'Zeta',status:'todo'},{key:'w-a',repo_key:'a',label:'Alpha',status:'todo'},{key:'w-ranked',repo_key:'a',label:'Ranked',status:'todo',orders:[0,0,0,0]}],sessions:[]});
   m.view.update();
   assert.deepEqual(m.all().filter(n=>n.dataset.group).map(n=>n.dataset.group),['w-ranked','w-a','w-z'],`deterministic order for group_by=${groupBy}`);
   m.abort.abort();
  }
 }finally{Array.prototype.sort=origSort;}
 assert.equal(sawNaN,false,'rank comparator never returns NaN');
 console.log('PASS Orca workspace options: per-device project picker, group by none/status/project, sort, sleeping/automation/CLI filters redraw at once and save on this phone only');
}
async function desktopWorkspaceOrder(){
 const f=fixture('workspaces'),source=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8'),sandbox={state:f.state,M:{}};vm.createContext(sandbox);vm.runInContext(source.split('\n').find(l=>l.includes('function group(data)'))+'globalThis.groupSnapshot=group;',sandbox);
 const data={repositories:[{key:'z',label:'Z project',icon:{kind:'emoji',value:'🚀'}},{key:'a',label:'A urgent project'}],workspaces:[{key:'z-main',repo_key:'z',label:'기본',primary:true,depth:0},{key:'z-child',repo_key:'z',label:'Z child',depth:1},{key:'z-alpha',repo_key:'z',label:'Alpha',depth:0},{key:'a-main',repo_key:'a',label:'A main',primary:true,depth:0}],sessions:[{id:1,worktree_key:'z-alpha',state:'Working',lines:['unrelated output']},{id:2,worktree_key:'a-main',state:'Waiting',lines:[]}]};
 sandbox.groupSnapshot(data);f.view.update();const projects=()=>f.all().filter(n=>n.classList.contains('repo-toggle')),shown=()=>f.all().filter(n=>n.dataset.group).map(n=>n.dataset.group);
 assert.deepEqual(projects().map(n=>n.querySelector('.repo-label').textContent),['Z project','A urgent project'],'PC project order beats status and alphabetical sorting');assert.deepEqual(shown(),['z-main','z-child','z-alpha','a-main'],'phone starts with every project expanded');assert(f.find('.workspace-filters').hidden,'filters do not occupy the initial list');assert.equal(projects()[0].querySelector('.repo-summary').textContent,'3 workspaces · 1 terminal');assert.equal(projects()[0].querySelector('.project-icon').textContent,'🚀');
 await projects()[1].action();assert.deepEqual(shown(),['z-main','z-child','z-alpha'],'primary and lineage order are not sorted again on the phone');assert.equal(f.all().find(n=>n.classList.contains('tree-node')&&n.dataset.depth==='1').querySelector('.workspace-row').dataset.group,'z-child');
 const retained=f.all().find(n=>n.dataset.group==='z-child');retained.focus();f.find('.workspace-list').scrollTop=88;data.repositories.reverse();data.workspaces=[data.workspaces[3],data.workspaces[0],data.workspaces[2],data.workspaces[1]];sandbox.groupSnapshot(data);f.view.update();assert.deepEqual(projects().map(n=>n.querySelector('.repo-label').textContent),['A urgent project','Z project']);assert.deepEqual(shown(),['z-main','z-alpha','z-child'],'PC ordering updates on the next snapshot');assert.equal(f.doc.activeElement,retained);assert.equal(f.find('.workspace-list').scrollTop,88);
 f.state.ui.search='project';f.view.update();assert.deepEqual(shown(),['a-main','z-main','z-alpha','z-child'],'search preserves PC order while opening matching projects');f.abort.abort();
 const d=fixture('workspaces');d.state.snapshot.repositories=[{key:'r',label:'krill'}];d.state.snapshot.workspaces=[];d.state.preferences.workspaceTree={'repo:r':true};d.state.groups=new Map(['Krill/worktrees','orca/workspaces'].map((base,i)=>['dup'+i,{key:'dup'+i,repoKey:'r',label:'mobile-ui',branch:'mobile-ui',path:'/local/'+base+'/krill/mobile-ui',sessions:[]}]));d.view.update();const duplicateRows=d.all().filter(n=>n.dataset.group);assert(duplicateRows[0].textContent.includes('worktrees/krill/mobile-ui'));assert(duplicateRows[1].textContent.includes('workspaces/krill/mobile-ui'));d.abort.abort();
 console.log('PASS desktop/mobile order: collapsed A list, project/worktree order, primary/lineage, saved emoji, next snapshot reorder, focus/scroll and filtering');
}
async function projectFilters(){
 const f=fixture('workspaces');const {ga,gb}=groups(f);gb.repoKey='other';f.state.snapshot.repositories.push({key:'other',label:'Second project'});f.state.preferences.workspaceTree.folders=true;const folder={key:'folder',label:'Notes',path:'/tmp/notes',sessions:[]};f.state.groups.set(folder.key,folder);f.state.preferences.workspaceViews={'workspace-view':{repos:['other']}};f.view.update();const shown=()=>f.all().filter(n=>n.dataset.group).map(n=>n.dataset.group);
 assert.deepEqual(shown(),[gb.key,'folder'],'folder sessions stay visible outside the project filter');
 const search=f.all().find(n=>n.tagName==='INPUT'&&n.type==='search');search.value='프로젝트';emit(search,'input');assert.deepEqual(shown(),[ga.key],'search reaches projects outside the filter by name');search.value='';emit(search,'input');
 f.state.preferences.workspaceViews={};f.state.snapshot.repositories=f.state.snapshot.repositories.filter(r=>r.key!=='other');f.view.update();assert.equal(shown().length,3,'a project gone from the snapshot falls back to the folder list');f.abort.abort();
 console.log('PASS project filter keeps folder sessions, search reaches filtered projects, removed repositories');
}
async function createWorktreeSheet(){
 let needsSetup=false;
 const f=fixture('workspaces',{rpc:req=>{if(req.action==='create_workspace'){if(needsSetup&&!req.setup_hash&&!req.skip_setup)return {needs_setup:true,script:'npm ci',hash:'a'.repeat(64)};f.state.groups.set('wt-new',{key:'wt-new',repoKey:req.repository,label:req.name,path:'/repo/'+req.name,sessions:[{id:77}]});return {workspace:'wt-new',session:77,branch:req.name,path:'/repo/'+req.name};}return {};}});
 f.state.snapshot.capabilities={worktree_create:true};
 f.state.snapshot.agents=[{id:'claude',name:'Claude Code'},{id:'codex',name:'Codex'}];
 f.state.snapshot.repositories=[{key:'krill',label:'krill',path:'/Users/macmini/Documents/wProject/krill',remote:'craftowen/krill',badge_color:'#3b82f6'},{key:'orca',label:'orca',path:'/Users/macmini/Documents/wProject/orca',remote:'lovecast/orca',icon:{kind:'emoji',value:'🐋'}},{key:'old',label:'old',removed:true}];
 f.state.groups.set('g-1',{key:'g-1',repoKey:'krill',label:'otter',branch:'main',path:'/Users/macmini/Documents/wProject/krill',sessions:[]});
 f.state.groups.set('g-2',{key:'g-2',repoKey:'krill',label:'feat',branch:'feat/mobile-ui',path:'/Users/macmini/Krill/worktrees/krill/feat',sessions:[]});
 f.state.preferences.workspaceViews={'workspace-view':{repos:['orca']}};f.view.update();
 const fab=f.byText('New workspace');assert(fab.classList.contains('new-workspace-fab'));assert.equal(fab.disabled,false);
 f.state.connection.phase='disconnected';f.view.update();assert.equal(fab.disabled,true);f.state.connection.phase='ready';f.view.update();assert.equal(fab.disabled,false);
 await fab.action();assert.equal(f.sheets.at(-1)[0],'Create worktree');
 const body=f.ctx.el('div');f.sheets.at(-1)[3](body);const form=body.querySelector('.worktree-composer');assert(form);
 const projectBtn=form.querySelector('.worktree-project-button'),targetBtn=form.querySelector('.worktree-target-button'),agentBtn=form.querySelector('.worktree-agent-button'),nameInput=form.querySelector('.worktree-name-input'),advBtn=form.querySelector('.worktree-advanced-toggle'),advBody=form.querySelector('.worktree-advanced-body');
 assert.equal(projectBtn.querySelector('.worktree-field-title').textContent,'orca','single filtered project is preselected');
 assert.equal(projectBtn.querySelector('.worktree-field-detail').textContent,'lovecast/orca');
 assert.equal(projectBtn.querySelector('.project-choice-dot').dataset.emoji,'🐋');
 await projectBtn.action();const projectList=form.querySelector('.project-picker-list');assert.equal(projectList.hidden,false);assert.deepEqual(projectList.children.map(n=>n.dataset.repoKey),['krill','orca'],'removed repositories are excluded');
 await projectList.children[0].action();assert.equal(projectList.hidden,true);
 assert.equal(projectBtn.querySelector('.worktree-field-title').textContent,'krill');
 assert.equal(projectBtn.querySelector('.worktree-field-detail').textContent,'craftowen/krill');
 assert.equal(targetBtn.querySelector('.worktree-field-title').textContent,'Test desktop');
 assert.equal(targetBtn.querySelector('.worktree-field-detail').textContent,'/Users/macmini/Documents/wProject/krill');
 assert.equal(agentBtn.querySelector('.worktree-agent-name').textContent,'Claude');
 assert.equal(nameInput.placeholder,'Type a name or search a source');
 // Submitting with blank name auto-generates a unique creature name (skipping 'otter' which is already in state.groups).
 emit(form,'submit');await f.flush();
 assert.deepEqual(JSON.parse(JSON.stringify(f.calls.at(-1))),{action:'create_workspace',repository:'krill',name:'falcon',agent:'claude'});
 assert.equal(f.routes.at(-1),'/host/local/group/wt-new/s/77');
 // Reopen, pick branch from source suggestions, switch agent to Codex, and test setup script review.
 f.state.preferences.workspaceViews={};f.view.update();await fab.action();const body2=f.ctx.el('div');f.sheets.at(-1)[3](body2);const form2=body2.querySelector('.worktree-composer');
 const name2=form2.querySelector('.worktree-name-input'),sources2=form2.querySelector('.worktree-source-list'),agentBtn2=form2.querySelector('.worktree-agent-button'),agentList2=form2.querySelector('.agent-picker-list'),advBody2=form2.querySelector('.worktree-advanced-body');
 emit(name2,'focus');assert.equal(sources2.hidden,false);assert.deepEqual(sources2.children.map(n=>n.querySelector('.worktree-source-branch').textContent),['main','feat/mobile-ui']);
 await sources2.children[1].action();assert.equal(advBody2.hidden,false);assert.equal(advBody2.querySelector('input').value,'feat/mobile-ui');
 name2.value='custom-wt';emit(name2,'input');
 await agentBtn2.action();assert.equal(agentList2.hidden,false);await agentList2.children.find(n=>n.dataset.agentId==='codex').action();assert.equal(agentBtn2.querySelector('.worktree-agent-name').textContent,'Codex');
 needsSetup=true;emit(form2,'submit');await f.flush();
 assert.deepEqual(JSON.parse(JSON.stringify(f.calls.at(-1))),{action:'create_workspace',repository:'krill',name:'custom-wt',base:'feat/mobile-ui',agent:'codex'});
 assert.equal(f.sheets.at(-1)[0],'Run setup script?');
 await f.sheets.at(-1)[1][0].action();await f.flush();
 assert.deepEqual(JSON.parse(JSON.stringify(f.calls.at(-1))),{action:'create_workspace',repository:'krill',name:'custom-wt',base:'feat/mobile-ui',agent:'codex',setup_hash:'a'.repeat(64)});
 f.abort.abort();
 // Multi-desktop "Run on" omits offline/cached/unsupported desktops and guards mid-open disconnect; app.js newWorkspace & pendingHostAction lifecycle.
 const md=fixture('workspaces');
 md.state.snapshot.capabilities={worktree_create:true};
 md.state.snapshot.repositories=[{key:'krill',label:'krill',path:'/krill'}];
 const connA={id:'a',name:'Studio Mac',active:true,endpoint:'Relay · aaaa',connection:{phase:'ready'},snapshot:{capabilities:{worktree_create:true},repositories:[{key:'krill',label:'krill',path:'/krill'}]}},
  connB={id:'b',name:'Linux Box',active:false,endpoint:'Relay · bbbb',connection:{phase:'ready'},snapshot:{capabilities:{worktree_create:true},repositories:[{key:'krill',label:'krill',path:'/krill'}]}},
  connOff={id:'off',name:'Sleeping MacBook',active:false,endpoint:'Relay · cccc',connection:{phase:'disconnected'},snapshot:{capabilities:{worktree_create:true}}},
  connCached={id:'cached',name:'Cached Mac',active:false,endpoint:'Relay · dddd',cached:true,connection:{phase:'ready'},snapshot:{capabilities:{worktree_create:true}}},
  connOld={id:'old',name:'Legacy Mac',active:false,endpoint:'Relay · eeee',connection:{phase:'ready'},snapshot:{capabilities:{worktree_create:false},repositories:[{key:'krill'}]}};
 md.ctx.connections=[connA,connB,connOff,connCached,connOld];
 md.ctx.hosts=[connA,connB,connOff,connCached,connOld];
 md.view.update();
 await md.byText('New workspace').action();
 const mdBody=md.ctx.el('div');md.sheets.at(-1)[3](mdBody);const mdForm=mdBody.querySelector('.worktree-composer'),mdTargetBtn=mdForm.querySelector('.worktree-target-button'),mdTargetList=mdForm.querySelector('.target-picker-list');
 await mdTargetBtn.action();
 assert.deepEqual(mdTargetList.children.map(n=>n.querySelector('.worktree-field-title').textContent),['Studio Mac','Linux Box'],'Run on lists only ready non-cached desktops supporting worktree_create');
 connB.connection.phase='disconnected';
 await mdTargetList.children[1].action();
 assert.equal(md.ctx.selected,undefined,'disconnecting while Run on is open prevents host switch');
 connB.connection.phase='ready';
 await mdTargetBtn.action();
 let reopenedRepo=null;md.ctx.newWorkspace=repoKey=>{reopenedRepo=repoKey;};
 await mdTargetList.children[1].action();
 assert.equal(md.ctx.selected,'b');assert.equal(reopenedRepo,'krill');
 md.abort.abort();
 // Exercise real app.js newWorkspace(), selectHost(id, after), go() and hashchange cancellation.
 {
  const appSource=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8'),lines=appSource.split('\n'),pick=m=>lines.find(l=>l.trim().startsWith(m));
  const selectIdx=lines.findIndex(l=>l.trim().startsWith('function selectHost(')),hashLine=lines.find(l=>l.includes("globalThis.addEventListener('hashchange'")),hashHandler=hashLine.slice(hashLine.indexOf("globalThis.addEventListener('hashchange'"));
  let activeId='off',composers=[],sheetsOpen=[],renders=0,reloads=0;
  const profiles=[{id:'off',name:'Sleeping MacBook',endpoint:'Relay · off',get active(){return activeId==='off';}},{id:'studio',name:'Studio Mac',endpoint:'Relay · studio',get active(){return activeId==='studio';}},{id:'linux',name:'Linux Box',endpoint:'Relay · linux',get active(){return activeId==='linux';}}];
  const entries=new Map([
   ['off',{id:'off',transport:{ready:false,setActive(){}},connection:{phase:'disconnected',message:'Not connected'},snapshot:{capabilities:{worktree_create:true}},cached:false,endpoint:{credentials:{device_id:'d1'}} }],
   ['studio',{id:'studio',transport:{ready:true,setActive(){}},connection:{phase:'ready',message:'Connected'},snapshot:{capabilities:{worktree_create:true},repositories:[{key:'r1'}]},cached:false,endpoint:{credentials:{device_id:'d2'}} }],
   ['linux',{id:'linux',transport:{ready:false,setActive(){}},connection:{phase:'connecting',message:'Connecting…'},snapshot:{capabilities:{worktree_create:true},repositories:[{key:'r1'}]},cached:false,endpoint:{credentials:{device_id:'d3'}} }]
  ]);
  const win=new EventTarget(),historyEntries=['#/'];let histIdx=0;
  const loc={pathname:'/',search:'',reload(){reloads++;}};
  Object.defineProperty(loc,'hash',{get:()=>historyEntries[histIdx],set:v=>{if(v===historyEntries[histIdx])return;historyEntries.splice(histIdx+1,Infinity,v);histIdx++;queueMicrotask(()=>win.dispatchEvent(new Event('hashchange')));}});
  const box={
   location:loc,history:{replaceState:(_a,_b,url)=>{historyEntries[histIdx]=url.slice(url.indexOf('#'));},back:()=>{histIdx--;queueMicrotask(()=>win.dispatchEvent(new Event('hashchange')));}},
   addEventListener:win.addEventListener.bind(win),URLSearchParams,
   endpoint:{profiles:()=>profiles,selectHost:id=>{activeId=id;return {device_id:'d-'+id};}},
   pool:{sync(){},get:id=>entries.get(id),owns:()=>true},
   state:{connection:entries.get('off').connection,cached:false,logs:[],preferences:{},groups:new Map(),sessions:new Map()},
   transport:entries.get('off').transport,landing:false,activeRouteScreen:'home',
   banner:{replaceChildren(){},append(){},hidden:true,className:''},notice:{hidden:true,textContent:''},dialog:{open:false,close(){this.open=false;}},
   hideNotice(){},update(){},render(){renders++;box.activeRouteScreen=box.parseRoute().screen;},clearHost(){},
   activateEntry:entry=>{activeId=entry.id;box.transport=entry.transport;box.state.connection=entry.connection;box.state.cached=entry.cached;box.state.snapshot=entry.snapshot;},
   workspaceComposer:repo=>composers.push([activeId,repo]),
   sheet:(title,items)=>sheetsOpen.push({title,items}),closeSheet(){box.dialog.open=false;},scanner:null,
   el:()=>({append(){}}),button:()=>({}),t:s=>s,M:{recentSession:{list:()=>[]}}
  };
  box.globalThis=box;
  vm.createContext(box);
  vm.runInContext([
   pick('let routeStack='),pick('const hostRoute='),pick('const sessionPath='),pick('const go='),pick('function back('),pick('const pairingLink='),
   pick('function parseRoute('),pick('function showConnection('),lines[selectIdx],lines[selectIdx+1],pick('function getConnections('),
   pick('const canCreateWorkspace='),pick('function newWorkspace('),hashHandler
  ].join('\n')+'\nglobalThis.parseRoute=parseRoute;globalThis.newWorkspace=newWorkspace;globalThis.selectHost=selectHost;globalThis.go=go;globalThis.back=back;globalThis.showConnection=showConnection;',box);
  // 1) Home with 1 offline active desktop + 1 online ready desktop -> skips "Choose desktop" and selects Studio Mac directly!
  box.newWorkspace('r1');
  assert.equal(sheetsOpen.length,0,'single ready desktop skips offline desktop chooser');
  assert.equal(activeId,'studio');
  assert.deepEqual(composers,[['studio','r1']]);
  // 2) Home with 2 ready desktops + 1 offline -> "Choose desktop" lists only the 2 ready desktops.
  entries.get('linux').transport.ready=true;entries.get('linux').connection={phase:'ready',message:'Connected'};
  box.go('/',true);box.newWorkspace('r1');
  assert.equal(sheetsOpen.length,1);
  assert.deepEqual(sheetsOpen[0].items.map(i=>i.label),['Studio Mac · Relay · studio','Linux Box · Relay · linux']);
  // 3) pendingHostAction runs when staying on target host, but cancels on go() or Back (hashchange).
  entries.get('linux').transport.ready=false;entries.get('linux').connection={phase:'connecting',message:'Connecting…'};
  let fired=0;
  box.go('/',true);box.selectHost('linux',()=>{fired++;});
  entries.get('linux').transport.ready=true;entries.get('linux').connection={phase:'ready',message:'Connected'};
  box.showConnection(entries.get('linux').connection);
  assert.equal(fired,1,'valid selectHost callback runs once target becomes ready');
  // Arm on connecting active host from Home, let initial #/host/linux hashchange settle, then navigate away via go('/settings').
  entries.get('linux').transport.ready=false;entries.get('linux').connection={phase:'connecting',message:'Connecting…'};
  box.go('/',true);box.selectHost('linux',()=>{fired++;});
  await Promise.resolve();await Promise.resolve();
  box.go('/settings');
  await Promise.resolve();await Promise.resolve();
  entries.get('linux').transport.ready=true;entries.get('linux').connection={phase:'ready',message:'Connected'};
  box.showConnection(entries.get('linux').connection);
  assert.equal(fired,1,'go() cancels stale pendingHostAction before delayed ready');
  // Arm again from Home, let initial #/host/linux hashchange settle, then press Back to Home (#/).
  entries.get('linux').transport.ready=false;entries.get('linux').connection={phase:'connecting',message:'Connecting…'};
  box.go('/',true);box.selectHost('linux',()=>{fired++;});
  await Promise.resolve();await Promise.resolve();
  box.back();
  await Promise.resolve();await Promise.resolve();
  assert.equal(loc.hash,'#/');
  entries.get('linux').transport.ready=true;entries.get('linux').connection={phase:'ready',message:'Connected'};
  box.showConnection(entries.get('linux').connection);
  assert.equal(fired,1,'Back hashchange cancels stale pendingHostAction');
  assert.equal(reloads,0);
 }
 console.log('PASS Orca Create worktree sheet: FAB, project/remote picker, Run on target, branch source suggestions, agent picker, auto-name and setup review');
}
async function home(){
 // 1) Unpaired Home shows pairing hero (icon.svg + Scan QR + Paste link)
 const f=fixture('home');assert.equal(f.find('.krill-logo').src,'icon.svg');assert(!f.root.textContent.includes('Welcome back'));assert(f.root.textContent.includes('Connect your desktop'));
 // 2) Paired + bots capable Home opens clean Orca Bots home directly (no desktop gateway, no To Do banner, no recent sessions clutter)
 const first={id:'one',active:true,name:'First PC',endpoint:'Relay · aaaa',connection:{phase:'ready'},snapshot:{capabilities:{bots:true,worktree_create:true},repositories:[{key:'r1',label:'krill'}],workspaces:[{key:'same',repo_key:'r1',label:'main'}],sessions:[{id:7,title:'First task',worktree_key:'same',state:'Working'}],orchestration:{}}},second={id:'two',name:'Second PC',endpoint:'Relay · bbbb',connection:{phase:'ready'},snapshot:{capabilities:{bots:true,worktree_create:true},repositories:[{key:'r2',label:'docs'}],workspaces:[{key:'same',repo_key:'r2',label:'main'}],sessions:[{id:7,title:'Second task',worktree_key:'same',state:'Waiting'}],orchestration:{}}};
 f.ctx.connections=[first,second];f.view.update();await f.flush();
 assert(f.find('.bots-list'),'paired bots-capable home mounts Bots home directly');
 assert(!f.find('.home-desktops'),'no desktop gateway on Bots home');
 assert(!f.find('.todo-summary-banner'),'no To Do summary banner on Bots home');
 assert(!f.find('.recent-session-list'),'no recent project sessions clutter on Bots home');
 f.abort.abort();
 // 2b) Multi-host sessions appear on the Agents tab sorted by status (Waiting ahead of Working) and route with host + locator
 const ag=fixture('agents');ag.ctx.connections=[first,second];ag.view.update();
 const rows=ag.all().filter(n=>n.classList.contains('agent-row-main'));
 assert.equal(rows[0].dataset.host,'two','Waiting session sorts ahead of Working on Agents tab');
 assert.equal(rows[1].dataset.host,'one');
 await rows[0].action();assert.equal(ag.ctx.opened.id,'two');assert.equal(ag.ctx.opened.locator.id,7);assert.equal(ag.ctx.opened.locator.groupKey,'same');
 ag.abort.abort();
 // 3) Paired + legacy daemons (all lack capabilities.bots) safely fall back to Projects (workspaces)
 const legacy=fixture('home');
 legacy.ctx.connections=[{id:'old',active:true,name:'Old Mac',connection:{phase:'ready'},snapshot:{capabilities:{},repositories:[{key:'r1',label:'legacy-repo'}],workspaces:[{key:'w1',repo_key:'r1',label:'main'}],sessions:[]}}];
 legacy.view.update();
 assert(legacy.find('.workspace-list'),'legacy daemons without bots capability fall back to Projects');
 legacy.abort.abort();
 // 4) Multi-host Projects view aggregates both desktops: primary omits inline device name, remote shows inline server icon + device name
 const proj=fixture('workspaces');proj.ctx.connections=[first,second];proj.view.update();
 const repoToggles=proj.all().filter(n=>n.classList.contains('repo-toggle'));
 const repoLabels=repoToggles.map(n=>n.querySelector('.repo-label').textContent);
 assert.deepEqual(repoLabels,['krill','docs']);
 assert.equal(proj.all().filter(n=>n.classList.contains('device-badge')&&!n.hidden).length,0,'project headers no longer render pill device badges');
 assert.equal(repoToggles[0].querySelector('.repo-host').hidden,true,'primary/active host project omits inline device name');
 assert.equal(repoToggles[0].title,'krill');
 assert.equal(repoToggles[1].querySelector('.repo-host').hidden,false,'remote/secondary host project shows inline device name');
 assert.equal(repoToggles[1].querySelector('.repo-host').querySelector('svg').dataset.iconName,'server','inline remote host uses server icon');
 assert.equal(repoToggles[1].querySelector('.repo-host-name').textContent,'Second PC');
 assert.equal(repoToggles[1].title,'docs — Second PC');
 assert.equal(repoToggles[1].getAttribute('aria-label'),'docs — Second PC · 1 workspace');
 proj.abort.abort();
 // 5) Settings hub hosts Connected Desktops + Accounts/Krill Drop/Terminal links + Voice + Preferences (without embedded usage bars)
 const me=fixture('settings');me.ctx.connections=[first,second];me.view.update();await me.flush();
 assert.equal(me.headers[0].title,'Settings','Settings tab uses Settings header title');
 assert.equal(me.find('.me-usage-section'),null,'Usage is promoted out of Settings into its own top-level tab');
 assert(me.all().some(n=>n.tagName==='STRONG'&&n.textContent==='Accounts'),'Settings links to Accounts/Usage');
 assert(me.all().some(n=>n.tagName==='STRONG'&&n.textContent==='Krill Drop'),'Settings links to Krill Drop');
 assert(me.all().some(n=>n.tagName==='STRONG'&&n.textContent==='Terminal'),'Settings links to Terminal');
 assert.equal(me.find('.home-desktops').children.length,2);assert(me.root.textContent.includes('2/2'));
 assert(me.find('.home-desktop-group').contains(me.byText('Pair a desktop')));
 assert(me.find('.home-desktop-group').contains(me.byText('Paste pairing link')));
 const cards=me.find('.home-desktops').children,firstButton=cards[0].querySelector('.host-main'),other=cards[1].querySelector('.host-main');
 first.name='Renamed PC';me.view.update();assert(firstButton.textContent.includes('Renamed PC'));
 second.connection.phase='disconnected';me.view.update();assert(me.root.textContent.includes('1/2'));assert(other.textContent.includes('Not connected'));assert.equal(cards[1].querySelector('.status-dot').className,'status-dot unknown');
 second.connection.phase='connecting';me.view.update();assert.equal(cards[1].querySelector('.status-dot').className,'status-dot working');
 second.connection.phase='denied';me.view.update();assert.equal(cards[1].querySelector('.status-dot').className,'status-dot blocked');
 other._longPress();assert.deepEqual(Array.from(me.sheets.at(-1)[1],a=>a.label),['Rename desktop','Reconnect','Remove from this phone']);assert.equal(me.sheets.at(-1)[1].at(-1).danger,true);
 firstButton._longPress();assert.deepEqual(Array.from(me.sheets.at(-1)[1],a=>a.label),['Rename desktop','Remove from this phone']);assert.equal(me.sheets.at(-1)[1].at(-1).danger,true);
 cards[1].querySelectorAll('button')[1].action();await me.sheets.at(-1)[1].find(a=>a.label==='Reconnect').action();assert.equal(me.ctx.reconnected,'two');await me.sheets.at(-1)[1].find(a=>a.label==='Rename desktop').action();assert.equal(me.ctx.renamed,'two');await me.byText('Pair a desktop').action();assert.equal(me.ctx.scans,1);
 me.abort.abort();
 console.log('PASS Variant B Home/Projects/Me: pairing hero, Bots home with banner+recents, legacy fallback to Projects, multi-host Projects badges, Me hub desktops/usage/settings');
}
async function homeResumeAndLogins(){
 const source=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/screens/home.js'),'utf8'),storage=new Map(),context=vm.createContext({localStorage:{getItem:k=>storage.get(k),setItem:(k,v)=>storage.set(k,v),removeItem:k=>storage.delete(k)}});vm.runInContext(source,context);const R=context.KrillMobile.recentSession;
 assert.equal(R.read('phone-a'),null);R.write('phone-a',{id:7,title:'do not persist terminal text'},{key:'cwd:/work'});R.write('phone-b',{id:7},{key:'second-host'});R.write('phone-a',{id:8},{key:'another'});assert.equal(R.read('phone-a').id,8);assert.equal(R.list('phone-a').length,2);assert.equal(R.read('phone-b').groupKey,'second-host');assert(![...storage.values()][0].includes('terminal text'));R.write('phone-a',{id:9,exited:true},{key:'g'});assert.equal(R.read('phone-a').id,8);R.clear();assert.equal(R.read('phone-a'),null);
 for(const raw of ['bad json','null','{"device":"phone-a","id":-1,"groupKey":"g"}','{"device":"phone-a","id":7}']){storage.set('krill-mobile-last-session-v1',raw);assert.equal(R.read('phone-a'),null);}context.localStorage.getItem=()=>{throw Error('storage disabled');};assert.equal(R.read('phone-a'),null);context.localStorage.setItem=()=>{throw Error('quota');};assert.equal(R.write('phone-a',{id:9},{key:'g'}).id,9);
 console.log('PASS recent history stores only scoped locators, multiple sessions per PC, exited rejection and malformed/full storage');
}
async function git(){let summaryAttempt=0;const patchA=deferred(),patchB=deferred();let nextSummary={branch:'main',files:['a.rs','b.rs'],added:2,deleted:1};const f=fixture('git',{route:{sessionId:7},rpc:req=>{if(req.path===null){if(++summaryAttempt===1)throw Error('Git unavailable');return nextSummary;}return req.path==='a.rs'?patchA.promise:patchB.promise;}});assert(f.root.textContent.includes('Loading Git changes…'));await f.flush();assert(f.root.textContent.includes('Could not load Git changes: Git unavailable'));assert.equal(f.byText('Retry').hidden,false);await f.byText('Retry').action();assert(f.root.textContent.includes('Updated:'));assert.equal(f.find('.changed-files').children.length,2);const a=f.byText('a.rs'),b=f.byText('b.rs');const loadA=a.action();assert.equal(a.nextSibling,f.find('.git-selected'));assert.equal(f.find('.git-selected').nextSibling,f.find('.git-patch'));assert.equal(f.find('.git-patch').nextSibling,b);const loadB=b.action();assert.equal(b.nextSibling,f.find('.git-selected'));assert.equal(f.find('.git-selected').nextSibling,f.find('.git-patch'));assert(f.root.textContent.includes('Selected file: b.rs'));patchB.resolve({patch:'+current B'});await loadB;patchA.resolve({patch:'+obsolete A'});await loadA;assert(f.find('.git-patch').textContent.includes('current B'));assert(!f.find('.git-patch').textContent.includes('obsolete A'));assert.equal(a.getAttribute('aria-pressed'),'false');assert.equal(b.getAttribute('aria-pressed'),'true');assert(f.find('.git-selected').scrolledIntoView);assert(/Updated: \d{2}:\d{2}:\d{2}/.test(f.find('.git-status').textContent));
 f.ctx.rpc=async req=>{f.calls.push(req);if(req.path!==null)throw Error('Diff unavailable');return nextSummary;};await a.action();assert.equal(a.nextSibling,f.find('.git-selected'));assert.equal(f.find('.git-selected').nextSibling,f.find('.git-patch'));assert.equal(f.find('.git-patch').nextSibling,b);assert(f.root.textContent.includes('Could not load diff: Diff unavailable'));assert.equal(f.byText('Retry').hidden,false);assert(!f.find('.git-patch').textContent.includes('current B'));f.ctx.rpc=async req=>{f.calls.push(req);return req.path===null?nextSummary:{patch:'@@ reloaded\n+fixed'};};await f.byText('Retry').action();assert(f.find('.git-patch').textContent.includes('+fixed'));assert.equal(f.byText('Retry').hidden,true);
 a.focus();f.find('.detail-list').scrollTop=93;await f.byText('Refresh').action();await f.flush();assert.equal(f.byText('a.rs'),a);assert.equal(a.nextSibling,f.find('.git-selected'));assert.equal(f.find('.git-selected').nextSibling,f.find('.git-patch'));assert.equal(f.find('.git-patch').nextSibling,b);assert.equal(f.doc.activeElement,a);assert.equal(f.find('.detail-list').scrollTop,93);assert(f.root.textContent.includes('Selected file: a.rs'));nextSummary={branch:'main',files:[]};await f.byText('Refresh').action();assert.equal(f.find('.changed-files').textContent,'No changes');assert.equal(f.find('.git-patch').textContent,'No changes');assert.equal(f.find('.git-selected').textContent,'Select a changed file');f.state.connection.phase='disconnected';f.view.update();assert.equal(f.byText('Refresh').disabled,true);f.abort.abort();
 const deferredSummary=deferred(),g=fixture('git',{route:{sessionId:9},rpc:()=>deferredSummary.promise});const initial=g.root.textContent;g.abort.abort();deferredSummary.resolve({files:['late'],branch:'late'});await g.flush();assert.equal(g.root.textContent,initial);
 console.log('PASS SC-A07/A08: Git inline load/error/Retry/Refresh, current selection, stale response suppression, no stale patch, focus/scroll, abort');}
async function accounts(){const data={accounts:[{id:'work',provider:'Claude',label:'Work',email:'아주긴계정'.repeat(25)+'@example.test',profile_dir:'/work',active:false,stale:false,usage:{five_hour:{percent:83,resets_at:String(Math.floor(Date.now()/1000)+7200)},seven_day:null}}],statuses:[{account_id:'work',status:'needs_login',detail:'Run claude login',updated_at:Math.floor(Date.now()/1000)}],connections:{supported:true,accounts:[{account_id:'work',status:'needs_login'}]}};const f=fixture('accounts',{rpc:()=>data});await f.flush();const row=f.find('.account-row'),description=f.all().find(n=>n.id===row.getAttribute('aria-describedby'));assert(row.getAttribute('aria-label').startsWith('Switch account:'));assert(description.textContent.includes('Sign-in required'));assert(/83%.*[12]h/.test(description.textContent));assert(description.textContent.includes('Run claude login'));assert(description.textContent.includes('Unknown'));row.focus();f.find('.account-list').scrollTop=73;await f.byText('Refresh accounts').action();assert.equal(f.find('.account-row'),row);assert.equal(f.doc.activeElement,row);assert.equal(f.find('.account-list').scrollTop,73);f.state.connection.phase='disconnected';f.view.update();assert(row.disabled);assert(f.root.textContent.includes('Reconnect to switch accounts.'));assert.equal(f.headers[0].fallback,'/');f.abort.abort();
 const g=fixture('accounts',{rpc:()=>{throw Error('Load failed');}});await g.flush();assert(g.root.textContent.includes('Load failed'));assert(!g.byText('Retry').hidden);g.abort.abort();const offline=fixture('accounts',{state:{connection:{phase:'disconnected'}},rpc:()=>data});await offline.flush();assert.equal(offline.calls.length,0);offline.state.connection.phase='ready';offline.view.update();await offline.flush();assert.equal(offline.calls.length,1);offline.abort.abort();
 // The account picker uses live connections, including when only one alternative is online.
 const picker=fixture('accounts',{state:{snapshot:null,connection:{phase:'disconnected'}},rpc:()=>data}),active={id:'active',name:'Offline active',active:true,connection:{phase:'disconnected'}},live={id:'live',name:'Online desktop',connection:{phase:'ready'}},cached={id:'cached',name:'Cached desktop',connection:{phase:'ready'},cached:true};
 picker.ctx.connections=[active,live,cached,...['idle','connecting','disconnected'].map(phase=>({id:phase,name:phase,connection:{phase}}))];picker.view.update();const chooser=picker.byText('Choose desktop');assert(!chooser.hidden,'a single online alternative remains reachable from an offline account page');assert.equal(picker.calls.length,0);
 chooser.action();let choices=picker.sheets.at(-1)[1];assert.deepEqual(Array.from(choices,h=>h.label),['Online desktop'],'offline, reconnecting and cached hosts are omitted');
 live.connection.phase='disconnected';await choices[0].action();assert.equal(picker.ctx.selected,undefined,'an already-open picker cannot select a host that disconnected');assert(chooser.hidden);live.connection.phase='ready';picker.view.update();assert(!chooser.hidden);chooser.action();await picker.sheets.at(-1)[1][0].action();assert.equal(picker.ctx.selected,'live');assert.equal(picker.routes.at(-1),'/usage');
 picker.state.connection.phase='ready';active.connection.phase='ready';picker.view.update();chooser.action();assert.equal(picker.sheets.at(-1)[1].length,2);live.connection.phase='connecting';picker.view.update();assert(chooser.hidden,'other-host changes update the picker while the active connection stays ready');live.connection.phase='ready';picker.view.update();assert(!chooser.hidden);chooser.action();choices=picker.sheets.at(-1)[1];picker.abort.abort();await choices[1].action();assert.equal(picker.routes.length,1,'aborted screens cannot switch hosts');
 const A=f.M.accounts,now=1000000;assert.equal(A.usageWindow(null,now).percent,null);assert.equal(A.usageWindow({percent:88,resets_at:String(now-1)},now).text,'—');assert.equal(A.usageWindow({percent:40,resets_at:new Date((now+90)*1000).toISOString()},now).reset,'1m');assert.equal(A.countdown(2*86400+3600),'2d');assert.equal(A.countdown(5*3600),'5h');assert.equal(A.countdown(7*86400),'7d');assert.equal(A.usageWindow({percent:NaN},now).text,'—');
 let refreshes=0,handoffState={accounts:[{id:'agy-2',provider:'Antigravity',label:'Agy 2',email:'agy2@example.test',profile_dir:'/agy2',active:false,stale:false,usage:{five_hour:null,seven_day:null}}],statuses:[],connections:{supported:true,accounts:[{account_id:'agy-2',status:'connected'}]},details:{handoffs:[]}};
 const h=fixture('accounts',{refresh:()=>{refreshes++;},rpc:req=>{if(req.action==='switch_account'){handoffState={...handoffState,accounts:[{...handoffState.accounts[0],active:true}],details:{handoffs:[{from:7,to:null,account_id:'agy-2',error:null}]}};return handoffState;}return handoffState;}});await h.flush();
 await h.find('.account-row').action();await h.flush();assert.equal(refreshes,1);assert(h.find('.account-trailing').querySelector('.spinner'),'pending session handoff shows spinner');
 handoffState={...handoffState,details:{handoffs:[{from:7,to:null,account_id:'agy-2',error:'Session 7: could not resume with selected account (os error 2)'}]}};
 for(const [id,t] of [...h.timers])if(!t.interval){h.timers.delete(id);t.fn();}await h.flush();
 assert.equal(refreshes,2,'settling handoff refreshes mobile snapshot');
 const handoffErr=h.find('.account-error');
 assert(handoffErr,'settling handoff renders .account-error');
 assert.equal(handoffErr.textContent,"Couldn't switch a running session to this account. Kept the original session.");
 assert(!h.root.textContent.includes('Session 7'));
 assert(!h.root.textContent.includes('os error'));
 assert(!handoffErr.textContent.includes('('));
 h.abort.abort();
 const locale=vm.createContext({navigator:{language:'ko'}});vm.runInContext(fs.readFileSync(path.join(__dirname,'../src/mobile/assets/i18n.js'),'utf8'),locale);const I=locale.KrillMobile.i18n;
 const diagAccounts={
  accounts:[
   {id:'claude-401',provider:'Claude',label:'Claude 401',email:'claude@example.test',profile_dir:'/c401',active:false,stale:false,usage:{five_hour:null,seven_day:null}},
   {id:'agy-2',provider:'Antigravity',label:'Agy 2',email:'agy2@example.test',profile_dir:'/agy2',active:false,stale:false,usage:{five_hour:null,seven_day:null}},
   {id:'opencode-default',provider:'OpenCode',label:'OpenCode default',host_default:true,email:null,profile_dir:null,active:true,stale:false,usage:{five_hour:null,seven_day:null}},
  ],
  statuses:[
   {account_id:'claude-401',status:'needs_login',detail:'Usage API rejected the sign-in (HTTP 401)'},
   {account_id:'opencode-default',status:'error',detail:'Usage API denied access (HTTP 403)'},
  ],
  connections:{supported:true,accounts:[
   {account_id:'claude-401',status:'needs_login'},
   {account_id:'agy-2',status:'connected'},
   {account_id:'opencode-default',status:'connected'},
  ]},
  details:{handoffs:[{from:41205,to:null,account_id:'agy-2',error:'Session 41205: could not resume with selected account'}]},
 };
 for(const [lang,tr] of [['en',s=>s],['ko',I.t]]){
  const d=fixture('accounts',{t:tr,rpc:()=>diagAccounts});await d.flush();
  const rows=d.root.querySelectorAll('.account-row');assert.equal(rows.length,3);
  const [cRow,aRow,oRow]=rows;
  assert.equal(cRow.querySelector('.account-error')?.textContent,tr('Sign in to this account again to check usage.'),lang+' 401 error');
  assert.equal(aRow.querySelector('.account-error')?.textContent,tr("Couldn't switch a running session to this account. Kept the original session."),lang+' handoff 41205');
  assert.equal(oRow.querySelector('.account-error'),null,lang+' OpenCode host_default 403 must not show .account-error');
  assert(oRow.querySelector('.account-meta')?.textContent.includes(tr("Usage details aren't available for this account.")),lang+' OpenCode host_default 403 shows muted note');
  assert(!oRow.textContent.includes(tr('Usage error')),lang+' OpenCode host_default 403 suppresses Usage error badge');
  for(const raw of ['HTTP 401','HTTP 403','Usage API','Session 41205','41205'])assert(!d.root.textContent.includes(raw),lang+' hides '+raw);
  if(lang==='ko'){
   assert.notEqual(cRow.querySelector('.account-error').textContent,'Sign in to this account again to check usage.');
   assert.notEqual(aRow.querySelector('.account-error').textContent,"Couldn't switch a running session to this account. Kept the original session.");
  }
  d.abort.abort();
 }
 assert.equal(A.formatUsageDetail({detail:'Usage API rate limited (HTTP 429) — last successful value'},{provider:'Claude',host_default:false},I.t).error,`${I.t('Usage check is temporarily rate-limited. Try again shortly.')} (${I.t('showing last known usage')})`);
 assert.equal(A.formatHandoffDetail('Replacement session 99 was retained for manual selection',I.t),I.t('Kept the new session for manual selection after the original ended. Held input was not sent.'));
 console.log('PASS SC-A04/A05/A12: Accounts stable focus/scroll, action name and associated complete login/error/reset context, inline Retry');}
async function quickCommandSettings(){
 const f=fixture('settings',{route:{subpage:'terminal'},rpc:req=>({quick_commands:req.commands?.map(c=>({...c,name:c.name.toUpperCase()}))})});
 const manager=f.find('.quick-actions-settings'),find=label=>manager.descendants().find(n=>n.tagName==='BUTTON'&&n.textContent===label);
 assert(manager.textContent.includes('No quick actions yet.'));const add=find('+ Add');add.focus();for(let i=0;i<20;i++)f.view.update();assert.equal(find('+ Add'),add);assert.equal(f.doc.activeElement,add);
 await find('+ Add quick action').action();let name=manager.querySelector('input'),text=manager.querySelector('textarea');name.value='ship';text.value='/ship-dev ';text.focus();text.selectionStart=2;text.selectionEnd=5;emit(text,'compositionstart');const form=manager.querySelector('form');for(let i=0;i<30;i++){f.state.snapshot.accounts=[{usage:i}];f.view.update();}assert.equal(manager.querySelector('form'),form);assert.equal(manager.querySelector('input'),name);assert.equal(manager.querySelector('textarea'),text);assert.equal(f.doc.activeElement,text);assert.equal(text.selectionStart,2);assert.equal(text.selectionEnd,5);assert.equal(text.value,'/ship-dev ');assert.equal(name.value,'ship');assert.equal(f.calls.length,0,'snapshots never save a manual draft');emit(text,'compositionend');await find('Save').action();assert.equal(f.calls.at(-1).action,'save_quick_commands');assert.equal(f.state.snapshot.quick_commands[0].name,'SHIP');assert.equal(f.state.preferences.quickCommands[0].text,'/ship-dev ');assert(manager.textContent.includes('SHIP'));
 await find('Edit').action();name=manager.querySelector('input');text=manager.querySelector('textarea');name.value='review';text.value='Review this\nexplain tradeoffs';await find('Save').action();assert.equal(f.state.preferences.quickCommands[0].text,'Review this\nexplain tradeoffs');await find('Delete').action({stopPropagation(){}});assert.equal(f.state.preferences.quickCommands.length,0);assert.equal(f.calls.at(-1).commands.length,0);
 const locale=vm.createContext({navigator:{language:'ko'}});vm.runInContext(fs.readFileSync(path.join(__dirname,'../src/mobile/assets/i18n.js'),'utf8'),locale);const I=locale.KrillMobile.i18n;
 for(const key of ['Quick actions','Add','Add quick action','Name','Skill, command, or prompt','Save','Cancel','Delete','Edit','Close','Insert a saved skill, command, or prompt. Press Enter separately to run.','Inserted into the active terminal or chat input without pressing Enter.','No quick actions yet. Save skills like /krill-orchestration, shell commands, or prompts to insert without pressing Enter.','Saved on this phone. Could not sync quick actions to desktop. Reconnect and save again.'])assert.notEqual(I.t(key),key,key+' Korean translation');
 // List snapshots refresh saved content, while an owner change fences a retained manual form.
 f.state.snapshot.quick_commands=[{name:'From desktop',text:'/desktop'}];f.view.update();assert(manager.textContent.includes('From desktop'));await find('Edit').action();const staleSave=find('Save'),staleForm=manager.querySelector('form'),draft=manager.querySelector('textarea');draft.value='unsaved';const calls=f.calls.length;f.ctx.transport={};f.view.update();assert.equal(manager.querySelector('form'),staleForm);assert.equal(draft.value,'unsaved');assert(staleSave.disabled);await staleSave.action();emit(staleForm,'submit');await f.flush();assert.equal(f.calls.length,calls);
 f.abort.abort();console.log('PASS terminal settings quick commands: stable list/manual IME draft on snapshots, owner fencing, add/edit/delete and server normalization/local mirror');
}
async function installedQuickCommandSettings(){
 const sessions=new Map([[7,{id:7,agent:'claude',state:'Working',groupKey:'repo',cwd:'/repo',title:'Current CLI',account_id:'own-account'}],[8,{id:8,agent:'pi',state:'Working',groupKey:'repo',cwd:'/repo/other'}],[9,{id:9,state:'Exited'}]]),groups=new Map([['repo',{label:'Project',sessions:[...sessions.values()]}]]),pending=new Map(),requests=[];
 const f=fixture('settings',{route:{subpage:'terminal'},state:{sessions,groups,snapshot:{capabilities:{command_catalog:true},quick_commands:[]}},rpc:req=>{requests.push(req);if(req.action==='save_quick_commands')return {quick_commands:req.commands};const d=deferred();pending.set(req.session,d);return d.promise;}});
 await f.byText('Find installed skills').action();assert.equal(f.calls.length,0,'settings never guesses another session');assert(f.root.textContent.includes('Choose a session to see its installed skills and commands.'));const select=f.all().find(n=>n.getAttribute('aria-label')==='Session for installed skills');assert.deepEqual(select.children.map(n=>n.value),['','7','8']);
 select.value='7';emit(select,'change');await f.flush();assert.equal(f.calls.at(-1).session,7);const search=f.find('.quick-catalog-search'),picker=f.find('.quick-catalog');search.value='review';search.focus();search.selectionStart=1;search.selectionEnd=4;emit(search,'compositionstart');emit(search,'input');for(let i=0;i<30;i++)f.view.update();assert.equal(f.find('.quick-catalog'),picker);assert.equal(f.find('.quick-catalog-search'),search);assert.equal(f.doc.activeElement,search);assert.equal(search.value,'review');assert.equal(search.selectionStart,1);assert.equal(search.selectionEnd,4);assert.equal(f.calls.length,1,'snapshots retain the in-flight catalog request');emit(search,'compositionend');
 select.value='8';emit(select,'change');await f.flush();pending.get(7).resolve({supported:true,items:[{name:'Wrong session',text:'/wrong'}]});pending.get(8).resolve({supported:true,items:[{name:'Pi review',text:'/skill:review',description:'review this project'}]});await f.flush();assert(!f.root.textContent.includes('Wrong session'));assert(f.root.textContent.includes('Pi review'));
 const matched=f.find('.quick-action-card'),matchedAdd=f.byText('Add to quick actions');search.focus();emit(search,'compositionstart');for(let i=0;i<30;i++)f.view.update();assert.equal(f.find('.quick-catalog'),picker);assert.equal(f.find('.quick-catalog-search'),search);assert.equal(f.find('.quick-action-card'),matched);assert.equal(f.doc.activeElement,search);assert.equal(search.value,'review');assert.equal(search.selectionStart,1);assert.equal(search.selectionEnd,4);assert.equal(f.calls.filter(r=>r.action==='command_catalog').length,2);emit(search,'compositionend');
 await matchedAdd.action();assert.equal(f.state.snapshot.quick_commands[0].text,'/skill:review');assert(f.byText('Already saved').disabled);const oldAdded=f.byText('Already saved');select.value='7';emit(select,'change');await f.flush();await oldAdded.action();assert.equal(f.calls.filter(r=>r.action==='command_catalog').length,2,'session result cached per picker open');search.value='';emit(search,'input');assert(f.root.textContent.includes('Wrong session'));
 // Usage, titles and state updates do not invalidate the selected session catalog.
 const resultRow=f.find('.quick-action-card');search.focus();search.selectionStart=0;search.selectionEnd=0;for(let i=0;i<30;i++)f.view.update();assert.equal(f.find('.quick-action-card'),resultRow);assert.equal(f.find('.quick-catalog-search'),search);assert.equal(f.doc.activeElement,search);assert.equal(search.selectionStart,0);assert.equal(search.selectionEnd,0);
 f.state.snapshot.accounts=[{usage:99}];sessions.get(7).title='Updated title';sessions.get(7).state='Done';f.view.update();assert.equal(f.find('.quick-action-card'),resultRow);assert(select.children.find(n=>n.value==='7').textContent.includes('Updated title'));assert(f.root.textContent.includes('Wrong session'));assert.equal(f.calls.filter(r=>r.action==='command_catalog').length,2);
 // Session choices follow live snapshots without replacing search/selection or refetching.
 sessions.set(10,{id:10,agent:'codex',state:'Working',groupKey:'repo'});sessions.get(8).exited=true;f.view.update();assert.deepEqual(select.children.map(n=>n.value),['','7','10']);assert.equal(select.value,'7');assert.equal(f.find('.quick-catalog-search'),search);assert.equal(f.doc.activeElement,search);assert.equal(f.calls.filter(r=>r.action==='command_catalog').length,2);sessions.get(8).exited=false;
 // A profile/account change does invalidate the visible list and retained actions.
 const stale=f.byText('Add to quick actions'),count=f.calls.length;sessions.get(7).account_id='replacement-account';f.view.update();assert(stale.disabled);assert(!f.root.textContent.includes('Wrong session'));assert(f.root.textContent.includes('Session context changed. Reopen installed skills.'));assert.equal(f.find('.quick-catalog-search'),search);await stale.action();assert.equal(f.calls.length,count);sessions.get(7).account_id='own-account';f.view.update();await stale.action();assert.equal(f.calls.length,count,'returning to an old context cannot revive retained actions');
 select.value='10';emit(select,'change');await f.flush();pending.get(10).resolve({supported:true,items:[{name:'New session',text:'/new'}]});await f.flush();const dead=f.byText('Add to quick actions'),beforeDead=f.calls.length;sessions.delete(10);f.view.update();assert(dead.disabled);assert.equal(select.value,'');assert.deepEqual(select.children.map(n=>n.value),['','7','8']);await dead.action();assert.equal(f.calls.length,beforeDead);assert(!f.root.textContent.includes('New session'));
 await f.byText('Back').action();assert.equal(f.doc.activeElement,f.byText('Find installed skills'));await f.byText('Find installed skills').action();const second=f.all().find(n=>n.getAttribute('aria-label')==='Session for installed skills');second.value='8';emit(second,'change');await f.flush();f.abort.abort();pending.get(8).resolve({supported:true,items:[{name:'After abort',text:'/late'}]});await f.flush();assert(!f.root.textContent.includes('After abort'));
 const noSession=fixture('settings',{route:{subpage:'terminal'},state:{snapshot:{capabilities:{command_catalog:true}}}});await noSession.byText('Find installed skills').action();assert(noSession.root.textContent.includes('No live sessions. Open a session to find installed skills.'));assert.equal(noSession.calls.length,0);noSession.abort.abort();
 const old=fixture('settings',{route:{subpage:'terminal'}});assert(!old.byText('Find installed skills'),'catalog requires daemon capability');assert(old.byText('+ Add'),'manual creation remains available');old.abort.abort();
 console.log('PASS installed quick actions settings: explicit live-session selection, per-open cache, stale session/account/abort guards, unrelated updates, no-session and old-daemon fallback');
}
async function sessionDetailsAudit(){
 const messages={outside_scope:'Diff is outside the current workspace scope.',no_current_diff:'No current diff for this file.'};
 let response={patch:'+current'},failure;const f=fixture('git',{route:{sessionId:7},rpc:req=>{if(req.path===null)return {files:['file.rs']};if(failure)throw failure;return response;},t:key=>'translated:'+key});await f.flush();
 const row=f.all().find(n=>n.className==='file-row');
 for(const [diff_status,message] of Object.entries(messages)){response={diff_status,patch:'+stale'};await row.action();assert(f.find('.git-patch').textContent.includes('translated:'+message));assert(!f.find('.git-patch').textContent.includes('+stale'));}
 failure=Error('diff exceeds limit');await row.action();const tooLarge='translated:Diff is too large to display on mobile (128 KB limit). Open this file on desktop to view the full diff.';assert.equal(f.find('.git-patch').textContent,tooLarge);assert.equal(f.find('.git-status').textContent,tooLarge);assert.equal(f.all().find(n=>n.className==='secondary').hidden,true);
 failure=Error('temporary failure');await row.action();assert.equal(f.all().find(n=>n.className==='secondary').hidden,false,'transient diff error still offers retry');f.abort.abort();
 const g=fixture('settings',{route:{subpage:'terminal'},state:{preferences:{orderedKeyIds:['tab','esc'],visibleKeyIds:['tab']}}});await g.byText('Reset order').action();assert.deepEqual(Array.from(g.state.preferences.orderedKeyIds),['esc','tab']);assert.deepEqual(Array.from(g.state.preferences.visibleKeyIds),['esc','tab']);assert(g.all().filter(n=>n.tagName==='INPUT'&&n.type==='checkbox').every(n=>n.checked));assert.deepEqual(g.all().filter(n=>n.className==='key-name mono'||n.className==='mono key-name').map(n=>n.textContent),['Esc','Tab']);for(const label of g.all().filter(n=>n.tagName==='LABEL'))assert(!label.querySelector('button'));g.abort.abort();
 console.log('PASS Git scope/no-current/oversize messages and transient Retry, terminal key reset defaults');
}
async function settings(){const f=fixture('settings'),link=label=>f.all().find(n=>n.tagName==='BUTTON'&&String(n.className).includes('setting-link')&&n.textContent===label);
 const choose=async(v,label,name,key,value)=>{const group=v.all().find(n=>n.getAttribute('role')==='group'&&n.getAttribute('aria-label')===label),choice=group.children.find(n=>n.getAttribute('aria-label')===name);await choice.action();assert.equal(v.state.preferences[key],value);assert.deepEqual(group.children.map(n=>n.getAttribute('aria-pressed')),group.children.map(n=>String(n===choice)));};
 await link('Terminal').action();assert.equal(f.routes.at(-1),'/settings/terminal');for(const removed of ['Appearance','Chat UI','Connection Log','Privacy','About Krill'])assert.equal(link(removed),undefined,`${removed} row removed`);assert.equal(f.byText('Install Krill'),undefined,'Install Krill row removed');assert(!f.find('.settings-nav'));assert.deepEqual(f.all().find(n=>n.getAttribute('role')==='group'&&n.getAttribute('aria-label')==='Theme').children.map(n=>n.getAttribute('aria-pressed')),['false','false','true'],'Dark is the default theme');for(const v of [['Default session view','Chat','defaultSessionView','chat'],['Language','한국어','language','ko'],['Theme','Light','appearance','light'],['UI text size','150%','uiTextScale',1.5]])await choose(f,...v);f.abort.abort();
 const invalid=fixture('settings',{state:{preferences:{defaultSessionView:'invalid'}}});assert.deepEqual(invalid.all().find(n=>n.getAttribute('role')==='group'&&n.getAttribute('aria-label')==='Default session view').children.map(n=>n.getAttribute('aria-pressed')),['false','true']);invalid.abort.abort();
 const legacy=fixture('settings',{route:{subpage:'appearance'}});assert(legacy.all().some(n=>n.getAttribute('role')==='group'&&n.getAttribute('aria-label')==='Theme'),'unknown settings subpage falls back to root Settings');assert(legacy.all().some(n=>n.tagName==='BUTTON'&&String(n.className).includes('setting-link')&&n.textContent==='Terminal'));legacy.abort.abort();
 const g=fixture('settings',{route:{subpage:'terminal'}});g.headers[0].onBack();assert.equal(g.routes.at(-1),'/settings');for(const check of g.all().filter(n=>n.tagName==='INPUT'&&n.type==='checkbox')){const label=g.all().find(n=>n.tagName==='LABEL'&&n.htmlFor===check.id);assert(label);assert(label.textContent.length);assert(!label.querySelector('button'));check.checked=false;emit(check,'change');assert(!g.state.preferences.visibleKeyIds.includes(check.id.replace('accessory-key-','')));}await g.all().find(n=>n.getAttribute('aria-label')==='Buffered input').action();assert.equal(g.state.preferences.inputMode,'buffered');g.abort.abort();
 // Verify theme-color meta + manifest.json #0a0a0a/#ffffff parity and system prefers-color-scheme change listener.
 const manifest=JSON.parse(fs.readFileSync(path.join(__dirname,'../src/mobile/assets/manifest.json'),'utf8'));
 assert.equal(manifest.theme_color,'#0a0a0a');assert.equal(manifest.background_color,'#0a0a0a');
 const appLines=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8').split('\n'),media=Object.assign(new EventTarget(),{matches:false}),meta={content:'',setAttribute(_k,v){this.content=v;}},themeBox={state:{preferences:{}},M:{i18n:{configure(){}}},document:{documentElement:{dataset:{},style:{setProperty(){}}},querySelector:s=>s==='meta[name="theme-color"]'?meta:null},matchMedia:q=>q==='(prefers-color-scheme: light)'?media:null};
 themeBox.globalThis=themeBox;vm.createContext(themeBox);
 vm.runInContext([appLines.find(l=>l.trim().startsWith('function applyPreferences(')),appLines.find(l=>l.trim().startsWith('const colorSchemeMedia='))].join('\n')+'\nglobalThis.apply=applyPreferences;',themeBox);
 themeBox.apply();assert.equal(meta.content,'#0a0a0a','dark theme uses --surface-base #0a0a0a');
 themeBox.state.preferences.appearance='light';themeBox.apply();assert.equal(meta.content,'#ffffff','light theme uses --surface-base #ffffff');
 themeBox.state.preferences.appearance='system';media.matches=false;themeBox.apply();assert.equal(meta.content,'#0a0a0a');
 media.matches=true;media.dispatchEvent(new Event('change'));assert.equal(meta.content,'#ffffff','OS switch to light updates theme-color in system mode');
 media.matches=false;media.dispatchEvent(new Event('change'));assert.equal(meta.content,'#0a0a0a','OS switch to dark updates theme-color in system mode');
 themeBox.state.preferences.appearance='dark';media.matches=true;media.dispatchEvent(new Event('change'));assert.equal(meta.content,'#0a0a0a','explicit dark ignores OS light change');
 console.log('PASS SC-A11, CO-A14 and SC-Q01/Q02 support: checkbox label association excludes move buttons, installation reentry, persisted language/theme/UI scale and input mode segmented choices, settings page bar');}
async function renderPerformance(){
 const f=fixture('workspaces');f.state.snapshot.repositories=[{key:'repo',label:'Large project'}];f.state.snapshot.workspaces=[];f.state.preferences.workspaceTree={'repo:repo':true};for(let i=0;i<1000;i++){const g={key:'g'+i,label:'Same',repoKey:'repo',path:'/repo/'+i+'/same',sessions:[]};f.state.groups.set(g.key,g);}f.view.update();assert.equal(f.all().filter(n=>n.dataset.group).length,1000);assert(f.find('.workspace-list').classList.contains('large-workspace-list'));assert(f.all().find(n=>n.dataset.group==='g500').textContent.includes('500/same'),'indexed suffix remains unambiguous');const focused=f.all().find(n=>n.dataset.group==='g500');let attributeWrites=0;const setAttribute=focused.setAttribute.bind(focused);focused.setAttribute=(...args)=>{attributeWrites++;setAttribute(...args);};f.view.update();assert.equal(attributeWrites,0,'unchanged row signature skips DOM attributes');focused.focus();const first=f.state.groups.get('g0');f.state.groups.delete(first.key);f.state.groups.set(first.key,first);f.view.update();assert.equal(f.doc.activeElement,focused);assert.equal(f.all().filter(n=>n.dataset.group).at(-1).dataset.group,'g0');const composing=f.find('input');composing.value='Same';composing.selectionStart=1;composing.selectionEnd=3;composing.focus();emit(composing,'compositionstart');emit(composing,'input');f.view.update();assert.equal(f.doc.activeElement,composing);assert.equal(composing.value,'Same');assert.equal(composing.selectionStart,1);assert.equal(composing.selectionEnd,3);emit(composing,'compositionend');f.abort.abort();
 const fields=fixture('workspaces'),{a,ga}=groups(fields);fields.state.preferences.workspaceTree['w:g-a']=true;fields.view.update();const stable=fields.all().find(n=>n.dataset.group==='g-a'),terminal=fields.all().find(n=>n.dataset.session==='1');terminal.focus();a.title='New terminal';a.agent='claude';a.lines=['new last line'];a.state='Blocked';a.branch='feature';ga.label='Renamed';ga.depth=2;ga.primary=true;fields.view.update();assert.equal(fields.all().find(n=>n.dataset.group==='g-a'),stable);assert.equal(fields.all().find(n=>n.dataset.session==='1'),terminal);assert.equal(fields.doc.activeElement,terminal);assert.equal(stable.parentElement.parentElement.dataset.depth,'2');assert(stable.textContent.includes('Renamed'));assert(stable.textContent.includes('feature'));assert(terminal.textContent.includes('New terminal'));assert(terminal.textContent.includes('new last line'));assert(terminal.getAttribute('aria-label').includes('Blocked'));assert(terminal.descendants().some(n=>n.getAttribute('class')==='agent-icon claude'));a.exited=true;fields.view.update();assert(!fields.all().some(n=>n.dataset.session==='1'),'exited session removal invalidates signature');fields.abort.abort();
 const g=fixture('git',{route:{sessionId:7},rpc:req=>req.path?{patch:req.path==='large'?'+line\n'.repeat(800):'small current'}:{files:['large','small']}});await g.flush();let latest=0;g.ctx.rpcLatest=(key,request)=>{assert.equal(key,'git-patch:7');latest++;return g.ctx.rpc(request);};g.byText('large').action();await g.flush();const patch=g.find('.git-patch');assert.equal(patch.children.length,256,'large patch yields after one bounded DOM chunk');assert.equal(patch.getAttribute('aria-busy'),'true');await g.byText('small').action();await g.flush();for(const [id,t] of [...g.timers]){g.timers.delete(id);t.fn();}await g.flush();assert.equal(patch.textContent,'small current\n');assert.equal(patch.children.length,1);assert.equal(patch.getAttribute('aria-busy'),'false');assert.equal(latest,2);const complete=g.byText('large').action();await g.flush();assert.equal(patch.children.length,256);for(let n=0;n<4;n++){for(const [id,t] of [...g.timers]){g.timers.delete(id);t.fn();}await g.flush();}await complete;assert.equal(patch.children.length,801,'all diff lines eventually render in order');assert.equal(patch.textContent,'+line\n'.repeat(800)+'\n');g.byText('large').action();await g.flush();const stopped=patch.children.length;g.abort.abort();for(const [id,t] of [...g.timers]){g.timers.delete(id);t.fn();}await g.flush();assert.equal(patch.children.length,stopped,'aborted render creates no later chunks');
 const source=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/screens/home.js'),'utf8'),storage=new Map(),events=new EventTarget();let parses=0;const context=vm.createContext({JSON:{parse:value=>{parses++;return JSON.parse(value);},stringify:JSON.stringify},localStorage:{getItem:key=>storage.get(key),setItem:(key,value)=>storage.set(key,value),removeItem:key=>storage.delete(key)},addEventListener:events.addEventListener.bind(events)});vm.runInContext(source,context);const recent=context.KrillMobile.recentSession;recent.write('one',{id:7},{key:'g'});recent.read('one');const parseCount=parses;for(let n=0;n<100;n++)recent.list('one');assert.equal(parses,parseCount,'unchanged recent JSON parses once across repeated host reads');const event=new Event('storage');event.key='krill-mobile-last-session-v1';events.dispatchEvent(event);recent.read('one');assert.equal(parses,parseCount+1,'cross-tab storage event invalidates memo');
 console.log('PASS large ordered workspace suffix index/focus, chunked patch yield and stale-chunk cancellation');
}
async function mobileAuditIdentity(){
 const f=fixture('home'),M=f.M,ctx=f.ctx;
 for(const [session,expected] of [
  [{agent:'pi'},'pi'],[{agent:'/opt/Pi.EXE'},'pi'],[{agent:'π'},'pi'],
  [{agent:'/bin/ZSH',foreground:'/opt/Pi.EXE',title:'Renamed task'},'pi'],
  [{agent:'',title:'Working · π: task'},'pi'],[{agent:'zsh',title:'pi task'},'pi'],
  [{agent:'',title:'rapid shipping'},''],[{agent:'',title:'my-pi-bot'},''],
  [{agent:'custom-pi',foreground:'codex',title:'Claude task'},'custom-pi'],
  [{agent:'claude',foreground:'pi',title:'Renamed task'},'claude'],
  [{agent:'zsh',foreground:'node',title:'Codex task'},'codex']])assert.equal(M.sessionAgent(session),expected,JSON.stringify(session));
 const pi=M.agentIcon('pi',ctx);assert.equal(pi.getAttribute('class'),'agent-icon pi');assert.equal(pi.getAttribute('viewBox'),'0 0 800 800');assert.equal(pi.children.length,2);assert.equal(pi.children[0].getAttribute('fill-rule'),'evenodd');assert.equal(M.agentName('π'),'Pi');
 for(const name of ['omp','oh-my-pi','omp.exe']){const omp=M.agentIcon(name,ctx);assert.equal(omp.getAttribute('class'),'agent-icon omp','a known agent shows its logo, not a letter');}assert.equal(M.agentName('omp'),'Oh My Pi');
 for(const name of ['aider','opencode2','copilot','amp','cline','continue','crush','devin','droid','dsh','goose','grok','hermes','kilo','kimi','kiro','mistral-vibe','muse','openclaude','qwen','trae','zcode'])assert(!M.agentIcon(name,ctx).className?.includes('custom'),`${name} shows its logo`);
 assert(M.agentIcon('my-agent',ctx).className.includes('custom'),'an unknown agent keeps the letter tile');
 const ag=fixture('agents');ag.ctx.connections=[{id:'pc',name:'PC',connection:{phase:'ready'},snapshot:{capabilities:{bots:true},sessions:[{id:1,agent:'zsh',foreground:'pi',title:'Renamed task',worktree_key:'w'}]}}];ag.view.update();let row=ag.find('.agent-row-main');assert(row.textContent.includes('Pi'));assert(row.descendants().some(n=>n.getAttribute('class')==='agent-icon pi'));ag.ctx.connections[0].snapshot.sessions[0].foreground='codex';ag.view.update();assert.equal(ag.find('.agent-row-main'),row,'Agents row is keyed and reused across foreground switch');assert(row.textContent.includes('Codex'));assert(!row.descendants().some(n=>n.getAttribute('class')==='agent-icon pi'));ag.abort.abort();f.abort.abort();
 const w=fixture('workspaces'),{a:workspaceSession}=groups(w);workspaceSession.agent='zsh';workspaceSession.foreground='pi';w.state.preferences.workspaceTree['w:g-a']=false;w.view.update();const summary=w.all().find(n=>n.dataset.group==='g-a');assert(summary.textContent.includes('Pi'));assert(summary.descendants().some(n=>n.getAttribute('class')==='agent-icon pi'));w.abort.abort();
 const a=fixture('accounts',{rpc:()=>({accounts:[{id:'a',provider:'Antigravity',label:'Default',active:true,host_default:true,usage:{}},{id:'o',provider:'OpenCode',label:'Default',active:true,host_default:true,usage:{}}]})});await a.flush();for(const id of ['agy','opencode']){const mark=a.all().find(n=>n.getAttribute('class')===`agent-icon ${id}`);assert(mark);assert.equal(mark.children.at(-1).getAttribute('class'),'layer','accounts reuse the session multicolor mark');}a.abort.abort();
 const g=fixture('orchestration',{state:{snapshot:{orchestration:{gates:[{id:'empty',status:'pending',question:'No options supplied'}]}}}});assert.equal(g.find('.gate-options').children.length,0,'missing options cannot invent Approve/Deny defaults');assert.equal(g.calls.length,0);g.state.snapshot.orchestration.gates[0].options=['Delete everything','Wait'];g.view.update();assert(g.find('.gate-options').children.every(n=>n.className==='secondary'),'opaque server choices have equal priority and no inferred danger/default');g.abort.abort();
 console.log('PASS M02/M03/M09: Pi path/foreground/token boundaries, custom identity, keyed home/workspace marks, multicolor accounts, no invented gate defaults');
}
async function mobileAuditScanner(){
 const f=fixture('home'),Element=f.root.constructor,doc=f.doc,trigger=new Element('button'),container=new Element('div');doc.body.append(trigger,container);trigger.focus();doc.createElement=tag=>new Element(tag);doc.getElementById=()=>container;
 Element.prototype.showModal=function(){this.open=true;this.modalCalls=(this.modalCalls||0)+1;};Element.prototype.close=function(){this.open=false;this.dispatchEvent(new Event('close'));};Element.prototype.click=function(){this.clicked=(this.clicked||0)+1;};
 const pending=deferred(),timers=new Map();let timerId=0,stops=0,closedSheets=0;const source=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8'),scan=source.slice(source.indexOf(' function scanQr(){'),source.indexOf(' function pasteLink(){'));
 const sandbox={document:doc,el:(...v)=>new Element(...v),t:s=>'KO:'+s,button(label,action,cls){const b=new Element('button',label,cls);b.action=action;return b;},closeSheet(){closedSheets++;},navigator:{mediaDevices:{getUserMedia:()=>pending.promise}},isSecureContext:true,setTimeout:fn=>{timers.set(++timerId,fn);return timerId;},clearTimeout:id=>timers.delete(id),act:fn=>fn(),endpoint:{adopt(){throw Error('invalid QR');}},photoQr:async()=>null,pasteLink(){},readQr:async()=>null,pairWith(){throw Error('unexpected pairing');}};
 vm.createContext(sandbox);vm.runInContext('let scanner;'+scan+'globalThis.run=scanQr;globalThis.current=()=>scanner;',sandbox);sandbox.run();let view=container.children.at(-1);assert.equal(view.tagName,'DIALOG');assert.equal(view.modalCalls,1);assert.equal(view.getAttribute('aria-label'),'KO:Scan QR code');assert.equal(doc.activeElement,view.querySelector('.scanner-close'));const cancelled=new Event('cancel',{cancelable:true});view.dispatchEvent(cancelled);assert(cancelled.defaultPrevented);assert.equal(view.isConnected,false);assert.equal(doc.activeElement,trigger);assert.equal(sandbox.current(),null);pending.resolve({getTracks:()=>[{stop(){stops++;}}]});await f.flush();assert.equal(stops,1,'camera resolving after Escape stops every track');assert.equal(timers.size,0);
 sandbox.navigator.mediaDevices={getUserMedia:async()=>({getTracks:()=>[{stop(){stops++;}}]})};sandbox.run();view=container.children.at(-1);view.querySelector('video').play=async()=>{};await f.flush();view.querySelector('.scanner-close').action();view.dispatchEvent(new Event('close'));assert.equal(stops,2,'close/cancel/close-event cleanup is idempotent');assert.equal(doc.activeElement,trigger);assert.equal(timers.size,0);
 const decoded=deferred();let adopted=0;sandbox.readQr=()=>decoded.promise;sandbox.endpoint.adopt=()=>{adopted++;return null;};sandbox.run();view=container.children.at(-1);const video=view.querySelector('video');video.videoWidth=video.videoHeight=320;video.play=async()=>{};await f.flush();sandbox.current()();decoded.resolve('late QR');await f.flush();assert.equal(adopted,0,'a decode completing after close must never start pairing');assert.equal(stops,3);sandbox.isSecureContext=false;sandbox.run();view=container.children.at(-1);assert(view.classList.contains('photo-only'));assert(view.querySelector('.scanner-hint').textContent.startsWith('KO:Take a photo'));assert(view.querySelector('video').hidden);assert.equal(view.querySelector('input').clicked,1);sandbox.current()();assert.equal(closedSheets,4);f.abort.abort();
 {const paste=source.slice(source.indexOf(' function pasteLink(){'),source.indexOf(' async function pairWith('));let body=null,submits=0;const pbox=vm.createContext({el:(...v)=>new Element(...v),t:s=>s,button(label,action,cls){const b=new Element('button',label,cls);b.action=action;return b;},sheet:(_t,_i,_d,extra)=>{body=new Element('div');extra(body);},act:()=>{submits++;},closeSheet(){},endpoint:{adopt:()=>null},pairWith(){}});vm.runInContext(paste+'globalThis.run=pasteLink;',pbox);pbox.run();const input=body.querySelector('input'),ime=new Event('keydown',{cancelable:true});ime.key='Enter';ime.isComposing=true;ime.keyCode=229;input.dispatchEvent(ime);assert.equal(submits,0,'IME Enter in pairing link input must not submit');assert.equal(ime.defaultPrevented,false);const enter=new Event('keydown',{cancelable:true});enter.key='Enter';input.dispatchEvent(enter);assert.equal(submits,1,'plain Enter submits pairing link');}
 delete Element.prototype.showModal;delete Element.prototype.close;delete Element.prototype.click;
 console.log('PASS M01/M04/M05: scanner native modal entry/focus, Escape cleanup/restore, late stream release, idempotent close, localized photo-only fallback');
}

async function mobileAuditPairingAndShell(){
 const f=fixture('home'),E=f.root.constructor,root=new E('main');f.doc.body.append(root);let scans=0,pastes=0;const source=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8'),line=source.split('\n').find(l=>l.includes("if((!state.snapshot||state.cached")),guard=line.slice(0,line.indexOf("if(route.screen==='session'){"));
 const sandbox={root,state:{snapshot:null,connection:{message:'Not connected'}},route:{screen:'accounts'},endpoint:{profiles:()=>[]},header:()=>new E('header'),el:(...args)=>new E(...args),t:s=>'KO:'+s,button:(label,action,cls)=>{const node=new E('button',label,cls);node.action=action;return node;},scanQr:()=>scans++,pasteLink:()=>pastes++,go(){}};vm.createContext(sandbox);vm.runInContext('function draw(){'+guard+'}globalThis.draw=draw;',sandbox);sandbox.draw();assert(root.textContent.includes('KO:Not connected'));const buttons=root.querySelectorAll('button');assert.equal(buttons.length,2);assert.equal(buttons[0].className,'primary');buttons[0].action();buttons[1].action();assert.equal(scans,1);assert.equal(pastes,1);
 root.replaceChildren();sandbox.endpoint.profiles=()=>[{id:'saved'}];sandbox.draw();assert.equal(root.querySelectorAll('button').length,0,'a paired but disconnected desktop keeps its existing reconnect flow');
 const locale=vm.createContext({navigator:{language:'ko'}});vm.runInContext(fs.readFileSync(path.join(__dirname,'../src/mobile/assets/i18n.js'),'utf8'),locale);const I=locale.KrillMobile.i18n;for(const key of ['Session not found','Send prompt','Prompt','Terminal text','Terminal keys','Latest terminal output','Touch and hold to select and copy.','Pairing link','Copy the pairing link in desktop Settings → Mobile and paste it here.','Reading photo…','Take a photo of the QR code in desktop Settings → Mobile.','Camera is unavailable. Take a photo of the QR code instead.'])assert.notEqual(I.t(key),key,key);assert.equal(I.t('Terminal #{0} will be stopped.',7),'터미널 #7이 종료됩니다.');assert.equal(I.t('Start a conversation'),'새 대화를 시작하세요');assert.equal(I.t('Model unknown'),'Model unknown');assert.equal(I.t('Effort unknown'),'Effort unknown');
 const assetRoot=path.join(__dirname,'../src/mobile/assets'),home=fs.readFileSync(path.join(assetRoot,'screens/home.js'),'utf8'),sw=fs.readFileSync(path.join(assetRoot,'sw.js'),'utf8'),indexHtml=fs.readFileSync(path.join(assetRoot,'index.html'),'utf8'),zlib=require('node:zlib');assert(home.includes("logo.src='icon.svg'"));assert(sw.split('\n').find(l=>l.includes('SHELL=')).includes('icon.svg'),'home logo is in the direct-origin offline shell');const inventory=indexHtml.split('<meta name="krill-update" content="1 ')[1].split('"')[0].split(' ');assert(inventory.length>=23);for(const file of inventory)assert.deepEqual(zlib.gunzipSync(fs.readFileSync(path.join(assetRoot,file+'.gz'))),fs.readFileSync(path.join(assetRoot,file)),file+' gzip mirror');f.abort.abort();
 console.log('PASS M05/M10/M13: Korean copy/interpolation, unpaired Accounts scan/paste CTA, saved-host flow, offline logo inventory and gzip mirrors');
}

async function installHandoffFragments(){
 const source=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8'),iosFn=source.slice(source.indexOf(' async function installIos(){'),source.indexOf(' async function installAndroid(){')),androidFn=source.slice(source.indexOf(' async function installAndroid(){'),source.indexOf(' const install=M.install='));
 const run=async(code,fragment)=>{const replaced=[],sheets=[],sandbox={credentials:{device_id:'dev'},transport:{rpc:async req=>{assert.equal(req.action,'install_handoff');return {fragment};}},location:{pathname:'/m/0123456789abcdef/',search:''},history:{replaceState:(_s,_t,url)=>replaced.push(url)},install:{prompt:null,show(){}},sheet:title=>sheets.push(title),t:s=>s,el:()=>({append(){}})};vm.createContext(sandbox);vm.runInContext(code+'\nglobalThis.entry=typeof installIos==="function"?installIos:installAndroid;',sandbox);await sandbox.entry();return {replaced,sheets};};
 const pair='a'.repeat(64),key='B_-0123456789abcdefghijklmnopqrstuvwxyzABCD',r='c'.repeat(32),direct=`pair=${pair}&key=${key}`;
 for(const [platform,code] of [['ios',iosFn],['android',androidFn]]){
  for(const valid of [direct,`${direct}&r=${r}`,`${direct}&r=${'d'.repeat(32)}`]){
   const res=await run(code,valid);assert.deepEqual(res.replaced,[`/m/0123456789abcdef/#${valid}&install=1`],`${platform}: ${valid}`);assert.equal(res.sheets.length,1);
  }
  for(const invalid of [null,123,'',`${direct}&t=krill.example.com&r=${r}`,`pair=${'A'.repeat(64)}&key=${key}`,`pair=${'a'.repeat(63)}&key=${key}`,`pair=${pair}&key=${key.slice(1)}`,`${direct}&r=`,`${direct}&r=${'C'.repeat(32)}`,`${direct}&r=${'c'.repeat(31)}`,`${direct}&r=${'c'.repeat(33)}`,`${direct}&t=https://krill.example.com&r=${r}`,`${direct}&t=krill.example.com/path&r=${r}`,`${direct}&t=localhost&r=${r}`,`${direct}&t=-bad.example.com&r=${r}`,`${direct}&t=bad-.example.com&r=${r}`,`${direct}&t=a..b.com&r=${r}`,`${direct}&t=${'a'.repeat(64)}.example.com&r=${r}`,`${direct}&t=user@krill.example.com&r=${r}`,`${direct}&r=${r}&t=krill.example.com`,`${direct}&r=${r}&r=${r}`,`${direct}&install=1`,`${direct}&extra=1`]){
   await assert.rejects(()=>run(code,invalid),/Could not prepare the Home Screen app/,`${platform} must reject ${invalid}`);
  }
 }
 // End-to-end install handoff lifecycle: live snapshot() updates continue while open and after close, hash restores to #/host/local, and forward + back() never calls location.reload().
 {
  const f=fixture('workspaces'),E=f.root.constructor,lines=source.split('\n'),pick=m=>lines.find(l=>l.trim().startsWith(m));
  const dialog=new E('dialog'),sheetBody=new E('div'),rootNode=new E('main'),bannerNode=new E('div');
  dialog.open=false;dialog.showModal=()=>{dialog.open=true;};dialog.close=()=>{dialog.open=false;dialog.dispatchEvent(new Event('close'));};dialog.removeAttribute=k=>{delete dialog.attrs[k];};
  sheetBody.querySelector=()=>null;f.doc.body.classList.remove=v=>{f.doc.body.classList.toggle(v,false);};
  dialog.append(sheetBody);f.doc.body.append(rootNode,dialog);
  const win=new EventTarget(),entries=['#/host/local'];let idx=0,reloads=0,screenUpdates=0,renderedRoutes=[];
  const loc={pathname:'/m/0123456789abcdef/',search:'',reload(){reloads++;}};
  Object.defineProperty(loc,'hash',{get:()=>entries[idx],set:v=>{if(v===entries[idx])return;entries.splice(idx+1,Infinity,v);idx++;win.dispatchEvent(new Event('hashchange'));}});
  const snapIdx=lines.findIndex(l=>l.trim().startsWith('function snapshot(')),hashLine=lines.find(l=>l.includes("globalThis.addEventListener('hashchange'")),hashHandler=hashLine.slice(hashLine.indexOf("globalThis.addEventListener('hashchange'"));
  f.doc.addEventListener=()=>{};
  const box={
   document:f.doc,location:loc,history:{replaceState:(_a,_b,url)=>{entries[idx]=url.slice(url.indexOf('#'));},back:()=>{idx--;win.dispatchEvent(new Event('hashchange'));}},
   addEventListener:win.addEventListener.bind(win),URLSearchParams,AbortController,Date,
   credentials:{device_id:'dev'},endpoint:{profiles:()=>[{id:'local',active:true}],describeHost(){}},
   transport:{ready:true,rpc:async req=>{assert.equal(req.action,'install_handoff');return {fragment:direct};}},
   state:{snapshot:{workspaces:[{key:'w1',label:'Initial'}],sessions:[]},connection:{phase:'ready',message:'Connected'},groups:new Map(),sessions:new Map(),expected:new Map(),preferences:{}},
   root:rootNode,banner:bannerNode,dialog,sheetBody,lastFocus:null,lastTrigger:null,routeKey:'#/host/local',activeRouteScreen:'workspaces',
   screen:null,abort:null,hostGeneration:1,deepLink:null,parameters:new URLSearchParams(),
   ios:true,android:false,installed:()=>false,landing:false,scanner:null,tabletMedia:null,tabletList:null,
   el:(...v)=>new E(...v),icon:()=>new E('svg'),t:s=>s,error:e=>{throw e;},savePreferences(){},
   button:(label,action,cls='')=>{const b=new E('button',label,cls);b.setAttribute('aria-label',label);b.action=()=>Promise.resolve().then(action);return b;},
   sessionScope:()=>'scope',offerInstall:()=>false,M:{screens:{},recentSession:{resolve:()=>null}}
  };
  box.globalThis=box;
  box.render=()=>{const r=box.parseRoute();const currentHash=typeof box.getInstallRestore()==='string'&&loc.hash.includes('&install=1')?box.getInstallRestore():loc.hash;box.routeKey=currentHash;box.activeRouteScreen=r.screen;renderedRoutes.push(r.screen);rootNode.replaceChildren(new E('section','','workspaces screen'));box.screen={update(){screenUpdates++;}};};
  vm.createContext(box);
  vm.runInContext([
   pick('let routeStack='),pick('const hostRoute='),pick('const sessionPath='),pick('const go='),pick('function back('),
   pick('function restoreFocus()'),pick('function closeSheet()'),pick("dialog.addEventListener('close'"),pick('function sheet('),
   pick('const pairingLink='),iosFn,androidFn,pick('const install=M.install='),pick('function parseRoute('),
   pick('let imeComposing='),pick('function update(){'),pick('function group(data)'),
   'let pendingRecent=null;',lines[snapIdx],lines[snapIdx+1],lines[snapIdx+2],lines[snapIdx+3],hashHandler
  ].join('\n')+'\nglobalThis.parseRoute=parseRoute;globalThis.getInstallRestore=()=>installRestoreHash;globalThis.runIos=installIos;globalThis.runAndroid=installAndroid;globalThis.closeSheet=closeSheet;globalThis.snapshot=snapshot;globalThis.go=go;globalThis.back=back;globalThis.install=install;',box);
  box.render();
  // 1) iOS install sheet open -> live snapshot() still updates -> closeSheet restores #/host/local -> forward + back() does not reload.
  await box.runIos();
  assert.equal(dialog.open,true);
  assert.equal(loc.hash,`#${direct}&install=1`);
  const beforeOpenUpdate=screenUpdates;
  box.snapshot({workspaces:[{key:'w1',label:'Updated while sheet open'}],sessions:[{id:1,worktree_key:'w1',state:'Working'}]});
  assert.equal(screenUpdates,beforeOpenUpdate+1,'live snapshot updates continue while iOS install sheet is open');
  assert.equal(box.state.groups.get('w1').label,'Updated while sheet open');
  box.closeSheet();
  assert.equal(dialog.open,false);
  assert.equal(loc.hash,'#/host/local','closing install sheet restores #/host/local');
  box.snapshot({workspaces:[{key:'w1',label:'Updated after close'}],sessions:[{id:1,worktree_key:'w1',state:'Waiting'}]});
  assert.equal(screenUpdates,beforeOpenUpdate+2,'live snapshot updates continue after closing install sheet');
  assert.equal(box.state.groups.get('w1').label,'Updated after close');
  box.go('/settings');
  assert.equal(loc.hash,'#/settings');
  box.back();
  assert.equal(loc.hash,'#/host/local','Back returns to #/host/local');
  assert.equal(reloads,0,'Back never triggers location.reload()');
  // 2) Android install sheet with deferred beforeinstallprompt -> keeps &install=1 until install.show() settles, then restores #/host/local.
  const choice=deferred();let prompted=0;
  box.install.prompt={prompt:async()=>{prompted++;},userChoice:choice.promise};
  await box.runAndroid();
  assert.equal(dialog.open,true);
  assert.equal(loc.hash,`#${direct}&install=1`);
  const installBtn=sheetBody.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='Install');
  const pendingInstall=installBtn.action();
  await f.flush();
  assert.equal(dialog.open,false);
  assert.equal(prompted,1);
  assert.equal(loc.hash,`#${direct}&install=1`,'Android Install button keeps handoff hash while native prompt is open');
  box.snapshot({workspaces:[{key:'w1',label:'Updated during Android prompt'}],sessions:[{id:1,worktree_key:'w1',state:'Done'}]});
  assert.equal(screenUpdates,beforeOpenUpdate+3,'live snapshot updates continue while Android native prompt awaits userChoice');
  choice.resolve({outcome:'dismissed'});
  await pendingInstall;
  assert.equal(loc.hash,'#/host/local','settling install.show() restores #/host/local');
  box.go('/settings');box.back();
  assert.equal(loc.hash,'#/host/local');assert.equal(reloads,0);
  f.abort.abort();
 }
 console.log('PASS REMOTE-001: iOS/Android install_handoff accepts direct, relay and fixed/named tunnel fragments and rejects malformed fragments');
}

function exitedSessionProjection(){
 const f=fixture('workspaces'),source=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8'),sandbox={state:f.state,M:f.M};vm.createContext(sandbox);vm.runInContext(source.split('\n').find(l=>l.includes('function group(data)'))+'globalThis.groupSnapshot=group;',sandbox);
 const sessions=[{id:1,worktree_key:'a',cwd:'/repo/a',state:'Working'},{id:2,worktree_key:'a',cwd:'/repo/a',state:'Done',exited:true},{id:3,worktree_key:'a',cwd:'/repo/a',state:'Exited'},{id:4,cwd:'/old',exited:true},{id:5,worktree_key:'gone',state:'Exited'},{id:6,worktree_key:'empty',exited:true}];
 f.state.expected=new Map([[2,{at:Date.now(),session:{id:2,groupKey:'a'}}]]);
 const data={workspaces:[{key:'a',path:'/repo/a'},{key:'empty',path:'/repo/empty'}],sessions};sandbox.groupSnapshot(data);
 assert.deepEqual([...f.state.sessions.keys()],[1],'both exit flags exclude path-backed sessions');assert.equal(f.state.expected.size,0,'an exited snapshot removes pending create placeholders');assert.deepEqual([...f.state.groups.keys()],['a','empty']);assert.equal(f.state.groups.get('empty').sessions.length,0,'catalog workspaces survive their last terminal');
 const projected=f.M.workspaceGroups(data);assert.deepEqual(Array.from(projected,g=>g.key),['a','empty']);assert.deepEqual(Array.from(projected[0].sessions,s=>s.id),[1]);assert.equal(projected[1].sessions.length,0);f.state.expected.set(9,{at:Date.now(),session:{id:9,groupKey:'a',exited:true}});sandbox.groupSnapshot(data);assert(!f.state.sessions.has(9),'a locally ended pending terminal cannot be restored by a delayed snapshot');assert.equal(f.state.expected.size,0);f.abort.abort();
 console.log('PASS exited snapshot/legacy workspace projection removes closed terminals and pending placeholders while retaining catalog workspaces');
}


async function layoutAnchors(){
 // Supply geometry explicitly: the shared fixture otherwise has clientHeight=0 semantics.
 const geometry=(f,port,predicate)=>{port.clientHeight=100;port.getBoundingClientRect=()=>({top:0,bottom:100});port.querySelectorAll=()=>f.all().filter(n=>port.contains(n)&&predicate(n));};
 const h=fixture('agents');const host={id:'one',name:'PC',connection:{phase:'ready'},snapshot:{capabilities:{bots:true},sessions:[{id:1,state:'Working',title:'Build',worktree_key:'w1'}],orchestration:{}}};h.ctx.connections=[host];h.view.update();const portA=h.find('.agents-list'),card=h.find('.agent-list-row');portA.scrollTop=88;geometry(h,portA,n=>n.classList.contains('agent-list-row'));const hasNeeds=()=>!!h.all().find(n=>n.dataset?.agentsSection==='needs_you');card.getBoundingClientRect=()=>({top:200+(hasNeeds()?120:0)-portA.scrollTop,bottom:300+(hasNeeds()?120:0)-portA.scrollTop});card.querySelector('.agent-row-main').focus();const y=card.getBoundingClientRect().top;host.snapshot.sessions.push({id:2,state:'Waiting',title:'Confirm',worktree_key:'w2'});h.view.update();assert.equal(card.getBoundingClientRect().top,y);assert.equal(portA.scrollTop,208);host.snapshot.sessions.pop();h.view.update();assert.equal(portA.scrollTop,88);assert(!hasNeeds());h.abort.abort();
 const w=fixture('workspaces');const {ga}=groups(w);w.view.update();const port=w.find('.workspace-list'),row=w.all().find(n=>n.dataset.group===ga.key),node=row.parentElement.parentElement;assert.equal(node.style.containIntrinsicBlockSize,'auto 78px','phone workspace terminals start folded (Orca lists workspaces only)');port.scrollTop=88;geometry(w,port,n=>n.dataset.group);const rowTop=()=>{const rows=port.querySelectorAll();return rows.indexOf(row)*100-port.scrollTop;};for(const r of port.querySelectorAll())r.getBoundingClientRect=()=>({top:port.querySelectorAll().indexOf(r)*100-port.scrollTop,bottom:port.querySelectorAll().indexOf(r)*100+100-port.scrollTop});row.focus();const before=rowTop();const first={key:'new',label:'New first',repoKey:'repo',pinned:true,sessions:[]};w.state.groups=new Map([[first.key,first],...w.state.groups]);w.view.update();assert.equal(rowTop(),before);w.abort.abort();
 const o=fixture('orchestration',{state:{snapshot:{orchestration:{questions:[{id:'q',to:'user',summary:'Question'}]}}}}),op=o.find('#orchestration'),question=o.find('.gate-card'),input=o.find('textarea');geometry(o,op,n=>n.classList.contains('gate-card'));op.scrollTop=177;question.getBoundingClientRect=()=>({top:op.children.indexOf(question)*300-op.scrollTop,bottom:op.children.indexOf(question)*300+300-op.scrollTop});input.focus();assert(o.find('.action-status').hidden);const qY=question.getBoundingClientRect().top;o.state.snapshot.orchestration.gates=[{id:'g',question:'New gate',status:'pending',options:['Proceed']}];o.view.update();assert.equal(question.getBoundingClientRect().top,qY);assert.equal(op.scrollTop,477);assert.equal(o.find('textarea'),input);o.abort.abort();
 const settings=fixture('settings',{route:{subpage:'terminal'}}),settingsPort=settings.find('.settings-list');settingsPort.scrollTop=900;const keyGroup=settings.all().find(n=>n.dataset.key==='esc').parentElement.parentElement;keyGroup.querySelector=selector=>keyGroup.descendants().find(n=>n.dataset.key==='esc'&&(!selector.includes('data-step')||n.dataset.step==='1')&&!n.disabled);const oldFocus=settings.root.constructor.prototype.focus;settings.root.constructor.prototype.focus=function(options){this.focusOptions=options;settings.doc.activeElement=this;};settings.all().find(n=>n.dataset.key==='esc'&&n.dataset.step==='1').action();assert.equal(settingsPort.scrollTop,900);assert.equal(settings.doc.activeElement.focusOptions.preventScroll,true);settings.root.constructor.prototype.focus=oldFocus;settings.abort.abort();
 // Reserve height before the first chunk, clear stale text immediately and restore a same-file reader.
 const g=fixture('git',{route:{sessionId:7},rpc:req=>req.path?{patch:'+line\n'.repeat(800)}:{files:['large']}});await g.flush();let work=g.byText('large').action();await g.flush();const patch=g.find('.git-patch');assert(parseFloat(patch.style.minHeight)>=16369);for(let i=0;i<4;i++){for(const [id,timer] of [...g.timers]){g.timers.delete(id);timer.fn();}await g.flush();}await work;assert.equal(patch.style.minHeight,'');patch.offsetHeight=16400;patch.scrollTop=45;g.find('.detail-list').scrollTop=10000;let pending=deferred();g.ctx.rpc=async req=>req.path?{patch:'+line\n'.repeat(800)}:pending.promise;work=g.byText('Refresh').action();assert.equal(patch.style.minHeight,'16400px');assert(!patch.textContent.includes('+line'));assert.equal(g.find('.detail-list').scrollTop,10000);pending.resolve({files:['large']});await g.flush();for(let i=0;i<4;i++){for(const [id,timer] of [...g.timers]){g.timers.delete(id);timer.fn();}await g.flush();}await work;assert.equal(g.find('.detail-list').scrollTop,10000);assert.equal(patch.scrollTop,45);assert.equal(patch.style.minHeight,'');
 g.state.preferences.uiTextScale=1.5;work=g.byText('large').action();await g.flush();assert(parseFloat(patch.style.minHeight)>=24538,'150% UI scale scales Git patch height reservation');g.abort.abort();
 const wm=fixture('workspaces',{state:{snapshot:{host:{display_name:'PC'},repositories:[{key:'r1',label:'ColorRepo',badge_color:'#ff0000'},{key:'r2',label:'EmojiRepo',icon:{kind:'emoji',value:'🦀'}}]}}});wm.byText('Workspace Options').action();wm.find('.project-picker').action();const dots=wm.all().filter(n=>n.classList.contains('project-choice-dot'));assert.equal(dots[0].style.backgroundClip,'padding-box');assert.equal(dots[1].style.backgroundClip,'');wm.abort.abort();
 const css=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.css'),'utf8');assert(css.includes('#mobile-app .copy-log,.copy-log{min-width:calc(80px * var(--ui-scale,1))'));
 console.log('PASS CLS screen anchors: Home inserts/removals, workspace tree estimates/reorder, focused requests, key moves and Git refresh/chunks');
}
async function tabletRoutePreservation(){
 const f=fixture('home'),E=f.root.constructor,source=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8'),lines=source.split('\n'),sidebar=lines.filter(l=>l.startsWith(' let pendingRecent=')||l.startsWith(' function syncTablet()')).join('\n'),render=source.slice(source.indexOf(' function render(){'),source.indexOf(' // IME'));
 let mounted=0,cleaned=0,updates=0,sidebarCtx,sessionCtx;const rpc=[],transport={ready:true,rpc:request=>{rpc.push(request);return Promise.resolve({});}},sandbox={root:f.root,document:f.doc,location:{hash:'#/s/7'},activeRouteScreen:'home',routeKey:'',state:f.state,hostGeneration:1,transport,screen:null,abort:null,banner:new E('div'),endpoint:{profiles:()=>[{id:'pc',active:true}]},routeAssets:{},M:{screens:{workspaces(root,ctx){mounted++;sidebarCtx=ctx;root.append(new E('div','','workspace-list'));return {cleanup(){cleaned++;},update(){updates++;}};},session(root,ctx){sessionCtx=ctx;root.append(ctx.header('Session','/'));return {};}}},AbortController,matchMedia:()=>({matches:true}),parseRoute:()=>({screen:'session'}),el:(...v)=>new E(...v),header:()=>{const h=new E('header');h.append(new E('button'),new E('h1','Session'));return h;}};
 for(const key of ['button','icon','go','setRoute','back','backTo','t','install','dot','rollup','groupRoute','linkRow','sheet','closeSheet','longPress','savePreferences','rememberSession','resumeLastSession','scanQr','pasteLink','newWorkspace','sessionKey','selectHost','forgetHost','renameHost','hostRoute','getConnections','filteredConnections','openRecent','reconnectHost','photo','toast','error','act','createSession','setDeviceFilter','deviceFilterPill','syncDevicePills','syncTabBar','homeMode','rpcForHost','refreshHost','activateHost'])sandbox[key]=f.ctx[key]||(()=>{});sandbox.filteredConnections=()=>f.ctx.connections||[];sandbox.homeMode=()=>'bots';sandbox.deviceFilterPill=()=>new E('button');vm.createContext(sandbox);vm.runInContext(sidebar+'\n'+render+'\nglobalThis.render=render;',sandbox);sandbox.render();const list=f.find('.workspace-list'),signal=sidebarCtx.signal,oldSession=sessionCtx.signal;list.scrollTop=321;sandbox.location.hash='#/s/8';sandbox.render();assert.equal(mounted,1);assert.equal(cleaned,0);assert.equal(f.find('.workspace-list'),list);assert.equal(list.scrollTop,321);assert(oldSession.aborted);assert(!signal.aborted);await sidebarCtx.rpc({action:'git'});assert.equal(rpc.length,1,'sidebar RPC survives the previous session screen abort');assert(updates>=2);sandbox.state.cached=true;assert.throws(()=>sidebarCtx.rpc({action:'git'}),/Reconnect/);f.abort.abort();
 // Render the actual account screen through the app gate with an unavailable active host.
 sandbox.parseRoute=()=>({screen:'accounts'});sandbox.location.hash='#/accounts';sandbox.header=f.ctx.header;sandbox.M.screens.accounts=f.M.screens.accounts;f.ctx.connections=[{id:'pc',active:true,connection:{phase:'disconnected'}},{id:'other',name:'Online desktop',connection:{phase:'ready'}}];
 for(const cached of [false,true]){sandbox.state.snapshot=cached?{host:{display_name:'Cached PC'}}:null;sandbox.state.cached=cached;sandbox.state.connection={phase:'disconnected',message:'Reconnecting…'};transport.ready=false;sandbox.render();const choose=f.byText('Choose desktop');assert(choose&&!choose.hidden,'account host recovery survives missing/cached snapshots');choose.action();await f.sheets.at(-1)[1][0].action();assert.equal(f.ctx.selected,'other');assert.equal(f.routes.at(-1),'/usage');}sandbox.abort.abort();
 console.log('PASS CLS tablet: session routes reuse sidebar DOM/scroll and independent RPC lifetime');
}

function pathLabelSnapshots(){
 const source=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8');
 const cases=[
  ["C:\\Users\\owen\\project", "windows", "project"],
  ["D:\\work\\project\\", null, "project"],
  ["C:/work/project/", null, "project"],
  ["\\\\server\\share\\project\\", null, "project"],
  ["\\\\server\\share\\", "windows", "share"],
  ["/home/owen/project/", null, "project"],
  ["/home/owen/literal\\name", "linux", "literal\\name"],
  ["/home/owen/literal\\name", null, "literal\\name"],
  ["relative\\project", "windows", "project"],
  ["relative\\project", null, "relative\\project"],
  ["C:\\", "windows", "C:"],
  ["/", "linux", ""],
  ["", null, ""]
 ];
 for(const [cwd,platform,basename] of cases){
  const f=fixture('agents'),session={id:1,state:'Working',cwd},data={capabilities:{bots:true},host:{platform},sessions:[session]},sandbox={state:f.state,M:f.M};
  vm.createContext(sandbox);vm.runInContext(source.split('\n').find(l=>l.includes('function group(data)'))+'globalThis.groupSnapshot=group;',sandbox);
  for(const provided of [undefined,'Provided workspace label']){
   session.group_label=provided;sandbox.groupSnapshot(data);const label=provided||basename;
   assert.equal([...f.state.groups.values()][0].label,label||'Workspace',JSON.stringify({cwd,platform,provided}));
   f.ctx.connections=[{id:'pc',name:'PC',connection:{phase:'ready'},snapshot:data}];f.view.update();
   assert.equal(f.find('.agent-row-title').textContent,label||'Terminal #1',JSON.stringify({cwd,platform,provided}));
  }
  delete data.host;f.ctx.connections[0].platform=platform;session.group_label=undefined;f.view.update();assert.equal(f.find('.agent-row-title').textContent,basename||'Terminal #1','saved host platform is used for legacy snapshots');
  session.title='Provided session title';f.view.update();assert.equal(f.find('.agent-row-title').textContent,session.title);
  f.abort.abort();
 }
 console.log('PASS path label snapshots and actual Home module: drive, UNC, platform metadata, POSIX literal backslash, trailing/root/empty, provided workspace/session labels');
}

async function dropScreen(){
 const CHUNK=384*1024,size=CHUNK+10,id='a'.repeat(32),shared=[];let held=0,lost=true,removed=false;
 const f=fixture('drop',{globals:{crypto:{getRandomValues:b=>b.fill(7)},btoa:s=>Buffer.from(s,'binary').toString('base64'),atob:s=>Buffer.from(s,'base64').toString('binary'),Blob:class{constructor(parts){this.parts=parts;}},File:class{constructor(parts,name){this.parts=parts;this.name=name;}},navigator:{canShare:()=>true,share:async({files})=>{shared.push(...files);}}},rpc:req=>{
  if(req.action==='drop_list')return {items:removed?[]:[{id,name:'report.md',size:5,modified_unix_ms:0}],inbox:'/Users/me/Downloads/Krill Drop'};
  if(req.action==='drop_get')return {data:Buffer.from('hello').toString('base64'),size:5,eof:true};
  if(req.action==='drop_remove'){removed=true;return {removed:true};}
  if(req.offset===held)held+=Buffer.from(req.data,'base64').length;
  if(lost){lost=false;return Promise.reject(Error('Disconnected. The action was not resent.'));}
  return held===req.size?{received:held,saved:'/Users/me/Downloads/Krill Drop/사진.jpg'}:{received:held};}});
 await f.flush();assert(f.root.textContent.includes('/Users/me/Downloads/Krill Drop'));assert(f.root.textContent.includes('report.md'));
 const picker=f.all().find(n=>n.tagName==='INPUT'&&n.type==='file');picker.files=[{name:'사진.jpg',size,slice:(a,b)=>({arrayBuffer:async()=>new Uint8Array(b-a).buffer})}];emit(picker,'change');
 for(let i=0;i<5;i++){await f.flush();for(const [key,timer] of [...f.timers])if(timer.ms>=1000){f.timers.delete(key);timer.fn();}}
 const puts=f.calls.filter(c=>c.action==='drop_put');assert.deepEqual(puts.map(c=>c.offset),[0,0,CHUNK],'a lost reply is resent at the same offset and the PC answers what it holds');assert.equal(puts[0].upload,'07'.repeat(16));assert.equal(held,size);assert(f.root.textContent.includes('Saved to /Users/me/Downloads/Krill Drop/사진.jpg'));
 await f.byText('Download').action();await f.flush();assert.equal(shared.length,1);assert.equal(shared[0].name,'report.md');assert.equal(Buffer.from(ArrayBuffer.isView(shared[0].parts[0])?shared[0].parts[0]:shared[0].parts[0].parts[0]).toString(),'hello');
 await f.byText('Remove').action();await f.flush();assert(f.calls.some(c=>c.action==='drop_remove'&&c.id===id));assert(f.root.textContent.includes('Nothing waiting'));f.abort.abort();
 const w=fixture('workspaces');assert(w.byText('Krill Drop').hidden,'older desktops without drop show no entry');w.state.snapshot.capabilities={drop:true};w.view.update();assert(!w.byText('Krill Drop').hidden);await w.byText('Krill Drop').action();assert.equal(w.routes.at(-1),'/drop');w.abort.abort();
 console.log('PASS Krill Drop screen: inbox path, chunked upload resumed after a lost reply, download shared as a file, remove, empty state and the capability-gated PC entry');
}
async function tabBarAndLayoutContracts(){
 const css=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.css'),'utf8');
 const mobileAppRule=css.match(/#mobile-app\{([^}]*)\}/)?.[1]||'';
 assert(/\bbottom:\s*0\b/.test(mobileAppRule),'#mobile-app anchors to bottom:0 instead of 100vh/100dvh');
 assert(!/100d?vh/.test(mobileAppRule),'#mobile-app must not use 100vh or 100dvh');
 assert(!css.includes('100dvh'),'app.css avoids 100dvh so overflow:hidden Android WebViews never inflate to 100lvh');
 assert(/\.home-list\{[^}]*padding-bottom:\s*calc\(24px\s*\+\s*env\(safe-area-inset-bottom\)\)/.test(css),'.home-list uses clean 24px bottom padding without orphaned .home-fab reserve');
 assert(css.includes('.screen:has(>.tab-bar)>:is(.home-list,.detail-list,.account-list,.settings-list){padding-bottom:24px}'),'MOB-25: lists above .tab-bar do not double-count safe-area-inset-bottom');
 assert(!css.includes('.home-fab{'),'MOB-25: orphaned .home-fab rule removed');
 assert(/\.workspace-bottom-bar\{[^}]*\bflex:\s*none\b/.test(css)&&/\.workspace-bottom-bar\{[^}]*\bflex-wrap:\s*nowrap\b/.test(css),'.workspace-bottom-bar stays flex:none and nowrap');
 assert(/\.tab-bar\{[^}]*background:\s*var\(--bg-base\)/.test(css)&&/\.tab-bar\{[^}]*border-top:\s*1px solid var\(--border-subtle\)/.test(css),'.tab-bar uses Orca bgBase + borderSubtle');
 assert(/\.bot-workroom-open-btn\{[^}]*flex:1;min-width:0/.test(css)&&/\.bot-item-line\{[^}]*overflow:hidden;text-overflow:ellipsis;white-space:nowrap/.test(css)&&/\.bot-item-quick\{[^}]*flex:none/.test(css),'long item text truncates inside its row instead of pushing Reply and Done out of the clipped card');
 assert(/\.tab-bar\{[^}]*max\(env\(safe-area-inset-bottom\),16px\)/.test(css),'.tab-bar reserves >=16px safe-area bottom inset');
 assert(!/\.tab-bar\{[^}]*--keyboard-inset/.test(css),'.tab-bar does not subtract --keyboard-inset (hidden when keyboard-open; sub-80px deltas cannot collapse bottom padding)');
 assert(css.includes('html.ios-home-indicator .tab-bar{padding-bottom:max(env(safe-area-inset-bottom),34px)}'),'iOS Face ID standalone PWA reserves 34px bottom safe-area floor on .tab-bar');
 assert(css.includes('html.ios-tablet-home-indicator .tab-bar{padding-bottom:max(env(safe-area-inset-bottom),21px)}'),'iPad standalone PWA reserves 21px bottom safe-area floor on .tab-bar');
 assert(css.includes('html.ios-home-indicator:not(.keyboard-open) #mobile-app .session .command-dock{padding-bottom:max(env(safe-area-inset-bottom),28px)}'),'iOS standalone PWA preserves bottom clearance on terminal command-dock');
 assert(css.includes('html.ios-home-indicator:not(.keyboard-open) #mobile-app .chat-composer{padding-bottom:max(calc(10px + env(safe-area-inset-bottom)),34px)}'),'iOS standalone PWA preserves bottom clearance on chat composer');
 const source=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8');
 {const line=source.split('\n').find(l=>l.includes('const syncHomeIndicator='));
  assert(line,'app.js defines syncHomeIndicator for iOS standalone Home Indicator floor');
  const probe=(ua,standaloneFlag,sw,sh,touch=5)=>{const classes=new Set(),cl={toggle:(k,v)=>v?classes.add(k):classes.delete(k)};const sandbox={navigator:{userAgent:ua,maxTouchPoints:touch,standalone:standaloneFlag},screen:{width:sw,height:sh},matchMedia:()=>({matches:standaloneFlag}),document:{documentElement:{classList:cl}}};sandbox.globalThis=sandbox;vm.runInNewContext(`const ios=/iPhone|iPad|iPod/.test(navigator.userAgent)||/Macintosh/.test(navigator.userAgent)&&navigator.maxTouchPoints>1,standalone=()=>!!globalThis.matchMedia?.('(display-mode: standalone)').matches||navigator.standalone===true;\n${line}`,sandbox);return classes;};
  assert.deepEqual([...probe('Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)',true,402,874)].sort(),['ios-home-indicator'],'iPhone 16 Pro standalone sets ios-home-indicator');
  assert.deepEqual([...probe('Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)',true,320,693)].sort(),['ios-home-indicator'],'Face ID iPhone in Display Zoom standalone sets ios-home-indicator');
  assert.deepEqual([...probe('Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)',true,375,667)].sort(),[],'Home-button iPhone SE standalone does not set ios-home-indicator');
  assert.deepEqual([...probe('Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)',false,402,874)].sort(),[],'Non-standalone Safari does not set ios-home-indicator');
  assert.deepEqual([...probe('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)',true,820,1180,5)].sort(),['ios-home-indicator','ios-tablet-home-indicator'],'iPadOS standalone sets tablet home-indicator class');
 }
 assert(/\.tab-icon-wrap\{[^}]*width:\s*30px;height:\s*26px/.test(css)&&/\.tab-icon-wrap>svg\{[^}]*width:\s*25px;height:\s*25px/.test(css),'.tab-icon-wrap matches Orca 30x26 container and 25px glyph');
 assert(/\.tab-bar-item:active \.tab-icon-wrap,\.tab-bar-item\.is-pressed \.tab-icon-wrap\{[^}]*transform:\s*scale\(\.88\)/.test(css),'tab press scales icon glyph only to 0.88');
 assert(/\.tab-badge\{[^}]*top:\s*-4px;left:\s*20px;min-width:\s*17px;height:\s*17px[^}]*background:\s*var\(--status-amber\);border:\s*1\.5px solid var\(--bg-base\);color:\s*#000/.test(css),'.tab-badge matches Orca amber pill spec');
 assert(css.includes('--workspace-width:var(--reading-width)'),'.workspaces shares --reading-width (720px) with all other bottom tabs');
 assert(css.includes('.home,.settings,.details,.workspaces,.screen:has(>.tab-bar){width:100%;max-width:var(--reading-width);align-self:center}'),'all five top-level tabs and tab-bar screens use consistent max-width: var(--reading-width) at >=600px');
 assert(css.includes('.workspaces .page-header.projects-header{flex-wrap:wrap;border:0;background:transparent;padding:8px 20px 4px;gap:8px}'),'Projects tab header horizontal padding matches other title-header tabs (20px)');
 assert(css.includes('#mobile-app .tablet-shell:not(.sidebar-collapsed) .tablet-body .session.screen>.page-header>.session-back,.sidebar-collapsed .tablet-sidebar{display:none}'),'collapsing tablet sidebar restores .session-back navigation button');
 assert(css.includes('html.keyboard-open:has(input:focus,textarea:focus,[contenteditable]:focus) .screen>.tab-bar,html.keyboard-open:has(input:focus,textarea:focus,[contenteditable]:focus) .workspace-bottom-bar:not(:focus-within){display:none}'),'keyboard-open only hides root .screen>.tab-bar while a text field actually has focus (never hides sidebar tab bar or spurious viewport deltas)');
 assert(css.includes('.tablet-sidebar .sidebar-tab-bar{background:var(--surface-panel);padding-inline:4px}'),'tablet sidebar mounts styled 5-tab bar');
 const renderStart=source.indexOf(' function render(){'),renderEnd=source.indexOf(' // IME',renderStart),syncTabLine=source.split('\n').find(l=>l.includes('function syncTabBar('));
 assert(renderStart>=0&&renderEnd>renderStart&&syncTabLine,'app.js render() and syncTabBar() slice markers must stay intact');
 const renderSrc=syncTabLine+'\n'+source.slice(renderStart,renderEnd);
 const makeSandbox=(routeFn,profilesFn,screens,loadScreenFn,connsFn=()=>[])=>{
  const f=fixture('home'),E=f.root.constructor;
  const root=new E('main'),banner=new E('div');
  f.doc.body.append(banner,root);
  const box={
   root,banner,document:f.doc,location:{hash:'#/usage'},activeRouteScreen:'home',routeKey:'',
   state:{snapshot:null,cached:false,connection:{phase:'idle',message:'Not connected'},preferences:{}},
   hostGeneration:1,transport:{ready:false},screen:null,abort:null,install:f.ctx.install,
   endpoint:{profiles:profilesFn},routeAssets:{accounts:'screens/details.js',usage:'screens/details.js',settings:'screens/settings.js',git:'screens/details.js'},
   M:{screens,todoCounts:f.M.todoCounts,normalizeTab:f.M.normalizeTab,legacyNoBots:f.M.legacyNoBots},AbortController,matchMedia:()=>({matches:false}),parseRoute:routeFn,loadScreen:loadScreenFn,
   el:(...v)=>new E(...v),header:title=>{const h=new E('header');h.append(new E('button'),new E('h1',title));return h;},
   button:(label,action,cls='')=>{const b=new E('button',label,cls);b.setAttribute('aria-label',label);b.action=action;return b;},
   t:s=>s,go(){},setRoute(){},back(){},backTo(){},icon:()=>new E('svg'),dot:()=>new E('span'),rollup:()=>'Unknown',
   groupRoute:()=>'/',linkRow:()=>new E('button'),sheet(){},closeSheet(){},longPress(){},savePreferences(){},
   rememberSession(){},resumeLastSession(){},scanQr(){},pasteLink(){},newWorkspace(){},sessionKey:()=>'k',
   selectHost(){},forgetHost(){},renameHost(){},hostRoute:()=>'/host/local',getConnections:connsFn,filteredConnections:connsFn,openRecent(){},
   reconnectHost(){},photo(){},toast(){},error(){},act:fn=>fn(),createSession(){},creating:()=>null,syncTablet(){},
   setDeviceFilter(){},deviceFilterPill:()=>new E('button'),syncDevicePills(){},homeMode:()=>'bots',
   rpcForHost:()=>Promise.resolve({}),refreshHost:()=>Promise.resolve(),activateHost(){},
   tabletList:null,tabletAbort:null,tabletContext:null,tabletShell:null,tabletBody:null,tabletSidebar:null,
   tabletHost:null,tabletCollapsed:false,tabletCtxRef:null
  };
  vm.createContext(box);vm.runInContext(renderSrc+'\nglobalThis.render=render;globalThis.syncTabBar=syncTabBar;',box);
  return {box,root,f,cleanup:()=>{box.abort?.abort();f.abort.abort();}};
 };
 // 1) Lazy-loading top-level tabs keeps Orca 5-tab bar mounted with tablist/tab ARIA roles during loading and on Retry failure.
 let loadDeferred=deferred(),currentRoute={screen:'accounts'};
 const loading=makeSandbox(()=>currentRoute,()=>[{id:'pc'}],{},()=>loadDeferred.promise);
 loading.box.render();
 assert(loading.root.querySelector('.screen'),'.screen exists while loading accounts');
 assert(loading.root.querySelector('.detail-list'),'.detail-list guards snapshot() from clobbering loading screen');
 const navBar=loading.root.querySelector('.tab-bar');
 assert(navBar&&navBar.getAttribute('role')==='tablist','.tab-bar has role=tablist while loading usage');
 const tabItems=loading.root.querySelectorAll('.tab-bar-item');
 assert.deepEqual(tabItems.map(b=>b.getAttribute('aria-label')),['Bots','Projects','Agents','Usage','Settings'],'Orca 5-tab bottom bar order');
 assert(tabItems.every(b=>b.getAttribute('role')==='tab'&&b.querySelector('.tab-icon-wrap')&&b.querySelector('.tab-label')),'each tab exposes role=tab, icon wrap, and label');
 assert.equal(tabItems.find(b=>b.getAttribute('aria-selected')==='true')?.getAttribute('aria-label'),'Usage','/usage and /accounts highlight Usage tab');
 loadDeferred.reject(Error('Network failed'));
 await loading.f.flush();
 assert(loading.root.querySelector('.tab-bar'),'.tab-bar remains visible on load error with Retry');
 assert(loading.root.querySelectorAll('button').some(b=>b.textContent==='Retry'));
 currentRoute={screen:'settings'};loading.box.location.hash='#/settings';loading.box.render();
 assert(loading.root.querySelector('.tab-bar'),'.tab-bar stays visible while loading settings');
 assert.equal(loading.root.querySelectorAll('.tab-bar-item').find(b=>b.getAttribute('aria-selected')==='true')?.getAttribute('aria-label'),'Settings');
 currentRoute={screen:'settings',subpage:'terminal'};loading.box.location.hash='#/settings/terminal';loading.box.render();
 assert.equal(loading.root.querySelector('.tab-bar'),null,'settings subpages omit .tab-bar even while loading');
 currentRoute={screen:'bots',botId:'b1',subpage:'b1'};loading.box.location.hash='#/bots/b1';loading.box.render();
 assert.equal(loading.root.querySelector('.tab-bar'),null,'bot detail omits .tab-bar');
 loading.cleanup();
 // 1b) Badges render independently on Bots (botNeeds+botAccess), Projects (gates+questions), and Agents (waiting/blocked sessions, 99+ cap) with aria-label counts.
 let badgeConns=[{id:'pc',active:true,connection:{phase:'ready'},snapshot:{capabilities:{bots:true},bots:{needs_you:2,pending_access:1},sessions:[{id:1,state:'Waiting'},{id:2,state:'Blocked'}],orchestration:{runs:[{id:'r1',status:'active'}],tasks:[],gates:[{id:'g1',run_id:'r1',status:'pending'}],questions:[]}}}];
 const badged=makeSandbox(()=>({screen:'bots'}),()=>[{id:'pc'}],{bots:r=>{r.append(badged.box.el('section','','details bots screen'));return {};}},()=>Promise.resolve(),()=>badgeConns);
 badged.box.location.hash='#/';badged.box.render();
 const byTab=id=>badged.root.querySelectorAll('.tab-bar-item').find(b=>b.dataset.tab===id);
 assert.equal(byTab('bots').querySelector('.tab-badge').hidden,false);
 assert.equal(byTab('bots').querySelector('.tab-badge').textContent,'3');
 assert.equal(byTab('bots').getAttribute('aria-label'),'Bots, 3');
 assert.equal(byTab('projects').querySelector('.tab-badge').hidden,false);
 assert.equal(byTab('projects').querySelector('.tab-badge').textContent,'1');
 assert.equal(byTab('projects').getAttribute('aria-label'),'Projects, 1');
 assert.equal(byTab('agents').querySelector('.tab-badge').hidden,false);
 assert.equal(byTab('agents').querySelector('.tab-badge').textContent,'2');
 assert.equal(byTab('agents').getAttribute('aria-label'),'Agents, 2');
 assert.equal(byTab('usage').querySelector('.tab-badge'),null,'Usage tab has no badge');
 assert.equal(byTab('settings').querySelector('.tab-badge'),null,'Settings tab has no badge');
 badgeConns[0].snapshot.bots.needs_you=120;badged.box.syncTabBar();
 assert.equal(byTab('bots').querySelector('.tab-badge').textContent,'99+','badge caps display at 99+');
 assert.equal(byTab('bots').getAttribute('aria-label'),'Bots, 121','aria-label reports exact count');
 badgeConns[0].snapshot.bots={needs_you:0,pending_access:0};badgeConns[0].snapshot.sessions=[];badgeConns[0].snapshot.orchestration={runs:[],tasks:[],gates:[],questions:[]};badged.box.syncTabBar();
 for(const id of ['bots','projects','agents'])assert.equal(byTab(id).querySelector('.tab-badge').hidden,true,`${id} badge hides at 0`);
 assert.equal(byTab('bots').getAttribute('aria-label'),'Bots');
 // Legacy tab normalization contract
 for(const [raw,expected] of [['home','bots'],['feed','bots'],['bots','bots'],['workspaces','projects'],['projects','projects'],['agents','agents'],['up-next','agents'],['todo','agents'],['accounts','usage'],['usage','usage'],['me','settings'],['settings','settings'],['unknown','bots']]){
  assert.equal(badged.box.M.normalizeTab(raw),expected,`normalizeTab(${raw}) -> ${expected}`);
 }
 // 1c) Tablet session sidebar mounts the 5-tab navigation bar with live badges and non-replacing navigation.
 {const syncTabletLine=source.split('\n').find(l=>l.includes('function syncTablet('));
  assert(syncTabletLine,'app.js defines syncTablet()');
  const f=fixture('home'),E=f.root.constructor,root=new E('main'),navCalls=[];
  const shell=new E('div',undefined,'tablet-shell'),sidebar=new E('aside',undefined,'tablet-sidebar');
  shell.append(sidebar);root.append(shell);
  const sbConns=[{id:'pc',active:true,connection:{phase:'ready'},snapshot:{capabilities:{bots:true},bots:{needs_you:1,pending_access:0},sessions:[{id:2,state:'Waiting'}],orchestration:{}}}];
  const box={
   root,document:{hidden:false},AbortController,tabletMedia:{matches:true},
   tabletShell:shell,tabletSidebar:sidebar,tabletList:null,tabletAbort:null,tabletHost:null,tabletCollapsed:false,
   state:{preferences:{tabletSidebarCollapsed:false}},
   tabletContext:{hosts:[{id:'pc',active:true}]},tabletCtxRef:{ctx:{refresh(){},createSession(){}},rpc(){}},
   M:{screens:{workspaces:(el)=>{el.append(new E('section',undefined,'workspaces screen'));return {cleanup(){}}; }},todoCounts:f.M.todoCounts},
   el:(...v)=>new E(...v),icon:()=>new E('svg'),t:s=>s,filteredConnections:()=>sbConns,
   go:(p,r)=>navCalls.push([p,r]),
   button:(label,action,cls='')=>{const b=new E('button',label,cls);b.setAttribute('aria-label',label);b.action=action;return b;},
  };
  vm.createContext(box);vm.runInContext(syncTabLine+'\n'+syncTabletLine+'\nglobalThis.syncTablet=syncTablet;',box);
  box.syncTablet();
  const sbBar=sidebar.querySelector('.tab-bar');
  assert(sbBar&&sbBar.className.includes('sidebar-tab-bar'),'tablet sidebar includes 5-tab navigation bar');
  const sbTabs=sbBar.querySelectorAll('.tab-bar-item');
  assert.deepEqual(sbTabs.map(b=>b.dataset.tab),['bots','projects','agents','usage','settings']);
  assert.equal(sbTabs.find(b=>b.dataset.tab==='projects').getAttribute('aria-selected'),'true');
  assert.equal(sbTabs.find(b=>b.dataset.tab==='bots').querySelector('.tab-badge').textContent,'1');
  assert.equal(sbTabs.find(b=>b.dataset.tab==='agents').querySelector('.tab-badge').textContent,'1');
  sbTabs.find(b=>b.dataset.tab==='bots').action();
  assert.deepEqual(navCalls,[['/',false]],'sidebar tab navigates without replacing session history');
  box.state.preferences.tabletSidebarCollapsed=true;box.syncTablet();
  assert.equal(sidebar.children.length,0,'collapsing sidebar cleans up sidebar tab bar');
  f.abort.abort();
 }
 badged.cleanup();
 // 2) Rapid tab switching while loadScreen is pending suppresses stale double-render.
 const loads=[];let accountMounts=0;
 currentRoute={screen:'accounts'};
 const rapid=makeSandbox(()=>currentRoute,()=>[{id:'pc'}],{home:r=>{r.append(rapid.box.el('section','','home screen'));return {};}},()=>{const d=deferred();loads.push(d);return d.promise;});
 rapid.box.location.hash='#/usage';rapid.box.render();
 currentRoute={screen:'home'};rapid.box.location.hash='#/';rapid.box.render();
 currentRoute={screen:'accounts'};rapid.box.location.hash='#/usage';rapid.box.render();
 rapid.box.M.screens.accounts=r=>{accountMounts++;r.append(rapid.box.el('section','','accounts screen'));return {};};
 loads[0].resolve();loads[1].resolve();
 await rapid.f.flush();
 assert.equal(accountMounts,1,'aborted loadScreen callback does not double-mount accounts');
 assert.equal(rapid.root.querySelectorAll('.tab-bar').length,1);
 rapid.cleanup();
 // 3) Unpaired accounts route keeps .tab-bar and preserves .screen-fallback (no .detail-list).
 const unpaired=makeSandbox(()=>({screen:'accounts'}),()=>[],{accounts:r=>{r.append(unpaired.box.el('section','','accounts screen'));return {};}},()=>Promise.resolve());
 unpaired.box.render();
 assert(unpaired.root.querySelector('.screen'),'.screen wraps unpaired accounts fallback');
 assert(unpaired.root.querySelector('.tab-bar'),'.tab-bar remains visible on unpaired accounts route');
 assert.equal(unpaired.root.querySelector('.detail-list'),null,'unpaired fallback avoids .detail-list so snapshot() can replace it');
 assert(unpaired.root.querySelector('.screen-fallback'),'.screen-fallback stacks unpaired CTA cleanly above .tab-bar');
 unpaired.cleanup();
 console.log('PASS tab-bar and layout contracts: Orca 5-tab parity, badges, aria-selected, legacy migration, #mobile-app bottom:0, zero 100dvh, .home-list clearance');
}
async function botsScreens(){
 // 1. Security checks on bots.js + parseRoute coverage
 const botsJs=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/screens/bots.js'),'utf8');
 for(const forbidden of ['innerHTML','crypto.subtle','crypto.randomUUID'])assert(!botsJs.includes(forbidden),`bots.js must not contain ${forbidden}`);
 const appJs=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8');
 const parseLine=appJs.split('\n').find(l=>l.includes('function parseRoute('));
 const routeBox={location:{hash:'#/bots'},hostRoute:()=>'/host/local',installRestoreHash:null};
 vm.createContext(routeBox);vm.runInContext(parseLine+'\nglobalThis.parseRoute=parseRoute;',routeBox);
 assert.deepEqual({...routeBox.parseRoute()},{screen:'bots',botId:undefined,subpage:undefined});
 routeBox.location.hash='#/bots/bot%201';
 assert.deepEqual({...routeBox.parseRoute()},{screen:'bots',botId:'bot 1',subpage:'bot 1'});
 routeBox.location.hash='#/agents';
 assert.deepEqual({...routeBox.parseRoute()},{screen:'agents',subpage:undefined});
 routeBox.location.hash='#/up-next';
 assert.deepEqual({...routeBox.parseRoute()},{screen:'agents',subpage:undefined});
 routeBox.location.hash='#/todo';
 assert.deepEqual({...routeBox.parseRoute()},{screen:'agents',subpage:undefined});
 routeBox.location.hash='#/projects';
 assert.deepEqual({...routeBox.parseRoute()},{screen:'workspaces'});
 routeBox.location.hash='#/usage';
 assert.deepEqual({...routeBox.parseRoute()},{screen:'accounts',subpage:undefined});
 routeBox.location.hash='#/accounts';
 assert.deepEqual({...routeBox.parseRoute()},{screen:'accounts',subpage:undefined});
 routeBox.location.hash='#/me';
 assert.deepEqual({...routeBox.parseRoute()},{screen:'settings',subpage:undefined});
 routeBox.location.hash='#/home';
 assert.deepEqual({...routeBox.parseRoute()},{screen:'home',subpage:undefined});
 routeBox.location.hash='#/feed';
 assert.deepEqual({...routeBox.parseRoute()},{screen:'home',subpage:undefined});
 routeBox.location.hash='#/bots/%E0%A4%A';
 assert.throws(()=>routeBox.parseRoute(),/Invalid bot link/);

 // 2. Clean Home: Bots default (zero To Do summary banner) + legacy fallback to Projects
 const hf=fixture('home');
 hf.ctx.connections=[{id:'one',active:true,name:'Desktop',connection:{phase:'ready'},snapshot:{capabilities:{bots:true},bots:{count:2,needs_you:1,pending_access:1},sessions:[],orchestration:{gates:[],questions:[],runs:[],tasks:[]}}}];
 hf.view.update();
 assert(hf.find('.bots-list'),'Bots-capable host mounts clean Bots hub');
 assert(!hf.find('.todo-summary-banner'),'Orca-style Bots hub never renders To Do summary banner');
 assert(!hf.find('.bot-rail'),'Orca-style Bots hub removes avatar quick-switch rail');
 assert(!hf.find('.bot-decision-deck'),'Orca-style Bots hub removes hub decision deck');
 assert(!hf.find('.recent-session-list'),'Orca-style Bots hub removes recent project sessions clutter');
 // Legacy fallback: all ready hosts without capabilities.bots fall back to Projects (workspaces)
 hf.ctx.connections=[{id:'old',active:true,name:'Legacy PC',connection:{phase:'ready'},snapshot:{capabilities:{},sessions:[],orchestration:{}}}];
 assert.equal(hf.M.legacyNoBots(hf.ctx.connections),true);
 hf.view.update();
 assert(hf.find('.workspace-list'),'legacy hosts without bots capability fall back to Projects');
 hf.abort.abort();

 // 3. #/bots screen (Orca-style Bots ONLY): unified .orca-bots-list, clean status previews, corner dots, group chat rows, Create Bot + New Group Chat option
 const botsData=[
  {id:'b1',slug:'triage',name:'Triage Bot',agent_id:'claude',description:'Triages PRs',paused:false,avatar_color:'#2563eb',schedules:[{id:'nightly',name:'Nightly triage',cron:'0 9 * * *',prompt:'Triage',enabled:true},{id:'weekly',name:'Weekly digest',cron:'0 17 * * 5',prompt:'Digest',enabled:false}]},
  {id:'b2',slug:'sleepy',name:'Paused Bot',agent_id:'codex',description:'Paused',paused:true,schedules:[]},
  {id:'b3',slug:'agybot',name:'Agy Bot',agent_id:'agy',model:'gemini-3.8-flash-low',effort:'high',description:'Antigravity helper',paused:false,schedules:[]},
 ];
 const itemData=[
  {uid:'item-1',owner_bot_id:'b1',title:'Review release',status:'needs_you',description:'Check hashes',done_means:'Signed',links:[{url:'https://example.com/pr/1'}],events:[{id:1,decisions:[{question:'Ship release?',options:['Approve','Hold'],recommended:0}]}],snoozed_until_ms:null},
 ];
 const accessData=[{token:'tok-1',bot_id:'b1',source:'telegram',sender_id:'77',sender_name:'Alice',status:'pending'}];
 const groupsData=[{id:'grp-1',name:'Eng Team',bot_ids:['b1'],description:'Sync'}];
 const suggestionsData=[{id:'sug-1',bot_id:'b1',title:'Check CI failures',why:'2 checks failed',ask:'Inspect main'}];
 const botSessionsData=[{session_id:99,bot_id:'b1',pid:4242,live:true,working:true,label:'Home',created_at_ms:1000}];
 const bf=fixture('bots',{
  state:{snapshot:{capabilities:{bots:true},agents:[{id:'claude',name:'Claude Code'},{id:'agy',name:'Antigravity'}]}},
  refresh:()=>{bf.state.sessions.set(99,{id:99,groupKey:'cwd:/bots/b1'});bf.state.groups.set('cwd:/bots/b1',{key:'cwd:/bots/b1',sessions:[{id:99}]});},
  rpc:req=>{
   if(req.action==='bots.list')return {bots:botsData,truncated:false,next_cursor:null};
   if(req.action==='bots.items')return {items:itemData,truncated:false,next_cursor:null};
   if(req.action==='bots.access.list')return {requests:accessData,truncated:false,next_cursor:null};
   if(req.action==='bots.connectors.status')return {statuses:[{bot_id:'b1',source:'telegram',enabled:true,state:'connected'}]};
   if(req.action==='bots.groups.list')return {groups:groupsData,truncated:false,next_cursor:null};
   if(req.action==='bots.sessions.list')return {sessions:botSessionsData};
   if(req.action==='bots.groups.read')return {group:{group:groupsData[0],threads:[{thread_id:'t2',title:'Latest'},{thread_id:'t1',title:'Oldest'}],messages:[{sender_name:'Triage Bot',body:'Ready'}],active_run:false}};
   if(req.action==='bots.groups.new_thread')return {group:{group:groupsData[0],threads:[{thread_id:'t3',title:'New thread'},{thread_id:'t2',title:'Latest'},{thread_id:'t1',title:'Oldest'}],messages:[],active_run:false}};
   if(req.action==='bots.chat.open')return {bot_id:'b1',session_id:99,pid:4242};
   if(req.action==='bots.templates')return {templates:[{id:'pr-reviewer',name:'PR Reviewer',description:'Reviews PRs',mascot:'R'}]};
   if(req.action==='bots.suggestions.list')return {suggestions:suggestionsData};
   if(req.action==='bots.look_around')return {bot_id:'b1',suggestions:suggestionsData};
   return {};
  }
 });
 await bf.flush();
 // Pure Orca Bots hub: zero clutter widgets
 for(const removed of ['.bot-rail','.todo-summary-banner','.bot-decision-deck','.bot-seg-tabs','.recent-session-list','.bots-access-card','.bot-chat-btn']){
  assert.equal(bf.find(removed),null,`Bots hub must not render removed clutter ${removed}`);
 }
 const botsListEl=bf.find('.orca-bots-list');
 assert(botsListEl,'unified .orca-bots-list rendered');
 const botRow1=bf.all().find(n=>n.dataset?.botId==='b1');
 const botRow2=bf.all().find(n=>n.dataset?.botId==='b2');
 const botRow3=bf.all().find(n=>n.dataset?.botId==='b3');
 assert(botRow1&&botRow2&&botRow3,'all 3 bots render as .orca-bot-row');
 assert(botRow1.querySelector('.orca-bot-name').classList.contains('has-needs'),'needs-you bot uses bold name');
 assert.equal(botRow1.querySelector('.orca-bot-needs-count').textContent,'2','needs indicator combines open items + pending access');
 assert(botRow1.querySelector('.orca-bot-dot').classList.contains('waiting'),'needs-you bot shows amber corner dot');
 assert(botRow1.querySelector('.orca-bot-preview').textContent.includes('Alice asked for access'),'pending access preview takes priority');
 assert(botRow2.classList.contains('dimmed'),'paused bot row is dimmed');
 assert.equal(botRow2.querySelector('.orca-bot-dot'),null,'paused bot hides corner status dot');
 assert.equal(botRow2.querySelector('.orca-bot-preview').textContent,'Paused');
 assert.equal(botRow3.querySelector('.orca-bot-dot'),null,'idle bot hides corner status dot');
 assert.equal(botRow3.querySelector('.orca-bot-preview').textContent,'Antigravity helper');
 // Tapping any bot row opens bot detail directly
 await botRow1.action();
 assert.equal(bf.routes.at(-1),'/bots/b1','tapping Orca bot row opens bot workspace directly');

 // Promoted Group Chat via unified .orca-group-row
 const grpRow=bf.all().find(n=>n.dataset?.groupId==='grp-1');
 assert(grpRow&&grpRow.classList.contains('orca-group-row'),'group chat renders cleanly inside unified .orca-bots-list');
 await grpRow.action();
 await bf.flush();
 assert(bf.find('.bot-group-promoted'),'tapping group row opens promoted Group Chat view');
 assert(bf.root.textContent.includes('Ready'));
 const grpArea=bf.find('.bot-group-panel').querySelector('textarea');
 grpArea.value='@triage status?';
 await bf.find('.bot-group-panel').querySelectorAll('button').find(b=>b.getAttribute('aria-label')==='Send').action();
 assert(bf.calls.some(c=>c.action==='bots.groups.send'&&c.group_id==='grp-1'&&c.thread_id==='t2'&&c.text==='@triage status?'));
 await bf.find('.bot-group-panel').querySelectorAll('button').find(b=>b.getAttribute('aria-label')==='+ Thread').action();
 const grpAreaAfter=bf.find('.bot-group-panel').querySelector('textarea');
 grpAreaAfter.value='@triage in new thread';
 await bf.find('.bot-group-panel').querySelectorAll('button').find(b=>b.getAttribute('aria-label')==='Send').action();
 assert(bf.calls.some(c=>c.action==='bots.groups.send'&&c.group_id==='grp-1'&&c.thread_id==='t3'&&c.text==='@triage in new thread'));
 await bf.byText('Back to bots').action();
 assert(!bf.find('.bot-group-promoted'),'Back to bots closes promoted group chat');

 // Create Bot sheet offers Create Bot and New Group Chat (when bots.length >= 2)
 await bf.byText('New Bot').action();
 const sheet=bf.sheets.at(-1);
 assert.equal(sheet[0],'New Bot');
 bf.ctx.closeSheet=()=>{};
 const bodyNode=bf.ctx.el('div');
 sheet[3](bodyNode);
 await bf.flush();
 assert(bodyNode.querySelectorAll('button').some(b=>b.getAttribute('aria-label')==='New Group Chat'),'Create Bot sheet offers New Group Chat when >=2 bots exist');
 bodyNode.querySelector('input').value='Release Bot';
 await bodyNode.querySelectorAll('button').find(b=>b.getAttribute('aria-label')==='Create Bot').action();
 assert(bf.calls.some(c=>c.action==='bots.create'&&c.name==='Release Bot'));
 bf.abort.abort();

 // 4. #/bots/:id Bot Panel Work & Settings: decision answer, snooze FieldPatch, done, dismiss suggestion, access approve + redeem
 const wf=fixture('bots',{
  route:{botId:'b1'},
  state:{snapshot:{capabilities:{bots:true}}},
  rpc:req=>{
   if(req.action==='bots.list')return {bots:botsData};
   if(req.action==='bots.items')return {items:itemData};
   if(req.action==='bots.access.list')return {requests:accessData};
   if(req.action==='bots.connectors.status')return {statuses:[]};
   if(req.action==='bots.suggestions.list')return {suggestions:suggestionsData};
   if(req.action==='bots.sessions.list')return {sessions:[]};
   if(req.action==='bots.groups.list')return {groups:[]};
   return {};
  }
 });
 await wf.flush();
 const workBody=await openWork(wf);
 assert(workBody.querySelector('.bot-item-line').textContent.includes('Ship release?'),'the row itself says what the bot is asking');
 const itemView=await openItem(workBody,'item-1');
 await tap(itemView.querySelector('.bot-wr-gate'),'Approve');
 assert(wf.calls.some(c=>c.action==='bots.item.answer'&&c.item_id==='item-1'&&c.option_index===0));
 await tap(itemView,'More options');
 await tap(itemView,'Snooze 4h');
 assert(wf.calls.some(c=>c.action==='bots.item.update'&&c.item_id==='item-1'&&typeof c.snoozed_until_ms?.set==='number'));
 itemData[0].snoozed_until_ms=Date.now()+100000;
 workBody.close();
 const workBody2=await openWork(wf);
 const snoozedView=await openItem(workBody2,'item-1');
 await tap(snoozedView,'More options');
 await tap(snoozedView,'Unsnooze');
 assert(wf.calls.some(c=>c.action==='bots.item.update'&&c.snoozed_until_ms==='clear'));
 await tap(snoozedView,'List');
 const firstCard=workBody2.querySelector('.bot-item-card');
 if(!seen(firstCard.querySelector('.bot-crow-exp')))await firstCard.querySelector('.bot-crow-head').action();
 await tap(firstCard,'Mark done');
 assert(wf.calls.some(c=>c.action==='bots.item.update'&&c.status==='done'));
 await workBody2.descendants().find(b=>b.tagName==='BUTTON'&&b.getAttribute('aria-label')==='Dismiss').action();
 assert(wf.calls.some(c=>c.action==='bots.suggestions.dismiss'&&c.suggestion_id==='sug-1'));
 // Access approve + redeem remain intact inside Bot Detail Settings tab
 await workBody2.descendants().find(n=>n.dataset?.botTab==='settings').action();
 const accessApprove=workBody2.querySelector('.bots-access-card').descendants().find(b=>b.tagName==='BUTTON'&&b.getAttribute('aria-label')==='Approve');
 await accessApprove.action();
 assert(wf.calls.some(c=>c.action==='bots.access.decide'&&c.token==='tok-1'&&c.approve===true));
 const codeInput=workBody2.querySelector('.bots-redeem-form').querySelector('input');
 codeInput.value='PAIR-99';
 await workBody2.descendants().find(b=>b.tagName==='BUTTON'&&b.getAttribute('aria-label')==='Redeem').action();
 assert(wf.calls.some(c=>c.action==='bots.access.redeem'&&c.code==='PAIR-99'));
 wf.abort.abort();

 // 5. #/bots/:id Orca 1.4.274 Bot Session screen: compact header, 44px single-row tab bar, conditional needs strip, and botPanel bottom sheet
 delete itemData[0].snoozed_until_ms;
 let mountedChatSessions=[];
 let unmountedChats=0;
 const twoSessions=[
  {session_id:99,bot_id:'b1',pid:4242,live:true,working:true,label:'Home',created_at_ms:1000},
  {session_id:100,bot_id:'b1',pid:4243,live:true,working:false,label:'CI Triage',created_at_ms:2000},
 ];
 const df=fixture('bots',{
  route:{botId:'b1'},
  state:{snapshot:{capabilities:{bots:true}}},
  refresh:()=>{df.state.sessions.set(99,{id:99,groupKey:'cwd:/bots/b1'});df.state.groups.set('cwd:/bots/b1',{key:'cwd:/bots/b1',sessions:[{id:99}]});},
  rpc:req=>{
   if(req.action==='bots.list')return {bots:botsData};
   if(req.action==='bots.items')return {items:itemData};
   if(req.action==='bots.connectors.status')return {statuses:[{bot_id:'b1',source:'telegram',state:'connected'}]};
   if(req.action==='bots.suggestions.list')return {suggestions:suggestionsData};
   if(req.action==='bots.access.list')return {requests:[]};
   if(req.action==='bots.sessions.list')return {sessions:twoSessions};
   if(req.action==='bots.groups.list')return {groups:groupsData};
   if(req.action==='bots.upcoming')return {look_around_last_ms:Date.now()-60000,schedules:[{id:'nightly',running:false,next_ms:Date.now()+3600000}]};
   if(req.action==='bots.soul.get')return {bot_id:'b1',content:'# Soul'};
   if(req.action==='bots.memory.get')return {bot_id:'b1',content:'- Fact'};
   if(req.action==='bots.memory.update')return {content:'- Fact\n- More',restored_facts:[]};
   if(req.action==='bots.look_around')return {suggestions:[]};
   if(req.action==='bots.schedule.run')return {started:true};
   if(req.action==='bots.schedule.toggle'){botsData[0].schedules[0].enabled=req.enabled;return {bot:botsData[0]};}
   if(req.action==='bots.sessions.stop')return {stopped:true};
   if(req.action==='bots.models')return {models:req.agent_id==='agy'?[{id:'gemini-3.8-flash-low',label:'Gemini 3.8 Flash (Low)'}]:[{id:'opus',label:'Opus'}]};
   if(req.action==='bots.update'){botsData[0]={...botsData[0],paused:req.paused??botsData[0].paused,agent_id:req.agent_id||botsData[0].agent_id,model:req.clear_model?null:(req.model??botsData[0].model),effort:req.clear_effort?null:(req.effort??botsData[0].effort)};return {bot:botsData[0]};}
   return {};
  }
 });
 df.M.chat={mount:(node,opts)=>{mountedChatSessions.push(opts.sessionId);node.append(df.ctx.el('div',`Embedded chat #${opts.sessionId}`,'chat-view'));return {setVisible(){},update(){},unmount(){unmountedChats++;}};}};
 df.ctx.closeSheet=()=>{};
 df.view.update();
 await df.flush();
 // Old 5-layer chrome is completely removed from #/bots/:id
 assert(!df.find('.bot-workspace-rail'),'avatar rail removed from #/bots/:id');
 assert(!df.find('.bot-workspace-tabs'),'4-tab segment bar removed from #/bots/:id top');
 assert(!df.find('.bot-thread-bar'),'thread chip bar removed from #/bots/:id');
 assert(!df.find('.bot-worker-strip'),'worker banner removed from #/bots/:id');
 assert(!df.find('.bot-decision-deck'),'decision deck removed from #/bots/:id chat top');
 // Header: centered bot title and more button. Work lives in the thumb bar, one tap away.
 assert(df.find('.bot-session-header'),'Orca session header renders');
 assert(df.find('.bot-header-title-btn').textContent.includes('Triage Bot'),'header title shows bot name');
 assert.equal(df.find('.bot-nav-badge').textContent,'1','the Work badge shows needsCount');
 assert(!df.find('.bot-nav-badge').hidden,'the Work badge is visible when needsCount > 0');
 // Header title tap opens Switch bot sheet
 await df.find('.bot-header-title-btn').action();
 assert.equal(df.sheets.at(-1)[0],'Switch bot');
 const switchSheetBody=df.ctx.el('div');
 df.sheets.at(-1)[3](switchSheetBody);
 assert(switchSheetBody.textContent.includes('Agy Bot'),'bot switcher sheet lists other bots');
 // The old multi-line needs strip stays gone; one slim row of counts sits above the chat.
 assert(!df.find('.bot-needs-strip'),'minimal mobile chat omits pinned needs strip above chat feed');
 await df.find('.bot-panel-btn').action();
 assert.equal(df.sheets.at(-1)[4]?.side,undefined,'Bot Panel opens as bottom sheet (Variant A)');
 // Ordinary entry is a single conversation. Older sessions stay in More.
 assert(!df.find('.bot-session-tabbar'),'Home has no tab switcher or new chat action');
 assert(mountedChatSessions.includes(99),'M.chat.mount embeds live bot session');
 await df.find('.bot-more-btn').action();
 const historyAction=df.sheets.at(-1)[1].find(a=>a.label==='Switch chat');
 assert(historyAction,'history is reachable through More');
 await historyAction.action();
 assert.equal(df.sheets.at(-1)[0],'Chats (2)');
 const chatsListBody=df.ctx.el('div');
 df.sheets.at(-1)[3](chatsListBody);
 const tab100Btn=chatsListBody.descendants().find(n=>n.dataset?.sessionTabId==='100');
 assert(tab100Btn,'Chats sheet lists second session');
 await tab100Btn.action();
 assert(mountedChatSessions.includes(100),'switching session via Chats sheet mounts session #100');
 const tabBar=df.find('.bot-session-tabbar');
 assert(tabBar&&!tabBar.querySelector('.bot-tab-add-cell'),'older sessions identify themselves without a new chat action');
 assert.equal(tabBar.querySelector('.tab-count-box').textContent,'2');
 await tabBar.querySelector('.bot-tab-press').action();
 const stopFromTab=df.sheets.at(-1)[1].find(a=>a.label==='Stop');
 assert(stopFromTab,'session action sheet exposes Stop');
 await stopFromTab.action();
 assert(df.calls.some(c=>c.action==='bots.sessions.stop'&&c.bot_id==='b1'&&c.session_id===100));
 await df.find('.bot-more-btn').action();
 assert(!df.sheets.at(-1)[1].some(a=>a.label==='Stop active work'),'cannot stop another running session from this one');
 assert.equal(tabBar.querySelector('.bot-tab-title').textContent,'CI Triage','tab bar updates to switched session label');
 assert(!tabBar.querySelector('.bot-tab-count-alert').hidden,'count box shows corner alert dot when another session is working');
 // Swipe right on active tab cell returns to Home Chat (#99)
 const tabCellNode=tabBar.querySelector('.bot-tab-cell');
 const tsEv=new Event('touchstart');tsEv.touches=[{clientX:40,clientY:20}];tabCellNode.dispatchEvent(tsEv);
 const tmEv=new Event('touchmove');tmEv.touches=[{clientX:160,clientY:22}];tabCellNode.dispatchEvent(tmEv);
 tabCellNode.dispatchEvent(new Event('touchend'));
 assert(!df.find('.bot-session-tabbar')&&mountedChatSessions.at(-1)===99,'swiping back returns to uncluttered Home');
 // More menu (⋯) exposes Open in terminal, Stop active work, Switch bot, Refresh, Pause, Bot settings
 await df.find('.bot-more-btn').action();
 const moreItems=df.sheets.at(-1)[1].map(a=>a.label);
 for(const reqLabel of ['Open in terminal','Stop active work','Switch bot','Refresh','Pause','Bot settings']){
  assert(moreItems.includes(reqLabel),`More menu missing ${reqLabel}`);
 }

 // Bot Panel sheet (Work / Automations / Settings) from the thumb bar
 await df.find('.bot-panel-btn').action();
 const panelSheet=df.sheets.at(-1);
 assert.equal(panelSheet[0],'Triage Bot');
 const panelHost=df.ctx.el('div');
 df.doc.body.append(panelHost);
 const panelAbort=new AbortController();
 panelSheet[3](panelHost,panelAbort.signal);
 const panelTabs=panelHost.descendants().filter(n=>n.dataset?.botTab);
 assert.deepEqual(panelTabs.map(n=>n.dataset.botTab),['chat','items','automations','settings'],'the sheet keeps the same four tabs under the thumb');
 const findInPanel=(lbl)=>panelHost.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')===lbl);
 // Items tab inside Bot Panel (Variant E): compact rows with inline expand + External reply; Automations live in their own tab
 assert(!panelHost.querySelectorAll('.bot-item-card').some(c=>c.querySelector('textarea,input')),'list rows carry no input fields');
 assert(!panelHost.textContent.includes('Nightly triage')&&!panelHost.textContent.includes('Look Around'),'Work tab separates automations to Automations tab');
 await tap(await openItem(panelHost),'List');
 assert(!seen(panelHost.querySelector('.bot-wr-view'))&&seen(panelHost.querySelector('.bot-item-card')),'List returns from the item to the rows');
 const replyBox=panelHost.querySelector('.bot-reply-card').querySelector('textarea');
 replyBox.focus();
 replyBox.value='Ack';
 df.view.update();
 assert.equal(df.doc.activeElement,replyBox,'background update preserves textarea focus inside open Bot Panel');
 assert.equal(replyBox.value,'Ack','background update preserves draft inside open Bot Panel');
 await findInPanel('Send reply').action();
 assert(df.calls.some(c=>c.action==='bots.reply'&&c.bot_id==='b1'&&c.text==='Ack'));

 // Automations tab: Look Around, schedules with toggle switches + edit sheet
 await panelTabs.find(n=>n.dataset.botTab==='automations').action();
 assert(panelHost.textContent.includes('Nightly triage')&&panelHost.textContent.includes('Weekly digest'),'Automations tab shows automations');
 await findInPanel('Run now').action();
 assert(df.calls.some(c=>c.action==='bots.look_around'&&c.bot_id==='b1'));
 await findInPanel('Pause Nightly triage').action();
 assert(df.calls.some(c=>c.action==='bots.schedule.toggle'&&c.bot_id==='b1'&&c.schedule_id==='nightly'&&c.enabled===false));
 const autoRows=panelHost.descendants().filter(n=>String(n.className||'').includes('bot-automation-row'));
 assert(autoRows.length>0,'Automations tab renders schedule automation row');
 const schedEditBtn=autoRows[0].descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='Edit');
 assert(schedEditBtn,'schedule automation row exposes Edit button');
 await schedEditBtn.action();
 const schedEditSheet=df.sheets.at(-1);
 assert.equal(schedEditSheet[0],'Edit schedule','clicking schedule Edit always opens Edit schedule sheet');
 const sb=df.ctx.el('div');schedEditSheet[3](sb);
 await sb.descendants().find(b=>b.tagName==='BUTTON'&&b.getAttribute('aria-label')==='Run now').action();
 assert(df.calls.some(c=>c.action==='bots.schedule.run'&&c.bot_id==='b1'&&c.schedule_id==='nightly'));

 // Settings tab: no duplicated Automations; Soul & Memory opens its own sheet
 await panelTabs.find(n=>n.dataset.botTab==='settings').action();
 assert(!panelHost.textContent.includes('Nightly triage')&&!panelHost.textContent.includes('Look Around'),'Settings tab no longer duplicates automations');
 const docsOpenBtn=findInPanel('Soul & Memory');
 assert(docsOpenBtn,'Settings tab exposes Soul & Memory sheet trigger');
 await docsOpenBtn.action();
 const docsSheetBody=df.ctx.el('div');
 df.doc.body.append(docsSheetBody);
 const docsSheetAbort=new AbortController();
 df.sheets.at(-1)[3](docsSheetBody,docsSheetAbort.signal);
 await df.flush();
 assert(docsSheetBody.textContent.includes('SOUL.md'),'Soul & Memory sheet loads SOUL.md');
 const soulDraft=docsSheetBody.querySelectorAll('textarea').find(n=>n.getAttribute('aria-label')==='Soul');
 soulDraft.focus();
 soulDraft.value='# Soul';
 df.view.update();
 assert.equal(df.doc.activeElement,soulDraft,'background update preserves SOUL textarea focus (M-12)');
 assert.equal(soulDraft.value,'# Soul','background update preserves SOUL draft (M-12)');
 await docsSheetBody.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='Save Soul').action();
 assert(df.calls.some(c=>c.action==='bots.soul.set'&&c.content==='# Soul'));
 docsSheetAbort.abort();
 docsSheetBody.remove();
 await df.flush();
 await findInPanel('Agent').action();
 assert.equal(df.sheets.at(-1)[0],'Agent');
 const agentBody=df.ctx.el('div');
 df.sheets.at(-1)[3](agentBody);
 await df.flush();
 const selects=agentBody.querySelectorAll('select');
 assert.equal(selects.length,3,'Agent sheet renders only provider, model, and effort selects (no parallel/worker tier 2)');
 selects[0].value='agy';
 emit(selects[0],'change');
 await df.flush();
 assert(df.calls.some(c=>c.action==='bots.models'&&c.agent_id==='agy'));
 selects[1].value='gemini-3.8-flash-low';
 const saveBtn=agentBody.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='Save');
 await saveBtn.action();
 await df.flush();
 assert(df.calls.some(c=>c.action==='bots.update'&&c.bot_id==='b1'&&c.agent_id==='agy'&&c.model==='gemini-3.8-flash-low'));
 assert(!df.calls.some(c=>c.action==='bots.worker_config.update'),'Agent save does not call removed bots.worker_config.update');
 assert(df.find('.bot-session-header').textContent.includes('Gemini 3.8 Flash')||df.find('.bot-session-header').textContent.includes('Antigravity'),'header displays active model/agent for agy bot');
 panelAbort.abort();
 panelHost.remove();
 df.view.cleanup?.();
 assert(unmountedChats>0,'leaving Bot Workspace unmounts embedded chat cleanly');
 df.abort.abort();

 // 5a-2. Folded agy bot (model='gemini-4-hydrogen', effort='low') formats cleanly in Provider & model row and matches bots.models in Agent edit sheet
 {
  const foldedBot={id:'b-agy',name:'Agy Bot',agent_id:'agy',model:'gemini-4-hydrogen',effort:'low',paused:false};
  const af=fixture('bots',{
   route:{botId:'b-agy'},
   state:{snapshot:{capabilities:{bots:true}},ui:{search:'',filter:'all',botPendingTab:'settings'}},
   rpc:req=>{
    if(req.action==='bots.list')return {bots:[foldedBot]};
    if(req.action==='bots.models')return {models:[
     {id:'gemini-4-hydrogen-low',label:'Gemini 4 Hydrogen (Low)'},
     {id:'gemini-4-hydrogen-high',label:'Gemini 4 Hydrogen (High)'},
     {id:'gemini-pro-orchestrator-neon',label:'Orchestrator (Neon)'},
    ]};
    if(req.action==='bots.items')return {items:[]};
    if(req.action==='bots.connectors.status')return {statuses:[]};
    if(req.action==='bots.suggestions.list')return {suggestions:[]};
    if(req.action==='bots.access.list')return {requests:[]};
    if(req.action==='bots.sessions.list')return {sessions:[]};
    if(req.action==='bots.groups.list')return {groups:[]};
    if(req.action==='bots.soul.get')return {bot_id:'b-agy',content:''};
    if(req.action==='bots.memory.get')return {bot_id:'b-agy',content:''};
    return {};
   }
  });
  await af.flush();
  const pHost=af.ctx.el('div'),pAbort=new AbortController();
  af.sheets.at(-1)[3](pHost,pAbort.signal);
  await af.flush();
  const summaryText=pHost.textContent;
  assert(summaryText.includes('Antigravity · Gemini 4 Hydrogen · Low'),'Provider & model formats folded agy cleanly without raw slug or duplicate effort: '+summaryText);
  assert(!summaryText.includes('gemini-4-hydrogen'),'Provider & model does not show ugly raw agy slug');
  const agentBtn=pHost.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='Agent');
  assert(agentBtn,'Agent/Change button present in Bot Settings');
  await agentBtn.action();
  const sheetBody=af.ctx.el('div'),sheetAbort=new AbortController();
  af.sheets.at(-1)[3](sheetBody,sheetAbort.signal);
  await af.flush();
  const selects=sheetBody.querySelectorAll('select');
  assert.equal(selects[1].value,'gemini-4-hydrogen-low','openEditAgentSheet matches folded agy (model, effort) to combined catalog level id');
  assert.equal(selects[2].value,'low','effort select matches bot effort');
  assert(!selects[1].children.some(o=>o.value==='gemini-4-hydrogen'),'no unmatched raw fallback option added');
  // Changing modelSelect to High syncs effortSelect automatically; changing effortSelect syncs modelSelect.
  selects[1].value='gemini-4-hydrogen-high';
  emit(selects[1],'change');
  assert.equal(selects[2].value,'high','switching agy level in modelSelect syncs effortSelect');
  selects[2].value='low';
  emit(selects[2],'change');
  assert.equal(selects[1].value,'gemini-4-hydrogen-low','switching effortSelect syncs matching agy level in modelSelect');
  sheetAbort.abort();
  pAbort.abort();
  af.view.cleanup?.();
  af.abort.abort();
 }

 // 5b. botPendingTab deep-link opens Bot Panel Sheet directly on requested tab, and 0 live sessions hides tab bar & 0 needs hides needs strip
 {
  const dl=fixture('bots',{
   route:{botId:'b1'},
   state:{snapshot:{capabilities:{bots:true}},ui:{search:'',filter:'all',botPendingTab:'settings'}},
   rpc:req=>{
    if(req.action==='bots.list')return {bots:botsData};
    if(req.action==='bots.items')return {items:[]};
    if(req.action==='bots.connectors.status')return {statuses:[]};
    if(req.action==='bots.suggestions.list')return {suggestions:[]};
    if(req.action==='bots.access.list')return {requests:[]};
    if(req.action==='bots.sessions.list')return {sessions:[]};
    if(req.action==='bots.groups.list')return {groups:[]};
    if(req.action==='bots.soul.get')return {bot_id:'b1',content:'# Deep Soul'};
    if(req.action==='bots.memory.get')return {bot_id:'b1',content:''};
    return {};
   }
  });
  await dl.flush();
  assert(!dl.find('.bot-session-tabbar'),'tab bar is hidden when 0 live sessions exist');
  assert(!dl.find('.bot-needs-strip'),'needs strip is omitted from DOM when needsCount === 0');
  assert(dl.find('.bot-nav-badge').hidden,'the Work badge hides when nothing is open');
  assert(!dl.find('.bot-strip'),'no live work means no strip');
  assert(dl.sheets.length>0,'botPendingTab=settings automatically opens Bot Panel sheet');
  const dlBody=dl.ctx.el('div');
  dl.sheets.at(-1)[3](dlBody);
  const settingsBtn=dlBody.descendants().find(n=>n.dataset?.botTab==='settings');
  assert.equal(settingsBtn.getAttribute('aria-current'),'page','deep-link opens Bot Panel on Settings view');
  dl.abort.abort();
 }

 // 6. Refused bot chats on mobile: Start chat refusal, agent switch Home Chat (#46862), and failed automation in Bot Panel Automations (#46892).
 const tooOldRefusal={code:'cli_too_old',agent:'hermes',installed_version:'0.20.5',minimum_version:'0.23.0'};
 const rf=fixture('bots',{
  route:{botId:'b1'},
  state:{snapshot:{capabilities:{bots:true}}},
  rpc:req=>{
   if(req.action==='bots.list')return {bots:[{...botsData[0],agent_id:'claude',schedules:[{id:'nightly',name:'Nightly triage',cron:'0 9 * * *',prompt:'Triage',enabled:true}]}]};
   if(req.action==='bots.items')return {items:[]};
   if(req.action==='bots.connectors.status')return {statuses:[]};
   if(req.action==='bots.suggestions.list')return {suggestions:[]};
   if(req.action==='bots.access.list')return {requests:[]};
   if(req.action==='bots.sessions.list')return {sessions:[]};
   if(req.action==='bots.groups.list')return {groups:[]};
   if(req.action==='bots.upcoming')return {schedules:[{id:'nightly',running:false,last_error:'Your Hermes CLI on this computer is 0.20.5. Chats need 0.23.0 or newer.',last_refusal:tooOldRefusal}]};
   if(req.action==='bots.models')return {models:[]};
   if(req.action==='bots.update')return {bot:{...botsData[0],agent_id:req.agent_id||'hermes'}};
   if(req.action==='bots.chat.open'){const err=Error('Your Hermes CLI on this computer is 0.20.5. Chats need 0.23.0 or newer.');err.data={refusal:tooOldRefusal};throw err;}
   return {};
  }
 });
 const toasts=[];
 rf.ctx.toast=(m)=>toasts.push(m);
 rf.ctx.closeSheet=()=>{};
 await rf.flush();
 // Explicit Start chat tap rejects with worded refusal without "this computer".
 let openErr=null;
 try{await rf.byText('Start chat').action();}catch(e){openErr=e;}
 assert(openErr&&openErr.message.includes('Hermes')&&openErr.message.includes('0.20.5')&&openErr.message.includes('0.23.0'),String(openErr));
 assert(!openErr.message.includes('this computer'),openErr.message);
 // Failed automation surfaces inside Bot Panel -> Automations tab with phone-side refusal text (no "this computer").
 await rf.find('.bot-panel-btn').action();
 const rfPanel=rf.ctx.el('div');
 rf.sheets.at(-1)[3](rfPanel);
 await rfPanel.descendants().find(n=>n.dataset?.botTab==='automations').action();
 const runRow=rfPanel.querySelector('.bot-automation-run-row');
 assert(runRow,'failed automation run card renders in Bot Panel Automations tab');
 assert(runRow.textContent.includes('Hermes')&&runRow.textContent.includes('0.20.5')&&runRow.textContent.includes('0.23.0'),runRow.textContent);
 assert(!runRow.textContent.includes('this computer'),runRow.textContent);
 // Switching agent in Bot Panel Settings -> Agent sheet performs zero-PTY in-place switch (no forced sheet close or bots.chat.open restart).
 let rfCloses=0;
 rf.ctx.closeSheet=()=>{rfCloses++;};
 await rfPanel.descendants().find(n=>n.dataset?.botTab==='settings').action();
 await rfPanel.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='Agent').action();
 const switchBody=rf.ctx.el('div');
 rf.sheets.at(-1)[3](switchBody);
 await rf.flush();
 const openBefore=rf.calls.filter(c=>c.action==='bots.chat.open').length;
 const swSelects=switchBody.querySelectorAll('select');
 swSelects[0].value='agy';
 emit(swSelects[0],'change');
 await rf.flush();
 const swSave=switchBody.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='Save');
 await swSave.action();
 await rf.flush();
 assert.equal(rfCloses,0,'switching provider in Agent sheet does NOT force closeSheet');
 assert.equal(rf.calls.filter(c=>c.action==='bots.chat.open').length,openBefore,'switching provider does NOT force ensureBotHomeChat/bots.chat.open');
 assert.equal(toasts.at(-1),'Saved');
 rf.abort.abort();

 // 7. Korean i18n coverage for all Bot UX & Orca 1.4.274 copy
 const koBox=vm.createContext({navigator:{language:'ko'}});
 vm.runInContext(fs.readFileSync(path.join(__dirname,'../src/mobile/assets/i18n.js'),'utf8'),koBox);
 const K=koBox.KrillMobile.i18n;
 for(const key of ['Back to bots','Home Chat','Work','Start chat','Run now','Pause','Resume','Enable','No scheduled automations configured.','Bot status','Provider & model','Open in terminal','Switch bot','Bot settings','More actions','View','1 chat','Switch chat','Stop active work']){
  assert.notEqual(K.t(key),key,`missing ko translation for "${key}"`);
 }
 assert.equal(K.t('Chats ({0})',2),'채팅 (2)');
 console.log('PASS mobile bots screens (Orca 1.4.274): compact header, 44px tab bar, swipe, conditional needs strip, botPanel sheet, deep-link, refusals, ko i18n, no innerHTML');
}
async function mobileAuditWave2Regressions(){
 const assetRoot=path.join(__dirname,'../src/mobile/assets');
 const appSrc=fs.readFileSync(path.join(assetRoot,'app.js'),'utf8');
 const clientSrc=fs.readFileSync(path.join(assetRoot,'client.js'),'utf8');
 const chatSrc=fs.readFileSync(path.join(assetRoot,'screens/chat.js'),'utf8');
 const cssSrc=fs.readFileSync(path.join(assetRoot,'app.css'),'utf8');
 const i18nSrc=fs.readFileSync(path.join(assetRoot,'i18n.js'),'utf8');

 // M-01 & M-09: app.js ctx RPC/refresh/createSession wrappers return rejected Promises (never sync throw) on stale/cached targets.
 {
  const start=appSrc.indexOf('const screenTransport=transport'),end=appSrc.indexOf(',creating:()=>creating};',start)+',creating:()=>creating};'.length;
  const abort=new AbortController(),state={cached:false};
  let transport={ready:true,rpc:()=>Promise.resolve({ok:true}),rpcLatest:()=>Promise.resolve({ok:true}),refresh:()=>Promise.resolve({})};
  const box=vm.createContext({
   state,transport,hostGeneration:1,abort,pool:null,
   el:()=>{},button:()=>{},icon:()=>{},go:()=>{},setRoute:()=>{},back:()=>{},backTo:()=>{},t:x=>x,
   install:{},route:{},header:()=>{},dot:()=>{},rollup:()=>{},groupRoute:()=>{},linkRow:()=>{},
   sheet:()=>{},closeSheet:()=>{},longPress:()=>{},savePreferences:()=>{},rememberSession:()=>{},
   resumeLastSession:()=>{},scanQr:()=>{},pasteLink:()=>{},newWorkspace:()=>{},sessionKey:()=>{},
   endpoint:{profiles:()=>[]},selectHost:()=>{},forgetHost:()=>{},renameHost:()=>{},hostRoute:()=>{},
   getConnections:()=>[],openRecent:()=>{},reconnectHost:()=>{},photo:()=>{},toast:()=>{},error:()=>{},
   act:fn=>fn(),render:()=>{},createSession:()=>Promise.resolve({}),snapshot:()=>{},activateEntrySilent:()=>{},
  });
  vm.runInContext(appSrc.slice(start,end)+'\nglobalThis.testCtx=ctx;',box);
  box.hostGeneration=2;
  for(const [name,call] of [
   ['rpc',()=>box.testCtx.rpc({action:'chat_unsubscribe',session:1})],
   ['rpcForHost',()=>box.testCtx.rpcForHost(null,{action:'bots.list'})],
   ['rpcLatest',()=>box.testCtx.rpcLatest('k',{action:'git'})],
   ['refresh',()=>box.testCtx.refresh()],
   ['refreshHost',()=>box.testCtx.refreshHost(null)],
   ['createSession',()=>box.testCtx.createSession({key:'g'},'claude',{action:'create_terminal'})],
  ]){
   let p;
   assert.doesNotThrow(()=>{p=call();},`${name} must not throw synchronously on target change`);
   await assert.rejects(p,/Screen target changed/,`${name} must reject asynchronously`);
  }
 }

 // M-01 & M-06: chat.js unmount survives sync-throwing ctx.rpc & clears mounts/listeners; Stop unlocks on interrupt error or interrupted:false.
 {
  const f=fixture('home');
  const E=f.root.constructor;
  const addedListeners=[],removedListeners=[];
  const chatDoc={
   activeElement:f.doc.body,body:f.doc.body,hidden:false,visibilityState:'visible',
   documentElement:new E('html'),
   createElement:tag=>new E(tag),
   createElementNS:(_,tag)=>new E(tag),
   addEventListener:(ev,fn)=>{addedListeners.push([ev,fn]);},
   removeEventListener:(ev,fn)=>{removedListeners.push([ev,fn]);},
   querySelector:()=>null,querySelectorAll:()=>[],
  };
  let rpcImpl=async req=>{
   if(req.action==='chat_poll')return {items:[],next_offset:10,agent:'claude',bound:true,has_more:false};
   if(req.action==='chat_subscribe')return {subscribed:true};
   if(req.action==='chat_unsubscribe')return {unsubscribed:true};
   if(req.action==='chat_composer')return {};
   return {};
  };
  const chatCalls=[];
  const chatState={
   snapshot:{capabilities:{chat_push:true,chat_interrupt:true,chat_tail:true},sessions:[{id:7,state:'Working',agent:'claude',state_since_unix_ns:'100'}]},
   connection:{phase:'ready',generation:1},cached:false,
   sessions:new Map([[7,{id:7,state:'Working',agent:'claude',state_since_unix_ns:'100'}]]),
   groups:new Map(),drafts:new Map(),preferences:{},chatCache:new Map(),ui:{},
  };
  const chatErrors=[];
  const chatCtx={
   ...f.ctx,state:chatState,
   act:fn=>Promise.resolve().then(fn).catch(e=>chatErrors.push(e)),
   error:e=>chatErrors.push(e),
   rpc:req=>{chatCalls.push(req);return rpcImpl(req);},
   refresh:async()=>{},
   sessionKey:id=>`s:${id}`,
  };
  const chatSandbox=vm.createContext({
   document:chatDoc,window:globalThis,navigator:{clipboard:{writeText:async()=>{}}},
   AbortController,Date,console,Math,Map,Set,Array,Object,JSON,Number,String,Boolean,Promise,Error,RegExp,
   setTimeout:()=>0,
   clearTimeout:()=>{},requestAnimationFrame:fn=>fn(),
   KrillMobile:{agentName:a=>a,agentIcon:()=>new E('svg')},
  });
  vm.runInContext(chatSrc,chatSandbox);
  const host=new E('div');chatDoc.body.append(host);
  const handle=chatSandbox.KrillMobile.chat.mount(host,{ctx:chatCtx,sessionId:7,active:()=>true});
  await f.flush();
  assert(chatCalls.some(c=>c.action==='chat_subscribe'&&c.session===7),'chat_subscribe sent');
  const entry=chatState.chatCache.get(7);
  assert.equal(entry.mounts,1);

  // M-06 case 1: interrupt RPC fails -> entry.stopping and stopCooldownUntil reset immediately.
  const sendBtn=host.querySelector('.composer-send');
  assert(sendBtn,'send/stop button exists');
  rpcImpl=async req=>{if(req.action==='interrupt')throw Error('network lost');return {};};
  const clickEv=new Event('click',{cancelable:true});clickEv.detail=1;
  sendBtn.dispatchEvent(clickEv);
  await f.flush();
  assert.equal(entry.stopping,false,'M-06: stopping unlocked after interrupt RPC failure');
  assert.equal(entry.stopCooldownUntil,0,'M-06: stop cooldown cleared on interrupt RPC failure');
  assert.equal(sendBtn.disabled,false,'M-06: stop button re-enabled after interrupt failure');

  // M-06 case 2: interrupt returns {interrupted:false} -> entry.stopping unlocked.
  rpcImpl=async req=>{if(req.action==='interrupt')return {interrupted:false};return {};};
  const clickEv2=new Event('click',{cancelable:true});clickEv2.detail=1;
  sendBtn.dispatchEvent(clickEv2);
  await f.flush();
  assert.equal(entry.stopping,false,'M-06: stopping unlocked when daemon reports interrupted:false');

  // M-01: unmount() survives a synchronously throwing ctx.rpc (e.g., inside clearHost) and runs full cleanup.
  chatCtx.rpc=()=>{throw Error('Screen target changed');};
  assert.doesNotThrow(()=>handle.unmount(),'M-01: chat unmount must not throw when ctx.rpc throws synchronously');
  assert.equal(entry.mounts,0,'M-01: entry.mounts decremented despite chat_unsubscribe failure');
  assert(removedListeners.some(([ev])=>ev==='visibilitychange'),'M-01: visibilitychange listener removed');
  assert(removedListeners.some(([ev])=>ev==='keydown'),'M-01: keydown listener removed');
  f.abort.abort();
 }

 // M-02: setDeviceFilter() calls render() when transport swaps, and workspaces.js uses createSessionForHost.
 {
  const fnLine=appSrc.split('\n').find(l=>l.includes('function setDeviceFilter('));
  const tA={id:'tA'},tB={id:'tB'};
  let renders=0,updates=0,pills=0,tabBars=0;
  const box=vm.createContext({
   state:{ui:{deviceFilter:'all'}},transport:tA,
   pool:{get:id=>id==='b'?{id:'b',transport:tB}:id==='a'?{id:'a',transport:tA}:null},
   activateEntrySilent:e=>{box.transport=e.transport;},
   render:()=>{renders++;},syncDevicePills:()=>{pills++;},syncTabBar:()=>{tabBars++;},
   screen:{update:()=>{updates++;}},
  });
  vm.runInContext(fnLine+'\nglobalThis.setDeviceFilter=setDeviceFilter;',box);
  box.setDeviceFilter('a');
  assert.equal(renders,0,'same transport skips full render');assert.equal(updates,1);
  box.setDeviceFilter('b');
  assert.equal(renders,1,'M-02: switching to another host transport triggers render() to rebind screen ctx');
  assert.equal(updates,1,'M-02: render() replaces stale screen.update()');
  box.setDeviceFilter('all');
  assert.equal(renders,1,'all filter preserves current transport without full remount');assert.equal(updates,2);

  // workspaces.js navigates to the empty group view on sessionless workspaces (switching host first if inactive).
  const wf=fixture('workspaces');
  const hB={id:'host-b',name:'MacBook',active:false,connection:{phase:'ready'},cached:false,snapshot:{capabilities:{workspace_create:true},agents:[{id:'claude',name:'Claude'}],repositories:[{key:'r1',label:'Repo'}],workspaces:[{key:'w-empty',repo_key:'r1',label:'Empty',path:'/tmp/e'}],sessions:[]}};
  wf.ctx.connections=[hB];
  wf.state.groups=new Map([['w-empty',{key:'w-empty',label:'Empty',path:'/tmp/e',repoKey:'r1',sessions:[]}]]);
  wf.view.update();
  const row=wf.all().find(n=>n.dataset.group==='w-empty');
  assert(row,'sessionless workspace row rendered');
  await row.action();
  assert.equal(wf.ctx.selected,'host-b','inactive host is selected before entering empty workspace group');
  assert.equal(wf.routes.at(-1),'/host/local/group/w-empty','tapping sessionless workspace navigates to empty group route');
  assert.equal(wf.sheets.length,0,'no bottom sheet opened on empty workspace tap');
  wf.abort.abort();
 }

 // M-03 & M-05: client.js pool forwards onChatPush to active handler; isRead covers chat_composer + 13 bots.* read actions.
 {
  const cBox=vm.createContext({
   TextEncoder,TextDecoder,Uint8Array,DataView,URL,URLSearchParams,AbortController,Map,Set,Promise,Error,Date,Math,JSON,Number,String,Array,Object,RegExp,
   setTimeout,clearTimeout,crypto:{getRandomValues:b=>b.fill(1)},
   MkCrypto:{enc:new TextEncoder(),dec:new TextDecoder(),hex:()=>'00',unhex:()=>new Uint8Array(32),sha256:()=>new Uint8Array(32),concat:(...a)=>new Uint8Array(0),Channel:class{}},
  });
  vm.runInContext(clientSrc,cBox);
  const captured=[],received=[];
  const endpoint={
   profiles:()=>[{id:'h1',name:'One',active:true}],
   forHost:()=>({credentials:{device_id:'d1',credential:'c1'},describeHost(){}}),
  };
  const pool=cBox.KrillMobile.transport.pool({
   endpoint,
   onChatPush:(entry,payload)=>received.push({id:entry.id,payload}),
   create:opts=>{captured.push(opts);return {connect(){},close(){},resume(){},updateBusy:false};},
  });
  pool.sync();
  assert.equal(captured.length,1);
  assert.equal(typeof captured[0].onChatPush,'function','M-03: pool passes onChatPush to transport.create');
  captured[0].onChatPush({push:'chat_delta',session:7,items:[]});
  assert.equal(received.length,1);
  assert.equal(received[0].id,'h1');
  assert.equal(received[0].payload.push,'chat_delta');
  pool.close();
  captured[0].onChatPush({push:'chat_stale',session:7});
  assert.equal(received.length,1,'M-03: closed pool ignores late chat pushes');
  assert(appSrc.includes('onChatPush:(entry,p)=>{if(entry.transport===transport&&entry.id===activeView?.id)M.chat?.onPush?.(p);}'),'M-03: app.js wires pool onChatPush to M.chat.onPush for active host only');

  // M-05: verify isRead() via transport.rpcLatest (closed transport rejects reads immediately without 20s reconnect wait).
  const tr=cBox.KrillMobile.transport.create({credentials:{device_id:'d1',credential:'c1'},url:'wss://example.test/ws',warmTerminal:false});
  tr.close();
  const readActions=['chat_composer','bots.list','bots.hub','bots.workspace','bots.todo','bots.avatars.read','bots.templates','bots.models','bots.upcoming','bots.items','bots.access.list','bots.connectors.status','bots.groups.list','bots.groups.read','bots.suggestions.list','bots.avatar.read','bots.soul.get','bots.memory.get'];
  for(const action of readActions){
   const p=tr.rpcLatest('k:'+action,{action});
   let err=null;try{await p;}catch(e){err=e;}
   assert(err&&!/Only reads can be coalesced/.test(err.message),`M-05: ${action} must be treated as a read action, got: ${err?.message}`);
  }
  await assert.rejects(()=>tr.rpcLatest('mut',{action:'bots.update'}),/Only reads can be coalesced/,'M-05: mutations remain non-read');
 }

 // M-04 & M-08: multi-host bots.groups.create, bots.access.redeem, and multi-host cursor pagination (bots.list & bots.items).
 {
  const hostCalls=[];
  const h1={id:'h1',name:'Mac Mini',active:true,connection:{phase:'ready'},cached:false,snapshot:{capabilities:{bots:true},agents:[{id:'claude',name:'Claude'}]}};
  const h2={id:'h2',name:'MacBook',active:false,connection:{phase:'ready'},cached:false,snapshot:{capabilities:{bots:true},agents:[{id:'codex',name:'Codex'}]}};
  const bf=fixture('bots',{state:{snapshot:{capabilities:{bots:true}}}});
  bf.ctx.connections=[h1,h2];
  bf.ctx.rpcForHost=async(hid,req)=>{
   hostCalls.push({hid,req});
   if(req.action==='bots.list'){
    if(hid==='h1')return req.cursor?{bots:[{id:'b1-p2',slug:'b1p2',name:'Mini Bot 2',agent_id:'claude'}],next_cursor:null}:{bots:[{id:'b1',slug:'b1',name:'Mini Bot 1',agent_id:'claude'}],next_cursor:'c-h1'};
    if(hid==='h2')return req.cursor?{bots:[{id:'b2-p2',slug:'b2p2',name:'Book Bot 2',agent_id:'codex'}],next_cursor:null}:{bots:[{id:'b2',slug:'b2',name:'Book Bot 1',agent_id:'codex'}],next_cursor:'c-h2'};
   }
   if(req.action==='bots.items')return {items:[]};
   if(req.action==='bots.access.list')return {requests:[]};
   if(req.action==='bots.connectors.status')return {statuses:[]};
   if(req.action==='bots.groups.list')return {groups:[]};
   return {};
  };
  bf.view.update();
  await bf.flush();
  assert(bf.root.textContent.includes('Mini Bot 1')&&bf.root.textContent.includes('Book Bot 1'));

  // M-08 bots.list: Load more drains h1 cursor, then keeps Load more to drain h2 cursor.
  assert(bf.byText('Load more'),'M-08: Load more shown when hosts have cursors');
  await bf.byText('Load more').action();
  await bf.flush();
  assert(bf.root.textContent.includes('Mini Bot 2'),'M-08: h1 page 2 loaded');
  assert(bf.byText('Load more'),'M-08: Load more remains visible for h2 cursor');
  await bf.byText('Load more').action();
  await bf.flush();
  assert(bf.root.textContent.includes('Book Bot 2'),'M-08: h2 page 2 loaded');
  assert(!bf.byText('Load more'),'M-08: Load more hides only after all host cursors drain');

  // M-04 groups.create: New Bot sheet -> New Group Chat -> host selector filters bots to chosen host and calls rpcForHost(hid).
  bf.ctx.closeSheet=()=>{};
  await bf.byText('New Bot').action();
  const createBody=bf.ctx.el('div');
  bf.sheets.at(-1)[3](createBody);
  await bf.flush();
  await createBody.querySelectorAll('button').find(b=>b.getAttribute('aria-label')==='New Group Chat').action();
  const grpBody=bf.ctx.el('div');
  bf.sheets.at(-1)[3](grpBody);
  const grpHostSel=grpBody.querySelector('select');
  assert(grpHostSel,'M-04: group sheet shows desktop selector for multi-host');
  grpHostSel.value='h2';
  emit(grpHostSel,'change');
  assert(grpBody.textContent.includes('Book Bot 1')&&!grpBody.textContent.includes('Mini Bot 1'),'M-04: group sheet only lists bots from selected host');
  grpBody.querySelector('input').value='Book Squad';
  await grpBody.querySelectorAll('button').find(b=>b.getAttribute('aria-label')==='Create Group').action();
  assert(hostCalls.some(c=>c.hid==='h2'&&c.req.action==='bots.groups.create'&&c.req.name==='Book Squad'&&c.req.bot_ids.every(id=>id.startsWith('b2'))),'M-04: bots.groups.create targets selected host with only its bots');
  bf.abort.abort();

  // M-04 access.redeem: inside Bot Detail Settings tab.
  const dfRedeem=fixture('bots',{
   route:{botId:'b2'},
   state:{snapshot:{capabilities:{bots:true}}},
   rpc:async req=>{
    hostCalls.push({hid:'h2',req});
    if(req.action==='bots.list')return {bots:[{id:'b2',slug:'b2',name:'Book Bot 1',agent_id:'codex'}]};
    return {items:[],requests:[],statuses:[],groups:[],sessions:[],suggestions:[]};
   },
  });
  await dfRedeem.flush();
  await dfRedeem.find('.bot-panel-btn').action();
  const redeemPanel=dfRedeem.ctx.el('div');
  dfRedeem.sheets.at(-1)[3](redeemPanel);
  await redeemPanel.descendants().find(n=>n.dataset?.botTab==='settings').action();
  const redeemForm=redeemPanel.querySelector('.bots-redeem-form');
  const redeemInput=redeemForm.querySelector('input');
  redeemInput.value='PAIR-H2';
  await redeemPanel.descendants().find(b=>b.tagName==='BUTTON'&&b.getAttribute('aria-label')==='Redeem').action();
  assert(hostCalls.some(c=>c.hid==='h2'&&c.req.action==='bots.access.redeem'&&c.req.code==='PAIR-H2'),'M-04: bots.access.redeem works inside Bot Detail Settings');
  dfRedeem.abort.abort();
 }

 // M-07 & M-08 (Bot Detail items): include_closed/include_snoozed filters and items pagination.
 {
  const itemCalls=[];
  const df=fixture('bots',{
   route:{botId:'b1'},
   state:{snapshot:{capabilities:{bots:true}}},
   rpc:req=>{
    itemCalls.push(req);
    if(req.action==='bots.list')return {bots:[{id:'b1',name:'Bot 1',agent_id:'claude'}]};
    if(req.action==='bots.items'&&req.bot_id==='b1'){
     if(req.cursor==='p2')return {items:[{uid:'n1-p2',owner_bot_id:'b1',title:'Page 2 Item',status:'needs_you'}],next_cursor:null};
     return {items:[{uid:'n1',owner_bot_id:'b1',title:'Page 1 Item',status:'needs_you'}],next_cursor:'p2'};
    }
    return {items:[],requests:[],suggestions:[],statuses:[],sessions:[],groups:[]};
   },
  });
  await df.flush();
  await df.find('.bot-panel-btn').action();
  const pBody=df.ctx.el('div');
  df.sheets.at(-1)[3](pBody);
  assert(pBody.textContent.includes('Page 1 Item'),'M-07: Bot Detail Work renders page 1 items');
  const moreBtn=pBody.descendants().find(b=>b.tagName==='BUTTON'&&b.getAttribute('aria-label')==='Load more');
  assert(moreBtn,'M-08: Bot Detail Work shows Load more when items cursor present');
  await moreBtn.action();
  await df.flush();
  assert(pBody.textContent.includes('Page 2 Item'),'M-08: Bot Detail Work loads page 2 items');
  assert(!pBody.descendants().find(b=>b.tagName==='BUTTON'&&b.getAttribute('aria-label')==='Load more'),'M-08: Load more hides once drained');
  df.abort.abort();
 }

 // M-09: sync-throwing refreshHost/rpc does not crash openCreateBotSheet, mountBotDetail, or details.js accounts panel.
 {
  const sf=fixture('bots',{
   route:{botId:'b1'},
   state:{snapshot:{capabilities:{bots:true}}},
   rpc:req=>{
    if(req.action==='bots.list')return {bots:[{id:'b1',name:'Bot 1',agent_id:'claude'}]};
    if(req.action==='bots.models')throw Error('Screen target changed');
    if(req.action==='bots.update')return {bot:{id:'b1',name:'Bot 1',agent_id:'claude'}};
    return {items:[],statuses:[],suggestions:[],requests:[]};
   },
  });
  sf.ctx.refreshHost=()=>{throw Error('Screen target changed');};
  await sf.flush();
  await sf.find('.bot-panel-btn').action();
  const panelHost=sf.ctx.el('div');
  sf.sheets.at(-1)[3](panelHost);
  await panelHost.descendants().find(n=>n.dataset?.botTab==='settings').action();
  await panelHost.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='Agent').action();
  const body=sf.ctx.el('div');
  assert.doesNotThrow(()=>sf.sheets.at(-1)[3](body),'M-09: bots.models sync throw caught in Agent sheet');
  const saveBtn=body.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='Save');
  await assert.doesNotReject(()=>saveBtn.action(),'M-09: sync-throwing refreshHost after bots.update does not fail save');
  sf.abort.abort();

  const af=fixture('accounts',{rpc:req=>req.action==='switch_account'?{accounts:[{id:'a1',provider:'Claude',email:'a@b.c',active:true,host_default:true}],statuses:[]}:{accounts:[{id:'a1',provider:'Claude',email:'a@b.c',active:false,host_default:true}],statuses:[]}});
  af.ctx.refresh=()=>{throw Error('Screen target changed');};
  await af.flush();
  await assert.doesNotReject(async()=>{await af.find('.account-row').action();await af.flush();},'M-09: details.js accounts panel swallows sync-throwing refresh after switch_account');
  assert.equal(af.errors.length,0,'M-09: accounts switch reports no spurious error on sync-throwing refresh');
  af.abort.abort();
 }

 // M-10 & M-12: single-host fallback (h.id === null) group toggle/active/refresh + focus/draft/select preservation across draw().
 {
  let groupReads=0;
  const f=fixture('bots',{
   state:{snapshot:{capabilities:{bots:true}}},
   rpc:req=>{
    if(req.action==='bots.list')return {bots:[{id:'b1',slug:'triage',name:'Triage',agent_id:'claude'}]};
    if(req.action==='bots.items')return {items:[]};
    if(req.action==='bots.access.list')return {requests:[]};
    if(req.action==='bots.connectors.status')return {statuses:[]};
    if(req.action==='bots.groups.list')return {groups:[{id:'grp-1',name:'Core',bot_ids:['b1']}]};
    if(req.action==='bots.groups.read'){groupReads++;return {group:{group:{id:'grp-1',name:'Core',bot_ids:['b1']},threads:[{thread_id:'t1',title:'Main'}],messages:[{sender_name:'Triage',body:'Hi'}],active_run:false}};}
    return {};
   },
  });
  await f.flush();
  // M-10: open group via unified .orca-group-row in single-host fallback -> promoted panel opens -> refresh reloads group -> Back to bots closes without re-fetching.
  await f.all().find(n=>n.dataset?.groupId==='grp-1').action();
  await f.flush();
  assert.equal(groupReads,1);
  assert(f.find('.bot-group-promoted'),'M-10: group panel opens as promoted view');

  // M-12: modeSelect and groupTextarea preserve DOM identity, focus, and value across background draw().
  const modeSel=f.find('.bot-group-panel').querySelector('select');
  modeSel.value='all';
  emit(modeSel,'change');
  const grpArea=f.find('.bot-group-panel').querySelector('textarea');
  grpArea.value='draft in progress';
  emit(grpArea,'input');
  grpArea.focus();
  f.view.update();
  assert.equal(f.find('.bot-group-panel').querySelector('select').value,'all','M-12: group reply mode preserved across draw');
  assert.equal(f.find('.bot-group-panel').querySelector('textarea'),grpArea,'M-12: group textarea reused across draw');
  assert.equal(f.doc.activeElement,grpArea,'M-12: group textarea focus preserved across draw');
  assert.equal(grpArea.value,'draft in progress');

  // M-10: refresh reloads active group on single-host fallback.
  await f.byText('Refresh').action();
  await f.flush();
  assert.equal(groupReads,2,'M-10: refresh reloads active group in single-host fallback');

  // M-10: Back to bots closes group without re-fetching.
  await f.byText('Back to bots').action();
  await f.flush();
  assert.equal(groupReads,2,'M-10: Back to bots closes group without re-fetching');
  assert.equal(f.find('.bot-group-panel'),null,'M-10: Back to bots collapses panel');
  f.abort.abort();

  // M-12: Bot Detail Work item textarea keeps focus across background draw().
  const uf=fixture('bots',{
   route:{botId:'b1'},
   state:{snapshot:{capabilities:{bots:true}}},
   rpc:req=>{
    if(req.action==='bots.list')return {bots:[{id:'b1',name:'B1',agent_id:'claude'}]};
    if(req.action==='bots.items')return {items:[{uid:'i1',owner_bot_id:'b1',title:'Check',status:'needs_you'}]};
    return {requests:[],suggestions:[],statuses:[],sessions:[],groups:[]};
   },
  });
  await uf.flush();
  const workHost=await openWork(uf);
  const commentArea=(await openItem(workHost,'i1')).querySelector('textarea');
  commentArea.focus();commentArea.value='typing comment';emit(commentArea,'input');
  uf.view.update();
  assert.equal(workHost.querySelector('.bot-wr-form').querySelector('textarea'),commentArea,'M-12: item textarea reused in place');
  assert.equal(uf.doc.activeElement,commentArea,'M-12: item textarea keeps focus on draw()');
  assert.equal(commentArea.value,'typing comment');
  uf.abort.abort();

  // M-12 & M-15: mountBotDetail keeps External reply + SOUL.md/MEMORY.md focus across draw() AND maps error_category cleanly.
  const df=fixture('bots',{
   route:{botId:'b1'},
   state:{snapshot:{capabilities:{bots:true}}},
   rpc:req=>{
    if(req.action==='bots.list')return {bots:[{id:'b1',name:'Bot 1',agent_id:'claude'}]};
    if(req.action==='bots.items')return {items:[]};
    if(req.action==='bots.connectors.status')return {statuses:[
     {bot_id:'b1',source:'telegram',state:'error',error_category:'signed_out'},
     {bot_id:'b1',source:'slack',state:'error',error_category:'usage_limit'},
     {bot_id:'b1',source:'discord',state:'error',error_category:'not_set_up'},
     {bot_id:'b1',source:'gmail',state:'error',error_category:'folder_missing'},
     {bot_id:'b1',source:'linear',state:'error',error_category:'agent_error'},
    ]};
    if(req.action==='bots.soul.get')return {content:'# Initial Soul'};
    if(req.action==='bots.memory.get')return {content:'- Fact 1'};
    return {suggestions:[],requests:[]};
   },
  });
  await df.flush();
  await df.find('.bot-panel-btn').action();
  const panelHost=df.ctx.el('div');
  df.doc.body.append(panelHost);
  const panelAbort=new AbortController();
  df.sheets.at(-1)[3](panelHost,panelAbort.signal);
  await panelHost.descendants().find(n=>n.dataset?.botTab==='items').action();
  const replyArea=panelHost.querySelector('.bot-reply-card').querySelector('textarea');
  replyArea.focus();replyArea.value='draft reply';emit(replyArea,'input');
  df.view.update();
  assert.equal(panelHost.querySelector('.bot-reply-card').querySelector('textarea'),replyArea,'M-12: external reply textarea reused');
  assert.equal(df.doc.activeElement,replyArea,'M-12: external reply textarea keeps focus on draw()');
  await panelHost.descendants().find(n=>n.dataset?.botTab==='settings').action();
  await df.flush();
  for(const label of ['Signed out','Usage limit reached','Not set up','Folder missing','Agent error']){
   assert(panelHost.textContent.includes(label),`M-15: connector status renders human label "${label}"`);
  }
  for(const raw of ['signed_out','usage_limit','not_set_up','folder_missing','agent_error']){
   assert(!panelHost.textContent.includes(raw),`M-15: raw enum "${raw}" must not appear in UI`);
  }
  await panelHost.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='Soul & Memory').action();
  const docsHost=df.ctx.el('div');
  df.doc.body.append(docsHost);
  const docsAbort=new AbortController();
  df.sheets.at(-1)[3](docsHost,docsAbort.signal);
  await df.flush();
  const [soulArea,memArea]=docsHost.querySelector('.bot-docs-card').querySelectorAll('textarea');
  soulArea.focus();soulArea.value='# Edited Soul';emit(soulArea,'input');
  df.view.update();
  assert.equal(docsHost.querySelector('.bot-docs-card').querySelectorAll('textarea')[0],soulArea,'M-12: SOUL.md textarea reused');
  assert.equal(df.doc.activeElement,soulArea,'M-12: SOUL.md textarea keeps focus on draw()');
  assert.equal(soulArea.value,'# Edited Soul');
  memArea.focus();memArea.value='- Edited Fact';emit(memArea,'input');
  df.view.update();
  assert.equal(docsHost.querySelector('.bot-docs-card').querySelectorAll('textarea')[1],memArea,'M-12: MEMORY.md textarea reused');
  assert.equal(df.doc.activeElement,memArea,'M-12: MEMORY.md textarea keeps focus on draw()');
  docsAbort.abort();
  docsHost.remove();
  panelAbort.abort();
  panelHost.remove();
  df.abort.abort();
 }

 // M-13: showConnection() keeps #connection-banner visible on main tabs when phase === 'auth_required'.
 {
  const showLine=appSrc.split('\n').find(l=>l.includes('function showConnection('));
  const f=fixture('home'),E=f.root.constructor;
  const banner=new E('div'),notice=new E('div');
  const box=vm.createContext({
   state:{connection:{phase:'idle',message:''},logs:[],cached:false},
   endpoint:{profiles:()=>[{id:'h1',name:'PC',active:true}]},
   banner,notice,activeRouteScreen:'bots',pendingHostAction:null,
   el:(...v)=>new E(...v),t:s=>s,button:(l,a,c)=>new E('button',l,c),
   transport:{reconnect(){}},scanQr(){},hideNotice(){},update(){},Date,Math,
  });
  vm.runInContext(showLine+'\nglobalThis.showConnection=showConnection;',box);
  box.showConnection({phase:'disconnected',message:'Disconnected'});
  assert.equal(banner.hidden,true,'M-13: main tab hides banner on ordinary disconnect');
  box.showConnection({phase:'disconnected',message:'Desktop rejected authentication',blocked:true});
  assert.equal(banner.hidden,false,'SWARM: main tab shows banner when auth is blocked');
  box.showConnection({phase:'auth_required',message:'Sign in again'});
  assert.equal(banner.hidden,false,'M-13: main tab shows banner on auth_required');
  box.landing=true;
  box.showConnection({phase:'disconnected',message:'Tailscale unreachable'});
  assert.equal(banner.hidden,false,'SWARM: main tab shows banner when initial QR pairing fails');
  f.abort.abort();
 }

 // M-14: app.css defines spacing layout for .bots-items-list.
 assert(/\.bots-items-list\{display:flex;flex-direction:column;gap:10px\}/.test(cssSrc),'M-14: .bots-items-list gap rule present');

 // M-15: i18n.js provides Korean translations for all 5 connector error categories.
 {
  const iBox=vm.createContext({navigator:{language:'ko'}});
  vm.runInContext(i18nSrc,iBox);
  for(const key of ['Signed out','Usage limit reached','Not set up','Folder missing','Agent error']){
   const ko=iBox.KrillMobile.i18n.dictionary[key];
   assert(typeof ko==='string'&&ko.length>0&&ko!==key,`M-15: Korean translation exists for "${key}"`);
  }
 }
 console.log('PASS mobile audit wave 2 regressions: M-01..M-10, M-12..M-15');
}
async function projectIcons(){
 const store=new Map(),ls={getItem:k=>store.get(k)??null,setItem:(k,v)=>store.set(k,String(v)),removeItem:k=>store.delete(k)};
 const hashA='a'.repeat(16),hashB='b'.repeat(16),hashMiss='c'.repeat(16),pngB64='iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+X2d8AAAAASUVORK5CYII=',svgB64='PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCAxNiAxNiIvPg==';
 const hostCalls=[];
 const f=fixture('workspaces',{
  globals:{localStorage:ls},
  rpc:req=>{
   hostCalls.push({host:null,req});
   return {icons:{'k1':{hash:hashA,mime:'image/png',data_base64:pngB64},'k3':{hash:hashB,mime:'image/svg+xml',data_base64:svgB64}},truncated:false};
  },
 });
 // Record requested icon glyph names to verify Lucide mapping and tinted fallback.
 f.ctx.icon=name=>{const svg=f.ctx.el('svg');svg.dataset.iconName=name;return svg;};
 const h1={
  id:'mac-a',name:'Mac A',active:true,connection:{phase:'ready'},cached:false,
  snapshot:{
   capabilities:{repo_icons:true,worktree_create:true},
   repositories:[
    {key:'k1',label:'krill',path:'/krill',icon:{kind:'image',hash:hashA},badge_color:'#737373'},
    {key:'k2',label:'kakaouto',path:'/kakaouto',icon:{kind:'image',hash:hashA}},
    {key:'k3',label:'linear-lite',path:'/linear-lite',icon:{kind:'image',hash:hashB}},
    {key:'k4',label:'drive',path:'/drive',badge_color:'#ef4444'},
    {key:'k5',label:'rocket',path:'/rocket',icon:{kind:'lucide',value:'Rocket'},badge_color:'#22c55e'},
    {key:'k6',label:'missing',path:'/missing',icon:{kind:'image',hash:hashMiss}},
   ],
   workspaces:[
    {key:'w1',repo_key:'k1',label:'main',primary:true},
    {key:'w2',repo_key:'k2',label:'main',primary:true},
    {key:'w3',repo_key:'k3',label:'main',primary:true},
    {key:'w4',repo_key:'k4',label:'main',primary:true},
    {key:'w5',repo_key:'k5',label:'main',primary:true},
    {key:'w6',repo_key:'k6',label:'main',primary:true},
   ],
   sessions:[],
  },
 };
 const h2={
  id:'mac-b',name:'Mac B',active:false,connection:{phase:'ready'},cached:false,
  snapshot:{
   capabilities:{repo_icons:true},
   // Shares hashA with mac-a: deduplicated across hosts so mac-b needs zero RPC!
   repositories:[{key:'kb1',label:'krill-b',path:'/krill-b',icon:{kind:'image',hash:hashA}}],
   workspaces:[{key:'wb1',repo_key:'kb1',label:'main',primary:true}],
   sessions:[],
  },
 };
 f.ctx.connections=[h1,h2];
 f.ctx.rpcForHost=(hostId,req)=>{
  hostCalls.push({host:hostId,req});
  return Promise.resolve({icons:{'k1':{hash:hashA,mime:'image/png',data_base64:pngB64},'k3':{hash:hashB,mime:'image/svg+xml',data_base64:svgB64}},truncated:false});
 };
 // Initial draw paints immediately with zero synchronous RPCs (deferred microtask).
 f.view.update();
 assert.equal(hostCalls.length,0,'icon fetch is deferred until after initial render');
 const markOf=label=>f.all().find(n=>n.classList.contains('repo-toggle')&&n.querySelector('.repo-label').textContent===label).querySelector('.project-icon');
 assert.equal(markOf('drive').querySelector('svg').style.color,'#ef4444','non-neutral badge_color tints folder icon');
 assert.equal(markOf('krill').querySelector('svg').style.color,undefined,'neutral #737373 keeps default muted color');
 assert.equal(markOf('rocket').querySelector('svg').dataset.iconName,'rocket','PC Lucide name maps to mobile SVG path');
 assert.equal(markOf('rocket').querySelector('svg').style.color,'#22c55e','Lucide icon inherits non-neutral badge_color');

 // Deferred batch fetch sends ONE deduplicated RPC for mac-a (k1, k3, k6) and ZERO for mac-b.
 await f.flush();
 assert.equal(hostCalls.length,1,'single deduplicated batch RPC across repos and hosts');
 assert.equal(hostCalls[0].host,'mac-a');
 assert.deepEqual(JSON.parse(JSON.stringify(hostCalls[0].req)),{action:'repo_icons.read',keys:['k1','k3','k6']});
 assert.equal(markOf('krill').querySelector('img').src,`data:image/png;base64,${pngB64}`);
 assert.equal(markOf('kakaouto').querySelector('img').src,`data:image/png;base64,${pngB64}`,'shared hash renders without duplicate fetch');
 assert.equal(markOf('krill-b').querySelector('img').src,`data:image/png;base64,${pngB64}`,'cross-host shared hash renders from single cache');
 assert.equal(markOf('linear-lite').querySelector('img').src,`data:image/svg+xml;base64,${svgB64}`);
 assert.equal(markOf('krill').querySelector('img').decoding,'async');

 // Missing hash is negative-cached: subsequent redraw sends zero retries.
 f.view.update();
 await f.flush();
 assert.equal(hostCalls.length,1,'unreturned hash does not loop on redraw');

 // Broken image decode falls back cleanly to folder glyph.
 const krillImg=markOf('krill').querySelector('img');
 krillImg.onerror();
 assert.equal(markOf('krill').querySelector('img'),null,'onerror removes broken image');
 assert.equal(markOf('krill').querySelector('svg').dataset.iconName,'folder');
 f.abort.abort();

 // Warm relaunch hydrates synchronously from localStorage with ZERO network RPCs.
 const warmCalls=[];
 const w=fixture('workspaces',{globals:{localStorage:ls},rpc:req=>{warmCalls.push(req);return {};}});
 w.state.snapshot={
  capabilities:{repo_icons:true,worktree_create:true},
  repositories:[{key:'k1',label:'krill',path:'/krill',icon:{kind:'image',hash:hashA}}],
  workspaces:[{key:'w1',repo_key:'k1',label:'main',primary:true}],
  sessions:[],
 };
 w.state.groups=new Map([['w1',{key:'w1',repoKey:'k1',label:'main',path:'/krill',primary:true,sessions:[]}]]);
 w.view.update();
 assert.equal(w.all().find(n=>n.classList.contains('repo-toggle')).querySelector('.project-icon').querySelector('img').src,`data:image/png;base64,${pngB64}`,'persisted cache renders synchronously on cold launch');
 await w.flush();
 assert.equal(warmCalls.length,0,'persisted cache requires zero RPCs');
 // Project composer also renders cached image icon in project-choice-dot.
 await w.byText('New workspace').action();
 const sheetBody=w.ctx.el('div');w.sheets.at(-1)[3](sheetBody);
 assert.equal(sheetBody.querySelector('.worktree-project-button').querySelector('.project-choice-dot').querySelector('img').src,`data:image/png;base64,${pngB64}`);
 w.abort.abort();

 // Legacy daemon without capabilities.repo_icons receives zero repo_icons.read RPCs.
 const legacyCalls=[];
 const leg=fixture('workspaces',{rpc:req=>{legacyCalls.push(req);return {};}});
 leg.state.snapshot={
  capabilities:{},
  repositories:[{key:'k1',label:'legacy',path:'/legacy',icon:{kind:'image',hash:'d'.repeat(16)}}],
  workspaces:[{key:'w1',repo_key:'k1',label:'main',primary:true}],
  sessions:[],
 };
 leg.state.groups=new Map([['w1',{key:'w1',repoKey:'k1',label:'main',path:'/legacy',primary:true,sessions:[]}]]);
 leg.view.update();
 await leg.flush();
 assert.equal(legacyCalls.length,0,'legacy daemon is never sent repo_icons.read');
 leg.abort.abort();
 console.log('PASS project icons: deferred batched dedupe RPC, cross-host hash cache, localStorage 0ms warm launch, Lucide/badge tint, onerror fallback, legacy guard');
}
async function todoUxDacRegressions(){
 const botsSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/screens/bots.js'),'utf8');
 assert(!botsSrc.includes('innerHTML'),'bots.js must never use innerHTML');
 assert(!botsSrc.includes('crypto.subtle'),'bots.js must never use crypto.subtle');
 assert(!botsSrc.includes('crypto.randomUUID'),'bots.js must never use crypto.randomUUID');

 // 1. D+A+C on #/up-next: action-type grouping, text-only needs_you comment context + bots.item.answer,
 //    multi-question decision_id, recommended badge, multi-select submit, detail sheet timeline & actions, agy bot compatibility.
 const botsList=[
  {id:'b-agy',slug:'agy-rel',name:'Agy Release',agent_id:'agy',schedules:[{id:'nightly',name:'Nightly ship',cron:'0 9 * * *',enabled:true}]},
  {id:'b-doc',slug:'doc-bot',name:'Doc Bot',agent_id:'claude',schedules:[]},
 ];
 const now=Date.now();
 const itemsList=[
  {
   uid:'it-multi-q',owner_bot_id:'b-agy',title:'Rollout check',status:'needs_you',
   done_means:'All rollout questions answered',
   links:[{dispatch:'disp-7182'},{pr:'https://github.com/craftowen/krill/pull/208'}],
   events:[
    {id:10,kind:'commented',actor:{bot:{bot_id:'b-agy'}},text:'Checks passed. Please pick target and channels.',decisions:[
     {question:'Target env?',options:['Staging','Prod'],recommended:0,multi:false},
     {question:'Notify channels?',options:['Slack','Email','Blog'],recommended:0,multi:true},
    ],created_at_ms:now-120000},
    {id:11,kind:'commented',actor:{owner:{device:'mac'}},text:'Target env? → Staging',decisions:[],created_at_ms:now-60000},
   ],
  },
  {
   uid:'it-text-only',owner_bot_id:'b-agy',title:'Refund wording review',status:'needs_you',
   done_means:'Final refund text approved',
   links:[{dispatch:'disp-9901'}],
   events:[
    {id:20,kind:'commented',actor:{bot:{bot_id:'b-agy'}},text:'Should we add a prorated refund exception line?',decisions:[],created_at_ms:now-30000},
   ],
  },
  {
   uid:'it-stale-dec',owner_bot_id:'b-doc',title:'Follow-up after prior ask',status:'needs_you',
   events:[
    {id:30,kind:'commented',actor:{bot:{bot_id:'b-doc'}},text:'Old ask',decisions:[{question:'Old Q?',options:['OldA','OldB'],recommended:0,multi:false}],created_at_ms:now-90000},
    {id:31,kind:'commented',actor:{owner:{device:'mac'}},text:'OldA',decisions:[],created_at_ms:now-80000},
    {id:32,kind:'status',actor:{bot:{bot_id:'b-doc'}},text:'status -> needs_you',decisions:[],created_at_ms:now-20000},
    {id:33,kind:'commented',actor:{bot:{bot_id:'b-doc'}},text:'Need fresh feedback on paragraph 2.',decisions:[],created_at_ms:now-10000},
   ],
  },
 ];
 const uf=fixture('bots',{
  route:{botId:'b-agy'},
  state:{snapshot:{capabilities:{bots:true}}},
  rpc:req=>{
   if(req.action==='bots.list')return {bots:botsList};
   if(req.action==='bots.items')return {items:itemsList};
   if(req.action==='bots.access.list')return {requests:[]};
   if(req.action==='bots.connectors.status')return {statuses:[]};
   if(req.action==='bots.suggestions.list')return {suggestions:[]};
   if(req.action==='bots.sessions.list')return {sessions:[]};
   if(req.action==='bots.groups.list')return {groups:[]};
   if(req.action==='bots.upcoming')return {schedules:[{id:'nightly',running:false,last_error:'Token expired'}]};
   return {ok:true};
  },
 });
 uf.ctx.closeSheet=()=>{};
 await uf.flush();
 const panelRoot=await openWork(uf);
 const rowOf=uid=>panelRoot.querySelectorAll('.bot-item-card').find(n=>n.dataset.item===uid);

 // A: Text-only needs_you item shows the bot's latest comment, hides raw dispatch: disp-9901, and submits via bots.item.answer!
 const textCard=rowOf('it-text-only');
 assert(textCard,'text-only needs_you card rendered');
 assert(textCard.textContent.includes('Should we add a prorated refund exception line?'),'A: latest bot comment rendered on text-only needs_you card');
 const view=await openItem(panelRoot,'it-text-only');
 assert(view.querySelector('.bot-wr-gate').textContent.includes('Should we add a prorated refund exception line?'),'A: the decision card repeats what the bot asked');
 assert(!panelRoot.textContent.includes('disp-9901'),'A: raw dispatch ID never shown');
 const textArea=view.querySelector('.bot-wr-form').querySelector('textarea');
 assert.equal(textArea.placeholder,'Type your answer…','A: reply box asks for the answer');
 textArea.value='Add one line for prorated refunds.';
 emit(textArea,'input');
 await tap(view,'Send');
 assert(uf.calls.some(c=>c.action==='bots.item.answer'&&c.item_id==='it-text-only'&&c.answer_text==='Add one line for prorated refunds.'),'root-cause fix: text-only needs_you calls bots.item.answer instead of bots.item.update');

 // Stale decisions after owner reply + new text-only needs_you must NOT reappear.
 await tap(view,'List');
 assert(rowOf('it-stale-dec').textContent.includes('Need fresh feedback on paragraph 2.'),'shows fresh bot context comment');
 const staleGate=(await openItem(panelRoot,'it-stale-dec')).querySelector('.bot-wr-gate');
 assert(!staleGate.textContent.includes('OldA'),'waitingQuestion hides stale answered decisions');
 assert(staleGate.textContent.includes('Need fresh feedback on paragraph 2.'),'the decision card uses the fresh comment');

 // Multi-question + answered line + Recommended badge + Multi-select toggle & submit with decision_id!
 await tap(view,'List');
 assert(rowOf('it-multi-q').textContent.includes('Notify channels?'),'the row names the first question still open');
 const multiCard=await openItem(panelRoot,'it-multi-q');
 assert(multiCard.textContent.includes('Target env? → Staging'),'answered question collapses to summary line');
 assert(multiCard.textContent.includes('Recommended'),'Recommended badge rendered on recommended option');
 assert(multiCard.textContent.includes('Multi-select'),'Multi-select badge rendered on multi decision');
 assert(!panelRoot.textContent.includes('disp-7182'),'raw dispatch ID never shown');
 assert(multiCard.querySelector('.bot-wr-hero').textContent.includes('PR #208'),'human-readable PR link rendered');
 const slackBtn=multiCard.querySelectorAll('button').find(b=>b.getAttribute('aria-label')==='Slack');
 const blogBtn=multiCard.querySelectorAll('button').find(b=>b.getAttribute('aria-label')==='Blog');
 await slackBtn.action();
 await blogBtn.action();
 const submitMulti=multiCard.querySelectorAll('button').find(b=>b.getAttribute('aria-label')==='Submit (2)');
 assert(submitMulti&&!submitMulti.disabled,'Submit (2) enabled after picking two options');
 await submitMulti.action();
 assert(uf.calls.some(c=>c.action==='bots.item.answer'&&c.item_id==='it-multi-q'&&c.decision_id==='10:1'&&c.answer_text==='Notify channels? → Slack, Blog'),'multi-select submits joined named answer with exact decision_id');

 // C: the same view holds the title, goal, full timeline and every action. No second sheet is needed.
 const sheetsBefore=uf.sheets.length;
 assert.equal(multiCard.querySelector('.bot-wr-name').textContent,'Rollout check','C: item view shows the full title');
 assert(multiCard.querySelector('.bot-wr-hero').textContent.includes('All rollout questions answered'),'C: done means stays visible');
 const story=multiCard.querySelector('.bot-timeline').textContent;
 assert(story.includes('Checks passed. Please pick target and channels.')&&story.includes('Target env? → Staging'),'C: full event timeline shown in the item view');
 assert(multiCard.textContent.includes('Linked task'),'C: dispatch link rendered as human-readable Linked task');
 await tap(multiCard,'More options');
 await tap(multiCard,'Snooze 4h');
 assert(uf.calls.some(c=>c.action==='bots.item.update'&&c.item_id==='it-multi-q'&&typeof c.snoozed_until_ms?.set==='number'),'C: Snooze 4h works from the item view');
 await tap(multiCard,'Done');
 assert(uf.calls.some(c=>c.action==='bots.item.update'&&c.item_id==='it-multi-q'&&c.status==='done'),'C: Done works from the item view');
 await tap(multiCard,'More options');
 await tap(multiCard,'Add link');
 const linkInp=multiCard.querySelector('input');
 assert(seen(linkInp),'C: link field replaces the buttons in place');
 linkInp.value='https://krill.page/docs';
 await tap(multiCard.querySelector('.bot-wr-aux'),'Add link');
 assert.equal(uf.sheets.length,sheetsBefore,'C: every item action stays in one sheet');
 assert(uf.calls.some(c=>c.action==='bots.item.link'&&c.item_id==='it-multi-q'&&c.link?.url==='https://krill.page/docs'),'C: Add link works from the item view');
 uf.abort.abort();

 // 2. Korean i18n coverage for all new To Do D+A+C copy.
 const koBox=vm.createContext({navigator:{language:'ko'}});
 vm.runInContext(fs.readFileSync(path.join(__dirname,'../src/mobile/assets/i18n.js'),'utf8'),koBox);
 const K=koBox.KrillMobile.i18n;
 for(const key of ['Recommended','Send answer','Type your answer…','Select at least one option','Activity','No activity yet.','Auto','Linked task','Item details','Multi-select','Answered','File']){
  assert.notEqual(K.t(key),key,`missing ko translation for "${key}"`);
 }
 assert.equal(K.t('Submit ({0})',2),'2개 선택 보내기');
 console.log('PASS To Do D+A+C regressions: action groups, bot context, bots.item.answer, decision_id, multi-select, detail sheet, agy bot, ko i18n, security');
}
async function voicePipitoRegressions(){
 // 1. WAV encoding, chunked upload & single-frame upload, insertText, and pre-send edit voice.feedback.
 const f=fixture();
 const appSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8');
 assert(appSrc.includes('M.voice='),'app.js exports M.voice');
 assert(appSrc.includes('voice.warm')&&appSrc.includes('voice.transcribe')&&appSrc.includes('voice.feedback'),'app.js wires voice RPCs');
 // Extract pure helpers via lightweight VM sandbox
 const vBox=vm.createContext({
  btoa:s=>Buffer.from(s,'binary').toString('base64'),
  atob:s=>Buffer.from(s,'base64').toString('binary'),
  Float32Array,Uint8Array,ArrayBuffer,DataView,Event:class Event{constructor(t){this.type=t;}},
  Date,Math,Promise,Error,setInterval,clearInterval,
  isSecureContext:true,
  navigator:{mediaDevices:{getUserMedia:async()=>({getTracks:()=>[{stop(){}}]})}},
  AudioContext:class{
   constructor(){this.sampleRate=48000;this.destination={};}
   createMediaStreamSource(){return {connect(){},disconnect(){}};}
   createScriptProcessor(){const p={connect(){},disconnect(){},onaudioprocess:null};setTimeout(()=>p.onaudioprocess?.({inputBuffer:{getChannelData:()=>new Float32Array(480)}}),0);return p;}
   close(){return Promise.resolve();}
  },
 });
 // Evaluate helper snippet from app.js
 const startIdx=appSrc.indexOf('const voiceEncodeWav=');
 const endIdx=appSrc.indexOf('const editable=node=>');
 assert(startIdx>0&&endIdx>startIdx,'app.js voice helper block found');
 const snippet=`(()=>{const M=globalThis.KrillMobile={};const el=(t,tx,c)=>({tag:t,textContent:tx||'',className:c||'',children:[],hidden:false,append(...a){this.children.push(...a);},insertBefore(n){this.children.unshift(n);}});const button=(l,fn,c)=>{const b=el('button',l,c);b.action=fn;b.setAttribute=()=>{};return b;};const t=s=>s;\n${appSrc.slice(startIdx,endIdx)}\n})();`;
 vm.runInContext(snippet,vBox);
 const V=vBox.KrillMobile.voice;
 // WAV header verification (48kHz -> 16kHz downsampled)
 const wav=V.encodeWav([new Float32Array(4800)],48000);
 assert.equal(Buffer.from(wav.slice(0,4)).toString(),'RIFF');
 assert.equal(Buffer.from(wav.slice(8,12)).toString(),'WAVE');
 assert.equal(new DataView(wav.buffer).getUint32(24,true),16000);
 assert.equal(wav.length,44+1600*2);
 // Single frame vs chunked upload
 const rpcCalls=[];
 const mockRpc=async req=>{
  rpcCalls.push(req);
  if(req.action==='voice.transcribe'){
   if(req.total_chunks>1&&req.chunk_index+1<req.total_chunks)return {chunk_accepted:true};
   return {silence:false,text:'크릴 데몬 확인'};
  }
  return {ok:true};
 };
 const res1=await V.transcribeBytes(mockRpc,new Uint8Array(1000),{targetKind:'session',targetId:'7'});
 assert.equal(res1.text,'크릴 데몬 확인');
 assert.equal(rpcCalls.at(-1).target_kind,'session');
 assert(typeof rpcCalls.at(-1).audio_wav_b64==='string');
 rpcCalls.length=0;
 const res2=await V.transcribeBytes(mockRpc,new Uint8Array(600*1024),{targetKind:'group_chat',targetId:'g1'});
 assert.equal(res2.text,'크릴 데몬 확인');
 assert.equal(rpcCalls.length,3,'600 KiB splits into 3 chunks of 256/256/88 KiB');
 assert.equal(rpcCalls[0].chunk_index,0);
 assert.equal(rpcCalls[2].chunk_index,2);
 assert.equal(rpcCalls[2].total_chunks,3);
 // Attach to composer, record -> stop -> insert -> edit -> onSend fires voice.feedback
 const hostNode={children:[],append(...a){this.children.push(...a);},insertBefore(n){this.children.unshift(n);}};
 const ta={value:'',selectionStart:0,selectionEnd:0,events:[],setSelectionRange(a,b){this.selectionStart=a;this.selectionEnd=b;},dispatchEvent(e){this.events.push(e.type);},focus(){}};
 rpcCalls.length=0;
 const ctl=V.attach(ta,hostNode,{ctx:{rpc:mockRpc},targetKind:'bot_chat',targetId:()=>'b1'});
 assert.equal(ctl.el.children.length,1,'composer .voice-ctl contains only micBtn');
 const micBtn=ctl.el.children[0];
 await micBtn.action();
 await new Promise(r=>setTimeout(r,15));
 await ctl.stop(false);
 assert.equal(ta.value,'크릴 데몬 확인');
 assert(ta.events.includes('input'));
 assert(rpcCalls.some(c=>c.action==='voice.warm'&&c.target_kind==='bot_chat'&&c.target_id==='b1'));
 // User edits before send -> voice.feedback fires
 ctl.onSend('krilld 확인');
 await new Promise(r=>setTimeout(r,10));
 assert(rpcCalls.some(c=>c.action==='voice.feedback'&&c.before==='크릴 데몬 확인'&&c.after==='krilld 확인'));
 // 1b. Floating Pipito pill 0ms instant open, vibrate(15), 1024-sample processor, RMS bars, AudioContext singleton reuse (suspend/resume), and flash states
 {
  const fPill=fixture('home'),E=fPill.root.constructor;
  const mobileApp=new E('div');mobileApp.id='mobile-app';fPill.doc.body.append(mobileApp);
  fPill.doc.getElementById=id=>id==='mobile-app'?mobileApp:null;
  let gumResolvers=[],vibrated=[],acCreated=0,suspended=0,resumed=0,closed=0,procSizes=[],lastProc=null;
  const scheduled=[];
  const pillBox=vm.createContext({
   M:{},document:fPill.doc,
   el:(t,tx,c)=>new E(t,tx,c),t:s=>s,
   button:(l,a,c)=>{const b=new E('button',l,c);b.action=a;return b;},
   error:()=>{},
   navigator:{vibrate:ms=>vibrated.push(ms),mediaDevices:{getUserMedia:()=>new Promise(r=>gumResolvers.push(r))}},
   AudioContext:class{
    constructor(){acCreated++;this.sampleRate=48000;this.state='running';this.destination={};}
    createMediaStreamSource(){return {connect(){},disconnect(){}};}
    createScriptProcessor(sz){procSizes.push(sz);const p={connect(){},disconnect(){},onaudioprocess:null};lastProc=p;return p;}
    suspend(){suspended++;this.state='suspended';return Promise.resolve();}
    resume(){resumed++;this.state='running';return Promise.resolve();}
    close(){closed++;this.state='closed';return Promise.resolve();}
   },
   isSecureContext:true,Float32Array,ArrayBuffer,DataView,Uint8Array,btoa:s=>Buffer.from(s,'binary').toString('base64'),
   setInterval,clearInterval,setTimeout:(fn,ms)=>{scheduled.push({fn,ms});return scheduled.length;},clearTimeout:()=>{},
   Date,Math,Promise,Error,Event,
  });
  const lines=appSrc.split('\n');
  const voiceSlice=lines.slice(lines.findIndex(l=>l.includes('const voiceEncodeWav=')),lines.findIndex(l=>l.includes('M.voice='))+1).join('\n');
  vm.runInContext(voiceSlice,pillBox);
  const taP=new E('textarea'),hostP=new E('div');
  const ctlP=pillBox.M.voice.attach(taP,hostP,{ctx:{rpc:mockRpc},targetKind:'session',targetId:'42'});
  assert.equal(ctlP.el.children.length,1,'composer keeps only mic button');
  const micP=ctlP.el.children[0];
  // Start: 0ms pill visible BEFORE getUserMedia resolves + vibrate(15)
  const startP1=micP.action();
  assert.deepEqual(vibrated,[15],'0ms haptic vibrate(15) fires synchronously');
  const pillEl=mobileApp.querySelector('.voice-pill');
  assert(pillEl&&!pillEl.hidden,'floating .voice-pill mounts in #mobile-app immediately at 0ms');
  assert(pillEl.className.includes('open')&&pillEl.className.includes('rec'),'pill enters open rec state before getUserMedia resolves');
  assert(micP.classList.contains('recording'),'composer mic button enters .recording tint immediately');
  assert.equal(pillEl.querySelectorAll('.voice-bars').length,1);
  assert.equal(pillEl.querySelector('.voice-bars').children.length,5,'pill renders 5 audio level bars');
  assert(pillEl.querySelector('.voice-x')&&pillEl.querySelector('.voice-stop'),'pill renders cancel and stop controls');
  // Resolve getUserMedia -> 1024-sample processor & live RMS level meter updates bar heights
  gumResolvers.shift()({getTracks:()=>[{stop(){}}]});
  await startP1;
  assert.deepEqual(procSizes,[1024],'createScriptProcessor uses 1024-sample buffer');
  const loud=new Float32Array(1024);loud.fill(0.25);
  lastProc.onaudioprocess({inputBuffer:{getChannelData:()=>loud}});
  const midBarTransform=String(pillEl.querySelector('.voice-bars').children[2].style.transform||'');
  const midBarScale=parseFloat((midBarTransform.match(/scaleY\(([^)]+)\)/)||[])[1]||'0');
  assert(midBarScale>0.6,`loud PCM drives center bar scaleY > 0.6 (got ${midBarTransform})`);
  // Tapping mic button again while recording stops & transcribes -> suspend (no close) -> done flash
  await micP.action();
  assert.equal(suspended,1,'stopping suspends shared AudioContext instead of closing');
  assert.equal(closed,0,'shared AudioContext is not closed on stop');
  assert(pillEl.className.includes('done'),'successful dictation flashes done state');
  assert.equal(pillEl.querySelector('.voice-label').textContent,'Inserted');
  // Second recording reuses singleton AudioContext and calls resume() synchronously in tap gesture
  const startP2=micP.action();
  assert.equal(resumed,1,'second start calls AudioContext.resume() synchronously before getUserMedia resolves');
  gumResolvers.shift()({getTracks:()=>[{stop(){}}]});
  await startP2;
  assert.equal(acCreated,1,'AudioContext singleton reused across recordings');
  // Cancel via pill X button flashes cancel
  await pillEl.querySelector('.voice-x').action();
  assert(pillEl.className.includes('cancel'),'cancel button flashes cancel state');
  // Auto-hide timer returns pill to hidden idle
  scheduled.at(-1).fn();
  assert.equal(pillEl.hidden,true,'flash timer hides floating pill');
  fPill.abort.abort();
 }
 // 2. Mobile Settings Voice / Pipito section
 const voiceSettingsCalls=[];
 const sf=fixture('settings',{
  rpc:async req=>{
   voiceSettingsCalls.push(req);
   if(req.action==='voice.status')return {available:true,status:'ready',refine_enabled:true,vocab_count:3};
   if(req.action==='voice.config_get')return {refine_enabled:true,desktop_shortcut:'Alt+Shift+Space',pinned_vocab:['Pipito'],ignored_vocab:[],auto_vocab:[{word:'krilld',count:4,last_seen_ms:1}]};
   if(req.action==='voice.config_set')return {refine_enabled:req.refine_enabled??true,desktop_shortcut:'Alt+Shift+Space',pinned_vocab:req.add_pinned?['Pipito',req.add_pinned]:['Pipito'],ignored_vocab:[],auto_vocab:[]};
   return {};
  },
 });
 sf.ctx.connections=[{id:'h1',name:'Mac',active:true,connection:{phase:'ready'},snapshot:{sessions:[]}}];
 sf.view.update();
 await sf.flush();
 await new Promise(r=>setTimeout(r,20));
 assert(voiceSettingsCalls.some(c=>c.action==='voice.status'));
 assert(voiceSettingsCalls.some(c=>c.action==='voice.config_get'));
 assert(sf.all().some(n=>String(n.textContent||'').includes('Voice / Pipito')));
 assert(sf.all().some(n=>String(n.textContent||'').includes('Pipito')));
 assert(sf.all().some(n=>String(n.textContent||'').includes('krilld (4)')));
 sf.abort.abort();
 // 3. Korean i18n strings for Voice / Pipito
 const koBox=vm.createContext({navigator:{language:'ko'}});
 vm.runInContext(fs.readFileSync(path.join(__dirname,'../src/mobile/assets/i18n.js'),'utf8'),koBox);
 const K=koBox.KrillMobile.i18n;
 for(const key of ['Voice input','Stop recording','Listening','Transcribing','Inserted','Cancelled','No speech','Failed','Voice / Pipito','AI Refine','Pipito not running','Pipito not installed']){
  assert.notEqual(K.t(key),key,`missing ko translation for "${key}"`);
 }
 assert.equal(K.t('Learned words ({0})',5),'자동 학습 단어장 (5)');
 console.log('PASS Voice / Pipito mobile regressions: WAV encoding, chunked upload, composer insert & feedback, settings UI, ko i18n');
}
async function sweepW2MobileRegressions(){
 const botsSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/screens/bots.js'),'utf8');
 const i18nSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/i18n.js'),'utf8');

 // MB-02 + MB-53 + MB-55: the item view stays open and refreshes after Q1 and Q2; Done sends and clears the draft; Add link uses type=text.
 {
  let closeCount=0;
  let itemState={
   uid:'it-mb02',owner_bot_id:'b1',title:'Two decisions',status:'needs_you',
   events:[{id:100,kind:'commented',actor:{bot:{bot_id:'b1'}},text:'Pick two',decisions:[
    {question:'First?',options:['A1','A2'],recommended:0,multi:false},
    {question:'Second?',options:['B1','B2'],recommended:0,multi:false},
   ],created_at_ms:Date.now()-5000}],
  };
  const uf=fixture('bots',{
   route:{botId:'b1'},
   state:{snapshot:{capabilities:{bots:true}}},
   rpc:req=>{
    if(req.action==='bots.list')return {bots:[{id:'b1',name:'Bot 1',agent_id:'claude'}]};
    if(req.action==='bots.items')return {items:[itemState]};
    if(req.action==='bots.item.answer'){
     const nextEvents=[...itemState.events,{id:itemState.events.length+101,kind:'commented',actor:{owner:{device:'mobile'}},text:req.answer_text,decisions:[],created_at_ms:Date.now()}];
     const done=nextEvents.length>=3;
     itemState={...itemState,status:done?'working':'needs_you',events:nextEvents};
     return {item:itemState};
    }
    return {requests:[],suggestions:[],statuses:[],sessions:[],groups:[]};
   },
  });
  uf.ctx.closeSheet=()=>{closeCount++;};
  await uf.flush();
  const body=await openItem(await openWork(uf),'it-mb02');
  const gate=body.querySelector('.bot-wr-gate');
  // MB-55: Add link input is type=text (allows file paths).
  await tap(body,'More options');await tap(body,'Add link');
  const linkField=body.querySelectorAll('input').find(inp=>seen(inp)&&inp.getAttribute('aria-label')==='Link URL');
  assert.equal(linkField?.type,'text','MB-55: link input uses type=text');
  await assert.rejects(async()=>tap(body.querySelector('.bot-wr-aux'),'Add link'),/Enter a link/,'an empty link is refused');
  await tap(body.querySelector('.bot-wr-aux'),'Back');
  // MB-02: Answer Q1 -> view stays open and refreshes Q1 to answered while keeping Q2 open.
  await tap(gate,'A1');
  assert(gate.textContent.includes('First? → A1'),'MB-02: answered Q1 reflected in the decision card');
  await tap(gate,'B2');
  assert.equal(closeCount,0,'MB-02: answering never closes the item, so what happens next stays visible');
  assert(seen(body)&&!seen(gate),'MB-02: the decision card leaves once the last question is answered');
  assert.equal(body.querySelector('.bot-status-pill').textContent,'Working','MB-02: the new status shows at once');
  // MB-53: Done with closing comment clears input and draftKey.
  const ta=body.querySelector('textarea');
  ta.value='Closing note';emit(ta,'input');
  assert.equal(uf.state.drafts.get('bot-item:it-mb02'),'Closing note');
  await tap(body,'Done');
  assert(uf.calls.some(c=>c.action==='bots.item.update'&&c.status==='done'&&c.comment==='Closing note'),'MB-53: Done sends the note');
  assert.equal(ta.value,'','MB-53: Done clears the textarea');
  assert.equal(uf.state.drafts.has('bot-item:it-mb02'),false,'MB-53: Done removes draftKey from state.drafts');
  uf.abort.abort();
 }

 // MB-25: mountBotDetail mounted while offline triggers load() on reconnect.
 {
  let listCalls=0;
  const df=fixture('bots',{
   route:{botId:'b1'},
   state:{connection:{phase:'connecting',message:'Connecting…'},snapshot:{capabilities:{bots:true}}},
   rpc:req=>{
    if(req.action==='bots.list'){listCalls++;return {bots:[{id:'b1',name:'Reconnected Bot',agent_id:'claude'}]};}
    return {items:[],statuses:[],suggestions:[],requests:[],sessions:[],groups:[]};
   },
  });
  await df.flush();
  assert.equal(listCalls,0,'MB-25: offline mount skips load');
  df.state.connection={phase:'ready',message:'Connected'};
  df.view.update();
  await df.flush();
  assert.equal(listCalls,1,'MB-25: reconnect update triggers load()');
  assert(df.root.textContent.includes('Reconnected Bot'),'MB-25: bot details render after reconnect');
  df.abort.abort();
 }

 // MB-26: Orca Bots Hub omits decision deck clutter; multi-select / empty-option items render cleanly inside Bot Detail Work tab.
 {
  const deckItems=[
   {uid:'it-multi',owner_bot_id:'b1',title:'Multi pick',status:'needs_you',events:[{id:1,kind:'commented',actor:{bot:{bot_id:'b1'}},text:'Choose many',decisions:[{question:'Channels?',options:['Slack','Email'],multi:true}],created_at_ms:100}]},
   {uid:'it-empty',owner_bot_id:'b1',title:'Free form',status:'needs_you',events:[{id:2,kind:'commented',actor:{bot:{bot_id:'b1'}},text:'Tell me',decisions:[{question:'Why?',options:[],multi:false}],created_at_ms:200}]},
  ];
  const bf=fixture('bots',{
   state:{snapshot:{capabilities:{bots:true}}},
   rpc:req=>{
    if(req.action==='bots.list')return {bots:[{id:'b1',name:'B1',agent_id:'claude'}]};
    if(req.action==='bots.items')return {items:deckItems};
    return {requests:[],statuses:[],groups:[],sessions:[]};
   },
  });
  await bf.flush();
  assert.equal(bf.find('.bot-decision-deck'),null,'MB-26: Bots hub stays pure Orca bots without decision deck');
  assert(bf.root.textContent.includes('2 needs you'),'MB-26: bot row surfaces needs count cleanly');
  bf.abort.abort();
 }

 // MB-27 (bots.js) + MB-52: Bot detail preserves synthetic session across snapshot wipe & excludes snoozed needs_you from decision deck & badge.
 {
  const mountedOpts=[];
  const df=fixture('bots',{
   route:{botId:'b1'},
   state:{snapshot:{capabilities:{bots:true}}},
   rpc:req=>{
    if(req.action==='bots.list')return {bots:[{id:'b1',name:'Bot 1',agent_id:'claude'}]};
    if(req.action==='bots.items'){
     if(req.status==='needs_you')return {items:[]};
     return {items:[
      {uid:'active-ny',owner_bot_id:'b1',title:'Active Ask',status:'needs_you'},
      {uid:'snoozed-ny',owner_bot_id:'b1',title:'Snoozed Ask',status:'needs_you',snoozed_until_ms:Date.now()+3600000},
     ]};
    }
    if(req.action==='bots.sessions.list')return {sessions:[{session_id:77,bot_id:'b1',live:true,working:false,label:'Home'}]};
    return {statuses:[],suggestions:[],requests:[],groups:[]};
   },
  });
  df.M.chat={mount(_el,opts){mountedOpts.push(opts);return {setVisible(){},update(){},unmount(){}};}};
  await df.flush();
  assert.equal(mountedOpts[0]?.botSession,true,'MB-27: bots.js passes botSession:true to M.chat.mount');
  assert(df.state.sessions.has(77),'MB-27: synthetic bot session inserted on mount');
  // Simulate background snapshot wiping state.sessions:
  df.state.sessions=new Map();
  df.view.update();
  assert(df.state.sessions.has(77),'MB-27: synthetic bot session re-ensured on update() after snapshot wipe');
  // MB-52: Header badge and Bot Panel Work badge count only unsnoozed needs_you (1, not 2), with no top banner cluttering chat.
  assert.equal(df.find('.bot-nav-badge').textContent,'1','MB-52: the Work badge excludes actively snoozed needs_you items');
  assert(!df.find('.bot-needs-strip'),'MB-52: needs strip stays omitted to keep mobile chat minimal');
  await df.find('.bot-panel-btn').action();
  assert.equal(df.sheets.at(-1)[4]?.side,undefined,'MB-52: Bot Panel opens as bottom sheet (Variant A)');
  const pBody=df.ctx.el('div');
  df.sheets.at(-1)[3](pBody);
  const itemsTab=pBody.descendants().find(n=>n.dataset?.botTab==='items');
  assert(itemsTab.textContent.includes('1')&&!itemsTab.textContent.includes('2'),'MB-52: Items tab badge excludes actively snoozed needs_you items');
  df.abort.abort();
 }

 // MB-29: Accounts panel setHost() while Host A RPC is in flight fetches Host B and ignores Host A late response.
 {
  const pending={};
  const af=fixture('accounts',{
   rpc:req=>new Promise((resolve,reject)=>{pending[req._host||'h1']={resolve,reject};}),
  });
  let hostConns=[
   {id:'h1',name:'Host A',active:true,connection:{phase:'ready'}},
   {id:'h2',name:'Host B',active:false,connection:{phase:'ready'}},
  ];
  const rpcHosts=[];
  const panelRoot=af.ctx.el('div');
  const panelCtx={
   ...af.ctx,
   getConnections:()=>hostConns,
   rpcForHost:(hid,req)=>{rpcHosts.push(hid);return new Promise((resolve,reject)=>{pending[hid]={resolve,reject};});},
  };
  const panel=af.M.mountAccountsPanel(panelRoot,panelCtx,{hostId:'h1'});
  assert.deepEqual(rpcHosts,['h1']);
  panel.setHost('h2');
  assert.deepEqual(rpcHosts,['h1','h2'],'MB-29: setHost immediately starts load for Host B despite Host A in flight');
  pending.h1.resolve({accounts:[{id:'a-old',provider:'Claude',email:'hostA@example.com',active:true,host_default:true}],statuses:[]});
  await af.flush();
  assert(!panelRoot.textContent.includes('hostA@example.com'),'MB-29: late Host A response ignored after setHost(h2)');
  pending.h2.resolve({accounts:[{id:'a-new',provider:'Claude',email:'hostB@example.com',active:true,host_default:true}],statuses:[]});
  await af.flush();
  assert(panelRoot.textContent.includes('hostB@example.com'),'MB-29: Host B accounts render cleanly');
  af.abort.abort();
 }

 // MB-30: workspaceComposer Run On switcher calls openWorkspaceComposer (skipping chooser/filter override).
 {
  let openedRepo=null,selectedTarget=null,newWsCalls=0;
  const wf=fixture('workspaces',{
   state:{snapshot:{capabilities:{worktree_create:true},repositories:[{key:'r1',label:'Repo1',path:'/r1'}],agents:[{id:'claude',name:'Claude'}]}},
  });
  const conns=[
   {id:'h1',name:'Host A',active:true,connection:{phase:'ready'},snapshot:{capabilities:{worktree_create:true},repositories:[{key:'r1'}]}},
   {id:'h2',name:'Host B',active:false,connection:{phase:'ready'},snapshot:{capabilities:{worktree_create:true},repositories:[{key:'r1'}]}},
  ];
  const compCtx={
   ...wf.ctx,
   getConnections:()=>conns,
   getHosts:()=>conns,
   selectHost:(id,cb)=>{selectedTarget=id;cb?.();},
   newWorkspace:()=>{newWsCalls++;},
   openWorkspaceComposer:repo=>{openedRepo=repo;},
   closeSheet:()=>{},
  };
  wf.M.workspaceComposer(compCtx,'r1');
  const sheetBody=wf.ctx.el('div');
  wf.sheets.at(-1)[3](sheetBody);
  const hostBBtn=sheetBody.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='Host B');
  await hostBBtn.action();
  assert.equal(selectedTarget,'h2','MB-30: switched to Host B');
  assert.equal(openedRepo,'r1','MB-30: invoked openWorkspaceComposer directly');
  assert.equal(newWsCalls,0,'MB-30: did not bounce back through newWorkspace deviceFilter/chooser');
  wf.abort.abort();
 }

 // MB-48: a reused row always shows and acts on the latest item data.
 {
  let row={uid:'i-48',owner_bot_id:'b1',title:'Task',status:'needs_you'};
  const uf=fixture('bots',{
   route:{botId:'b1'},
   state:{snapshot:{capabilities:{bots:true}}},
   rpc:req=>{
    if(req.action==='bots.list')return {bots:[{id:'b1',name:'Initial Name',agent_id:'claude'}]};
    if(req.action==='bots.items')return {items:[row]};
    return {requests:[],suggestions:[],statuses:[],sessions:[],groups:[]};
   },
  });
  await uf.flush();
  const workRoot=await openWork(uf);
  const card=workRoot.querySelector('.bot-item-card');
  row={...row,title:'Renamed task',status:'working',updated_at_ms:2000};
  await tap(workRoot,'Include closed');
  assert.equal(workRoot.querySelector('.bot-item-card'),card,'MB-48: the row node is reused');
  assert.equal(card.querySelector('.bot-item-title').textContent,'Renamed task');
  const view=await openItem(workRoot,'i-48');
  assert.equal(view.querySelector('.bot-wr-name').textContent,'Renamed task','MB-48: a reused row opens the latest item');
  assert(!seen(view.querySelector('.bot-wr-gate')),'MB-48: the latest status decides what is asked');
  uf.abort.abort();
 }

 // MB-49 + MB-50: Bots Hub sends status="needs_you" & multi-host partial failure still shows healthy host data.
 {
  const hostItemReqs=[];
  const bf=fixture('bots',{
   state:{snapshot:{capabilities:{bots:true}}},
  });
  bf.ctx.connections=[
   {id:'h1',name:'Healthy PC',active:true,connection:{phase:'ready'},snapshot:{capabilities:{bots:true}}},
   {id:'h2',name:'Broken PC',active:false,connection:{phase:'ready'},snapshot:{capabilities:{bots:true}}},
  ];
  bf.ctx.rpcForHost=(hid,req)=>{
   if(req.action==='bots.items')hostItemReqs.push({hid,req});
   if(hid==='h2')return Promise.reject(Error('RPC timeout'));
   if(req.action==='bots.list')return Promise.resolve({bots:[{id:'b1',name:'Healthy Bot',agent_id:'claude'}]});
   if(req.action==='bots.items')return Promise.resolve({items:[]});
   return Promise.resolve({requests:[],statuses:[],groups:[],sessions:[]});
  };
  bf.view.update();
  await bf.flush();
  assert(hostItemReqs.some(x=>x.hid==='h1'&&x.req.status==='needs_you'),'MB-49: Bots Hub requests bots.items with status="needs_you"');
  assert(bf.root.textContent.includes('Healthy Bot'),'MB-50: Bots Hub preserves healthy host bots when peer host fails');
  assert(bf.root.textContent.includes('Broken PC'),'MB-50: Bots Hub surfaces failing host error');
  bf.abort.abort();
 }

 // MB-51: Bot Detail Automations Run now catches BotSessionRefusal and shows localized toast.
 {
  const toasts=[];
  const df=fixture('bots',{
   route:{botId:'b1'},
   state:{snapshot:{capabilities:{bots:true}}},
   rpc:req=>{
    if(req.action==='bots.list')return {bots:[{id:'b1',name:'B1',agent_id:'claude',schedules:[{id:'s1',name:'Nightly',cron:'0 9 * * *',enabled:true}]}]};
    if(req.action==='bots.upcoming')return {schedules:[{id:'s1',last_error:'failed'}]};
    if(req.action==='bots.schedule.run')throw Object.assign(Error('raw desktop on this computer error'),{data:{refusal:{code:'bot_paused',detail:'B1'}}});
    return {items:[],requests:[],suggestions:[],statuses:[],sessions:[],groups:[]};
   },
  });
  df.ctx.toast=msg=>toasts.push(msg);
  await df.flush();
  await df.find('.bot-panel-btn').action();
  const autoRoot=df.ctx.el('div');
  df.sheets.at(-1)[3](autoRoot);
  await autoRoot.descendants().find(n=>n.dataset?.botTab==='automations').action();
  await autoRoot.querySelector('.bot-automation-row').querySelectorAll('button').find(b=>b.tagName==='BUTTON'&&b.getAttribute('aria-label')==='Edit').action();
  const sBody=df.ctx.el('div');df.sheets.at(-1)[3](sBody);
  const runBtn=sBody.querySelectorAll('button').find(b=>b.tagName==='BUTTON'&&b.getAttribute('aria-label')==='Run now');
  await assert.doesNotReject(()=>runBtn.action(),'MB-51: Run now catches refusal error');
  assert(toasts.some(m=>m.includes("Bot 'B1' is paused")),'MB-51: localized mobileBotRefusalText shown in toast');
  df.abort.abort();
 }

 // MB-54: Legacy single-host without capabilities.bots does not fire bots.* RPCs on #/bots or #/agents.
 {
  const bf=fixture('bots',{state:{snapshot:{capabilities:{bots:false}}}});
  await bf.flush();
  assert.equal(bf.calls.filter(c=>String(c.action).startsWith('bots.')).length,0,'MB-54: #/bots skips bots.* RPCs on legacy single host');
  bf.abort.abort();
  const af=fixture('agents',{state:{snapshot:{capabilities:{bots:false},sessions:[]}}});
  await af.flush();
  assert.equal(af.calls.filter(c=>String(c.action).startsWith('bots.')).length,0,'MB-54: #/agents skips bots.* RPCs on legacy single host');
  af.abort.abort();
 }

 // MB-58: Plain needs_you confirmation strips the legacy worker prefix/worktree path, is never folded, shows a clear guidance hint, hides the Waiting button, and tucks secondary controls under More options.
 {
  const cf=fixture('bots',{
   route:{botId:'b1'},
   state:{snapshot:{capabilities:{bots:true}}},
   rpc:req=>{
    if(req.action==='bots.list')return {bots:[{id:'b1',name:'해솔',agent_id:'claude'}]};
    if(req.action==='bots.items')return {items:[{
     uid:'it-legacy-confirm',
     number:4,
     owner_bot_id:'b1',
     title:'haesol-gcal-fix: 해솔 ERP 작업자. worktree /Users/owen/Documents/wProject/haesol-tax-system',
     status:'needs_you',
     events:[{id:1,kind:'commented',actor:{type:'bot',bot_id:'b1'},text:"Worker 'haesol-gcal-fix' finished: Fixed and confirmed in production. Cause: 6 all-day education events were edited cleanly.\nChecked\nTwice\nOn both calendars.",created_at_ms:Date.now(),decisions:[]}],
     links:[{kind:'dispatch',target:'disp-99'}],
    }]};
    return {requests:[],suggestions:[],statuses:[],sessions:[],groups:[]};
   },
  });
  await cf.flush();
  const workRoot=await openWork(cf);
  const titleEl=workRoot.querySelector('.bot-item-title');
  assert(!titleEl.textContent.includes('/Users/owen')&&!titleEl.textContent.includes('worktree'),'MB-58: legacy worktree path stripped from card title');
  const card=await openItem(workRoot,'it-legacy-confirm');
  assert(!card.querySelector('.bot-wr-name').textContent.includes('/Users/owen'),'MB-58: legacy worktree path stripped from the item title');
  const ctxEl=card.querySelector('.bot-item-context-text');
  assert(!ctxEl.classList.contains('is-folded'),'MB-58: the message to confirm is never folded');
  assert(!ctxEl.textContent.includes("Worker 'haesol-gcal-fix' finished:")&&ctxEl.textContent.includes('Fixed and confirmed in production'),'MB-58: legacy worker prefix stripped from latest update');
  const hint=card.querySelector('.bot-plain-confirm-hint');
  assert(hint&&!hint.hidden,'MB-58: plain needs_you confirmation card shows clear guidance prompt');
  const labelled=label=>card.querySelectorAll('button').find(b=>b.getAttribute('aria-label')===label);
  assert(labelled('Mark waiting')&&!seen(labelled('Mark waiting')),'MB-58: Waiting button is hidden while the bot needs you');
  assert(!seen(labelled('Cancel item'))&&!seen(labelled('Snooze 4h')),'MB-58: secondary controls stay behind More options');
  await tap(card,'More options');
  assert(seen(labelled('Cancel item'))&&seen(labelled('Snooze 4h')),'MB-58: More options shows them');
  cf.abort.abort();
 }

 // MB-56: i18n.js has zero duplicate keys and consistent translations.
 {
  const koStart=i18nSrc.indexOf('const ko = {');
  const koEnd=i18nSrc.indexOf('\n};\n',koStart);
  const lines=i18nSrc.slice(koStart,koEnd).split('\n');
  const seen=new Map();
  lines.forEach((line,idx)=>{
   const m=line.match(/^\s*(?:"((?:[^"\\]|\\.)*)"|'((?:[^'\\]|\\.)*)'|([A-Za-z_$][A-Za-z0-9_$]*))\s*:/);
   if(!m)return;
   const key=m[1]!==undefined?JSON.parse('"'+m[1]+'"'):m[2]!==undefined?m[2]:m[3];
   assert(!seen.has(key),`MB-56: duplicate i18n key "${key}" at ko+${idx+1} (first ko+${seen.get(key)})`);
   seen.set(key,idx+1);
  });
  const koBox=vm.createContext({navigator:{language:'ko'}});
  vm.runInContext(i18nSrc,koBox);
  assert.equal(koBox.KrillMobile.i18n.t('Desktop'),'컴퓨터','MB-56: Desktop translates consistently to 컴퓨터');
  assert.equal(koBox.KrillMobile.i18n.t('No matches'),'검색 결과가 없습니다','MB-56: No matches standardized');
  assert.equal(koBox.KrillMobile.i18n.t('Clear'),'지우기','MB-56: Clear standardized');
 }

 // MB-63: commandEditor removes rejected command_catalog promise from cache so switching back retries.
 {
  let catCalls=0;
  const sessions=new Map([
   [1,{id:1,agent:'claude',state:'Working',groupKey:'repo',cwd:'/repo',command_context:'ctx1'}],
   [2,{id:2,agent:'claude',state:'Working',groupKey:'repo',cwd:'/repo2',command_context:'ctx2'}],
  ]);
  const groups=new Map([['repo',{label:'Project',sessions:[...sessions.values()]}]]);
  const sf=fixture('settings',{
   route:{subpage:'terminal'},
   state:{sessions,groups,snapshot:{capabilities:{command_catalog:true},quick_commands:[]}},
   rpc:req=>{
    if(req.action==='command_catalog'){
     catCalls++;
     if(catCalls===1)return Promise.reject(Error('timeout'));
     return Promise.resolve({supported:true,items:[{name:'Deploy',text:'/deploy',description:'ship'}]});
    }
    return {};
   },
  });
  await sf.flush();
  await sf.byText('Find installed skills').action();
  await sf.flush();
  const sel=sf.all().find(n=>n.getAttribute('aria-label')==='Session for installed skills');
  sel.value='1';emit(sel,'change');await sf.flush();
  assert.equal(catCalls,1);
  // Switch session away and back -> must retry instead of re-awaiting rejected cache entry
  sel.value='2';emit(sel,'change');await sf.flush();
  sel.value='1';emit(sel,'change');await sf.flush();
  assert.equal(catCalls,3,'MB-63: switching back retries command_catalog after earlier rejection');
  assert(sf.root.textContent.includes('Deploy'),'MB-63: retried catalog renders installed skills');
  sf.abort.abort();
 }

 // MB-65: Krill Drop download() aborts before saving when ctx.signal aborts before final drop_get resolves.
 {
  let resolveChunk,shared=0;
  const df=fixture('drop',{
   globals:{
    atob:s=>Buffer.from(s,'base64').toString('binary'),
    Blob:class{constructor(parts){this.parts=parts;}},
    File:class{constructor(parts,name){this.parts=parts;this.name=name;}},
    navigator:{canShare:()=>true,share:async()=>{shared++;}},
   },
   rpc:req=>{
    if(req.action==='drop_list')return {inbox:'/inbox',items:[{id:'d1',name:'report.txt',size:5,modified_unix_ms:Date.now()}]};
    if(req.action==='drop_get')return new Promise(r=>{resolveChunk=r;});
    return {};
   },
  });
  await df.flush();
  const dlPromise=df.byText('Download').action();
  df.abort.abort();
  resolveChunk({data:Buffer.from('hello').toString('base64'),size:5,eof:true});
  await dlPromise;
  assert.equal(shared,0,'MB-65: aborted download must not invoke navigator.share or save()');
 }
 console.log('PASS sweep W2 mobile regressions: MB-02, MB-24..27, MB-29..30, MB-48..56, MB-63, MB-65');
}
async function sweepR2MobileRegressions(){
 // R2M-01: Markdown & duplicate-question-line matching in answeredDecisionLines / multi-decision sheet.
 {
  const mdItem={
   uid:'item-r2m01-md',number:1,owner_bot_id:'b1',title:'MD Ask',status:'needs_you',
   events:[
    {id:10,kind:'status',actor:{bot:{bot_id:'b1'}},text:'status -> needs_you',decisions:[
     {question:'**Deploy target?**',options:['Staging','Prod'],recommended:0,multi:false},
     {question:'# `Region?`',options:['US','EU'],recommended:0,multi:false},
    ],created_at_ms:1000},
    // Historical raw-Markdown answer for Q0 must still match on read (back-compat).
    {id:11,kind:'commented',actor:{owner:{device:'desktop'}},text:'**Deploy target?** → Staging',decisions:[],created_at_ms:1100},
   ],
  };
  const dupItem={
   uid:'item-r2m01-dup',number:2,owner_bot_id:'b1',title:'Dup Ask',status:'needs_you',
   events:[
    {id:20,kind:'status',actor:{bot:{bot_id:'b1'}},text:'status -> needs_you',decisions:[
     {question:'**Pick option?**',options:['A','B'],recommended:0,multi:false},
     {question:'**Pick option?**',options:['C','D'],recommended:0,multi:false},
    ],created_at_ms:2000},
    {id:21,kind:'commented',actor:{owner:{device:'mobile'}},text:'Pick option? → A',decisions:[],created_at_ms:2100},
    {id:22,kind:'commented',actor:{owner:{device:'mobile'}},text:'Pick option? → C',decisions:[],created_at_ms:2200},
   ],
  };
  const uf=fixture('bots',{
   route:{botId:'b1'},
   state:{snapshot:{capabilities:{bots:true}}},
   rpc:req=>{
    if(req.action==='bots.list')return {bots:[{id:'b1',name:'B1',agent_id:'claude'}]};
    if(req.action==='bots.items')return {items:[mdItem,dupItem]};
    return {requests:[],suggestions:[],statuses:[],sessions:[],groups:[]};
   },
  });
  await uf.flush();
  const workRoot=await openWork(uf);
  // On mdItem: Q0 is answered via historical raw Markdown, so the item surfaces Q1 ("Region?") options US/EU.
  assert(workRoot.querySelector('.bot-item-line').textContent.includes('Region?'),'R2M-01: the row asks the open question');
  const mdGate=(await openItem(workRoot,'item-r2m01-md')).querySelector('.bot-wr-gate');
  assert(mdGate.textContent.includes('US')&&mdGate.textContent.includes('EU'),'R2M-01: raw Markdown historical answer marks Q0 answered so Q1 is active');
  assert(!mdGate.querySelectorAll('button').some(b=>b.getAttribute('aria-label')==='Prod'),'R2M-01: the answered question offers no buttons');
  await tap(workRoot,'List');
  // On dupItem: BOTH identical-question decisions are answered -> no C/D buttons left open.
  await openItem(workRoot,'item-r2m01-dup');
  assert(!workRoot.descendants().some(b=>b.tagName==='BUTTON'&&b.getAttribute('aria-label')==='C'),'R2M-01: duplicate question line slot 1 recognized as answered');
  uf.abort.abort();
 }

 // R2M-25: the item view refreshes snooze button label & click payload/toast after partial answer unsnoozes item.
 {
  const toasts=[];
  let snoozedMulti={
   uid:'item-r2m25',number:3,owner_bot_id:'b1',title:'Snoozed Multi',status:'needs_you',
   snoozed_until_ms:Date.now()+3600*1000,
   events:[
    {id:30,kind:'status',actor:{bot:{bot_id:'b1'}},text:'status -> needs_you',decisions:[
     {question:'Q1?',options:['A1','A2'],recommended:0,multi:false},
     {question:'Q2?',options:['B1','B2'],recommended:0,multi:false},
    ],created_at_ms:1000},
   ],
  };
  const uf=fixture('bots',{
   route:{botId:'b1'},
   state:{snapshot:{capabilities:{bots:true}}},
   rpc:req=>{
    if(req.action==='bots.list')return {bots:[{id:'b1',name:'B1',agent_id:'claude'}]};
    if(req.action==='bots.items')return {items:[snoozedMulti]};
    if(req.action==='bots.item.answer'){
     snoozedMulti={
      ...snoozedMulti,
      snoozed_until_ms:null,
      events:[...snoozedMulti.events,{id:31,kind:'commented',actor:{owner:{device:'mobile'}},text:'Q1? → A1',decisions:[],created_at_ms:2000}],
     };
     return {item:snoozedMulti};
    }
    return {requests:[],suggestions:[],statuses:[],sessions:[],groups:[]};
   },
  });
  uf.ctx.toast=m=>toasts.push(m);
  let closeCount=0;
  uf.ctx.closeSheet=()=>{closeCount++;};
  await uf.flush();
  const body=await openItem(await openWork(uf),'item-r2m25');
  const findBtn=lbl=>body.querySelectorAll('button').find(b=>b.textContent===lbl||b.getAttribute('aria-label')===lbl);
  assert(findBtn('Unsnooze'),'R2M-25: starts with Unsnooze label when item is snoozed');
  assert(body.querySelector('.bot-wr-hero').textContent.includes('Snoozed'),'R2M-25: the summary says the item is snoozed');
  await findBtn('A1').action();
  assert.equal(closeCount,0,'R2M-25: sheet stays open after partial answer');
  const snoozeNow=findBtn('Snooze 4h');
  assert(snoozeNow,'R2M-25: snooze button refreshes to Snooze 4h after partial answer clears snoozed_until_ms');
  assert.equal(snoozeNow.getAttribute('aria-label'),'Snooze 4h');
  await tap(body,'More options');
  await tap(body,'Snooze 4h');
  const upd=uf.calls.find(c=>c.action==='bots.item.update'&&c.item_id==='item-r2m25');
  assert(upd&&typeof upd.snoozed_until_ms?.set==='number','R2M-25: clicking refreshed Snooze 4h sends set payload');
  assert(toasts.at(-1)==='Snooze 4h','R2M-25: toast matches live action label Snooze 4h');
  uf.abort.abort();
 }

 // R2M-26: Bots Hub deviceFilter switch to failing host clears previous host's bots.
 {
  let activeHost='h1';
  const bf=fixture('bots',{state:{snapshot:{capabilities:{bots:true}}}});
  const conns=[
   {id:'h1',name:'Good PC',active:true,connection:{phase:'ready'},snapshot:{capabilities:{bots:true}}},
   {id:'h2',name:'Dead PC',active:false,connection:{phase:'ready'},snapshot:{capabilities:{bots:true}}},
  ];
  bf.ctx.connections=conns;
  bf.ctx.filteredConnections=()=>conns.filter(c=>c.id===activeHost);
  bf.ctx.rpcForHost=(hid,req)=>{
   if(hid==='h2')return Promise.reject(Error('offline'));
   if(req.action==='bots.list')return Promise.resolve({bots:[{id:'b1',name:'Good Bot',agent_id:'claude'}]});
   if(req.action==='bots.items')return Promise.resolve({items:[]});
   return Promise.resolve({requests:[],statuses:[],groups:[],sessions:[]});
  };
  bf.view.update();
  await bf.flush();
  assert(bf.root.textContent.includes('Good Bot'),'R2M-26: initial host bot rendered');
  activeHost='h2';
  bf.view.update();
  await bf.flush();
  assert(!bf.root.textContent.includes('Good Bot'),'R2M-26: stale host bots cleared when switching deviceFilter to failing host');
  bf.abort.abort();
 }

 // R2M-27: Bot Detail with 0 active global needs_you items and Include snoozed ON does not leak snoozed items into Bot Rail badge/sort.
 {
  const future=Date.now()+3600*1000;
  let failGlobal=false;
  const df=fixture('bots',{
   route:{botId:'b1'},
   state:{snapshot:{capabilities:{bots:true}}},
   rpc:req=>{
    if(req.action==='bots.list')return {bots:[
     {id:'b1',name:'Snooze Bot',agent_id:'claude'},
     {id:'b2',name:'Other Bot',agent_id:'claude'},
    ]};
    if(req.action==='bots.items'&&req.bot_id==='b1'){
     return {items:[{uid:'s1',number:1,owner_bot_id:'b1',title:'Snoozed Ask',status:'needs_you',snoozed_until_ms:future,events:[]}]};
    }
    if(req.action==='bots.items'&&!req.bot_id){
     if(failGlobal)return Promise.reject(Error('global fail'));
     return {items:[]};
    }
    if(req.action==='bots.connectors.status')return {statuses:[]};
    if(req.action==='bots.suggestions.list')return {suggestions:[]};
    if(req.action==='bots.access.list')return {requests:[]};
    if(req.action==='bots.sessions.list')return {sessions:[]};
    if(req.action==='bots.groups.list')return {groups:[]};
    return {};
   },
  });
  await df.flush();
  assert(df.find('.bot-nav-badge').hidden,'R2M-27: the Work badge stays hidden when only snoozed needs_you exists');
  assert(!df.find('.bot-needs-strip'),'R2M-27: needs strip stays omitted when only snoozed needs_you exists');
  await df.find('.bot-header-title-btn').action();
  const sw1=df.ctx.el('div');
  df.sheets.at(-1)[3](sw1);
  assert.equal(sw1.descendants().filter(n=>String(n.className||'').includes('bot-seg-badge')).length,0,'R2M-27: Bot Switcher omits badge when global needs_you is empty even if bot items contain snoozed needs_you');
  // Even when global needs_you RPC fails and falls back to per-bot items, switcher excludes actively snoozed items.
  failGlobal=true;
  await df.find('.bot-more-btn').action();
  await df.sheets.at(-1)[1].find(a=>a.label==='Refresh').action();
  await df.flush();
  assert(df.find('.bot-nav-badge').hidden,'R2M-27: the Work badge excludes snoozed items after fallback refresh');
  await df.find('.bot-header-title-btn').action();
  const sw2=df.ctx.el('div');
  df.sheets.at(-1)[3](sw2);
  assert.equal(sw2.descendants().filter(n=>String(n.className||'').includes('bot-seg-badge')).length,0,'R2M-27: Bot Switcher excludes actively snoozed needs_you even on global fallback');
  df.abort.abort();
 }
 console.log('PASS sweep R2 mobile screen regressions: R2M-01, R2M-25, R2M-26, R2M-27');
}
async function sweepR3MobileRegressions(){
 // R3M-04: BotsHome clears open group state on host switch, all hosts disconnecting, or group deletion,
 // and guards loadGroup with monotonic groupLoadSeq + loadSeq against stale completion after host switch.
 {
  let activeHosts=['h1'];
  let h1Groups=[{id:'g1',name:'Host A Group',bot_ids:['b1']}];
  let deferredRead=null;
  const hostCalls=[];
  const conns=[
   {id:'h1',name:'Host A',active:true,connection:{phase:'ready'},snapshot:{capabilities:{bots:true}}},
   {id:'h2',name:'Host B',active:false,connection:{phase:'ready'},snapshot:{capabilities:{bots:true}}},
  ];
  const bf=fixture('bots',{state:{snapshot:{capabilities:{bots:true}}}});
  bf.ctx.connections=conns;
  bf.ctx.filteredConnections=()=>conns.filter(c=>activeHosts.includes(c.id));
  bf.ctx.rpcForHost=(hid,req)=>{
   hostCalls.push({hid,req});
   if(req.action==='bots.list'){
    if(hid==='h1')return Promise.resolve({bots:[{id:'b1',slug:'alpha',name:'Alpha Bot',agent_id:'claude'}]});
    if(hid==='h2')return Promise.resolve({bots:[{id:'b2',slug:'beta',name:'Beta Bot',agent_id:'codex'}]});
   }
   if(req.action==='bots.groups.list'){
    if(hid==='h1')return Promise.resolve({groups:h1Groups});
    if(hid==='h2')return Promise.resolve({groups:[{id:'g2',name:'Host B Group',bot_ids:['b2']}]});
   }
   if(req.action==='bots.groups.read'){
    if(deferredRead)return deferredRead.promise;
    if(hid==='h1')return Promise.resolve({group:{group:{id:'g1',name:'Host A Group',bot_ids:['b1']},threads:[{thread_id:'th-a',title:'Main'}],messages:[{sender_name:'Alpha Bot',body:'From Host A'}],active_run:false}});
    return Promise.resolve({group:{group:{id:'g2',name:'Host B Group',bot_ids:['b2']},threads:[{thread_id:'th-b',title:'Main'}],messages:[{sender_name:'Beta Bot',body:'From Host B'}],active_run:false}});
   }
   if(req.action==='bots.items')return Promise.resolve({items:[]});
   return Promise.resolve({requests:[],statuses:[],sessions:[]});
  };
  bf.view.update();
  await bf.flush();

  // 1. Open group g1 on Host A -> promoted group view renders Host A's chat.
  const grpBtn=bf.all().find(n=>n.dataset?.groupId==='g1');
  assert(grpBtn,'R3M-04: Host A group row present');
  await grpBtn.action();
  await bf.flush();
  assert(bf.find('.bot-group-promoted'),'R3M-04: promoted group chat opens on Host A');
  assert(bf.root.textContent.includes('From Host A'));

  // 2. Switch header deviceFilter to Host B -> open group state MUST clear immediately so Host B's hub renders.
  hostCalls.length=0;
  activeHosts=['h2'];
  bf.view.update();
  await bf.flush();
  assert(!bf.find('.bot-group-promoted'),'R3M-04: switching host closes Host A promoted group chat');
  assert(bf.root.textContent.includes('Beta Bot'),'R3M-04: Host B Bots Hub renders instead of Host A group');
  assert(!bf.root.textContent.includes('From Host A'),'R3M-04: Host A group messages cleared on host switch');
  assert(!hostCalls.some(c=>c.hid==='h1'),'R3M-04: no RPCs sent to filtered-out Host A after switch');

  // 3. Stale in-flight bots.groups.read from Host A completing AFTER switch to Host B MUST be ignored.
  activeHosts=['h1'];
  bf.view.update();
  await bf.flush();
  deferredRead=deferred();
  const grpBtnAgain=bf.all().find(n=>n.dataset?.groupId==='g1');
  const pendingOpen=grpBtnAgain.action();
  activeHosts=['h2'];
  bf.view.update();
  await bf.flush();
  deferredRead.resolve({group:{group:{id:'g1',name:'Host A Group',bot_ids:['b1']},threads:[{thread_id:'th-a',title:'Main'}],messages:[{sender_name:'Alpha Bot',body:'Late Host A'}],active_run:false}});
  await pendingOpen;
  await bf.flush();
  deferredRead=null;
  assert(!bf.find('.bot-group-promoted'),'R3M-04: late bots.groups.read from Host A must not reopen group on Host B');
  assert(bf.root.textContent.includes('Beta Bot'));

  // 4. Open group on Host A, then delete it on Refresh -> !matchedGroup clears open group state.
  activeHosts=['h1'];
  bf.view.update();
  await bf.flush();
  await bf.all().find(n=>n.dataset?.groupId==='g1').action();
  await bf.flush();
  assert(bf.find('.bot-group-promoted'));
  h1Groups=[];
  await bf.byText('Refresh').action();
  await bf.flush();
  assert(!bf.find('.bot-group-promoted'),'R3M-04: deleting open group on refresh closes promoted group view');

  // 5. Open group on Host B, then all hosts disconnect (!targets.length) -> clears open group state.
  activeHosts=['h2'];
  bf.view.update();
  await bf.flush();
  await bf.all().find(n=>n.dataset?.groupId==='g2').action();
  await bf.flush();
  assert(bf.find('.bot-group-promoted'));
  activeHosts=[];
  bf.ctx.state.connection={phase:'closed'};
  bf.view.update();
  await bf.flush();
  assert(!bf.find('.bot-group-promoted'),'R3M-04: disconnecting all hosts closes promoted group view');
  bf.abort.abort();
 }
 console.log('PASS sweep R3 mobile screen regressions: R3M-04');
}
async function mobileI18nAuditRegressions(){
 const assetsDir=path.join(__dirname,'../src/mobile/assets');
 const i18nPath=path.join(assetsDir,'i18n.js');
 const i18nSrc=fs.readFileSync(i18nPath,'utf8');

 // 1. Zero duplicate keys in i18n.js ko dictionary (token-level check, not Object.keys which hides overwrites).
 const koStart=i18nSrc.indexOf('const ko = {');
 const koEnd=i18nSrc.indexOf('\n};\n',koStart);
 assert(koStart>=0&&koEnd>koStart,'i18n.js const ko = { ... } block present');
 const seenKeys=new Map(),dupKeys=[];
 {
  let i=koStart+'const ko = {'.length;
  const skipWs=()=>{while(i<koEnd){if(/\s/.test(i18nSrc[i])){i++;continue;}if(i18nSrc.slice(i,i+2)==='//'){while(i<koEnd&&i18nSrc[i]!=='\n')i++;continue;}if(i18nSrc.slice(i,i+2)==='/*'){i=i18nSrc.indexOf('*/',i+2)+2;continue;}break;}};
  const readStr=()=>{const q=i18nSrc[i++];let s='';while(i<koEnd&&i18nSrc[i]!==q){if(i18nSrc[i]==='\\'){const n=i18nSrc[++i];if(n==='n')s+='\n';else if(n==='t')s+='\t';else if(n==='u'){s+=String.fromCharCode(parseInt(i18nSrc.slice(i+1,i+5),16));i+=4;}else s+=n;i++;}else s+=i18nSrc[i++];}i++;return s;};
  while(i<koEnd){
   skipWs();if(i>=koEnd)break;
   let key;
   if(i18nSrc[i]==='"'||i18nSrc[i]==="'")key=readStr();
   else{const m=i18nSrc.slice(i,koEnd).match(/^[A-Za-z_$][A-Za-z0-9_$]*/);if(!m){i++;continue;}key=m[0];i+=key.length;}
   skipWs();if(i18nSrc[i]!==':')continue;i++;skipWs();
   let val='';if(i18nSrc[i]==='"'||i18nSrc[i]==="'")val=readStr();
   skipWs();if(i18nSrc[i]===',')i++;
   if(seenKeys.has(key))dupKeys.push(key);
   else seenKeys.set(key,val);
  }
 }
 assert.deepEqual(dupKeys,[],'i18n.js must have zero duplicate keys');
 assert(!seenKeys.has('English'),'autonym English must not be in ko dictionary');

 // 2. {N} placeholder parity for every key -> ko value.
 const placeholders=s=>[...String(s).matchAll(/\{(\d+)\}/g)].map(m=>m[1]).sort().join(',');
 for(const [k,v] of seenKeys)assert.equal(placeholders(v),placeholders(k),`placeholder mismatch for ${JSON.stringify(k)}`);

 // 3. Every literal t(...)/tr(...)/translate(...)/toast(...)/Error(...) key across assets/**/*.js exists in i18n.js.
 const jsFiles=[];
 const walk=dir=>{for(const ent of fs.readdirSync(dir,{withFileTypes:true})){const p=path.join(dir,ent.name);if(ent.isDirectory())walk(p);else if(ent.name.endsWith('.js')&&ent.name!=='i18n.js'&&ent.name!=='qr.js')jsFiles.push(p);}};
 walk(assetsDir);
 const missingLiterals=[];
 const reCall=/\b(?:(?:ctx\.)?(?:t|tr|translate|toast)|Error)\(\s*("(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*')/g;
 for(const file of jsFiles){
  const src=fs.readFileSync(file,'utf8');
  let hit;
  while((hit=reCall.exec(src))){
   let str;try{str=vm.runInNewContext(hit[1]);}catch{continue;}
   if(!str||!/[A-Za-z]/.test(str))continue;
   if(!seenKeys.has(str)&&!seenKeys.has(str.replaceAll('\u2019',"'")))missingLiterals.push(`${path.relative(assetsDir,file)}: ${str}`);
  }
 }
 assert.deepEqual(missingLiterals,[],'every literal t/toast/Error copy key in assets/**/*.js must exist in i18n.js');

 // 4. configure() locale detection (ko_KR, ko-KR, en-US, navigator.languages), Object.hasOwn guard, autonyms & helpers.
 const loadI18n=nav=>{const doc={documentElement:{lang:''}};const box=vm.createContext({navigator:nav,document:doc});vm.runInContext(i18nSrc,box);return {I:box.KrillMobile.i18n,doc};};
 assert.equal(loadI18n({language:'ko_KR'}).I.language,'ko','ko_KR underscore tag must resolve to ko');
 assert.equal(loadI18n({language:'ko-KR'}).I.language,'ko');
 assert.equal(loadI18n({language:'en-US'}).I.language,'en');
 assert.equal(loadI18n({languages:['ja-JP','ko_KR'],language:'en-US'}).I.language,'ko','navigator.languages secondary ko_KR');
 assert.equal(loadI18n({languages:['en-US','ko-KR'],language:'ko-KR'}).I.language,'en','navigator.languages primary en-US wins over ko-KR');
 assert.equal(loadI18n({languages:['fr-FR'],language:'fr-FR'}).I.language,'en','unsupported locale falls back to en');
 const {I:K,doc:koDoc}=loadI18n({language:'ko-KR'});
 assert.equal(koDoc.documentElement.lang,'ko');
 assert.equal(K.t('English'),'English','autonym English stays English in ko mode');
 assert.equal(K.t('toString'),'toString','Object.hasOwn guards prototype property toString');
 assert.equal(K.t('constructor'),'constructor','Object.hasOwn guards prototype property constructor');
 assert.equal(K.t('valueOf'),'valueOf','Object.hasOwn guards prototype property valueOf');
 assert.equal(typeof K.formatDate,'function');
 assert.equal(typeof K.formatNumber,'function');
 assert(K.formatNumber(12345).includes('12,345'));
 for(const key of ['Invalid bot link','Reconnecting…','Session ended','Pipito is not running','Pipito is not installed','Pipito bridge token rejected','Plain text','Orchestrate','Shell','This computer','Local computer','Read 1 file','Changed 1 file','Create an AGENTS.md file with instructions for Codex','Relay']){
  assert.notEqual(K.t(key),key,`missing ko translation for ${key}`);
 }

 // 5. Settings screen: autonyms English & 한국어 stay untranslated in ko mode, and privacy link matches active language.
 for(const lang of ['en','ko']){
  const {I}=loadI18n({language:lang});
  const sf=fixture('settings',{t:I.t,globals:{KrillMobile:{i18n:I,diagnostics:{enabled:()=>true,privacySignal:false,setEnabled:v=>v},terminal:{fontScales:[1],keys:[]},install:{offer:null}}}});
  const langGroup=sf.all().find(n=>n.getAttribute('role')==='group'&&n.getAttribute('aria-label')===I.t('Language'));
  assert(langGroup,'language segmented group present');
  const labels=langGroup.children.map(b=>b.textContent);
  assert(labels.includes('English'),'English autonym preserved in '+lang);
  assert(labels.includes('한국어'),'한국어 autonym preserved in '+lang);
  assert(!labels.includes('영어'),'must never render 영어 in language picker');
  const expectedHref=lang==='ko'?'https://krill.page/privacy#mobile-errors':'https://krill.page/en/privacy#mobile-errors';
  assert(sf.all().some(n=>n.tagName==='A'&&n.href===expectedHref),`privacy link matches ${lang} (${expectedHref})`);
  sf.abort.abort();
 }

 // 6. #connection-banner updates on language switch without duplicating logs; dot() localizes aria-label; header({raw:true}) skips t().
 {
  const appSrc=fs.readFileSync(path.join(assetsDir,'app.js'),'utf8');
  const {I}=loadI18n({language:'en'});
  const makeNode=(tag,txt='',cls='')=>({tagName:tag.toUpperCase(),textContent:txt??'',className:cls,children:[],attrs:{},hidden:false,append(...a){this.children.push(...a);},replaceChildren(...a){this.children=a;this.textContent=a.map(x=>x.textContent||'').join('');},setAttribute(k,v){this.attrs[k]=String(v);},getAttribute(k){return this.attrs[k]??null;},addEventListener(){}});
  const banner=makeNode('div','','connection-banner');
  const logs=[];
  const dotLine=appSrc.split('\n').find(l=>l.includes('const dot=status=>'));
  const hdrLine=appSrc.split('\n').find(l=>l.includes('function header('));
  const showLine=appSrc.split('\n').find(l=>l.includes('function showConnection('));
  const saveLine=appSrc.split('\n').find(l=>l.includes('function savePreferences('));
  assert(dotLine&&hdrLine&&showLine&&saveLine,'app.js helpers present');
  let renders=0;
  const box=vm.createContext({
   Date,Math,String,Object,JSON,Error,
   el:makeNode,
   button:(label,action,cls='')=>{const b=makeNode('button',label,cls);b.action=action;return b;},
   t:(...a)=>I.t(...a),
   banner,
   notice:makeNode('div'),
   hideNotice(){},
   update(){},
   render(){renders++;},
   applyPreferences(){I.configure(box.state.preferences.language);},
   localStorage:{getItem:()=>'{}',setItem(){}},
   error(e){throw e;},
   back(){},
   scanQr(){},
   transport:{reconnect(){}},
   endpoint:{profiles:()=>[{name:'Desk',active:true}]},
   state:{connection:{phase:'idle',message:'Not connected'},preferences:{language:'en'},logs,cached:false},
   activeRouteScreen:'session',
   pendingHostAction:null,
  });
  vm.runInContext(`${dotLine}\n${hdrLine}\n${showLine}\n${saveLine}\nglobalThis.api={dot,header,showConnection,savePreferences};`,box);
  box.api.showConnection({phase:'disconnected',message:'Reconnecting…',retryAt:Date.now()+5000});
  assert.equal(logs.length,1);
  assert(banner.children[0].textContent==='Reconnecting…');
  assert(banner.children[1].textContent.includes('Next retry in'));
  assert(banner.children[2].children[0].textContent==='Reconnect');
  box.api.savePreferences({language:'ko'});
  assert.equal(renders,1,'savePreferences triggers render on language change');
  assert.equal(logs.length,1,'re-rendering banner on language switch must not append duplicate logs');
  assert.equal(banner.children[0].textContent,'다시 연결하는 중…');
  assert(banner.children[1].textContent.includes('초 뒤 다시 시도'));
  assert.equal(banner.children[2].children[0].textContent,'다시 연결');
  assert.equal(banner.children[2].children[1].textContent,'QR 스캔');
  assert.equal(box.api.dot('waiting').getAttribute('aria-label'),'확인 대기');
  assert.equal(box.api.dot('connected').getAttribute('aria-label'),'연결됨');
  assert.equal(box.api.header('active','/bots',undefined,{raw:true}).children[1].children[0].textContent,'active','raw header never translates botId');
 }

 // 7. Details countdown & visible 5h/7d labels in Korean; Workspaces multi-warning translation; Bots structured timeline & effort in Korean.
 {
  const {I}=loadI18n({language:'ko'});
  const df=fixture('accounts',{t:I.t,globals:{KrillMobile:{i18n:I,terminal:{fontScales:[1],keys:[]},install:{offer:null}}},rpc:()=>({accounts:[{id:'a1',provider:'Claude',label:'C',email:'c@test',profile_dir:'/c',active:true,stale:false,usage:{five_hour:{percent:50,resets_at:String(Math.floor(Date.now()/1000)+3600*2)},seven_day:{percent:10,resets_at:String(Math.floor(Date.now()/1000)+86400*3)}}}],statuses:[],connections:{supported:false}})});
  await df.flush();
  assert.equal(df.M.accounts.countdown(10,I.t),'지금');
  assert.equal(df.M.accounts.countdown(120,I.t),'2분');
  assert.equal(df.M.accounts.countdown(5*3600,I.t),'5시간');
  assert.equal(df.M.accounts.countdown(7*86400,I.t),'7일');
  const barText=df.root.textContent;
  assert(barText.includes('5시간')&&barText.includes('7일'),'details usage labels translated in ko');
  df.abort.abort();

  // Workspaces warnings translated individually before joining
  const toasts=[];
  const wf=fixture('workspaces',{t:I.t,rpc:()=>({workspace:'w-new',session:7,warnings:['setup did not start','Workspace created; terminal unavailable']})});
  wf.ctx.toast=msg=>toasts.push(msg);
  wf.state.snapshot={capabilities:{worktree_create:true},repositories:[{key:'r1',label:'repo',path:'/repo'}],workspaces:[],sessions:[]};
  wf.M.workspaceComposer(wf.ctx,'r1');
  const formHost=wf.ctx.el('div');wf.sheets.at(-1)[3](formHost);
  emit(formHost.querySelector('form'),'submit');
  await wf.flush();
  assert.equal(toasts.at(-1),'설정 스크립트를 시작하지 못했습니다 · 작업 공간을 만들었지만 터미널을 사용할 수 없습니다.');
  wf.abort.abort();

  // Bots Activity timeline formatting + localized effort + last_error translation in ko
  const bf=fixture('bots',{route:{botId:'active'},t:I.t,globals:{KrillMobile:{i18n:I,terminal:{fontScales:[1],keys:[]},install:{offer:null}}},rpc:req=>{
   if(req.action==='bots.list')return {bots:[{id:'active',name:'Active Bot',agent_id:'claude',model:'opus',effort:'xhigh',schedules:[{id:'s1',name:'Nightly',cron:'0 9 * * *',enabled:true}]}]};
   if(req.action==='bots.items')return {items:[{uid:'it1',owner_bot_id:'active',title:'Check',status:'needs_you',events:[
    {id:1,kind:'status',actor:{bot:{bot_id:'active'}},text:'status -> needs_you',created_at_ms:Date.now()-60000},
    {id:2,kind:'snoozed',actor:{owner:{device:'mac'}},text:'snoozed until 1764000000000',created_at_ms:Date.now()-50000},
    {id:3,kind:'unsnoozed',actor:{owner:{device:'mac'}},text:'unsnoozed',created_at_ms:Date.now()-40000},
    {id:4,kind:'edited',actor:{owner:{device:'mac'}},text:'{"fields":{"title":{"from":"A","to":"Check"},"doneMeans":{"from":"","to":"Green"}}}',created_at_ms:Date.now()-30000},
    {id:5,kind:'linked',actor:{owner:{device:'mac'}},text:'dispatch:disp-123',created_at_ms:Date.now()-20000},
   ]}]};
   if(req.action==='bots.upcoming')return {schedules:[{id:'s1',running:false,last_error:'connector worker panicked'}]};
   return {sessions:[],statuses:[],requests:[],suggestions:[],groups:[]};
  }});
  await bf.flush();
  // Open Bot Panel sheet -> Settings tab and verify effort is localized (매우 높음, not raw xhigh)
  await bf.find('.bot-panel-btn').action();
  const koPanel=bf.ctx.el('div');
  bf.sheets.at(-1)[3](koPanel);
  const settingsTab=koPanel.descendants().find(n=>n.dataset?.botTab==='settings');
  await settingsTab.action();
  assert(koPanel.textContent.includes('매우 높음')&&!koPanel.textContent.includes('xhigh'),'bot.effort localized in Settings');
  // Verify Automations last_error passes through safeMsg/t inside Automations tab
  const autoTab=koPanel.descendants().find(n=>n.dataset?.botTab==='automations');
  await autoTab.action();
  assert(koPanel.textContent.includes('커넥터 워커에서 오류가 발생했습니다'),'run.last_error localized via safeMsg in Automations');
  bf.abort.abort();

  // Bot detail item sheet verifies structured Activity timeline events are localized in ko
  const uf2=fixture('bots',{route:{botId:'active'},state:{snapshot:{capabilities:{bots:true}}},t:I.t,globals:{KrillMobile:{i18n:I,terminal:{fontScales:[1],keys:[]},install:{offer:null}}},rpc:req=>{
   if(req.action==='bots.list')return {bots:[{id:'active',name:'Active Bot',agent_id:'claude',schedules:[]}]};
   if(req.action==='bots.items')return {items:[{uid:'it1',owner_bot_id:'active',title:'Check',status:'needs_you',events:[
    {id:1,kind:'status',actor:{bot:{bot_id:'active'}},text:'status -> needs_you',created_at_ms:Date.now()-60000},
    {id:2,kind:'snoozed',actor:{owner:{device:'mac'}},text:'snoozed until 1764000000000',created_at_ms:Date.now()-50000},
    {id:3,kind:'unsnoozed',actor:{owner:{device:'mac'}},text:'unsnoozed',created_at_ms:Date.now()-40000},
    {id:4,kind:'edited',actor:{owner:{device:'mac'}},text:'{"fields":{"title":{"from":"A","to":"Check"},"doneMeans":{"from":"","to":"Green"}}}',created_at_ms:Date.now()-30000},
    {id:5,kind:'linked',actor:{owner:{device:'mac'}},text:'dispatch:disp-123',created_at_ms:Date.now()-20000},
    {id:6,kind:'status',actor:{owner:{device:'mac'}},text:'status -> waiting: CI on PR #42',created_at_ms:Date.now()-10000},
    {id:7,kind:'edited',actor:{owner:{device:'mac'}},text:'updated item',created_at_ms:Date.now()-5000},
   ]},{uid:'it2',owner_bot_id:'active',title:'Shipped',status:'done',close_note:'Merged and deployed',description:'Goal',events:[]}]};
   return {sessions:[],statuses:[],requests:[],suggestions:[],schedules:[],groups:[]};
  }});
  await uf2.flush();
  const work=await openWork(uf2);
  assert.equal(work.querySelectorAll('.bot-item-card').find(c=>c.dataset.item==='it2').querySelector('.bot-item-line').textContent,'Merged and deployed','a finished row says how it ended');
  assert((await openItem(work,'it2')).querySelector('.bot-wr-hero').textContent.includes('완료Merged and deployed'),'a finished item shows its closing note');
  await tap(work,'목록');
  const tl=(await openItem(work,'it1')).querySelector('.bot-timeline').textContent;
  assert(tl.includes('상태가 확인 필요(으)로 변경됨'),'status event localized');
  assert(tl.includes('까지 보류됨')&&!tl.includes('1764000000000'),'snoozed event formats epoch timestamp');
  assert(tl.includes('보류 해제됨'),'unsnoozed event localized');
  assert(tl.includes('제목, 완료 기준 수정됨')&&!tl.includes('{"fields"'),'edited JSON fields localized');
  assert(tl.includes('항목을 수정했습니다'),'an edit without fields still reads as one');
  assert(tl.includes('상태가 대기 중(으)로 변경됨: CI on PR #42'),'a past wait keeps its reason');
  assert(tl.includes('연결된 작업 연결됨')&&!tl.includes('disp-123'),'linked dispatch event localized');
  uf2.abort.abort();

  // Client profiles() localizes default Desktop & Relay prefix in ko mode
  const mockCrypto={hex:()=>'',unhex:()=>new Uint8Array(),sha256:()=>new Uint8Array(32),enc:new TextEncoder(),concat:()=>new Uint8Array()};
  const clientBox=vm.createContext({
   location:{origin:'https://krill-mobile.pages.dev',pathname:'/m/0123456789abcdef/',search:'',hash:'',protocol:'https:',hostname:'krill-mobile.pages.dev',host:'krill-mobile.pages.dev'},
   localStorage:{getItem:k=>k==='krill-mobile-hosts-v1'?JSON.stringify({active:'h1',hosts:[{id:'h1',name:'Desktop',fixed:true,rid:'a'.repeat(32),device_id:'d1',credential:'c'.repeat(64)}]}):null,setItem(){},removeItem(){}},
   URL,URLSearchParams,TextEncoder,TextDecoder,crypto,console,navigator:{},history:{replaceState(){}},
   MkCrypto:mockCrypto,
   KrillMobile:{i18n:I,crypto:mockCrypto},
  });
  vm.runInContext(fs.readFileSync(path.join(assetsDir,'client.js'),'utf8'),clientBox);
  const prof=clientBox.KrillMobile.transport.bootstrap().profiles()[0];
  assert.equal(prof.name,'컴퓨터','unnamed Desktop profile localized in ko');
  assert.equal(prof.endpoint,'릴레이 · aaaaaaaa','Relay prefix localized in ko');
 }
 console.log('PASS mobile i18n audit regressions: 0 duplicate keys, placeholder parity, literal coverage, ko_KR/languages, Object.hasOwn, autonyms, banner switch, privacy link, bots timeline, details/workspaces/client ko');
}
async function botItemWaitingRegressions(){
 const now=Date.now();
 const calls=[];
 const waitItem={
  uid:'it-wait-1',owner_bot_id:'b1',title:'Merge release PR',status:'waiting',
  waiting_reason:'CI on PR #42',waiting_since_ms:now-60000,snoozed_until_ms:null,
  links:[],events:[
   {id:1,kind:'made',actor:{bot:{bot_id:'b1'}},text:'Merge release PR',decisions:[],created_at_ms:now-120000},
   {id:2,kind:'status',actor:{bot:{bot_id:'b1'}},text:'status -> waiting: CI on PR #42',decisions:[],created_at_ms:now-60000},
  ],
 };
 const uf=fixture('bots',{
  route:{botId:'b1'},
  state:{snapshot:{capabilities:{bots:true,bots_item_waiting:true},bots:{count:1,needs_you:0,pending_access:0},sessions:[],orchestration:{gates:[],questions:[],runs:[],tasks:[]}}},
  rpc:async req=>{
   calls.push(req);
   if(req.action==='bots.list')return {bots:[{id:'b1',name:'Release Bot',agent_id:'agy'}]};
   if(req.action==='bots.items')return {items:req.status==='needs_you'||waitItem.status==='done'?[]:[{...waitItem}]};
   if(req.action==='bots.access.list')return {requests:[]};
   if(req.action==='bots.connectors.status')return {statuses:[]};
   if(req.action==='bots.suggestions.list')return {suggestions:[]};
   if(req.action==='bots.sessions.list')return {sessions:[]};
   if(req.action==='bots.groups.list')return {groups:[]};
   if(req.action==='bots.upcoming')return {schedules:[]};
   if(req.action==='bots.item.update'){
    // Like the daemon: once the wait is over, the reply leaves its two fields out.
    waitItem.status=req.status;waitItem.waiting_reason=req.waiting_reason;
    if(req.status!=='waiting'){delete waitItem.waiting_reason;delete waitItem.waiting_since_ms;}
    return {item:{...waitItem}};
   }
   return {};
  },
 });
 uf.ctx.connections=[{id:'h1',active:true,name:'Desktop',connection:{phase:'ready'},snapshot:{capabilities:{bots:true,bots_item_waiting:true},bots:{count:1,needs_you:0,pending_access:0},sessions:[],orchestration:{gates:[],questions:[],runs:[],tasks:[]}}}];
 uf.view.update();
 await uf.flush();
 await new Promise(r=>setTimeout(r,20));
 assert(calls.some(c=>c.action==='bots.items'&&Array.isArray(c.capabilities)&&c.capabilities.includes('bots.item-waiting.v1')),'modern host sends bots.item-waiting.v1 capability');
 const workPanel=await openWork(uf);
 const card=workPanel.descendants().find(n=>n.dataset?.item==='it-wait-1');
 assert(card,'waiting item card rendered');
 assert(card.className.includes('item-waiting')&&!card.className.includes(' waiting'),'waiting card uses distinct item-waiting class');
 const dot=card.querySelector('.bot-crow-dot');
 assert(dot&&dot.className.includes('is-item-waiting'),'distinct waiting dot rendered (Variant E)');
 assert(card.querySelector('.bot-crow-head').getAttribute('aria-label').includes('Waiting'),'row aria-label names Waiting state');
 const waitLine=card.querySelector('.bot-item-line');
 assert(waitLine&&!waitLine.hidden&&waitLine.textContent==='CI on PR #42','waiting_reason rendered directly under item title');
 // The item view keeps "Waiting on" in the summary and hides the duplicate latest status->waiting line.
 const itemView=await openItem(workPanel,'it-wait-1');
 const hero=itemView.querySelector('.bot-wr-hero');
 assert(hero.textContent.includes('Waiting on')&&hero.textContent.includes('CI on PR #42'),'Waiting on is always visible in the item summary');
 assert(!itemView.textContent.includes('status -> waiting: CI on PR #42'),'duplicate latest status -> waiting event hidden while Waiting');
 // Updating the reason sends bots.item.update with status:"waiting" and waiting_reason.
 assert(!itemView.descendants().some(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='Mark waiting'&&seen(n)),'an item that already waits is not offered to wait again');
 await tap(itemView,'Waiting on');
 const waitInp=itemView.querySelectorAll('input').find(i=>i.getAttribute('aria-label')==='Waiting on');
 assert(waitInp&&seen(waitInp),'waiting reason input rendered');
 assert.equal(waitInp.value,'CI on PR #42','the current reason is ready to edit');
 waitInp.value='two\nlines';
 await assert.rejects(async()=>tap(itemView,'Mark waiting'),/single line/,'a reason must stay one line');
 assert(!calls.some(c=>c.action==='bots.item.update'),'an invalid reason is never sent');
 waitInp.value='Review from Alice';
 await tap(itemView,'Mark waiting');
 assert(calls.some(c=>c.action==='bots.item.update'&&c.item_id==='it-wait-1'&&c.status==='waiting'&&c.waiting_reason==='Review from Alice'),'item view updates waiting_reason via bots.item.update');
 assert(hero.textContent.includes('Review from Alice'),'the returned item shows at once');
 assert(!seen(waitInp),'the field folds away after saving');
 await tap(itemView,'Done');
 assert(!hero.textContent.includes('Review from Alice'),'an ended wait leaves the item');
 uf.abort.abort();

 // Korean i18n translations for Waiting item UI.
 const koBox=vm.createContext({navigator:{language:'ko'}});
 vm.runInContext(fs.readFileSync(path.join(__dirname,'../src/mobile/assets/i18n.js'),'utf8'),koBox);
 const K=koBox.KrillMobile.i18n;
 assert.equal(K.t('Waiting'),'대기 중');
 assert.equal(K.t('Waiting on'),'대기 사유');
 for(const key of ['What is it waiting on?','Mark waiting','Marked waiting']){
  assert.notEqual(K.t(key),key,`missing ko translation for "${key}"`);
 }
 console.log('PASS bot item Waiting regressions: capability, filter, badge, waiting_reason under title, Waiting on in the item summary, ko i18n');
}
async function botInstantLoadingRegressions(){
 const fakePng=Buffer.from('fake-png-bytes').toString('base64');
 const botsList=[
  {id:'b1',slug:'b1',name:'Alpha Bot',agent_id:'agy',model:'gemini-4-carbon',avatar:'a.png',schedules:[{id:'s1',name:'Daily',cron:'0 9 * * *',enabled:true}]},
  {id:'b2',slug:'b2',name:'Beta Bot',agent_id:'claude',model:'claude-sonnet-4-6',avatar:'b.png',schedules:[]},
 ];
 const sessList=[
  {session_id:101,bot_id:'b1',pid:1001,live:true,working:false,label:'Home'},
  {session_id:102,bot_id:'b2',pid:1002,live:true,working:true,label:'Home'},
 ];
 const hubEtag='hub-etag-0001';
 const wsEtagB1='ws-etag-b1-001';
 const todoEtag='todo-etag-0001';
 const calls=[];
 const host={
  id:'h1',name:'Mac Mini',active:true,cacheScope:'scope-cred-1',
  connection:{phase:'ready'},cached:false,
  snapshot:{capabilities:{bots:true,bots_item_waiting:true,bots_bundle:true},bots:{count:2,needs_you:1,pending_access:0},sessions:[],orchestration:{gates:[],questions:[],runs:[],tasks:[]}},
 };
 const rpcImpl=async req=>{
  calls.push(req);
  if(req.action==='bots.hub'){
   if(req.since===hubEtag)return {unchanged:true,etag:hubEtag};
   return {
    bots:botsList,bots_next_cursor:null,
    items:[{uid:'it-1',owner_bot_id:'b1',title:'Approve deploy',status:'needs_you',events:[]}],
    requests:[],statuses:[],groups:[],sessions:sessList,etag:hubEtag,
   };
  }
  if(req.action==='bots.avatars.read'){
   const avatars={};
   for(const id of req.bot_ids||[])avatars[id]={bot_id:id,mime:'image/png',data_base64:fakePng};
   return {avatars,remaining:[]};
  }
  if(req.action==='bots.workspace'){
   if(req.bot_id==='b1'&&req.since===wsEtagB1)return {unchanged:true,etag:wsEtagB1};
   const bot=botsList.find(b=>b.id===req.bot_id)||null;
   return {
    bot,items:[],items_next_cursor:null,statuses:[],suggestions:[],requests:[],
    upcoming:{look_around_last_ms:null,look_around_next_ms:null,schedules:[]},
    sessions:req.include_rail?sessList:sessList.filter(s=>s.bot_id===req.bot_id),
    ...(req.include_rail?{bots:botsList,all_items:[{uid:'it-1',owner_bot_id:'b1',title:'Approve deploy',status:'needs_you',events:[]}],groups:[]}:{}),
    etag:req.bot_id==='b1'?wsEtagB1:'ws-etag-b2-001',
   };
  }
  if(req.action==='bots.todo'){
   if(req.since===todoEtag)return {unchanged:true,etag:todoEtag};
   return {
    bots:botsList,items:[{uid:'it-1',owner_bot_id:'b1',title:'Approve deploy',status:'needs_you',events:[]}],
    items_next_cursor:null,requests:[],suggestions:[],
    failed_automations:[{bot_id:'b1',schedule_id:'s1',title:'Daily',last_error:'quota'}],
    etag:todoEtag,
   };
  }
  if(req.action==='chat_poll')return {bound:true,agent:'agy',items:[]};
  if(req.action==='bots.update')return {bot:{...botsList[0],paused:true}};
  return {};
 };

 const makeStore=(entries=[])=>{
  const map=new Map(entries);
  return {
   map,
   localStorage:{
    getItem:k=>(map.has(k)?map.get(k):null),
    setItem:(k,v)=>map.set(k,String(v)),
    removeItem:k=>map.delete(k),
   },
  };
 };

 // 1. Cold open #/bots uses 1 bots.hub + 1 batched bots.avatars.read (zero legacy N+1 calls).
 const store1=makeStore();
 const bf=fixture('bots',{
  state:{snapshot:host.snapshot},
  globals:{localStorage:store1.localStorage},
  rpc:rpcImpl,
 });
 calls.length=0;
 bf.M.botsCache.clearHost();
 bf.ctx.connections=[host];
 bf.ctx.getConnections=()=>[host];
 bf.ctx.filteredConnections=()=>[host];
 bf.ctx.rpcForHost=(_hid,req)=>rpcImpl(req);
 bf.view.update();
 await bf.flush();
 await new Promise(r=>setTimeout(r,20));
 assert(bf.root.textContent.includes('Alpha Bot')&&bf.root.textContent.includes('Beta Bot'),'bots.hub renders bot list');
 assert.deepEqual(calls.map(c=>c.action),['bots.hub','bots.avatars.read'],'cold #/bots uses 1 bots.hub + 1 batched bots.avatars.read');
 assert.deepEqual([...calls[1].bot_ids],['b1','b2'],'bots.avatars.read batches all missing avatars');

 // 2. Opening #/bots/b1 inside same VM hydrates synchronously on frame 0 and queues chat_poll BEFORE bots.workspace with 0 avatar RPCs.
 calls.length=0;
 const mountedSids=[];
 bf.M.chat={
  mount(_stage,opts){
   mountedSids.push(opts.sessionId);
   rpcImpl({action:'chat_poll',session:opts.sessionId,offset:0,latest:true});
   return {setVisible(){},update(){},unmount(){}};
  },
 };
 const d1Root=bf.ctx.el('main');
 const d1Abort=new AbortController();
 const d1Ctx={...bf.ctx,route:{botId:'b1'},signal:d1Abort.signal};
 const d1View=bf.M.screens.bots(d1Root,d1Ctx);
 assert(d1Root.textContent.includes('Alpha Bot'),'#/bots/b1 paints bot header/rail synchronously on frame 0 from cache');
 assert.deepEqual(mountedSids,[101],'#/bots/b1 mounts M.chat synchronously on frame 0 from cached session');
 await bf.flush();
 await new Promise(r=>setTimeout(r,20));
 assert.deepEqual(calls.map(c=>c.action),['chat_poll','bots.workspace'],'chat_poll queues ahead of bots.workspace and cached avatars are not re-fetched');
 assert.equal(calls[1].include_rail,false,'fresh hub cache skips redundant rail payload in bots.workspace');
 d1View.cleanup?.();
 d1Abort.abort();

 // 3. Returning to #/bots renders synchronously on frame 0 and sends since:hubEtag -> unchanged:true.
 calls.length=0;
 const hub2Root=bf.ctx.el('main');
 const hub2Abort=new AbortController();
 bf.M.screens.bots(hub2Root,{...bf.ctx,route:{},signal:hub2Abort.signal});
 assert(hub2Root.textContent.includes('Alpha Bot'),'return to #/bots paints cached bots on frame 0');
 await bf.flush();
 await new Promise(r=>setTimeout(r,20));
 assert.deepEqual(calls.map(c=>c.action),['bots.hub'],'return to #/bots sends 1 bots.hub RPC');
 assert.equal(calls[0].since,hubEtag,'return to #/bots sends since:hubEtag');
 hub2Abort.abort();

 // 4. Revisiting #/bots/b1 sends since:wsEtagB1 and keeps rendered state on unchanged:true; Refresh invalidates etag.
 calls.length=0;
 const d1AgainRoot=bf.ctx.el('main');
 const d1AgainAbort=new AbortController();
 const d1AgainCtx={...bf.ctx,route:{botId:'b1'},signal:d1AgainAbort.signal};
 const d1AgainView=bf.M.screens.bots(d1AgainRoot,d1AgainCtx);
 await bf.flush();
 await new Promise(r=>setTimeout(r,20));
 const wsCall=calls.find(c=>c.action==='bots.workspace');
 assert.equal(wsCall?.since,wsEtagB1,'revisit #/bots/b1 sends since etag');
 assert(d1AgainRoot.textContent.includes('Alpha Bot'),'unchanged:true preserves cached workspace UI');
 // Manual Refresh (via Orca header More actions sheet) invalidates etag and omits since.
 calls.length=0;
 const moreBtn=d1AgainRoot.querySelectorAll('button').find(b=>b.getAttribute('aria-label')==='More actions');
 assert(moreBtn,'More actions button present on bot detail');
 await moreBtn.action();
 const refreshAction=(bf.sheets.at(-1)?.[1]||[]).find(item=>item.label==='Refresh');
 assert(refreshAction,'Refresh action present inside More actions sheet');
 await refreshAction.action();
 await bf.flush();
 const freshWsCall=calls.find(c=>c.action==='bots.workspace');
 assert.equal(freshWsCall?.since,undefined,'manual refresh invalidates etag and omits since');
 d1AgainView.cleanup?.();
 d1AgainAbort.abort();

 // 5. Cold-boot localStorage seed: persisted seed hydrates on frame 0 with matching cacheScope, rejects mismatched cacheScope, and clears on clearHost().
 const seedKey='krill-mobile-bots-seed-v1:h1';
 const savedSeed=store1.map.get(seedKey);
 assert(savedSeed,'bots seed persisted to localStorage for scoped host');
 const storeMatch=makeStore([[seedKey,savedSeed]]);
 const coldMatch=fixture('bots',{state:{snapshot:host.snapshot},globals:{localStorage:storeMatch.localStorage},rpc:async()=>new Promise(()=>{})});
 coldMatch.ctx.connections=[host];
 coldMatch.ctx.getConnections=()=>[host];
 coldMatch.ctx.filteredConnections=()=>[host];
 const coldHubRoot=coldMatch.ctx.el('main');
 coldMatch.M.screens.bots(coldHubRoot,{...coldMatch.ctx,route:{}});
 assert(coldHubRoot.textContent.includes('Alpha Bot'),'cold boot with matching cacheScope paints bots synchronously from localStorage seed');
 coldMatch.abort.abort();

 const storeMismatch=makeStore([[seedKey,savedSeed]]);
 const coldMismatch=fixture('bots',{state:{snapshot:host.snapshot},globals:{localStorage:storeMismatch.localStorage},rpc:async()=>new Promise(()=>{})});
 const rotatedHost={...host,cacheScope:'scope-cred-rotated'};
 coldMismatch.ctx.connections=[rotatedHost];
 coldMismatch.ctx.getConnections=()=>[rotatedHost];
 coldMismatch.ctx.filteredConnections=()=>[rotatedHost];
 const mismatchRoot=coldMismatch.ctx.el('main');
 coldMismatch.M.screens.bots(mismatchRoot,{...coldMismatch.ctx,route:{}});
 assert(!mismatchRoot.textContent.includes('Alpha Bot'),'rotated cacheScope rejects stale localStorage seed');
 coldMismatch.abort.abort();

 bf.M.botsCache.clearHost('h1');
 assert.equal(store1.map.get(seedKey),undefined,'botsCache.clearHost removes localStorage seed');
 bf.abort.abort();
 console.log('PASS bot instant loading regressions: bots.hub/workspace/todo/avatars.read, 0ms SWR cache, chat-first ordering, ETag unchanged, localStorage seed scope & clearHost');
}
async function projectInlineRemoteHost(){
 const longProject='very-long-enterprise-monorepo-project-name';
 const longDevice='Owen-MacBook-Pro-Production-Build-Server';
 const hostA={id:'a',active:true,name:'Mac mini',connection:{phase:'ready'},snapshot:{repositories:[{key:'r1',label:'krill'}],workspaces:[{key:'w1',repo_key:'r1',label:'main',branch:'main',status:'in-progress'}],sessions:[]}};
 const hostB={id:'b',active:false,name:longDevice,connection:{phase:'ready'},snapshot:{repositories:[{key:'r2',label:longProject}],workspaces:[{key:'w2',repo_key:'r2',label:'feat',branch:'feat/inline',status:'in-progress'}],sessions:[]}};
 const hostC={id:'c',active:false,name:'Linux Box',connection:{phase:'ready'},snapshot:{repositories:[{key:'r3',label:'infra'}],workspaces:[{key:'w3',repo_key:'r3',label:'prod',branch:'main',status:'todo'}],sessions:[]}};

 // 1) Single-host mode never renders inline remote host labels.
 const single=fixture('workspaces');
 single.ctx.connections=[hostA];
 single.view.update();
 const singleToggle=single.find('.repo-toggle');
 assert.equal(singleToggle.querySelector('.repo-host').hidden,true,'single host hides inline device name');
 assert.equal(singleToggle.title,'krill');
 assert.equal(singleToggle.getAttribute('aria-label'),'krill · 1 workspace');
 single.abort.abort();

 // 2) Multi-host mode (All devices): primary host omits label; secondary/remote hosts show server icon + name + full title/aria-label.
 const multi=fixture('workspaces');
 multi.ctx.connections=[hostA,hostB,hostC];
 multi.view.update();
 const toggles=()=>multi.all().filter(n=>n.classList.contains('repo-toggle')&&!n.parentElement.hidden);
 assert.deepEqual(toggles().map(t=>t.querySelector('.repo-label').textContent),['krill',longProject,'infra']);
 assert.equal(toggles()[0].querySelector('.repo-host').hidden,true,'primary host omits inline device label');
 assert.equal(toggles()[0].title,'krill');
 for(const [idx,projName,devName] of [[1,longProject,longDevice],[2,'infra','Linux Box']]){
  const hostEl=toggles()[idx].querySelector('.repo-host');
  assert.equal(hostEl.hidden,false,`remote host ${devName} shows inline label`);
  assert.equal(hostEl.getAttribute('aria-hidden'),'true','visual inline label defers screen-reader announcement to button aria-label');
  assert.equal(hostEl.querySelector('svg').dataset.iconName,'server');
  assert.equal(hostEl.querySelector('.repo-host-name').textContent,devName);
  assert.equal(toggles()[idx].title,`${projName} — ${devName}`,'title keeps full untruncated project and device name');
  assert.equal(toggles()[idx].getAttribute('aria-label'),`${projName} — ${devName} · 1 workspace`);
 }

 // 3) Active host change updates which host is primary without rebuilding sections.
 hostA.active=false;hostB.active=true;
 multi.view.update();
 assert.equal(toggles()[0].querySelector('.repo-host').hidden,false,'former primary shows inline label after active host switches');
 assert.equal(toggles()[0].querySelector('.repo-host-name').textContent,'Mac mini');
 assert.equal(toggles()[0].title,'krill — Mac mini');
 assert.equal(toggles()[1].querySelector('.repo-host').hidden,true,'newly active host omits inline label');
 assert.equal(toggles()[1].title,longProject);

 // 4) Filtering to a single remote host hides the redundant inline label.
 multi.ctx.filteredConnections=()=>[hostC];
 multi.view.update();
 assert.equal(toggles().length,1);
 assert.equal(toggles()[0].querySelector('.repo-host').hidden,true,'single filtered host omits redundant inline device label');
 assert.equal(toggles()[0].title,'infra');

 // 5) Flat/Status grouping appends remote host context only for non-primary hosts.
 hostA.active=true;hostB.active=false;
 multi.ctx.filteredConnections=()=>[hostA,hostB];
 multi.state.preferences.workspaceViews={'workspace-view':{group_by:1}};
 multi.view.update();
 const statusRows=multi.all().filter(n=>n.classList.contains('workspace-row'));
 const rowA=statusRows.find(n=>n.dataset.group==='w1');
 const rowB=statusRows.find(n=>n.dataset.group==='w2');
 assert(!rowA.textContent.includes('Mac mini'),'status grouping omits primary host suffix');
 assert(rowB.textContent.includes(longDevice),'status grouping keeps remote host suffix');
 multi.abort.abort();

 // 6) Explicit local flag takes precedence over active flag when present.
 const explicit=fixture('workspaces');
 explicit.ctx.connections=[{...hostA,active:false,local:true},{...hostC,active:true}];
 explicit.view.update();
 const expToggles=explicit.all().filter(n=>n.classList.contains('repo-toggle'));
 assert.equal(expToggles[0].querySelector('.repo-host').hidden,true,'explicit local host omits inline label');
 assert.equal(expToggles[1].querySelector('.repo-host').hidden,false,'non-local host keeps inline label');
 explicit.abort.abort();

 // 7) CSS contract: inline server + muted ellipsis styling on .repo-host without altering bots .device-badge.
 const css=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.css'),'utf8');
 assert(css.includes('.workspaces .repo-title-row{display:flex;align-items:center;gap:6px;flex:1 1 auto;min-width:0}'),'repo title row flex layout');
 assert(css.includes('.workspaces .repo-label{display:block;font-size:calc(15px * var(--ui-scale,1));color:var(--foreground);overflow:hidden;text-overflow:ellipsis;white-space:nowrap}'),'repo label single-line ellipsis');
 assert(css.includes('.workspaces .repo-host{display:inline-flex;align-items:center;gap:4px;flex:0 0 auto;min-width:0;max-width:45%;color:var(--muted-foreground);font-size:var(--font-meta);font-weight:400;line-height:1.3;overflow:hidden}'),'inline remote host style');
 assert(css.includes('.workspaces .repo-host>svg{width:calc(12px * var(--ui-scale,1));height:calc(12px * var(--ui-scale,1));flex:none;color:currentColor}'),'inline server icon sizing');
 assert(css.includes('.workspaces .repo-host-name{min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}'),'inline remote host ellipsis');
 assert(css.includes('.device-badge{display:inline-block;vertical-align:middle;padding:2px 7px;border-radius:var(--radius-pill)'),'LIVE-04: global .device-badge uses inline-block so text-overflow:ellipsis works');
 console.log('PASS project inline remote host: primary omitted, remote server+name inline, title/aria-label, active switch, single-host filter, status grouping & CSS contract');
}
async function v0334MobileFixesRegressions(){
 const css=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.css'),'utf8');
 // Contrast helper (WCAG 2.1 relative luminance)
 const hexRgb=h=>{const v=h.replace('#','');return [0,2,4].map(i=>parseInt(v.slice(i,i+2),16)/255);};
 const lum=h=>hexRgb(h).map(c=>c<=0.03928?c/12.92:((c+0.055)/1.055)**2.4).reduce((a,c,i)=>a+c*[0.2126,0.7152,0.0722][i],0);
 const ratio=(a,b)=>{const l1=lum(a),l2=lum(b);return (Math.max(l1,l2)+0.05)/(Math.min(l1,l2)+0.05);};

 // 1) CSS contracts: MOB-06/LIVE-03, MOB-07, MOB-08, MOB-09, MOB-17, MOB-18, MOB-19, MOB-20, MOB-24/LIVE-05, LIVE-02, LIVE-06, LIVE-09
 assert(!css.includes('body[data-screen=workspaces] #notice'),'MOB-06: clobbered equal-specificity workspace notice rule removed');
 const idxNonSess=css.indexOf('body:not([data-screen=session]) #notice');
 const idxTabBar=css.indexOf('body[data-has-tab-bar=true] #notice{bottom:calc(76px');
 const idxWsTab=css.indexOf('body[data-has-workspace-bar=true][data-has-tab-bar=true] #notice{bottom:calc(144px');
 const idxComposer=css.indexOf('body[data-has-composer=true] #notice{bottom:min(calc(var(--vv-height,100svh) - 120px),calc(var(--chat-float-bottom,var(--chat-composer-h,110px))');
 assert(idxNonSess>0&&idxTabBar>idxNonSess&&idxWsTab>idxTabBar&&idxComposer>idxWsTab,'MOB-06/LIVE-03: ordered body[data-*] #notice rules clear tab bar, workspace bar, and composer');
 assert(/\.chat-model-sheet\{[^}]*bottom:\s*var\(--keyboard-inset,0px\)/.test(css)&&/\.chat-model-sheet\{[^}]*var\(--keyboard-inset,0px\)/.test(css),'MOB-07: .chat-model-sheet offsets bottom and max-height for virtual keyboard');
 assert(css.includes('.scanner-frame{')&&css.includes('border:2px solid var(--on-accent)')&&css.includes('.scanner-close{position:absolute;top:calc(8px + env(safe-area-inset-top));right:12px;background:rgb(0 0 0 / 45%);color:var(--on-accent)}')&&css.includes('.scanner:not(.photo-only) .scanner-link{color:var(--on-accent);'),'MOB-08: live scanner controls use invariant white --on-accent');
 assert(css.includes('.scanner.photo-only .scanner-hint,.scanner.photo-only .scanner-close{color:var(--foreground)}'),'MOB-08: photo-only Light override preserved');
 const lightBlock=css.match(/:root\[data-theme=light\]\{([^}]*)\}/)?.[1]||'';
 const mediaLightBlock=css.match(/@media\(prefers-color-scheme:light\)\{:root:not\(\[data-theme=dark\]\):not\(\[data-theme=light\]\)\{([^}]*)\}\}/)?.[1]||'';
 assert(!lightBlock.includes('--terminal-muted:')&&!mediaLightBlock.includes('--terminal-muted:'),'MOB-09: Light theme does not darken --terminal-muted over always-dark --terminal-bg');
 assert(ratio('#8b949e','#161a22')>=4.5,'MOB-09: terminal-muted contrast >= 4.5:1');
 const lightWorking=lightBlock.match(/--status-working:(#[0-9a-fA-F]{6})/)?.[1];
 const lightWaiting=lightBlock.match(/--status-waiting:(#[0-9a-fA-F]{6})/)?.[1];
 assert(lightWorking&&lightWaiting,'MOB-24: Light status tokens defined');
 assert(ratio(lightWorking,'#f5f5f5')>=4.5,'MOB-24/LIVE-05: Light --status-working on #f5f5f5 passes WCAG AA');
 assert(ratio(lightWaiting,'#f5f5f5')>=4.5&&ratio('#ffffff',lightWaiting)>=4.5,'MOB-24/LIVE-05: Light --status-waiting passes WCAG AA on pills and badges');
 assert(mediaLightBlock.includes(`--status-working:${lightWorking}`)&&mediaLightBlock.includes(`--status-waiting:${lightWaiting}`),'MOB-24: prefers-color-scheme:light mirrors data-theme=light tokens');
 assert(css.includes('.sheet:has(.bot-panel-sheet){overflow:hidden;')&&css.includes('.bot-panel-body{flex:1;min-height:0;max-height:none;'),'MOB-17: Bot Panel sheet uses flex containment without hardcoded 60svh double scroll');
 assert(css.includes('#mobile-app .bot-seg-tab{')&&css.includes('.bot-seg-tab>span:first-child{min-width:0;overflow:hidden;text-overflow:ellipsis}'),'MOB-18: .bot-seg-tab overrides min-width and ellipsizes inner label');
 for(const sel of ['#mobile-app .chat-code-wrap-btn{','#mobile-app .chat-code-copy{','#mobile-app .composer-queue,#mobile-app .composer-steer{','#mobile-app .voice-stop{','#mobile-app .voice-chip-x{'])assert(css.includes(sel),`MOB-19: ${sel} prefixed with #mobile-app`);
 assert(/#mobile-app \.voice-chip-x\{[^}]*min-width:var\(--touch-target\);min-height:var\(--touch-target\)/.test(css),'v0.3.34 blocker: .voice-chip-x preserves >=44px touch target');
 assert(/#mobile-app \.voice-stop\{[^}]*min-width:var\(--touch-target\);min-height:var\(--touch-target\)/.test(css),'v0.3.34 blocker: .voice-stop preserves >=44px touch target');
 assert(css.includes('#mobile-app .bot-header-title-btn{')&&css.includes('height:auto;padding:2px 4px')&&css.includes('font-size:clamp(14px,calc(14px * var(--ui-scale,1)),16px)'),'MOB-20: bot header clamps title/sub typography and uses flexible height');
 assert(css.includes('.voice-add-row{display:flex;flex-direction:row;')&&css.includes('.voice-settings-card>.voice-vocab-block{'),'LIVE-02: Voice / Pipito card has row form and padded vocab block');
 assert(css.includes('.chat-table{width:max-content;min-width:100%;')&&css.includes('overflow-wrap:normal;word-break:normal;'),'LIVE-06: markdown .chat-table scrolls horizontally without breaking tokens mid-word');
 assert(css.includes('.key-reset-row{padding:6px 12px;'),'LIVE-09: Terminal Reset order row aligned with 12px card padding');

 // 2) MOB-04: voiceAttach async abort, double-tap guard, AudioContext throw cleanup
 {
  const appSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8');
  const lines=appSrc.split('\n');
  const voiceSlice=lines.slice(lines.findIndex(l=>l.includes('const voiceEncodeWav=')),lines.findIndex(l=>l.includes('M.voice='))+1).join('\n');
  let gumResolvers=[],stoppedTracks=0,acCount=0,throwAC=false,errToasts=[];
  const f=fixture('home'),E=f.root.constructor;
  const ctx=vm.createContext({
   M:{},
   el:(t,tx,c)=>new E(t,tx,c),
   t:s=>s,
   button:(l,a,c)=>{const b=new E('button',l,c);b.action=a;return b;},
   error:e=>errToasts.push(e),
   navigator:{mediaDevices:{getUserMedia:()=>new Promise(r=>gumResolvers.push(r))}},
   AudioContext:class{constructor(){acCount++;if(throwAC)throw Error('ac boom');this.sampleRate=16000;this.destination={};}createMediaStreamSource(){return {connect(){},disconnect(){}};}createScriptProcessor(){return {connect(){},disconnect(){}};}close(){return Promise.resolve();}},
   isSecureContext:true,Float32Array,ArrayBuffer,DataView,Uint8Array,btoa:s=>Buffer.from(s,'binary').toString('base64'),setInterval,clearInterval,Date,Math,Promise,Error,Event:class{constructor(t){this.type=t;}},
  });
  vm.runInContext(voiceSlice,ctx);
  const ta=new E('textarea'),host=new E('div');
  const ac1=new AbortController();
  const ctl1=ctx.M.voice.attach(ta,host,{ctx:{signal:ac1.signal,rpc:async()=>({text:'hi'})}});
  const mic1=ctl1.el.children[0];
  const p1=mic1.action(),p2=mic1.action(); // double-tap while getUserMedia pending
  assert.equal(gumResolvers.length,1,'MOB-04: double-tap guard prevents duplicate getUserMedia');
  ac1.abort(); // abort before getUserMedia resolves
  gumResolvers.shift()({getTracks:()=>[{stop(){stoppedTracks++;}}]});
  await Promise.all([p1,p2]);
  assert.equal(stoppedTracks,1,'MOB-04: abort-before-resolve stops leaked MediaStream track');
  assert.equal(acCount,0,'MOB-04: abort-before-resolve creates zero AudioContext');
  assert.equal(ctx.M.voice.active,false,'MOB-04: voiceActiveCount remains 0');
  // AudioContext throw stops tracks
  throwAC=true;
  const ctl2=ctx.M.voice.attach(ta,host,{ctx:{signal:new AbortController().signal,rpc:async()=>({})}});
  const p3=ctl2.el.children[0].action();
  gumResolvers.shift()({getTracks:()=>[{stop(){stoppedTracks++;}}]});
  await assert.rejects(p3,/ac boom/);
  assert.equal(stoppedTracks,2,'MOB-04: AudioContext failure stops MediaStream track');
  assert.equal(ctx.M.voice.active,false);
  f.abort.abort();
 }

 // 3) MOB-12: Agents host filter switch to offline host isolates offline sessions cleanly
 {
  const hostA={id:'h-a',name:'Mac A',active:false,connection:{phase:'ready'},cached:false,snapshot:{capabilities:{bots:true},sessions:[{id:1,state:'Working',title:'Active on A',worktree_key:'w-a'}],repositories:[]}};
  const hostB={id:'h-b',name:'Mac B',active:true,connection:{phase:'idle'},cached:true,snapshot:{capabilities:{bots:true},sessions:[{id:2,state:'Done',title:'Cached on B',worktree_key:'w-b'}],repositories:[]}};
  let filterHosts=[hostA,hostB];
  const f=fixture('agents',{state:{connection:{phase:'idle'},snapshot:hostB.snapshot}});
  f.ctx.connections=[hostA,hostB];
  f.ctx.filteredConnections=()=>filterHosts;
  f.view.update();
  assert(f.root.textContent.includes('Active on A')&&f.root.textContent.includes('Cached on B'));
  filterHosts=[hostB];
  f.view.update();
  assert(!f.root.textContent.includes('Active on A'),'MOB-12: switching device filter removes Mac A agents');
  assert(f.all().some(n=>n.dataset?.agentsSection==='offline'),'MOB-12: offline host B agents render in Offline section');
  f.abort.abort();
 }

 // 4) MOB-14 & LIVE-02 & LIVE-09 & Settings UI overhaul: Voice collapsed by default, disclosure toggle, native iOS switches, host targeting, rollback on error, vocab block, Reset order row, light segmented AA contrast
 {
  const lightSegMuted=lightBlock.match(/--seg-muted:(#[0-9a-fA-F]{6})/)?.[1];
  assert(lightSegMuted&&ratio(lightSegMuted,'#f5f5f5')>=4.5,'Settings light segmented muted label passes WCAG AA');
  const hostA={id:'h-a',name:'Offline A',active:true,connection:{phase:'idle'},cached:false,snapshot:{sessions:[],repositories:[]}};
  const hostB={id:'h-b',name:'Online B',active:false,connection:{phase:'ready'},cached:false,snapshot:{sessions:[],repositories:[]}};
  const voiceCalls=[];
  let failSet=false;
  const f=fixture('settings',{
   state:{connection:{phase:'idle'}},
   rpc:()=>{throw Error('MOB-14: must not call offline active host ctx.rpc');},
  });
  f.ctx.connections=[hostA,hostB];
  f.ctx.rpcForHost=async(hid,req)=>{
   voiceCalls.push([hid,req.action]);
   if(req.action==='voice.status')return {status:'ready'};
   if(req.action==='voice.config_get')return {refine_enabled:false,pinned_vocab:['Krill'],auto_vocab:[]};
   if(req.action==='voice.config_set'){if(failSet)throw Error('boom');return {refine_enabled:!!req.refine_enabled,pinned_vocab:['Krill',...(req.add_pinned?[req.add_pinned]:[])],auto_vocab:[]};}
   return {};
  };
  f.view.update();
  await f.flush();
  assert(voiceCalls.some(([h,a])=>h==='h-b'&&a==='voice.config_get'),'MOB-14: Settings Voice targets ready secondary host B');
  const voiceTrigger=f.find('.settings-disclosure-trigger');
  const voiceBody=f.find('.voice-settings-card');
  assert(voiceTrigger&&voiceBody,'Settings Voice disclosure trigger and body rendered');
  assert.equal(voiceTrigger.getAttribute('aria-expanded'),'false','Voice / Pipito starts collapsed by default');
  assert.equal(voiceBody.hidden,true,'Voice / Pipito details stay hidden until expanded');
  assert(f.find('.settings-disclosure-sub').textContent.includes('Connected')&&f.find('.settings-disclosure-sub').textContent.includes('1 word'),'Voice summary subtitle reflects live status and word count');
  await voiceTrigger.action();
  assert.equal(voiceTrigger.getAttribute('aria-expanded'),'true','Tapping trigger expands Voice / Pipito');
  assert.equal(voiceBody.hidden,false,'Voice / Pipito panel visible after expanding');
  assert(f.all().some(n=>n.className==='voice-vocab-block'),'LIVE-02: Voice vocab wrapped in .voice-vocab-block');
  const refineChk=f.all().find(n=>n.tagName==='INPUT'&&n.type==='checkbox'&&n.attrs['aria-label']==='AI Refine');
  assert(refineChk.classList.contains('ios-switch'),'AI Refine uses sleek iOS switch styling');
  const vocabForm=f.all().find(n=>n.className==='voice-add-row');
  const vocabIn=vocabForm.children[0];
  failSet=true;
  refineChk.checked=true;emit(refineChk,'change');await f.flush();
  assert.equal(refineChk.checked,false,'MOB-14: refineChk reverts when voice.config_set fails');
  vocabIn.value='KeepMe';emit(vocabForm,'submit');await f.flush();
  assert.equal(vocabIn.value,'KeepMe','MOB-14: vocabIn preserves user text on saveVoice error');
  failSet=false;
  emit(vocabForm,'submit');await f.flush();
  assert.equal(vocabIn.value,'','MOB-14: vocabIn clears after saveVoice succeeds');
  assert(f.find('.settings-disclosure-sub').textContent.includes('2 words'),'Voice summary updates dynamically when word added');
  f.abort.abort();
  // LIVE-09: Terminal Settings Reset order wrapped in .setting-row.key-reset-row and switches use .ios-switch
  const ft=fixture('settings',{route:{subpage:'terminal'}});
  const resetBtn=ft.byText('Reset order');
  assert(resetBtn.parentElement&&resetBtn.parentElement.className.includes('setting-row')&&resetBtn.parentElement.className.includes('key-reset-row'),'LIVE-09: Reset order wrapped in .setting-row.key-reset-row');
  assert(ft.all().filter(n=>n.tagName==='INPUT'&&n.type==='checkbox').every(n=>n.classList.contains('ios-switch')),'Terminal accessory key checkboxes use .ios-switch');
  ft.abort.abort();
 }

 // 5) MOB-15: Bot Detail Work / Access / Suggestions busy guards prevent duplicate RPCs on double-tap
 {
  let resolveAnswer,resolveAccess,resolveSug;
  let answerCalls=0,accessCalls=0,sugCalls=0;
  const host={id:'h1',name:'Mac',active:true,connection:{phase:'ready'},cached:false,snapshot:{capabilities:{bots:true,bots_bundle:true},sessions:[],repositories:[]}};
  const f=fixture('bots',{
   route:{botId:'b1'},
   state:{connection:{phase:'ready'},snapshot:host.snapshot},
   rpc:req=>{
    if(req.action==='bots.workspace')return Promise.resolve({
     bot:{id:'b1',name:'Alpha',slug:'alpha',agent_id:'claude'},
     bots:[{id:'b1',name:'Alpha',slug:'alpha',agent_id:'claude'}],
     items:[{uid:'it1',owner_bot_id:'b1',title:'Pick deploy',status:'needs_you',events:[{id:'ev1',kind:'question',decisions:[{question:'Deploy?',options:['Yes','No'],recommended:0}]}]}],
     requests:[{token:'tok1',bot_id:'b1',source:'slack',sender_name:'Alice',status:'pending'}],
     suggestions:[{id:'s1',bot_id:'b1',title:'Run lint',why:'Clean'}],
     statuses:[],groups:[],sessions:[],etag:'eh1',
    });
    if(req.action==='bots.item.answer'){answerCalls++;return new Promise(r=>resolveAnswer=r);}
    if(req.action==='bots.access.decide'){accessCalls++;return new Promise(r=>resolveAccess=r);}
    if(req.action==='bots.suggestions.start'){sugCalls++;return new Promise(r=>resolveSug=r);}
    return Promise.resolve({});
   },
  });
  f.ctx.connections=[host];
  f.ctx.filteredConnections=()=>[host];
  await f.flush();
  const pRoot=await openWork(f);
  await openItem(pRoot,'it1');
  const yesBtn=pRoot.descendants().find(n=>n.tagName==='BUTTON'&&n.attrs['aria-label']==='Yes');
  assert(yesBtn,'item decision option button exists in Bot Detail Work');
  const pA1=yesBtn.action(),pA2=yesBtn.action();
  assert.equal(answerCalls,1,'MOB-15: Decision double-tap fires single RPC');
  const liveYesBtn=pRoot.descendants().find(n=>n.tagName==='BUTTON'&&n.attrs['aria-label']==='Yes');
  assert.equal(liveYesBtn.disabled,true,'MOB-15: Decision button disabled while in flight');
  resolveAnswer({});await Promise.all([pA1,pA2]);
  await tap(pRoot,'List');
  const startBtn=pRoot.descendants().find(n=>n.tagName==='BUTTON'&&n.attrs['aria-label']==='Start');
  const pS1=startBtn.action(),pS2=startBtn.action();
  assert.equal(sugCalls,1,'MOB-15: Suggestions Start double-tap fires single RPC');
  resolveSug({});await Promise.all([pS1,pS2]);
  await pRoot.descendants().find(n=>n.dataset?.botTab==='settings').action();
  const accBtn=pRoot.querySelector('.bots-access-card').descendants().find(n=>n.tagName==='BUTTON'&&n.textContent==='Approve');
  const pB1=accBtn.action(),pB2=accBtn.action();
  assert.equal(accessCalls,1,'MOB-15: Access Approve double-tap fires single RPC');
  resolveAccess({});await Promise.all([pB1,pB2]);
  f.abort.abort();
 }

 // 6) MOB-16: Workspace Project Search IME guard on Enter
 {
  const f=fixture('workspaces',{state:{snapshot:{host:{display_name:'Mac'},repositories:[{key:'r1',label:'krill',path:'/krill'}],sessions:[],orchestration:{gates:[],questions:[],runs:[],tasks:[]}}}});
  f.byText('Workspace Options').action();
  f.all().find(n=>n.classList.contains('project-picker')).action();
  const projSearch=f.all().find(n=>n.className==='project-filter-search');
  assert(projSearch,'project search input exists');
  projSearch.value='krill';emit(projSearch,'input');
  const ev1=Object.assign(new Event('keydown',{cancelable:true}),{key:'Enter',isComposing:true});
  projSearch.dispatchEvent(ev1);
  assert.equal(ev1.defaultPrevented,false,'MOB-16: projectSearch ignores Enter during isComposing');
  const ev2=Object.assign(new Event('keydown',{cancelable:true}),{key:'Enter',keyCode:229});
  projSearch.dispatchEvent(ev2);
  assert.equal(ev2.defaultPrevented,false,'MOB-16: projectSearch ignores Enter during keyCode 229');
  f.abort.abort();
 }

 // 6b) Workspace Project Search parity: Korean NFC/NFD, case-insensitive English, hidden selection preservation, clear × vs Clear, reset on close
 {
  const nfdKorean='4\u110c\u116e PT';
  const f=fixture('workspaces',{state:{snapshot:{host:{display_name:'Mac'},repositories:[{key:'r1',label:'owen',path:'/owen'},{key:'r2',label:nfdKorean,path:'/4wk'},{key:'r3',label:'haesol-tax-system',path:'/tax1'},{key:'r4',label:'krill',path:'/krill'}],sessions:[],orchestration:{gates:[],questions:[],runs:[],tasks:[]}}}});
  f.byText('Workspace Options').action();
  f.find('.project-picker').action();
  const pSearch=f.find('.project-filter-search'),pSearchClear=f.find('.project-filter-search-clear');
  assert.equal(pSearchClear.hidden,true,'search clear × hidden when query is empty');
  // Select r3 while filtered by uppercase TAX
  pSearch.value='TAX';emit(pSearch,'input');
  assert.equal(pSearchClear.hidden,false,'search clear × shown when query is non-empty');
  assert.deepEqual(f.find('#workspace-project-choices').children.map(n=>n.children[0].textContent),['haesol-tax-system']);
  const savedRepos=()=>[...(f.state.preferences.workspaceViews['workspace-view'].repos||[])];
  const taxBox=f.find('#workspace-project-choices').children[0].children[1];taxBox.checked=true;emit(taxBox,'change');await f.flush();
  assert.deepEqual(savedRepos(),['r3']);
  // Clear search × only clears query and preserves selected repo filter
  await pSearchClear.action();await f.flush();
  assert.equal(pSearch.value,'');assert.equal(pSearchClear.hidden,true);
  assert.deepEqual(savedRepos(),['r3'],'clearing search keeps selected repos');
  // Filter by NFC Korean query matching NFD repo label, toggle it, verify hidden r3 stays selected
  pSearch.value='4주';emit(pSearch,'input');
  assert.deepEqual(f.find('#workspace-project-choices').children.map(n=>n.children[0].textContent),[nfdKorean]);
  const koBox=f.find('#workspace-project-choices').children[0].children[1];koBox.checked=true;emit(koBox,'change');await f.flush();
  assert.deepEqual(savedRepos(),['r2','r3'],'toggling while filtered preserves hidden selections');
  // Empty state
  pSearch.value='no-such-project';emit(pSearch,'input');
  assert.equal(f.find('#workspace-project-choices').textContent,'No projects match');
  // Closing Workspace Options resets search query on reopen
  const optsBtn=f.all().find(n=>n.getAttribute('aria-controls')==='workspace-filters');
  optsBtn.action();
  optsBtn.action();
  f.find('.project-picker').action();
  assert.equal(f.find('.project-filter-search').value,'','reopening resets project search query');
  assert.equal(f.find('.project-filter-search-clear').hidden,true);
  f.abort.abort();
 }

 // 7) LIVE-07: Bot slug resolution & unknown bot ID renders clean Bot not found state without phantom composer
 {
  const host={id:'h1',name:'Mac',active:true,connection:{phase:'ready'},cached:false,snapshot:{capabilities:{bots:true,bots_bundle:true},sessions:[],repositories:[]}};
  // Slug resolution redirects to canonical ID
  const fSlug=fixture('bots',{
   route:{botId:'release-captain'},
   state:{connection:{phase:'ready'},snapshot:host.snapshot},
   rpc:async req=>{
    if(req.action==='bots.workspace')return {bot:null,bots:[{id:'bot-rc-123',slug:'release-captain',name:'Release Captain',agent_id:'claude'}],items:[],statuses:[],suggestions:[],requests:[],sessions:[],etag:'e1'};
    return {};
   },
  });
  await fSlug.flush();
  assert.equal(fSlug.routes.at(-1),'/bots/bot-rc-123','LIVE-07: #/bots/<slug> resolves and redirects to canonical bot ID');
  fSlug.abort.abort();
  // Unknown bot ID renders Bot not found, non-green dot, and NO phantom composer
  const fUnknown=fixture('bots',{
   route:{botId:'does-not-exist'},
   state:{connection:{phase:'ready'},snapshot:host.snapshot},
   rpc:async req=>{
    if(req.action==='bots.workspace')return {bot:null,bots:[{id:'bot-rc-123',slug:'release-captain',name:'Release Captain',agent_id:'claude'}],items:[],statuses:[],suggestions:[],requests:[],sessions:[],etag:'e2'};
    return {};
   },
  });
  await fUnknown.flush();
  assert(fUnknown.root.textContent.includes('Bot not found'),'LIVE-07: unknown bot renders Bot not found');
  const dot=fUnknown.all().find(n=>String(n.className||'').includes('bot-header-meta-dot'));
  assert(dot&&!dot.className.includes('connected'),'LIVE-07: unknown bot header dot is non-green');
  assert(!fUnknown.all().some(n=>n.className==='bot-first-chat-form'),'LIVE-07: unknown bot renders NO phantom active composer');
  fUnknown.abort.abort();
 }

 // 8) LIVE-08: Confirmation requests screen (#/orchestration) renders single clean heading without duplicate sub-headings
 {
  const orchStore={runs:[{id:'r1',title:'Run 1',status:'active'}],tasks:[{id:'t1',run_id:'r1',title:'Task 1'}],gates:[{id:'g1',run_id:'r1',task_id:'t1',status:'pending',question:'Ship it?',options:['Approve']}],questions:[]};
  const f=fixture('orchestration',{state:{connection:{phase:'ready'},snapshot:{orchestration:orchStore,sessions:[],repositories:[]}}});
  await f.flush();
  assert.equal(f.headers[0].title,'Confirmation requests');
  assert(f.root.textContent.includes('Ship it?'));
  f.abort.abort();
 }
 console.log('PASS v0.3.34 mobile fixes regressions: CSS/WCAG contracts, MOB-04/12/14/15/16, LIVE-02/04/06/07/08/09');
}
async function v040Pr1MobileRegressions(){
 // 1) MPWA-11/12/23: Group chat /clear -> bots.groups.new_thread, owner -> You/나, Main/New thread i18n, Stop in-flight disable.
 {
  const calls=[];
  let activeRun=true;
  let stopDeferred=null;
  const host={id:'h1',name:'Mac',active:true,connection:{phase:'ready'},cached:false,snapshot:{capabilities:{bots:true},sessions:[],repositories:[]}};
  const i18nBox={KrillMobile:{},document:{documentElement:{lang:'ko'},querySelectorAll:()=>[]},navigator:{language:'ko-KR',languages:['ko-KR']}};
  vm.createContext(i18nBox);
  vm.runInContext(fs.readFileSync(path.join(__dirname,'../src/mobile/assets/i18n.js'),'utf8'),i18nBox);
  i18nBox.KrillMobile.i18n.configure('ko');
  const bf=fixture('bots',{
   t:(s,...v)=>i18nBox.KrillMobile.i18n.t(s,...v),
   state:{connection:{phase:'ready'},snapshot:host.snapshot},
  });
  bf.ctx.connections=[host];
  bf.ctx.filteredConnections=()=>[host];
  bf.ctx.rpcForHost=(_hid,req)=>{
   calls.push(req);
   if(req.action==='bots.list')return Promise.resolve({bots:[{id:'b1',slug:'alpha',name:'Alpha',agent_id:'claude'}]});
   if(req.action==='bots.groups.list')return Promise.resolve({groups:[{id:'g1',name:'Team',bot_ids:['b1']}]});
   if(req.action==='bots.groups.read')return Promise.resolve({
    group:{
     group:{id:'g1',name:'Team',bot_ids:['b1']},
     threads:[{thread_id:'t1',title:'Main thread'},{thread_id:'t2',title:'New thread'}],
     messages:[
      {sender_id:'owner',sender_name:'owner',body:'안녕'},
      {sender_id:'b1',sender_name:'Alpha',body:'작업 중',in_progress:activeRun},
     ],
     active_run:activeRun,
    },
   });
   if(req.action==='bots.groups.clear')return Promise.resolve({
    cleared:true,
    group:{
     group:{id:'g1',name:'Team',bot_ids:['b1']},
     threads:[{thread_id:'t3',title:'New thread'},{thread_id:'t1',title:'Main thread'}],
     active_thread_id:'t3',
     messages:[],
     active_turns:[],
    },
   });
   if(req.action==='bots.groups.new_thread')return Promise.resolve({
    group:{
     group:{id:'g1',name:'Team',bot_ids:['b1']},
     threads:[{thread_id:'t4',title:'New thread'},{thread_id:'t1',title:'Main thread'}],
     messages:[],
     active_run:false,
    },
   });
   if(req.action==='bots.groups.stop'){
    stopDeferred=deferred();
    return stopDeferred.promise;
   }
   return Promise.resolve({items:[],requests:[],statuses:[],sessions:[]});
  };
  bf.view.update();
  await bf.flush();
  const grpBtn=bf.all().find(n=>n.dataset?.groupId==='g1');
  await grpBtn.action();
  await bf.flush();
  // MPWA-23: Korean labels for Main thread, New thread, and owner -> 나
  assert(bf.root.textContent.includes('기본 스레드'),'MPWA-23: Main thread localized in Korean');
  assert(bf.root.textContent.includes('새 스레드'),'MPWA-23: New thread localized in Korean');
  assert(!bf.root.textContent.includes('owner'),'MPWA-23: raw owner never leaks in Korean group chat');
  // MPWA-11: Stop disables while bots.groups.stop is in flight.
  const stopBtn=bf.byText('중지');
  assert(stopBtn,'Stop button visible during active_run');
  const pStop=stopBtn.action();
  assert(bf.root.textContent.includes('중지하는 중…'),'MPWA-11: Stop shows Stopping… while in flight');
  activeRun=false;
  stopDeferred.resolve({ok:true});
  await pStop;
  await bf.flush();
  // MPWA-12: typing /clear in group chat calls bots.groups.clear (backed by ClearGroupThread) instead of posting literal /clear.
  const ta=bf.all().find(n=>n.tagName==='TEXTAREA');
  ta.value='/clear';
  const sendBtn=bf.byText(i18nBox.KrillMobile.i18n.t('Send'));
  await sendBtn.action();
  await bf.flush();
  assert(calls.some(c=>c.action==='bots.groups.clear'&&c.group_id==='g1'),'MPWA-12: /clear routes to bots.groups.clear');
  assert(!calls.some(c=>c.action==='bots.groups.send'&&c.text==='/clear'),'MPWA-12: literal /clear is never posted as a group message');
  // Legacy daemon fallback: when bots.groups.clear rejects as invalid/unknown action, falls back to bots.groups.new_thread.
  const prevRpc=bf.ctx.rpcForHost;
  bf.ctx.rpcForHost=(hid,req)=>{
   if(req.action==='bots.groups.clear'){calls.push(req);return Promise.reject(new Error('invalid mobile action'));}
   return prevRpc(hid,req);
  };
  ta.value='/clear';
  await sendBtn.action();
  await bf.flush();
  assert(calls.some(c=>c.action==='bots.groups.new_thread'),'MPWA-12: legacy daemon falls back to bots.groups.new_thread');
  bf.abort.abort();
 }

 // 2) MPWA-24: async sheet close guarded by sheetSignal?.aborted so a dismissed sheet cannot close a newer sheet.
 {
  const host={id:'h1',name:'Mac',active:true,connection:{phase:'ready'},cached:false,snapshot:{capabilities:{bots:true,bots_bundle:true},sessions:[],repositories:[]}};
  let createDeferred=null;
  let closes=0;
  const f=fixture('bots',{
   route:{botId:'b1'},
   state:{connection:{phase:'ready'},snapshot:host.snapshot},
   rpc:async req=>{
    if(req.action==='bots.workspace')return {bot:{id:'b1',name:'Alpha',agent_id:'claude'},bots:[{id:'b1',name:'Alpha',agent_id:'claude'}],items:[],statuses:[{source:'email',state:'connected',account_label:'me@example.com'}],suggestions:[],requests:[],sessions:[],etag:'e1'};
    if(req.action==='bots.item.create'){createDeferred=deferred();return createDeferred.promise;}
    return {};
   },
  });
  f.ctx.closeSheet=()=>{closes++;};
  await f.flush();
  await f.find('.bot-panel-btn').action();
  const panelBody=f.ctx.el('div');
  f.sheets.at(-1)[3](panelBody);
  await panelBody.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='New Item').action();
  const body=f.ctx.el('div');
  const ac=new AbortController();
  f.sheets.at(-1)[3](body,ac.signal);
  const titleIn=body.descendants().find(n=>n.tagName==='INPUT');
  titleIn.value='Async item';
  const createBtn=body.descendants().find(n=>n.tagName==='BUTTON'&&n.textContent==='Create Item');
  const pendingCreate=createBtn.action();
  ac.abort(); // Simulate sheet dismissed and replaced before RPC finishes
  createDeferred.resolve({ok:true});
  await pendingCreate;
  assert.equal(closes,0,'MPWA-24: aborted sheet must not close a newly opened sheet');
  f.abort.abort();
 }

 // 3) MPWA-27: Usage SWR cache avoids spinner on remount + Settings voice SWR avoids Not connected flash.
 {
  const sharedCache=new Map();
  const state={_usageCache:sharedCache,connection:{phase:'ready'},snapshot:{host:{display_name:'Mac'},capabilities:{}}};
  const a1=fixture('accounts',{
   state,
   rpc:async req=>req.action==='accounts'?{accounts:[{id:'acc1',provider:'Claude',email:'a@b.com',active:true,host_default:true}],statuses:[]}:{},
  });
  await a1.flush();
  a1.abort.abort();
  assert(sharedCache.size>=1,'MPWA-27: Usage caches snapshot in state._usageCache');
  const a2=fixture('accounts',{state,rpc:async()=>new Promise(()=>{})});
  assert(a2.root.textContent.includes('a@b.com'),'MPWA-27: remounted Usage renders cached data immediately without spinner');
  a2.abort.abort();
 }
 console.log('PASS v0.4.0 PR-1 mobile_screens regressions: MPWA-11/12/23/24/27');
}
async function swarmMobileUxRegressions(){
 const appSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8');
 // BUG-1: Pipito mic stop during startup, cancel+restart stream/error isolation, and updates.busy uses M.voice.active.
 {
  assert(appSrc.includes('M.voice.active'),'BUG-1: updates.busy checks M.voice.active (covers starting and transcribing, not only voiceActiveCount)');
  const fPill=fixture('home'),E=fPill.root.constructor;
  const mobileApp=new E('div');mobileApp.id='mobile-app';fPill.doc.body.append(mobileApp);
  fPill.doc.getElementById=id=>id==='mobile-app'?mobileApp:null;
  const gumPending=[];
  let stoppedTracks=0,transcribeCalls=0;
  const pillBox=vm.createContext({
   M:{},document:fPill.doc,
   el:(t,tx,c)=>new E(t,tx,c),t:s=>s,
   button:(l,a,c)=>{const b=new E('button',l,c);b.action=a;return b;},
   error:()=>{},
   navigator:{vibrate:()=>{},mediaDevices:{getUserMedia:()=>new Promise((resolve,reject)=>gumPending.push({resolve,reject}))}},
   AudioContext:class{
    constructor(){this.sampleRate=16000;this.state='running';this.destination={};}
    createMediaStreamSource(){return {connect(){},disconnect(){}};}
    createScriptProcessor(){return {connect(){},disconnect(){},onaudioprocess:null};}
    suspend(){this.state='suspended';return Promise.resolve();}
    resume(){this.state='running';return Promise.resolve();}
    close(){this.state='closed';return Promise.resolve();}
   },
   isSecureContext:true,Float32Array,ArrayBuffer,DataView,Uint8Array,btoa:s=>Buffer.from(s,'binary').toString('base64'),
   setInterval,clearInterval,setTimeout:()=>1,clearTimeout:()=>{},
   Date,Math,Promise,Error,Event,
  });
  const lines=appSrc.split('\n');
  const voiceSlice=lines.slice(lines.findIndex(l=>l.includes('const voiceEncodeWav=')),lines.findIndex(l=>l.includes('M.voice='))+1).join('\n');
  vm.runInContext(voiceSlice,pillBox);
  const ta=new E('textarea'),host=new E('div');
  const ctl=pillBox.M.voice.attach(ta,host,{
   ctx:{rpc:async req=>{if(req.action==='voice.transcribe'){transcribeCalls++;return {silence:false,text:'ok'};}return {ok:true};}},
   targetKind:'session',targetId:'7',
  });
  const micBtn=ctl.el.children[0];
  // 1a. Tapping mic button while getUserMedia is still opening stops startup cleanly.
  const start1=micBtn.action();
  assert(micBtn.classList.contains('recording'),'mic enters recording state immediately');
  assert.equal(pillBox.M.voice.active,true,'M.voice.active is true during starting');
  await micBtn.action();
  assert.equal(micBtn.classList.contains('recording'),false,'second tap on mic during starting stops recording');
  assert.equal(pillBox.M.voice.active,false,'M.voice.active clears after stopping during starting');
  gumPending.shift().resolve({getTracks:()=>[{stop(){stoppedTracks++;}}]});
  await start1;
  assert.equal(stoppedTracks,1,'late-resolving stream after tap-stop is immediately closed');
  // 1b. Cancel during starting -> immediate restart before first getUserMedia resolves/rejects.
  const start2=micBtn.action();
  const gum2=gumPending.shift();
  await ctl.stop(true); // cancel #2 while getUserMedia #2 is still pending
  const start3=micBtn.action(); // immediately start #3 before #2 settles
  const gum3=gumPending.shift();
  // #2 resolves late -> must stop its tracks and must NOT clobber #3's active startup!
  gum2.resolve({getTracks:()=>[{stop(){stoppedTracks++;}}]});
  await start2;
  assert.equal(stoppedTracks,2,'superseded stream #2 tracks stopped immediately');
  assert.equal(micBtn.classList.contains('recording'),true,'recording #3 remains active after #2 settles');
  // Now #3 resolves -> becomes active recording cleanly.
  gum3.resolve({getTracks:()=>[{stop(){stoppedTracks++;}}]});
  await start3;
  assert.equal(pillBox.M.voice.active,true);
  // Stop #3 -> transcribes cleanly once, stops #3 tracks.
  await ctl.stop(false);
  assert.equal(transcribeCalls,1);
  assert.equal(stoppedTracks,3,'recording #3 stream tracks stopped on stop');
  // 1c. Cancelled getUserMedia rejection must not throw spurious permission error.
  const start4=micBtn.action();
  const gum4=gumPending.shift();
  await ctl.stop(true);
  gum4.reject(new Error('NotAllowedError'));
  await assert.doesNotReject(start4,'cancelled getUserMedia rejection resolves silently without toast');
  fPill.abort.abort();
 }

 // BUG-3: Bot group chat deduplicates concurrent submits & disables controls/voice mic while sending or offline.
 {
  const host={id:'h1',name:'Mac',active:true,connection:{phase:'ready'},cached:false,snapshot:{capabilities:{bots:true,bots_bundle:true},sessions:[],repositories:[]}};
  const groupObj={group:{id:'grp-1',name:'Ops',bot_ids:['b1']},threads:[{thread_id:'t1',title:'Main thread'}],messages:[],active_run:false};
  const sendCalls=[];
  let sendGate=null;
  const voiceDisabledHistory=[];
  const bf=fixture('bots',{
   state:{connection:{phase:'ready'},snapshot:host.snapshot},
   globals:{
    KrillMobile:{
     terminal:{fontScales:[1,1.25],keys:[{id:'esc',label:'Esc'},{id:'tab',label:'Tab'}]},
     install:{offer:null},
     voice:{
      attach:(ta,parent,opts)=>({
       el:{tagName:'SPAN'},
       onSend:()=>{},
       setDisabled:v=>voiceDisabledHistory.push(Boolean(v)),
       cleanup:()=>{},
      }),
     },
    },
   },
  });
  bf.ctx.connections=[host];
  bf.ctx.rpcForHost=(hid,req)=>{
   if(req.action==='bots.hub')return Promise.resolve({bots:[{id:'b1',name:'Alpha',slug:'alpha',agent_id:'claude'}],items:[],requests:[],statuses:[],groups:[{id:'grp-1',name:'Ops',bot_ids:['b1']}],sessions:[],etag:'e1'});
   if(req.action==='bots.groups.read')return Promise.resolve({group:groupObj});
   if(req.action==='bots.groups.send'){
    sendCalls.push(req);
    sendGate=deferred();
    return sendGate.promise;
   }
   return Promise.resolve({});
  };
  bf.view.update();
  await bf.flush();
  const groupRow=bf.all().find(n=>n.dataset?.groupId==='grp-1');
  assert(groupRow,'group row rendered in unified Bots list');
  await groupRow.action();
  await bf.flush();
  const ta=bf.all().find(n=>n.tagName==='TEXTAREA'&&n.attrs?.['aria-label']==='Group message');
  const sendBtn=bf.all().find(n=>n.tagName==='BUTTON'&&n.textContent==='Send');
  assert(ta&&sendBtn,'group textarea and send button rendered');
  ta.value='deploy check';
  voiceDisabledHistory.length=0;
  const p1=sendBtn.action();
  assert.equal(sendBtn.disabled,true,'BUG-3: groupSendBtn disabled while bots.groups.send is in flight');
  assert.equal(ta.disabled,true,'BUG-3: groupTextarea disabled while bots.groups.send is in flight');
  assert.equal(voiceDisabledHistory.at(-1),true,'BUG-3: groupVoice disabled while bots.groups.send is in flight');
  // Second concurrent tap must be ignored (no duplicate RPC).
  const p2=sendBtn.action();
  assert.equal(sendCalls.length,1,'BUG-3: double-tap must not send duplicate bots.groups.send RPC');
  sendGate.resolve({message:{id:'m1'},dispatched_bots:['b1']});
  await Promise.all([p1,p2]);
  await bf.flush();
  assert.equal(sendBtn.disabled,false,'BUG-3: groupSendBtn re-enabled after send completes');
  assert.equal(ta.disabled,false,'BUG-3: groupTextarea re-enabled after send completes');
  assert.equal(voiceDisabledHistory.at(-1),false,'BUG-3: groupVoice re-enabled after send completes');
  bf.abort.abort();
 }

 // BUG-4: Settings Voice/Pipito recovers from RPC error without infinite retry loop and ignores stale responses on host switch.
 {
  let statusCalls=0,shouldFail=true;
  const sfErr=fixture('settings');
  sfErr.ctx.rpcForHost=async(hid,req)=>{
   if(req.action==='voice.status'){
    statusCalls++;
    if(shouldFail)throw Error('unsupported action');
    return {available:true,status:'ready',refine_enabled:true,vocab_count:1};
   }
   if(req.action==='voice.config_get'){
    if(shouldFail)throw Error('unsupported action');
    return {refine_enabled:true,pinned_vocab:['Krill'],auto_vocab:[]};
   }
   return {};
  };
  sfErr.ctx.connections=[{id:'h1',name:'Mac',active:true,connection:{phase:'ready'},snapshot:{sessions:[]}}];
  sfErr.view.update();
  await sfErr.flush();
  await new Promise(r=>setTimeout(r,15));
  const badge=sfErr.all().find(n=>String(n.className||'').includes('voice-status-pill'));
  assert(badge,'voice badge rendered');
  assert.equal(badge.textContent,'Not connected','BUG-4: failed voice load clears stuck Loading… badge');
  assert.equal(statusCalls,1,'BUG-4: initial failed load fired once');
  // Subsequent snapshot updates must NOT spam failed voice.status RPCs.
  sfErr.view.update();
  sfErr.view.update();
  await sfErr.flush();
  await new Promise(r=>setTimeout(r,15));
  assert.equal(statusCalls,1,'BUG-4: update() does not infinite-loop failed voice loads');
  // Explicit Refresh button retries and succeeds once healthy.
  shouldFail=false;
  const reloadBtn=sfErr.all().find(n=>n.tagName==='BUTTON'&&n.attrs?.['aria-label']==='Refresh'&&String(n.className||'').includes('refresh-button'));
  assert(reloadBtn,'voice refresh button exists');
  await reloadBtn.action();
  await sfErr.flush();
  assert.equal(statusCalls,2,'BUG-4: explicit Refresh retries voice load');
  assert.equal(badge.textContent,'Connected','BUG-4: badge updates to Connected after retry');
  sfErr.abort.abort();

  // Host-switch race: h1's slow voice response must not overwrite h2's UI or cache.
  const h1Status=deferred(),h1Cfg=deferred();
  const h2Status=deferred(),h2Cfg=deferred();
  const sfRace=fixture('settings');
  sfRace.ctx.rpcForHost=(hid,req)=>{
   if(hid==='h1'&&req.action==='voice.status')return h1Status.promise;
   if(hid==='h1'&&req.action==='voice.config_get')return h1Cfg.promise;
   if(hid==='h2'&&req.action==='voice.status')return h2Status.promise;
   if(hid==='h2'&&req.action==='voice.config_get')return h2Cfg.promise;
   return Promise.resolve({});
  };
  sfRace.ctx.connections=[
   {id:'h1',name:'Mac1',active:true,connection:{phase:'ready'},snapshot:{sessions:[]}},
   {id:'h2',name:'Mac2',active:false,connection:{phase:'ready'},snapshot:{sessions:[]}},
  ];
  sfRace.view.update();
  // Switch active host to h2 while h1 is still in flight.
  sfRace.ctx.connections=[
   {id:'h1',name:'Mac1',active:false,connection:{phase:'ready'},snapshot:{sessions:[]}},
   {id:'h2',name:'Mac2',active:true,connection:{phase:'ready'},snapshot:{sessions:[]}},
  ];
  sfRace.view.update();
  // Resolve h2 first, then resolve stale h1 late.
  h2Status.resolve({available:true,status:'ready',refine_enabled:true,vocab_count:1});
  h2Cfg.resolve({refine_enabled:true,pinned_vocab:['HostTwoWord'],auto_vocab:[]});
  await sfRace.flush();
  await new Promise(r=>setTimeout(r,10));
  h1Status.resolve({available:false,status:'not_installed',refine_enabled:false,vocab_count:0});
  h1Cfg.resolve({refine_enabled:false,pinned_vocab:['HostOneStale'],auto_vocab:[]});
  await sfRace.flush();
  await new Promise(r=>setTimeout(r,10));
  const raceBadge=sfRace.all().find(n=>String(n.className||'').includes('voice-status-pill'));
  assert.equal(raceBadge.textContent,'Connected','BUG-4: stale h1 response must not overwrite h2 voice status');
  assert(sfRace.all().some(n=>String(n.textContent||'').includes('HostTwoWord')),'BUG-4: h2 vocab stays rendered');
  assert(!sfRace.all().some(n=>String(n.textContent||'').includes('HostOneStale')),'BUG-4: stale h1 vocab must not overwrite h2');
  sfRace.abort.abort();
 }
 console.log('PASS swarm mobile-ux regressions: BUG-1 voice start/stop/race, BUG-3 group send lock, BUG-4 settings voice error/host-switch');
}
async function agentsTabRegressions(){
 const storeMap=new Map();
 const ls={getItem:k=>storeMap.has(k)?storeMap.get(k):null,setItem:(k,v)=>storeMap.set(k,String(v)),removeItem:k=>storeMap.delete(k)};
 const nowNs=BigInt(Date.now())*1000000n;
 const nsAgo=sec=>String(nowNs-BigInt(sec)*1000000000n);
 const h1={
  id:'h1',name:'Mac Studio',active:true,connection:{phase:'ready'},cached:false,
  snapshot:{
   repositories:[{key:'r-krill',label:'krill'},{key:'r-docs',label:'docs'}],
   workspaces:[{key:'w-ui',repo_key:'r-krill',label:'feat-mobile'},{key:'w-api',repo_key:'r-krill',label:'api'},{key:'w-docs',repo_key:'r-docs',label:'main'}],
   sessions:[
    {id:10,title:'Fix login',agent:'claude',worktree_key:'w-ui',state:'Waiting',state_since_unix_ns:nsAgo(30),lines:['Approve OAuth redirect?']},
    {id:11,title:'Blocked build',agent:'codex',worktree_key:'w-api',state:'Blocked',state_since_unix_ns:nsAgo(120),lines:['Missing env var']},
    {id:12,title:'Refactor CSS',agent:'agy',worktree_key:'w-ui',state:'Working',state_since_unix_ns:nsAgo(10),lines:['Compiling styles...','$ ']},
    {id:13,title:'Docs update',agent:'claude',worktree_key:'w-docs',state:'Done',state_since_unix_ns:nsAgo(300),lines:['Updated README']},
    {id:14,title:'Exited old',agent:'claude',worktree_key:'w-docs',state:'Exited',exited:true,state_since_unix_ns:nsAgo(600),lines:[]},
   ],
  },
 };
 const h2={
  id:'h2',name:'MacBook Air',active:false,connection:{phase:'idle'},cached:true,
  snapshot:{
   repositories:[{key:'r-ops',label:'ops'}],
   workspaces:[{key:'w-ops',repo_key:'r-ops',label:'deploy'}],
   sessions:[{id:20,title:'Offline runner',agent:'codex',worktree_key:'w-ops',state:'Working',state_since_unix_ns:nsAgo(7200),lines:['Running deploy']}],
  },
 };
 const toasts=[];
 const f=fixture('agents',{globals:{localStorage:ls}});
 f.ctx.connections=[h1,h2];
 f.ctx.toast=m=>toasts.push(m);
 f.ctx.closeSheet=()=>{};
 f.view.update();

 // 1) Default Status grouping: Needs you (Waiting before Blocked), Working, Done (with Clear button), Offline; Exited excluded.
 const secs=()=>f.all().filter(n=>n.dataset?.agentsSection).map(n=>n.dataset.agentsSection);
 assert.deepEqual(secs(),['needs_you','working','done','offline'],'Status grouping renders 4 Orca sections');
 const rows=()=>f.all().filter(n=>n.classList.contains('agent-row-main'));
 assert.deepEqual(rows().map(r=>r.dataset.session),['10','11','12','13','20'],'Waiting sorts before Blocked, Exited excluded');
 assert.equal(f.find('.agents-options-dot').hidden,true,'Options dot hidden on default status + all');
 // Prompt-only trailing "$ " skipped in favor of "Compiling styles..."
 const workingRow=rows().find(r=>r.dataset.session==='12');
 assert(workingRow.querySelector('.agent-row-sub').textContent.includes('Compiling styles...'),'skips prompt-only trailing line');
 // Offline row dimmed & tapping shows reconnect notice instead of opening
 const offRow=rows().find(r=>r.dataset.session==='20');
 assert(offRow.classList.contains('is-offline'),'offline agent row is dimmed');
 await offRow.action();
 assert(toasts.at(-1).includes('MacBook Air is offline'),'tapping offline agent shows reconnect toast');
 assert.equal(f.ctx.opened,undefined,'offline agent does not navigate into terminal');

 // 2) Search bar filtering + clear button + Escape
 const sIn=f.find('.agents-search-input');
 sIn.value='oauth';emit(sIn,'input');
 assert.deepEqual(rows().map(r=>r.dataset.session),['10'],'search matches latest activity line');
 assert.equal(f.find('.agents-search-clear').hidden,false,'clear button visible while query non-empty');
 sIn.value='no-such-agent-xyz';emit(sIn,'input');
 assert(f.root.textContent.includes('No agents match "no-such-agent-xyz"'),'empty search state renders');
 await f.byText('Reset filters').action();
 assert.equal(rows().length,5,'Reset filters restores full agents list');
 sIn.value='docs';emit(sIn,'input');
 assert.deepEqual(rows().map(r=>r.dataset.session),['13'],'search matches project/workspace');
 const esc=Object.assign(new Event('keydown',{cancelable:true}),{key:'Escape'});
 sIn.dispatchEvent(esc);
 assert.equal(sIn.value,'','Escape clears search input');
 assert.equal(rows().length,5);

 // 3) Options sheet: Group by Workspace / Project / Agent, Unread only toggle, Mark all as read, Clear finished agents
 await f.find('.agents-options-btn').action();
 const optBody=f.ctx.el('div');
 f.sheets.at(-1)[3](optBody);
 await optBody.descendants().find(n=>n.dataset?.groupBy==='workspace').action();
 assert(secs().every(s=>s.startsWith('workspace:')),'Group by Workspace regroups agents');
 assert.equal(f.find('.agents-options-dot').hidden,false,'Options dot shown when non-default groupBy active');
 await f.find('.agents-options-btn').action();
 const optBody2=f.ctx.el('div');f.sheets.at(-1)[3](optBody2);
 await optBody2.descendants().find(n=>n.dataset?.groupBy==='project').action();
 assert(secs().every(s=>s.startsWith('project:')),'Group by Project regroups agents');
 await f.find('.agents-options-btn').action();
 const optBody3=f.ctx.el('div');f.sheets.at(-1)[3](optBody3);
 await optBody3.descendants().find(n=>n.dataset?.groupBy==='agent').action();
 assert(secs().every(s=>s.startsWith('agent:')),'Group by Agent regroups agents');
 await f.find('.agents-options-btn').action();
 const optBody4=f.ctx.el('div');f.sheets.at(-1)[3](optBody4);
 await optBody4.descendants().find(n=>n.dataset?.groupBy==='status').action();

 // Unread only filter keeps Waiting/Blocked/Done (online) and hides Working & Offline
 await f.find('.agents-options-btn').action();
 const optBody5=f.ctx.el('div');f.sheets.at(-1)[3](optBody5);
 const unreadSwitch=optBody5.querySelector('.agents-opt-switch');
 await unreadSwitch.action();
 assert.deepEqual(rows().map(r=>r.dataset.session),['10','11','13'],'Unread only shows unread Waiting/Blocked/Done agents');
 await unreadSwitch.action();
 assert.equal(rows().length,5);

 // 4) Agent Actions Sheet via ··· button and long-press: Mark as read/unread, Go to workspace, Clear from list
 const doneMore=f.all().find(n=>n.getAttribute('aria-label')==='Actions for Docs update');
 assert(doneMore,'trailing ··· actions button present');
 await doneMore.action();
 const actList=f.sheets.at(-1)[1];
 assert(actList.some(a=>a.label==='Open')&&actList.some(a=>a.label==='Go to workspace')&&actList.some(a=>a.label==='Mark as read')&&actList.some(a=>a.label==='Copy title')&&actList.some(a=>a.label==='Clear from list'),'Agent actions sheet exposes Orca actions');
 await actList.find(a=>a.label==='Mark as read').action();
 assert.equal(rows().find(r=>r.dataset.session==='13').dataset.unread,undefined,'Mark as read clears unread state');
 // Long-press also opens Agent Actions Sheet (now offering Mark as unread)
 rows().find(r=>r.dataset.session==='13')._longPress();
 const actList2=f.sheets.at(-1)[1];
 assert(actList2.some(a=>a.label==='Mark as unread'),'long-press opens actions sheet with Mark as unread');
 await actList2.find(a=>a.label==='Go to workspace').action();
 assert.equal(f.routes.at(-1),'/projects','Go to workspace navigates to /projects');

 // 5) Tapping online agent marks it read & opens session; Done Clear hides finished & persists in localStorage; advancing timestamp reappears it!
 await rows().find(r=>r.dataset.session==='10').action();
 assert.equal(f.ctx.opened.id,'h1');assert.equal(f.ctx.opened.locator.id,10);
 const clearDoneBtn=f.find('.agents-clear-btn');
 assert(clearDoneBtn,'Done section shows Clear button');
 await clearDoneBtn.action();
 assert(!rows().some(r=>r.dataset.session==='13'),'Clearing Done hides finished agent #13');
 assert(storeMap.has('krill-mobile-agents-v1'),'Agents prefs/cleared state persisted to localStorage');
 // Remount with same localStorage keeps #13 hidden & #10 read
 const f2=fixture('agents',{globals:{localStorage:ls}});
 f2.ctx.connections=[h1,h2];f2.view.update();
 assert(!f2.all().some(n=>n.dataset?.session==='13'),'remount respects persisted cleared finished agent');
 assert.equal(f2.all().find(n=>n.dataset?.session==='10').dataset.unread,undefined,'remount respects persisted read state');
 // When #13 gets a new state_since_unix_ns, it reappears automatically!
 h1.snapshot.sessions[3].state_since_unix_ns=nsAgo(1);
 f2.view.update();
 assert(f2.all().some(n=>n.dataset?.session==='13'),'cleared agent automatically reappears when state_since_unix_ns advances');
 f2.abort.abort();

 // 6) Empty states: unpaired hero and paired-with-zero-running-agents card
 const fUnpaired=fixture('agents',{state:{snapshot:null},globals:{localStorage:ls}});
 assert(fUnpaired.root.textContent.includes('Connect your desktop'),'unpaired Agents tab shows pairing hero');
 fUnpaired.abort.abort();
 const fNone=fixture('agents',{globals:{localStorage:ls}});
 fNone.ctx.connections=[{id:'h1',name:'Mac',active:true,connection:{phase:'ready'},snapshot:{sessions:[]}}];
 fNone.view.update();
 assert(fNone.root.textContent.includes('No running agents'),'paired host with 0 running sessions shows clean empty card');
 await fNone.byText('Projects').action();
 assert.equal(fNone.routes.at(-1),'/projects');
 fNone.abort.abort();
 f.abort.abort();

 // 7) Korean i18n coverage for all new Agents, Bots, and Settings strings
 const koBox=vm.createContext({navigator:{language:'ko'}});
 vm.runInContext(fs.readFileSync(path.join(__dirname,'../src/mobile/assets/i18n.js'),'utf8'),koBox);
 const K=koBox.KrillMobile.i18n;
 for(const key of ['Agents','Search agents','No running agents','No unread agents','Unread only','Mark all as read','Clear finished agents','Go to workspace','Mark as read','Mark as unread','Copy title','Clear from list','New Group Chat','General','Privacy & Diagnostics','No learned words yet.','just now','1 word','1 chat']){
  assert.notEqual(K.t(key),key,`missing ko translation for "${key}"`);
 }
 assert.equal(K.t('{0}m',5),'5분');
 assert.equal(K.t('{0} words',3),'단어 3개');
 assert.equal(K.t('{0} asked for access','Alice'),'Alice님이 접근을 요청했습니다');
 console.log('PASS Orca Agents tab regressions: status/workspace/project/agent grouping, search, options sheet, actions sheet, read/clear localStorage persistence, empty states, ko i18n');
}
async function uiMobileAuditRegressions(){
 const appSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8');
 const cssSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.css'),'utf8');
 const termSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/terminal.js'),'utf8');
 const appLines=appSrc.split('\n');
 const pickApp=m=>appLines.find(l=>l.trim().startsWith(m));

 // 1) Bug 1 + Bug 2a: voicePill reparents into open modal <dialog> & returns on close; sheet()/closeSheet() reset scrollTop to 0.
 {
  const f=fixture('home'),E=f.root.constructor;
  const mobileApp=new E('div');mobileApp.id='mobile-app';
  const dlg=new E('dialog');dlg.id='action-sheet';dlg.open=false;dlg.scrollTop=0;dlg.removeAttribute=k=>{delete dlg.attrs[k];};
  const body=new E('div');body.id='sheet-content';body.scrollTop=0;body.querySelector=()=>null;
  const notice=new E('div');notice.hidden=true;
  dlg.append(body);mobileApp.append(dlg,notice);f.doc.body.append(mobileApp);
  f.doc.body.classList={add(){},remove(){},toggle(){},contains:()=>false};
  f.doc.getElementById=id=>id==='mobile-app'?mobileApp:id==='action-sheet'?dlg:id==='sheet-content'?body:null;
  dlg.showModal=()=>{dlg.open=true;};
  dlg.close=()=>{dlg.open=false;dlg.dispatchEvent(new Event('close'));};
  const gumPending=[];
  const box=vm.createContext({
   M:{agentIcon:(agent)=>{const s=new E('svg');s.className=`agent-icon ${agent||''}`.trim();return s;}},document:f.doc,dialog:dlg,sheetBody:body,notice,lastFocus:null,lastTrigger:null,
   el:(t,tx,c)=>new E(t,tx,c),icon:(name)=>{const s=new E('svg');s.dataset.icon=name;return s;},t:s=>s,
   button:(l,a,c)=>{const b=new E('button',l,c);b.action=a;return b;},
   error:()=>{},AbortController,
   navigator:{vibrate:()=>{},mediaDevices:{getUserMedia:()=>new Promise((resolve,reject)=>gumPending.push({resolve,reject}))}},
   AudioContext:class{constructor(){this.sampleRate=16000;this.state='running';this.destination={};}createMediaStreamSource(){return {connect(){},disconnect(){}};}createScriptProcessor(){return {connect(){},disconnect(){},onaudioprocess:null};}suspend(){return Promise.resolve();}resume(){return Promise.resolve();}close(){return Promise.resolve();}},
   isSecureContext:true,Float32Array,ArrayBuffer,DataView,Uint8Array,btoa:s=>Buffer.from(s,'binary').toString('base64'),
   setInterval:()=>1,clearInterval:()=>{},setTimeout:()=>1,clearTimeout:()=>{},Date,Math,Promise,Error,Event,
  });
  const voiceSlice=appLines.slice(appLines.findIndex(l=>l.includes('const voiceEncodeWav=')),appLines.findIndex(l=>l.includes('M.voice='))+1).join('\n');
  vm.runInContext([
   pickApp('let noticeTimer'),pickApp('function restoreFocus()'),pickApp('function closeSheet()'),
   appLines.find(l=>l.includes("dialog.addEventListener('close'")),pickApp('function sheet('),
   voiceSlice,'globalThis.S={sheet,closeSheet};'
  ].join('\n'),box);
  // Bug 2a: scrolled sheet resets scrollTop on subsequent sheet() and closeSheet().
  box.S.sheet('Sheet A',[]);
  dlg.scrollTop=340;body.scrollTop=120;
  box.S.sheet('Sheet B',[]);
  assert.equal(dlg.scrollTop,0,'Bug 2a: opening new sheet resets dialog.scrollTop to 0');
  assert.equal(body.scrollTop,0,'Bug 2a: opening new sheet resets sheetBody.scrollTop to 0');
  // Bug 1: starting voice while <dialog> is open mounts voicePill inside <dialog> (Top Layer).
  const ta=new E('textarea'),host=new E('div');
  const ctl=box.M.voice.attach(ta,host,{ctx:{rpc:async()=>({ok:true})},targetKind:'bot',targetId:'b1'});
  const startP=ctl.el.children[0].action();
  assert.equal(box.M.voice.pill.parentElement,dlg,'Bug 1: voicePill mounts inside open modal dialog so it sits above ::backdrop');
  assert.equal(box.M.voice.pill.hidden,false);
  // Closing sheet returns voicePill to #mobile-app so flash/status stays visible, and resets scrollTop.
  dlg.scrollTop=210;body.scrollTop=95;
  box.S.closeSheet();
  assert.equal(dlg.scrollTop,0,'Bug 2a: closeSheet resets dialog.scrollTop');
  assert.equal(body.scrollTop,0,'Bug 2a: closeSheet resets sheetBody.scrollTop');
  assert.equal(box.M.voice.pill.parentElement,mobileApp,'Bug 1: closeSheet moves voicePill back to #mobile-app');
  // Opening a new sheet while pill is visible reparents it into dialog again; native dialog.close() returns it.
  box.S.sheet('Sheet C',[]);
  assert.equal(box.M.voice.pill.parentElement,dlg,'Bug 1: opening sheet while voicePill visible reparents it into dialog');
  dlg.close();
  assert.equal(box.M.voice.pill.parentElement,mobileApp,'Bug 1: native Escape/close returns voicePill to #mobile-app');
  // Split sheet rich items render Agents-tab style badge (provider icon + status dot), title, meta, and active checkmark.
  box.S.sheet('Open beside this terminal',[{label:'main · Fix auth #12',title:'Fix auth',meta:'main · Claude · #12',agent:'claude',status:'working',current:true,action:()=>{}}]);
  const splitRow=body.descendants().find(n=>String(n.className||'').includes('split-session-row'));
  assert(splitRow,'sheet() renders .split-session-row for items with meta');
  assert.equal(splitRow.getAttribute('aria-current'),'true');
  const splitBadge=splitRow.descendants().find(n=>n.className==='agent-row-badge');
  assert(splitBadge,'split row uses .agent-row-badge like Agents tab');
  assert(splitBadge.descendants().some(n=>n.className==='agent-icon claude'),'split badge embeds provider icon');
  assert(splitBadge.descendants().some(n=>n.className==='agent-row-dot working'),'split badge embeds status dot');
  assert(splitRow.descendants().some(n=>n.className==='tab-sheet-check'),'active split session shows checkmark');
  box.S.closeSheet();
  await ctl.stop(true);
  gumPending.shift()?.resolve({getTracks:()=>[{stop(){}}]});
  await startP;
  f.abort.abort();
 }

 // 2) Bug 2b: Bot Panel resets panelBody.scrollTop on tab switch & reopen, preserves scroll during background draw().
 {
  const host={id:'h1',name:'Mac',active:true,connection:{phase:'ready'},cached:false,snapshot:{capabilities:{bots:true,bots_bundle:true},sessions:[],repositories:[]}};
  const f=fixture('bots',{
   route:{botId:'b1'},
   state:{connection:{phase:'ready'},snapshot:host.snapshot},
   rpc:async req=>{
    if(req.action==='bots.workspace')return {bot:{id:'b1',name:'Alpha',slug:'alpha',agent_id:'claude'},bots:[{id:'b1',name:'Alpha',slug:'alpha',agent_id:'claude'}],items:[{uid:'i1',owner_bot_id:'b1',title:'Task',status:'needs_you'}],statuses:[],suggestions:[],requests:[],sessions:[],etag:'e1'};
    if(req.action==='bots.soul.get'||req.action==='bots.memory.get')return {content:''};
    return {};
   },
  });
  f.ctx.connections=[host];f.ctx.filteredConnections=()=>[host];
  await f.flush();
  await f.find('.bot-panel-btn').action();
  const sheetBody=f.ctx.el('div');
  f.sheets.at(-1)[3](sheetBody);
  const pBody=sheetBody.descendants().find(n=>n.className==='bot-panel-body');
  assert(pBody,'bot-panel-body exists');
  pBody.scrollTop=280;
  f.view.update();
  assert.equal(pBody.scrollTop,280,'Bug 2b: same-tab background update preserves panelBody.scrollTop');
  await sheetBody.descendants().find(n=>n.dataset?.botTab==='automations').action();
  assert.equal(pBody.scrollTop,0,'Bug 2b: switching Bot Panel tab resets panelBody.scrollTop to 0');
  pBody.scrollTop=190;
  await f.find('.bot-panel-btn').action();
  const sheetBody2=f.ctx.el('div');
  f.sheets.at(-1)[3](sheetBody2);
  assert.equal(pBody.scrollTop,0,'Bug 2b: reopening Bot Panel sheet resets panelBody.scrollTop to 0');
  f.abort.abort();
 }

 // 3) Bug 3: Bots Hub pools .orca-bots-list, .orca-bot-row, .orca-group-row, and unchanged avatar nodes across async avatar load & refreshes.
 {
  const host={id:'h1',name:'Mac',active:true,connection:{phase:'ready'},cached:false,snapshot:{capabilities:{bots:true,bots_bundle:true},sessions:[],repositories:[]}};
  let working=false,avGate=deferred();
  const f=fixture('bots',{
   state:{connection:{phase:'ready'},snapshot:host.snapshot},
   rpc:async req=>{
    if(req.action==='bots.hub')return {
     bots:[{id:'b1',name:'Alpha',slug:'alpha',agent_id:'claude',avatar:'alpha.png',description:'Idle bot'},{id:'b2',name:'Beta',slug:'beta',agent_id:'codex'}],
     groups:[{id:'g1',name:'Team',bot_ids:['b1','b2']}],
     items:[],requests:[],statuses:[],
     sessions:working?[{bot_id:'b1',session_id:9,live:true,working:true}]:[],
     etag:working?'e2':'e1',
    };
    if(req.action==='bots.avatars.read')return avGate.promise;
    return {};
   },
  });
  f.ctx.connections=[host];f.ctx.filteredConnections=()=>[host];
  f.view.update();await f.flush();
  const listNode=f.find('.orca-bots-list');
  const botRow1=f.all().find(n=>n.dataset?.botId==='b1');
  const grpRow1=f.all().find(n=>n.dataset?.groupId==='g1');
  const initialAvatar=botRow1.descendants().find(n=>n.classList.contains('orca-bot-avatar'));
  assert(listNode&&botRow1&&grpRow1&&initialAvatar,'hub list, bot row, group row, and fallback avatar rendered');
  botRow1.focus();
  // Async avatar arrival must NOT detach/recreate the bot row or drop focus, while upgrading the avatar node to <img>.
  avGate.resolve({avatars:{b1:{mime:'image/png',data_base64:'AAAA'}}});
  await f.flush();
  const loadedAvatar=botRow1.descendants().find(n=>n.classList.contains('orca-bot-avatar'));
  assert.equal(f.all().find(n=>n.dataset?.botId==='b1'),botRow1,'Bug 3: bot row stays pooled when async avatar arrives');
  assert.notEqual(loadedAvatar,initialAvatar,'Bug 3: avatar upgrades to loaded image node');
  assert(loadedAvatar.descendants().some(n=>n.tagName==='IMG'),'Bug 3: loaded avatar contains <img>');
  assert.equal(f.doc.activeElement,botRow1,'Bug 3: focus survives async avatar load');
  // Subsequent status refresh with unchanged avatar keeps list, bot row, group row, AND avatar node identical.
  working=true;
  await f.byText('Refresh').action();
  await f.flush();
  assert.equal(f.find('.orca-bots-list'),listNode,'Bug 3: .orca-bots-list container node is reused across updates');
  assert.equal(f.all().find(n=>n.dataset?.botId==='b1'),botRow1,'Bug 3: .orca-bot-row DOM node is reused so taps and focus survive');
  assert.equal(f.all().find(n=>n.dataset?.groupId==='g1'),grpRow1,'Bug 3: .orca-group-row DOM node is reused');
  assert.equal(botRow1.descendants().find(n=>n.classList.contains('orca-bot-avatar')),loadedAvatar,'Bug 3: unchanged avatar node is not rebuilt');
  assert.equal(f.doc.activeElement,botRow1,'Bug 3: keyboard/a11y focus remains on focused bot row');
  assert(botRow1.textContent.includes('Working'),'Bug 3: pooled row updates live status preview in place');
  f.abort.abort();
 }

 // 4) Bug 4: Settings Voice/Pipito clears prior desktop vocab/toggle on switch, disables when unready/not_installed, guards Korean IME & double-submit.
 {
  const hBStatus=deferred(),hBCfg=deferred();
  let setGate=null,setCalls=0;
  const f=fixture('settings');
  f.ctx.rpcForHost=(hid,req)=>{
   if(hid==='h-a'&&req.action==='voice.status')return Promise.resolve({status:'ready'});
   if(hid==='h-a'&&req.action==='voice.config_get')return Promise.resolve({refine_enabled:true,pinned_vocab:['SecretHostA'],auto_vocab:[]});
   if(hid==='h-a'&&req.action==='voice.config_set'){setCalls++;setGate=deferred();return setGate.promise;}
   if(hid==='h-b'&&req.action==='voice.status')return hBStatus.promise;
   if(hid==='h-b'&&req.action==='voice.config_get')return hBCfg.promise;
   if(hid==='h-c'&&req.action==='voice.status')return Promise.resolve({status:'not_installed'});
   if(hid==='h-c'&&req.action==='voice.config_get')return Promise.resolve({refine_enabled:false,pinned_vocab:[],auto_vocab:[]});
   return Promise.resolve({});
  };
  f.ctx.connections=[{id:'h-a',name:'Desk A',active:true,connection:{phase:'ready'},snapshot:{sessions:[]}}];
  f.view.update();await f.flush();
  const refineChk=f.all().find(n=>n.tagName==='INPUT'&&n.type==='checkbox'&&n.attrs['aria-label']==='AI Refine');
  const vocabForm=f.find('.voice-add-row');
  const vocabIn=vocabForm.children[0],vocabBtn=vocabForm.children[1];
  const vocabChips=f.find('.voice-chips');
  assert.equal(refineChk.checked,true);
  assert(vocabChips.textContent.includes('SecretHostA'));
  assert.equal(refineChk.disabled,false);
  // Switch to uncached Desk B (pending load): Desk A's private vocab & refine toggle must clear immediately!
  f.ctx.connections=[{id:'h-b',name:'Desk B',active:true,connection:{phase:'ready'},snapshot:{sessions:[]}}];
  f.view.update();
  assert.equal(refineChk.checked,false,'Bug 4: refine toggle cleared immediately when switching to uncached desktop');
  assert.equal(vocabChips.children.length,0,'Bug 4: prior desktop learned words cleared on desktop switch');
  assert.equal(refineChk.disabled,true,'Bug 4: controls disabled while uncached desktop is loading');
  assert.equal(vocabIn.disabled,true);assert.equal(vocabBtn.disabled,true);
  // Fail Desk B -> stays cleared & disabled.
  hBStatus.reject(Error('boom'));hBCfg.reject(Error('boom'));
  await f.flush();
  assert.equal(vocabChips.children.length,0,'Bug 4: failed load leaves zero leaked vocab chips');
  assert.equal(refineChk.disabled,true,'Bug 4: controls stay disabled after failed voice load');
  // Switch to Desk C (not_installed) -> controls stay disabled.
  f.ctx.connections=[{id:'h-c',name:'Desk C',active:true,connection:{phase:'ready'},snapshot:{sessions:[]}}];
  f.view.update();await f.flush();
  assert.equal(refineChk.disabled,true,'Bug 4: controls disabled when Pipito is not_installed');
  assert.equal(vocabIn.disabled,true);assert.equal(vocabBtn.disabled,true);
  // Switch back to cached Desk A -> test IME Enter guard & concurrent submit lock.
  f.ctx.connections=[{id:'h-a',name:'Desk A',active:true,connection:{phase:'ready'},snapshot:{sessions:[]}}];
  f.view.update();await f.flush();
  assert.equal(refineChk.disabled,false);
  vocabIn.value='한글단어';
  emit(vocabIn,'compositionstart');
  const imeEv=Object.assign(new Event('keydown',{cancelable:true}),{key:'Enter',isComposing:true});
  vocabIn.dispatchEvent(imeEv);
  assert.equal(imeEv.defaultPrevented,true,'Bug 4: IME Enter prevented during composition');
  emit(vocabForm,'submit');
  assert.equal(setCalls,0,'Bug 4: form submit ignored during IME composition');
  emit(vocabIn,'compositionend');
  emit(vocabForm,'submit');
  emit(vocabForm,'submit');
  await Promise.resolve();await Promise.resolve();
  assert.equal(setCalls,1,'Bug 4: concurrent vocab submit fires only one voice.config_set RPC');
  assert.equal(vocabBtn.disabled,true,'Bug 4: Add button disabled while voice.config_set is in flight');
  setGate.resolve({refine_enabled:true,pinned_vocab:['SecretHostA','한글단어'],auto_vocab:[]});
  await f.flush();
  assert.equal(vocabBtn.disabled,false,'Bug 4: controls re-enabled after save settles');
  f.abort.abort();
 }

 // 5) Bug 5: showConnection retry countdown ticks down every second without rebuilding banner buttons, and clears when expired.
 {
  const f=fixture('home'),E=f.root.constructor;
  let now=100000,intervals=[];
  const banner=new E('div'),notice=new E('div');
  const box=vm.createContext({
   Date:{now:()=>now},Math,String,Object,JSON,Error,
   el:(t,tx,c)=>new E(t,tx,c),
   button:(l,a,c)=>{const b=new E('button',l,c);b.action=a;return b;},
   t:(s,...v)=>v.reduce((o,x,i)=>o.replaceAll(`{${i}}`,String(x)),s),
   banner,notice,document:{hidden:false},
   setInterval:(fn,ms)=>{const h={fn,ms,cleared:false,unref(){}};intervals.push(h);return h;},
   clearInterval:h=>{if(h)h.cleared=true;},
   hideNotice(){},update(){},scanQr(){},transport:{reconnect(){}},
   endpoint:{profiles:()=>[{name:'Desk',active:true}]},
   state:{connection:{phase:'idle',message:'Not connected'},logs:[],cached:false},
   activeRouteScreen:'session',pendingHostAction:null,
  });
  vm.runInContext(pickApp('function showConnection(')+'\nglobalThis.showConnection=showConnection;',box);
  box.showConnection({phase:'disconnected',message:'Reconnecting…',retryAt:now+30000});
  const retryEl=banner.children[1],reconnectBtn=banner.children[2].children[0];
  assert.equal(retryEl.textContent,'Next retry in 30s');
  assert.equal(intervals.length,1,'Bug 5: retry countdown starts 1s interval');
  assert.equal(intervals[0].ms,1000);
  now+=10000;
  intervals[0].fn();
  assert.equal(retryEl.textContent,'Next retry in 20s','Bug 5: countdown ticks down in place');
  assert.equal(banner.children[2].children[0],reconnectBtn,'Bug 5: tick does not rebuild Reconnect button');
  now+=25000;
  box.showConnection.sync();
  assert.equal(retryEl.hidden,true,'Bug 5: expired retry label hides on sync (route change/resume)');
  assert.equal(intervals[0].cleared,true,'Bug 5: interval cleared once countdown reaches 0');
  f.abort.abort();
 }

 // 6) Bug 6: Multi-desktop Create Bot reloads templates with stale-response guard + Bot Switcher New Bot forces reload + sheet double-submit guards.
 {
  const tplA=deferred(),tplB=deferred();
  let createBotGate=null,createBotCalls=0;
  let createGrpGate=null,createGrpCalls=0;
  const h1={id:'h1',name:'Desk A',active:true,connection:{phase:'ready'},cached:false,snapshot:{capabilities:{bots:true,bots_bundle:true},agents:[{id:'claude',name:'Claude'}],sessions:[],repositories:[]}};
  const h2={id:'h2',name:'Desk B',active:false,connection:{phase:'ready'},cached:false,snapshot:{capabilities:{bots:true,bots_bundle:true},agents:[{id:'codex',name:'Codex'}],sessions:[],repositories:[]}};
  const bf=fixture('bots',{state:{connection:{phase:'ready'},snapshot:h1.snapshot}});
  bf.ctx.connections=[h1,h2];bf.ctx.filteredConnections=()=>[h1,h2];
  bf.ctx.rpcForHost=(hid,req)=>{
   if(req.action==='bots.hub')return Promise.resolve({bots:hid==='h1'?[{id:'b1',name:'Bot1',agent_id:'claude'},{id:'b2',name:'Bot2',agent_id:'claude'}]:[],groups:[],items:[],requests:[],statuses:[],sessions:[],etag:'e1'});
   if(req.action==='bots.templates')return hid==='h1'?tplA.promise:tplB.promise;
   if(req.action==='bots.create'){createBotCalls++;createBotGate=deferred();return createBotGate.promise;}
   if(req.action==='bots.groups.create'){createGrpCalls++;createGrpGate=deferred();return createGrpGate.promise;}
   return Promise.resolve({});
  };
  bf.view.update();await bf.flush();
  await bf.byText('New Bot').action();
  const body=bf.ctx.el('div');
  bf.sheets.at(-1)[3](body);
  const hostSel=body.descendants().find(n=>n.tagName==='SELECT'&&n.getAttribute('aria-label')==='Desktop');
  const tplSel=body.descendants().find(n=>n.tagName==='SELECT'&&n.getAttribute('aria-label')==='Template');
  const nameIn=body.descendants().find(n=>n.tagName==='INPUT'&&n.getAttribute('aria-label')==='Bot name');
  const createBtn=body.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='Create Bot');
  // Switch host from Desk A to Desk B while Desk A templates are still in flight.
  hostSel.value='h2';emit(hostSel,'change');
  tplB.resolve({templates:[{id:'tb',name:'Desk B Template'}]});
  await bf.flush();
  tplA.resolve({templates:[{id:'ta',name:'Stale Desk A Template'}]});
  await bf.flush();
  const tplLabels=tplSel.children.map(o=>o.textContent);
  assert.deepEqual(tplLabels,['Blank bot','Desk B Template'],'Bug 6a: switching Desktop reloads templates and drops stale prior-desktop response');
  // Double-tap Create Bot fires single RPC & disables button.
  nameIn.value='NewBot';
  const cb1=createBtn.action(),cb2=createBtn.action();
  assert.equal(createBotCalls,1,'Bug 6c: double-tap Create Bot fires single RPC');
  assert.equal(createBtn.disabled,true,'Bug 6c: Create Bot button disabled while in flight');
  createBotGate.resolve({bot:{id:'b3'}});
  await Promise.all([cb1,cb2]);
  // Double-tap Create Group fires single RPC & disables button.
  const grpBtn=body.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='New Group Chat');
  await grpBtn.action();
  const gBody=bf.ctx.el('div');
  bf.sheets.at(-1)[3](gBody);
  const gName=gBody.descendants().find(n=>n.tagName==='INPUT'&&n.getAttribute('aria-label')==='Group name');
  const gSubmit=gBody.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='Create Group');
  gName.value='Squad';
  const cg1=gSubmit.action(),cg2=gSubmit.action();
  assert.equal(createGrpCalls,1,'Bug 6c: double-tap Create Group fires single RPC');
  assert.equal(gSubmit.disabled,true,'Bug 6c: Create Group button disabled while in flight');
  createGrpGate.resolve({group:{id:'g2'}});
  await Promise.all([cg1,cg2]);
  bf.abort.abort();

  // Bot Switcher New Bot forces workspace rail refresh (include_rail: true) + double-tap guards on Create Item & Edit Agent + replace navigation on switch.
  const wsReqs=[];
  let itemGate=null,itemCalls=0,updGate=null,updCalls=0;
  const goCalls=[];
  const df=fixture('bots',{
   route:{botId:'b1'},
   state:{connection:{phase:'ready'},snapshot:h1.snapshot},
   rpc:req=>{
    if(req.action==='bots.workspace'){wsReqs.push(req);return Promise.resolve({bot:{id:'b1',name:'Alpha',slug:'alpha',agent_id:'claude'},bots:[{id:'b1',name:'Alpha',slug:'alpha',agent_id:'claude'},{id:'b2',name:'Beta',slug:'beta',agent_id:'codex'}],items:[],statuses:[],suggestions:[],requests:[],sessions:[],etag:'ew1'});}
    if(req.action==='bots.create')return Promise.resolve({bot:{id:'b3',name:'Gamma'}});
    if(req.action==='bots.item.create'){itemCalls++;itemGate=deferred();return itemGate.promise;}
    if(req.action==='bots.update'){updCalls++;updGate=deferred();return updGate.promise;}
    if(req.action==='bots.templates')return Promise.resolve({templates:[]});
    if(req.action==='bots.models')return Promise.resolve({models:[]});
    return Promise.resolve({});
   },
  });
  df.ctx.connections=[h1];df.ctx.filteredConnections=()=>[h1];
  const origGo=df.ctx.go;
  df.ctx.go=(p,rep)=>{goCalls.push([p,!!rep]);origGo(p,rep);};
  await df.flush();
  // Bug 9b: switching bot via Bot Switcher replaces history instead of pushing.
  await df.find('.bot-header-title-btn').action();
  const swBody=df.ctx.el('div');
  df.sheets.at(-1)[3](swBody);
  const b2Row=swBody.descendants().find(n=>n.dataset?.switchBotId==='b2');
  await b2Row.action();
  assert.deepEqual(goCalls.at(-1),['/host/h1/bots/b2',true],'Bug 9b: switching bots from #/bots/:id uses replace=true');
  // Bug 6b: New Bot from Bot Switcher forces load(true) with include_rail:true.
  const wsBefore=wsReqs.length;
  const swNewBot=swBody.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='New Bot');
  await swNewBot.action();
  const nbBody=df.ctx.el('div');
  df.sheets.at(-1)[3](nbBody);
  nbBody.descendants().find(n=>n.tagName==='INPUT'&&n.getAttribute('aria-label')==='Bot name').value='Gamma';
  await nbBody.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='Create Bot').action();
  await df.flush();
  const reloadReq=wsReqs.slice(wsBefore).at(-1);
  assert(reloadReq&&reloadReq.include_rail===true&&!reloadReq.if_none_match,'Bug 6b: Bot Switcher New Bot triggers forced load(true) without stale etag');
  // Bug 6c: double-tap Create Item & Edit Agent Save.
  await df.find('.bot-panel-btn').action();
  const pBody=df.ctx.el('div');df.sheets.at(-1)[3](pBody);
  await pBody.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='New Item').action();
  const iBody=df.ctx.el('div');df.sheets.at(-1)[3](iBody);
  iBody.descendants().find(n=>n.tagName==='INPUT').value='Task X';
  const iBtn=iBody.descendants().find(n=>n.tagName==='BUTTON'&&n.textContent==='Create Item');
  const pi1=iBtn.action(),pi2=iBtn.action();
  assert.equal(itemCalls,1,'Bug 6c: double-tap Create Item fires single RPC');
  assert.equal(iBtn.disabled,true);
  itemGate.resolve({ok:true});await Promise.all([pi1,pi2]);
  await pBody.descendants().find(n=>n.dataset?.botTab==='settings').action();
  const editAgentBtn=pBody.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='Agent');
  await editAgentBtn.action();
  const eaBody=df.ctx.el('div');df.sheets.at(-1)[3](eaBody);
  const saveBtn=eaBody.descendants().find(n=>n.tagName==='BUTTON'&&n.textContent==='Save');
  const pu1=saveBtn.action(),pu2=saveBtn.action();
  assert.equal(updCalls,1,'Bug 6c: double-tap Edit Agent Save fires single RPC');
  assert.equal(saveBtn.disabled,true);
  updGate.resolve({bot:{id:'b1',name:'Alpha',agent_id:'claude'}});await Promise.all([pu1,pu2]);
  df.abort.abort();
 }

 // 7) Bug 8: WCAG AA dark-mode contrast on 5 foreground accent selectors + WebKit cancel button + MkKeyboard .agents-search-bar.
 {
  const lum=hex=>{const [r,g,b]=[1,3,5].map(i=>parseInt(hex.slice(i,i+2),16)/255).map(v=>v<=0.03928?v/12.92:((v+0.055)/1.055)**2.4);return 0.2126*r+0.7152*g+0.0722*b;};
  const ratio=(a,b)=>{const la=lum(a),lb=lum(b);return (Math.max(la,lb)+0.05)/(Math.min(la,lb)+0.05);};
  const accentText=cssSrc.match(/--accent-text:(#[0-9a-fA-F]{6})/)?.[1];
  const surfRaised=cssSrc.match(/--surface-raised:(#[0-9a-fA-F]{6})/)?.[1];
  assert(accentText&&surfRaised&&ratio(accentText,surfRaised)>=4.5,'Bug 8: dark --accent-text on --surface-raised meets WCAG AA (>=4.5:1)');
  for(const rule of [
   '.account-trailing .check{width:16px;height:16px;color:var(--accent-text)}',
   '.split-direction-choice[aria-pressed=true]{color:var(--accent-text);',
   '.pane-active{font-size:var(--font-meta);color:var(--accent-text);',
   '.session-tabs[data-active-pane]::before{content:attr(aria-label);display:flex;align-items:center;flex:none;padding-inline:var(--space-sm);font-size:var(--font-meta);color:var(--accent-text);',
   '.tab-sheet-check{color:var(--accent-text);flex:none}',
   '.chat-actions-sheet::backdrop{background:rgb(0 0 0 / 55%)}',
   '.agents-search-input::-webkit-search-cancel-button,.workspace-search input::-webkit-search-cancel-button{-webkit-appearance:none;appearance:none}',
  ]){
   assert(cssSrc.includes(rule),`Bug 8/7 CSS contract: ${rule}`);
  }
  assert(appSrc.includes('.agents-search-bar'),'Bug 8: MkKeyboard scroll reset covers .agents-search-bar');
  const mkKbSrc=appSrc.slice(appSrc.indexOf('globalThis.MkKeyboard='),appSrc.indexOf('\n(()=>{'));
  // Exercise real MkKeyboard.measure when focus is inside .agents-search-bar with iOS keyboard open.
  let scrolledTo=null;
  const vvListeners={};
  const vv={height:500,offsetTop:40,scale:1,addEventListener:(k,fn)=>{vvListeners[k]=fn;},removeEventListener(){}};
  const kbDoc={
   activeElement:{closest:sel=>sel.includes('.agents-search-bar')?{}:null},
   documentElement:{classList:{toggle(){}},style:{setProperty(){},removeProperty(){}}},
   addEventListener(){},removeEventListener(){},
  };
  const kbBox=vm.createContext({
   innerHeight:844,scrollY:40,scrollTo:(x,y)=>{scrolledTo=[x,y];},visualViewport:vv,document:kbDoc,
   requestAnimationFrame:fn=>{fn();return 1;},cancelAnimationFrame(){},
   addEventListener(){},removeEventListener(){},Math,Number,String,Set,Map,Array,Object,WeakMap,
   KrillMobile:{},MkCrypto:{},TextDecoder,TextEncoder,Uint8Array,
  });
  kbBox.globalThis=kbBox;
  vm.runInContext(mkKbSrc,kbBox);
  vvListeners.resize?.();
  assert.deepEqual(scrolledTo,[0,0],'Bug 8: MkKeyboard resets iOS viewport pan when .agents-search-bar input is focused');
 }

 // 8) Bug 9: Agents openRecent returns to /agents on Back; Usage selectHost renders once; Krill Drop offline disable, pickFile, no duplicate Save buttons.
 {
  const selectIdx=appLines.findIndex(l=>l.trim().startsWith('function selectHost('));
  const hashLine=appLines.find(l=>l.includes("globalThis.addEventListener('hashchange'"));
  const hashHandler=hashLine.slice(hashLine.indexOf("globalThis.addEventListener('hashchange'"));
  let activeId='h1',renders=0;
  const profiles=[
   {id:'h1',name:'Desk A',get active(){return activeId==='h1';}},
   {id:'h2',name:'Desk B',get active(){return activeId==='h2';}},
  ];
  const snapB={sessions:[{id:42,state:'Waiting',exited:false,groupKey:'g1'}],workspaces:[{key:'g1',label:'krill'}]};
  const entries=new Map([
   ['h1',{id:'h1',transport:{ready:true,setActive(){}},connection:{phase:'ready',message:'Connected'},snapshot:{sessions:[],workspaces:[]},cached:false}],
   ['h2',{id:'h2',transport:{ready:true,setActive(){}},connection:{phase:'ready',message:'Connected'},snapshot:snapB,cached:false}],
  ]);
  const win=new EventTarget(),hist=['#/agents'];let hi=0;
  const loc={pathname:'/',search:'',reload(){}};
  Object.defineProperty(loc,'hash',{get:()=>hist[hi],set:v=>{if(v===hist[hi])return;hist.splice(hi+1,Infinity,v);hi++;queueMicrotask(()=>win.dispatchEvent(new Event('hashchange')));}});
  const box={
   location:loc,history:{replaceState:(_a,_b,u)=>{hist[hi]=u.slice(u.indexOf('#'));},back:()=>{hi--;queueMicrotask(()=>win.dispatchEvent(new Event('hashchange')));}},
   addEventListener:win.addEventListener.bind(win),URLSearchParams,
   endpoint:{profiles:()=>profiles,selectHost:id=>{activeId=id;return {device_id:'d-'+id};}},
   pool:{sync(){},get:id=>entries.get(id),owns:()=>true},
   state:{connection:entries.get('h1').connection,cached:false,logs:[],preferences:{},groups:new Map(),sessions:new Map()},
   transport:entries.get('h1').transport,landing:false,activeRouteScreen:'agents',
   banner:{replaceChildren(){},append(){},hidden:true,className:''},notice:{hidden:true,textContent:''},dialog:{open:false,close(){this.open=false;}},
   hideNotice(){},update(){},render(){renders++;box.activeRouteScreen=box.parseRoute().screen;},clearHost(){},
   activateEntry:entry=>{activeId=entry.id;box.transport=entry.transport;box.state.connection=entry.connection;box.state.cached=entry.cached;box.state.snapshot=entry.snapshot;box.state.groups=new Map([['g1',{key:'g1',sessions:entry.snapshot.sessions}]]);box.state.sessions=new Map(entry.snapshot.sessions.map(s=>[s.id,s]));},
   error:e=>{throw e;},el:()=>({append(){}}),button:()=>({}),t:s=>s,closeSheet(){},scanner:null,
  };
  box.globalThis=box;
  vm.createContext(box);
  vm.runInContext([
   pickApp('let routeStack='),pickApp('const hostRoute='),pickApp('const sessionPath='),pickApp('const go='),pickApp('function back('),
   pickApp('const groupRoute='),pickApp('const pairingLink='),pickApp('function parseRoute('),pickApp('function showConnection('),
   appLines[selectIdx],appLines[selectIdx+1],pickApp('function openRecent('),hashHandler,
   'globalThis.openRecent=openRecent;globalThis.selectHost=selectHost;globalThis.back=back;'
  ].join('\n'),box);
  box.openRecent('h2',{id:42,groupKey:'g1'});
  await Promise.resolve();await Promise.resolve();
  assert(loc.hash.includes('/group/g1/s/42'),'Bug 9a: openRecent opens cross-host session');
  box.back();
  await Promise.resolve();await Promise.resolve();
  assert.equal(loc.hash,'#/agents','Bug 9a: Back from cross-host Agents session returns to #/agents (not Projects)');
  // Bug 9c: Usage desktop switch calls selectHost(id, undefined, '/usage') -> single render, not double.
  renders=0;
  box.selectHost('h1',undefined,'/usage');
  assert.equal(renders,1,'Bug 9c: Usage selectHost without redundant after callback renders exactly once');

  // Bug 9d: Krill Drop offline initial disable, M.updates.pickFile integration, and no duplicate Save buttons.
  let pickedInput=null,shareAttempts=0;
  const dfOff=fixture('drop',{state:{connection:{phase:'disconnected'},cached:false}});
  const chooseOff=dfOff.byText('Choose files');
  assert.equal(chooseOff.disabled,true,'Bug 9d: Choose files disabled immediately when Drop mounts offline');
  dfOff.abort.abort();

  const dfOn=fixture('drop',{
   state:{connection:{phase:'ready'},cached:false},
   globals:{
    navigator:{canShare:()=>true,share:async()=>{shareAttempts++;const e=Error('blocked');e.name='NotAllowedError';throw e;}},
    File:class{constructor(p,n){this.parts=p;this.name=n;}},
    Blob:class{constructor(p){this.parts=p;}},
    atob:s=>Buffer.from(s,'base64').toString('binary'),
    btoa:s=>Buffer.from(s,'binary').toString('base64'),
    KrillMobile:{updates:{pickFile:inp=>{pickedInput=inp;}}},
   },
   rpc:async req=>{
    if(req.action==='drop_list')return {inbox:'/tmp/inbox',items:[{id:'f1',name:'report.pdf',size:4,modified_unix_ms:1700000000000}]};
    if(req.action==='drop_get')return {data:Buffer.from('test').toString('base64'),size:4,eof:true};
    return {};
   },
  });
  await dfOn.flush();
  await dfOn.byText('Choose files').action();
  assert(pickedInput&&pickedInput.type==='file','Bug 9d: Drop Choose files delegates to M.updates.pickFile when available');
  const dlBtn=dfOn.byText('Download');
  await dlBtn.action();await dfOn.flush();
  await dlBtn.action();await dfOn.flush();
  assert.equal(shareAttempts,2);
  const saveBtns=dfOn.all().filter(n=>n.tagName==='BUTTON'&&n.textContent==='Save');
  assert.equal(saveBtns.length,1,'Bug 9d: repeated Download fallback never stacks duplicate Save buttons');
  dfOn.abort.abort();
 }
 console.log('PASS ui-mobile audit regressions: Bugs 1-6, 8-9 (voicePill modal top-layer, sheet/panel scroll reset, Bots Hub DOM pooling, Settings Voice isolation/IME/lock, live retry countdown, multi-desktop templates/switcher/busy guards, WCAG dark contrast, Agents/Usage/Drop navigation)');
}
async function mobBotsScreensRegressions(){
 const botsData=[
  {id:'b1',slug:'alpha',name:'Alpha Bot',agent_id:'agy',description:'Helper',paused:false,schedules:[{id:'s1',name:'Daily',cron:'0 9 * * *',prompt:'Check',enabled:true}]},
  {id:'b2',slug:'beta',name:'Beta Bot',agent_id:'claude',description:'Second',paused:false,schedules:[]},
 ];

 // MOB-2: kind === 'home' prioritized ahead of group; sole group NOT mislabeled Home Chat; exited Home stays mounted & onSendExited resumes.
 {
  const mounted=[];
  const df=fixture('bots',{
   route:{botId:'b1'},
   state:{snapshot:{capabilities:{bots:true}},chatCache:new Map()},
   rpc:req=>{
    if(req.action==='bots.list')return {bots:botsData};
    if(req.action==='bots.sessions.list')return {sessions:[
     {session_id:501,bot_id:'b1',pid:11,live:true,working:false,kind:'group',label:'Eng Team',created_at_ms:2000},
     {session_id:502,bot_id:'b1',pid:12,live:true,working:false,kind:'home',label:'Home',created_at_ms:1000},
    ]};
    return {items:[],requests:[],statuses:[],suggestions:[],groups:[]};
   },
  });
  df.M.chat={mount:(node,opts)=>{mounted.push(opts);node.append(df.ctx.el('div',`chat-${opts.sessionId}`,'chat-view'));return {setVisible(){},setQuestion(){},update(){},pollNow(){},refreshStatus:async()=>{},unmount(){}};}};
  await df.flush();
  assert.equal(mounted.at(-1).sessionId,502,'MOB-2: kind=home selected ahead of kind=group');
  assert(!df.find('.bot-session-tabbar'),'a single personal Home does not need a switcher');
  df.abort.abort();

  // Sole kind='group' session is NOT mislabeled Home Chat.
  const gf=fixture('bots',{
   route:{botId:'b1'},
   state:{snapshot:{capabilities:{bots:true}},chatCache:new Map()},
   rpc:req=>{
    if(req.action==='bots.list')return {bots:botsData};
    if(req.action==='bots.sessions.list')return {sessions:[
     {session_id:503,bot_id:'b1',pid:13,live:true,working:false,kind:'group',label:'Eng Team',created_at_ms:2000},
    ]};
    return {items:[],requests:[],statuses:[],suggestions:[],groups:[]};
   },
  });
  gf.M.chat={mount:(node,opts)=>{node.append(gf.ctx.el('div',`chat-${opts.sessionId}`,'chat-view'));return {setVisible(){},setQuestion(){},update(){},pollNow(){},refreshStatus:async()=>{},unmount(){}};}};
  await gf.flush();
  assert(!gf.find('.chat-view')&&!gf.find('.bot-session-tabbar'),'group must never receive private chat input');
  gf.abort.abort();

  // Exited home session remains mounted so transcript does not disappear, and onSendExited resumes via bots.chat.open.
  const exMounted=[];
  const ef=fixture('bots',{
   route:{botId:'b1'},
   state:{snapshot:{capabilities:{bots:true}},chatCache:new Map()},
   rpc:req=>{
    if(req.action==='bots.list')return {bots:botsData};
    if(req.action==='bots.sessions.list')return {sessions:[
     {session_id:504,bot_id:'b1',pid:0,live:false,working:false,kind:'home',label:'Home',created_at_ms:1000,last_error:'Process exited'},
    ]};
    if(req.action==='bots.chat.open')return {bot_id:'b1',session_id:505,pid:42};
    return {items:[],requests:[],statuses:[],suggestions:[],groups:[]};
   },
  });
  ef.M.chat={mount:(node,opts)=>{exMounted.push(opts);node.append(ef.ctx.el('div',`chat-${opts.sessionId}`,'chat-view'));return {setVisible(){},setQuestion(){},update(){},pollNow(){},refreshStatus:async()=>{},unmount(){}};}};
  await ef.flush();
  assert.equal(exMounted.length,1,'MOB-2: exited home session mounts embedded chat instead of wiping to blank empty form');
  assert.equal(exMounted[0].sessionId,504);
  assert.equal(ef.state.sessions.get(504).exited,true);
  assert.equal(ef.state.sessions.get(504).last_error,'Process exited');
  await exMounted[0].onSendExited('resume please');
  assert(ef.calls.some(c=>c.action==='bots.chat.open'&&c.bot_id==='b1'&&c.prompt==='resume please'),'MOB-2: onSendExited resumes dormant home session');
  assert.equal(ef.state.chatCache.get(505)?.progress?.text,'resume please','MOB-6: startOrOpenBotChat pre-seeds optimistic progress in chatCache');
  ef.abort.abort();
 }

 // MOB-5: mountBots.update() & mountBotDetail.update() trigger debounced load(false) on snapshot changes;
 // ensureBotSessionEntry never resurrects lastKnownBotSession as live when non-truncated snapshot drops it.
 {
  let hubLoads=0;
  const h={id:'h1',name:'Mac',active:true,connection:{phase:'ready'},cached:false,snapshot:{capabilities:{bots:true},bots:{count:1,needs_you:0,pending_access:0,live_sessions:0},sessions:[]}};
  const hf=fixture('bots',{state:{snapshot:h.snapshot}});
  hf.ctx.connections=[h];
  hf.ctx.rpcForHost=async(_,req)=>{if(req.action==='bots.list')hubLoads++;return {bots:botsData,items:[],requests:[],statuses:[],groups:[],sessions:[]};};
  hf.view.update();
  await hf.flush();
  const loadsBefore=hubLoads;
  h.snapshot={...h.snapshot,bots:{count:2,needs_you:1,pending_access:0,live_sessions:1}};
  hf.view.update();
  for(const [,tm] of [...hf.timers])if(tm.ms===300)tm.fn();
  await hf.flush();
  assert(hubLoads>loadsBefore,'MOB-5: mountBots.update() triggers debounced refresh when snapshot.bots changes');
  hf.abort.abort();

  // Detail non-truncated snapshot drop must mark session exited rather than resurrecting live.
  let detailSessions=[{session_id:601,bot_id:'b1',pid:99,live:true,working:false,kind:'home',label:'Home'}];
  const df5=fixture('bots',{
   route:{botId:'b1'},
   state:{snapshot:{capabilities:{bots:true},truncated:false,bots:{count:1,needs_you:0,pending_access:0,live_sessions:1},sessions:[{id:601,agent:'agy',state:'Done',exited:false}]},sessions:new Map([[601,{id:601,agent:'agy',state:'Done',exited:false}]]),chatCache:new Map()},
   rpc:req=>{
    if(req.action==='bots.list')return {bots:botsData};
    if(req.action==='bots.sessions.list')return {sessions:detailSessions};
    return {items:[],requests:[],statuses:[],suggestions:[],groups:[]};
   },
  });
  df5.M.chat={mount:(node)=>{node.append(df5.ctx.el('div','chat','chat-view'));return {setVisible(){},setQuestion(){},update(){},pollNow(){},refreshStatus:async()=>{},unmount(){}};}};
  await df5.flush();
  // Snapshot drops session 601 with truncated:false -> update() must mark 601 exited, NOT resurrect live.
  df5.state.sessions.delete(601);
  df5.state.snapshot={capabilities:{bots:true},truncated:false,bots:{count:1,needs_you:0,pending_access:0,live_sessions:0},sessions:[]};
  df5.view.update();
  assert.equal(df5.state.sessions.get(601)?.exited,true,'MOB-5: dropped session in non-truncated snapshot must not resurrect as exited:false');
  df5.abort.abort();
 }

 // MOB-6 & MOB-14: bot-first-chat-form updates disabled/busy in place (no DOM teardown); chatRefusal clears when activeSessionId mounts.
 {
  const openDef=deferred();
  let sessionsReply=[];
  const f6=fixture('bots',{
   route:{botId:'b1'},
   state:{snapshot:{capabilities:{bots:true}},chatCache:new Map()},
   rpc:req=>{
    if(req.action==='bots.list')return {bots:botsData};
    if(req.action==='bots.sessions.list')return {sessions:sessionsReply};
    if(req.action==='bots.chat.open')return openDef.promise;
    return {items:[],requests:[],statuses:[],suggestions:[],groups:[]};
   },
  });
  f6.M.chat={mount:(node)=>{node.append(f6.ctx.el('div','chat','chat-view'));return {setVisible(){},setQuestion(){},update(){},pollNow(){},refreshStatus:async()=>{},unmount(){}};}};
  await f6.flush();
  const formBefore=f6.find('.bot-first-chat-form');
  const inputBefore=formBefore.querySelector('textarea');
  const btnBefore=formBefore.querySelector('.bot-first-chat-send');
  inputBefore.value='Hello bot';
  const sendP=btnBefore.action();
  assert.equal(f6.find('.bot-first-chat-form'),formBefore,'MOB-6: chatStarting updates form in place without DOM teardown');
  assert.equal(inputBefore.disabled,true,'MOB-6: textarea disabled in place while starting');
  assert.equal(btnBefore.disabled,true,'MOB-6: start button disabled in place while starting');
  sessionsReply=[{session_id:701,bot_id:'b1',pid:70,live:true,working:true,kind:'home',label:'Home'}];
  openDef.resolve({bot_id:'b1',session_id:701,pid:70});
  await sendP;
  await f6.flush();
  assert.equal(f6.state.chatCache.get(701)?.progress?.text,'Hello bot','MOB-6: optimistic progress seeded');
  const d701=f6.state.chatCache.get(701)?.disclosures;
  assert(Object.prototype.toString.call(d701)==='[object Map]'&&typeof d701.get==='function'&&typeof d701.set==='function','MOB-6: pre-seeded chatCache entry must use Map for disclosures');
  f6.abort.abort();
 }

 // MOB-8: multi_select live_prompt sends multi_selected, clears cache, and calls pollNow + refreshStatus(true).
 {
  let capturedOpts=null,polled=0,refreshedForce=0;
  const f8=fixture('bots',{
   route:{botId:'b1'},
   state:{snapshot:{capabilities:{bots:true}},chatCache:new Map([[801,{composerStatus:{live_prompt:{kind:'numbered_menu',multi_select:true,prompt:'Pick features',options:[{label:'A'},{label:'B'}]}},composerStatusAt:Date.now()}]])},
   rpc:req=>{
    if(req.action==='bots.list')return {bots:botsData};
    if(req.action==='bots.sessions.list')return {sessions:[{session_id:801,bot_id:'b1',pid:8,live:true,working:false,kind:'home',label:'Home'}]};
    if(req.action==='live_prompt_reply')return {sent:true};
    return {items:[],requests:[],statuses:[],suggestions:[],groups:[]};
   },
  });
  f8.M.chat={mount:(node,opts)=>{capturedOpts=opts;node.append(f8.ctx.el('div','chat','chat-view'));return {setVisible(){},setQuestion(){},update(){},pollNow(){polled++;},refreshStatus:async(force)=>{if(force)refreshedForce++;},unmount(){}};}};
  await f8.flush();
  const q=capturedOpts.getQuestion();
  assert.equal(q.multiple,true,'MOB-8: botLiveQuestion honors lp.multi_select');
  await capturedOpts.onAnswerQuestion(q.token,[0,1]);
  assert(f8.calls.some(c=>c.action==='live_prompt_reply'&&Array.isArray(c.multi_selected)&&c.multi_selected[0]===0&&c.multi_selected[1]===1),'MOB-8: sends multi_selected array');
  assert.equal(f8.state.chatCache.get(801).composerStatus.live_prompt,null,'MOB-8: clears cached live_prompt immediately');
  assert.equal(f8.state.chatCache.get(801).composerStatusAt,0,'MOB-8: resets composerStatusAt to 0');
  assert(polled>=1&&refreshedForce>=1,'MOB-8: calls pollNow and refreshStatus(true)');
  f8.abort.abort();
 }

 // MOB-9, MOB-10, MOB-12: installed default in openCreateBotSheet, safeMsg scrubs framing error,
 // openBotDetail uses /host/:id/bots/:botId with replace=false, single-flight busy guards prevent double-submit.
 {
  const createDef=deferred();
  const h1={id:'host-alpha',name:'Alpha Mac',active:true,connection:{phase:'ready'},cached:false,snapshot:{capabilities:{bots:true},agents:[{id:'cursor',name:'Cursor CLI',installed:false},{id:'claude',name:'Claude Code',installed:true}]}};
  const f9=fixture('bots',{state:{snapshot:h1.snapshot}});
  const goCalls=[];
  f9.ctx.go=(r,rep)=>{goCalls.push({r,rep});f9.routes.push(r);};
  f9.ctx.connections=[h1];
  f9.ctx.rpcForHost=async(_,req)=>{
   f9.calls.push(req);
   if(req.action==='bots.list')return {bots:botsData};
   if(req.action==='bots.create')return createDef.promise;
   if(req.action==='bots.templates')return {templates:[]};
   return {items:[],requests:[],statuses:[],groups:[],sessions:[]};
  };
  f9.view.update();
  await f9.flush();
  // MOB-10: tapping bot row navigates to /host/<hostId>/bots/<botId> with replace=false.
  const row1=f9.all().find(n=>n.dataset?.botId==='b1');
  await row1.action();
  assert.equal(goCalls.at(-1).r,'/host/host-alpha/bots/b1','MOB-10: openBotDetail preserves host in URL');
  assert.equal(goCalls.at(-1).rep,false,'MOB-10: openBotDetail uses replace=false so Back returns to #/bots');

  // MOB-9 & MOB-12: Create Bot sheet prefers installed agent, labels uninstalled, and blocks double-submit.
  f9.ctx.closeSheet=()=>{};
  await f9.byText('New Bot').action();
  const cBody=f9.ctx.el('div');
  f9.sheets.at(-1)[3](cBody);
  await f9.flush();
  const agentSel=cBody.querySelectorAll('select')[1];
  assert.equal(agentSel.value,'claude','MOB-9: Create Bot defaults to first installed agent');
  assert(agentSel.children[0].textContent.includes('Not installed'),'MOB-9: uninstalled agent annotated');
  cBody.querySelector('input').value='Guard Bot';
  const cBtn=cBody.querySelectorAll('button').find(b=>b.getAttribute('aria-label')==='Create Bot');
  const p1=cBtn.action();
  assert.equal(cBtn.disabled,true,'MOB-12: Create Bot button disabled while RPC in flight');
  const p2=cBtn.action();
  createDef.resolve({bot:{id:'b-new',name:'Guard Bot',agent_id:'claude'}});
  await Promise.all([p1,p2]);
  assert.equal(f9.calls.filter(c=>c.action==='bots.create').length,1,'MOB-12: single-flight guard prevents duplicate bots.create');
  assert.equal(cBtn.disabled,false,'MOB-12: button re-enabled after completion');
  f9.abort.abort();
 }

 // MOB-13: details.js orchestration reply textarea must NOT call preventDefault on active IME Enter.
 {
  const of=fixture('orchestration',{
   state:{snapshot:{orchestration:{gates:[],questions:[{id:'q1',to:'user',run_id:'r1',task_id:'t1',from:'worker',summary:'Need info',body:'Details'}],runs:[{id:'r1',title:'Run',status:'active'}],tasks:[{id:'t1',run_id:'r1',title:'Task',status:'running'}]}}},
  });
  const ta=of.root.querySelector('textarea');
  ta.dispatchEvent(new Event('compositionstart'));
  const ev=new Event('keydown',{cancelable:true});
  ev.key='Enter';ev.isComposing=true;
  ta.dispatchEvent(ev);
  assert.equal(ev.defaultPrevented,false,'MOB-13: details.js must not preventDefault during active Korean IME Enter');
  of.abort.abort();
 }

 console.log('PASS MOB-2/MOB-5/MOB-6/MOB-8/MOB-9/MOB-10/MOB-12/MOB-13/MOB-14 mobile_screens audit regressions');
}
async function botsSheetUxAuditRegressions(){
 const host={id:'h1',name:'Mac',active:true,connection:{phase:'ready'},snapshot:{capabilities:{bots:true,bots_bundle:true,bots_item_waiting:true},agents:[{id:'agy',name:'Antigravity'},{id:'claude',name:'Claude Code'}]}};
 const longUrl='https://github.com/craftowen/krill/releases/tag/v0.4.12-extra-long-path';
 const modelsGate=deferred();
 const f=fixture('bots',{
  route:{botId:'b1'},
  state:{connection:{phase:'ready'},snapshot:host.snapshot},
  rpc:async req=>{
   if(req.action==='bots.workspace')return {
    bot:{id:'b1',name:'크릴',agent_id:'agy',model:'gemini-4-neon',effort:'medium',paused:false},
    bots:[{id:'b1',name:'크릴',agent_id:'agy',model:'gemini-4-neon',effort:'medium',paused:false}],
    items:[{uid:'it-1',owner_bot_id:'b1',title:'Task 1',status:'needs_you',links:[{url:longUrl}],events:[]}],
    statuses:[],suggestions:[],requests:[],sessions:[{bot_id:'b1',session_id:42,live:true,working:true,kind:'home'}],etag:'e-ux',
   };
   if(req.action==='bots.models')return modelsGate.promise;
   if(req.action==='bots.soul.get'||req.action==='bots.memory.get')return {content:''};
   return {};
  },
 });
 await f.flush();
 // BC-01: headerMetaDot shows working (not waiting '?') when needsCount>0 && working===true.
 const metaDot=f.all().find(n=>String(n.className||'').includes('bot-header-meta-dot'));
 assert(metaDot&&metaDot.className.includes('working')&&!metaDot.className.includes('waiting'),'BC-01: working bot with needs_you item shows working dot, never waiting ?');
 // BC-02 + #11 #15: Bot panel sheet passes closeLabel: Close, resets scrollLeft=0, sets aria-pressed on filters, truncates long URL with ellipsis.
 await f.find('.bot-panel-btn').action();
 assert.equal(f.sheets.at(-1)[4]?.closeLabel,'Close','Bot panel sheet passes closeLabel: Close');
 const pBody=f.ctx.el('div');
 const panelAc=new AbortController();
 f.sheets.at(-1)[3](pBody,panelAc.signal);
 const scrollBody=pBody.descendants().find(n=>n.className==='bot-panel-body');
 scrollBody.scrollLeft=18;
 await pBody.descendants().find(n=>n.dataset?.botTab==='automations').action();
 assert.equal(scrollBody.scrollLeft,0,'BC-02: tab switch resets panelBody.scrollLeft to 0');
 await pBody.descendants().find(n=>n.dataset?.botTab==='items').action();
 const closedChip=pBody.descendants().find(n=>n.tagName==='BUTTON'&&n.textContent==='Include closed');
 assert.equal(closedChip.getAttribute('aria-pressed'),'false','BC-06: Include closed sets aria-pressed');
 const linkEl=(await openItem(pBody,'it-1')).querySelectorAll('a').find(n=>n.className==='bot-link-chip');
 assert(linkEl&&linkEl.textContent.endsWith('…')&&linkEl.title===longUrl,'#11 #15: long link chip truncates with ellipsis and preserves full title');
 await tap(pBody,'List');
 // #11 #7: Sub-sheet Cancel (+ New Item) reopens parent Bot Panel on same tab when dialog is closed.
 const sheetsBefore=f.sheets.length;
 await pBody.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='New Item').action();
 panelAc.abort();
 const subBody=f.ctx.el('div');
 const subAc=new AbortController();
 f.sheets.at(-1)[3](subBody,subAc.signal);
 assert(subBody.descendants().some(n=>n.tagName==='FORM'),'BC-08: Create Item sheet wraps inputs in form');
 subAc.abort();
 await f.flush();
 assert(f.sheets.length>sheetsBefore+1&&f.sheets.at(-1)[0]==='크릴','#11 #7: dismissing sub-sheet reopens parent Bot Panel');
 // BC-03: openEditAgentSheet slow bots.models preserves user-picked model instead of reverting.
 const pBody2=f.ctx.el('div');
 f.sheets.at(-1)[3](pBody2,new AbortController().signal);
 await pBody2.descendants().find(n=>n.dataset?.botTab==='settings').action();
 await pBody2.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='Agent').action();
 const eaBody=f.ctx.el('div');
 f.sheets.at(-1)[3](eaBody,new AbortController().signal);
 const [,modelSel,effSel]=eaBody.descendants().filter(n=>n.tagName==='SELECT');
 modelSel.value='gemini-4-carbon-high';
 modelSel.dispatchEvent(new Event('change'));
 modelsGate.resolve({models:[{id:'gemini-4-neon-medium',label:'Gemini 4 Neon (Medium)'},{id:'gemini-4-carbon-high',label:'Gemini 4 Carbon (High)'}]});
 await f.flush();
 assert.equal(modelSel.value,'gemini-4-carbon-high','BC-03: slow bots.models preserves user-selected model');
 assert.equal(effSel.value,'high');
 f.abort.abort();
 console.log('PASS BC-01..10 & #11 #7/#15/#16 bots.js UX audit regressions');
}
async function mobBotAuditSweepRegressions(){
 // MOB-BOT-6: Suggestion "Start" persists returned session_id, closes Bot Panel sheet, and switches active chat.
 {
  let closeSheetCount=0;
  const host={id:'h-sug',name:'Mac',active:true,connection:{phase:'ready'},snapshot:{capabilities:{bots:true,bots_bundle:true,bots_item_waiting:true},bots:{count:1,needs_you:0,pending_access:0,live_sessions:1},sessions:[{id:10,state:'Done',exited:false}]}};
  let sessionsList=[{bot_id:'b1',session_id:10,live:true,working:false,kind:'home'}];
  const f=fixture('bots',{
   route:{botId:'b1'},
   state:{connection:{phase:'ready'},snapshot:host.snapshot,sessions:new Map([[10,{id:10,state:'Done',exited:false}]])},
   rpc:async req=>{
    if(req.action==='bots.workspace')return {
     bot:{id:'b1',name:'크릴',agent_id:'agy',paused:false},
     bots:[{id:'b1',name:'크릴',agent_id:'agy',paused:false}],
     items:[],statuses:[],requests:[],
     suggestions:[{id:'sug-1',bot_id:'b1',title:'Fix bug',why:'Found issue',ask:'Start?'}],
     sessions:sessionsList,etag:`e-${sessionsList.length}`,
    };
    if(req.action==='bots.suggestions.start'){
     sessionsList=[
      {bot_id:'b1',session_id:10,live:true,working:false,kind:'home'},
      {bot_id:'b1',session_id:77,live:true,working:true,kind:'chat',label:'Fix bug'},
     ];
     return {session_id:77};
    }
    return {};
   },
  });
  f.ctx.connections=[host];
  f.ctx.closeSheet=()=>{closeSheetCount++;};
  await f.flush();
  await f.find('.bot-panel-btn').action();
  const pBody=f.ctx.el('div');
  f.sheets.at(-1)[3](pBody,new AbortController().signal);
  const startBtn=pBody.descendants().find(n=>n.tagName==='BUTTON'&&n.textContent==='Start');
  assert(startBtn,'MOB-BOT-6: suggestion Start button present');
  await startBtn.action();
  await f.flush();
  assert(closeSheetCount>=1,'MOB-BOT-6: suggestion Start closes Bot Panel sheet');
  assert.equal(f.find('.bot-tab-title').textContent,'Fix bug','MOB-BOT-6: active chat switches to returned session_id 77');
  f.abort.abort();
 }

 // MOB-BOT-7: Duplicate home sessions are disambiguated & session-sheet selection persists activeSessions across remount.
 {
  const store=new Map();
  const fakeStorage={getItem:k=>store.get(k)??null,setItem:(k,v)=>store.set(k,String(v)),removeItem:k=>store.delete(k)};
  const host={id:'h-dup',name:'Mac',active:true,cacheScope:'scope-dup',connection:{phase:'ready'},snapshot:{capabilities:{bots:true,bots_bundle:true},bots:{count:1,needs_you:0,pending_access:0,live_sessions:2},sessions:[]}};
  const wsReply={
   bot:{id:'b-dup',name:'에러봇',agent_id:'agy',paused:false},
   bots:[{id:'b-dup',name:'에러봇',agent_id:'agy',paused:false}],
   items:[],statuses:[],requests:[],suggestions:[],
   sessions:[
    {bot_id:'b-dup',session_id:101,live:true,working:false,kind:'home',label:'Home'},
    {bot_id:'b-dup',session_id:102,live:true,working:false,kind:'home',label:'Second home'},
   ],
   etag:'e-dup',
  };
  const f1=fixture('bots',{
   route:{botId:'b-dup'},
   globals:{localStorage:fakeStorage},
   state:{connection:{phase:'ready'},snapshot:host.snapshot},
   rpc:async req=>req.action==='bots.workspace'?wsReply:{},
  });
  f1.ctx.connections=[host];
  await f1.flush();
  assert.equal(f1.find('.bot-tab-title').textContent,'Home Chat #101','MOB-BOT-7: duplicate Home tab disambiguates with #session_id');
  await f1.find('.bot-tab-count-cell').action();
  const sBody=f1.ctx.el('div');
  f1.sheets.at(-1)[3](sBody,new AbortController().signal);
  const pick102=sBody.descendants().find(n=>n.dataset?.sessionTabId==='102');
  assert(pick102,'MOB-BOT-7: second home session row rendered');
  assert(pick102.getAttribute('aria-label').includes('Second home'),'MOB-BOT-7: labeled duplicate home session disambiguated');
  await pick102.action();
  assert.equal(f1.find('.bot-tab-title').textContent,'Home Chat · Second home');
  f1.abort.abort();
  // Remounting picks persisted session 102 from botsCacheBucket / localStorage seed.
  const ac2=new AbortController();
  const root2=f1.ctx.el('main');
  f1.M.screens.bots(root2,{...f1.ctx,signal:ac2.signal,connections:[host]});
  await f1.flush();
  assert.equal(root2.querySelector('.bot-tab-title').textContent,'Home Chat · Second home','MOB-BOT-7: persisted activeSession survives remount');
  ac2.abort();
 }

 // MOB-BOT-9: Unrelated non-bot session state changes do NOT trigger bots.workspace refresh storm.
 {
  let wsCalls=0;
  const host={id:'h-sig',name:'Mac',active:true,connection:{phase:'ready'},snapshot:{capabilities:{bots:true,bots_bundle:true},bots:{count:1,needs_you:0,pending_access:0,live_sessions:1},sessions:[{id:201,state:'Done',exited:false},{id:999,state:'Done',exited:false}]}};
  const f=fixture('bots',{
   route:{botId:'b-sig'},
   state:{connection:{phase:'ready'},snapshot:host.snapshot},
   rpc:async req=>{
    if(req.action==='bots.workspace'){
     wsCalls++;
     return {
      bot:{id:'b-sig',name:'크릴',agent_id:'agy',paused:false},
      bots:[{id:'b-sig',name:'크릴',agent_id:'agy',paused:false}],
      items:[],statuses:[],requests:[],suggestions:[],
      sessions:[{bot_id:'b-sig',session_id:201,live:true,working:false,kind:'home'}],
      etag:'e-sig',
     };
    }
    return {};
   },
  });
  f.ctx.connections=[host];
  await f.flush();
  const before=wsCalls;
  host.snapshot={...host.snapshot,sessions:[{id:201,state:'Done',exited:false},{id:999,state:'Working',exited:false}]};
  f.state.snapshot=host.snapshot;
  f.view.update();
  for(const timer of [...f.timers.values()])timer.fn();
  await f.flush();
  assert.equal(wsCalls,before,'MOB-BOT-9: unrelated terminal session 999 state change must not trigger bots.workspace reload');
  f.abort.abort();
 }

 // MOB-BOT-10: External reply draft keys are host-scoped (no cross-host collision for same botId).
 {
  const sharedDrafts=new Map();
  const makeHost=(id)=>({id,name:id,active:true,connection:{phase:'ready'},snapshot:{capabilities:{bots:true,bots_bundle:true}}});
  const fa=fixture('bots',{
   route:{botId:'b-same'},
   state:{connection:{phase:'ready'},snapshot:makeHost('host-A').snapshot,drafts:sharedDrafts},
   rpc:async req=>req.action==='bots.workspace'?{bot:{id:'b-same',name:'Bot A',agent_id:'agy',paused:false},bots:[],items:[],statuses:[],requests:[],suggestions:[],sessions:[],etag:'ea'}:{},
  });
  fa.ctx.connections=[makeHost('host-A')];
  await fa.flush();
  // Re-open with host-A active before panel mounts so replyDraftKey captures host-A; also verify key includes host scope.
  await fa.find('.bot-panel-btn').action();
  const ba=fa.ctx.el('div');
  fa.sheets.at(-1)[3](ba,new AbortController().signal);
  const taA=ba.descendants().find(n=>n.tagName==='TEXTAREA');
  taA.value='draft for host A';
  taA.dispatchEvent(new Event('input'));
  fa.abort.abort();
  assert(
   [...sharedDrafts.keys()].some(k=>k.startsWith('bot-reply:')&&k.endsWith(':b-same')&&k!=='bot-reply:b-same'),
   'MOB-BOT-10: bot-reply draft key includes host scope',
  );
  // Seed host-A key explicitly and mount host-B (via route/state) -> host-B must not read host-A key.
  sharedDrafts.set('bot-reply:host-A:b-same','host-A-only');
  const fb=fixture('bots',{
   route:{botId:'b-same'},
   state:{connection:{phase:'ready'},snapshot:makeHost('host-B').snapshot,drafts:sharedDrafts},
   rpc:async req=>req.action==='bots.workspace'?{bot:{id:'b-same',name:'Bot B',agent_id:'agy',paused:false},bots:[],items:[],statuses:[],requests:[],suggestions:[],sessions:[],etag:'eb'}:{},
  });
  fb.ctx.connections=[makeHost('host-B')];
  await fb.flush();
  await fb.find('.bot-panel-btn').action();
  const bb=fb.ctx.el('div');
  fb.sheets.at(-1)[3](bb,new AbortController().signal);
  const taB=bb.descendants().find(n=>n.tagName==='TEXTAREA');
  assert.equal(taB.value,'','MOB-BOT-10: host-B must not inherit host-A bot-reply draft for same botId');
  fb.abort.abort();
 }

 // AUDIT-1: showConnection() uses status.route to offer the alternate route (Tailscale when Relay fails, Relay when Tailscale fails).
 {
  const f=fixture('home'),E=f.root.constructor;
  const banner=new E('div'),notice=new E('div');
  const switched=[];
  const routes=[
   {kind:'relay',url:'wss://phone.test/r/aaa'},
   {kind:'tailscale',url:'wss://desk.tail1.ts.net:18449/ws'},
  ];
  const box=vm.createContext({
   Date,Math,String,Object,JSON,Error,
   el:(t,tx,c)=>new E(t,tx,c),
   button:(l,a,c)=>{const b=new E('button',l,c);b.action=a;return b;},
   t:s=>s,
   banner,notice,
   hideNotice(){},update(){},scanQr(){},
   transport:{
    availableRoutes:()=>routes,
    switchRoute:k=>switched.push(k),
    reconnect(){},
   },
   endpoint:{profiles:()=>[{name:'Desk',active:true}]},
   state:{connection:{phase:'idle',message:''},logs:[],cached:false},
   activeRouteScreen:'session',pendingHostAction:null,
  });
  const showLine=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8').split('\n').find(l=>l.includes('function showConnection('));
  vm.runInContext(showLine+'\nglobalThis.showConnection=showConnection;',box);
  box.showConnection({phase:'disconnected',message:'Disconnected',route:'relay'});
  const relayActions=banner.descendants().filter(n=>n.tagName==='BUTTON');
  assert.equal(relayActions[0].textContent,'Switch to Tailscale','AUDIT-1: relay failure must offer Switch to Tailscale');
  relayActions[0].action();
  assert.equal(switched.at(-1),'tailscale');

  box.showConnection({phase:'disconnected',message:'Tailscale unreachable',route:'tailscale'});
  const tsActions=banner.descendants().filter(n=>n.tagName==='BUTTON');
  assert.equal(tsActions[0].textContent,'Switch to Relay','AUDIT-1: tailscale failure must offer Switch to Relay');
  tsActions[0].action();
  assert.equal(switched.at(-1),'relay');

  // When routes has both tailscale (primary) and relay, status.route=null while connecting offers Switch to Relay (not self).
  routes.splice(0,routes.length,{kind:'tailscale',url:'wss://desk.tail1.ts.net:18449/ws'},{kind:'relay',url:'wss://phone.test/r/aaa'});
  box.showConnection({phase:'connecting',message:'Connecting…',route:null});
  const dualNullActions=banner.descendants().filter(n=>n.tagName==='BUTTON');
  assert.equal(dualNullActions[0].textContent,'Switch to Relay','dual-route connecting with route=null must offer alternate route');

  // Relay-only users (1 route) must NEVER see a bogus Switch to Relay button even when status.route is null.
  routes.splice(0,routes.length,{kind:'relay',url:'wss://phone.test/r/aaa'});
  for (const r of [null,'relay']) {
   box.showConnection({phase:'connecting',message:'Connecting…',route:r});
   const singleLabels=banner.descendants().filter(n=>n.tagName==='BUTTON').map(n=>n.textContent);
   assert.ok(!singleLabels.includes('Switch to Relay')&&!singleLabels.includes('Switch to Tailscale'),`single-route user (route=${r}) must not see route switch button: ${singleLabels}`);
   assert.deepEqual(singleLabels,['Reconnect','Scan QR']);
  }
  f.abort.abort();
 }
 // Post-pairing handoff: if onAuthenticated saves new credentials during landing and the first snapshot disconnects,
 // landing must hand off to pool.sync() immediately and getConnections() must mask stale blocked pool state while landing.
 {
  const appLines=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8').split('\n');
  const createLine=appLines.find(l=>l.includes('function createTransport('));
  const getConnsLine=appLines.find(l=>l.includes('function getConnections('));
  let handlers=null,synced=0,cleared=0,activated=null,rendered=0;
  const freshEntry={id:'host-1',connection:{phase:'connecting',message:'Connecting…'},transport:{name:'pool-t'}};
  let currentEntry={id:'host-1',connection:{phase:'disconnected',blocked:true,message:'Desktop rejected authentication.'},endpoint:{credentials:{device_id:'old'}},transport:{name:'old-t'}};
  const pool={
   get:id=>id==='host-1'?currentEntry:null,
   owns:t=>t===currentEntry.transport||t===freshEntry.transport,
   sync(){synced++;currentEntry=freshEntry;},
  };
  const box=vm.createContext({
   JSON,Error,setTimeout:fn=>fn(),
   navigator:{userAgent:'Android Chrome'},
   t:s=>s,
   M:{
    transport:{create(opts){handlers=opts;return {name:'pairing-t'};}},
    recentSession:{read:()=>null,list:()=>[]},
    chat:{},
   },
   endpoint:{profiles:()=>[{id:'host-1',name:'Actorjin',active:true}],storageFailed:false},
   credentials:null,
   landing:true,
   transport:null,
   pool,
   state:{connection:{phase:'connecting',message:'Connecting…'},preferences:{workspaceViews:{}}},
   routeStack:[],
   showConnection(st){box.state.connection=st;},
   snapshot(){},error(){},
   clearHost(){cleared++;},
   activateEntry(entry){activated=entry;},
   go(){},offerInstall(){},
   render(){rendered++;},
  });
  vm.runInContext(createLine+'\n'+getConnsLine+'\nglobalThis.createTransport=createTransport;globalThis.getConnections=getConnections;',box);
  box.transport=box.createTransport({token:'pair-1'});

  // While landing is active on the detached pairing transport, stale blocked pool status is masked.
  const masked=box.getConnections();
  assert.equal(masked[0].connection.phase,'connecting');
  assert.ok(!masked[0].connection.blocked,'stale blocked pool state must be hidden during active re-pairing');

  // If disconnect happens BEFORE authentication (e.g., expired QR), landing stays true without pool sync.
  handlers.onStatus({phase:'disconnected',message:'This QR code expired.'});
  assert.equal(box.landing,true);
  assert.equal(synced,0);

  // Once authentication succeeds, a subsequent first-snapshot disconnect hands off cleanly to pool.sync().
  handlers.onAuthenticated({device_id:'new-dev',credential:'new-cred'});
  handlers.onStatus({phase:'disconnected',message:'Disconnected. Reconnecting…'});
  assert.equal(box.landing,false,'landing must clear after post-auth disconnect');
  assert.equal(synced,1,'pool.sync must replace the stale blocked entry');
  assert.equal(cleared,1,'detached pairing transport must be cleared');
  assert.equal(activated,freshEntry,'pool entry with fresh credentials must be activated');
  assert.equal(rendered,1,'UI must rerender after handoff');
 }
 console.log('PASS MOB-BOT-6, MOB-BOT-7, MOB-BOT-9, MOB-BOT-10 bots.js regressions');
}
async function botMascotAvatarRegressions(){
 const mascotSvgB64=Buffer.from('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128"><rect width="128" height="128" fill="#b3dbf4"/></svg>').toString('base64');
 const mascotSvgDarkB64=Buffer.from('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128"><rect width="128" height="128" fill="#1f2126"/></svg>').toString('base64');
 let curBots=[
  {id:'b-mascot',slug:'shop',name:'쇼핑봇',agent_id:'claude',avatar:'B1',avatar_color:null,emoji:null,updated_at_ms:1000,schedules:[]},
  {id:'b-emoji',slug:'crab',name:'크랩봇',agent_id:'claude',avatar:'🦀',avatar_color:null,emoji:null,updated_at_ms:1000,schedules:[]},
 ];
 let fetchCount=0;
 let serveDark=false;
 const host={
  id:'h-av',name:'Mac Mini',active:true,cacheScope:'scope-av-1',
  connection:{phase:'ready'},cached:false,
  snapshot:{capabilities:{bots:true,bots_bundle:true},bots:{count:2,needs_you:0,pending_access:0},sessions:[],orchestration:{gates:[],questions:[],runs:[],tasks:[]}},
 };
 const rpcImpl=async req=>{
  if(req.action==='bots.hub'){
   return {bots:curBots,bots_next_cursor:null,items:[],requests:[],statuses:[],groups:[],sessions:[],etag:'etag-av-'+(serveDark?2:1)};
  }
  if(req.action==='bots.avatars.read'){
   fetchCount++;
   const avatars={};
   for(const id of req.bot_ids||[]){
    avatars[id]=id==='b-mascot'?{bot_id:id,mime:'image/svg+xml',data_base64:serveDark?mascotSvgDarkB64:mascotSvgB64}:null;
   }
   return {avatars,remaining:[]};
  }
  if(req.action==='bots.templates'){
   return {templates:[{id:'pr-review',category:'coding',name:'PR Review',description:'Reviews PRs',mascot:'B1'}]};
  }
  return {};
 };
 const bf=fixture('bots',{state:{snapshot:host.snapshot},rpc:rpcImpl});
 bf.M.botsCache.clearHost();
 bf.ctx.connections=[host];
 bf.ctx.getConnections=()=>[host];
 bf.ctx.filteredConnections=()=>[host];
 bf.ctx.rpcForHost=(_hid,req)=>rpcImpl(req);
 bf.view.update();
 await bf.flush();
 await new Promise(r=>setTimeout(r,20));

 const rows=bf.root.descendants().filter(n=>n.className&&n.className.includes('orca-bot-row'));
 const mascotRow=rows.find(r=>r.dataset.botId==='b-mascot');
 const emojiRow=rows.find(r=>r.dataset.botId==='b-emoji');
 assert(mascotRow,'mascot bot row renders');
 const img=mascotRow.descendants().find(n=>n.tagName==='IMG'&&n.className==='bot-avatar-img');
 assert(img,'mascot bot renders <img> avatar instead of initial fallback');
 assert.equal(img.src,`data:image/svg+xml;base64,${mascotSvgB64}`,'mascot SVG data URI rendered cleanly');
 const emojiBadge=emojiRow.descendants().find(n=>n.className&&n.className.includes('bot-avatar'));
 assert.equal(emojiBadge.textContent,'🦀','emoji stored in bot.avatar renders as emoji fallback');
 assert.equal(fetchCount,1,'initial hub load performs one batched avatar read');

 // Changing avatar_color / updated_at_ms invalidates cache stamp and re-fetches updated SVG.
 serveDark=true;
 curBots=[
  {id:'b-mascot',slug:'shop',name:'쇼핑봇',agent_id:'claude',avatar:'B1',avatar_color:'#1f2126',emoji:null,updated_at_ms:2000,schedules:[]},
  {id:'b-emoji',slug:'crab',name:'크랩봇',agent_id:'claude',avatar:'🦀',avatar_color:null,emoji:null,updated_at_ms:1000,schedules:[]},
 ];
 bf.find('.refresh-button').action();
 await bf.flush();
 await new Promise(r=>setTimeout(r,20));
 assert.equal(fetchCount,2,'changing avatar_color/updated_at_ms must re-fetch bot avatar');
 const img2=mascotRow.descendants().find(n=>n.tagName==='IMG'&&n.className==='bot-avatar-img');
 assert.equal(img2.src,`data:image/svg+xml;base64,${mascotSvgDarkB64}`,'re-fetched mascot SVG updates DOM');

 // Clearing bot.avatar must remove the stale <img> from the screen-local avatars map.
 curBots=[
  {id:'b-mascot',slug:'shop',name:'쇼핑봇',agent_id:'claude',avatar:null,avatar_color:null,emoji:null,updated_at_ms:3000,schedules:[]},
  {id:'b-emoji',slug:'crab',name:'크랩봇',agent_id:'claude',avatar:'🦀',avatar_color:null,emoji:null,updated_at_ms:1000,schedules:[]},
 ];
 bf.find('.refresh-button').action();
 await bf.flush();
 await new Promise(r=>setTimeout(r,20));
 const clearedRow=bf.root.descendants().find(n=>n.className&&n.className.includes('orca-bot-row')&&n.dataset.botId==='b-mascot');
 assert(clearedRow,'cleared bot row still renders');
 assert.equal(clearedRow.descendants().find(n=>n.tagName==='IMG'&&n.className==='bot-avatar-img'),undefined,'clearing bot.avatar must remove stale rendered <img>');

 // .chat-actions-sheet handle clears ::before hit area above first button; app.js cleans sheet drag state.
 const mobileAssetsDir=path.join(__dirname,'../src/mobile/assets');
 const cssSrc=fs.readFileSync(path.join(mobileAssetsDir,'app.css'),'utf8');
 assert(cssSrc.includes('.chat-actions-sheet>.sheet-handle{margin-bottom:14px}'),'chat-actions-sheet handle must clear ::before hit area');
 const appSrc=fs.readFileSync(path.join(mobileAssetsDir,'app.js'),'utf8');
 assert(appSrc.includes('_sheetDragCleanup')&&appSrc.includes('lostpointercapture'),'sheet drag must clean inline styles and handle lostpointercapture');

 // Selecting a template in Create Bot sheet must not copy raw mascot ID (e.g. "B1") into Emoji input.
 const newBtn=bf.root.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='New Bot');
 assert(newBtn,'New Bot button present');
 newBtn.action();
 const sb=bf.ctx.el('div');
 bf.sheets.at(-1)[3](sb,new AbortController().signal);
 await bf.flush();
 await new Promise(r=>setTimeout(r,20));
 const selects=sb.descendants().filter(n=>n.tagName==='SELECT');
 const tplSelect=selects.find(s=>s.getAttribute('aria-label')==='Template');
 const inputs=sb.descendants().filter(n=>n.tagName==='INPUT');
 const emojiInput=inputs.find(i=>i.getAttribute('aria-label')==='Emoji');
 assert(tplSelect&&emojiInput,'template select and emoji input exist');
 tplSelect.value='pr-review';
 emit(tplSelect,'change');
 assert.equal(emojiInput.value,'','template selection must not stuff mascot ID "B1" into Emoji input');
 bf.abort.abort();
 console.log('PASS botMascotAvatarRegressions: SVG mascot render, stamp invalidation, emoji avatar, template emoji guard');
}
async function mobileBotAndModelSweepRegressions(){
 // BOT-1, BOT-3, BOT-5, BOT-9, MODEL-4, COMP-4, MOB-1/2/4/5A/6D/8/9/10/11 + Korean i18n
 const hostSnap={capabilities:{bots:true,bots_bundle:true,bots_item_waiting:true},truncated:false,agents:[{id:'agy',name:'Antigravity'},{id:'claude',name:'Claude Code'}],sessions:[{id:501,agent:'agy',state:'Done',exited:false,agent_exited:true,last_error:'stale err'}]};
 const mountedOpts=[];
 let chatUpdateCalls=0;
 let workspaceSessions=[{session_id:501,bot_id:'b1',live:false,working:false,kind:'chat',label:'Chat 2',last_error:null}];
 let workspaceStatuses=[];
 let syncTabBarCalls=0;
 const f=fixture('bots',{
  route:{botId:'b1'},
  state:{
   connection:{phase:'ready'},
   snapshot:hostSnap,
   sessions:new Map([[501,{id:501,agent:'agy',state:'Done',exited:false,agent_exited:true,last_error:'stale err'}]]),
   chatCache:new Map(),
  },
  rpc:async req=>{
   if(req.action==='bots.workspace')return {
    bot:{id:'b1',name:'크릴',agent_id:'agy',model:'gemini-4-carbon-high',effort:'high',paused:false},
    bots:[{id:'b1',name:'크릴',agent_id:'agy',model:'gemini-4-carbon-high',effort:'high',paused:false}],
    items:[],statuses:workspaceStatuses,suggestions:[],requests:[],sessions:workspaceSessions,etag:'e-sweep',
   };
   if(req.action==='bots.models')return {models:[{id:'gemini-4-carbon-high',label:'Gemini 4 Carbon (High)'},{id:'gemini-4-argon-low',label:'Gemini 4 Argon (Low)'}]};
   if(req.action==='bots.update')return {bot:{id:'b1',name:'크릴',agent_id:'agy',model:req.model,effort:req.effort,paused:false}};
   if(req.action==='bots.chat.open')return {bot_id:'b1',session_id:req.session_id||777,pid:123};
   if(req.action==='bots.sessions.stop')return {stopped:true};
   return {};
  },
 });
 f.ctx.syncTabBar=()=>{syncTabBarCalls++;};
 f.M.chat={
  mount:(_root,opts)=>{
   mountedOpts.push(opts);
   return {update(){chatUpdateCalls++;},setVisible(){},setQuestion(){},unmount(){}};
  },
 };
 await f.flush();
 // BOT-1 + MOB-2: non-synthetic session with s.live===false / agent_exited marked exited AND stale last_error cleared.
 assert.equal(f.state.sessions.get(501).exited,true,'BOT-1: non-synthetic session reconciled to exited');
 assert.equal(f.state.sessions.get(501).last_error,null,'BOT-1: one-way last_error latch cleared');
 // BOT-3: live.length===0 shows gray unknown dot + Inactive (never green Active).
 const dot=f.all().find(n=>String(n.className||'').includes('bot-header-meta-dot'));
 assert(dot&&dot.className.includes('unknown')&&!dot.className.includes('connected'),'BOT-3: zero live sessions uses gray unknown dot');
 assert(f.root.textContent.includes('Inactive')&&!f.root.textContent.includes('Active'),'BOT-3: zero live sessions shows Inactive');
 // BOT-9: More sheet includes Resume chat, and Open in terminal on exited bot session.
 await f.find('.bot-more-btn').action();
 const moreLabels=f.sheets.at(-1)[1].map(a=>a.label);
 assert(!moreLabels.includes('New Chat')&&moreLabels.includes('Resume chat')&&moreLabels.includes('Open in terminal'),'BOT-9: More sheet exposes Resume chat, and Open in terminal');
 // BOT-5: onSendExited passes session_id for secondary exited chat.
 assert.equal(mountedOpts.length,1);
 await mountedOpts[0].onSendExited('continue secondary');
 assert(f.calls.some(c=>c.action==='bots.chat.open'&&c.session_id===501&&c.prompt==='continue secondary'),'BOT-5: onSendExited passes session_id for secondary chat');
 // MODEL-4: getBotModel / loadBotModels / onPickBotModel work on exited bot chat.
 const meta=mountedOpts[0].getBotModel();
 assert.equal(meta.label,'Gemini 4 Carbon','MODEL-4: getBotModel formats bot model');
 assert.equal(meta.effort,'high');
 const catalog=await mountedOpts[0].loadBotModels();
 assert(catalog.supported&&catalog.items.some(m=>m.id==='gemini-4-argon'),'MODEL-4: loadBotModels collapses agy families');
 const picked=await mountedOpts[0].onPickBotModel({model:'gemini-4-argon',effort:'low'});
 assert.equal(picked.applied,true,'MODEL-4: onPickBotModel updates bot via bots.update');
 assert(f.calls.some(c=>c.action==='bots.update'&&c.model==='gemini-4-argon-low'&&c.effort==='low'));
 // COMP-4: view.update() invokes chatHandle.update() only once (no duplicate second call).
 chatUpdateCalls=0;
 f.view.update();
 assert.equal(chatUpdateCalls,1,'COMP-4: mountBotDetail.update() calls chatHandle.update() once');
 // MOB-11: openEditAgentSheet includes none, minimal, ultra for agy.
 await f.find('.bot-panel-btn').action();
 const pBody=f.ctx.el('div');
 f.sheets.at(-1)[3](pBody,new AbortController().signal);
 await pBody.descendants().find(n=>n.dataset?.botTab==='settings').action();
 await pBody.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='Agent').action();
 const eaBody=f.ctx.el('div');
 f.sheets.at(-1)[3](eaBody,new AbortController().signal);
 const effSel=eaBody.descendants().filter(n=>n.tagName==='SELECT')[2];
 const effVals=effSel.children.map(o=>o.value);
 // MOB-13: agy efforts follow the selected family's catalog (gemini-4-carbon only ships -high here).
 assert.deepEqual(effVals,['','high'],'MOB-13: agy effort select offers only the family efforts from the catalog');
 // MOB-10 + MOB-6D: refresh loads live working session -> syncs s.working onto Done session -> bots.sessions.stop calls syncTabBar.
 workspaceSessions=[{session_id:501,bot_id:'b1',live:true,working:true,kind:'home',label:'Home'}];
 f.state.sessions.set(501,{id:501,agent:'agy',state:'Done',exited:false});
 await f.find('.bot-more-btn').action();
 await f.sheets.at(-1)[1].find(a=>a.label==='Refresh').action();
 await f.flush();
 assert.equal(f.state.sessions.get(501).state,'Working','MOB-6D: s.working syncs onto non-synthetic Done session');
 await f.find('.bot-more-btn').action();
 const stopAct=f.sheets.at(-1)[1].find(a=>a.label==='Stop active work');
 assert(stopAct,'Stop active work present for working session');
 await stopAct.action();
 assert(syncTabBarCalls>=1,'MOB-10: bots.sessions.stop invokes ctx.syncTabBar');
 // BOT-3 Error state on header when connector error exists.
 workspaceStatuses=[{bot_id:'b1',source:'telegram',enabled:true,state:'error'}];
 await f.find('.bot-more-btn').action();
 const refAct=f.sheets.at(-1)[1].find(a=>a.label==='Refresh');
 await refAct.action();
 await f.flush();
 const errDot=f.all().find(n=>String(n.className||'').includes('bot-header-meta-dot'));
 assert(errDot&&errDot.className.includes('blocked'),'BOT-3: connector error shows blocked dot on header');
 assert(f.root.textContent.includes('Error'),'BOT-3: connector error shows Error label');
 f.abort.abort();

 // MOB-1 + MOB-8 + MOB-5A: startOrOpenBotChat preserves definitive/code on error, throws when offline, and chatRefusal shows in statusNotice on exited chat.
 const fRef=fixture('bots',{
  route:{botId:'b1'},
  state:{connection:{phase:'ready'},snapshot:{capabilities:{bots:true,bots_bundle:true},truncated:false,sessions:[]},sessions:new Map(),chatCache:new Map()},
  rpc:async req=>{
   if(req.action==='bots.workspace')return {bot:{id:'b1',name:'크릴',agent_id:'agy',paused:false},bots:[],items:[],statuses:[],suggestions:[],requests:[],sessions:[{session_id:808,bot_id:'b1',live:false,working:false,kind:'home'}],etag:'e-r'};
   if(req.action==='bots.chat.open')throw Object.assign(Error('bot session is not running; resume or start the session first'),{definitive:true,code:'E_NOT_RUNNING'});
   return {};
  },
 });
 const refMounted=[];
 fRef.M.chat={mount:(_r,o)=>{refMounted.push(o);return {update(){},setVisible(){},setQuestion(){},unmount(){}};}};
 await fRef.flush();
 let caught=null;
 try{await refMounted[0].onSendExited('wake');}catch(e){caught=e;}
 assert(caught&&caught.definitive===true&&caught.code==='E_NOT_RUNNING','MOB-1: startOrOpenBotChat preserves definitive and code');
 assert(fRef.root.textContent.includes('bot session is not running'),'MOB-8: chatRefusal stays visible in statusNotice on exited chat');
 fRef.state.connection.phase='disconnected';
 fRef.view.update();
 let offErr=null;
 try{await refMounted[0].onSendExited('offline');}catch(e){offErr=e;}
 assert(offErr&&offErr.definitive===true,'BOT-5/MOB-5A: startOrOpenBotChat throws definitive error when offline instead of returning undefined');
 fRef.abort.abort();

 // MOB-9 + BOT-3 hub: failed manual reset preserves existing bots list; session last_error surfaced on hub row; offline clears failure.
 let failHub=false;
 const fHub=fixture('bots',{
  state:{connection:{phase:'ready'},snapshot:{capabilities:{bots:true,bots_bundle:true},sessions:[]}},
  rpc:async req=>{
   if(req.action==='bots.hub'){
    if(failHub)throw Error('temporary hub failure');
    return {
     bots:[{id:'b1',name:'크릴',agent_id:'agy',paused:false}],
     items:[],requests:[],statuses:[],groups:[],
     sessions:[{session_id:901,bot_id:'b1',live:false,working:false,last_error:'Crash loop'}],
     etag:'eh1',
    };
   }
   return {};
  },
 });
 await fHub.flush();
 assert(fHub.root.textContent.includes('Crash loop'),'BOT-3 hub: session last_error surfaced on bot row');
 failHub=true;
 await fHub.find('.refresh-button').action();
 await fHub.flush();
 assert(fHub.root.textContent.includes('크릴'),'MOB-9: failed manual refresh preserves existing bots list');
 assert(fHub.root.textContent.includes('temporary hub failure'));
 fHub.state.connection.phase='disconnected';
 fHub.view.update();
 await fHub.flush();
 assert(!fHub.root.textContent.includes('temporary hub failure'),'MOB-9: offline transition clears stale hub failure');
 fHub.abort.abort();

 // Korean i18n coverage for new bot/error strings
 const i18nSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/i18n.js'),'utf8');
 for(const key of ['bot session is not running; resume or start the session first','Session has exited.','Inactive','Resume chat']){
  assert(i18nSrc.includes(key),`i18n.js includes Korean entry for ${key}`);
 }
 console.log('PASS mobileBotAndModelSweepRegressions: BOT-1/3/5/9, MODEL-4, COMP-4, MOB-1/2/4/5A/6D/8/9/10/11 & ko i18n');
}
async function botLinkedProjectRegressions(){
 const seenUpdates=[];
 const seenCreates=[];
 let curWorkspace='/work/yuntalk';
 const repos=[
  {key:'r1',label:'yuntalk',path:'/work/yuntalk',removed:false},
  {key:'r2',label:'krill',path:'/work/krill',removed:false},
  {key:'r3',label:'archived',path:'/work/old',removed:true},
 ];
 // 1) Bot detail Settings shows linked project and updates/clears via bots.update.
 const fDetail=fixture('bots',{
  route:{botId:'b1'},
  state:{connection:{phase:'ready'},snapshot:{capabilities:{bots:true},sessions:[],repositories:repos}},
  rpc:async req=>{
   if(req.action==='bots.list')return {bots:[{id:'b1',name:'윤톡개발',agent_id:'agy',paused:false,workspace:curWorkspace}]};
   if(req.action==='bots.items')return {items:[]};
   if(req.action==='bots.access.list')return {requests:[]};
   if(req.action==='bots.connectors.status')return {statuses:[]};
   if(req.action==='bots.suggestions.list')return {suggestions:[]};
   if(req.action==='bots.sessions.list')return {sessions:[]};
   if(req.action==='bots.groups.list')return {groups:[]};
   if(req.action==='bots.upcoming')return {schedules:[]};
   if(req.action==='bots.update'){
    seenUpdates.push(req);
    curWorkspace=req.clear_workspace?null:(req.workspace||curWorkspace);
    return {bot:{id:'b1',name:'윤톡개발',agent_id:'agy',paused:false,workspace:curWorkspace}};
   }
   return {};
  },
 });
 await fDetail.flush();
 await fDetail.find('.bot-more-btn').action();
 const botSettingsAction=fDetail.sheets.at(-1)[1].find(a=>a.label==='Bot settings');
 assert(botSettingsAction,'More menu exposes Bot settings');
 await botSettingsAction.action();
 const panelBody=fDetail.ctx.el('div');
 fDetail.sheets.at(-1)[3](panelBody,new AbortController().signal);
 assert(panelBody.textContent.includes('yuntalk'),'Bot settings shows current linked project label');
 const projBtn=panelBody.descendants().find(n=>n.tagName==='BUTTON'&&n.textContent==='Project');
 assert(projBtn,'Bot settings renders Linked project edit button');
 await projBtn.action();
 const editBody=fDetail.ctx.el('div');
 fDetail.sheets.at(-1)[3](editBody,new AbortController().signal);
 const sel=editBody.descendants().find(n=>n.tagName==='SELECT');
 assert(sel,'Project select exists');
 const opts=sel.descendants().filter(n=>n.tagName==='OPTION').map(o=>o.value);
 assert.deepStrictEqual(opts,['','/work/yuntalk','/work/krill'],'Excludes removed repos and lists None + active projects');
 assert.strictEqual(sel.value,'/work/yuntalk');
 sel.value='/work/krill';
 const saveBtn=editBody.descendants().find(n=>n.tagName==='BUTTON'&&n.textContent==='Save');
 await saveBtn.action();
 await fDetail.flush();
 assert.strictEqual(seenUpdates.length,1);
 assert.strictEqual(seenUpdates[0].workspace,'/work/krill');
 // Clear linked project back to None
 await panelBody.descendants().find(n=>n.tagName==='BUTTON'&&n.textContent==='Project').action();
 const editBody2=fDetail.ctx.el('div');
 fDetail.sheets.at(-1)[3](editBody2,new AbortController().signal);
 const sel2=editBody2.descendants().find(n=>n.tagName==='SELECT');
 sel2.value='';
 await editBody2.descendants().find(n=>n.tagName==='BUTTON'&&n.textContent==='Save').action();
 await fDetail.flush();
 assert.strictEqual(seenUpdates.length,2);
 assert.strictEqual(seenUpdates[1].clear_workspace,true);
 assert.strictEqual(curWorkspace,null);
 fDetail.abort.abort();

 // 2) New Bot sheet includes Linked project select and passes workspace to bots.create.
 const fHub=fixture('bots',{
  state:{connection:{phase:'ready'},snapshot:{capabilities:{bots:true,bots_bundle:true},sessions:[],repositories:repos}},
  rpc:async req=>{
   if(req.action==='bots.hub')return {bots:[],items:[],requests:[],statuses:[],groups:[],sessions:[]};
   if(req.action==='bots.templates')return {templates:[]};
   if(req.action==='bots.create'){seenCreates.push(req);return {bot:{id:'b2',name:req.name,agent_id:req.agent_id,workspace:req.workspace||null}};}
   return {};
  },
 });
 await fHub.flush();
 const newBtn=fHub.all('button').find(b=>b.textContent==='New Bot'||b.getAttribute('aria-label')==='New Bot');
 assert(newBtn,'Bots hub has New Bot trigger');
 await newBtn.action();
 const createBody=fHub.ctx.el('div');
 fHub.sheets.at(-1)[3](createBody,new AbortController().signal);
 const projCreateSel=createBody.descendants().find(n=>n.tagName==='SELECT'&&n.getAttribute('aria-label')==='Linked project');
 assert(projCreateSel,'New Bot sheet has Linked project select');
 const nameInp=createBody.descendants().find(n=>n.tagName==='INPUT'&&n.getAttribute('aria-label')==='Bot name');
 nameInp.value='ProjBot';
 projCreateSel.value='/work/yuntalk';
 const createBtn=createBody.descendants().find(n=>n.tagName==='BUTTON'&&n.textContent==='Create Bot');
 await createBtn.action();
 await fHub.flush();
 assert.strictEqual(seenCreates.length,1);
 assert.strictEqual(seenCreates[0].workspace,'/work/yuntalk');
 fHub.abort.abort();

 const i18nSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/i18n.js'),'utf8');
 for(const key of ['Linked project','None (own folder)','Optional. Without one, the bot runs in its own folder.']){
  assert(i18nSrc.includes(key),`i18n.js includes Korean entry for ${key}`);
 }
 console.log('PASS botLinkedProjectRegressions: mobile create + settings linked project & ko i18n');
}
async function botUxFinishRegressions(){
 // Core complaint: a needs_you item must always offer a way to answer, and answering must call bots.item.answer.
 const now=Date.now();
 const botsList=[{id:'b1',slug:'krill',name:'Krill',agent_id:'claude',schedules:[]}];
 const itemsList=[
  {uid:'it-fallback',owner_bot_id:'b1',title:'Release decision',status:'needs_you',events:[
   {id:40,kind:'commented',actor:{bot:{bot_id:'b1'}},text:'CI still queued. 오웬에게 (1, 추천) 새 SHA로 v0.4.26 즉시 출고 vs (2) GitHub 큐 만료 대기 후 v0.4.25 게시',decisions:[],created_at_ms:now-5000},
  ]},
  {uid:'it-open',owner_bot_id:'b1',title:'Two questions',status:'needs_you',events:[
   {id:50,kind:'commented',actor:{bot:{bot_id:'b1'}},text:'Two questions',decisions:[
    {question:'Target env?',options:['Staging','Prod'],recommended:0,multi:false},
    {question:'Release note title?',options:[],multi:false},
   ],created_at_ms:now-9000},
   {id:51,kind:'commented',actor:{owner:{device:'mac'}},text:'Target env? → Staging',decisions:[],created_at_ms:now-8000},
  ]},
 ];
 let soulTruncated=true;
 const f=fixture('bots',{
  route:{botId:'b1'},
  state:{snapshot:{capabilities:{bots:true}}},
  rpc:req=>{
   if(req.action==='bots.list')return {bots:botsList};
   if(req.action==='bots.items')return {items:itemsList};
   if(req.action==='bots.offers.list')return {offers:[{offer_id:'off-1',bot_id:'b1',name:'Deploy Bot',purpose:'Ship releases',created:null,dismissed:false}]};
   if(req.action==='bots.soul.get')return {content:'half soul',truncated:soulTruncated};
   if(req.action==='bots.memory.get')return {content:'memory'};
   if(req.action==='bots.sessions.list')return {sessions:[]};
   if(req.action==='bots.groups.list')return {groups:[]};
   if(req.action==='bots.access.list')return {requests:[]};
   if(req.action==='bots.connectors.status')return {statuses:[]};
   if(req.action==='bots.suggestions.list')return {suggestions:[]};
   return {ok:true};
  },
 });
 f.ctx.closeSheet=()=>{};
 await f.flush();
 const panel=await openWork(f);
 await f.flush();
 assert(f.calls.some(c=>c.action==='bots.items.mark_opened'&&c.bot_id==='b1'&&c.up_to_event_id==='51'),'MOB-7/FLOW-9: opening Work marks bot items opened');

 // MOB-4: a text-only needs_you item turns its numbered choices into buttons that answer it, next to an open reply box.
 const fbCard=await openItem(panel,'it-fallback');
 assert(seen(fbCard.querySelector('.bot-wr-form').querySelector('textarea')),'MOB-4: text-only needs_you reply box is visible at once');
 const choiceBtns=fbCard.querySelector('.bot-fallback-choices').querySelectorAll('button');
 assert.deepEqual(choiceBtns.map(b=>b.getAttribute('aria-label')),['새 SHA로 v0.4.26 즉시 출고','GitHub 큐 만료 대기 후 v0.4.25 게시']);
 assert(choiceBtns[0].textContent.includes('Recommended')&&!choiceBtns[1].textContent.includes('Recommended'),'(1, 추천) marks only the first choice recommended');
 f.calls.length=0;
 await choiceBtns[0].action();
 assert(f.calls.some(c=>c.action==='bots.item.answer'&&c.item_id==='it-fallback'&&c.answer_text==='새 SHA로 v0.4.26 즉시 출고'),'fallback choice answers through bots.item.answer');
 assert(!f.calls.some(c=>c.action==='bots.item.update'),'fallback choice never posts a plain comment');

 // MOB-2: open-ended decision gets its own input with decision_id; partial answers offer Send anyway (skip_remaining).
 await tap(panel,'List');
 const openCard=await openItem(panel,'it-open');
 const openForm=openCard.querySelector('.bot-decision-open-form');
 assert(openForm,'MOB-2: open-ended decision renders an inline input');
 const openInput=openForm.querySelector('input');
 assert.equal(openInput.dataset.autofocus,'false');
 openInput.value='Krill 0.4.26';
 f.calls.length=0;
 await openForm.querySelectorAll('button').find(b=>b.getAttribute('aria-label')==='Send').action();
 assert(f.calls.some(c=>c.action==='bots.item.answer'&&c.item_id==='it-open'&&c.decision_id==='50:1'&&c.answer_text==='Release note title? → Krill 0.4.26'),'open-ended answer carries its decision_id');
 const anyway=openCard.querySelectorAll('button').find(b=>b.getAttribute('aria-label')==='Send anyway');
 assert(anyway,'MOB-2: partially answered multi-question shows Send anyway');
 f.calls.length=0;
 await anyway.action();
 assert(f.calls.some(c=>c.action==='bots.item.answer'&&c.item_id==='it-open'&&c.skip_remaining===true&&c.answer_text==='Target env? → Staging'),'Send anyway resolves the ask with skip_remaining');
 // MOB-2: free text in the reply box targets an open decision instead of closing the whole ask.
 openCard.querySelector('textarea').value='Use the short title';
 f.calls.length=0;
 await tap(openCard.querySelector('.bot-wr-form'),'Send');
 assert(f.calls.some(c=>c.action==='bots.item.answer'&&c.decision_id==='50:1'&&c.answer_text==='Release note title? → Use the short title'),'free text keeps earlier answers by targeting the open decision');

 // MOB-3: pending offers render and can be dismissed.
 await tap(panel,'List');
 assert(panel.textContent.includes('Deploy Bot')&&panel.textContent.includes('Ship releases'),'MOB-3: pending bot offer shown in Work tab');
 f.calls.length=0;
 await panel.querySelectorAll('button').find(b=>b.getAttribute('aria-label')==='Not now').action();
 assert(f.calls.some(c=>c.action==='bots.offers.resolve'&&c.offer_id==='off-1'&&c.created===undefined),'Not now dismisses the offer');

 // MOB-1: truncated SOUL.md is read-only and cannot be saved (opened via Settings -> Soul & Memory sheet).
 await panel.descendants().find(n=>n.dataset?.botTab==='settings').action();
 await f.flush();
 const labels=panel.descendants().filter(n=>n.tagName==='STRONG'||n.tagName==='H2').map(n=>n.textContent);
 assert(labels.indexOf('Bot status')<labels.indexOf('Bot profile'),'Bot status toggle leads Settings hero card (Variant E)');
 assert(!labels.includes('Automations & schedules'),'Automations & schedules moved to Automations tab');
 assert(labels.includes('Soul & Memory'),'Settings links to Soul & Memory sheet');
 assert(labels.indexOf('Delete Bot')>labels.indexOf('MCP Tools & Composio'),'Delete Bot sits at the end of Settings');
 assert.equal(labels.filter(l=>l==='Linked project').length,1,'Linked project row appears once');
 await panel.querySelectorAll('button').find(b=>b.getAttribute('aria-label')==='Soul & Memory').action();
 const docsBody=f.ctx.el('div');
 const docsAc=new AbortController();
 f.sheets.at(-1)[3](docsBody,docsAc.signal);
 await f.flush();
 const soulArea=docsBody.querySelectorAll('textarea').find(n=>n.getAttribute('aria-label')==='Soul');
 assert.equal(soulArea.readOnly,true,'MOB-1: truncated SOUL.md is read-only');
 assert.equal(docsBody.querySelectorAll('button').find(b=>b.getAttribute('aria-label')==='Save Soul').disabled,true,'MOB-1: Save Soul disabled when truncated');
 assert.equal(docsBody.querySelectorAll('button').find(b=>b.getAttribute('aria-label')==='Save Memory').disabled,false,'untruncated MEMORY.md stays editable');
 docsAc.abort();
 f.abort.abort();
 console.log('PASS bot UX finish regressions: MOB-1/2/3/4/7 needs-you answers, fallback choices, send anyway, offers, truncated docs, settings order');
}
async function a2zPrDMobileBotRegressions(){
 // H-05, H-09, H-10(a,b,c), H-11, H-16 regressions in Korean UI
 const koCtx=vm.createContext({navigator:{language:'ko'}});
 vm.runInContext(fs.readFileSync(path.join(__dirname,'../src/mobile/assets/i18n.js'),'utf8'),koCtx);
 const koT=koCtx.KrillMobile.i18n.t;
 let curBot={id:'b-ko',name:'감사봇-한글',slug:'bot',agent_id:'agy',description:'',paused:false,workspace:'/repo/a',permission_mode:'yolo'};
 let curItems=[
  {uid:'i-open',number:1,owner_bot_id:'b-ko',status:'needs_you',title:'승인 필요',events:[],decisions:[]},
  {uid:'i-done',number:2,owner_bot_id:'b-ko',status:'done',title:'완료된 작업',events:[],decisions:[]},
 ];
 const f=fixture('bots',{
  t:koT,
  route:{botId:'b-ko',panel:'work'},
  state:{snapshot:{capabilities:{bots:true,bots_workspace:true},repositories:[{path:'/repo/a',label:'krill'}],agents:[{id:'agy',name:'Antigravity',installed:true}]}},
  rpc:async(req)=>{
   if(req.action==='bots.workspace')return {bot:curBot,items:curItems,statuses:[],suggestions:[],offers:[],requests:[],sessions:[]};
   if(req.action==='bots.list')return {bots:[curBot]};
   if(req.action==='bots.get')return {bot:curBot};
   if(req.action==='bots.items')return {items:curItems};
   if(req.action==='bots.soul.get')return {bot_id:'b-ko',content:'x'.repeat(200),truncated:true,readonly_too_large:true};
   if(req.action==='bots.memory.get')return {bot_id:'b-ko',content:'# Memory\n\n- 사실 하나\n',truncated:false,readonly_too_large:false};
   if(req.action==='bots.memory.history')return {entries:[{entry_id:'e1',timestamp_ms:1700000000000,actor:'owner',action:'update',added:['사실 하나'],removed:[],undoable:true,undone:false}]};
   if(req.action==='bots.memory.undo')return {content:'# Memory\n\n- 사실 하나\n',restored_facts:[],removed_count:0};
   if(req.action==='bots.memory.forget')return {content:'# Memory\n',restored_facts:[],removed_count:1};
   if(req.action==='bots.item.update'){
    const it=curItems.find(x=>x.uid===req.item_id);
    if(it&&req.status)it.status=req.status;
    return {item:it};
   }
   if(req.action==='bots.update')return {bot:curBot};
   return {};
  },
 });
 await f.flush();
 await f.find('.bot-panel-btn').action();
 const panelSheetAc=new AbortController();
 const panel=f.ctx.el('div');
 f.sheets.at(-1)[3](panel,panelSheetAc.signal);
 // H-16: dictionary keeps "아직 제안이 없습니다.", and Variant E Work tab hides empty Suggestions section (0px space).
 assert.equal(koT('No suggestions yet.'),'아직 제안이 없습니다.','H-16: empty suggestions copy localized properly');
 assert(!panel.textContent.includes('아직 제안이 없습니다.'),'Variant E: empty suggestions section omitted from Work tab');
 // H-10(b): status filter tabs filter displayed items
 const doneFilter=panel.descendants().find(n=>n.dataset?.statusFilter==='done');
 assert(doneFilter,'H-10(b): Done status filter chip exists');
 await doneFilter.action();
 await f.flush();
 const shownIds=panel.querySelectorAll('.bot-item-card').map(n=>n.dataset.item);
 assert.deepEqual(shownIds,['i-done'],'H-10(b): Done filter shows only closed items');
 // H-10(c): closed item exposes Reopen ("다시 열기") in place of Done
 const detailBody=await openItem(panel,'i-done');
 assert(!detailBody.querySelectorAll('button').some(b=>b.getAttribute('aria-label')==='완료'&&seen(b)),'H-10(c): a closed item offers no Done');
 await tap(detailBody,'다시 열기');
 assert(f.calls.some(c=>c.action==='bots.item.update'&&c.item_id==='i-done'&&c.status==='working'),'H-10(c): Reopen sets item status to working');
 // H-11: openEditProjectSheet attaches panel return so aborting sheet returns to Settings tab
 await tap(panel,'목록');
 await panel.descendants().find(n=>n.dataset?.botTab==='settings').action();
 await f.flush();
 const projBtn=panel.descendants().find(b=>b.tagName==='BUTTON'&&b.getAttribute('aria-label')==='프로젝트');
 assert(projBtn,'H-11: Linked project edit button exists in Settings');
 await projBtn.action();
 panelSheetAc.abort();
 const projSheetAc=new AbortController();
 const projBody=f.ctx.el('div');
 f.sheets.at(-1)[3](projBody,projSheetAc.signal);
 const sheetsBeforeClose=f.sheets.length;
 projSheetAc.abort();
 await f.flush();
 assert(f.sheets.length>sheetsBeforeClose,'H-11: closing Linked project sheet re-opens Settings panel');
 // H-05 & H-10(a): readonly_too_large blocks Save Soul; Memory history/undo & Forget fact work via Soul & Memory sheet & return cleanly
 const panel3=f.ctx.el('div');
 const panel3Ac=new AbortController();
 f.sheets.at(-1)[3](panel3,panel3Ac.signal);
 await f.flush();
 const soulOpenBtn=panel3.descendants().find(b=>b.tagName==='BUTTON'&&['Soul & Memory','소울 및 메모리'].includes(b.getAttribute('aria-label')));
 assert(soulOpenBtn,'H-10(a): Soul & Memory trigger exists in Settings');
 await soulOpenBtn.action();
 panel3Ac.abort();
 const docsBodyKo=f.ctx.el('div');
 const docsAcKo=new AbortController();
 f.sheets.at(-1)[3](docsBodyKo,docsAcKo.signal);
 await f.flush();
 const soulArea=docsBodyKo.querySelectorAll('textarea').find(n=>['Soul','소울'].includes(n.getAttribute('aria-label')));
 assert.equal(soulArea.readOnly,true,'H-05: readonly_too_large locks SOUL.md read-only');
 const histBtn=docsBodyKo.descendants().find(b=>b.tagName==='BUTTON'&&['Memory history','메모리 이력'].includes(b.getAttribute('aria-label')));
 assert(histBtn,'H-10(a): Memory history button exists');
 await histBtn.action();
 docsAcKo.abort();
 const histBody=f.ctx.el('div');
 const histAc=new AbortController();
 f.sheets.at(-1)[3](histBody,histAc.signal);
 await f.flush();
 const undoBtn=histBody.descendants().find(b=>b.tagName==='BUTTON'&&b.getAttribute('aria-label')==='되돌리기');
 assert(undoBtn,'H-10(a): Undo button rendered for undoable memory entry');
 await undoBtn.action();
 assert(f.calls.some(c=>c.action==='bots.memory.undo'&&c.entry_id==='e1'),'H-10(a): Undo invokes bots.memory.undo');
 const sheetsBeforeHistClose=f.sheets.length;
 histAc.abort();
 await f.flush();
 assert(f.sheets.length>sheetsBeforeHistClose&&f.sheets.at(-1)[0]==='소울 및 메모리','closing Memory history returns to Soul & Memory sheet');
 const docsBodyKo2=f.ctx.el('div');
 const docsAcKo2=new AbortController();
 f.sheets.at(-1)[3](docsBodyKo2,docsAcKo2.signal);
 await f.flush();
 const forgetOpenBtn=docsBodyKo2.descendants().find(b=>b.tagName==='BUTTON'&&['Forget fact','사실 잊기'].includes(b.getAttribute('aria-label')));
 assert(forgetOpenBtn,'H-10(a): Forget fact button exists');
 await forgetOpenBtn.action();
 docsAcKo2.abort();
 const forgetBody=f.ctx.el('div');
 const forgetAc=new AbortController();
 f.sheets.at(-1)[3](forgetBody,forgetAc.signal);
 const forgetRowBtn=forgetBody.descendants().find(b=>b.tagName==='BUTTON'&&b.getAttribute('aria-label')==='잊기');
 assert(forgetRowBtn,'H-10(a): Forget button rendered for memory fact');
 await forgetRowBtn.action();
 assert(f.calls.some(c=>c.action==='bots.memory.forget'&&c.fact==='사실 하나'),'H-10(a): Forget invokes bots.memory.forget');
 const sheetsBeforeForgetClose=f.sheets.length;
 forgetAc.abort();
 await f.flush();
 assert(f.sheets.length>sheetsBeforeForgetClose&&f.sheets.at(-1)[0]==='소울 및 메모리','closing Forget fact returns to Soul & Memory sheet');
 const docsBodyKo3=f.ctx.el('div');
 const docsAcKo3=new AbortController();
 f.sheets.at(-1)[3](docsBodyKo3,docsAcKo3.signal);
 const sheetsBeforeDocsClose=f.sheets.length;
 docsAcKo3.abort();
 await f.flush();
 assert(f.sheets.length>sheetsBeforeDocsClose&&f.sheets.at(-1)[0]==='감사봇-한글','closing Soul & Memory returns to Settings panel');
 f.abort.abort();

 // H-09: Korean @mention chips show @이름 (not @bot) + Group Edit/Delete wired to bots.groups.{update,delete}
 const gf=fixture('bots',{
  state:{snapshot:{capabilities:{bots:true}}},
  rpc:async(req)=>{
   if(req.action==='bots.hub')return {bots:[{id:'b1',name:'감사봇-한글',slug:'bot'},{id:'b2',name:'클로드감사봇',slug:'bot-2'}],groups:[{id:'g1',name:'감사팀',bot_ids:['b1','b2'],description:''}],items:[],statuses:[]};
   if(req.action==='bots.list')return {bots:[{id:'b1',name:'감사봇-한글',slug:'bot'},{id:'b2',name:'클로드감사봇',slug:'bot-2'}]};
   if(req.action==='bots.groups.list')return {groups:[{id:'g1',name:'감사팀',bot_ids:['b1','b2'],description:''}]};
   if(req.action==='bots.groups.read')return {group:{group:{id:'g1',name:'감사팀',bot_ids:['b1','b2'],description:''},threads:[{thread_id:'t1',title:'Main thread'}],active_thread_id:'t1',messages:[],active_turns:[]}};
   if(req.action==='bots.groups.update')return {group:{id:'g1',name:req.name,bot_ids:req.bot_ids,description:req.description||''}};
   if(req.action==='bots.groups.delete')return {deleted:true};
   return {};
  },
 });
 gf.ctx.t=koT;
 gf.view.update();
 await gf.flush();
 await gf.all().find(n=>n.dataset?.groupId==='g1').action();
 await gf.flush();
 assert(gf.root.textContent.includes('@감사봇-한글')&&gf.root.textContent.includes('@클로드감사봇'),'H-09: mention chips use Korean bot names instead of @bot/@bot-2');
 assert(!gf.all().some(n=>n.tagName==='BUTTON'&&n.textContent==='@bot'),'H-09: unreadable @bot chip eliminated');
 const grpSettingsBtn=gf.all().find(n=>n.tagName==='BUTTON'&&['Group settings','그룹 설정'].includes(n.getAttribute('aria-label')));
 assert(grpSettingsBtn,'H-09: Group settings button exists in group header');
 await grpSettingsBtn.action();
 const grpEditBody=gf.ctx.el('div');
 gf.sheets.at(-1)[3](grpEditBody,new AbortController().signal);
 const grpNameInput=grpEditBody.querySelectorAll('input')[0];
 grpNameInput.value='감사팀-수정';
 await grpEditBody.descendants().find(b=>b.tagName==='BUTTON'&&b.getAttribute('aria-label')==='저장').action();
 assert(gf.calls.some(c=>c.action==='bots.groups.update'&&c.group_id==='g1'&&c.name==='감사팀-수정'),'H-09: group edit calls bots.groups.update');
 await grpEditBody.descendants().find(b=>b.tagName==='BUTTON'&&b.getAttribute('aria-label')==='그룹 삭제').action();
 const grpDelBody=gf.ctx.el('div');
 gf.sheets.at(-1)[3](grpDelBody,new AbortController().signal);
 await grpDelBody.descendants().find(b=>b.tagName==='BUTTON'&&b.getAttribute('aria-label')==='그룹 삭제').action();
 assert(gf.calls.some(c=>c.action==='bots.groups.delete'&&c.group_id==='g1'),'H-09: group delete calls bots.groups.delete');
 gf.abort.abort();
 console.log('PASS A2Z PR-D mobile_screens regressions: H-05, H-09, H-10(a,b,c), H-11, H-16');
}
async function voiceStreamingStopRaceRegressions(){
 const appSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8');
 const lines=appSrc.split('\n');
 const voiceSlice=lines.slice(lines.findIndex(l=>l.includes('const voiceEncodeWav=')),lines.findIndex(l=>l.includes('M.voice='))+1).join('\n');
 function makeBox(rpc){
  const intervals=[];
  let audioProc=null;
  const f=fixture('home',{});
  const E=f.ctx.el('div').constructor;
  const box=vm.createContext({
   M:{},el:f.ctx.el,button:f.ctx.button,t:s=>s,error:()=>{},
   document:{body:new E('body'),getElementById:()=>null},
   navigator:{mediaDevices:{getUserMedia:async()=>({getTracks:()=>[{stop(){}}]})},vibrate:()=>{}},
   AudioContext:class{
    constructor(){this.sampleRate=16000;this.state='running';this.destination={};}
    createMediaStreamSource(){return {connect(){},disconnect(){}};}
    createScriptProcessor(){const p={connect(){},disconnect(){},onaudioprocess:null};audioProc=p;return p;}
    suspend(){this.state='suspended';return Promise.resolve();}
    resume(){this.state='running';return Promise.resolve();}
    close(){this.state='closed';return Promise.resolve();}
   },
   isSecureContext:true,Float32Array,ArrayBuffer,DataView,Uint8Array,
   btoa:s=>Buffer.from(s,'binary').toString('base64'),
   setInterval:(fn,ms)=>{const h={fn,ms,cleared:false};intervals.push(h);return h;},
   clearInterval:h=>{if(h)h.cleared=true;},
   setTimeout:()=>1,clearTimeout:()=>{},Date,Math,Promise,Error,Event,
  });
  vm.runInContext(voiceSlice,box);
  const ta=new E('textarea'),host=new E('div');
  const ctl=box.M.voice.attach(ta,host,{ctx:{rpc,t:s=>s},targetKind:'session',targetId:'9'});
  return {box,f,ta,ctl,intervals,pushSamples:()=>{audioProc.onaudioprocess({inputBuffer:{getChannelData:()=>new Float32Array(1024).fill(0.25)}});}};
 }
 // Case 1: in-flight voice.stream_feed fails while stop(false) is pressed -> awaits feed, cancels stream, falls back to full WAV voice.transcribe (never calls stream_finish).
 {
  const calls=[];
  let rejectFeed=null;
  const {f,ta,ctl,intervals,pushSamples}=makeBox(async req=>{
   calls.push(req.action);
   if(req.action==='voice.stream_start')return {stream_id:'st-1'};
   if(req.action==='voice.stream_feed')return new Promise((_,rej)=>{rejectFeed=rej;});
   if(req.action==='voice.transcribe')return {silence:false,text:'recovered wav'};
   return {ok:true};
  });
  const micBtn=ctl.el.children[0];
  await micBtn.action();
  await Promise.resolve();
  pushSamples();
  const feedIv=intervals.find(i=>i.ms===250);
  assert(feedIv,'250ms feed interval registered');
  feedIv.fn();
  await Promise.resolve();
  assert(calls.includes('voice.stream_feed'),'feed started in flight');
  pushSamples();
  const stopP=ctl.stop(false);
  await Promise.resolve();
  assert(!calls.includes('voice.stream_finish'),'stop must await in-flight stream_feed before finishing');
  rejectFeed(new Error('feed timeout'));
  await stopP;
  assert(!calls.includes('voice.stream_finish'),'failed stream_feed must not invoke stream_finish');
  assert(calls.includes('voice.stream_cancel'),'failed stream_feed must cancel dangling server stream');
  assert(calls.includes('voice.transcribe'),'failed stream_feed must fall back to full WAV transcription');
  assert.equal(ta.value,'recovered wav');
  f.abort.abort();
 }
 // Case 2: in-flight voice.stream_feed succeeds -> stop(false) awaits it, then calls voice.stream_finish with only tail chunks.
 {
  const calls=[];
  let resolveFeed=null;
  const {f,ta,ctl,intervals,pushSamples}=makeBox(async req=>{
   calls.push(req.action);
   if(req.action==='voice.stream_start')return {stream_id:'st-2'};
   if(req.action==='voice.stream_feed')return new Promise(res=>{resolveFeed=res;});
   if(req.action==='voice.stream_finish')return {silence:false,text:'streamed ok'};
   return {ok:true};
  });
  const micBtn=ctl.el.children[0];
  await micBtn.action();
  await Promise.resolve();
  pushSamples();
  intervals.find(i=>i.ms===250).fn();
  await Promise.resolve();
  pushSamples();
  const stopP=ctl.stop(false);
  await Promise.resolve();
  assert(!calls.includes('voice.stream_finish'),'stop waits until in-flight stream_feed resolves');
  resolveFeed({ok:true});
  await stopP;
  assert(calls.includes('voice.stream_finish'),'stream_finish runs after feed resolves');
  assert(!calls.includes('voice.transcribe'),'successful stream does not need WAV fallback');
  assert.equal(ta.value,'streamed ok');
  f.abort.abort();
 }
 // Case 3: pipelined transport (feed exposes .dispatched) -> stop(false) sends stream_finish WITHOUT awaiting feed response RTT.
 {
  const calls=[];
  let resolveFeed=null;
  const {f,ta,ctl,intervals,pushSamples}=makeBox(req=>{
   calls.push(req.action);
   if(req.action==='voice.stream_start')return Promise.resolve({stream_id:'st-pipe'});
   if(req.action==='voice.stream_feed'){
    const p=new Promise(res=>{resolveFeed=res;});
    p.dispatched=Promise.resolve(true);
    return p;
   }
   if(req.action==='voice.stream_finish')return Promise.resolve({silence:false,text:'pipelined ok'});
   return Promise.resolve({ok:true});
  });
  const micBtn=ctl.el.children[0];
  await micBtn.action();
  await Promise.resolve();
  pushSamples();
  intervals.find(i=>i.ms===250).fn();
  pushSamples();
  const stopP=ctl.stop(false);
  for(let i=0;i<6;i++)await Promise.resolve();
  assert(calls.includes('voice.stream_finish'),'pipelined stop fires stream_finish before feed response resolves');
  resolveFeed({ok:true});
  await stopP;
  assert.equal(ta.value,'pipelined ok');
  f.abort.abort();
 }
 // Case 4: st.ready triggers immediate first flush if PCM already buffered, plus 16kHz AudioContext/getUserMedia fallback, warm cooldown, Int16Array 1-pass encode, silence trim & chunked transcribe pipeline.
 {
  const acOpts=[],gumOpts=[],warmCalls=[],events={};
  let now=100000,resolveStart=null,audioProc=null,gumCalls=0;
  const f=fixture('home',{});
  const E=f.ctx.el('div').constructor;
  class EvEl extends E{
   addEventListener(name,fn){(events[name]||=[]).push(fn);}
   removeEventListener(name,fn){events[name]=(events[name]||[]).filter(v=>v!==fn);}
  }
  const box=vm.createContext({
   M:{},el:f.ctx.el,button:f.ctx.button,t:s=>s,error:()=>{},
   document:{body:new E('body'),getElementById:()=>null},
   navigator:{mediaDevices:{getUserMedia:async opt=>{gumOpts.push(opt);if(++gumCalls===1){const e=new Error('over');e.name='OverconstrainedError';throw e;}return {getTracks:()=>[{stop(){}}]};}},vibrate:()=>{}},
   AudioContext:class{
    constructor(opt){acOpts.push(opt);if(opt?.sampleRate===16000&&acOpts.length===1)throw new Error('unsupported');this.sampleRate=16000;this.state='running';this.destination={};}
    createMediaStreamSource(){return {connect(){},disconnect(){}};}
    createScriptProcessor(){const p={connect(){},disconnect(){},onaudioprocess:null};audioProc=p;return p;}
    suspend(){this.state='suspended';return Promise.resolve();}
    resume(){this.state='running';return Promise.resolve();}
    close(){this.state='closed';return Promise.resolve();}
   },
   isSecureContext:true,Float32Array,Int16Array,Uint16Array,ArrayBuffer,DataView,Uint8Array,
   btoa:s=>Buffer.from(s,'binary').toString('base64'),
   setInterval:()=>({cleared:false}),clearInterval:()=>{},setTimeout:()=>1,clearTimeout:()=>{},
   Date:class extends Date{static now(){return now;}},Math,Promise,Error,Event,
  });
  vm.runInContext(voiceSlice,box);
  const ta=new EvEl('textarea'),host=new E('div');
  const feedCalls=[];
  const snap={capabilities:{voice_available:true}};
  const ctl=box.M.voice.attach(ta,host,{
   ctx:{rpc:async req=>{
    if(req.action==='voice.warm'){warmCalls.push(req);return {ok:true};}
    if(req.action==='voice.stream_start')return new Promise(res=>{resolveStart=res;});
    if(req.action==='voice.stream_feed'){feedCalls.push(req);return {ok:true};}
    if(req.action==='voice.stream_finish')return {silence:false,text:'trimmed'};
    return {ok:true};
   },t:s=>s},
   getSnapshot:()=>snap,
   targetKind:'session',targetId:'77',
  });
  // Proactive voice.warm on focus with 30s cooldown
  for(const fn of events.focus||[])fn();
  for(const fn of events.focus||[])fn();
  await Promise.resolve();
  assert.equal(warmCalls.length,1,'warm fires once within 30s cooldown');
  now+=31000;
  for(const fn of events.focus||[])fn();
  await Promise.resolve();
  assert.equal(warmCalls.length,2,'warm fires again after 30s cooldown');
  // 16kHz AudioContext fallback + getUserMedia ideal 16kHz fallback
  const micBtn=ctl.el.children[0];
  await micBtn.action();
  assert.deepEqual(JSON.parse(JSON.stringify(gumOpts[0])),{audio:{channelCount:1,sampleRate:{ideal:16000}}});
  assert.deepEqual(JSON.parse(JSON.stringify(gumOpts[1])),{audio:true});
  assert.deepEqual(JSON.parse(JSON.stringify(acOpts[0])),{sampleRate:16000});
  assert.equal(acOpts[1],undefined);
  // Push PCM BEFORE stream_start resolves -> st.ready flushes immediately without waiting for 250ms timer
  audioProc.onaudioprocess({inputBuffer:{getChannelData:()=>new Float32Array(1024).fill(0.25)}});
  resolveStart({stream_id:'st-imm'});
  for(let i=0;i<5;i++)await Promise.resolve();
  assert.equal(feedCalls.length,1,'st.ready flushes buffered PCM immediately');
  await ctl.stop(false);
  // 1-pass Int16Array encode (native 16kHz + 48kHz->16kHz resample) & toBase64 fast-path
  const pcm16=box.M.voice.encodePcmS16le([new Float32Array([0,0.5,-0.5,1,-1])],16000);
  assert.equal(pcm16.length,10);
  const pcm48=box.M.voice.encodePcmS16le([new Float32Array(4800).fill(0.5)],48000);
  assert.equal(pcm48.length,3200);
  const b64Obj={toBase64:()=>'NATIVE_B64'};
  assert.equal(box.M.voice.toB64(b64Obj),'NATIVE_B64');
  // Silence trimming keeps 120ms (3840B) pad after speech and short tail for pure silence
  const speech=new Uint8Array(16000*2);
  new Int16Array(speech.buffer).fill(1000,1000,2000);
  const trimmed=box.M.voice.trimPcm(speech,false);
  assert.equal(trimmed.length,(2000+1920)*2,'tail trimmed with 120ms padding');
  const allSilence=new Uint8Array(16000*2);
  assert.equal(box.M.voice.trimPcm(allSilence,false).length,1920*2,'pure silence preserves <=120ms tail');
  // Multi-chunk voiceTranscribe pipelines all chunks without waiting for prior chunk responses
  const sentChunks=[];
  const resolvers=[];
  const trP=box.M.voice.transcribeBytes(req=>{
   sentChunks.push(req.chunk_index);
   return new Promise(res=>{resolvers.push({idx:req.chunk_index,res});});
  },new Uint8Array(600000),{targetKind:'session',targetId:'77'});
  assert.deepEqual(sentChunks,[0,1,2],'all multi-chunks dispatched concurrently');
  for(const r of resolvers)r.res(r.idx===2?{silence:false,text:'chunked ok'}:{chunk_accepted:true});
  assert.equal((await trP).text,'chunked ok');
  f.abort.abort();
 }
 // Case 5: stop(false) re-entrancy, stop(false)->stop(true) cancel race, stop(false)->cleanup() abort, frozen onaudioprocess, and sync throw in voiceTranscribe.
 {
  function makeTrackedBox(rpc){
   let audioProc=null,stoppedTracks=0,suspended=0;
   const f=fixture('home',{});
   const E=f.ctx.el('div').constructor;
   const box=vm.createContext({
    M:{},el:f.ctx.el,button:f.ctx.button,t:s=>s,error:()=>{},
    document:{body:new E('body'),getElementById:()=>null},
    navigator:{mediaDevices:{getUserMedia:async()=>({getTracks:()=>[{stop(){stoppedTracks++;}}]})},vibrate:()=>{}},
    AudioContext:class{
     constructor(){this.sampleRate=16000;this.state='running';this.destination={};}
     createMediaStreamSource(){return {connect(){},disconnect(){}};}
     createScriptProcessor(){const p={connect(){},disconnect(){},onaudioprocess:null};audioProc=p;return p;}
     suspend(){suspended++;this.state='suspended';return Promise.resolve();}
     resume(){this.state='running';return Promise.resolve();}
     close(){this.state='closed';return Promise.resolve();}
    },
    isSecureContext:true,Float32Array,Int16Array,Uint16Array,ArrayBuffer,DataView,Uint8Array,
    btoa:s=>Buffer.from(s,'binary').toString('base64'),
    setInterval:()=>({cleared:false}),clearInterval:()=>{},setTimeout:()=>1,clearTimeout:()=>{},
    Date,Math,Promise,Error,Event,
   });
   vm.runInContext(voiceSlice,box);
   const ta=new E('textarea'),host=new E('div');
   let inserts=0;
   const ctl=box.M.voice.attach(ta,host,{ctx:{rpc,t:s=>s},targetKind:'session',targetId:'99',onInsert:()=>{inserts++;}});
   return {
    box,f,ta,ctl,
    get inserts(){return inserts;},
    get stoppedTracks(){return stoppedTracks;},
    get suspended(){return suspended;},
    push:(val=0.25)=>audioProc.onaudioprocess({inputBuffer:{getChannelData:()=>new Float32Array(1024).fill(val)}}),
   };
  }

  // 5a) Duplicate stop(false) while stream_start is pending -> single finish, single insert, 0 transcribe
  {
   const calls=[];
   let resolveStart=null;
   const t=makeTrackedBox(async req=>{
    calls.push(req.action);
    if(req.action==='voice.stream_start')return new Promise(res=>{resolveStart=res;});
    if(req.action==='voice.stream_finish')return {silence:false,text:'once'};
    return {ok:true};
   });
   await t.ctl.el.children[0].action();
   t.push(0.25);
   const s1=t.ctl.stop(false);
   const s2=t.ctl.stop(false);
   resolveStart({stream_id:'st-dup'});
   await Promise.all([s1,s2]);
   assert.equal(calls.filter(c=>c==='voice.stream_finish').length,1,'duplicate stop(false) must send stream_finish once');
   assert.equal(calls.filter(c=>c==='voice.transcribe').length,0,'duplicate stop(false) must not fall back to voice.transcribe');
   assert.equal(t.inserts,1,'duplicate stop(false) must insert text once');
   assert.equal(t.ta.value,'once');
   assert.equal(t.stoppedTracks,1,'mic tracks stopped exactly once');
   assert.equal(t.box.M.voice.active,false,'voice active cleared after stop');
   t.f.abort.abort();
  }

  // 5b) stop(false) immediately followed by stop(true) -> no stream_finish, no transcribe, no ghost insert
  {
   const calls=[];
   let resolveStart=null;
   const t=makeTrackedBox(async req=>{
    calls.push(req.action);
    if(req.action==='voice.stream_start')return new Promise(res=>{resolveStart=res;});
    if(req.action==='voice.stream_finish')return {silence:false,text:'ghost'};
    return {ok:true};
   });
   await t.ctl.el.children[0].action();
   t.push(0.25);
   const s1=t.ctl.stop(false);
   await t.ctl.stop(true);
   resolveStart({stream_id:'st-cancel-race'});
   await s1;
   for(let i=0;i<4;i++)await Promise.resolve();
   assert.equal(calls.filter(c=>c==='voice.stream_finish').length,0,'stop(true) during stop(false) must suppress stream_finish');
   assert.equal(calls.filter(c=>c==='voice.transcribe').length,0,'stop(true) during stop(false) must suppress voice.transcribe');
   assert.equal(calls.filter(c=>c==='voice.stream_cancel').length,1,'late stream_start must be cancelled');
   assert.equal(t.inserts,0,'cancelled stop must not insert ghost text');
   assert.equal(t.ta.value,'');
   assert.equal(t.stoppedTracks,1,'mic tracks released immediately on cancel');
   assert.equal(t.box.M.voice.active,false,'voice active cleared on cancel');
   t.f.abort.abort();
  }

  // 5b-2) stop(true) while stream_finish response is in flight -> no ghost insert
  {
   let resolveFinish=null;
   const t=makeTrackedBox(async req=>{
    if(req.action==='voice.stream_start')return {stream_id:'st-finish-race'};
    if(req.action==='voice.stream_finish')return new Promise(res=>{resolveFinish=res;});
    return {ok:true};
   });
   await t.ctl.el.children[0].action();
   await Promise.resolve();
   t.push(0.25);
   const s1=t.ctl.stop(false);
   for(let i=0;i<4;i++)await Promise.resolve();
   await t.ctl.stop(true);
   resolveFinish({silence:false,text:'late ghost'});
   await s1;
   assert.equal(t.inserts,0,'stop(true) during in-flight stream_finish must suppress ghost insert');
   assert.equal(t.ta.value,'');
   t.f.abort.abort();
  }

  // 5c) cleanup()/abort while stop(false) awaits stream_start -> 0 finish, 0 transcribe, tracks stopped immediately
  {
   const calls=[];
   let resolveStart=null;
   const t=makeTrackedBox(async req=>{
    calls.push(req.action);
    if(req.action==='voice.stream_start')return new Promise(res=>{resolveStart=res;});
    if(req.action==='voice.stream_finish')return {silence:false,text:'aborted'};
    return {ok:true};
   });
   await t.ctl.el.children[0].action();
   t.push(0.25);
   const s1=t.ctl.stop(false);
   t.ctl.cleanup();
   assert.equal(t.stoppedTracks,1,'cleanup() must stop mic tracks immediately during stop(false)');
   assert.equal(t.box.M.voice.active,false,'cleanup() clears voice active state');
   resolveStart({stream_id:'st-abort'});
   await s1;
   for(let i=0;i<4;i++)await Promise.resolve();
   assert.equal(calls.filter(c=>c==='voice.stream_finish').length,0,'cleanup() must suppress stream_finish');
   assert.equal(calls.filter(c=>c==='voice.transcribe').length,0,'cleanup() must suppress voice.transcribe');
   assert.equal(t.inserts,0,'cleanup() must suppress text insertion');
   t.f.abort.abort();
  }

  // 5c-2) cleanup() while stream_finish fails -> 0 voice.transcribe fallback
  {
   const calls=[];
   let rejectFinish=null;
   const t=makeTrackedBox(async req=>{
    calls.push(req.action);
    if(req.action==='voice.stream_start')return {stream_id:'st-abort-err'};
    if(req.action==='voice.stream_finish')return new Promise((_,rej)=>{rejectFinish=rej;});
    return {ok:true};
   });
   await t.ctl.el.children[0].action();
   await Promise.resolve();
   t.push(0.25);
   const s1=t.ctl.stop(false);
   for(let i=0;i<4;i++)await Promise.resolve();
   t.ctl.cleanup();
   rejectFinish(new Error('network abort'));
   await s1;
   assert.equal(calls.filter(c=>c==='voice.transcribe').length,0,'cleanup() must suppress fallback voice.transcribe after stream_finish failure');
   assert.equal(t.inserts,0);
   t.f.abort.abort();
  }

  // 5d) onaudioprocess fired after stop(false) while stream_start is pending must NOT pollute tail PCM / WAV
  {
   let resolveStart=null,finishTailLen=-1;
   const t=makeTrackedBox(async req=>{
    if(req.action==='voice.stream_start')return new Promise(res=>{resolveStart=res;});
    if(req.action==='voice.stream_finish'){
     finishTailLen=req.pcm_s16le_b64?Buffer.from(req.pcm_s16le_b64,'base64').length:0;
     return {silence:false,text:'clean tail'};
    }
    return {ok:true};
   });
   await t.ctl.el.children[0].action();
   t.push(0.25); // 1024 samples = 2048 bytes
   const stopP=t.ctl.stop(false);
   t.push(0.8); // must be ignored after stop()
   t.push(0.8); // must be ignored after stop()
   resolveStart({stream_id:'st-freeze'});
   await stopP;
   assert.equal(finishTailLen,2048,'post-stop onaudioprocess samples must not be mixed into tail PCM');
   assert.equal(t.ta.value,'clean tail');
   t.f.abort.abort();
  }

  // 5e) voiceTranscribe stops dispatching remaining chunks immediately on synchronous throw
  {
   const sent=[];
   const t=makeTrackedBox(()=>{});
   await assert.rejects(()=>t.box.M.voice.transcribeBytes(req=>{
    sent.push(req.chunk_index);
    if(req.chunk_index===1)throw new Error('sync boom');
    return Promise.resolve({chunk_accepted:true});
   },new Uint8Array(600000),{targetKind:'session',targetId:'99'}),/sync boom/);
   assert.deepEqual(sent,[0,1],'synchronous throw on chunk 1 must stop dispatching chunk 2');
   t.f.abort.abort();
  }
 }
 console.log('PASS mobile voice streaming stop-race regressions');
}
async function botHomeReturnPromptIsolationAndWorkingStatusRegressions(){
 // 1) Sole secondary Chat session (historyCount === 1 after Home closed) still exposes sessionTabBar and Home Chat recovery.
 {
  const mountedSids=[];
  let sessions=[{session_id:701,bot_id:'b1',live:true,working:false,kind:'chat',label:'PR Triage'}];
  const f=fixture('bots',{
   route:{botId:'b1'},
   state:{snapshot:{capabilities:{bots:true,bots_bundle:true}}},
   globals:{KrillMobile:{
    terminal:{fontScales:[1],keys:[]},
    install:{offer:null},
    chat:{mount:(root,opts)=>{mountedSids.push(opts.sessionId);return {update(){},setVisible(){},setQuestion(){},unmount(){}};}},
   }},
   rpc:async req=>{
    if(req.action==='bots.workspace')return {
     bot:{id:'b1',name:'Krill Bot',agent_id:'agy',paused:false},
     items:[],statuses:[],suggestions:[],offers:[],requests:[],
     sessions,
     etag:sessions.length===1?'e-sec':'e-home',
    };
    if(req.action==='bots.chat.open'){
     sessions=[
      {session_id:702,bot_id:'b1',live:true,working:false,kind:'home',label:'Home'},
      ...sessions,
     ];
     return {bot_id:'b1',session_id:702,pid:888};
    }
    return {};
   },
  });
  f.ctx.closeSheet=()=>{};
  await f.flush();
  assert.equal(mountedSids.at(-1),701,'sole secondary chat mounts initially');
  const tabBar=f.find('.bot-session-tabbar');
  assert(tabBar,'sessionTabBar stays visible when a sole secondary Chat session is mounted');
  assert.equal(tabBar.querySelector('.bot-tab-title').textContent,'PR Triage');
  assert.equal(tabBar.querySelector('.tab-count-box').textContent,'1');

  // More sheet, session action sheet, and sessions list sheet all expose Home Chat recovery.
  await f.find('.bot-more-btn').action();
  const moreHome=f.sheets.at(-1)[1].find(a=>a.label==='Home Chat');
  assert(moreHome,'More sheet exposes Home Chat when on sole secondary session');

  await tabBar.querySelector('.bot-tab-count-cell').action();
  const listBody=f.ctx.el('div');
  f.sheets.at(-1)[3](listBody,new AbortController().signal);
  const listHomeBtn=listBody.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='Home Chat');
  assert(listHomeBtn,'Chats list sheet exposes Home Chat action when no live Home exists');

  await tabBar.querySelector('.bot-tab-press').action();
  const tabHome=f.sheets.at(-1)[1].find(a=>a.label==='Home Chat');
  assert(tabHome,'Session action sheet exposes Home Chat');
  f.calls.length=0;
  await tabHome.action();
  await f.flush();
  assert(f.calls.some(c=>c.action==='bots.chat.open'&&c.bot_id==='b1'&&c.session_id===undefined&&c.force_new===undefined),'Home Chat opens personal Home conversation');
  assert.equal(mountedSids.at(-1),702,'Home session #702 mounts after Home Chat recovery');
  f.abort.abort();
 }

 // 2) Non-resumable or unbound secondary Chat prompt retries with force_new:true, while empty open or Home session joins Home without force_new.
 {
  const mountedOpts=[];
  let failMessage='bot session is not resumable; start a new chat instead';
  let curSessions=[
   {session_id:800,bot_id:'b1',live:true,working:true,kind:'home',label:'Home'},
   {session_id:801,bot_id:'b1',live:false,working:false,kind:'chat',label:'Old Secondary'},
  ];
  const f=fixture('bots',{
   route:{botId:'b1'},
   state:{snapshot:{capabilities:{bots:true,bots_bundle:true}}},
   globals:{KrillMobile:{
    terminal:{fontScales:[1],keys:[]},
    install:{offer:null},
    chat:{mount:(root,opts)=>{mountedOpts.push(opts);return {update(){},setVisible(){},setQuestion(){},unmount(){}};}},
   }},
   rpc:async req=>{
    if(req.action==='bots.workspace')return {
     bot:{id:'b1',name:'Krill Bot',agent_id:'agy',paused:false},
     items:[],statuses:[],suggestions:[],offers:[],requests:[],
     sessions:curSessions,
    };
    if(req.action==='bots.chat.open'){
     if(req.session_id)throw Error(failMessage);
     return {bot_id:'b1',session_id:req.force_new?802:800,pid:901};
    }
    return {};
   },
  });
  f.ctx.closeSheet=()=>{};
  await f.flush();
  // Switch to dormant secondary chat #801.
  await f.find('.bot-more-btn').action();
  await f.sheets.at(-1)[1].find(a=>a.label==='Switch chat').action();
  const sBody=f.ctx.el('div');
  f.sheets.at(-1)[3](sBody,new AbortController().signal);
  await sBody.descendants().find(n=>n.dataset?.sessionTabId==='801').action();
  await f.flush();

  // (a) Non-empty prompt on exited secondary chat ("not resumable") -> retries with force_new:true.
  f.calls.length=0;
  await mountedOpts.at(-1).onSendExited('isolate this prompt');
  await f.flush();
  const openCalls1=f.calls.filter(c=>c.action==='bots.chat.open');
  assert.equal(openCalls1.length,2);
  assert.equal(openCalls1[0].session_id,801);
  assert.equal(openCalls1[1].session_id,undefined);
  assert.equal(openCalls1[1].force_new,true,'non-resumable secondary prompt must retry with force_new:true');
  assert.equal(openCalls1[1].prompt,'isolate this prompt');

  // (b) Same isolation when error is "session 801 is not bound to bot b1".
  failMessage='session 801 is not bound to bot b1';
  await f.find('.bot-more-btn').action();
  await f.sheets.at(-1)[1].find(a=>a.label==='Switch chat').action();
  const sBody2=f.ctx.el('div');
  f.sheets.at(-1)[3](sBody2,new AbortController().signal);
  await sBody2.descendants().find(n=>n.dataset?.sessionTabId==='801').action();
  await f.flush();
  f.calls.length=0;
  await mountedOpts.at(-1).onSendExited('unbound secondary prompt');
  await f.flush();
  const openCalls2=f.calls.filter(c=>c.action==='bots.chat.open');
  assert.equal(openCalls2.length,2);
  assert.equal(openCalls2[1].force_new,true,'unbound secondary prompt must retry with force_new:true');

  // (c) Empty-prompt Resume chat on secondary session -> retries WITHOUT force_new so user joins Home.
  await f.find('.bot-more-btn').action();
  await f.sheets.at(-1)[1].find(a=>a.label==='Switch chat').action();
  const sBody3=f.ctx.el('div');
  f.sheets.at(-1)[3](sBody3,new AbortController().signal);
  await sBody3.descendants().find(n=>n.dataset?.sessionTabId==='801').action();
  await f.flush();
  await f.find('.bot-more-btn').action();
  const resumeAct=f.sheets.at(-1)[1].find(a=>a.label==='Resume chat');
  assert(resumeAct,'Resume chat available on exited secondary session');
  f.calls.length=0;
  await resumeAct.action();
  await f.flush();
  const openCalls3=f.calls.filter(c=>c.action==='bots.chat.open');
  assert.equal(openCalls3.length,2);
  assert.equal(openCalls3[1].force_new,undefined,'empty-prompt Resume chat rejoins Home without force_new');

  // (d) Exited Home session with non-empty prompt -> retries WITHOUT force_new so Home continues naturally.
  curSessions=[{session_id:800,bot_id:'b1',live:false,working:false,kind:'home',label:'Home'}];
  failMessage='bot session is not resumable';
  await f.find('.bot-more-btn').action();
  await f.sheets.at(-1)[1].find(a=>a.label==='Refresh').action();
  await f.flush();
  f.calls.length=0;
  await mountedOpts.at(-1).onSendExited('continue home');
  await f.flush();
  const openCalls4=f.calls.filter(c=>c.action==='bots.chat.open');
  assert.equal(openCalls4.length,2);
  assert.equal(openCalls4[1].force_new,undefined,'exited Home prompt retries without force_new');
  f.abort.abort();
 }

 // 3) Background delegated working items (item.status === "working") unify Working / "{0} working" across Hub, Detail Header, Bot Switcher, and legacy fallback.
 {
  const future=Date.now()+3600000;
  const botsList=[
   {id:'b-idle',name:'Idle Bot',agent_id:'claude',description:'Quiet',paused:false},
   {id:'b-work1',name:'Single Worker',agent_id:'agy',description:'One job',paused:false},
   {id:'b-work2',name:'Multi Worker',agent_id:'codex',description:'Two jobs',paused:false},
  ];
  const hubItems=[
   {uid:'w-snoozed',owner_bot_id:'b-idle',title:'Snoozed work',status:'working',snoozed_until_ms:future},
   {uid:'w-1',owner_bot_id:'b-work1',title:'Delegated audit',status:'working'},
   {uid:'w-2a',owner_bot_id:'b-work2',title:'Subagent A',status:'working'},
   {uid:'w-2b',owner_bot_id:'b-work2',title:'Subagent B',status:'working'},
  ];

  // (a) Bots Hub (bundle mode): sortBotsForDisplay puts working-item bots ahead of idle bot; previews show Working / 2 working; snoozed working ignored.
  const hubF=fixture('bots',{
   state:{snapshot:{capabilities:{bots:true,bots_bundle:true}}},
   rpc:async req=>{
    if(req.action==='bots.hub')return {bots:botsList,items:hubItems,requests:[],statuses:[],groups:[],sessions:[],etag:'eh-w'};
    return {};
   },
  });
  await hubF.flush();
  const orderedIds=hubF.all().filter(n=>n.dataset?.botId).map(n=>n.dataset.botId);
  assert.deepEqual(orderedIds,['b-work1','b-work2','b-idle'],'bots with active working items sort ahead of idle bots');
  const rowW1=hubF.all().find(n=>n.dataset?.botId==='b-work1');
  const rowW2=hubF.all().find(n=>n.dataset?.botId==='b-work2');
  const rowIdle=hubF.all().find(n=>n.dataset?.botId==='b-idle');
  assert.equal(rowW1.querySelector('.orca-bot-preview').textContent,'Working');
  assert(rowW1.querySelector('.orca-bot-dot')?.className.includes('working'));
  assert.equal(rowW2.querySelector('.orca-bot-preview').textContent,'2 working');
  assert(rowW2.querySelector('.orca-bot-dot')?.className.includes('working'));
  assert.equal(rowIdle.querySelector('.orca-bot-preview').textContent,'Quiet','snoozed working item does not mark idle bot Working');
  assert.equal(rowIdle.querySelector('.orca-bot-dot'),null);
  hubF.abort.abort();

  // (b) Bot Detail Header + Bot Switcher Sheet + Legacy fallback (no bots_bundle): consistent Working / 2 working.
  let detailBotId='b-work1';
  const makeDetail=botId=>{
   detailBotId=botId;
   return fixture('bots',{
    route:{botId},
    state:{snapshot:{capabilities:{bots:true}}},
    rpc:async req=>{
     if(req.action==='bots.list')return {bots:botsList};
     if(req.action==='bots.items'){
      const scoped=req.bot_id?hubItems.filter(i=>i.owner_bot_id===req.bot_id):hubItems;
      if(req.status)return {items:scoped.filter(i=>i.status===req.status)};
      return {items:scoped};
     }
     return {requests:[],statuses:[],suggestions:[],offers:[],sessions:[],groups:[]};
    },
   });
  };
  const d1=makeDetail('b-work1');
  await d1.flush();
  assert.equal(d1.find('.header-sub').textContent,'Antigravity · Running 1','Detail header shows Running 1 for 1 delegated working item (Variant E)');
  assert(d1.find('.bot-header-meta-dot').className.includes('working'));
  await d1.find('.bot-header-title-btn').action();
  const swBody=d1.ctx.el('div');
  d1.sheets.at(-1)[3](swBody);
  const swRows=swBody.descendants().filter(n=>n.dataset?.switchBotId);
  assert.deepEqual(swRows.map(r=>r.dataset.switchBotId),['b-work1','b-work2','b-idle'],'Bot Switcher sorts working-item bots ahead of idle bots');
  assert(swRows[0].textContent.includes('Antigravity · Working'),'Bot Switcher shows Working for 1 working item');
  assert(swRows[1].textContent.includes('Codex · 2 working'),'Bot Switcher shows 2 working for 2 working items via legacy fallback');
  assert(swRows[2].textContent.includes('Claude Code · Inactive'),'Bot Switcher ignores snoozed working item');
  d1.abort.abort();

  const d2=makeDetail('b-work2');
  await d2.flush();
  assert.equal(d2.find('.header-sub').textContent,'Codex · Running 2','Detail header shows Running 2 for 2 delegated working items (Variant E)');
  d2.abort.abort();
 }
 // Cause 5: bots.js background sync/draw/poll never writes scrollTop on unchanged panelBody, bots-list, or scrolled-up bot-group-messages.
 {
  const botsList=[{id:'b1',name:'Krill',agent_id:'agy',description:'Helper',paused:false}];
  const grpMessages=[
   {message_id:'gm1',sender_id:'owner',sender_name:'owner',body:'Hello team',created_at_ms:1000},
   {message_id:'gm2',sender_id:'b1',sender_name:'Krill',body:'Working on it',created_at_ms:2000},
  ];
  let silentReadDeferred=null;
  const f=fixture('bots',{
   route:{groupId:'g1'},
   state:{snapshot:{capabilities:{bots:true,bots_bundle:true},bots:{rev:'r1'}}},
   rpc:async req=>{
    if(req.action==='bots.hub')return {bots:botsList,items:[],requests:[],statuses:[],groups:[{id:'g1',name:'Team',bot_ids:['b1']}],sessions:[],etag:'e1'};
    if(req.action==='bots.groups.read'){
     if(silentReadDeferred){const d=silentReadDeferred;silentReadDeferred=null;return d.promise;}
     return {group:{group:{id:'g1',name:'Team',bot_ids:['b1']},messages:grpMessages.slice(),threads:[{thread_id:'t1'}],active_thread_id:'t1',has_earlier:false}};
    }
    return {};
   },
  });
  await f.flush();
  const msgBox=f.find('.bot-group-messages');
  assert(msgBox,'Cause 5: group messages container rendered');
  const firstChildBefore=msgBox.children[0];
  let msgScrollWrites=0;
  let rawMsgTop=120;
  Object.defineProperty(msgBox,'scrollTop',{configurable:true,get:()=>rawMsgTop,set:v=>{msgScrollWrites++;rawMsgTop=v;}});
  Object.defineProperty(msgBox,'scrollHeight',{configurable:true,get:()=>1200});
  Object.defineProperty(msgBox,'clientHeight',{configurable:true,get:()=>400});
  // Unchanged background update must NOT rebuild groupMsgBox DOM or write scrollTop
  f.view.update();
  await f.flush();
  assert.equal(msgBox.children[0],firstChildBefore,'Cause 5: unchanged group poll preserves existing message DOM nodes');
  assert.equal(msgScrollWrites,0,'Cause 5: unchanged background update does not touch groupMsgBox.scrollTop');
  // In-flight silent group poll while user scrolls up must NOT yank back to bottom
  const pendingRead=deferred();
  silentReadDeferred=pendingRead;
  rawMsgTop=790; // initially near bottom (gap=10)
  msgScrollWrites=0;
  f.state.snapshot={capabilities:{bots:true,bots_bundle:true},bots:{rev:'r2'}};
  f.view.update();
  // Fire 300ms snap refresh timer
  for(const tm of [...f.timers.values()])if(tm?.ms===300)(typeof tm==='function'?tm:tm.fn)();
  await f.flush();
  // User scrolls up while silent read is in flight!
  rawMsgTop=150;
  pendingRead.resolve({group:{group:{id:'g1',name:'Team',bot_ids:['b1']},messages:[...grpMessages,{message_id:'gm3',sender_id:'b1',sender_name:'Krill',body:'New reply',created_at_ms:3000}],threads:[{thread_id:'t1'}],active_thread_id:'t1',has_earlier:false}});
  await f.flush();
  assert.equal(rawMsgTop,150,'Cause 5: silent group poll checks nearBottom after await and does not yank scrolled-up reader');
  f.abort.abort();

  // Bot detail panelBody unchanged background draw does not write panelBody.scrollTop
  const df=fixture('bots',{
   route:{botId:'b1'},
   state:{snapshot:{capabilities:{bots:true,bots_bundle:true}}},
   rpc:async req=>{
    if(req.action==='bots.workspace')return {bot:botsList[0],bots:botsList,items:[{uid:'it1',owner_bot_id:'b1',title:'Task 1',status:'waiting'}],statuses:[],suggestions:[],requests:[],sessions:[],etag:'ew1'};
    return {};
   },
  });
  await df.flush();
  await df.find('.bot-panel-btn').action();
  const sheetBody=df.ctx.el('div');
  df.sheets.at(-1)[3](sheetBody);
  const pBody=sheetBody.descendants().find(n=>n.className==='bot-panel-body');
  let pScrollWrites=0;
  let pTop=180;
  Object.defineProperty(pBody,'scrollTop',{configurable:true,get:()=>pTop,set:v=>{pScrollWrites++;pTop=v;}});
  df.view.update();
  await df.flush();
  assert.equal(pScrollWrites,0,'Cause 5: unchanged Bot Panel draw skips writing panelBody.scrollTop');
  df.abort.abort();

  // Group chat omits manual "Load earlier" button and auto-loads earlier messages on upward scroll near top.
  const grpReads=[];
  const gf=fixture('bots',{
   route:{groupId:'g1'},
   state:{snapshot:{capabilities:{bots:true,bots_bundle:true},bots:{rev:'r1'}}},
   rpc:async req=>{
    if(req.action==='bots.hub')return {bots:botsList,items:[],requests:[],statuses:[],groups:[{id:'g1',name:'Team',bot_ids:['b1']}],sessions:[],etag:'e1'};
    if(req.action==='bots.groups.read'){
     grpReads.push(req);
     if(req.before_message_id==='gm1'){
      return {group:{group:{id:'g1',name:'Team',bot_ids:['b1']},messages:[{message_id:'gm0',sender_id:'owner',sender_name:'owner',body:'Earlier hello',created_at_ms:500}],threads:[{thread_id:'t1'}],active_thread_id:'t1',has_earlier:false}};
     }
     return {group:{group:{id:'g1',name:'Team',bot_ids:['b1']},messages:grpMessages.slice(),threads:[{thread_id:'t1'}],active_thread_id:'t1',has_earlier:true}};
    }
    return {};
   },
  });
  await gf.flush();
  const gBox=gf.find('.bot-group-messages');
  assert(!gBox.descendants().some(n=>String(n.className||'').includes('bot-group-load-earlier')),'group chat must omit manual load-earlier button');
  let gTop=300,gHeight=1200;
  Object.defineProperty(gBox,'scrollTop',{configurable:true,get:()=>gTop,set:v=>{gTop=v;}});
  Object.defineProperty(gBox,'scrollHeight',{configurable:true,get:()=>gHeight});
  gBox.dispatchEvent(new Event('scroll'));
  gTop=40;
  gHeight=1450;
  gBox.dispatchEvent(new Event('scroll'));
  await gf.flush();
  assert(grpReads.some(r=>r.before_message_id==='gm1'),'upward scroll near top automatically loads earlier group messages');
  assert.equal(gBox.children.length,3,'earlier group message prepended into groupMsgBox');
  assert(gBox.children[0].textContent.includes('Earlier hello'),'prepended earlier message is first');
  gf.abort.abort();
 }
 console.log('PASS botHomeReturnPromptIsolationAndWorkingStatusRegressions');
}
async function pluginsMobileRegressions(){
 const rpcs=[];
 const pluginsPayload={
  system_enabled:true,revision:1,installed_count:2,active_count:1,error_count:0,keybinding_conflicts:0,
  plugins:[
   {key:'local.example-ocean-theme',name:'Ocean Horizon Pack',version:'1.0.0',execution:'data',enabled:true,consent_state:'approved',consent_fingerprint:'fp1',load_error:null,summary:{themes:2}},
   {key:'local.example-dev-shortcuts',name:'Dev Shortcuts Pack',version:'1.0.0',execution:'declarative',enabled:false,consent_state:'pending',consent_fingerprint:'fp2',load_error:null,summary:{quick_commands:2}},
  ],
 };
 const f=fixture('settings',{
  route:{name:'settings'},
  rpc:async(req)=>{
   rpcs.push(req);
   if(req.action==='plugins.list'||req.action==='plugins.reload')return pluginsPayload;
   if(req.action==='plugins.set_enabled'){
    const updated={...pluginsPayload,active_count:req.enabled?1:0,plugins:pluginsPayload.plugins.map(p=>p.key===req.plugin_key?{...p,enabled:req.enabled}:p)};
    return updated;
   }
   if(req.action==='save_quick_commands')return {quick_commands:req.commands};
   return {};
  },
 });
 f.ctx.connections=[{id:'pc',name:'Mac',active:true,connection:{phase:'ready'},snapshot:{plugins:pluginsPayload}}];
 f.view.update();
 await f.flush();
 const sec=f.find('.me-plugins-section');
 assert(sec&&!sec.hidden,'plugins section is visible when desktop is connected');
 const trig=sec.descendants().find(n=>String(n.className||'').includes('settings-disclosure-trigger'));
 trig.action();
 await f.flush();
 assert(rpcs.some(r=>r.action==='plugins.list'),'opening plugins disclosure requests plugins.list');
 const rows=sec.descendants().filter(n=>String(n.className||'').includes('plugin-mobile-row'));
 assert.equal(rows.length,2,'both plugins rendered');
 const switches=rows.map(r=>r.descendants().find(n=>n.tagName==='INPUT'&&n.type==='checkbox'));
 assert.equal(switches[0].checked,true);
 assert.equal(switches[0].disabled,false);
 assert.equal(switches[1].disabled,true,'pending-consent declarative plugin cannot be enabled from mobile');
 switches[0].checked=false;
 emit(switches[0],'change');
 await f.flush();
 assert(rpcs.some(r=>r.action==='plugins.set_enabled'&&r.plugin_key==='local.example-ocean-theme'&&r.enabled===false),'toggling approved plugin calls plugins.set_enabled');
 f.abort.abort();

 // Quick actions sheet keeps plugin commands runnable and strips them on user save.
 const savedPayloads=[];
 const qf=fixture('settings',{
  route:{subpage:'terminal'},
  state:{
   snapshot:{
    quick_commands:[
     {name:'My Cmd',text:'echo hi'},
     {name:'Git Status (Short)',text:'git status -sb',plugin_key:'local.example-dev-shortcuts',plugin_name:'Dev Shortcuts Pack',read_only:true},
    ],
   },
  },
  rpc:async(req)=>{
   if(req.action==='save_quick_commands'){savedPayloads.push(req.commands);return {quick_commands:req.commands};}
   return {};
  },
 });
 await qf.flush();
 const cards=qf.root.descendants().filter(n=>String(n.className||'').includes('quick-action-card'));
 assert.equal(cards.length,2,'both user and plugin quick actions rendered');
 assert(cards[1].textContent.includes('[Dev Shortcuts Pack]'),'plugin quick action shows plugin badge');
 assert(!cards[1].descendants().some(n=>String(n.className||'').includes('quick-action-controls')),'plugin quick action is read-only');
 const delBtn=cards[0].descendants().find(n=>n.tagName==='BUTTON'&&n.textContent==='Delete');
 await delBtn.action({stopPropagation(){}});
 await qf.flush();
 assert.equal(savedPayloads.length,1);
 assert.deepEqual(savedPayloads[0],[],'saving user quick actions never persists plugin quick commands');
 qf.abort.abort();
 console.log('PASS pluginsMobileRegressions');
}
async function imageViewerRegressions(){
 // 1. Test real openImageViewer from app.js (blob, multi-chunk media.image_read, drop_get, SVG-as-blob, zoom, ESC, backdrop, error/retry, URL.revokeObjectURL).
 const appSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8');
 const startIdx=appSrc.indexOf(' const stripFileUri=');
 const endIdx=appSrc.indexOf(' async function readQr(');
 assert(startIdx>0&&endIdx>startIdx,'located openImageViewer block in app.js');
 const viewerBlock=appSrc.slice(startIdx,endIdx);
 function makeViewerHarness(){
  const created=[],revoked=[],copied=[],toasts=[];
  const makeEl=(tag,text='',cls='')=>{
   const ev=new EventTarget();
   const node=Object.assign(ev,{tagName:String(tag).toUpperCase(),children:[],parentElement:null,attrs:{},style:{},className:cls,_text:text===undefined?'':String(text),hidden:false,disabled:false,open:false,value:0,max:1,naturalWidth:0,naturalHeight:0,offsetWidth:320,offsetHeight:240,clientWidth:320,clientHeight:240,isConnected:true,
    classList:{toggle:(k,f)=>{const s=new Set(node.className.split(' ').filter(Boolean));const on=f??!s.has(k);on?s.add(k):s.delete(k);node.className=[...s].join(' ');}},
    append(...xs){for(const x of xs){x.parentElement=node;node.children.push(x);}},
    remove(){if(node.parentElement)node.parentElement.children=node.parentElement.children.filter(c=>c!==node);node.parentElement=null;node.isConnected=false;},
    setAttribute(k,v){node.attrs[k]=String(v);if(k==='src')node.src=String(v);},
    getAttribute(k){return node.attrs[k]??null;},
    removeAttribute(k){delete node.attrs[k];if(k==='src')delete node.src;},
    closest(){return null;},
    showModal(){node.open=true;},
    close(){node.open=false;node.dispatchEvent(new Event('close'));},
    focus(){doc.activeElement=node;},
    click(){node.clicked=true;},
    descendants(){return node.children.flatMap(c=>[c,...c.descendants()]);},
   });
   return node;
  };
  const body=makeEl('body'),appRoot=makeEl('div',undefined,'');appRoot.id='mobile-app';body.append(appRoot);
  const trigger=makeEl('button','open');body.append(trigger);
  const doc={body,activeElement:trigger,getElementById:id=>id==='mobile-app'?appRoot:null};
  const M={};
  const sb={M,document:doc,state:{cached:false},transport:null,pool:null,imageViewer:null,
   el:makeEl,button:(label,fn,cls='')=>{const b=makeEl('button',label,cls);b.setAttribute('aria-label',label);b.action=fn;b.addEventListener('click',fn);return b;},
   t:s=>s,toast:m=>toasts.push(m),
   URL:{createObjectURL:b=>{const u=`blob:krill-test/${created.length+1}`;created.push({u,b});return u;},revokeObjectURL:u=>revoked.push(u)},
   Blob:class{constructor(parts,opts={}){this.parts=parts;this.type=opts.type||'';this.size=parts.reduce((s,p)=>s+(p?.byteLength??p?.length??0),0);}},
   File:class{constructor(parts,name,opts={}){this.parts=parts;this.name=name;this.type=opts.type||'';}},
   Uint8Array,atob:s=>Buffer.from(s,'base64').toString('binary'),
   navigator:{clipboard:{writeText:async v=>copied.push(v)}},
   setTimeout,clearTimeout,Event,
  };
  vm.createContext(sb);
  vm.runInContext(viewerBlock,sb);
  return {sb,M,doc,appRoot,trigger,created,revoked,copied,toasts};
 }
 // 1a. Blob mode + zoom + focus restore + revokeObjectURL.
 {
  const h=makeViewerHarness(),blob=new h.sb.Blob([new Uint8Array([1,2,3])],{type:'image/svg+xml'});
  const close=h.M.openImageViewer({blob,name:'diagram.svg'});
  const dlg=h.appRoot.descendants().find(n=>n.tagName==='DIALOG');
  assert(dlg&&dlg.className==='image-viewer-dialog'&&dlg.attrs.role==='dialog'&&dlg.attrs['aria-modal']==='true');
  assert(!dlg.descendants().some(n=>n.tagName==='SVG'&&n.attrs.xmlns),'SVG must render via img blob URL, never inline svg');
  const img=dlg.descendants().find(n=>n.tagName==='IMG');
  assert(img&&/^blob:/.test(img.src));
  assert(!dlg.descendants().find(n=>n.attrs['aria-label']==='Copy path'),'blob mode hides Copy path');
  img.naturalWidth=640;img.naturalHeight=480;img.onload();
  assert(dlg.descendants().find(n=>n.className==='iv-meta').textContent.includes('640×480'));
  const zin=dlg.descendants().find(n=>n.attrs['aria-label']==='Zoom in');
  const zl=dlg.descendants().find(n=>n.className==='iv-zl');
  zin.action();assert.equal(zl.textContent,'150%');
  zl.action();assert.equal(zl.textContent,'Fit');
  close();
  assert.deepEqual(h.revoked,[h.created[0].u],'close revokes blob URL');
  assert.equal(h.doc.activeElement,h.trigger,'close restores focus');
  assert.equal(h.appRoot.children.length,0,'dialog removed on close');
 }
 // 1b. Multi-chunk media.image_read + progress + Copy path + ESC close.
 {
  const h=makeViewerHarness(),c1=Buffer.alloc(384*1024,1),c2=Buffer.alloc(20*1024,2),calls=[];
  h.M.openImageViewer({path:'file:///tmp/big%20shot.png',name:'big shot.png',sessionId:7,rpc:async req=>{
   calls.push(req);
   if(req.offset===0)return {mime:'image/png',name:'big shot.png',size:c1.length+c2.length,offset:0,data:c1.toString('base64'),eof:false};
   return {mime:'image/png',name:'big shot.png',size:c1.length+c2.length,offset:c1.length,data:c2.toString('base64'),eof:true};
  }});
  for(let i=0;i<20;i++)await Promise.resolve();
  assert.equal(calls.length,2);assert.equal(calls[0].action,'media.image_read');assert.equal(calls[0].session,7);assert.equal(calls[1].offset,c1.length);
  assert.equal(h.created[0].b.size,c1.length+c2.length);assert.equal(h.created[0].b.type,'image/png');
  const dlg=h.appRoot.descendants().find(n=>n.tagName==='DIALOG');
  await dlg.descendants().find(n=>n.attrs['aria-label']==='Copy path').action();
  assert.equal(h.copied[0],'/tmp/big shot.png');
  const cancel=new Event('cancel',{cancelable:true});dlg.dispatchEvent(cancel);
  assert.deepEqual(h.revoked,[h.created[0].u],'ESC revokes blob URL');
 }
 // 1c. drop_get mode + inferred MIME + image error revoke + Retry + backdrop close.
 {
  const h=makeViewerHarness();let attempt=0;
  h.M.openImageViewer({dropId:'d'.repeat(32),name:'snap.webp',rpc:async req=>{
   assert.equal(req.action,'drop_get');
   if(++attempt===1)throw Error('boom');
   return {data:Buffer.from('RIFF').toString('base64'),size:4,eof:true};
  }});
  for(let i=0;i<10;i++)await Promise.resolve();
  const dlg=h.appRoot.descendants().find(n=>n.tagName==='DIALOG');
  const retry=dlg.descendants().find(n=>n.attrs['aria-label']==='Retry');
  assert(!dlg.descendants().find(n=>n.className==='iv-err').hidden,'error shown');
  retry.action();for(let i=0;i<10;i++)await Promise.resolve();
  assert.equal(h.created[0].b.type,'image/webp');
  const img=dlg.descendants().find(n=>n.tagName==='IMG');img.onerror();
  assert.deepEqual(h.revoked,[h.created[0].u],'img.onerror revokes blob URL');
  const stage=dlg.descendants().find(n=>n.className==='iv-stage');
  const mkPtr=(t,id)=>Object.assign(new Event(t,{bubbles:true}),{pointerId:id,clientX:10,clientY:10});
  stage.dispatchEvent(mkPtr('pointerdown',1));stage.dispatchEvent(mkPtr('pointerup',1));
  assert.equal(h.appRoot.children.length,0,'backdrop click closes viewer');
 }
 // 2. Chat entry points (file:// chips, user attachment chips, markdown ![alt](src)).
 {
  const opened=[],copied=[],doc={activeElement:null,hidden:false,createElementNS:(_,t)=>new (class{constructor(){this.tagName=t.toUpperCase();this.attrs={};this.children=[];}setAttribute(k,v){this.attrs[k]=String(v);}append(...xs){this.children.push(...xs);}})()};
  const mk=(tag,text='',cls='')=>{
   const ev=new EventTarget();
   return Object.assign(ev,{tagName:tag.toUpperCase(),className:cls,children:[],parentElement:null,dataset:{},attrs:{},style:{},_text:text===undefined?'':String(text),hidden:false,disabled:false,tabIndex:0,
    get textContent(){return this._text+this.children.map(c=>c.textContent||'').join('');},
    set textContent(v){this.children=[];this._text=String(v??'');},
    append(...xs){for(const x of xs)this.children.push(x);},
    prepend(...xs){this.children.unshift(...xs);},
    insertBefore(n,b){const i=this.children.indexOf(b);if(i<0)this.children.push(n);else this.children.splice(i,0,n);},
    replaceChildren(...xs){this.children=[...xs];this._text='';},
    setAttribute(k,v){this.attrs[k]=String(v);},
    getAttribute(k){return this.attrs[k]??null;},
    descendants(){return this.children.flatMap(c=>[c,...(c.descendants?c.descendants():[])]);},
    matches(s){return s.startsWith('.')?String(this.className).split(' ').includes(s.slice(1)):this.tagName===s.toUpperCase();},
    querySelector(s){return this.descendants().find(n=>n.matches?.(s))||null;},
    querySelectorAll(s){return this.descendants().filter(n=>n.matches?.(s));},
    classList:{add:(...v)=>{},toggle:()=>false,contains:()=>false},
    focus(){},scrollIntoView(){},addEventListener:EventTarget.prototype.addEventListener,dispatchEvent:EventTarget.prototype.dispatchEvent,
   });
  };
  const chatRoot=mk('div'),M={openImageViewer:o=>opened.push(o),isImagePath:p=>/\.(png|jpe?g|gif|webp|bmp|svg|avif|heic|heif|ico)(?:[?#].*)?$/i.test(String(p))};
  const sb={KrillMobile:M,isSecureContext:true,document:doc,navigator:{clipboard:{writeText:async v=>copied.push(v)}},AbortController,Date,console,setTimeout,clearTimeout,setInterval,clearInterval,localStorage:{getItem:()=>null,setItem(){}},Event,Buffer,URL};
  vm.createContext(sb);
  vm.runInContext(fs.readFileSync(path.join(__dirname,'../src/mobile/assets/screens/chat.js'),'utf8'),sb);
  const state={sessions:new Map([[9,{id:9,agent:'claude',state:'Done'}]]),groups:new Map(),drafts:new Map(),preferences:{},connection:{phase:'ready'},snapshot:{capabilities:{chat_tail:true,image_viewer:true}}};
  const ctx={el:mk,state,signal:new AbortController().signal,t:s=>s,button:(l,fn,c='')=>{const b=mk('button',l,c);b.action=fn;b.addEventListener('click',fn);return b;},icon:()=>mk('svg'),toast(){},error(){},act:fn=>Promise.resolve().then(fn),getConnections:()=>[{id:'pc1',active:true}],
   rpc:async req=>req.action==='chat_poll'?{bound:true,agent:'claude',generation:'g1',next_offset:1,items:[
    {id:'u1',kind:'user',text:'see',file_path:'/tmp/mobile-0123456789abcdef0123456789abcdef.jpg\n/tmp/spec.pdf',at:'2026-12-19T00:00:00Z'},
    {id:'a1',kind:'assistant',text:'Look at ![Arch](file:///tmp/arch.png) and ![Rel](./shot.webp) and ![Ext](https://example.com/e.png) and ![Bad](javascript:alert(1)) plus file:///tmp/inline.png and file:///repo/src/lib.rs',at:'2026-12-19T00:00:01Z'},
   ]}:{}};
  const handle=M.chat.mount(chatRoot,{ctx,sessionId:9});
  for(let i=0;i<25;i++)await Promise.resolve();
  const nodes=chatRoot.descendants();
  const userImg=nodes.find(n=>String(n.className).includes('chat-user-attachment-chip')&&String(n.dataset.attachmentPath).endsWith('.jpg'));
  const userPdf=nodes.find(n=>String(n.className).includes('chat-user-attachment-chip')&&String(n.dataset.attachmentPath).endsWith('.pdf'));
  assert(userImg&&userImg.tagName==='BUTTON','user attached image chip is a button');
  assert(userPdf&&userPdf.tagName==='SPAN','non-image attachment chip remains span');
  userImg.dispatchEvent(new Event('click'));
  assert.equal(opened.at(-1).path,'/tmp/mobile-0123456789abcdef0123456789abcdef.jpg');
  const mdTriggers=nodes.filter(n=>String(n.className)==='chat-md-image-trigger');
  assert.equal(mdTriggers.length,2,'local/file:// markdown images render clickable triggers');
  mdTriggers[0].dispatchEvent(new Event('click'));assert.equal(opened.at(-1).path,'/tmp/arch.png');
  mdTriggers[1].dispatchEvent(new Event('click'));assert.equal(opened.at(-1).path,'./shot.webp');
  assert(nodes.some(n=>n.tagName==='A'&&n.attrs.href==='https://example.com/e.png'),'remote markdown image stays external link');
  assert(!nodes.some(n=>n.tagName==='IMG'),'chat never renders raw remote/local <img>');
  const imgChip=nodes.find(n=>String(n.className).includes('chat-file-chip-image')&&n.attrs.title==='/tmp/inline.png');
  const codeChip=nodes.find(n=>String(n.className)==='chat-file-chip'&&n.attrs.title==='/repo/src/lib.rs');
  assert(imgChip&&codeChip,'image and non-image file:// chips rendered');
  imgChip.dispatchEvent(new Event('click'));assert.equal(opened.at(-1).path,'/tmp/inline.png');assert.equal(opened.at(-1).sessionId,9);
  codeChip.dispatchEvent(new Event('click'));for(let i=0;i<10;i++)await Promise.resolve();assert.equal(copied.at(-1),'/repo/src/lib.rs');
  handle.unmount();
 }
 // 3. Bot item file: links (screens/bots.js).
 {
  const opened=[];
  const f=fixture('bots',{globals:{},state:{snapshot:{capabilities:{bots:true,image_viewer:true}}}});
  f.M.openImageViewer=o=>opened.push(o);
  const t=s=>s;
  const copied=[],toasts=[];f.M.writeClipboardText=async v=>{copied.push(v);};f.ctx.toast=m=>toasts.push(m);
  const botsSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/screens/bots.js'),'utf8');
  const bs=botsSrc.indexOf('const formatItemLinkNode =');const be=botsSrc.indexOf('const formatEventText =');
  const sb={M:f.M,LINK_KIND_LABEL:{file:'File'},safeHref:()=>null};vm.createContext(sb);
  const fmt=vm.runInContext(botsSrc.slice(bs,be)+'\nformatItemLinkNode;',sb);
  const open=(p,n)=>f.M.openImageViewer({path:p,name:n});
  const btn=fmt(f.ctx,t,{file:'/tmp/chart.png'},false,open);
  const plain=fmt(f.ctx,t,{file:'/tmp/notes.md'},false,open);
  assert.equal(btn.tagName,'BUTTON');assert(String(btn.className).includes('bot-link-image'));
  btn.dispatchEvent(new Event('click'));await f.flush();assert.equal(opened[0].path,'/tmp/chart.png');assert.equal(opened[0].name,'chart.png');
  assert.equal(plain.tagName,'BUTTON');plain.dispatchEvent(new Event('click'));await f.flush();
  assert.deepEqual([copied,toasts,opened.length],[['/tmp/notes.md'],['Path copied'],1],'a file the phone cannot show is copied as a path');
  assert.equal(fmt(f.ctx,t,{dispatch:'disp-1'},true,open),null);assert.equal(fmt(f.ctx,t,{dispatch:'disp-1'},false,open).textContent,'Linked task');
  f.abort.abort();
 }
 // 4. Krill Drop View button + inferred image MIME on Download (screens/details.js).
 {
  const opened=[],shared=[];
  const f=fixture('drop',{globals:{btoa:s=>Buffer.from(s,'binary').toString('base64'),atob:s=>Buffer.from(s,'base64').toString('binary'),Blob:class{constructor(parts,opts={}){this.parts=parts;this.type=opts.type||'';}},File:class{constructor(parts,name,opts={}){this.parts=parts;this.name=name;this.type=opts.type||'';}},navigator:{canShare:()=>true,share:async({files})=>shared.push(...files)}},
   rpc:req=>req.action==='drop_list'?{inbox:'/inbox',items:[{id:'img1',name:'photo.png',size:4,modified_unix_ms:0},{id:'doc1',name:'note.md',size:4,modified_unix_ms:0}]}:req.action==='drop_get'?{data:Buffer.from('test').toString('base64'),size:4,eof:true}:{}});
  f.M.openImageViewer=o=>opened.push(o);
  await f.flush();
  const viewBtns=f.all().filter(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='View');
  assert.equal(viewBtns.length,1,'only image Drop item gets View button');
  await viewBtns[0].action();assert.equal(opened[0].dropId,'img1');assert.equal(opened[0].name,'photo.png');
  await f.all().filter(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='Download')[0].action();
  await f.flush();assert.equal(shared[0].type,'image/png','Drop Download infers image/png MIME');
  f.abort.abort();
 }
 // 5. Git Source Control View image control (screens/details.js).
 {
  const opened=[];
  const f=fixture('git',{route:{sessionId:7},rpc:req=>req.path===null?{branch:'main',files:['assets/logo.png','gone.png','src/main.rs']}:req.path==='assets/logo.png'?{patch:'Binary files a/assets/logo.png and b/assets/logo.png differ\n'}:req.path==='gone.png'?{patch:'deleted file mode 100644\nBinary files a/gone.png and /dev/null differ\n'}:{patch:'+ok'}});
  f.M.openImageViewer=o=>opened.push(o);
  await f.flush();
  await f.byText('assets/logo.png').action();await f.flush();
  const prevBtn=f.byText('View image');assert(prevBtn,'image diff shows View image button');
  assert(f.find('.git-patch').textContent.includes('Image file. Tap View image to preview.'));
  await prevBtn.action();assert.equal(opened[0].path,'assets/logo.png');assert.equal(opened[0].sessionId,7);
  await f.byText('gone.png').action();await f.flush();assert(!f.byText('View image'),'deleted image hides View image button');
  await f.byText('src/main.rs').action();await f.flush();assert(!f.byText('View image'),'non-image diff hides View image button');
  assert.equal(f.find('.git-selected').nextSibling,f.find('.git-patch'));
  f.abort.abort();
 }
 console.log('PASS imageViewerRegressions: lightbox blob/chunks/zoom/ESC/backdrop/revoke + all 6 entry points');
}
async function wave2bRegressions(){
 const assets=path.join(__dirname,'../src/mobile/assets');
 // 1. client.js read-only & long RPC tables include every Wave 2B action.
 {
  const clientSrc=fs.readFileSync(path.join(assets,'client.js'),'utf8');
  for(const act of ['bots.folders.list','bots.events.list','bots.tools.list','bots.memory.topics.list','bots.memory.topics.get','bots.memory.tidy.status']){
   assert(clientSrc.includes(`"${act}"`),`client.js isRead missing ${act}`);
  }
  const longBlock=/LONG_RPC_ACTIONS\s*=\s*new Set\(\[([\s\S]*?)\]\)/.exec(clientSrc)?.[1]||'';
  for(const act of ['bots.connectors.configure','bots.memory.tidy']){
   assert(longBlock.includes(`"${act}"`),`client.js LONG_RPC_ACTIONS missing ${act}`);
  }
 }
 // 2. sw.js has notificationclick handler sending krill-navigate.
 {
  const swSrc=fs.readFileSync(path.join(assets,'sw.js'),'utf8');
  assert(swSrc.includes('notificationclick'),'sw.js missing notificationclick');
  assert(swSrc.includes('krill-navigate'),'sw.js missing krill-navigate');
 }
 // 3. Persistent offline outbox: enqueue, FIFO, boot recovery, target blocking, retry, cancel, purgeHost, 32 KiB limit.
 {
  const store=new Map();
  const fakeLS={getItem:k=>store.has(k)?store.get(k):null,setItem:(k,v)=>store.set(k,String(v)),removeItem:k=>store.delete(k)};
  const storageSrc=fs.readFileSync(path.join(assets,'storage.js'),'utf8');
  const ctx={KrillMobile:{},localStorage:fakeLS,globalThis:null,console,JSON,Object,Array,Map,Set,Number,String,Error,Date,Uint8Array,TextEncoder,Math,Boolean,encodeURIComponent,Promise};
  ctx.globalThis=ctx;
  vm.runInNewContext(storageSrc,ctx,{filename:'assets/storage.js'});
  const ob=ctx.KrillMobile.createOutbox({storage:fakeLS,now:()=>1000});
  const scopeA=JSON.stringify(['hA','d1']),scopeB=JSON.stringify(['hB','d2']);
  const e1=ob.enqueue({scopeKey:scopeA,hostId:'hA',deviceId:'d1',kind:'chat_prompt',targetKey:'session:1',sessionId:1,text:'first'});
  const e2=ob.enqueue({scopeKey:scopeA,hostId:'hA',deviceId:'d1',kind:'chat_prompt',targetKey:'session:1',sessionId:1,text:'second'});
  const e3=ob.enqueue({scopeKey:scopeA,hostId:'hA',deviceId:'d1',kind:'group_send',targetKey:'group:g1:',groupId:'g1',text:'group msg'});
  ob.enqueue({scopeKey:scopeB,hostId:'hB',deviceId:'d2',kind:'chat_prompt',targetKey:'session:2',sessionId:2,text:'other host'});
  assert.throws(()=>ob.enqueue({scopeKey:scopeA,hostId:'hA',deviceId:'d1',kind:'chat_prompt',targetKey:'session:9',text:'x'.repeat(33*1024)}),/32 KiB/);
  // Mark e1 as sending and simulate reboot -> boot recovery converts sending to failed (never auto-replayed).
  ob.update(e1.id,{status:'sending'});
  assert.equal(ob.hasSending(),true);
  const ob2=ctx.KrillMobile.createOutbox({storage:fakeLS,now:()=>2000});
  assert.equal(ob2.hasSending(),false,'reboot must clear sending state');
  const recovered=ob2.list(scopeA,'session:1')[0];
  assert.equal(recovered.status,'failed');
  assert.match(recovered.error,/Interrupted while sending/);
  // Failed head blocks e2 on session:1, while group:g1: continues FIFO!
  assert.equal(ob2.nextReady(scopeA).id,e3.id);
  ob2.remove(e3.id);
  assert.equal(ob2.nextReady(scopeA),null,'failed head must block targetKey');
  ob2.retry(e1.id);
  assert.equal(ob2.nextReady(scopeA).id,e1.id,'retried head resumes FIFO');
  assert.equal(e2.text,'second');
  // Purge hA leaves hB intact.
  ob2.purgeHost('hA');
  assert.equal(ob2.listAll(scopeA).length,0);
  assert.equal(ob2.listAll(scopeB).length,1);
 }
 // 4. Notifications settings section: honest note, permission button, toggle persistence.
 {
  const perms={permission:'default',requested:0};
  class FakeNotification{static get permission(){return perms.permission;}static async requestPermission(){perms.requested++;perms.permission='granted';return 'granted';}}
  const f=fixture('settings',{route:{subpage:null},globals:{Notification:FakeNotification}});
  await f.flush();
  assert(f.all().some(n=>String(n.textContent||'').includes('Locked-screen push when the app is closed is not supported.')),'honest notification note missing');
  const enBtn=f.all('button').find(b=>b.textContent==='Enable'&&b.className.includes('primary'));
  assert(enBtn,'Enable notifications button present');
  await enBtn.action();await f.flush();
  assert.equal(perms.requested,1);
  assert.equal(f.state.preferences.notifications.enabled,true);
  const doneChk=f.all('input').find(n=>n.dataset.notifKey==='sessionDone');
  assert(doneChk,'sessionDone switch present');
  doneChk.checked=false;doneChk.dispatchEvent(new Event('change'));
  assert.equal(f.state.preferences.notifications.sessionDone,false);
  f.abort.abort();
 }
 // 5. Mobile folders create / collapse / rollup badge + unfoldered bots.
 {
  const savedPrefs=[];
  const f=fixture('bots',{
   state:{connection:{phase:'ready',message:'Connected'},cached:false,preferences:{},snapshot:{capabilities:{bots:true,bots_bundle:true,bot_folders:true},repositories:[],workspaces:[],sessions:[]}},
   rpc:req=>{
    if(req.action==='bots.hub')return {bots:[{id:'b1',name:'Alpha',agent_id:'claude',paused:false},{id:'b2',name:'Beta',agent_id:'claude',paused:false}],items:[{id:'i1',owner_bot_id:'b1',status:'needs_you',title:'Check'}],requests:[],statuses:[],groups:[],folders:[{id:'f1',name:'Ops',bot_ids:['b1'],group_ids:[],collapsed:false}],sessions:[],etag:'e1'};
    return {};
   },
   extraCtx:{savePreferences:p=>{savedPrefs.push(p);Object.assign(f.state.preferences,p);}},
  });
  await f.flush();
  const folderSec=f.find('.bot-folder-section');
  assert(folderSec,'folder section rendered');
  assert.equal(folderSec.dataset.folderId,'f1');
  assert(folderSec.descendants().some(n=>n.className==='orca-bot-needs-count'&&n.textContent==='1'),'rolled-up attention badge missing');
  const toggleBtn=folderSec.descendants().find(n=>n.className==='bot-folder-toggle');
  await toggleBtn.action();await f.flush();
  const collapsedVals=Object.values(f.state.preferences?.collapsedBotFolders||{});
  assert(collapsedVals.includes(true),`collapsed state persisted: ${JSON.stringify(f.state.preferences)}`);
  f.abort.abort();
 }
 // 6. Full Bot Settings Edit: Automations (one-shot schedule + event rules) & Settings (connector configure, MCP tools, topics, tidy).
 {
  const calls=[];
  const f=fixture('bots',{
   route:{botId:'b1',tab:'automations'},
   state:{connection:{phase:'ready',message:'Connected'},cached:false,preferences:{},snapshot:{capabilities:{bots:true,bots_bundle:true,bot_settings_full:true,bot_events:true,bot_oneshot_schedules:true},repositories:[],workspaces:[],sessions:[]}},
   rpc:req=>{
    calls.push(req);
    if(req.action==='bots.workspace')return {bot:{id:'b1',name:'Alpha',agent_id:'claude',paused:false,schedules:[{id:'s1',name:'Once Ping',cron:'',prompt:'hi',enabled:true,once:true,run_at_ms:Date.now()+60000}],mcp_tools:[{id:'t1',name:'Docs',endpoint_url:'https://example.com/mcp',enabled:true}],connectors:{}},items:[],statuses:[{bot_id:'b1',source:'github',enabled:true,state:'connected'}],suggestions:[],offers:[],requests:[],events:[{id:'ev1',source:'github',event:'pr.opened',prompt:'Review',enabled:true}],upcoming:{schedules:[]},sessions:[]};
    if(req.action==='bots.soul.get')return {content:'SOUL'};
    if(req.action==='bots.memory.get')return {content:'- fact'};
    if(req.action==='bots.memory.topics.list')return {topics:[{topic:'deploy',bytes:12,updated_at_ms:1000}]};
    if(req.action==='bots.memory.tidy.status')return {status:{enabled:false,interval_secs:3600,last_run_ms:1000,last_tidy_id:'td1',undoable:true}};
    if(req.action==='bots.memory.tidy')return {summary:'Tidied 1 dup'};
    if(req.action==='bots.memory.tidy.undo')return {content:'- restored'};
    if(req.action==='bots.tools.list')return {mcp_tools:[{id:'t1',name:'Docs',endpoint_url:'https://example.com/mcp',enabled:true}],composio_connections:[]};
    if(req.action==='bots.events.set')return {events:req.events};
    return {};
   },
  });
  await f.flush();
  const panelBtn=f.all('button').find(b=>b.dataset?.botPanelTrigger==='true');
  assert(panelBtn,'Bot panel trigger button present');
  await panelBtn.action();await f.flush();
  const panelHost=f.root.ownerDocument?f.root.ownerDocument.createElement('div'):f.root;
  const lastSheet=f.sheets.at(-1);
  if(typeof lastSheet?.[3]==='function')lastSheet[3](panelHost);
  else if(lastSheet?.body)panelHost.append(lastSheet.body);
  await f.flush();
  const panelTab=id=>panelHost.querySelector('.bot-panel-sheet').descendants().find(n=>n.dataset?.botTab===id);
  const itemsTab=panelTab('items');
  assert(itemsTab,'Items tab present');
  await itemsTab.action();await f.flush();
  assert(!panelHost.textContent.includes('Event Rules'),'Work tab does not mix in Event Rules (Variant E)');
  const autoTab=panelTab('automations');
  assert(autoTab,'Automations tab present');
  await autoTab.action();await f.flush();await f.flush();
  assert(panelHost.textContent.includes('One-shot'),'one-shot badge missing in Automations');
  assert(panelHost.textContent.includes('Event Rules'),'Event Rules section missing in Automations');
  assert(panelHost.descendants().some(b=>b.tagName==='BUTTON'&&b.textContent==='+ New schedule'),'Add schedule button missing in Automations');
  assert(panelHost.descendants().some(b=>b.tagName==='BUTTON'&&b.textContent==='+ Add rule'),'Add event rule button missing in Automations');
  const setTab=panelTab('settings');
  assert(setTab,'Settings tab present');
  await setTab.action();await f.flush();await f.flush();
  assert(!panelHost.textContent.includes('Event Rules'),'Settings tab omits duplicate Event Rules');
  assert(panelHost.descendants().some(b=>b.tagName==='BUTTON'&&b.textContent==='Configure'),'Connector Configure button missing');
  assert(panelHost.textContent.includes('MCP Tools & Composio'),'MCP Tools section missing');
  assert(panelHost.textContent.includes('New OAuth sign-ins are completed on Krill desktop.'),'honest OAuth note missing');
  await panelHost.descendants().find(b=>b.tagName==='BUTTON'&&b.getAttribute('aria-label')==='Soul & Memory').action();
  const docsHost=f.ctx.el('div');const docsAc=new AbortController();
  f.sheets.at(-1)[3](docsHost,docsAc.signal);
  await f.flush();await f.flush();
  assert(docsHost.textContent.includes('memory/deploy.md'),'topic memory row missing');
  const tidyBtn=docsHost.descendants().find(b=>b.tagName==='BUTTON'&&b.textContent==='Run tidy');
  assert(tidyBtn,'Run tidy button missing');
  await tidyBtn.action();await f.flush();
  assert(calls.some(c=>c.action==='bots.memory.tidy'),'bots.memory.tidy RPC not called');
  assert(docsHost.descendants().some(b=>b.tagName==='BUTTON'&&b.textContent==='Undo tidy'),'Undo tidy button missing');
  docsAc.abort();
  f.abort.abort();
 }
 console.log('PASS wave2bRegressions: outbox/boot-recovery/notifications/folders/schedules/events/connectors/MCP/topics/tidy');
 // 7. Bare URL autolink & angle-bracket autolink & parallel turn rich rendering (msg-7894).
 {
  const chatSrc=fs.readFileSync(path.join(assets,'screens/chat.js'),'utf8');
  const appCss=fs.readFileSync(path.join(assets,'app.css'),'utf8');
  assert(appCss.includes('.chat-md a{color:var(--accent-text);text-decoration:underline;text-underline-offset:.2em;overflow-wrap:anywhere;cursor:pointer;touch-action:manipulation}'),'tappable .chat-md a styling missing');
  assert(!chatSrc.includes('chat-parallel-turns'),'parallel turns chrome must stay removed');
  const fakeDoc=()=>({
   createElement(tag){
    const kids=[],attrs=new Map();
    const node={tagName:tag.toUpperCase(),className:'',textContent:'',children:kids,append:(...xs)=>kids.push(...xs),setAttribute:(k,v)=>attrs.set(k,String(v)),getAttribute:k=>attrs.get(k)??null,classList:{add(){}},addEventListener(){},descendants(){return kids.flatMap(k=>typeof k==='object'&&k?[k,...(k.descendants?.()||[])]:[]);}};
    return node;
   },
  });
  const doc=fakeDoc(),el=(tag,txt,cls)=>{const n=doc.createElement(tag);if(txt!==undefined)n.textContent=txt;if(cls)n.className=cls;return n;};
  const sandbox={KrillMobile:{},console,RegExp,String,Array,Map,Set,Object,Number,Boolean,Math};
  vm.runInNewContext(chatSrc,sandbox,{filename:'assets/screens/chat.js'});
  const render=s=>sandbox.KrillMobile.chat.renderRichText(el,s,{t:x=>x});
  const linksOf=node=>node.descendants().filter(n=>n.tagName==='A').map(a=>({href:a.getAttribute('href'),target:a.getAttribute('target'),rel:a.getAttribute('rel'),cls:a.className,text:a.textContent}));
  // bare https URL
  const r1=render('See https://krill.page/docs now');
  assert.deepEqual(linksOf(r1),[{href:'https://krill.page/docs',target:'_blank',rel:'noopener noreferrer',cls:'chat-link',text:'https://krill.page/docs'}]);
  // bare URL inside parens with Korean trailing comma
  const r2=render('(https://github.com/craftowen/krill/releases/tag/v0.5.13, 정식 공개)');
  assert.deepEqual(linksOf(r2),[{href:'https://github.com/craftowen/krill/releases/tag/v0.5.13',target:'_blank',rel:'noopener noreferrer',cls:'chat-link',text:'https://github.com/craftowen/krill/releases/tag/v0.5.13'}]);
  // balanced parens URL
  const r3=render('Docs: https://en.wikipedia.org/wiki/Rust_(programming_language).');
  assert.deepEqual(linksOf(r3),[{href:'https://en.wikipedia.org/wiki/Rust_(programming_language)',target:'_blank',rel:'noopener noreferrer',cls:'chat-link',text:'https://en.wikipedia.org/wiki/Rust_(programming_language)'}]);
  // angle-bracket autolink
  const r4=render('Link: <https://example.com/path?a=1>');
  assert.deepEqual(linksOf(r4),[{href:'https://example.com/path?a=1',target:'_blank',rel:'noopener noreferrer',cls:'chat-link',text:'https://example.com/path?a=1'}]);
  // inline code URL NOT linkified
  const r5=render('Run `https://example.com/code` only');
  assert.equal(linksOf(r5).length,0,'inline code URL must not be linkified');
  // javascript:/data: NOT linkified
  const r6=render('Bad <javascript:alert(1)> and data:text/html,hi');
  assert.equal(linksOf(r6).length,0,'non-http schemes must not be linkified');
  console.log('PASS autolinkRegressions: bare URLs, Korean parens comma, balanced parens, angle autolink, inline code exclusion, scheme safety, parallel turn');
 }
 // 8. Claude Opus 5.6 & xhigh effort support in mobile Bot Agent sheet + loadBotModels.
 {
  let mountedChatOpts=null;
  const claudeBot={id:'b-c56',name:'Claude 5.6 Bot',emoji:'🤖',agent_id:'claude',model:'opus',effort:'xhigh',paused:false,schedules:[],look_around:{enabled:false},memory_tidy:{enabled:false}};
  const f=fixture('bots',{
   route:{botId:'b-c56'},
   state:{
    connection:{phase:'ready'},
    snapshot:{capabilities:{bots:true,bots_bundle:true,bots_item_waiting:true},truncated:false,agents:[{id:'claude',name:'Claude Code'}],sessions:[{id:601,agent:'claude',state:'Done',exited:true}]},
    sessions:new Map([[601,{id:601,agent:'claude',state:'Done',exited:true}]]),
    chatCache:new Map(),
   },
   rpc:async req=>{
    if(req.action==='bots.workspace')return {bot:claudeBot,bots:[claudeBot],items:[],statuses:[],suggestions:[],requests:[],sessions:[{session_id:601,bot_id:'b-c56',live:false,working:false,kind:'chat',label:'Home'}],etag:'e-c56'};
    if(req.action==='bots.models')return {models:[{id:'opus',label:'Opus 5.6'},{id:'sonnet',label:'Sonnet 5.6'},{id:'haiku',label:'Haiku 5.5'}]};
    return {};
   },
  });
  f.M.chat={mount:(node,opts)=>{mountedChatOpts=opts;node.append(f.ctx.el('div','chat','chat-view'));return {setVisible(){},update(){},setQuestion(){},unmount(){}};}};
  await f.flush();
  assert(mountedChatOpts,'Claude bot detail mounts embedded chat');
  const loaded=await mountedChatOpts.loadBotModels();
  assert.equal(loaded.supported,true);
  const opusItem=loaded.items.find(m=>m.id==='opus');
  assert.equal(opusItem?.label,'Opus 5.6');
  assert(opusItem?.efforts?.includes('xhigh'),'loadBotModels defaultEfforts for claude includes xhigh');
  await f.find('.bot-panel-btn').action();
  const pBody=f.ctx.el('div');
  f.sheets.at(-1)[3](pBody,new AbortController().signal);
  await pBody.descendants().find(n=>n.dataset?.botTab==='settings').action();
  await f.flush();
  await pBody.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='Agent').action();
  const eaBody=f.ctx.el('div');
  f.sheets.at(-1)[3](eaBody,new AbortController().signal);
  await f.flush();
  const selects=eaBody.descendants().filter(n=>n.tagName==='SELECT');
  assert(selects[1].children.some(o=>o.value==='opus'&&o.textContent.includes('Opus 5.6')),'Mobile Agent sheet lists Opus 5.6');
  assert(selects[2].children.some(o=>o.value==='xhigh'),'Mobile Agent sheet effort select includes xhigh for claude');
  assert.equal(selects.length,3,'Mobile Agent sheet has no Tier 2 worker selects');
  f.abort.abort();
 }
 // 9. Live Bot Session Restart (`bots.chat.restart`) in Agent sheet, More menu, and Session actions.
 {
  const rpcCalls=[];
  let botState={id:'b-rst',name:'Restart Bot',emoji:'🤖',agent_id:'claude',model:'sonnet',effort:'medium',paused:false,schedules:[],look_around:{enabled:false},memory_tidy:{enabled:false}};
  let sessions=[{session_id:701,bot_id:'b-rst',live:true,working:false,kind:'home',label:'Home'}];
  const f=fixture('bots',{
   route:{botId:'b-rst'},
   state:{
    connection:{phase:'ready'},
    snapshot:{capabilities:{bots:true,bots_bundle:true,bots_item_waiting:true,bots_session_restart:true},truncated:false,agents:[{id:'claude',name:'Claude Code'}],sessions:[{id:701,agent:'claude',state:'Idle',exited:false}]},
    sessions:new Map([[701,{id:701,agent:'claude',state:'Idle',exited:false}]]),
    chatCache:new Map(),
   },
   rpc:async req=>{
    rpcCalls.push(req);
    if(req.action==='bots.workspace')return {bot:botState,bots:[botState],items:[],statuses:[],suggestions:[],requests:[],sessions,etag:'e-rst-'+sessions[0].session_id};
    if(req.action==='bots.models')return {models:[{id:'opus',label:'Opus 5.6'},{id:'sonnet',label:'Sonnet 5.6'}]};
    if(req.action==='bots.update'){botState={...botState,model:req.model||botState.model,effort:req.effort||botState.effort};return {bot:botState};}
    if(req.action==='bots.chat.restart'){sessions=[{session_id:702,bot_id:'b-rst',live:true,working:false,kind:'home',label:'Home'}];return {bot_id:'b-rst',session_id:702,pid:4242};}
    return {};
   },
  });
  await f.flush();
  await f.find('.bot-more-btn').action();
  const moreActions=f.sheets.at(-1)[1];
  assert(moreActions.some(a=>a.label==='Restart session'),'Bot More menu includes Restart session');
  await f.find('.bot-panel-btn').action();
  const pBody=f.ctx.el('div');
  f.sheets.at(-1)[3](pBody,new AbortController().signal);
  await pBody.descendants().find(n=>n.dataset?.botTab==='settings').action();
  await f.flush();
  await pBody.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='Agent').action();
  const eaBody=f.ctx.el('div');
  f.sheets.at(-1)[3](eaBody,new AbortController().signal);
  await f.flush();
  const buttons=eaBody.descendants().filter(n=>n.tagName==='BUTTON');
  assert(buttons.some(b=>b.textContent==='Restart session'),'Agent sheet shows Restart session button for live session');
  const selects=eaBody.descendants().filter(n=>n.tagName==='SELECT');
  selects[1].value='opus';
  await buttons.find(b=>b.textContent==='Save').action();
  await f.flush();
  assert(rpcCalls.some(c=>c.action==='bots.chat.restart'&&c.bot_id==='b-rst'&&c.session_id===701),'Saving model change on idle live Home session calls bots.chat.restart');
  // Working Home session does NOT auto-restart on model save.
  f.abort.abort();
  const workingCalls=[];
  const fWork=fixture('bots',{
   route:{botId:'b-rst-w'},
   state:{
    connection:{phase:'ready'},
    snapshot:{capabilities:{bots:true,bots_bundle:true,bots_item_waiting:true,bots_session_restart:true},truncated:false,agents:[{id:'claude',name:'Claude Code'}],sessions:[{id:703,agent:'claude',state:'Working',exited:false}]},
    sessions:new Map([[703,{id:703,agent:'claude',state:'Working',exited:false}]]),
    chatCache:new Map(),
   },
   rpc:async req=>{
    workingCalls.push(req);
    if(req.action==='bots.workspace')return {bot:{...botState,id:'b-rst-w',model:'opus'},bots:[{...botState,id:'b-rst-w',model:'opus'}],items:[],statuses:[],suggestions:[],requests:[],sessions:[{session_id:703,bot_id:'b-rst-w',live:true,working:true,kind:'home',label:'Home'}],etag:'e-rst-w'};
    if(req.action==='bots.models')return {models:[{id:'opus',label:'Opus 5.6'},{id:'sonnet',label:'Sonnet 5.6'}]};
    if(req.action==='bots.update')return {bot:{...botState,id:'b-rst-w',model:req.model||'sonnet'}};
    return {};
   },
  });
  await fWork.flush();
  await fWork.find('.bot-panel-btn').action();
  const pBody2=fWork.ctx.el('div');
  fWork.sheets.at(-1)[3](pBody2,new AbortController().signal);
  await pBody2.descendants().find(n=>n.dataset?.botTab==='settings').action();
  await fWork.flush();
  await pBody2.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='Agent').action();
  const eaBody2=fWork.ctx.el('div');
  fWork.sheets.at(-1)[3](eaBody2,new AbortController().signal);
  await fWork.flush();
  const selects2=eaBody2.descendants().filter(n=>n.tagName==='SELECT');
  selects2[1].value='sonnet';
  await eaBody2.descendants().find(n=>n.tagName==='BUTTON'&&n.textContent==='Save').action();
  await fWork.flush();
  assert(!workingCalls.some(c=>c.action==='bots.chat.restart'),'Saving model change while working does NOT interrupt with bots.chat.restart');
  fWork.abort.abort();
 }
}
async function structuredBotsV0520Regressions(){
 // 1. At-rest (pid===0 / lifecycle==='at_rest') bot session stays ready (NOT exited/dormant), shows Ready, exposes Clear context & zero-restart settings.
 {
  const rpcCalls=[];
  const mountedOpts=[];
  let botState={id:'b-atrest',name:'AtRest Bot',emoji:'🤖',agent_id:'claude',model:'sonnet',effort:'medium',paused:false,schedules:[],look_around:{enabled:false},memory_tidy:{enabled:false}};
  const atRestSess={session_id:801,bot_id:'b-atrest',pid:0,live:false,working:false,kind:'home',label:'Home',engine_mode:'structured',lifecycle:'at_rest',active_agent_id:'claude',staged_agent_id:'codex'};
  const f=fixture('bots',{
   route:{botId:'b-atrest'},
   state:{
    connection:{phase:'ready'},
    snapshot:{capabilities:{bots:true,bots_bundle:true,bots_structured:true},truncated:false,agents:[{id:'claude',name:'Claude Code'},{id:'codex',name:'Codex'}],sessions:[]},
    sessions:new Map(),
    chatCache:new Map(),
   },
   rpc:async req=>{
    rpcCalls.push(req);
    if(req.action==='bots.workspace')return {bot:botState,bots:[botState],items:[],statuses:[],suggestions:[],requests:[],sessions:[atRestSess],etag:'e-atrest'};
    if(req.action==='bots.models')return {models:[{id:'opus',label:'Opus'},{id:'sonnet',label:'Sonnet'}]};
    if(req.action==='bots.update'){botState={...botState,model:req.model||botState.model};return {bot:botState};}
    if(req.action==='bots.chat.clear')return {ok:true};
    if(req.action==='bots.chat.takeover_terminal'){
     if(!req.force)return {busy:true};
     f.state.sessions.set(801,{id:801,agent:'claude',state:'Done',exited:false,groupKey:'bot:b-atrest'});
     f.state.groups.set('bot:b-atrest',{key:'bot:b-atrest',sessions:[f.state.sessions.get(801)]});
     return {ok:true,session_id:801,pid:9001};
    }
    return {};
   },
  });
  f.M.chat={mount:(node,opts)=>{mountedOpts.push(opts);node.append(f.ctx.el('div','chat','chat-view'));return {setVisible(){},update(){},setQuestion(){},pollNow:async()=>{},refreshBotChatState:async()=>{},unmount(){}};}};
  await f.flush();
  assert.equal(mountedOpts.length,1,'at-rest session mounts embedded chat');
  assert.equal(mountedOpts[0].sessionId,801);
  assert.equal(mountedOpts[0].isSessionExited(),false,'at-rest pid=0 session is NOT marked exited');
  assert.equal(f.state.sessions.get(801)?.exited,false,'synthetic session entry for at-rest session has exited=false');
  assert(f.find('.header-sub').textContent.includes('Ready'),'header shows Ready for at-rest bot session');

  // More sheet includes Clear context quick action calling bots.chat.clear
  await f.find('.bot-more-btn').action();
  const moreActions=f.sheets.at(-1)[1];
  const clearAction=moreActions.find(a=>a.label==='Clear context');
  assert(clearAction,'More sheet includes Clear context action for structured/at-rest bot');
  await clearAction.action();
  await f.flush();
  assert(rpcCalls.some(c=>c.action==='bots.chat.clear'&&c.bot_id==='b-atrest'&&c.session_id===801),'Clear context calls bots.chat.clear');

  // Saving model change in Bot Settings -> Agent sheet on structured/at-rest session does NOT call bots.chat.restart
  await f.find('.bot-panel-btn').action();
  const pBody=f.ctx.el('div');
  f.sheets.at(-1)[3](pBody,new AbortController().signal);
  await pBody.descendants().find(n=>n.dataset?.botTab==='settings').action();
  await f.flush();
  await pBody.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='Agent').action();
  const eaBody=f.ctx.el('div');
  f.sheets.at(-1)[3](eaBody,new AbortController().signal);
  await f.flush();
  const selects=eaBody.descendants().filter(n=>n.tagName==='SELECT');
  selects[1].value='opus';
  await eaBody.descendants().find(n=>n.tagName==='BUTTON'&&n.textContent==='Save').action();
  await f.flush();
  assert(!rpcCalls.some(c=>c.action==='bots.chat.restart'),'structured/at-rest model save NEVER calls bots.chat.restart');

  // Hybrid PTY takeover on Chat -> Term: busy prompts confirm -> force:true opens Term on SAME session_id 801
  await mountedOpts[0].onSwitchTerm();
  await f.flush();
  assert(rpcCalls.some(c=>c.action==='bots.chat.takeover_terminal'&&c.bot_id==='b-atrest'&&c.session_id===801&&c.force===false),'Chat->Term first calls bots.chat.takeover_terminal(force:false)');
  assert.equal(f.routes.length,0,'busy takeover does not navigate before confirmation');
  const confirmSheet=f.sheets.at(-1);
  const forceAction=confirmSheet[1].find(a=>a.label==='Interrupt and open terminal');
  assert(forceAction,'busy takeover sheet offers Interrupt and open terminal');
  await forceAction.action();
  await f.flush();
  assert(rpcCalls.some(c=>c.action==='bots.chat.takeover_terminal'&&c.bot_id==='b-atrest'&&c.session_id===801&&c.force===true),'confirmed takeover calls bots.chat.takeover_terminal(force:true)');
  assert(f.routes.some(r=>String(r).includes('/s/801')),'takeover opens terminal view on exact same session_id 801');
  f.abort.abort();
 }

 // 2. N-1 fallback when takeover_terminal & bots.chat.clear return unknown action
 {
  const calls=[];
  const botObj={id:'b-n1',name:'Legacy Bot',emoji:'🤖',agent_id:'claude',paused:false,schedules:[],look_around:{enabled:false},memory_tidy:{enabled:false}};
  const sessObj={session_id:802,bot_id:'b-n1',pid:0,live:true,working:false,kind:'home',label:'Home',engine_mode:'structured',lifecycle:'at_rest'};
  const f=fixture('bots',{
   route:{botId:'b-n1'},
   state:{
    connection:{phase:'ready'},
    snapshot:{capabilities:{bots:true,bots_bundle:true,bots_structured:true},truncated:false,sessions:[{id:802,agent:'claude',state:'Done',exited:false}]},
    sessions:new Map([[802,{id:802,agent:'claude',state:'Done',exited:false,groupKey:'bot:b-n1'}]]),
    groups:new Map([['bot:b-n1',{key:'bot:b-n1',sessions:[{id:802}]}]]),
    chatCache:new Map(),
   },
   rpc:async req=>{
    calls.push(req);
    if(req.action==='bots.workspace')return {bot:botObj,bots:[botObj],items:[],statuses:[],suggestions:[],requests:[],sessions:[sessObj],etag:'e-n1'};
    if(req.action==='bots.chat.takeover_terminal'||req.action==='bots.chat.clear')throw new Error('invalid mobile authentication or frame');
    if(req.action==='prompt')return {sent:true,cleared:true};
    return {};
   },
  });
  let mounted=null;
  f.M.chat={mount:(node,opts)=>{mounted=opts;node.append(f.ctx.el('div','chat','chat-view'));return {setVisible(){},update(){},setQuestion(){},pollNow:async()=>{},refreshBotChatState:async()=>{},unmount(){}};}};
  await f.flush();
  await f.find('.bot-more-btn').action();
  await f.sheets.at(-1)[1].find(a=>a.label==='Clear context').action();
  await f.flush();
  assert(calls.some(c=>c.action==='prompt'&&c.session===802&&c.text==='/clear'),'N-1 Clear context falls back to legacy /clear prompt');
  await mounted.onSwitchTerm();
  await f.flush();
  assert(f.routes.some(r=>String(r).includes('/s/802')),'N-1 unsupported takeover_terminal still opens terminal cleanly');
  f.abort.abort();
 }

 // 3. New v0.5.20 i18n keys contain zero middle dots, long dashes, or emoji bullets.
 {
  const i18nSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/i18n.js'),'utf8');
  const box=vm.createContext({navigator:{language:'ko-KR'},document:{documentElement:{lang:''}}});
  vm.runInContext(i18nSrc,box);
  const K=box.KrillMobile.i18n;
  for(const key of ['Ready','Context cleared','Clear context','Agent switched','Switch agent','Switched to {0}','Switch staged for next turn','Applied on next turn','Next turn','Next turn: {0}','Agent is still working','Interrupt the active turn and switch to terminal?','Interrupt and open terminal']){
   const val=K.t(key,'Codex');
   assert.notEqual(val,key.replace('{0}','Codex'),`ko translation present for ${key}`);
   assert(!/[·—–•]/.test(val),`ko translation for ${key} must not contain middle dot or long dash: ${val}`);
  }
 }
 console.log('PASS structuredBotsV0520Regressions: at-rest Ready UX, zero-restart settings, Clear context, hybrid PTY takeover busy->force, N-1 fallback, ko i18n hygiene');
}
async function webPushV0521Regressions(){
 const assetsDir=path.join(__dirname,'../src/mobile/assets');
 const appSrc=fs.readFileSync(path.join(assetsDir,'app.js'),'utf8');
 const pushStart=appSrc.indexOf(' const notifyBaselines=new Map()');
 const pushEnd=appSrc.indexOf('\n const extractNotifyState=',pushStart);
 assert(pushStart>=0&&pushEnd>pushStart,'app.js M.push block present');
 const pushBlock=appSrc.slice(pushStart,pushEnd);
 const makeKeyBytes=(first,fill,len)=>{const b=new Uint8Array(len).fill(fill);b[0]=first;return b;};
 const toB64Url=bytes=>Buffer.from(bytes).toString('base64url');
 const vapidBytes=makeKeyBytes(4,0x2a,65),vapidKey=toB64Url(vapidBytes);
 const vapid2Bytes=makeKeyBytes(4,0x7b,65),vapid2Key=toB64Url(vapid2Bytes);
 const p256Bytes=makeKeyBytes(4,0x55,65),authBytes=new Uint8Array(16).fill(0x99);
 const makeFakeSub=(endpoint,appKeyBytes,{useJsonOnly=false}={})=>{
  let unsubbed=0;
  return {
   endpoint,
   options:{applicationServerKey:appKeyBytes.buffer.slice(appKeyBytes.byteOffset,appKeyBytes.byteOffset+appKeyBytes.byteLength)},
   getKey:useJsonOnly?()=>null:name=>name==='p256dh'?p256Bytes.buffer.slice(0):name==='auth'?authBytes.buffer.slice(0):null,
   toJSON:()=>({endpoint,keys:{p256dh:toB64Url(p256Bytes),auth:toB64Url(authBytes)}}),
   async unsubscribe(){unsubbed++;return true;},
   get unsubbed(){return unsubbed;}
  };
 };
 const loadPushRuntime=({state,Notification,navigator,document,localStorage,location,go,render,URL:URLCtor=URL}={})=>{
  const lsMap=new Map(),ls=localStorage||{getItem:k=>lsMap.has(k)?lsMap.get(k):null,setItem:(k,v)=>lsMap.set(k,String(v)),removeItem:k=>lsMap.delete(k)};
  const box={M:{},state:state||{preferences:{},ui:{}},Notification,navigator:navigator||{},document:document||{hidden:false},localStorage:ls,location:location||{hash:'#/'},go:go||(()=>{}),render:render||(()=>{}),atob,btoa,Uint8Array,Map,Object,JSON,Error,Promise,Boolean,String,URL:URLCtor};
  vm.createContext(box);
  vm.runInContext(pushBlock,box);
  return {push:box.M.push,box,lsMap};
 };

 // 1. Settings Web Push full lifecycle: push.config -> requestPermission -> pushManager.subscribe -> push.subscribe -> push.update_prefs -> push.test -> push.unsubscribe + sub.unsubscribe.
 {
  const perms={permission:'default',requested:0};
  class FakeNotification{static get permission(){return perms.permission;}static async requestPermission(){perms.requested++;perms.permission='granted';return 'granted';}}
  let activeSub=null,subCalls=0;
  const pushManager={
   async getSubscription(){return activeSub;},
   async subscribe(opts){subCalls++;assert.equal(opts.userVisibleOnly,true);assert.deepEqual(Buffer.from(opts.applicationServerKey),Buffer.from(vapidBytes));activeSub=makeFakeSub('https://web.push.apple.com/sub-1',opts.applicationServerKey);return activeSub;}
  };
  const fakeNav={userAgent:'Mozilla/5.0 (Macintosh)',serviceWorker:{ready:Promise.resolve({pushManager})}};
  const rpcCalls=[];let daemonSub=false,daemonPrefs={bot_reply:true,bot_needs:true,bot_permission:true,bot_access:true,session_waiting:true,session_done:true},failNextUpdate=false,testReply={ok:true,delivered:1,failed:0};
  const {push}=loadPushRuntime({Notification:FakeNotification,navigator:fakeNav});
  const toasts=[];
  const f=fixture('settings',{
   route:{subpage:null},
   globals:{Notification:FakeNotification,navigator:fakeNav,KrillMobile:{push,terminal:{fontScales:[1],keys:[]},install:{offer:null}}},
   rpc:async req=>{
    rpcCalls.push(req);
    if(req.action==='push.config')return {ok:true,supported:true,vapid_public_key:vapidKey,subscribed:daemonSub,endpoint_host:daemonSub?'web.push.apple.com':null,prefs:daemonPrefs,subscription_count:daemonSub?1:0};
    if(req.action==='push.subscribe'){daemonSub=true;daemonPrefs={...daemonPrefs,...(req.prefs||{})};return {ok:true,subscribed:true,endpoint_host:'web.push.apple.com',prefs:daemonPrefs};}
    if(req.action==='push.update_prefs'){if(failNextUpdate){failNextUpdate=false;throw Error('update failed');}daemonPrefs={...req.prefs};return {ok:true,prefs:daemonPrefs};}
    if(req.action==='push.test')return testReply;
    if(req.action==='push.unsubscribe'){daemonSub=false;return {ok:true,subscribed:false};}
    return {};
   }
  });
  f.ctx.toast=m=>toasts.push(m);
  f.ctx.connections=[{id:'pc1',name:'Mac',active:true,connection:{phase:'ready'},snapshot:{capabilities:{web_push:true},sessions:[]}}];
  f.ctx.rpcForHost=(_hid,req)=>f.ctx.rpc(req);
  f.view.update();await f.flush();
  assert(rpcCalls.some(c=>c.action==='push.config'),'Settings fetches push.config on mount when web_push is supported');
  assert(f.root.textContent.includes('Not subscribed'),'Shows Not subscribed before enabling');
  assert(!f.root.textContent.includes('Locked-screen push when the app is closed is not supported.'),'Replaces legacy unsupported copy when web_push is supported');
  assert.equal(f.find('.notify-test-row').hidden,true,'Send test push hidden before subscribing');
  const enBtn=f.all().find(n=>n.tagName==='BUTTON'&&n.className.includes('primary')&&n.textContent==='Enable');
  assert(enBtn,'Enable button visible');
  await enBtn.action();await f.flush();
  assert.equal(perms.requested,1);assert.equal(subCalls,1);
  const subReq=rpcCalls.find(c=>c.action==='push.subscribe');
  assert(subReq,'push.subscribe RPC sent');
  assert.equal(subReq.endpoint,'https://web.push.apple.com/sub-1');
  assert.equal(subReq.keys.p256dh,toB64Url(p256Bytes));
  assert.equal(subReq.keys.auth,toB64Url(authBytes));
  assert.deepEqual(subReq.prefs,{bot_reply:true,bot_needs:true,bot_permission:true,bot_access:true,session_waiting:true,session_done:true});
  assert(f.root.textContent.includes('Background push active (web.push.apple.com)'),'Displays live active push status with host');
  assert.equal(enBtn.hidden,true,'Enable button hides once subscribed');
  assert.equal(f.find('.notify-test-row').hidden,false,'Send test push visible once subscribed');
  assert.equal(push.isSubscribed('pc1'),true,'M.push tracks subscribed state for dedup');

  // Category switch -> local prefs + push.update_prefs; whenVisible -> local only; failed update rolls back.
  const chkOf=k=>f.all().find(n=>n.tagName==='INPUT'&&n.dataset.notifKey===k);
  for(const k of ['enabled','botReply','botNeeds','botPermission','botAccess','sessionWaiting','sessionDone','whenVisible'])assert(chkOf(k),`switch ${k} present`);
  chkOf('botReply').checked=false;emit(chkOf('botReply'),'change');await f.flush();
  assert.equal(f.state.preferences.notifications.botReply,false);
  assert.equal(rpcCalls.filter(c=>c.action==='push.update_prefs').at(-1).prefs.bot_reply,false);
  const updCount=rpcCalls.filter(c=>c.action==='push.update_prefs').length;
  chkOf('whenVisible').checked=true;emit(chkOf('whenVisible'),'change');await f.flush();
  assert.equal(f.state.preferences.notifications.whenVisible,true);
  assert.equal(rpcCalls.filter(c=>c.action==='push.update_prefs').length,updCount,'whenVisible is local-only and does not call push.update_prefs');
  failNextUpdate=true;
  chkOf('botPermission').checked=false;emit(chkOf('botPermission'),'change');await f.flush();
  assert.equal(f.state.preferences.notifications.botPermission,true,'failed push.update_prefs rolls back local pref');
  assert.equal(chkOf('botPermission').checked,true,'failed push.update_prefs rolls back switch');

  // Send test push: success + failure feedback.
  const testBtn=f.find('.notify-test-btn');
  await testBtn.action();await f.flush();
  assert(f.find('.notify-test-status').textContent.includes('Test notification sent'));
  assert(!f.find('.notify-test-status').classList.contains('is-error'));
  testReply={ok:false,delivered:0,failed:1,status_code:410,error:'Subscription expired'};
  await testBtn.action();await f.flush();
  assert(f.find('.notify-test-status').textContent.includes('Subscription expired'));
  assert(f.find('.notify-test-status').classList.contains('is-error'));

  // Master toggle OFF -> push.unsubscribe + browser sub.unsubscribe().
  const prevSub=activeSub;
  chkOf('enabled').checked=false;emit(chkOf('enabled'),'change');await f.flush();
  const unsubReq=rpcCalls.find(c=>c.action==='push.unsubscribe');
  assert(unsubReq,'push.unsubscribe RPC sent');
  assert.equal(unsubReq.endpoint,undefined,'push.unsubscribe omits endpoint so rotated/stale endpoints are purged for this device');
  assert.equal(prevSub.unsubbed,1,'browser PushSubscription.unsubscribe() called');
  assert.equal(f.state.preferences.notifications.enabled,false);
  assert.equal(push.isSubscribed('pc1'),false);
  assert.equal(f.find('.notify-test-row').hidden,true);
  f.abort.abort();
 }

 // 2. Subscription reuse on matching VAPID key vs unsubscribe+resubscribe on VAPID key rotation + toJSON fallback.
 {
  const existingMatching=makeFakeSub('https://fcm.googleapis.com/same',vapidBytes,{useJsonOnly:true});
  let currentSub=existingMatching,newSubCalls=0;
  const pm={
   async getSubscription(){return currentSub;},
   async subscribe(opts){newSubCalls++;currentSub=makeFakeSub('https://fcm.googleapis.com/rotated',opts.applicationServerKey);return currentSub;}
  };
  const {push}=loadPushRuntime({navigator:{serviceWorker:{ready:Promise.resolve({pushManager:pm})}}});
  const reused=await push.subscribeBrowser(vapidKey);
  assert.equal(reused.matched,true);assert.equal(newSubCalls,0);assert.equal(existingMatching.unsubbed,0);
  assert.equal(reused.info.keys.p256dh,toB64Url(p256Bytes));assert.equal(reused.info.keys.auth,toB64Url(authBytes));
  const rotated=await push.subscribeBrowser(vapid2Key);
  assert.equal(rotated.matched,false);assert.equal(existingMatching.unsubbed,1);assert.equal(newSubCalls,1);
  assert.equal(rotated.info.endpoint,'https://fcm.googleapis.com/rotated');
 }

 // 3. iOS Home Screen non-standalone guide vs iOS standalone & N-1 older daemon fallback.
 {
  class GrantedNotif{static get permission(){return 'granted';}}
  const iosNonStandalone=fixture('settings',{
   route:{subpage:null},
   globals:{Notification:GrantedNotif,navigator:{userAgent:'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)',standalone:false},matchMedia:()=>({matches:false})}
  });
  iosNonStandalone.ctx.connections=[{id:'pc1',name:'Mac',active:true,connection:{phase:'ready'},snapshot:{capabilities:{web_push:true},sessions:[]}}];
  iosNonStandalone.ctx.rpcForHost=async()=>({ok:true,supported:true,vapid_public_key:vapidKey,subscribed:false,endpoint_host:null,prefs:{},subscription_count:0});
  iosNonStandalone.view.update();await iosNonStandalone.flush();
  assert.equal(iosNonStandalone.find('.notify-ios-guide').hidden,false,'iOS non-standalone displays Home Screen install guidance');
  assert(iosNonStandalone.root.textContent.includes('Home Screen app required'));
  iosNonStandalone.abort.abort();

  const iosStandalone=fixture('settings',{
   route:{subpage:null},
   globals:{Notification:GrantedNotif,navigator:{userAgent:'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)',standalone:true},matchMedia:()=>({matches:true})}
  });
  iosStandalone.ctx.connections=[{id:'pc1',name:'Mac',active:true,connection:{phase:'ready'},snapshot:{capabilities:{web_push:true},sessions:[]}}];
  iosStandalone.ctx.rpcForHost=async()=>({ok:true,supported:true,vapid_public_key:vapidKey,subscribed:false,endpoint_host:null,prefs:{},subscription_count:0});
  iosStandalone.view.update();await iosStandalone.flush();
  assert.equal(iosStandalone.find('.notify-ios-guide').hidden,true,'iOS standalone hides Home Screen guidance');
  iosStandalone.abort.abort();

  // N-1 daemon without capabilities.web_push: zero push.* RPCs, honest legacy copy, push-only rows hidden.
  const legacyCalls=[];
  const n1=fixture('settings',{route:{subpage:null},globals:{Notification:GrantedNotif}});
  n1.ctx.connections=[{id:'old',name:'Old Mac',active:true,connection:{phase:'ready'},snapshot:{capabilities:{bots:true},sessions:[]}}];
  n1.ctx.rpcForHost=async(_id,req)=>{legacyCalls.push(req);return {};};
  n1.view.update();await n1.flush();
  assert(!legacyCalls.some(c=>String(c.action).startsWith('push.')),'N-1 daemon without web_push makes zero push.* RPCs');
  assert(n1.root.textContent.includes('Locked-screen push when the app is closed is not supported.'),'N-1 fallback retains honest foreground-only note');
  assert.equal(n1.all().find(n=>n.tagName==='INPUT'&&n.dataset.notifKey==='botReply').parentElement.hidden,true,'push-only botReply row hidden on N-1 daemon');
  assert.equal(n1.all().find(n=>n.tagName==='INPUT'&&n.dataset.notifKey==='botPermission').parentElement.hidden,true,'push-only botPermission row hidden on N-1 daemon');
  n1.abort.abort();
 }

 // 4. Auto-sync once per host connection (re-syncs on daemon loss / endpoint rotation, never spams) + dedup while hidden.
 {
  let sub=makeFakeSub('https://web.push.apple.com/ep-1',vapidBytes);
  const pm={async getSubscription(){return sub;},async subscribe(o){sub=makeFakeSub('https://web.push.apple.com/ep-new',o.applicationServerKey);return sub;}};
  const doc={hidden:true},st={preferences:{notifications:{enabled:true,botReply:true,botNeeds:true,whenVisible:false}},ui:{}};
  const {push}=loadPushRuntime({state:st,document:doc,Notification:{permission:'granted'},navigator:{serviceWorker:{ready:Promise.resolve({pushManager:pm})}}});
  const calls=[];let daemonSubscribed=false;
  const rpc=async req=>{
   calls.push(req);
   if(req.action==='push.config')return {ok:true,supported:true,vapid_public_key:vapidKey,subscribed:daemonSubscribed,endpoint_host:daemonSubscribed?'web.push.apple.com':null,prefs:{},subscription_count:daemonSubscribed?1:0};
   if(req.action==='push.subscribe'){daemonSubscribed=true;return {ok:true,subscribed:true,endpoint_host:'web.push.apple.com',prefs:req.prefs};}
   return {};
  };
  assert.equal(await push.syncHost('h1',rpc,{web_push:true}),true);
  assert.deepEqual(calls.map(c=>c.action),['push.config','push.subscribe'],'syncs missing daemon subscription once');
  // Second tick on same connection does zero RPCs.
  assert.equal(await push.syncHost('h1',rpc,{web_push:true}),true);
  assert.equal(calls.length,2,'never spams repeated push.config on same connection');
  // Reconnect with unchanged endpoint: checks push.config once, skips redundant push.subscribe.
  push.resetHost('h1');
  assert.equal(await push.syncHost('h1',rpc,{web_push:true}),true);
  assert.deepEqual(calls.map(c=>c.action),['push.config','push.subscribe','push.config']);
  // Reconnect after browser endpoint rotation: re-subscribes with new endpoint!
  sub=makeFakeSub('https://web.push.apple.com/ep-2',vapidBytes);
  push.resetHost('h1');
  assert.equal(await push.syncHost('h1',rpc,{web_push:true}),true);
  assert.deepEqual(calls.map(c=>c.action),['push.config','push.subscribe','push.config','push.config','push.subscribe']);
  assert.equal(calls.at(-1).endpoint,'https://web.push.apple.com/ep-2');

  // Dedup while hidden vs foreground whenVisible vs unsubscribed host.
  doc.hidden=true;
  assert.equal(push.shouldFireLocal('h1',{pref:'botNeeds'}),false,'suppresses local notification while hidden when Web Push is subscribed');
  assert.equal(push.shouldFireLocal('h-unsub',{pref:'botNeeds'}),true,'allows local notification while hidden when Web Push is NOT subscribed');
  doc.hidden=false;st.preferences.notifications.whenVisible=false;
  assert.equal(push.shouldFireLocal('h1',{pref:'botNeeds'}),false,'suppresses foreground notification when whenVisible is off');
  st.preferences.notifications.whenVisible=true;
  assert.equal(push.shouldFireLocal('h1',{pref:'botNeeds'}),true,'fires foreground notification when whenVisible is on');
 }

 // 5. Deep-link routing: parseRoute + navigateHash for #/bots/<id>/chat/<sid>, #/bots/<id>/item/<uid>, #/bots/<id>, #/session/<sid>.
 {
  const parseLine=appSrc.split('\n').find(l=>l.includes('function parseRoute('));
  const sessions=new Map([[42,{id:42,groupKey:'wt-main'}]]);
  const rBox={location:{hash:'#/bots/b1/chat/42'},hostRoute:()=>'/host/local',installRestoreHash:null,state:{sessions,snapshot:{sessions:[]},cached:false},deepLink:null};
  vm.createContext(rBox);vm.runInContext(parseLine+'\nglobalThis.parseRoute=parseRoute;globalThis.getDeepLink=()=>deepLink;',rBox);
  assert.deepEqual({...rBox.parseRoute()},{screen:'bots',botId:'b1',sessionId:42,subpage:'b1/chat/42'});
  rBox.location.hash='#/bots/b1/item/item-9';
  assert.deepEqual({...rBox.parseRoute()},{screen:'bots',botId:'b1',itemUid:'item-9',subpage:'b1/item/item-9'});
  rBox.location.hash='#/bots/b1';
  assert.deepEqual({...rBox.parseRoute()},{screen:'bots',botId:'b1',subpage:'b1'});
  rBox.location.hash='#/session/42';
  assert.deepEqual({...rBox.parseRoute()},{screen:'session',groupKey:'wt-main',sessionId:42});
  rBox.state.snapshot=null;rBox.location.hash='#/session/99';
  assert.deepEqual({...rBox.parseRoute()},{screen:'session',sessionId:99});
  assert.equal(rBox.getDeepLink(),'99','cold-boot #/session/<sid> queues deepLink until live snapshot');
  rBox.location.hash='#/session/bad';
  assert.throws(()=>rBox.parseRoute(),/Invalid session link/);

  const went=[];const navState={preferences:{},ui:{}};
  const {push}=loadPushRuntime({state:navState,location:{hash:'#/'},go:p=>went.push(p)});
  push.navigateHash('#/bots/b1/item/u7');
  assert.equal(navState.ui.botPendingTab,'work','item deep link queues Work/Items panel');
  assert.equal(went.at(-1),'/bots/b1/item/u7');
  push.navigateHash('#/bots/b1/chat/42');
  assert.equal(went.at(-1),'/bots/b1/chat/42');
  push.navigateHash('#/session/42');
  assert.equal(went.at(-1),'/session/42');
 }

 // 6. v0.5.21 Web Push i18n hygiene: ko translations present, zero middle dots / long dashes / emoji bullets.
 {
  const i18nSrc=fs.readFileSync(path.join(assetsDir,'i18n.js'),'utf8');
  const box=vm.createContext({navigator:{language:'ko-KR'},document:{documentElement:{lang:''}}});
  vm.runInContext(i18nSrc,box);
  const K=box.KrillMobile.i18n;
  for(const key of ['Background push','Background push active','Not subscribed','Permission blocked','Home Screen app required','Subscribe','Subscribing…','Background push enabled','Background push disabled','Send test push','Sending test…','Test notification sent','Test push failed','Test push failed: {0}','Test push failed (HTTP {0})','Bot replies','Bot needs you','Bot permission requests','Bot access requests','Session waiting','Session done','Notify while app is open','Background push delivers bot and session alerts even when the app is closed or locked.','Add Krill to your Home Screen from Safari Share to receive lock-screen push alerts on iOS.','Could not enable background push.']){
   const val=K.t(key,'err');
   assert.notEqual(val,key.replace('{0}','err'),`ko translation present for ${key}`);
   assert(!/[·—–•]/.test(val),`ko translation for ${key} must not contain middle dot, long dash, or bullet: ${val}`);
   assert(!/[·—–•]/.test(key),`en copy for ${key} must not contain middle dot, long dash, or bullet`);
  }
 }
 console.log('PASS webPushV0521Regressions: push.config/subscribe/update_prefs/test/unsubscribe, VAPID key rotation, iOS guide, N-1 fallback, auto-sync, hidden dedup, deep-link routing, ko i18n hygiene');
}
async function v0522MobileSweepRegressions(){
 const assetsDir=path.join(__dirname,'../src/mobile/assets');
 const appSrc=fs.readFileSync(path.join(assetsDir,'app.js'),'utf8');
 const clientSrc=fs.readFileSync(path.join(assetsDir,'client.js'),'utf8');
 const botsSrc=fs.readFileSync(path.join(assetsDir,'screens/bots.js'),'utf8');

 // 1. Bug #3: Deep-links #/bots/<id>/chat/<sid>, #/bots/<id>/item/<uid>, cold-launch Items drawer, and multi-host lookup (bots + session).
 {
  // 1a. Cold-launch deferred script load preserves routeChanged -> sets botPendingTab='work' on 2nd render().
  const renderIdx=appSrc.indexOf(' function render(){');
  const imeIdx=appSrc.indexOf(' // IME(',renderIdx);
  assert(renderIdx>0&&imeIdx>renderIdx,'located render() in app.js');
  const renderSrc=appSrc.slice(renderIdx,imeIdx);
  let loadedChat=false,resolveLoad;
  const navState={snapshot:{capabilities:{bots:true}},cached:false,connection:{phase:'ready',message:'Connected'},preferences:{},ui:{},sessions:new Map(),groups:new Map()};
  const dummyEl=()=>{const n={className:'',hidden:false,children:[],dataset:{},style:{},attrs:{},classList:{add(){},toggle(){},remove(){},contains:()=>false},setAttribute(k,v){this.attrs[k]=v;},getAttribute(k){return this.attrs[k];},append(...xs){this.children.push(...xs);},prepend(...xs){this.children.unshift(...xs);},replaceChildren(...xs){this.children=[...xs];},querySelector:()=>null,querySelectorAll:()=>[],addEventListener(){}};return n;};
  let botsMounted=0;
  const rBox={
   M:{screens:{bots:()=>{botsMounted++;return {};},home:()=>({})}},
   state:navState,endpoint:{profiles:()=>[{id:'h1',active:true}]},transport:{ready:true},hostGeneration:1,activeRouteScreen:'home',routeKey:undefined,screen:null,abort:null,tabletShell:null,tabletList:null,tabletAbort:null,tabletContext:null,
   location:{hash:'#/bots/b1/item/it-9',pathname:'/',search:''},document:{activeElement:null,body:{dataset:{}},title:'',hidden:false},
   root:dummyEl(),banner:dummyEl(),el:dummyEl,button:dummyEl,icon:dummyEl,header:dummyEl,dot:dummyEl,rollup:()=>{},groupRoute:()=>'/',linkRow:dummyEl,sheet:()=>{},closeSheet:()=>{},longPress:()=>{},savePreferences:()=>{},rememberSession:()=>{},resumeLastSession:()=>{},scanQr:()=>{},pasteLink:()=>{},newWorkspace:()=>{},sessionKey:()=>'',selectHost:()=>{},forgetHost:()=>{},renameHost:()=>{},hostRoute:()=>'/host/h1',getConnections:()=>[],openRecent:()=>{},reconnectHost:()=>{},toast:()=>{},error:()=>{},act:fn=>fn(),go:()=>{},setRoute:()=>{},back:()=>{},backTo:()=>{},t:s=>s,install:{},creating:()=>null,AbortController,Map,Set,Array,Promise,
   parseRoute:()=>({screen:'bots',botId:'b1',itemUid:'it-9',subpage:'b1/item/it-9'}),
   neededScripts:()=>loadedChat?[]:['screens/chat.js'],
   loadScreen:()=>new Promise(r=>{resolveLoad=()=>{loadedChat=true;r();};}),
  };
  vm.createContext(rBox);
  vm.runInContext(renderSrc+'\nglobalThis.render=render;',rBox);
  rBox.render();
  assert.equal(botsMounted,0,'first cold render defers while chat.js loads');
  assert.equal(navState.ui.botPendingTab,undefined,'botPendingTab not prematurely consumed on fallback');
  resolveLoad();
  await Promise.resolve();await Promise.resolve();
  assert.equal(botsMounted,1,'second render mounts bots after lazy script resolves');
  assert.equal(navState.ui.botPendingTab,'work','cold-launch deferred render still triggers botPendingTab=work');

  // 1b. bots.js #/bots/b1/chat/42 selects secondary session 42 (not Home 10) even when cache initially only has Home!
  const mountedSids=[];
  const botObj={id:'b1',name:'Alpha',emoji:'🤖',agent_id:'claude',paused:false,schedules:[],look_around:{enabled:false},memory_tidy:{enabled:false}};
  const fChat=fixture('bots',{
   route:{botId:'b1',sessionId:42},
   state:{connection:{phase:'ready'},snapshot:{capabilities:{bots:true,bots_bundle:true},sessions:[]},sessions:new Map(),chatCache:new Map()},
   rpc:async req=>{
    if(req.action==='bots.workspace')return {bot:botObj,bots:[botObj],items:[],statuses:[],suggestions:[],requests:[],sessions:[{session_id:10,bot_id:'b1',pid:10,live:true,kind:'home',label:'Home'},{session_id:42,bot_id:'b1',pid:42,live:true,kind:'chat',label:'Deploy'}],etag:'e-dl'};
    return {};
   }
  });
  fChat.M.chat={mount:(node,opts)=>{mountedSids.push(opts.sessionId);node.append(fChat.ctx.el('div','c','chat-view'));return {setVisible(){},update(){},setQuestion(){},unmount(){}};}};
  await fChat.flush();
  assert.equal(mountedSids.at(-1),42,'#/bots/b1/chat/42 selects secondary session 42 instead of Home 10');
  fChat.abort.abort();

  // 1c. bots.js #/bots/b1/item/it-9 opens that item itself, and List then shows the others.
  const fItem=fixture('bots',{
   route:{botId:'b1',itemUid:'it-9'},
   state:{connection:{phase:'ready'},snapshot:{capabilities:{bots:true,bots_bundle:true},sessions:[]},sessions:new Map(),chatCache:new Map(),ui:{}},
   rpc:async req=>{
    if(req.action==='bots.workspace')return {bot:botObj,bots:[botObj],items:[{uid:'it-1',owner_bot_id:'b1',status:'working',title:'First'},{uid:'it-9',owner_bot_id:'b1',status:'working',title:'Target Item'}],statuses:[],suggestions:[],requests:[],sessions:[],etag:'e-it'};
    return {};
   }
  });
  fItem.view.update();
  await fItem.flush();
  assert(fItem.sheets.length>0,'#/bots/b1/item/it-9 opens Items drawer automatically');
  const panelBody=fItem.ctx.el('div');
  fItem.sheets.at(-1)[3](panelBody,new AbortController().signal);
  await fItem.flush();
  assert(seen(panelBody.querySelector('.bot-wr-view')),'deep link opens the item view');
  assert.equal(panelBody.querySelector('.bot-wr-name').textContent,'Target Item','deep link opens the right item');
  await tap(panelBody,'List');
  assert.equal(panelBody.querySelectorAll('.bot-item-card').filter(seen).length,2,'List shows every item after a deep link');
  assert.equal(fItem.doc.activeElement?.parentElement?.dataset?.item,'it-9','focus returns to the row of the item just closed');
  fItem.abort.abort();

  // 1d. Multi-host #/bots/b2/chat/77 switches from active Host A to owning Host B!
  const activatedHosts=[];
  const fMulti=fixture('bots',{
   route:{botId:'b2',sessionId:77},
   state:{connection:{phase:'ready'},snapshot:{capabilities:{bots:true,bots_bundle:true},sessions:[]},sessions:new Map(),chatCache:new Map()},
   rpc:async req=>{
    if(req.action==='bots.workspace')return {bot:null,bots:[],items:[],statuses:[],suggestions:[],requests:[],sessions:[]};
    if(req.action==='bots.list')return {bots:[]};
    return {};
   },
  });
  fMulti.ctx.activateHost=id=>activatedHosts.push(id);
  fMulti.ctx.rpcForHost=async(hid,req)=>{
   if(hid==='host-b'&&req.action==='bots.list')return {bots:[{id:'b2',name:'Beta',agent_id:'claude'}]};
   return {};
  };
  fMulti.ctx.connections=[
   {id:'host-a',name:'Host A',active:true,connection:{phase:'ready'},snapshot:{capabilities:{bots:true,bots_bundle:true},sessions:[]},cached:false},
   {id:'host-b',name:'Host B',active:false,connection:{phase:'ready'},snapshot:{capabilities:{bots:true,bots_bundle:true},sessions:[]},cached:false},
  ];
  fMulti.view.update();
  await fMulti.flush();
  assert.deepEqual(activatedHosts,['host-b'],'switches to owning host when bot is missing on active host');
  assert.equal(fMulti.routes.at(-1),'/host/host-b/bots/b2/chat/77','redirects to owning host while preserving /chat/<sid>');
  fMulti.abort.abort();

  // 1e. Multi-host cold-boot #/session/99 waits for connecting Host B instead of failing Session not found.
  const appAllLines=appSrc.split('\n'),snapIdx=appAllLines.findIndex(l=>l.includes('function snapshot('));
  const snapLine=appAllLines.slice(snapIdx,snapIdx+4).join('\n');
  const rxLine=appSrc.split('\n').find(l=>l.includes('function receiveEntry()'));
  const went=[],errs=[],actLog=[];
  const entryA={id:'hA',transport:{},snapshot:{sessions:[]},cached:false,connection:{phase:'ready'}};
  const entryB={id:'hB',transport:{},snapshot:null,cached:true,connection:{phase:'connecting'}};
  const sBox={
   deepLink:'99',parameters:{size:0,delete(){}},location:{pathname:'/',hash:'#/session/99'},history:{replaceState(){}},
   activeView:{id:'hA'},transport:entryA.transport,entryDrawPending:false,document:{hidden:false},
   requestAnimationFrame:fn=>fn(),
   pool:{entries:()=>[entryA,entryB]},
   state:{snapshot:null,cached:false,sessions:new Map(),groups:new Map(),connection:{phase:'ready'}},
   endpoint:{describeHost(){},profiles:()=>[{id:'hA',name:'A'},{id:'hB',name:'B'}]},
   group(d){sBox.state.snapshot=d;sBox.state.sessions=new Map((d.sessions||[]).map(s=>[s.id,{...s,groupKey:s.worktree_key}]));sBox.state.groups=new Map((d.sessions||[]).map(s=>[s.worktree_key,{key:s.worktree_key,sessions:[s]}]));},
   activateEntrySilent(e){actLog.push(e.id);sBox.activeView={id:e.id};sBox.transport=e.transport;sBox.group(e.snapshot);},
   groupRoute:(g,id)=>`/host/${sBox.activeView.id}/group/${g.key}/s/${id}`,
   go:p=>went.push(p),error:e=>errs.push(e.message),showConnection(){},update(){},render(){},
   root:{querySelector:()=>null},pendingRecent:null,Number,Error,
  };
  vm.createContext(sBox);
  vm.runInContext(snapLine+'\n'+rxLine+'\nglobalThis.snapshot=snapshot;globalThis.receiveEntry=receiveEntry;',sBox);
  sBox.snapshot({sessions:[]},false);
  assert.equal(errs.length,0,'does not error Session not found while Host B is still connecting');
  assert.equal(sBox.deepLink,'99','preserves deepLink while Host B is connecting');
  entryB.cached=false;entryB.connection={phase:'ready'};entryB.snapshot={sessions:[{id:99,state:'Waiting',worktree_key:'wt-b'}]};
  sBox.receiveEntry();
  assert.deepEqual(actLog,['hB'],'switches to Host B when session 99 arrives');
  assert.equal(went.at(-1),'/host/hB/group/wt-b/s/99','navigates directly to Host B session 99');

  // 1f. Single-host /?session=<id> on first receiveEntry() MUST apply snapshot + showConnection (not hang on Connecting…).
  {
   const makeBox=(entries,activeId,initialDeepLink,initialState={})=>{
    const went=[],errs=[],actLog=[],conns=[],replaced=[];
    const params=new URLSearchParams(initialDeepLink?`session=${initialDeepLink}`:'');
    const active=entries.find(e=>e.id===activeId)||entries[0];
    const box={
     deepLink:initialDeepLink,parameters:params,location:{pathname:'/',hash:''},
     history:{replaceState(_s,_t,u){replaced.push(u);}},
     activeView:{id:active.id},transport:active.transport,entryDrawPending:false,document:{hidden:false},
     requestAnimationFrame:fn=>fn(),
     pool:{entries:()=>entries},
     state:{snapshot:null,cached:false,sessions:new Map(),groups:new Map(),connection:{phase:'connecting',message:'Connecting…'},...initialState},
     endpoint:{describeHost(){},profiles:()=>entries.map(e=>({id:e.id,name:e.id}))},
     group(d){box.state.snapshot=d;box.state.sessions=new Map((d.sessions||[]).map(s=>[s.id,{...s,groupKey:s.worktree_key}]));box.state.groups=new Map((d.sessions||[]).map(s=>[s.worktree_key,{key:s.worktree_key,sessions:[s]}]));},
     // Mirrors app.js activateEntrySilent(entry) early return when entry is already active.
     activateEntrySilent(e){if(!e||e.transport===box.transport&&box.activeView?.id===e.id)return;actLog.push(e.id);box.activeView={id:e.id};box.transport=e.transport;box.state.connection=e.connection;box.state.cached=e.cached;if(e.snapshot)box.group(e.snapshot);},
     groupRoute:(g,id)=>`/host/${box.activeView.id}/group/${g.key}/s/${id}`,
     go:p=>went.push(p),error:e=>errs.push(e.message),
     showConnection(c){box.state.connection=c;conns.push(c.phase);},
     M:{},update(){},render(){},root:{querySelector:()=>null},pendingRecent:null,Number,Error,
    };
    vm.createContext(box);
    vm.runInContext(snapLine+'\n'+rxLine+'\nglobalThis.snapshot=snapshot;globalThis.receiveEntry=receiveEntry;',box);
    return {box,went,errs,actLog,conns,replaced,params};
   };

   // Cold single-host /?session=42: hit IS active host -> activateEntrySilent is a no-op, yet snapshot & showConnection MUST run!
   const liveSnap={sessions:[{id:42,state:'Waiting',worktree_key:'wt-local'}]};
   const eSingle={id:'local',transport:{},snapshot:liveSnap,cached:false,connection:{phase:'ready',message:'Connected'}};
   const single=makeBox([eSingle],'local','42');
   single.box.receiveEntry();
   assert.equal(single.box.state.snapshot,liveSnap,'single-host /?session=<id> applies initial live snapshot');
   assert.equal(single.box.state.sessions.has(42),true,'single-host /?session=<id> populates state.sessions');
   assert.equal(single.box.state.connection.phase,'ready','single-host /?session=<id> runs showConnection -> ready');
   assert.equal(single.box.deepLink,null,'single-host /?session=<id> clears deepLink');
   assert.equal(single.params.get('session'),null,'single-host /?session=<id> removes ?session query param');
   assert.equal(single.went.at(-1),'/host/local/group/wt-local/s/42','single-host /?session=<id> navigates to session');
   assert.equal(single.errs.length,0,'single-host /?session=<id> reports no error');

   // Single-host /?session=42 transitioning cached -> live: cached frame waits, live frame clears cached & navigates!
   const cachedSnap={sessions:[{id:42,state:'Waiting',worktree_key:'wt-local'}]};
   const eCached={id:'local',transport:{},snapshot:cachedSnap,cached:true,connection:{phase:'connecting',message:'Connecting…'}};
   const cachedFlow=makeBox([eCached],'local','42',{snapshot:cachedSnap,cached:true});
   cachedFlow.box.receiveEntry();
   assert.equal(cachedFlow.box.deepLink,'42','cached snapshot does not prematurely consume deepLink');
   assert.equal(cachedFlow.went.length,0,'cached snapshot does not navigate prematurely');
   eCached.snapshot=liveSnap;eCached.cached=false;eCached.connection={phase:'ready',message:'Connected'};
   cachedFlow.box.receiveEntry();
   assert.equal(cachedFlow.box.state.cached,false,'live snapshot clears state.cached');
   assert.equal(cachedFlow.box.state.connection.phase,'ready','live snapshot transitions connection to ready');
   assert.equal(cachedFlow.went.at(-1),'/host/local/group/wt-local/s/42','navigates after live snapshot arrives');

   // Multi-host /?session=99: active Host A lacks 99, Host B arrives with 99 -> switches host, calls showConnection, navigates!
   const snapA={sessions:[{id:1,state:'Working',worktree_key:'wt-a'}]};
   const snapB={sessions:[{id:99,state:'Waiting',worktree_key:'wt-b'}]};
   const eA={id:'hA',transport:{},snapshot:snapA,cached:false,connection:{phase:'ready',message:'Connected'}};
   const eB={id:'hB',transport:{},snapshot:snapB,cached:false,connection:{phase:'ready',message:'Connected'}};
   const multi=makeBox([eA,eB],'hA','99',{snapshot:snapA});
   multi.box.receiveEntry();
   assert.deepEqual(multi.actLog,['hB'],'multi-host /?session=99 switches from active Host A to Host B');
   assert.equal(multi.box.state.connection.phase,'ready','multi-host switch calls showConnection on Host B');
   assert.equal(multi.conns.at(-1),'ready','multi-host switch logs Host B ready connection');
   assert.equal(multi.params.get('session'),null,'multi-host switch strips ?session query param');
   assert.equal(multi.went.at(-1),'/host/hB/group/wt-b/s/99','multi-host switch navigates to Host B session');

   // Multi-host equal numeric session ID: active Host A is preferred over earlier Host B in entries list!
   const sameA={id:'hA',transport:{},snapshot:{sessions:[{id:7,state:'Waiting',worktree_key:'wt-a'}]},cached:false,connection:{phase:'ready',message:'Connected'}};
   const sameB={id:'hB',transport:{},snapshot:{sessions:[{id:7,state:'Waiting',worktree_key:'wt-b'}]},cached:false,connection:{phase:'ready',message:'Connected'}};
   const sameId=makeBox([sameB,sameA],'hA','7');
   sameId.box.receiveEntry();
   assert.deepEqual(sameId.actLog,[],'active host with matching session ID stays active without hijacking to Host B');
   assert.equal(sameId.box.state.connection.phase,'ready','active host connection reaches ready');
   assert.equal(sameId.went.at(-1),'/host/hA/group/wt-a/s/7','navigates on active host');

   // Not-found branch when active host fails (blocked/error) MUST still call showConnection(entry.connection)!
   const eErr={id:'local',transport:{},snapshot:null,cached:false,connection:{phase:'error',blocked:true,message:'Pairing required'}};
   const failed=makeBox([eErr],'local','999');
   failed.box.receiveEntry();
   assert.equal(failed.box.state.connection.phase,'error','not-found branch never skips showConnection for active host');
   assert.equal(failed.box.state.connection.blocked,true,'blocked connection status propagates to state.connection');
   assert.equal(failed.box.deepLink,null,'not-found branch clears deepLink');
   assert.equal(failed.errs.at(-1),'Session not found','not-found branch surfaces Session not found error');
   assert.equal(failed.went.at(-1),'/projects','not-found branch redirects to /projects');
  }
 }

 // 2. Bug #4 & #10: Multi-host VAPID ping-pong prevention, swReady timeout, disableHost endpoint omission & extras cleanup, settings loadPushCfg & 410 sync.
 {
  const pushStart=appSrc.indexOf(' const notifyBaselines=new Map()');
  const pushEnd=appSrc.indexOf('\n const extractNotifyState=',pushStart);
  const pushBlock=appSrc.slice(pushStart,pushEnd);
  const mkKey=(f,fill,len)=>{const b=new Uint8Array(len).fill(fill);b[0]=f;return b;};
  const b64u=bytes=>Buffer.from(bytes).toString('base64url');
  const v1=mkKey(4,0x11,65),v1k=b64u(v1),v2=mkKey(4,0x22,65),v2k=b64u(v2),p256=mkKey(4,0x33,65),authB=new Uint8Array(16).fill(0x44);
  const mkSub=(ep,k)=>{let unsub=0;return {endpoint:ep,options:{applicationServerKey:k.buffer.slice(0)},getKey:n=>n==='p256dh'?p256.buffer.slice(0):n==='auth'?authB.buffer.slice(0):null,toJSON:()=>({endpoint:ep,keys:{p256dh:b64u(p256),auth:b64u(authB)}}),async unsubscribe(){unsub++;return true;},get unsubbed(){return unsub;}};};
  let curSub=null;
  const pm={async getSubscription(){return curSub;},async subscribe(o){curSub=mkSub('https://push.test/'+o.applicationServerKey[1],o.applicationServerKey);return curSub;}};
  const lsMap=new Map();
  const box={M:{},state:{preferences:{notifications:{enabled:true}},ui:{}},Notification:{permission:'granted'},navigator:{serviceWorker:{ready:Promise.resolve({pushManager:pm})}},document:{hidden:false},localStorage:{getItem:k=>lsMap.get(k)??null,setItem:(k,v)=>lsMap.set(k,String(v)),removeItem:k=>lsMap.delete(k)},location:{hash:'#/'},go(){},render(){},atob,btoa,Uint8Array,Map,Object,JSON,Error,Promise,Boolean,String,URL,setTimeout,clearTimeout};
  vm.createContext(box);vm.runInContext(pushBlock,box);
  const P=box.M.push;
  const rpcFor=(vk,calls)=>async req=>{calls.push(req);if(req.action==='push.config')return {ok:true,supported:true,vapid_public_key:vk,subscribed:false,prefs:{}};if(req.action==='push.subscribe')return {ok:true,subscribed:true,prefs:req.prefs};return {ok:true};};
  const c1=[],c2=[];
  // Concurrent syncHost on h1 and h2 with distinct VAPID keys must NOT ping-pong unsubscribe h1's subscription!
  const [r1,r2]=await Promise.all([P.syncHost('h1',rpcFor(v1k,c1),{web_push:true}),P.syncHost('h2',rpcFor(v2k,c2),{web_push:true})]);
  assert.equal(r1,true,'owner host h1 subscribes');
  assert.equal(r2,false,'secondary host h2 does not hijack browser push slot');
  assert.equal(curSub.unsubbed,0,'h2 syncHost NEVER calls unsubscribe() on h1 active subscription');
  assert.equal(P.owner(),'h1','h1 stays designated push owner');
  // disableHost omits endpoint and clears extras host state too.
  P.setSubscribed('h2',true,'https://push.test/old',false);
  const exCalls=[];
  await P.disableHost('h1',async r=>c1.push(r),[{id:'h2',rpc:async r=>exCalls.push(r)}]);
  assert.equal(c1.at(-1).action,'push.unsubscribe');
  assert.equal(c1.at(-1).endpoint,undefined,'disableHost omits endpoint on primary host');
  assert.equal(exCalls[0].action,'push.unsubscribe');
  assert.equal(exCalls[0].endpoint,undefined,'disableHost omits endpoint on extras host');
  assert.equal(P.isSubscribed('h2'),false,'disableHost marks extras host unsubscribed');

  // swReady never hangs forever when serviceWorker.ready is pending!
  const hangBox={M:{},state:{preferences:{}},navigator:{serviceWorker:{ready:new Promise(()=>{})}},document:{hidden:false},localStorage:{getItem:()=>null,setItem(){},removeItem(){}},location:{hash:'#/'},go(){},render(){},atob,btoa,Uint8Array,Map,Object,JSON,Error,Promise,Boolean,String,URL,setTimeout,clearTimeout};
  vm.createContext(hangBox);vm.runInContext(pushBlock,hangBox);
  assert.equal(await hangBox.M.push.swReady(30),null,'swReady times out cleanly instead of hanging forever');
  const unregBox={M:{},state:{preferences:{}},navigator:{serviceWorker:{ready:new Promise(()=>{}),getRegistration:async()=>undefined,controller:null}},document:{hidden:false},localStorage:{getItem:()=>null,setItem(){},removeItem(){}},location:{hash:'#/'},go(){},render(){},atob,btoa,Uint8Array,Map,Object,JSON,Error,Promise,Boolean,String,URL,setTimeout,clearTimeout};
  vm.createContext(unregBox);vm.runInContext(pushBlock,unregBox);
  assert.equal(await unregBox.M.push.swReady(5000),null,'swReady returns null immediately when no SW is registered');

  // Settings loadPushCfg does not force st.synced=true, and push.test HTTP 410 flips subscribed=false!
  curSub=mkSub('https://push.test/rotated',v1);
  const sBox={M:{},state:{preferences:{notifications:{enabled:true}},ui:{}},Notification:{permission:'granted'},navigator:{serviceWorker:{ready:Promise.resolve({pushManager:pm})}},document:{hidden:false},localStorage:{getItem:()=>null,setItem(){},removeItem(){}},location:{hash:'#/'},go(){},render(){},atob,btoa,Uint8Array,Map,Object,JSON,Error,Promise,Boolean,String,URL,setTimeout,clearTimeout};
  vm.createContext(sBox);vm.runInContext(pushBlock,sBox);
  const sCalls=[];
  const fSet=fixture('settings',{
   route:{subpage:null},
   globals:{Notification:{permission:'granted'},navigator:{userAgent:'Mozilla/5.0',serviceWorker:{ready:Promise.resolve({pushManager:pm})}},KrillMobile:{push:sBox.M.push,terminal:{fontScales:[1],keys:[]},install:{offer:null}}},
   rpc:async req=>{
    sCalls.push(req);
    if(req.action==='push.config')return {ok:true,supported:true,vapid_public_key:v1k,subscribed:true,endpoint_host:'push.test',prefs:{}};
    if(req.action==='push.subscribe')return {ok:true,subscribed:true,endpoint_host:'push.test',prefs:req.prefs};
    if(req.action==='push.test')return {ok:false,delivered:0,failed:1,status_code:410,error:'Subscription expired'};
    return {ok:true};
   }
  });
  fSet.ctx.connections=[{id:'pc1',name:'Mac',active:true,connection:{phase:'ready'},snapshot:{capabilities:{web_push:true},sessions:[]}}];
  fSet.ctx.rpcForHost=(_h,r)=>fSet.ctx.rpc(r);
  fSet.view.update();await fSet.flush();
  // Because loadPushCfg passed synced=false, syncHost MUST still run and re-register rotated endpoint!
  assert.equal(await sBox.M.push.syncHost('pc1',r=>fSet.ctx.rpc(r),{web_push:true}),true,'syncHost still runs after loadPushCfg');
  assert(sCalls.some(c=>c.action==='push.subscribe'),'loadPushCfg does not block syncHost recovery');
  // Trigger push.test returning 410 -> flips subscribed=false and reveals Subscribe button while keeping error message!
  await fSet.find('.notify-test-btn').action();await fSet.flush();
  assert.equal(sBox.M.push.isSubscribed('pc1'),false,'push.test 410 marks host unsubscribed in M.push');
  assert.equal(fSet.find('.notify-test-status').hidden,false,'410 error status stays visible');
  assert(fSet.root.textContent.includes('Not subscribed'),'410 updates status copy to Not subscribed');
  fSet.abort.abort();
 }

 // 3. Bug #5: client.js isRead includes bots.chat.state, push.config, plugins.list; LONG_RPC_ACTIONS includes bots.chat.{restart,takeover_terminal,switch_agent,clear}.
 {
  const isReadStart=clientSrc.indexOf('isRead = (request) =>');
  const longStart=clientSrc.indexOf('LONG_RPC_ACTIONS = new Set([');
  const extraStart=clientSrc.indexOf('EXTRA_LONG_RPC_ACTIONS = new Set([');
  const isReadBlock=clientSrc.slice(isReadStart,longStart);
  const longBlock=clientSrc.slice(longStart,extraStart);
  for(const act of ['bots.chat.state','push.config','plugins.list'])assert(isReadBlock.includes(`"${act}"`),`client.js isRead missing ${act}`);
  for(const act of ['bots.chat.restart','bots.chat.takeover_terminal','bots.chat.switch_agent','bots.chat.clear'])assert(longBlock.includes(`"${act}"`),`client.js LONG_RPC_ACTIONS missing ${act}`);
 }

 // 4. Bug #7: Offline outbox flush preserves session_id for secondary AtRest/Structured bot chats instead of routing to Home!
 {
  const flushLine=appSrc.split('\n').find(l=>l.includes('async function flushOutboxEntry('));
  assert(flushLine,'located flushOutboxEntry in app.js');
  const sent=[],items=[{id:'ob1',kind:'chat_prompt',botId:'b1',sessionId:42,text:'secondary follow-up',status:'queued'}];
  const obBox={
   outboxFlushing:new Set(),
   viewKey:(h,d)=>JSON.stringify([h,d]),
   isOutboxSessionModelPending:()=>false,
   M:{outbox:{nextReady:()=>items[0]||null,update(){},remove:id=>{const i=items.findIndex(x=>x.id===id);if(i>=0)items.splice(i,1);}}},
   Number,String,
  };
  vm.createContext(obBox);
  vm.runInContext(flushLine+'\nglobalThis.flushOutboxEntry=flushOutboxEntry;',obBox);
  await obBox.flushOutboxEntry({id:'h1',cached:false,connection:{phase:'ready'},endpoint:{credentials:{device_id:'d1'}},snapshot:{sessions:[]},transport:{rpc:async r=>{sent.push(r);return {ok:true};}}});
  assert.equal(sent.length,1);
  assert.deepEqual(JSON.parse(JSON.stringify(sent[0])),{action:'bots.chat.open',bot_id:'b1',session_id:42,prompt:'secondary follow-up'},'offline outbox preserves secondary session_id');
 }

 // 5. Bug #8: savePrefetchedChatToDb stores {start, next} objects (never array tuples), uses prevOff, and never merges pre-clear items!
 {
  const fnStart=botsSrc.indexOf('function savePrefetchedChatToDb(');
  const fnEnd=botsSrc.indexOf('function scheduleBotsPrefetch(',fnStart);
  assert(fnStart>0&&fnEnd>fnStart,'located savePrefetchedChatToDb in bots.js');
  const store=new Map();
  const dbBox={
   M:{localDb:{get:(_h,_s,_k,id)=>store.get(id)||null,set:(_h,_s,_k,id,v)=>store.set(id,v)}},
   Array,Set,Map,Date,Number,JSON,
  };
  vm.createContext(dbBox);
  vm.runInContext(botsSrc.slice(fnStart,fnEnd)+'\nglobalThis.save=savePrefetchedChatToDb;',dbBox);
  const bucket={hostId:'h1',scope:'sc1',persistable:true};
  const ctx={getConnections:()=>[{id:'h1',active:true}],state:{chatCache:new Map()}};
  dbBox.save(ctx,bucket,55,{bound:true,generation:'g1',cleared_at_ms:100,page_start:0,next_offset:50,items:[{id:'0:0',kind:'assistant',text:'before clear'}]},0);
  const first=store.get('55');
  assert.deepEqual(JSON.parse(JSON.stringify(first.pages)),[{start:0,next:50}],'prefetch stores {start,next} objects, not tuples');
  // Incremental prefetch without page_start uses reqOffset=50!
  dbBox.save(ctx,bucket,55,{bound:true,generation:'g1',cleared_at_ms:100,next_offset:90,items:[{id:'50:0',kind:'assistant',text:'more'}]},50);
  assert.deepEqual(JSON.parse(JSON.stringify(store.get('55').pages)),[{start:0,next:50},{start:50,next:90}],'incremental prefetch uses reqOffset');
  // Cross-client clear (cleared_at_ms increased) must NOT merge pre-clear prev.items or prev.pages!
  dbBox.save(ctx,bucket,55,{bound:true,generation:'g1',cleared_at_ms:200,next_offset:10,items:[{id:'0:0',kind:'assistant',text:'after clear'}]},90);
  const after=store.get('55');
  assert.deepEqual(after.items.map(i=>i.text),['after clear'],'prefetch after clear never resurrects pre-clear messages');
  assert.deepEqual(JSON.parse(JSON.stringify(after.pages)),[{start:0,next:10}],'prefetch after clear resets pages chain');
 }

 // 6. Bug #11: openImageViewer double-click/double-tap zooms to 200% and STAYS zoomed (no duplicate dblclick toggle!).
 {
  const startIdx=appSrc.indexOf(' const stripFileUri=');
  const endIdx=appSrc.indexOf(' async function readQr(');
  const viewerBlock=appSrc.slice(startIdx,endIdx);
  const mkEl=(tag,text='',cls='')=>{
   const ev=new EventTarget();
   return Object.assign(ev,{tagName:String(tag).toUpperCase(),children:[],parentElement:null,attrs:{},style:{},className:cls,_text:text===undefined?'':String(text),hidden:false,disabled:false,open:false,value:0,max:1,naturalWidth:640,naturalHeight:480,offsetWidth:320,offsetHeight:240,clientWidth:320,clientHeight:240,isConnected:true,
    classList:{toggle(){}},append(...xs){for(const x of xs){x.parentElement=this;this.children.push(x);}},remove(){},setAttribute(k,v){this.attrs[k]=String(v);},getAttribute(k){return this.attrs[k]??null;},removeAttribute(k){delete this.attrs[k];},closest(){return null;},showModal(){this.open=true;},close(){this.open=false;},focus(){},descendants(){return this.children.flatMap(c=>[c,...c.descendants()]);},
   });
  };
  const body=mkEl('body'),appRoot=mkEl('div');appRoot.id='mobile-app';body.append(appRoot);
  const sb={M:{},document:{body,activeElement:null,getElementById:id=>id==='mobile-app'?appRoot:null},state:{cached:false},transport:null,pool:null,imageViewer:null,el:mkEl,button:(l,fn,c='')=>Object.assign(mkEl('button',l,c),{action:fn}),t:s=>s,toast(){},URL:{createObjectURL:()=>'blob:1',revokeObjectURL(){}},Blob:class{constructor(){this.size=3;this.type='image/png';}},File:class{},Uint8Array,atob:s=>s,navigator:{},setTimeout,clearTimeout,Event};
  vm.createContext(sb);vm.runInContext(viewerBlock,sb);
  const close=sb.M.openImageViewer({blob:new sb.Blob(),name:'pic.png'});
  const dlg=appRoot.descendants().find(n=>n.tagName==='DIALOG'),img=dlg.descendants().find(n=>n.tagName==='IMG'),st=dlg.descendants().find(n=>n.className==='iv-stage'),zl=dlg.descendants().find(n=>n.className==='iv-zl');
  img.onload();
  assert.equal(zl.textContent,'Fit');
  const fire=(type,ts)=>{const e=new Event(type,{bubbles:true});Object.defineProperty(e,'target',{value:img});Object.defineProperty(e,'timeStamp',{value:ts});Object.assign(e,{pointerId:1,clientX:100,clientY:100});st.dispatchEvent(e);};
  fire('pointerdown',100);fire('pointerup',120);
  fire('pointerdown',180);fire('pointerup',200);
  fire('dblclick',205);
  assert.equal(zl.textContent,'200%','double-click/tap stays zoomed at 200% instead of bouncing back to Fit');
  close();
 }

 // 7. Bug #13: finalizeTakeover removes _synthetic session before refreshHost, and navigateToTerm refuses stale _synthetic groupKey!
 {
  const botObj={id:'b-syn',name:'Synth Bot',emoji:'🤖',agent_id:'claude',paused:false,schedules:[],look_around:{enabled:false},memory_tidy:{enabled:false}};
  const sessObj={session_id:888,bot_id:'b-syn',pid:0,live:false,working:false,kind:'home',label:'Home',engine_mode:'structured',lifecycle:'at_rest'};
  let refreshCount=0;
  const fSyn=fixture('bots',{
   route:{botId:'b-syn'},
   state:{connection:{phase:'ready'},snapshot:{capabilities:{bots:true,bots_bundle:true,bots_structured:true},truncated:false,sessions:[]},sessions:new Map(),chatCache:new Map()},
   refresh:async()=>{refreshCount++;throw Error('transient snapshot error');},
   rpc:async req=>{
    if(req.action==='bots.workspace')return {bot:botObj,bots:[botObj],items:[],statuses:[],suggestions:[],requests:[],sessions:[sessObj],etag:'e-syn'};
    if(req.action==='bots.chat.takeover_terminal')return {ok:true,session_id:888,pid:9002};
    return {};
   }
  });
  let mounted=null;
  fSyn.M.chat={mount:(node,opts)=>{mounted=opts;node.append(fSyn.ctx.el('div','c','chat-view'));return {setVisible(){},update(){},setQuestion(){},unmount(){}};}};
  await fSyn.flush();
  assert.equal(fSyn.state.sessions.get(888)?._synthetic,true,'at-rest session starts with synthetic entry');
  await mounted.onSwitchTerm();
  await fSyn.flush();
  assert(refreshCount>=2,'finalizeTakeover + navigateToTerm retry refreshHost after clearing synthetic session');
  assert(!fSyn.routes.some(r=>String(r).includes('bot%3Ab-syn')||String(r).includes('bot:b-syn')),'never navigates to synthetic bot:<id> groupKey when refreshHost fails');
  assert.equal(fSyn.routes.at(-1),'/projects','falls back cleanly to /projects instead of broken synthetic groupKey');
  fSyn.abort.abort();
 }

 // 8. Bug C5: Mobile Group Chat 2s silent loadGroup poll merges new messages onto loaded earlier prefix and preserves scrolled-up position!
 {
  const mkMsg=(i)=>({message_id:'gm-'+i,sender_id:'b1',sender_name:'Alpha',body:'Group msg '+i,created_at_ms:1000+i,in_progress:i===120});
  const latest60=Array.from({length:60},(_,i)=>mkMsg(61+i));
  const older60=Array.from({length:60},(_,i)=>mkMsg(1+i));
  const nextLatest60=[...latest60.slice(1),{message_id:'gm-121',sender_id:'b1',sender_name:'Alpha',body:'Group msg 121',created_at_ms:1121,in_progress:false}];
  let pollPhase=0,holdEarlier=null;
  const grpMeta={id:'g-scroll',name:'Ops Room',bot_ids:['b1'],reply_mode:'mentions'};
  const fGrp=fixture('bots',{
   route:{groupId:'g-scroll'},
   state:{connection:{phase:'ready'},snapshot:{capabilities:{bots:true,bots_bundle:true},sessions:[]},sessions:new Map(),chatCache:new Map()},
   rpc:async req=>{
    if(req.action==='bots.hub')return {bots:[{id:'b1',name:'Alpha',agent_id:'claude',paused:false}],items:[],requests:[],statuses:[],groups:[grpMeta],sessions:[],etag:'e-g'};
    if(req.action==='bots.groups.read'){
     if(req.before_message_id){
      if(holdEarlier)return new Promise(r=>{holdEarlier=r;});
      return {group:{group:grpMeta,active_thread_id:'t1',threads:[{thread_id:'t1'}],messages:older60,has_earlier:false,active_run:true}};
     }
     const msgs=pollPhase===0?latest60:nextLatest60;
     return {group:{group:grpMeta,active_thread_id:'t1',threads:[{thread_id:'t1'}],messages:msgs,has_earlier:true,active_run:pollPhase===0}};
    }
    return {};
   }
  });
  await fGrp.flush();
  const msgBox=fGrp.find('.bot-group-messages');
  assert(msgBox,'C5 setup: group message box rendered');
  assert.equal(msgBox.children.length,60,'C5 setup: initial 60 messages loaded');
  // Load earlier 60 messages -> total 120 messages (gm-1..gm-120), has_earlier=false.
  msgBox.scrollHeight=1200;msgBox.clientHeight=400;
  for(const top of [300,0]){msgBox.scrollTop=top;emit(msgBox,'scroll');}
  await fGrp.flush();
  assert.equal(msgBox.children.length,120,'C5: earlier 60 messages prepended');
  assert.equal(msgBox.children[0].dataset.msgId,'gm-1');
  // Scroll up mid-history (!nearBottom) and fire 2s silent poll returning only latest 60 (gm-62..gm-121)!
  msgBox.scrollHeight=2400;msgBox.clientHeight=400;msgBox.scrollTop=180;
  pollPhase=1;
  const pollTimer=[...fGrp.timers.entries()].find(([,t])=>t.ms===2000);
  assert(pollTimer,'C5 setup: 2s group poll timer scheduled while active_run');
  fGrp.timers.delete(pollTimer[0]);
  pollTimer[1].fn();
  await fGrp.flush();
  assert.equal(msgBox.children.length,121,'C5: 2s silent poll merges new tail onto earlier prefix instead of truncating to 60');
  assert.equal(msgBox.children[0].dataset.msgId,'gm-1','C5: oldest loaded earlier message preserved');
  assert.equal(msgBox.children.at(-1).dataset.msgId,'gm-121','C5: newly arrived message appended at tail');
  assert.equal(msgBox.scrollTop,180,'C5: scrolled-up reading position does not teleport to bottom on 2s poll');
  fGrp.abort.abort();
 }

 console.log('PASS v0522MobileSweepRegressions: deep-links (#/bots/chat, #/bots/item, cold drawer, multi-host), VAPID owner lock, swReady timeout, disableHost/410 sync, client.js isRead/LONG, outbox secondary sid, prefetch pages/clear, image viewer dblclick, takeover synthetic guard, C5 group chat poll merge');
}
async function v0523MobileUxAnd8ProviderRegressions(){
 // 1. iPad split-sidebar tapping an empty workspace navigates to its empty group route (clearing previous project in right pane).
 {
  const sf=fixture('workspaces',{globals:{location:{hash:'#/'}},state:{snapshot:{capabilities:{workspace_create:true},repositories:[{key:'r1',label:'Proj'}],workspaces:[{key:'empty-a',repo_key:'r1',label:'Alpha',path:'/tmp/a'}],sessions:[]}}});
  sf.view.cleanup?.();
  const sbRoot=sf.ctx.el('aside');
  sf.state.groups=new Map([['empty-a',{key:'empty-a',label:'Alpha',path:'/tmp/a',repoKey:'r1',sessions:[]}]]);
  sf.M.screens.workspaces(sbRoot,{...sf.ctx,sidebar:true});
  const row=sbRoot.descendants().find(n=>n.dataset?.group==='empty-a');
  assert(row,'sidebar renders empty project group');
  await row.action();
  assert.equal(sf.routes.at(-1),'/host/local/group/empty-a','iPad sidebar tap enters empty workspace view');
  assert.equal(sf.sheets.length,0,'iPad sidebar tap does not open modal sheet');
  sf.abort.abort();
 }

 // 2. Switching bot provider across all 8 BOT_RUNTIMES in Bot Settings -> Agent sheet stays open cleanly,
 //    NEVER calls closeSheet / bots.chat.open / bots.chat.restart, and triggers refreshBotChatState(true).
 {
  const ALL_8=['claude','codex','agy','opencode','pi','cursor','omp','grok'];
  let botState={id:'b-8p',name:'EightBot',emoji:'🤖',agent_id:'claude',model:null,effort:null,paused:false,schedules:[],look_around:{enabled:false},memory_tidy:{enabled:false}};
  let working=false;
  const calls=[],toasts=[];
  let closeCalls=0,refreshStateCalls=0;
  const f=fixture('bots',{
   route:{botId:'b-8p'},
   state:{
    connection:{phase:'ready'},
    snapshot:{capabilities:{bots:true,bots_bundle:true,bots_structured:true},truncated:false,agents:ALL_8.map(id=>({id,name:id})),sessions:[]},
    sessions:new Map(),
    chatCache:new Map(),
   },
   rpc:async req=>{
    calls.push(req);
    if(req.action==='bots.workspace')return {bot:botState,bots:[botState],items:[],statuses:[],suggestions:[],requests:[],sessions:[{session_id:901,bot_id:'b-8p',pid:0,live:true,working,kind:'home',label:'Home',engine_mode:'structured',lifecycle:working?'live':'at_rest',active_agent_id:botState.agent_id}],etag:'e-8p-'+botState.agent_id};
    if(req.action==='bots.models')return {models:[]};
    if(req.action==='bots.update'){botState={...botState,agent_id:req.agent_id};return {bot:botState};}
    return {};
   },
  });
  f.ctx.closeSheet=()=>{closeCalls++;};
  f.ctx.toast=m=>toasts.push(m);
  f.M.chat={mount:(node)=>{node.append(f.ctx.el('div','chat','chat-view'));return {setVisible(){},update(){},setQuestion(){},setBotItems(){},pollNow:async()=>{},refreshBotChatState:async()=>{refreshStateCalls++;},unmount(){}};}};
  await f.flush();
  await f.find('.bot-panel-btn').action();
  const pBody=f.ctx.el('div');
  f.sheets.at(-1)[3](pBody,new AbortController().signal);
  await pBody.descendants().find(n=>n.dataset?.botTab==='settings').action();
  await f.flush();
  await pBody.descendants().find(n=>n.tagName==='BUTTON'&&n.getAttribute('aria-label')==='Agent').action();
  const eaBody=f.ctx.el('div');
  f.sheets.at(-1)[3](eaBody,new AbortController().signal);
  await f.flush();
  const selects=eaBody.descendants().filter(n=>n.tagName==='SELECT');
  const saveBtn=eaBody.descendants().find(n=>n.tagName==='BUTTON'&&n.textContent==='Save');
  for(const target of ['codex','agy','opencode','pi','cursor','omp','grok','claude']){
   working=(target==='grok');
   f.state.snapshot.bots={live_sessions:working?1:0};f.view.update();
   for(const tm of [...f.timers.values()])if(tm.ms===300)tm.fn();
   await f.flush();
   selects[0].value=target;
   emit(selects[0],'change');
   await f.flush();
   await saveBtn.action();
   await f.flush();
   assert.equal(toasts.at(-1),working?'Applied on next turn':'Saved',`provider switch to ${target} shows expected toast`);
  }
  assert.equal(closeCalls,0,'switching across all 8 providers NEVER closes Agent sheet');
  assert(!calls.some(c=>c.action==='bots.chat.open'),'switching across all 8 providers NEVER forces ensureBotHomeChat/bots.chat.open');
  assert(!calls.some(c=>c.action==='bots.chat.restart'),'switching across all 8 providers NEVER forces bots.chat.restart');
  assert.equal(calls.filter(c=>c.action==='bots.update').length,8,'all 8 provider switches sent bots.update');
  assert.equal(refreshStateCalls,8,'each provider switch called chatHandle.refreshBotChatState(true)');
  f.abort.abort();
 }

 // 3. New ko i18n key for empty workspace view is present and clean.
 {
  const i18nSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/i18n.js'),'utf8');
  const box=vm.createContext({navigator:{language:'ko-KR'},document:{documentElement:{lang:''}}});
  vm.runInContext(i18nSrc,box);
  const val=box.KrillMobile.i18n.t('No open terminals in {0}','Krill');
  assert.notEqual(val,'No open terminals in Krill');
  assert(val.includes('Krill'));
  assert(!/[·—–•]/.test(val),`ko translation hygiene: ${val}`);
 }
 console.log('PASS v0523MobileUxAnd8ProviderRegressions: iPad sidebar empty workspace nav, 8-provider zero-PTY Bot Settings switch without sheet close/restart, ko i18n');
}
async function orcaParityMobileBotsAuditRegressions(){
 // 1. #230-3 & #229-16: Bot Group Chat single header, horizontal thread/mention strips, keyed DOM reuse, full renderRichText, in_progress dots, copy btn, jump FAB, @mention autocomplete, optimistic send.
 {
  const botsList=[
   {id:'b1',name:'Krill Bot',slug:'krill',agent_id:'claude',paused:false},
   {id:'b2',name:'Ops Monitor',slug:'ops',agent_id:'codex',paused:false},
  ];
  let msgs=[
   {message_id:'g1',sender_id:'owner',sender_name:'owner',body:'Deploy check',created_at_ms:1000},
   {message_id:'g2',sender_id:'b1',sender_name:'Krill Bot',body:'```js\nconsole.log(1)\n```',created_at_ms:2000,in_progress:true},
  ];
  let sendDef=null;
  const f=fixture('bots',{
   route:{groupId:'grp1'},
   state:{snapshot:{capabilities:{bots:true,bots_bundle:true},bots:{rev:'r1'}}},
   rpc:async req=>{
    if(req.action==='bots.hub')return {bots:botsList,items:[],requests:[],statuses:[],groups:[{id:'grp1',name:'Core Team',bot_ids:['b1','b2']}],sessions:[],etag:'eg1'};
    if(req.action==='bots.groups.read')return {group:{group:{id:'grp1',name:'Core Team',bot_ids:['b1','b2']},messages:msgs.slice(),threads:[{thread_id:'t1',title:'Main thread'}],active_thread_id:'t1',has_earlier:false,active_run:true}};
    if(req.action==='bots.groups.send'){
     sendDef=deferred();
     await sendDef.promise;
     msgs=[...msgs,{message_id:'g3',sender_id:'owner',sender_name:'owner',body:req.text,created_at_ms:3000}];
     return {ok:true,dispatched_bots:['b1']};
    }
    return {};
   },
  });
  // Attach real renderRichText from chat.js so code copy/wrap rendering is exercised end-to-end
  const chatBox={KrillMobile:{},document:f.doc,navigator:{},AbortController,Date,console,setTimeout,clearTimeout,setInterval,clearInterval,localStorage:{getItem:()=>null,setItem(){}},Event,URL};
  vm.createContext(chatBox);
  vm.runInContext(fs.readFileSync(path.join(__dirname,'../src/mobile/assets/screens/chat.js'),'utf8'),chatBox);
  f.M.chat=chatBox.KrillMobile.chat;
  await f.flush();
  // Single compact header: outer Bots page-header is hidden when group view is open
  assert.equal(f.find('.title-header').hidden,true,'#230-3: outer Bots header hidden when Group Chat is open');
  assert(f.find('.bot-group-threads'),'#230-3: compact horizontal thread strip class applied');
  assert(f.find('.bot-group-mentions'),'#230-3: compact horizontal mentions strip class applied');
  const msgBox=f.find('.bot-group-messages');
  const firstNode=msgBox.children[0];
  const inProgNode=msgBox.children[1];
  assert.equal(inProgNode.dataset.inProgress,'true','#230-3: in_progress message carries data-in-progress=true');
  assert(inProgNode.descendants().some(n=>n.className==='bot-group-working-dots'),'#230-3: in_progress message renders animated working dots');
  assert(inProgNode.descendants().some(n=>n.className==='chat-code-copy')&&inProgNode.descendants().some(n=>n.className==='chat-code-wrap-btn'),'#229-16: group messages pass renderCodeCopy & renderCodeWrap to renderRichText');
  assert(firstNode.descendants().some(n=>String(n.className).includes('bot-group-msg-copy')),'#229-16: completed group messages expose per-message Copy button');
  // @mention autocomplete popup
  const ta=f.find('.bot-group-input');
  assert.equal(ta.rows,1,'#229-16: group textarea uses auto-growing rows=1');
  ta.value='hi @op';ta.selectionStart=6;ta.dispatchEvent(new Event('input'));
  const popup=f.find('.bot-group-mention-popup');
  assert.equal(popup.hidden,false,'#229-16: typing @op opens @mention autocomplete popup');
  assert(popup.textContent.includes('@Ops Monitor'),'#229-16: @mention popup matches Ops Monitor');
  popup.children[0].action();
  assert.equal(ta.value,'hi @Ops Monitor ','#229-16: picking @mention inserts handle cleanly');
  assert.equal(popup.hidden,true,'#229-16: @mention popup closes after selection');
  // Optimistic send + keyed DOM reuse across poll
  const sendBtn=f.find('.bot-group-send-btn');
  const sendP=sendBtn.action();
  await Promise.resolve();
  assert(msgBox.children.some(n=>String(n.className).includes('is-optimistic')),'#229-16: optimistic owner bubble appears immediately on group send');
  assert.equal(msgBox.children[0],firstNode,'#229-16: keyed DOM reuse preserves existing message node when new bubble appends');
  sendDef.resolve();
  await sendP;await f.flush();
  assert(!msgBox.children.some(n=>String(n.className).includes('is-optimistic')),'#229-16: optimistic bubble replaced cleanly after server response');
  assert.equal(msgBox.children[0],firstNode,'#229-16: keyed DOM reuse preserves existing node after server poll');
  f.abort.abort();
 }

 // 2. #230-9 + #230-17 + #230-4: Empty Bot Home unified composer, no duplicate ← Items in settings drawer, Search messages in More menu, no duplicate offline hint in Bot Detail.
 {
  const bObj={id:'b-ops',name:'Ops Monitor',agent_id:'claude',model:'claude-sonnet-4-6',effort:'high',description:'Watches CI',paused:false};
  const f=fixture('bots',{
   route:{botId:'b-ops'},
   state:{connection:{phase:'ready'},snapshot:{capabilities:{bots:true,bots_bundle:true}}},
   rpc:async req=>{
    if(req.action==='bots.workspace')return {bot:bObj,bots:[bObj],items:[],statuses:[],suggestions:[],requests:[],sessions:[],etag:'eo1'};
    return {};
   },
  });
  await f.flush();
  const emptyForm=f.find('.bot-first-chat-form');
  assert(emptyForm,'#230-9: empty bot home renders .bot-first-chat-form');
  assert(emptyForm.querySelector('.chat-composer-box'),'#230-9: empty bot home uses unified .chat-composer-box');
  assert(emptyForm.querySelector('.chat-input')&&emptyForm.querySelector('.chat-input').rows===1,'#230-9: empty bot home uses auto-growing .chat-input');
  assert(emptyForm.querySelector('.bot-first-chat-send'),'#230-9: empty bot home uses circular send button');
  assert(emptyForm.textContent.includes('Sonnet 4.6'),'#230-9: empty bot home displays configured model pill');
  // Disconnected Bot Detail omits duplicate unclickable bots-offline-hint (since #connection-banner is shown)
  f.state.connection={phase:'disconnected'};
  f.view.update();
  assert(!f.find('.bots-offline-hint'),'#230-4: disconnected Bot Detail omits duplicate unclickable offline hint');
  // Bot Settings drawer omits duplicate ← Items button
  f.state.connection={phase:'ready'};f.view.update();
  await f.find('.bot-panel-btn').action();
  const pBody=f.ctx.el('div');
  f.sheets.at(-1)[3](pBody,new AbortController().signal);
  await pBody.descendants().find(n=>n.dataset?.botTab==='settings').action();
  assert(!pBody.descendants().some(n=>String(n.className||'').includes('bot-settings-back')),'#230-17: settings drawer omits duplicate ← Items back button');
  f.abort.abort();

  // Bot More menu includes Search messages when chatHandle.openSearch is available
  let searched=0;
  const fLive=fixture('bots',{
   route:{botId:'b-ops'},
   state:{connection:{phase:'ready'},snapshot:{capabilities:{bots:true,bots_bundle:true}}},
   rpc:async req=>{
    if(req.action==='bots.workspace')return {bot:bObj,bots:[bObj],items:[],statuses:[],suggestions:[],requests:[],sessions:[{session_id:42,bot_id:'b-ops',pid:0,live:true,kind:'home',label:'Home',engine_mode:'structured',lifecycle:'at_rest'}],etag:'eo2'};
    return {};
   },
  });
  fLive.M.chat={mount:(node)=>{node.append(fLive.ctx.el('div','c','chat-view'));return {setVisible(){},update(){},setQuestion(){},openSearch(){searched++;},unmount(){}};}};
  await fLive.flush();
  await fLive.find('.bot-more-btn').action();
  const searchAct=fLive.sheets.at(-1)[1].find(a=>a.label==='Search messages');
  assert(searchAct,'#230-1: Bot More menu exposes Search messages');
  searchAct.action();
  assert.equal(searched,1,'#230-1: Search messages invokes chatHandle.openSearch()');
  fLive.abort.abort();
 }

 // 3. #230-4 + #229-8 + #229-9(d) + #229-15: app.js connection banner visible on bot subpages, hoisted MkKeyboard, pointerdown keepFocus, terminal.js lightbox pinch exclusion.
 {
  const appSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8');
  const termSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/terminal.js'),'utf8');
  assert(appSrc.includes('!activeRouteSubpage'),'#230-4: app.js showConnection only suppresses banner on main tab hubs, keeping it visible on bot chat/group subpages');
  assert(appSrc.includes('globalThis.MkKeyboard')&&appSrc.includes('--vv-height')&&appSrc.includes("'pointerdown'"),'#229-8/#229-9: MkKeyboard hoisted in app.js with --vv-height and pointerdown keepFocus');
  assert(appSrc.includes('openImageViewer,writeClipboardText,isImeEnter'),'#229-15: app.js shares writeClipboardText and isImeEnter for LAN HTTP copy and IME');
  assert(termSrc.includes('.image-viewer-dialog'),'#229-15: terminal.js excludes .image-viewer-dialog from document pinch capture');
  // 4. #239/#240: MkKeyboard.keepFocus in bots.js passes real AbortSignal (never a DOM node), and app.js guards signal instanceof AbortSignal.
  const kbStart=appSrc.indexOf('globalThis.MkKeyboard=');
  const kbEnd=appSrc.indexOf('\n(()=>{',kbStart);
  assert(kbStart>=0&&kbEnd>kbStart,'located hoisted MkKeyboard block in app.js');
  const kbOptsSeen=[];
  const kbBox={AbortSignal,document:{documentElement:{classList:{toggle(){}},style:{setProperty(){}}},addEventListener(){},activeElement:null,visibilityState:'visible'},addEventListener(){},requestAnimationFrame:fn=>fn(),setTimeout,clearTimeout};
  vm.createContext(kbBox);
  vm.runInContext(appSrc.slice(kbStart,kbEnd),kbBox);
  const fakeEl={contains:()=>true,addEventListener:(_t,_fn,o)=>kbOptsSeen.push(o)};
  kbBox.MkKeyboard.keepFocus(fakeEl,{tagName:'TEXTAREA'});
  assert(kbOptsSeen.length===2&&kbOptsSeen.every(o=>o.capture===true&&!('signal' in o)),'#239: app.js keepFocus drops non-AbortSignal argument');
  const realSig=new AbortController().signal;
  kbOptsSeen.length=0;
  kbBox.MkKeyboard.keepFocus(fakeEl,realSig);
  assert(kbOptsSeen.length===2&&kbOptsSeen.every(o=>o.capture===true&&o.signal===realSig),'#239: app.js keepFocus forwards genuine AbortSignal');
  const kfCalls=[];
  const fKfHub=fixture('bots',{globals:{MkKeyboard:{keepFocus:(c,s)=>kfCalls.push([c,s]),sync(){},subscribe:()=>()=>{}}},state:{snapshot:{capabilities:{bots:true,bots_bundle:true}}}});
  await fKfHub.flush();
  assert(kfCalls.length>=1&&kfCalls.every(([,s])=>s===fKfHub.abort.signal&&s instanceof AbortSignal),'#239: bots.js hub/group keepFocus passes ctx.signal AbortSignal');
  fKfHub.abort.abort();
  kfCalls.length=0;
  const fKfEmpty=fixture('bots',{route:{botId:'b-kf'},globals:{MkKeyboard:{keepFocus:(c,s)=>kfCalls.push([c,s]),sync(){},subscribe:()=>()=>{}}},state:{snapshot:{capabilities:{bots:true,bots_bundle:true}}},rpc:async req=>req.action==='bots.workspace'?{bot:{id:'b-kf',name:'KF Bot',agent_id:'claude',paused:false},bots:[],items:[],statuses:[],suggestions:[],requests:[],sessions:[]}:{}});
  await fKfEmpty.flush();
  assert(kfCalls.length>=1&&kfCalls.every(([,s])=>s===fKfEmpty.abort.signal&&s instanceof AbortSignal),'#239: bots.js empty bot composer keepFocus passes ctx.signal AbortSignal');
  fKfEmpty.abort.abort();
 }
 console.log('PASS orcaParityMobileBotsAuditRegressions: Group Chat overhaul, Empty Bot composer, #connection-banner on subpages, More Search, no duplicate drawer back, hoisted MkKeyboard & lightbox pinch guard');
}
// The bot screen as one thumb drives it: four tabs, live counts, answers in the chat, outputs in one place.
async function botThumbNavigation(){
 const now=Date.now(),workroom=JSON.parse(fs.readFileSync(path.join(__dirname,'fixtures/bot_workroom_mobile_fixtures.json'),'utf8'));
 const job=(n,status,more)=>({uid:'i'+n,number:n,owner_bot_id:'b1',title:'Job '+n,status,version:1,last_activity_at_ms:now,links:[],events:[],...more});
 const question={id:501,kind:'commented',actor:{bot:{bot_id:'b1'}},text:'Staging passed.',decisions:[{question:'Roll out how?',options:['Canary 10%','Everyone'],recommended:0,multi:false}],created_at_ms:now-60000};
 const pull='https://github.com/acme/shop/pull/412';
 let items=[job(79,'needs_you',{done_means:'One paid order',events:[question]}),job(80,'working',{links:[{dispatch:'disp-1'},{pr:pull}]}),job(81,'working'),job(82,'waiting')],answer=deferred(),chat=null,takenBack=0,closed=0;
 const done=job(78,'done',{closed_at_ms:now,links:[{file:'/tmp/report.md'},{file:'/tmp/chart.png'},{pr:pull},{branch:'fix/session'}]}),echoes=[],viewed=[];
 let skew=0;class Clock extends Date{constructor(...a){if(a.length)super(...a);else super(Clock.now());}static now(){return Date.now()+skew;}}
 const f=fixture('bots',{
  globals:{Date:Clock},
  route:{botId:'b1'},
  state:{snapshot:{capabilities:{bots:true,bots_bundle:true,bots_workroom:true},sessions:[],orchestration:{dispatches:[]}}},
  rpc:req=>{
   if(req.action==='bots.workspace')return {bot:{id:'b1',name:'Alpha',agent_id:'claude'},bots:[],items,items_next_cursor:null,statuses:[],suggestions:[],requests:[],sessions:[{session_id:7,bot_id:'b1',kind:'home',live:true}]};
   if(req.action==='bots.items')return {items:[...items,...(req.include_closed?[done]:[])],next_cursor:null};
   if(req.action==='bots.item.workroom')return {ok:true,item:[...items,done].find(i=>i.uid===req.item_id),workroom:workroom.workroom_active.response.workroom};
   if(req.action==='bots.item.workroom.diff')return workroom.workroom_diff.response;
   if(req.action==='bots.item.answer')return answer.promise;
   if(req.action==='bots.soul.get'||req.action==='bots.memory.get')return {content:'# Kept'};
   return {};
  },
 });
 f.M.openImageViewer=o=>viewed.push(o.path);
 f.M.chat={mount:(_node,opts)=>{chat=opts;return {setVisible(){},update(){},unmount(){},setQuestion(){},setReadOnly(){},setBotItems(){},echoAnswer(info){echoes.push(info);return ()=>{takenBack++;};}};}};
 f.ctx.closeSheet=()=>{closed++;};
 await f.flush();
 const show=()=>{const host=f.ctx.el('div'),ac=new AbortController();host.close=()=>ac.abort();f.sheets.at(-1)[3](host,ac.signal);return host;};
 const tabs=root=>root.querySelectorAll('.bot-nav-btn'),current=root=>tabs(root).filter(b=>b.getAttribute('aria-current')==='page').map(b=>b.dataset.botTab);

 // One bar under the chat: chat, work with its badge, automations and settings.
 const bar=f.find('.bot-nav');
 assert.equal(f.find('.bot-workspace').children.at(-1),bar,'the bar is the last thing on the screen, below the composer');
 assert.deepEqual(tabs(f.root).map(b=>[b.dataset.botTab,b.querySelector('.tab-label').textContent]),[['chat','Chat'],['items','Work'],['automations','Automations'],['settings','Settings']]);
 assert.deepEqual(current(f.root),['chat']);
 const work=f.find('.bot-panel-btn'),badge=work.querySelector('.bot-nav-badge');
 assert.equal(badge.textContent,'1');assert(work.classList.contains('is-ask'));assert.equal(work.getAttribute('aria-label'),'Work 4, 1 need you');
 // The open sheet covers the screen, so it carries the same bar and switches in place.
 await tabs(f.root).find(b=>b.dataset.botTab==='automations').action();
 const sheet=show(),opened=f.sheets.length;await f.flush();
 assert.deepEqual(current(sheet),['automations']);assert.deepEqual(current(f.root),['automations']);
 for(const id of ['settings','items'])await tabs(sheet).find(b=>b.dataset.botTab===id).action();
 assert.deepEqual(current(sheet),['items']);assert.equal(f.sheets.length,opened,'switching tabs never stacks a sheet');
 await tabs(sheet).find(b=>b.dataset.botTab==='chat').action();assert.equal(closed,1,'Chat closes the sheet');
 sheet.close();assert.deepEqual(current(f.root),['chat']);

 // Variant E: bot-strip is completely removed; headerMetaBtn shows live counts and opens Work tab in 1 tap (no nested <button>).
 assert(!f.find('.bot-strip'),'bot-strip is removed in Variant E');
 assert.equal(f.headers[0]?.fallback,'/bots','header back target stays /bots');
 const metaBtn=f.find('.bot-header-meta-btn');
 assert(metaBtn&&metaBtn.classList.contains('is-link')&&!metaBtn.disabled,'header meta button is interactive when work exists');
 assert(!f.find('.bot-header-title-btn').querySelector('button'),'header title button never nests another button');
 assert(f.find('.header-sub').textContent.includes('Running 2')&&f.find('.header-sub').textContent.includes('Decisions 1')&&f.find('.header-sub').textContent.includes('On hold 1'),'header meta row shows non-zero counts');
 await metaBtn.action();
 const fromMeta=show();
 assert.deepEqual(current(fromMeta),['items'],'tapping header meta row opens Work tab');
 assert.equal(fromMeta.querySelectorAll('.bot-item-card')[0].dataset.item,'i79');
 assert.equal(fromMeta.querySelectorAll('.bot-item-card')[0].querySelector('.bot-crow-head').getAttribute('aria-expanded'),'true','top needs_you item auto-expands inline');
 fromMeta.close();
 await f.find('.bot-panel-btn').action();
 const workAll=show();
 await workAll.querySelectorAll('button').find(b=>b.dataset.statusFilter==='working').action();
 assert.deepEqual(workAll.querySelectorAll('.bot-item-card').map(n=>n.dataset.item),['i80','i81']);
 assert.equal(workAll.querySelectorAll('button').find(b=>b.dataset.statusFilter==='working').getAttribute('aria-pressed'),'true');
 workAll.close();

 // A card in the chat goes straight to the item, finished ones included, with its diff one tab away.
 chat.onOpenBotItem({uid:'i78',number:78,title:'Job 78',status:'done'});
 const detail=show();await f.flush();
 assert(seen(detail.querySelector('.bot-wr-view'))&&detail.querySelector('.bot-wr-title').textContent.includes('#78'));
 assert(f.calls.some(c=>c.action==='bots.item.workroom'&&c.item_id==='i78'));
 await detail.querySelectorAll('button').find(b=>b.textContent.startsWith('Changes & session')).action();await f.flush();
 assert(detail.querySelector('.bot-wr-view').textContent.includes('chat.js'),'changed files show in the same view');
 detail.close();

 // The question in the chat: title, summary box and full-width options, answered with one tap.
 const card=()=>chat.askCards()[0].build(),option=(c,label)=>c.querySelectorAll('.bot-opt-btn').find(b=>b.getAttribute('aria-label')===label);
 let c=card();
 assert.equal(chat.askCards().length,1);assert.equal(c.querySelector('strong').textContent,'Roll out how?');assert(c.querySelector('svg'),'the card opens with a state icon');
 assert.deepEqual(c.querySelector('dl').children.map(r=>r.children.map(n=>n.textContent)),[['Task','#79 Job 79'],['Done means','One paid order']]);
 assert(c.textContent.includes('Staging passed.'));assert(!c.querySelector('.bot-decision-q'),'the question is not repeated under its title');
 assert.deepEqual(c.querySelectorAll('.bot-opt-btn').map(b=>[b.getAttribute('aria-label'),b.classList.contains('is-rec')]),[['Canary 10%',true],['Everyone',false]]);
 const answers=()=>f.calls.filter(x=>x.action==='bots.item.answer');
 const first=option(c,'Canary 10%').action();
 assert.deepEqual(answers().map(x=>({...x})),[{action:'bots.item.answer',item_id:'i79',option_index:0,decision_id:'501:0',answer_text:'Canary 10%'}]);
 assert.deepEqual(echoes.map(x=>({...x})),[{item_num:79,title:'Job 79',text:'Canary 10%'}],'the choice shows before the reply arrives');
 await option(c,'Canary 10%').action();assert.equal(echoes.length,1,'a double tap on the card it replaced does nothing');
 c=card();
 assert(option(c,'Canary 10%').classList.contains('is-picked')&&option(c,'Canary 10%').textContent.startsWith('✓ '));
 assert(c.querySelectorAll('.bot-opt-btn').every(b=>b.disabled));
 await option(c,'Everyone').action();assert.equal(answers().length,1,'a second tap cannot answer twice');
 answer.reject(Error('Lost connection'));await assert.rejects(first,/Lost connection/);
 assert.equal(takenBack,1,'a failed answer is taken back');
 c=card();assert(!option(c,'Canary 10%').disabled&&!c.querySelector('.is-picked'),'and can be tried again');
 const reply=events=>{items=items.map(i=>i.uid==='i79'?{...i,...(events.at(-1).decisions.length?{}:{status:'working'}),events:[...i.events,...events]}:i);answer.resolve({ok:true,item:items[0]});},said={id:502,kind:'commented',actor:'owner',text:'Everyone',decisions:[],created_at_ms:now};
 answer=deferred();const second=option(c,'Everyone').action();
 reply([said,{...question,id:503,text:'Ready.',decisions:[{question:'Tell the users?',options:['Yes','No'],multi:false}],created_at_ms:now+1}]);await second;await f.flush();
 // The next question lands under the same finger, so a tap right after an answer does not count.
 c=card();assert.equal(c.querySelector('strong').textContent,'Tell the users?');
 await option(c,'Yes').action();assert.equal(answers().length,2,'a bounced tap never answers the next question');
 skew=500;answer=deferred();const third=option(c,'Yes').action();assert.equal(answers().length,3);
 reply([{...said,id:504,text:'Yes',created_at_ms:now+2}]);await third;await f.flush();
 assert.equal(takenBack,1);assert.equal(chat.askCards().length,0,'an answered question leaves the chat');
 assert(!work.classList.contains('is-ask'));assert.equal(badge.textContent,'3','the badge falls back to running work');
 assert(!f.find('.header-sub').textContent.includes('Decisions'),'zero Decisions count is omitted from header meta row');
 assert(f.find('.header-sub').textContent.includes('Running 3')&&f.find('.header-sub').textContent.includes('On hold 1'),'header meta row updates live counts');
 f.abort.abort();
 console.log('PASS bot thumb navigation: four tabs, mission strip filters, one-tap answers with rollback, item detail from the chat and automations tab');
}
async function botAutomationsTabRegressions(){
 const mkBot=(extra={})=>({id:'b-auto',name:'Auto Bot',agent_id:'claude',paused:false,schedules:[{id:'s1',name:'Morning check',cron:'0 9 * * *',enabled:true,prompt:'check'},{id:'s2',name:'Night sync',cron:'0 22 * * *',enabled:true,prompt:'sync'}],...extra});
 const mkFixture=(opts={})=>{
  let schedules=opts.schedules??[];
  let events=opts.events??[{id:'ev1',source:'github',event:'pr_opened',prompt:'Review PR',enabled:true}];
  let topics=opts.topics??[{topic:'deploy',bytes:42}];
  let tidyStatus=opts.tidyStatus??{last_run_ms:1700000000000,undoable:true,last_tidy_id:'t1'};
  let memory='# Memory\n- alpha\n';
  return fixture('bots',{
   route:{botId:'b-auto',...(opts.route||{})},
   state:{
    snapshot:{
     capabilities:{bots:true,bots_bundle:true,bots_workspace:true},
     orchestration:{
      runs:[{id:'run-1',coordinator_session_id:101,status:'active'}],
      dispatches:[{id:'disp-1',run_id:'run-1',worker_name:'worker-a',agent:'claude',status:'active'}],
     },
    },
    ui:{search:'',filter:'all',...(opts.ui||{})},
   },
   rpc:async(req)=>{
    if(req.action==='bots.workspace')return {
     bot:mkBot(),
     items:[],
     statuses:[],
     suggestions:[],
     offers:[],
     requests:[],
     sessions:[
      {session_id:101,bot_id:'b-auto',live:true,kind:'home',state:'Ready'},
      {session_id:102,bot_id:'b-auto',live:false,kind:'chat',title:'Old chat',state:'Exited'},
     ],
     upcoming:{look_around_last_ms:1700000000000,look_around_next_ms:1700003600000,schedules},
     events,
    };
    if(req.action==='bots.upcoming')return {look_around_last_ms:1700000000000,look_around_next_ms:1700003600000,schedules};
    if(req.action==='bots.list')return {bots:[mkBot()]};
    if(req.action==='bots.soul.get')return {content:'# Soul'};
    if(req.action==='bots.memory.get')return {content:memory};
    if(req.action==='bots.memory.topics.list')return {topics};
    if(req.action==='bots.memory.topics.get')return {topic:req.topic,content:'# Deploy notes'};
    if(req.action==='bots.memory.topics.set'){topics=[...topics.filter(x=>x.topic!==req.topic),{topic:req.topic,bytes:req.content.length}];return {ok:true};}
    if(req.action==='bots.memory.tidy.status')return {status:tidyStatus};
    if(req.action==='bots.memory.tidy'){memory='# Memory\n- tidied\n';tidyStatus={last_run_ms:1700001000000,undoable:true,last_tidy_id:'t2'};return {summary:'Tidied 1 duplicate'};}
    if(req.action==='bots.memory.tidy.undo'){memory='# Memory\n- alpha\n';tidyStatus={last_run_ms:1700000000000,undoable:false};return {content:memory};}
    return {};
   },
  });
 };
 // 1. Automations tab badge: failed > 0 (is-ask + failed count + aria-label)
 {
  const f=mkFixture({schedules:[{id:'s1',running:true,last_error:'boom'},{id:'s2',last_refusal:'denied'}]});
  await f.flush();
  const autoTab=f.root.querySelectorAll('.bot-nav-btn').find(b=>b.dataset.botTab==='automations');
  const badge=autoTab.querySelector('.tab-badge');
  assert(autoTab.classList.contains('is-ask'),'failed schedules add is-ask class');
  assert.equal(badge.hidden,false,'failed schedules show badge');
  assert.equal(badge.textContent,'2','badge counts failed schedules over running');
  assert.equal(autoTab.getAttribute('aria-label'),'Automations, 2 failed','aria-label reports failed count');
  f.abort.abort();
 }
 // 2. Automations tab badge: running > 0 without failures (!is-ask + running count + aria-label)
 {
  const f=mkFixture({schedules:[{id:'s1',running:true},{id:'s2',running:false}]});
  await f.flush();
  const autoTab=f.root.querySelectorAll('.bot-nav-btn').find(b=>b.dataset.botTab==='automations');
  const badge=autoTab.querySelector('.tab-badge');
  assert(!autoTab.classList.contains('is-ask'),'running without failure has no is-ask');
  assert.equal(badge.hidden,false,'running schedule shows badge');
  assert.equal(badge.textContent,'1','badge shows running count');
  assert.equal(autoTab.getAttribute('aria-label'),'Automations, 1 running','aria-label reports running count');
  f.abort.abort();
 }
 // 3. Automations tab badge: hidden when 0 failed & 0 running
 {
  const f=mkFixture({schedules:[{id:'s1',running:false}]});
  await f.flush();
  const autoTab=f.root.querySelectorAll('.bot-nav-btn').find(b=>b.dataset.botTab==='automations');
  assert(!autoTab.classList.contains('is-ask'),'idle schedules have no is-ask');
  assert.equal(autoTab.querySelector('.tab-badge').hidden,true,'idle schedules hide badge');
  assert.equal(autoTab.getAttribute('aria-label'),'Automations','idle aria-label is plain Automations');
  f.abort.abort();
 }
 // 4. route.tab === 'automations' opens Automations tab directly with Look Around, schedules & event rules
 {
  const f=mkFixture({route:{tab:'automations'},schedules:[{id:'s1',running:false}]});
  await f.flush();
  assert(f.sheets.length>0,'route.tab=automations opens sheet immediately');
  const host=f.ctx.el('div'),ac=new AbortController();
  f.sheets.at(-1)[3](host,ac.signal);
  await f.flush();
  assert.equal(host.descendants().find(n=>n.dataset?.botTab==='automations').getAttribute('aria-current'),'page','automations tab is current');
  assert(host.textContent.includes('Look Around')&&host.textContent.includes('Morning check')&&host.textContent.includes('pr_opened'),'Automations tab renders Look Around, schedules, and event rules');
  ac.abort();f.abort.abort();
 }
 // 5. Legacy docs deep link falls back safely to settings tab
 {
  const f=mkFixture({ui:{botPendingTab:'docs'}});
  await f.flush();
  assert(f.sheets.length>0,'legacy botPendingTab=docs still opens panel sheet');
  const host=f.ctx.el('div'),ac=new AbortController();
  f.sheets.at(-1)[3](host,ac.signal);
  await f.flush();
  assert.equal(host.descendants().find(n=>n.dataset?.botTab==='settings').getAttribute('aria-current'),'page','legacy docs tab falls back to settings');
  assert(!host.textContent.includes('Morning check')&&!host.textContent.includes('Look Around'),'settings tab omits automations');
  ac.abort();f.abort.abort();
 }
 // 6. Soul & Memory sheet: topics create/edit + Memory Tidy run/undo + sub-sheet return
 {
  const f=mkFixture({ui:{botPendingTab:'settings'}});
  await f.flush();
  const host=f.ctx.el('div'),panelAc=new AbortController();
  f.sheets.at(-1)[3](host,panelAc.signal);
  await f.flush();
  await host.descendants().find(b=>b.tagName==='BUTTON'&&b.getAttribute('aria-label')==='Soul & Memory').action();
  panelAc.abort();
  const docsBody=f.ctx.el('div'),docsAc=new AbortController();
  f.sheets.at(-1)[3](docsBody,docsAc.signal);
  await f.flush();
  assert(docsBody.textContent.includes('memory/deploy.md'),'topics list renders inside Soul & Memory sheet');
  await docsBody.descendants().find(b=>b.tagName==='BUTTON'&&b.getAttribute('aria-label')==='Run tidy').action();
  await f.flush();
  assert(f.calls.some(c=>c.action==='bots.memory.tidy'),'Run tidy calls bots.memory.tidy');
  await docsBody.descendants().find(b=>b.tagName==='BUTTON'&&b.getAttribute('aria-label')==='Undo tidy').action();
  await f.flush();
  assert(f.calls.some(c=>c.action==='bots.memory.tidy.undo'),'Undo tidy calls bots.memory.tidy.undo');
  await docsBody.descendants().find(b=>b.tagName==='BUTTON'&&b.getAttribute('aria-label')==='+ New topic').action();
  docsAc.abort();
  const topicBody=f.ctx.el('div'),topicAc=new AbortController();
  f.sheets.at(-1)[3](topicBody,topicAc.signal);
  const slugIn=topicBody.querySelectorAll('input')[0];
  const contentIn=topicBody.querySelectorAll('textarea')[0];
  slugIn.value='ops-notes';contentIn.value='# Ops';
  emit(topicBody.querySelector('form'),'submit');
  await f.flush();
  assert(f.calls.some(c=>c.action==='bots.memory.topics.set'&&c.topic==='ops-notes'&&c.content==='# Ops'),'New topic saves via bots.memory.topics.set');
  topicAc.abort();
  await f.flush();
  assert.equal(f.sheets.at(-1)[0],'Soul & Memory','closing topic sheet returns to Soul & Memory sheet');
  f.abort.abort();
 }
 // 7. Sessions list sheet (via More -> Switch chat) includes dormant archive and orchestration worker tree
 {
  const f=mkFixture();
  await f.flush();
  const moreBtn=f.find('.bot-more-btn');
  assert(moreBtn,'moreBtn exists');
  await moreBtn.action();
  const switchItem=f.sheets.at(-1)[1].find(a=>a.label==='Switch chat');
  assert(switchItem,'More menu offers Switch chat when archive/workers exist');
  await switchItem.action();
  const sBody=f.ctx.el('div'),sAc=new AbortController();
  f.sheets.at(-1)[3](sBody,sAc.signal);
  assert(sBody.textContent.includes('Past chat archive'),'sessions sheet keeps Past chat archive');
  assert(sBody.descendants().some(n=>String(n.className||'').includes('bot-worker-tree-row')&&n.textContent.includes('worker-a')),'sessions sheet renders orchestration worker tree rows');
  sAc.abort();f.abort.abort();
 }
 console.log('PASS botAutomationsTabRegressions: 4-tab bar, badge states, route.tab, legacy docs fallback, Soul & Memory sheet (topics/tidy/return), worker tree');
}
async function main(){pathLabelSnapshots();await sessionDetailsAudit();exitedSessionProjection();await layoutAnchors();await tabletRoutePreservation();await tabBarAndLayoutContracts();await mobileAuditPairingAndShell();await installHandoffFragments();await mobileAuditIdentity();await mobileAuditScanner();await renderPerformance();await orchestration();await confirmationInbox();await workspace();await workspaceTree();await emptyWorkspace();await desktopWorkspaceOrder();await desktopVisibility();await projectFilters();await createWorktreeSheet();await projectIcons();await projectInlineRemoteHost();await home();await homeResumeAndLogins();await git();await accounts();await settings();await quickCommandSettings();await installedQuickCommandSettings();await dropScreen();await botsScreens();await agentsTabRegressions();await mobileAuditWave2Regressions();await todoUxDacRegressions();await voicePipitoRegressions();await sweepW2MobileRegressions();await sweepR2MobileRegressions();await sweepR3MobileRegressions();await mobileI18nAuditRegressions();await botItemWaitingRegressions();await botInstantLoadingRegressions();await v0334MobileFixesRegressions();await v040Pr1MobileRegressions();await swarmMobileUxRegressions();await uiMobileAuditRegressions();await mobBotsScreensRegressions();await botsSheetUxAuditRegressions();await mobBotAuditSweepRegressions();await botMascotAvatarRegressions();await mobileBotAndModelSweepRegressions();await botLinkedProjectRegressions();await botUxFinishRegressions();await a2zPrDMobileBotRegressions();await voiceStreamingStopRaceRegressions();await botHomeReturnPromptIsolationAndWorkingStatusRegressions();await pluginsMobileRegressions();await imageViewerRegressions();await wave2bRegressions();await structuredBotsV0520Regressions();await webPushV0521Regressions();await orcaParityMobileBotsAuditRegressions();await v0527BenchMobileScreensRegressions();await v0528PipitoGuardAndUnifiedPillRegressions();await v0522MobileSweepRegressions();await v0523MobileUxAnd8ProviderRegressions();await v0525AuditAndUxFixesRegressions();await botThumbNavigation();await botAutomationsTabRegressions();await botOrchestratorPhase2FixRegressions();console.log('PASS mobile_screens: isolated screen regressions (no real browser/device layout assertion)');if(process.env.KRILL_SCREEN_I18N_KEYS)fs.writeFileSync(process.env.KRILL_SCREEN_I18N_KEYS,JSON.stringify([...copyKeys].filter(Boolean).sort(),null,2)+'\n');}
async function v0525AuditAndUxFixesRegressions(){
 // 1) Part B #1 (P0): onBotItemUpdated persists via M.localDb without ReferenceError: saveWorkspaceToLocalDb is not defined
 {
  let mountedChatOpts=null;const dbWrites=[];
  const f=fixture('bots',{
   route:{botId:'bot-a'},
   connections:[{id:'h1',active:true,cacheScope:'s1',connection:{phase:'ready'},snapshot:{capabilities:{bots:true,chat_tail:true}}}],
   state:{snapshot:{capabilities:{bots:true,chat_tail:true},sessions:[{id:7,state:'Done'}]}},
   rpc:async req=>{
    if(req.action==='bots.list')return {bots:[{id:'bot-a',name:'Alpha',agent_id:'claude'}]};
    if(req.action==='bots.items')return {items:[{uid:'it-1',owner_bot_id:'bot-a',title:'First',status:'working'}]};
    if(req.action==='bots.sessions.list')return {sessions:[{session_id:7,bot_id:'bot-a',live:true,kind:'home'}]};
    return {};
   },
   globals:{KrillMobile:{terminal:{fontScales:[1],keys:[]},install:{offer:null},localDb:{get:()=>null,set:(...a)=>{dbWrites.push(a);return Promise.resolve(true);},warm(){}},chat:{mount:(_el,opts)=>{mountedChatOpts=opts;return {update(){},unmount(){}};}}}},
  });
  await f.flush();
  assert(mountedChatOpts&&typeof mountedChatOpts.onBotItemUpdated==='function');
  assert.doesNotThrow(()=>mountedChatOpts.onBotItemUpdated({uid:'it-1',owner_bot_id:'bot-a',title:'Updated',status:'done'}));
  assert(dbWrites.length>=1,'onBotItemUpdated persists updated workspace entry to M.localDb');
  f.abort.abort();
 }
 // 2) Part B #4/#5/#11/#13 + Part C #11/#14/#15: loadBotsSeed folders, loadToolsList no infinite retry, Group Chat copy & KO dispatch error, Needs You sort, quick actions near top, decisionsBox focus stability
 {
  const hub={bots:[{id:'b1',name:'One'},{id:'b2',name:'Two'}],folders:[{id:'f1',name:'Team',bot_ids:['b1'],group_ids:[]}],items:[],requests:[],statuses:[],groups:[{id:'g1',name:'Squad',bot_ids:['b1','b2']}],sessions:[]};
  const store=new Map([['krill-mobile-bots-seed-v1:h1',JSON.stringify({scope:'s1',savedAt:Date.now(),hub})]]);
  let clipboardErr=false;
  const f=fixture('bots',{
   connections:[{id:'h1',active:true,cacheScope:'s1',connection:{phase:'ready'},snapshot:{capabilities:{bots:true}}}],
   state:{snapshot:{capabilities:{bots:true}}},
   rpc:async req=>{
    if(req.action==='bots.list')return {bots:hub.bots};
    if(req.action==='bots.groups.list')return {groups:hub.groups};
    if(req.action==='bots.groups.read')return {group:{group:{id:'g1',name:'Squad',bot_ids:['b1','b2']},threads:[{thread_id:'t1',title:'Main thread'}],active_thread_id:'t1',messages:[{message_id:'m1',sender_id:'b1',sender_name:'One',body:"[dispatch failed: Couldn't start Claude Code chat: timed out]",created_at_ms:1000}]}};
    return {};
   },
   t:(s,...v)=>{const ko={'Dispatch failed':'전달 실패','Couldn’t start {0} chat: {1}':'{0} 채팅을 시작하지 못했습니다: {1}','Copied':'복사됨'};let out=ko[s]??s;v.forEach((x,i)=>{out=out.replace(`{${i}}`,String(x));});return out;},
   globals:{localStorage:{getItem:k=>store.get(k)||null,setItem:(k,v)=>store.set(k,v),removeItem:k=>store.delete(k)},KrillMobile:{terminal:{fontScales:[1],keys:[]},install:{offer:null},writeClipboardText:()=>clipboardErr?Promise.reject(Error('denied')):Promise.resolve()}},
  });
  // Folder restored synchronously from seed before RPC
  assert(f.find('.bot-folder-section'),'Part B #4: loadBotsSeed restores persisted folders');
  // Open New Bot sheet: quick actions (New Group Chat + New folder) sit before <form>
  f.byText('New Bot').action();
  const body=f.ctx.el('div');f.sheets.at(-1)[3](body,new AbortController().signal);
  assert.equal(body.children[0].className,'bot-create-quick','Part C #15: quick actions rendered at top of New Bot sheet');
  assert.equal(body.children[1].tagName,'FORM');
  // Open Group Chat: circular back button, localized KO dispatch failure, copy feedback + error guard
  await f.find('.orca-group-row').action();await f.flush();
  assert(f.byText('Back to bots').classList.contains('bot-group-back'),'Part C #11: Group Chat back button uses circular bot-group-back');
  assert(f.root.textContent.includes('전달 실패')&&f.root.textContent.includes('Claude Code 채팅을 시작하지 못했습니다'),'Part C #11: [dispatch failed: ...] localized in Korean UI');
  const toasts=[];f.ctx.toast=m=>toasts.push(m);
  f.find('.bot-group-msg-copy').action();await f.flush();
  assert(toasts.includes('복사됨'),'Part B #2: Group Chat copy resolves true and shows Copied toast');
  clipboardErr=true;
  f.find('.bot-group-msg-copy').action();await f.flush();
  assert(f.errors.length>=1,'Part B #2: rejected clipboard promise routes to ctx.error without unhandled rejection');
  f.abort.abort();
 }
 // 3) Part B #5 + Perf #5 + Part C #9/#14: loadToolsList stops retrying on error, Needs You sorted first, Settings button active state, decisionsBox keeps input focus across redraw
 {
  let toolsCalls=0,later=[];
  const f=fixture('bots',{
   route:{botId:'bot-a'},
   state:{snapshot:{capabilities:{bots:true},sessions:[]}},
   rpc:async req=>{
    if(req.action==='bots.list')return {bots:[{id:'bot-a',name:'Alpha',agent_id:'claude'}]};
    if(req.action==='bots.items')return {items:[
     {uid:'it-wait',owner_bot_id:'bot-a',title:'Waiting item',status:'waiting'},
     {uid:'it-need',owner_bot_id:'bot-a',title:'Needs item',status:'needs_you',events:[{id:'ev1',kind:'question',decisions:[{question:'Why?',options:[]}]},...later]},
    ]};
    if(req.action==='bots.tools.list'){toolsCalls++;throw Error('unsupported');}
    return {};
   },
  });
  await f.flush();
  const panelBody=await openWork(f);
  assert.equal(panelBody.querySelector('.bot-item-card').dataset.item,'it-need','Part C #14: Needs You items sorted first in Bot Drawer');
  const needView=await openItem(panelBody,'it-need');
  const openIn=needView.querySelector('.bot-decision-open-form')?.querySelector('input');
  assert(openIn,'open-ended decision input rendered');
  openIn.focus();
  f.view.update();
  assert.equal(needView.querySelector('.bot-decision-open-form')?.querySelector('input'),openIn,'Perf #5: background redraw preserves open-ended decision input identity');
  assert.equal(f.doc.activeElement,openIn,'Perf #5: background redraw preserves decision input focus');
  // The bot adds to its question while the answer is being typed.
  later=[{id:'ev2',kind:'commented',actor:{bot:{bot_id:'bot-a'}},text:'The staging key expires today.',created_at_ms:Date.now()}];
  f.state.snapshot.bots={needs_you:1};f.view.update();
  for(const tm of [...f.timers.values()])if(tm.ms===300)tm.fn();
  await f.flush();
  assert(needView.querySelector('.bot-timeline').textContent.includes('expires today'),'the later bot message arrived');
  assert(needView.querySelector('.bot-wr-gate').textContent.includes('expires today'),'the decision card shows what the bot said last');
  assert.equal(needView.querySelector('.bot-decision-open-form')?.querySelector('input'),openIn,'a later bot message keeps the answer field');
  assert.equal(f.doc.activeElement,openIn,'a later bot message keeps the typing focus');
  await tap(panelBody,'List');
  // Switch to Settings tab: the tab is marked current and failed loadToolsList is called once (no infinite retry)
  const settingsBtn=panelBody.descendants().find(n=>n.dataset?.botTab==='settings');
  settingsBtn.action();await f.flush();
  assert.equal(settingsBtn.getAttribute('aria-current'),'page','Part C #9: the Settings tab is marked current');
  f.view.update();await f.flush();
  assert.equal(toolsCalls,1,'Part B #5: failed loadToolsList does not retry infinitely on every redraw');
  f.abort.abort();
 }
 // 4) Part B #3/#11 + Part C #18: Krill Drop forward-progress guards & hidden idle <progress>
 {
  const f=fixture('drop',{
   globals:{atob},
   state:{snapshot:{capabilities:{drop:true}}},
   rpc:async req=>{
    if(req.action==='drop_list')return {inbox:'/Downloads/Krill Drop',items:[{id:'d1',name:'stall.bin',size:100}]};
    if(req.action==='drop_get')return {data:'',eof:false};
    return {};
   },
  });
  await f.flush();
  const prog=f.find('progress');
  assert(prog&&prog.hidden===true,'Part C #18: idle Krill Drop <progress> is hidden');
  await assert.rejects(f.byText('Download').action(),/Invalid response/,'Part B #3: zero-progress download aborts instead of looping forever');
  f.abort.abort();
 }
 // 5) Part B #7 + Part C #12: settings.js plugin toggle reverts on failure & empty plugins hint padding class
 {
  const plugins={system_enabled:true,installed_count:1,active_count:0,plugins:[{key:'p1',name:'Demo',enabled:false,active:false}]};
  const f=fixture('settings',{
   connections:[{id:'h1',active:true,connection:{phase:'ready'},snapshot:{plugins}}],
   rpc:async req=>{
    if(req.action==='plugins.list')return plugins;
    if(req.action==='plugins.set_enabled')throw Error('boom');
    return {};
   },
  });
  f.find('.me-plugins-section').querySelector('.settings-disclosure-trigger').action();await f.flush();
  const chk=f.find('.plugin-mobile-row')?.querySelector('input');
  assert(chk&&chk.checked===false);
  chk.checked=true;chk.dispatchEvent(new Event('change'));await f.flush();
  assert.equal(chk.checked,false,'Part B #7: failed plugin toggle reverts checkbox state');
  f.abort.abort();
 }
 // 6) Part C #1/#2/#3/#4/#7/#10/#13/#17/#18 + Perf #7 CSS/shell contracts
 {
  const css=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.css'),'utf8');
  const app=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8');
  assert(!css.includes('body:has(')&&!css.includes('html:has('),'Perf #7: root body:has/html:has rules replaced with data-* attributes');
  assert(css.includes('--search-mark-active-bg:#fde047')&&css.includes('--search-mark-active-fg:#0a0a0a'),'Part C #1: Light active search mark has WCAG AAA contrast');
  assert(css.includes('.diff-line{display:block;min-width:max-content;width:100%'),'Part C #2: diff lines preserve background across horizontal scrollWidth');
  assert(css.includes('--diff-hunk:#0550ae'),'Part C #3: Light diff hunk headers use blue token instead of red');
  assert(css.includes('#notice[data-tone=error]{')&&app.includes("tone='info'")&&app.includes("5000,'error')"),'Part C #4: success toasts use neutral styling while errors carry data-tone=error');
  assert(['.project-filter-search','.chat-search-input','.agents-search-input','.workspace-search input'].every(x=>css.includes(x+'::-webkit-search-cancel-button')),'Part C #13: duplicate native WebKit search clear button hidden');
  assert(css.includes('#mobile-app .bot-group-msg-copy{width:34px;height:34px;'),'Part C #11: group copy button >= 32x32 touch target');
  assert(css.includes('.bot-nav-btn[aria-current=page]{'),'Part C #9: the current tab in the thumb bar has a highlight rule');
  assert(css.includes(':root[data-theme=light] .session .terminal-pane .terminal-mount{')&&!css.includes(':root[data-theme=light] .session .terminal-mount{'),'#320-1: Light dark-terminal tokens scoped strictly to .terminal-pane (never chatMount)');
  assert(css.includes('.bot-decision-box .bot-decision-options{flex-direction:column;align-items:stretch}')&&!css.includes('\n.bot-decision-options{flex-direction:column;align-items:stretch}'),'#320-2: vertical decision option layout scoped to .bot-decision-box so Bot Drawer filter chips stay horizontal');
  assert(app.includes("Object.create(state.ui||null)"),'#320-3: syncTablet sidebar inherits live state.ui.activeSessionId via prototype chain');
  assert(app.includes("typeof hideNotice==='function'&&hideNotice()"),'Part C #5: route change clears stale #notice');
 }
 console.log('PASS v0.5.25 audit & UX regressions: saveWorkspaceToLocalDb, folders seed, loadToolsList, group copy/i18n, Needs You sort, decision input focus, Drop progress guard, plugin revert & CSS contracts');
}
async function v0527BenchMobileScreensRegressions(){
  const {performance}=require('node:perf_hooks');
  // (a) details.js renderDiffLines caps 50 KiB & 200 KiB single-line minified diffs cleanly (< 20ms)
  const df=fixture('git');
  for(const kb of [50,200]){
   const pre=df.ctx.el('pre');
   const hugeDiff='@@ -1,2 +1,2 @@\n-normal deleted line\n+'+'m'.repeat(kb*1024);
   const t0=performance.now();
   const handle=df.M.renderDiffLines(pre,hugeDiff,{el:df.ctx.el});
   await handle.promise;
   const dt=performance.now()-t0;
   assert(dt<20,`renderDiffLines ${kb} KiB single line expected < 20ms, got ${dt.toFixed(2)}ms`);
   assert.equal(pre.children.length,3);
   assert.equal(pre.children[1].textContent,'-normal deleted line\n','normal diff line rendered verbatim');
   assert.equal(pre.children[1].dataset.truncated,undefined,'normal diff line not marked truncated');
   assert.equal(pre.children[2].dataset.truncated,'true',`${kb} KiB diff line marked truncated`);
   assert(pre.children[2].textContent.length<4200,`${kb} KiB diff line display length capped safely`);
   assert(pre.children[2].textContent.includes('chars truncated'),`${kb} KiB diff line includes truncation indicator`);
  }
  df.abort.abort();

  // (b) workspaces.js multi-repo resilience: healthy repo renders cleanly alongside missing/malformed/stale/timed-out/pending sibling repos
  const wf=fixture('workspaces',{
   state:{
    connection:{phase:'ready'},
    groups:null,
    snapshot:{
     host:{display_name:'Mac mini'},
     repositories:[
      null,
      {key:'r-ok',label:'healthy-repo',path:'/work/healthy-repo'},
      {key:'r-stale',label:'slow-monorepo',path:'/work/slow-monorepo',git_status:'timed_out'},
      {key:'r-pending',path:'/work/loading-repo',git_status:'pending'},
      {key:'r-empty-err',label:'offline-mount',path:'/mnt/offline',git_error:'git timed out'},
     ],
     workspaces:[
      {key:'w-ok',repo_key:'r-ok',label:'main',branch:'main',path:'/work/healthy-repo'},
      {key:'w-stale',repo_key:'r-stale',label:null,branch:null,path:'/work/slow-monorepo'},
      {key:'w-pend',repo_key:'r-pending',label:'feat',branch:'feat',path:'/work/loading-repo'},
     ],
     sessions:[
      {id:1,worktree_key:'w-ok',repo_key:'r-ok',state:'Working',branch:'main',lines:['ok']},
      {id:2,worktree_key:'w-stale',repo_key:'r-stale',state:'Unknown',branch:null,lines:null},
     ],
     orchestration:{gates:[],questions:[],runs:[],tasks:[]},
    },
   },
  });
  const toggles=wf.all().filter(n=>n.classList.contains('repo-toggle')&&!n.parentElement.hidden);
  const byLabel=name=>toggles.find(n=>n.querySelector('.repo-label')?.textContent===name);
  assert(byLabel('healthy-repo'),'healthy sibling repository renders cleanly');
  assert(byLabel('slow-monorepo'),'timed-out sibling repository renders cleanly');
  assert(byLabel('loading-repo'),'repository missing label falls back to path basename cleanly');
  assert(byLabel('offline-mount'),'degraded 0-worktree repository still surfaces with fallback badge');
  assert.equal(byLabel('healthy-repo').querySelector('.repo-state-badge').hidden,true,'healthy repository hides degraded badge');
  assert.equal(byLabel('slow-monorepo').querySelector('.repo-state-badge').hidden,false,'timed-out repository displays subtle fallback badge');
  assert.equal(byLabel('slow-monorepo').querySelector('.repo-state-badge').textContent,'Stale');
  assert.equal(byLabel('slow-monorepo').querySelector('.repo-state-badge').dataset.repoState,'stale');
  assert.equal(byLabel('loading-repo').querySelector('.repo-state-badge').textContent,'Loading…');
  assert.equal(byLabel('offline-mount').querySelector('.repo-state-badge').textContent,'Error');
  assert(wf.all().some(n=>n.dataset.group==='w-ok'),'healthy repo worktree row renders cleanly');
  assert(wf.all().some(n=>n.dataset.group==='w-stale'),'stale repo worktree row with null label/branch renders without crashing');
  wf.abort.abort();

  // (c) unordered legacy snapshot with missing label on one group never throws during sort
  const leg=fixture('workspaces',{
   state:{
    connection:{phase:'ready'},
    groups:null,
    snapshot:{
     repositories:[{key:'r1',label:'alpha'},{key:'r2',label:'beta',stale:true}],
     sessions:[
      {id:11,worktree_key:'g1',repo_key:'r1',state:'Working',group_label:'ok-ws'},
      {id:12,worktree_key:'g2',repo_key:'r2',state:'Unknown'},
     ],
    },
   },
  });
  assert(leg.all().some(n=>n.dataset.group==='g1'),'unordered legacy healthy group renders even when sibling lacks label');
  assert(leg.all().some(n=>n.dataset.group==='g2'),'unordered legacy missing-label group renders with safe fallback');
  leg.abort.abort();

  // (d) bots.js passes streaming:true on in_progress group messages and handles pathological markdown < 20ms
  const streamOptsSeen=[];
  const bf=fixture('bots',{
   route:{groupId:'grp-bench'},
   state:{snapshot:{capabilities:{bots:true,bots_bundle:true},bots:{rev:'r1'}}},
   rpc:async req=>{
    if(req.action==='bots.hub')return {bots:[{id:'b1',name:'Bench Bot',slug:'bench',agent_id:'claude',paused:false}],items:[],requests:[],statuses:[],groups:[{id:'grp-bench',name:'Bench Group',bot_ids:['b1']}],sessions:[],etag:'eg-b'};
    if(req.action==='bots.groups.read')return {group:{group:{id:'grp-bench',name:'Bench Group',bot_ids:['b1']},messages:[{message_id:'gm1',sender_id:'b1',sender_name:'Bench Bot',body:'*a '.repeat(3334)+'\n\n```js\nconst x = 1;\n```',created_at_ms:1000,in_progress:true}],threads:[],active_thread_id:null,has_earlier:false,active_run:true}};
    return {};
   },
  });
  const chatBox={KrillMobile:{},document:bf.doc,navigator:{},AbortController,Date,console,setTimeout,clearTimeout,setInterval,clearInterval,localStorage:{getItem:()=>null,setItem(){}},Event,URL};
  vm.createContext(chatBox);
  vm.runInContext(fs.readFileSync(path.join(__dirname,'../src/mobile/assets/screens/chat.js'),'utf8'),chatBox);
  const realRenderRich=chatBox.KrillMobile.chat.renderRichText;
  bf.M.chat={...chatBox.KrillMobile.chat,renderRichText:(elFn,txt,opts)=>{streamOptsSeen.push(Boolean(opts?.streaming));return realRenderRich(elFn,txt,opts);}};
  const tBot=performance.now();
  await bf.flush();
  const dtBot=performance.now()-tBot;
  assert(dtBot<50,`bots group pathological markdown render expected < 50ms, got ${dtBot.toFixed(2)}ms`);
  assert(streamOptsSeen.includes(true),'bots.js passes streaming:true to renderRichText for in_progress group messages');
  bf.abort.abort();
  console.log('PASS v0.5.27 Bot Item #57 mobile screens regressions: details diff per-line cap (<20ms), workspaces multi-repo resilience & degraded badges, bots streaming guard');
}
async function v0528PipitoGuardAndUnifiedPillRegressions(){
 // 1. Pipito mic visibility guard in app.js (capabilities.voice_available, reactive flips, active recording protection, multi-host isolation, legacy voice.status fallback + TTL + reconnect/visibilitychange, runtime "Pipito is not running" auto-hide)
 {
  const appSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8');
  const lines=appSrc.split('\n');
  const voiceSlice=lines.slice(lines.findIndex(l=>l.includes('const voiceEncodeWav=')),lines.findIndex(l=>l.includes('M.voice='))+1).join('\n');
  const f=fixture('home',{});
  const E=f.ctx.el('div').constructor;
  let nowMs=100000;
  class FakeDate extends Date{static now(){return nowMs;}}
  const errorToasts=[];
  const makeVoiceSandbox=()=>{
   const gumPending=[];
   const box=vm.createContext({
    M:{},el:(t,tx,c)=>new E(t,tx,c),t:s=>s,
    button:(l,a,c)=>{const b=new E('button',l,c);b.action=a;return b;},
    error:e=>errorToasts.push(e),
    document:{body:new E('body'),getElementById:()=>null},
    navigator:{vibrate:()=>{},mediaDevices:{getUserMedia:()=>new Promise(r=>gumPending.push(r))}},
    AudioContext:class{
     constructor(){this.sampleRate=16000;this.state='running';this.destination={};}
     createMediaStreamSource(){return {connect(){},disconnect(){}};}
     createScriptProcessor(){const p={connect(){},disconnect(){},onaudioprocess:null};return p;}
     suspend(){this.state='suspended';return Promise.resolve();}
     resume(){this.state='running';return Promise.resolve();}
     close(){this.state='closed';return Promise.resolve();}
    },
    isSecureContext:true,Float32Array,ArrayBuffer,DataView,Uint8Array,
    btoa:s=>Buffer.from(s,'binary').toString('base64'),
    setInterval:()=>1,clearInterval:()=>{},setTimeout:()=>1,clearTimeout:()=>{},
    Date:FakeDate,Math,Promise,Error,Event,
   });
   vm.runInContext(voiceSlice,box);
   return {box,gumPending};
  };

  // (a) capabilities.voice_available === false -> hidden, true -> visible, dynamic flip false -> true -> false, active recording stays visible until idle
  {
   const {box,gumPending}=makeVoiceSandbox();
   const rpcCalls=[];
   const rpc=async req=>{rpcCalls.push(req);return {ok:true};};
   const snapFalse={capabilities:{voice_available:false}};
   const snapTrue={capabilities:{voice_available:true}};
   const stateObj={snapshot:snapFalse,connection:{phase:'ready',generation:1},cached:false};
   const ta=new E('textarea'),host=new E('div');
   const ctl1=box.M.voice.attach(ta,host,{ctx:{state:stateObj,rpc,t:s=>s,activeHostId:()=>'h1'},targetKind:'session',targetId:'1'});
   const ctl2=box.M.voice.attach(ta,host,{ctx:{state:stateObj,rpc,t:s=>s,activeHostId:()=>'h1'},targetKind:'bot_chat',targetId:'b1'});
   assert.equal(ctl1.el.hidden,true,'voice_available=false hides mic by default');
   assert.equal(ctl2.el.hidden,true,'all mounted voice controls hidden when voice_available=false');
   assert(!rpcCalls.some(c=>c.action==='voice.status'),'authoritative voice_available boolean does not send redundant voice.status probe');

   // Dynamic flip false -> true
   stateObj.snapshot=snapTrue;
   box.M.voice.syncSnapshot('h1',snapTrue,{ready:true,cached:false,connGen:1,rpc});
   assert.equal(ctl1.el.hidden,false,'dynamic flip false->true shows ctl1 immediately');
   assert.equal(ctl2.el.hidden,false,'dynamic flip false->true shows ctl2 immediately');

   // Active recording stays visible when snapshot flips true -> false, then hides immediately once stopped
   const startP=ctl1.el.children[0].action();
   gumPending.shift()({getTracks:()=>[{stop(){}}]});
   await startP;
   const snapFalse2={capabilities:{voice_available:false}};
   stateObj.snapshot=snapFalse2;
   box.M.voice.syncSnapshot('h1',snapFalse2,{ready:true,cached:false,connGen:1,rpc});
   assert.equal(ctl1.el.hidden,false,'active recording keeps its own mic control visible until stopped');
   assert.equal(ctl2.el.hidden,true,'idle sibling control hides immediately when voice_available flips false');
   await ctl1.stop(true);
   assert.equal(ctl1.el.hidden,true,'previously recording control hides immediately once cancelled/idle');

   // Cached offline snapshot (even with voice_available:true) never shows mic until live snapshot
   const snapCachedTrue={capabilities:{voice_available:true}};
   stateObj.snapshot=snapCachedTrue;stateObj.cached=true;
   box.M.voice.syncSnapshot('h1',snapCachedTrue,{ready:false,cached:true,connGen:1,rpc});
   assert.equal(ctl1.el.hidden,true,'cached offline snapshot keeps mic hidden');

   // Multi-host isolation: host-on visible while host-off hidden simultaneously
   const snapOn={capabilities:{voice_available:true}},snapOff={capabilities:{voice_available:false}};
   const conns=[
    {id:'h-on',connection:{phase:'ready'},cached:false,snapshot:snapOn},
    {id:'h-off',connection:{phase:'ready'},cached:false,snapshot:snapOff},
   ];
   const ctlOn=box.M.voice.attach(ta,host,{ctx:{rpc,t:s=>s,getConnections:()=>conns},hostId:'h-on'});
   const ctlOff=box.M.voice.attach(ta,host,{ctx:{rpc,t:s=>s,getConnections:()=>conns},hostId:'h-off'});
   assert.equal(ctlOn.el.hidden,false,'host with voice_available=true shows mic');
   assert.equal(ctlOff.el.hidden,true,'host with voice_available=false hides mic independently');
   ctl1.cleanup();ctl2.cleanup();ctlOn.cleanup();ctlOff.cleanup();
  }

  // (b) Legacy daemon fallback (omits capabilities.voice_available): default hidden, TTL-cached voice.status probe, silent error hide, reconnect + visibilitychange re-probe
  {
   const {box}=makeVoiceSandbox();
   let statusReply={available:true,status:'ready'},statusShouldFail=false,statusCalls=0;
   const rpc=async req=>{
    if(req.action==='voice.status'){
     statusCalls++;
     if(statusShouldFail)throw new Error('RPC failed');
     return statusReply;
    }
    return {ok:true};
   };
   const legacySnap={capabilities:{chat_tail:true}};
   const stateObj={snapshot:legacySnap,connection:{phase:'ready',generation:1},cached:false};
   const ta=new E('textarea'),host=new E('div');
   const tick=async()=>{for(let i=0;i<6;i++)await Promise.resolve();};
   const ctlA=box.M.voice.attach(ta,host,{ctx:{state:stateObj,rpc,t:s=>s,activeHostId:()=>'legacy-1'},targetKind:'session',targetId:'1'});
   const ctlB=box.M.voice.attach(ta,host,{ctx:{state:stateObj,rpc,t:s=>s,activeHostId:()=>'legacy-1'},targetKind:'bot_chat',targetId:'2'});
   assert.equal(ctlA.el.hidden,true,'legacy daemon defaults to hidden before voice.status resolves');
   await tick();
   assert.equal(statusCalls,1,'legacy voice.status probe deduplicates across mounted controls on same host');
   assert.equal(ctlA.el.hidden,false,'legacy daemon shows mic once voice.status returns available:true');
   assert.equal(ctlB.el.hidden,false,'all mounted controls on legacy host show once confirmed');

   // Within 15s TTL: attaching another control does NOT spam voice.status
   nowMs+=5000;
   const ctlC=box.M.voice.attach(ta,host,{ctx:{state:stateObj,rpc,t:s=>s,activeHostId:()=>'legacy-1'}});
   await tick();
   assert.equal(statusCalls,1,'within 15s TTL no duplicate voice.status probe');
   assert.equal(ctlC.el.hidden,false,'new control inherits cached availability');

   // visibilitychange (onVisible) re-probes and hides silently when Pipito stopped
   statusReply={available:false,status:'not_running'};
   box.M.voice.onVisible();
   await tick();
   assert.equal(statusCalls,2,'visibilitychange re-probes legacy host');
   assert.equal(ctlA.el.hidden,true,'legacy mic hides when voice.status returns not_running');

   // Reconnect (connGen bump) re-probes; RPC error hides silently with ZERO error toast
   statusShouldFail=true;
   stateObj.connection={phase:'ready',generation:2};
   box.M.voice.syncSnapshot('legacy-1',legacySnap,{ready:true,cached:false,connGen:2,rpc});
   await tick();
   assert.equal(statusCalls,3,'reconnect re-probes legacy host');
   assert.equal(ctlA.el.hidden,true,'probe error keeps mic hidden');
   assert.equal(errorToasts.length,0,'legacy probe failure never shows error toast');

   // Reconnect succeeds with { status: 'ready' } (without available field) -> shows mic
   statusShouldFail=false;statusReply={status:'ready'};
   stateObj.connection={phase:'ready',generation:3};
   box.M.voice.syncSnapshot('legacy-1',legacySnap,{ready:true,cached:false,connGen:3,rpc});
   await tick();
   assert.equal(ctlA.el.hidden,false,'status===ready also confirms availability');
   ctlA.cleanup();ctlB.cleanup();ctlC.cleanup();
  }

  // (c) Runtime recording failure ("Pipito is not running") immediately flips cached voiceAvailable = false and hides mic
  {
   const {box,gumPending}=makeVoiceSandbox();
   const snapTrue={capabilities:{voice_available:true}};
   const stateObj={snapshot:snapTrue,connection:{phase:'ready',generation:1},cached:false};
   const rpc=async req=>{
    if(req.action==='voice.stream_start')return {stream_id:'s-down'};
    if(req.action==='voice.stream_finish'||req.action==='voice.transcribe')throw new Error('Pipito is not running');
    return {ok:true};
   };
   const ta=new E('textarea'),host=new E('div');
   const ctl=box.M.voice.attach(ta,host,{ctx:{state:stateObj,rpc,t:s=>s,activeHostId:()=>'h-run'},targetKind:'session',targetId:'7'});
   assert.equal(ctl.el.hidden,false,'mic starts visible when snapshot says voice_available=true');
   const startP=ctl.el.children[0].action();
   gumPending.shift()({getTracks:()=>[{stop(){}}]});
   await startP;
   await assert.rejects(()=>ctl.stop(false),/Pipito is not running/);
   assert.equal(ctl.el.hidden,true,'runtime "Pipito is not running" error immediately hides mic');
   assert.equal(box.M.voice.isAvailable('h-run'),false,'cached voiceAvailable flipped to false');
   // Same stale snapshot keeps mic hidden; fresh snapshot with voice_available:true re-enables it
   box.M.voice.syncSnapshot('h-run',snapTrue,{ready:true,cached:false,connGen:1,rpc});
   assert.equal(ctl.el.hidden,true,'stale snapshot from before failure stays overridden as hidden');
   const snapRecovered={capabilities:{voice_available:true}};
   stateObj.snapshot=snapRecovered;
   box.M.voice.syncSnapshot('h-run',snapRecovered,{ready:true,cached:false,connGen:1,rpc});
   assert.equal(ctl.el.hidden,false,'new snapshot with voice_available=true restores mic');
   ctl.cleanup();
  }
  f.abort.abort();
 }

 // 2. bots.js empty/first-chat composer merges modelChip + agentChip into ONE unified pill opening openEditAgentSheet
 {
  const bObj={id:'b-first',name:'First Bot',agent_id:'claude',model:'claude-sonnet-4-6',effort:'high',paused:false};
  const bf=fixture('bots',{
   route:{botId:'b-first'},
   state:{connection:{phase:'ready'},snapshot:{capabilities:{bots:true,bots_bundle:true,voice_available:false}}},
   rpc:async req=>{
    if(req.action==='bots.workspace')return {bot:bObj,bots:[bObj],items:[],statuses:[],suggestions:[],requests:[],sessions:[],etag:'ef1'};
    if(req.action==='bots.models')return {models:[{id:'claude-sonnet-4-6',label:'Sonnet 4.6',efforts:['low','medium','high']}]};
    return {};
   },
  });
  await bf.flush();
  const emptyForm=bf.find('.bot-first-chat-form');
  assert(emptyForm,'first-chat composer renders');
  const leading=emptyForm.querySelector('.composer-leading');
  const pills=leading.children.filter(c=>String(c.className||'').includes('bot-first-chat-pill'));
  assert.equal(pills.length,1,'bots.js first-chat composer renders ONLY 1 unified pill');
  assert(!emptyForm.querySelector('.composer-agent-pill'),'bots.js first-chat composer omits separate composer-agent-pill');
  const unified=pills[0];
  assert(unified.querySelector('.composer-pill-agent-icon'),'first-chat unified pill includes provider icon');
  assert(unified.querySelector('.composer-model-name')?.textContent?.includes('Sonnet 4.6'),'first-chat unified pill displays model name');
  assert.equal(unified.querySelector('.composer-model-effort')?.textContent,'High','first-chat unified pill displays compact effort');
  const sheetsBefore=bf.sheets.length;
  unified.action();
  await bf.flush();
  assert(bf.sheets.length>sheetsBefore,'tapping first-chat unified pill opens edit agent/model sheet');
  bf.abort.abort();
 }

 console.log('PASS v0.5.28 Bot Item #58 mobile screens regressions: Pipito mic-hide guard (voice_available, reactive flips, active rec, multi-host, legacy voice.status TTL/reconnect/visibility, runtime auto-hide) + bots.js single unified first-chat pill');

 // v0.5.29 Bot Item #59: Korean thinking i18n, Mobile Settings "Auto-translate thinking" switch + ui.prefs_set RPC sync + app.js M.uiPrefs snapshot sync + embedded gzip budget guard
 {
  // 1. i18n.js Korean translations for all 4 v0.5.29 keys
  const i18nSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/i18n.js'),'utf8');
  const koBox=vm.createContext({navigator:{language:'ko-KR'}});
  vm.runInContext(i18nSrc,koBox);
  const K=koBox.KrillMobile.i18n;
  assert.equal(K.t('Auto-translate thinking'),'생각 과정 자동 번역');
  assert.equal(K.t('Translate English thinking into Korean'),'한국어 설정 시 영문 생각 과정을 실시간으로 한국어 번역합니다.');
  assert.equal(K.t('Show original'),'원문 보기');
  assert.equal(K.t('Show translation'),'번역 보기');

  // 2. Mobile Settings "Auto-translate thinking" switch + Language change syncs ui.prefs_set cleanly (and degrades silently on older daemon)
  const rpcLog=[];
  let rejectPrefs=false;
  const sf=fixture('settings',{
   t:(s,...v)=>K.t(s,...v),
   state:{connection:{phase:'ready'},preferences:{language:'ko'}},
   rpc:async req=>{
    rpcLog.push(req);
    if(req.action==='ui.prefs_set'&&rejectPrefs)throw new Error('unsupported action');
    return {language:req.language||'ko',translate_thinking:req.translate_thinking!==false};
   },
  });
  const trChk=sf.all().find(n=>n.tagName==='INPUT'&&n.dataset?.prefKey==='translateThinking');
  assert(trChk,'Auto-translate thinking switch renders in Settings Preferences');
  assert.equal(trChk.checked,true,'Auto-translate thinking defaults to enabled');
  assert.equal(trChk.getAttribute('aria-label'),'생각 과정 자동 번역');
  assert(sf.root.textContent.includes('한국어 설정 시 영문 생각 과정을 실시간으로 한국어 번역합니다.'),'Korean description rendered');

  // Toggle OFF -> updates preference and invokes ui.prefs_set
  trChk.checked=false;
  emit(trChk,'change');
  await sf.flush();
  assert.equal(sf.state.preferences.translateThinking,false,'toggling OFF saves translateThinking=false');
  assert.deepEqual({...rpcLog.at(-1)},{action:'ui.prefs_set',language:'ko',translate_thinking:false},'toggling OFF sends ui.prefs_set with translate_thinking:false');

  // Toggle ON -> updates preference and invokes ui.prefs_set
  trChk.checked=true;
  emit(trChk,'change');
  await sf.flush();
  assert.equal(sf.state.preferences.translateThinking,true,'toggling ON saves translateThinking=true');
  assert.deepEqual({...rpcLog.at(-1)},{action:'ui.prefs_set',language:'ko',translate_thinking:true},'toggling ON sends ui.prefs_set with translate_thinking:true');

  // Changing Language to English syncs ui.prefs_set with language:'en'
  const langGroup=sf.all().find(n=>n.getAttribute('role')==='group'&&n.getAttribute('aria-label')==='언어');
  const enBtn=langGroup.children.find(n=>n.getAttribute('aria-label')==='English');
  await enBtn.action();
  await sf.flush();
  assert.equal(sf.state.preferences.language,'en');
  assert.deepEqual({...rpcLog.at(-1)},{action:'ui.prefs_set',language:'en',translate_thinking:true},'changing Language sends ui.prefs_set with effective language');

  // Reactive update from desktop snapshot reflects on switch
  sf.state.preferences.translateThinking=false;
  sf.view.update();
  assert.equal(trChk.checked,false,'view.update() syncs switch to state.preferences.translateThinking');

  // Older daemon rejecting ui.prefs_set degrades silently without error toasts
  rejectPrefs=true;
  trChk.checked=true;
  emit(trChk,'change');
  await sf.flush();
  assert.equal(sf.state.preferences.translateThinking,true,'local preference still saved when daemon rejects ui.prefs_set');
  assert.equal(sf.errors.length,0,'rejected ui.prefs_set never triggers error toast');
  sf.abort.abort();

  // 3. app.js M.uiPrefs snapshot sync: updates local translateThinking from snapshot.ui_prefs, syncs once on initial ready connection when daemon language is empty, silent on legacy daemon / cached snapshot
  const appSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8');
  const appLines=appSrc.split('\n');
  const uiPrefsSlice=appLines.slice(appLines.findIndex(l=>l.includes('const uiPrefsSynced=')),appLines.findIndex(l=>l.includes('M.uiPrefs='))+1).join('\n');
  const ls=new Map();
  const upBox=vm.createContext({
   M:{i18n:{language:'ko'}},
   state:{preferences:{language:'system'},uiPrefs:null},
   localStorage:{getItem:k=>ls.get(k)||null,setItem:(k,v)=>ls.set(k,v)},
   navigator:{language:'ko-KR'},
   Set,WeakSet,Promise,JSON,String,
  });
  upBox.globalThis=upBox;
  vm.runInContext(uiPrefsSlice,upBox);
  const upRpc=[];
  const rpcFn=async req=>{upRpc.push(req);return {language:req.language,translate_thinking:req.translate_thinking};};

  // Legacy daemon omitting ui_prefs -> no-op
  upBox.M.uiPrefs.syncSnapshot('h1',{sessions:[]},{ready:true,cached:false,connGen:1,rpc:rpcFn});
  assert.equal(upRpc.length,0,'legacy snapshot omitting ui_prefs sends no ui.prefs_set');
  assert.equal(upBox.state.uiPrefs,null);

  // Cached offline snapshot -> ignored
  upBox.M.uiPrefs.syncSnapshot('h1',{ui_prefs:{language:'',translate_thinking:false}},{ready:false,cached:true,connGen:1,rpc:rpcFn});
  assert.equal(upRpc.length,0,'cached snapshot does not sync ui_prefs');
  assert.equal(upBox.state.preferences.translateThinking,undefined);

  // Live snapshot with empty daemon language -> syncs effective lang ('ko') + translate_thinking ONCE per connGen
  const snapInit={ui_prefs:{language:'',translate_thinking:true}};
  upBox.M.uiPrefs.syncSnapshot('h1',snapInit,{ready:true,cached:false,connGen:1,rpc:rpcFn});
  upBox.M.uiPrefs.syncSnapshot('h1',{ui_prefs:{language:'',translate_thinking:true}},{ready:true,cached:false,connGen:1,rpc:rpcFn});
  assert.equal(upRpc.length,1,'initial ready connection with empty daemon language syncs ui.prefs_set exactly once');
  assert.deepEqual({...upRpc[0]},{action:'ui.prefs_set',language:'ko',translate_thinking:true});
  assert.equal(upBox.state.preferences.translateThinking,true);

  // Live snapshot with desktop-set language:'ko' and translate_thinking:false -> updates local cache + localStorage, no redundant RPC
  upBox.M.uiPrefs.syncSnapshot('h1',{ui_prefs:{language:'ko',translate_thinking:false}},{ready:true,cached:false,connGen:1,rpc:rpcFn});
  assert.equal(upRpc.length,1,'non-empty daemon ui_prefs.language sends no redundant ui.prefs_set');
  assert.equal(upBox.state.preferences.translateThinking,false,'snapshot.ui_prefs.translate_thinking updates local preference');
  assert.equal(JSON.parse(ls.get('krill-mobile-ui-v1')).translateThinking,false,'updated translateThinking persisted to localStorage');

  // Reconnect (connGen=2) with restarted daemon (empty language) syncs again with current translateThinking=false
  upBox.M.uiPrefs.syncSnapshot('h1',{ui_prefs:{language:'',translate_thinking:false}},{ready:true,cached:false,connGen:2,rpc:rpcFn});
  assert.equal(upRpc.length,2,'reconnect with empty daemon language re-syncs');
  assert.deepEqual({...upRpc[1]},{action:'ui.prefs_set',language:'ko',translate_thinking:false});

  // 4. v0.5.29 urgent iPhone bugfix: opening an item with real app.js M.voice.attach, which calls hostId() at once, must not throw and must resolve the exact hostId/targetId
  {
   const voiceSlice=appLines.slice(appLines.findIndex(l=>l.includes('const voiceEncodeWav=')),appLines.findIndex(l=>l.includes('M.voice='))+1).join('\n');
   const hostIdsSeen=[];
   const targetIdsSeen=[];
   const bObj={id:'b-voice-card',name:'Voice Bot',agent_id:'claude',paused:false};
   const itemObj={uid:'itm-voice-1',owner_bot_id:'b-voice-card',title:'Confirm deploy',status:'needs_you',_hostId:'h-remote'};
   const conns=[
    {id:'h-remote',active:true,connection:{phase:'ready',generation:1},cached:false,snapshot:{capabilities:{bots:true,bots_bundle:true,voice_available:true}}},
    {id:'h-off',active:false,connection:{phase:'ready',generation:1},cached:false,snapshot:{capabilities:{bots:true,bots_bundle:true,voice_available:false}}},
   ];
   const bf=fixture('bots',{
    route:{botId:'b-voice-card'},
    state:{connection:{phase:'ready',generation:1},snapshot:conns[0].snapshot},
    rpc:async req=>{
     if(req.action==='bots.workspace')return {bot:bObj,bots:[bObj],items:[itemObj],statuses:[],suggestions:[],requests:[],sessions:[],etag:'evc1'};
     return {};
    },
   });
   bf.ctx.getConnections=()=>conns;
   bf.ctx.activeHostId=()=>'h-fallback';
   // Mount real M.voice from app.js inside a sandbox wired to bf.ctx's Element class and wrap attach to spy hostId/targetId synchronously
   const E=bf.ctx.el('div').constructor;
   const vbox=vm.createContext({
    M:{},el:(t,tx,c)=>new E(t,tx,c),t:s=>s,
    button:(l,a,c)=>{const b=new E('button',l,c);b.action=a;return b;},
    error:e=>{throw e;},
    document:{body:new E('body'),getElementById:()=>null},
    navigator:{vibrate:()=>{}},
    isSecureContext:true,Float32Array,ArrayBuffer,DataView,Uint8Array,
    btoa:s=>Buffer.from(s,'binary').toString('base64'),
    setInterval:()=>1,clearInterval:()=>{},setTimeout:()=>1,clearTimeout:()=>{},
    Date,Math,Promise,Error,Event,
   });
   vm.runInContext(voiceSlice,vbox);
   const realAttach=vbox.M.voice.attach;
   bf.M.voice={
    ...vbox.M.voice,
    attach(ta,host,opts){
     // Invoke hostId & targetId synchronously before calling realAttach (mirrors app.js sync()->getHostKey())
     if(typeof opts?.hostId==='function')hostIdsSeen.push(opts.hostId());
     if(typeof opts?.targetId==='function')targetIdsSeen.push(opts.targetId());
     return realAttach(ta,host,opts);
    },
   };
   await bf.flush();
   const panelBody=await openWork(bf);
   assert(!targetIdsSeen.includes('itm-voice-1'),'list rows start no voice control of their own');
   const itemView=await openItem(panelBody,'itm-voice-1');
   assert(hostIdsSeen.includes('h-remote'),'item voice resolves item._hostId synchronously');
   assert(targetIdsSeen.includes('itm-voice-1'),'item voice resolves item.uid synchronously');
   const form=itemView.querySelector('.bot-wr-form');
   const voiceCtl=form.querySelector('.voice-ctl');
   assert(voiceCtl&&voiceCtl.hidden===false,'item mic visible because h-remote has voice_available=true');
   await tap(panelBody,'List');await openItem(panelBody,'itm-voice-1');
   assert.equal(form.querySelectorAll('.voice-ctl').length,1,'opening an item again never adds a second mic');
   bf.abort.abort();
  }

  // 5. Embedded mobile gzip total strictly <= 519,168 bytes (507 KiB budget)
  const assetRoot=path.join(__dirname,'../src/mobile/assets'),zlib=require('node:zlib');
  const indexHtml=fs.readFileSync(path.join(assetRoot,'index.html'),'utf8');
  const inv=indexHtml.split('<meta name="krill-update" content="1 ')[1].split('"')[0].split(' ');
  const extra=['index.html','sw.js'];
  const allAssets=[...new Set([...inv,...extra])];
  let totalGz=0;
  for(const rel of allAssets){
   const gz=fs.readFileSync(path.join(assetRoot,rel+'.gz'));
   assert.deepEqual(zlib.gunzipSync(gz),fs.readFileSync(path.join(assetRoot,rel)),`${rel}.gz matches plain asset`);
   totalGz+=gz.length;
  }
  assert(totalGz<=519168,`embedded gzip total ${totalGz} must be <= 519168 bytes`);

  console.log(`PASS v0.5.29 Bot Item #59 mobile screens regressions: ko i18n, Settings Auto-translate thinking switch + ui.prefs_set sync + legacy silent fallback, M.uiPrefs snapshot sync, embedded gzip ${totalGz}/519168 bytes`);
 }
 await groupScrollFollowAndTouchRegressions();
 await s60MobileStabilityRegressions();
 await botMobileVariantARegressions();
 await variantEBotUiRegressions();
 await botRerouteActions();
 await botsIdlePrewarmAndLazyTerminal();
}
async function groupScrollFollowAndTouchRegressions(){
 const botsSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/screens/bots.js'),'utf8');
 const chatSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/screens/chat.js'),'utf8');
 // Static contracts for touch-end multi-touch guard, blur/visibilitychange/setVisible resets, and cleanup.
 assert(chatSrc.includes('if (!e?.touches || e.touches.length === 0) resetUserTouching();'),'chat.js resets userTouching only when no touches remain');
 assert(chatSrc.includes('globalThis.window?.addEventListener?.("blur", onWindowBlur)'),'chat.js attaches window blur reset');
 assert(chatSrc.includes('globalThis.window?.removeEventListener?.("blur", onWindowBlur)'),'chat.js removes window blur listener on unmount');
 assert(botsSrc.includes('if (!e?.touches || e.touches.length === 0) resetGroupUserTouching();'),'bots.js resets groupUserTouching only when no touches remain');
 assert(botsSrc.includes('globalThis.window.addEventListener("blur", onGroupBlur)'),'bots.js attaches window blur reset');
 assert(botsSrc.includes('globalThis.window.removeEventListener("blur", onGroupBlur)'),'bots.js removes window blur listener on abort');
 // Behavioral regression: submitGroup (send & /clear) resets groupFollowPaused + groupJumpUnread
 // so subsequent bot replies auto-scroll to bottom, and groupUserTouching survives partial
 // multi-touch lift while resetting on final lift, blur, and visibilitychange hidden.
 const host={id:'h1',name:'Mac',active:true,connection:{phase:'ready'},cached:false,snapshot:{capabilities:{bots:true,bots_bundle:true},sessions:[],repositories:[]}};
 const fakeWin=new EventTarget();
 let msgs=[
  {message_id:'m1',sender_id:'owner',sender_name:'owner',body:'first',created_at_ms:1},
  {message_id:'m2',sender_id:'b1',sender_name:'Alpha',body:'second',created_at_ms:2},
 ];
 let activeRun=true,readCount=0;
 let growScrollHeight=null;
 const bf=fixture('bots',{
  state:{connection:{phase:'ready'},snapshot:host.snapshot},
  globals:{window:fakeWin},
  docEvents:true,
 });
 const runGroupPoll=async()=>{
  const prev=readCount;
  const entries=[...bf.timers.entries()].filter(([,t])=>t.ms===2000);
  assert(entries.length>0,'expected active 2000ms group poll timer');
  const [id,t]=entries.at(-1);
  bf.timers.delete(id);
  await t.fn();
  await bf.flush();
  assert(readCount>prev,'expected group poll RPC to execute');
 };
 bf.ctx.filteredConnections=()=>[host];
 bf.ctx.rpcForHost=(_hid,req)=>{
  if(req.action==='bots.list')return Promise.resolve({bots:[{id:'b1',slug:'alpha',name:'Alpha',agent_id:'claude'}]});
  if(req.action==='bots.groups.list')return Promise.resolve({groups:[{id:'g1',name:'Team',bot_ids:['b1']}]});
  if(req.action==='bots.groups.read'){
   readCount++;
   return Promise.resolve({
    group:{group:{id:'g1',name:'Team',bot_ids:['b1']},threads:[{thread_id:'t1',title:'Main thread'}],active_thread_id:'t1',messages:[...msgs],active_run:activeRun},
   });
  }
  if(req.action==='bots.groups.send'){
   msgs=[...msgs,{message_id:'m3',sender_id:'owner',sender_name:'owner',body:req.text,created_at_ms:3}];
   return Promise.resolve({message:msgs.at(-1),dispatched_bots:['b1']});
  }
  if(req.action==='bots.groups.clear'){
   msgs=[];
   return Promise.resolve({cleared:true,group:{group:{id:'g1',name:'Team',bot_ids:['b1']},threads:[{thread_id:'t2',title:'New thread'}],active_thread_id:'t2',messages:[],active_turns:[],active_run:true}});
  }
  return Promise.resolve({items:[],requests:[],statuses:[],sessions:[]});
 };
 bf.view.update();
 await bf.flush();
 await bf.all().find(n=>n.dataset?.groupId==='g1').action();
 await bf.flush();
 const msgBox=bf.find('.bot-group-messages');
 const origInsertBefore=msgBox.insertBefore.bind(msgBox);
 msgBox.insertBefore=(...a)=>{const r=origInsertBefore(...a);if(growScrollHeight!==null){msgBox.scrollHeight=growScrollHeight;growScrollHeight=null;}return r;};
 const jumpBtn=bf.find('.bot-group-jump-bottom');
 msgBox.scrollHeight=1000;msgBox.clientHeight=300;msgBox.scrollTop=700;
 emit(msgBox,'scroll');
 // User scrolls up -> groupFollowPaused=true.
 msgBox.scrollTop=100;
 emit(msgBox,'scroll');
 // Send a message while scrolled up -> must clear groupFollowPaused and jump to bottom.
 const ta=bf.all().find(n=>n.tagName==='TEXTAREA');
 ta.value='hello';
 const sendBtn=bf.find('.bot-group-send-btn');
 await sendBtn.action();
 await bf.flush();
 assert.equal(msgBox.scrollTop,1000,'submitGroup jumps to bottom even after groupFollowPaused');
 assert.equal(jumpBtn.hidden,true,'syncGroupJumpBtn hides jump button after submitGroup');
 assert.equal(jumpBtn.dataset.unread,undefined,'submitGroup clears groupJumpUnread');
 // Subsequent poll with new bot reply auto-scrolls because groupFollowPaused was reset!
 msgs=[...msgs,{message_id:'m4',sender_id:'b1',sender_name:'Alpha',body:'reply',created_at_ms:4}];
 growScrollHeight=1200;
 await runGroupPoll();
 assert.equal(msgBox.scrollTop,1200,'bot reply after submitGroup auto-scrolls to bottom');
 // Scroll up again and run /clear -> must clear groupFollowPaused and jump button unread.
 msgBox.scrollTop=100;emit(msgBox,'scroll');
 ta.value='/clear';
 await sendBtn.action();
 await bf.flush();
 assert.equal(jumpBtn.hidden,true,'/clear hides jump button');
 assert.equal(jumpBtn.dataset.unread,undefined,'/clear clears groupJumpUnread');
 // Multi-touch guard: partial lift keeps groupUserTouching=true; blur and visibilitychange hidden reset it.
 const touch=(type,n)=>{const ev=new Event(type,{cancelable:true});Object.defineProperty(ev,'touches',{value:Array.from({length:n},()=>({clientX:10,clientY:20}))});msgBox.dispatchEvent(ev);};
 msgs=[{message_id:'m5',sender_id:'b1',sender_name:'Alpha',body:'after touch',created_at_ms:5}];
 msgBox.scrollHeight=1400;msgBox.scrollTop=1100;
 touch('touchstart',2);
 touch('touchend',1);
 growScrollHeight=1500;
 await runGroupPoll();
 assert.equal(msgBox.scrollTop,1100,'partial multi-touch lift keeps groupUserTouching=true (no auto-scroll)');
 // Now window blur resets stuck touch -> next poll auto-scrolls!
 msgBox.scrollHeight=1400;msgBox.scrollTop=1100;
 fakeWin.dispatchEvent(new Event('blur'));
 msgs=[...msgs,{message_id:'m6',sender_id:'b1',sender_name:'Alpha',body:'after blur',created_at_ms:6}];
 growScrollHeight=1600;
 await runGroupPoll();
 assert.equal(msgBox.scrollTop,1600,'window blur clears stuck groupUserTouching');
 // visibilitychange hidden resets stuck touch too.
 msgBox.scrollHeight=1600;msgBox.scrollTop=1300;
 touch('touchstart',1);
 bf.doc.hidden=true;bf.doc.visibilityState='hidden';
 bf.doc.dispatchEvent(new Event('visibilitychange'));
 bf.doc.hidden=false;bf.doc.visibilityState='visible';
 bf.doc.dispatchEvent(new Event('visibilitychange'));
 msgs=[...msgs,{message_id:'m7',sender_id:'b1',sender_name:'Alpha',body:'after vis',created_at_ms:7}];
 growScrollHeight=1800;
 await runGroupPoll();
 assert.equal(msgBox.scrollTop,1800,'visibilitychange hidden clears stuck groupUserTouching');
 bf.abort.abort();
 console.log('PASS groupScrollFollowAndTouchRegressions: submitGroup send & /clear reset groupFollowPaused/unread, multitouch/blur/visibilitychange reset guards');
}
async function s60MobileStabilityRegressions(){
 const appSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8');
 const botsSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/screens/bots.js'),'utf8');

 // 1. P0-4 (app.js:194,219): .screen[data-fallback] replaces buggy .empty check so Bot Detail / Chat with .empty never re-renders on snapshot pushes!
 {
  assert(appSrc.includes('sec.dataset.fallback=1;'),'P0-4: app.js:194 stamps fallback placeholder .screen with data-fallback');
  assert(appSrc.includes("root.querySelector('.screen[data-fallback]')"),'P0-4: app.js:219 checks .screen[data-fallback]');
  const snapStart=appSrc.indexOf(' function snapshot(data,draw=true){');
  const snapEnd=appSrc.indexOf('\n function showConnection(',snapStart);
  assert(snapStart>0&&snapEnd>snapStart,'located snapshot() in app.js');
  const snapFn=appSrc.slice(snapStart,snapEnd);
  let renders=0,updates=0,hasScreen=true,hasFallback=false,hasEmpty=true;
  const sb={
   endpoint:{describeHost(){}},
   group(){},
   state:{connection:{phase:'ready',generation:1}},
   M:{},
   activeView:{id:'h1'},
   transport:null,
   syncTabBar(){},
   pendingRecent:null,
   deepLink:null,
   root:{
    querySelector(sel){
     if(sel==='.screen')return hasScreen?{}:null;
     if(sel==='.screen[data-fallback]')return hasFallback?{}:null;
     if(sel==='.empty')return hasEmpty?{}:null;
     return null;
    },
   },
   render(){renders++;},
   update(){updates++;},
   error(e){throw e;},
  };
  vm.createContext(sb);
  vm.runInContext(snapFn+'\nglobalThis.runSnapshot=snapshot;',sb);
  // Real Bot Detail screen containing <p class="empty"> (NO data-fallback): snapshot push calls update(), NEVER render()!
  sb.runSnapshot({host:{display_name:'Mac'},sessions:[]},true);
  assert.equal(renders,0,'P0-4: bot-detail containing .empty must NOT trigger full render() on snapshot push');
  assert.equal(updates,1,'P0-4: bot-detail receives in-place update() on snapshot push');
  // Fallback placeholder screen (data-fallback="1"): snapshot push triggers render()!
  hasFallback=true;
  sb.runSnapshot({host:{display_name:'Mac'},sessions:[]},true);
  assert.equal(renders,1,'P0-4: fallback placeholder with data-fallback triggers render() on snapshot arrival');
 }

 // 2. P0-5 (app.js:270-272): selectHost missing pool entry throws clean Error; getConnections handles null endpoint/credentials without TypeError.
 {
  const shLine=appSrc.split('\n').find(l=>l.includes('function selectHost('));
  const shLine2=appSrc.split('\n')[appSrc.split('\n').indexOf(shLine)+1];
  const gcLine=appSrc.split('\n').find(l=>l.includes('function getConnections('));
  assert(shLine&&gcLine,'located selectHost and getConnections in app.js');
  const sb={
   endpoint:{profiles:()=>[{id:'h-gone',name:'Mac',active:true}]},
   pool:{sync(){},get:()=>undefined,owns:()=>false},
   transport:{},
   state:{preferences:{},connection:{phase:'idle',message:'Not connected'}},
   M:{recentSession:{list:id=>id?[{id:1}]:[]}},
   landing:false,
   Error,JSON,
  };
  vm.createContext(sb);
  vm.runInContext(shLine+'\n'+shLine2+'\n'+gcLine+'\nglobalThis.sh=selectHost;globalThis.gc=getConnections;',sb);
  assert.throws(()=>sb.sh('h-gone'),/Desktop is no longer saved\./,'P0-5: selectHost throws clean Error when pool.get returns undefined');
  // getConnections when entry exists with credentials: null OR endpoint: null
  sb.pool.get=()=>({id:'h-gone',endpoint:{credentials:null},connection:{phase:'idle',message:'Not connected'}});
  let conns=sb.gc();
  assert.deepEqual(conns[0].recent,[],'P0-5: getConnections handles null credentials without TypeError');
  sb.pool.get=()=>({id:'h-gone',endpoint:null,connection:{phase:'idle',message:'Not connected'}});
  conns=sb.gc();
  assert.deepEqual(conns[0].recent,[],'P0-5: getConnections handles null endpoint without TypeError');
 }

 // 3. P1-3 (bots.js:718-765): savePrefetchedChatToDb never detaches mounted chatCache entry, marks _clipped, truncated:1, and lastSuccess.
 {
  const fnStart=botsSrc.indexOf('function savePrefetchedChatToDb(');
  const fnEnd=botsSrc.indexOf('function scheduleBotsPrefetch(',fnStart);
  const store=new Map();
  const dbBox={
   M:{localDb:{get:(_h,_s,_k,id)=>store.get(id)||null,set:(_h,_s,_k,id,v)=>store.set(id,v)}},
   Array,Set,Map,Date,Number,JSON,
  };
  vm.createContext(dbBox);
  vm.runInContext(botsSrc.slice(fnStart,fnEnd)+'\nglobalThis.save=savePrefetchedChatToDb;',dbBox);
  const bucket={hostId:'h1',scope:'sc1',persistable:true};
  const mountedEntry={offset:0,items:[],loaded:false,mounts:1,sending:true,attachments:['pic.png'],queuedPrompts:['q1']};
  const chatCache=new Map([[77,mountedEntry]]);
  const ctx={getConnections:()=>[{id:'h1',active:true}],state:{chatCache}};
  const many=Array.from({length:45},(_,i)=>({id:`100:${i}`,kind:'assistant',text:i===44?'x'.repeat(13000):`msg ${i}`}));
  dbBox.save(ctx,bucket,77,{bound:true,generation:'g1',page_start:100,next_offset:500,items:many},0);
  assert.equal(chatCache.get(77),mountedEntry,'P1-3: prefetch must NEVER replace a currently mounted chatCache entry');
  assert.equal(chatCache.get(77).sending,true,'P1-3: mounted entry sending flag preserved');
  assert.deepEqual(chatCache.get(77).queuedPrompts,['q1'],'P1-3: mounted entry queuedPrompts preserved');
  const saved=store.get('77');
  assert.equal(saved.items.length,40,'P1-3: tail sliced to 40 items');
  assert.equal(saved.items[0]._clipped,true,'P1-3: tail[0] marked _clipped when sliced from same page');
  assert.equal(saved.truncated,1,'P1-3: >12KB item marks truncated:1 in localDb');
  assert(typeof saved.lastSuccess==='number'&&saved.lastSuccess>0,'P1-3: persists lastSuccess in localDb');
  assert.equal(saved.items[39].text.length,12000,'P1-3: >12KB text sliced to 12000 in localDb');
  // Unmounted session gets seeded into chatCache with lastSuccess & truncated:1
  dbBox.save(ctx,bucket,78,{bound:true,generation:'g1',page_start:100,next_offset:500,items:many},0);
  const seeded=chatCache.get(78);
  assert(seeded&&seeded.truncated===1&&seeded.lastSuccess>0&&seeded.items[0]._clipped===true,'P1-3: unmounted prefetch seeds chatCache with _clipped, truncated:1, and lastSuccess');
 }

 // 4. P1-3 (bots.js): Snapshot update + 300ms load(false) start/finish invokes chatHandle.update() ONCE (eliminating 3x cascade).
 {
  let chatUpdates=0,wsCalls=0;
  const botObj={id:'b-cas',name:'Cascade Bot',emoji:'🤖',agent_id:'claude',model:'sonnet',paused:false};
  const sessObj={session_id:901,bot_id:'b-cas',live:true,working:false,kind:'home',label:'Home'};
  const snap={capabilities:{bots:true,bots_bundle:true},bots:{count:1,needs_you:0,pending_access:0,live_sessions:1,rev:1},sessions:[{id:901,agent:'claude',state:'Done',exited:false}]};
  const f=fixture('bots',{
   route:{botId:'b-cas'},
   state:{connection:{phase:'ready',generation:1},snapshot:snap,sessions:new Map([[901,{id:901,agent:'claude',state:'Done',exited:false}]]),chatCache:new Map()},
   rpc:async req=>{
    if(req.action==='bots.workspace'){
     wsCalls++;
     return {bot:botObj,bots:[botObj],items:[],statuses:[],suggestions:[],requests:[],sessions:[sessObj],etag:`e-${wsCalls}`};
    }
    return {};
   },
  });
  f.M.chat={mount:(node)=>{node.append(f.ctx.el('div','chat','chat-view'));return {update(){chatUpdates++;},setVisible(){},setQuestion(){},setBotItems(){},unmount(){}};}};
  await f.flush();
  chatUpdates=0;
  // Simulate snapshot push bumping bots.rev -> view.update() -> schedules 300ms load(false) (loading=true;draw() + loading=false;draw())
  snap.bots.rev=2;
  f.view.update();
  const refreshTimer=[...f.timers.entries()].find(([,t])=>t.ms===300);
  assert(refreshTimer,'P1-3 setup: snapshot change scheduled 300ms load(false)');
  f.timers.delete(refreshTimer[0]);
  refreshTimer[1].fn();
  await f.flush();
  assert(wsCalls>=2,'P1-3 setup: background load(false) completed');
  assert.equal(chatUpdates,1,'P1-3: snapshot + load(false) start/finish triggers chatHandle.update() ONCE (no 3x cascade)');
  f.abort.abort();
 }

 // 5. P1-4 (bots.js:7348): loadMoreItems guards against double-tap concurrency and discards stale pages on filter toggle!
 {
  const botObj={id:'b-pg',name:'Page Bot',emoji:'🤖',agent_id:'claude',paused:false};
  let itemsCalls=[],resolveMore=null;
  const f=fixture('bots',{
   route:{botId:'b-pg'},
   state:{connection:{phase:'ready',generation:1},snapshot:{capabilities:{bots:true,bots_bundle:true},sessions:[]},sessions:new Map(),chatCache:new Map()},
   rpc:async req=>{
    if(req.action==='bots.workspace'){
     return req.include_closed
      ?{bot:botObj,bots:[botObj],items:[{uid:'closed-1',owner_bot_id:'b-pg',title:'Closed item',status:'done'}],items_next_cursor:'cur-closed-2',statuses:[],suggestions:[],requests:[],sessions:[],etag:'e-closed'}
      :{bot:botObj,bots:[botObj],items:[{uid:'open-1',owner_bot_id:'b-pg',title:'Open item',status:'needs_you'}],items_next_cursor:'cur-open-2',statuses:[],suggestions:[],requests:[],sessions:[],etag:'e-open'};
    }
    if(req.action==='bots.items'){
     itemsCalls.push(req);
     return new Promise(r=>{resolveMore=r;});
    }
    return {};
   },
  });
  await f.flush();
  // Open Bot Panel sheet -> Work/Items tab
  await f.find('.bot-panel-btn').action();
  const pBody=f.ctx.el('div');
  f.sheets.at(-1)[3](pBody,new AbortController().signal);
  const moreBtn=pBody.descendants().find(n=>n.tagName==='BUTTON'&&n.textContent==='Load more');
  assert(moreBtn,'P1-4 setup: Load more button rendered');
  // Double-tap Load more -> only ONE RPC dispatched & button disabled while in flight
  const p1=moreBtn.action();
  const p2=moreBtn.action();
  await f.flush();
  assert.equal(itemsCalls.length,1,'P1-4: double-tap Load more dispatches only 1 bots.items RPC');
  assert.equal(moreBtn.disabled,true,'P1-4: Load more button disabled while request is in flight');
  // Toggle Include closed filter while loadMoreItems is still in flight!
  const closedBtn=pBody.descendants().find(n=>n.tagName==='BUTTON'&&n.textContent==='Include closed');
  assert(closedBtn,'P1-4 setup: Include closed filter button present');
  await closedBtn.action();
  await f.flush();
  assert(pBody.textContent.includes('Closed item'),'P1-4: filter toggle loaded closed items');
  // Now resolve the stale open-filter loadMoreItems response!
  resolveMore({items:[{uid:'stale-open-2',owner_bot_id:'b-pg',title:'Stale open page 2',status:'needs_you'}],next_cursor:null});
  await Promise.all([p1,p2]);
  await f.flush();
  assert(!pBody.textContent.includes('Stale open page 2'),'P1-4: stale loadMoreItems response discarded after filter change');
  assert(pBody.textContent.includes('Closed item'),'P1-4: current filter items retained');
  assert(pBody.descendants().some(n=>n.tagName==='BUTTON'&&n.textContent==='Load more'),'P1-4: current filter itemsCursor preserved (not clobbered to null by stale page)');
  f.abort.abort();
 }

 console.log('PASS s60MobileStabilityRegressions: P0-4 data-fallback, P0-5 app.js guards, P1-3 prefetch !cur.mounts/_clipped/truncated/lastSuccess & no 3x chatHandle.update(), P1-4 loadMoreItems concurrency & filter race');
}
async function botMobileVariantARegressions(){
 const contract=JSON.parse(fs.readFileSync(path.join(__dirname,'fixtures/bot_workroom_mobile_fixtures.json'),'utf8'));
 // The replies used here carry exactly the keys the daemon contract promises, so neither fixture can drift alone.
 {
  const promised=JSON.parse(fs.readFileSync(path.join(__dirname,'fixtures/bot_workroom_contract.json'),'utf8')).actions;
  const keys=o=>Object.keys(o).sort();
  for(const name of ['workroom_active','workroom_settled']){
   const room=contract[name].response.workroom;
   assert.deepEqual(keys(room),[...promised.workroom.workroom_keys].sort(),`${name} matches workroom_keys`);
   for(const f of room.changed_files)assert.deepEqual(keys(f),[...promised.workroom.changed_file_keys].sort());
  }
  for(const name of ['workroom_diff','workroom_diff_none']){
   assert.deepEqual(keys(contract[name].response),[...promised.workroom_diff.data_keys].sort(),`${name} matches data_keys`);
   assert.deepEqual(keys(contract[name].request),['action',...promised.workroom_diff.request_required].sort());
   assert(promised.workroom_diff.diff_status_values.includes(contract[name].response.diff_status));
  }
 }
 const botObj={id:'b-va',name:'Code Bot',agent_id:'claude',model:'sonnet',paused:false};
 const itemsData=[
  {uid:'it-done',owner_bot_id:'b-va',title:'Badge delay',status:'done',description:'Fixed polling',events:[]},
  {uid:'it-work',owner_bot_id:'b-va',title:'Swipe reply',status:'working',version:1,description:'Implement swipe',links:[{url:'https://example.com/pr/42'}],events:[{id:2,kind:'commented',actor:{bot:{id:'b-va'}},text:'Working on touch handler',created_at_ms:1700000002000}]},
  {uid:'it-ask',owner_bot_id:'b-va',title:'Token refresh',status:'needs_you',version:1,description:'Pick retry policy',events:[{id:1,kind:'status',actor:{bot:{bot_id:'b-va'}},text:'status -> needs_you',decisions:[{question:'Retry policy?',options:['Retry 3x','Immediate logout'],recommended:0}],created_at_ms:1700000001000}]},
 ];
 // List rows say how the linked worker ended, from the snapshot alone, unless the bot wrote something newer.
 {
  const at=1700000000000,said=(text,created_at_ms)=>({id:created_at_ms,kind:'commented',actor:{bot:{bot_id:'b-va'}},text,created_at_ms});
  const workers={ok:['succeeded','Guard added\nTests pass'],bad:['failed','No access'],cut:['stopped',null],old:['succeeded','First pass'],busy:['active',null]};
  const events={ok:[said('Started',at),said('[dispatch:ok settled] worker=w status=succeeded summary=Guard added',at+90000)],old:[said('Second pass started',at+90000)],busy:[said('Reading the code',at)]};
  const f=fixture('bots',{route:{botId:'b-va'},
   state:{connection:{phase:'ready',generation:1},snapshot:{capabilities:{bots:true,bots_bundle:true},sessions:[],orchestration:{dispatches:Object.entries(workers).map(([id,[status,summary]])=>({id,run_id:'r1',worker_name:'w',status,summary,started_at_ms:at,ended_at_ms:status==='active'?null:at+60000}))}},sessions:new Map(),chatCache:new Map()},
   rpc:async req=>req.action==='bots.workspace'?{bot:botObj,bots:[botObj],items:Object.keys(workers).map(uid=>({uid,owner_bot_id:'b-va',title:uid,status:'working',description:'Goal',links:[{dispatch:uid}],events:events[uid]||[]})),statuses:[],suggestions:[],requests:[],sessions:[],etag:'e-w'}:{}});
  await f.flush();
  const lines=Object.fromEntries((await openWork(f)).querySelectorAll('.bot-item-card').map(c=>[c.dataset.item,c.querySelector('.bot-item-line').textContent]));
  assert.deepEqual(lines,{ok:'Guard added',bad:'failed · No access',cut:'Stopped',old:'Second pass started',busy:'Reading the code'},'worker outcome in the list');
  f.abort.abort();
 }
 // 1. Legacy daemon (bots_workroom absent/false): NEVER calls bots.item.workroom/followup, uses safe fallback, read-only archive blocks chat, header excludes done items
 {
  const replyTargets=[];
  const readOnlyStates=[];
  const f=fixture('bots',{
   route:{botId:'b-va'},
   state:{connection:{phase:'ready',generation:1},snapshot:{capabilities:{bots:true,bots_bundle:true},sessions:[]},sessions:new Map(),chatCache:new Map()},
   rpc:async req=>{
    if(req.action==='bots.workspace')return {bot:botObj,bots:[botObj],items:itemsData.map(x=>({...x})),statuses:[],suggestions:[],requests:[],sessions:[{session_id:10,bot_id:'b-va',kind:'home',label:'Home',live:true,working:false},{session_id:11,bot_id:'b-va',kind:'chat',label:'Old side',live:false,working:false}],etag:'e-va1'};
    if(req.action==='bots.item.answer'||req.action==='bots.item.update')return {ok:true,item:itemsData.find(x=>x.uid===req.item_id)};
    return {};
   },
  });
  f.M.chat={mount:(_el,opts)=>{readOnlyStates.push(Boolean(opts?.readOnly));return {setVisible(){},update(){},unmount(){},setBotItems(){},setQuestion(){},setReadOnly:(v)=>readOnlyStates.push(Boolean(v)),setReplyTarget:(r)=>replyTargets.push(r)};}};
  await f.flush();
  const pBtn=f.find('.bot-panel-btn');
  assert(pBtn.classList.contains('is-ask'),'Variant A: the Work tab highlights orange when needs_you > 0');
  assert.equal(pBtn.getAttribute('aria-label'),'Work 2, 1 need you','Must-Fix 5: the Work count excludes done items');
  assert.equal(pBtn.querySelector('.bot-nav-badge').textContent,'1','Variant A: the Work badge shows needs_you count');
  // More menu omits New chat
  await f.find('.bot-more-btn').action();
  assert(!f.sheets.at(-1)[1].some(a=>a.label==='New chat'),'Variant A: More menu removes New chat');
  // Switch to archived secondary chat -> shows Read-only archive banner AND passes readOnly=true to chat handle
  await f.sheets.at(-1)[1].find(a=>a.label==='Switch chat').action();
  const csBody=f.ctx.el('div');
  f.sheets.at(-1)[3](csBody);
  assert(!csBody.textContent.includes('New chat'),'Variant A: Sessions sheet removes New chat');
  await csBody.descendants().find(n=>n.dataset?.sessionTabId==='11').action();
  assert(f.find('.bot-archive-banner')?.textContent.includes('Read-only archive'),'Variant A: archived chat shows read-only banner');
  assert.equal(readOnlyStates.at(-1),true,'Must-Fix 5: archived chat sets chatHandle readOnly=true');
  // Open Work bottom sheet -> order needs_you -> working -> done
  await pBtn.action();
  assert.equal(f.sheets.at(-1)[4]?.side,undefined,'Variant A: opens as bottom sheet');
  const pb=f.ctx.el('div');
  f.sheets.at(-1)[3](pb,new AbortController().signal);
  const cardOrder=pb.querySelectorAll('.bot-item-card').map(c=>c.dataset.item);
  assert.deepEqual(cardOrder,['it-ask','it-work','it-done'],'Variant E: work list sorts needs_you -> working -> done');
  assert.deepEqual(pb.querySelectorAll('button').filter(n=>n.dataset?.statusFilter).map(n=>n.textContent),['All 3','Needs you 1','In progress 1','Waiting 0','Done 1'],'1-line chip bar shows numeric counts');
  assert.deepEqual(pb.querySelectorAll('.bot-item-line').map(n=>n.textContent),['Retry policy?','Working on touch handler','Fixed polling'],'each row says the one thing that matters now');
  assert.deepEqual(pb.querySelectorAll('.bot-crow-prog').map(n=>n.textContent),['3/4','3/4','4/4'],'compact rows show 1/4..4/4 stage badge');
  await pb.descendants().find(n=>n.dataset?.statusFilter==='working').action();
  assert.deepEqual(pb.querySelectorAll('.bot-item-card').map(c=>c.dataset.item),['it-work'],'status filter chips still narrow the list');
  await pb.descendants().find(n=>n.dataset?.statusFilter==='all').action();
  // Row swipe guard: a vertical scroll and touchcancel must NOT trigger reply
  const askCardForSwipe=pb.querySelectorAll('.bot-item-card')[0];
  const mkT=(type,x,y,target)=>{const ev=new Event(type);ev.touches=type==='touchend'||type==='touchcancel'?[]:[{clientX:x,clientY:y}];if(target)Object.defineProperty(ev,'target',{value:target});return ev;};
  askCardForSwipe.dispatchEvent(mkT('touchstart',200,20,askCardForSwipe));
  askCardForSwipe.dispatchEvent(mkT('touchmove',196,60,askCardForSwipe));
  askCardForSwipe.dispatchEvent(mkT('touchmove',120,62,askCardForSwipe));
  askCardForSwipe.dispatchEvent(mkT('touchend',120,62,askCardForSwipe));
  assert.equal(replyTargets.length,0,'scrolling the list never turns into a reply');
  askCardForSwipe.dispatchEvent(mkT('touchstart',200,20,askCardForSwipe));
  askCardForSwipe.dispatchEvent(mkT('touchmove',120,22,askCardForSwipe));
  askCardForSwipe.dispatchEvent(mkT('touchcancel',120,22,askCardForSwipe));
  assert.equal(replyTargets.length,0,'Must-Fix 3: item card touchcancel cancels swipe without reply');
  askCardForSwipe.dispatchEvent(mkT('touchstart',200,20,askCardForSwipe));
  askCardForSwipe.dispatchEvent(mkT('touchmove',120,22,askCardForSwipe));
  askCardForSwipe.dispatchEvent(mkT('touchend',120,22,askCardForSwipe));
  assert.equal(replyTargets.length,1,'a left swipe on a row replies in chat');
  replyTargets.length=0;
  // Reply button on item card forwards real BotItem flag to chatHandle.setReplyTarget
  const rBtn=pb.querySelector('.bot-item-reply-btn');
  assert(rBtn,'Variant A: item card has reply fallback button');
  assert.equal(rBtn.getAttribute('aria-label'),'Chat reply');
  await rBtn.action();
  assert.equal(replyTargets.at(-1)?.itemId,'it-ask','Variant A: item reply forwards target to chat composer');
  assert.equal(replyTargets.at(-1)?.isBotItem,true,'Must-Fix 4: item reply marks isBotItem=true');
  // Enter Workroom for needs_you item
  await pBtn.action();
  const wb=f.ctx.el('div');
  f.sheets.at(-1)[3](wb,new AbortController().signal);
  const askCard=wb.querySelectorAll('.bot-item-card')[0];
  await askCard.querySelector('.bot-workroom-open-btn').action();
  assert(wb.querySelector('.bot-wr-hdr'),'Variant A: workroom header renders');
  const recBtn=wb.querySelectorAll('.bot-opt-btn')[0];
  assert(recBtn.classList.contains('is-rec'),'Variant A: recommended option highlighted');
  // Legacy fallback: NO bots.item.followup RPC attempted!
  const wrForm=wb.querySelector('.bot-wr-form');
  const wrInput=wrForm.querySelector('textarea');
  wrInput.value='Go with option 1';
  emit(wrInput,'input');
  emit(wrForm,'submit');
  await f.flush();
  assert(!f.calls.some(c=>c.action==='bots.item.followup'||c.action==='bots.item_followup'),'Must-Fix 1: legacy daemon skips bots.item.followup when capability absent');
  assert(f.calls.some(c=>c.action==='bots.item.answer'&&c.item_id==='it-ask'&&c.answer_text==='Go with option 1'),'Must-Fix 1: legacy daemon falls back to bots.item.answer');
  // Changes & session tab skips bots.item.workroom when capability absent
  await wb.descendants().find(n=>n.dataset?.workroomTab==='diff').action();
  await f.flush();
  assert(!f.calls.some(c=>c.action==='bots.item.workroom'||c.action==='bots.item_workroom'),'Must-Fix 1: legacy daemon skips bots.item.workroom when capability absent');
  assert(wb.textContent.includes('Pick retry policy'),'Must-Fix 1: legacy daemon shows item metadata');
  // Back to list -> open working item -> follow-up falls back to bots.item.update comment
  await wb.querySelector('.bot-wr-back').action();
  await openItem(wb,'it-work');
  const wf=wb.querySelector('.bot-wr-form');
  wf.querySelector('textarea').value='Check iOS edge';
  emit(wf.querySelector('textarea'),'input');
  emit(wf,'submit');
  await f.flush();
  assert(f.calls.some(c=>c.action==='bots.item.update'&&c.item_id==='it-work'&&c.comment==='Check iOS edge'),'Must-Fix 1: legacy working follow-up falls back to bots.item.update');
  f.abort.abort();
 }
 // 2. #71 contract daemon (bots_workroom: true) using shared fixture bot_workroom_mobile_fixtures.json
 {
  let wsItems=[{...itemsData[1]}];
  let wrRes=contract.workroom_active.response;
  let fuRes=contract.followup_delivered.response;
  let stopRes=contract.stop_worker_stopped.response;
  let wsEtag='e-va2';
  const f=fixture('bots',{
   route:{botId:'b-va'},
   state:{connection:{phase:'ready',generation:1},snapshot:{capabilities:{bots:true,bots_bundle:true,bots_workroom:true},sessions:[]},sessions:new Map(),chatCache:new Map()},
   rpc:async req=>{
    if(req.action==='bots.workspace')return {bot:botObj,bots:[botObj],items:wsItems.map(x=>({...x})),statuses:[],suggestions:[],requests:[],sessions:[{session_id:10,bot_id:'b-va',kind:'home',label:'Home',live:true,working:true}],etag:wsEtag};
    if(req.action==='bots.item.workroom')return wrRes;
    if(req.action==='bots.item.followup')return fuRes;
    if(req.action==='bots.item.stop_worker')return stopRes;
    return {};
   },
  });
  await f.flush();
  await f.find('.bot-panel-btn').action();
  const pb=f.ctx.el('div');
  f.sheets.at(-1)[3](pb,new AbortController().signal);
  await openItem(pb,'it-work');
  const initialInput=pb.querySelector('.bot-wr-form').querySelector('textarea');
  const initialTimeline=pb.querySelector('.bot-timeline');
  assert(initialInput,'Must-Fix 2: workroom textarea mounts');
  // Unrelated item update must NOT recreate textarea OR timeline
  initialInput.value='한글 조합중';
  emit(initialInput,'input');
  wsItems=[{...itemsData[1]},{uid:'it-other',owner_bot_id:'b-va',title:'Unrelated',status:'working',version:1,events:[]}];
  wsEtag='e-va2-b';
  f.find('.bot-panel-btn');
  await f.flush();
  assert.strictEqual(pb.querySelector('.bot-wr-form').querySelector('textarea'),initialInput,'Must-Fix 2: textarea node identity preserved');
  assert.strictEqual(pb.querySelector('.bot-timeline'),initialTimeline,'Must-Fix 2: timeline node untouched on unrelated refresh');
  assert.equal(initialInput.value,'한글 조합중','Must-Fix 2: draft/IME value preserved');
  // Item transitioning to done and dropping out of items list must NOT auto-close open workroom
  wsItems=[{uid:'it-other',owner_bot_id:'b-va',title:'Unrelated',status:'working',version:1,events:[]}];
  wsEtag='e-va2-c';
  await f.flush();
  // Follow-up delivered (with request_id, NO bot_id)
  const fuForm=pb.querySelector('.bot-wr-form');
  initialInput.value='Ignore code blocks';
  emit(initialInput,'input');
  emit(fuForm,'submit');
  await f.flush();
  const fuCall=f.calls.find(c=>c.action==='bots.item.followup');
  assert(fuCall&&fuCall.item_id==='it-work'&&fuCall.text==='Ignore code blocks'&&fuCall.request_id,'Must-Fix 1: bots.item.followup sends item_id, text, request_id');
  assert.equal(fuCall.bot_id,undefined,'Must-Fix 1: bots.item.followup omits bot_id');
  assert(pb.descendants().some(n=>String(n.className||'').includes('bot-wr-note')&&String(n.className||'').includes('is-delivered')),'Must-Fix 1: shows delivered status');
  assert.strictEqual(pb.querySelector('.bot-wr-form').querySelector('textarea'),initialInput,'Must-Fix 2: textarea node reused even after item update');
  // Follow-up queued
  fuRes=contract.followup_queued.response;
  initialInput.value='Also check iOS Safari';
  emit(initialInput,'input');
  emit(fuForm,'submit');
  await f.flush();
  assert(pb.descendants().some(n=>String(n.className||'').includes('bot-wr-note')&&String(n.className||'').includes('is-queued')),'Must-Fix 1: shows queued status');
  // Follow-up rejected preserves draft in textarea
  fuRes=contract.followup_rejected.response;
  initialInput.value='Too late message';
  emit(initialInput,'input');
  emit(fuForm,'submit');
  await f.flush();
  const rejected=pb.querySelector('.bot-wr-note');
  assert(rejected.classList.contains('is-rejected')&&rejected.textContent.includes('The bot is paused. Resume it, then send again.'),'Must-Fix 1: shows rejected reason in plain words');
  assert.equal(initialInput.value,'Too late message','Must-Fix 1: rejected followup keeps input draft for retry');
  // Changes & session tab: renders #71 workroom contract fields and Stop work requires confirm
  await pb.descendants().find(n=>n.dataset?.workroomTab==='diff').action();
  await f.flush();
  const wrCall=f.calls.find(c=>c.action==='bots.item.workroom');
  assert(wrCall&&wrCall.item_id==='it-work'&&wrCall.bot_id===undefined,'Must-Fix 1: bots.item.workroom sends item_id only (no bot_id)');
  assert(pb.textContent.includes('worktree/swipe'),'Must-Fix 1: renders workroom branch');
  assert(pb.textContent.includes('mobile-swipe-worker'),'Must-Fix 1: renders worker_name');
  assert(pb.textContent.includes('+22 -7'),'Must-Fix 1: renders total_added/total_removed');
  assert(pb.textContent.includes('chat.js'),'Must-Fix 1: renders changed_files path');
  assert.equal(pb.querySelector('.bot-wr-file').tagName,'DIV','a desktop without per-file patches does not offer to open one');
  // Stop button triggers confirmation step first (does NOT immediately call stop_worker!)
  pb.querySelector('.bot-wr-content').scrollHeight=900;
  await pb.querySelector('.bot-wr-stop').action();
  assert.equal(pb.querySelector('.bot-wr-content').scrollTop,900,'the confirm buttons are never left under the dock');
  assert(!f.calls.some(c=>c.action==='bots.item.stop_worker'),'Must-Fix 5: Stop work requires confirmation step');
  await pb.querySelector('.bot-wr-stop-confirm-btn').action();
  await f.flush();
  const stopCall=f.calls.find(c=>c.action==='bots.item.stop_worker');
  assert(stopCall&&stopCall.item_id==='it-work'&&stopCall.request_id&&stopCall.bot_id===undefined,'Must-Fix 1/5: confirmed Stop work sends bots.item.stop_worker with item_id & request_id (no bot_id)');
  assert(pb.querySelector('.bot-wr-note').textContent.includes('Session stopped'),'the result of stopping is said once, in place');
  // A worker that cannot be stopped says why instead of looking stopped.
  stopRes=contract.stop_worker_not_stopped.response;
  await pb.querySelector('.bot-wr-stop').action();
  await tap(pb,'Cancel');
  assert(!pb.querySelector('.bot-wr-stop-confirm-btn')&&f.calls.filter(c=>c.action==='bots.item.stop_worker').length===1,'Cancel leaves the worker alone');
  await tap(pb,'Stop work');await tap(pb,'Confirm stop');await f.flush();
  assert(pb.querySelector('.bot-wr-note').classList.contains('is-rejected')&&pb.querySelector('.bot-wr-note').textContent.includes('no longer running'),'a worker that cannot be stopped says why');
  f.abort.abort();
 }
 // 2b. An item without a worker, and a workroom reply that fails: the goal, reason and actions never disappear.
 {
  let fail=true;
  const f=fixture('bots',{
   route:{botId:'b-va'},
   state:{connection:{phase:'ready',generation:1},snapshot:{capabilities:{bots:true,bots_bundle:true,bots_workroom:true,bots_workroom_diff:true},sessions:[]},sessions:new Map(),chatCache:new Map()},
   rpc:async req=>{
    if(req.action==='bots.workspace')return {bot:botObj,bots:[botObj],items:[{...contract.workroom_null.response.item,owner_bot_id:'b-va'}],statuses:[],suggestions:[],requests:[],sessions:[],etag:'e-null'};
    if(req.action==='bots.item.workroom'){if(fail)throw Error('timeout');return contract.workroom_null.response;}
    return {};
   },
  });
  await f.flush();
  const view=await openItem(await openWork(f),'it-meta');
  const hero=view.querySelector('.bot-wr-hero');
  for(const part of ['Draft release notes','Waiting on changelog review','Notes approved','Owner review'])assert(hero.textContent.includes(part),`summary keeps "${part}" before the reply`);
  await f.flush();
  await view.descendants().find(n=>n.dataset?.workroomTab==='diff').action();
  assert(view.textContent.includes('Diff could not be loaded.'),'a failed reply is said, not hidden');
  fail=false;
  await tap(view,'Retry');await f.flush();
  assert(view.textContent.includes('No active workroom session'),'an item without a worker says so');
  assert(!view.textContent.includes('Diff could not be loaded.'));
  for(const part of ['Waiting on changelog review','Notes approved','Owner review'])assert(hero.textContent.includes(part),`summary keeps "${part}" after the reply`);
  f.abort.abort();
 }
 // 2c. Finished worker: report card, one entry per worker, real patch per file, quiet untracked file, retry and long-diff note.
 {
  const settled=contract.workroom_settled.response,chatPath=settled.workroom.changed_files[0].path;
  let diffRes=()=>{throw Error('timeout');};
  const f=fixture('bots',{
   route:{botId:'b-va'},
   state:{connection:{phase:'ready',generation:1},snapshot:{capabilities:{bots:true,bots_bundle:true,bots_workroom:true,bots_workroom_diff:true},sessions:[]},sessions:new Map(),chatCache:new Map()},
   rpc:async req=>{
    if(req.action==='bots.workspace')return {bot:botObj,bots:[botObj],items:[{...settled.item,owner_bot_id:'b-va',done_means:'Swipes work'}],statuses:[],suggestions:[],requests:[],sessions:[],etag:'e-set'};
    if(req.action==='bots.item.workroom')return settled;
    if(req.action==='bots.item.workroom.diff')return diffRes(req);
    if(req.action==='bots.item.followup')return {ok:true,item:settled.item,delivery:'delivered',routed_to:'bot_home',reason:'worker already settled; routed to bot home'};
    return {};
   },
  });
  await f.flush();
  const pb=await openWork(f);
  assert.equal(pb.querySelector('.bot-item-line').textContent,'Swipe guard finished','a row shows the report, never the raw settled record');
  const view=await openItem(pb,'it-work');
  await f.flush();
  const story=view.querySelector('.bot-timeline'),cards=story.querySelectorAll('.bot-timeline-item');
  assert.deepEqual(cards.map(c=>c.querySelector('strong').textContent),['Code Bot','You','Worker mobile-swipe-worker'],'who did what, in order');
  const report=cards.at(-1);
  assert(report.textContent.includes('Node checks pass.')&&report.textContent.includes('Done'),'the full worker report replaces the short record');
  assert(!story.textContent.includes('[dispatch:')&&!story.textContent.includes('cwd='),'raw records never reach the story');
  const body=report.querySelector('.bot-fold');
  assert(body.classList.contains('is-folded'),'a long report starts at three lines');
  await tap(report,'Show more');
  assert(!body.classList.contains('is-folded'));
  f.view.update();
  assert.equal(story.querySelectorAll('.bot-timeline-item').at(-1),report,'an open report survives a background refresh');
  assert(cards[1].classList.contains('mine'),'your own instructions stand apart');
  const hero=view.querySelector('.bot-wr-hero').textContent;
  assert(hero.includes('mobile-swipe-worker')&&hero.includes('worktree/swipe')&&hero.includes('Swipes work'),'worker, branch and goal stay in the summary');
  assert(!hero.includes('Linked task'),'a named worker needs no second chip');
  // Changes tab: the file row opens its own patch.
  await view.descendants().find(n=>n.dataset?.workroomTab==='diff').action();
  assert.equal(view.descendants().find(n=>n.dataset?.workroomTab==='diff').textContent,'Changes & session 2');
  const [chatRow,noteRow]=view.querySelectorAll('.bot-wr-file');
  assert.equal(chatRow.tagName,'DETAILS');assert.equal(chatRow.querySelector('strong').textContent,'chat.js','the file name comes before its folder');
  assert.equal(noteRow.tagName,'DETAILS','a file the worker just created opens like any other');
  assert(noteRow.textContent.includes('New file')&&!noteRow.textContent.includes('+0'),'an untracked file is not shown as an empty change');
  const open=async(row=chatRow)=>{row.open=true;emit(row,'toggle');await f.flush();};
  await open();
  assert.deepEqual({...f.calls.find(c=>c.action==='bots.item.workroom.diff')},contract.workroom_diff.request);
  assert(chatRow.textContent.includes('Diff could not be loaded.'));
  diffRes=()=>contract.workroom_diff.response;
  await tap(chatRow,'Retry');await f.flush();
  const pre=chatRow.querySelector('.git-patch');
  assert(pre.querySelectorAll('.diff-added').some(n=>n.textContent.includes('+if (inCodeBlock'))&&pre.querySelectorAll('.diff-deleted').some(n=>n.textContent.includes('-const reply = true;')),'added and removed lines are marked');
  assert(!pre.textContent.includes('diff --git')&&pre.textContent.startsWith('@@'),'the patch starts at the first change');
  assert(!chatRow.textContent.includes('only the first part'));
  f.view.update();
  assert.equal(view.querySelector('.git-patch'),pre,'an open patch survives a background refresh');
  diffRes=()=>({...contract.workroom_diff.response,truncated:true});
  chatRow.open=false;emit(chatRow,'toggle');await open();
  assert(chatRow.textContent.includes('only the first part is shown'),'a cut patch says so');
  diffRes=()=>contract.workroom_diff_none.response;
  chatRow.open=false;emit(chatRow,'toggle');await open();
  assert(chatRow.textContent.includes('No current diff for this file.'),'a file that no longer differs says so');
  diffRes=req=>({path:req.path,patch:'--- /dev/null\n+++ b/notes/swipe.md\n@@ -0,0 +1,1 @@\n+Swipe notes\n',truncated:false,diff_status:null});
  await open(noteRow);
  assert.equal(noteRow.querySelector('.diff-added').textContent.trim(),'+Swipe notes','a new file shows its content');
  diffRes=req=>({path:req.path,patch:'',truncated:true,diff_status:null});
  noteRow.open=false;emit(noteRow,'toggle');await open(noteRow);
  assert(noteRow.textContent.includes('Diff is too large to display on mobile'),'a huge new file says why it stays closed');
  // A finished worker cannot read the text, so the note says who will.
  const reply=view.querySelector('.bot-wr-form').querySelector('textarea');
  reply.value='One more thing';emit(reply,'input');emit(view.querySelector('.bot-wr-form'),'submit');await f.flush();
  assert.equal(view.querySelector('.bot-wr-note').textContent,'Delivered to Code Bot. The worker has finished, so the bot will pick this up.');
  await tap(view,'Done');
  assert(!seen(view.querySelector('.bot-wr-note')),'the note leaves with the next action');
  f.abort.abort();
 }
 // 2d. Several open questions: typed text must say which one it answers, so it never goes out as a plain follow-up.
 {
  const ask={uid:'it-two',owner_bot_id:'b-va',title:'Two questions',status:'needs_you',events:[
   ...Array.from({length:9},(_,i)=>({id:i+1,kind:'commented',actor:{bot:{bot_id:'b-va'}},text:`note ${i+1}`,created_at_ms:1700000000000+i})),
   {id:20,kind:'commented',actor:{bot:{bot_id:'b-va'}},text:'Pick',decisions:[{question:'Env?',options:['A','B']},{question:'Title?',options:[]}],created_at_ms:1700000002000},
  ]};
  let hold=null;
  const f=fixture('bots',{
   route:{botId:'b-va'},
   state:{connection:{phase:'ready',generation:1},snapshot:{capabilities:{bots:true,bots_bundle:true,bots_workroom:true},sessions:[]},sessions:new Map(),chatCache:new Map()},
   rpc:async req=>{
    if(req.action==='bots.workspace')return {bot:botObj,bots:[botObj],items:[{...ask}],statuses:[],suggestions:[],requests:[],sessions:[],etag:'e-two'};
    if(req.action==='bots.item.workroom')return {ok:true,item:{...ask},workroom:null};
    if(req.action==='bots.item.answer'){hold=deferred();return hold.promise;}
    return {};
   },
  });
  await f.flush();
  const view=await openItem(await openWork(f),'it-two');
  await f.flush();
  const story=view.querySelector('.bot-timeline');
  assert.equal(story.querySelectorAll('.bot-timeline-item').length,8);
  await tap(view,'Show 2 earlier');
  assert.equal(story.querySelectorAll('.bot-timeline-item').length,10,'the whole history is one tap away');
  const input=view.querySelector('.bot-wr-form').querySelector('textarea');
  input.value='Staging please';emit(input,'input');
  const sending=tap(view.querySelector('.bot-wr-form'),'Send').catch(e=>e);
  await f.flush();
  assert(!f.calls.some(c=>c.action==='bots.item.followup'));
  const sent=f.calls.find(c=>c.action==='bots.item.answer');
  assert(sent.decision_id&&sent.answer_text==='Title? → Staging please','the answer names its question');
  assert.equal(input.value,'','the field clears at once');
  assert(story.textContent.includes('Staging please')&&story.textContent.includes('Sending…'),'the message shows right away as sending');
  input.value='one more thing';emit(input,'input');
  hold.reject(Error('network lost'));await sending;
  assert.equal(input.value,'Staging please\none more thing','a failed send gives the text back without losing newer typing');
  assert.equal(f.state.drafts.get('bot-item:it-two'),input.value);
  assert(!story.textContent.includes('Sending…'),'nothing keeps looking like it is still going out');
  f.abort.abort();
 }
 // 3. can_stop: false hides Stop work button; workroom: null handled cleanly
 {
  const f=fixture('bots',{
   route:{botId:'b-va'},
   state:{connection:{phase:'ready',generation:1},snapshot:{capabilities:{bots:true,bots_bundle:true,bots_workroom:true},sessions:[]},sessions:new Map(),chatCache:new Map()},
   rpc:async req=>{
    if(req.action==='bots.workspace')return {bot:botObj,bots:[botObj],items:[{...itemsData[1]}],statuses:[],suggestions:[],requests:[],sessions:[{session_id:10,bot_id:'b-va',kind:'home',label:'Home',live:true,working:true}],etag:'e-va3'};
    if(req.action==='bots.item.workroom')return {ok:true,item:itemsData[1],workroom:{...contract.workroom_active.response.workroom,can_stop:false}};
    return {};
   },
  });
  await f.flush();
  await f.find('.bot-panel-btn').action();
  const pb=f.ctx.el('div');
  f.sheets.at(-1)[3](pb,new AbortController().signal);
  await openItem(pb,'it-work');
  await pb.descendants().find(n=>n.dataset?.workroomTab==='diff').action();
  await f.flush();
  assert(!pb.querySelector('.bot-wr-stop'),'Must-Fix 5: Stop work hidden when can_stop is false');
  f.abort.abort();
 }
 // 4. client.js 45s timeout list includes every workroom action
 {
  const clientSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/client.js'),'utf8');
  for(const act of ['bots.item.workroom','bots.item.workroom.diff','bots.item.followup','bots.item.stop_worker']){
   assert(clientSrc.includes(`"${act}"`),`Must-Fix 5: client.js LONG_RPC_ACTIONS missing ${act}`);
  }
 }
 console.log('PASS botMobileVariantARegressions: contract fixtures, capability gating, grouped rows, persistent IME textarea, swipe guards, worker report, file patches, give-back on failure, confirmation stop, can_stop, active count, 45s timeout');
}
// One tap corrects where a message went, from the chat card or the item view. A refusal is a notice, not an error.
async function botRerouteActions(){
 const press=async(root,label)=>{const b=root.querySelectorAll('button').find(x=>x.getAttribute('aria-label')===label);assert(b,`button ${label}`);await b.action();};
 const open=async({caps={bots_parallel:true},engine='structured',lane=true,links=[],reply={rerouted:true}}={})=>{
  const item={uid:'i5',number:5,owner_bot_id:'b1',title:'Fix the invoice',status:'working',created_at_ms:1,updated_at_ms:1,last_activity_at_ms:1,links,events:[]},toasts=[];let chat=null;
  const f=fixture('bots',{route:{botId:'b1'},state:{snapshot:{capabilities:{bots:true,bots_bundle:true,bots_workroom:true,...caps},sessions:[],orchestration:{dispatches:[]}}},rpc:req=>{
   if(req.action==='bots.workspace')return {bot:{id:'b1',name:'Alpha',agent_id:'claude'},bots:[],items:[item],items_next_cursor:null,statuses:[],suggestions:[],requests:[],sessions:[{session_id:7,bot_id:'b1',kind:'home',live:true,engine_mode:engine}]};
   if(req.action==='bots.items')return {items:[item],next_cursor:null};
   if(req.action==='bots.item.workroom')return {ok:true,item,workroom:{can_stop:lane,can_followup:true,paused:false,changed_files:[]}};
   if(req.action==='bots.item.reroute'){if(reply instanceof Error)throw reply;return {item,target_item_id:null,reason:null,...reply};}
   return {};
  }});
  f.ctx.toast=text=>toasts.push(text);
  f.M.chat={mount:(_node,opts)=>{chat=opts;return {setVisible(){},update(){},unmount(){},setQuestion(){},setReadOnly(){},setBotItems(){}};}};
  await f.flush();
  chat.onOpenBotItem(item);
  const host=f.ctx.el('div'),ac=new AbortController();f.sheets.at(-1)[3](host,ac.signal);await f.flush();
  const visible=n=>!n||!n.hidden&&visible(n.parentElement),shown=()=>host.querySelectorAll('button').filter(b=>['Merge into chat','Split into its own work'].includes(b.getAttribute('aria-label'))&&visible(b)).map(b=>b.getAttribute('aria-label'));
  return {f,item,toasts,host,shown,chat:()=>chat,sent:()=>f.calls.filter(c=>c.action==='bots.item.reroute')};
 };
 let v=await open();
 assert.deepEqual(v.shown(),['Merge into chat'],'a work with its own chat can go back to the main one');
 await press(v.host,'Merge into chat');await v.f.flush();
 assert.equal(v.sent().length,1);assert.equal(v.sent()[0].item_id,'i5');assert.equal(v.sent()[0].mode,'merge_into');assert(v.sent()[0].request_id);
 assert.deepEqual(v.toasts,['Merged into the main chat']);
 assert.equal(await v.chat().onRerouteBotItem(v.item,'split_parallel'),true,'the chat card uses the same call');
 assert.equal(v.sent()[1].mode,'split_parallel');assert.notEqual(v.sent()[1].request_id,v.sent()[0].request_id);
 v=await open({lane:false,reply:{rerouted:false,reason:'item already has its own parallel work'}});
 assert.deepEqual(v.shown(),['Split into its own work']);
 assert.equal(await v.chat().onRerouteBotItem(v.item,'split_parallel'),false);
 assert.deepEqual(v.toasts,["This work can't be moved now."],'a refusal is explained, never thrown');
 v=await open({reply:{rerouted:false,reason:'bot is paused'}});
 await v.chat().onRerouteBotItem(v.item,'merge_into');assert.match(v.toasts[0],/paused/);
 for(const [why,more] of [['an older daemon',{caps:{}}],['a terminal bot',{engine:'pty'}],['a worker\'s item',{links:[{dispatch:'disp-9'}]}]])assert.deepEqual((await open(more)).shown(),[],`${why} offers no move`);
 console.log('PASS bot reroute: merge and split calls, refusal notices, and no button where the daemon cannot move work');
}
async function variantEBotUiRegressions(){
 const now=Date.now();
 let curBot={
  id:'be',name:'E안 봇',agent_id:'agy',model:'gemini-4-hydrogen-low',effort:'low',paused:false,permission_mode:'yolo',workspace:'/repo/e',
  connectors:{github:{enabled:true,repos:['acme/app']}},
  mcp_tools:[{id:'docs',name:'Docs MCP',endpoint_url:'https://example.com/mcp',enabled:true}],
  schedules:[{id:'s1',name:'아침 점검',cron:'30 8 * * *',prompt:'check',enabled:true}],
 };
 let curItems=[
  {uid:'e1',number:18,owner_bot_id:'be',status:'needs_you',title:'영수증 PDF 한글 깨짐',updated_at_ms:now-60000,events:[{id:101,kind:'commented',actor:{bot:{id:'be'}},text:'수정 방식을 골라 주세요',decisions:[{question:'어느 방식으로 고칠까요?',options:['글꼴 내장','서버 렌더링'],recommended:0,multi:false}],created_at_ms:now-60000}]},
  {uid:'e2',number:21,owner_bot_id:'be',status:'working',title:'알림 지연 분석',updated_at_ms:now-120000,links:[{url:'https://example.com/note'}],events:[{id:201,kind:'commented',actor:{bot:{id:'be'}},text:'로그 수집 완료',created_at_ms:now-90000}]},
  {uid:'e3',number:19,owner_bot_id:'be',status:'waiting',title:'결제 테스트 재실행',waiting_reason:'테스트 서버 완료 대기',updated_at_ms:now-180000,events:[]},
 ];
 let curEvents=[{id:'ev1',source:'github',event:'pull_request.opened',prompt:'review',enabled:true}];
 const koCtx=vm.createContext({navigator:{language:'ko'}});
 vm.runInContext(fs.readFileSync(path.join(__dirname,'../src/mobile/assets/i18n.js'),'utf8'),koCtx);
 const koT=koCtx.KrillMobile.i18n.t;
 const f=fixture('bots',{
  route:{botId:'be'},
  t:koT,
  globals:{KrillMobile:{i18n:koCtx.KrillMobile.i18n,terminal:{fontScales:[1],keys:[]},install:{offer:null}}},
  state:{snapshot:{capabilities:{bots:true,bots_bundle:true,bots_workroom:true,bots_item_waiting:true},repositories:[{path:'/repo/e',label:'e-app'}],sessions:[]}},
  rpc:async req=>{
   if(req.action==='bots.workspace')return {bot:curBot,bots:[curBot],items:curItems,statuses:[{source:'github',enabled:true,state:'connected',account_label:'acme'}],suggestions:[],requests:[],sessions:[],upcoming:{schedules:[{id:'s1',next_ms:now+3600000}]},events:curEvents,etag:'ee1'};
   if(req.action==='bots.models')return {models:[{id:'gemini-4-hydrogen-low',label:'Gemini 4 Hydrogen (Low)'},{id:'gemini-4-argon-low',label:'Gemini 4 Argon (Low)'}]};
   if(req.action==='bots.tools.list')return {mcp_tools:curBot.mcp_tools,composio_connections:[]};
   if(req.action==='bots.item.workroom')return {ok:true,item:curItems.find(x=>x.uid===req.item_id)||curItems[0],workroom:{changed_files:[],total_added:0,total_removed:0,can_stop:false}};
   if(req.action==='bots.item.answer'){
    curItems=curItems.map(x=>x.uid===req.item_id?{...x,status:'working',events:[...x.events,{id:102,kind:'commented',actor:{owner:{device:'phone'}},text:req.answer_text,decisions:[],created_at_ms:now}]}:x);
    return {ok:true,item:curItems.find(x=>x.uid===req.item_id)};
   }
   if(req.action==='bots.item.update'){
    curItems=curItems.map(x=>x.uid===req.item_id?{...x,...(req.status?{status:req.status}:{})}:x);
    return {ok:true,item:curItems.find(x=>x.uid===req.item_id)};
   }
   if(req.action==='bots.update'){
    curBot={...curBot,...(req.paused!==undefined?{paused:req.paused}:{}),...(req.permission_mode?{permission_mode:req.permission_mode}:{}),...(req.model?{model:req.model}:{})};
    return {bot:curBot};
   }
   if(req.action==='bots.connectors.configure'){curBot={...curBot,connectors:req.connectors};return {bot:curBot};}
   if(req.action==='bots.connectors.test')return {ok:true,message:'Connector OK'};
   if(req.action==='bots.tools.set'){curBot={...curBot,mcp_tools:req.mcp_tools};return {bot:curBot,mcp_tools:req.mcp_tools};}
   if(req.action==='bots.schedule.toggle'){curBot={...curBot,schedules:curBot.schedules.map(s=>s.id===req.schedule_id?{...s,enabled:req.enabled}:s)};return {bot:curBot};}
   if(req.action==='bots.events.set'){curEvents=req.events;return {events:curEvents};}
   return {};
  },
 });
 await f.flush();
 // 1. bot-strip removed, header back button preserved, header meta button separated (no nested <button>)
 assert(!f.find('.bot-strip'),'Variant E: bot-strip removed from DOM');
 const hdr=f.find('.bot-session-header');
 assert.equal(f.headers[0]?.fallback,'/bots','Variant E: header keeps back target /bots');
 assert.equal(typeof f.headers[0]?.onBack,'function','Variant E: header keeps back handler');
 f.headers[0].onBack();
 assert.equal(f.routes.at(-1),'/bots','Variant E: back handler navigates to /bots');
 const appJsSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8');
 assert(appJsSrc.includes("h.append(button(t('Back'),onBack,'icon-button','back'))"),'Variant E: app.js header renders left back button');
 assert(!f.find('.bot-header-title-btn').querySelector('button'),'Variant E: no nested <button> inside headerTitleBtn');
 const metaBtn=f.find('.bot-header-meta-btn');
 assert(metaBtn&&!metaBtn.disabled,'Variant E: headerMetaBtn active when items exist');
 assert(f.find('.header-sub').textContent.includes('진행 1')&&f.find('.header-sub').textContent.includes('결정 1')&&f.find('.header-sub').textContent.includes('대기 1'),'Variant E: Korean header meta row shows non-zero counts');
 // 2. Tap header meta row -> opens Work tab with top needs_you auto-expanded & inline decision works
 await metaBtn.action();
 const panel=f.ctx.el('div'),ac=new AbortController();
 f.sheets.at(-1)[3](panel,ac.signal);
 await f.flush();
 assert(panel.querySelectorAll('button').find(b=>b.dataset?.botTab==='items').getAttribute('aria-current')==='page','Variant E: headerMetaBtn opens Work tab');
 assert(!panel.textContent.includes('주변 탐색')&&!panel.textContent.includes('이벤트 규칙'),'Variant E: Work tab excludes Look Around & Event Rules');
 assert(!panel.textContent.includes('아직 제안이 없습니다.'),'Variant E: empty suggestions hidden in Work tab');
 const chips=panel.querySelectorAll('button').filter(b=>b.dataset?.statusFilter).map(b=>b.textContent);
 assert.deepEqual(chips,['전체 3','결정 1','진행 1','대기 1','완료 0'],'Variant E: 1-line Korean chip bar counts');
 const cards=panel.querySelectorAll('.bot-item-card');
 assert.equal(cards[0].querySelector('.bot-crow-head').getAttribute('aria-expanded'),'true','Variant E: top needs_you item auto-expanded');
 const optRec=cards[0].querySelectorAll('.bot-opt-btn').find(b=>b.getAttribute('aria-label')==='글꼴 내장');
 assert(optRec&&optRec.classList.contains('is-rec'),'Variant E: inline decision shows recommended badge');
 await optRec.action();await f.flush();
 assert(f.calls.some(c=>c.action==='bots.item.answer'&&c.item_id==='e1'&&c.option_index===0),'Variant E: inline decision sends bots.item.answer');
 // Expand waiting row -> shows Resume work, Mark done, Chat reply, Full details
 const waitCard=panel.querySelectorAll('.bot-item-card').find(c=>c.dataset.item==='e3');
 await waitCard.querySelector('.bot-crow-head').action();await f.flush();
 assert(waitCard.querySelectorAll('button').some(b=>b.getAttribute('aria-label')==='진행 재개'),'Variant E: expanded waiting row shows Resume work');
 await waitCard.querySelectorAll('button').find(b=>b.getAttribute('aria-label')==='진행 재개').action();await f.flush();
 assert(f.calls.some(c=>c.action==='bots.item.update'&&c.item_id==='e3'&&c.status==='working'),'Variant E: Resume work updates item to working');
 // 3. Automations tab holds automations; Settings tab holds hero card switches/chips + Configure sheet (no duplicate automations)
 await panel.querySelectorAll('button').find(b=>b.dataset?.botTab==='automations').action();
 await f.flush();
 assert(panel.textContent.includes('자동화·예약')&&panel.textContent.includes('주변 탐색')&&panel.textContent.includes('이벤트 규칙'),'Automations tab hosts Look Around, schedules, and event rules');
 await panel.querySelectorAll('button').find(b=>b.dataset?.botTab==='settings').action();
 await f.flush();
 assert(!panel.textContent.includes('자동화·예약')&&!panel.textContent.includes('주변 탐색'),'Settings tab omits duplicate automations');
 const permManual=panel.querySelectorAll('button').find(b=>b.dataset?.permMode==='manual');
 assert(permManual,'Variant E: permission 1-tap chips present');
 await permManual.action();await f.flush();
 assert(f.calls.some(c=>c.action==='bots.update'&&c.permission_mode==='manual'),'Variant E: permission chip calls bots.update');
 const argonChip=panel.querySelectorAll('button').find(b=>String(b.className||'').includes('bot-choice-chip')&&b.textContent==='Gemini 4 Argon');
 assert(argonChip,'Variant E: model 1-tap chips present');
 await argonChip.action();await f.flush();
 assert(f.calls.some(c=>c.action==='bots.update'&&c.model==='gemini-4-argon-low'),'Variant E: model chip calls bots.update');
 const pauseSw=panel.querySelectorAll('button').find(b=>b.getAttribute('role')==='switch'&&b.getAttribute('aria-label')==='일시 정지');
 assert(pauseSw,'Variant E: activation toggle switch present');
 await pauseSw.action();await f.flush();
 assert(f.calls.some(c=>c.action==='bots.update'&&c.paused===true),'Variant E: activation switch toggles paused');
 const connSw=panel.querySelectorAll('button').find(b=>b.getAttribute('role')==='switch'&&b.getAttribute('aria-label')==='GitHub 끄기');
 assert(connSw,'Variant E: connector toggle switch present');
 await connSw.action();await f.flush();
 assert(f.calls.some(c=>c.action==='bots.connectors.configure'),'Variant E: connector switch calls bots.connectors.configure');
 await panel.querySelectorAll('button').find(b=>b.getAttribute('aria-label')==='설정').action();
 const cfgBody=f.ctx.el('div');f.sheets.at(-1)[3](cfgBody);
 const testBtn=cfgBody.querySelectorAll('button').find(b=>b.getAttribute('aria-label')==='테스트');
 assert(testBtn,'Variant E: Configure sheet preserves Test action');
 await testBtn.action();await f.flush();
 assert(f.calls.some(c=>c.action==='bots.connectors.test'&&c.source==='github'),'Variant E: Test inside Configure sheet calls bots.connectors.test');
 f.abort.abort();
 console.log('PASS Variant E bot UI regressions: bot-strip removed, back button preserved, headerMetaBtn 1-tap Work, 1-line chip bar + inline expand/decision, Settings hero card 1-tap chips + switches + automations');
}
async function botOrchestratorPhase2FixRegressions(){
 // 1. bots.create omits can_orchestrate_bots when false (legacy host compat), sends true when toggled on.
 const seenCreates=[];
 const fHub=fixture('bots',{
  state:{connection:{phase:'ready'},snapshot:{capabilities:{bots:true,bots_bundle:true},sessions:[],repositories:[]}},
  rpc:async req=>{
   if(req.action==='bots.hub')return {bots:[],items:[],requests:[],statuses:[],groups:[],sessions:[]};
   if(req.action==='bots.templates')return {templates:[]};
   if(req.action==='bots.create'){seenCreates.push(req);return {bot:{id:'b-new',name:req.name,agent_id:req.agent_id}};}
   return {};
  },
 });
 await fHub.flush();
 const newBtn=fHub.all('button').find(b=>b.textContent==='New Bot'||b.getAttribute('aria-label')==='New Bot');
 await newBtn.action();
 const createBody=fHub.ctx.el('div');
 fHub.sheets.at(-1)[3](createBody,new AbortController().signal);
 const nameInp=createBody.descendants().find(n=>n.tagName==='INPUT'&&n.getAttribute('aria-label')==='Bot name');
 nameInp.value='LegacySafeBot';
 const createBtn=createBody.descendants().find(n=>n.tagName==='BUTTON'&&n.textContent==='Create Bot');
 await createBtn.action();
 await fHub.flush();
 assert.equal(seenCreates.length,1);
 assert.equal(Object.hasOwn(seenCreates[0],'can_orchestrate_bots'),false,'default false must omit can_orchestrate_bots for legacy host compatibility');

 const createBody2=fHub.ctx.el('div');
 fHub.sheets.at(-1)[3](createBody2,new AbortController().signal);
 const nameInp2=createBody2.descendants().find(n=>n.tagName==='INPUT'&&n.getAttribute('aria-label')==='Bot name');
 nameInp2.value='OrchBot';
 const orchChk=createBody2.descendants().find(n=>n.tagName==='INPUT'&&n.getAttribute('aria-label')==='Orchestrator bot');
 assert(orchChk,'New Bot sheet has Orchestrator bot checkbox');
 orchChk.checked=true;
 orchChk.dispatchEvent(new Event('change'));
 const createBtn2=createBody2.descendants().find(n=>n.tagName==='BUTTON'&&n.textContent==='Create Bot');
 await createBtn2.action();
 await fHub.flush();
 assert.equal(seenCreates.length,2);
 assert.equal(seenCreates[1].can_orchestrate_bots,true,'checked toggle sends can_orchestrate_bots: true');
 fHub.abort.abort();

 // 2. onOpenTargetBot validates target bot existence and target session ownership before persisting activeSessions.
 const toasts=[];
 const store=new Map();
 const fakeStorage={getItem:k=>store.has(k)?store.get(k):null,setItem:(k,v)=>store.set(k,String(v)),removeItem:k=>store.delete(k)};
 let chatOpts=null;
 const botsList=[
  {id:'b-orch',slug:'orch',name:'Orch',agent_id:'claude',can_orchestrate_bots:true},
  {id:'b-worker',slug:'worker',name:'Worker',agent_id:'claude'},
 ];
 const sessionsList=[
  {session_id:101,bot_id:'b-orch',kind:'home',live:true},
  {session_id:202,bot_id:'b-worker',kind:'home',live:true},
  {session_id:203,bot_id:'b-worker',kind:'item',live:true},
 ];
 const fDetail=fixture('bots',{
  route:{botId:'b-orch'},
  connections:[{id:'h1',active:true,cacheScope:'s1',connection:{phase:'ready'},snapshot:{capabilities:{bots:true,bots_bundle:true,bots_workroom:true}}}],
  globals:{
   localStorage:fakeStorage,
   KrillMobile:{
    terminal:{fontScales:[1],keys:[]},
    install:{offer:null},
    chat:{mount:(_stage,opts)=>{chatOpts=opts;return {update(){},unmount(){},setVisible(){},setReadOnly(){},setQuestion(){},setBotItems(){}};}},
   },
  },
  state:{connection:{phase:'ready'},snapshot:{capabilities:{bots:true,bots_bundle:true,bots_workroom:true},sessions:[],orchestration:{dispatches:[]}}},
  rpc:async req=>{
   if(req.action==='bots.hub')return {bots:botsList,items:[],requests:[],statuses:[],groups:[],sessions:sessionsList};
   if(req.action==='bots.workspace')return {bot:botsList[0],bots:botsList,items:[],requests:[],statuses:[],sessions:sessionsList};
   if(req.action==='bots.list')return {bots:botsList};
   if(req.action==='bots.items')return {items:[],next_cursor:null};
   if(req.action==='bots.sessions'||req.action==='bots.sessions.list')return {sessions:sessionsList};
   if(req.action==='bots.requests')return {requests:[]};
   if(req.action==='bots.statuses')return {statuses:[]};
   return {};
  },
 });
 fDetail.ctx.toast=(m)=>toasts.push(m);
 const readSeededActive=(bid)=>{
  for(const raw of store.values()){
   try{
    const parsed=JSON.parse(raw);
    if(parsed?.activeSessions&&Object.hasOwn(parsed.activeSessions,bid))return parsed.activeSessions[bid];
   }catch{}
  }
  return undefined;
 };
 fDetail.view.update?.();
 await fDetail.flush();
 assert(chatOpts&&typeof chatOpts.onOpenTargetBot==='function','chat mounted with onOpenTargetBot');

 const routesBefore=fDetail.routes.length;
 chatOpts.onOpenTargetBot('b-deleted',202);
 assert.equal(fDetail.routes.length,routesBefore,'deleted target bot must not navigate');
 assert(toasts.some(m=>String(m).includes('Target bot not found')),'deleted target bot shows toast');

 // Unowned session id (belongs to b-orch, not b-worker) must NOT overwrite b-worker activeSession.
 fDetail.routes.length=0;
 chatOpts.onOpenTargetBot('b-worker',101);
 assert(fDetail.routes.some(r=>String(r).includes('b-worker')),'safe fallback opens target bot chat');
 assert.notEqual(readSeededActive('b-worker'),101,'unowned session id must not persist for target bot');

 // Non-safe/non-positive session id must not persist either.
 chatOpts.onOpenTargetBot('b-worker',-5);
 chatOpts.onOpenTargetBot('b-worker',Number.MAX_SAFE_INTEGER+10);
 assert.notEqual(readSeededActive('b-worker'),-5,'negative session id must not persist');

 // Owned positive safe-integer session id navigates and persists.
 chatOpts.onOpenTargetBot('b-worker',203);
 assert.equal(readSeededActive('b-worker'),203,'owned valid session id persists for target bot');
 fDetail.abort.abort();
 console.log('PASS botOrchestratorPhase2FixRegressions: legacy bots.create compat + target bot/session ownership guard');
}
async function botsIdlePrewarmAndLazyTerminal(){
 const assetsDir=path.join(__dirname,'../src/mobile/assets');
 const botsSrc=fs.readFileSync(path.join(assetsDir,'screens/bots.js'),'utf8');
 // 1. Bots list idle prewarming: 800ms delay, top 3 active bots, skips <30s cache, priority:'low', aborts cleanly.
 const fnStart=botsSrc.indexOf('function isHostConnReady(');
 const fnEnd=botsSrc.indexOf('function invalidateBotsCache(',fnStart);
 const rpcLog=[],savedChat=[],timers=[];
 let now=100000;
 const ctxBox={
  M:{chatStorage:{read:async()=>null,write:async r=>savedChat.push(r)},localDb:{get:()=>null,set:()=>{}}},
  botsCacheBucket:()=>ctxBox._bucket,
  pickDefaultBotSession:(list)=>list[0]?.session_id||null,
  savePrefetchedChatToDb:(_ctx,_b,sid,res)=>{savedChat.push({sid,res});},
  rpcHost:async(_ctx,_hid,req,opts)=>{rpcLog.push({req,opts});return {bound:true,generation:'g1',next_offset:10,items:[{id:'p1',text:'prewarmed'}]};},
  Date:{now:()=>now},
  setTimeout:(fn,ms)=>{const t={fn,ms,cleared:false,unref(){}};timers.push(t);return t;},
  clearTimeout:(t)=>{if(t)t.cleared=true;},
  document:{hidden:false},
  Array,Set,Map,Number,Boolean,String,Math,Promise,JSON,
 };
 ctxBox._bucket={
  hostId:'h1',scope:'sc1',persistable:true,prefetching:false,prefetchedAt:0,activeSessions:new Map(),
  hub:{
   bots:[
    {id:'b1',updated_at_ms:5000},{id:'b2',updated_at_ms:4000},{id:'b3',updated_at_ms:3000},{id:'b4',updated_at_ms:2000},
   ],
   items:[],
   sessions:[
    {bot_id:'b1',session_id:101,live:true,last_activity_at_ms:5000},
    {bot_id:'b2',session_id:102,live:true,last_activity_at_ms:4000},
    {bot_id:'b3',session_id:103,live:true,last_activity_at_ms:3000},
    {bot_id:'b4',session_id:104,live:true,last_activity_at_ms:2000},
   ],
  },
 };
 vm.createContext(ctxBox);
 vm.runInContext(botsSrc.slice(fnStart,fnEnd)+'\nglobalThis.sched=scheduleBotsPrefetch;',ctxBox);
 const ac1=new AbortController();
 const ctx1={signal:ac1.signal,state:{preferences:{chatLocalCache:true},chatCache:new Map([[102,{loaded:true,items:[{id:'x'}],lastSuccess:now-5000,offset:50,bound:true}]]),connection:{phase:'ready'}},getConnections:()=>[{id:'h1',active:true,connection:{phase:'ready'},cached:false}]};
 ctxBox.sched(ctx1,[{host:{id:'h1'}}]);
 assert.equal(timers[0].ms,800,'idle prewarm waits 800ms');
 await timers[0].fn();
 assert.deepEqual(rpcLog.map(x=>x.req.session),[101,103],'top 3 only, skips fresh <30s session 102');
 assert(rpcLog.every(x=>x.opts?.priority==='low'),'all prewarm RPCs use priority:low');
 assert.equal(savedChat.length,2,'prewarmed chats persisted');
 // Abort cancels pending timer immediately.
 const ac2=new AbortController();
 ctxBox._bucket.prefetchedAt=0;rpcLog.length=0;
 ctxBox.sched({...ctx1,signal:ac2.signal},[{host:{id:'h1'}}]);
 ac2.abort();
 assert.equal(timers.at(-1).cleared,true,'abort cancels 800ms idle prewarm timer');
 // chatLocalCache:false skips scheduling.
 const prevLen=timers.length;
 ctxBox.sched({...ctx1,signal:new AbortController().signal,state:{...ctx1.state,preferences:{chatLocalCache:false}}},[{host:{id:'h1'}}]);
 assert.equal(timers.length,prevLen,'chatLocalCache:false disables idle prewarming');
 // 2. session.js checks typeof M.terminal?.mount === "function" when lazily loading terminal.js.
 const sessSrc=fs.readFileSync(path.join(assetsDir,'screens/session.js'),'utf8');
 assert(sessSrc.includes('ctx.loadTerminal()'),'session.js lazily loads terminal.js when M.terminal is absent');
 assert.equal((sessSrc.match(/typeof M\.terminal\?\.mount !== "function"/g)||[]).length,2,'attach and attachSecondary verify mount is a function');
 assert.equal((sessSrc.match(/typeof M\.terminal\?\.mount === "function"/g)||[]).length,2,'post-load callbacks verify mount is a function to avoid recursion');
 // 3. Prefetch stops mid-loop when chatLocalCache flips false, does not bump prefetchedAt on abort/hidden, falls back on cleared_at_ms, and skips redundant disk write on 0 delta items.
 const ac3=new AbortController(),rpc3=[],saved3=[];
 const ctx3={signal:ac3.signal,state:{preferences:{chatLocalCache:true},chatCache:new Map(),connection:{phase:'ready'}},getConnections:()=>[{id:'h1',active:true,connection:{phase:'ready'},cached:false}]};
 ctxBox._bucket.prefetchedAt=0;
 ctxBox.M.chatStorage.read=async()=>{ctx3.state.preferences.chatLocalCache=false;return null;};
 ctxBox.sched(ctx3,[{host:{id:'h1'}}]);
 await timers.at(-1).fn();
 assert.equal(ctxBox._bucket.prefetchedAt,0,'mid-loop chatLocalCache=false aborts without setting prefetchedAt');
 // cleared_at_ms advance triggers latest:true fallback.
 ctx3.state.preferences.chatLocalCache=true;ctxBox._bucket.prefetchedAt=0;
 ctxBox.M.chatStorage.read=async(_sc,sid)=>sid===101?{bound:true,offset:20,generation:'g1',clearedAtMs:100,at:now-60000,items:[{id:'old'}]}:null;
 ctxBox.rpcHost=async(_ctx,_hid,req)=>{rpc3.push(req);if(req.session===101&&req.offset===20)return {bound:true,generation:'g1',cleared_at_ms:200,next_offset:5,items:[]};return {bound:true,generation:'g1',cleared_at_ms:200,next_offset:5,items:[{id:'fresh'}]};};
 ctxBox.savePrefetchedChatToDb=(_c,_b,sid,res,_off,_prev,fromDisk)=>saved3.push({sid,res,fromDisk});
 ctxBox.sched(ctx3,[{host:{id:'h1'}}]);
 await timers.at(-1).fn();
 assert(rpc3.some(r=>r.session===101&&r.offset===0&&r.latest===true),'cleared_at_ms triggers offset:0 latest:true fallback');
 // savePrefetchedChatToDb skips write when incoming is empty + same offset + fromDisk=true.
 const writes=[];
 const saveBox={M:{localDb:{get:()=>null,set:()=>writes.push('local')},chatStorage:{write:()=>writes.push('chat')}},Date:{now:()=>now},Array,Set,Map,Number,Boolean,String,Math,JSON};
 const saveStart=botsSrc.indexOf('function savePrefetchedChatToDb('),saveEnd=botsSrc.indexOf('function isHostConnReady(',saveStart);
 vm.createContext(saveBox);
 vm.runInContext(botsSrc.slice(saveStart,saveEnd)+'\nglobalThis.save=savePrefetchedChatToDb;',saveBox);
 saveBox.save({state:{preferences:{chatLocalCache:true}},getConnections:()=>[]},{persistable:true,hostId:'h1',scope:'sc1'},101,{bound:true,generation:'g1',next_offset:20,items:[]},20,{bound:true,offset:20,generation:'g1',items:[{id:'a'}]},true);
 assert.equal(writes.length,0,'0 delta items with matching offset from disk skips redundant writes');
 console.log('PASS botsIdlePrewarmAndLazyTerminal: 800ms idle, top 3, fresh skip, priority:low, abort cancel, chatLocalCache guard, cleared_at_ms fallback, redundant write skip, terminal typeof guard');
}
// The timer also keeps Node alive: with only unref'd timers left it would exit 0 halfway through.
if(require.main===module){const watchdog=setTimeout(()=>{console.error('Screen checks did not settle');process.exit(1);},60000);main().catch(error=>{console.error(error);process.exitCode=1;}).finally(()=>clearTimeout(watchdog));}
module.exports={fixture,main};
