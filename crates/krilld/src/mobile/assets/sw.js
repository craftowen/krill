// Direct-origin offline shell. Authentication URLs and all RPC/WS routes stay network-only.
const CACHE='krill-direct-shell-v7';
const SHELL=['/','/app.css','/app.js','/i18n.js','/crypto.js','/storage.js','/client.js','/diagnostics.js','/updates.js','/terminal.js','/qr.js','/screens/bots.js','/screens/home.js','/screens/workspaces.js','/screens/chat.js','/screens/session.js','/screens/details.js','/screens/settings.js','/manifest.json','/icon.svg','/apple-touch-icon.png','/icon-192.png','/icon-512.png','/icon-maskable-512.png'];
const nh=v=>{const s=typeof v==='string'?v.trim():'';return !s?'#/':s.startsWith('#/')?s:s.startsWith('#')?'#/'+s.slice(1):'#/'+(s.startsWith('/')?s.slice(1):s);};
self.addEventListener('install',event=>event.waitUntil(caches.open(CACHE).then(cache=>cache.addAll(SHELL)).then(()=>self.skipWaiting())));
self.addEventListener('activate',event=>event.waitUntil(Promise.all([self.clients.claim(),caches.keys().then(keys=>Promise.all(keys.filter(key=>key.startsWith('krill-direct-shell-')&&key!==CACHE).map(key=>caches.delete(key))))])));
self.addEventListener('fetch',event=>{
 const url=new URL(event.request.url);
 if(event.request.method!=='GET'||url.origin!==location.origin)return;
 if(url.searchParams.has('auth')||['pair','key','credential','token'].some(key=>url.searchParams.has(key))){event.respondWith(fetch(event.request,{cache:'no-store'}).catch(async error=>{if(url.pathname==='/'){const shell=await (await caches.open(CACHE)).match(url.origin+'/');if(shell)return shell;}throw error;}));return;}
 if(!SHELL.includes(url.pathname))return;
 event.respondWith((async()=>{const cache=await caches.open(CACHE),key=url.origin+url.pathname,hit=await cache.match(key);const refresh=fetch(event.request,{cache:'no-store',...(hit&&globalThis.AbortSignal?.timeout?{signal:AbortSignal.timeout(3500)}:{})}).then(async response=>{if(response.ok&&!response.redirected)await cache.put(key,response.clone());return response;});if(hit){const bg=refresh.catch(()=>{});event.waitUntil?.(bg);return hit;}return refresh;})());
});
self.addEventListener('push',event=>{
 let p={};
 try{if(event.data)p=event.data.json?event.data.json():JSON.parse(event.data.text());}
 catch{try{const x=event.data?.text?.();if(typeof x==='string'&&x.trim())p={body:x.trim()};}catch{}}
 if(!p||typeof p!=='object')p={};
 const title=typeof p.title==='string'&&p.title.trim()?p.title.trim():'Krill',body=typeof p.body==='string'?p.body:'',tag=typeof p.tag==='string'&&p.tag.trim()?p.tag.trim():(p.category?`krill:${p.category}`:'krill');
 event.waitUntil(self.registration.showNotification(title,{body,tag,renotify:true,icon:'/icon-192.png',badge:'/icon-192.png',data:{hash:nh(p.hash)}}));
});
self.addEventListener('notificationclick',event=>{
 event.notification?.close();
 const hash=nh(event.notification?.data?.hash),origin=(self.location||location).origin;
 event.waitUntil((async()=>{
  const wins=await self.clients.matchAll({type:'window',includeUncontrolled:true}),same=w=>{try{return !w.url||new URL(w.url,origin).origin===origin;}catch{return false;}};
  const target=wins.find(w=>w.focused&&'focus' in w&&same(w))||wins.find(w=>'focus' in w&&same(w))||wins.find(w=>'focus' in w);
  if(target){await target.focus().catch(()=>{});target.postMessage({type:'krill-navigate',hash});return;}
  if(self.clients.openWindow)await self.clients.openWindow(new URL(hash,origin).href);
 })());
});
