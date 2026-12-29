//! Install bundled server extensions using the resolved service environment, after the
//! login-shell probe (packages/desktop/src/main/service/shell-env.ts).
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher, RandomState};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use rune_sha::{Sha256, hex_lower};

const WEILAI_PLUGIN: &str = include_str!("../../../../../../.opencode/plugins/weilai-chat.ts");
const CUSTOM_OPENAI_PLUGIN: &str = include_str!("../../../../../../.opencode/plugins/custom-openai.ts");
const WEILAI_CATALOG: &str = include_str!("../../../../../../.opencode/lib/weilai-catalog.ts");
const WEILAI_TEAM_PLUGIN: &str = include_str!("../../../../../../.opencode/plugins/weilai-team.ts");
const WEILAI_WORKSPACE: &str = include_str!("../../../../../../.opencode/plugins/rune.weilai-workspace.ts");
const WEILAI_CONTEXT: &str = include_str!("../../../../../../.opencode/lib/weilai/context.ts");
const WEILAI_SNAPSHOTS: &str = include_str!("../../../../../../.opencode/lib/weilai/snapshots.ts");
const WEILAI_PLUGINS_MANAGER: &str = include_str!("../../../../../../.opencode/plugins/rune.weilai-plugins.ts");
const ORCHESTRATE_SKILL: &str = include_str!("../../../../../../.opencode/skills/orchestrate/SKILL.md");
const ORCHESTRATE_BRIEFS: &str = include_str!("../../../../../../.opencode/skills/orchestrate/references/dispatch-briefs.md");

// Before managed installations had a recorded digest, only replace exact shipped bytes.
// A filename, including either manager alias, never establishes ownership on its own.
fn legacy(name: &str, digest: &str) -> bool {
    let versions: &[&str] = match name {
        "custom-openai.ts" => &[
            "fa5b2e81a3e8d71e20695ce87398cb1b255e98f3a7db06c1ebf936b92852f42d",
            "e6fa509aeb288deb97eb1bd696bdf8beefa82857c7196c165392dc48ff03903c",
        ],
        "weilai-chat.ts" => &[
            // The initial Codex catalog hotfix (584fe41d7) predates its bundled receipt.
            "c8e442e5692a3b4189defe646b9365815f35d9b420828aaa09c01d55e5463f62",
            "3f9281f6da4974ac5867edd7b780aa09a8c6ddfb385dc7c0e707135ba4a9e9c1",
            "9db36ad316d34dddf370897e7a68b927ef20feec92527bafcf41b445b49319d0",
            "3ab63037886f3055044296c68706c0f60611432b60327b932e8e69c72e769906",
            "4edd17cc78539d2134affe7396a4411ad5b20be9004b921dee9ce171b3ad02a2",
        ],
        "weilai-plugins.ts" | "rune.weilai-plugins.ts" => &[
            "218956302856a08f9bb40a8e411bcbf82470ba6cf67ccdc75a7828f8a639ffe0",
            "1c54ae1da9a90c95db8a77e0c19c7aeb980d22cc615013fa5975027e6e24ad71",
            "00d2b7a85dafc1331d3c521b9aeb9af1d152f656453e67b59506fdf0ea08ed45",
            "26306af364c52783ca4a2498bf2aa44874c4b0eef3ba8944ca692ad5b7fdec13",
        ],
        "weilai-team.ts" => &[
            "108a0543fb5199bee60352ea30a591f1e47879a5f93f787f27f01db77d74b72f",
            "2034591983b03aae453f03f68bf42cb48e671e14bc30f3b3e66acbee2889fec5",
        ],
        "SKILL.md" => &["4fb9eb1978137b392e41294d6fda0772b49c9545574de0a0f0a80a5d10584ebf"],
        "dispatch-briefs.md" => &["a7adc1cb0fa91ffd36d925d2946c7ccb9a6ba25ec137c7e8cc6118a214c54924"],
        _ => &[],
    };
    versions.contains(&digest)
}

fn shipped(name: &str, bytes: &[u8]) -> bool {
    if legacy(name, &hex_lower(&Sha256::digest(bytes))) {
        return true;
    }
    // Windows source checkouts may use CRLF. Only accept a known release digest
    // after normalizing line endings, leaving all user edits unowned.
    std::str::from_utf8(bytes).is_ok_and(|source| {
        source.contains("\r\n") && legacy(name, &hex_lower(&Sha256::digest(source.replace("\r\n", "\n").as_bytes())))
    })
}

fn directory(parent: &Path, part: &str) -> io::Result<PathBuf> {
    let path = parent.join(part);
    match fs::create_dir(&path) {
        Err(err) if err.kind() != io::ErrorKind::AlreadyExists => return Err(err),
        _ => {}
    }
    if !fs::symlink_metadata(&path)?.is_dir() {
        return Err(io::Error::other("expected a real directory"));
    }
    Ok(path)
}

fn regular(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(true),
        Ok(_) => Err(io::Error::other("refusing to replace a link or special file")),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

fn write(path: &Path, content: &str, previous: Option<&[u8]>) -> io::Result<()> {
    let tmp = path.with_extension(format!("{}.{}.tmp", std::process::id(), RandomState::new().hash_one(path)));
    let mut file = File::create_new(&tmp)?;
    let result = (|| {
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        drop(file);
        if let Some(old) = previous {
            if !regular(path)? || fs::read(path)? != old {
                return Err(io::Error::other("changed during update"));
            }
            fs::rename(&tmp, path)
        } else {
            // Create without overwriting a user file installed while the app was starting.
            fs::hard_link(&tmp, path)
        }
    })();
    if previous.is_none() || result.is_err() {
        drop(fs::remove_file(&tmp));
    }
    result
}

fn install(dir: &Path, receipts: &Path, name: &str, content: &str) -> io::Result<()> {
    let active = dir.join(name);
    let disabled = dir.join(format!("{name}.disabled"));
    let enabled = regular(&active)?;
    let path = if regular(&disabled)? {
        if enabled {
            return Err(io::Error::other("both enabled and disabled copies exist"));
        }
        disabled
    } else {
        active
    };
    let receipt = |bytes: &[u8]| receipts.join(format!("{name}.{}", hex_lower(&Sha256::digest(bytes))));
    let previous = if regular(&path)? {
        let bytes = fs::read(&path)?;
        if bytes == content.as_bytes() {
            None
        } else if shipped(name, &bytes) || regular(&receipt(&bytes))? {
            Some(bytes)
        } else {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "同名文件来自用户或已修改，已保留原文件"));
        }
    } else {
        None
    };
    // The receipt follows the content, so toggling .disabled or a crash cannot lose ownership.
    let record = receipt(content.as_bytes());
    if !regular(&record)? {
        File::create_new(&record)?;
    }
    if previous.is_some() || !regular(&path)? {
        write(&path, content, previous.as_deref())?;
    }
    Ok(())
}

fn install_all(root: &Path) -> io::Result<()> {
    fs::create_dir_all(root)?;
    let receipts = directory(root, ".weilai-bundled")?;
    let lock_path = receipts.join("sync.lock");
    regular(&lock_path)?;
    let lock = OpenOptions::new().create(true).truncate(false).read(true).write(true).open(lock_path)?;
    lock.lock()?;
    let plugins = directory(root, "plugins")?;
    let sync = |dir: &Path, name: &str, content: &str| {
        if let Err(err) = install(dir, &receipts, name, content) {
            eprintln!("WeiLai: {name}: {err}");
        }
    };
    // Keep the shared module out of plugin discovery. Do not activate a new entry
    // against an unrelated or disabled file in the user's configuration.
    let catalog = directory(root, "lib").and_then(|dir| {
        let name = "weilai-catalog.ts";
        install(&dir, &receipts, name, WEILAI_CATALOG)?;
        regular(&dir.join(name))
    });
    match catalog {
        Ok(true) => {
            sync(&plugins, "weilai-chat.ts", WEILAI_PLUGIN);
            sync(&plugins, "custom-openai.ts", CUSTOM_OPENAI_PLUGIN);
        }
        Ok(false) => eprintln!("WeiLai: 已停用模型目录模块，保留原有供应商插件"),
        Err(err) => eprintln!("WeiLai: 无法同步模型目录模块，保留原有供应商插件: {err}"),
    }
    sync(&plugins, "weilai-team.ts", WEILAI_TEAM_PLUGIN);
    let workspace = directory(root, "lib").and_then(|dir| {
        let dir = directory(&dir, "weilai")?;
        for (name, content) in [("context.ts", WEILAI_CONTEXT), ("snapshots.ts", WEILAI_SNAPSHOTS)] {
            install(&dir, &receipts, name, content)?;
            if !regular(&dir.join(name))? { return Ok(false); }
        }
        Ok(true)
    });
    match workspace {
        Ok(true) => sync(&plugins, "weilai-workspace.ts", WEILAI_WORKSPACE),
        Ok(false) => eprintln!("WeiLai: 已停用项目助手模块，保留原有项目助手"),
        Err(err) => eprintln!("WeiLai: 无法同步项目助手模块，保留原有项目助手: {err}"),
    }
    // Prefer the original global entry. If a user's plugin owns that name, install
    // the manager under the project alias and keep using it on subsequent upgrades.
    let primary = "weilai-plugins.ts";
    let alias = "rune.weilai-plugins.ts";
    let present = |name: &str| plugins.join(name).exists() || plugins.join(format!("{name}.disabled")).exists();
    let (first, second) = if !present(primary) && present(alias) { (alias, primary) } else { (primary, alias) };
    if let Err(err) = install(&plugins, &receipts, first, WEILAI_PLUGINS_MANAGER) {
        eprintln!("WeiLai: {first}: {err}");
        if err.kind() == io::ErrorKind::AlreadyExists {
            sync(&plugins, second, WEILAI_PLUGINS_MANAGER);
        }
    }
    let skill = directory(&directory(root, "skills")?, "orchestrate")?;
    sync(&skill, "SKILL.md", ORCHESTRATE_SKILL);
    sync(&directory(&skill, "references")?, "dispatch-briefs.md", ORCHESTRATE_BRIEFS);
    Ok(())
}

pub(super) fn sync(env: &BTreeMap<String, String>) {
    if let Some(dir) = super::shell_env::config_dir(env)
        && let Err(err) = install_all(&dir)
    {
        eprintln!("WeiLai: 无法同步内置插件: {err}");
    }
}
