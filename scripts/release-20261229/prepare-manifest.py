import json, datetime, os, pathlib, subprocess
from pathlib import Path
repo='heiyuan0801/opencode-rune'
tag='v2026.12.29'
expected_sha='8ea3bd6c1c4879ed2398b4c339284e005ae16214'
url='https://github.com/'+repo+'/releases'
draft=json.loads(Path('evidence/draft.json').read_text())
assets=json.loads(Path('evidence/draft-assets.json').read_text())
assert draft['id']==502636004 and draft['tag_name']==tag and draft['draft'] and not draft['prerelease'] and draft['target_commitish']==expected_sha
assert all('/releases/download/untagged-' in x['browser_download_url'] or '/releases/download/'+tag+'/' in x['browser_download_url'] for x in assets)
packages=[x for x in assets if x['name'].startswith('WeiLai-')]
assert len(packages)==8
assert {x['name'] for x in packages}=={p.name for p in Path('out').glob('WeiLai-*')}
for p in packages:
 assert p['name'].startswith('WeiLai-'+tag+'-')
 assert p['browser_download_url'].startswith(url+'/download/') and p['browser_download_url'].endswith('/'+p['name'])
 p['browser_download_url']=url+'/download/'+tag+'/'+p['name']
data={'tagName':tag,'assets':packages,'url':url+'/tag/'+tag,'body':draft['body'],'publishedAt':datetime.datetime.now(datetime.timezone.utc).strftime('%Y-%m-%dT%H:%M:%SZ')}
Path('out/assets.json').write_text(json.dumps([packages]))
Path('out/release.json').write_text(json.dumps(data))
assert not Path('out/previous-stable.json').exists()
subprocess.run(['python3','../manifest.py'],cwd='out',check=True,env={**os.environ,'REPO':repo,'TAG':tag,'VERSION':tag[1:]})
manifest=json.loads(Path('out/stable.json').read_text())
assert manifest['app']=='weilai' and manifest['artifact']=='desktop' and manifest['channel']=='stable'
r=manifest['release']
assert r['version']==tag[1:] and r['notes_url']==data['url'] and len(r['targets'])==8
assert json.loads(Path('out/changelog.json').read_text())['releases'][0]['tag']==tag[1:]
for item in ('assets.json','release.json'): Path('out',item).replace(Path('evidence',item))
print('Verified all 8 manifest entries',r['version'],r['notes_url'])
