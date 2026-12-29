"""Finish a single pinned release using the two new Windows ARM64 files."""
import hashlib, json, os, subprocess, sys
from pathlib import Path
mode = sys.argv[1]
draft = json.loads(Path('evidence/draft.json').read_text())
assert draft['draft'] and not draft['prerelease'] and draft['id'] == 502636004
assert draft['tag_name'] == 'v2026.12.29' and draft['target_commitish'] == os.environ['SOURCE']
assets = {a['name']: a for a in json.loads(Path('evidence/draft-assets.json').read_text())}
known = {
    "WeiLai-v2026.12.29-macos-arm64.app.zip": "sha256:fbfb3a341ed999257373de256375ed407026a6954bc16347f2df8672cfcf53df",
    "WeiLai-v2026.12.29-macos-arm64.dmg": "sha256:f3ddf399174414d97e673b4d33c4c22236480a6c1c9c58271ceda66b5cdcb622",
    "WeiLai-v2026.12.29-macos-x64.app.zip": "sha256:2fbb47fe620a370ada7f67f5be2c243134f739c8199263c05e2a5a221e73e149",
    "WeiLai-v2026.12.29-macos-x64.dmg": "sha256:0d8446779a0f08dfecca1de6a622d18af4b9ed8b82ba40d8585860200256e5b5",
    "WeiLai-v2026.12.29-windows-x64-setup.exe": "sha256:abddd75dc28494dfe608b09a574d97b2665d4ff059a91c6f5ec1aaa3796b3b59",
    "WeiLai-v2026.12.29-windows-x64.zip": "sha256:94d8be04b4ae355f6e96afeb1bc0bd3573bd35de6ef65d949e3b16d7a7a85920"
}
win = ['WeiLai-v2026.12.29-windows-arm64-setup.exe', 'WeiLai-v2026.12.29-windows-arm64.zip']
metadata = ['SHA256SUMS.txt', 'changelog.json', 'stable.json']
assert set(known) <= assets.keys() <= set(known).union(win,metadata)
def sha(p):
    with p.open('rb') as src:
        return hashlib.file_digest(src,'sha256').hexdigest()
for name, digest in known.items():
    asset = assets[name]
    assert asset['state']=='uploaded' and asset['digest']==digest, name
    if mode == 'check':
        with Path('out',name).open('wb') as dst:
            subprocess.run(['gh','api','-H','Accept: application/octet-stream',f"repos/{os.environ['GH_REPO']}/releases/assets/{asset['id']}"], stdout=dst,check=True)
        assert 'sha256:'+sha(Path('out',name))==digest,name
if mode == 'upload':
    for name in win:
        p = Path('out',name)
        if name in assets and assets[name]['state']=='uploaded':
            assert assets[name]['digest']=='sha256:'+sha(p)
        else:
            subprocess.run(['gh','release','upload',draft['tag_name'],str(p),'--clobber'],check=True)
if mode in ('manifest','final'):
    names = sorted([*known, *win])
    data = {n:sha(Path('out',n)) for n in names}
    if mode == 'manifest':
        Path('out/SHA256SUMS.txt').write_text(''.join(f'{h}  {n}\n' for n,h in data.items()))
    else:
        data.update({n:sha(Path('out',n)) for n in metadata})
        assert len(data)==len(assets)==11
    for n,h in data.items():
        assert assets[n]['state']=='uploaded' and assets[n]['digest']=='sha256:'+h
        assert assets[n]['size']==Path('out',n).stat().st_size>0
        print('OK',n,h)
