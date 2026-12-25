// Standalone terminal adapter regression harness: node crates/krilld/tests/mobile_terminal.cjs
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path'),vm=require('node:vm');
const source=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/terminal.js'),'utf8');
const appSource=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.js'),'utf8');
const mkKeyboardSource=appSource.slice(appSource.indexOf('globalThis.MkKeyboard='),appSource.indexOf('\n(()=>{'));
class Element extends EventTarget {
 constructor(tag){super();this.tagName=tag;this.children=[];this.dataset={};this.attrs={};this.style={setProperty(k,v){this[k]=v;},removeProperty(k){delete this[k];}};this.classList={add(){},remove(){}};this.value='';this.clientWidth=390;this.scrollTop=0;this.scrollHeight=0;this.namespaceURI='http://www.w3.org/2000/svg';}
 get textContent(){return this.children.length?this.children.map(c=>typeof c==='string'?c:c.textContent).join(''):this.text??'';}
 set textContent(v){this.children=[];this.text=v;}
 append(...nodes){this.children.push(...nodes);for(const n of nodes)if(typeof n==='object')n.parent=this;}
 prepend(...nodes){this.children.unshift(...nodes);for(const n of nodes)if(typeof n==='object')n.parent=this;}
 replaceChildren(...nodes){this.children=[];this.append(...nodes);}
 setAttribute(k,v){this.attrs[k]=v;}
 getAttribute(k){return this.attrs[k];}
 remove(){if(this.parent)this.parent.children=this.parent.children.filter(n=>n!==this);}
 replaceWith(node){const p=this.parent;if(!p)return;p.children[p.children.indexOf(this)]=node;node.parent=p;}
 focus(){this.dispatchEvent(new Event('focus'));}
 blur(){this.dispatchEvent(new Event('blur'));}
 getContext(){const calls=this.calls={fillText:0,fillRect:0,font:0,draws:0},state={fillStyle:'',strokeStyle:''};return new Proxy(state,{get:(t,k)=>k==='fillText'?s=>{calls.fillText++;calls.texts?.push(s);}:k==='fillRect'?(x,y,w,h)=>{calls.fillRect++;calls.rects?.push([x,y,w,h,t.fillStyle]);}:k==='strokeRect'?(x,y,w,h)=>{calls.strokes?.push([x,y,w,h,t.strokeStyle]);}:k==='setTransform'?()=>{calls.draws++;}:typeof t[k]!=='undefined'?t[k]:()=>{},set:(t,k,v)=>{t[k]=v;if(k==='font')calls.font++;return true;}});}
 setPointerCapture(){}
}
function fixture(){
 globalThis.MkCrypto={enc:new TextEncoder(),concat:(...arrays)=>{const out=new Uint8Array(arrays.reduce((n,a)=>n+a.length,0));let at=0;for(const a of arrays){out.set(a,at);at+=a.length;}return out;},unhex:()=>new Uint8Array(32),hex:()=>'',sha256:a=>a,Channel:class{seal(a){return a;}open(a){return new Uint8Array(a);}}};
 globalThis.sockets=[];globalThis.FakeSocket=class extends EventTarget {
  constructor(){super();this.readyState=1;this.sent=[];sockets.push(this);}
  send(data){this.sent.push(data);if(this.autoAck&&data instanceof Uint8Array&&data[4]===0x13){const r=MkTerminalCodec.reader(data.slice(5)),id=r.n();queueMicrotask(()=>this.frame(0x27,MkTerminalCodec.v(id),MkTerminalCodec.v(0)));}}
  message(data){const e=new Event('message');e.data=data;this.dispatchEvent(e);}
  frame(kind,...bytes){this.message(MkTerminalCodec.frame(kind,MkCrypto.concat(...bytes)));}
  close(){if(this.readyState===3)return;this.readyState=3;this.dispatchEvent(new Event('close'));}
  handshake(features=(1n<<56n)|8192n|4096n|5n){const T=MkTerminalCodec;this.message(JSON.stringify({version:2,challenge:''}));this.message(new TextEncoder().encode('{}'));this.frame(1,T.v(1),T.v(1),T.v(features));this.frame(0x2c,T.v(0));}
  screen(text='Krill · live terminal'){const T=MkTerminalCodec,C=MkCrypto,chars=[...text],cell=ch=>C.concat(T.text(ch),T.v(0),T.v(0),T.v(0),T.v(0),T.v(0));this.frame(0x21,T.v(1),T.v(1),T.v(1),T.v(4),T.v(0),T.v(80),T.v(24),T.v(2),T.v(0),T.v(chars.length),...chars.map(cell),T.v(3),T.v(1),T.v(2),T.v(1),T.v(4),T.text('Terminal #7'));}
  question(lines,done=true){const T=MkTerminalCodec,C=MkCrypto,cell=ch=>C.concat(T.text(ch),T.v(0),T.v(0),T.v(0),T.v(0),T.v(0)),rows=lines.map((text,y)=>C.concat(T.v(2),T.v(y),T.v([...text].length),...[...text].map(cell)));this.frame(0x21,T.v(1),T.v(1),T.v(done?1:0),T.v(rows.length+1),T.v(0),T.v(80),T.v(24),...rows);}
 };
 globalThis.mountFixture=(root,sessionId=7,extra={})=>KrillMobile.terminal.mount(root,{sessionId,connect:()=>({socket:new FakeSocket(),credentials:{device_id:'fixture',credential:''}}),...extra});
}
const viewport=Object.assign(new EventTarget(),{scale:1,height:844,offsetTop:0});
const globalEvents=new EventTarget(),storage=new Map(),timers=new Map();let clock=0,nextTimer=0;
const context=vm.createContext({Event,EventTarget,AbortController,TextEncoder,TextDecoder,Uint8Array,DataView,Map,Set,Promise,console,queueMicrotask,crypto:require('node:crypto').webcrypto,innerHeight:844,devicePixelRatio:1,visualViewport:viewport,document:Object.assign(new EventTarget(),{visibilityState:'visible',documentElement:new Element('html'),createElement:tag=>new Element(tag),createElementNS:(_,tag)=>new Element(tag)}),localStorage:{getItem:k=>storage.get(k),setItem:(k,v)=>storage.set(k,v)},addEventListener:globalEvents.addEventListener.bind(globalEvents),setTimeout:(fn,delay)=>{const id=++nextTimer;timers.set(id,{fn,at:clock+delay});return id;},clearTimeout:id=>timers.delete(id)});
vm.runInContext(`(${fixture})()`,context);vm.runInContext(mkKeyboardSource,context);vm.runInContext(source,context);
const api=context.KrillMobile.terminal,T=context.MkTerminalCodec,C=context.MkCrypto;
const event=(el,type,props={})=>{const e=new Event(type,{cancelable:true});Object.assign(e,props);el.dispatchEvent(e);return e;};
const find=(root,cls)=>{if(root.className?.split(' ').includes(cls))return root;for(const c of root.children||[]){const found=find(c,cls);if(found)return found;}};
const key=(root,id)=>find(root,'keybar').children.find(el=>el.dataset.keyId===id);
const flush=async()=>{for(let i=0;i<8;i++)await Promise.resolve();};
async function advance(ms){const end=clock+ms;for(;;){const next=[...timers].filter(([,t])=>t.at<=end).sort((a,b)=>a[1].at-b[1].at)[0];if(!next)break;clock=next[1].at;timers.delete(next[0]);next[1].fn();await flush();}clock=end;await flush();}
const inputs=socket=>Array.from(socket.sent).filter(a=>a instanceof Uint8Array&&a[4]===0x13).map(a=>{const r=T.reader(a.slice(5));r.n();return r.text();});
async function testFrozenRoleReply(){
 // iOS freezes a hidden home-screen app: the hide-time role request must not time out on the frozen clock,
 // yet a terminal socket that really died in the background is still found one role window after returning.
 const doc=context.document,hide=async()=>{doc.hidden=true;doc.visibilityState='hidden';doc.dispatchEvent(new Event('visibilitychange'));await flush();},show=async()=>{doc.hidden=false;doc.visibilityState='visible';doc.dispatchEvent(new Event('visibilitychange'));await flush();};
 let {root,handle,socket}=await mount(2101,{preferences:{fitToPhone:false}});
 const roles=()=>socket.sent.filter(a=>a[4]===0x17).length,before=roles();
 await hide();assert.equal(roles(),before+1,'hiding releases the terminal size');
 await advance(30000);assert.equal(socket.readyState,1,'time frozen in the background is not a terminal timeout');
 await show();assert.equal(roles(),before+2,'returning asks the daemon once more');
 socket.frame(0x2c,T.v(0));socket.frame(0x2c,T.v(0));await flush();await advance(6000);
 assert.equal(socket.readyState,1);assert.notEqual(root.dataset.phase,'disconnected');handle.unmount();
 ({root,handle,socket}=await mount(2102,{preferences:{fitToPhone:false}}));
 await hide();await advance(30000);await show();await advance(4900);assert.equal(socket.readyState,1);
 await advance(200);assert.notEqual(socket.readyState,1,'a dead socket is found within one role window');assert.equal(root.dataset.phase,'disconnected');handle.unmount();
 delete doc.hidden;
}
async function mount(id=7,extra={}){const root=new Element('div'),handle=context.mountFixture(root,id,extra);await flush();const socket=context.sockets.at(-1);socket.handshake();socket.screen();await flush();return {root,handle,socket};}
async function testHiddenPaint(){
 const hidden=await mount(1901,{visible:false,preferences:{fitToPhone:false}});
 // Locate the actual canvas without relying on the wrapper's class.
 function getCanvas(node){if(node.tagName==='canvas')return node;for(const child of node.children||[]){const c=getCanvas(child);if(c)return c;}}
 const paint=getCanvas(hidden.root);for(let n=0;n<10;n++){hidden.socket.screen('hidden '+n);await advance(16);}await advance(500);assert.equal(paint.calls.draws,0);assert.equal(paint.getAttribute('aria-label'),undefined);assert.match(hidden.handle.text(),/hidden 9/,'hidden wire frames still decode into current model');
 await hidden.handle.setVisible(true);await advance(16);assert.equal(paint.calls.draws,1);await advance(500);assert.match(paint.getAttribute('aria-label'),/hidden 9/);context.document.visibilityState='hidden';context.document.dispatchEvent(new Event('visibilitychange'));await flush();const draws=paint.calls.draws,label=paint.getAttribute('aria-label');hidden.socket.screen('background current');await advance(600);assert.equal(paint.calls.draws,draws);assert.equal(paint.getAttribute('aria-label'),label);context.document.visibilityState='visible';context.document.dispatchEvent(new Event('visibilitychange'));await advance(16);assert.equal(paint.calls.draws,draws+1);assert.match(hidden.handle.text(),/background current/);hidden.handle.unmount();
 console.log('PASS hidden canvas draws/aria 0, model decode retained, restore full paint once (view and document visibility)');
}
async function testInsertText(){
 const {root,handle,socket}=await mount(910,{stateKey:'quick-host:910',preferences:{fitToPhone:false,inputMode:'direct'}});socket.autoAck=true;
 assert.equal(handle.insertText(null),false);assert.equal(handle.insertText('\r\n\x1b\r\n'),false);
 assert.equal(handle.insertText('\r\n/krill-orchestration \r\n'),true);await flush();assert.equal(inputs(socket).at(-1),'/krill-orchestration ');assert(!inputs(socket).at(-1).includes('\r'));
 handle.setInputMode('buffered');const command=find(root,'command-input'),before=inputs(socket).length;
 assert.equal(handle.insertText('/ship-dev'),true);assert.equal(command.value,'/ship-dev');assert.equal(command.selectionStart,9);assert.equal(new Map(api.snapshotDrafts()).get('quick-host:910'),'/ship-dev');
 command.value='git OLD --short';command.selectionStart=4;command.selectionEnd=7;handle.insertText('status');assert.equal(command.value,'git status --short');assert.equal(command.selectionEnd,10);
 command.selectionStart=command.selectionEnd=undefined;handle.insertText(' ');assert.equal(command.value,'git status --short ');await flush();assert.equal(inputs(socket).length,before,'buffered insertion never submits');handle.unmount();
 console.log('PASS saved text insertion: direct PTY bytes omit Enter, trailing space kept, buffered selection/cursor and host draft updated without send');
}
async function testLivePreview(){
 const {root,handle,socket}=await mount(1951,{preferences:{inputMode:'direct',fitToPhone:false}}),capture=find(root,'live-capture'),live=find(root,'live-input-copy'),title=live.children[0],detail=live.children[1],keybar=find(root,'keybar');handle.focus();
 assert.deepEqual(keybar.children.slice(4,11).map(b=>b.dataset.keyId),['escape','tab','enter','shiftTab','space','backspace','delete']);assert(!keybar.children.some(b=>/^arrow/.test(b.dataset.keyId||'')),'default arrows live on the joystick');assert.equal(keybar.children[0],find(root,'recent-input'));
 const compose=find(root,'direct-toggle');assert.equal(compose.children[0].tagName,'svg');assert.equal(compose.getAttribute('aria-pressed'),'false');assert.equal(compose.getAttribute('aria-label'),'Compose input');
 assert.deepEqual(keybar.children.slice(1,4).map(b=>b.dataset.keyId),['ctrl','alt','shift']);assert.deepEqual(keybar.children.slice(1,4).map(b=>b.textContent),['⌃','⌥','⇧']);assert.equal(capture.parent,find(root,'accessory-row'));
 capture.value='hello';event(capture,'input');assert.equal(detail.textContent,'hello');assert.deepEqual(inputs(socket),['hello']);
 await advance(1000);assert.equal(root.dataset.phase,'input-pending');assert.match(title.textContent,/Waiting for input/);assert.equal(detail.textContent,'hello');
 socket.screen('output while ACK waits');assert.equal(detail.textContent,'hello');socket.frame(0x27,T.v(1),T.v(0));await flush();assert.equal(title.textContent,'Live input');assert.equal(detail.textContent,'hello');
 event(viewport,'resize');await advance(16);assert.equal(detail.textContent,'hello','Viewport refresh never overwrites preview');
 event(capture,'compositionstart');capture.value='helloㅎ';event(capture,'input',{isComposing:true});assert.equal(detail.textContent,'helloㅎ');assert.deepEqual(inputs(socket),['hello']);
 capture.value='hello한';event(capture,'input',{isComposing:true});assert.equal(detail.textContent,'hello한');event(capture,'compositionend',{data:'한'});event(capture,'input',{inputType:'insertFromComposition'});await flush();assert.deepEqual(inputs(socket),['hello','한']);assert.equal(detail.textContent,'hello한');
 socket.autoAck=true;capture.value='hello';event(capture,'input',{inputType:'deleteContentBackward'});await flush();assert.deepEqual(inputs(socket),['hello','한','\x7f']);assert.equal(detail.textContent,'hello');
 event(capture,'keydown',{key:'Enter'});await flush();assert.equal(inputs(socket).at(-1),'\r');assert.equal(detail.dataset.preview,'false');assert.equal(capture.value,'');
 handle.setInputMode('buffered');assert.equal(compose.getAttribute('aria-pressed'),'true');handle.setInputMode('direct');handle.focus();capture.value='not replayed';event(capture,'input');socket.close();await flush();assert.equal(detail.dataset.preview,'false');handle.unmount();
 const again=await mount(1951,{preferences:{inputMode:'direct',fitToPhone:false}});assert.deepEqual(inputs(again.socket),[]);assert.equal(find(again.root,'live-input-copy').children[1].dataset.preview,'false');again.handle.unmount();
 console.log('PASS Orca dock order/icon, stable live preview through delayed ACK/output/viewport, IME no duplicate commit, backspace, Enter and reconnect no replay');
}
async function testPageZoom(){
 const doc=context.document,assetsDir=path.join(__dirname,'../src/mobile/assets');
 const html=fs.readFileSync(path.join(assetsDir,'index.html'),'utf8'),css=fs.readFileSync(path.join(assetsDir,'app.css'),'utf8');
 assert.match(html,/<meta name="viewport" content="[^"]*minimum-scale=1[^"]*maximum-scale=1[^"]*user-scalable=no[^"]*">/,'index.html locks viewport zoom');
 assert.match(css,/-webkit-text-size-adjust:100%/,'CSS prevents iOS text auto-inflation');
 assert.match(css,/\.bot-item-form textarea,\.bot-docs-card textarea\{[^}]*font-size:calc\(16px \* var\(--ui-scale,1\)\)/,'bot textareas stay >=16px to prevent iOS focus auto-zoom');
 assert(!/\.bot-item-form textarea,\.bot-docs-card textarea\{[^}]*\bfont:inherit\b/.test(css),'bot textareas do not reset font-size below 16px');
 assert.equal(event(doc,'touchstart',{touches:[{}]}).defaultPrevented,false,'one finger touchstart stays passive for compositor scroll');
 assert.equal(event(doc,'touchmove',{touches:[{}]}).defaultPrevented,false,'one finger keeps native scrolling');
 // Two-finger touchstart attaches dynamic non-passive touchmove guard and detaches on touchend.
 assert.equal(event(doc,'touchstart',{touches:[{},{}]}).defaultPrevented,false,'touchstart remains passive on document');
 assert.equal(event(doc,'touchmove',{touches:[{},{}]}).defaultPrevented,true,'two-finger touchmove cannot zoom the page outside the terminal');
 event(doc,'touchend',{touches:[]});
 for(const type of ['gesturestart','gesturechange','gestureend'])assert.equal(event(doc,type).defaultPrevented,true,'Safari native page zoom is cancelled');
 assert.equal(event(doc,'wheel',{ctrlKey:false,deltaY:-10}).defaultPrevented,false,'plain wheel scroll is untouched');
 let scale;const {root,handle}=await mount(1952,{preferences:{fitToPhone:false},onPreferenceChange:p=>{scale=p.textScale;}}),port=find(root,'terminal-scroll'),dock=find(root,'command-dock');
 assert.equal(event(port,'wheel',{ctrlKey:true,deltaY:-10}).defaultPrevented,true,'trackpad/Ctrl+wheel zoom-in on terminal is cancelled');
 const touches=distance=>[{clientX:100,clientY:100},{clientX:100+distance,clientY:100}];
 // The document capture guard must leave the terminal's own listeners reachable.
 const start=new Event('touchstart',{cancelable:true});start.touches=touches(100);doc.dispatchEvent(start);port.dispatchEvent(start);
 const move=new Event('touchmove',{cancelable:true});move.touches=touches(150);doc.dispatchEvent(move);port.dispatchEvent(move);
 assert(move.defaultPrevented);event(port,'touchend',{touches:[]});event(doc,'touchend',{touches:[]});assert.equal(scale,1.5,'pinch still changes only terminal text');assert.equal(dock.style.transform,undefined);
 // If iOS/Accessibility still forces visualViewport.scale > 1, never trap the user:
 // allow pinch-out/zoom-out while continuing to block further zoom-in, and auto-reset viewport meta on settle.
 const metaWrites=[],scrollCalls=[];const fakeMeta={setAttribute(k,v){if(k==='content')metaWrites.push(v);}};
 const prevQuery=doc.querySelector,prevScrollTo=context.scrollTo;
 doc.querySelector=sel=>sel==='meta[name="viewport"]'?fakeMeta:null;
 context.scrollTo=(x,y)=>scrollCalls.push([x,y]);
 try{
  viewport.scale=1.35;
  assert.equal(event(doc,'touchstart',{touches:touches(150)}).defaultPrevented,false,'zoomed-in page allows starting a zoom-out pinch');
  assert.equal(event(doc,'touchmove',{touches:touches(180)}).defaultPrevented,true,'zoomed-in page still blocks pinching further in');
  assert.equal(event(doc,'touchmove',{touches:touches(100)}).defaultPrevented,false,'zoomed-in page allows pinching inward to zoom out');
  event(doc,'touchend',{touches:[]});
  await advance(80);
  assert.equal(metaWrites.length,2,'settling while zoomed rewrites viewport meta to snap back to 1x');
  assert(metaWrites[1].includes('maximum-scale=1,user-scalable=no'));
  assert.deepEqual(scrollCalls.at(-1),[0,0]);
  assert.equal(event(doc,'gesturestart',{scale:1}).defaultPrevented,false,'Safari gesturestart allowed while zoomed so scale<1 can unzoom');
  assert.equal(event(doc,'gesturechange',{scale:1.2}).defaultPrevented,true,'Safari gesturechange still blocks zooming in further');
  assert.equal(event(doc,'gesturechange',{scale:0.7}).defaultPrevented,false,'Safari gesturechange allows zooming back out');
  assert.equal(event(port,'wheel',{ctrlKey:true,deltaY:-10}).defaultPrevented,true,'Ctrl+wheel zoom-in on terminal still blocked while zoomed');
  assert.equal(event(port,'wheel',{ctrlKey:true,deltaY:10}).defaultPrevented,false,'Ctrl+wheel zoom-out on terminal allowed while zoomed');
  // Cooldown prevents infinite resize-reset loops if browser ignores viewport reset.
  const beforeWrites=metaWrites.length;
  viewport.dispatchEvent(new Event('resize'));
  await advance(80);
  assert.equal(metaWrites.length,beforeWrites,'cooldown suppresses repeated viewport rewrites');
 }finally{
  handle.unmount();
  viewport.scale=1;
  viewport.dispatchEvent(new Event('resize'));
  await advance(80);
  doc.querySelector=prevQuery;
  context.scrollTo=prevScrollTo;
 }
 console.log('PASS page/Safari zoom blocked, single-finger scroll retained, terminal pinch still changes text only, zoomed-in recovery never traps user');
}
async function testQuestions(){
 const {root,handle,socket}=await mount(1960,{preferences:{fitToPhone:false}}),panel=find(root,'terminal-question');
 const choices=()=>panel.children.filter(n=>n.tagName==='button'),menu=['Which approach?', '› 1. Use the existing service (Recommended)', '     Keeps current credentials', '  2. Create a new service', '  3. 직접 입력', '     다른 방법을 설명합니다', 'Press enter to confirm or esc to cancel'];
 assert.equal(panel.hidden,true);socket.question(menu);assert.equal(panel.hidden,false);assert.equal(choices().length,3);assert.match(choices()[0].textContent,/Keeps current credentials/);assert.match(choices()[2].textContent,/다른 방법/);
 let focused=0;find(root,'live-capture').addEventListener('focus',()=>focused++);const old=choices()[2];event(old,'click');event(old,'click');await flush();assert.deepEqual(inputs(socket),['\x1b[B\x1b[B\r']);assert(choices().every(b=>b.disabled));assert.equal(focused,0,'answers do not open the software keyboard');
 socket.frame(0x27,T.v(1),T.v(0));await flush();event(old,'click');assert.equal(inputs(socket).length,1,'ACK alone cannot resubmit the same visible question');
 socket.question(['Apply the change?', '  1. Yes', '  2. Always allow', '❯ 3. No', 'Enter to select · Esc to cancel']);event(old,'click');assert.equal(inputs(socket).length,1,'detached answer from a previous question is inert');
 socket.autoAck=true;event(choices()[0],'click');await flush();assert.equal(inputs(socket).at(-1),'\x1b[A\x1b[A\r');
 socket.frame(0x2b,Uint8Array.of(0),T.v(1));socket.question(['Choose a plan', '❯ 1. Basic', '  2. Advanced', 'Enter to select']);event(choices()[1],'click');await flush();assert.equal(inputs(socket).at(-1),'\x1bOB\r','application cursor mode uses SS3');
 socket.question(['Pick features', '❯ ☐ Search', '  ☑ Export', 'Space to select · Enter to submit']);assert.equal(choices().length,3);assert.equal(choices()[0].getAttribute('aria-checked'),'false');assert.equal(choices()[1].getAttribute('aria-checked'),'true');event(choices()[1],'click');await flush();assert.equal(inputs(socket).at(-1),'\x1bOB ');assert(choices().every(b=>b.disabled));
 socket.question(['Pick features', '  ☐ Search', '❯ ☐ Export', 'Space to select · Enter to submit']);assert.equal(choices()[1].getAttribute('aria-checked'),'false');event(choices().at(-1),'click');await flush();assert.equal(inputs(socket).at(-1),'\r','multi-select submits only with the explicit button');
 const invalid=[['1. Documentation','2. More documentation','Enter to select'],['❯ 1. Yes','2. No'],['❯ 1. Yes','3. No','Enter to select'],['❯ 1. Yes','2. No','Space to select · Enter to submit'],['❯ 1. Yes','2. No','Enter to select','$ echo done'],['❯ 1. [ ] Yes','2. No','Enter to submit'],['❯ 1. Only','Enter to select'],['❯ 1. First',...Array.from({length:12},(_,i)=>`${i+2}. Option`),'Enter to select']];
 for(const lines of invalid){socket.question(lines);assert.equal(panel.hidden,true,lines.join('\n'));}
 socket.question(menu);const prior=choices()[1],before=inputs(socket).length;socket.question(menu,false);assert.equal(panel.hidden,true);event(prior,'click');assert.equal(inputs(socket).length,before,'partial screen frames cannot answer');socket.question(menu);
 handle.setInputActive(false);event(prior,'click');assert.equal(inputs(socket).length,before);handle.setInputActive(true);event(prior,'click');assert.equal(inputs(socket).length,before,'old input generation is inert');
 const fresh=choices()[1];context.document.visibilityState='hidden';event(fresh,'click');assert.equal(inputs(socket).length,before);context.document.visibilityState='visible';
 const port=find(root,'terminal-scroll');port.clientHeight=400;port.scrollHeight=1000;port.scrollTop=100;event(port,'scroll');assert.equal(panel.hidden,true);event(fresh,'click');assert.equal(inputs(socket).length,before);event(find(root,'terminal-latest'),'click');assert.equal(panel.hidden,false);
 const capture=find(root,'live-capture');handle.focus();event(capture,'compositionstart');event(choices()[0],'click');assert.equal(inputs(socket).length,before,'IME composition is never interrupted by answer buttons');event(capture,'compositionend',{data:''});await flush();
 socket.autoAck=false;const pending=handle.sendKey('arrowDown');assert(choices().every(b=>b.disabled));event(choices()[0],'click');assert.equal(inputs(socket).length,before+1);socket.frame(0x27,T.v(before+1),T.v(0));await pending;
 // Deterministic malformed-menu fuzz: bounded wire input, no throws or actions.
 let seed=17;for(let n=0;n<100;n++){seed=(seed*1664525+1013904223)>>>0;const junk=Array.from({length:seed%12},(_,i)=>`${['', '❯ ', '☐ ', '> '][(seed>>>i)%4]}${i+2}${['.', ')', ':'][seed%3]} ${String.fromCodePoint(0xAC00+seed%1000)} <img>`);socket.question(junk);assert.equal(panel.hidden,true);}
 socket.question(menu);socket.close();event(choices()[0],'click');assert.equal(inputs(socket).length,before+1);assert.equal(panel.hidden,true);handle.unmount();
 console.log('PASS live question touch answers: Claude/Codex arrows+Enter, wrapped labels, SS3, checkboxes+submit, duplicate/stale/partial/history/hidden/IME/pending/disconnect guards and malformed-menu fuzz');
}

async function testChatQuestionReplies(){
 const snapshots=[],f=await mount(1971,{visible:false,questionActive:true,preferences:{fitToPhone:false},onQuestion:q=>snapshots.push(q)}),{handle,socket}=f;
 const single=['Which approach?', '❯ 1. Keep the current flow', '  2. Change the flow', 'Enter to select'];
 socket.question(single);let question=handle.getQuestion();assert(question.enabled);assert.equal(question.title,'Which approach?');assert.equal(inputs(socket).length,0);
 // Hidden Chat can answer only this API, not arbitrary terminal input.
 await assert.rejects(handle.sendKey('enter'),/Resume/);socket.autoAck=true;
 const reply=handle.replyQuestion(question.token,[1]);await assert.rejects(handle.replyQuestion(question.token,[0]),/question changed/i);await reply;
 assert.deepEqual(inputs(socket),['\x1b[B\r']);assert(!handle.getQuestion().enabled,'ACK alone cannot replay the same question');
 socket.question(['Next question', '❯ 1. Yes', '  2. No', 'Enter to select']);await assert.rejects(handle.replyQuestion(question.token,[0]),/question changed/i);
 question=handle.getQuestion();handle.setQuestionActive(false);await assert.rejects(handle.replyQuestion(question.token,[0]),/question changed/i);handle.setQuestionActive(true);
 question=handle.getQuestion();context.document.visibilityState='hidden';await assert.rejects(handle.replyQuestion(question.token,[0]),/question changed/i);context.document.visibilityState='visible';
 socket.screen('Working');socket.question(single,false);assert.equal(handle.getQuestion(),null,'partial screen cannot supply a reply target');socket.question(single);
 await assert.rejects(handle.replyQuestion(handle.getQuestion().token,[3]),/Choose an answer/);assert.equal(inputs(socket).length,1);
 const menu=(first,second,active=0)=>['Pick features', `${active===0?'❯':' '} ${first?'☑':'☐'} Search`, `${active===1?'❯':' '} ${second?'☑':'☐'} Export`, 'Space to select · Enter to submit'];
 socket.question(menu(false,true));question=handle.getQuestion();const batch=handle.replyQuestion(question.token,[0]);await flush();
 assert.equal(inputs(socket).at(-1),' ');assert.equal(inputs(socket).length,2,'no second step before the authoritative checkbox frame');
 socket.question(menu(true,true),false);await flush();assert.equal(inputs(socket).length,2,'partial checkbox frames do not trigger another step');socket.question(menu(true,true));await flush();assert.equal(inputs(socket).at(-1),'\x1b[B ');assert.equal(inputs(socket).length,3);
 socket.question(menu(true,false,1));await batch;assert.equal(inputs(socket).at(-1),'\r');assert.equal(inputs(socket).length,4,'one checkbox change per observed frame, then one final Enter');
 socket.screen('Working');socket.question(menu(false,false));await handle.replyQuestion(handle.getQuestion().token,[]);assert.equal(inputs(socket).at(-1),'\r','native multi-select permits an explicitly empty submission');socket.screen('Working');socket.question(menu(false,false));const stale=handle.replyQuestion(handle.getQuestion().token,[0]);const rejected=assert.rejects(stale,/question changed/i);await flush();socket.question(['Changed question', '❯ 1. Yes', '  2. No', 'Enter to select']);await rejected;assert.equal(inputs(socket).at(-1),' ','a changed question never receives the final Enter');
 socket.screen('Working');socket.question(menu(false,false));const timeout=handle.replyQuestion(handle.getQuestion().token,[1]);const expired=assert.rejects(timeout,/Could not confirm/);await flush();await advance(3000);await expired;assert.equal(inputs(socket).at(-1),'\x1b[B ','unconfirmed checkbox state never submits');
 socket.screen('Working');socket.question(menu(false,false));const lost=handle.replyQuestion(handle.getQuestion().token,[0]);const disconnected=assert.rejects(lost,/question changed|uncertain/i);await flush();socket.close();await disconnected;assert.equal(handle.getQuestion(),null);handle.unmount();
 assert(snapshots.some(q=>q?.multiple)&&snapshots.at(-1)===null);
 // Real Claude Code AskUserQuestion layout: top rule, ☐ header chip, divider before Chat about this, wrapped footer and non-alt TERM_MODES update.
 const c2=await mount(1972,{visible:false,questionActive:true,preferences:{fitToPhone:false}});c2.socket.autoAck=true;
 c2.socket.question([
  '────────────────────────────────────────────────────────',
  ' ☐ 캡처',
  '',
  '│ 캡처는 이 맥에서 찍을 수 있습니다.',
  '│ 지금 찍을까요?',
  '',
  '❯ 1. 지금 찍어 (Recommended)',
  '     10초쯤 기다려 주시면 찍어 둡니다',
  '  2. 찍지 마',
  '     글 초안만 쓰고 캡처는 하지 않습니다',
  '  3. Type something.',
  '────────────────────────────────────────────────────────',
  '  4. Chat about this',
  '',
  'Enter to select · ↑/↓ to navigate · Esc to',
  'cancel',
 ]);
 let cq=c2.handle.getQuestion();assert(cq?.enabled,'divider before Chat about this and wrapped footer still recognize live question');
 assert.equal(cq.choices.length,4);assert.equal(cq.title,'캡처는 이 맥에서 찍을 수 있습니다.\n지금 찍을까요?');
 c2.socket.frame(0x2b,Uint8Array.of(0),T.v(32));cq=c2.handle.getQuestion();assert(cq?.enabled,'non-alt TERM_MODES frame without new grid diff keeps screenComplete live');
 await c2.handle.replyQuestion(cq.token,[1]);assert.deepEqual(inputs(c2.socket),['\x1b[B\r']);
 c2.socket.screen('Working');
 c2.socket.question(['Pick checks', '❯ 1. [ ] Lint', '  2. [✔] Tests', '  3. [ ] Type something', '────────────────────', '  4. Chat about this', 'Enter to select · ↑/↓ to navigate · Esc to cancel']);
 cq=c2.handle.getQuestion();assert(cq?.enabled&&cq.multiple);assert.equal(cq.choices.length,3);assert.equal(cq.choices[1].checked,true);
 c2.handle.unmount();
 console.log('PASS Chat live replies: hidden single submit, native-key guard, stale/generation/background/partial/duplicate validation, authoritative multi-select pacing, timeout and disconnect never submit');
}

async function main(){
 await testInsertText();
 await testQuestions();
 await testChatQuestionReplies();
 await testPageZoom();
 await testHiddenPaint();
 await testLivePreview();
 for(const n of [0,1,127,128,300,65535,Number.MAX_SAFE_INTEGER]){const r=T.reader(T.v(n));assert.equal(r.n(),n);r.end();}assert.throws(()=>T.reader(T.v(128)).n(127),/Screen limit/);assert.throws(()=>T.reader(T.v(128)).n(128-1),/Screen limit/);assert.throws(()=>T.reader(T.v(1n<<53n)).n(),/Screen limit/);assert.throws(()=>T.reader(Uint8Array.of(128)).n(),/Truncated/);
 for(const text of ['', 'a', '\0', '한글', 'é', '😀']){const r=T.reader(T.text(text));assert.equal(r.text(),text);r.end();}assert.throws(()=>T.reader(Uint8Array.of(1,255)).text());assert.throws(()=>T.reader(Uint8Array.of(2,97)).text(),/Truncated/);
 assert(!source.includes('innerHTML'));assert(!source.includes('getElementById'));assert.equal(api.keys.length,24);
 const expected=['\x1b','\t','\r','\x1b[Z',' ','\x7f','\x1b[3~','\x1b[A','\x1b[B','\x1b[D','\x1b[C','\x03','\x04','\x0c','\x1a','\x12','\x01','\x05','\x17','\x15','\x1b[H','\x1b[F','\x1b[5~','\x1b[6~'];
 const quickFixture=await mount(711),dockKeys=find(quickFixture.root,'keybar');
 assert.deepEqual(dockKeys.children.slice(4,11).map(b=>b.dataset.keyId),['escape','tab','enter','shiftTab','space','backspace','delete']);
 for(const name of ['quick-actions','dismiss-keyboard'])assert.equal(find(quickFixture.root,name),undefined,name+' is absent from the dock');
 const keyMenu=find(quickFixture.root,'key-menu'),menuToggle=find(quickFixture.root,'menu-toggle');assert.equal(keyMenu.hidden,true);
 for(const name of ['paste-key','display-mode'])assert.equal(find(quickFixture.root,name).parent,keyMenu,name+' lives in the ⌘ menu');
 event(menuToggle,'click');assert.equal(keyMenu.hidden,false);assert.equal(menuToggle.getAttribute('aria-expanded'),'true');event(menuToggle,'click');assert.equal(keyMenu.hidden,true);assert.equal(menuToggle.getAttribute('aria-expanded'),'false');
 const recentToggle=find(quickFixture.root,'recent-input');event(recentToggle,'click');assert.equal(keyMenu.hidden,false);assert.equal(keyMenu.children.length,1);assert.equal(keyMenu.children[0].disabled,true,'empty recent list shows one disabled row');event(recentToggle,'click');assert.equal(find(quickFixture.root,'paste-key').parent,keyMenu,'closing recent restores the ⌘ items');
 assert.deepEqual(inputs(quickFixture.socket),[],'building the dock never sends input');quickFixture.handle.unmount();
 console.log('PASS priority keys first and paste/display actions inside the scrolling key list');
 let {root,handle,socket}=await mount();socket.autoAck=true;
 for(const k of api.keys)await handle.sendKey(k.id);assert.deepEqual(inputs(socket),expected);console.log('PASS exact 24-key order and bytes');
 // Switching visible panes invalidates a late IME commit, deferred keys, repeat and paste review.
 const inactiveCapture=find(root,'live-capture');handle.focus();event(inactiveCapture,'compositionstart');inactiveCapture.value='late';const deferred=handle.sendKey('enter');const rejected=assert.rejects(deferred,/Input target changed/);const inactiveCount=inputs(socket).length;handle.setInputActive(false);await rejected;assert.equal(find(root,'command-input').value,'late');event(inactiveCapture,'compositionend',{data:'final'});assert.equal(find(root,'command-input').value,'final');inactiveCapture.value='late';event(inactiveCapture,'input');event(inactiveCapture,'paste',{clipboardData:{getData:()=> 'wrong-pane'}});await assert.rejects(handle.sendKey('escape'),/Resume/);await flush();assert.equal(inputs(socket).length,inactiveCount);assert.equal(inactiveCapture.value,'');
 handle.setInputActive(true);handle.setInputMode('direct');handle.focus();inactiveCapture.value='active';event(inactiveCapture,'input');await flush();assert.equal(inputs(socket).at(-1),'active');console.log('PASS inactive pane discards late IME, deferred keys, paste and direct input');
 assert.equal(handle.toggleShift(),true);assert.equal(key(root,'shift').getAttribute('aria-pressed'),'true');await handle.sendKey('tab');assert.equal(inputs(socket).at(-1),'\x1b[Z');assert.equal(key(root,'shift').getAttribute('aria-pressed'),'false');
 event(key(root,'shift'),'click');await handle.sendKey('arrowUp');assert.equal(inputs(socket).at(-1),'\x1b[1;2A');
 event(key(root,'ctrl'),'click');assert.equal(key(root,'ctrl').getAttribute('aria-pressed'),'true');inactiveCapture.value='c';event(inactiveCapture,'input');await flush();assert.equal(inputs(socket).at(-1),'\x03');assert.equal(key(root,'ctrl').getAttribute('aria-pressed'),'false');assert.equal(inactiveCapture.value,'');
 inactiveCapture.value='x';event(inactiveCapture,'input');await flush();assert.equal(inputs(socket).at(-1),'x');
 event(key(root,'alt'),'click');inactiveCapture.value='xb';event(inactiveCapture,'input');await flush();assert.equal(inputs(socket).at(-1),'\x1bb');
 event(key(root,'ctrl'),'click');await handle.sendKey('arrowRight');assert.equal(inputs(socket).at(-1),'\x1b[1;5C');event(key(root,'alt'),'click');await handle.sendKey('arrowLeft');assert.equal(inputs(socket).at(-1),'\x1b[1;3D');
 event(key(root,'ctrl'),'click');event(key(root,'shift'),'click');await handle.sendKey('pageUp');assert.equal(inputs(socket).at(-1),'\x1b[5;6~');event(key(root,'alt'),'click');await handle.sendKey('backspace');assert.equal(inputs(socket).at(-1),'\x1b\x7f');
 console.log('PASS Shift, Ctrl and Alt one-shot modifiers');
 {const html=context.document.documentElement,writes=[],set=html.style.setProperty;html.style.setProperty=(k,v)=>{writes.push([k,v]);set.call(html.style,k,v);};
  viewport.height=700;event(viewport,'resize');viewport.height=544;event(viewport,'resize');event(viewport,'scroll');assert.deepEqual(writes,[],'keyboard events only schedule; no layout write before the frame');await advance(16);assert.deepEqual(writes,[['--vv-height','544px'],['--keyboard-inset','300px']],'one rAF batch writes --vv-height and --keyboard-inset on <html>');assert.equal(root.style['--keyboard-inset'],undefined,'terminal does not keep its own inset');assert.equal(find(root,'show-keyboard').getAttribute('aria-pressed'),'true');assert.equal(root.dataset.keyboardOpen,'true');
  viewport.scale=1.5;event(viewport,'resize');await advance(16);assert.deepEqual(writes.at(-1),['--keyboard-inset','0px'],'pinch zoom is not a keyboard');assert.equal(find(root,'show-keyboard').getAttribute('aria-pressed'),'true','zoom does not blur the focused input');viewport.scale=undefined;event(viewport,'resize');await advance(16);assert.deepEqual(writes.at(-1),['--keyboard-inset','300px'],'a WebView without scale is unzoomed');
  const scrolls=[];context.scrollY=40;context.scrollTo=(x,y)=>{scrolls.push([x,y]);context.scrollY=0;};context.document.activeElement={closest:s=>s.includes('.command-dock')?{}:null};viewport.offsetTop=40;viewport.height=504;event(viewport,'scroll');await advance(16);assert.deepEqual(scrolls,[[0,0]],'iOS focus scroll is put back for the docked input');viewport.offsetTop=0;viewport.height=544;event(viewport,'scroll');await advance(16);assert.equal(scrolls.length,1);assert.equal(writes.filter(([k])=>k==='--keyboard-inset').length,3,'unchanged inset is not rewritten');assert.deepEqual(writes.filter(([k])=>k==='--viewport-top'),[['--viewport-top','40px'],['--viewport-top','0px']],'the app follows a pan iOS keeps above the keyboard');
  context.document.activeElement=null;viewport.scale=1;viewport.height=844;event(viewport,'resize');await advance(16);assert.deepEqual(writes.at(-1),['--keyboard-inset','0px']);html.style.setProperty=set;}
 {const prevented=[],types=[],container={addEventListener(type,fn,opts){types.push(type);assert.equal(opts.capture,true);this.fn=fn;},contains:()=>true},button={},tap=target=>{const e={target,preventDefault(){prevented.push(target);}};container.fn(e);};context.MkKeyboard.keepFocus(container);assert.deepEqual(types,['mousedown','pointerdown'],'keepFocus handles both mousedown and pointerdown');const onButton={closest:s=>s==='button'?button:null,matches:()=>false},onText={closest:()=>null,matches:()=>true};
  context.document.activeElement={matches:()=>true};tap(onButton);tap(onText);context.document.activeElement={matches:()=>false};tap(onButton);context.document.activeElement=null;assert.deepEqual(prevented,[onButton],'a button tap keeps the text field focused only while typing');}
 console.log('PASS visualViewport keyboard inset: one rAF-batched <html> write, pinch zoom ignored, iOS focus scroll reset, send taps keep the keyboard');
 const attach=socket.sent.find(a=>a[4]===0x10),role=socket.sent.find(a=>a[4]===0x17);assert.deepEqual([...attach.slice(-2)],[0,0]);assert.deepEqual([...role.slice(5)],[0,2,0]);
 let count=inputs(socket).length;event(key(root,'backspace'),'pointerdown',{button:0,pointerId:1});await flush();assert.equal(inputs(socket).length,count+1);await advance(399);assert.equal(inputs(socket).length,count+1);await advance(1);assert.equal(inputs(socket).length,count+2);await advance(45);assert.equal(inputs(socket).length,count+3);event(key(root,'backspace'),'pointerup');await advance(500);assert.equal(inputs(socket).length,count+3);console.log('PASS repeat immediate / 400ms / 45ms and release');
 const capture=find(root,'live-capture');handle.focus();count=inputs(socket).length;event(capture,'compositionstart');capture.value='ㅎ';event(capture,'input',{isComposing:true});capture.value='한';event(capture,'input',{isComposing:true});assert.equal(inputs(socket).length,count);event(capture,'compositionend',{data:'한'});capture.value='한';event(capture,'input',{isComposing:false});await flush();assert.deepEqual(inputs(socket).slice(count),['한']);
 event(capture,'compositionstart');capture.value='한글';const pending=handle.sendKey('enter');event(capture,'compositionend',{data:'글'});await advance(0);await pending;handle.focus();assert.deepEqual(inputs(socket).slice(-2),['글','\r']);console.log('PASS Korean IME commit once and control-key ordering');
 // iOS 한글 키보드 모델: 조합 이벤트 없이 앞 음절을 지우고(deleteContentBackward) 새 음절을 넣는다. textarea를 비우지 않아야 다음 자모가 앞 글자와 합쳐진다.
 count=inputs(socket).length;handle.sendKey('escape');count++;const type=(value,inputType)=>{const before=event(capture,'beforeinput',{inputType});if(!before.defaultPrevented)capture.value=value;event(capture,'input',{inputType});return before;};
 for(const [value,inputType] of [['ㅎ','insertText'],['','deleteContentBackward'],['하','insertText'],['','deleteContentBackward'],['한','insertText'],['한ㄱ','insertText'],['한','deleteContentBackward'],['한그','insertText'],['한','deleteContentBackward'],['한글','insertText']]){assert.equal(type(value,inputType).defaultPrevented,false);assert.equal(capture.value,value);}
 await flush();assert.deepEqual(inputs(socket).slice(count),['한']);assert.equal(find(root,'terminal-preedit').textContent,'글');
 count=inputs(socket).length;capture.value='한글!';event(capture,'input');capture.value='한글?';event(capture,'input');await flush();assert.deepEqual(inputs(socket).slice(count),['글!','\x7f?']);
 count=inputs(socket).length;await handle.sendKey('enter');assert.equal(capture.value,'');assert(type('','deleteContentBackward').defaultPrevented);event(capture,'keydown',{key:'Backspace'});await flush();assert.deepEqual(inputs(socket).slice(count),['\r','\x7f','\x7f']);
 capture.value='a';event(capture,'input');assert.equal(event(capture,'keydown',{key:'Backspace'}).defaultPrevented,false);await flush();count=inputs(socket).length;handle.toggleShift(true);capture.value='ab';event(capture,'input');await flush();assert.deepEqual(inputs(socket).slice(count),['B']);console.log('PASS eventless WebKit Hangul keeps native context, holds tail without DEL repair, controls flush once');
 count=inputs(socket).length;event(capture,'compositionstart');handle.setInputMode('buffered');handle.setInputMode('direct');event(capture,'compositionend',{data:'늦음'});capture.value='늦음';event(capture,'input');await flush();assert.equal(inputs(socket).length,count);assert.equal(capture.value,'');
 handle.focus();event(capture,'compositionstart');handle.unmount();event(capture,'compositionend',{data:'이전'});capture.value='이전';event(capture,'input');await flush();assert.equal(inputs(socket).length,count);assert.equal(root.children.length,0);console.log('PASS generation discard on mode switch / unmount');
 ({root,handle,socket}=await mount());handle.setInputMode('buffered');let command=find(root,'command-input');command.value='echo 한글';event(command,'input');event(find(root,'buffered-command'),'submit');await flush();assert.equal(command.value,'echo 한글');let sent=socket.sent.at(-1),r=T.reader(sent.slice(5)),id=r.n();socket.frame(0x27,T.v(id),T.v(0));await flush();assert.equal(command.value,'');{const recentToggle=find(root,'recent-input');event(recentToggle,'click');const row=find(root,'recent-item');assert.equal(row.textContent,'echo 한글','ACKed composer text is offered again');handle.setInputMode('direct');event(row,'click');assert.equal(handle.getInputMode(),'buffered','recent input reopens the composer');assert.equal(command.value,'echo 한글');assert.equal(find(root,'key-menu').hidden,true);assert.equal(inputs(socket).filter(v=>v.includes('echo 한글')).length,1,'choosing recent input never sends by itself');command.value='';event(command,'input');console.log('PASS recent input: memory only, back into the composer, never auto-sent');}
 command.value='saved draft';event(command,'input');handle.unmount();({root,handle,socket}=await mount());assert.equal(handle.getInputMode(),'buffered');assert.equal(find(root,'command-input').value,'saved draft');const mode=find(root,'direct-toggle');assert.equal(mode.children[0].tagName,'svg');assert.equal(mode.attrs?.['aria-label']??mode.getAttribute?.('aria-label'),'Compose input');assert.equal(mode.getAttribute('aria-pressed'),'true');handle.setInputMode('direct');assert.equal(mode.getAttribute('aria-pressed'),'false');console.log('PASS buffered draft retention, opt-out and ACK-only clear');
 let fit=handle.fitToPhone();assert.equal(find(root,'display-mode').getAttribute('aria-label'),'Fit to Phone');socket.frame(0x2c,T.v(1));await assert.rejects(fit,/rejected/);assert.equal(find(root,'display-mode').getAttribute('aria-label'),'Fit to Phone');fit=handle.fitToPhone();socket.frame(0x2c,T.v(0));await fit;assert.equal(find(root,'display-mode').getAttribute('aria-label'),'Match Desktop');fit=handle.fitToPhone();socket.frame(0x2c,T.v(0));await fit;
 count=socket.sent.filter(a=>a[4]===0x17).length;handle.setFontScale(1.4);assert.equal(socket.sent.filter(a=>a[4]===0x17).length,count);assert.equal(find(root,'terminal-history').style.fontSize,'20px');console.log('PASS Fit ownership ACK, failure rollback and local font sizing');
 handle.loadHistory();sent=socket.sent.at(-1);r=T.reader(sent.slice(5));const req=r.n();assert.equal(r.n(),0);assert.equal(r.n(),0);assert.equal(r.n(),300);const rows=Array.from({length:100},()=>[{ch:'x',zero:'',flags:0}]);const row=C.concat(T.v(1),T.text('x'),T.v(0),T.v(0),T.v(0),T.v(0),T.v(0));socket.frame(0x26,T.v(req),T.v(100),T.v(2),T.v(0),T.v(100),...Array(100).fill(row));handle.loadHistory();r=T.reader(socket.sent.at(-1).slice(5));r.n();assert.equal(r.n(),1);assert.equal(r.n(),1);let historyReq;for(let page=0;page<9;page++){r=T.reader(socket.sent.at(-1).slice(5));historyReq=r.n();socket.frame(0x26,T.v(historyReq),T.v(10000),T.v(2),T.v(page*100),T.v(100),...Array(100).fill(row));handle.loadHistory();}assert.equal(find(root,'terminal-history').textContent.split('\n').length,1001);assert.equal(find(root,'load-history').disabled,true);const before=socket.sent.length;handle.loadHistory();assert.equal(socket.sent.length,before);console.log('PASS 300-row requests, hot-to-cold history and 1000-row cap');
 ({root,handle,socket}=await mount(46));handle.loadHistory();r=T.reader(socket.sent.at(-1).slice(5));const wreq=r.n();const wc=(ch,zero,flags,fg=T.v(0),bg=T.v(0),ul=T.v(0))=>C.concat(T.text(ch),T.v(zero.length),...zero.map(z=>T.text(z)),fg,bg,ul,T.v(flags));
 socket.frame(0x26,T.v(wreq),T.v(1),T.v(1),T.v(0),T.v(1),C.concat(T.v(8),wc('a',[],0),wc('ᄒ',['ᅡ','ᆫ'],8),wc(' ',[],16),wc('글',[],8),wc(' ',[],16),wc('b',[],0),wc('!',[],1|2|32,Uint8Array.from([1,2]),Uint8Array.from([2,10,20,30]),Uint8Array.from([1,1])),wc('?',[],4|128,Uint8Array.from([1,4]),T.v(0))));
 const hist=find(root,'terminal-history'),spans=hist.children[0].children.filter(c=>typeof c==='object'),[span,styledSpan,invSpan]=spans;assert.equal(hist.textContent,'a한글b!?\n');assert.equal(spans.length,3);assert.equal(span.textContent,'한글');assert.equal(span.style.letterSpacing,'var(--wide-spacing)');assert.equal(styledSpan.textContent,'!');assert.equal(styledSpan.style.color,'#3fb950');assert.equal(styledSpan.style.backgroundColor,'rgb(10,20,30)');assert.equal(styledSpan.style.fontWeight,'600');assert.equal(styledSpan.style.fontStyle,'italic');assert.equal(styledSpan.style.textDecoration,'underline');assert.equal(styledSpan.style.textDecorationColor,'#ff7b72');assert.equal(invSpan.textContent,'?');assert.equal(invSpan.style.color,'#161a22');assert.equal(invSpan.style.backgroundColor,'#58a6ff');assert.equal(invSpan.style.opacity,'.65');assert.match(handle.text(),/^a한글b!\?/);handle.unmount();console.log('PASS history <pre>: NFD joined to NFC, wide runs spaced to two cells, ANSI colors and styles preserved');
 handle.unmount();let lastStatus;({root,handle,socket}=await mount(99,{onStatus:s=>{lastStatus=s;}}));const uncertain=handle.sendKey('ctrlC');socket.close();await assert.rejects(uncertain,/Input delivery is uncertain; input will not be resent\./);assert.match(lastStatus.message,/will not be resent/);assert.equal(inputs(socket).length,1);handle.unmount();console.log('PASS disconnect uncertainty, no retry and listener cleanup');
 ({root,handle,socket}=await mount());const canvas=find(root,'terminal-grid'),calls=canvas.calls;await advance(16);
 const line=(n,text)=>C.concat(T.v(2),T.v(n),T.v([...text].length),...[...text].map(ch=>C.concat(T.text(ch),T.v(0),T.v(0),T.v(0),T.v(0),T.v(0)))),cursor=(line,column)=>C.concat(T.v(3),T.v(line),T.v(column),T.v(1));
 const update=(...ops)=>socket.frame(0x21,T.v(2),T.v(2),T.v(1),T.v(ops.length),...ops),drawn=async()=>{const before={...calls};await advance(16);return {text:calls.fillText-before.fillText,font:calls.font-before.font,draws:calls.draws-before.draws};};
 update(C.concat(T.v(0),T.v(80),T.v(24)),line(0,'abc'),line(1,'def'),line(2,'ghi'),cursor(1,2));calls.texts=[];let rectBefore=calls.fillRect;assert.deepEqual(await drawn(),{text:3,font:0,draws:1});assert.deepEqual(calls.texts,['abc','def','ghi']);assert.equal(calls.fillRect-rectBefore,25,'24 dirty row clears + cursor only; default #161a22 cell backgrounds skip fillRect');calls.texts=null;
 update(line(1,'xy'));assert.deepEqual(await drawn(),{text:1,font:0,draws:1});
 update(cursor(2,0));assert.equal((await drawn()).text,2);
 // 후행 cursor_explicit 바이트(0x01)와 미래 확장 바이트가 붙은 Update도 해독해야 한다(v0.2.25부터 모바일 터미널이 'Trailing screen data'로 안 뜬 회귀).
 socket.frame(0x21,T.v(2),T.v(2),T.v(1),T.v(1),line(1,'zz'),Uint8Array.of(1,9));assert.deepEqual(await drawn(),{text:1,font:0,draws:1},'update with optional postfix still draws');
 // Bytes written by the Rust encoder (krill-proto screen tests keep mobile_wire.txt equal to its output): every op and tail decodes here.
 {const wire=Object.fromEntries(fs.readFileSync(path.join(__dirname,'../../krill-proto/src/screen/mobile_wire.txt'),'utf8').split('\n').filter(l=>l&&!l.startsWith('#')).map(l=>l.split(' ')));
  const body=(name,kind)=>{const b=Uint8Array.from(Buffer.from(wire[name],'hex'));assert.equal(new DataView(b.buffer).getUint32(0,true),b.length-4,name);assert.equal(b[4],kind,name);return b.slice(5);};
  const model={},result=T.update(body('update',0x21),model),json=JSON.stringify;
  assert.equal(result.done,true);assert.equal(model.revision,300n);assert.equal(model.seq,70000n);assert.equal(model.cols,80);assert.equal(model.lines,24);
  assert.equal(json(model.rows[3].map(c=>c.text)),json(['a','한‍'.normalize('NFC')]));assert.equal(json(model.cursor),json({line:3,column:2,visible:true}));
  assert.equal(model.title,'빌드 – zsh');assert.equal(json(model.cursorStyle),json({shape:2,blink:true}));assert.equal(model.cursorExplicit,true,'Update cursor_explicit tail');
  const rows=T.history(body('history_rows',0x26));
  assert.equal(json([rows.req,rows.total,rows.pages,rows.skip]),json([9,1000,3,10]));assert.equal(json(rows.rows.map(r=>r.map(c=>c.ch))),json([['x','한'],[]]));
  console.log('PASS Rust-encoded screen wire fixture: Update with every op and the cursor tail, HistoryRows read to the end');}
 update(line(0,'a'));update(line(2,'g'));assert.deepEqual(await drawn(),{text:2,font:0,draws:1});
 update(C.concat(T.v(0),T.v(80),T.v(24)),line(0,'abc'),line(3,'jk'));assert.equal((await drawn()).text,2);
 handle.setFontScale(1.25);assert.deepEqual(await drawn(),{text:2,font:1,draws:1});assert.equal(canvas.width,Math.round(80*8*16/13));
 const wide=(ch,zero)=>C.concat(T.text(ch),T.v(zero.length),...zero.map(z=>T.text(z)),T.v(0),T.v(0),T.v(0),T.v(8)),spacer=C.concat(T.text(' '),T.v(0),T.v(0),T.v(0),T.v(0),T.v(16));
 update(C.concat(T.v(2),T.v(5),T.v(8),wide('ᄒ',['ᅡ','ᆫ']),spacer,wide('ᄀ',['ᅳ','ᆯ']),spacer,wide('한',[]),spacer,wide('글',[]),spacer));calls.texts=[];await drawn();assert.deepEqual(calls.texts,['한','글','한','글']);calls.texts=null;await advance(500);assert.match(canvas.getAttribute('aria-label'),/\n한글한글\n/);assert.match(handle.text(),/^한글한글$/m);
 await advance(500);assert.match(canvas.getAttribute('aria-label'),/^abc\n\n\njk/);handle.unmount();
 console.log('PASS dirty-row canvas redraw: one changed row only, cursor rows, one frame per batch, Reset/font full');
 ({root,handle,socket}=await mount(42));const port=find(root,'terminal-scroll'),capture2=find(root,'live-capture'),command2=find(root,'command-input');let focused=0,commandFocused=0;capture2.addEventListener('focus',()=>focused++);command2.addEventListener('focus',()=>commandFocused++);
 assert.equal(root.dataset.phase,'ready');
 // 터미널 탭·스크롤은 키보드를 열지 않는다. 키 줄의 키보드 버튼만 연다.
 event(port,'pointerdown',{clientX:100,clientY:100});event(port,'pointermove',{clientX:104,clientY:103});event(port,'click');assert.equal(focused,0);
 event(port,'pointerdown',{clientX:100,clientY:100});event(port,'pointermove',{clientX:100,clientY:130});event(port,'click');assert.equal(focused,0);
 const keyboard=find(root,'show-keyboard');assert.equal(event(keyboard,'pointerdown').defaultPrevented,true);event(keyboard,'click');assert.equal(focused,1);assert.equal(keyboard.getAttribute('aria-pressed'),'true');let blurred=0;capture2.addEventListener('blur',()=>blurred++);event(keyboard,'click');assert.equal(blurred,1);assert.equal(keyboard.getAttribute('aria-pressed'),'false');assert.equal(keyboard.getAttribute('aria-label'),'Show keyboard');
 port.scrollLeft=50;const touch=(type,x,y)=>event(port,type,{touches:x==null?[]:[{clientX:x,clientY:y}]});
 touch('touchstart',200,400);let te=touch('touchmove',190,330);assert.equal(te.defaultPrevented,false);touch('touchmove',150,200);assert.equal(port.scrollLeft,50);touch('touchend');
 touch('touchstart',200,400);te=touch('touchmove',190,398);assert(te.defaultPrevented);te=touch('touchmove',120,390);assert(te.defaultPrevented);assert.equal(port.scrollLeft,130);touch('touchend');
 handle.loadHistory();{const hr=T.reader(socket.sent.filter(a=>a[4]===0x12).at(-1).slice(5));socket.frame(0x26,T.v(hr.n()),T.v(0),T.v(0),T.v(0),T.v(0));}
 socket.frame(0x2b,Uint8Array.of(0),T.v(18));socket.autoAck=true;touch('touchstart',200,100);touch('touchmove',200,110);te=touch('touchmove',201,170);assert(te.defaultPrevented);touch('touchend');await flush();assert.match(inputs(socket).join(''),/^(\x1b\[<64;\d+;\d+M)+$/);socket.autoAck=false;socket.sent.length=0;socket.frame(0x2b,Uint8Array.of(0),T.v(0));
 te=event(port,'wheel',{deltaX:30,deltaY:2});assert(te.defaultPrevented);assert.equal(port.scrollLeft,160);event(port,'wheel',{deltaX:1,deltaY:40});assert.equal(port.scrollLeft,160);
 socket.autoAck=true;for(let i=0;i<5;i++){socket.screen(`flow ${i} `+'w'.repeat(70));await advance(16);}await handle.sendKey('enter');assert.equal(port.scrollLeft,160);
 assert.match(handle.text(),/flow 4 w+$/);
 context.document.activeElement=capture2;handle.setInputMode('buffered');assert.equal(commandFocused,1);context.document.activeElement=null;handle.setInputMode('direct');assert.equal(focused,1);
 socket.close();assert.equal(root.dataset.phase,'disconnected');handle.unmount();assert.equal(root.dataset.phase,undefined);
 ({root,handle,socket}=await mount(43));let statuses=[];handle.unmount();({root,handle,socket}=await mount(44,{onStatus:st=>statuses.push(st)}));context.document.activeElement=find(root,'live-capture');socket.close();assert.equal(statuses.at(-1).typing,true);context.document.activeElement=null;handle.unmount();
 ({root,handle,socket}=await mount(45));const port45=find(root,'terminal-scroll');port45.scrollTop=10;event(port45,'scroll');assert.equal(socket.sent.filter(a=>a[4]===0x12).length,0);port45.scrollLeft=90;port45.clientHeight=360;let fitting=handle.fitToPhone();let fitRole=T.reader(socket.sent.filter(a=>a[4]===0x17).at(-1).slice(5));assert.equal(fitRole.n(),1);assert.equal(fitRole.n(),48);assert.equal(fitRole.n(),20);socket.frame(0x2c,T.v(0));await fitting;assert.equal(root.dataset.fit,'true');assert.equal(port45.scrollLeft,0);const roles=()=>socket.sent.filter(a=>a[4]===0x17).length;let before17=roles();socket.frame(0x21,T.v(3),T.v(3),T.v(1),T.v(1),C.concat(T.v(0),T.v(48),T.v(20)));await flush();viewport.offsetTop=5;event(viewport,'scroll');viewport.offsetTop=0;await flush();assert.equal(roles(),before17);handle.unmount();
 console.log('PASS disconnect reports typing for refocus, Fit fits cols+rows, resets scrollLeft, and skips same-size resize roles');
 console.log('PASS terminal tap keeps keyboard closed, one-axis touch pan (no native horizontal), output/input keep scrollLeft, mode-switch refocus, text() and phase');
 // 폰 기본 Fit: 저장된 선택이 켜짐이면 연결 직후 자동으로 맞추고(저장은 하지 않음), 사용자가 끄면 그 선택을 저장한다.
 let prefs=[];({root,handle,socket}=await mount(47,{preferences:{fitToPhone:true},onPreferenceChange:p=>prefs.push(p)}));let port47=find(root,'terminal-scroll');const roles47=()=>socket.sent.filter(a=>a[4]===0x17).map(a=>[...a.slice(5)]);
 assert.deepEqual(roles47().at(-1),[1,48,24]);port47.clientHeight=540;socket.frame(0x2c,T.v(0));await flush();assert.equal(root.dataset.fit,'true');assert.deepEqual(prefs,[]);
 // Fit 응답을 기다리는 동안 바뀐 높이(상태줄이 사라짐 등)도 응답 뒤에 맞춘다.
 await advance(150);assert.deepEqual(roles47().at(-1),[1,48,30]);socket.frame(0x2c,T.v(0));await flush();
 // 키보드가 열려 높이가 줄어도 행은 그대로, 이벤트가 몰려도 멈춘 뒤 한 번만 맞춘다.
 port47.clientHeight=360;event(viewport,'resize');event(viewport,'resize');await advance(16);await advance(149);let n47=roles47().length;await advance(1);assert.equal(roles47().length,n47+1);assert.deepEqual(roles47().at(-1),[1,48,20]);socket.frame(0x2c,T.v(0));socket.frame(0x21,T.v(4),T.v(4),T.v(1),T.v(1),C.concat(T.v(0),T.v(48),T.v(20)));await flush();
 viewport.height=544;port47.clientHeight=60;event(viewport,'resize');await advance(200);assert.equal(roles47().length,n47+1);assert.equal(root.dataset.keyboardOpen,'true');
 viewport.height=844;port47.clientHeight=360;event(viewport,'resize');await advance(200);assert.equal(roles47().length,n47+1);
 port47.clientHeight=540;event(viewport,'resize');await advance(200);assert.deepEqual(roles47().at(-1),[1,48,30]);socket.frame(0x2c,T.v(0));await flush();
 // Fold/rotation events refit width too. If the next fold arrives before the
 // role acknowledgement, retain it and fit the final viewport after the reply.
 port47.clientWidth=830;event(globalEvents,'orientationchange');await advance(16+150);assert.deepEqual(roles47().at(-1),[1,103,30]);
 port47.clientWidth=320;event(globalEvents,'orientationchange');await advance(150);socket.frame(0x2c,T.v(0));await flush();await advance(150);assert.deepEqual(roles47().at(-1),[1,39,30]);socket.frame(0x2c,T.v(0));await flush();
 port47.clientWidth=390;event(viewport,'resize');await advance(16+150);assert.deepEqual(roles47().at(-1),[1,48,30]);socket.frame(0x2c,T.v(0));await flush();
 console.log('PASS fold/rotation refits width and retains the latest viewport during a pending resize');
 port47.clientWidth=0;n47=roles47().length;event(viewport,'resize');await advance(200);assert.equal(roles47().length,n47);port47.clientWidth=390;
 // 화면이 가려지면 크기 소유를 놓고(데스크톱 크기 복귀), 다시 보이면 맞춘다.
 context.document.visibilityState='hidden';event(context.document,'visibilitychange');assert.deepEqual(roles47().at(-1),[0,2,0]);socket.frame(0x2c,T.v(0));context.document.visibilityState='visible';event(context.document,'visibilitychange');assert.deepEqual(roles47().at(-1),[1,48,30]);socket.frame(0x2c,T.v(0));await flush();
 let off=handle.fitToPhone();socket.frame(0x2c,T.v(0));await off;assert.equal(root.dataset.fit,'false');assert.equal(JSON.stringify(prefs),"[{\"fitToPhone\":false}]");handle.unmount();
 ({root,handle,socket}=await mount(48,{preferences:{fitToPhone:false}}));assert.equal(JSON.stringify(socket.sent.filter(a=>a[4]===0x17).map(a=>[...a.slice(5)])),"[[0,2,0]]");handle.unmount();
 console.log('PASS phone Fit by default: auto-fit on connect, debounced refit, keyboard keeps rows, hidden releases size, opt-out saved');
 // 바닥에 있으면 화면 크기가 바뀌어도 바닥을 따라가고, 위로 올려 보는 중이면 위치를 유지한다.
 ({root,handle,socket}=await mount(49));port47=find(root,'terminal-scroll');port47.scrollHeight=1000;port47.clientHeight=640;await advance(16);assert.equal(port47.scrollTop,1000);
 port47.scrollTop=100;event(port47,'scroll');socket.frame(0x21,T.v(5),T.v(5),T.v(1),T.v(1),C.concat(T.v(0),T.v(80),T.v(30)));port47.scrollHeight=1108;await advance(16);assert.equal(port47.scrollTop,100);
 for(let i=0;i<5;i++){socket.screen(`flow ${i}`);await advance(16);}assert.equal(port47.scrollTop,100);
 port47.scrollTop=468;event(port47,"scroll");socket.frame(0x21,T.v(6),T.v(6),T.v(1),T.v(1),C.concat(T.v(0),T.v(80),T.v(40)));port47.scrollHeight=1288;await advance(16);assert.equal(port47.scrollTop,1288);handle.unmount();
 console.log('PASS stick-to-bottom only while at bottom; scrolled-up position kept through output and resize');
 const warmSocket=new context.FakeSocket(),warmRoot=new Element('div');
 const warmHandle=api.mount(warmRoot,{sessionId:42,connect:()=>({socket:warmSocket,credentials:{device_id:'fixture',credential:''},messages:[JSON.stringify({version:2,challenge:''})]})});
 await flush();assert.equal(warmSocket.sent.length,5);assert.equal(warmSocket.sent[4][4],0x10);warmHandle.unmount();
 const authWarmSocket=new context.FakeSocket(),authWarmRoot=new Element('div');
 const authWarmHandle=api.mount(authWarmRoot,{sessionId:43,connect:()=>({socket:authWarmSocket,credentials:{device_id:'fixture',credential:''},channel:new C.Channel(),messages:[C.enc.encode('{}'),T.frame(1,C.concat(T.v(1),T.v(1),T.v((1n<<56n)|4096n|5n)))]})});
 await flush();assert.equal(authWarmSocket.sent.length,2);assert.equal(authWarmSocket.sent[0][4],0x17);assert.equal(authWarmSocket.sent[1][4],0x10);authWarmSocket.frame(0x2c,T.v(0));authWarmSocket.screen();await flush();assert.equal(find(authWarmRoot,'terminal-status').textContent,'80 × 24');authWarmHandle.unmount();
 console.log('PASS prewarmed terminal WebSocket replays buffered challenge or pre-authenticated channel immediately on mount');
 {// 자동 Fit: 크기 요청이 첫 화면을 기다리지 않고 attach와 함께 나가고, 첫 화면 뒤 fitToPhone은 같은 응답을 기다린다(중복 요청 없음).
  const root=new Element('div'),handle=context.mountFixture(root,11,{preferences:{fitToPhone:true}});await flush();const socket=context.sockets.at(-1);find(root,'terminal-scroll').clientHeight=600;socket.handshake();await flush();
  const resizes=()=>socket.sent.filter(a=>a[4]===0x17&&a[5]===1).map(a=>[...a.slice(5)]);assert.equal(JSON.stringify(resizes()),"[[1,48,33]]");
  socket.screen();await flush();assert.equal(find(root,'display-mode').getAttribute('aria-label'),'Fit to Phone');socket.frame(0x2c,T.v(0));await flush();
  assert.equal(find(root,'display-mode').getAttribute('aria-label'),'Match Desktop');assert.equal(resizes().length,1);handle.unmount();console.log('PASS auto-fit resize pipelined with attach, no duplicate after first frame');}
 await testHistoryGestures();
 await testHistoryPrefetch();
 await testScrollAnchor();
 await testEmptyHistoryHidden();
 await testFailurePaths();
 await testPasteButton();
 await testTextLayer();
 await testLivePreviewAndHeldIme();
 // 스크롤 관성·휠 경로는 가상 시계를 performance.now에도 물려 결정적으로 검사한다.
 context.performance={now:()=>clock};try{await testTuiScrollRouting();await testShortCanvasScroll();await testScrollPhysics();await testHistoryRefreshMerge();await testInitialAndQueuedHistoryScroll();await testFeedback2And5Regressions();}finally{delete context.performance;}
 await testKeyboardKeepsLiveView();
 await testFrozenRoleReply();
 await testHistoryViewAndScrollStability();
 await testMobtRegressions();
 console.log('All terminal adapter regression checks passed.');
}
async function testMobtRegressions(){
 const FEAT_META=512n,FEAT_HV=1n<<24n;
 const cell=(ch,flags=0,fg=T.v(0),bg=T.v(0),ul=T.v(0))=>C.concat(T.text(ch),T.v(0),fg,bg,ul,T.v(flags));
 const rgb=(r,g,b)=>C.concat(T.v(2),Uint8Array.of(r,g,b));
 // MOBT-1: FEAT_SCREEN_META (512n) negotiated on direct + prewarmed terminal ClientHello; Op::Reset clears stale title/cursorStyle; wide-char cursor width; Flags::LINK underline & SGR 58 underline color does not leak into strikeout.
 {
  const titles=[];
  const {root,handle,socket}=await mount(2401,{preferences:{fitToPhone:false},onTitle:t=>titles.push(t)});
  const hello=socket.sent.find(a=>a instanceof Uint8Array&&a[4]===2),hr=T.reader(hello.slice(5));hr.n();hr.n();
  assert((hr.u()&FEAT_META)!==0n,'MOBT-1: direct terminal ClientHello negotiates FEAT_SCREEN_META (512n)');
  assert.equal(titles.at(-1),'Terminal #7');
  const canvas=find(root,'terminal-grid'),calls=canvas.calls;
  // Set underline cursor style (shape=1) on a wide char at (0,0), plus a LINK cell (flags=512), plus underline+strikeout with custom SGR 58 underline color.
  const wideRow=C.concat(T.v(2),T.v(0),T.v(4),
   cell('한',8),cell(' ',16),
   cell('a',512),
   cell('b',32|64,rgb(10,20,30),T.v(0),rgb(200,10,20)),
  );
  socket.frame(0x21,T.v(2),T.v(2),T.v(1),T.v(3),wideRow,C.concat(T.v(6),T.v(1),T.v(0)),C.concat(T.v(3),T.v(0),T.v(0),T.v(1)));
  calls.rects=[];calls.strokes=[];await advance(16);
  // Wide underline cursor at (0,0) spans 2*cellWidth (=16), not 1*cellWidth (=8).
  assert(calls.rects.some(([x,y,w,h])=>x===0&&h===2&&w===16),'MOBT-1: underline cursor on wide cell spans 2 cells');
  // Flags::LINK (512) cell at x=2 (x*w=16) draws an underline rect.
  assert(calls.rects.some(([x,,w,h])=>x===16&&w===8&&h===1),'MOBT-1: Flags::LINK cell draws underline');
  // Cell with custom SGR 58 underline color + strikeout draws underline in rgb(200,10,20) and strikeout in fg rgb(10,20,30).
  const bRects=calls.rects.filter(([x,,w,h])=>x===24&&w===8&&h===1);
  assert.equal(bRects.length,2,'MOBT-1: underline+strikeout draws both bars');
  assert.equal(bRects[0][4],'rgb(200,10,20)','MOBT-1: underline uses SGR 58 underline color');
  assert.equal(bRects[1][4],'rgb(10,20,30)','MOBT-1: strikeout restores fg color instead of leaking underline color');
  // Block cursor (shape=0) on wide cell spans 2*cellWidth-1 (=15).
  socket.frame(0x21,T.v(3),T.v(3),T.v(1),T.v(1),C.concat(T.v(6),T.v(0),T.v(0)));
  calls.strokes=[];await advance(16);
  assert(calls.strokes.some(([x,,w])=>x===0.5&&w===15),'MOBT-1: block cursor on wide cell spans 2 cells');
  // History row also underlines Flags::LINK (512).
  handle.loadHistory();const hreq=T.reader(socket.sent.filter(a=>a[4]===0x12).at(-1).slice(5)).n();
  socket.frame(0x26,T.v(hreq),T.v(1),T.v(0),T.v(0),T.v(1),C.concat(T.v(1),cell('L',512)));
  assert.equal(find(root,'terminal-history').children[0].children[0].style.textDecoration,'underline','MOBT-1: historyRow underlines Flags::LINK');
  // Op::Reset without Op::Title or Op::CursorStyle clears stale title and cursorStyle back to defaults.
  socket.frame(0x21,T.v(4),T.v(4),T.v(1),T.v(1),C.concat(T.v(0),T.v(80),T.v(24)));
  calls.rects=[];calls.strokes=[];await advance(16);
  assert.equal(titles.at(-1),'','MOBT-1: Op::Reset clears stale OSC title');
  assert(calls.rects.some(([x,,w,h])=>x===0&&w===1&&h===18),'MOBT-1: Op::Reset clears stale cursorStyle back to default bar');
  calls.rects=calls.strokes=null;
  handle.unmount();
  // Verify client.js warmTerminal also negotiates FEAT_SCREEN_META (512n).
  const clientSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/client.js'),'utf8');
  class WarmWs extends EventTarget {
   constructor(){super();this.readyState=1;this.sent=[];WarmWs.list.push(this);}
   send(d){this.sent.push(d);}
   close(){this.readyState=3;}
  }
  WarmWs.list=[];
  const cCtx=vm.createContext({Event,EventTarget,AbortController,TextEncoder,TextDecoder,Uint8Array,Uint32Array,DataView,URL,URLSearchParams,Map,Set,Promise,console,queueMicrotask,WebSocket:WarmWs,crypto:require('node:crypto').webcrypto,setTimeout:()=>1,clearTimeout:()=>{},location:new URL('https://t.test/'),history:{replaceState(){}},document:new EventTarget(),navigator:{connection:new EventTarget()},MkCrypto:context.MkCrypto});
  vm.runInContext(clientSrc,cCtx);
  const tr=cCtx.KrillMobile.transport.create({url:'wss://t.test/ws',credentials:{device_id:'d',credential:'11'.repeat(32)},onStatus:()=>{}});
  const conn=tr.connect();await flush();
  const m2=WarmWs.list[0];m2.dispatchEvent(new Event('open'));await flush();
  const chHex='22'.repeat(32);
  let e=new Event('message');e.data=JSON.stringify({version:2,challenge:chHex});m2.dispatchEvent(e);await flush();
  e=new Event('message');e.data=C.enc.encode(JSON.stringify({device_id:'d'}));m2.dispatchEvent(e);await flush();
  e=new Event('message');e.data=T.frame(1,C.concat(T.v(1),T.v(1),T.v((1n<<56n)|8192n|512n|4096n|5n)));m2.dispatchEvent(e);await flush();
  tr.prewarmTerminal();
  const warmWs=WarmWs.list[1];assert(warmWs,'MOBT-1: warmTerminal opened socket');
  e=new Event('message');e.data=JSON.stringify({version:2,challenge:chHex});warmWs.dispatchEvent(e);
  const wHello=warmWs.sent.find(a=>a instanceof Uint8Array&&a[4]===2),wr=T.reader(wHello.slice(5));wr.n();wr.n();
  assert((wr.u()&FEAT_META)!==0n,'MOBT-1: prewarmed client.js ClientHello negotiates FEAT_SCREEN_META (512n)');
  tr.close();await conn.catch(()=>{});
 }
 // MOBT-2: Non-cancelable virtual-keyboard Enter (Android insertLineBreak/insertParagraph) sends \r instead of paste() + beforeinput deleteContentBackward honors armed Ctrl/Alt.
 {
  const {root,handle,socket}=await mount(2402,{preferences:{inputMode:'direct',fitToPhone:false}});
  socket.autoAck=true;handle.focus();const capture=find(root,'live-capture');
  // Bracketed paste ON: non-cancelable insertLineBreak sends raw \r (flushing held Hangul first), NOT \x1b[200~\n\x1b[201~.
  socket.frame(0x2b,Uint8Array.of(0),T.v(32));
  capture.value='가';event(capture,'input',{inputType:'insertText'});assert.deepEqual(inputs(socket),[]);
  capture.value='가\n';event(capture,'input',{inputType:'insertLineBreak'});await flush();
  assert.deepEqual(inputs(socket),['가','\r'],'MOBT-2: non-cancelable Enter flushes held Hangul and sends \\r even with bracketed paste ON');
  // Armed Shift + non-cancelable Enter after held Hangul applies Shift to Enter (\x1b[13;2u), not the held syllable.
  capture.value='나';event(capture,'input',{inputType:'insertText'});event(key(root,'shift'),'click');
  capture.value='나\n';event(capture,'input',{inputType:'insertLineBreak'});await flush();
  assert.deepEqual(inputs(socket).slice(-2),['나','\x1b[13;2u'],'MOBT-2: Shift+Enter applies Shift to Enter after flushing held Hangul');
  // Armed Alt + held Hangul + non-cancelable Enter (bracketed paste ON): flushes Hangul plain, then sends \x1b\r without paste().
  event(key(root,'alt'),'click');capture.value='다';event(capture,'input',{inputType:'insertText'});
  capture.value='다\n';event(capture,'input',{inputType:'insertLineBreak'});await flush();
  assert.deepEqual(inputs(socket).slice(-2),['다','\x1b\r'],'MOBT-2: Alt + held Hangul + non-cancelable Enter (bracketed ON) sends plain Hangul then ESC+CR');
  assert.equal(key(root,'alt').getAttribute('aria-pressed'),'false');
  // Bracketed paste OFF: non-cancelable insertParagraph sends \r without opening paste-review modal.
  const dock=root.children.at(-1),dockBase=dock.children.length;
  socket.frame(0x2b,Uint8Array.of(0),T.v(0));
  capture.value='ls';event(capture,'input',{inputType:'insertText'});await flush();
  capture.value='ls\n';event(capture,'input',{inputType:'insertParagraph'});await flush();
  assert.equal(inputs(socket).at(-1),'\r','MOBT-2: non-cancelable insertParagraph sends \\r');
  assert.equal(dock.children.length,dockBase,'MOBT-2: non-cancelable Enter never opens paste-review modal');
  // Armed Alt + held Hangul + non-cancelable Enter (bracketed paste OFF): sends plain Hangul then \x1b\r without opening paste-review.
  event(key(root,'alt'),'click');capture.value='라';event(capture,'input',{inputType:'insertText'});
  capture.value='라\n';event(capture,'input',{inputType:'insertLineBreak'});await flush();
  assert.deepEqual(inputs(socket).slice(-2),['라','\x1b\r'],'MOBT-2: Alt + held Hangul + non-cancelable Enter (bracketed OFF) sends plain Hangul then ESC+CR');
  assert.equal(dock.children.length,dockBase,'MOBT-2: Alt + held Hangul + non-cancelable Enter never opens paste-review');
  // Multi-newline payload still triggers paste review for safety.
  capture.value='a\nb\n';event(capture,'input',{inputType:'insertLineBreak'});await flush();
  assert.equal(dock.children.length,dockBase+1,'MOBT-2: multi-newline text still triggers paste-review');
  event(dock.children.at(-1).children[2],'click');
  // beforeinput deleteContentBackward honors armed Ctrl and Alt even when capture.value is non-empty (and does not double-consume Alt on held Hangul).
  handle.focus();capture.value='abc';event(capture,'input',{inputType:'insertText'});await flush();
  event(key(root,'ctrl'),'click');
  let bi=event(capture,'beforeinput',{inputType:'deleteContentBackward'});await flush();
  assert.equal(bi.defaultPrevented,true,'MOBT-2: Ctrl+beforeinput Backspace intercepts non-empty capture');
  assert.equal(inputs(socket).at(-1),'\x08','MOBT-2: Ctrl+Backspace sends \\x08');
  assert.equal(key(root,'ctrl').getAttribute('aria-pressed'),'false');
  capture.value='xyz';event(capture,'input',{inputType:'insertText'});await flush();
  event(key(root,'alt'),'click');
  bi=event(capture,'beforeinput',{inputType:'deleteContentBackward'});await flush();
  assert.equal(bi.defaultPrevented,true,'MOBT-2: Alt+beforeinput Backspace intercepts non-empty capture');
  assert.equal(inputs(socket).at(-1),'\x1b\x7f','MOBT-2: Alt+Backspace sends \\x1b\\x7f');
  assert.equal(key(root,'alt').getAttribute('aria-pressed'),'false');
  event(key(root,'alt'),'click');capture.value='가';event(capture,'input',{inputType:'insertText'});
  bi=event(capture,'beforeinput',{inputType:'deleteContentBackward'});await flush();
  assert.equal(bi.defaultPrevented,true,'MOBT-2: Alt + held Hangul + beforeinput Backspace intercepts');
  assert.deepEqual(inputs(socket).slice(-2),['가','\x1b\x7f'],'MOBT-2: Alt + held Hangul + beforeinput Backspace flushes plain Hangul then sends ESC+DEL');
  assert.equal(key(root,'alt').getAttribute('aria-pressed'),'false');
  handle.unmount();
 }
 // MOBT-3: Native paste during IME composition defers through paste() (bracketed/review); bufferedComposing clears on invalidateInput & focus; inactiveComposition cleared on reactivation.
 {
  const {root,handle,socket}=await mount(2403,{preferences:{inputMode:'direct',fitToPhone:false}});
  socket.autoAck=true;handle.focus();const capture=find(root,'live-capture');
  socket.frame(0x2b,Uint8Array.of(0),T.v(32));
  event(capture,'compositionstart');capture.value='한';event(capture,'input',{isComposing:true});
  const pe=event(capture,'paste',{clipboardData:{getData:()=>'pasted\tval'}});
  assert.equal(pe.defaultPrevented,true,'MOBT-3: paste during IME composition prevents raw bypass');
  event(capture,'compositionend',{data:'한'});event(capture,'input',{inputType:'insertFromComposition'});await flush();
  assert.deepEqual(inputs(socket),['한','\x1b[200~pasted\tval\x1b[201~'],'MOBT-3: deferred paste commits IME first then sends bracketed paste');
  // Eventless Hangul setInputActive(false) -> setInputActive(true) clears stale inactiveComposition.
  handle.focus();capture.value='가';event(capture,'input',{inputType:'insertText'});
  handle.setInputActive(false);assert.equal(find(root,'command-input').value,'가');
  handle.setInputActive(true);assert.equal(handle.getInputMode(),'direct');
  handle.focus();event(capture,'compositionstart');capture.value='나';
  handle.setInputMode('buffered');event(capture,'compositionend',{data:'나'});
  assert.equal(find(root,'command-input').value,'가','MOBT-3: stale inactiveComposition after reactivation cannot overwrite draft');
  // bufferedComposing never gets stuck after visibility hide / mode switch / disconnect.
  const editor=find(root,'command-input'),form=find(root,'buffered-command');
  editor.value='echo ok';event(editor,'input');
  event(editor,'compositionstart');
  assert.equal(api.updateBusy('2403'),true);
  const h3=handle.setVisible(false);socket.frame(0x2c,T.v(0));await h3;
  const s3=handle.setVisible(true);socket.frame(0x2c,T.v(0));await s3;
  const beforeSubmit=inputs(socket).length;
  event(form,'submit');await flush();
  assert.equal(inputs(socket).length,beforeSubmit+1,'MOBT-3: hide/show clears bufferedComposing so buffered submit still works');
  event(editor,'compositionstart');editor.focus();
  editor.value='echo again';event(editor,'input');
  event(form,'submit');await flush();
  assert.equal(inputs(socket).length,beforeSubmit+2,'MOBT-3: command focus clears stuck bufferedComposing');
  handle.unmount();
 }
 // MOBT-4: APP_CURSOR (DECCKM) emits SS3 for unmodified arrows/Home/End (CSI when modified); Ctrl+Space sends \x00; Alt+Shift+<char> uppercases.
 {
  const {root,handle,socket}=await mount(2404,{preferences:{inputMode:'direct',fitToPhone:false}});
  socket.autoAck=true;handle.focus();const capture=find(root,'live-capture');
  socket.frame(0x2b,Uint8Array.of(0),T.v(1)); // APP_CURSOR on
  for (const [id,keyName,ss3] of [['arrowUp','ArrowUp','\x1bOA'],['arrowDown','ArrowDown','\x1bOB'],['arrowRight','ArrowRight','\x1bOC'],['arrowLeft','ArrowLeft','\x1bOD'],['home','Home','\x1bOH'],['end','End','\x1bOF']]) {
   await handle.sendKey(id);assert.equal(inputs(socket).at(-1),ss3,`MOBT-4: sendKey ${id} under APP_CURSOR`);
   event(capture,'keydown',{key:keyName});await flush();assert.equal(inputs(socket).at(-1),ss3,`MOBT-4: keydown ${keyName} under APP_CURSOR`);
  }
  handle.toggleShift(true);await handle.sendKey('arrowUp');assert.equal(inputs(socket).at(-1),'\x1b[1;2A','MOBT-4: modified arrow stays CSI under APP_CURSOR');
  socket.frame(0x2b,Uint8Array.of(0),T.v(0)); // APP_CURSOR off
  await handle.sendKey('arrowUp');assert.equal(inputs(socket).at(-1),'\x1b[A','MOBT-4: arrow returns to CSI when APP_CURSOR off');
  // Ctrl+Space and Alt+Ctrl+Space on accessory bar.
  event(key(root,'ctrl'),'click');await handle.sendKey('space');assert.equal(inputs(socket).at(-1),'\x00','MOBT-4: accessory Ctrl+Space sends NUL');
  event(key(root,'alt'),'click');event(key(root,'ctrl'),'click');await handle.sendKey('space');assert.equal(inputs(socket).at(-1),'\x1b\x00','MOBT-4: accessory Alt+Ctrl+Space sends ESC+NUL');
  // Armed Shift + Alt + lowercase hardware key emits ESC + uppercase.
  event(key(root,'shift'),'click');event(key(root,'alt'),'click');
  event(capture,'keydown',{key:'a'});await flush();assert.equal(inputs(socket).at(-1),'\x1bA','MOBT-4: armed Alt+Shift+a emits \\x1bA');
  handle.unmount();
 }
 // MOBT-5: MkKeyboard full iOS pan (occlusion=0, offsetTop=300) still resets scroll / tracks --viewport-top / keyboardOpen; fitSize adapts to fontScale and orientation while keyboard is open.
 {
  const {root,handle,socket}=await mount(2405,{preferences:{fitToPhone:true}});
  const port=find(root,'terminal-scroll'),roles=()=>socket.sent.filter(a=>a[4]===0x17&&a[5]===1).map(a=>[...a.slice(5)]);
  port.clientWidth=390;port.clientHeight=540;socket.frame(0x2c,T.v(0));await flush();await advance(150);
  assert.deepEqual(roles().at(-1),[1,48,30]);socket.frame(0x2c,T.v(0));socket.frame(0x21,T.v(2),T.v(2),T.v(1),T.v(1),C.concat(T.v(0),T.v(48),T.v(30)));await flush();
  // Full iOS Safari pan: innerHeight=844, vv.height=544, vv.offsetTop=300 -> occlusion=0, shrunk=300.
  const scrolls=[],prevScrollTo=context.scrollTo;context.scrollTo=(x,y)=>scrolls.push([x,y]);
  context.document.activeElement={closest:s=>s.includes('.command-dock')?{}:null};
  viewport.offsetTop=300;viewport.height=544;port.clientHeight=240;event(viewport,'resize');await advance(16);
  assert.deepEqual(scrolls,[[0,0]],'MOBT-5: full iOS pan still calls scrollTo(0,0)');
  assert.equal(context.document.documentElement.style['--viewport-top'],'300px','MOBT-5: full iOS pan sets --viewport-top');
  assert.equal(root.dataset.keyboardOpen,'true','MOBT-5: full iOS pan keeps keyboardOpen=true');
  // Keyboard open + fontScale change refits rows with new cellHeight instead of stale fitRows=30.
  const beforeFont=roles().length;
  handle.setFontScale(1.5);await advance(200);
  assert.equal(roles().length,beforeFont+1,'MOBT-5: fontScale change while keyboard open refits');
  assert.equal(roles().at(-1)[2],Math.floor(540/(18*20/13)),'MOBT-5: rows recomputed with new cellHeight');
  socket.frame(0x2c,T.v(0));await flush();
  // Keyboard open + landscape orientation change (fullH drops 540 -> 260) refits rows instead of keeping portrait height.
  handle.setFontScale(1);await advance(200);socket.frame(0x2c,T.v(0));await flush();
  viewport.offsetTop=0;viewport.height=190;context.innerHeight=390;port.clientWidth=844;port.clientHeight=60;event(viewport,'resize');await advance(200);
  assert.equal(roles().at(-1)[2],Math.floor(260/18),'MOBT-5: landscape rotation while keyboard open refits rows to new full height');
  socket.frame(0x2c,T.v(0));await flush();
  context.innerHeight=844;viewport.height=844;viewport.offsetTop=0;context.document.activeElement=null;context.scrollTo=prevScrollTo;
  event(viewport,'resize');await advance(16);handle.unmount();
 }
 // MOBT-6: Scroll position preserved across setVisible(false/true) even when browser resets scrollTop/scrollLeft to 0 and fires hidden scroll; touchcancel cancels pinch without committing fontScale.
 {
  const {root,handle,socket}=await mount(2406,{preferences:{fitToPhone:false}});
  const port=find(root,'terminal-scroll'),canvas=find(root,'terminal-grid');
  port.clientHeight=400;port.scrollHeight=2000;port.scrollWidth=1000;
  port.scrollTop=350;port.scrollLeft=80;event(port,'scroll');
  assert.equal(find(root,'terminal-latest').hidden,false);
  const hide=handle.setVisible(false);socket.frame(0x2c,T.v(0));await hide;
  // Simulate DOM detach / display:none resetting scrollTop/scrollLeft to 0 and firing a scroll event while hidden.
  port.scrollTop=0;port.scrollLeft=0;event(port,'scroll');
  const show=handle.setVisible(true);socket.frame(0x2c,T.v(0));await show;await advance(16);
  assert.equal(port.scrollTop,350,'MOBT-6: scrolled-up scrollTop restored after unhide/unpark');
  assert.equal(port.scrollLeft,80,'MOBT-6: horizontal scrollLeft restored after unhide/unpark');
  assert.equal(find(root,'terminal-latest').hidden,false,'MOBT-6: hidden scroll event did not clobber stick=false');
  // touchcancel mid-pinch reverts transform and does NOT commit fontScale.
  let prefScale=null;
  handle.unmount();
  const p2=await mount(2407,{preferences:{fitToPhone:false},onPreferenceChange:p=>{if(p.textScale)prefScale=p.textScale;}});
  const port2=find(p2.root,'terminal-scroll'),canvas2=find(p2.root,'terminal-grid');
  event(port2,'touchstart',{touches:[{clientX:100,clientY:100},{clientX:200,clientY:100}]});
  event(port2,'touchmove',{touches:[{clientX:50,clientY:100},{clientX:250,clientY:100}]});
  assert.notEqual(canvas2.style.transform,'');
  event(port2,'touchcancel',{touches:[]});
  assert.equal(canvas2.style.transform,'','MOBT-6: touchcancel clears pinch preview transform');
  assert.equal(prefScale,null,'MOBT-6: touchcancel does not commit cancelled pinch fontScale');
  p2.handle.unmount();
 }
 // MOBT-7: History refresh with empty hot + cold pages stays on 0x12 (never upgrades to 0x18 with stale skip); empty newer HistoryView reply stops looping; disconnected chained loadHistory enters disconnected (not error).
 {
  const root=new Element('div'),handle=context.mountFixture(root,2408,{preferences:{fitToPhone:false}});
  await flush();const socket=context.sockets.at(-1),port=find(root,'terminal-scroll');
  port.clientHeight=400;port.scrollHeight=1000;port.scrollTop=600;
  socket.handshake((1n<<56n)|FEAT_HV|8192n|4096n|512n|5n);socket.screen('v1');await flush();
  // Initial hot load returns 2 rows.
  let req=T.reader(socket.sent.filter(a=>a[4]===0x12).at(-1).slice(5)).n();
  socket.frame(0x26,T.v(req),T.v(2),T.v(1),T.v(0),T.v(2),C.concat(T.v(1),cell('a')),C.concat(T.v(1),cell('b')));
  // New output bumps historyVersion, then user scrolls up -> refresh=true (0x12 hot).
  socket.screen('v2');port.scrollTop=550;event(port,'scroll');
  const h12Count=socket.sent.filter(a=>a[4]===0x12).length,h18Before=socket.sent.filter(a=>a[4]===0x18).length;
  req=T.reader(socket.sent.filter(a=>a[4]===0x12).at(-1).slice(5)).n();
  // Hot is now empty (total=0), 2 cold pages exist -> must chain 0x12 cold page 1 skip 0, NOT 0x18 with skip=2!
  socket.frame(0x26,T.v(req),T.v(0),T.v(2),T.v(0),T.v(0));
  assert.equal(socket.sent.filter(a=>a[4]===0x18).length,h18Before,'MOBT-7: empty hot refresh does not upgrade mid-refresh to 0x18 with stale skip');
  assert.equal(socket.sent.filter(a=>a[4]===0x12).length,h12Count+1,'MOBT-7: empty hot refresh chains 0x12 cold fetch');
  const cr=T.reader(socket.sent.filter(a=>a[4]===0x12).at(-1).slice(5));cr.n();assert.equal(cr.n(),1);assert.equal(cr.n(),1);assert.equal(cr.n(),0,'MOBT-7: chained cold fetch starts at skip=0');
  // Disconnected socket during empty chained loadHistory (page 1 -> page 0) transitions to disconnected, never error.
  const nextReq=T.reader(socket.sent.filter(a=>a[4]===0x12).at(-1).slice(5)).n();
  socket.readyState=3;
  socket.frame(0x26,T.v(nextReq),T.v(0),T.v(2),T.v(0),T.v(0));
  assert.equal(root.dataset.phase,'disconnected','MOBT-7: disconnected chained loadHistory enters disconnected, not error');
  handle.unmount();
  // Empty 0x2d reply on loadNewerHistory never triggers an infinite loop.
  const r2=new Element('div'),h2=context.mountFixture(r2,2409,{preferences:{fitToPhone:false}});
  await flush();const s2=context.sockets.at(-1),p2=find(r2,'terminal-scroll');
  p2.clientHeight=400;p2.scrollHeight=20000;p2.scrollTop=19600;
  s2.handshake((1n<<56n)|FEAT_HV|8192n|4096n|512n|5n);s2.screen('hv');await flush();
  const mkRows=n=>Array.from({length:n},(_,i)=>C.concat(T.v(1),cell(String(i%10))));
  // Load 1000 hot rows via 0x12 (hot exhausted, pages=2).
  let r12=T.reader(s2.sent.filter(a=>a[4]===0x12).at(-1).slice(5)).n();
  s2.frame(0x26,T.v(r12),T.v(1000),T.v(2),T.v(0),T.v(1000),...mkRows(1000));
  p2.scrollTop=0;event(p2,'scroll');
  let r18=T.reader(s2.sent.filter(a=>a[4]===0x18).at(-1).slice(5)).n();
  s2.frame(0x2d,T.v(r18),T.v(5),T.v(2409),T.v(0),T.v(0),T.v(0),T.v(0),T.v(0),T.v(1000),T.v(1500),T.v(1),T.v(300),...mkRows(300));
  // Now historyWindowStart=300, historyWindowed=true. Scroll near bottom -> loadNewerHistory fires 0x18.
  p2.scrollTop=19500;event(p2,'scroll');
  const sentBefore=s2.sent.filter(a=>a[4]===0x18).length;
  const nr=T.reader(s2.sent.filter(a=>a[4]===0x18).at(-1).slice(5)).n();
  s2.frame(0x2d,T.v(nr),T.v(5),T.v(2409),T.v(0),T.v(0),T.v(0),T.v(0),T.v(0),T.v(0),T.v(1500),T.v(1),T.v(0));
  assert.equal(s2.sent.filter(a=>a[4]===0x18).length,sentBefore,'MOBT-7: empty newer HistoryView reply stops without infinite loop');
  h2.unmount();
  // TERM-UI-10: after reconnect or status=2 eviction in windowed scrollback, downward wheel & touchmove near bottom reopen HistoryView (0x18) instead of calling returnToLive().
  {
   let routeCb;
   const r3=new Element('div'),h3=context.mountFixture(r3,2419,{preferences:{fitToPhone:false},onRouteChange:fn=>{routeCb=fn;return()=>{};}});
   await flush();const s3=context.sockets.at(-1),p3=find(r3,'terminal-scroll'),hist3=find(r3,'terminal-history'),latest3=find(r3,'terminal-latest');
   p3.clientHeight=400;p3.scrollHeight=20000;p3.scrollTop=19600;
   const feats=(1n<<56n)|FEAT_HV|8192n|4096n|512n|5n;
   s3.handshake(feats);s3.screen('hv');await flush();
   const req12=T.reader(s3.sent.filter(a=>a[4]===0x12).at(-1).slice(5)).n();
   s3.frame(0x26,T.v(req12),T.v(1000),T.v(2),T.v(0),T.v(1000),...mkRows(1000));
   p3.scrollTop=0;event(p3,'scroll');
   const req18=T.reader(s3.sent.filter(a=>a[4]===0x18).at(-1).slice(5)).n();
   s3.frame(0x2d,T.v(req18),T.v(7),T.v(2419),T.v(0),T.v(0),T.v(0),T.v(0),T.v(0),T.v(1000),T.v(1500),T.v(1),T.v(300),...mkRows(300));
   assert.equal(hist3.children.length>0,true,'TERM-UI-10: windowed history populated');
   // Reconnect: disconnect clears historyViewActive=false while keeping historyWindowed=true & historyRows; handshake restores historyViewSupported=true.
   routeCb();await flush();
   const s3b=context.sockets.at(-1);assert.notEqual(s3b,s3);
   s3b.handshake(feats);s3b.screen('hv');await flush();
   assert.equal(latest3.hidden,false,'TERM-UI-10: stayed scrolled up across reconnect');
   // Downward wheel near window bottom must send 0x18 loadNewerHistory, NOT snap to live.
   p3.scrollTop=19580;
   const h18BeforeWheel=s3b.sent.filter(a=>a[4]===0x18).length;
   event(p3,'wheel',{deltaY:120,deltaX:0});
   assert.equal(s3b.sent.filter(a=>a[4]===0x18).length,h18BeforeWheel+1,'TERM-UI-10: downward wheel after reconnect reopens HistoryView via 0x18');
   assert.equal(latest3.hidden,false,'TERM-UI-10: downward wheel did not snap to live');
   assert.equal(hist3.children.length>0,true,'TERM-UI-10: downward wheel preserved history rows');
   // Simulate status=2 eviction on that opening request (historyViewActive remains false, historyPending cleared, historyViewSupported true).
   const openReq=T.reader(s3b.sent.filter(a=>a[4]===0x18).at(-1).slice(5)).n();
   s3b.frame(0x2d,T.v(openReq),T.v(0),T.v(2419),T.v(0),T.v(0),T.v(0),T.v(2),T.v(0),T.v(0),T.v(0),T.v(0),T.v(0));
   // Downward touch drag (finger moving up, dy < -6) near window bottom must also send 0x18 loadNewerHistory, NOT returnToLive.
   const h18BeforeTouch=s3b.sent.filter(a=>a[4]===0x18).length;
   event(p3,'touchstart',{touches:[{clientX:120,clientY:220}]});
   event(p3,'touchmove',{touches:[{clientX:120,clientY:180}]});
   event(p3,'touchend',{touches:[]});
   assert.equal(s3b.sent.filter(a=>a[4]===0x18).length,h18BeforeTouch+1,'TERM-UI-10: downward touchmove after eviction reopens HistoryView via 0x18');
   assert.equal(latest3.hidden,false,'TERM-UI-10: downward touchmove did not snap to live');
   assert.equal(hist3.children.length>0,true,'TERM-UI-10: downward touchmove preserved history rows');
   h3.unmount();
  }
 }
 // MOBT-8: stale resize() rejection finally cannot clobber newer connection's resizePending; session.js attach() enforces setInputActive(activePane===0) on reconnect in split mode.
 {
  let routeCb;
  const {root,handle,socket:sock1}=await mount(2410,{preferences:{fitToPhone:true},onRouteChange:fn=>{routeCb=fn;return()=>{};}});
  const port=find(root,'terminal-scroll');port.clientHeight=400;
  sock1.frame(0x2c,T.v(0));await flush();
  // Start a resize on sock1, then immediately trigger route change before sock1 responds.
  port.clientWidth=500;event(viewport,'resize');await advance(16+150);
  routeCb();await flush();
  const sock2=context.sockets.at(-1);assert.notEqual(sock2,sock1);
  sock2.handshake();await flush();
  // sock2 pipelined prefit() resize; first screen must reuse that pending resize without sending a duplicate.
  const r2=()=>sock2.sent.filter(a=>a[4]===0x17&&a[5]===1);
  assert.equal(r2().length,1,'MOBT-8: new connection sent 1 pipelined prefit resize');
  sock2.screen();await flush();
  assert.equal(r2().length,1,'MOBT-8: stale resize finally did not clear new connection resizePending');
  sock2.frame(0x2c,T.v(0));await flush();
  handle.unmount();
  // Verify session.js primary reconnect in split mode (activePane===1) keeps primary inputActive=false.
  const sessSrc=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/screens/session.js'),'utf8');
  const sTimers=new Map();let sNext=0;
  const sMounts=[];
  const sCtx=vm.createContext({Event,EventTarget,AbortController,Map,Set,Promise,console,queueMicrotask,matchMedia:()=>({matches:true,addEventListener(){},removeEventListener(){}}),setTimeout:(fn,ms)=>{const id=++sNext;sTimers.set(id,fn);return id;},clearTimeout:id=>sTimers.delete(id),document:Object.assign(new EventTarget(),{createElement:t=>new Element(t),createElementNS:(_,t)=>new Element(t)}),KrillMobile:{terminal:{mount:(el,opts)=>{const h={el,opts,inputActive:undefined,setInputActive(a){this.inputActive=a;},setVisible(){},setQuestionActive(){},focus(){},unmount(){this.unmounted=true;}};sMounts.push(h);return h;}}}});
  vm.runInContext(sessSrc,sCtx);
  const s1={id:1,groupKey:'g',state:'Working',branch:null},s2={id:2,groupKey:'g',state:'Working',branch:null};
  const g={key:'g',label:'repo',sessions:[s1,s2]};
  const makeEl=(tag,text,cls)=>{const n=new Element(tag);if(cls)n.className=cls;if(text!==undefined)n.textContent=text;n.classList={add(){},remove(){},toggle(){},contains(){return false;}};n.querySelector=q=>q==='h1'?{parentElement:n}:null;n.insertBefore=(a)=>n.append(a);return n;};
  const ctx={el:makeEl,button:(lbl,fn,cls)=>{const b=makeEl('button',lbl,cls);b.action=fn;return b;},icon:()=>makeEl('svg'),dot:()=>makeEl('span'),header:(t)=>{const h=makeEl('header');h.append(makeEl('h1',t));return h;},longPress:()=>()=>{},go:()=>{},backTo:()=>{},groupRoute:(_,id)=>`/g/${id}`,sessionKey:id=>`h:${id}`,savePreferences:()=>{},error:()=>{},refresh:async()=>{},sheet:()=>{},closeSheet:()=>{},transport:{terminalConnect:()=>({}),onRouteChange:()=>()=>{}},route:{groupKey:'g',sessionId:1},signal:new AbortController().signal,state:{connection:{phase:'ready'},snapshot:{capabilities:{}},sessions:new Map([[1,s1],[2,s2]]),groups:new Map([['g',g]]),preferences:{tabletSplits:{'h:tabletSplit':{session:2,active:1,direction:'auto'}}}}};
  const view=sCtx.KrillMobile.screens.session(makeEl('div'),ctx);
  const primary1=sMounts.find(m=>m.opts.sessionId===1);assert.equal(primary1.inputActive,false,'MOBT-8: initial primary in split with activePane=1 has inputActive=false');
  primary1.opts.onStatus({phase:'disconnected',message:'Disconnected'});
  // Trigger primary retry() timer.
  for(const fn of [...sTimers.values()])fn();
  const primary2=sMounts.filter(m=>m.opts.sessionId===1).at(-1);assert.notEqual(primary2,primary1);
  assert.equal(primary2.inputActive,false,'MOBT-8: primary reconnect via retry() while activePane=1 keeps inputActive=false');
  view.cleanup();
 }
 console.log('PASS MOBT-1..MOBT-8 mobile terminal regressions');
}
async function testHistoryViewAndScrollStability(){
 const FEAT_HV=1n<<24n,cell=ch=>C.concat(T.text(ch),T.v(0),T.v(0),T.v(0),T.v(0),T.v(0)),row=t=>C.concat(T.v([...t].length),...[...t].map(cell));
 const hvReply=(sock,req,view,status,skip,total,complete,texts)=>sock.frame(0x2d,T.v(req),T.v(view),T.v(7),T.v(0),T.v(0),T.v(0),T.v(status),T.v(0),T.v(skip),T.v(total),T.v(complete?1:0),T.v(texts.length),...texts.map(row));
 // 1. FEAT_HISTORY_VIEW negotiation, deduplicated paging, clamped oldest boundary, bidirectional newer paging (including source-boundary straddle), and Invalidated/Missing recovery.
 {
  const root=new Element('div'),handle=context.mountFixture(root,2301,{preferences:{fitToPhone:false}});
  await flush();const socket=context.sockets.at(-1),port=find(root,'terminal-scroll'),hist=find(root,'terminal-history'),grid=find(root,'terminal-grid');
  let top=0;port.clientHeight=400;
  Object.defineProperty(grid,'offsetTop',{get:()=>hist.hidden?0:32+hist.children.length*18});
  Object.defineProperty(port,'scrollHeight',{get:()=>grid.offsetTop+(grid.hidden?0:400)});
  Object.defineProperty(port,'scrollTop',{get:()=>top,set:v=>{top=Math.max(0,Math.min(v,Math.max(0,port.scrollHeight-port.clientHeight)));event(port,'scroll');}});
  socket.handshake((1n<<56n)|FEAT_HV|8192n|4096n|5n);
  const hello=socket.sent.find(a=>a[4]===2),hr=T.reader(hello.slice(5));hr.n();hr.n();assert((hr.u()&FEAT_HV)!==0n,'client advertises FEAT_HISTORY_VIEW');
  socket.screen('live');await flush();
  const hotReqs=()=>socket.sent.filter(a=>a[4]===0x12).map(a=>{const r=T.reader(a.slice(5));return {req:r.n(),source:r.n(),skip:r.n(),count:r.n()};});
  const reqs=()=>socket.sent.filter(a=>a[4]===0x18).map(a=>{const r=T.reader(a.slice(5));return {req:r.n(),view:r.u(),skip:Number(r.u()),count:r.n()};});
  const hotReply=(total,pages,skip,texts)=>socket.frame(0x26,T.v(hotReqs().at(-1).req),T.v(total),T.v(pages),T.v(skip),T.v(texts.length),...texts.map(row));
  const newestFirst=(from,n)=>Array.from({length:n},(_,i)=>`row_${from+i}`);
  // Initial warm stays on stateless 0x12 Hot reads (0 daemon HistoryView RAM retained while at live bottom).
  assert.equal(hotReqs().length,1);assert.equal(reqs().length,0);
  hotReply(900,1,0,newestFirst(0,300).reverse());await advance(0);
  hotReply(900,1,300,newestFirst(300,300).reverse());await advance(0);
  hotReply(900,1,600,newestFirst(600,300).reverse());await advance(0);
  assert.equal(hist.children.length,900);assert.equal(hist.children[0].textContent,'row_899\n');assert.equal(hist.children[899].textContent,'row_0\n');
  assert.equal(grid.hidden,false);assert.equal(reqs().length,0,'warming at live bottom opens zero HistoryView state in krilld');
  // Upward drag from live bottom with 900 warmed rows and unchanged historyVersion must NOT fire an unnecessary older load.
  event(port,'touchstart',{touches:[{clientX:150,clientY:200}]});
  event(port,'touchmove',{touches:[{clientX:150,clientY:240}]});
  event(port,'touchend',{touches:[]});
  assert.equal(reqs().length,0,'upward drag from bottom with warmed unmodified history does not trigger premature cold load');
  // Scroll near top past Hot -> lazily upgrades to frozen deduplicated 0x18 HistoryView at skip=900 (900 + 300 -> 1000 rows, windowStart = 200, windowEnd = 1200).
  port.scrollTop=100;
  assert.equal(reqs().length,1);assert.equal(reqs()[0].view,0n);assert.equal(reqs()[0].skip,900);
  hvReply(socket,reqs().at(-1).req,1n,0,900,1500,false,newestFirst(900,300));
  assert.equal(hist.children.length,1000);assert.equal(grid.hidden,true);
  assert.equal(hist.children[0].textContent,'row_1199\n');assert.equal(hist.children[999].textContent,'row_200\n');
  // Server clamping at oldest boundary (reply.skip < pending.skip) must deduplicate and never duplicate rows.
  port.scrollTop=50;
  const clampedReq=reqs().at(-1);assert.equal(clampedReq.view,1n);assert.equal(clampedReq.skip,1200);
  hvReply(socket,clampedReq.req,1n,0,1150,1500,true,newestFirst(1150,350));
  assert.equal(hist.children[0].textContent,'row_1499\n');assert.equal(hist.children[999].textContent,'row_500\n');
  assert.equal(find(root,'load-history').disabled,true);
  // Scrolling DOWN in windowed mode smoothly pages NEWER rows (no teleport straight to live!), including straddling a source boundary.
  port.scrollTop=port.scrollHeight-port.clientHeight-100;
  const newerReq1=reqs().at(-1);assert.equal(newerReq1.skip,200);assert.equal(newerReq1.count,300);
  // Simulate Hot/Cold source boundary returning only [200, 450) -> adapter must request contiguous [450, 500) before appending!
  hvReply(socket,newerReq1.req,1n,0,200,1500,false,newestFirst(200,250));
  const gapReq=reqs().at(-1);assert.equal(gapReq.skip,450);assert.equal(gapReq.count,50);
  hvReply(socket,gapReq.req,1n,0,450,1500,false,newestFirst(450,50));
  assert.equal(hist.children[999].textContent,'row_450\n');assert.equal(grid.hidden,true,'still windowed above row 0');
  // Continue paging down to skip=0 -> live canvas reappears seamlessly!
  port.scrollTop=port.scrollHeight-port.clientHeight-100;
  const newerReq2=reqs().at(-1);assert.equal(newerReq2.skip,150);
  hvReply(socket,newerReq2.req,1n,0,150,1500,false,newestFirst(150,300));
  assert.equal(hist.children[999].textContent,'row_150\n');
  port.scrollTop=port.scrollHeight-port.clientHeight-100;
  const newerReq3=reqs().at(-1);assert.equal(newerReq3.skip,0);assert.equal(newerReq3.count,150);
  hvReply(socket,newerReq3.req,1n,0,0,1500,false,newestFirst(0,150));
  assert.equal(hist.children[999].textContent,'row_0\n');assert.equal(grid.hidden,false,'canvas reappears at windowStart 0 without teleport');
  // Invalidated status resets cleanly without throwing error.
  port.scrollTop=50;
  hvReply(socket,reqs().at(-1).req,1n,2,0,0,true,[]);
  assert.notEqual(root.dataset.phase,'error');
  handle.unmount();
 }
 // 1b. Reflowed 47-col Hot -> 80-col Cold seam with live-screen offset and chunk-split wrapped lines strips all duplicates seamlessly.
 {
  const root=new Element('div'),handle=context.mountFixture(root,2304,{preferences:{fitToPhone:false}});
  await flush();const socket=context.sockets.at(-1),port=find(root,'terminal-scroll'),hist=find(root,'terminal-history');
  const wCell=(ch,wrap)=>C.concat(T.text(ch),T.v(0),T.v(0),T.v(0),T.v(0),T.v(wrap?1024:0));
  const wRow=(t,wrap=false)=>{const cs=[...t];return C.concat(T.v(cs.length),...cs.map((ch,i)=>wCell(ch,wrap&&i===cs.length-1)));};
  let top=0;port.clientHeight=400;port.scrollHeight=2000;
  Object.defineProperty(port,'scrollTop',{get:()=>top,set:v=>{top=Math.max(0,Math.min(v,Math.max(0,port.scrollHeight-port.clientHeight)));event(port,'scroll');}});
  socket.handshake((1n<<56n)|FEAT_HV|8192n|4096n|5n);socket.screen('L004_HEAD_BODY_TAIL');await flush();
  const hotReqs=()=>socket.sent.filter(a=>a[4]===0x12).map(a=>{const r=T.reader(a.slice(5));return {req:r.n()};});
  const hvReqs=()=>socket.sent.filter(a=>a[4]===0x18).map(a=>{const r=T.reader(a.slice(5));return {req:r.n(),view:r.u(),skip:Number(r.u()),count:r.n()};});
  // Hot has 3 wrapped logical lines L001..L003 (2 rows each = 6 rows, total=6, pages=1), while L004 is on live screen.
  socket.frame(0x26,T.v(hotReqs().at(-1).req),T.v(6),T.v(1),T.v(0),T.v(6),
   wRow('L001_HEAD_',true),wRow('BODY_TAIL',false),
   wRow('L002_HEAD_',true),wRow('BODY_TAIL',false),
   wRow('L003_HEAD_',true),wRow('BODY_TAIL',false));
  // Scroll up to trigger Cold HistoryView opening at skip=6.
  port.scrollTop=10;
  assert.equal(hvReqs().length,1);
  // Cold chunk 1 (newest-first): L004 (on live screen) + L003 + tail-only of L002 (split across chunk boundary!).
  socket.frame(0x2d,T.v(hvReqs().at(-1).req),T.v(1n),T.v(7),T.v(0),T.v(0),T.v(0),T.v(0),T.v(0),T.v(6),T.v(20),T.v(0),T.v(3),
   wRow('L004_HEAD_BODY_TAIL',false),wRow('L003_HEAD_BODY_TAIL',false),wRow('BODY_TAIL',false));
  // Entire chunk 1 was duplicate -> adapter automatically requests chunk 2 at skip=9!
  assert.equal(hvReqs().length,2);assert.equal(hvReqs().at(-1).skip,9);
  // Cold chunk 2 (newest-first): head-only of L002 (tailWrapped!) + L001 (duplicate) + L000 (genuinely older!).
  socket.frame(0x2d,T.v(hvReqs().at(-1).req),T.v(1n),T.v(7),T.v(0),T.v(0),T.v(0),T.v(0),T.v(0),T.v(9),T.v(20),T.v(1),T.v(3),
   wRow('L002_HEAD_',true),wRow('L001_HEAD_BODY_TAIL',false),wRow('L000_OLDER_LINE',false));
  assert.equal(hist.children[0].textContent,'L000_OLDER_LINE\n','only genuinely older cold line prepended above L001');
  assert.equal(hist.children[1].textContent,'L001_HEAD_\n','L001 is never duplicated');
  assert.equal(hist.children.length,7);
  handle.unmount();
 }
 // 2. Keyboard open while scrolled up (!stick) must NOT yank scrollTop down to cursor.
 {
  const {root,handle,socket}=await mount(2302,{preferences:{fitToPhone:false}}),port=find(root,'terminal-scroll');
  let top=0;port.clientHeight=200;port.scrollHeight=2000;
  Object.defineProperty(port,'scrollTop',{get:()=>top,set:v=>{top=Math.max(0,Math.min(v,port.scrollHeight-port.clientHeight));event(port,'scroll');}});
  context.requestAnimationFrame=fn=>context.setTimeout(fn,16);
  viewport.height=844;event(viewport,'resize');await advance(32);
  port.scrollTop=300;assert.equal(top,300);
  viewport.height=444;event(viewport,'resize');await advance(32);
  assert.equal(top,300,'keyboard open while scrolled up keeps reading position pinned');
  viewport.height=844;event(viewport,'resize');await advance(32);handle.unmount();delete context.requestAnimationFrame;
 }
 // 3. Zero-distance pinch & non-cancelable touch/gesture events never throw or produce NaN; transient 0x21 delta error resyncs without phase=error; disconnect never enters phase=error.
 {
  const statuses=[];const {root,handle,socket}=await mount(2303,{preferences:{fitToPhone:false},onStatus:s=>statuses.push(s)});
  const port=find(root,'terminal-scroll'),canvas=find(root,'terminal-grid');
  const nonCancel=new Event('touchmove',{cancelable:false});nonCancel.touches=[{clientX:100,clientY:100},{clientX:100,clientY:100}];
  context.document.dispatchEvent(nonCancel);
  event(port,'touchstart',{touches:[{clientX:100,clientY:100},{clientX:100,clientY:100}]});
  event(port,'touchmove',{touches:[{clientX:100,clientY:100},{clientX:120,clientY:120}]});
  event(port,'touchend',{touches:[]});
  assert.equal(canvas.style.transform,'');assert(!Number.isNaN(port.scrollTop));
  // Recoverable 0x21 delta error (Invalid scroll k >= lines) sends 0x11 RESYNC without transitioning to phase=error.
  const resyncBefore=socket.sent.filter(a=>a[4]===0x11).length;
  socket.frame(0x21,T.v(9),T.v(9),T.v(1),T.v(1),T.v(1),T.v(200));
  assert.equal(socket.sent.filter(a=>a[4]===0x11).length,resyncBefore+1,'recoverable 0x21 delta sends RESYNC');
  assert.equal(root.dataset.phase,'ready','single recoverable delta error does not lock terminal into phase=error');
  // Disconnect during background send transitions cleanly to disconnected, never phase=error.
  socket.readyState=3;
  event(find(root,'load-history'),'click');
  assert.equal(root.dataset.phase,'disconnected');
  handle.unmount();
 }
 console.log('PASS FEAT_HISTORY_VIEW frozen/bidirectional scroll, non-cancelable/zero-pinch safety, scrolled-up keyboard pin, and recoverable resync');
}
async function testFeedback2And5Regressions(){
 // Feedback #2: keyboardOpen=true (e.g. Android dynamic toolbar or another field) while THIS terminal's input is unfocused must still focus on tap.
 {
  const {root,handle,socket}=await mount(2201,{preferences:{inputMode:'direct',fitToPhone:false}});
  socket.autoAck=true;
  const capture=find(root,'live-capture'),live=find(root,'show-keyboard'),body={tagName:'BODY'};
  let focused=0,blurred=0;
  capture.addEventListener('focus',()=>{focused++;context.document.activeElement=capture;});
  capture.addEventListener('blur',()=>{blurred++;context.document.activeElement=body;});
  context.document.activeElement=body;
  viewport.height=544;event(viewport,'resize');await advance(16);
  assert.equal(root.dataset.keyboardOpen,'true');
  assert.equal(live.getAttribute('aria-pressed'),'false');
  event(live,'click');
  assert.equal(focused,1,'tapping Show keyboard while keyboardOpen=true and unfocused must focus this terminal');
  assert.equal(blurred,0);
  assert.equal(live.getAttribute('aria-pressed'),'true');
  event(live,'click');
  assert.equal(blurred,1,'tapping Show keyboard while this terminal actually has focus blurs it');
  context.document.activeElement=null;
  viewport.height=844;event(viewport,'resize');await advance(16);
  handle.unmount();
 }
 // Feedback #2: tapping Show keyboard before ready completes keeps input armed once ready arrives.
 {
  const root=new Element('div'),handle=context.mountFixture(root,2202,{preferences:{inputMode:'direct',fitToPhone:false}});
  await flush();
  const socket=context.sockets.at(-1),capture=find(root,'live-capture'),live=find(root,'show-keyboard');
  event(live,'click');
  socket.handshake();socket.screen('ready now');socket.autoAck=true;await flush();
  capture.value='hi';event(capture,'input');await flush();
  assert.deepEqual(inputs(socket),['hi'],'input tapped before ready must send once ready arrives without toggling Chat');
  handle.unmount();
 }
 // Feedback #2: if capture stayed activeElement across hidden->visible or inputActive(false)->true, inputArmed re-arms on recovery.
 {
  const {root,handle,socket}=await mount(2203,{preferences:{inputMode:'direct',fitToPhone:false}});
  socket.autoAck=true;
  const capture=find(root,'live-capture');
  context.document.visibilityState='hidden';
  context.document.activeElement=capture;
  capture.focus();
  context.document.visibilityState='visible';
  context.document.dispatchEvent(new Event('visibilitychange'));
  await flush();
  capture.value='ok';event(capture,'input');await flush();
  assert.deepEqual(inputs(socket),['ok'],'capture focused while hidden re-arms once visible');
  handle.setInputActive(false);
  context.document.activeElement=capture;
  handle.setInputActive(true);
  capture.value='active';event(capture,'input');await flush();
  assert.deepEqual(inputs(socket),['ok','active'],'capture retaining focus across setInputActive re-arms');
  context.document.activeElement=null;
  handle.unmount();
 }
 // Feedback #5a: normal screen without active TUI reporting, or with Shift / touch in history above live canvas, must NOT preventDefault or send SGR wheel bytes.
 {
  const {root,handle,socket}=await mount(2204,{preferences:{fitToPhone:false}});
  const port=find(root,'terminal-scroll');
  port.clientHeight=400;port.scrollHeight=2000;port.scrollTop=1600;
  socket.frame(0x2b,Uint8Array.of(0),T.v(0));
  const beforeInputs=inputs(socket).length,beforeHist=socket.sent.filter(a=>a[4]===0x12).length;
  event(port,'touchstart',{touches:[{clientX:150,clientY:100}]});
  const mv1=event(port,'touchmove',{touches:[{clientX:150,clientY:102}]});
  const mv2=event(port,'touchmove',{touches:[{clientX:150,clientY:160}]});
  event(port,'touchend',{touches:[]});
  assert.equal(mv1.defaultPrevented,false,'normal screen without mouse reporting does not preventDefault before axis lock');
  assert.equal(mv2.defaultPrevented,false,'normal screen without mouse reporting keeps native scroll');
  assert.equal(inputs(socket).length,beforeInputs,'no SGR wheel bytes sent when mouse reporting is off');
  assert.equal(socket.sent.filter(a=>a[4]===0x12).length,beforeHist+1,'upward pull still requests history refresh');
  handle.unmount();
 }
 {
  const {root,handle,socket}=await mount(22041,{preferences:{fitToPhone:false}});
  const port=find(root,'terminal-scroll');
  port.clientHeight=400;port.scrollHeight=2000;port.scrollTop=1600;
  socket.frame(0x2b,Uint8Array.of(0),T.v(4|16));
  handle.toggleShift(true);
  const beforeInputs=inputs(socket).length,beforeHist=socket.sent.filter(a=>a[4]===0x12).length;
  event(port,'touchstart',{touches:[{clientX:150,clientY:100}]});
  const mv1=event(port,'touchmove',{touches:[{clientX:150,clientY:102}]});
  const mv2=event(port,'touchmove',{touches:[{clientX:150,clientY:160}]});
  event(port,'touchend',{touches:[]});
  assert.equal(mv1.defaultPrevented,false,'Shift bypasses inline SGR before axis lock');
  assert.equal(mv2.defaultPrevented,false,'Shift keeps native scroll in inline SGR mode');
  assert.equal(inputs(socket).length,beforeInputs,'Shift sends no SGR wheel bytes');
  assert.equal(socket.sent.filter(a=>a[4]===0x12).length,beforeHist+1,'Shift upward pull requests history refresh');
  handle.unmount();
 }
 {
  const {root,handle,socket}=await mount(22042,{preferences:{fitToPhone:false}});
  const port=find(root,'terminal-scroll'),grid=find(root,'terminal-grid');
  port.clientHeight=400;port.scrollHeight=2000;port.scrollTop=1600;
  grid.getBoundingClientRect=()=>({top:250,left:0});
  socket.frame(0x2b,Uint8Array.of(0),T.v(4|16));
  const beforeInputs=inputs(socket).length,beforeHist=socket.sent.filter(a=>a[4]===0x12).length;
  event(port,'touchstart',{touches:[{clientX:150,clientY:100}]});
  const mv1=event(port,'touchmove',{touches:[{clientX:150,clientY:102}]});
  const mv2=event(port,'touchmove',{touches:[{clientX:150,clientY:160}]});
  event(port,'touchend',{touches:[]});
  assert.equal(mv1.defaultPrevented,false,'touch above live canvas in history does not preventDefault');
  assert.equal(mv2.defaultPrevented,false,'touch above live canvas keeps native scroll');
  assert.equal(inputs(socket).length,beforeInputs,'touch above live canvas sends no SGR wheel bytes');
  assert.equal(socket.sent.filter(a=>a[4]===0x12).length,beforeHist+1,'touch above live canvas upward pull requests history refresh');
  handle.unmount();
 }
 // Feedback #5b: remoteScroll returning false (e.g. contextBlocked or !ready) must NOT count as reported===true or lock scroll.
 {
  const {root,handle,socket}=await mount(2205,{preferences:{fitToPhone:false}});
  const port=find(root,'terminal-scroll'),capture=find(root,'live-capture');
  port.clientHeight=400;port.scrollHeight=400;
  socket.frame(0x2b,Uint8Array.of(0),T.v(4|16|64));
  handle.focus();capture.value='a';event(capture,'input');
  socket.frame(0x27,T.v(1),T.v(2));await flush();
  event(port,'touchstart',{touches:[{clientX:150,clientY:100}]});
  const mv1=event(port,'touchmove',{touches:[{clientX:150,clientY:102}]});
  const mv2=event(port,'touchmove',{touches:[{clientX:150,clientY:160}]});
  event(port,'touchend',{touches:[]});
  assert.equal(mv1.defaultPrevented,false);
  assert.equal(mv2.defaultPrevented,false,'contextBlocked remoteScroll false does not lock touch scroll');
  const wh=event(port,'wheel',{deltaX:0,deltaY:-30,deltaMode:0});
  assert.equal(wh.defaultPrevented,false,'contextBlocked wheelRemote does not swallow wheel');
  handle.unmount();
 }
  // Feedback #5c: disconnect / visibility hidden / blur / send failure / routeChange clear stuck historyPending, historyReplacing, touching, pinching.
 {
  const {root,handle,socket}=await mount(2206,{preferences:{fitToPhone:false}});
  const port=find(root,'terminal-scroll'),layer=find(root,'terminal-text'),canvas=find(root,'terminal-grid');
  port.clientHeight=400;port.scrollHeight=1000;port.scrollTop=600;
  event(port,'touchstart',{touches:[{clientX:100,clientY:150},{clientX:200,clientY:250}]});
  event(port,'touchmove',{touches:[{clientX:50,clientY:100},{clientX:250,clientY:300}]});
  event(globalEvents,'blur');
  assert.equal(canvas.style.transform,'','window blur resets interrupted pinch transform');
  event(port,'touchstart',{touches:[{clientX:150,clientY:200}]});
  context.document.visibilityState='hidden';
  context.document.dispatchEvent(new Event('visibilitychange'));
  await flush();
  context.document.visibilityState='visible';
  context.document.dispatchEvent(new Event('visibilitychange'));
  await flush();
  socket.screen('after blur touch');await advance(200);
  assert.match(layer.children[0].textContent,/^after blur touch/,'interrupted touch no longer freezes textLayer syncText');
  handle.loadHistory(false,true);
  socket.close();
  // Send failure in loadHistory must not leave historyPending/historyReplacing wedged.
  const sendErrRoot=new Element('div'),sendErrHandle=context.mountFixture(sendErrRoot,2208,{preferences:{fitToPhone:false}});
  await flush();const errSock=context.sockets.at(-1);errSock.handshake();errSock.screen('s0');await flush();
  const origSend=errSock.send.bind(errSock);let failHistory=true;
  errSock.send=data=>{if(failHistory&&data instanceof Uint8Array&&data[4]===0x12)throw Error('boom');return origSend(data);};
  assert.throws(()=>sendErrHandle.loadHistory(false,true),/boom/);
  failHistory=false;
  sendErrHandle.loadHistory();
  assert.equal(errSock.sent.filter(a=>a[4]===0x12).length,1,'loadHistory recovers after synchronous send failure');
  sendErrHandle.unmount();
  // Reconnect via onRouteChange on the same Terminal instance while historyPending is in flight recovers loadHistory.
  let triggerRoute;
  const rcRoot=new Element('div'),rcHandle=context.mountFixture(rcRoot,2209,{preferences:{fitToPhone:false},onRouteChange:fn=>{triggerRoute=fn;return()=>{};}});
  await flush();const rcSock1=context.sockets.at(-1);find(rcRoot,'terminal-scroll').clientHeight=400;
  rcSock1.handshake();rcSock1.screen('s1');await flush();
  assert.equal(rcSock1.sent.filter(a=>a[4]===0x12).length,1);
  triggerRoute();await flush();
  const rcSock2=context.sockets.at(-1);assert.notEqual(rcSock2,rcSock1);
  rcSock2.handshake();rcSock2.screen('s2');await flush();
  assert.equal(rcSock2.sent.filter(a=>a[4]===0x12).length,1,'reconnect clears previous historyPending so new connection loads history');
  await advance(10001);
  rcHandle.loadHistory();
  assert.equal(rcSock2.sent.filter(a=>a[4]===0x12).length,2,'stale historyPending recovers after timeout');
  rcHandle.unmount();
  handle.unmount();
 }
 console.log('PASS Feedback #2 & #5 regressions: keyboard focus with inset, pre-ready/hidden focus, normal-screen scroll, false remoteScroll, gesture/history reset');
}
async function testKeyboardKeepsLiveView(){
 // 인라인 TUI가 화면 위쪽만 쓰면 키보드가 열려도 맨 아래(빈 행)로 갈 수 없다. 커서가 보이면 라이브다.
 const {root,handle,socket}=await mount(2190,{preferences:{fitToPhone:false}}),port=find(root,'terminal-scroll'),latest=find(root,'terminal-latest');let top=0;
 Object.defineProperty(port,'scrollTop',{get:()=>top,set:v=>{top=Math.max(0,Math.min(v,port.scrollHeight-port.clientHeight));event(port,'scroll');}});
 port.clientHeight=180;port.scrollHeight=432;
 const cell=ch=>C.concat(T.text(ch),T.v(0),T.v(0),T.v(0),T.v(0),T.v(0)),row=(y,text)=>C.concat(T.v(2),T.v(y),T.v(text.length),...[...text].map(cell));
 const paint=(line,...rows)=>socket.frame(0x21,T.v(1),T.v(1),T.v(1),T.v(rows.length+2),T.v(0),T.v(80),T.v(24),...rows,T.v(3),T.v(line),T.v(3),T.v(1));
 context.requestAnimationFrame=fn=>context.setTimeout(fn,16);
 viewport.height=844;event(viewport,'resize');await advance(32);assert.equal(root.dataset.keyboardOpen,'false');
 paint(8,row(8,'> hi'),row(9,'----'),row(10,'status'));await advance(32);
 viewport.height=444;event(viewport,'resize');await advance(32);assert.equal(root.dataset.keyboardOpen,'true');
 assert.equal(top,18,'keyboard reveal keeps the rows under the cursor in view');assert.equal(latest.hidden,true,'a visible cursor is the live view');
 port.scrollTop=220;assert.equal(latest.hidden,false,'scrolling the cursor away offers Latest output');
 port.scrollTop=18;assert.equal(latest.hidden,true);
 paint(20,row(20,'> hi'));await advance(32);assert.equal(latest.hidden,false,'output that moves the cursor away offers Latest output');
 viewport.height=844;event(viewport,'resize');await advance(32);handle.unmount();delete context.requestAnimationFrame;
 console.log('PASS open keyboard keeps the live view: rows under the cursor stay visible and Latest output stays hidden');
}
async function testInitialAndQueuedHistoryScroll(){
 // 1. Hidden mount (e.g. opened in Chat view) preloads 300 rows as soon as setVisible(true) is called.
 const hidden=await mount(2010,{visible:false,preferences:{fitToPhone:false}}),hp=find(hidden.root,'terminal-scroll');hp.clientHeight=400;
 assert.equal(hidden.socket.sent.filter(a=>a[4]===0x12).length,0,'hidden mount waits before preloading history');
 await hidden.handle.setVisible(true);
 assert.equal(hidden.socket.sent.filter(a=>a[4]===0x12).length,1,'becoming visible preloads 300 history rows');
 hidden.handle.unmount();
 // 2. Queued refresh while initial loadHistory is in flight + unscrollable touch drag continuing once history arrives.
 const {root,handle,socket}=await mount(2011,{preferences:{fitToPhone:false}}),port=find(root,'terminal-scroll'),hist=find(root,'terminal-history'),grid=find(root,'terminal-grid'),controls=find(root,'terminal-history-controls');
 let top=0;port.clientHeight=400;
 Object.defineProperty(grid,'offsetTop',{get:()=>(controls.hidden?0:32)+hist.children.length*18});
 Object.defineProperty(port,'scrollHeight',{get:()=>grid.offsetTop+400});
 Object.defineProperty(port,'scrollTop',{get:()=>top,set:v=>{top=Math.max(0,Math.min(v,port.scrollHeight-port.clientHeight));}});
 const requests=()=>socket.sent.filter(a=>a[4]===0x12),row=ch=>C.concat(T.v(1),T.text(ch),T.v(0),T.v(0),T.v(0),T.v(0),T.v(0));
 handle.loadHistory();assert.equal(requests().length,1);
 // User starts pulling down while scrollHeight === clientHeight (400) and initial request is still pending; new output arrives meanwhile.
 socket.screen('newer output');await flush();
 event(port,'touchstart',{touches:[{clientX:150,clientY:100}]});
 event(port,'touchmove',{touches:[{clientX:150,clientY:120}]});
 // Initial history reply arrives with 10 rows -> queued refresh fires immediately, and continuing the same touch drag scrolls up.
 const req1=T.reader(requests().at(-1).slice(5)).n();
 socket.frame(0x26,T.v(req1),T.v(10),T.v(0),T.v(0),T.v(10),...Array(10).fill(row('a')));
 assert.equal(requests().length,2,'refresh requested during pending loadHistory is queued and sent after reply');
 const beforeDragTop=port.scrollTop;
 const moveEvt=event(port,'touchmove',{touches:[{clientX:150,clientY:160}]});
 assert(moveEvt.defaultPrevented,'unscrollable-at-touchstart drag manually scrolls once history arrives');
 assert.equal(port.scrollTop,beforeDragTop-40);
 event(port,'touchend',{touches:[]});
 handle.unmount();
 console.log('PASS hidden session preloads history on setVisible(true), queued refresh fires after in-flight load, unscrollable touchstart scrolls after history arrives');
}
// 대체 화면(TUI)은 셸 기록을 접고 위·아래 쓸기를 모두 TUI에 보고한다. 보고는 입력 ACK·커서·라이브 복귀와 분리하고, 늦은 기록 응답은 TUI 화면을 건드리지 않는다.
async function testShortCanvasScroll(){
 for(const fit of [false,true])for(const flags of [120,64|128])for(const gap of [1,16,304]){
  const {root,handle,socket}=await mount(2100+gap+flags+(fit?1000:0),{preferences:{fitToPhone:false}}),port=find(root,'terminal-scroll');let top=0;
  port.clientHeight=432+gap;port.scrollHeight=port.clientHeight;
  Object.defineProperty(port,'scrollTop',{get:()=>top,set:v=>{top=Math.max(0,Math.min(v,port.scrollHeight-port.clientHeight));}});
  socket.frame(0x2b,Uint8Array.of(0),T.v(flags));
  if(fit){const pending=handle.fitToPhone(true);socket.frame(0x2c,T.v(0));await pending;}
  const drag=(start,end)=>{event(port,'touchstart',{touches:[{clientX:150,clientY:start}]});const e=event(port,'touchmove',{touches:[{clientX:150,clientY:end}]});event(port,'touchend',{touches:[]});assert(e.defaultPrevented,'a short canvas must deliver the gesture to the TUI');};
  const base=inputs(socket).length;drag(100,160);drag(300,240);const sent=inputs(socket).slice(base).join('');
  if(flags===120)assert.match(sent,/^(\x1b\[<64;\d+;\d+M){4}(\x1b\[<65;\d+;\d+M){4}$/);
  else assert.equal(sent,'\x1b[A'.repeat(4)+'\x1b[B'.repeat(4));
  const wheelBase=inputs(socket).length;assert(event(port,'wheel',{deltaX:0,deltaY:-30,deltaMode:0}).defaultPrevented);
  if(flags===120)assert.match(inputs(socket).slice(wheelBase).join(''),/^(\x1b\[<64;\d+;\d+M){2}$/);
  else assert.equal(inputs(socket).slice(wheelBase).join(''),'\x1b[A'.repeat(2));
  assert.equal(top,0,'DOM cannot scroll into the gap below the canvas');handle.unmount();
 }
 console.log('PASS short canvases route both scroll directions to SGR/DEC 1007, fitted and original size, with clamped DOM scroll positions');
}
async function testTuiScrollRouting(){
 const {root,handle,socket}=await mount(2001),port=find(root,'terminal-scroll'),hist=find(root,'terminal-history'),grid=find(root,'terminal-grid'),controls=find(root,'terminal-history-controls'),latest=find(root,'terminal-latest'),preview=find(root,'live-input-copy').children[1];let top=0;port.clientHeight=432;
 Object.defineProperty(grid,'offsetTop',{get:()=>hist.hidden?0:(controls.hidden?0:32)+hist.children.length*18});Object.defineProperty(port,'scrollHeight',{get:()=>grid.offsetTop+(grid.hidden?0:432)});Object.defineProperty(port,'scrollTop',{get:()=>top,set:v=>{top=Math.max(0,Math.min(v,port.scrollHeight-port.clientHeight));}});
 const requests=()=>socket.sent.filter(a=>a[4]===0x12),row=C.concat(T.v(1),T.text('x'),T.v(0),T.v(0),T.v(0),T.v(0),T.v(0)),reply=(total,pages,n)=>{const r=T.reader(requests().at(-1).slice(5));socket.frame(0x26,T.v(r.n()),T.v(total),T.v(pages),T.v(0),T.v(n),...Array(n).fill(row));};
 const touch=(type,x,y)=>event(port,type,{touches:x==null?[]:[{clientX:x,clientY:y}]}),drag=(from,to)=>{touch('touchstart',150,from);touch('touchmove',150,from+(to>from?10:-10));const e=touch('touchmove',150,to);touch('touchend');return e;},modes=f=>socket.frame(0x2b,Uint8Array.of(0),T.v(f)),since=n=>inputs(socket).slice(n).join('');
 handle.loadHistory();reply(5000,0,100);assert.equal(hist.children.length,100);assert.equal(top,1832);socket.screen('before alt');await flush();handle.loadHistory(false,true);
 modes(4|16|64|128);assert.equal(root.dataset.alt,'true');assert.equal(hist.hidden,true);assert.equal(controls.hidden,true);assert.equal(grid.hidden,false);assert.equal(top,0);assert.equal(latest.hidden,true);
 reply(120,0,120);assert.equal(hist.children.length,100,'a reply requested before ALT does not touch the TUI view');const n=requests().length;handle.loadHistory();assert.equal(requests().length,n,'automatic history loads stop in ALT');
 let base=inputs(socket).length,e=drag(100,160);assert(e.defaultPrevented);assert.match(since(base),/^(\x1b\[<64;\d+;\d+M){4}$/,'finger down scrolls the TUI up (first 10px counted)');
 base=inputs(socket).length;drag(300,240);assert.match(since(base),/^(\x1b\[<65;\d+;\d+M){4}$/);assert.equal(requests().length,n);assert.equal(latest.hidden,true);assert.equal(hist.children.length,100);
 await advance(10000);assert.equal(root.dataset.phase,'ready','scroll reports never wait for input confirmation');assert.equal(socket.readyState,1);assert.equal(preview.dataset.preview,'false');assert.equal(top,0);socket.autoAck=true;await handle.sendKey('enter');socket.autoAck=false;
 base=inputs(socket).length;e=event(port,'wheel',{deltaX:0,deltaY:-30,deltaMode:0});assert(e.defaultPrevented);assert.match(since(base),/^(\x1b\[<64;\d+;\d+M){2}$/);base=inputs(socket).length;event(port,'wheel',{deltaX:0,deltaY:1,deltaMode:1});assert.match(since(base),/^\x1b\[<65;\d+;\d+M$/,'reversing the wheel answers at once');base=inputs(socket).length;event(port,'wheel',{deltaX:0,deltaY:-1,deltaMode:2});assert.equal((since(base).match(/\x1b\[<64;/g)||[]).length,30);
 // Codex TUI mode: SGR mouse enabled, alternate screen enabled, DEC 1007 disabled (4|16|64 or 30|64).
 modes(30|64);base=inputs(socket).length;drag(100,160);drag(300,240);assert.match(since(base),/^(\x1b\[<64;\d+;\d+M){4}(\x1b\[<65;\d+;\d+M){4}$/,'Codex ALT_SCREEN + SGR mouse without DEC 1007 scrolls in both directions');
 modes(64|128);base=inputs(socket).length;drag(100,160);drag(300,240);assert.equal(since(base),'\x1b[A'.repeat(4)+'\x1b[B'.repeat(4),'DEC 1007 sends arrows');
 modes(1|64|128);base=inputs(socket).length;drag(100,130);assert.equal(since(base),'\x1bOA\x1bOA','application cursor arrows');
 modes(4|64|128);base=inputs(socket).length;drag(100,160);assert.equal(since(base),'','mouse without SGR invents no input');assert.equal(requests().length,n);
 modes(4|16|64|128);handle.toggleShift(true);base=inputs(socket).length;e=drag(100,160);assert.equal(since(base),'','sticky Shift bypasses the TUI');assert.equal(find(root,'shift-toggle').getAttribute('aria-pressed'),'false');drag(100,130);assert.match(since(base),/^(\x1b\[<64;\d+;\d+M){2}$/);
 // When ALT+Fit has a shrunk viewport (e.g. keyboard open) so canvas overflows (hi > lo), local canvas scroll works before reporting to TUI.
 const fitP=handle.fitToPhone(true);socket.frame(0x2c,T.v(0));await fitP;
 port.clientHeight=200;top=100;base=inputs(socket).length;drag(100,140);assert.equal(top,60,'ALT+Fit overflowing canvas scrolls locally first');assert.equal(since(base),'');
 const offP=handle.fitToPhone(false);socket.frame(0x2c,T.v(0));await offP;
 port.clientHeight=432;top=0;
 modes(4|16);assert.equal(root.dataset.alt,'false');assert.equal(hist.hidden,false);assert.equal(controls.hidden,false);assert.equal(top,1832,'leaving ALT follows live output again');
 base=inputs(socket).length;drag(100,160);assert.match(since(base),/^(\x1b\[<64;\d+;\d+M){4}$/,'inline mouse TUI owns a gesture that starts on live output');assert.equal(requests().length,n);
 // At the bottom, a short live canvas can share the viewport with history.
 // Ownership follows the finger/wheel position, not just the viewport offset.
 grid.getBoundingClientRect=()=>({top:250,left:0});base=inputs(socket).length;
 e=drag(100,160);assert.equal(e.defaultPrevented,false);assert.equal(since(base),'','visible history keeps a native drag even at the live scroll offset');
 await advance(201);e=event(port,'wheel',{deltaX:0,deltaY:-30,clientX:150,clientY:100});assert.equal(e.defaultPrevented,false);assert.equal(since(base),'','wheel over visible history stays local');
 await advance(201);e=event(port,'wheel',{deltaX:0,deltaY:-30,clientX:150,clientY:300});assert(e.defaultPrevented);assert.match(since(base),/^(\x1b\[<64;\d+;\d+M){2}$/);
 delete grid.getBoundingClientRect;
 port.scrollTop=500;event(port,'scroll');base=inputs(socket).length;e=drag(100,160);assert.equal(e.defaultPrevented,false);assert.equal(since(base),'','a gesture started in shell history stays native');
 modes(4|16|64|128);const m=requests().length;handle.loadHistory(true);assert.equal(requests().length,m+1,'explicit reveal is still allowed in ALT');reply(100,0,100);assert.equal(hist.hidden,false);handle.unmount();assert.equal(root.dataset.alt,undefined);
 console.log('PASS ALT folds shell history, both directions reach the TUI (SGR, Codex 30|64, 1007 arrows, SS3), report path skips ACK/cursor, wheel deltaMode, Shift bypass, late replies ignored, inline live gestures');
}
// 손가락 스크롤 물리: 첫 이동 반영, 방향 반전 즉시 반응, 지수 감속 관성과 중단 조건, 넘침 있을 때만 가로 잠금, 터치 중 글자 층 보류.
async function testShortCanvasScroll(){
 // Fit rounds rows down, so even a fraction of a cell leaves the canvas shorter
 // than its viewport. Real scrollTop cannot enter the negative logical range.
 for(const fit of [false,true])for(const flags of [20,84,192,193])for(const extra of [1,8,320]){
  const {root,handle,socket}=await mount(2100+flags+extra,{preferences:{fitToPhone:false}}),port=find(root,'terminal-scroll');let top=0;
  port.clientHeight=432+extra;port.scrollHeight=port.clientHeight;Object.defineProperty(port,'scrollTop',{get:()=>top,set:v=>{top=Math.max(0,Math.min(v,port.scrollHeight-port.clientHeight));}});
  if(fit){const pending=handle.fitToPhone(true);socket.frame(0x2c,T.v(0));await pending;}
  if(!(flags&64)){handle.loadHistory();const hr=T.reader(socket.sent.filter(a=>a[4]===0x12).at(-1).slice(5));socket.frame(0x26,T.v(hr.n()),T.v(0),T.v(0),T.v(0),T.v(0));}
  socket.frame(0x2b,Uint8Array.of(0),T.v(flags));const n=inputs(socket).length;
  const touch=(type,y)=>event(port,type,{touches:y==null?[]:[{clientX:150,clientY:y}]});
  touch('touchstart',100);touch('touchmove',130);touch('touchend');touch('touchstart',150);touch('touchmove',120);touch('touchend');
  const bytes=inputs(socket).slice(n).join('');
  if(flags&16)assert.match(bytes,/^(\x1b\[<64;\d+;\d+M){2}(\x1b\[<65;\d+;\d+M){2}$/);
  else assert.equal(bytes,(flags&1?'\x1bOA':'\x1b[A').repeat(2)+(flags&1?'\x1bOB':'\x1b[B').repeat(2));
  assert.equal(top,0,'unscrollable canvas reports remotely without inventing negative scrollTop');handle.unmount();
 }
 console.log('PASS short canvas (1/8/320px gap), Fit on/off, inline/ALT SGR and normal/application 1007 arrows scroll both directions');
 // A TUI gesture scrolls the visible canvas locally before reporting only the
 // remaining distance. Its first tiny move must already reserve the gesture.
 for(const fit of [false,true]){
  const {root,handle,socket}=await mount(2600+Number(fit),{preferences:{fitToPhone:false}}),port=find(root,'terminal-scroll');let top=232;
  port.clientHeight=200;port.scrollHeight=432;Object.defineProperty(port,'scrollTop',{get:()=>top,set:v=>{top=Math.max(0,Math.min(v,232));}});
  if(fit){const pending=handle.fitToPhone(true);socket.frame(0x2c,T.v(0));await pending;}
  socket.frame(0x2b,Uint8Array.of(0),T.v(84));top=232;const n=inputs(socket).length;
  const touch=(type,y)=>event(port,type,{touches:y==null?[]:[{clientX:150,clientY:y}]});
  touch('touchstart',100);assert(touch('touchmove',102).defaultPrevented,'reserve TUI before the 6px axis threshold');assert(touch('touchmove',110).defaultPrevented);assert.equal(top,222);assert.equal(inputs(socket).length,n);
  assert(touch('touchmove',420).defaultPrevented);assert.equal(top,0);assert.match(inputs(socket).slice(n).join(''),/^(\x1b\[<64;\d+;\d+M){6}$/,'232px local + 88px remote keeps the boundary remainder');
  touch('touchmove',400);assert.equal(top,20,'reversing immediately scrolls the canvas locally');touch('touchcancel');const before=inputs(socket).length;await advance(200);assert.equal(inputs(socket).length,before,'cancelled gestures never fling');handle.unmount();
 }
 console.log('PASS routed touch reserves first tiny move, scrolls canvas then reports boundary remainder, reverses locally and cancels without momentum');
}
async function testScrollPhysics(){
 const {root,handle,socket}=await mount(2002),port=find(root,'terminal-scroll'),layer=find(root,'terminal-text');port.clientHeight=432;port.scrollLeft=0;await advance(16);
 const touch=(type,x,y)=>event(port,type,{touches:x==null?[]:[{clientX:x,clientY:y}]}),up=()=>(inputs(socket).join('').match(/\x1b\[<64;/g)||[]).length,down=()=>(inputs(socket).join('').match(/\x1b\[<65;/g)||[]).length;
 socket.frame(0x2b,Uint8Array.of(0),T.v(4|16|64|128));
 touch('touchstart',100,100);touch('touchmove',100,130);assert.equal(up(),2,'the move that picks the axis keeps its distance');touch('touchmove',100,150);assert.equal(up(),3);touch('touchmove',100,135);assert.equal(down(),1,'15px back reverses at once (no carried remainder)');touch('touchend');await advance(100);assert.equal(up(),3);assert.equal(down(),1);
 const fling=async()=>{touch('touchstart',100,100);await advance(16);touch('touchmove',100,130);await advance(16);touch('touchmove',100,160);touch('touchend');};
 await fling();let count=up(),frames=[];for(let i=0;i<20;i++){await advance(16);frames.push(up()-count);count=up();}
 assert(frames[0]>0&&frames.every(f=>f<=8),'momentum continues after release, at most 8 detents a frame');assert(frames.slice(0,5).reduce((a,b)=>a+b)>frames.slice(15).reduce((a,b)=>a+b),'momentum decays');
 await advance(2000);count=up();await advance(500);assert.equal(up(),count,'momentum stops');
 await fling();await advance(32);touch('touchstart',100,100);count=up();await advance(500);assert.equal(up(),count,'a new touch stops momentum');touch('touchend');
 touch('touchstart',100,100);await advance(16);touch('touchmove',100,160);await advance(16);touch('touchmove',100,145);const revUp=up(),revDown=down();touch('touchend');await advance(32);assert.equal(up(),revUp,'reversal before release never flings in the old direction');assert(down()>=revDown);await advance(2000);
 await fling();await advance(32);socket.frame(0x2b,Uint8Array.of(0),T.v(4|16));count=up();await advance(500);assert.equal(up(),count,'a mode change stops momentum');
 await fling();const hide=handle.setVisible(false);socket.frame(0x2c,T.v(0));await hide;count=up();await advance(500);assert.equal(up(),count,'hiding stops momentum');await handle.setVisible(true);
 socket.frame(0x2b,Uint8Array.of(0),T.v(0));port.scrollWidth=port.clientWidth;let e;touch('touchstart',200,300);e=touch('touchmove',188,292);touch('touchmove',180,200);assert.equal(e.defaultPrevented,false);assert.equal(port.scrollLeft,0,'no horizontal overflow keeps a diagonal swipe vertical');touch('touchend');
 port.scrollWidth=1000;touch('touchstart',200,300);touch('touchmove',190,292);touch('touchmove',150,280);assert.equal(port.scrollLeft,0,'10px against 8px is still vertical');touch('touchend');
 touch('touchstart',300,200);await advance(16);e=touch('touchmove',270,201);assert(e.defaultPrevented);await advance(16);touch('touchmove',240,202);assert.equal(port.scrollLeft,60);touch('touchend');await advance(16);assert(port.scrollLeft>60,'horizontal pan glides after release');await advance(2000);const left=port.scrollLeft;await advance(500);assert.equal(port.scrollLeft,left);
 touch('touchstart',100,100);socket.screen('during touch');await advance(16);assert.doesNotMatch(layer.children[0].textContent,/during touch/,'text rows wait while a finger is down');touch('touchend');assert.match(layer.children[0].textContent,/^during touch/);handle.unmount();
 console.log('PASS touch keeps its first distance, reverses without a deadzone, exponential momentum stops on touch/mode/hide, axis lock needs overflow, text layer waits for the finger');
}
// 새로고침이 같은 기록을 돌려주면 DOM을 건드리지 않고, 새 행만 덧붙이며, 1000행을 넘으면 맨 앞을 잘라 낸다. 창 모드에서 바닥까지 내리면 라이브로 돌아간다.
async function testHistoryRefreshMerge(){
 const setup=async id=>{const {root,handle,socket}=await mount(id),port=find(root,'terminal-scroll'),hist=find(root,'terminal-history');port.clientHeight=400;
  const requests=()=>socket.sent.filter(a=>a[4]===0x12),last=()=>{const r=T.reader(requests().at(-1).slice(5));return {id:r.n(),source:r.n(),skip:r.n(),count:r.n()};};
  const row=t=>C.concat(T.v([...t].length),...[...t].map(ch=>C.concat(T.text(ch),T.v(0),T.v(0),T.v(0),T.v(0),T.v(0))));
  return {root,handle,socket,port,hist,requests,last,reply:(total,pages,skip,texts)=>socket.frame(0x26,T.v(last().id),T.v(total),T.v(pages),T.v(skip),T.v(texts.length),...texts.map(row))};};
 const names=(from,n,p='r')=>Array.from({length:n},(_,i)=>p+(from+i)),same=(nodes,hist,offset=0)=>nodes.every((c,i)=>hist.children[i+offset]===c);
 let t=await setup(2003);t.handle.loadHistory();t.reply(100,0,0,names(0,100));let nodes=[...t.hist.children];
 t.handle.loadHistory(false,true);assert.equal(t.last().count,300);t.reply(100,0,0,names(0,100));assert.equal(t.hist.children.length,100);assert(same(nodes,t.hist),'an identical refresh keeps every row node');
 t.handle.loadHistory(false,true);t.reply(105,0,0,[...names(0,100),...names(0,5,'n')]);assert.equal(t.hist.children.length,105);assert(same(nodes,t.hist),'new output only appends');assert.equal(t.hist.children[104].textContent,'n4\n');t.handle.unmount();
 t=await setup(2007);t.handle.loadHistory();t.reply(100,0,0,Array(100).fill('same'));nodes=[...t.hist.children];t.handle.loadHistory(false,true);t.reply(105,0,0,Array(105).fill('same'));assert.equal(t.hist.children.length,105);assert(same(nodes,t.hist),'repeated-row refresh still appends at the tail');t.handle.unmount();
 t=await setup(2004);t.handle.loadHistory();t.reply(1000,0,0,names(0,1000));nodes=[...t.hist.children];t.handle.loadHistory(false,true);assert.equal(t.last().count,1000);t.reply(1005,0,0,[...names(5,995),...names(0,5,'n')]);
 assert.equal(t.hist.children.length,1000);assert(same(nodes.slice(5),t.hist),'the bound drops only the oldest rows');assert.equal(t.hist.children[999].textContent,'n4\n');assert.equal(find(t.root,'terminal-grid').hidden,false);t.handle.unmount();
 t=await setup(2005);t.handle.loadHistory();t.reply(5000,0,0,names(0,600));nodes=[...t.hist.children];t.handle.loadHistory(false,true);assert.equal(t.last().count,600);t.reply(5005,0,0,[...names(5,595),...names(0,5,'n')]);
 assert.equal(t.hist.children.length,605);assert(same(nodes,t.hist));t.handle.loadHistory();assert.deepEqual([t.last().source,t.last().skip],[0,605],'older paging continues after the kept rows');t.handle.unmount();
 t=await setup(2006);const grid=find(t.root,'terminal-grid');t.port.scrollHeight=20000;t.handle.loadHistory();t.reply(5000,1,0,names(0,600));t.handle.loadHistory();t.reply(5000,1,600,names(600,600));assert.equal(grid.hidden,true);
 t.port.scrollTop=19000;event(t.port,'scroll');assert.equal(grid.hidden,true);t.port.scrollTop=19590;event(t.port,'scroll');assert.equal(grid.hidden,false,'scrolling to the bottom of a history window returns to live');assert.deepEqual([t.last().source,t.last().skip],[0,0]);assert.equal(find(t.root,'terminal-latest').hidden,true);t.handle.unmount();
 console.log('PASS history refresh keeps identical rows, appends new output, trims the oldest past 1000, keeps paging position, window bottom returns to live');
}
async function testLivePreviewAndHeldIme(){
 // P0-1: Reserved input preview keeps terminal geometry and text through screen/ACK changes.
 let statuses=[];const {root,handle,socket}=await mount(1960,{preferences:{inputMode:'direct'},onStatus:s=>statuses.push(s)});
 const dock=find(root,'command-dock'),preview=find(root,'live-input-copy').children[1],capture=find(root,'live-capture');
 assert.equal(dock.children[0],find(root,'terminal-question'));assert.equal(dock.children[0].hidden,true);assert.equal(dock.children[1],find(root,'key-menu'));assert.equal(dock.children[2],find(root,'dock-slot'));assert.equal(dock.children[3],find(root,'accessory-row'));assert.equal(dock.children.length,5);
 assert.equal(preview.getAttribute('aria-live'),'polite');assert.equal(preview.dataset.preview,'false');
 handle.focus();capture.value='hello';event(capture,'input');
 assert.equal(preview.dataset.preview,'true');assert.equal(preview.textContent,'hello');
 socket.screen('echo hello');await flush();assert.equal(preview.dataset.preview,'true');assert.equal(preview.textContent,'hello');assert.equal(dock.children.length,5);
 const longText='0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJ';
 capture.value='hello'+longText;event(capture,'input');
 assert.equal(preview.dataset.preview,'true');assert.equal(preview.textContent,'hello'+longText);
 const r1=T.reader(socket.sent.at(-2).slice(5)),id1=r1.n(),r2=T.reader(socket.sent.at(-1).slice(5)),id2=r2.n();
 socket.frame(0x27,T.v(id1),T.v(0));assert.equal(preview.dataset.preview,'true');
 socket.frame(0x27,T.v(id2),T.v(0));assert.equal(preview.dataset.preview,'true');assert.equal(preview.textContent,'hello'+longText);
 // P1-1: Repeated ready status with identical phase/message skips DOM write and onStatus callback.
 const statusCount=statuses.length;socket.screen('same size');await flush();assert.equal(statuses.length,statusCount);
 // Native IME owns its entire preedit, including pauses and jamo Backspace.
 socket.autoAck=true;handle.sendKey('escape');await flush();const base=inputs(socket).length,preedit=find(root,'terminal-preedit');
 event(capture,'compositionstart');
 for(const text of ['ㅎ','하','한','한ㄱ','한글']){capture.value=text;event(capture,'input',{isComposing:true,inputType:'insertCompositionText'});assert.equal(preview.textContent,text);assert.equal(preedit.hidden,false);assert.equal(preedit.textContent,text);}
 await advance(1500);assert.deepEqual(inputs(socket).slice(base),[],'a pause never commits native IME');
 assert.equal(event(capture,'beforeinput',{inputType:'deleteContentBackward',isComposing:true}).defaultPrevented,false);
 assert.equal(event(capture,'keydown',{key:'Backspace',isComposing:true}).defaultPrevented,false);
 assert.equal(capture.value,'한글','the browser owns deletion');
 for(const text of ['한그','한ㄱ','한']){capture.value=text;event(capture,'input',{isComposing:true});assert.equal(preedit.textContent,text);}
 event(capture,'compositionend',{data:'unreliable'});await advance(0);assert.deepEqual(inputs(socket).slice(base),['한']);assert.equal(preedit.hidden,true);
 // The Enter accepting IME must not insert a newline or submit a command.
 await handle.sendKey('escape');handle.focus();const accepting=inputs(socket).length;event(capture,'compositionstart');capture.value='한';event(capture,'input',{isComposing:true});event(capture,'compositionend',{data:'한'});assert.equal(api.updateBusy('1960'),true);assert.equal(event(capture,'keydown',{key:'Enter',keyCode:13}).defaultPrevented,true);assert.equal(event(capture,'beforeinput',{inputType:'insertLineBreak'}).defaultPrevented,true);await advance(0);assert.deepEqual(inputs(socket).slice(accepting),['한']);assert.equal(find(root,'paste-review'),undefined);
 // Back-to-back commits cannot cancel the previous zero-delay finalization.
 event(capture,'compositionstart');capture.value='한가';event(capture,'input',{isComposing:true});event(capture,'compositionend',{data:'가'});
 event(capture,'compositionstart');capture.value='한가나';event(capture,'input',{isComposing:true});event(capture,'compositionend',{data:'나'});await advance(0);
 assert.deepEqual(inputs(socket).slice(accepting),['한','가','나']);
 // A late DOM edit after compositionend wins over stale event.data.
 event(capture,'compositionstart');capture.value='한가나ㅎ';event(capture,'input',{isComposing:true});event(capture,'compositionend',{data:'ㅎ'});capture.value='한가나한';event(capture,'input',{inputType:'insertFromComposition'});await advance(0);
 assert.deepEqual(inputs(socket).slice(-1),['한']);
 // Toolbar controls ask the native IME to finish, then send text before Enter.
 event(capture,'compositionstart');capture.value='한가나한마';event(capture,'input',{isComposing:true});const enter=handle.sendKey('enter');
 assert.equal(inputs(socket).at(-1),'한');event(capture,'compositionend',{data:'마'});await advance(0);await enter;
 assert.deepEqual(inputs(socket).slice(-2),['마','\r']);assert.equal(preedit.hidden,true);
 // Native final input arriving after that explicit control is never replayed.
 capture.value='한가나한마';event(capture,'input',{inputType:'insertFromComposition'});await flush();assert.equal(inputs(socket).at(-1),'\r');assert.equal(capture.value,'');
 handle.focus();const fallback=inputs(socket).length;
 for(const value of ['ㅎ','하','한']){capture.value=value;event(capture,'input',{inputType:'insertText'});}
 await advance(1500);assert.equal(inputs(socket).length,fallback);assert.equal(preedit.textContent,'한');
 // Resyllabification and compound final consonants only send stable prefixes.
 for(const value of ['하나','하나 ','하나 값','하나 갑사']){capture.value=value;event(capture,'input',{inputType:'insertText'});}
 assert.deepEqual(inputs(socket).slice(fallback),['하','나 ','갑']);assert.equal(preedit.textContent,'사');
 await handle.sendKey('enter');assert.deepEqual(inputs(socket).slice(-2),['사','\r']);
 // A ten-key vowel dot can resegment the preceding final consonant too.
 handle.focus();const dots=inputs(socket).length;for(const value of ['감','감ㆍ','가머','가머 ']){capture.value=value;event(capture,'input');}assert.deepEqual(inputs(socket).slice(dots),['가','머 ']);await handle.sendKey('enter');
 // Decomposed jamo are held together, never split by Unicode codepoint.
 handle.focus();const decomposed=inputs(socket).length;capture.value='한';event(capture,'input');await advance(1500);assert.equal(inputs(socket).length,decomposed);assert.equal(preedit.textContent,'한');
 capture.value+=' ';event(capture,'input');await flush();assert.equal(inputs(socket).at(-1),'한 ');
 // Cancellation and switching panes discard local preedit without sending it.
 await handle.sendKey('escape');handle.focus();const cancelled=inputs(socket).length;event(capture,'compositionstart');capture.value='취소';event(capture,'input',{isComposing:true});capture.value='';event(capture,'compositionend',{data:''});await advance(0);assert.equal(inputs(socket).length,cancelled);assert.equal(preedit.hidden,true);
 // Quick insertion/paste waits for native preedit instead of clearing it.
 await handle.sendKey('escape');handle.focus();const quick=inputs(socket).length;event(capture,'compositionstart');capture.value='한';event(capture,'input',{isComposing:true});assert.equal(handle.insertText('/help'),true);assert.equal(capture.value,'한');assert.equal(inputs(socket).length,quick);event(capture,'compositionend',{data:'한'});await advance(0);assert.deepEqual(inputs(socket).slice(quick),['한','/help']);capture.value='한';event(capture,'input',{inputType:'insertFromComposition'});assert.deepEqual(inputs(socket).slice(quick),['한','/help']);handle.focus();
 // Native final events may fire synchronously from blur while switching panes.
 await handle.sendKey('escape');handle.focus();event(capture,'compositionstart');capture.value='한';event(capture,'input',{isComposing:true});const blur=capture.blur.bind(capture);capture.blur=()=>{blur();event(capture,'compositionend',{data:'한'});event(capture,'input',{inputType:'insertFromComposition'});};const switching=inputs(socket).length;handle.setInputActive(false);assert.equal(find(root,'command-input').value,'한');assert.equal(inputs(socket).length,switching);assert.doesNotMatch(find(root,'terminal-status').textContent,/Resume terminal input/);capture.blur=blur;handle.setInputActive(true);handle.setInputMode('direct');handle.focus();find(root,'command-input').value='';event(find(root,'command-input'),'input');
 // End-pending quick insertion must not synchronously refocus and replay a late commit.
 await handle.sendKey('escape');handle.focus();const endingQuick=inputs(socket).length;event(capture,'compositionstart');capture.value='한';event(capture,'input',{isComposing:true});event(capture,'compositionend',{data:'한'});handle.insertText('/help');capture.value='한';event(capture,'input',{inputType:'insertFromComposition'});await handle.sendKey('enter');assert.deepEqual(inputs(socket).slice(endingQuick),['한','/help','\r']);
 // An explicit key during end-finalization also blurs before disarming.
 await handle.sendKey('escape');handle.focus();event(capture,'compositionstart');capture.value='한';event(capture,'input',{isComposing:true});event(capture,'compositionend',{data:'한'});let endingBlurred=false;const originalBlur=capture.blur.bind(capture);capture.blur=()=>{endingBlurred=true;originalBlur();};await handle.sendKey('tab');assert.equal(endingBlurred,true);capture.blur=originalBlur;handle.focus();const afterEnding=inputs(socket).length;capture.value='x';event(capture,'input');await flush();assert.deepEqual(inputs(socket).slice(afterEnding),['x']);
 // A missing native end cannot leave composition stuck after focusing again.
 await handle.sendKey('escape');handle.focus();event(capture,'compositionstart');capture.value='한';event(capture,'input',{isComposing:true});const interrupted=handle.sendKey('tab'),rejected=assert.rejects(interrupted,/Input target changed/);handle.focus();await rejected;const resumed=inputs(socket).length;capture.value='x';event(capture,'input');await flush();assert.deepEqual(inputs(socket).slice(resumed),['x']);await handle.sendKey('escape');handle.focus();
 // Switching the active pane preserves eventless preedit as an unsent draft.
 capture.value='남겨';event(capture,'input');handle.setInputActive(false);assert.equal(find(root,'command-input').value,'겨');assert.equal(preedit.hidden,true);handle.setInputActive(true);assert.equal(handle.getInputMode(),'direct','temporary draft recovery never changes the chosen input mode');handle.setInputMode('direct');handle.focus();
 // invalidateInput() clears the reserved preview immediately.
 handle.focus();event(capture,'compositionstart');capture.value='가';event(capture,'input',{isComposing:true});
 assert.equal(preview.dataset.preview,'true');handle.setInputMode('buffered');assert.equal(preview.dataset.preview,'false');assert.equal(preview.textContent,'Tap to show keyboard');
 handle.unmount();
 // P1-1: Direct typing before ready does not permanently block contextBlocked.
 const unreadyRoot=new Element('div'),unreadyHandle=context.mountFixture(unreadyRoot,1961,{preferences:{inputMode:'direct'}});await flush();
 const unreadySocket=context.sockets.at(-1),unreadyCapture=find(unreadyRoot,'live-capture'),unreadyRecover=unreadyRoot.children[0].children.find(e=>e.textContent==='Resume input');
 unreadyHandle.focus();unreadyCapture.value='early';event(unreadyCapture,'input');await flush();
 assert.equal(unreadyCapture.value,'');assert.equal(unreadyRecover.hidden,true);assert.match(find(unreadyRoot,'terminal-status').textContent,/Wait for the live terminal/);
 unreadySocket.handshake();unreadySocket.screen();unreadySocket.autoAck=true;await flush();
 unreadyHandle.focus();unreadyCapture.value='ready-now';event(unreadyCapture,'input');await flush();
 assert.deepEqual(inputs(unreadySocket),['ready-now']);unreadyHandle.unmount();
 // P1-2 & P1-5: Canvas style-split run batching + non-default bg fillRect, and 2-finger pinch zoom midpoint scroll preservation.
 const {root:r3,handle:h3,socket:s3}=await mount(1962),c3=find(r3,'terminal-grid'),p3=find(r3,'terminal-scroll');await advance(16);
 const cell=(ch,fg=0,bg=0,flags=0)=>C.concat(T.text(ch),T.v(0),fg?C.concat(T.v(1),Uint8Array.of(fg)):T.v(0),bg?C.concat(T.v(1),Uint8Array.of(bg)):T.v(0),T.v(0),T.v(flags));
 c3.calls.texts=[];const rects0=c3.calls.fillRect;
 s3.frame(0x21,T.v(2),T.v(2),T.v(1),T.v(1),C.concat(T.v(2),T.v(0),T.v(5),cell('a'),cell('b'),cell('c',1),cell('d',1),cell('e',0,2)));
 await advance(16);assert.deepEqual(c3.calls.texts,['ab','cd','e']);assert.equal(c3.calls.fillRect-rects0,2,'1 dirty row clear + 1 non-default bg cell fillRect');c3.calls.texts=null;
 p3.scrollLeft=100;p3.scrollTop=200;
 event(p3,'touchstart',{touches:[{clientX:100,clientY:150},{clientX:200,clientY:250}]});
 event(p3,'touchmove',{touches:[{clientX:50,clientY:100},{clientX:250,clientY:300}]});
 event(p3,'touchend',{touches:[]});
 assert.equal(p3.scrollLeft,350);assert.equal(p3.scrollTop,600);h3.unmount();
 console.log('PASS native/eventless Hangul: pause, jamo deletion, boundaries, resyllabification, final DOM, controls/no replay, cancellation, preedit; unready contextBlocked guard, canvas style runs, pinch midpoint');
}
async function testTextLayer(){
 // 캔버스 위 투명 글자 층: 셀 폭 정렬, 바뀐 행 반영, 선택 중에는 고정했다가 선택이 풀리면 반영.
 const {root,socket,handle}=await mount(1951);await advance(16);const layer=find(root,'terminal-text'),canvas=find(root,'terminal-grid');
 assert.equal(layer.getAttribute('aria-hidden'),'true');assert.equal(layer.children.length,24);assert.match(layer.children[0].textContent,/^Krill · live terminal/);
 assert.equal(layer.style.width,canvas.style.width);assert.equal(layer.style.marginTop,`-${canvas.style.height}`);assert.equal(layer.style.fontSize,find(root,'terminal-history').style.fontSize);
 const row=layer.children[0];socket.screen('first edit');await advance(16);assert.equal(layer.children[0],row,'burst updates debounce hidden textLayer DOM mutations for 180ms');await advance(180);assert.match(layer.children[0].textContent,/^first edit/);assert.notEqual(layer.children[0],row);assert.equal(layer.children.length,24);
 socket.screen('flush on tap');await advance(16);event(find(root,'terminal-scroll'),'pointerdown',{pointerType:'touch',button:0});assert.match(layer.children[0].textContent,/^flush on tap/,'pointerdown flushes pending textLayer immediately');
 let selected=true;context.getSelection=()=>({isCollapsed:!selected,rangeCount:1,getRangeAt:()=>({intersectsNode:node=>node===layer})});
 socket.screen('while selecting');await advance(200);assert.match(layer.children[0].textContent,/^flush on tap/,'selected rows stay put');
 selected=false;context.document.dispatchEvent(new Event('selectionchange'));assert.match(layer.children[0].textContent,/^while selecting/,'released selection catches up');
 delete context.getSelection;handle.unmount();console.log('PASS canvas text layer aligns with cells, patches dirty rows, holds while selected');
}
async function testHistoryPrefetch(){
 const {root,handle,socket}=await mount(1300),port=find(root,'terminal-scroll');port.clientHeight=400;port.scrollHeight=20000;port.scrollTop=19600;event(port,'scroll');
 const requests=()=>socket.sent.filter(a=>a[4]===0x12),row=C.concat(T.v(1),T.text('x'),T.v(0),T.v(0),T.v(0),T.v(0),T.v(0));
 const reply=skip=>{const r=T.reader(requests().at(-1).slice(5));socket.frame(0x26,T.v(r.n()),T.v(5000),T.v(1),T.v(skip),T.v(300),...Array(300).fill(row));};
 handle.loadHistory();reply(0);const first=find(root,'terminal-history').children[0];await advance(0);assert.equal(requests().length,2);reply(300);assert.equal(find(root,'terminal-history').children[300],first);await advance(0);assert.equal(requests().length,3);reply(600);await advance(0);assert.equal(requests().length,3);assert.equal(find(root,'terminal-history').children.length,900);
 port.scrollTop=1000;event(port,'scroll');assert.equal(requests().length,4);assert(port.scrollTop>0);reply(900);assert.equal(find(root,'terminal-history').children.length,1000);assert.equal(find(root,'terminal-history').children[900],first);handle.unmount();await advance(0);assert.equal(requests().length,4);
 const hidden=await mount(1301,{visible:false});find(hidden.root,'terminal-scroll').clientHeight=400;hidden.handle.loadHistory();let r=T.reader(hidden.socket.sent.at(-1).slice(5));hidden.socket.frame(0x26,T.v(r.n()),T.v(5000),T.v(1),T.v(0),T.v(300),...Array(300).fill(row));await advance(0);assert.equal(hidden.socket.sent.filter(a=>a[4]===0x12).length,1);hidden.handle.unmount();
 const partial=await mount(1302),pp=find(partial.root,'terminal-scroll');pp.clientHeight=400;pp.scrollHeight=20000;partial.handle.loadHistory();
 const pr=()=>partial.socket.sent.filter(a=>a[4]===0x12).at(-1),respond=(total,skip,n)=>{const r=T.reader(pr().slice(5));partial.socket.frame(0x26,T.v(r.n()),T.v(total),T.v(1),T.v(skip),T.v(n),...Array(n).fill(row));};respond(160,0,160);await advance(0);respond(5000,0,300);await advance(0);respond(5000,300,300);await advance(0);r=T.reader(pr().slice(5));r.n();r.n();r.n();r.n();assert.equal(r.n(),140);respond(5000,600,140);await advance(0);assert.equal(find(partial.root,'terminal-history').children.length,900);assert.equal(find(partial.root,'terminal-grid').hidden,false);partial.handle.unmount();
 console.log('PASS 900 rows warm before scrolling, 3-viewport lookahead, existing DOM retained, 1000-row bound, hidden/unmounted terminals stop warming');
}
// 새 세션처럼 빈 기록을 자동으로 처음 불러올 때는 기록 줄이 잠깐 보였다 사라지며 터미널을 밀지 않는다. 행이 온 뒤에는 보인다.
async function testEmptyHistoryHidden(){
 const {root,handle,socket}=await mount(1500),controls=find(root,'terminal-history-controls'),requests=()=>socket.sent.filter(a=>a[4]===0x12),row=C.concat(T.v(1),T.text('x'),T.v(0),T.v(0),T.v(0),T.v(0),T.v(0)),reply=(total,pages,n)=>{const r=T.reader(requests().at(-1).slice(5));socket.frame(0x26,T.v(r.n()),T.v(total),T.v(pages),T.v(0),T.v(n),...Array(n).fill(row));};
 handle.loadHistory();assert.equal(requests().length,1);assert.equal(controls.hidden,true);reply(0,0,0);assert.equal(controls.hidden,true);
 socket.screen('out 0');await flush();handle.loadHistory();assert.equal(controls.hidden,true);reply(5,1,5);assert.equal(controls.hidden,false);socket.screen('out 1');await flush();handle.loadHistory(true);assert.equal(controls.hidden,false);handle.unmount();
 console.log('PASS empty automatic history load never shows the history row; loaded rows do');
}
// 레이아웃을 흉내 낸 스크롤 포트(scrollTop 고정 범위, 히스토리 행 18px + 캔버스 400px)로 손가락 스크롤 위치 보존을 확인한다.
async function testScrollAnchor(){
 const {root,handle,socket}=await mount(1400),port=find(root,'terminal-scroll'),hist=find(root,'terminal-history'),grid=find(root,'terminal-grid'),controls=find(root,'terminal-history-controls'),latest=find(root,'terminal-latest');let top=0;port.clientHeight=400;
 Object.defineProperty(grid,'offsetTop',{get:()=>(controls.hidden?0:32)+hist.children.length*18});Object.defineProperty(port,'scrollHeight',{get:()=>grid.offsetTop+(grid.hidden?0:400)});Object.defineProperty(port,'scrollTop',{get:()=>top,set:v=>{top=Math.max(0,Math.min(v,port.scrollHeight-port.clientHeight));}});
 const requests=()=>socket.sent.filter(a=>a[4]===0x12),row=C.concat(T.v(1),T.text('x'),T.v(0),T.v(0),T.v(0),T.v(0),T.v(0)),reply=(total,pages,n)=>{const r=T.reader(requests().at(-1).slice(5));socket.frame(0x26,T.v(r.n()),T.v(total),T.v(pages),T.v(0),T.v(n),...Array(n).fill(row));};
 const gap=()=>port.scrollHeight-top-port.clientHeight,drag=dy=>{port.scrollTop-=dy;event(port,'scroll');};
 handle.loadHistory();reply(100,0,100);assert.equal(gap(),0);
 // 바닥에서 위로 10px 끌면 새로고침 요청이 나가고, 응답이 와도(그 사이 출력 20행이 스크롤백으로 넘어감) 바닥으로 끌려가지 않는다.
 socket.screen('out 0');await flush();event(port,'touchstart',{touches:[{clientX:150,clientY:200}]});event(port,'touchmove',{touches:[{clientX:150,clientY:210}]});drag(10);
 const n=requests().length;reply(120,2,120);assert.equal(gap(),10);assert.equal(latest.hidden,false);event(port,'touchend',{touches:[]});
 for(let i=1;i<6;i++){socket.screen(`out ${i}`);await advance(16);}assert.equal(gap(),10);assert.equal(latest.hidden,false);assert.equal(requests().length,n);
 // 맨 위 근처까지 올리면 cold 페이지를 앞에 붙이고, 보던 줄(캔버스 기준 위치)은 그대로다.
 drag(top-100);assert.equal(requests().length,n+1);const rel=grid.offsetTop-top;reply(300,2,300);assert.equal(grid.offsetTop-top,rel);socket.screen('out 6');await advance(16);assert.equal(grid.offsetTop-top,rel);
 // 손으로 바닥까지 내리면 다시 따라가고 Latest 버튼이 숨는다.
 port.scrollTop=1e9;event(port,'scroll');assert.equal(latest.hidden,true);handle.unmount();
 console.log('PASS upward drag from live keeps position through hot refresh and new output; cold prepend keeps anchor; reaching bottom re-sticks');
}
async function testHistoryGestures(){
 const {root,handle,socket}=await mount(1201),port=find(root,'terminal-scroll');port.clientHeight=400;port.scrollHeight=400;
 const requests=()=>socket.sent.filter(a=>a[4]===0x12),last=()=>{const r=T.reader(requests().at(-1).slice(5));return {id:r.n(),source:r.n(),skip:r.n(),count:r.n()};};
 const cell=ch=>C.concat(T.text(ch),T.v(0),T.v(0),T.v(0),T.v(0),T.v(0)),row=ch=>C.concat(T.v(1),cell(ch));
 const reply=(total,pages,skip,rows)=>socket.frame(0x26,T.v(last().id),T.v(total),T.v(pages),T.v(skip),T.v(rows.length),...rows.map(row));
 handle.loadHistory();reply(0,0,0,[]);const n=requests().length;handle.loadHistory();assert.equal(requests().length,n);
 // Later output revives history even after the first hot/cold snapshot was empty.
 socket.screen('new output');await flush();event(port,'touchstart',{touches:[{clientX:150,clientY:200}]});event(port,'touchmove',{touches:[{clientX:150,clientY:220}]});assert.equal(requests().length,n+1);assert.equal(last().source,0);reply(1,0,0,['a']);assert.equal(find(root,'terminal-history').textContent,'a\n');assert.equal(find(root,'terminal-latest').hidden,false);event(port,'touchend',{touches:[]});
 // Already-loaded history still accepts pulling at the top, without requiring
 // a native scroll event (a fitted canvas can fill the viewport exactly).
 socket.screen('newer output');port.scrollHeight=800;port.scrollTop=400;event(port,'scroll');event(port,'touchstart',{touches:[{clientX:150,clientY:200}]});event(port,'touchmove',{touches:[{clientX:150,clientY:230}]});port.scrollTop=2000;reply(2,1,0,['b','c']);assert.equal(find(root,'terminal-history').textContent,'b\nc\n');event(port,'touchend',{touches:[]});
 handle.loadHistory(false,true);reply(0,1,0,[]);assert.equal(find(root,'terminal-history').textContent,'b\nc\n');assert.equal(last().source,1);reply(5000,1,0,Array(300).fill('d'));
 port.scrollTop=0;event(port,'touchstart',{touches:[{clientX:150,clientY:200}]});event(port,'touchmove',{touches:[{clientX:150,clientY:220}]});assert.equal(last().source,1);reply(5000,1,300,Array(300).fill('e'));event(port,'touchend',{touches:[]});
 for(let i=2;i<5;i++){handle.loadHistory();reply(5000,1,i*300,Array(300).fill(String(i)));}
 assert.equal(find(root,'terminal-history').textContent.split('\n').length,1001);assert.equal(find(root,'terminal-grid').hidden,true);assert.equal(find(root,'load-history').disabled,false);
 const before=requests().length;handle.loadHistory();assert.equal(requests().length,before+1);reply(5000,1,1500,Array(300).fill('z'));assert.equal(find(root,'terminal-history').textContent[0],'z');assert.equal(find(root,'terminal-history').textContent.split('\n').length,1001);
 event(find(root,'terminal-latest'),'click');assert.equal(find(root,'terminal-grid').hidden,false);assert.equal(last().source,0);reply(2,1,0,['b','c']);assert.equal(find(root,'terminal-latest').hidden,true);assert.equal(port.scrollTop,port.scrollHeight);handle.unmount();
 console.log('PASS empty history refreshes after output, upward gestures reload hot and cold, bounded 1000-row window keeps paging, Latest restores live canvas');
 context.innerWidth=390;const phone=await mount(1202,{preferences:{fitToPhone:false}});assert.equal(phone.handle.getInputMode(),'direct');let focused=0;find(phone.root,'live-capture').addEventListener('focus',()=>focused++);event(find(phone.root,'terminal-scroll'),'click');assert.equal(focused,0);phone.handle.setInputMode('buffered');phone.handle.unmount();const saved=await mount(1202,{preferences:{fitToPhone:false}});assert.equal(saved.handle.getInputMode(),'buffered');saved.handle.unmount();delete context.innerWidth;
 console.log('PASS phone defaults to live direct input, terminal taps keep the keyboard closed, saved buffered preference survives');
 const retry=await mount(1203),rp=find(retry.root,'terminal-scroll'),rs=retry.socket;rp.clientHeight=400;rp.scrollHeight=1000;rp.scrollTop=600;event(rp,'scroll');retry.handle.loadHistory();
 const historyRequests=()=>rs.sent.filter(a=>a[4]===0x12),answer=()=>{const r=T.reader(historyRequests().at(-1).slice(5));rs.frame(0x26,T.v(r.n()),T.v(1),T.v(1),T.v(0),T.v(1),row('a'));};answer();
 rs.screen('resize');event(rp,'wheel',{deltaX:0,deltaY:-20});rp.scrollTop=0;event(rp,'scroll');const count=historyRequests().length;answer();assert.equal(historyRequests().length,count+1);const next=T.reader(historyRequests().at(-1).slice(5));next.n();assert.equal(next.n(),1);retry.handle.unmount();
 console.log('PASS stale hot refresh at scrollTop zero continues into cold history without another native scroll event');

}
async function testPasteButton(){
 let clip='one\r\ntwo';context.navigator={clipboard:{readText:async()=>{if(clip instanceof Error)throw clip;return clip;}}};
 let {root,handle,socket}=await mount(704,{preferences:{inputMode:'direct'}});socket.autoAck=true;const paste=find(root,'paste-key');assert.equal(paste.parent,find(root,'key-menu'),'paste lives in the ⌘ menu');assert.equal(paste.getAttribute('aria-label'),'Paste');assert.equal(event(paste,'pointerdown').defaultPrevented,true);
 socket.frame(0x2b,Uint8Array.of(0),T.v(32));event(paste,'click');await flush();assert.deepEqual(inputs(socket),['\x1b[200~one\ntwo\x1b[201~']);
 socket.frame(0x2b,Uint8Array.of(0),T.v(0));clip='ls -la';event(paste,'click');await flush();assert.equal(inputs(socket).at(-1),'ls -la');
 // 권한 거부·API 없음(비보안 연결)은 빈 확인 칸을 열어 길게 눌러 붙여넣게 한다. 빈 칸 전송은 아무것도 보내지 않는다.
 clip=new Error('NotAllowedError');event(paste,'click');await flush();let review=root.children.at(-1).children.at(-1),editor=review.children[0].children[0];assert.equal(editor.tagName,'textarea');assert.equal(editor.value,'');const sent=inputs(socket).length;event(review,'submit');await flush();assert.equal(inputs(socket).length,sent);assert.notEqual(root.children.at(-1).children.at(-1),review);
 context.navigator={};event(paste,'click');await flush();review=root.children.at(-1).children.at(-1);editor=review.children[0].children[0];editor.value='typed';event(review,'submit');await flush();assert.equal(inputs(socket).at(-1),'typed');
 // 일반 입력은 보내지 않고 입력 칸 커서 자리에 넣는다.
 context.navigator={clipboard:{readText:async()=>'hi'}};handle.setInputMode('buffered');const command=find(root,'command-input');command.value='echo ';command.selectionStart=command.selectionEnd=5;const count=inputs(socket).length;event(paste,'click');await flush();assert.equal(command.value,'echo hi');assert.equal(command.selectionStart,7);assert.equal(inputs(socket).length,count);
 delete context.navigator;handle.unmount();
}
async function testFailurePaths(){
 let {root,handle,socket}=await mount(701,{preferences:{inputMode:'direct'},onPhoto:()=>{}});socket.autoAck=true;handle.focus();let capture=find(root,'live-capture');
 const hello=socket.sent.find(a=>a[4]===2),hr=T.reader(hello.slice(5));hr.n();hr.n();assert(hr.u()&8192n);
 const accessory=find(root,'accessory-row'),inputRow=find(root,'input-row');assert.equal(find(root,'photo-attach'),undefined,'Direct mode keeps photos in the ⌘ menu, off the key bar');assert.equal(accessory.hidden,undefined);assert.equal(inputRow.hidden,true);assert.equal(find(root,'show-keyboard').parent,find(root,'key-trail'));assert.equal(capture.parent,accessory,'Direct capture stays focusable outside the hidden input row');assert.equal(find(root,'show-keyboard').hidden,false);assert.equal(find(root,'buffered-command').hidden,true);let picked=0;find(root,'photo-picker').click=()=>picked++;event(find(root,'insert-photo'),'click');assert.equal(picked,1,'⌘ Insert photo opens its existing image picker without sending input');assert.equal(inputs(socket).length,0);assert.equal(find(root,'photo-picker').accept,'image/*');assert.equal(find(root,'file-picker').accept,'image/*');
 assert.equal(find(root,'photo-attach'),undefined);assert.equal(!find(root,'accessory-row').hidden,true);handle.setInputMode('buffered');assert.equal(find(root,'photo-attach').parent,find(root,'buffered-command'));assert.equal(find(root,'buffered-command').hidden,false);assert.equal(find(root,'show-keyboard').hidden,false);handle.setInputMode('direct');assert.equal(find(root,'photo-attach'),undefined);assert.equal(find(root,'show-keyboard').hidden,false);handle.focus();
 socket.frame(0x2b,Uint8Array.of(0),T.v(32));event(capture,'paste',{clipboardData:{getData:()=>'one\r\ntwo\x1b[201~'}});await flush();assert.deepEqual(inputs(socket),['\x1b[200~one\ntwo[201~\x1b[201~']);
 capture.value='fallback\npaste';event(capture,'input',{inputType:'insertFromPaste'});await flush();assert.equal(inputs(socket).at(-1),'\x1b[200~fallback\npaste\x1b[201~');
 socket.frame(0x2b,Uint8Array.of(0),T.v(0));capture.value='review\nsecond';event(capture,'input',{inputType:'insertFromPaste'});await flush();const review=root.children.at(-1).children.at(-1),editor=review.children[0].children[0];assert.equal(editor.tagName,'textarea');assert.equal(editor.value,'review\nsecond');const before=inputs(socket).length;assert.equal(before,2);
 event(editor,'compositionstart');event(review,'submit');assert.equal(inputs(socket).length,before);event(editor,'compositionend');editor.value='edited\nsecond';event(review,'submit');await flush();assert.equal(inputs(socket).at(-1),'edited\rsecond');
 handle.focus();capture.value='cancel\nthis';event(capture,'input',{inputType:'insertFromPaste'});const cancelled=root.children.at(-1).children.at(-1);event(cancelled.children[2],'click');event(cancelled,'submit');await flush();assert.equal(inputs(socket).length,before+1);
 // Missing initial modes is safe even if the server advertises the feature.
 handle.unmount();({root,handle,socket}=await mount(702,{preferences:{inputMode:'direct'}}));handle.focus();capture=find(root,'live-capture');capture.value='unknown\nmode';event(capture,'input',{inputType:'insertFromPaste'});assert.equal(inputs(socket).length,0);assert.equal(root.children.at(-1).children.at(-1).tagName,'form');handle.setInputMode('buffered');assert.equal(root.children.at(-1).children.length,5);handle.unmount();
 // A server that did not negotiate modes cannot enable automatic paste framing.
 root=new Element('div');handle=context.mountFixture(root,703,{preferences:{inputMode:'direct'}});await flush();socket=context.sockets.at(-1);socket.handshake(4096n|5n);socket.screen();socket.frame(0x2b,Uint8Array.of(0),T.v(32));handle.focus();capture=find(root,'live-capture');capture.value='legacy\nmode';event(capture,'input',{inputType:'insertFromPaste'});assert.equal(inputs(socket).length,0);handle.unmount();
 console.log('PASS TR-A03/16 negotiated bracketed paste, CRLF/control sanitization, multiline review/IME/cancel, unsupported/unknown modes and image-only pickers');
 {const J=await mount(705,{preferences:{inputMode:'direct'}});J.socket.autoAck=true;const joy=find(J.root,'joystick'),before=inputs(J.socket).length;event(joy,'pointerdown',{button:0,clientX:0,clientY:0,pointerId:1});event(joy,'pointermove',{clientX:5,clientY:1});await flush();assert.equal(inputs(J.socket).length,before,'joystick dead zone sends nothing');event(joy,'pointermove',{clientX:20,clientY:3});await flush();assert.equal(inputs(J.socket).at(-1),'\x1b[C','drag right sends Right');event(joy,'pointermove',{clientX:2,clientY:-25});await flush();assert.equal(inputs(J.socket).at(-1),'\x1b[A','turning up sends Up at once');await advance(500);assert(inputs(J.socket).length>=before+3,'holding repeats the arrow');event(joy,'pointerup');const held=inputs(J.socket).length;await advance(500);assert.equal(inputs(J.socket).length,held,'release stops the repeat');assert.equal(joy.dataset.dir,undefined);J.handle.unmount();console.log('PASS joystick dead zone, direction change, hold repeat and release');}({root,handle,socket}=await mount(704,{preferences:{inputMode:'direct'}}));handle.focus();capture=find(root,'live-capture');capture.value='a';event(capture,'input');socket.frame(0x27,T.v(1),T.v(2));await flush();assert.equal(capture.value,'');assert.match(find(root,'terminal-status').textContent,/rejected/);socket.screen();assert.match(find(root,'terminal-status').textContent,/rejected/);capture.value='ab';event(capture,'input');await flush();assert.deepEqual(inputs(socket),['a']);await assert.rejects(handle.sendKey('enter'),/Resume/);
 const recover=root.children[0].children.find(e=>e.textContent==='Resume input');assert.equal(recover.hidden,false);event(recover,'click');socket.autoAck=true;capture.value='ab';event(capture,'input');await flush();assert.deepEqual(inputs(socket),['a','ab']);socket.autoAck=false;const rejected=handle.sendKey('enter');socket.frame(0x27,T.v(3),T.v(2));await assert.rejects(rejected,/rejected/);socket.close();assert.equal(recover.hidden,true);event(recover,'click');assert.equal(root.dataset.phase,'disconnected');handle.unmount();
 console.log('PASS TR-A04 rejected capture invalidates context, blocks stale edits/control keys and explicitly resumes without retransmission');
 let status;({root,handle,socket}=await mount(705,{preferences:{inputMode:'buffered'},onStatus:s=>status=s}));const command=find(root,'command-input');command.value='uncertain';event(command,'input');event(find(root,'buffered-command'),'submit');await flush();assert.equal(find(root,'command-send').disabled,true);await advance(1000);assert.match(status.message,/Waiting for input/);assert.equal(root.dataset.phase,'input-pending');socket.screen();assert.equal(root.dataset.phase,'input-pending');assert.match(find(root,'terminal-status').textContent,/Waiting for input/);await advance(9000);assert.equal(status.phase,'disconnected');assert.match(status.message,/will not be resent/);assert.equal(find(root,'command-send').disabled,false);assert.equal(command.value,'uncertain');assert.equal(inputs(socket).length,1);socket.frame(0x27,T.v(1),T.v(0));await flush();assert.equal(command.value,'uncertain');handle.unmount();
 console.log('PASS TR-A05 stalled application ACK deadline, buffered draft retained, no duplicate input and late ACK ignored');
 ({root,handle,socket}=await mount(705,{preferences:{inputMode:'buffered'}}));assert.equal(context.KrillMobile.terminal.updateBusy('705'),true);assert.equal(find(root,'command-input').value,'uncertain');assert.match(find(root,'terminal-status').textContent,/uncertain/);await assert.rejects(handle.sendKey('enter'),/Resume/);assert.deepEqual(inputs(socket),[]);event(root.children[0].children.find(e=>e.textContent==='Resume input'),'click');assert.equal(context.KrillMobile.terminal.updateBusy('705'),false);assert.deepEqual(inputs(socket),[]);handle.unmount();
 console.log('PASS uncertain terminal delivery survives automatic remount and blocks updates until explicit Resume input');
 ({root,handle,socket}=await mount(706,{preferences:{inputMode:'direct',fitToPhone:true}}));socket.frame(0x2c,T.v(0));await flush();const hide=handle.setVisible(false);await flush();assert.deepEqual([...socket.sent.at(-1).slice(5)],[0,2,0]);socket.frame(0x2c,T.v(0));await hide;const count=socket.sent.length;event(viewport,'resize');await advance(200);assert.equal(socket.sent.length,count);await assert.rejects(handle.sendKey('enter'),/Resume/);assert.equal(socket.readyState,1);const show=handle.setVisible(true);await flush();assert.equal(socket.sent.at(-1)[5],1);socket.frame(0x2c,T.v(0));await show;handle.unmount();
 ({root,handle,socket}=await mount(707,{visible:false,preferences:{fitToPhone:true}}));assert(!socket.sent.some(a=>a[4]===0x17&&a[5]===1));handle.unmount();
 ({root,handle,socket}=await mount(709,{preferences:{fitToPhone:true}}));const pendingHide=handle.setVisible(false);socket.frame(0x2c,T.v(0));await flush();assert.deepEqual([...socket.sent.at(-1).slice(5)],[0,2,0]);socket.frame(0x2c,T.v(0));await pendingHide;const rolesBefore=socket.sent.filter(a=>a[4]===0x17).length;await advance(200);assert.equal(socket.sent.filter(a=>a[4]===0x17).length,rolesBefore);handle.unmount();
 console.log('PASS TR-A10 hidden Chat releases size, suppresses refits/input, preserves socket and restores Fit; initially hidden never claims size');
 ({root,handle,socket}=await mount(708,{preferences:{inputMode:'direct'}}));socket.autoAck=true;handle.focus();capture=find(root,'live-capture');for(const [physical,id] of [['Enter','enter'],['Tab','tab'],['ArrowUp','arrowUp'],['ArrowDown','arrowDown'],['ArrowLeft','arrowLeft'],['ArrowRight','arrowRight']]){event(capture,'keydown',{key:physical,shiftKey:true});await flush();const encoded=inputs(socket).at(-1);handle.toggleShift(true);await handle.sendKey(id);assert.equal(inputs(socket).at(-1),encoded);}handle.unmount();
 console.log('PASS TR-A15 physical Shift+Enter/Tab/arrows and accessory key encoder match');
 {let edited=0;({root,handle,socket}=await mount(710,{preferences:{inputMode:'buffered',orderedKeyIds:['ctrlC','enter'],visibleKeyIds:['enter','ctrlC']},onPhoto:()=>{},onEditKeys:()=>edited++}));
 const editor=find(root,'command-input');assert.equal(editor.tagName,'textarea');assert.equal(editor.rows,1);assert.equal(editor.getAttribute('enterkeyhint'),'enter');
 assert.equal(event(editor,'keydown',{key:'Enter'}).defaultPrevented,false);editor.value='첫 줄\n둘째 줄';event(editor,'input');assert.equal(inputs(socket).length,0);
 event(editor,'compositionstart');event(find(root,'buffered-command'),'submit');assert.equal(inputs(socket).length,0);event(editor,'compositionend');
 socket.frame(0x2b,Uint8Array.of(0),T.v(32));event(find(root,'buffered-command'),'submit');event(find(root,'buffered-command'),'submit');await flush();assert.deepEqual(inputs(socket),['\x1b[200~첫 줄\n둘째 줄\x1b[201~\r']);assert.equal(editor.value,'첫 줄\n둘째 줄');
 editor.value+='\n새 초안';event(editor,'input');socket.frame(0x27,T.v(1),T.v(0));await flush();assert.equal(editor.value,'첫 줄\n둘째 줄\n새 초안');
 const keys=find(root,'keybar');assert.deepEqual(keys.children.filter(b=>b.dataset.keyId&&!['shift','ctrl','alt'].includes(b.dataset.keyId)).map(b=>b.dataset.keyId),['ctrlC','enter']);assert.equal(find(root,'key-menu').children.at(-1),find(root,'edit-keys'),'Edit keys closes the ⌘ menu list');event(find(root,'edit-keys'),'click');assert.equal(edited,1);handle.unmount();
 console.log('PASS buffered multiline: Enter never sends, IME/duplicate guards, bracketed payload, newer drafts and trailing key editor');
 const historyRoot=new Element('div'),historyHandle=context.mountFixture(historyRoot,711);find(historyRoot,'terminal-scroll').clientHeight=400;await flush();const historySocket=context.sockets.at(-1);historySocket.handshake();historySocket.screen();await flush();
 const request=historySocket.sent.find(a=>a[4]===0x12),hr=T.reader(request.slice(5));hr.n();assert.equal(hr.n(),0);assert.equal(hr.n(),0);assert.equal(hr.n(),300);historyHandle.unmount();
 console.log('PASS visible terminal preloads 300 earlier rows on first screen');
 const A=await mount(901,{stateKey:'host-A\n901',preferences:{inputMode:'buffered'}}),commandA=find(A.root,'command-input');commandA.value='HOST_A_PRIVATE_DRAFT';event(commandA,'input');A.handle.unmount();
 const B=await mount(901,{stateKey:'host-B\n901'});assert.equal(find(B.root,'command-input').value,'');assert.equal(B.handle.getInputMode(),'direct');B.handle.unmount();
 const restoredA=await mount(901,{stateKey:'host-A\n901'});assert.equal(find(restoredA.root,'command-input').value,'HOST_A_PRIVATE_DRAFT');assert.equal(restoredA.handle.getInputMode(),'buffered');assert(context.KrillMobile.terminal.snapshotDrafts().some(([key,text])=>key==='host-A\n901'&&text==='HOST_A_PRIVATE_DRAFT'));assert.equal(inputs(restoredA.socket).length,0);restoredA.handle.unmount();
 console.log('PASS host-scoped terminal drafts/modes restore without input replay for identical session IDs');}
 {let errCount=0;({root,handle,socket}=await mount(712,{preferences:{inputMode:'direct'},onError:()=>errCount++}));
 const bs=find(root,'keybar').children.find(b=>b.dataset.keyId==='backspace');assert(bs,'backspace key exists');
 socket.readyState=3;
 event(bs,'pointerdown',{button:0,pointerId:1});
 await flush();
 assert.equal(root.dataset.phase,'disconnected','MOB-21: repeatable key disconnect transitions to recoverable disconnected phase');
 assert.equal(errCount,0,'MOB-21: repeatable key disconnect does not raise error toast');
 handle.unmount();
 console.log('PASS MOB-21: repeatable accessory keys treat transport disconnect as recoverable disconnected phase');}
 {const pickedPhotos=[],pickedFiles=[];
 ({root,handle,socket}=await mount(713,{preferences:{inputMode:'direct'},onPhoto:f=>pickedPhotos.push(f.name),onFile:f=>pickedFiles.push(f.name)}));
 assert.equal(find(root,'photo-picker').accept,'image/*','quick photo picker keeps image/*');
 assert.equal(find(root,'file-picker').accept,'','general file picker drops image/* restriction when onFile is provided');
 const filePicker=find(root,'file-picker');
 for(const f of [{name:'보고서.pdf',type:'application/pdf',size:128},{name:'공고문.hwp',type:'',size:256},{name:'계약서.hwpx',type:'application/octet-stream',size:512}]){
  filePicker.files=[f];event(filePicker,'change');
 }
 filePicker.files=[{name:'shot.png',type:'image/png',size:64}];event(filePicker,'change');
 await flush();
 assert.deepEqual(pickedFiles,['보고서.pdf','공고문.hwp','계약서.hwpx'],'non-image files route to onFile');
 assert.deepEqual(pickedPhotos,['shot.png'],'image files still route to onPhoto');
 handle.unmount();
 console.log('PASS terminal general file picker: .pdf/.hwp/.hwpx Korean files route to onFile and images to onPhoto');}
 {let triggerRoute;
 ({root,handle,socket}=await mount(714,{preferences:{fitToPhone:true},onRouteChange:fn=>{triggerRoute=fn;return()=>{};}}));
 socket.frame(0x2c,T.v(0));await flush();
 assert.equal(root.dataset.fit,'true','fitToPhone starts with data-fit=true');
 const port=find(root,'terminal-scroll'),hist=find(root,'terminal-history');
 port.clientHeight=400;port.scrollHeight=4000;port.scrollTop=3600;event(port,'scroll');
 // Load 100 initial rows so user can scroll up and read history.
 const mkRow=text=>C.concat(T.v(text.length),...Array.from(text,ch=>C.concat(T.text(ch),T.v(0),T.v(0),T.v(0),T.v(0),T.v(0))));
 handle.loadHistory();
 const hReq1=T.reader(socket.sent.findLast(a=>a[4]===0x12).slice(5)).n();
 socket.frame(0x26,T.v(hReq1),T.v(100),T.v(0),T.v(0),T.v(100),...Array.from({length:100},(_,i)=>mkRow(`line-${i}`)));
 port.scrollTop=1200;event(port,'scroll');
 assert.equal(find(root,'terminal-latest').hidden,false,'scrolled up shows Latest output button');
 // Periodic 0x21 frame + resize cssSize updates while scrolled up never move scrollTop or flip stick.
 socket.screen('tick-1');await advance(32);
 socket.frame(0x21,T.v(4),T.v(4),T.v(1),T.v(1),C.concat(T.v(0),T.v(48),T.v(30)));await advance(32);
 assert.equal(port.scrollTop,1200,'periodic 0x21 / cssSize updates keep scrolled-up scrollTop intact');
 assert.equal(find(root,'terminal-latest').hidden,false,'periodic updates never flip stick back to true');
 // Zero-delta or upward clamp scroll event while scrolled up must NOT flip stick to true even if bottom gap < 2.
 const savedHeight=port.scrollHeight;
 port.scrollHeight=1600;event(port,'scroll');
 assert.equal(find(root,'terminal-latest').hidden,false,'layout shrinkage without downward scroll never flips stick');
 port.scrollHeight=savedHeight;
 // Transient reconnect via onRouteChange keeps data-fit=true and preserves scrolled-up position.
 triggerRoute();
 assert.equal(root.dataset.fit,'true','transient reconnect preserves data-fit=true so wrapped history never unwraps');
 await flush();
 const sock2=context.sockets.at(-1);assert.notEqual(sock2,socket);
 sock2.handshake();sock2.screen('reconnected');sock2.frame(0x2c,T.v(0));await advance(32);
 assert.equal(root.dataset.fit,'true','data-fit stays true after reconnect');
 assert.equal(port.scrollTop,1200,'scrollTop restored to reading position after reconnect');
 assert.equal(find(root,'terminal-latest').hidden,false,'still scrolled up after reconnect');
 // Explicit handle.reconnect() also preserves scrolled-up position & data-fit.
 handle.reconnect();
 assert.equal(root.dataset.fit,'true','handle.reconnect preserves data-fit=true');
 await flush();
 const sock3=context.sockets.at(-1);assert.notEqual(sock3,sock2);
 sock3.handshake();sock3.screen('reconnected-2');sock3.frame(0x2c,T.v(0));await advance(32);
 assert.equal(port.scrollTop,1200,'handle.reconnect preserves reading scrollTop');
 // Async scroll event with fractional DPR drift right after programmatic scroll (restoreScroll) is ignored.
 port.scrollHeight=1601;port.scrollTop=1200.5;event(port,'scroll');
 assert.equal(find(root,'terminal-latest').hidden,false,'fractional DPR async scroll after setScrollTop does not flip stick');
 handle.unmount();
 // History prepend + overflow trim with wrapped rows (54px/row) keeps visible viewport rows connected and adjusts by actual wrapped height!
 const wRoot=new Element('div'),wHandle=context.mountFixture(wRoot,715,{preferences:{fitToPhone:true}});
 await flush();
 const wSocket=context.sockets.at(-1);
 wSocket.handshake(4096n|8192n|(1n<<24n));
 wSocket.screen('wrapped-ready');
 await flush();
 wSocket.frame(0x2c,T.v(0));await flush();
 const wrapped={root:wRoot,handle:wHandle,socket:wSocket};
 const wPort=find(wrapped.root,'terminal-scroll'),wHist=find(wrapped.root,'terminal-history');
 const ROW_H=54;
 wPort.clientHeight=400;
 Object.defineProperty(wPort,'scrollHeight',{configurable:true,get(){return wHist.children.length*ROW_H+432;}});
 wPort.getBoundingClientRect=()=>({top:0,bottom:400,height:400});
 const bindRects=()=>wHist.children.forEach((child)=>{
  child.isConnected=true;
  child.getBoundingClientRect=()=>{const i=wHist.children.indexOf(child);return {top:i*ROW_H-wPort.scrollTop,bottom:(i+1)*ROW_H-wPort.scrollTop,height:ROW_H};};
 });
 const origPrepend=wHist.prepend.bind(wHist);
 wHist.prepend=(...nodes)=>{origPrepend(...nodes);bindRects();};
 const origRemove=(node)=>{const p=node.parentElement;if(p){const i=p.children.indexOf(node);if(i>=0)p.children.splice(i,1);node.parentElement=null;node.isConnected=false;}};
 wrapped.handle.loadHistory();
 const h0=T.reader(wrapped.socket.sent.findLast(a=>a[4]===0x12).slice(5)).n();
 wrapped.socket.frame(0x26,T.v(h0),T.v(900),T.v(2),T.v(0),T.v(900),...Array.from({length:900},(_,i)=>mkRow(`w-${i}`)));
 bindRects();
 for(const c of wHist.children)c.remove=()=>origRemove(c);
 // Reader is at row 750 (scrollTop = 750 * 54 = 40500), well into history.
 wPort.scrollTop=750*ROW_H;event(wPort,'scroll');
 const readingNode=wHist.children[750];
 assert.equal(readingNode.textContent,'w-750\n');
 // Manually trigger older history load (300 rows -> combined 1200 > 1000).
 wrapped.handle.loadHistory();
 const h1Frame=wrapped.socket.sent.at(-1);
 assert.equal(h1Frame[4],0x18,'upgraded to HistoryView 0x18');
 const h1Req=T.reader(h1Frame.slice(5)).n();
 // Reply with 300 older wrapped rows (newest-first on wire).
 wrapped.socket.frame(0x2d,T.v(h1Req),T.v(99),T.v(715),T.v(0),T.v(0),T.v(0),T.v(0),T.v(0),T.v(900),T.v(1500),T.v(0),T.v(300),...Array.from({length:300},(_,i)=>mkRow(`old-${299-i}`)));
 assert.equal(readingNode.isConnected,true,'overflow trim must never evict the currently visible viewport row');
 assert.equal(wPort.scrollTop,(750+300)*ROW_H,'scrollTop shifts by exact wrapped height (300*54), not unwrapped 300*18');
 // Stale HistoryView status=2 while scrolled up does NOT wipe history DOM or jump scrollTop.
 wrapped.handle.loadHistory();
 const h2Req=T.reader(wrapped.socket.sent.at(-1).slice(5)).n();
 const beforeCount=wHist.children.length,beforeScroll=wPort.scrollTop;
 wrapped.socket.frame(0x2d,T.v(h2Req),T.v(99),T.v(715),T.v(0),T.v(0),T.v(0),T.v(2),T.v(0),T.v(1200),T.v(1500),T.v(0),T.v(0));
 assert.equal(wHist.children.length,beforeCount,'stale HistoryView status=2 keeps rendered history intact while scrolled up');
 assert.equal(wPort.scrollTop,beforeScroll,'stale HistoryView status=2 preserves scrollTop while scrolled up');
 wrapped.handle.unmount();
 console.log('PASS terminal scrolled-up stability: reconnect/data-fit preservation, async scroll DPR guard, wrapped overflow anchor, and stale view recovery');}
 {
  // ST-9..ST-18: MkKeyboard negative offsetTop clamp, scrollX reset & >80 keyboard-open threshold; Fit lockAxis/pinch/momentum; alt-screen down stick; revealCursor origin clamp & keyboard-close syncLatest; contextBlocked/liveBottom cleanup.
  const html=context.document.documentElement,toggles=[];
  const origToggle=html.classList.toggle;
  html.classList.toggle=(cls,force)=>{toggles.push([cls,force]);return origToggle?.call(html.classList,cls,force);};
  const scrolls=[],origScrollTo=context.scrollTo;
  context.scrollTo=(x,y)=>{scrolls.push([x,y]);context.scrollX=x;context.scrollY=y;};
  viewport.height=800;viewport.offsetTop=0;event(viewport,'resize');await advance(16);
  assert.equal(toggles.at(-1)?.[0],'keyboard-open');assert.equal(toggles.at(-1)?.[1],false,'ST-10: <=80px viewport shrink does not toggle keyboard-open');
  viewport.height=544;viewport.offsetTop=-40;event(viewport,'scroll');await advance(16);
  assert.equal(html.style['--keyboard-inset'],'300px','ST-9: negative vv.offsetTop does not inflate --keyboard-inset');
  assert.equal(toggles.at(-1)?.[1],true,'ST-10: >80px sets keyboard-open');
  viewport.height=844;viewport.offsetTop=0;context.scrollX=24;event(viewport,'resize');await advance(16);
  assert.deepEqual(scrolls.at(-1),[0,0],'ST-9: keyboard dismiss resets residual scrollX drift');
  html.classList.toggle=origToggle;context.scrollTo=origScrollTo;context.scrollX=0;context.scrollY=0;

  const {root,handle,socket}=await mount(2499,{preferences:{fitToPhone:true}});
  const port=find(root,'terminal-scroll');
  socket.frame(0x2c,T.v(0));await flush();
  port.clientWidth=390;port.scrollWidth=800;port.clientHeight=400;port.scrollHeight=1000;
  event(port,'touchstart',{touches:[{clientX:200,clientY:200}]});
  const hMove=event(port,'touchmove',{touches:[{clientX:120,clientY:202}]});
  assert.equal(hMove.defaultPrevented,false,'ST-11: Fit mode does not lock horizontal pan');
  assert.equal(port.scrollLeft,0,'ST-11: Fit mode keeps scrollLeft at 0');
  event(port,'touchend',{touches:[]});
  port.scrollTop=300;
  event(port,'touchstart',{touches:[{clientX:100,clientY:150},{clientX:200,clientY:250}]});
  event(port,'touchmove',{touches:[{clientX:50,clientY:100},{clientX:250,clientY:300}]});
  event(port,'touchend',{touches:[]});
  assert.equal(port.scrollLeft,0,'ST-11: pinch in Fit mode never shifts scrollLeft');
  assert.equal(find(root,'terminal-latest').hidden,false,'ST-11: pinch detaching stick updates Latest output button');

  socket.frame(0x2b,Uint8Array.of(0),T.v(64));await flush();
  port.scrollHeight=1000;port.clientHeight=400;port.scrollTop=600;event(port,'scroll');
  port.scrollTop=200;event(port,'scroll');
  assert.equal(find(root,'terminal-latest').hidden,false);
  port.scrollTop=600;event(port,'scroll');
  assert.equal(find(root,'terminal-latest').hidden,true,'ST-12: scrolling down to bottom in alt-screen re-sticks and hides Latest output');
  socket.frame(0x2b,Uint8Array.of(0),T.v(0));await flush();

  viewport.height=544;event(viewport,'resize');await advance(150);
  const canvas=find(root,'terminal-grid');canvas.offsetTop=1000;port.scrollHeight=1500;port.clientHeight=300;
  socket.frame(0x21,T.v(10),T.v(10),T.v(1),T.v(1),C.concat(T.v(3),T.v(0),T.v(0),T.v(1)));await advance(16);
  port.scrollTop=990;event(port,'scroll');
  assert.equal(find(root,'terminal-latest').hidden,true,'cursor visible while keyboard open hides Latest');
  viewport.height=844;event(viewport,'resize');await advance(16);
  assert.equal(find(root,'terminal-latest').hidden,false,'ST-13: closing keyboard runs syncLatest()');

  assert.equal(root.dataset.contextBlocked,'false');
  handle.unmount();
  assert.equal(root.dataset.liveBottom,undefined,'ST-18: unmount deletes dataset.liveBottom');
  assert.equal(root.dataset.contextBlocked,undefined,'ST-18: unmount deletes dataset.contextBlocked');
  console.log('PASS ST-9..ST-18 terminal mobile UI/UX regressions');
 }
 {
  // iOS Safari / standalone PWA chat composer keyboard tracking: direct #mobile-app pinning,
  // innerHeight/ICB mismatch, delayed settle after focusin without vv.resize, async scrollTo(0,0), and re-tap sync.
  const html=context.document.documentElement;
  const app=new Element('div');
  app.id='mobile-app';
  app.offsetHeight=844;
  const origQuerySelector=context.document.querySelector;
  context.document.querySelector=sel=>sel==='#mobile-app'?app:null;
  const origInnerHeight=context.innerHeight;
  const origInnerWidth=context.innerWidth;
  context.innerWidth=390;
  viewport.width=390;
  viewport.height=844;
  viewport.offsetTop=0;
  event(viewport,'resize');await advance(16);
  assert.equal(app.style.height,undefined,'closed keyboard leaves #mobile-app unpinned');

  // 1) iOS standalone PWA: innerHeight shrinks alongside vv.height while fixed #mobile-app box stays 844px.
  context.innerHeight=512;
  viewport.height=512;
  event(viewport,'resize');await advance(16);
  assert.equal(html.style['--keyboard-inset'],'332px','ICB/offsetHeight keeps keyboard inset when innerHeight shrinks');
  assert.equal(app.style.height,'512px','#mobile-app pins height directly to visualViewport.height');
  assert.equal(app.style.bottom,'auto','#mobile-app clears bottom:0 while pinned');
  assert.equal(app.style.paddingBottom,'0px','#mobile-app avoids double keyboard padding while pinned');
  // Subsequent scroll/resize tick while pinned must not oscillate back to 0 even when app.offsetHeight reflects pinned height.
  app.offsetHeight=512;
  event(viewport,'scroll');await advance(16);
  assert.equal(html.style['--keyboard-inset'],'332px','pinned #mobile-app does not oscillate inset to 0');
  assert.equal(app.style.height,'512px','#mobile-app stays pinned at 512px');

  // Dismiss keyboard: restores #mobile-app inline styles cleanly.
  context.innerHeight=844;
  app.offsetHeight=844;
  viewport.height=844;
  event(viewport,'resize');await advance(16);
  assert.equal(html.style['--keyboard-inset'],'0px','dismiss resets keyboard inset');
  assert.equal(app.style.height,'','#mobile-app clears inline height on dismiss');
  assert.equal(app.style.bottom,'','#mobile-app restores CSS bottom:0 on dismiss');

  // 2) Missed visualViewport.resize after focusin on chat textarea: settle timers catch late shrink.
  const textarea={matches:s=>s.includes('textarea'),closest:s=>s.includes('.chat-composer')?{}:null};
  context.document.activeElement=textarea;
  const focusEv=new Event('focusin');
  Object.defineProperty(focusEv,'target',{value:textarea});
  context.document.dispatchEvent(focusEv);
  await advance(16);
  assert.equal(html.style['--keyboard-inset'],'0px','before animation settles, inset is still 0');
  viewport.height=504; // Keyboard opens at ~180ms without firing vv.resize
  await advance(200);
  assert.equal(html.style['--keyboard-inset'],'340px','focusin settle timer catches missed vv.resize');
  assert.equal(app.style.height,'504px','#mobile-app follows late keyboard shrink');

  // 3) Async scrollTo(0,0): offsetTop resets asynchronously after scrollTo without firing vv.scroll.
  const origScrollTo=context.scrollTo;
  let scrollCalls=0;
  context.scrollTo=()=>{scrollCalls++;context.setTimeout(()=>{viewport.offsetTop=0;},20);};
  viewport.offsetTop=340;
  event(viewport,'scroll');await advance(16);
  assert.equal(scrollCalls,1,'scrollTo(0,0) called once for panned chat composer');
  assert.equal(app.style.top,'340px','while panned, #mobile-app follows visualViewport.offsetTop');
  await advance(100);
  assert.equal(html.style['--viewport-top'],'0px','reset settle catches async vv.offsetTop -> 0');
  assert.equal(html.style['--keyboard-inset'],'340px','reset settle restores --keyboard-inset');
  assert.equal(app.style.top,'0px','#mobile-app snaps top back to 0px');
  assert.equal(app.style.height,'504px','#mobile-app remains pinned to visualViewport height');

  // 4) Re-tapping an already-focused input (click -> sync) catches viewport changes without focusin.
  viewport.height=480;
  context.MkKeyboard.sync();
  await advance(16);
  assert.equal(app.style.height,'480px','MkKeyboard.sync updates #mobile-app immediately on re-tap');
  assert.equal(html.style['--keyboard-inset'],'364px','MkKeyboard.sync updates --keyboard-inset');

  // 5) WebKit Bug 254868: <=80px standalone viewport safe-area mismatch must NOT poison --keyboard-inset or pin #mobile-app.
  viewport.height=844;viewport.offsetTop=0;context.innerHeight=844;app.offsetHeight=844;
  event(viewport,'resize');await advance(16);
  assert.equal(html.style['--keyboard-inset'],'0px','reset before sub-threshold test');
  viewport.height=810; // 34px iOS standalone home-indicator mismatch
  event(viewport,'resize');await advance(16);
  assert.equal(html.style['--keyboard-inset'],'0px','<=80px viewport delta does not set --keyboard-inset');
  assert.equal(app.style.height,'','<=80px viewport delta does not pin #mobile-app');
  viewport.height=782; // 62px status-bar mismatch
  event(viewport,'resize');await advance(16);
  assert.equal(html.style['--keyboard-inset'],'0px','62px standalone mismatch does not eat bottom safe area');
  assert.equal(app.style.height,'','62px standalone mismatch leaves #mobile-app unpinned');

  // Restore clean state.
  context.scrollTo=origScrollTo;
  context.document.activeElement=null;
  viewport.height=844;
  viewport.offsetTop=0;
  context.innerHeight=origInnerHeight;
  context.innerWidth=origInnerWidth;
  event(viewport,'resize');await advance(600);
  context.document.querySelector=origQuerySelector;
  console.log('PASS iOS chat composer keyboard tracking (#mobile-app pinning, ICB mismatch, focusin settle, async scrollTo, sync)');
 }
 // Freeze-safe terminal connection timer (patient) and 25s idle RESYNC keepalive.
 {
  const root=new Element('div');
  const handle=context.mountFixture(root,791,{preferences:{autoFit:false,fitToPhone:false}});
  await flush();
  const socket=context.sockets.at(-1);
  // Hidden suspension during initial connect must NOT expire the 15s connection timer.
  context.document.visibilityState='hidden';
  context.document.hidden=true;
  await advance(30000);
  assert.equal(socket.readyState,1,'hidden freeze does not expire patient connectionTimer');
  context.document.visibilityState='visible';
  context.document.hidden=false;
  await advance(14900);
  assert.equal(socket.readyState,1,'visible window still open before 15s');
  await advance(200);
  assert.notEqual(socket.readyState,1,'genuine 15s visible stall expires connectionTimer');
  assert.equal(root.dataset.phase,'disconnected');
  handle.unmount();

  const live=await mount(792,{preferences:{autoFit:false,fitToPhone:false}});
  const resyncCount=()=>live.socket.sent.filter(f=>f[4]===0x11).length;
  live.socket.frame(0x2c,T.v(0));await flush();
  assert.equal(resyncCount(),0);
  await advance(24900);
  assert.equal(resyncCount(),0,'no keepalive before 25s of silence');
  await advance(200);
  assert.equal(resyncCount(),1,'idle visible terminal sends 0x11 RESYNC keepalive at 25s');
  // Responding with any screen update clears the 8s dead-socket deadline.
  live.socket.screen('still alive');
  await advance(8500);
  assert.equal(live.socket.readyState,1,'replied keepalive keeps terminal open');
  assert.equal(live.root.dataset.phase,'ready');
  // Unanswered keepalive disconnects cleanly after 8s.
  await advance(16500);
  assert.equal(resyncCount(),2,'second keepalive fires after another 25s of silence');
  await advance(7900);
  assert.equal(live.socket.readyState,1,'still within 8s keepalive reply window');
  await advance(200);
  assert.notEqual(live.socket.readyState,1,'unanswered keepalive drops silent dead terminal');
  assert.equal(live.root.dataset.phase,'disconnected');
  live.handle.unmount();
  delete context.document.hidden;
  console.log('PASS freeze-safe terminal connectionTimer and 25s idle RESYNC keepalive');
 }
 // Perf #3/#6 + Part B #8: passive document touchstart (no global scroll block), debounced syncText flush on pointerdown.
 {
  assert(source.includes('"touchstart"')&&source.includes('{ capture: true, passive: true }')&&source.includes('const setPinchMove'),'global document touchstart stays passive and non-passive touchmove is gated to multi-touch');
  const live=await mount(793,{preferences:{autoFit:false,fitToPhone:false}});
  live.socket.screen('initial frame');
  await advance(16);
  live.socket.screen('debounced frame text');
  await advance(16);
  const txtNode=find(live.root,'terminal-text'),portNode=find(live.root,'terminal-scroll');
  assert(!txtNode.textContent.includes('debounced frame text'),'syncText defers DOM text rebuild for 180ms during frame bursts');
  event(portNode,'pointerdown');
  assert(txtNode.textContent.includes('debounced frame text'),'pointerdown flushes pending syncText immediately');
  live.handle.unmount();
  console.log('PASS terminal passive document touchstart, dynamic multi-touch guard, and debounced syncText pointerdown flush');
 }
}
// These layout rules complement the real-browser port geometry probe.
function stableStatusLayout(){const css=fs.readFileSync(path.join(__dirname,'../src/mobile/assets/app.css'),'utf8');
 for(const selector of ['.terminal-status','.terminal-frame>.ghost.small','#connection-banner'])assert(css.split(selector+'{').slice(1).some(rule=>rule.split('}')[0].includes('position:absolute')),selector+' overlays without taking port space');
 assert(!/\[data-keyboard-open=true\] \.command-dock\{padding-bottom:0/.test(css),'keyboard safe area changes continuously');assert(css.includes('calc(env(safe-area-inset-bottom) - var(--keyboard-inset,0px))'));assert(css.includes('.is-split>.terminal-pane[data-active=false] .command-dock{visibility:hidden;pointer-events:none}'));assert(css.includes('html.keyboard-open #mobile-app .chat-composer{padding-bottom:10px}'));
 console.log('PASS CLS terminal overlays, continuous safe-area inset and reserved inactive split docks');}
if(process.argv.includes('--harness')){
 const directory=process.env.MOBILE_TERMINAL_HARNESS_DIR||'/tmp/mk-mobile/term';fs.mkdirSync(directory,{recursive:true});fs.writeFileSync(path.join(directory,'fixture.js'),`(${fixture})();\n${mkKeyboardSource}\n${source}\n globalThis.handle=mountFixture(document.querySelector('main'));setTimeout(()=>{sockets[0].handshake();sockets[0].screen('~/krill  git: mobile-orca-ui');sockets[0].autoAck=true;},0);`);
 fs.writeFileSync(path.join(directory,'term-harness.html'),'<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover"><link rel="stylesheet" href="/app.css"><main class="terminal-mount"></main><script src="/fixture.js"></script>');
 console.log('Harness written to '+directory);
}else{stableStatusLayout();const watchdog=setTimeout(()=>{console.error('Terminal checks did not settle');process.exitCode=1;},5000);main().catch(e=>{console.error(e);process.exitCode=1;}).finally(()=>clearTimeout(watchdog));}
