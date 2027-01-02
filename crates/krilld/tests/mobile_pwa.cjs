/* Independent non-secure-context client against real krill-holder/krilld. */
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path'),os=require('node:os'),vm=require('node:vm'),crypto=require('node:crypto'),zlib=require('node:zlib');
const net=require('node:net');
const {spawn,execFileSync}=require('node:child_process'),{once}=require('node:events');
const unitOnly=process.argv.includes('--unit-only')||!process.argv[2],daemonBin=unitOnly?'':path.resolve(process.argv[2]),bin=unitOnly?'':path.dirname(daemonBin),mk=unitOnly?'':path.join(bin,'krill'),assets=path.join(__dirname,'../src/mobile/assets');
const keep=process.argv.includes('--keep'),metadata=process.env.M9_BROWSER_METADATA||'/tmp/m9-browser-fixture.json';
const sandbox={TextEncoder,TextDecoder,Uint8Array,Uint32Array,DataView,BigInt,atob,crypto:{getRandomValues:bytes=>crypto.randomFillSync(bytes)},setTimeout,clearTimeout};
vm.createContext(sandbox);for(const name of ['crypto.js','terminal.js'])vm.runInContext(fs.readFileSync(path.join(assets,name),'utf8'),sandbox);const C=sandbox.MkCrypto;
assert.equal(sandbox.crypto.subtle,undefined);assert.equal(sandbox.crypto.randomUUID,undefined);
for(const n of [0,1,3,63,64,65,1024]){const bytes=crypto.randomBytes(n);assert.equal(C.hex(C.sha256(bytes)),crypto.createHash('sha256').update(bytes).digest('hex'));}
// Compare both directions to Node/OpenSSL, including block edges and a photo-sized frame.
for(const size of [0,1,15,16,17,63,64,65,1024,512*1024]){
 const secret=crypto.randomBytes(32),salt=crypto.randomBytes(64),client=new C.Channel(secret,salt),server=new C.Channel(secret,salt,false);
 for(const [sender,receiver,info,prefix] of [[client,server,'client-to-daemon','MKC2'],[server,client,'daemon-to-client','MKD2']]){
  const key=Buffer.from(crypto.hkdfSync('sha256',secret,salt,Buffer.from('mk-mobile-v2/'+info),32));
  for(let seq=0;seq<2;seq++){
   const plain=crypto.randomBytes(size),wire=Buffer.from(sender.seal(plain)),aad=Buffer.alloc(8);aad.writeBigUInt64LE(BigInt(seq));
   const cipher=crypto.createCipheriv('chacha20-poly1305',key,Buffer.concat([Buffer.from(prefix),aad]),{authTagLength:16});cipher.setAAD(aad);
   assert.deepEqual(wire,Buffer.concat([aad,cipher.update(plain),cipher.final(),cipher.getAuthTag()]));
   const tampered=Buffer.from(wire);tampered[tampered.length-1]^=1;assert.throws(()=>receiver.open(tampered),/Authentication/);
   assert.deepEqual(Buffer.from(receiver.open(wire)),plain);assert.throws(()=>receiver.open(wire),/Replay/);
  }
 }
}
const vector=new C.Channel(new Uint8Array(32).fill(7),new Uint8Array(64).fill(9));assert.equal(C.hex(vector.seal(new TextEncoder().encode('prompt'))),'0000000000000000ca8c87d414301b7fc3a6a3f09a5fb977fb9422ea97cb');
// Mobile screens without a browser: account usage values, Needs You, toast and same-tab pairing links.
for(const name of ['screens/details.js','screens/home.js','screens/settings.js'])vm.runInContext(fs.readFileSync(path.join(assets,name),'utf8'),sandbox);
{const A=sandbox.KrillMobile.accounts,now=1_000_000;
 assert.deepEqual({...A.usageWindow(null,now)},{percent:null,text:'—',reset:null});assert.equal(A.usageWindow({percent:23,resets_at:String(now+3*3600+54*60)},now).reset,'3h');
 assert.equal(A.usageWindow({percent:88,resets_at:String(now-1)},now).text,'—');assert.equal(A.usageWindow({percent:40,resets_at:new Date((now+90)*1000).toISOString()},now).reset,'1m');assert.equal(A.usageWindow({percent:100,resets_at:String(now+2*86400+3600)},now).reset,'2d');
 const data={accounts:[],statuses:[{account_id:'w',status:'needs_login',updated_at:now-120,detail:'Run claude login'}],connections:{supported:true,accounts:[{account_id:'h',status:'not_installed'}]}};
 assert.equal(A.accountView({id:'h',provider:'Codex',label:'Host (.codex)',email:null,profile_dir:'/x',active:false,host_default:true,stale:false,usage:{five_hour:null,seven_day:null}},data,now).hidden,true);
 const v=A.accountView({id:'w',provider:'Claude',label:'Work',email:'w@example.com',profile_dir:'',active:false,host_default:false,stale:false,usage:{five_hour:{percent:5,resets_at:null},seven_day:null}},data,now);
 assert.equal(v.title,'w@example.com');assert.equal(v.switchable,false);assert.equal(v.error,'Run claude login');assert.match(v.meta,/Usage only · Sign-in required/);assert.equal(v.windows[0][1].text,'5%');assert.equal(v.windows[1][1].text,'—');assert.equal(v.windows[1][1].percent,null);}
{const sessions=new Map([[1,{id:1,state:'Blocked'}],[2,{id:2,state:'Waiting'}],[3,{id:3,state:'Waiting',exited:1}],[4,{id:4,state:'Working'}]]),need=sandbox.KrillMobile.needsYou({sessions,snapshot:{orchestration:{gates:[{status:'pending'}],questions:[{to:'user'},{to:'mobile'},{to:'coordinator'}]}}});assert.equal(need.total,5);assert.deepEqual([...need.sessions.map(s=>s.id)],[2,1]);}
{const lines=fs.readFileSync(path.join(assets,'app.js'),'utf8').split('\n'),timers=[],notice=new EventTarget();notice.hidden=true;notice.textContent='';
 const context=vm.createContext({notice,dialog:{open:false},t:s=>s,URLSearchParams,setTimeout:fn=>timers.push({fn}),clearTimeout:id=>{if(timers[id-1])timers[id-1].fn=()=>{};}});
 vm.runInContext(lines.find(l=>l.includes('let noticeTimer'))+lines.find(l=>l.includes('const pairingLink='))+'globalThis.T={toast,error,pairingLink};',context);const T=context.T;
 T.error(Error('RPC failed'));assert.equal(notice.hidden,false);assert.equal(notice.textContent,'RPC failed');T.error(Error('RPC failed'));timers[0].fn();assert.equal(notice.hidden,false);timers.at(-1).fn();assert.equal(notice.hidden,true);
 T.toast('Photo attached',3000);notice.dispatchEvent(new Event('click'));assert.equal(notice.hidden,true);
 assert.equal(T.pairingLink('#p=abc&key=def'),true);assert.equal(T.pairingLink('#pair=abc&key=def'),true);assert.equal(T.pairingLink('#r=rid'),true);assert.equal(T.pairingLink('#t=krill.example.com'),false);assert.equal(T.pairingLink('#/host/local/group/x/s/1'),false);assert.equal(T.pairingLink('#/pair-confirm'),false);assert.equal(T.pairingLink(''),false);}
console.log('PASS mobile screens: account usage/reset/status, Needs You, toast auto-hide and same-tab pairing link detection');
for(const name of ['index.html','app.js','app.css','i18n.js','manifest.json','icon.svg','icon-192.png','icon-512.png','icon-maskable-512.png','apple-touch-icon.png','crypto.js','storage.js','client.js','terminal.js','qr.js','sw.js','screens/bots.js','screens/chat.js','screens/home.js','screens/workspaces.js','screens/session.js','screens/details.js','screens/settings.js'])assert.deepEqual(zlib.gunzipSync(fs.readFileSync(path.join(assets,name+'.gz'))),fs.readFileSync(path.join(assets,name)));
const html=fs.readFileSync(path.join(assets,'index.html'),'utf8');let scriptAt=-1;for(const name of ['diagnostics.js','crypto.js','i18n.js','storage.js','client.js','updates.js','screens/home.js','screens/bots.js','app.js']){const at=html.indexOf('src="'+name+'" defer');assert(at>scriptAt,name);scriptAt=at;}assert(!html.includes('src="terminal.js" defer'),'terminal.js must be lazily loaded, not eagerly deferred in index.html');assert(html.includes('terminal.js'),'terminal.js remains in krill-update inventory');for(const name of ['crypto.js','i18n.js','storage.js','client.js','terminal.js','screens/home.js','screens/workspaces.js','screens/session.js','app.js'])assert(!fs.readFileSync(path.join(assets,name),'utf8').includes('innerHTML'),name);
{
 const appSrc=fs.readFileSync(path.join(assets,'app.js'),'utf8');
 const start=appSrc.indexOf(' const screenLoads='),end=appSrc.indexOf(' function render()',start);
 const appended=[];const M={screens:{bots(){}},chat:{mount(){}}};
 const ctx=vm.createContext({M,el:()=>({remove(){}}),document:{head:{append:s=>appended.push(s)}}});
 vm.runInContext(appSrc.slice(start,end)+'\nglobalThis.needed=neededScripts;globalThis.loadTerm=loadTerminal;',ctx);
 assert.deepEqual([...ctx.needed('bots',{})],[],'bots hub does not load terminal.js');
 assert.deepEqual([...ctx.needed('bots',{botId:'b1'})],[],'bot chat does not eagerly load terminal.js');
 assert(ctx.needed('session',{groupKey:'g',sessionId:1}).includes('terminal.js'),'session route loads terminal.js');
 assert(ctx.needed('settings',{subpage:'terminal'}).includes('terminal.js'),'terminal settings route loads terminal.js');
 const p1=ctx.loadTerm(),p2=ctx.loadTerm();
 assert.equal(p1,p2,'concurrent loadTerminal calls share one script tag');
 assert.equal(appended.length,1);assert.equal(appended[0].src,'terminal.js');
 appended[0].onload();
}
// Direct-origin offline shell service worker: v7 icon inventory, 5xx fallback, fetch timeout, push and notificationclick.
async function serviceWorkerTests(){
 const swSource=fs.readFileSync(path.join(assets,'sw.js'),'utf8');
 function swFixture(){
  const listeners=new Map(),stores=new Map(),signals=[],shown=[],opened=[],posted=[];let skipped=0,claimed=0,windows=[];
  const openStore=name=>{let map=stores.get(name);if(!map){map=new Map();stores.set(name,map);}return {async addAll(urls){for(const u of urls)map.set('https://desktop.tail123.ts.net:18449'+u,{status:200,ok:true,body:'precached:'+u,clone(){return {...this};}});},async match(key){return map.get(key)||undefined;},async put(key,res){map.set(key,res);}};};
  let responder=async url=>({status:200,ok:true,redirected:false,body:'live:'+url,clone(){return {...this};}});
  const loc=new URL('https://desktop.tail123.ts.net:18449/');
  const context=vm.createContext({
   URL,
   location:loc,
   AbortSignal:{timeout(ms){const s={timeoutMs:ms};signals.push(s);return s;}},
   caches:{async open(name){return openStore(name);},async keys(){return [...stores.keys()];},async delete(name){return stores.delete(name);}},
   fetch:(req,init)=>{signals.push({url:req.url,init});return responder(req.url,init);},
   self:{location:loc,addEventListener:(type,fn)=>listeners.set(type,fn),skipWaiting:async()=>{skipped++;},registration:{showNotification:async(title,opts)=>{shown.push({title,opts});}},clients:{claim:async()=>{claimed++;},matchAll:async()=>windows,openWindow:async url=>{opened.push(url);}}}
  });
  context.globalThis=context;
  vm.runInContext(swSource,context);
  return {stores,signals,shown,opened,posted,get skipped(){return skipped;},get claimed(){return claimed;},setResponder(fn){responder=fn;},setWindows(w){windows=w;},
   async install(){let p;listeners.get('install')({waitUntil:v=>{p=v;}});await p;},
   async activate(){let p;listeners.get('activate')({waitUntil:v=>{p=v;}});await p;},
   async get(pathname,method='GET',origin='https://desktop.tail123.ts.net:18449'){let p,bg;listeners.get('fetch')({request:{url:origin+pathname,method},respondWith:v=>{p=v;},waitUntil:v=>{bg=v;}});const res=p?await p:null;if(bg)await bg;return res;},
   async push(data){let p;listeners.get('push')({data,waitUntil:v=>{p=v;}});await p;},
   async click(notification){let p;listeners.get('notificationclick')({notification,waitUntil:v=>{p=v;}});await p;}
  };
 }
 const sw=swFixture();
 sw.stores.set('krill-direct-shell-v6',new Map([['https://desktop.tail123.ts.net:18449/',{status:200,body:'old'}]]));
 sw.stores.set('unrelated-cache',new Map([['k','v']]));
 await sw.install();
 assert(sw.stores.has('krill-direct-shell-v7'));
 assert.equal(sw.skipped,1);
 const cachedKeys=[...sw.stores.get('krill-direct-shell-v7').keys()];
 for(const icon of ['/icon.svg','/apple-touch-icon.png','/icon-192.png','/icon-512.png','/icon-maskable-512.png','/manifest.json','/'])assert(cachedKeys.includes('https://desktop.tail123.ts.net:18449'+icon),icon);
 await sw.activate();
 assert(!sw.stores.has('krill-direct-shell-v6'),'activate deletes prior v6 shell cache');
 assert(sw.stores.has('krill-direct-shell-v7'));
 assert(sw.stores.has('unrelated-cache'));
 assert.equal(sw.claimed,1);
 // SWR: first request returns cached shell immediately while background revalidation updates the cache.
 const firstShell=await sw.get('/');
 assert.equal(firstShell.body,'precached:/');
 const fetchCall=sw.signals.find(x=>x.url==='https://desktop.tail123.ts.net:18449/');
 assert.equal(fetchCall.init.cache,'no-store');
 assert.equal(fetchCall.init.signal.timeoutMs,3500);
 const refreshedShell=await sw.get('/');
 assert.equal(refreshedShell.body,'live:https://desktop.tail123.ts.net:18449/');
 // Upstream 502/503 during daemon restart keeps serving cached shell/icons without overwriting cache.
 for(const status of [502,503]){
  sw.setResponder(async()=>({status,ok:false,redirected:false,body:'proxy-error-'+status,clone(){return {...this};}}));
  assert.equal((await sw.get('/')).body,'live:https://desktop.tail123.ts.net:18449/');
  assert.equal((await sw.get('/apple-touch-icon.png')).body,'precached:/apple-touch-icon.png');
 }
 // If a shell entry is not yet cached, a 502 still returns the upstream response cleanly.
 sw.stores.get('krill-direct-shell-v7').delete('https://desktop.tail123.ts.net:18449/qr.js');
 assert.equal((await sw.get('/qr.js')).status,503);
 // Stalled fetch aborting via AbortSignal.timeout(3500) serves cached /app.js.
 sw.setResponder(async(_url,init)=>{assert.equal(init.signal.timeoutMs,3500);const err=new Error('The operation was aborted due to timeout');err.name='TimeoutError';throw err;});
 assert.equal((await sw.get('/app.js')).body,'precached:/app.js');
 // Auth URLs remain network-only on 200/502 and never overwrite SHELL cache.
 sw.setResponder(async()=>({status:200,ok:true,redirected:false,body:'auth-page'}));
 assert.equal((await sw.get('/?pair=abc&key=def')).body,'auth-page');
 assert.equal(sw.stores.get('krill-direct-shell-v7').get('https://desktop.tail123.ts.net:18449/').body,'live:https://desktop.tail123.ts.net:18449/');
 // Web Push event: JSON payload, missing/invalid payload fallbacks, and notificationclick deep-link routing.
 await sw.push({json:()=>({title:'Alpha Bot',body:'Deploy complete',tag:'bot_reply:b1:7',hash:'#/bots/b1/chat/7',category:'bot_reply',bot_id:'b1',session_id:7,ts:1700000000})});
 assert.deepEqual(JSON.parse(JSON.stringify(sw.shown.at(-1))),{title:'Alpha Bot',opts:{body:'Deploy complete',tag:'bot_reply:b1:7',renotify:true,icon:'/icon-192.png',badge:'/icon-192.png',data:{hash:'#/bots/b1/chat/7'}}});
 await sw.push(null);
 assert.equal(sw.shown.at(-1).title,'Krill');assert.equal(sw.shown.at(-1).opts.body,'');assert.equal(sw.shown.at(-1).opts.renotify,true);assert.equal(sw.shown.at(-1).opts.data.hash,'#/');assert(sw.shown.at(-1).opts.tag.length>0);
 await sw.push({json(){throw SyntaxError('bad json');},text:()=>'Plain alert text'});
 assert.equal(sw.shown.at(-1).title,'Krill');assert.equal(sw.shown.at(-1).opts.body,'Plain alert text');assert.equal(sw.shown.at(-1).opts.data.hash,'#/');
 await sw.push({json:()=>({title:'',body:'Needs you',hash:'/bots/b2/item/it-9',category:'bot_needs'})});
 assert.equal(sw.shown.at(-1).title,'Krill');assert.equal(sw.shown.at(-1).opts.tag,'krill:bot_needs');assert.equal(sw.shown.at(-1).opts.data.hash,'#/bots/b2/item/it-9');
 // notificationclick: focuses existing window and posts krill-navigate; focus() rejection still delivers krill-navigate; otherwise opens origin URL cleanly.
 let closed=0,focused=0;const msgs=[];
 sw.setWindows([{url:'https://desktop.tail123.ts.net:18449/',focused:false,async focus(){focused++;},postMessage:m=>msgs.push(m)}]);
 await sw.click({close(){closed++;},data:{hash:'#/bots/b1/chat/7'}});
 assert.equal(closed,1);assert.equal(focused,1);assert.deepEqual(JSON.parse(JSON.stringify(msgs)),[{type:'krill-navigate',hash:'#/bots/b1/chat/7'}]);assert.equal(sw.opened.length,0);
 sw.setWindows([{url:'https://desktop.tail123.ts.net:18449/',focused:false,async focus(){throw Error('NotAllowedError');},postMessage:m=>msgs.push(m)}]);
 await sw.click({close(){closed++;},data:{hash:'#/bots/b1/item/it-3'}});
 assert.deepEqual(JSON.parse(JSON.stringify(msgs.at(-1))),{type:'krill-navigate',hash:'#/bots/b1/item/it-3'},'focus() rejection must still deliver krill-navigate');
 sw.setWindows([]);
 await sw.click({close(){closed++;},data:{hash:'#/bots/b2/item/it-9'}});
 await sw.click({close(){closed++;},data:{hash:'#/session/42'}});
 await sw.click({close(){closed++;},data:{hash:'https://evil.test/phish'}});
 await sw.click({close(){closed++;},data:{}});
 assert.deepEqual(sw.opened,['https://desktop.tail123.ts.net:18449/#/bots/b2/item/it-9','https://desktop.tail123.ts.net:18449/#/session/42','https://desktop.tail123.ts.net:18449/#/https://evil.test/phish','https://desktop.tail123.ts.net:18449/#/']);
 // Production Cloudflare Pages /sw.js (when present in local checkout) must also handle push & notificationclick.
 const cloudSwPath=path.resolve(__dirname,'../../../cloud/mobile/public/sw.js');
 if(fs.existsSync(cloudSwPath)){
  const cloudSource=fs.readFileSync(cloudSwPath,'utf8'),cListeners=new Map(),cShown=[],cOpened=[],cMsgs=[];let cWindows=[];
  const cLoc=new URL('https://krill-mobile.pages.dev/');
  const cCtx=vm.createContext({URL,location:cLoc,caches:{async open(){return {async match(){},async put(){}};},async keys(){return [];},async delete(){return true;}},fetch:async()=>({ok:true,redirected:false,clone(){return this;}}),self:{location:cLoc,addEventListener:(t,fn)=>cListeners.set(t,fn),skipWaiting:async()=>{},registration:{showNotification:async(title,opts)=>cShown.push({title,opts})},clients:{claim:async()=>{},matchAll:async()=>cWindows,openWindow:async u=>cOpened.push(u)}}});
  cCtx.globalThis=cCtx;vm.runInContext(cloudSource,cCtx);
  assert(cListeners.has('push'),'cloud/mobile/public/sw.js missing push listener');
  assert(cListeners.has('notificationclick'),'cloud/mobile/public/sw.js missing notificationclick listener');
  let p;cListeners.get('push')({data:{json:()=>({title:'Pages Bot',body:'Ready',tag:'bot_reply:b1:9',hash:'#/bots/b1/chat/9'})},waitUntil:v=>{p=v;}});await p;
  assert.deepEqual(JSON.parse(JSON.stringify(cShown.at(-1))),{title:'Pages Bot',opts:{body:'Ready',tag:'bot_reply:b1:9',renotify:true,icon:'/icon-192.png',badge:'/icon-192.png',data:{hash:'#/bots/b1/chat/9'}}});
  cWindows=[{url:'https://krill-mobile.pages.dev/m/0123456789abcdef/',focused:false,async focus(){throw Error('blocked');},postMessage:m=>cMsgs.push(m)}];
  cListeners.get('notificationclick')({notification:{close(){},data:{hash:'#/bots/b1/chat/9'}},waitUntil:v=>{p=v;}});await p;
  assert.deepEqual(JSON.parse(JSON.stringify(cMsgs)),[{type:'krill-navigate',hash:'#/bots/b1/chat/9'}]);
  cWindows=[];
  cListeners.get('notificationclick')({notification:{close(){},data:{hash:'/bots/b2/item/it-4'}},waitUntil:v=>{p=v;}});await p;
  assert.deepEqual(cOpened,['https://krill-mobile.pages.dev/#/bots/b2/item/it-4']);
 }
 console.log('PASS service worker v7: SWR cached hit + background 3500ms refresh, 5xx/timeout cache preservation, auth bypass, push fallback and notificationclick routing');
}
// Fixed-origin bootstrap and transport, with real crypto and deterministic sockets.
async function fixedOriginTests(){
 const hash='0123456789abcdef',rid='a'.repeat(32),saved={device_id:'saved',credential:'ab'.repeat(32),rid,hash};
 const source=fs.readFileSync(path.join(assets,'client.js'),'utf8');
 function fixture(href,credential=saved,found={relay:true,hash},{serviceWorker=true}={}){
  const location=new URL(href),values=new Map(credential?[['krill-mobile-v2',JSON.stringify(credential)]]:[]),requests=[],registrations=[],sockets=[],timers=new Map(),redirects=[];let id=0,now=Date.now();
  location.replace=href=>redirects.push(href);
  class FakeDate extends Date{static now(){return now;}}
  class Socket extends EventTarget{
   constructor(url){super();this.url=url;this.sent=[];sockets.push(this);}
   send(bytes){this.sent.push(bytes);}
   emit(type,data){const e=new Event(type);if(type==='message')e.data=data;if(type==='close')e.code=data;this.dispatchEvent(e);}
   close(){if(this.closed)return;this.closed=true;this.emit('close',1006);}
  }
  const context={AbortController,TextEncoder,TextDecoder,Uint8Array,DataView,BigInt,URL,URLSearchParams,Date:FakeDate,location,history:{replaceState(a,b,url){location.href=new URL(url,location).href;}},navigator:serviceWorker?{serviceWorker:{register:url=>{registrations.push(url);return Promise.resolve();}}}:{},localStorage:{getItem:key=>values.get(key),setItem:(key,value)=>values.set(key,value)},fetch:async(url,options)=>{requests.push({url,options});return {ok:true,json:async()=>found};},setTimeout:(fn,ms)=>{timers.set(++id,{fn,ms});return id;},clearTimeout:id=>timers.delete(id),crypto:{getRandomValues:bytes=>bytes.fill(1)},WebSocket:Socket,MkCrypto:C};
  vm.createContext(context);vm.runInContext(source,context);const endpoint=context.KrillMobile.transport.bootstrap();
  return {context,endpoint,location,values,requests,registrations,sockets,timers,redirects,advance:ms=>{now+=ms;},stored:()=>JSON.parse(values.get('krill-mobile-v2'))};
 }
 const flush=async()=>{for(let n=0;n<25;n++)await Promise.resolve();};
 const fixed=`https://krill-mobile.pages.dev/m/${hash}/`;
 let f=fixture(fixed+`?session=7&pair=query&key=query&r=evil#pair=ticket&key=secret&r=${rid}`);
 assert.equal(f.endpoint.credentials.device_id,'saved');assert.equal(f.endpoint.pair,null);assert(f.endpoint.initialRouteLink);assert.equal(f.location.href,fixed+'?session=7');assert.deepEqual(f.registrations,['/sw.js']);assert.equal(f.endpoint.socketUrl(),`wss://krill-mobile.pages.dev/r/${rid}?v=${hash}`);
 for(const compact of ['!', 'a'.repeat(42), 'a'.repeat(44), 'A'.repeat(42)+'B', 'A'.repeat(40000)]) {
  f=fixture(fixed+'#p='+compact+'&key=secret');assert.equal(f.endpoint.pair,null);assert(f.endpoint.pairingError);assert.equal(f.location.hash,'');assert.equal(f.endpoint.credentials.device_id,'saved');
  assert.throws(()=>f.endpoint.adopt(fixed+'#p='+compact+'&key=secret&r='+rid),/Not a Krill pairing code/);
 }
 f=fixture(fixed+'#pair=ab&p='+'A'.repeat(43)+'&key=secret');assert.equal(f.endpoint.pair,null);assert.equal(f.location.hash,'');assert(f.endpoint.pairingError);
 f=fixture(fixed+'#p='+Buffer.alloc(32,7).toString('base64url')+'&key=secret&d=desktop.tail123.ts.net:18449',null);assert.equal(f.endpoint.pair.ticket,'07'.repeat(32));assert.equal(f.location.hash,'');assert.equal(f.endpoint.socketUrl(),'wss://desktop.tail123.ts.net:18449/ws');
 for(const fragment of ['#r=forged','#pair=only&r=forged','#key=only&r=forged']){
  f=fixture(fixed+fragment);assert.equal(f.endpoint.pair,null);assert.equal(f.endpoint.socketUrl(),`wss://krill-mobile.pages.dev/r/${rid}?v=${hash}`);await f.endpoint.locate();assert.equal(f.requests[0].url,'/r/'+rid);
 }
 f=fixture(fixed+'?pair=query&key=query&r=forged');assert.equal(f.endpoint.pair,null);assert.equal(f.endpoint.socketUrl(),`wss://krill-mobile.pages.dev/r/${rid}?v=${hash}`);assert.equal(f.location.search,'');
 // Browsers expose service workers on HTTP loopback, but not ordinary insecure LAN origins.
 f=fixture('http://127.0.0.1:1234/#pair=ticket&key=secret');assert.equal(f.endpoint.socketUrl(),'ws://127.0.0.1:1234/ws');assert.deepEqual(f.registrations,['/sw.js']);
 f=fixture('http://192.0.2.1:1234/#pair=ticket&key=secret',null,undefined,{serviceWorker:false});assert.equal(f.endpoint.socketUrl(),'ws://192.0.2.1:1234/ws');assert.deepEqual(f.registrations,[]);
 // Home Screen install link: pairs an empty store once; relaunches with the same start URL keep the saved device.
 f=fixture(fixed+`#pair=ticket&key=secret&r=${rid}&install=1`,null);assert.equal(f.endpoint.pair.ticket,'ticket');assert.equal(f.location.href,fixed);
 f=fixture(fixed+`#pair=ticket&key=secret&r=${rid}&install=1`);assert.equal(f.endpoint.pair,null);assert.deepEqual({...f.endpoint.credentials},saved);assert.equal(f.location.href,fixed);
 f=fixture(fixed+'#pair=ticket&key=secret&r=bad');assert.throws(()=>f.endpoint.socketUrl(),/fresh QR/);
 for(const found of [{url:'https://evil.test',hash},{url:'https://krill.example.com',hash},{relay:true,hash:'../evil'},{relay:true,hash:'ABCDEF0123456789'},{relay:true,hash:1234567890123456}]){
  f=fixture(fixed,saved,found);assert.equal(await f.endpoint.locate(),false);assert.deepEqual(f.stored(),saved);assert.equal(f.endpoint.socketUrl(),`wss://krill-mobile.pages.dev/r/${rid}?v=${hash}`);assert.deepEqual(f.redirects,[]);
 }
 // A pre-open failure locates the relay; an unchanged endpoint backs off.
 f=fixture(fixed);let t=f.context.KrillMobile.transport.create({endpoint:f.endpoint,credentials:f.endpoint.credentials});
 t.connect();await flush();f.sockets[0].emit('error');await flush();assert.equal(f.requests.length,1);assert.equal(f.requests[0].options.cache,'no-store');assert.equal(f.timers.size,1);assert.equal([...f.timers.values()][0].ms,1000);t.close();
 f=fixture(fixed+'?session=7#/host/local',saved,{relay:true,hash:'fedcba9876543210'});t=f.context.KrillMobile.transport.create({endpoint:f.endpoint,credentials:f.endpoint.credentials});t.connect();await flush();f.sockets[0].emit('error');await flush();assert.deepEqual(f.redirects,['/m/fedcba9876543210/?session=7#/host/local']);assert.equal(f.timers.size,0);t.close();
 f=fixture(fixed);t=f.context.KrillMobile.transport.create({endpoint:f.endpoint,credentials:f.endpoint.credentials});t.connect();await flush();f.sockets[0].emit('open');f.sockets[0].emit('close',1008);await flush();assert.equal(f.requests.length,0);assert.equal(f.timers.size,0);assert.equal(t.blocked,true);t.close();
 // Returning to the app (visibilitychange/pageshow/online → resume) reconnects at once instead of waiting out the backoff.
 f=fixture(fixed);t=f.context.KrillMobile.transport.create({endpoint:f.endpoint,credentials:f.endpoint.credentials});t.connect();await flush();f.sockets[0].emit('error');await flush();assert.equal(f.sockets.length,1);assert.equal(t.blocked,false);t.resume();await flush();assert.equal(f.sockets.length,2);t.close();
 // Authentication saves endpoint metadata, and terminal sockets share the main URL.
 f=fixture(fixed+`#pair=ticket&key=${Buffer.alloc(32).toString('base64url')}&r=${rid}`,null);
 let authenticated;t=f.context.KrillMobile.transport.create({endpoint:f.endpoint,pair:f.endpoint.pair,onAuthenticated:auth=>{authenticated=auth;f.context.localStorage.setItem('krill-mobile-v2',JSON.stringify(auth));}});
 t.connect();await flush();const socket=f.sockets[0];socket.emit('open');socket.emit('message',JSON.stringify({version:2,challenge:'bc'.repeat(32)}));await flush();
 const server=new C.Channel(new Uint8Array(32),C.concat(C.unhex('bc'.repeat(32)),new Uint8Array(32).fill(1)),false);
 socket.emit('message',server.seal(new TextEncoder().encode(JSON.stringify({device_id:'new-device',credential:'cd'.repeat(32)}))));socket.emit('message',server.seal(frame(1,Buffer.concat([v(1),v(1),v(0)]))));await flush();
 socket.emit('message',server.seal(frame(0x65,Buffer.concat([v(6),string(JSON.stringify({ok:true,data:{sessions:[]}}))]))));await flush();assert(t.ready);assert.equal(authenticated.rid,rid);assert.equal(authenticated.hash,hash);assert.equal(f.stored().credential,'cd'.repeat(32));const terminal=t.terminalConnect();assert.equal(terminal.socket.url,socket.url);assert.equal(terminal.credentials.rid,rid);
 // Back from a long background the open socket is asked once (probe deadline) instead of dropped; a new network reconnects at once.
 {t.resume(true);await flush();assert(!socket.closed,'the open control socket is kept');const n=f.sockets.length;t.resume('network');await flush();assert(f.sockets.length>n);assert.equal(f.sockets.at(-1).url,socket.url);assert(socket.closed);}t.close();
 // A hung connection handshake gives up after 20 s, so locate/fallback and retry run instead of waiting out the TCP timeout.
 f=fixture(fixed);t=f.context.KrillMobile.transport.create({endpoint:f.endpoint,credentials:f.endpoint.credentials});t.connect();await flush();{const guard=[...f.timers.values()].find(x=>x.ms===20000);assert(guard);f.advance(guard.ms);guard.fn();await flush();assert(f.sockets[0].closed);assert.equal(f.requests.length,1);assert([...f.timers.values()].some(x=>x.ms===1000));}t.close();
 // In-app QR scan (endpoint.adopt): r pairs in place; a Named Tunnel origin, another app version or LAN origin opens the link; a LAN code in the fixed app says what to do.
 {const key=Buffer.alloc(32).toString('base64url'),other='b'.repeat(32);f=fixture(fixed);const next=f.endpoint.adopt(`https://elsewhere.example/m/${hash}/#pair=ab12&key=${key}&r=${other}`);assert.equal(f.endpoint.socketUrl(),`wss://krill-mobile.pages.dev/r/${rid}?v=${hash}`);next.use();assert.equal(next.ticket,'ab12');assert.equal(next.secret,key);assert.equal(f.endpoint.socketUrl(),`wss://krill-mobile.pages.dev/r/${other}?v=${hash}`);
  f=fixture(fixed);assert.equal(f.endpoint.adopt(`https://krill.example.com/#pair=ab12&key=${key}`),null);
  f=fixture(fixed,null);f.endpoint.adopt(`${fixed}#pair=ab12&key=${key}&r=${other}`).use();assert.equal(f.endpoint.socketUrl(),`wss://krill-mobile.pages.dev/r/${other}?v=${hash}`);
  assert.equal(f.endpoint.adopt(`https://krill-mobile.pages.dev/m/fedcba9876543210/#pair=ab12&key=${key}&r=${rid}`),null);assert.throws(()=>f.endpoint.adopt(`http://192.168.0.5:52931/#pair=ab12&key=${key}`),/older Tailscale address/);
  for(const bad of ['hello','https://example.com/','https://example.com/#pair=zz&key=k',`javascript:x#pair=ab&key=${key}`])assert.throws(()=>f.endpoint.adopt(bad),/Not a Krill pairing code/);
  f=fixture('http://127.0.0.1:1234/');assert.equal(f.endpoint.adopt(`http://127.0.0.1:1234/#pair=ab12&key=${key}`).secret,key);assert.equal(f.endpoint.adopt(`http://10.0.0.2:1234/#pair=ab12&key=${key}`),null);}
 // A relay pairing code dials the relay socket.
 f=fixture(fixed+`#pair=ticket&key=${Buffer.alloc(32).toString('base64url')}&r=${rid}`,null);
 assert.equal(f.endpoint.socketUrl(),`wss://krill-mobile.pages.dev/r/${rid}?v=${hash}`);
 console.log('PASS fixed-origin fragment cleanup, saved destination protection, rid/hash persistence, DO WS relay, shared socket URLs, strict rendezvous validation, hash redirect and pre-open retry');
}
// Cross-language fixed screen fixtures: wide Hangul, combining ZWJ, colors and scroll ops.
const T=sandbox.MkTerminalCodec,model={};
T.update(Buffer.from('3000000021ac02f0a204010400501801030203020161000000000003ed959c0103e2808d01090201020302ff0080e80503030201','hex').subarray(5),model);
assert.equal(model.cols,80);assert.equal(model.lines,24);assert.equal(model.rows[3][0].ch,'a');assert.equal(model.rows[3][1].ch,'한');assert.equal(model.rows[3][1].zero,'\u200d');assert.equal(model.cursor.column,2);
const historyFixture=T.history(Buffer.from('100000002609e807030a02010178000000000000','hex').subarray(5));assert.equal(historyFixture.total,1000);assert.equal(historyFixture.pages,3);assert.equal(historyFixture.rows[0][0].ch,'x');
const before=model.rows[3];T.update(Buffer.concat([v(301),v(70000),v(1),v(1),v(1),v(2)]),model);assert.equal(model.rows[2],before);
for(let n=0;n<128;n++){const bytes=crypto.randomBytes(n);try{T.update(bytes,{cols:80,lines:24,rows:Array.from({length:24},()=>[])});}catch{}try{T.history(bytes);}catch{}}
assert.equal(sandbox.KrillMobile.terminal.keys.length,24);
if(unitOnly){(async()=>{await serviceWorkerTests();await fixedOriginTests();console.log('PASS mobile_pwa unit-only suite');})().catch(error=>{console.error(error.stack);process.exitCode=1;});return;}
const dir=fs.mkdtempSync('/tmp/m9pwa-'),repo=path.join(dir,'repo'),home=path.join(dir,'home'),profile=path.join(dir,'account');
fs.mkdirSync(repo);fs.mkdirSync(home);fs.mkdirSync(profile);fs.mkdirSync(path.join(dir,'paste'),{mode:0o700});
const env={...process.env,KRILL_TEST_OFFLINE:'1',KRILL_TELEMETRY_DISABLED:'1',KRILL_ERROR_REPORTING_DISABLED:'1',KRILL_STATE_DIR:dir,HOME:home,CLAUDE_CONFIG_DIR:path.join(home,'.claude'),CODEX_HOME:path.join(home,'.codex'),TMPDIR:path.join(dir,'paste')};
const log=fs.openSync(path.join(dir,'holder.log'),'a');let holder,daemon=0,phone,other,files=[];
const deadline=setTimeout(()=>{console.error('PWA E2E deadline exceeded');cleanup();process.exit(1);},150_000);
function cli(args){return execFileSync(mk,args,{env,encoding:'utf8',timeout:20000,stdio:['ignore','pipe','pipe']}).trim();}
function jsonCli(args){return JSON.parse(cli([...args,'--json']));}
function git(args){return execFileSync('git',args,{cwd:repo,env,encoding:'utf8'}).trim();}
function v(value){let n=BigInt(value),out=[];do{let b=Number(n&127n);n>>=7n;out.push(b|(n?128:0));}while(n);return Buffer.from(out);}
function string(s){const bytes=Buffer.from(s);return Buffer.concat([v(bytes.length),bytes]);}
function frame(k,body){const h=Buffer.alloc(5);h.writeUInt32LE(body.length+1);h[4]=k;return Buffer.concat([h,body]);}
function reader(bytes){let at=0;return{u(){let n=0n,shift=0n;for(;;){const b=bytes[at++];n|=BigInt(b&127)<<shift;if(!(b&128))return n;shift+=7n;}},text(){const n=Number(this.u()),s=bytes.subarray(at,at+n).toString();at+=n;return s;}};}
async function until(fn){const end=Date.now()+15000;while(Date.now()<end){try{const value=await fn();if(value)return value;}catch{}await new Promise(r=>setTimeout(r,30));}throw Error('condition timed out');}
function cleanup(){clearTimeout(deadline);phone?.socket.close();other?.socket.close();if(holder){try{const list=cli(['ls']).split('\n');for(const line of list){const id=line.split('\t')[0];if(/^\d+$/.test(id))cli(['kill',id]);}}catch{}holder.kill('SIGKILL');}if(daemon)try{process.kill(daemon,'SIGKILL');}catch{}for(const f of files)try{fs.unlinkSync(f);}catch{}fs.closeSync(log);fs.rmSync(dir,{recursive:true,force:true,maxRetries:5,retryDelay:100});}
async function connect(url,credential){
 const u=new URL(url),socket=new WebSocket(`ws://${u.host}/ws`);socket.binaryType='arraybuffer';const messages=[],waiting=[];let failure;
 socket.addEventListener('message',e=>{const w=waiting.shift();if(w)w.resolve(e.data);else messages.push(e.data);});
 socket.addEventListener('close',()=>{failure=Error('WS closed');for(const w of waiting.splice(0))w.reject(failure);});
 const next=()=>messages.length?Promise.resolve(messages.shift()):failure?Promise.reject(failure):new Promise((resolve,reject)=>waiting.push({resolve,reject}));
 await new Promise((resolve,reject)=>{socket.addEventListener('open',resolve,{once:true});socket.addEventListener('error',reject,{once:true});});
 const challenge=JSON.parse(await next()),nonce=crypto.randomBytes(32),secret=credential?C.sha256(C.unhex(credential.credential)):C.unbase64(new URLSearchParams(u.hash.slice(1)).get('key'));
 const channel=new C.Channel(secret,C.concat(C.unhex(challenge.challenge),nonce));
 socket.send(JSON.stringify({token:credential?null:new URLSearchParams(u.hash.slice(1)).get('pair'),device_id:credential?credential.device_id:null,client_nonce:nonce.toString('hex')}));
 socket.send(channel.seal(new TextEncoder().encode('{"label":"Non-secure HTTP test"}')));
 const authenticated=JSON.parse(new TextDecoder().decode(channel.open(await next()))),hello=Buffer.from(channel.open(await next())),r=reader(hello.subarray(5));r.u();r.u();const features=r.u();r.text();daemon=Number(r.u());
 socket.send(channel.seal(frame(2,Buffer.concat([v(1),v(1),v(features),v(0),string('pure-js-e2e')]))));
 let serial=Promise.resolve();
 return{socket,authenticated,async rpc(request){const operation=serial.then(async()=>{socket.send(channel.seal(frame(0x45,Buffer.concat([v(7),string(JSON.stringify(request))]))));const bytes=Buffer.from(channel.open(await next()));assert.equal(bytes[4],0x65);const r=reader(bytes.subarray(5));assert.equal(r.u(),6n);const response=JSON.parse(r.text());if(!response.ok)throw Error(`${request.action}: ${response.error}`);return response.data;});serial=operation.catch(()=>{});return operation;}};
}
(async()=>{
 try {
  await serviceWorkerTests();
  await fixedOriginTests();
  await require('./mobile_session.cjs').main();
  git(['init','-b','mobile-test']);git(['config','user.email','test@example.invalid']);git(['config','user.name','M9 test']);fs.writeFileSync(path.join(repo,'example.txt'),'before\n');git(['add','.']);git(['commit','-m','fixture']);fs.appendFileSync(path.join(repo,'example.txt'),'after\n');
  fs.writeFileSync(path.join(profile,'statusline_cache.json'),JSON.stringify({five_hour:{utilization:23,resets_at:new Date(Date.now()+5*3600000+600000).toISOString()},seven_day:{utilization:47,resets_at:new Date(Date.now()+7*86400000+3600000).toISOString()}}));
  fs.writeFileSync(path.join(dir,'accounts.toml'),`direct_usage = false\n[active]\nclaude = "claude-host"\n[[accounts]]\nid = "mobile-test-account"\nprovider = "claude"\nlabel = "Mobile fixture"\nprofile_dir = ${JSON.stringify(profile)}\n`);
  const turnHook=path.join(dir,'agent-turn.json');fs.writeFileSync(turnHook,JSON.stringify({hook_event_name:'UserPromptSubmit'}));
  const quote=s=>"'"+s.replaceAll("'","'\\''")+"'";
  const mockAgent=`stty -echo; printf 'mock-agent-ready\\n> '; while IFS= read -r line; do printf '%s\\n' "$line"; ${quote(mk)} hook claude < ${quote(turnHook)}; done`;
  fs.writeFileSync(path.join(dir,'agents.toml'),['codex','claude'].map(agent=>`[agent.${agent}]\nname = "Mock ${agent}"\nlaunch = ["/bin/sh", "-c", ${JSON.stringify(mockAgent)}]\n`).join(''));
  const chatTranscript=path.join(dir,'mobile-chat.jsonl');
  fs.writeFileSync(chatTranscript,Array.from({length:1050},(_,i)=>JSON.stringify({type:'assistant',message:{role:'assistant',model:'claude-fixture',content:`MOBILE CHAT ${i}`}})+'\n').join(''));
  fs.writeFileSync(path.join(dir,'waiting.json'),JSON.stringify({hook_event_name:'PermissionRequest',session_id:'mobile-chat',transcript_path:chatTranscript}));
  holder=spawn(path.join(bin,'krill-holder'),[daemonBin,path.join(dir,'run/krilld.sock')],{env,stdio:['ignore',log,log]});await until(()=>fs.existsSync(path.join(dir,'run/krilld.sock')));
  daemon=await new Promise((resolve,reject)=>{const socket=net.createConnection(path.join(dir,'run/krilld.sock'));let bytes=Buffer.alloc(0);socket.setTimeout(5000,()=>socket.destroy(Error('hello timeout')));socket.on('error',reject);socket.on('data',part=>{bytes=Buffer.concat([bytes,part]);if(bytes.length>=4&&bytes.length>=4+bytes.readUInt32LE()){const r=reader(bytes.subarray(5));r.u();r.u();r.u();r.text();resolve(Number(r.u()));socket.destroy();}});});
  const shell=`stty -echo; sleep 0.15; '${mk}' hook claude <'${dir}/waiting.json' >/dev/null; printf 'READY\\n'; while IFS= read -r line; do printf 'got:%s\\n' "$line"; done`;
  const session=Number(cli(['new','--cwd',repo,'--','/bin/sh','-c',shell]));await until(()=>cli(['read',String(session)]).includes('READY'));
  for(const [file,content] of [['.claude/skills/mobile-check/SKILL.md','---\nname: mobile-check\ndescription: Project verification 한국어\n---\nPrivate instructions'],['.agents/skills/codex-only/SKILL.md','---\nname: codex-only\ndescription: Shared agent skill\n---'],['.claude/commands/mobile-review.md','---\ndescription: Review mobile changes\n---']]){const filePath=path.join(repo,file);fs.mkdirSync(path.dirname(filePath),{recursive:true});fs.writeFileSync(filePath,content);}
  fs.appendFileSync(path.join(repo,'.git/info/exclude'),'\n.agents/\n.claude/\n');
  const globalCommand=path.join(home,'.claude/commands/mobile-global.md');fs.mkdirSync(path.dirname(globalCommand),{recursive:true});fs.writeFileSync(globalCommand,'---\ndescription: Global mobile command\n---');
  const run=jsonCli(['orchestration','run-create','--title','Mobile run']);const runId=run.id||run.run_id||run.run?.id;assert(runId,JSON.stringify(run));
  const task=jsonCli(['orchestration','task-create','--run',runId,'--title','Mobile task']);
  const question=jsonCli(['orchestration','ask','--from','mobile-worker','--to','user','--run',runId,'--question','Proceed with fixture?']);
  const internalQuestion=jsonCli(['orchestration','ask','--from','mobile-worker','--to','coordinator','--run',runId,'--question','Internal fixture question']);
  const gate=jsonCli(['orchestration','gate-create','--from','test-worker','--question','Deploy fixture?','--options','Approve,Deny','--run',runId]);const gateId=gate.id||gate.gate_id;assert(gateId,JSON.stringify(gate));
  const offer=jsonCli(['mobile','pair','--address',keep?(process.env.M9_BROWSER_ADDRESS||'127.0.0.1:0'):'127.0.0.1:0']);const url=offer.PairingOffer.url,base=new URL(url).origin;
  for(const name of ['/','/app.js','/app.css','/i18n.js','/qr.js','/sw.js','/crypto.js','/client.js','/terminal.js','/screens/bots.js','/screens/home.js','/screens/workspaces.js','/screens/chat.js','/screens/session.js','/screens/details.js','/screens/settings.js','/manifest.json','/icon.svg','/icon-192.png','/icon-512.png','/icon-maskable-512.png','/apple-touch-icon.png']){const response=await fetch(base+name);assert.equal(response.status,200);assert.equal(response.headers.get('content-encoding'),'gzip');assert.deepEqual(Buffer.from(await response.arrayBuffer()),process.env.M9_SERVED_ASSET_REV?execFileSync('git',['show',`${process.env.M9_SERVED_ASSET_REV}:crates/krilld/src/mobile/assets/${name==='/'?'index.html':name.slice(1)}`]):fs.readFileSync(path.join(assets,name==='/'?'index.html':name.slice(1))));}
  if(keep){let terminalSession=null;const extraSessions=[];if(process.env.M9_UI_QA){
    const worktree=path.join(dir,'feature-worktree'),second=path.join(dir,'api'),outside=path.join(dir,'notes');
    git(['worktree','add','-b','feature/mobile',worktree]);fs.mkdirSync(second);fs.mkdirSync(outside);
    execFileSync('git',['init','-b','main'],{cwd:second,env});execFileSync('git',['-c','user.name=Fixture','-c','user.email=fixture@example.invalid','commit','--allow-empty','-m','initial'],{cwd:second,env});
    for(const cwd of [repo,worktree,second,outside])extraSessions.push(Number(cli(['new','--cwd',cwd,'--','/bin/sh','-c',"printf 'SHELL READY\\n'; exec /bin/cat"])));
  }if(process.env.M9_LIVE_QA){
    const generator=path.join(dir,'terminal.py');
    fs.writeFileSync(generator,`import os, sys, tty, termios, fcntl, struct\nfor i in range(20000):\n print('%06d history 한글 ' % i + 'x'*110, flush=True)\nprint('\\x1b[31mLIVE RED\\x1b[0m 한글 e\\u0301', flush=True)\ntty.setraw(0)\nwhile True:\n data=os.read(0,4096)\n if not data: break\n rows,cols,_,_=struct.unpack('HHHH',fcntl.ioctl(0,termios.TIOCGWINSZ,b'\\0'*8))\n os.write(1,('\\r\\nKEYS:'+data.hex()+' SIZE:%dx%d\\r\\n'%(cols,rows)).encode())\n`);
    terminalSession=Number(cli(['new','--cwd',repo,'--','/usr/bin/python3','-u',generator]));
    for(let i=0;i<7;i++)cli(['new','--cwd',repo,'--','/bin/sh','-c',"printf 'IDLE\\n'; exec /bin/cat"]);
    await until(()=>cli(['read',String(terminalSession)]).includes('LIVE RED'));
  }clearTimeout(deadline);fs.writeFileSync(metadata,JSON.stringify({dir,repo,url,session,terminalSession,extraSessions,base,daemon,gateId,profile}));console.log('Browser fixture ready');await new Promise(r=>process.once('SIGTERM',r));return;}
  phone=await connect(url);
  // Git metadata is filled asynchronously; an immediate snapshot may legitimately
  // omit it while the bounded background probe is still running.
  const data=await until(async()=>{const snapshot=await phone.rpc({action:'snapshot'}),card=snapshot.sessions.find(s=>s.id===session);return card?.branch==='mobile-test'&&card.added===1?snapshot:null;});
  const same=await phone.rpc({action:'snapshot',since:data.etag});assert.deepEqual(same,{unchanged:true,etag:data.etag});const card=data.sessions.find(s=>s.id===session);assert(card);assert.equal(card.state,'Waiting');assert.equal(card.branch,'mobile-test');assert.equal(card.added,1);assert(card.lines.some(l=>l.includes('READY')));assert(data.orchestration.gates.some(g=>g.id===gateId));assert(data.orchestration.tasks.length>=1);assert(data.orchestration.questions.some(q=>q.id===question.id));assert(!data.orchestration.questions.some(q=>q.id===internalQuestion.id));
  const commandCatalog=await phone.rpc({action:'command_catalog',session});assert.equal(commandCatalog.agent,'claude');assert(commandCatalog.items.some(c=>c.text==='/mobile-check'&&c.scope==='Project'));assert(commandCatalog.items.some(c=>c.text==='/mobile-review'&&c.kind==='Command'));assert(commandCatalog.items.some(c=>c.text==='/mobile-global'&&c.scope==='Global'));assert(!commandCatalog.items.some(c=>c.text==='/codex-only'));assert(!JSON.stringify(commandCatalog).includes('Private instructions'));
  await assert.rejects(phone.rpc({action:'command_catalog',session:999999999}));await assert.rejects(phone.rpc({action:'command_catalog',session,cwd:'/tmp/forged'}));
  assert.equal(data.capabilities.command_catalog,true);
  assert.equal(data.capabilities.mention_files,true);
  const mentionDir=path.join(repo,'src');fs.mkdirSync(mentionDir,{recursive:true});
  fs.writeFileSync(path.join(mentionDir,'한글 file.rs'),'PRIVATE FILE CONTENT');
  fs.writeFileSync(path.join(mentionDir,'\u1107\u1169\u1100\u1169\u1109\u1165.hwpx'),'PRIVATE HWPX CONTENT');
  fs.writeFileSync(path.join(repo,'.env'),'PRIVATE ENV CONTENT');
  const outsideMention=path.join(dir,'outside-mention');fs.mkdirSync(outsideMention);fs.writeFileSync(path.join(outsideMention,'outside-only.txt'),'OUTSIDE CONTENT');
  fs.symlinkSync(outsideMention,path.join(mentionDir,'outside-link'));
  const mentions=await phone.rpc({action:'mention_files',session,query:'한글'});
  assert(mentions.items.some(item=>item.path==='src/한글 file.rs'));
  const nfdMentions=await phone.rpc({action:'mention_files',session,query:'보고서'});
  assert(nfdMentions.items.some(item=>item.path.normalize('NFC')==='src/보고서.hwpx'));
  assert(!JSON.stringify(mentions).includes('PRIVATE FILE CONTENT'));
  const outsideFiles=await phone.rpc({action:'mention_files',session,query:'outside-only'});assert.equal(outsideFiles.items.length,0);
  const envFiles=await phone.rpc({action:'mention_files',session,query:'.env'});assert(!envFiles.items.some(item=>item.path==='.env'));
  await assert.rejects(phone.rpc({action:'mention_files',session:999999999,query:'example'}));
  await assert.rejects(phone.rpc({action:'mention_files',session,query:'example',cwd:outsideMention}));
  console.log('PASS real daemon file mentions: selected workspace, Korean/spaced relative paths, metadata only, hidden secret/symlink exclusion and forged target rejection');
  assert.equal(data.capabilities.composer_models,true);
  const modelScreen=cli(['read',String(session)]),modelCatalog=await phone.rpc({action:'composer_models',session});
  assert.equal(modelCatalog.agent,'claude');assert.equal(modelCatalog.supported,false,'a hook name alone cannot authorize model control for a mock shell');
  assert.equal(modelCatalog.current,null);assert.equal(cli(['read',String(session)]),modelScreen,'model discovery must not type into the session');
  for(const request of [{session:999999999,model:'opus'},{session,model:'bad\ncommand'},{session,model:'../../forged'},{session,model:'opus',cwd:outsideMention}])await assert.rejects(phone.rpc({action:'set_model',...request}));
  assert.equal(cli(['read',String(session)]),modelScreen,'invalid model requests must not alter native input');
  console.log('PASS real daemon model control: read-only discovery, native-layout authority, unknown current, forged session/path/model rejection and unchanged PTY');
  const quickSaved=await phone.rpc({action:'set_quick_commands',commands:[{name:'mobile-check',text:'/mobile-check'}]});assert.equal(quickSaved.quick_commands[0].text,'/mobile-check');assert.equal((await phone.rpc({action:'snapshot'})).quick_commands[0].text,'/mobile-check');await phone.rpc({action:'set_quick_commands',commands:[]});
  console.log('PASS real daemon CLI command catalog: scoped project/global metadata, safe invocation, forbidden session/path rejection and quick-command persistence');
  assert.equal(data.capabilities.chat_composer,true);
  const composer=await phone.rpc({action:'chat_composer',session});
  assert.equal(composer.agent,'claude');assert.equal(composer.model,'claude-fixture');assert.equal(composer.context,null);
  assert.equal(composer.supported,false,'observed transcript metadata is not native input authority');
  const contextProfile=path.join(home,'.claude'),otherContextProfile=path.join(home,'.claude-other');fs.mkdirSync(contextProfile,{recursive:true});fs.mkdirSync(otherContextProfile,{recursive:true});
  const recordContext=(id,percent,config=contextProfile)=>execFileSync(mk,['statusline'],{env:{...env,CLAUDE_CONFIG_DIR:config},input:JSON.stringify({session_id:id,model:{id:'claude-fixture'},context_window:{used_percentage:percent},transcript:'must not be cached'}),encoding:'utf8',timeout:10000});
  assert.equal(recordContext('mobile-chat',37.5),'');recordContext('mobile-chat-other',90);recordContext('mobile-chat',90,otherContextProfile);
  assert.equal((await phone.rpc({action:'chat_composer',session})).context.percent,37.5);
  const contextFiles=fs.readdirSync(path.join(dir,'session-context')).flatMap(scope=>fs.readdirSync(path.join(dir,'session-context',scope)).map(name=>path.join(dir,'session-context',scope,name)));
  assert.equal(contextFiles.length,3);assert(contextFiles.every(file=>{const text=fs.readFileSync(file,'utf8');return !text.includes('must not be cached')&&!text.includes(contextProfile)}));
  await assert.rejects(phone.rpc({action:'chat_composer',session:999999999}));
  await assert.rejects(phone.rpc({action:'chat_composer',session,path:'/tmp/forged'}));
  await assert.rejects(phone.rpc({action:'set_effort',session,effort:'high'}));
  assert.equal(cli(['read',String(session)]),modelScreen,'effort must use native-layout authority instead of hook metadata');
  console.log('PASS real daemon chat metadata: selected transcript, session-scoped statusline usage, unknown native authority and invalid targets');
  const latestChat=await phone.rpc({action:'chat_poll',session,latest:true});
  assert.equal(latestChat.items.at(-1).text,'MOBILE CHAT 1049');assert(latestChat.page_start>0);assert.equal(latestChat.has_earlier,true);
  const earlierChat=await phone.rpc({action:'chat_poll',session,latest:true,end_offset:latestChat.page_start});
  assert.equal(earlierChat.next_offset,latestChat.page_start);assert.equal(earlierChat.items.at(-1).text,'MOBILE CHAT 921');
  const replayChat=await phone.rpc({action:'chat_poll',session,offset:latestChat.page_start,end_offset:latestChat.next_offset});assert.deepEqual(replayChat.items,latestChat.items);
  const liveChat=await phone.rpc({action:'chat_poll',session,offset:latestChat.next_offset});assert.equal(liveChat.items.length,0);
  console.log('PASS real mobile chat: first reply contains latest of 1050 messages, earlier cursor has no gap, stable replay IDs and incremental polling');
  // Mobile workspace creation uses registered repository keys and the desktop git/setup path.
  assert.equal(data.capabilities.worktree_create,true);const repository=data.repositories.find(r=>r.worktree_keys.includes(card.worktree_key))?.key;assert(repository);
  for(const request of [{repository:'/tmp/forged',name:'bad'},{repository,name:' '},{repository,name:'bad',cwd:'/tmp'},{repository,name:'bad',agent:'../bad'},{repository,name:'bad',setup_hash:'한'.repeat(64)},{repository,name:'bad',setup_hash:'aa'.repeat(32),skip_setup:true}])await assert.rejects(phone.rpc({action:'create_workspace',...request}));
  fs.writeFileSync(path.join(repo,'krill.toml'),'[worktree]\nsetup = "printf MOBILE_SETUP_OK"\n');
  const draft={action:'create_workspace',repository,name:'phone-workspace',base:'mobile-test'},review=await phone.rpc(draft);assert.equal(review.needs_setup,true);assert.equal(review.script,'printf MOBILE_SETUP_OK');assert.equal(review.hash.length,64);
  fs.writeFileSync(path.join(repo,'krill.toml'),'[worktree]\nsetup = "printf UPDATED_SETUP_OK"\n');
  const changed=await phone.rpc({...draft,setup_hash:review.hash});assert.equal(changed.needs_setup,true);assert.notEqual(changed.hash,review.hash);
  const created=await phone.rpc({...draft,setup_hash:changed.hash});assert.equal(created.branch,'phone-workspace');assert(created.session);assert(fs.existsSync(path.join(created.path,'.git')));await until(()=>cli(['read',String(created.setup_session)]).includes('UPDATED_SETUP_OK'));
  await until(async()=>{const snapshot=await phone.rpc({action:'snapshot'});return snapshot.sessions.some(s=>s.id===created.session&&s.worktree_key===created.workspace);});
  const skipped=await phone.rpc({...draft,name:'phone-skip-setup',agent:'codex',skip_setup:true});assert.equal(skipped.branch,'phone-skip-setup');assert(skipped.session);assert(fs.existsSync(path.join(skipped.path,'.git')));await until(()=>cli(['read',String(skipped.session)]).includes('mock-agent-ready'));
  await phone.rpc({action:'close_terminal',session:skipped.session});fs.unlinkSync(path.join(repo,'krill.toml'));
  console.log('PASS mobile workspaces: real worktree creation, registered key validation, changed setup hash review, approved setup, skip and terminal snapshot');
  await assert.rejects(phone.rpc({action:'approve',session,value:'y'}),/historical request.*Confirm in Term/);assert(!cli(['read',String(session)]).includes('got:y'));
  await assert.rejects(phone.rpc({action:'approve',session,value:'n'}),/historical request.*Confirm in Term/);assert(!cli(['read',String(session)]).includes('got:n'));
  await phone.rpc({action:'prompt',session,text:'안녕 모바일'});await until(()=>cli(['read',String(session)]).includes('got:안녕 모바일'));
  const photo=await phone.rpc({action:'photo',session,mime:'image/png',data:'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a9sAAAAASUVORK5CYII='});files.push(photo.path);assert.equal(fs.statSync(photo.path).mode&0o777,0o600);assert.equal(fs.readFileSync(photo.path).subarray(0,8).toString('hex'),'89504e470d0a1a0a');await phone.rpc({action:'prompt',session,text:''});await until(()=>cli(['read',String(session)]).includes('mobile-'));
  assert.equal(data.capabilities.file_attachments,true);
  const attId=crypto.randomBytes(16).toString('hex'),hwpBytes=Buffer.concat([Buffer.from('HWP-TEST-'),crypto.randomBytes(384*1024+123)]);
  const attC1=await phone.rpc({action:'attach_put',upload:attId,name:'\u1107\u1169\u1100\u1169\u1109\u1165.hwp',size:hwpBytes.length,offset:0,data:hwpBytes.subarray(0,384*1024).toString('base64')});
  assert.equal(attC1.received,384*1024);
  const attC2=await phone.rpc({action:'attach_put',upload:attId,name:'\u1107\u1169\u1100\u1169\u1109\u1165.hwp',size:hwpBytes.length,offset:384*1024,data:hwpBytes.subarray(384*1024).toString('base64')});
  assert.equal(attC2.attachment_id,attId);
  await phone.rpc({action:'prompt',session,text:'',attachments:[attId]});
  const stagedHwp=path.join(dir,'paste','krill-paste',`mobile-${attId}`,'보고서.hwp');
  assert.equal(fs.statSync(stagedHwp).mode&0o777,0o600);
  assert.deepEqual(fs.readFileSync(stagedHwp),hwpBytes);
  await until(()=>cli(['read',String(session)]).replace(/\r?\n/g,'').includes(`mobile-${attId}/보고서.hwp`));
  const pdfId=crypto.randomBytes(16).toString('hex'),pdfBytes=Buffer.from('%PDF-1.4\n%mobile-test\n');
  const pdfIns=await phone.rpc({action:'attach_put',upload:pdfId,name:'계약서.pdf',size:pdfBytes.length,offset:0,data:pdfBytes.toString('base64'),session,insert:true});
  assert.equal(pdfIns.attached,true);
  await phone.rpc({action:'prompt',session,text:''});
  await until(()=>cli(['read',String(session)]).replace(/\r?\n/g,'').includes(`mobile-${pdfId}/계약서.pdf`));
  const accounts=await phone.rpc({action:'accounts'});assert(accounts.accounts.some(a=>a.id==='mobile-test-account'));const switched=await phone.rpc({action:'switch_account',provider:'claude',account_id:'mobile-test-account'});assert(switched.accounts.some(a=>a.id==='mobile-test-account'&&a.active));assert(fs.readFileSync(path.join(dir,'active-accounts.env'),'utf8').includes(profile));
  await phone.rpc({action:'gate_reply',id:gateId,decision:'Approve'});assert.equal(JSON.parse(fs.readFileSync(path.join(dir,'orchestration.json'))).gates.find(g=>g.id===gateId).status,'resolved');
  await phone.rpc({action:'question_reply',id:question.id,body:'Proceed from mobile'});assert(JSON.parse(fs.readFileSync(path.join(dir,'orchestration.json'))).messages.some(m=>m.reply_to===question.id&&m.body==='Proceed from mobile'));
  await assert.rejects(phone.rpc({action:'question_reply',id:internalQuestion.id,body:'Do not intercept worker mail'}),/no longer pending/);
  await assert.rejects(phone.rpc({action:'question_reply',id:question.id,body:'Duplicate reply'}),/no longer pending/);
  const staleQuestion=jsonCli(['orchestration','ask','--from','coordinator','--to','user','--run',runId,'--task',task.id,'--question','Obsolete review?']);
  const staleGate=jsonCli(['orchestration','gate-create','--from','coordinator','--run',runId,'--task',task.id,'--question','Obsolete approval?']);
  cli(['orchestration','task-update',task.id,'--status','completed']);
  const retired=await phone.rpc({action:'orchestration'});assert(!retired.questions.some(q=>q.id===staleQuestion.id));assert(!retired.gates.some(g=>g.id===staleGate.id));
  await assert.rejects(phone.rpc({action:'question_reply',id:staleQuestion.id,body:'Too late'}),/no longer pending/);
  await assert.rejects(phone.rpc({action:'gate_reply',id:staleGate.id,decision:'Approve'}),/no longer pending/);
  const history=JSON.parse(fs.readFileSync(path.join(dir,'orchestration.json')));assert(!history.messages.find(m=>m.id===internalQuestion.id).acked);assert(!history.messages.find(m=>m.id===staleQuestion.id).acked);assert.equal(history.gates.find(g=>g.id===staleGate.id).status,'pending');
  const diff=await phone.rpc({action:'git',session,path:'example.txt'});assert(diff.patch.includes('+after'));const outside=await phone.rpc({action:'git',session,path:'../../secrets'});assert.equal(outside.diff_status,'outside_scope');assert.equal(outside.patch,'');
  const handoff=await phone.rpc({action:'handoff',session,agent:'codex'});assert(handoff.to_session);await until(()=>cli(['read',String(handoff.to_session)]).includes('KRILL HANDOFF'));
  const DROP_CHUNK=384*1024,dropFile=crypto.randomBytes(DROP_CHUNK*2+12345),upload=crypto.randomBytes(16).toString('hex'),dropPut=(client,offset)=>client.rpc({action:'drop_put',upload,name:'../phone photo.bin',size:dropFile.length,offset,data:dropFile.subarray(offset,offset+DROP_CHUNK).toString('base64')});
  assert.equal(data.capabilities.drop,true);assert.deepEqual(await dropPut(phone,0),{received:DROP_CHUNK});
  const saved={device_id:phone.authenticated.device_id,credential:phone.authenticated.credential};phone.socket.close();await new Promise(r=>setTimeout(r,80));
  const rejectedCode=await new Promise((resolve,reject)=>{const u=new URL(url),ws=new WebSocket(`ws://${u.host}/ws`);ws.binaryType='arraybuffer';ws.addEventListener('error',reject,{once:true});ws.addEventListener('message',e=>{const ch=JSON.parse(e.data),nonce=crypto.randomBytes(32),chan=new C.Channel(new Uint8Array(32),C.concat(C.unhex(ch.challenge),nonce));ws.send(JSON.stringify({token:null,device_id:saved.device_id,client_nonce:nonce.toString('hex')}));ws.send(chan.seal(new TextEncoder().encode('{"label":"Bad credential"}')));},{once:true});ws.addEventListener('close',e=>resolve(e.code),{once:true});});
  assert.equal(rejectedCode,1008);
  other=await connect(url,saved);const resumed=await other.rpc({action:'snapshot'});assert(resumed.sessions.some(s=>s.id===session));
  assert.deepEqual(await dropPut(other,0),{received:DROP_CHUNK},'a resent chunk after reconnect only reports what the PC holds');
  let dropReply={received:DROP_CHUNK};while(!dropReply.saved)dropReply=await dropPut(other,dropReply.received);
  const inboxFile=path.join(home,'Downloads','Krill Drop','phone photo.bin');assert.equal(dropReply.saved,inboxFile);assert.deepEqual(fs.readFileSync(inboxFile),dropFile);
  const outBytes=crypto.randomBytes(DROP_CHUNK+777),outFile=path.join(dir,'agent report.md');fs.writeFileSync(outFile,outBytes);const queued=jsonCli(['drop',outFile]).items[0];
  const dropList=await other.rpc({action:'drop_list'});assert.equal(dropList.inbox,path.dirname(inboxFile));assert.deepEqual(dropList.items.map(i=>[i.id,i.name,i.size]),[[queued.id,'agent report.md',outBytes.length]]);
  const parts=[];for(let at=0;;){const r=await other.rpc({action:'drop_get',id:queued.id,offset:at});parts.push(Buffer.from(r.data,'base64'));at+=parts.at(-1).length;if(r.eof)break;}assert.deepEqual(Buffer.concat(parts),outBytes);
  assert.deepEqual(await other.rpc({action:'drop_remove',id:queued.id}),{removed:true});assert.deepEqual((await other.rpc({action:'drop_list'})).items,[]);
  console.log('PASS Krill Drop: chunked phone upload resumed after reconnect lands byte-identical in Downloads/Krill Drop; a krill drop item lists, downloads byte-identical and is removed');
  const {fragment}=await other.rpc({action:'install_handoff'});assert.match(fragment,/^pair=[0-9a-f]{64}&key=[\w-]{43}$/);await require('./mobile_install.cjs').main({base,fragment});
  console.log('PWA E2E passed: non-secure pure JS E2EE, gzip assets, approval, IME text, photo 0600, account switch, gate reply, diff, mock handoff and credential reconnect');
 } finally {cleanup();}
})().catch(error=>{console.error(error.stack);process.exitCode=1;});
