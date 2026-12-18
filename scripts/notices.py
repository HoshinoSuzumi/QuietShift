"""Collect upstream licenses from the dependencies actually linked on Windows."""
from pathlib import Path
import json,subprocess,os,re
root=Path(__file__).resolve().parents[1]
os.chdir(root)
meta=json.loads(subprocess.check_output(['cargo','metadata','--format-version=1','--filter-platform','x86_64-pc-windows-msvc','--offline','--locked']))
packages={x['id']:x for x in meta['packages']}
graph={x['id']:x for x in meta['resolve']['nodes']}
work=set(meta['workspace_members']);linked=set();todo=list(work)
while todo:
    ptr=todo.pop()
    if ptr in linked:continue
    linked.add(ptr)
    for dep in graph[ptr]['deps']:
        if any(d['kind'] is None for d in dep['dep_kinds']):todo.append(dep['pkg'])
idx=[];bodies={};no_license=[]
for k in sorted(linked-work,key=lambda k:packages[k]['name']):
    q=packages[k];name=q['name']+' '+q['version'];p=Path(q['manifest_path']).parent
    lic=q.get('license') or q.get('license_file') or 'See source';idx.append(name+'   '+lic+'   '+(q.get('repository') or 'https://crates.io/crates/'+q['name']))
    files=[i for i in p.iterdir() if i.is_file() and re.match(r'^(LICENSE|LICENCE|COPYRIGHT|NOTICE|COPYING|UNLICENSE)(?:[._-].*)?$',i.name,re.I)]
    if (p/'LICENSES').is_dir():files.extend(i for i in (p/'LICENSES').iterdir() if i.is_file() and ('Royalty' in i.name or 'Slint' not in lic))
    if not files:no_license.append(name)
    for f in sorted(files):
        if f.stat().st_size>400000:continue
        body=f.read_text(encoding='utf8',errors='replace').strip()
        if body:bodies.setdefault(body,[]).append(name)
content=['QuietShift — Windows x64 third-party notices','Includes Slint. See section 2 of the Slint Royalty-free 2.0 license below before distributing.',*idx,'']
for text,names in bodies.items():content.extend(['='*72,', '.join(names),'',text,''])
(root/'THIRD-PARTY-NOTICES.txt').write_text('\n'.join(content),encoding='utf8')
print('Entries:',len(idx),'unique files:',len(bodies),'metadata only:',no_license)
