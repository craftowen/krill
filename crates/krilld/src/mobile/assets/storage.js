// Metadata cache only. Credentials keep their existing localStorage durability contract.
(()=>{
 const M=globalThis.KrillMobile||={},DB='krill-mobile-metadata',VERSION=1,STORE='snapshots',LEGACY='krill-mobile-snapshot-v1',TTL=86400000,LIMIT=32;
 const LOCAL_DB='krill-mobile-localdb-v1',LOCAL_STORE='entries',LOCAL_LIMIT=96,LOCAL_MAX_CHARS=160000;
 const SEED_PREFIX='krill-mobile-seed-v1:';
 const VISIBILITY=['asleep','default_branch','automation','external','external_shown'];
 const pick=(value,keys)=>Object.fromEntries(keys.filter(k=>['string','number','boolean'].includes(typeof value?.[k])||value?.[k]===null).map(k=>[k,value[k]]));
 const cleanIcon=v=>{if(!v||typeof v!=='object')return undefined;if(v.kind==='emoji'&&typeof v.value==='string'&&v.value.trim().length>0&&v.value.length<=16)return {kind:'emoji',value:v.value};if(v.kind==='lucide'&&typeof v.value==='string'&&/^[A-Za-z0-9]{1,32}$/.test(v.value))return {kind:'lucide',value:v.value};if(v.kind==='image'&&typeof v.hash==='string'&&/^[0-9a-f]{16,64}$/.test(v.hash))return {kind:'image',hash:v.hash};return undefined;};
 const cleanVisibility=v=>{if(!v||typeof v!=='object'||Array.isArray(v))return undefined;const out={};let any=false;for(const k of VISIBILITY)if(typeof v[k]==='boolean'){out[k]=v[k];any=true;}return any?out:undefined;};
 const cleanOrders=v=>Array.isArray(v)&&v.length>0&&v.length<=4&&v.every(n=>typeof n==='number'&&Number.isFinite(n)&&n>=0)?v.slice():undefined;
 const rows=(values,keys,extra)=>Array.isArray(values)?values.slice(0,256).map(v=>{const out=pick(v,keys);extra?.(v,out);return out;}):[];
 // Explicit allowlists keep transcripts, questions, approvals, credentials and future payloads out.
 function metadata(data){return {etag:null,host:pick(data?.host,['display_name','platform']),truncated:!!data?.truncated||['sessions','repositories','workspaces'].some(key=>Array.isArray(data?.[key])&&data[key].length>256),capabilities:{},
  sessions:rows(data?.sessions,['id','state','agent','title','foreground','cwd','exited','branch','added','deleted','repo_key','worktree_key','group_label','group_path','state_source','state_confidence','state_since_unix_ns']),
  repositories:rows(data?.repositories,['key','label','path','removed','remote','badge_color'],(v,out)=>{const icon=cleanIcon(v?.icon);if(icon)out.icon=icon;}),
  workspaces:rows(data?.workspaces,['key','label','path','repo_key','pinned','branch','depth','primary','parent','status','badge_color'],(v,out)=>{const icon=cleanIcon(v?.icon),visibility=cleanVisibility(v?.visibility),orders=cleanOrders(v?.orders);if(icon)out.icon=icon;if(visibility)out.visibility=visibility;if(orders)out.orders=orders;})};}
 const identity=(host,auth)=>auth?.device_id&&auth?.credential?{host,device:auth.device_id,scope:JSON.stringify([host,auth.device_id,MkCrypto.hex(MkCrypto.sha256(MkCrypto.enc.encode(auth.credential)))])}:null;
 function createLocalDb({indexedDB,timeout=1500,now=()=>Date.now()}={}){
  try{indexedDB??=globalThis.indexedDB;}catch{}
  const mem=new Map(),warmed=new Map(),warmListeners=new Set(),kindEpochs=new Map();let conn=null,opening=null,closed=false,disabled=false,backoffUntil=0;
  const kEpoch=k=>kindEpochs.get(k)||0;
  const keyOf=(scope,kind,id)=>`${scope}\0${kind}\0${id}`;
  const isFresh=r=>r&&typeof r.at==='number'&&r.at<=now()&&now()-r.at<TTL;
  const remember=r=>{let evicted=false;mem.delete(r.k);mem.set(r.k,r);while(mem.size>LOCAL_LIMIT){mem.delete(mem.keys().next().value);evicted=true;}return evicted;};
  function open(){
   if(closed||disabled||!indexedDB)return Promise.resolve(null);if(conn)return Promise.resolve(conn);if(opening)return opening;
   opening=new Promise(resolve=>{let done=false,req;const finish=(db,permanent=false)=>{if(done){db?.close();return;}done=true;clearTimeout(tmr);if(!db&&permanent)disabled=true;conn=db;resolve(db);},tmr=setTimeout(()=>finish(null,false),timeout);
    try{req=indexedDB.open(LOCAL_DB,1);req.onupgradeneeded=()=>{const db=req.result;if(!db.objectStoreNames.contains(LOCAL_STORE)){const st=db.createObjectStore(LOCAL_STORE,{keyPath:'k'});st.createIndex('host','host',{unique:false});}};
     req.onsuccess=()=>{const db=req.result;db.onversionchange=()=>{db.close();conn=null;disabled=true;};db.onclose=()=>{if(conn===db)conn=null;};if(closed)db.close();finish(closed?null:db,false);};req.onerror=req.onblocked=()=>finish(null,true);
    }catch{finish(null,true);}
   }).finally(()=>opening=null);return opening;
  }
  async function tx(mode,run){const db=await open();if(!db||closed)return null;return new Promise(resolve=>{let done=false,t,val=null;const finish=r=>{if(done)return;done=true;clearTimeout(tmr);resolve(r);},tmr=setTimeout(()=>{try{t?.abort();}catch{}finish(null);},timeout);
   try{t=db.transaction(LOCAL_STORE,mode);t.oncomplete=()=>finish({val});t.onerror=t.onabort=()=>finish(null);run(t.objectStore(LOCAL_STORE),v=>val=v);}catch{finish(null);}
  });}
  function warm(host,scope){
   if(!host||!scope)return Promise.resolve(0);
   if(warmed.has(scope))return warmed.get(scope);
   const p=(async()=>{
    let loaded=0;const ep=new Map(kindEpochs);
    const res=await tx('readonly',store=>{
     const req=typeof store.index==='function'?store.index('host').openCursor(host):store.openCursor();
     req.onsuccess=()=>{const c=req.result;if(!c)return;const r=c.value;if(r&&r.host===host&&r.scope===scope&&isFresh(r)&&!mem.has(r.k)&&kEpoch(r.kind)===(ep.get(r.kind)||0)){remember(r);loaded++;}c.continue();};
    });
    if(!res){if(warmed.get(scope)===p)warmed.delete(scope);return 0;}
    if(loaded>0)for(const fn of warmListeners)try{fn(host,scope);}catch{}
    return loaded;
   })();
   warmed.set(scope,p);
   return p;
  }
  function get(host,scope,kind,id){
   if(!host||!scope||!kind||id===undefined||id===null)return null;
   const r=mem.get(keyOf(scope,kind,String(id)));
   if(!r||r.host!==host||!isFresh(r))return null;
   return r.data;
  }
  function set(host,scope,kind,id,data){
   if(!host||!scope||!kind||id===undefined||id===null||data===undefined||data===null)return Promise.resolve(false);
   let serialized='';try{serialized=JSON.stringify(data);}catch{return Promise.resolve(false);}
   if(!serialized||serialized.length>LOCAL_MAX_CHARS)return Promise.resolve(false);
   const rec={k:keyOf(scope,kind,String(id)),host,scope,kind,id:String(id),at:now(),data};
   const evicted=remember(rec);
   const oldest=mem.values().next().value;
   const needsPrune=evicted||mem.size>=LOCAL_LIMIT||(oldest&&!isFresh(oldest));
   if(needsPrune)for(const [k,r] of mem)if(!isFresh(r))mem.delete(k);
   if(now()<backoffUntil)return Promise.resolve(false);
   return tx('readwrite',store=>{
    try{store.put(rec);}catch{store.put({...rec,data:JSON.parse(serialized)});}
    if(!needsPrune)return;
    const cur=store.openCursor();const rows=[];
    cur.onsuccess=()=>{const c=cur.result;if(c){const v=c.value;if(!isFresh(v))c.delete();else rows.push([v.k,v.at]);c.continue();return;}if(rows.length>LOCAL_LIMIT){rows.sort((a,b)=>a[1]-b[1]);for(const [oldKey] of rows.slice(0,rows.length-LOCAL_LIMIT))store.delete(oldKey);}};
   }).then(res=>{if(!res)backoffUntil=now()+60000;return Boolean(res);});
  }
  function del(host,scope,kind,id){
   if(!scope||!kind||id===undefined||id===null)return Promise.resolve(false);
   const k=keyOf(scope,kind,String(id));mem.delete(k);
   return tx('readwrite',store=>{store.delete(k);}).then(Boolean);
  }
  const delWhere=(match,idxHost)=>{
   for(const [k,r] of [...mem])if(match(r))mem.delete(k);
   return tx('readwrite',store=>{const cur=idxHost&&typeof store.index==='function'?store.index('host').openCursor(idxHost):store.openCursor();cur.onsuccess=()=>{const c=cur.result;if(!c)return;const r=c.value;if(!isFresh(r)||match(r))c.delete();c.continue();};}).then(Boolean);
  };
  function purgeHost(host,keepScope=null){
   if(!host)return Promise.resolve(false);
   for(const s of [...warmed.keys()])if(s!==keepScope){try{if(JSON.parse(s)[0]===host)warmed.delete(s);}catch{}}
   return delWhere(r=>r.host===host&&r.scope!==keepScope,host);
  }
  function clearKind(kind){if(!kind)return Promise.resolve(false);kindEpochs.set(kind,kEpoch(kind)+1);return delWhere(r=>r.kind===kind);}
  function clear(){mem.clear();warmed.clear();kindEpochs.clear();return tx('readwrite',store=>store.clear()).then(Boolean);}
  return {warm,ready:(host,scope)=>warm(host,scope),get,set,del,purgeHost,clearKind,clear,hosts:()=>[...new Set([...mem.values()].map(r=>r.host))],onWarm(fn){warmListeners.add(fn);return ()=>warmListeners.delete(fn);},close(){closed=true;conn?.close();warmListeners.clear();}};
 }
 const sharedLocalDb=createLocalDb();
 M.localDb=sharedLocalDb;
 const CHAT_DB='krill-mobile-chat-cache',CHAT_STORE='transcripts',CHAT_TTL=7*86400000,CHAT_LIMIT=50,CHAT_MAX_BYTES=32*1024*1024,CHAT_ITEM_MAX_BYTES=256*1024;
 const utf8Len=s=>{try{return typeof TextEncoder!=='undefined'?new TextEncoder().encode(s).length:s.length*2;}catch{return s.length*2;}};
 function createChatStorage({indexedDB,timeout=1500,now=()=>Date.now(),maxSessions=CHAT_LIMIT,maxBytes=CHAT_MAX_BYTES,ttl=CHAT_TTL,maxItemBytes=CHAT_ITEM_MAX_BYTES,broadcast=true}={}){
  try{indexedDB??=globalThis.indexedDB;}catch{}
  const mem=new Map(),keyEpoch=new Map();let conn=null,opening=null,closed=false,disabled=false,backoffUntil=0,totalBytes=0,globalEpoch=0,channel;
  try{if(broadcast&&globalThis.BroadcastChannel)channel=new BroadcastChannel(CHAT_DB);}catch{}
  const announce=m=>{try{channel?.postMessage(m);}catch{}};
  const bumpKey=k=>keyEpoch.set(k,(keyEpoch.get(k)||0)+1);
  const keyOf=(scope,sid)=>`${scope}\0${sid}`;
  const hostOf=(scope,host)=>{if(typeof host==='string'&&host)return host;try{const p=JSON.parse(scope);return typeof p?.[0]==='string'?p[0]:'';}catch{return '';}};
  const isFresh=r=>r&&typeof r.at==='number'&&r.at<=now()&&now()-r.at<ttl;
  const dropMem=k=>{const prev=mem.get(k);if(!prev)return false;mem.delete(k);totalBytes-=prev.bytes||0;if(totalBytes<0)totalBytes=0;return true;};
  const touchMem=r=>{dropMem(r.key);mem.set(r.key,r);totalBytes+=r.bytes||0;};
  const evictMem=()=>{const expired=[],evicted=[];for(const [k,r] of mem)if(!isFresh(r))expired.push(k);for(const k of expired){dropMem(k);evicted.push(k);}while(mem.size>maxSessions||totalBytes>maxBytes){const old=mem.keys().next().value;if(old===undefined)break;dropMem(old);evicted.push(old);}return evicted;};
  const DROP=/^(?:_retainedBytes|credentials?|secret|client_secret|passwd|password|auth(?:orization)?|api_?key|cookie|private_key|(?:access|refresh|auth|id|session)?_?token)$/i;
  const strip=(v,d=0,seen)=>{
   if(!v||typeof v!=='object')return v;if(d>16)return;
   seen||=new WeakSet();if(seen.has(v))return;seen.add(v);
   const o=Array.isArray(v)?v.map(x=>strip(x,d+1,seen)):Object.fromEntries(Object.entries(v).flatMap(([k,val])=>{if(DROP.test(k))return[];const sv=strip(val,d+1,seen);return sv===undefined?[]:[[k,sv]];}));
   seen.delete(v);return o;
  };
  const sanitizeItem=it=>{
   if(!it||typeof it!=='object'||Array.isArray(it))return null;
   const c=strip(it);if(!c||typeof c!=='object'||Array.isArray(c))return null;
   let s='';try{s=JSON.stringify(c);}catch{return null;}
   if(utf8Len(s)>maxItemBytes){
    for(const f of ['text','translated_text','output','content'])if(typeof c[f]==='string'&&c[f].length>4000)c[f]=c[f].slice(0,4000);
    try{s=JSON.stringify(c);}catch{return null;}
    if(utf8Len(s)>maxItemBytes)return null;
   }
   return c;
  };
  const sanitize=(input)=>{
   const scope=typeof input?.scope==='string'&&input.scope?input.scope:'';
   const rawSid=input?.sessionId;
   if(!scope||rawSid===undefined||rawSid===null||rawSid==='')return null;
   const sid=typeof rawSid==='number'&&Number.isSafeInteger(rawSid)&&rawSid>0?rawSid:String(rawSid);
   const host=hostOf(scope,input.host);if(!host)return null;
   const pages=Array.isArray(input.pages)?input.pages.filter(p=>p&&typeof p==='object'&&!Array.isArray(p)&&Number.isSafeInteger(p.start)&&Number.isSafeInteger(p.next)&&p.start>=0&&p.next>=0&&p.start!==p.next).slice(-4).map(p=>({start:p.start,next:p.next})):[];
   const rawItems=Array.isArray(input.items)?input.items:[];
   const items=[];let bytes=0;const cap=Math.max(1024,maxBytes);
   for(let i=rawItems.length-1;i>=0;i--){
    const c=sanitizeItem(rawItems[i]);if(!c)continue;
    const n=utf8Len(JSON.stringify(c));
    if(bytes+n>cap&&items.length)break;
    if(bytes+n>cap)continue;
    bytes+=n;items.push(c);
   }
   items.reverse();
   const rec={
    key:keyOf(scope,sid),scope,host,sessionId:sid,
    at:typeof input.at==='number'&&Number.isFinite(input.at)&&input.at<=now()?input.at:now(),
    agent:typeof input.agent==='string'?input.agent:'',
    bound:!!input.bound,
    offset:typeof input.offset==='number'&&Number.isFinite(input.offset)&&input.offset>=0?input.offset:0,
    generation:typeof input.generation==='string'?input.generation:'',
    ...(typeof input.clearedAtMs==='number'&&Number.isFinite(input.clearedAtMs)?{clearedAtMs:input.clearedAtMs}:{}),
    pages,items,bytes:0,
   };
   rec.bytes=utf8Len(JSON.stringify(rec));
   return rec.bytes<=cap?rec:null;
  };
  function open(){
   if(closed||disabled||!indexedDB)return Promise.resolve(null);if(conn)return Promise.resolve(conn);if(opening)return opening;
   opening=new Promise(resolve=>{let done=false,req;const finish=(db,permanent=false)=>{if(done){db?.close();return;}done=true;clearTimeout(tmr);if(!db&&permanent)disabled=true;conn=db;resolve(db);},tmr=setTimeout(()=>finish(null,false),timeout);
    try{req=indexedDB.open(CHAT_DB,1);req.onupgradeneeded=()=>{const db=req.result;if(!db.objectStoreNames.contains(CHAT_STORE)){const st=db.createObjectStore(CHAT_STORE,{keyPath:'key'});st.createIndex('scope','scope',{unique:false});st.createIndex('host','host',{unique:false});st.createIndex('at','at',{unique:false});}};
     req.onsuccess=()=>{const db=req.result;db.onversionchange=()=>{db.close();conn=null;disabled=true;};db.onclose=()=>{if(conn===db)conn=null;};if(closed)db.close();finish(closed?null:db,false);};req.onerror=req.onblocked=()=>finish(null,true);
    }catch{finish(null,true);}
   }).finally(()=>opening=null);return opening;
  }
  async function tx(mode,run){const db=await open();if(!db||closed)return null;return new Promise(resolve=>{let done=false,t,val=null,quota=false;const finish=r=>{if(done)return;done=true;clearTimeout(tmr);resolve(quota?{quota:true}:r);},tmr=setTimeout(()=>{try{t?.abort();}catch{}finish(null);},timeout);
   try{t=db.transaction(CHAT_STORE,mode);t.oncomplete=()=>finish({val});t.onerror=()=>{if(t.error?.name==='QuotaExceededError')quota=true;finish(null);};t.onabort=()=>{if(t.error?.name==='QuotaExceededError')quota=true;finish(null);};run(t.objectStore(CHAT_STORE),v=>val=v);}catch(e){if(e?.name==='QuotaExceededError')quota=true;finish(null);}
  });}
  function peek(scope,sid){
   if(!scope||sid===undefined||sid===null||sid==='')return null;
   const k=keyOf(scope,sid),r=mem.get(k);
   if(!r||r.scope!==scope||!isFresh(r)){if(r)dropMem(k);return null;}
   touchMem(r);return r;
  }
  async function read(scope,sid){
   if(!scope||sid===undefined||sid===null||sid==='')return null;
   const hit=peek(scope,sid);if(hit)return hit;
   const k=keyOf(scope,sid),g0=globalEpoch,k0=keyEpoch.get(k)||0;
   const res=await tx('readonly',(store,set)=>{const req=store.get(k);req.onsuccess=()=>set(req.result||null);});
   if(closed||globalEpoch!==g0||(keyEpoch.get(k)||0)!==k0)return null;
   const r=res?.val;
   if(!r||r.key!==k||r.scope!==scope||!isFresh(r))return null;
   const touched={...r,at:now()};touchMem(touched);evictMem();
   if(now()>=backoffUntil)tx('readwrite',store=>{if(closed||globalEpoch!==g0||(keyEpoch.get(k)||0)!==k0)return;try{store.put(touched);}catch{}}).catch(()=>{});
   return touched;
  }
  function write(input){
   const rec=sanitize(input);if(!rec)return Promise.resolve(false);
   bumpKey(rec.key);touchMem(rec);const evicted=evictMem();
   if(now()<backoffUntil)return Promise.resolve(false);
   return tx('readwrite',store=>{
    store.put(rec);
    for(const k of evicted)try{store.delete(k);}catch{}
    const cur=store.openCursor();const rows=[];
    cur.onsuccess=()=>{const c=cur.result;if(c){const v=c.value;if(!isFresh(v))c.delete();else rows.push([v.key,Number(v.at)||0,Number(v.bytes)||0]);c.continue();return;}
     rows.sort((a,b)=>a[1]-b[1]);let sum=rows.reduce((s,x)=>s+x[2],0),cnt=rows.length;
     for(const [ok,,ob] of rows){if(cnt<=maxSessions&&sum<=maxBytes)break;if(ok===rec.key)continue;store.delete(ok);cnt--;sum-=ob;}
    };
   }).then(res=>{if(!res||res.quota){backoffUntil=now()+60000;if(res?.quota)disabled=false;return false;}return true;});
  }
  function remove(scope,sid,send=true){
   if(!scope||sid===undefined||sid===null||sid==='')return Promise.resolve(false);
   const k=keyOf(scope,sid);bumpKey(k);dropMem(k);if(send)announce({type:'chat_remove',scope,sid});
   return tx('readwrite',store=>{store.delete(k);}).then(r=>!!r&&!r.quota);
  }
  const delWhere=(match,idxHost)=>{
   globalEpoch++;for(const [k,r] of [...mem])if(match(r))dropMem(k);
   return tx('readwrite',store=>{const cur=idxHost&&typeof store.index==='function'?store.index('host').openCursor(idxHost):store.openCursor();cur.onsuccess=()=>{const c=cur.result;if(!c)return;const r=c.value;if(!isFresh(r)||match(r))c.delete();c.continue();};}).then(r=>!!r&&!r.quota);
  };
  function purgeHost(host,keepScope=null,send=true){
   if(!host)return Promise.resolve(false);
   if(send)announce({type:'chat_purge',host,keepScope});
   return delWhere(r=>r.host===host&&r.scope!==keepScope,host);
  }
  const pruneScopes=allowed=>delWhere(r=>!allowed.has(r.scope));
  function clear(send=true){globalEpoch++;keyEpoch.clear();mem.clear();totalBytes=0;if(send)announce({type:'chat_clear'});return tx('readwrite',store=>store.clear()).then(r=>!!r&&!r.quota);}
  if(channel)channel.onmessage=e=>{const m=e.data;if(m?.type==='chat_clear')clear(false);else if(m?.type==='chat_purge'&&typeof m.host==='string')purgeHost(m.host,m.keepScope??null,false);else if(m?.type==='chat_remove'&&typeof m.scope==='string')remove(m.scope,m.sid,false);};
  return {peek,read,write,remove,purgeHost,pruneScopes,clear,hosts:()=>[...new Set([...mem.values()].map(r=>r.host))],close(){closed=true;conn?.close();try{channel?.close();}catch{}},get size(){return mem.size;},get bytes(){return totalBytes;}};
 }
 const sharedChatStorage=createChatStorage();
 M.chatStorage=sharedChatStorage;
 function create({indexedDB,storage,chatStorage=sharedChatStorage,timeout=1500,now=()=>Date.now(),broadcast=true}={}){
  try{indexedDB??=globalThis.indexedDB;}catch{}try{storage??=globalThis.localStorage;}catch{}
  const memory=new Map(),revisions=new Map(),identities=new Map(),lifetimes=new Map(),listeners=new Set();let connection=null,opening=null,closed=false,disabled=false,channel,writeBackoffUntil=0;
  try{if(broadcast&&globalThis.BroadcastChannel)channel=new BroadcastChannel(DB);}catch{}
  const revision=scope=>revisions.get(scope)||0,bump=scope=>revisions.set(scope,revision(scope)+1);
  const announce=message=>{try{channel?.postMessage(message);}catch{}};
  const fresh=record=>record?.schema===VERSION&&typeof record.at==='number'&&record.at<=now()&&now()-record.at<TTL;
  const validSnapshot=data=>data&&typeof data==='object'&&!Array.isArray(data)&&['sessions','repositories','workspaces'].every(key=>Array.isArray(data[key])&&data[key].length<=256)&&data.sessions.every(s=>Number.isSafeInteger(s?.id)&&s.id>0);
  function purgeSeed(host,keep=null){try{const key=SEED_PREFIX+host;if(keep===null||JSON.parse(storage?.getItem(key)||'null')?.scope!==keep)storage?.removeItem(key);}catch{try{storage?.removeItem(SEED_PREFIX+host);}catch{}}}
  function remember(record){memory.delete(record.scope);memory.set(record.scope,record);while(memory.size>LIMIT)memory.delete(memory.keys().next().value);}
  function open(){
   if(closed||disabled||!indexedDB)return Promise.resolve(null);if(connection)return Promise.resolve(connection);if(opening)return opening;
   opening=new Promise(resolve=>{let done=false,request;const finish=db=>{if(done){db?.close();return;}done=true;clearTimeout(timer);if(!db)disabled=true;connection=db;resolve(db);},timer=setTimeout(()=>finish(null),timeout);
    try{request=indexedDB.open(DB,VERSION);request.onupgradeneeded=()=>{const db=request.result;if(!db.objectStoreNames.contains(STORE)){const store=db.createObjectStore(STORE,{keyPath:'scope'});store.createIndex('host','host',{unique:false});}};
     request.onsuccess=()=>{const db=request.result;db.onversionchange=()=>{db.close();connection=null;disabled=true;};db.onclose=()=>{if(connection===db)connection=null;};if(closed)db.close();finish(closed?null:db);};request.onerror=request.onblocked=()=>finish(null);
    }catch{finish(null);}
   }).finally(()=>opening=null);return opening;
  }
  async function transaction(mode,run){const db=await open();if(!db||closed)return null;return new Promise(resolve=>{let done=false,tx,value=null;const finish=result=>{if(done)return;done=true;clearTimeout(timer);resolve(result);},timer=setTimeout(()=>{try{tx?.abort();}catch{}finish(null);},timeout);
   try{tx=db.transaction(STORE,mode);tx.oncomplete=()=>finish({value});tx.onerror=tx.onabort=()=>finish(null);run(tx.objectStore(STORE),v=>value=v);}catch{finish(null);}
  });}
  async function persist(record,allowed=()=>true){if(now()<writeBackoffUntil)return false;const result=await transaction('readwrite',(store,set)=>{if(!allowed()){set(false);return;}store.put(record);set(true);});if(!result)writeBackoffUntil=now()+60000;return result?.value===true;}
  function legacy(id){try{const raw=JSON.parse(storage?.getItem(LEGACY)||'null'),book=JSON.parse(storage?.getItem('krill-mobile-hosts-v1')||'null'),auth=book?.hosts?.find(h=>h.id===id.host);if(book?.active===id.host&&identity(id.host,auth)?.scope===id.scope&&raw?.device===id.device)return {schema:VERSION,...id,at:now(),data:metadata(raw.data)};}catch{}return null;}
  async function prune(host,keep=null){return transaction('readwrite',store=>{const request=store.openCursor();request.onsuccess=()=>{const cursor=request.result;if(!cursor)return;const row=cursor.value;if(!fresh(row)||row.host===host&&row.scope!==keep)cursor.delete();cursor.continue();};});}
  function purgeLegacy(host){try{const book=JSON.parse(storage?.getItem('krill-mobile-hosts-v1')||'null'),raw=JSON.parse(storage?.getItem(LEGACY)||'null'),auth=book?.hosts?.find(h=>h.id===host);if(book?.active===host&&raw?.device===auth?.device_id||[...identities.values()].some(id=>id.host===host&&id.device===raw?.device))storage?.removeItem(LEGACY);}catch{}}
  function invalidate(host,keep=null,send=true){let retired=false;for(const [scope,id] of identities)if(id.host===host&&scope!==keep){retired=true;bump(scope);if(lifetimes.has(scope))lifetimes.get(scope).active=false;memory.delete(scope);}purgeSeed(host,keep);if(keep===null||retired)purgeLegacy(host);sharedLocalDb.purgeHost(host,keep);chatStorage?.purgeHost?.(host,keep);for(const fn of listeners)try{fn(host,keep);}catch{}if(send)announce({type:'invalidate',host,keep});return prune(host,keep);}
  if(channel)channel.onmessage=event=>{const m=event.data;if(m?.type==='invalidate'&&typeof m.host==='string')invalidate(m.host,m.keep,false);else if(m?.type==='changed'&&typeof m.scope==='string'){bump(m.scope);memory.delete(m.scope);}};
  const authChanged=()=>{let hosts;try{hosts=JSON.parse(storage?.getItem('krill-mobile-hosts-v1')||'null')?.hosts;}catch{}const byHost=new Map(),allowed=new Set(),seen=new Set();for(const h of Array.isArray(hosts)?hosts:[]){const sc=h?.id&&identity(h.id,h)?.scope||null;if(h?.id)byHost.set(h.id,sc);if(sc)allowed.add(sc);}const inv=(h,k)=>{if(!seen.has(h)){seen.add(h);invalidate(h,k,false);}};for(const [sc,r] of identities)if(!allowed.has(sc))inv(r.host,byHost.get(r.host)??null);try{for(let i=(storage?.length||0)-1;i>=0;i--){const k=storage.key(i),h=k?.startsWith(SEED_PREFIX)?k.slice(SEED_PREFIX.length):'';if(!h||seen.has(h))continue;let sc=null;try{sc=JSON.parse(storage.getItem(k)||'null')?.scope||null;}catch{}const keep=byHost.get(h)??null;if(!byHost.has(h)||sc!==keep)inv(h,keep);}}catch{}for(const m of [sharedLocalDb,chatStorage])for(const h of m?.hosts?.()||[])if(!byHost.has(h))inv(h,null);chatStorage?.pruneScopes?.(allowed);};
  const storageEvent=e=>{if(e.key===null||e.key==='krill-mobile-hosts-v1')authChanged();if(e.key===null){sharedLocalDb.clear();chatStorage?.clear?.(false);}else if(e.key==='krill-mobile-ui-v1')try{if(JSON.parse(storage?.getItem(e.key)||'null')?.chatLocalCache===false){if(M.store?.preferences)M.store.preferences.chatLocalCache=false;sharedLocalDb.clearKind?.('chat');chatStorage?.clear?.(false);}}catch{}};globalThis.addEventListener?.('storage',storageEvent);
  return {identity,metadata,onInvalidate(fn){listeners.add(fn);return ()=>listeners.delete(fn);},
   bind(host,auth){const id=identity(host,auth);if(!id)return null;let stopped=false,epoch=0;identities.set(id.scope,id);let lifetime=lifetimes.get(id.scope);if(!lifetime?.active){lifetime={active:true};lifetimes.set(id.scope,lifetime);}const start=revision(id.scope);if(!revisions.has(id.scope))revisions.set(id.scope,start);
    // Remove older auth generations; this read never grants server permissions.
    invalidate(host,id.scope);const valid=()=>!closed&&!stopped&&lifetime.active;
    // Seed the first synchronous render without waiting for IndexedDB. Keep the same TTL and allowlist.
    if(!memory.has(id.scope))try{const seed=JSON.parse(storage?.getItem(SEED_PREFIX+host)||'null'),record={schema:VERSION,...id,at:seed?.at,data:seed?.snapshot};if(seed?.scope===id.scope&&fresh(record)&&validSnapshot(record.data))remember({...record,data:metadata(record.data)});}catch{}
    return {scope:id.scope,peek(){if(!valid())return null;const record=memory.get(id.scope);return fresh(record)?metadata(record.data):null;},
     async hydrate(){if(!valid())return null;const before=epoch,rev=revision(id.scope),hit=memory.get(id.scope);if(fresh(hit)){await Promise.resolve();return valid()&&epoch===before&&revision(id.scope)===rev?metadata(hit.data):null;}
      const result=await transaction('readonly',(store,set)=>{const request=store.get(id.scope);request.onsuccess=()=>set(request.result);});
      if(!valid()||epoch!==before||revision(id.scope)!==rev)return null;
      let record=result?.value;if(!fresh(record)||record.scope!==id.scope||record.host!==id.host||record.device!==id.device)record=null;
      if(!record){record=legacy(id);if(record){remember(record);if(await persist(record,()=>valid()&&epoch===before&&revision(id.scope)===rev))try{storage?.removeItem(LEGACY);}catch{}}}
      if(!valid()||epoch!==before||revision(id.scope)!==rev)return null;if(record){remember(record);return metadata(record.data);}return null;
     },
     write(data){if(!valid())return Promise.resolve(false);epoch++;bump(id.scope);const record={schema:VERSION,...id,at:now(),data:metadata(data)};remember(record);const current=epoch;
      try{storage?.setItem(SEED_PREFIX+host,JSON.stringify({scope:id.scope,at:record.at,snapshot:record.data}));}catch{}
      return persist(record,()=>valid()&&epoch===current).then(ok=>{if(ok&&valid()&&epoch===current){announce({type:'changed',scope:id.scope});try{storage?.removeItem(LEGACY);}catch{}}return ok;});},
     close(){stopped=true;epoch++;},remove(){stopped=true;epoch++;bump(id.scope);memory.delete(id.scope);return invalidate(host);}
    };
   },removeHost:host=>invalidate(host),
   close(){closed=true;connection?.close();channel?.close();globalThis.removeEventListener?.('storage',storageEvent);listeners.clear();},
   async clear(){for(const scope of revisions.keys()){bump(scope);if(lifetimes.has(scope))lifetimes.get(scope).active=false;}memory.clear();try{for(let i=storage.length-1;i>=0;i--){const key=storage.key(i);if(key?.startsWith(SEED_PREFIX))storage.removeItem(key);}storage.removeItem(LEGACY);storage.removeItem('krill-mobile-repo-icons-v1');}catch{}sharedLocalDb.clear();chatStorage?.clear?.();const result=await transaction('readwrite',store=>store.clear());return !!result;}
  };
 }
 M.storage={create,createLocalDb,createChatStorage,identity,metadata};
 // Persistent offline send queue with strict zero-duplicate boot recovery.
 const OUTBOX_KEY='krill-mobile-outbox-v1',OUTBOX_PER_HOST=32,OUTBOX_MAX_HOSTS=8,OUTBOX_MAX_BYTES=32*1024;
 const outboxByteLen=s=>{const str=String(s||'');if(typeof TextEncoder!=='undefined')return new TextEncoder().encode(str).length;try{return encodeURIComponent(str).replace(/%[0-9A-Fa-f]{2}/g,'x').length;}catch{return str.length*3;}};
 const outboxId=(seq)=>{const c=globalThis.crypto;if(c?.getRandomValues){const b=new Uint8Array(8);c.getRandomValues(b);return 'ob_'+Array.from(b,x=>x.toString(16).padStart(2,'0')).join('');}return `ob_${Date.now().toString(36)}_${seq}`;};
 function createOutbox({storage,now=()=>Date.now()}={}){
  let ls;try{ls=storage??globalThis.localStorage;}catch{ls=null;}
  let seq=0;const listeners=new Set();let map=new Map();
  const emit=()=>{for(const fn of listeners)try{fn();}catch{}};
  const persist=()=>{try{const obj={};for(const [k,list] of map)if(list.length)obj[k]=list;if(Object.keys(obj).length)ls?.setItem(OUTBOX_KEY,JSON.stringify(obj));else ls?.removeItem(OUTBOX_KEY);}catch{}};
  const load=()=>{
   map=new Map();let dirty=false;
   try{
    const raw=JSON.parse(ls?.getItem(OUTBOX_KEY)||'{}');
    if(!raw||typeof raw!=='object'||Array.isArray(raw))return;
    for(const [scopeKey,items] of Object.entries(raw)){
     if(!Array.isArray(items))continue;
     const clean=[];
     for(const it of items.slice(0,OUTBOX_PER_HOST)){
      if(!it||typeof it.id!=='string'||typeof it.text!=='string'||typeof it.kind!=='string'||typeof it.targetKey!=='string')continue;
      const st=it.status==='sending'?'failed':(it.status==='failed'?'failed':'queued');
      const err=it.status==='sending'?'Interrupted while sending. Verify before retrying.':(typeof it.error==='string'?it.error:null);
      if(it.status==='sending')dirty=true;
      clean.push({...it,scopeKey,status:st,error:err,createdAt:Number(it.createdAt)||now()});
     }
     if(clean.length)map.set(scopeKey,clean);
    }
    while(map.size>OUTBOX_MAX_HOSTS){map.delete(map.keys().next().value);dirty=true;}
   }catch{}
   if(dirty)persist();
  };
  load();
  const findEntry=id=>{for(const [scopeKey,list] of map){const idx=list.findIndex(e=>e.id===id);if(idx>=0)return {scopeKey,list,idx,item:list[idx]};}return null;};
  const listAll=scopeKey=>scopeKey?(map.get(scopeKey)||[]).slice():[...map.values()].flat();
  const list=(scopeKey,targetKey)=>listAll(scopeKey).filter(e=>!targetKey||e.targetKey===targetKey);
  const enqueue=input=>{
   const scopeKey=String(input?.scopeKey||''),hostId=String(input?.hostId||''),text=String(input?.text||''),targetKey=String(input?.targetKey||''),kind=input?.kind==='group_send'?'group_send':'chat_prompt';
   if(!scopeKey||!targetKey||!text.trim())throw Error('Cannot queue empty message');
   if(outboxByteLen(text)>OUTBOX_MAX_BYTES)throw Error('Offline message exceeds 32 KiB limit.');
   let arr=map.get(scopeKey);
   if(!arr){while(map.size>=OUTBOX_MAX_HOSTS)map.delete(map.keys().next().value);arr=[];map.set(scopeKey,arr);}
   if(arr.length>=OUTBOX_PER_HOST)throw Error('Offline queue is full for this desktop.');
   const entry={id:outboxId(++seq),scopeKey,hostId,deviceId:input.deviceId||'',kind,targetKey,botId:input.botId||null,sessionId:input.sessionId||null,groupId:input.groupId||null,threadId:input.threadId||null,text,replyMode:input.replyMode||null,replyAudience:input.replyAudience||null,replyToItemId:input.replyToItemId||null,replyToExcerpt:input.replyToExcerpt||null,status:'queued',error:null,createdAt:now()};
   arr.push(entry);persist();emit();return {...entry};
  };
  const update=(id,patch)=>{const hit=findEntry(id);if(!hit)return null;Object.assign(hit.item,patch);persist();emit();return {...hit.item};};
  const remove=id=>{const hit=findEntry(id);if(!hit)return false;hit.list.splice(hit.idx,1);if(!hit.list.length)map.delete(hit.scopeKey);persist();emit();return true;};
  const retry=id=>{const hit=findEntry(id);if(!hit)return null;hit.item.status='queued';hit.item.error=null;persist();emit();return {...hit.item};};
  const purgeHost=(hostId,keepScopeKey=null)=>{let changed=false;for(const [k,arr] of [...map]){if(k===keepScopeKey)continue;let h=arr[0]?.hostId;if(!h){try{h=JSON.parse(k)[0];}catch{}}if(h===hostId){map.delete(k);changed=true;}}if(changed){persist();emit();}return changed;};
  const purgeScope=scopeKey=>{if(map.delete(scopeKey)){persist();emit();return true;}return false;};
  const hasSending=()=>{for(const arr of map.values())if(arr.some(e=>e.status==='sending'))return true;return false;};
  const nextReady=(scopeKey,skip)=>{const arr=map.get(scopeKey)||[],blocked=new Set();const ordered=arr.slice().sort((a,b)=>a.createdAt-b.createdAt);for(const e of ordered){if(e.status==='sending'||e.status==='failed'||(skip&&skip(e))){blocked.add(e.targetKey);continue;}if(e.status==='queued'&&!blocked.has(e.targetKey))return {...e};}return null;};
  const hostScopes=hostId=>{const out=[];for(const [k,arr] of map){let h=arr[0]?.hostId;if(!h){try{h=JSON.parse(k)[0];}catch{}}if(h===hostId)out.push(k);}return out;};
  return {KEY:OUTBOX_KEY,createOutbox,list,listAll,hostScopes,enqueue,update,remove,retry,purgeHost,purgeScope,hasSending,nextReady,reload:load,onChange(fn){listeners.add(fn);return ()=>listeners.delete(fn);}};
 }
 M.outbox=createOutbox();
 M.createOutbox=createOutbox;
})();
