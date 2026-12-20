#!/usr/bin/env python3
"""Legacy V1.3 source package builder.

Counts in the manifest are read from design/*.json. PACKAGE_MANIFEST.json and
SHA256SUMS.txt are written into the archive only, never into the repository.
"""
from pathlib import Path
import hashlib,json,zipfile,datetime
root=Path(__file__).resolve().parents[1]
output=root.parent/'LADON_Explorer_IPA_V1_3_最新版完整包.zip'
exclude={'PACKAGE_MANIFEST.json','SHA256SUMS.txt'}
files=sorted(p for p in root.rglob('*') if p.is_file() and p.relative_to(root).as_posix() not in exclude and '__pycache__' not in p.parts and 'node_modules' not in p.parts)
def dload(p):return json.loads((root/p).read_text(encoding='utf-8'))
testcases=dload('design/testcases.json')
manifest={'product':'LADON Explorer','version':'1.3.0','date':'2026-11-18','baseline':'Design and source candidate, no production acceptance','requirements':len(dload('design/requirements.json')),'nonfunctional_requirements':len(dload('design/nfrs.json')),'test_specs':{k:len(v) for k,v in testcases.items()},'svg_count':20,'interactive_html':'ui-v13-responsive/interactive-preview.html','cloud_control_plane':'optional Vercel for team; not live','rust_build':'not run','cloud_oauth':'not run','windows_shell_test':'not run','files':[]}
for p in files:
    h=hashlib.sha256(p.read_bytes()).hexdigest();manifest['files'].append({'path':p.relative_to(root).as_posix(),'bytes':p.stat().st_size,'sha256':h})
manifest_bytes=(json.dumps(manifest,ensure_ascii=False,indent=2)+'\n').encode('utf-8')
checksum=[f"{f['sha256']}  {f['path']}" for f in manifest['files']]
checksum.append(f"{hashlib.sha256(manifest_bytes).hexdigest()}  PACKAGE_MANIFEST.json")
checksum_bytes=('\n'.join(checksum)+'\n').encode('utf-8')
prefix='LADON_Explorer_IPA_V1_3/'
with zipfile.ZipFile(output,'w',zipfile.ZIP_DEFLATED,compresslevel=6) as z:
    for p in files:z.write(p,arcname=prefix+p.relative_to(root).as_posix())
    z.writestr(prefix+'PACKAGE_MANIFEST.json',manifest_bytes)
    z.writestr(prefix+'SHA256SUMS.txt',checksum_bytes)
with zipfile.ZipFile(output) as z:
    bad=z.testzip()
    assert bad is None,bad
    assert len(z.namelist())==len(files)+2
print(json.dumps({'archive':str(output),'file_count':len(files)+2,'archive_bytes':output.stat().st_size,'sha256':hashlib.sha256(output.read_bytes()).hexdigest()},ensure_ascii=False,indent=2))
