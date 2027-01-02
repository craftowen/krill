// IndexedDB boundary fixture: real request/transaction callbacks, isolated durable rows, no browser or disk IO.
'use strict';
const test=require('node:test'),assert=require('node:assert/strict'),vm=require('node:vm'),fs=require('node:fs'),path=require('node:path'),crypto=require('node:crypto');
const assets=path.join(__dirname,'../src/mobile/assets'),source=fs.readFileSync(path.join(assets,'storage.js'),'utf8'),client=fs.readFileSync(path.join(assets,'client.js'),'utf8');
const auth={device_id:'device-a',credential:'a'.repeat(64)},host='relay:host-a',clone=x=>x===undefined?undefined:structuredClone(x),plain=x=>JSON.parse(JSON.stringify(x));
function database(){const rows=new Map(),queue=[];let initialized=false,paused=false;const calls=[],connections=[];
 const api={rows,calls,connections,fail:null,blocked:false,stall:false,get paused(){return paused;},set paused(v){paused=v;},
  open(name,version){calls.push(['open',name,version]);const request={};queue.push(()=>{if(api.stall)return;if(api.blocked){request.onblocked?.();return;}if(api.fail==='open'){request.onerror?.();return;}const db={objectStoreNames:{contains:()=>initialized},createObjectStore(){initialized=true;return {createIndex:(...args)=>calls.push(['index',...args])};},close(){db.closed=true;},transaction(store,mode){if(api.fail==='transaction')throw Error('private mode');calls.push(['transaction',mode]);const tx={abort(){tx.aborted=true;tx.onabort?.();},objectStore(){return {get(key){const req={};queue.push(()=>{req.result=clone(rows.get(key));req.onsuccess?.();});return req;},put(record){queue.push(()=>{if(api.fail==='quota'){tx.aborted=true;tx.onerror?.();}else rows.set(record.scope,clone(record));});},clear(){queue.push(()=>rows.clear());},openCursor(){const req={},keys=[...rows.keys()];let at=0;const advance=()=>{const key=keys[at++];req.result=key===undefined?null:{value:clone(rows.get(key)),delete:()=>rows.delete(key),continue:()=>queue.unshift(advance)};req.onsuccess?.();};queue.push(advance);return req;}};}};queueMicrotask(()=>queue.push(()=>{if(!tx.aborted)tx.oncomplete?.();}));return tx;}};connections.push(db);request.result=db;if(!initialized)request.onupgradeneeded?.();request.onsuccess?.();});return request;},
  async drain(){for(let i=0;i<80;i++){await Promise.resolve();if(!paused&&queue.length)queue.shift()();}},
 };return api;
}
function fixture(db=database(),store=new Map(),channels){let now=100000,id=0;const timers=new Map(),events=new EventTarget(),C={enc:new TextEncoder(),hex:bytes=>Buffer.from(bytes).toString('hex'),sha256:bytes=>Uint8Array.from(crypto.createHash('sha256').update(bytes).digest())};
 const context=vm.createContext({TextEncoder,TextDecoder,Uint8Array,DataView,URL,URLSearchParams,AbortController,MkCrypto:C,Date:class extends Date{static now(){return now;}},indexedDB:db,localStorage:{get length(){return store.size;},key:index=>[...store.keys()][index]??null,getItem:key=>store.get(key)||null,setItem:(key,value)=>store.set(key,value),removeItem:key=>store.delete(key)},setTimeout:(fn,ms)=>{timers.set(++id,{fn,at:now+ms});return id;},clearTimeout:key=>timers.delete(key),addEventListener:events.addEventListener.bind(events),removeEventListener:events.removeEventListener.bind(events),location:new URL('https://phone.test/m/0123456789abcdef/'),history:{replaceState(){}},navigator:{}});
 if(channels)context.BroadcastChannel=class{constructor(){channels.push(this);}postMessage(data){for(const c of channels)if(c!==this)c.onmessage?.({data});}close(){channels.splice(channels.indexOf(this),1);}};
 vm.runInContext(source,context);const cache=context.KrillMobile.storage.create();return {db,store,context,cache,events,async flush(){await db.drain();},async tick(ms){now+=ms;for(const [key,t] of timers)if(t.at<=now){timers.delete(key);t.fn();}await db.drain();},at:()=>now};
}
async function settle(f,p){await f.flush();return p;}
const snapshot=title=>({host:{display_name:'Mac',credential:'secret'},sessions:[{id:7,title,cwd:'/project',state:'Working',lines:['SECRET OUTPUT'],question:{text:'SECRET QUESTION'},credential:'secret',payload:{token:'secret'}}],workspaces:[{key:'project',label:'Project',path:'/project'}],repositories:[{key:'repo',path:'/project',label:'Project'}],orchestration:{questions:[{text:'SECRET QUESTION'}]},capabilities:{worktree_create:true},transcript:'SECRET TRANSCRIPT'});
test('actual versioned IndexedDB transactions persist only allowlisted metadata and warm hydrate offline',async()=>{const f=fixture(),bound=f.cache.bind(host,auth);assert.equal(bound.peek(),null);assert.equal(await settle(f,bound.write(snapshot('cached'))),true);assert.equal(bound.peek().sessions[0].title,'cached');assert(f.db.calls.some(c=>c[0]==='open'&&c[2]===1));assert(f.db.calls.some(c=>c[0]==='index'&&c[1]==='host'));assert(f.db.calls.some(c=>c[0]==='transaction'&&c[1]==='readwrite'));const text=JSON.stringify([...f.db.rows.values()]);for(const secret of ['SECRET','secret',auth.credential,'orchestration','lines','question','payload'])assert(!text.includes(secret),secret);assert.deepEqual(plain(bound.peek().capabilities),{});f.cache.close();const warm=fixture(f.db),cached=await settle(warm,warm.cache.bind(host,auth).hydrate());assert.equal(cached.sessions[0].title,'cached');assert(warm.db.calls.some(c=>c[0]==='transaction'&&c[1]==='readonly'));warm.cache.close();});
test('network freshness and host switches beat delayed hydration, and equal device IDs cannot cross host/auth scopes',async()=>{const f=fixture(),a=f.cache.bind(host,auth);await settle(f,a.write(snapshot('old')));const other=fixture(f.db),b=other.cache.bind(host,auth),hydration=b.hydrate();await Promise.resolve();const write=b.write(snapshot('network'));assert.equal(await settle(other,hydration),null);await settle(other,write);assert.equal(b.peek().sessions[0].title,'network');const switched=other.cache.bind('relay:host-b',auth);assert.equal(await settle(other,switched.hydrate()),null);const rotated=other.cache.bind(host,{...auth,credential:'b'.repeat(64)});assert.equal(await settle(other,rotated.hydrate()),null);assert.equal(b.peek(),null);assert.equal(await b.write(snapshot('late')),false);f.cache.close();other.cache.close();});
test('legacy snapshot migrates only under current host/device/credential keys, then removes the synchronous snapshot',async()=>{const store=new Map([['krill-mobile-hosts-v1',JSON.stringify({active:host,hosts:[{id:host,...auth}]})],['minikrill-mobile-v2',JSON.stringify(auth)],['krill-mobile-snapshot-v1',JSON.stringify({device:auth.device_id,data:snapshot('legacy')})]]),f=fixture(undefined,store),credentials=store.get('minikrill-mobile-v2');assert.equal(await settle(f,f.cache.bind('other-host',auth).hydrate()),null);const bound=f.cache.bind(host,auth),result=await settle(f,bound.hydrate());assert.equal(result.sessions[0].title,'legacy');assert.equal(store.has('krill-mobile-snapshot-v1'),false);assert.equal(store.get('minikrill-mobile-v2'),credentials);assert.equal(f.db.rows.size,1);f.cache.close();});
for(const failure of ['open','transaction','quota','blocked','stall'])test(`${failure} retains immediate memory state and does not block UI or overwrite credentials`,async()=>{const f=fixture();if(['blocked','stall'].includes(failure))f.db[failure]=true;else f.db.fail=failure;const bound=f.cache.bind(host,auth),write=bound.write(snapshot('memory'));assert.equal(bound.peek().sessions[0].title,'memory');await f.flush();await f.tick(1501);assert.equal(await write,false);assert.equal(bound.peek().sessions[0].title,'memory');assert.equal((await bound.hydrate()).sessions[0].title,'memory');f.cache.close();});
test('cache expires, closes for upgrades, and removal prevents late writes/reads from reviving a device',async()=>{const f=fixture(),bound=f.cache.bind(host,auth);await settle(f,bound.write(snapshot('cached')));await f.tick(86400001);assert.equal(bound.peek(),null);assert.equal(await settle(f,bound.hydrate()),null);const current=f.cache.bind(host,auth);await settle(f,current.write(snapshot('new')));const removed=current.remove();await settle(f,removed);assert.equal(f.db.rows.size,0);assert.equal(await current.write(snapshot('late')),false);const db=f.db.connections.at(-1);db.onversionchange();assert.equal(db.closed,true);f.cache.close();});
test('multi-tab forget invalidates a pending read and storage credential rotation retires old handles',async()=>{const db=database(),channels=[],store=new Map([['krill-mobile-hosts-v1',JSON.stringify({active:host,hosts:[{id:host,...auth}]})]]),f=fixture(db,store,channels),a=f.cache.bind(host,auth);await settle(f,a.write(snapshot('old')));const second=fixture(db,store,channels),b=second.cache.bind(host,auth),read=b.hydrate();f.cache.removeHost(host);assert.equal(await settle(second,read),null);assert.equal(await b.write(snapshot('late')),false);const c=f.cache.bind(host,auth);await settle(f,c.write(snapshot('new')));store.set('krill-mobile-hosts-v1',JSON.stringify({active:host,hosts:[{id:host,...auth,credential:'c'.repeat(64)}]}));const event=new Event('storage');event.key='krill-mobile-hosts-v1';f.events.dispatchEvent(event);await f.flush();assert.equal(c.peek(),null);assert.equal(await c.write(snapshot('late')),false);assert.equal(db.rows.size,0);f.cache.close();second.cache.close();});
test('pool warm launch and host selection use cached metadata while offline, network snapshot wins and revocation purges',async()=>{const f=fixture(),a=f.cache.bind(host,auth),secondHost='relay:host-b';await settle(f,a.write(snapshot('A cache')));await settle(f,f.cache.bind(secondHost,auth).write(snapshot('B cache')));f.cache.close();vm.runInContext(client,f.context);const options=new Map(),profiles=[{id:host,active:true},{id:secondHost,active:false}],endpoint={profiles:()=>profiles,forHost:id=>({credentials:auth,describeHost(){}})},pool=f.context.KrillMobile.transport.pool({endpoint,create:o=>{const id=profiles[options.size].id;options.set(id,o);return {connect(){},close(){},resume(){},ready:false};}});pool.sync();await f.flush();assert.equal(pool.get(host).snapshot.sessions[0].title,'A cache');assert.equal(pool.get(secondHost).snapshot.sessions[0].title,'B cache');assert.equal(pool.get(host).cached,true);assert.equal(pool.get(host).transport.ready,false);options.get(host).onSnapshot(snapshot('network'));assert.equal(pool.get(host).cached,false);assert.equal(pool.get(host).snapshot.sessions[0].title,'network');options.get(host).onStatus({phase:'disconnected',blocked:true});await f.flush();assert.equal(pool.get(host).snapshot,null);assert(![...f.db.rows.values()].some(r=>r.host===host));profiles.splice(0,1);pool.sync();await f.flush();assert.equal(pool.entries().length,1);pool.close();});
test('unavailable IndexedDB and throwing storage getters still expose immediate memory-only metadata',async()=>{const f=fixture();Object.defineProperty(f.context,'indexedDB',{get(){throw Error('denied');}});Object.defineProperty(f.context,'localStorage',{get(){throw Error('denied');}});const cache=f.context.KrillMobile.storage.create(),bound=cache.bind(host,auth);assert.equal(await bound.write(snapshot('memory')) ,false);assert.equal(bound.peek().sessions[0].title,'memory');cache.close();f.cache.close();});
test('forget then re-pair the same identity never revives a retired cache handle',async()=>{const f=fixture(),old=f.cache.bind(host,auth);await settle(f,old.write(snapshot('old')));await settle(f,f.cache.removeHost(host));const replacement=f.cache.bind(host,auth);await settle(f,replacement.write(snapshot('new')));assert.equal(await old.write(snapshot('late')),false);assert.equal(old.peek(),null);assert.equal(replacement.peek().sessions[0].title,'new');f.cache.close();});
test('app guard rejects cached permissions even with a ready transport, and rejects stale screens',()=>{const app=fs.readFileSync(path.join(assets,'app.js'),'utf8'),start=app.indexOf('const screenTransport=transport'),end=app.indexOf(',toast,error,act,',start),state={cached:true},transport={ready:true}, calls=[],abort=new AbortController(),context=vm.createContext({state,transport,hostGeneration:1,abort,el:()=>{},button:()=>{},icon:()=>{},go:()=>{},setRoute:()=>{},back:()=>{},backTo:()=>{},t:x=>x,install:{},route:{},header:()=>{},dot:()=>{},rollup:()=>{},groupRoute:()=>{},linkRow:()=>{},sheet:()=>{},closeSheet:()=>{},longPress:()=>{},savePreferences:()=>{},rememberSession:()=>{},resumeLastSession:()=>{},scanQr:()=>{},pasteLink:()=>{},newWorkspace:()=>{},sessionKey:()=>{},endpoint:{profiles:()=>[]},selectHost:()=>{},forgetHost:()=>{},renameHost:()=>{},hostRoute:()=>{},getConnections:()=>[],openRecent:()=>{},reconnectHost:()=>{},photo:(session,file,options)=>{calls.push([session,file,options]);return 'ok';}});vm.runInContext(app.slice(start,end)+'};globalThis.guard=assertOwner;globalThis.ctx=ctx;',context);assert.throws(()=>context.guard(),/Reconnect/);state.cached=false;context.guard();transport.ready=false;assert.throws(()=>context.guard(),/Reconnect/);assert.equal(context.ctx.photo(7,{name:'cam.jpg'},{prepare:true}),'ok');assert.equal(calls.length,1);transport.ready=true;abort.abort();assert.throws(()=>context.guard(),/target changed/);assert.throws(()=>context.ctx.photo(7,{name:'cam.jpg'},{prepare:true}),/target changed/);});
test('tablet sidebar mounts only wide/visible/expanded and cleans up on collapse/background',()=>{const app=fs.readFileSync(path.join(assets,'app.js'),'utf8'),fn=app.split('\n').find(l=>l.includes('function syncTablet()'));let mounted=0,cleaned=0,cleared=0,seenState=null;const state={preferences:{},ui:{search:'main',filter:'attention',activeSessionId:9}};const context=vm.createContext({tabletShell:{classList:{toggle(){}}},state,tabletMedia:{matches:false},document:{hidden:false},tabletSidebar:{replaceChildren(){cleared++;}},tabletList:null,tabletAbort:null,tabletContext:{rpc(){}},AbortController,M:{screens:{workspaces(_el,c){mounted++;seenState=c.state;return {cleanup(){cleaned++;}};}}}});vm.runInContext(fn+'globalThis.sync=syncTablet;',context);context.sync();assert.equal(mounted,0);context.tabletMedia.matches=true;context.sync();assert.equal(mounted,1);assert.equal(seenState.ui.search,'');assert.equal(seenState.ui.activeSessionId,9);state.ui.activeSessionId=12;assert.equal(seenState.ui.activeSessionId,12,'sidebar inherits live activeSessionId');seenState.ui.search='side';assert.equal(state.ui.search,'main','sidebar search stays isolated');context.sync();assert.equal(mounted,1);context.state.preferences.tabletSidebarCollapsed=true;context.sync();assert.equal(cleaned,1);context.state.preferences.tabletSidebarCollapsed=false;context.document.hidden=true;context.sync();assert.equal(mounted,1);context.document.hidden=false;context.sync();assert.equal(mounted,2);assert(cleared>0);});
test('large recognizable image pixels reject before decoding, supported resize decode uses bounded dimensions',async()=>{const app=fs.readFileSync(path.join(assets,'app.js'),'utf8'),lines=app.split('\n').filter(l=>l.includes('async function imageSize(')||l.includes('async function decodeImage(')),requests=[];let closed=0;const context=vm.createContext({Uint8Array,DataView,createImageBitmap:async(file,options)=>{requests.push(options);return {width:options.resizeWidth,height:options.resizeHeight,close(){closed++;}};}});vm.runInContext(lines.join('\n')+'globalThis.decode=decodeImage;',context);const png=(w,h)=>{const b=Buffer.alloc(24);b.writeUInt32BE(0x89504e47,0);b.writeUInt32BE(w,16);b.writeUInt32BE(h,20);return new Blob([b],{type:'image/png'});};const exifJpeg=(w,h,orientation)=>{const b=Buffer.from([0xff,0xd8,0xff,0xe1,0x00,0x1e,0x45,0x78,0x69,0x66,0x00,0x00,0x4d,0x4d,0x00,0x2a,0x00,0x00,0x00,0x08,0x00,0x01,0x01,0x12,0x00,0x03,0x00,0x00,0x00,0x01,0x00,orientation,0x00,0x00,0xff,0xc0,0x00,0x11,0x08,(h>>8)&255,h&255,(w>>8)&255,w&255,0x03,0x01,0x11,0x00,0x02,0x11,0x00,0x03,0x11,0x00,0xff,0xd9]);return new Blob([b],{type:'image/jpeg'});};await assert.rejects(context.decode(png(20000,20000),1600),/pixel/);assert.equal(requests.length,0);const image=await context.decode(png(8064,4032),1600);assert.deepEqual(plain(requests[0]),{resizeWidth:1600,resizeHeight:800,resizeQuality:'high'});assert.equal(image.width*image.height,1280000);image.close();assert.equal(closed,1);const rotated=await context.decode(exifJpeg(4032,3024,6),1600);assert.deepEqual(plain(requests[1]),{resizeWidth:1200,resizeHeight:1600,resizeQuality:'high'});rotated.close();await assert.rejects(context.decode({size:21*1024*1024},2048),/20 MB/);});
test('route modules load once on demand, retry after failure, and QR remains precached offline',async()=>{const app=fs.readFileSync(path.join(assets,'app.js'),'utf8'),a=app.indexOf(' const screenLoads='),b=app.indexOf(' function render()',a),scripts=[],M={screens:{}},context=vm.createContext({M,el:()=>({remove(){this.removed=true;}}),document:{head:{append:s=>scripts.push(s)}}});vm.runInContext(app.slice(a,b)+'globalThis.load=loadScreen;',context);const first=context.load('accounts'),second=context.load('git');assert.equal(first,second);assert.equal(scripts.length,1);assert.equal(scripts[0].src,'screens/details.js');scripts[0].onload();await first;M.screens.accounts=()=>{};await context.load('accounts');assert.equal(scripts.length,1);const failed=context.load('settings');scripts[1].onerror();await assert.rejects(failed,/Could not load/);const retry=context.load('settings');assert.equal(scripts.length,3);scripts[2].onload();await retry;const html=fs.readFileSync(path.join(assets,'index.html'),'utf8'),sw=fs.readFileSync(path.join(assets,'sw.js'),'utf8');assert(!html.includes('src="screens/details.js"'));assert(!html.includes('src="screens/settings.js"'));assert(sw.includes("'/qr.js'"));assert(sw.includes("'/screens/details.js'"));assert(html.includes('storage.js'));});
test('late open cannot commit a retired write and the newest network snapshot wins while IDB opens',async()=>{const f=fixture();f.db.paused=true;const bound=f.cache.bind(host,auth),old=bound.write(snapshot('old')),latest=bound.write(snapshot('latest'));assert.equal(bound.peek().sessions[0].title,'latest');f.db.paused=false;await settle(f,latest);await settle(f,old);assert.equal([...f.db.rows.values()][0].data.sessions[0].title,'latest');f.cache.close();const second=fixture(),stale=second.cache.bind(host,auth);second.db.paused=true;const write=stale.write(snapshot('removed'));const remove=second.cache.removeHost(host);second.db.paused=false;await settle(second,write);await settle(second,remove);assert.equal(second.db.rows.size,0);second.cache.close();});
test('database transaction stalls abort at the deadline while metadata remains usable in memory',async()=>{const f=fixture(),bound=f.cache.bind(host,auth);await settle(f,bound.write(snapshot('old')));f.db.paused=true;const write=bound.write(snapshot('latest'));await Promise.resolve();await f.tick(1501);assert.equal(await write,false);assert.equal(bound.peek().sessions[0].title,'latest');f.db.paused=false;await f.flush();f.cache.close();});
test('multi-PC notifications draw once per frame with the newest active snapshot and defer hidden draws',()=>{const app=fs.readFileSync(path.join(assets,'app.js'),'utf8'),line=app.split('\n').find(l=>l.includes('function receiveEntry()')),frames=[],draws=[],transport={},entry={id:host,transport,snapshot:snapshot('first'),cached:false,connection:{phase:'ready'}},context=vm.createContext({entryDrawPending:false,document:{hidden:false},requestAnimationFrame:fn=>frames.push(fn),pool:{entries:()=>[entry]},transport,activeView:{id:host},state:{snapshot:null,cached:false},activeRouteScreen:'home',snapshot:(data,draw)=>{draws.push([data.sessions[0].title,draw]);context.state.snapshot=data;},showConnection:()=>draws.push(['status']),update:()=>draws.push(['home'])});vm.runInContext(line+'globalThis.receive=receiveEntry;',context);context.receive();context.receive();entry.snapshot=snapshot('latest');context.receive();assert.equal(frames.length,1);frames.shift()();assert.deepEqual(draws,[['latest',false],['status']]);context.document.hidden=true;context.receive();frames.shift()();assert.equal(draws.length,2);context.document.hidden=false;context.receive();frames.shift()();assert.equal(draws.length,3);});
test('storage-event removal cancels pending hydration even without BroadcastChannel or a memory hit',async()=>{const store=new Map([['krill-mobile-hosts-v1',JSON.stringify({active:host,hosts:[{id:host,...auth}]})]]),f=fixture(undefined,store),bound=f.cache.bind(host,auth),read=bound.hydrate();store.delete('krill-mobile-hosts-v1');const event=new Event('storage');event.key='krill-mobile-hosts-v1';f.events.dispatchEvent(event);assert.equal(await settle(f,read),null);assert.equal(await bound.write(snapshot('late')),false);f.cache.close();});
test('bounded metadata marks omitted rows so offline counts cannot imply a complete catalog',()=>{const f=fixture(),data=f.context.KrillMobile.storage.metadata({workspaces:Array.from({length:257},(_,i)=>({key:String(i)}))});assert.equal(data.workspaces.length,256);assert.equal(data.truncated,true);f.cache.close();});
test('revocation removes the matching legacy fallback even when IndexedDB is denied',async()=>{const store=new Map([['krill-mobile-hosts-v1',JSON.stringify({active:host,hosts:[{id:host,...auth}]})],['krill-mobile-snapshot-v1',JSON.stringify({device:auth.device_id,data:snapshot('legacy')})]]),f=fixture(undefined,store);f.db.fail='open';const bound=f.cache.bind(host,auth);assert.equal((await settle(f,bound.hydrate())).sessions[0].title,'legacy');await settle(f,bound.remove());assert.equal(store.has('krill-mobile-snapshot-v1'),false);f.cache.close();const next=fixture(undefined,store);next.db.fail='open';assert.equal(await settle(next,next.cache.bind(host,auth).hydrate()),null);next.cache.close();});
test('a live pool rebinds an invalidated cache only on a fresh authenticated snapshot',async()=>{const db=database(),channels=[],a=fixture(db,undefined,channels),b=fixture(db,undefined,channels);vm.runInContext(client,b.context);let callbacks;const pool=b.context.KrillMobile.transport.pool({endpoint:{profiles:()=>[{id:host,active:true}],forHost:()=>({credentials:auth,describeHost(){}})},create:o=>{callbacks=o;return {connect(){},close(){},resume(){}};}});pool.sync();await b.flush();callbacks.onSnapshot(snapshot('first'));await b.flush();await settle(a,a.cache.removeHost(host));await b.flush();assert.equal(pool.get(host).snapshot,null);assert.equal(pool.get(host).cache,null);callbacks.onSnapshot(snapshot('fresh'));await b.flush();assert.equal(pool.get(host).snapshot.sessions[0].title,'fresh');assert.equal([...db.rows.values()][0].data.sessions[0].title,'fresh');pool.close();a.cache.close();b.cache.close();});
test('cold bind seeds allowlisted metadata synchronously before IndexedDB can open',async()=>{
 const key='krill-mobile-seed-v1:'+host,f=fixture(),bound=f.cache.bind(host,auth),write=bound.write({...snapshot('instant'),etag:'live-tag'});
 assert(f.store.has(key),'seed is durable before the IndexedDB write finishes');const encoded=f.store.get(key);
 for(const secret of ['SECRET','secret',auth.credential,'orchestration','lines','question','payload','live-tag'])assert(!encoded.includes(secret),secret);
 await settle(f,write);f.cache.close();const cold=fixture(database(),f.store);cold.db.stall=true;const restored=cold.cache.bind(host,auth);
 assert.equal(restored.peek().sessions[0].title,'instant');assert.equal(cold.db.calls.some(c=>c[0]==='transaction'),false);
 const copy=restored.peek();copy.sessions[0].title='mutated';assert.equal(restored.peek().sessions[0].title,'instant');assert.equal(restored.peek().etag,null);assert.deepEqual(plain(restored.peek().capabilities),{});
 vm.runInContext(client,cold.context);const pool=cold.context.KrillMobile.transport.pool({endpoint:{profiles:()=>[{id:host}],forHost:()=>({credentials:auth})},create:()=>({connect(){},close(){}})});pool.sync();assert.equal(pool.get(host).snapshot.sessions[0].title,'instant');assert.equal(pool.get(host).cached,true);pool.close();cold.cache.close();
});
test('synchronous seeds reject expired, malformed and mismatched authentication records',async()=>{
 const f=fixture(),bound=f.cache.bind(host,auth);await settle(f,bound.write(snapshot('seed')));const key='krill-mobile-seed-v1:'+host,valid=JSON.parse(f.store.get(key));f.cache.close();
 for(const change of ['json','scope','expired','future','shape','session']){const record=structuredClone(valid);if(change==='scope')record.scope='other';if(change==='expired')record.at-=86400000;if(change==='future')record.at++;if(change==='shape')record.snapshot.sessions={};if(change==='session')record.snapshot.sessions[0].id=-1;const cold=fixture(undefined,new Map([[key,change==='json'?'{':JSON.stringify(record)]]));assert.equal(cold.cache.bind(host,auth).peek(),null,change);cold.cache.close();}
 const cold=fixture(undefined,f.store);assert.equal(cold.cache.bind(host,{...auth,credential:'b'.repeat(64)}).peek(),null);assert(!f.store.has(key));cold.cache.close();
});
test('remove, removeHost and clear synchronously purge seeds while preserving unrelated localStorage',async()=>{
 for(const method of ['remove','removeHost','clear']){const f=fixture(),a=f.cache.bind(host,auth),other='relay:other';await settle(f,a.write(snapshot('A')));await settle(f,f.cache.bind(other,auth).write(snapshot('B')));f.store.set('unrelated','keep');const operation=method==='remove'?a.remove():method==='removeHost'?f.cache.removeHost(host):f.cache.clear();assert(!f.store.has('krill-mobile-seed-v1:'+host));assert.equal(f.store.has('krill-mobile-seed-v1:'+other),method!=='clear');assert.equal(f.store.get('unrelated'),'keep');await settle(f,operation);f.cache.close();}
});
test('seed quota failures leave IndexedDB and immediate metadata usable',async()=>{
 const f=fixture(),bound=f.cache.bind(host,auth);f.context.localStorage.setItem=()=>{throw Error('quota');};assert.equal(await settle(f,bound.write(snapshot('network'))),true);assert.equal(bound.peek().sessions[0].title,'network');f.context.localStorage.getItem=()=>{throw Error('denied');};f.context.localStorage.removeItem=()=>{throw Error('denied');};const other=f.cache.bind('relay:other',auth);assert.equal(other.peek(),null);await settle(f,bound.remove());await settle(f,f.cache.clear());f.cache.close();
});
test('warm-cache sanitizer preserves bounded catalog facts while stripping secrets and malformed nested fields',async()=>{
 const f=fixture(),bound=f.cache.bind(host,auth),input={
  host:{display_name:'Studio',platform:'macos',credential:'SECRET_HOST'},
  sessions:[{id:7,title:'work',cwd:'/shown',state:'Working',lines:['SECRET_LINE'],question:{text:'SECRET_Q'},credential:'SECRET_CRED'}],
  repositories:[
   {key:'shown',label:'Shown',path:'/shown',removed:false,remote:'craftowen/krill',badge_color:'#3b82f6',icon:{kind:'emoji',value:'🚀',secret:'SECRET_ICON'},secret:'SECRET_REPO'},
   {key:'removed',label:'Removed',path:'/removed',removed:true,icon:{kind:'url',value:'https://evil.test/x.svg'}},
   {key:'long-icon',label:'Long',path:'/long',icon:{kind:'emoji',value:'x'.repeat(32)}},
   {key:'blank-icon',label:'Blank',path:'/blank',icon:{kind:'emoji',value:'   '}}
  ],
  workspaces:[
   {key:'main',repo_key:'shown',label:'main',path:'/shown',pinned:true,branch:'main',depth:0,primary:true,status:'todo',badge_color:'#22c55e',icon:{kind:'emoji',value:'🐋',token:'SECRET_TOKEN'},visibility:{asleep:false,default_branch:true,automation:false,external:false,external_shown:false,hidden:true,secret:'SECRET_VIS'},orders:[2,1,0,3],transcript:'SECRET_WS'},
   {key:'child',repo_key:'shown',label:'child',path:'/shown/child',parent:'main',depth:1,status:'in-progress',visibility:{asleep:true,default_branch:false,automation:true,external:true,external_shown:false},orders:[0,0,1,0]},
   {key:'bad-neg',repo_key:'shown',label:'bad-neg',path:'/shown/b1',orders:[-1,0,0,0]},
   {key:'bad-len',repo_key:'shown',label:'bad-len',path:'/shown/b2',orders:[0,1,2,3,4]},
   {key:'bad-nan',repo_key:'shown',label:'bad-nan',path:'/shown/b3',orders:[NaN,Infinity]}
  ],
  orchestration:{questions:[{text:'SECRET_ORCH'}]},capabilities:{worktree_create:true},transcript:'SECRET_TRANSCRIPT'
 };
 assert.equal(await settle(f,bound.write(input)),true);
 const persisted=JSON.stringify([...f.db.rows.values()])+f.store.get('krill-mobile-seed-v1:'+host);
 for(const forbidden of ['SECRET','evil.test','hidden','lines','question','orchestration','transcript'])assert(!persisted.includes(forbidden),forbidden);
 const check=data=>{
  assert.deepEqual(plain(data.repositories[0]),{key:'shown',label:'Shown',path:'/shown',removed:false,remote:'craftowen/krill',badge_color:'#3b82f6',icon:{kind:'emoji',value:'🚀'}});
  assert.deepEqual(plain(data.repositories[1]),{key:'removed',label:'Removed',path:'/removed',removed:true});
  assert.equal(data.repositories[2].icon,undefined);
  assert.equal(data.repositories[3].icon,undefined);
  assert.deepEqual(plain(data.workspaces[0]),{key:'main',repo_key:'shown',label:'main',path:'/shown',pinned:true,branch:'main',depth:0,primary:true,status:'todo',badge_color:'#22c55e',icon:{kind:'emoji',value:'🐋'},visibility:{asleep:false,default_branch:true,automation:false,external:false,external_shown:false},orders:[2,1,0,3]});
  assert.deepEqual(plain(data.workspaces[1]),{key:'child',repo_key:'shown',label:'child',path:'/shown/child',parent:'main',depth:1,status:'in-progress',visibility:{asleep:true,default_branch:false,automation:true,external:true,external_shown:false},orders:[0,0,1,0]});
  for(const i of [2,3,4])assert.equal(data.workspaces[i].orders,undefined);
 };
 const peeked=bound.peek();check(peeked);
 peeked.workspaces[0].orders[0]=99;peeked.workspaces[0].visibility.asleep=true;peeked.repositories[0].icon.value='💥';
 check(bound.peek());
 f.cache.close();
 const cold=fixture(database(),f.store);cold.db.stall=true;check(cold.cache.bind(host,auth).peek());cold.cache.close();
 const warm=fixture(f.db);check(await settle(warm,warm.cache.bind(host,auth).hydrate()));warm.cache.close();
});
test('warm-cache icon allowlist preserves hex image hashes and Lucide names while stripping paths, secrets and icon cache on clear',async()=>{
 const f=fixture(),bound=f.cache.bind(host,auth),hash='0123456789abcdef';
 f.store.set('krill-mobile-repo-icons-v1',JSON.stringify([[hash,'image/png','AA==']]));
 f.store.set('unrelated','keep');
 const input={
  host:{display_name:'Studio',platform:'macos'},
  sessions:[],
  repositories:[
   {key:'img',label:'Img',path:'/img',icon:{kind:'image',hash,value:'/Users/secret/favicon.ico',secret:'SECRET'}},
   {key:'luc',label:'Luc',path:'/luc',icon:{kind:'lucide',value:'Rocket',extra:'SECRET'}},
   {key:'bad-img',label:'BadImg',path:'/bad',icon:{kind:'image',hash:'not-hex',value:'https://evil.test/a.png'}},
   {key:'bad-luc',label:'BadLuc',path:'/bad2',icon:{kind:'lucide',value:'<script>'}},
  ],
  workspaces:[{key:'w1',repo_key:'img',label:'main',path:'/img',icon:{kind:'image',hash,secret:'SECRET'}}],
 };
 assert.equal(await settle(f,bound.write(input)),true);
 const persisted=JSON.stringify([...f.db.rows.values()])+f.store.get('krill-mobile-seed-v1:'+host);
 for(const forbidden of ['SECRET','/Users/secret','evil.test','<script>'])assert(!persisted.includes(forbidden),forbidden);
 const peeked=bound.peek();
 assert.deepEqual(plain(peeked.repositories[0].icon),{kind:'image',hash});
 assert.deepEqual(plain(peeked.repositories[1].icon),{kind:'lucide',value:'Rocket'});
 assert.equal(peeked.repositories[2].icon,undefined);
 assert.equal(peeked.repositories[3].icon,undefined);
 assert.deepEqual(plain(peeked.workspaces[0].icon),{kind:'image',hash});
 assert.equal(await settle(f,f.cache.clear()),true);
 assert.equal(f.store.has('krill-mobile-repo-icons-v1'),false);
 assert.equal(f.store.get('unrelated'),'keep');
 f.cache.close();
});
test('MB-31 & MB-57: activateEntrySilent bumps hostGeneration/clears expected, and updates.busy checks stopping and queuedPrompts',()=>{
 const app=fs.readFileSync(path.join(assets,'app.js'),'utf8');
 const silentLine=app.split('\n').find(l=>l.includes('function activateEntrySilent('));
 assert(silentLine&&silentLine.includes('hostGeneration++')&&silentLine.includes('state.expected=new Map()'),'MB-31: activateEntrySilent bumps hostGeneration and clears state.expected');
 const createLine=app.split('\n').find(l=>l.includes('return owner.rpc(request).then('));
 assert(createLine&&createLine.includes('owner!==transport'),'MB-31: createSession checks owner!==transport');
 const busyLine=app.split('\n').find(l=>l.includes('e.queuedPrompts?.length'));
 assert(busyLine&&busyLine.includes('e.stopping')&&busyLine.includes('e.queuedPrompts?.length'),'MB-57: updates.busy checks stopping and queuedPrompts');
});
test('localDb persists hub/workspace/chat/group records across cold reload, warms into sync RAM cache, and purges on host removal/clear',async()=>{
 const rows=new Map(),queue=[];let initialized=false;
 const localIdb={
  open(name,version){const req={};queue.push(()=>{const db={objectStoreNames:{contains:()=>initialized},createObjectStore(){initialized=true;return {createIndex(){}};},close(){db.closed=true;},transaction(){const tx={abort(){tx.aborted=true;tx.onabort?.();},objectStore(){const cursorOver=list=>{const req={};let at=0;const step=()=>{const k=list[at++];req.result=k===undefined?null:{value:clone(rows.get(k)),delete:()=>rows.delete(k),continue:()=>queue.unshift(step)};req.onsuccess?.();};queue.push(step);return req;};return {put(rec){queue.push(()=>rows.set(rec.k,clone(rec)));},delete(k){queue.push(()=>rows.delete(k));},clear(){queue.push(()=>rows.clear());},openCursor(){return cursorOver([...rows.keys()]);},index(){return {openCursor(h){return cursorOver([...rows.keys()].filter(k=>rows.get(k)?.host===h));}};}};}};queueMicrotask(()=>queue.push(()=>{if(!tx.aborted)tx.oncomplete?.();}));return tx;}};req.result=db;if(!initialized)req.onupgradeneeded?.();req.onsuccess?.();});return req;},
  async drain(){for(let i=0;i<80;i++){await Promise.resolve();if(queue.length)queue.shift()();}},
 };
 const f=fixture();
 const scope=f.context.KrillMobile.storage.identity(host,auth).scope;
 const db1=f.context.KrillMobile.storage.createLocalDb({indexedDB:localIdb,now:f.at});
 const w1=db1.set(host,scope,'chat','42',{items:[{id:'0:0',kind:'assistant',text:'배포 완료'}],offset:128,bound:true});
 const w2=db1.set(host,scope,'ws','bot-1:0:0',{bot:{id:'bot-1',name:'Krill'},items:[],etag:'abc'});
 await localIdb.drain();await w1;await w2;
 assert.equal(db1.get(host,scope,'chat','42').items[0].text,'배포 완료');
 assert.equal(await db1.set(host,scope,'chat','huge',{text:'x'.repeat(200000)}),false,'oversized entry rejected');
 db1.close();
 // Cold reload: fresh localDb warms from IndexedDB into synchronous RAM cache.
 const db2=f.context.KrillMobile.storage.createLocalDb({indexedDB:localIdb,now:f.at});
 assert.equal(db2.get(host,scope,'chat','42'),null);
 const warmed=db2.warm(host,scope);
 await localIdb.drain();
 assert.equal(await warmed,2);
 assert.equal(db2.get(host,scope,'chat','42').items[0].text,'배포 완료');
 assert.equal(db2.get(host,scope,'ws','bot-1:0:0').bot.name,'Krill');
 // Credential rotation / host removal purges old scope records completely.
 const p=db2.purgeHost(host,'other-scope');
 await localIdb.drain();await p;
 assert.equal(db2.get(host,scope,'chat','42'),null);
 assert.equal(rows.size,0);
 db2.close();
 // Cold-tab purgeHost/clear still opens IndexedDB and deletes persisted rows even before warm()/get().
 const db3=f.context.KrillMobile.storage.createLocalDb({indexedDB:localIdb,now:f.at});
 const w3=db3.set(host,scope,'chat','99',{items:[{id:'0:0',kind:'assistant',text:'stale'}],offset:10,bound:true});
 const wOther=db3.set('relay:host-b','scope-b','chat','100',{items:[{id:'0:0',kind:'assistant',text:'keep'}],offset:10,bound:true});
 await localIdb.drain();await w3;await wOther;
 db3.close();
 const coldPurge=f.context.KrillMobile.storage.createLocalDb({indexedDB:localIdb,now:f.at});
 const pr=coldPurge.purgeHost(host);
 await localIdb.drain();
 assert.equal(await pr,true,'cold-tab purgeHost opens IDB and deletes target host rows');
 assert.equal(rows.size,1,'cold-tab purgeHost preserves other host rows');
 assert(![...rows.values()].some(r=>r.host===host),'target host rows purged from disk');
 coldPurge.close();
 const coldClear=f.context.KrillMobile.storage.createLocalDb({indexedDB:localIdb,now:f.at});
 const cr=coldClear.clear();
 await localIdb.drain();
 assert.equal(await cr,true,'cold-tab clear opens IDB and wipes all rows');
 assert.equal(rows.size,0,'cold-tab clear leaves zero rows on disk');
 coldClear.close();f.cache.close();
});
test('localDb skips IDB openCursor scan below limit, retries warm after transient failure, and isolates throwing invalidate listeners',async()=>{
 const rows=new Map(),queue=[];let initialized=false,cursorScans=0,failTxOnce=false;
 const localIdb={
  open(){const req={};queue.push(()=>{const db={objectStoreNames:{contains:()=>initialized},createObjectStore(){initialized=true;return {createIndex(){}};},close(){db.closed=true;},transaction(){if(failTxOnce){failTxOnce=false;throw Error('transient tx fail');}const tx={abort(){tx.aborted=true;tx.onabort?.();},objectStore(){const cursorOver=list=>{cursorScans++;const r={};let at=0;const step=()=>{const k=list[at++];r.result=k===undefined?null:{value:clone(rows.get(k)),delete:()=>rows.delete(k),continue:()=>queue.unshift(step)};r.onsuccess?.();};queue.push(step);return r;};return {put(rec){queue.push(()=>rows.set(rec.k,clone(rec)));},delete(k){queue.push(()=>rows.delete(k));},clear(){queue.push(()=>rows.clear());},openCursor(){return cursorOver([...rows.keys()]);},index(){return {openCursor(h){return cursorOver([...rows.keys()].filter(k=>rows.get(k)?.host===h));}};}};}};queueMicrotask(()=>queue.push(()=>{if(!tx.aborted)tx.oncomplete?.();}));return tx;}};req.result=db;if(!initialized)req.onupgradeneeded?.();req.onsuccess?.();});return req;},
  async drain(){for(let i=0;i<80;i++){await Promise.resolve();if(queue.length)queue.shift()();}},
 };
 const f=fixture();
 const scope=f.context.KrillMobile.storage.identity(host,auth).scope;
 const db=f.context.KrillMobile.storage.createLocalDb({indexedDB:localIdb,now:f.at});
 const w1=db.set(host,scope,'chat','1',{items:[{id:'a',text:'one'}]});
 const w2=db.set(host,scope,'chat','2',{items:[{id:'b',text:'two'}]});
 await localIdb.drain();await w1;await w2;
 assert.equal(cursorScans,0,'normal localDb.set below limit performs zero openCursor full scans');
 db.close();
 // Transient tx failure in warm() must clear warmedHosts so retry succeeds.
 failTxOnce=true;
 const db2=f.context.KrillMobile.storage.createLocalDb({indexedDB:localIdb,now:f.at});
 const wFail=db2.warm(host,scope);await localIdb.drain();
 assert.equal(await wFail,0,'first transient warm failure returns 0');
 const wOk=db2.warm(host,scope);await localIdb.drain();
 assert.equal(await wOk,2,'retry warm after transient failure loads persisted entries');
 assert.equal(db2.get(host,scope,'chat','1').items[0].text,'one');
 db2.close();
 // Throwing invalidate listener must not block subsequent listeners.
 let notified=0;
 f.cache.onInvalidate(()=>{throw Error('bad listener');});
 f.cache.onInvalidate(()=>{notified++;});
 await settle(f,f.cache.removeHost(host));
 assert.equal(notified,1,'second subscriber still notified after first listener throws');
 // client.js profiles() memoizes removalKey SHA-256 across repeated reads until mutated.
 let shaCalls=0;
 const origSha=f.context.MkCrypto.sha256;
 f.context.MkCrypto.sha256=bytes=>{shaCalls++;return origSha(bytes);};
 f.store.set('krill-mobile-hosts-v1',JSON.stringify({active:host,hosts:[{id:host,...auth}]}));
 vm.runInContext(client,f.context);
 const ep=f.context.KrillMobile.transport.bootstrap();
 ep.profiles();ep.profiles();ep.profiles();ep.profiles();
 assert.equal(shaCalls,1,'memoized removalKey computes SHA-256 once across repeated profiles() calls');
 f.cache.close();
});
test('chatStorage enforces scope isolation, secret stripping, 7d TTL, LRU limits, quota fallback, and storage invalidation cascade',async()=>{
 const makeChatIdb=()=>{
  const rows=new Map(),queue=[],indexes=[];let initialized=false,failQuota=false;
  const api={rows,indexes,get failQuota(){return failQuota;},set failQuota(v){failQuota=v;},
   open(name,version){assert.equal(name,'krill-mobile-chat-cache');assert.equal(version,1);const req={};queue.push(()=>{const db={objectStoreNames:{contains:()=>initialized},createObjectStore(sn,opts){initialized=true;assert.equal(sn,'transcripts');assert.equal(opts.keyPath,'key');return {createIndex(n,kp,o){indexes.push([n,kp,o?.unique]);}};},close(){},transaction(){const tx={abort(){tx.aborted=true;tx.onabort?.();},objectStore(){const curOver=list=>{const r={};let i=0;const step=()=>{const k=list[i++];r.result=k===undefined?null:{value:clone(rows.get(k)),delete:()=>rows.delete(k),continue:()=>queue.unshift(step)};r.onsuccess?.();};queue.push(step);return r;};return {get(k){const r={};queue.push(()=>{r.result=clone(rows.get(k));r.onsuccess?.();});return r;},put(rec){queue.push(()=>{if(failQuota){tx.error={name:'QuotaExceededError'};tx.aborted=true;tx.onerror?.();}else rows.set(rec.key,clone(rec));});},delete(k){queue.push(()=>rows.delete(k));},clear(){queue.push(()=>rows.clear());},openCursor(){return curOver([...rows.keys()]);},index(n){return {openCursor(val){return curOver([...rows.keys()].filter(k=>rows.get(k)?.[n]===val));}};}};}};queueMicrotask(()=>queue.push(()=>{if(!tx.aborted)tx.oncomplete?.();}));return tx;}};req.result=db;if(!initialized)req.onupgradeneeded?.();req.onsuccess?.();});return req;},
   async drain(){for(let i=0;i<120;i++){await Promise.resolve();if(queue.length)queue.shift()();}},
  };
  return api;
 };
 const chatIdb=makeChatIdb(),channels=[],store=new Map(),f=fixture(undefined,store,channels);
 const chat=f.context.KrillMobile.storage.createChatStorage({indexedDB:chatIdb,now:f.at,maxSessions:3,maxBytes:16*1024});
 const meta=f.context.KrillMobile.storage.create({indexedDB:f.db,storage:f.context.localStorage,chatStorage:chat,now:f.at,broadcast:true});
 const scopeA=meta.identity(host,auth).scope,scopeB=meta.identity('relay:host-b',{device_id:'dev-b',credential:'b'.repeat(64)}).scope;
 const w1=chat.write({scope:scopeA,host,sessionId:1,agent:'claude',bound:true,offset:10,generation:'g1',pages:[{start:0,next:10}],items:[{id:'m1',kind:'assistant',text:'hello',secret:'DROP',credential:'DROP',token:'DROP',_retainedBytes:999}],extraSecret:'DROP'});
 const w2=chat.write({scope:scopeB,host:'relay:host-b',sessionId:1,agent:'codex',bound:true,offset:20,generation:'g2',items:[{id:'m2',kind:'assistant',text:'other'}]});
 await chatIdb.drain();await w1;await w2;
 assert.deepEqual(chatIdb.indexes.map(x=>x[0]).sort(),['at','host','scope']);
 const rawPersisted=JSON.stringify([...chatIdb.rows.values()]);
 assert(!rawPersisted.includes('DROP'),'secrets and internal fields are stripped');
 assert(!rawPersisted.includes('_retainedBytes'),'_retainedBytes stripped');
 assert.equal((await chat.read(scopeA,1)).agent,'claude','scope A reads its own session 1');
 assert.equal((await chat.read(scopeB,1)).agent,'codex','scope B reads isolated session 1');
 await chatIdb.drain();
 // LRU session eviction (maxSessions = 3)
 await f.tick(10);const w3=chat.write({scope:scopeA,host,sessionId:2,agent:'claude',bound:true,offset:5,generation:'g1',items:[{id:'m3',text:'two'}]});await chatIdb.drain();await w3;
 await f.tick(10);const w4=chat.write({scope:scopeA,host,sessionId:3,agent:'claude',bound:true,offset:5,generation:'g1',items:[{id:'m4',text:'three'}]});await chatIdb.drain();await w4;
 assert.equal(chat.size,3,'LRU caps memory at maxSessions');
 assert.equal(chatIdb.rows.size,3,'LRU caps IndexedDB at maxSessions');
 assert.equal(chat.peek(scopeA,1),null,'oldest untouched record evicted');
 // TTL 7d expiry
 await f.tick(7*86400000+1);
 const expiredRead=chat.read(scopeA,3);await chatIdb.drain();
 assert.equal(await expiredRead,null,'record expires after 7 days');
 // Invalidate / removeHost / clear cascade
 const w5=chat.write({scope:scopeA,host,sessionId:9,agent:'claude',bound:true,offset:1,generation:'g1',items:[{id:'m5',text:'keep-test'}]});
 const w6=chat.write({scope:scopeB,host:'relay:host-b',sessionId:9,agent:'codex',bound:true,offset:1,generation:'g2',items:[{id:'m6',text:'b-test'}]});
 await chatIdb.drain();await w5;await w6;
 const inv=meta.removeHost(host);await f.flush();await chatIdb.drain();await inv;
 assert.equal(chat.peek(scopeA,9),null,'removeHost clears matching host chat cache');
 assert.equal((await chat.read(scopeB,9)).agent,'codex','removeHost preserves other host chat cache');
 const clr=meta.clear();await f.flush();await chatIdb.drain();await clr;
 assert.equal(chat.size,0,'clear wipes chatStorage memory');
 assert.equal(chatIdb.rows.size,0,'clear wipes chatStorage IDB');
 // QuotaExceededError falls back quietly to memory-only
 chatIdb.failQuota=true;
 const wq=chat.write({scope:scopeA,host,sessionId:42,agent:'claude',bound:true,offset:3,generation:'gq',items:[{id:'mq',text:'mem-only'}]});
 await chatIdb.drain();
 assert.equal(await wq,false,'quota error resolves false instead of throwing');
 assert.equal(chat.peek(scopeA,42).items[0].text,'mem-only','memory cache stays usable on quota failure');
 chat.close();meta.close();f.cache.close();
});
test('chatStorage read epoch guards prevent resurrection, recursive strip removes nested secrets, clearKind & cross-tab clear/authChanged work',async()=>{
 const makeChatIdb=()=>{
  const rows=new Map(),queue=[];let initialized=false,paused=false;
  const api={rows,get paused(){return paused;},set paused(v){paused=v;},
   open(){const req={};queue.push(()=>{const db={objectStoreNames:{contains:()=>initialized},createObjectStore(){initialized=true;return {createIndex(){}};},close(){},transaction(){const tx={abort(){tx.aborted=true;tx.onabort?.();},objectStore(){const curOver=list=>{const r={};let i=0;const step=()=>{const k=list[i++];r.result=k===undefined?null:{value:clone(rows.get(k)),delete:()=>rows.delete(k),continue:()=>queue.unshift(step)};r.onsuccess?.();};queue.push(step);return r;};return {get(k){const r={};queue.push(()=>{r.result=clone(rows.get(k));r.onsuccess?.();});return r;},put(rec){queue.push(()=>rows.set(rec.key,clone(rec)));},delete(k){queue.push(()=>rows.delete(k));},clear(){queue.push(()=>rows.clear());},openCursor(){return curOver([...rows.keys()]);},index(n){return {openCursor(val){return curOver([...rows.keys()].filter(k=>rows.get(k)?.[n]===val));}};}};}};queueMicrotask(()=>queue.push(()=>{if(!tx.aborted)tx.oncomplete?.();}));return tx;}};req.result=db;if(!initialized)req.onupgradeneeded?.();req.onsuccess?.();});return req;},
   async drain(){for(let i=0;i<160;i++){await Promise.resolve();if(!paused&&queue.length)queue.shift()();}},
  };return api;
 };
 const chatIdb=makeChatIdb(),channels=[],store=new Map([['krill-mobile-hosts-v1',JSON.stringify({active:host,hosts:[{id:host,...auth}]})]]);
 const f1=fixture(undefined,store,channels);
 const chat1=f1.context.KrillMobile.storage.createChatStorage({indexedDB:chatIdb,now:f1.at,maxSessions:10,maxBytes:64*1024,broadcast:true});
 const meta1=f1.context.KrillMobile.storage.create({indexedDB:f1.db,storage:f1.context.localStorage,chatStorage:chat1,now:f1.at,broadcast:true});
 const scopeA=meta1.identity(host,auth).scope;
 // 1. Recursive sensitive key stripping (nested objects, arrays, circular refs).
 const cyc={id:'c1',text:'keep',meta:{nested:{password:'PASS_DROP',api_key:'KEY_DROP',access_token:'ATK_DROP',authorization:'AUTH_DROP',cookie:'CK_DROP',private_key:'PK_DROP',ok:'VISIBLE'},arr:[{secret:'S_DROP',label:'ok'}]}};
 cyc.self=cyc;
 const ws=chat1.write({scope:scopeA,host,sessionId:5,agent:'claude',bound:true,offset:2,generation:'g1',pages:[{start:0,next:2,secret:'PAGE_DROP'}],items:[cyc]});
 await chatIdb.drain();await ws;
 const raw=JSON.stringify([...chatIdb.rows.values()]);
 for(const bad of ['PASS_DROP','KEY_DROP','ATK_DROP','AUTH_DROP','CK_DROP','PK_DROP','S_DROP','PAGE_DROP'])assert(!raw.includes(bad),`must strip ${bad}`);
 assert(raw.includes('VISIBLE'),'non-sensitive nested fields stay intact');
 // 2. Read epoch guard against remove(), purgeHost(), clear(), and newer write().
 for(const race of ['remove','write','purgeHost','clear']){
  const f2=fixture(f1.db,store,channels);
  const chat2=f2.context.KrillMobile.storage.createChatStorage({indexedDB:chatIdb,now:f2.at,maxSessions:10,maxBytes:64*1024,broadcast:true});
  const wp=chat1.write({scope:scopeA,host,sessionId:10,agent:'claude',bound:true,offset:1,generation:'old',items:[{id:'old',text:'old'}]});
  await chatIdb.drain();await wp;
  chatIdb.paused=true;
  const rP=chat2.read(scopeA,10);
  await Promise.resolve();
  let mut;
  if(race==='remove')mut=chat2.remove(scopeA,10,false);
  else if(race==='write')mut=chat2.write({scope:scopeA,host,sessionId:10,agent:'codex',bound:true,offset:99,generation:'new',items:[{id:'new',text:'new'}]});
  else if(race==='purgeHost')mut=chat2.purgeHost(host,null,false);
  else mut=chat2.clear(false);
  chatIdb.paused=false;await chatIdb.drain();await mut;
  assert.equal(await rP,null,`read returns null when raced with ${race}`);
  if(race==='write')assert.equal(chat2.peek(scopeA,10).generation,'new','stale read cannot overwrite newer write');
  else assert.equal(chat2.peek(scopeA,10),null,`stale read cannot resurrect after ${race}`);
  chat2.close();f2.cache.close();
 }
 // 3. BroadcastChannel chat_clear propagates across tabs and cancels in-flight read.
 const f2=fixture(f1.db,store,channels);
 const chat2=f2.context.KrillMobile.storage.createChatStorage({indexedDB:chatIdb,now:f2.at,maxSessions:10,maxBytes:64*1024,broadcast:true});
 const wc=chat1.write({scope:scopeA,host,sessionId:20,agent:'claude',bound:true,offset:3,generation:'gc',items:[{id:'m',text:'x'}]});
 await chatIdb.drain();await wc;
 const r20=chat2.read(scopeA,20);await chatIdb.drain();await r20;
 assert(chat2.peek(scopeA,20),'tab2 populated');
 chat1.clear();await chatIdb.drain();
 assert.equal(chat2.peek(scopeA,20),null,'chat_clear broadcast wipes tab2 memory immediately');
 // 4. Unregistered host in chatStorage is purged on krill-mobile-hosts-v1 storage event.
 const ghostHost='relay:unregistered';
 const ghostScope=meta1.identity(ghostHost,{device_id:'gd',credential:'d'.repeat(64)}).scope;
 const wg=chat1.write({scope:ghostScope,host:ghostHost,sessionId:7,agent:'claude',bound:true,offset:1,generation:'gg',items:[{id:'g',text:'ghost'}]});
 await chatIdb.drain();await wg;
 store.set('krill-mobile-hosts-v1',JSON.stringify({active:host,hosts:[{id:host,...auth}]}));
 const evH=new Event('storage');evH.key='krill-mobile-hosts-v1';f1.events.dispatchEvent(evH);
 await f1.flush();await chatIdb.drain();
 assert.equal(chat1.peek(ghostScope,7),null,'unregistered host purged on authChanged');
 // 5. localDb.clearKind('chat') wipes only chat entries and preserves hub/ws metadata.
 const ldbIdb=makeChatIdb();
 const ldb=f1.context.KrillMobile.storage.createLocalDb({indexedDB:ldbIdb,now:f1.at});
 const ls1=ldb.set(host,scopeA,'hub','main',{bots:[]});await ldbIdb.drain();await ls1;
 const ls2=ldb.set(host,scopeA,'chat','55',{items:[{id:'c'}]});await ldbIdb.drain();await ls2;
 const lc=ldb.clearKind('chat');await ldbIdb.drain();await lc;
 assert(ldb.get(host,scopeA,'hub','main'),'hub survives clearKind(chat)');
 assert.equal(ldb.get(host,scopeA,'chat','55'),null,'chat cleared by clearKind(chat)');
 // 6. storage event for krill-mobile-ui-v1 with chatLocalCache=false clears chat caches.
 const wu=chat1.write({scope:scopeA,host,sessionId:30,agent:'claude',bound:true,offset:2,generation:'gu',items:[{id:'u',text:'ui'}]});
 await chatIdb.drain();await wu;
 f1.context.KrillMobile.localDb.set(host,scopeA,'chat','30',{items:[{id:'u'}]});
 store.set('krill-mobile-ui-v1',JSON.stringify({chatLocalCache:false}));
 const evU=new Event('storage');evU.key='krill-mobile-ui-v1';f1.events.dispatchEvent(evU);
 await f1.flush();await chatIdb.drain();
 assert.equal(chat1.peek(scopeA,30),null,'chatLocalCache=false storage event clears chatStorage');
 assert.equal(f1.context.KrillMobile.localDb.get(host,scopeA,'chat','30'),null,'chatLocalCache=false storage event clears localDb chat');
 chat1.close();chat2.close();meta1.close();f1.cache.close();f2.cache.close();ldb.close();
});
