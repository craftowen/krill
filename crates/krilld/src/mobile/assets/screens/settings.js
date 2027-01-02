(()=>{const M=globalThis.KrillMobile||={};M.screens||={};
M.screens.settings=(root,ctx)=>{
 let quickHandle;const {el,button,icon,state}=ctx,t=(s,...v)=>v.reduce((out,value,i)=>out.replaceAll(`{${i}}`,String(value)),ctx.t?.(s,...v)??s),screen=el('section',undefined,'settings screen'),isTerminal=ctx.route.subpage==='terminal',header=ctx.header(isTerminal?'Terminal':'Settings',isTerminal?'/settings':'/',isTerminal?()=>ctx.backTo('/settings'):undefined);if(!isTerminal)header.classList.add('title-header');screen.append(header);const list=el('div',undefined,'settings-list');screen.append(list);root.append(screen);
 const sectionHead=(title,aside)=>{const head=el('div',undefined,'settings-section-head');head.append(el('h2',t(title)));if(aside)head.append(aside);return head;};
 const collectionNotice=()=>{const link=el('a',t('Error collection notice'),'settings-footer-link');link.href=M.i18n?.language==='ko'?'https://krill.page/privacy#mobile-errors':'https://krill.page/en/privacy#mobile-errors';link.rel='noreferrer';link.referrerPolicy='no-referrer';return link;};
 const block=(label,control)=>{const b=el('div',undefined,'setting-block');b.append(el('p',t(label),'setting-label'),control);return b;};
 const segmented=(key,label,options,value,save)=>{const box=el('div',undefined,'segmented');box.setAttribute('role','group');box.setAttribute('aria-label',t(label));const buttons=options.map(([v,name,raw])=>{const b=button(raw?name:t(name),()=>{for(const x of buttons)x.setAttribute('aria-pressed',String(x===b));save(v);},'segment');b.dataset.focusKey=`preference-${key}-${v}`;b.setAttribute('aria-pressed',String(String(v)===String(value)));return b;});box.append(...buttons);return block(label,box);};
 const group=(title,...rows)=>{const box=el('div',undefined,'settings-group');box.append(...rows);list.append(sectionHead(title),box);return box;};
 const text=(n,v)=>{if(n.textContent!==String(v))n.textContent=v;};
 const sync=(parent,nodes)=>{const wanted=new Set(nodes);for(const n of [...parent.children])if(!wanted.has(n))n.remove();let before=null;for(const n of [...nodes].reverse()){if(n.parentElement!==parent||n.nextSibling!==before)parent.insertBefore(n,before);before=n;}};
 let updateSettings=null;
 if(!isTerminal){
  // 1) Connected Desktops section
  const deskCount=el('small',undefined,'muted'),deskHead=sectionHead('Desktops',deskCount),deskWrap=el('div',undefined,'inset-group home-desktop-group'),deskCards=el('div',undefined,'home-desktops'),deskEmpty=el('p',t('No desktops paired yet.'),'muted me-empty-row'),pairBtn=button(t('Pair a desktop'),()=>ctx.scanQr(),'pair-desktop-row','plus'),pasteBtn=button(t('Paste pairing link'),()=>ctx.pasteLink(),'pair-desktop-row me-paste-row','copy');
  deskWrap.append(deskCards,deskEmpty,pairBtn,pasteBtn);list.append(deskHead,deskWrap);
  const hostRows=new Map();
  function hostRow(host){let e=hostRows.get(host.id);if(!e){const card=el('article',undefined,'host-card'),main=button('',()=>{ctx.setDeviceFilter?.(host.id);ctx.go('/projects');},'host-main'),box=el('span',undefined,'host-icon'),copy=el('span',undefined,'host-identity'),name=el('strong'),status=el('span',undefined,'host-status'),dot=ctx.dot('Unknown'),label=el('span'),summary=el('small',undefined,'muted session-summary');card.dataset.host=host.id;box.append(icon('monitor'));status.append(dot,label);copy.append(name,status,summary);main.append(box,copy,icon('chevronRight'));const openHostMenu=()=>{const current=ctx.getConnections().find(h=>h.id===host.id);if(!current)return;ctx.sheet(current.name,[{label:t('Rename desktop'),action:()=>ctx.renameHost(host.id)},...(current.connection?.blocked?[{label:t('Scan QR'),primary:true,action:()=>ctx.scanQr()}]:current.connection?.phase!=='ready'?[{label:t('Reconnect'),action:()=>ctx.reconnectHost(host.id)}]:[]),{label:t('Remove from this phone'),danger:true,action:()=>ctx.forgetHost(host.id)}],current.endpoint);},menu=button(t('Desktop actions'),openHostMenu,'icon-button','more');ctx.longPress?.(main,openHostMenu);card.append(main,menu);e={card,main,name,dot,label,summary};hostRows.set(host.id,e);}const phase=host.connection?.phase,ready=phase==='ready',statusKind=ready?'Connected':host.connection?.blocked||phase==='denied'||phase==='error'?'Blocked':phase==='connecting'||phase==='authenticating'?'Working':'Unknown',label=ready?t('Connected'):t(host.connection?.blocked?'Pairing required':phase==='connecting'||phase==='authenticating'?'Connecting…':'Not connected');text(e.name,host.name);text(e.label,label);e.dot.className=`status-dot ${statusKind.toLowerCase()}`;e.dot.setAttribute('aria-label',label);const snapshot=host.snapshot,n=(snapshot?.sessions||[]).filter(s=>!s.exited&&s.state!=='Exited').length,workspaces=M.workspaceGroups?M.workspaceGroups(snapshot).filter(g=>M.workspaceVisible?M.workspaceVisible(snapshot,g,host.workspaceView):true).length:0;text(e.summary,snapshot?`${t(workspaces===1?'{0} workspace':'{0} workspaces',workspaces)} · ${t(n===1?'{0} terminal':'{0} terminals',n)}`:host.endpoint||'');e.main.setAttribute('aria-label',`${host.name} · ${label}`);return e.card;}

  const readyHosts=()=>(ctx.getConnections?.()||[]).filter(h=>h.connection?.phase==='ready'&&!h.cached);

  // 2) General links (Accounts, Krill Drop, Terminal)
  const menu=el('div',undefined,'settings-group settings-menu');
  menu.append(
   ctx.linkRow('Accounts',null,'/usage','accounts'),
   ctx.linkRow('Krill Drop',null,'/drop','transfer'),
   ctx.linkRow('Terminal',null,'/settings/terminal','terminal'),
  );
  list.append(sectionHead('General'),menu);

  // 3) Voice / Pipito section — collapsed by default in a toggle/disclosure card
  const voiceCache=state._voiceCache||=(new Map());
  let voiceOpen=false,lastSt=null,lastCfg=null;
  const voiceSec=el('section',undefined,'settings-group settings-disclosure me-voice-section');
  const voicePanelId='voice-settings-panel';
  const voiceSub=el('small',t('Loading…'),'muted settings-disclosure-sub');
  const voiceIcon=el('span',undefined,'settings-disclosure-icon');voiceIcon.append(icon('mic'));
  const voiceCopy=el('span',undefined,'settings-disclosure-copy');voiceCopy.append(el('strong',t('Voice / Pipito')),voiceSub);
  const voiceCaret=el('span',undefined,'settings-disclosure-caret');voiceCaret.append(icon('chevronDown'));
  const voiceTrigger=button('',()=>{voiceOpen=!voiceOpen;syncVoiceDisclosure();},'settings-disclosure-trigger');
  voiceTrigger.append(voiceIcon,voiceCopy,voiceCaret);
  voiceTrigger.setAttribute('aria-controls',voicePanelId);
  voiceTrigger.setAttribute('aria-expanded','false');
  voiceTrigger.setAttribute('aria-label',t('Voice / Pipito'));

  const voiceBox=el('div',undefined,'settings-disclosure-body voice-settings-card');
  voiceBox.id=voicePanelId;voiceBox.hidden=true;
  const voiceStatusRow=el('div',undefined,'setting-row voice-status-row'),voiceStatusLeft=el('span',undefined,'voice-status-left'),voiceDot=ctx.dot?ctx.dot('Working'):el('span',undefined,'status-dot working'),voiceBadge=el('small',t('Loading…'),'muted voice-status-pill'),voiceReload=button(t('Refresh'),()=>loadVoice(true),'icon-button refresh-button','activity');
  voiceStatusLeft.append(voiceDot,voiceBadge);voiceStatusRow.append(voiceStatusLeft,voiceReload);
  const refineRow=el('label',undefined,'setting-row'),refineChk=el('input',undefined,'ios-switch');
  refineChk.type='checkbox';refineChk.setAttribute('aria-label',t('AI Refine'));
  refineRow.append(el('span',t('AI Refine')),refineChk);
  const vocabBlock=el('div',undefined,'voice-vocab-block'),vocabHead=el('p',t('Learned words ({0})',0),'setting-label'),vocabAdd=el('form',undefined,'voice-add-row'),vocabIn=el('input'),vocabBtn=button(t('Add'),()=>{},'primary small voice-add-btn'),vocabChips=el('div',undefined,'voice-chips'),vocabEmpty=el('p',t('No learned words yet.'),'muted voice-empty-hint');
  vocabIn.placeholder=t('Add word…');vocabIn.setAttribute('aria-label',t('Add word…'));vocabBtn.type='submit';vocabAdd.append(vocabIn,vocabBtn);
  vocabBlock.append(vocabHead,vocabAdd,vocabChips,vocabEmpty);
  voiceBox.append(voiceStatusRow,refineRow,vocabBlock);
  voiceSec.append(voiceTrigger,voiceBox);

  const syncVoiceDisclosure=()=>{voiceTrigger.setAttribute('aria-expanded',String(voiceOpen));voiceSec.classList.toggle('is-open',voiceOpen);voiceBox.hidden=!voiceOpen;};
  let voiceLoaded=false,voiceBusy=false,voiceSaving=false,vocabComposing=false,voiceTargetId=null,voiceGen=0;
  const voiceHost=()=>{const hosts=readyHosts();return hosts.find(h=>h.active)||hosts[0]||null;};
  const voiceRpcFor=(h,req)=>{if(!h)return Promise.reject(Error('Reconnect to desktop first'));return h.id&&ctx.rpcForHost?ctx.rpcForHost(h.id,req):ctx.rpc(req);};
  const statusLabels={ready:'Connected',loading:'Loading…',not_running:'Pipito not running',not_installed:'Pipito not installed'};
  const statusDotKind=s=>s==='ready'?'connected':s==='loading'?'working':s==='not_running'||s==='not_installed'?'blocked':'unknown';
  const syncVoiceControls=()=>{const dis=!lastCfg||voiceSaving||lastSt?.status==='not_installed';refineChk.disabled=dis;vocabIn.disabled=dis;vocabBtn.disabled=dis;for(const x of vocabChips.querySelectorAll?.('.voice-chip-x')||[])x.disabled=dis;};
  const clearVoiceBody=()=>{refineChk.checked=false;text(vocabHead,t('Learned words ({0})',0));vocabChips.replaceChildren?.();vocabEmpty.hidden=false;syncVoiceControls();};
  clearVoiceBody();
  const updateVoiceSummary=()=>{
   const stCode=lastSt?.status||'';
   const base=t(statusLabels[stCode]||'Not connected');
   if(stCode==='ready'&&lastCfg){
    const count=(lastCfg.pinned_vocab||[]).length+(lastCfg.auto_vocab||[]).length;
    const parts=[base,lastCfg.refine_enabled?t('AI Refine'):null,count>0?t(count===1?'1 word':'{0} words',count):null].filter(Boolean);
    text(voiceSub,parts.join(' · '));
   }else text(voiceSub,base);
   voiceTrigger.setAttribute('aria-label',`${t('Voice / Pipito')} · ${voiceSub.textContent}`);
  };
  const drawVoice=(st,cfg)=>{
   if(st){lastSt=st;const lbl=t(statusLabels[st.status]||'Not connected');text(voiceBadge,lbl);voiceBadge.dataset.status=st.status||'';voiceDot.className=`status-dot ${statusDotKind(st.status)}`;voiceDot.setAttribute('aria-label',lbl);}
   if(cfg){
    lastCfg=cfg;refineChk.checked=!!cfg.refine_enabled;
    const pinned=cfg.pinned_vocab||[],auto=cfg.auto_vocab||[],total=pinned.length+auto.length;
    text(vocabHead,t('Learned words ({0})',total));
    vocabEmpty.hidden=total>0;
    vocabChips.replaceChildren();
    for(const w of pinned){const chip=el('span',w,'voice-chip pinned'),rm=button(t('Remove'),()=>saveVoice({remove_pinned:w}),'voice-chip-x');rm.textContent='×';chip.append(rm);vocabChips.append(chip);}
    for(const e of auto.slice(0,12)){const chip=el('span',`${e.word} (${e.count})`,'voice-chip'),rm=button(t('Remove'),()=>saveVoice({ignore_word:e.word}),'voice-chip-x');rm.textContent='×';chip.append(rm);vocabChips.append(chip);}
   }
   syncVoiceControls();
   updateVoiceSummary();
  };
  const loadVoice=async(force=false)=>{const h=voiceHost();if(!h)return;const targetId=h.id??null,hk=h.id??'local';if(voiceBusy&&!force&&targetId===voiceTargetId)return;const gen=++voiceGen;voiceBusy=true;voiceTargetId=targetId;voiceReload.disabled=true;const cached=voiceCache.get(hk);if(cached)drawVoice(cached.st,cached.cfg);else{lastSt={status:'loading'};lastCfg=null;text(voiceBadge,t('Loading…'));voiceBadge.dataset.status='loading';voiceDot.className='status-dot working';clearVoiceBody();updateVoiceSummary();}try{const [st,cfg]=await Promise.all([voiceRpcFor(h,{action:'voice.status'}),voiceRpcFor(h,{action:'voice.config_get'})]);if(ctx.signal.aborted||gen!==voiceGen)return;voiceLoaded=true;voiceCache.set(hk,{st,cfg});drawVoice(st,cfg);}catch{if(ctx.signal.aborted||gen!==voiceGen)return;voiceLoaded=true;if(!cached){lastSt={status:''};lastCfg=null;text(voiceBadge,t('Not connected'));voiceBadge.dataset.status='';voiceDot.className='status-dot unknown';clearVoiceBody();updateVoiceSummary();}}finally{if(gen===voiceGen){voiceBusy=false;voiceReload.disabled=false;}}};
  const saveVoice=async patch=>{if(voiceSaving||!lastCfg||lastSt?.status==='not_installed')return;const h=voiceHost();if(!h)throw Error('Reconnect to desktop first');const targetId=h.id??null,hk=h.id??'local',gen=voiceGen;voiceSaving=true;syncVoiceControls();try{const cfg=await voiceRpcFor(h,{action:'voice.config_set',...patch});if(ctx.signal.aborted)return;const prev=voiceCache.get(hk);if(prev)voiceCache.set(hk,{...prev,cfg});if(gen===voiceGen&&(voiceHost()?.id??null)===targetId)drawVoice(null,cfg);}finally{voiceSaving=false;if(!ctx.signal.aborted)syncVoiceControls();}};
  refineChk.addEventListener('change',()=>{if(voiceSaving||!lastCfg||lastSt?.status==='not_installed'){refineChk.checked=!!lastCfg?.refine_enabled;return;}const next=refineChk.checked;ctx.act(async()=>{try{await saveVoice({refine_enabled:next});}catch(e){refineChk.checked=!next;throw e;}});},{signal:ctx.signal});
  vocabIn.addEventListener('compositionstart',()=>{vocabComposing=true;},{signal:ctx.signal});
  vocabIn.addEventListener('compositionend',()=>{vocabComposing=false;},{signal:ctx.signal});
  vocabIn.addEventListener('keydown',ev=>{if(ev.key==='Enter'&&(ev.isComposing||vocabComposing||ev.keyCode===229))ev.preventDefault();},{signal:ctx.signal});
  vocabAdd.addEventListener('submit',ev=>{ev.preventDefault();if(vocabComposing||voiceSaving||!lastCfg||lastSt?.status==='not_installed')return;const w=vocabIn.value.trim();if(!w)return;ctx.act(async()=>{await saveVoice({add_pinned:w});if(!ctx.signal.aborted&&vocabIn.value.trim()===w)vocabIn.value='';});},{signal:ctx.signal});
  function ensureVoice(){const h=voiceHost(),ok=!!h;voiceSec.hidden=!ok;if(ok){if(!voiceLoaded||voiceTargetId!==(h.id??null))loadVoice();}else{voiceGen++;voiceBusy=false;voiceSaving=false;voiceLoaded=false;voiceTargetId=null;lastSt=null;lastCfg=null;voiceReload.disabled=false;clearVoiceBody();}}

  let ensurePush=null,trChk=null;
  const curTranslate=()=>typeof state.preferences.translateThinking==='boolean'?state.preferences.translateThinking:typeof state.snapshot?.ui_prefs?.translate_thinking==='boolean'?state.snapshot.ui_prefs.translate_thinking:true;
  function syncSettings(){const hosts=ctx.getConnections?.()||[];text(deskCount,hosts.length?`${hosts.filter(h=>h.connection?.phase==='ready').length}/${hosts.length}`:'0');deskEmpty.hidden=hosts.length>0;sync(deskCards,hosts.map(hostRow));for(const [id,e] of hostRows)if(!hosts.some(h=>h.id===id)){e.card.remove();hostRows.delete(id);}if(trChk)trChk.checked=curTranslate();ensureVoice();ensurePlugins();ensurePush?.();}

  // 3.5) Plugins disclosure card (read-only install/consent, toggle enabled plugins)
  let pluginsOpen=false,pluginsBusy=false,pluginsData=null,pluginsTargetId=null,pluginsGen=0,pluginsAbort=null;
  const pluginsSec=el('section',undefined,'settings-group settings-disclosure me-plugins-section');
  const pluginsPanelId='plugins-settings-panel';
  const pluginsSub=el('small',t('{0} installed',0),'muted settings-disclosure-sub');
  const pluginsIcon=el('span',undefined,'settings-disclosure-icon');pluginsIcon.append(icon('terminal'));
  const pluginsCopy=el('span',undefined,'settings-disclosure-copy');pluginsCopy.append(el('strong',t('Plugins')),pluginsSub);
  const pluginsCaret=el('span',undefined,'settings-disclosure-caret');pluginsCaret.append(icon('chevronDown'));
  const pluginsTrigger=button('',()=>{pluginsOpen=!pluginsOpen;syncPluginsDisclosure();if(pluginsOpen)loadPlugins(false);},'settings-disclosure-trigger');
  pluginsTrigger.append(pluginsIcon,pluginsCopy,pluginsCaret);
  pluginsTrigger.setAttribute('aria-controls',pluginsPanelId);
  pluginsTrigger.setAttribute('aria-expanded','false');
  pluginsTrigger.setAttribute('aria-label',t('Plugins'));
  const pluginsBox=el('div',undefined,'settings-disclosure-body plugins-settings-card');
  pluginsBox.id=pluginsPanelId;pluginsBox.hidden=true;
  const pluginsHeadRow=el('div',undefined,'setting-row'),pluginsMeta=el('small',t('Manage installation and consent in desktop Settings → Plugins.'),'muted'),pluginsReload=button(t('Refresh'),()=>loadPlugins(true),'icon-button refresh-button','activity');
  pluginsHeadRow.append(pluginsMeta,pluginsReload);
  const pluginsListEl=el('div',undefined,'plugins-mobile-list');
  pluginsBox.append(pluginsHeadRow,pluginsListEl);
  pluginsSec.append(pluginsTrigger,pluginsBox);
  const syncPluginsDisclosure=()=>{pluginsTrigger.setAttribute('aria-expanded',String(pluginsOpen));pluginsSec.classList.toggle('is-open',pluginsOpen);pluginsBox.hidden=!pluginsOpen;};
  const pluginSwitchEntries=[];
  const syncPluginControls=()=>{pluginsReload.disabled=pluginsBusy;const sysOn=pluginsData?.system_enabled!==false;for(const [chk,pending] of pluginSwitchEntries)chk.disabled=pluginsBusy||pending||!sysOn;};
  ctx.signal?.addEventListener?.('abort',()=>{pluginsAbort?.abort();pluginsAbort=null;},{once:true});
  const drawPlugins=(data)=>{
   pluginsAbort?.abort();pluginsAbort=typeof AbortController==='function'?new AbortController():null;
   const pSig=pluginsAbort?.signal||ctx.signal;
   pluginsData=data;pluginSwitchEntries.length=0;
   const items=Array.isArray(data?.plugins)?data.plugins:[];
   const active=Number(data?.active_count??0),installed=Number(data?.installed_count??items.length),sysOn=data?.system_enabled!==false;
   text(pluginsSub,!sysOn?t('Plugins off'):active>0?`${t('{0} active plugins',active)} · ${t('{0} installed',installed)}`:t('{0} installed',installed));
   pluginsTrigger.setAttribute('aria-label',`${t('Plugins')} · ${pluginsSub.textContent}`);
   pluginsListEl.replaceChildren();
   if(!items.length){pluginsListEl.append(el('p',t('No plugins installed.'),'muted plugins-empty-hint'));syncPluginControls();return;}
   for(const p of items){
    const row=el('div',undefined,'setting-row plugin-mobile-row'),info=el('div',undefined,'plugin-mobile-info');
    info.style.display='flex';info.style.flexDirection='column';info.style.gap='2px';info.style.minWidth='0';
    const title=el('strong',`${p.name||p.key}`);
    const statusText=p.load_error?`${t('Error')}: ${p.load_error}`:p.consent_state==='pending'?t('Pending approval'):p.enabled&&sysOn?t('Active'):t('Disabled');
    const sub=el('small',`v${p.version||''} · ${p.execution||''} · ${statusText}`,'muted');
    info.append(title,sub);
    const chk=el('input',undefined,'ios-switch'),isPending=p.consent_state==='pending';
    chk.type='checkbox';chk.checked=!!p.enabled;chk.disabled=pluginsBusy||isPending||!sysOn;
    chk.setAttribute('aria-label',`${p.name||p.key}`);
    pluginSwitchEntries.push([chk,isPending]);
    chk.addEventListener('change',()=>{const next=chk.checked;if(pluginsBusy){chk.checked=!next;return;}const h=voiceHost();if(!h){chk.checked=!next;return;}const gen=++pluginsGen;pluginsBusy=true;syncPluginControls();ctx.act(async()=>{try{const res=await voiceRpcFor(h,{action:'plugins.set_enabled',plugin_key:p.key,enabled:next});if(ctx.signal.aborted||gen!==pluginsGen)return;pluginsBusy=false;if(res)drawPlugins(res);else syncPluginControls();}catch(e){if(gen===pluginsGen){pluginsBusy=false;chk.checked=!next;if(!ctx.signal.aborted)syncPluginControls();}throw e;}});},{signal:pSig});
    row.append(info,chk);
    pluginsListEl.append(row);
   }
   syncPluginControls();
  };
  const loadPlugins=async(reload=false)=>{
   const h=voiceHost();if(!h)return;
   const gen=++pluginsGen;pluginsBusy=true;syncPluginControls();
   try{const res=await voiceRpcFor(h,{action:reload?'plugins.reload':'plugins.list'});if(ctx.signal.aborted||gen!==pluginsGen)return;pluginsBusy=false;if(res)drawPlugins(res);else syncPluginControls();}catch{}finally{if(gen===pluginsGen){pluginsBusy=false;syncPluginControls();}}
  };
  function ensurePlugins(){
   const h=voiceHost(),ok=!!h;pluginsSec.hidden=!ok;
   if(!ok){pluginsGen++;pluginsBusy=false;pluginsTargetId=null;pluginsData=null;syncPluginControls();return;}
   if(h.snapshot?.plugins&&(!pluginsData||pluginsTargetId!==(h.id??null))){pluginsGen++;pluginsBusy=false;pluginsTargetId=h.id??null;drawPlugins(h.snapshot.plugins);}
   else if(pluginsTargetId!==(h.id??null)){pluginsTargetId=h.id??null;loadPlugins(false);}
  }
  syncSettings();updateSettings=syncSettings;list.append(voiceSec,pluginsSec);

  // 4) Preferences section
  list.append(sectionHead('Preferences'));
  const controls=el('div',undefined,'settings-group settings-prefs-card');
  const pushUiPrefs=(lv,tv)=>{const lang=M.uiPrefs?.effLang?M.uiPrefs.effLang(lv):lv==='ko'||lv==='en'?lv:(M.i18n?.language||(/^ko(?:$|[-_])/i.test(String(globalThis.navigator?.language||''))?'ko':'en')),req={action:'ui.prefs_set',language:lang,translate_thinking:tv!==false},send=fn=>{try{Promise.resolve(fn()).then(r=>{if(r&&typeof r==='object')state.uiPrefs=r;}).catch(()=>{});}catch{}},hs=readyHosts();state.uiPrefs={...(state.uiPrefs||{}),language:lang,translate_thinking:req.translate_thinking};if(hs.length)for(const h of hs)send(()=>voiceRpcFor(h,req));else if(state.connection?.phase==='ready'&&!state.cached&&typeof ctx.rpc==='function')send(()=>ctx.rpc(req));};
  for(const [key,label,options,fallback] of [['defaultSessionView','Default session view',[['chat','Chat'],['term','Term']],'term'],['appearance','Theme',[['system','System'],['light','Light'],['dark','Dark']],'dark'],['language','Language',[['system','System'],['en','English',true],['ko','한국어',true]],'system'],['uiTextScale','UI text size',[[1,'100%'],[1.25,'125%'],[1.5,'150%']],1]])controls.append(segmented(key,label,options,key==='defaultSessionView'?(!['chat','term'].includes(state.preferences[key])?fallback:state.preferences[key]):(state.preferences[key]??fallback),v=>{if(key==='language'){M.i18n?.configure?.(v);pushUiPrefs(v,curTranslate());}ctx.savePreferences({[key]:v});}));
  const trRow=el('label',undefined,'setting-row'),trCopy=el('span',undefined,'link-copy');
  trChk=el('input',undefined,'ios-switch');trChk.type='checkbox';trChk.checked=curTranslate();trChk.dataset.prefKey='translateThinking';trChk.dataset.focusKey='preference-translateThinking';trChk.setAttribute('aria-label',t('Auto-translate thinking'));
  trCopy.append(el('span',t('Auto-translate thinking')),el('small',t('Translate English thinking into Korean'),'muted'));
  trRow.append(trCopy,trChk);
  trChk.addEventListener('change',()=>{const next=trChk.checked;ctx.savePreferences({translateThinking:next});pushUiPrefs(state.preferences.language,next);},{signal:ctx.signal});
  controls.append(trRow);
  const ccRow=el('label',undefined,'setting-row'),ccCopy=el('span',undefined,'link-copy'),ccChk=el('input',undefined,'ios-switch');
  ccChk.type='checkbox';ccChk.checked=state.preferences.chatLocalCache!==false;ccChk.dataset.prefKey='chatLocalCache';ccChk.dataset.focusKey='preference-chatLocalCache';ccChk.setAttribute('aria-label',t('Local chat cache'));
  ccCopy.append(el('span',t('Local chat cache')),el('small',t('Store recent chats on this device for instant loading'),'muted'));
  ccRow.append(ccCopy,ccChk);
  ccChk.addEventListener('change',()=>{const next=ccChk.checked;ctx.savePreferences({chatLocalCache:next});if(!next){M.chatStorage?.clear?.();M.localDb?.clearKind?.('chat');}},{signal:ctx.signal});
  const ccClearRow=el('div',undefined,'setting-row'),ccClearBtn=button(t('Clear chat cache'),async()=>{await Promise.all([M.chatStorage?.clear?.(),M.localDb?.clearKind?.('chat')]);ctx.toast?.(t('Chat cache cleared'));},'secondary small');
  ccClearBtn.dataset.focusKey='clear-chat-cache';ccClearRow.append(el('span',t('Cached chat history')),ccClearBtn);
  controls.append(ccRow,ccClearRow);
  list.append(controls);

  // 4.5) Notifications & Background Web Push section
  list.append(sectionHead('Notifications'));
  const notifCard=el('div',undefined,'settings-group settings-prefs-card settings-notify-card');
  const getNP=()=>({enabled:false,botReply:true,botNeeds:true,botPermission:true,botAccess:true,sessionWaiting:true,sessionDone:true,whenVisible:false,...(state.preferences.notifications||{})}),saveNP=p=>ctx.savePreferences({notifications:{...getNP(),...p}});
  const wpHost=()=>{const h=voiceHost()||(state.connection?.phase==='ready'&&!state.cached&&state.snapshot?.capabilities?.web_push?{id:null,active:true,connection:state.connection,snapshot:state.snapshot,cached:false}:null);return h?.snapshot?.capabilities?.web_push?h:null;};
  const iosNeed=()=>typeof navigator!=='undefined'&&(/(iPad|iPhone|iPod)/i.test(navigator.userAgent||'')||/Macintosh/i.test(navigator.userAgent||'')&&Number(navigator.maxTouchPoints||0)>1)&&!(navigator.standalone===true||globalThis.matchMedia?.('(display-mode: standalone)')?.matches);
  const iosHint=t('Add Krill to your Home Screen from Safari Share to receive lock-screen push alerts on iOS.');
  let pCfg=null,pLoaded=false,pLoading=false,pBusy=false,pTestBusy=false,pTarget=null,pGen=0,pMsg='',pErr=false;
  const dead=()=>Boolean(ctx.signal?.aborted),pRpc=(h,r)=>voiceRpcFor(h,r);
  const permRow=el('div',undefined,'setting-row notify-perm-row'),permCopy=el('div',undefined,'notify-perm-copy'),permLabel=el('strong',t('Browser notifications')),permState=el('small','','muted');
  permCopy.append(permLabel,permState);
  const enablePush=async()=>{if(pBusy)return;if(iosNeed()){ctx.toast?.(iosHint);syncNotif();return;}if(typeof Notification==='undefined'){ctx.toast?.(t('Browser notifications are not supported here.'));syncNotif();return;}pBusy=true;pMsg='';pErr=false;syncNotif();try{let perm=Notification.permission;if(perm==='default')perm=await Notification.requestPermission();if(dead()||perm!=='granted')return;const h=wpHost();if(!h){saveNP({enabled:true});return;}if(!M.push?.registerHost)throw Error('Not supported in this browser');const out=await M.push.registerHost(h.id??'local',r=>pRpc(h,r),getNP(),pCfg,true);if(dead())return;pCfg=out.cfg;pLoaded=true;if(out.fallback){saveNP({enabled:true});return;}saveNP({enabled:true,...out.prefs});ctx.toast?.(t('Background push enabled'));}finally{pBusy=false;if(!dead())syncNotif();}};
  const disablePush=async()=>{if(pBusy)return;pBusy=true;pMsg='';pErr=false;syncNotif();try{const h=wpHost();await M.push?.disableHost?.(h?.id??'local',h?r=>pRpc(h,r):null,h?readyHosts().filter(x=>x!==h&&x.snapshot?.capabilities?.web_push).map(x=>({id:x.id??'local',rpc:r=>pRpc(x,r)})):[]);if(dead())return;if(pCfg)pCfg={...pCfg,subscribed:false,endpoint_host:null};saveNP({enabled:false});if(h)ctx.toast?.(t('Background push disabled'));}finally{pBusy=false;if(!dead())syncNotif();}};
  const runTestPush=async()=>{const h=wpHost();if(pBusy||pTestBusy||!h)return;pTestBusy=true;pMsg=t('Sending test…');pErr=false;syncNotif();const fail=(m,c)=>{pErr=true;pMsg=m?t('Test push failed: {0}',m):c?t('Test push failed (HTTP {0})',c):t('Test push failed');};try{const r=await pRpc(h,{action:'push.test'});if(dead())return;if(r?.ok&&(r.delivered??1)>0)pMsg=t('Test notification sent');else{fail(r?.error,r?.status_code);if(r?.status_code===404||r?.status_code===410){if(pCfg)pCfg={...pCfg,subscribed:false,endpoint_host:null};M.push?.setSubscribed?.(h.id??'local',false,null,false);}}ctx.toast?.(pMsg);}catch(e){if(dead())return;fail(e?.message);ctx.toast?.(pMsg);}finally{pTestBusy=false;if(!dead())syncNotif();}};
  const permBtn=button(t('Enable'),()=>enablePush(),'primary small');
  permRow.append(permCopy,permBtn);notifCard.append(permRow);
  const iosGuide=el('div',undefined,'notify-ios-guide'),iosInstallBtn=button(t('Add to Home Screen'),()=>ctx.install?.show?.(),'secondary small');
  iosGuide.append(el('p',iosHint,'muted'),iosInstallBtn);notifCard.append(iosGuide);
  const notifChecks=[];
  for(const [k,label,po] of [['enabled','Enable notifications',0],['botReply','Bot replies',1],['botNeeds','Bot needs you',0],['botPermission','Bot permission requests',1],['botAccess','Bot access requests',0],['sessionWaiting','Session waiting',0],['sessionDone','Session done',0],['whenVisible','Notify while app is open',0]]){
   const row=el('label',undefined,'setting-row'),chk=el('input',undefined,'ios-switch');
   chk.type='checkbox';chk.dataset.notifKey=k;chk.setAttribute('aria-label',t(label));
   chk.addEventListener('change',()=>{const next=chk.checked;if(k==='enabled'){if(next&&(wpHost()||(typeof Notification!=='undefined'&&Notification.permission==='default'))){chk.checked=false;ctx.act(enablePush);return;}if(!next&&wpHost()){ctx.act(disablePush);return;}saveNP({enabled:next});syncNotif();return;}saveNP({[k]:next});syncNotif();if(k!=='whenVisible'&&wpHost()&&pCfg?.subscribed&&M.push?.toDaemonPrefs)ctx.act(async()=>{const h=wpHost();if(!h)return;const pp=M.push.toDaemonPrefs(getNP());try{const r=await pRpc(h,{action:'push.update_prefs',prefs:pp});if(dead())return;if(r?.ok===false)throw Error(r.error||'Could not save local settings');if(pCfg)pCfg={...pCfg,prefs:r?.prefs??pp};}catch(e){saveNP({[k]:!next});if(!dead())syncNotif();throw e;}});},{signal:ctx.signal});
   row.append(el('span',t(label)),chk);notifCard.append(row);notifChecks.push([k,chk,row,po]);
  }
  const testRow=el('div',undefined,'setting-row notify-test-row'),testBtn=button(t('Send test push'),()=>runTestPush(),'secondary small notify-test-btn'),testStatus=el('small','','muted notify-test-status');
  testRow.append(testBtn,testStatus);notifCard.append(testRow);
  const notifNote=el('p','','muted settings-footer-note');
  const syncNotif=()=>{const wp=Boolean(wpHost()),iosN=iosNeed(),p=typeof Notification==='undefined'?'unsupported':Notification.permission,prefs=getNP(),sub=Boolean(wp&&pCfg?.subscribed&&p==='granted');text(permLabel,t(wp?'Background push':'Browser notifications'));text(permState,iosN?t('Home Screen app required'):p==='unsupported'?t('Not supported in this browser'):wp?(p==='denied'?t('Permission blocked'):pBusy?t('Subscribing…'):pLoading&&!pLoaded?t('Loading…'):sub?(pCfg?.endpoint_host?`${t('Background push active')} (${pCfg.endpoint_host})`:t('Background push active')):t('Not subscribed')):t(p==='granted'?'Permission granted':p==='denied'?'Permission denied in browser settings':'Not enabled yet'));const bl=t(wp&&p==='granted'?'Subscribe':'Enable');text(permBtn,bl);permBtn.setAttribute('aria-label',bl);permBtn.hidden=(wp?sub:p==='granted')||iosN||p==='unsupported';permBtn.disabled=p==='denied'||pBusy||(wp&&pLoading);iosGuide.hidden=!iosN;iosInstallBtn.hidden=!iosN||!ctx.install?.show||ctx.install?.offer!=='ios';const on=wp?(sub||Boolean(prefs.enabled&&pLoading&&!pLoaded)):Boolean(prefs.enabled);for(const [k,chk,row,po] of notifChecks){if(po)row.hidden=!wp;chk.checked=k==='enabled'?on:Boolean(prefs[k]);chk.disabled=pBusy||iosN||p==='unsupported'||(wp&&p==='denied')||(k!=='enabled'&&!on);}testRow.hidden=!sub&&!pMsg;testBtn.hidden=!sub;testBtn.disabled=pBusy||pTestBusy||!sub;testStatus.hidden=!pMsg;text(testStatus,pMsg);testStatus.classList?.toggle?.('is-error',pErr);text(notifNote,t(wp?'Background push delivers bot and session alerts even when the app is closed or locked.':'Browser notifications fire while Krill Mobile is open or connected. Locked-screen push when the app is closed is not supported.'));};
  const loadPushCfg=async()=>{const h=wpHost();if(!h){pCfg=null;pLoaded=pLoading=false;pTarget=null;syncNotif();return;}const tid=h.id??'local',gen=++pGen;pTarget=tid;pLoading=true;syncNotif();try{const c=await pRpc(h,{action:'push.config'});if(dead()||gen!==pGen)return;pCfg=c&&typeof c==='object'?c:null;pLoaded=true;M.push?.setSubscribed?.(tid,Boolean(pCfg?.subscribed),undefined,false);if(pCfg?.subscribed&&pCfg.prefs&&M.push?.fromDaemonPrefs){const rm=M.push.fromDaemonPrefs(pCfg.prefs),cur=getNP();if(Object.keys(rm).some(l=>cur[l]!==rm[l]))saveNP(rm);}}catch{if(dead()||gen!==pGen)return;pCfg=null;pLoaded=true;}finally{if(gen===pGen){pLoading=false;if(!dead())syncNotif();}}};
  ensurePush=()=>{const h=wpHost();if(!h){if(pTarget!==null||pCfg!==null){pGen++;pCfg=null;pLoaded=pLoading=false;pTarget=null;}syncNotif();return;}const tid=h.id??'local';if(!pLoaded||pTarget!==tid)loadPushCfg();else syncNotif();};
  ensurePush();list.append(notifCard,notifNote);

  // 5) Privacy & Diagnostics section
  if(M.diagnostics){
   list.append(sectionHead('Privacy & Diagnostics'));
   const privCard=el('div',undefined,'settings-group settings-privacy-card'),label=el('label',undefined,'setting-row'),toggle=el('input',undefined,'ios-switch');
   toggle.type='checkbox';toggle.checked=M.diagnostics.enabled();toggle.disabled=M.diagnostics.privacySignal;toggle.setAttribute('aria-label',t('Automatic technical error collection'));toggle.dataset.focusKey='error-reporting';
   toggle.addEventListener('change',()=>{toggle.checked=M.diagnostics.setEnabled(toggle.checked);},{signal:ctx.signal});
   label.append(el('span',t('Automatic technical error collection')),toggle);
   privCard.append(label);
   const note=el('p',t(M.diagnostics.privacySignal?'Your browser privacy signal is enabled. Error collection is off.':'Automatic technical error reports help fix connection failures. No terminal content, addresses or credentials. Reports stay in memory until sent or this page closes. You can turn reporting off here.'),'muted settings-footer-note');
   list.append(privCard,note,collectionNotice());
  }
 }else{
  const font=el('select');font.setAttribute('aria-label',t('Terminal text size'));for(const scale of M.terminal.fontScales){const o=el('option',`${Math.round(scale*100)}%`);o.value=scale;font.append(o);}font.value=state.preferences.textScale||1;font.addEventListener('change',()=>ctx.savePreferences({textScale:Number(font.value)}),{signal:ctx.signal});
  const dispGroup=group('Display',block('Terminal text size',font),segmented('inputMode','Default input mode',[['direct','Direct input'],['buffered','Buffered input']],state.preferences.inputMode||'direct',v=>ctx.savePreferences({inputMode:v})));
  dispGroup.classList.add('settings-prefs-card');
  // Accessory keys: show/hide and order (Orca TerminalShortcutSettings). terminal.js already reads orderedKeyIds.
  const defaultVisible=M.terminal.keys.map(k=>k.id),keys=group('Accessory keys'),visible=new Set(state.preferences.visibleKeyIds||defaultVisible),resetRow=el('div',undefined,'setting-row key-reset-row'),resetKeys=button(t('Reset order'),()=>{order=[...defaultVisible];visible.clear();for(const id of defaultVisible)visible.add(id);ctx.savePreferences({orderedKeyIds:[...order],visibleKeyIds:[...defaultVisible]});drawKeys();},'ghost');resetRow.append(resetKeys);let order=[...new Set([...(state.preferences.orderedKeyIds||[]),...(M.terminal.defaultKeyOrder||M.terminal.keys.map(k=>k.id))])].filter(id=>M.terminal.keys.some(k=>k.id===id));
  const move=(id,step)=>{const i=order.indexOf(id),j=i+step;if(j<0||j>=order.length)return;[order[i],order[j]]=[order[j],order[i]];const savedScrollTop=list.scrollTop;ctx.savePreferences({orderedKeyIds:[...order]});drawKeys();list.scrollTop=savedScrollTop;(keys.querySelector(`[data-key="${id}"][data-step="${step}"]:not(:disabled)`)||keys.querySelector(`[data-key="${id}"]:not(:disabled)`))?.focus({preventScroll:true});};
  let keysAbort=null;ctx.signal?.addEventListener?.('abort',()=>{keysAbort?.abort();keysAbort=null;},{once:true});
  function drawKeys(){keysAbort?.abort();keysAbort=typeof AbortController==='function'?new AbortController():null;const kSig=keysAbort?.signal||ctx.signal;keys.replaceChildren(resetRow);order.forEach((id,i)=>{const key=M.terminal.keys.find(k=>k.id===id),r=el('div',undefined,'setting-row key-row'),check=el('input',undefined,'ios-switch');check.type='checkbox';check.checked=visible.has(id);check.setAttribute('aria-label',`${t('Show key')}: ${key.label}`);check.id=`accessory-key-${id}`;check.addEventListener('change',()=>{if(check.checked)visible.add(id);else visible.delete(id);ctx.savePreferences({visibleKeyIds:[...visible]});},{signal:kSig});const label=el('label',undefined,'key-label');label.htmlFor=check.id;label.append(el('span',key.label,'mono key-name'),check);r.append(label);for(const [step,glyph,word] of [[-1,'↑','up'],[1,'↓','down']]){const b=button(`${t(word==='up'?'Move key up':'Move key down')}: ${key.label}`,()=>move(id,step),'key-move');b.textContent=glyph;b.dataset.key=id;b.dataset.step=String(step);b.disabled=step<0?i===0:i===order.length-1;r.append(b);}keys.append(r);});}
  drawKeys();const quick=group('Quick actions');quick.classList.add('quick-actions-settings');quickHandle=M.quickCommands.mount(quick,ctx);
 }
 return {update:()=>{updateSettings?.();quickHandle?.update?.();}};};})();
