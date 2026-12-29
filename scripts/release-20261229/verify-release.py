import hashlib,json,pathlib,sys,urllib.request,urllib.parse
root=pathlib.Path(__file__).resolve().parent
tag='v2026.12.29'
endpoint='https://github.com/heiyuan0801/opencode-rune/releases/'
folder=root/'evidence'
meta=json.loads((folder/'published.json').read_text())
assets={a['name']:a for a in meta['assets']}
assert meta['tag_name']==tag and not meta['draft'] and not meta['prerelease']
def get(url):
    with urllib.request.urlopen(url,timeout=45) as res:
        assert res.status==200
        return res.read(5_000_000)
def fetch(name):
    blob=get(endpoint+'download/'+tag+'/'+name)
    data=assets[name]
    assert data['size']==len(blob) and data['digest']=='sha256:'+hashlib.sha256(blob).hexdigest(),name
    (folder/name).write_bytes(blob)
    return blob
sums=dict(line.split(maxsplit=1)[::-1] for line in fetch('SHA256SUMS.txt').decode().splitlines())
manifest=json.loads(fetch('stable.json')); notes=json.loads(fetch('changelog.json'))
assert all(manifest[k]==v for k,v in [('schema',1),('app','weilai'),('artifact','desktop'),('channel','stable')])
rel=manifest['release']
assert rel['version']==tag[1:] and rel['notes_url']==endpoint+'tag/'+tag
assert notes['releases'][0]['tag']==tag[1:]
assert len(rel['targets'])==len(sums)==8
for arch in ['arm64','x64']:
    for key,part in [(f'macos-{arch}',f'macos-{arch}.app.zip'),(f'macos-{arch}-dmg',f'macos-{arch}.dmg'),(f'windows-{arch}',f'windows-{arch}.zip'),(f'windows-{arch}-setup',f'windows-{arch}-setup.exe')]:
        name=f'WeiLai-{tag}-{part}'
        a=assets[name]; t=rel['targets'][key]
        assert a['state']=='uploaded' and a['size']==t['size']>0,name
        assert a['digest']=='sha256:'+t['sha256']=='sha256:'+sums[name],name
        assert a['browser_download_url']==t['url']==endpoint+'download/'+tag+'/'+name,name
        print(key,a['size'],t['sha256'][:12])
current=json.loads(get(endpoint+'latest/download/stable.json'))
assert current==manifest
print('Published manifest and eight packages verified',tag)
