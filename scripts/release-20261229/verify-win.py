import hashlib, sys, struct, zipfile, json, tempfile, shutil, os
from pathlib import Path
root=Path(__file__).resolve().parent
arch=sys.argv[1]
machine={"x64":0x8664, "arm64":0xaa64}[arch]
info=json.loads((root/'evidence'/('artifact-'+arch+'.json')).read_text())
archive=root/'artifacts'/('weilai-windows-'+arch+'.zip')
def sha(f):
    h=hashlib.sha256()
    with f.open('rb') as src:
        for block in iter(lambda:src.read(1024**2),b''):
            h.update(block)
    return 'sha256:'+h.hexdigest()
assert info['name']==archive.stem and not info['expired']
assert info['workflow_run']['head_sha']=='8ea3bd6c1c4879ed2398b4c339284e005ae16214'
assert info['workflow_run']['id']==52555019347
assert archive.stat().st_size==info['size_in_bytes'], 'artifact length'
assert sha(archive)==info['digest'], 'artifact checksum'
def check_pe(f, label):
    data=f.read(8192)
    assert data[0:2]==b'MZ', label
    p=struct.unpack_from('<I',data,60)[0]
    assert data[p:p+4]==b'PE\0\0' and struct.unpack_from('<H',data,p+4)[0]==machine, label
    print(label, arch,'ok')
stem='WeiLai-v2026.12.29-windows-'+arch
names=[stem+'-setup.exe',stem+'.zip']
with tempfile.TemporaryDirectory(dir=root/'artifacts') as folder:
    tmp=Path(folder)
    with zipfile.ZipFile(archive) as z:
        assert sorted(z.namelist())==sorted(names), z.namelist()
        for i in names:
            with z.open(i) as src,(tmp/i).open("wb") as dst:
                shutil.copyfileobj(src,dst,1024**2)
    with (tmp/names[0]).open('rb') as f:
        check_pe(f,names[0])
    with zipfile.ZipFile(tmp/names[1]) as z:
        assert z.testzip() is None
        assert z.read("opencode-cli.version").strip()==b'2.7.0'
        assert all(i in z.namelist() for i in ('LICENSE','THIRD_PARTY_NOTICES.md','notification-icon.png'))
        assert any(i.startswith('i18n/') for i in z.namelist())
        for i in ['opencode-desktop.exe','opencode-desktop.dll','opencode-cli.exe']:
            with z.open(i) as src: check_pe(src,i)
    for i in names:
        print(i, (tmp/i).stat().st_size, sha(tmp/i))
        dst=root/'out'/i
        if dst.exists(): assert sha(dst)==sha(tmp/i)
        else: (tmp/i).rename(dst)
