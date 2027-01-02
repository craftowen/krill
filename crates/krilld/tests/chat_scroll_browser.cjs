'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path'),http=require('node:http');
const {execFile}=require('node:child_process'),run=require('node:util').promisify(execFile);
async function main(){
 const assets=path.join(__dirname,'../src/mobile/assets'),session=`krill-chat-scroll-${process.pid}`;
 const browser=async(...args)=>(await run('agent-browser',['--session',session,...args],{timeout:45000})).stdout.trim();
 const fixture=`
 const el=(tag,text,cls)=>{const n=document.createElement(tag);if(text!==undefined)n.textContent=text;if(cls)n.className=cls;return n;};
 const state={sessions:new Map([[7,{id:7,state:'Working'}]]),connection:{phase:'ready'},drafts:new Map(),snapshot:{capabilities:{chat_tail:true}}};
 window.calls=[];window.held=[];window.holdEarlier=false;
 const records=Array.from({length:300},(_,i)=>({id:'m'+i,kind:'assistant',text:'Message '+i+' '+('Readable body '.repeat(20))}));
 const ctx={el,state,button:(text,fn,cls)=>{const n=el('button',text,cls);n.type='button';n.onclick=fn;return n;},rpc:async q=>{
  calls.push(q);if(q.action!=='chat_poll')return {};let start=q.latest?Math.max(0,(q.end_offset??300)-30):q.offset,end=q.end_offset??300;
  if(q.end_offset!==undefined&&holdEarlier)await new Promise(r=>held.push(r));
  return {generation:'g',agent:'claude',bound:true,page_start:start,next_offset:end,items:records.slice(start,end)};
 },sheet:()=>{}};
 window.view=KrillMobile.chat.mount(document.querySelector('main'),{ctx,sessionId:7});window.feed=document.querySelector('.chat-feed');
 window.metrics=()=>({top:feed.scrollTop,height:feed.scrollHeight,client:feed.clientHeight,first:state.chatCache.get(7).items[0].id,earlier:calls.filter(q=>q.end_offset!==undefined).length});
 `;
 const html='<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="stylesheet" href="/app.css"><div id="mobile-app"><div class="session screen"><main class="terminal-mount"></main></div></div><script src="/screens/chat.js"></script><script src="/fixture.js"></script>';
 const server=http.createServer((req,res)=>{if(req.url==='/favicon.ico'){res.writeHead(204);res.end();return;}res.setHeader('Content-Type',req.url==='/app.css'?'text/css':req.url.endsWith('.js')?'text/javascript':'text/html');res.end(req.url==='/fixture.js'?fixture:req.url==='/'?html:fs.readFileSync(path.join(assets,req.url)));});
 let socket;const pending=new Map();let nextId=0;
 try{
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  await browser('set','viewport','390','844');await browser('open',`http://127.0.0.1:${server.address().port}/`);
  const evaluate=async code=>JSON.parse(await browser('eval',`(async()=>{${code}})()`));
  const waitForFn=async(fn,label=fn)=>{
   try{return await browser('wait','--fn',fn);}
   catch(error){
    let diag='';
    try{
     const state=await evaluate('const f=window.feed||document.querySelector(".chat-feed"),c=Array.isArray(window.calls)?window.calls:null;let m=null;try{m=typeof window.metrics==="function"?window.metrics():null;}catch(e){m={error:String(e)};}return {metrics:m,feed:f?{top:f.scrollTop,height:f.scrollHeight,client:f.clientHeight,gap:f.scrollHeight-f.scrollTop-f.clientHeight,children:f.children.length}:null,callsLen:c?c.length:null,earlierCalls:c?c.filter(q=>q&&q.end_offset!==undefined).slice(-6):null,lastCalls:c?c.slice(-6):null};');
     diag=`\nDiagnostics: ${JSON.stringify(state)}`;
    }catch(diagError){diag=`\nDiagnostics unavailable: ${diagError?.message||diagError}`;}
    throw new Error(`${label}: ${error?.message||error}${diag}`,{cause:error});
   }
  };
  const waitForFeedSettled=async label=>{
   await waitForFn('window.feed&&feed.scrollHeight>feed.clientHeight&&feed.scrollTop>0&&Math.abs(feed.scrollHeight-feed.scrollTop-feed.clientHeight)<=2',label);
   const settled=await evaluate(`
    const snap=()=>({top:feed.scrollTop,height:feed.scrollHeight,client:feed.clientHeight,gap:feed.scrollHeight-feed.scrollTop-feed.clientHeight,children:feed.children.length});
    let prev=snap(),stable=0,frames=0;
    while(frames<60){
     await new Promise(r=>requestAnimationFrame(r));
     frames++;
     const cur=snap();
     const pinned=cur.height>cur.client&&cur.top>0&&Math.abs(cur.gap)<=2;
     if(pinned&&cur.top===prev.top&&cur.height===prev.height&&cur.client===prev.client&&cur.children===prev.children){
      stable++;
      if(stable>=2)return {ok:true,frames,...cur};
     }else{
      stable=0;
     }
     prev=cur;
    }
    return {ok:false,frames,prev,last:snap(),metrics:metrics()};
   `);
   assert(settled.ok,`${label} did not stabilize across animation frames: ${JSON.stringify(settled)}`);
  };
  await waitForFeedSettled('initial chat feed pinned to bottom');
  const before=await evaluate('const hist=document.querySelector(".chat-history"),btns=[...document.querySelectorAll("button")].map(b=>b.textContent.trim());return {...metrics(),hasEarlierBtn:btns.includes("Load earlier messages"),histHidden:!!hist?.hidden,histHeight:hist?hist.getBoundingClientRect().height:0};');
  assert(before.earlier>0,'opening chat prefetches the preceding page before the reader scrolls');
  assert.equal(before.hasEarlierBtn,false,'mobile chat omits manual Load earlier messages button');
  assert.equal(before.histHidden,true,'history bar stays hidden when opening chat at latest');
  assert.equal(before.histHeight,0,'hidden history bar takes zero vertical space');
  const scrollSetup=await evaluate('window.anchor=feed.children[1];const prevTop=feed.scrollTop,prevHeight=feed.scrollHeight,prevClient=feed.clientHeight,nextTop=anchor.offsetTop-120;if(!(nextTop>=0&&nextTop<prevTop-1))return {ok:false,prevTop,prevHeight,prevClient,nextTop,anchorOffset:anchor.offsetTop,metrics:metrics()};feed.dispatchEvent(new PointerEvent("pointerdown",{bubbles:true}));feed.scrollTop=nextTop;window.anchorTop=anchor.getBoundingClientRect().top;feed.dispatchEvent(new Event("scroll"));return {ok:true,prevTop,prevHeight,prevClient,nextTop,afterTop:feed.scrollTop,anchorTop};');
  assert(scrollSetup.ok,`expected valid upward scroll target above bottom: ${JSON.stringify(scrollSetup)}`);
  await waitForFn('metrics().first==="m240"','automatic prepend of m240 after scrolling up');
  const after=await evaluate('return {...metrics(),anchorTop:anchor.getBoundingClientRect().top,expected:anchorTop};');
  assert(after.top>0,'prepend preserves room above the reader');
  assert(Math.abs(after.anchorTop-after.expected)<=1,'the visible message stays at the same viewport position');
  assert(after.earlier>=2,'next preceding page is prefetched after consuming the first');
  socket=new WebSocket(await browser('get','cdp-url'));await new Promise((resolve,reject)=>{socket.onopen=resolve;socket.onerror=reject;});
  socket.onmessage=e=>{const message=JSON.parse(e.data),p=pending.get(message.id);if(!p)return;pending.delete(message.id);clearTimeout(p.timer);message.error?p.reject(Error(JSON.stringify(message.error))):p.resolve(message.result);};
  const send=(method,params={},sessionId)=>new Promise((resolve,reject)=>{const id=++nextId,timer=setTimeout(()=>{pending.delete(id);reject(Error('CDP timeout'));},15000);pending.set(id,{resolve,reject,timer});socket.send(JSON.stringify({id,method,params,sessionId}));});
  const {targetInfos}=await send('Target.getTargets'),target=targetInfos.find(t=>t.type==='page'&&t.url.startsWith('http://127.0.0.1:'+server.address().port));assert(target);
  const {sessionId}=await send('Target.attachToTarget',{targetId:target.targetId,flatten:true}),call=(method,params)=>send(method,params,sessionId);
  await call('Emulation.setTouchEmulationEnabled',{enabled:true,maxTouchPoints:1});
  const point=await evaluate('feed.scrollTop=1200;window.trustedMoves=0;feed.addEventListener("touchmove",e=>{if(e.isTrusted)trustedMoves++;},{passive:true});const r=feed.getBoundingClientRect();return {x:r.x+r.width/2,y:r.y+100};');
  await call('Input.dispatchTouchEvent',{type:'touchStart',touchPoints:[point]});
  for(let distance=10;distance<=400;distance+=10){await new Promise(resolve=>setTimeout(resolve,15));await call('Input.dispatchTouchEvent',{type:'touchMove',touchPoints:[{x:point.x,y:point.y+distance}]});}
  await call('Input.dispatchTouchEvent',{type:'touchEnd',touchPoints:[]});
  await waitForFn('metrics().first==="m210"','touch scroll prepend of m210');
  const touched=await evaluate('return {...metrics(),trustedMoves};');assert(touched.trustedMoves>0,'regression drives trusted mobile touch');assert(touched.top>1000,'earlier messages prepend before reaching the top');
  await evaluate('view.unmount();state.chatCache.clear();calls.length=0;records.forEach((record,i)=>{record.kind=i>=270?"tool_call":"assistant";record.tool_name="Read";});window.view=KrillMobile.chat.mount(document.querySelector("main"),{ctx,sessionId:7});window.feed=document.querySelector(".chat-feed");return true;');
  await waitForFn('metrics().first==="m240"&&feed.scrollHeight>feed.clientHeight','short-feed fill to m240');
  const filled=await evaluate('return {...metrics(),historical:!!state.chatCache.get(7).live};');assert.equal(filled.historical,false,'short-feed fill keeps live polling');assert(filled.top>0,'short-feed fill stays at latest');
  await evaluate('view.unmount();state.chatCache.clear();calls.length=0;records.forEach(record=>record.kind="tool_call");window.view=KrillMobile.chat.mount(document.querySelector("main"),{ctx,sessionId:7});window.feed=document.querySelector(".chat-feed");return true;');
  await waitForFn('metrics().first==="m150"','collapsed groups initial fill to m150');
  const collapsed=await evaluate('const r=feed.getBoundingClientRect();return {...metrics(),point:{x:r.x+r.width/2,y:r.y+120}};');assert.equal(collapsed.height,collapsed.client,'collapsed groups leave no native scroll range');
  for(const expected of ['m30','m0']){
   await call('Input.dispatchTouchEvent',{type:'touchStart',touchPoints:[collapsed.point]});
   for(let distance=4;distance<=100;distance+=4){await new Promise(resolve=>setTimeout(resolve,15));await call('Input.dispatchTouchEvent',{type:'touchMove',touchPoints:[{x:collapsed.point.x,y:collapsed.point.y+distance}]});}
   await call('Input.dispatchTouchEvent',{type:'touchEnd',touchPoints:[]});await waitForFn(`metrics().first==="${expected}"`,`collapsed group touch scroll to ${expected}`);
  }
  await evaluate(`view.unmount();state.chatCache.clear();records.forEach(record=>record.kind="assistant");state.snapshot.capabilities={chat_tail:true,chat_composer:true,composer_models:true};window.liveMeta={agent:"codex",model:"gpt-long-model-name-for-small-mobile",effort:"xhigh",context:{percent:37},effort_supported:true,models:[{id:"gpt-long-model-name-for-small-mobile",label:"Current model",efforts:["high","xhigh"]},{id:"other-model",label:"Other model",efforts:["low","high"]}],efforts:[]};window.baseRpc=ctx.rpc;ctx.rpc=async q=>{if(q.action==="chat_composer")return structuredClone(liveMeta);if(q.action==="composer_models")return {supported:true,current:liveMeta.model,items:liveMeta.models};if(q.action==="set_model"){liveMeta.model=q.model;liveMeta.effort=q.effort;calls.push(q);return {applied:true,model:q.model,effort:q.effort};}const res=await baseRpc(q);return {...res,agent:"codex"};};window.view=KrillMobile.chat.mount(document.querySelector("main"),{ctx,sessionId:7});window.feed=document.querySelector(".chat-feed");return true;`);
  await waitForFn('document.querySelector(".composer-model-effort")?.dataset?.effort==="xhigh"&&document.querySelector(".composer-model-effort")?.textContent==="XHigh"','composer effort badge xhigh');
  const evidence=path.resolve(process.argv[2]||`/tmp/krill-release-chat-ui-${process.pid}`);fs.mkdirSync(evidence,{recursive:true});
  for(const width of [320,390]){await browser('set','viewport',String(width),'844');const bounds=await evaluate('const box=selector=>document.querySelector(selector).getBoundingClientRect(),pill=box(".composer-pill"),effort=box(".composer-model-effort"),send=box(".composer-send"),input=box(".chat-input"),attach=box(".composer-icon"),meter=box(".composer-context"),card=box(".chat-composer-box"),row=box(".chat-status-row"),hit=(x,y)=>!!document.elementFromPoint(x,y)?.closest(".composer-pill"),hitPhoto=(x,y)=>!!document.elementFromPoint(x,y)?.closest(".composer-icon"),inRow=b=>b.top>=row.top&&b.bottom<=row.bottom,inCard=b=>b.left>=card.left&&b.right<=card.right&&b.top>=card.top&&b.bottom<=card.bottom;return {width:innerWidth,scroll:document.documentElement.scrollWidth,pill:{left:pill.left,right:pill.right,top:pill.top,height:pill.height},effort:{left:effort.left,right:effort.right},send:{left:send.left},order:attach.right<=pill.left&&pill.right<=meter.left&&meter.right<=send.left&&[attach,pill,meter,send].every(inRow)&&[input,row].every(inCard),input:{left:input.left,right:input.right,bottom:input.bottom,height:input.height},card:{bottom:card.bottom},row:{height:row.height,top:row.top},chipHits:[pill.top+pill.height/2].map(y=>hit(pill.left+pill.width/2,y)),aboveChip:hit(pill.left+pill.width/2,input.bottom-2),photoHits:[[attach.left+attach.width/2,attach.top+attach.height/2]].map(p=>hitPhoto(...p))};');assert.equal(bounds.scroll,width,'composer has no horizontal overflow');assert(bounds.effort.right<=bounds.pill.right&&bounds.effort.left>=bounds.pill.left,'effort remains visible alongside the truncated model');assert(bounds.input.bottom<=bounds.row.top,'input sits above unified status row');assert(bounds.order,'photo, model, context and send share the control row inside unified card');assert(bounds.photoHits.every(Boolean),'photo hit area spans the touch target');assert(bounds.row.height>=38,'control row keeps Orca 38px control height');assert(bounds.chipHits.every(Boolean),'chip hit area spans the touch target');assert(!bounds.aboveChip,'chip hit area stops short of the input row');await browser('screenshot',path.join(evidence,`composer-${width}.png`));}
  await evaluate('document.querySelector(".chat-input").focus();return true;');const typing=await evaluate('const row=document.querySelector(".chat-status-row"),before=feed.clientHeight;state.sessions.get(7).state="Done";view.update();const idle=getComputedStyle(row).display;state.sessions.get(7).state="Waiting";view.update();const waiting=getComputedStyle(row).display;state.sessions.get(7).state="Done";view.update();document.activeElement.blur();return {idle,waiting};');assert.equal(typing.idle,'flex','the control row stays while typing');assert.equal(typing.waiting,'flex','a waiting agent keeps the control row while typing');
  await browser('click','.composer-pill');await waitForFn('document.querySelector(".chat-composer-suggestions")?.dataset?.kind==="models"&&document.querySelectorAll(".chat-model-row").length>=2','model picker open');await browser('click','#chat-option-7-1');await waitForFn('calls.some(q=>q.action==="set_model"&&q.model==="other-model")','set_model rpc call');
  // The model sheet stays open after a model pick (effort can follow); a modal sheet makes the page inert, so close it before typing.
  await waitForFn('!document.querySelector(".chat-composer-suggestions")?.dataset?.pending','model picker idle');await evaluate('[...document.querySelectorAll("dialog.chat-model-sheet button")].find(b=>b.textContent.trim()==="Done").click();return true;');await waitForFn('!document.querySelector("dialog.chat-model-sheet")?.open','model picker closed');
  // Mobile 390x844 voice dictation stability + immediate scroll-to-bottom & optimistic focus on submit.
  const appSource=fs.readFileSync(path.join(assets,'app.js'),'utf8'),busyExpr=appSource.includes('editable(document.activeElement)||');
  assert(busyExpr,'app.js treats any focused editable element as update-busy even before first dictated word');
  const dictation=await evaluate(`
   const input=document.querySelector(".chat-input");
   feed.dispatchEvent(new PointerEvent("pointerdown",{bubbles:true}));feed.scrollTop=feed.scrollHeight;feed.dispatchEvent(new Event("scroll"));
   input.focus();
   const editable=node=>node?.isContentEditable||node?.matches?.("textarea,input:not([type=button]):not([type=submit]):not([type=file]):not([type=checkbox]):not([type=radio]):not([type=range]),select");
   const focusedEmptyBusy=editable(document.activeElement);
   let heightWrites=0,rawHeight=input.style.height;
   Object.defineProperty(input.style,"height",{configurable:true,get:()=>rawHeight,set:v=>{heightWrites++;rawHeight=v;input.setAttribute("style",v?"height:"+v:"");}});
   input.value="첫 번째 음성 문장입니다\\n두 번째 음성 문장입니다\\n세 번째 음성 문장입니다\\n네 번째 음성 문장입니다\\n다섯 번째 음성 문장입니다\\n여섯 번째 음성 문장입니다";
   input.dispatchEvent(new Event("input",{bubbles:true}));
   const afterDictationWrites=heightWrites;
   view.update();view.update();view.update();
   const idleWrites=heightWrites-afterDictationWrites;
   const active=document.activeElement===input,value=input.value,pinnedGap=feed.scrollHeight-feed.scrollTop-feed.clientHeight;
   delete input.style.height;
   input.value="음성 커밋 누락 방지 문장";
   input.dispatchEvent(new Event("blur"));
   const savedDraft=state.drafts.get(7);
   input.value="";input.dispatchEvent(new Event("input",{bubbles:true}));
   return {focusedEmptyBusy,idleWrites,active,valueLen:value.length,pinnedGap,savedDraft};
  `);
  assert.equal(dictation.focusedEmptyBusy,true,'focused empty chat input blocks background reload during initial speech');
  assert.equal(dictation.idleWrites,0,'1.5s background update ticks do not reset textarea height during dictation');
  assert.equal(dictation.active,true,'chat input retains focus across background updates');
  assert(dictation.pinnedGap<=2,'growing multiline dictation keeps latest chat feed pinned above composer');
  assert.equal(dictation.savedDraft,'음성 커밋 누락 방지 문장','blur commits native dictated text to drafts');
  await evaluate(`
   feed.dispatchEvent(new PointerEvent("pointerdown",{bubbles:true}));feed.scrollTop=200;feed.dispatchEvent(new Event("scroll"));
   window.promptGate=null;window.pollGate=null;
   const prevRpc=ctx.rpc;
   ctx.rpc=async q=>{
    if(q.action==="prompt"){calls.push(q);await new Promise(r=>window.promptGate=r);records.push({id:"u300",kind:"user",text:q.text},{id:"a301",kind:"assistant",text:"바로 확인했습니다."});return {sent:true};}
    if(q.action==="chat_poll"&&window.holdNextPoll){window.holdNextPoll=false;await new Promise(r=>window.pollGate=r);return {generation:"g",agent:"codex",bound:true,page_start:Math.max(0,records.length-30),next_offset:records.length,items:records.slice(-30)};}
    return prevRpc(q);
   };
   window.holdNextPoll=true;
   const input=document.querySelector(".chat-input");
   input.focus();input.value="모바일 채팅 최하단 즉시 이동 테스트";input.dispatchEvent(new Event("input",{bubbles:true}));
   document.querySelector(".composer-send").click();
   return true;
  `);
  const sendingSnap=await evaluate(`
   const opt=document.querySelector(".chat-optimistic"),feedBox=feed.getBoundingClientRect(),optBox=opt?.getBoundingClientRect(),compBox=document.querySelector(".chat-composer").getBoundingClientRect();
   return {hasOpt:!!opt,phase:opt?.dataset.phase,text:opt?.innerText||"",gap:feed.scrollHeight-feed.scrollTop-feed.clientHeight,visible:!!optBox&&optBox.bottom<=compBox.top+1.5&&optBox.top>=feedBox.top};
  `);
  assert.equal(sendingSnap.hasOpt,true,'submitted message appears immediately in chat feed');
  assert.equal(sendingSnap.phase,'sending');
  assert(sendingSnap.text.includes('모바일 채팅 최하단 즉시 이동 테스트'));
  assert(sendingSnap.gap<=2,'scrolled-up chat feed jumps immediately to bottom on submit');
  assert.equal(sendingSnap.visible,true,'newly submitted message is immediately visible above composer');
  await evaluate('window.promptGate();return true;');
  await waitForFn('document.querySelector(".chat-input").value===""&&document.querySelector(".chat-optimistic")?.dataset.phase==="accepted"','optimistic accepted phase');
  const acceptedSnap=await evaluate('return {hasOpt:!!document.querySelector(".chat-optimistic"),gap:feed.scrollHeight-feed.scrollTop-feed.clientHeight};');
  assert.equal(acceptedSnap.hasOpt,true,'message does not vanish after input clears while awaiting transcript poll');
  assert(acceptedSnap.gap<=2,'feed stays pinned at bottom when composer clears');
  await evaluate('window.pollGate();return true;');
  await waitForFn('!document.querySelector(".chat-optimistic")&&Array.from(document.querySelectorAll(".chat-user")).some(n=>n.innerText.includes("모바일 채팅 최하단 즉시 이동 테스트"))','optimistic message replaced by transcript');
  const settledSnap=await evaluate('const users=Array.from(document.querySelectorAll(".chat-user")).filter(n=>n.innerText.includes("모바일 채팅 최하단 즉시 이동 테스트"));return {count:users.length,gap:feed.scrollHeight-feed.scrollTop-feed.clientHeight,reply:feed.lastElementChild?.innerText||""};');
  assert.equal(settledSnap.count,1,'real transcript user item replaces optimistic card without duplication');
  assert(settledSnap.gap<=2,'feed stays pinned at bottom when agent reply arrives');
  assert(settledSnap.reply.includes('바로 확인했습니다.'));
  await browser('screenshot',path.join(evidence,'chat-submit-bottom-390.png'));
  // Floating bulk work-process toggle button above jump-to-bottom on 390x844.
  await evaluate(`
   view.unmount();state.chatCache.clear();
   state.sessions.set(7,{id:7,state:"Working"});
   const workItems=[
    {id:"wu1",kind:"user",text:"작업 단계 확인해줘"},
    {id:"wr1",kind:"reasoning",text:"첫 번째 작업 과정을 검토합니다."},
    {id:"wt1",kind:"tool_call",call_id:"wc1",tool_name:"read_file",file_path:"/work/app.rs"},
    {id:"wtr1",kind:"tool_result",call_id:"wc1",text:"ok"},
    {id:"wa1",kind:"assistant",text:"첫 단계 완료했습니다. ".repeat(18)},
    {id:"wr2",kind:"reasoning",text:"두 번째 작업 중 생각 과정입니다."},
    ...Array.from({length:12},(_,i)=>({id:"wt2_"+i,kind:"tool_call",call_id:"wc2_"+i,tool_name:"run_command",title:"Step "+(i+1)+" command check",text:"cmd "+i}))
   ];
   ctx.rpc=async q=>q.action==="chat_poll"?{generation:"g-work",agent:"agy",bound:true,page_start:0,next_offset:workItems.length,items:workItems}:{};
   window.view=KrillMobile.chat.mount(document.querySelector("main"),{ctx,sessionId:7});
   window.feed=document.querySelector(".chat-feed");
   return true;
  `);
  await waitForFn('document.querySelectorAll(".chat-tool-run").length===2&&!document.querySelector(".chat-process-toggle").hidden','work-process toggle visible');
  const toggleOpenState=await evaluate(`
   const btn=document.querySelector(".chat-process-toggle"),jump=document.querySelector(".chat-jump-bottom"),comp=document.querySelector(".chat-composer"),runs=[...document.querySelectorAll(".chat-tool-run")];
   runs[1].open=true;runs[1].dispatchEvent(new Event("toggle"));
   await new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)));
   feed.dispatchEvent(new PointerEvent("pointerdown",{bubbles:true}));feed.scrollTop=0;feed.dispatchEvent(new Event("scroll"));
   const br=btn.getBoundingClientRect(),jr=jump.getBoundingClientRect(),cr=comp.getBoundingClientRect();
   return {btnHidden:btn.hidden,jumpHidden:jump.hidden,expanded:btn.dataset.expanded,runsOpen:runs.map(r=>r.open),br:{top:br.top,bottom:br.bottom,right:br.right,width:br.width,height:br.height},jr:{top:jr.top,bottom:jr.bottom,right:jr.right},cr:{top:cr.top}};
  `);
  assert.equal(toggleOpenState.btnHidden,false,'work-process toggle shows when work runs exist');
  assert.equal(toggleOpenState.jumpHidden,false,'jump button shows when scrolled up');
  assert.equal(toggleOpenState.expanded,'true','opening a run switches toggle to collapse-all');
  assert(Math.abs(toggleOpenState.br.right-toggleOpenState.jr.right)<=1,'toggle aligns horizontally with jump button');
  assert(toggleOpenState.br.bottom<=toggleOpenState.jr.top-6,'toggle sits cleanly above jump button');
  assert(toggleOpenState.jr.bottom<=toggleOpenState.cr.top,'floating buttons stay above composer');
  await browser('click','.chat-process-toggle');
  await waitForFn('document.querySelector(".chat-process-toggle")?.dataset?.expanded==="false"','bulk collapse work runs');
  const toggleCollapsed=await evaluate(`
   const btn=document.querySelector(".chat-process-toggle"),runs=[...document.querySelectorAll(".chat-tool-run")],br=btn.getBoundingClientRect();
   return {expanded:btn.dataset.expanded,runsOpen:runs.map(r=>r.open),top:br.top,bottom:br.bottom};
  `);
  assert.deepEqual(toggleCollapsed.runsOpen,[false,false],'bulk click collapses all work runs');
  assert(Math.abs(toggleCollapsed.top-toggleOpenState.br.top)<=1,'toggle stays in fixed vertical slot without jumping');
  await browser('click','.chat-process-toggle');
  await waitForFn('document.querySelector(".chat-process-toggle")?.dataset?.expanded==="true"','bulk expand work runs');
  const toggleReopened=await evaluate('return [...document.querySelectorAll(".chat-tool-run")].map(r=>r.open);');
  assert.deepEqual(toggleReopened,[true,true],'second click expands all work runs');
  // Mobile 390x844 Bots Hub & Agents list: 16 rows keep >=64px height and scroll instead of squishing inside flex column.
  await browser('set','viewport','390','844');
  const listLayout=await evaluate(`
   view.unmount();
   const app=document.getElementById("mobile-app");
   const buildRows=(cls,count)=>Array.from({length:count},(_,i)=>{
    const b=document.createElement("button");
    b.type="button";
    b.className=cls;
    const av=document.createElement("span");
    av.className="orca-bot-avatar-wrap";
    const img=document.createElement("span");
    img.className="orca-bot-avatar";
    av.append(img);
    const main=document.createElement("span");
    main.className="orca-bot-main";
    const title=document.createElement("span");
    title.className="orca-bot-title-row";
    const name=document.createElement("span");
    name.className="orca-bot-name";
    name.textContent="Bot "+(i+1);
    title.append(name);
    const sub=document.createElement("span");
    sub.className="orca-bot-sub-row";
    const prev=document.createElement("span");
    prev.className="orca-bot-preview";
    prev.textContent="Idle";
    sub.append(prev);
    main.append(title,sub);
    b.append(av,main);
    return b;
   });
   app.innerHTML='<div id="route-root"><section class="details bots screen"><header class="page-header title-header"><h1>Bots</h1></header><div class="detail-list bots-list"><div class="inset-group orca-bots-list"></div></div><nav class="tab-bar" style="height:56px;flex:none"></nav></section></div>';
   const botsList=app.querySelector(".bots-list"),botsCard=app.querySelector(".orca-bots-list");
   botsCard.append(...buildRows("orca-bot-row",16));
   await new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)));
   const botRowHeights=[...botsCard.querySelectorAll(".orca-bot-row")].map(n=>Math.round(n.getBoundingClientRect().height));
   const botCardHeight=Math.round(botsCard.getBoundingClientRect().height);
   const botsScrollHeight=botsList.scrollHeight,botsClientHeight=botsList.clientHeight;
   botsList.scrollTop=botsScrollHeight;
   const botsScrolledTop=botsList.scrollTop;
   const lastBotRect=botsCard.lastElementChild.getBoundingClientRect(),botsListRect=botsList.getBoundingClientRect();
   const lastBotVisible=lastBotRect.bottom<=botsListRect.bottom+1&&lastBotRect.top>=botsListRect.top-1;

   app.innerHTML='<div id="route-root"><section class="details screen"><header class="page-header title-header"><h1>Agents</h1></header><div class="detail-list agents-list"><section class="agents-section"><div class="inset-group agents-group"></div></section></div><nav class="tab-bar" style="height:56px;flex:none"></nav></section></div>';
   const agentsList=app.querySelector(".agents-list"),agentsGroup=app.querySelector(".agents-group");
   for(let i=0;i<16;i++){
    const row=document.createElement("div");row.className="agent-list-row";
    const btn=document.createElement("button");btn.type="button";btn.className="agent-row-main";btn.textContent="Agent "+(i+1);
    row.append(btn);agentsGroup.append(row);
   }
   await new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)));
   const agentRowHeights=[...agentsGroup.querySelectorAll(".agent-list-row")].map(n=>Math.round(n.getBoundingClientRect().height));
   const agentsScrollHeight=agentsList.scrollHeight,agentsClientHeight=agentsList.clientHeight;
   return {botMin:Math.min(...botRowHeights),botCardHeight,botsScrollHeight,botsClientHeight,botsScrolledTop,lastBotVisible,agentMin:Math.min(...agentRowHeights),agentsScrollHeight,agentsClientHeight};
  `);
  assert(listLayout.botMin>=64,`orca-bot-row must keep >=64px height with 16 bots (got ${listLayout.botMin})`);
  assert(listLayout.botCardHeight>=16*64,`orca-bots-list must not shrink below row total (got ${listLayout.botCardHeight})`);
  assert(listLayout.botsScrollHeight>listLayout.botsClientHeight+250,`bots-list must scroll vertically (${listLayout.botsScrollHeight} vs ${listLayout.botsClientHeight})`);
  assert(listLayout.botsScrolledTop>200&&listLayout.lastBotVisible,'scrolling bots-list brings the 16th bot cleanly into view');
  assert(listLayout.agentMin>=64,`agent-list-row must keep >=64px height with 16 agents (got ${listLayout.agentMin})`);
  assert(listLayout.agentsScrollHeight>listLayout.agentsClientHeight+250,`agents-list must scroll vertically (${listLayout.agentsScrollHeight} vs ${listLayout.agentsClientHeight})`);

  // Real Chromium 390x844 & 320x844 verification of Active Jobs Strip + Inline Completion Card + Next Action Chips
  for (const vw of [390, 320]) {
   await browser('set','viewport',String(vw),'844');
   const inlineCheck = await evaluate(`
    const app=document.getElementById("mobile-app");
    app.innerHTML='<div class="session screen"><main class="terminal-mount"></main></div>';
    const root=app.querySelector("main");
    const calls=[];
    const el=(tag,text,cls)=>{const n=document.createElement(tag);if(cls)n.className=cls;if(text!==undefined)n.textContent=text;return n;};
    const button=(label,fn,cls)=>{const b=el("button",label,cls);b.type="button";b.addEventListener("click",fn);return b;};
    const state={sessions:new Map([[9,{id:9,state:"Done",cwd:"/repo"}]]),connection:{phase:"ready"},drafts:new Map(),chatCache:new Map(),snapshot:{capabilities:{chat_tail:true},orchestration:{runs:[{id:"r1",title:"Parallel",status:"active",coordinator_session_id:9}],tasks:[],dispatches:[{id:"d1",run_id:"r1",worker_name:"fix-login-long-worker",agent:"claude",status:"active",started_at_ms:1000}],gates:[],questions:[]}}};
    const items=[
     {uid:"u1",number:15,title:"모바일 채팅 인라인 액션 카드 및 상단 진행 바 구현",status:"needs_you",last_activity_at_ms:2000,events:[{id:1,kind:"commented",text:"Worker 'fix-login' finished: unit and browser tests passed",decisions:[]}]},
     {uid:"u2",number:16,title:"백그라운드 캐시 최적화 작업 진행 중",status:"working",last_activity_at_ms:1500,events:[]}
    ];
    const ctx={el,button,t:s=>s,icon:()=>el("span"),state,signal:new AbortController().signal,toast:()=>{},rpc:async req=>{calls.push(req);if(req.action==="chat_poll")return {generation:"gi",agent:"claude",bound:true,page_start:0,next_offset:2,session_state:"Done",items:[{id:"0:0",kind:"user",text:"확인해줘"},{id:"0:1",kind:"assistant",text:"완료했습니다.\\n<!-- suggestion: v0.5.9 릴리스 시작 -->\\n<!-- suggestion: 추가 테스트 보강 -->"}]};if(req.action==="bots.item.update")return {item:{...items[0],status:"done"}};return {ok:true};}};
    const handle=window.KrillMobile.chat.mount(root,{ctx,sessionId:9,botId:"krill",botSession:true,visible:true,getBotItems:()=>items});
    await new Promise(r=>setTimeout(r,80));
    await new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)));
    const strip=root.querySelector(".chat-jobs-strip");
    const feedEl=root.querySelector(".chat-feed");
    const rootTop=root.getBoundingClientRect().top;
    const feedTop=feedEl.getBoundingClientRect().top;
    const tab=root.querySelector(".chat-jobs-tab");
    const card=root.querySelector(".chat-action-card");
    const chips=[...root.querySelectorAll(".chat-next-chip")];
    const parallelBox=root.querySelector(".chat-parallel-turns");
    const fuPill=root.querySelector(".chat-parallel-followup-pill");
    const overflow=document.documentElement.scrollWidth;
    const composerRect=root.querySelector(".chat-composer").getBoundingClientRect();
    handle.unmount();
    return {vw:window.innerWidth,zeroTopClutter:Math.abs(feedTop-rootTop)<=1,noLegacyChrome:!strip&&!tab&&!card&&chips.length===0&&!parallelBox&&!fuPill,overflow,composerBottom:Math.round(composerRect.bottom)};
   `);
   assert(inlineCheck.zeroTopClutter, `chat feed must start right at top with 0px jobs banner overhead at ${vw}px`);
   assert(inlineCheck.noLegacyChrome, `Orca parity: removed jobs strip/action card/next chips/parallel turns must not render at ${vw}px`);
   assert.equal(inlineCheck.overflow, vw, `no horizontal overflow at ${vw}px (got ${inlineCheck.overflow})`);
   assert(inlineCheck.composerBottom <= 845, `composer must stay pinned within 844px viewport at ${vw}px (got ${inlineCheck.composerBottom})`);
  }

  // Real Chromium 390x844 scroll-teleport regressions (C1 cwd, C2 same-gen recovery, C3 streamingCard shrink-clamp, C4 header-shift relative readerAnchor).
  await browser('set','viewport','390','844');
  const teleportCheck = await evaluate(`
   const app=document.getElementById("mobile-app");
   app.innerHTML='<div class="session screen"><main class="terminal-mount"></main></div>';
   const root=app.querySelector("main");
   const el=(tag,text,cls)=>{const n=document.createElement(tag);if(cls)n.className=cls;if(text!==undefined)n.textContent=text;return n;};
   const button=(label,fn,cls)=>{const b=el("button",label,cls);b.type="button";b.addEventListener("click",fn);return b;};
   const sess={id:11,state:"Working",agent:"claude",cwd:"/work",groupKey:"cwd:/work"};
   const state={sessions:new Map([[11,sess]]),connection:{phase:"ready"},drafts:new Map(),chatCache:new Map(),snapshot:{capabilities:{chat_tail:true,bots_structured:true}}};
   const items=Array.from({length:24},(_,i)=>({id:"tp-"+i,kind:"assistant",text:"Teleport guard message "+i+" "+("Reading stable context ".repeat(14))}));
   let mode="normal";
   let chatState={bot_id:"b-tp",session_id:11,engine_mode:"structured",lifecycle:"live",active_agent_id:"claude",working:true,streaming_text:"Streaming block\\n".repeat(16)};
   const ctx={el,button,t:s=>s,icon:()=>el("span"),state,signal:new AbortController().signal,toast:()=>{},rpc:async req=>{
    if(req.action==="bots.chat.state")return structuredClone(chatState);
    if(req.action==="chat_poll"){
     if(mode==="recover"&&!req.latest)return {generation:"g-tp",agent:"claude",bound:false,reset:true,items:[],next_offset:0};
     return {generation:"g-tp",agent:"claude",bound:true,page_start:0,next_offset:items.length,items:items.slice()};
    }
    return {};
   }};
   const handle=window.KrillMobile.chat.mount(root,{ctx,sessionId:11,botId:"b-tp",botSession:true,visible:true,getBotSession:()=>({session_id:11,bot_id:"b-tp",live:true,working:chatState.working,engine_mode:"structured",lifecycle:chatState.lifecycle})});
   const waitFrames=()=>new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)));
   await new Promise(r=>setTimeout(r,80));await waitFrames();
   const feedEl=root.querySelector(".chat-feed"),jumpBtn=root.querySelector(".chat-jump-bottom");
   // Scroll up to mid-history
   feedEl.dispatchEvent(new PointerEvent("pointerdown",{bubbles:true}));
   feedEl.scrollTop=Math.max(100,Math.floor((feedEl.scrollHeight-feedEl.clientHeight)/2));
   feedEl.dispatchEvent(new Event("scroll"));await waitFrames();
   const midTop=feedEl.scrollTop;
   // C1: mid-session cwd + cwd: groupKey + empty agent flicker must NOT wipe or move scrollTop
   sess.cwd="/work/nested";sess.groupKey="cwd:/work/nested";sess.agent="";
   handle.update();await new Promise(r=>setTimeout(r,40));await waitFrames();
   const c1Top=feedEl.scrollTop,c1JumpHidden=jumpBtn.hidden;
   // C2: transient !bound + same-gen latest:true recovery with appended reply must NOT jump to bottom
   mode="recover";items.push({id:"tp-24",kind:"assistant",text:"Recovered tail reply ".repeat(10)});
   handle.update();await new Promise(r=>setTimeout(r,60));await waitFrames();
   const c2Top=feedEl.scrollTop,c2JumpHidden=jumpBtn.hidden;
   // C3: scroll near bottom (gap=30px) while streamingCard is tall, then remove streamingCard -> real Chromium clamps scrollTop & fires scroll at gap=0!
   mode="normal";
   const maxBefore=feedEl.scrollHeight-feedEl.clientHeight;
   feedEl.scrollTop=Math.max(0,maxBefore-30);
   feedEl.dispatchEvent(new Event("scroll"));await waitFrames();
   chatState={...chatState,working:false,streaming_text:""};
   await handle.refreshBotChatState(true);
   await new Promise(r=>setTimeout(r,80));await waitFrames();
   const afterShrinkJumpHidden=jumpBtn.hidden,afterShrinkTop=feedEl.scrollTop;
   // Now land the final committed reply -> must stay scrolled up, NOT teleport to bottom!
   items.push({id:"tp-25",kind:"assistant",text:"Final committed reply after streaming finished. ".repeat(20)});
   handle.update();await new Promise(r=>setTimeout(r,80));await waitFrames();
   const c3JumpHidden=jumpBtn.hidden,c3Gap=feedEl.scrollHeight-feedEl.scrollTop-feedEl.clientHeight,c3Top=feedEl.scrollTop;
   // C4: shift feed viewport top down by inserting a banner above feed during a poll -> anchor relative to feed stays within 1px!
   const anchorCard=feedEl.children[4];
   feedEl.scrollTop=anchorCard.offsetTop-60;
   feedEl.dispatchEvent(new Event("scroll"));await waitFrames();
   const relBefore=anchorCard.getBoundingClientRect().top-feedEl.getBoundingClientRect().top;
   const banner=el("div","Header shift","chat-test-shift");banner.style.height="48px";banner.style.flex="none";
   root.firstElementChild.prepend(banner);
   items.push({id:"tp-26",kind:"assistant",text:"Tail during header shift"});
   handle.update();await new Promise(r=>setTimeout(r,60));await waitFrames();
   const relAfter=anchorCard.getBoundingClientRect().top-feedEl.getBoundingClientRect().top;
   handle.unmount();
   return {midTop,c1Top,c1JumpHidden,c2Top,c2JumpHidden,afterShrinkJumpHidden,afterShrinkTop,c3JumpHidden,c3Gap,c3Top,relDelta:Math.abs(relAfter-relBefore)};
  `);
  assert(Math.abs(teleportCheck.c1Top-teleportCheck.midTop)<=1&&!teleportCheck.c1JumpHidden,`Chromium C1 failed: ${JSON.stringify(teleportCheck)}`);
  assert(Math.abs(teleportCheck.c2Top-teleportCheck.midTop)<=1&&!teleportCheck.c2JumpHidden,`Chromium C2 failed: ${JSON.stringify(teleportCheck)}`);
  assert(!teleportCheck.afterShrinkJumpHidden&&!teleportCheck.c3JumpHidden&&teleportCheck.c3Gap>10,`Chromium C3 shrink-clamp failed: ${JSON.stringify(teleportCheck)}`);
  assert(teleportCheck.relDelta<=1,`Chromium C4 feed-relative readerAnchor failed: delta=${teleportCheck.relDelta}`);
  // Orca-parity live Chromium layout checks: #230-1 composer zero-collision at 320x568 & uncapped at 1024x768, #230-11 single-row search + <mark> highlight, #230-14 blocked dot mask.
  await browser('set','viewport','320','568');
  const orcaNarrow=await evaluate(`
   const waitFrames=()=>new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)));
   const app=document.getElementById("mobile-app");
   app.replaceChildren();
   const screen=el("section",undefined,"session screen");
   const mainEl=el("main");mainEl.style.cssText="flex:1;min-height:0;display:flex;flex-direction:column";
   screen.append(mainEl);app.append(screen);
   const sess={id:91,agent:"claude",state:"Done",cwd:"/work",groupKey:"g91",pid:0};
   state.sessions.set(91,sess);
   state.snapshot={capabilities:{chat_tail:true,composer_models:true,command_catalog:true,bots_structured:true}};
   ctx.rpc=async q=>{
    if(q.action==="chat_poll")return {generation:"go1",agent:"claude",bound:true,page_start:0,next_offset:2,engine_mode:"structured",lifecycle:"at_rest",working:false,items:[
     {id:"o1",kind:"user",text:"https://example.com/v0.5.23입니다."},
     {id:"o2",kind:"assistant",text:"여기에 테이블 검색 대상이 있습니다."},
    ]};
    if(q.action==="chat_composer")return {supported:true,agent:"claude",model:"claude-sonnet-4-6",effort:"high",context:{percent:42}};
    return {};
   };
   window.orcaHandle=KrillMobile.chat.mount(mainEl,{
    ctx,sessionId:91,botSession:true,botId:"b91",
    agentIcon:key=>el("span",(key||"A").slice(0,1).toUpperCase(),"agent-icon"),
    getBotModel:()=>({agent:"claude",model:"claude-sonnet-4-6",label:"Sonnet 4.6",effort:"high"}),
    getBotAgents:()=>[{id:"claude",name:"Claude Code",current:true},{id:"codex",name:"Codex",current:false}],
   });
   await new Promise(r=>setTimeout(r,80));await waitFrames();
   const searchBtn=mainEl.querySelector(".chat-search-toggle");
   const pill=mainEl.querySelector(".composer-pill");
   const agentIcon=pill?.querySelector(".composer-pill-agent-icon");
   const effortEl=mainEl.querySelector(".composer-model-effort");
   const hasSeparateAgentPill=Boolean(mainEl.querySelector(".composer-agent-pill"));
   const sendBtn=mainEl.querySelector(".composer-send");
   const rowEl=mainEl.querySelector(".chat-status-row");
   const pr=pill.getBoundingClientRect(),srMain=sendBtn.getBoundingClientRect(),rr=rowEl.getBoundingClientRect();
   const iconR=agentIcon?agentIcon.getBoundingClientRect():null;
   const agentIconVisible=Boolean(agentIcon&&!agentIcon.hidden&&iconR&&iconR.width>0);
   const effortClipped=Boolean(effortEl&&effortEl.scrollWidth>effortEl.clientWidth+1);
   const searchDisplay=getComputedStyle(searchBtn).display;
   const trailingBox=el("div",undefined,"chat-status-row");
   const trWrap=el("div",undefined,"composer-trailing");
   const trVoice=el("button","V","icon-button voice-btn");
   const trSend=el("button","S","icon-button primary composer-send-btn bot-group-send-btn");
   trWrap.append(trVoice,trSend);trailingBox.append(trWrap);mainEl.append(trailingBox);
   await waitFrames();
   const vr=trVoice.getBoundingClientRect(),sr=trSend.getBoundingClientRect();
   trailingBox.remove();
   window.orcaHandle.openSearch();await waitFrames();
   const sBar=mainEl.querySelector(".chat-search-bar");
   const sIn=mainEl.querySelector(".chat-search-input");
   sIn.value="테이블";sIn.dispatchEvent(new Event("input"));await waitFrames();
   const sBarH=sBar.getBoundingClientRect().height;
   const marks=[...mainEl.querySelectorAll("mark.chat-search-mark")].map(m=>({text:m.textContent,active:m.classList.contains("chat-search-mark-active")}));
   window.orcaHandle.closeSearch();await waitFrames();
   const marksAfter=mainEl.querySelectorAll("mark.chat-search-mark").length;
   const blockedDot=el("span",undefined,"status-dot blocked");
   mainEl.append(blockedDot);
   const blockedMask=getComputedStyle(blockedDot).webkitMaskImage||getComputedStyle(blockedDot).maskImage;
   return {searchDisplay,hasSeparateAgentPill,agentIconVisible,pillW:pr.width,pillR:pr.right,sendL:srMain.left,rowR:rr.right,overflow:document.documentElement.scrollWidth,effortClipped,effortSW:effortEl?.scrollWidth||0,effortCW:effortEl?.clientWidth||0,trailingSameRow:Math.abs(vr.top-sr.top)<=2&&vr.right<=sr.left+0.5,sBarH,marks,marksAfter,blockedMask};
  `);
  assert.equal(orcaNarrow.searchDisplay,'none',`#230-1: search toggle hidden at 320px (${JSON.stringify(orcaNarrow)})`);
  assert.equal(orcaNarrow.hasSeparateAgentPill,false,`unified pill omits separate .composer-agent-pill (${JSON.stringify(orcaNarrow)})`);
  assert.equal(orcaNarrow.agentIconVisible,true,`unified pill shows provider icon (${JSON.stringify(orcaNarrow)})`);
  assert(orcaNarrow.pillW>=44&&orcaNarrow.pillR<=orcaNarrow.sendL+0.5&&orcaNarrow.overflow<=320,`#230-1: 320px unified pill keeps legible width without colliding (${JSON.stringify(orcaNarrow)})`);
  assert.equal(orcaNarrow.effortClipped,false,`#243: .composer-model-effort stays unclipped at 320px (${JSON.stringify(orcaNarrow)})`);
  assert.equal(orcaNarrow.trailingSameRow,true,`#243: .composer-trailing voice and send buttons share one horizontal row (${JSON.stringify(orcaNarrow)})`);
  assert(orcaNarrow.sBarH<=54,`#230-11: 320px search bar stays single-row (${orcaNarrow.sBarH}px)`);
  assert(orcaNarrow.marks.length===1&&orcaNarrow.marks[0].text==='테이블'&&orcaNarrow.marks[0].active,`#230-11: live Chromium renders active inline <mark> (${JSON.stringify(orcaNarrow.marks)})`);
  assert.equal(orcaNarrow.marksAfter,0,'#230-11: closing search cleans up <mark> in live Chromium');
  assert.equal(orcaNarrow.blockedMask,'none',`#230-14: .status-dot.blocked has no ? SVG mask (${orcaNarrow.blockedMask})`);
  await browser('set','viewport','1024','768');
  const orcaWide=await evaluate(`
   const waitFrames=()=>new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)));
   const pill=document.querySelector(".composer-pill");
   const sendBtn=document.querySelector(".composer-send");
   const effortEl=document.querySelector(".composer-model-effort");
   const hasSeparateAgentPill=Boolean(document.querySelector(".composer-agent-pill"));
   const pr=pill.getBoundingClientRect(),sr=sendBtn.getBoundingClientRect();
   const effortClipped=Boolean(effortEl&&effortEl.scrollWidth>effortEl.clientWidth+1);
   pill.click();await waitFrames();
   const dialog=document.querySelector("dialog.chat-model-sheet");
   const sugg=document.querySelector(".chat-composer-suggestions");
   const sheetOpen=Boolean(dialog&&dialog.open);
   const sheetKind=sugg?.dataset?.kind||"";
   const optionsRows=document.querySelectorAll(".chat-options-group button").length;
   if(dialog?.open&&typeof dialog.close==="function")dialog.close();
   window.orcaHandle?.unmount?.();
   return {hasSeparateAgentPill,pillW:pr.width,pillR:pr.right,sendL:sr.left,overflow:document.documentElement.scrollWidth,effortClipped,sheetOpen,sheetKind,optionsRows};
  `);
  assert.equal(orcaWide.hasSeparateAgentPill,false,`1024px omits separate .composer-agent-pill (${JSON.stringify(orcaWide)})`);
  assert(orcaWide.pillW>=44&&orcaWide.pillR<=orcaWide.sendL+0.5&&orcaWide.overflow<=1024&&!orcaWide.effortClipped,`1024px unified pill stays unclipped without colliding (${JSON.stringify(orcaWide)})`);
  assert.equal(orcaWide.sheetOpen,true,`tapping unified pill opens Chat options dialog (${JSON.stringify(orcaWide)})`);
  assert.equal(orcaWide.sheetKind,'options',`unified pill sheet opens in options kind (${JSON.stringify(orcaWide)})`);
  assert(orcaWide.optionsRows>=1,`Chat options sheet renders drill-down rows (${JSON.stringify(orcaWide)})`);
  // Touch-guard regression: userTouching survives partial multitouch lift, resets on last finger, blur, visibilitychange, and setVisible(false).
  const touchGuards=await evaluate(`
   state.chatCache.clear();
   const recs=Array.from({length:40},(_,i)=>({id:"t"+i,kind:"assistant",text:"Row "+i+" ".repeat(20)}));
   ctx.rpc=async q=>q.action==="chat_poll"?{generation:"g-touch",agent:"codex",bound:true,page_start:0,next_offset:recs.length,items:recs}:{};
   const h=KrillMobile.chat.mount(document.querySelector("main"),{ctx,sessionId:7});
   const f=document.querySelector(".chat-feed");
   const waitFrames=()=>new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)));
   await waitFrames();
   f.scrollTop=f.scrollHeight;f.dispatchEvent(new Event("scroll"));
   const fireTouch=(type,count)=>{const ev=new Event(type,{bubbles:true,cancelable:true});Object.defineProperty(ev,"touches",{value:Array.from({length:count},(_,i)=>({identifier:i,clientX:100+i*10,clientY:200}))});f.dispatchEvent(ev);};
   // 1) Multi-touch: lifting 1 of 2 fingers keeps userTouching=true (pinLatest suppressed).
   fireTouch("touchstart",2);
   fireTouch("touchend",1);
   const midTop=f.scrollTop-120;
   f.scrollTop=midTop;
   h.setVisible(true);
   window.dispatchEvent(new Event("resize"));
   const pinnedWhileOneFinger=f.scrollHeight-f.scrollTop-f.clientHeight<=2;
   // 2) Last finger lifted resets userTouching=false.
   fireTouch("touchend",0);
   // 3) Window blur resets stuck touchstart (so next ResizeObserver layout change pins to bottom).
   f.scrollTop=midTop;
   fireTouch("touchstart",1);
   window.dispatchEvent(new Event("blur"));
   const composer=document.querySelector(".chat-composer");
   const prevComposerPadding=composer.style.paddingBottom;
   composer.style.paddingBottom="24px";
   await waitFrames();
   const afterBlurGap=f.scrollHeight-f.scrollTop-f.clientHeight;
   composer.style.paddingBottom=prevComposerPadding;
   await waitFrames();
   // 4) setVisible(false) resets stuck touchstart.
   f.scrollTop=midTop;
   fireTouch("touchstart",1);
   h.setVisible(false);
   h.setVisible(true);
   await waitFrames();
   const afterSetVisibleGap=f.scrollHeight-f.scrollTop-f.clientHeight;
   // 5) visibilitychange hidden resets stuck touchstart.
   f.scrollTop=midTop;
   fireTouch("touchstart",1);
   Object.defineProperty(document,"hidden",{configurable:true,get:()=>true});
   document.dispatchEvent(new Event("visibilitychange"));
   Object.defineProperty(document,"hidden",{configurable:true,get:()=>false});
   document.dispatchEvent(new Event("visibilitychange"));
   await waitFrames();
   const afterVisGap=f.scrollHeight-f.scrollTop-f.clientHeight;
   h.unmount();
   return {pinnedWhileOneFinger,afterBlurGap,afterSetVisibleGap,afterVisGap};
  `);
  assert.equal(touchGuards.pinnedWhileOneFinger,false,'partial multi-touch lift keeps userTouching=true so pinLatest does not snap');
  assert(touchGuards.afterBlurGap<=2,`window blur reset clears stuck userTouching (${JSON.stringify(touchGuards)})`);
  assert(touchGuards.afterSetVisibleGap<=2,`setVisible(false) reset clears stuck userTouching (${JSON.stringify(touchGuards)})`);
  assert(touchGuards.afterVisGap<=2,`visibilitychange hidden reset clears stuck userTouching (${JSON.stringify(touchGuards)})`);
  console.log('PASS Chromium 390x844, 320x568 & 1024x768 chat prefetch, automatic pagination, no manual earlier button, bots/agents 64px scroll layout, Orca parity, stable reader anchor, trusted touch, dictation stability, immediate scroll-to-bottom on submit, bulk work-process toggle, C1-C4 scroll-teleport guards, 320px/1024px unified composer pill + Chat options sheet, single-row search <mark> highlight, blocked dot mask & multitouch/blur/visibilitychange guards');
 }finally{for(const p of pending.values()){clearTimeout(p.timer);p.reject(Error('CDP closed'));}socket?.close();await browser('close').catch(()=>{});await new Promise(resolve=>server.close(resolve));}
}
main().catch(error=>{console.error(error);process.exitCode=1;});
