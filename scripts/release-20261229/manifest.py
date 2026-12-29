import json
import os
import re
import time
from pathlib import Path

tag = os.environ["TAG"]
version = os.environ["VERSION"]
repo = os.environ["REPO"]
release = json.loads(Path("release.json").read_text())
if release["tagName"] != tag:
    raise SystemExit(f"Wrong release returned for {tag}")

prior_file = Path("previous-stable.json")
prior = json.loads(prior_file.read_text()) if prior_file.exists() else {}
old_release = prior.get("release", {})
old_targets = old_release.get("targets", {}) if old_release.get("version") == version else {}
local = dict(line.split(maxsplit=1)[::-1] for line in Path("SHA256SUMS.txt").read_text().splitlines())
rest_assets = {asset["name"]: asset for page in json.loads(Path("assets.json").read_text()) for asset in page}
listed = {asset["name"] for asset in release["assets"]}
suffixes = {
    "macos-arm64-dmg": "macos-arm64.dmg",
    "macos-arm64": "macos-arm64.app.zip",
    "macos-x64-dmg": "macos-x64.dmg",
    "macos-x64": "macos-x64.app.zip",
    "windows-x64-setup": "windows-x64-setup.exe",
    "windows-x64": "windows-x64.zip",
    "windows-arm64-setup": "windows-arm64-setup.exe",
    "windows-arm64": "windows-arm64.zip",
}

def valid_sha(value):
    return isinstance(value, str) and re.fullmatch(r"[0-9a-fA-F]{64}", value) is not None

targets = {}
for target, suffix in suffixes.items():
    filename = f"WeiLai-{tag}-{suffix}"
    if filename not in listed:
        if filename in local:
            raise SystemExit(f"Uploaded asset is missing from GitHub: {filename}")
        continue
    asset = rest_assets.get(filename, {})
    expected_url = f"https://github.com/{repo}/releases/download/{tag}/{filename}"
    url = asset.get("browser_download_url")
    size = asset.get("size")
    if url != expected_url or type(size) is not int or size <= 0 or asset.get("state") != "uploaded":
        raise SystemExit(f"Invalid metadata for {filename}")
    digest = asset.get("digest") or ""
    remote_sha = digest.removeprefix("sha256:") if digest.startswith("sha256:") else ""
    local_sha = local.get(filename)
    previous = old_targets.get(target, {})
    if local_sha:
        if Path(filename).stat().st_size != size or (valid_sha(remote_sha) and local_sha != remote_sha.lower()):
            raise SystemExit(f"Uploaded bytes do not match the local asset: {filename}")
        sha = local_sha
    elif valid_sha(remote_sha):
        sha = remote_sha
    elif previous.get("url") == url and previous.get("size") == size:
        sha = previous.get("sha256")
    else:
        sha = None
    if not valid_sha(sha):
        raise SystemExit(f"No valid SHA-256 for {filename}")
    targets[target] = {"url": url, "size": size, "sha256": sha.lower()}

if not targets:
    raise SystemExit("No WeiLai installer targets found on this release")
manifest = {
    "schema": 1,
    "app": "weilai",
    "artifact": "desktop",
    "channel": "stable",
    "sequence": max(int(time.time()), int(prior.get("sequence", 0)) + 1),
    "release": {
        "version": version,
        "notes_url": release["url"],
        "rollout_percent": 100,
        "required": False,
        "targets": targets,
    },
}
changelog = {
    "releases": [{
        "tag": version,
        "publishedAt": release["publishedAt"],
        "highlights": [{
            "source": "desktop",
            "items": [{
                "title": f"WeiLai {version}",
                "description": (release.get("body") or "").strip() or f"WeiLai {version} is now available.",
            }],
        }],
    }],
}
for filename, value in [("stable.json", manifest), ("changelog.json", changelog)]:
    Path(filename).write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
