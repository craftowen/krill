"""Real Chromium LAN QA with isolated holder/daemon, mock agents and pairing recovery."""
import argparse
import base64
import json
import os
from pathlib import Path
import stat
import subprocess
import tempfile
import time


def until(check, seconds=30):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if check():
            return
        time.sleep(0.05)
    raise AssertionError('browser fixture condition timed out')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--address', required=True)
    parser.add_argument('--screenshots', default='/tmp/mk-mobile/final/chromium')
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[3]
    target = Path(os.environ.get('CARGO_TARGET_DIR', root / 'target'))
    krilld = Path(os.environ.get('KRILLD_BIN', str(target / 'debug/krilld')))
    krill = Path(os.environ.get('KRILL_BIN', str(krilld.with_name('krill'))))
    shots = Path(args.screenshots).resolve()
    shots.mkdir(parents=True, exist_ok=True)
    session = f'mobile-shell-{os.getpid()}'
    address = args.address if ':' in args.address else f'{args.address}:0'
    with tempfile.TemporaryDirectory(prefix='mobile-shell-') as scratch:
        metadata = Path(scratch) / 'fixture.json'
        env = dict(os.environ, M9_UI_QA='1', M9_BROWSER_ADDRESS=address, M9_BROWSER_METADATA=str(metadata), KRILL_TELEMETRY_DISABLED='1', KRILL_ERROR_REPORTING_DISABLED='1')
        with (Path(scratch) / 'fixture.log').open('w+') as log:
            fixture = subprocess.Popen(['node', str(Path(__file__).with_name('mobile_pwa.cjs')), str(krilld), '--keep'], env=env, stdout=log, stderr=log)
            try:
                until(metadata.exists, 90)
                cfg = json.loads(metadata.read_text())
                def browser(*command):
                    r = subprocess.run(['agent-browser', '--session', session, *command], capture_output=True, text=True, timeout=45)
                    assert r.returncode == 0, r.stdout + r.stderr
                    return r.stdout
                def evaluate(script):
                    return json.loads(browser('eval', '--json', script))['data']['result']
                def wait(script):
                    browser('wait', '--fn', script)
                def cli(*command):
                    return subprocess.check_output([str(krill), *command], env=dict(os.environ, KRILL_STATE_DIR=cfg['dir'], KRILL_TELEMETRY_DISABLED='1', KRILL_ERROR_REPORTING_DISABLED='1'), text=True)
                def navigate(route):
                    evaluate(f'KrillMobile.app.navigate({json.dumps(route)});true')
                def shot(name):
                    browser('screenshot', str(shots / f'{name}.png'))
                fault = Path(scratch) / 'interrupt.js'
                fault.write_text("""
localStorage.setItem('krill-mobile-error-reporting-v1','');
localStorage.setItem('krill-mobile-ui-v1',JSON.stringify({...JSON.parse(localStorage.getItem('krill-mobile-ui-v1')||'{}'),language:'en',installOffered:true}));
const NativeWebSocket=WebSocket;globalThis.recoverySockets=[];
globalThis.WebSocket=class extends NativeWebSocket {
 constructor(...args){super(...args);recoverySockets.push(this);let received=0;
 this.addEventListener('message',e=>{if((++received===3&&!sessionStorage.getItem('interrupted'))||this.dropReply){this.dropReply=false;sessionStorage.setItem('interrupted','yes');e.stopImmediatePropagation();this.close();}});}
 send(data){if(globalThis.dropSealedFrame&&data===globalThis.dropSealedFrame){globalThis.dropSealedFrame=null;this.dropReply=true;globalThis.droppedSocket=this;globalThis.promptSendIntercepts=(globalThis.promptSendIntercepts||0)+1;}return super.send(data);}
};
""")
                browser('--init-script', str(fault), 'open', cfg['url'])
                browser('set','viewport','390','844')
                wait('KrillMobile.store.connection.phase==="ready" && recoverySockets.length>=2')
                wait(f'KrillMobile.store.sessions.has({cfg["session"]})')
                navigate('/')
                wait('!!document.querySelector(".bots-list,.workspace-list")')
                assert evaluate('sessionStorage.getItem("interrupted")') == 'yes'
                assert len(json.loads((Path(cfg['dir'])/'mobile-devices.json').read_text())) == 1
                security = evaluate('({secure:isSecureContext,subtle:typeof crypto.subtle,paired:!!(localStorage.getItem("krill-mobile-v2")||localStorage.getItem("krill-mobile-hosts-v1")),hash:location.hash})')
                assert security['paired'] and security['hash'] == '#/', security
                # Chromium treats loopback as secure, while LAN IPs are insecure.
                # mobile_pwa.cjs separately exercises encryption without subtle.
                assert security['subtle'] == ('object' if security['secure'] else 'undefined'), security
                assert evaluate('document.querySelector(".tab-bar")?.getAttribute("role")==="tablist"')
                assert evaluate('[...document.querySelectorAll(".tab-bar-item")].map(b=>b.dataset.tab)') == ['bots', 'projects', 'agents', 'usage', 'settings']
                assert evaluate('document.querySelector(".tab-bar [aria-selected=true]")?.dataset.tab==="bots"')
                assert not evaluate('!!document.querySelector(".todo-summary-banner,.bot-rail,.bot-decision-deck")')
                shot('home')
                navigate('/agents')
                wait('!!document.querySelector(".agents-list") && document.querySelectorAll(".agent-row-main").length>=1')
                assert evaluate('document.querySelector(".tab-bar [aria-selected=true]")?.dataset.tab==="agents"')
                shot('agents')
                navigate('/me')
                wait('!!document.querySelector(".host-card")')
                assert evaluate('document.querySelector(".tab-bar [aria-selected=true]")?.dataset.tab==="settings"')
                assert evaluate('document.querySelector(".host-card").getBoundingClientRect().bottom<innerHeight')
                browser('click','.host-main')
                wait('document.querySelectorAll(".workspace-row").length===4')
                assert evaluate('KrillMobile.store.snapshot.repositories.length') == 2
                assert evaluate('document.querySelector(".workspace-row").getBoundingClientRect().bottom<innerHeight')
                shot('workspaces')
                browser('fill','input[type=search]','feature-worktree')
                assert evaluate('document.querySelectorAll(".workspace-row").length') == 1
                browser('fill','input[type=search]','')
                evaluate(f'KrillMobile.app.navigate(KrillMobile.store.sessions.has({cfg["session"]})?"/host/local/group/"+encodeURIComponent(KrillMobile.store.sessions.get({cfg["session"]}).groupKey)+"/s/{cfg["session"]}":"/");true')
                wait('document.querySelector(".terminal-grid")?.getAttribute("aria-label").includes("READY")')
                shot('session-direct')
                browser('find','role','button','click','--name','Terminal actions','--exact')
                shot('action-sheet')
                browser('find','role','button','click','--name','Cancel','--exact')
                browser('find','role','button','click','--name','Chat','--exact')
                wait(f'!!document.querySelector(".chat-input") && KrillMobile.store.sessions.get({cfg["session"]})?.state!=="Working"')
                browser('fill','.chat-input','mobile-reconnect-once')
                # Observe the user-facing uncertainty notice before a successful
                # reconnect replaces transient connection status text.
                evaluate('globalThis.mutationNotices=[];globalThis.noticeObserver=new MutationObserver(()=>{const n=document.getElementById("notice");if(!n.hidden&&n.textContent)mutationNotices.push(n.textContent);});noticeObserver.observe(document.getElementById("notice"),{subtree:true,childList:true,characterData:true,attributes:true});true')
                # Intercept the encrypted prompt RPC at Channel.prototype.seal so earlier
                # background reads in client.js's serial queue (e.g. chat_poll) cannot consume
                # the fault before the prompt frame is actually sent over the WebSocket.
                evaluate('(()=>{const orig=MkCrypto.Channel.prototype.seal;const dec=new TextDecoder();globalThis.promptSealIntercepts=0;globalThis.promptSendIntercepts=0;globalThis.dropNextSend=true;globalThis.dropSealedFrame=null;globalThis.restorePromptSeal=()=>{if(MkCrypto.Channel.prototype.seal!==orig)MkCrypto.Channel.prototype.seal=orig;};MkCrypto.Channel.prototype.seal=function(plain){const sealed=orig.call(this,plain);if(globalThis.dropNextSend){const text=dec.decode(plain);if(text.includes("\\"action\\":\\"prompt\\"")&&text.includes("mobile-reconnect-once")){globalThis.dropNextSend=false;globalThis.dropSealedFrame=sealed;globalThis.promptSealIntercepts++;MkCrypto.Channel.prototype.seal=orig;}}return sealed;};globalThis.beforeDropSockets=recoverySockets.length;document.querySelector(".chat-composer").requestSubmit();return true;})()')
                wait('globalThis.droppedSocket?.readyState===3&&recoverySockets.length>beforeDropSockets&&KrillMobile.store.connection.phase==="ready"')
                assert evaluate('globalThis.restorePromptSeal();({seal:globalThis.promptSealIntercepts,send:globalThis.promptSendIntercepts})') == {'seal': 1, 'send': 1}
                until(lambda:'got:mobile-reconnect-once' in cli('read',str(cfg['session'])))
                assert cli('read',str(cfg['session'])).count('got:mobile-reconnect-once') == 1
                assert evaluate('document.querySelector(".chat-input").value') == 'mobile-reconnect-once'
                # Host-pool reconnection may replace transient status copy; the
                # transport must retain the uncertain-mutation update guard.
                assert evaluate('KrillMobile.app.transport.updateBusy')
                assert any('not resent' in text for text in evaluate('mutationNotices'))
                evaluate('noticeObserver.disconnect();true')
                browser('find','role','button','click','--name','Term','--exact')
                wait('!!document.querySelector(".terminal-grid")')
                # Approval is reviewed in the live terminal; the menu sends no
                # unchecked affirmative byte on the user's behalf.
                assert 'got:y' not in cli('read',str(cfg['session']))
                evaluate('KrillMobile.activeTerminal.setInputMode("buffered");true')
                browser('fill','.command-input','한글 조합 테스트')
                evaluate('document.querySelector(".command-input").dispatchEvent(new CompositionEvent("compositionstart"));document.querySelector(".buffered-command").requestSubmit();true')
                assert 'got:한글 조합 테스트' not in cli('read',str(cfg['session']))
                evaluate('document.querySelector(".command-input").dispatchEvent(new CompositionEvent("compositionend"));document.querySelector(".buffered-command").requestSubmit();true')
                until(lambda:'got:한글 조합 테스트' in cli('read',str(cfg['session'])))
                shot('session-buffered')
                photo = Path(scratch)/'photo.png'
                photo.write_bytes(base64.b64decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a9sAAAAASUVORK5CYII='))
                browser('upload','.photo-picker',str(photo))
                wait('document.getElementById("notice").textContent.includes("Photo attached")')
                uploads=list((Path(cfg['dir'])/'paste/krill-paste').glob('mobile-*.jpg'))
                assert len(uploads)==1 and stat.S_IMODE(uploads[0].stat().st_mode)==0o600
                original_route=evaluate('location.hash.slice(1)')
                browser('find','role','button','click','--name','Create Tab','--exact')
                browser('find','role','button','click','--name','Terminal','--exact')
                wait('KrillMobile.store.sessions.size===6')
                wait(f'location.hash!=="#{original_route}"')
                created=evaluate('Number(location.hash.split("/").at(-1))')
                assert created!=cfg['session']
                shot('created-terminal')
                (shots/'sessions-created.txt').write_text(cli('ls'))
                browser('find','role','button','click','--name','Terminal actions','--exact')
                browser('find','role','button','click','--name','Close terminal','--exact')
                shot('close-confirm')
                browser('find','role','button','click','--name','Close terminal','--exact')
                wait('KrillMobile.store.sessions.size===5')
                (shots/'sessions-closed.txt').write_text(cli('ls'))
                navigate('/orchestration')
                wait('Array.from(document.querySelectorAll("button")).some(b=>b.textContent.trim()==="Approve")')
                browser('find','role','button','click','--name','Approve','--exact')
                browser('fill','textarea[placeholder="Your reply"]','모바일 응답')
                assert evaluate('new Promise(r=>setTimeout(()=>r(document.querySelector("#orchestration textarea")?.value),3100))')=='모바일 응답'
                shot('orchestration')
                browser('find','role','button','click','--name','Send reply','--exact')
                wait('!document.querySelector("#orchestration textarea") || (document.querySelector("#orchestration textarea").readOnly && document.querySelector("#orchestration textarea").value==="")')
                wait('KrillMobile.store.snapshot.orchestration.questions.length===0')
                navigate('/accounts')
                wait('Array.from(document.querySelectorAll(".account-title")).some(e=>e.textContent==="Mobile fixture")')
                account='Array.from(document.querySelectorAll(".account-row")).find(e=>e.querySelector(".account-title").textContent==="Mobile fixture")'
                # This fixture writes these exact cache values. A backend/UI pair
                # that both loses usage must fail instead of agreeing on unknown.
                expected = ['23%', '47%']
                assert evaluate(f'Array.from(({account}).querySelectorAll(".usage-value")).map(e=>e.textContent)') == expected
                evaluate(f'({account}).click();true')
                wait(f'!!({account}).querySelector(".check")')
                shot('accounts')
                navigate(f'/git/{cfg["session"]}')
                wait('!!Array.from(document.querySelectorAll(".file-row")).find(e=>e.textContent==="example.txt")')
                browser('find','role','button','click','--name','example.txt','--exact')
                wait('document.getElementById("git-patch").textContent.includes("+after")')
                shot('git')
                navigate('/settings')
                wait('!!document.querySelector(".settings-disclosure-trigger")')
                assert evaluate('document.querySelector(".settings-disclosure-trigger").getAttribute("aria-expanded")==="false"')
                assert evaluate('document.querySelector(".voice-settings-card").hidden===true')
                shot('settings')
                browser('click', '.settings-disclosure-trigger')
                assert evaluate('document.querySelector(".settings-disclosure-trigger").getAttribute("aria-expanded")==="true"')
                assert evaluate('document.querySelector(".voice-settings-card").hidden===false')
                shot('settings-voice-open')
                navigate('/settings/terminal')
                browser('select','select[aria-label="Terminal text size"]','1.25')
                browser('find','role','checkbox','click','--name','Show key: Esc','--exact')
                assert evaluate('JSON.parse(localStorage.getItem("krill-mobile-ui-v1")).visibleKeyIds.includes("escape")') is False
                shot('terminal-settings')
                navigate(original_route)
                wait('document.querySelector(".terminal-grid")?.getAttribute("aria-label").includes("READY")')
                assert evaluate('KrillMobile.activeTerminal.getInputMode()')=='buffered'
                assert not evaluate('!!document.querySelector("[data-key-id=escape]")')
                for width,height,label in [(320,844,'narrow'),(844,390,'landscape')]:
                    browser('set','viewport',str(width),str(height))
                    assert not evaluate('document.documentElement.scrollWidth>innerWidth')
                    assert evaluate('document.querySelector(".command-dock").getBoundingClientRect().bottom<=innerHeight+1')
                    shot(label)
                browser('reload')
                wait('KrillMobile.store.connection.phase==="ready"')
                assert evaluate('KrillMobile.activeTerminal.getInputMode()')=='buffered'
                assert not browser('errors').strip(),browser('errors')
                # A pre-extension daemon advertises no create/close support.
                evaluate('KrillMobile.store.snapshot.capabilities={};KrillMobile.app.navigate("/host/local");true')
                navigate(original_route)
                wait('!!document.querySelector(".session-tabs")')
                assert not evaluate('!!document.querySelector(".tab-add")')
                browser('find','role','button','click','--name','Terminal actions','--exact')
                assert not evaluate('Array.from(document.querySelectorAll(".sheet-action")).some(e=>e.textContent==="Close terminal")')
                print('Chromium LAN QA passed: pairing recovery, no mutation replay, grouped navigation, IME, photo, lifecycle, orchestration, accounts, Git, settings, narrow/landscape and reload')
            finally:
                subprocess.run(['agent-browser','--session',session,'close'],capture_output=True,timeout=15)
                fixture.terminate()
                try: fixture.wait(timeout=20)
                except subprocess.TimeoutExpired: fixture.kill();fixture.wait()
                if fixture.returncode not in (0,-15):
                    log.seek(0);print(log.read())


if __name__=='__main__':
    main()
