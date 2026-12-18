"""Isolated signed app, synthetic controller and workers. Only dedicated fixtures are adjustable."""
import sys, json, subprocess as sp, os, time, shutil, pathlib, ctypes as ct, tempfile, re, concurrent.futures
from pathlib import Path
ROOT=Path(__file__).resolve().parents[1]
os.chdir(ROOT)
B=Path(tempfile.mkdtemp(prefix='flow-',dir=ROOT/'build'));D=B/'QuietShift'; S=D/'state'; Q=D/'qs.exe'; FEED=B/'channel'; TESTKEY=ROOT/'build/qa.key';PUB=ROOT/'target/release/qs-publish.exe';HIDE=sp.CREATE_NO_WINDOW
V1='0.1.0+1'
V2='0.1.1+2'
V2_BUILD_ONLY='0.1.1+3'
V3_BAD='0.1.2+3'
V4_TAMPER='0.2.0-rc.1+4'
print('Test instance',B.name,flush=True)
def run(*a):return sp.check_output(a,creationflags=HIDE,timeout=25,stderr=sp.PIPE)
def publish(ver,mode=''):
    stage=B/f'publish-{ver}';stage.mkdir();
    for file in ('runtime.exe','panel.exe','bridge.exe'):
        shutil.copy2(ROOT/'target/release'/file,stage/file)
    rules=dict(schema=1,roots={'qs-fixture-root.exe':'Fixture'},apps={},entrypoints={},workers=['qs-fixture-worker.exe'],games=['qs-fixture-game.exe',f'example-{ver}.exe'],production=[])
    (stage/'agents.json').write_text(json.dumps(rules))
    if mode=='bad':(stage/'runtime.exe').write_bytes(b'not executable')
    run(PUB,'publish','--key',TESTKEY,'--input',stage,'--feed',FEED,'--version',ver)
    if ver==V1:
        shutil.copytree(stage,D/'versions'/ver);shutil.copy2(FEED/'latest.json',D/'versions'/ver/'manifest.json');S.mkdir()
        (S/'versions.json').write_text(json.dumps({'active':ver,'highest':ver,'previous':None}));(D/'publisher.pub').write_bytes(run(PUB,'pubkey','--key',TESTKEY))
        for file in ('QuietShift.exe','qs.exe'):shutil.copy2(ROOT/'target/release'/file,D/file)

def q(*args):return json.loads(run(Q,*args))
def setc(**kwargs):return q('set',json.dumps(kwargs))
def wait(predicate,timeout=15):
    end=time.monotonic()+timeout;last=None
    while time.monotonic()<end:
        try:
            last=q('status')
            if predicate(last):return last
        except (OSError,sp.CalledProcessError,ValueError):pass
        time.sleep(0.2)
    raise RuntimeError('timed out: '+str(last)[:1600])
def started(pid,v):return wait(lambda s:s['pid']!=pid and s['version']==v)
def scheme():return re.search(rb'[a-fA-F0-9-]{36}',run('powercfg','/getactivescheme')).group().lower()
def mcp(proc,method,params):
    proc.stdin.write((json.dumps(dict(jsonrpc='2.0',id=1,method=method,params=params))+'\n').encode());proc.stdin.flush();return json.loads(proc.stdout.readline())['result']
def tool(proc,name,**params):
    data=mcp(proc,'tools/call',{'name':'quietshift_'+name,'arguments':params});assert not data['isError'],data;return json.loads(data['content'][0]['text'])
K=ct.WinDLL('kernel32',use_last_error=True);K.OpenProcess.restype=ct.c_void_p;K.GetPriorityClass.argtypes=[ct.c_void_p];K.CloseHandle.argtypes=[ct.c_void_p]
def priority(pid):
    h=K.OpenProcess(0x1000,False,pid);assert h,ct.get_last_error();out=K.GetPriorityClass(h);K.CloseHandle(h);return out
before=scheme();print('Preflight',before,flush=True)
if not TESTKEY.exists():run(PUB,'keygen','--out',TESTKEY)
publish(V1);publish(V2)
eq_prec=sp.run([PUB,'publish','--key',TESTKEY,'--input',B/f'publish-{V2}','--feed',FEED,'--version',V2_BUILD_ONLY],capture_output=True,creationflags=HIDE)
assert eq_prec.returncode!=0, 'build-only increment must be rejected'
assert V1.encode() in run(Q,'verify')
assert b'qs ' in run(Q,'--version')
root=B/'qs-fixture-root.exe';worker=B/'qs-fixture-worker.exe';game=B/'qs-fixture-game.exe'
run('rustc','--edition=2024','-O','lab/fixture.rs','-o',root);shutil.copy2(root,worker);shutil.copy2(root,game)
children=[]
def spawn(*args):
    p=sp.Popen(args,stdout=sp.PIPE,stdin=sp.PIPE,creationflags=HIDE);children.append(p);return p
host=spawn(D/'QuietShift.exe','--tray');g=None
try:
    s=wait(lambda s:s['online']==False);assert s['config']['control']=='observe';assert s['version']==V1
    print('OK normal-user startup in observation mode',flush=True)
    controller=spawn(root,'launch',worker);w=int(controller.stdout.readline());other=spawn(worker,'worker');assert priority(w)==32
    mc=spawn(root,'mcp',Q);anonymous=spawn(Q,'--mcp');
    for p in (mc,anonymous):
        mcp(p,'initialize',{'protocolVersion':'2025-06-18','clientInfo':{'name':'test','version':'1'},'capabilities':{}});assert len(mcp(p,'tools/list',{})['tools'])==3
    assert not tool(mc,'request',seconds=30)['granted']
    setc(control='auto',force='daily',screen=False,burst=False);assert not tool(anonymous,'request',seconds=60)['granted'];assert tool(mc,'request',seconds=60)['granted'];assert tool(mc,'release')['granted']==False
    print('OK scoped MCP and unrecognized client refusal',flush=True)
    setc(force='game');s=q('status');assert s['managed']==1 and priority(w)==0x4000 and priority(other.pid)==32,(s,w);assert not tool(mc,'request',seconds=60)['granted'];assert scheme()==before
    setc(protected=[worker.name]);assert priority(w)==32;setc(protected=[]);assert priority(w)==0x4000;q('pause');assert priority(w)==32
    print('OK isolated game priority / exclusion / pause / restore',flush=True)
    setc(control='auto',force='away');s=q('status');assert s['power']=='Eco',s;eco=scheme();assert eco!=before
    assert tool(mc,'request',seconds=60)['granted'];assert q('status')['power']=='Burst';assert scheme() not in (eco,before)
    assert not tool(mc,'release')['granted'];assert scheme()==eco;setc(force='daily');assert scheme()==before
    print('OK real AC plan Eco -> Burst -> Eco -> original',flush=True)
    if '--extended' in sys.argv:
        setc(force='away',burst=True);old=q('ping')['pid'];start=time.monotonic();load=spawn(root,'launch',worker,'load');loadpid=int(load.stdout.readline());b=wait(lambda s:s['power']=='Burst',13);print('OK automatic CPU burst after',round(time.monotonic()-start,2),'s',flush=True);load.stdin.close();load.wait(timeout=5)
        wait(lambda s:s['power']=='Eco',32);print('OK idle power reclaimed after load',flush=True)
        # Only the signed, isolated fixture instance may be terminated by the crash test.
        assert old==q('ping')['pid'];assert (S/'power.json').exists()
        ct.windll.kernel32.QueryFullProcessImageNameW.argtypes=[ct.c_void_p,ct.c_ulong,ct.c_wchar_p,ct.POINTER(ct.c_ulong)];K.TerminateProcess.argtypes=[ct.c_void_p,ct.c_uint]
        h=K.OpenProcess(0x1001,False,old);path=ct.create_unicode_buffer(2048);length=ct.c_ulong(2048);assert K.QueryFullProcessImageNameW(h,0,path,ct.byref(length)) and Path(path.value)==D/'versions'/V1/'runtime.exe'
        assert K.TerminateProcess(h,44);K.CloseHandle(h);restored=started(old,V1);assert restored['power']=='Eco' and restored['error'];q('observe');assert scheme()==before
        print('OK owner crash recovery and restoration',flush=True)
        setc(control='auto',force='daily',burst=False)
    g=spawn(game,'worker');setc(force=None,eco=False);assert q('status')['mode']=='game';assert priority(w)==0x4000;g.terminate();g.wait();wait(lambda s:s['mode']!='game',20);assert priority(w)==32
    print('OK game process lifecycle',flush=True)
    background='--background' in sys.argv
    setc(control='observe',feed=str(FEED),idle_minutes=1,auto_update=background);pid=q('ping')['pid'];q('check');wait(lambda s:s['pending']==V2)
    if background:
        s=wait(lambda s:s['pid']!=pid and s['version']==V2,85); print('OK idle auto restart without panel',flush=True);setc(auto_update=False)
    else:q('apply');s=started(pid,V2)
    assert s['previous']==V1;assert (S/'settings.json').exists()
    print('OK rules-only signed update and restart',flush=True)
    q('rollback');s=started(s['pid'],V1);assert s['previous'] is None;assert not (S/'pending.json').exists()
    publish(V3_BAD,'bad');q('check');wait(lambda s:s['pending']==V3_BAD);q('apply');s=started(s['pid'],V1);assert V3_BAD in s['error'] and s['pending'] is None,s;assert json.loads((S/'versions.json').read_bytes())['highest']==V3_BAD
    print('OK rollback and broken-candidate fallback without retry loop',flush=True)
    publish(V4_TAMPER);q('check');wait(lambda s:s['pending']==V4_TAMPER);(D/'versions'/V4_TAMPER/'agents.json').write_text('{}');bad=sp.run([Q,'apply'],capture_output=True,creationflags=HIDE);assert bad.returncode!=0;assert q('ping')['version']==V1
    print('OK activation rejects modified payload',flush=True)
    with concurrent.futures.ThreadPoolExecutor(8) as pool:assert all(x['version']==V1 for x in pool.map(lambda _:q('ping'),range(35)))
    print('OK concurrent IPC calls',flush=True)
    st=q('status');assert isinstance(st.get('power_stats'),dict);ps=q('power');assert isinstance(ps,dict) and 'available' in ps and isinstance(ps.get('by_level'),dict) and isinstance(ps.get('by_mode'),dict);assert q('power','reset')['ok']
    print('OK power telemetry IPC and CLI',flush=True)
finally:
    if host.poll() is None:
        try:q('quit');host.wait(timeout=8)
        except Exception as e:print('Clean shutdown:',e)
    for p in reversed(children):
        if p is host:continue
        if p.poll() is None:
            try:p.stdin.close();p.wait(timeout=1)
            except Exception:p.terminate();p.wait(timeout=3)
    if (S/'power.json').exists() and host.poll() is not None:sp.run([D/'versions'/V1/'runtime.exe','--recover'],timeout=10,creationflags=HIDE)
    assert scheme()==before, 'prior plan needs attention';assert not (S/'power.json').exists();assert not (S/'managed.json').exists();print('OK verified cleanup',flush=True)
