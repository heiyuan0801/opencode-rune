// WeiLai bundled: weilai-plugins.ts
import { createHash, randomBytes } from "node:crypto"
import {
  closeSync, constants, fstatSync, linkSync, lstatSync, mkdirSync, openSync,
  readdirSync, readSync, realpathSync, renameSync, rmSync, statSync, unlinkSync, writeFileSync,
} from "node:fs"
import { fileURLToPath } from "node:url"
import { homedir } from "node:os"
import { basename, dirname, isAbsolute, join, resolve } from "node:path"
import { Plugin, Rpc } from "@opencode/plugin"

type Scope = "global" | "project"
type Template = "tool" | "hook" | "rpc"
const builtins = new Map([
  ["weilai-chat.ts", { id: "rune.provider.weilai-chat", rpc: "modelRPC", name: "WeiLai.Chat", description: "账号连接与模型发现", core: true }],
  ["custom-openai.ts", { id: "custom-openai", rpc: "customRPC", name: "自定义 OpenAI 兼容", description: "自定义地址、Key 与模型", core: true }],
  ["weilai-team.ts", { id: "rune.weilai-team", rpc: "teamRPC", name: "多 Worker 协作", description: "多 Worker 协作与回报", core: false }],
  ["weilai-workspace.ts", { id: "rune.weilai-workspace", rpc: "workspaceRPC", name: "项目助手", description: "技能筛选、项目记忆与快照", core: false }],
  ["weilai-plugins.ts", { id: "rune.weilai-plugins", rpc: "pluginRPC", name: "插件管理", description: "插件安装与启停管理", core: true }],
])

const previous: Record<string, string[]> = {
  "custom-openai.ts": [
    "fa5b2e81a3e8d71e20695ce87398cb1b255e98f3a7db06c1ebf936b92852f42d",
    "e6fa509aeb288deb97eb1bd696bdf8beefa82857c7196c165392dc48ff03903c"
  ],
  "weilai-chat.ts": [
    "3f9281f6da4974ac5867edd7b780aa09a8c6ddfb385dc7c0e707135ba4a9e9c1",
    "9db36ad316d34dddf370897e7a68b927ef20feec92527bafcf41b445b49319d0",
    "3ab63037886f3055044296c68706c0f60611432b60327b932e8e69c72e769906",
    "4edd17cc78539d2134affe7396a4411ad5b20be9004b921dee9ce171b3ad02a2"
  ],
  "weilai-plugins.ts": [
    "218956302856a08f9bb40a8e411bcbf82470ba6cf67ccdc75a7828f8a639ffe0",
    "1c54ae1da9a90c95db8a77e0c19c7aeb980d22cc615013fa5975027e6e24ad71",
    "00d2b7a85dafc1331d3c521b9aeb9af1d152f656453e67b59506fdf0ea08ed45",
    "26306af364c52783ca4a2498bf2aa44874c4b0eef3ba8944ca692ad5b7fdec13"
  ],
  "weilai-team.ts": [
    "108a0543fb5199bee60352ea30a591f1e47879a5f93f787f27f01db77d74b72f",
    "2034591983b03aae453f03f68bf42cb48e671e14bc30f3b3e66acbee2889fec5"
  ]
}

const string = { type: "string" } as const
const nullableString = { type: ["string", "null"] } as const
const boolean = { type: "boolean" } as const
const number = { type: "number" } as const
const scopeSchema = { enum: ["global", "project"] } as const
function object<const P, const K extends readonly (keyof P & string)[]>(properties: P, required: K) {
  return { type: "object", properties, required, additionalProperties: false } as const
}
const itemSchema = object({
  id: string, filename: string, name: string, description: string, scope: scopeSchema,
  builtin: boolean, core: boolean, enabled: boolean, path: string, sizeBytes: number, updatedAt: number,
}, ["id", "filename", "name", "description", "scope", "builtin", "core", "enabled", "path", "sizeBytes", "updatedAt"])
const plugins = { type: "array", items: itemSchema } as const
const mutation = { ok: boolean, restartRequired: boolean, error: string, plugins }
const pluginRPC = Rpc.define({
  id: "rune.weilai-plugins",
  methods: {
    listPlugins: {
      input: object({ directory: nullableString }, []),
      output: object({ plugins, globalDir: string, projectDir: nullableString }, ["plugins", "globalDir", "projectDir"]),
    },
    togglePlugin: {
      input: object({ id: string, enabled: boolean, directory: nullableString }, ["id", "enabled"]),
      output: object(mutation, ["ok", "restartRequired", "plugins"]),
    },
    installPlugin: {
      input: object({
        name: string, scope: scopeSchema, directory: nullableString, code: nullableString, sourcePath: nullableString,
        template: { enum: ["tool", "hook", "rpc", null] },
      }, ["name"]),
      output: object({ ...mutation, plugin: { anyOf: [itemSchema, { type: "null" }] } }, ["ok", "restartRequired", "plugin", "plugins"]),
    },
    deletePlugin: {
      input: object({ id: string, directory: nullableString }, ["id"]),
      output: object(mutation, ["ok", "restartRequired", "plugins"]),
    },
  },
  events: {},
})

function configDir() {
  const explicit = process.env.OPENCODE_CONFIG_DIR?.trim()
  const xdg = process.env.XDG_CONFIG_HOME?.trim()
  return resolve(explicit || (xdg ? join(xdg, "opencode") : join(homedir(), ".config", "opencode")))
}

function isMissing(error: unknown) {
  return (error as NodeJS.ErrnoException | undefined)?.code === "ENOENT"
}

function pluginFilename(name: string) {
  return /^[a-z0-9_][a-z0-9_.-]*\.(?:js|ts)$/i.test(name) && !name.includes("..") && !name.endsWith(".d.ts")
}

function bundledName(filename: string) {
  const name = filename.toLowerCase()
  if (name === "rune.weilai-workspace.ts") return "weilai-workspace.ts"
  return name === "rune.weilai-plugins.ts" ? "weilai-plugins.ts" : name
}

function sourceInfo(path: string, filename: string, scope: Scope) {
  const name = bundledName(filename)
  const builtin = builtins.get(name)
  if (!builtin || lstatSync(path).size > 2 * 1024 * 1024) return
  const source = readRegularFile(path, 2 * 1024 * 1024).replaceAll("\r\n", "\n")
  const digest = createHash("sha256").update(source).digest("hex")
  if (previous[name]?.includes(digest)) return builtin
  if (scope === "global") {
    // bundled.rs records the installed filename (including the manager alias), without .disabled.
    const receipts = join(configDir(), ".weilai-bundled")
    if (lstatSync(receipts, { throwIfNoEntry: false })?.isDirectory()
      && lstatSync(join(receipts, filename + "." + digest), { throwIfNoEntry: false })?.isFile()) return builtin
  }
  // Project sources and manually copied plugins have no install receipt. A user
  // can keep the banner while replacing the actual plugin and its RPC.
  if (source.startsWith("// WeiLai bundled: " + name + "\n")
    && source.includes('Plugin.define({\n  id: "' + builtin.id + '",')
    && source.includes("\n    await ctx.rpc.register(" + builtin.rpc + ",")) return builtin
}

// The server scans both {global,project}/plugins (packages/core/src/config/plugin/source.ts).
// Only the global copy owns this RPC when both managed entries exist. User files never count.
function globalManagerLoaded() {
  for (const name of ["weilai-plugins.ts", "rune.weilai-plugins.ts"]) {
    try {
      const global = join(configDir(), "plugins", name)
      if (exists(global) && sourceInfo(global, name, "global")) {
        return realpathSync(global) !== realpathSync(fileURLToPath(import.meta.url))
      }
    } catch { /* An unavailable user entry must not hide the other manager alias. */ }
  }
  return false
}

function installFilename(name: string) {
  const base = name.trim()
  if (!base) throw new Error("请输入插件文件名")
  const filename = /\.(?:ts|js)$/i.test(base)
    ? base.replace(/\.(?:ts|js)$/i, (extension) => extension.toLowerCase())
    : base + ".ts"
  if (!pluginFilename(filename) || /^(?:con|prn|aux|nul|com[1-9]|lpt[1-9])\./i.test(filename)) {
    throw new Error("插件文件名无效")
  }
  if (builtins.has(bundledName(filename))) throw new Error("该文件名由内置插件保留")
  return filename
}

function paths(directory?: string | null) {
  const config = configDir()
  const globalDir = join(config, "plugins")
  let projectRoot: string | null = null
  if (directory && isAbsolute(directory)) {
    try {
      const canonical = realpathSync(directory)
      if (statSync(canonical).isDirectory()) projectRoot = canonical
    } catch { /* Project directory is unavailable. */ }
  }
  const projectDir = projectRoot ? join(projectRoot, ".opencode", "plugins") : null
  let sameDirectory = projectDir === globalDir
  if (projectDir && !sameDirectory) {
    try { sameDirectory = realpathSync(projectDir) === realpathSync(globalDir) } catch { /* May not exist yet. */ }
  }
  return { config, globalDir, projectDir: sameDirectory ? null : projectDir }
}

function checkedDirectory(dirs: ReturnType<typeof paths>, scope: Scope, create = false) {
  let root = dirs.config
  let components = ["plugins"]
  if (scope === "project") {
    if (!dirs.projectDir) return null
    root = dirname(dirname(dirs.projectDir))
    components = [".opencode", "plugins"]
  } else if (create) {
    mkdirSync(root, { recursive: true })
  }

  let path = realpathSync(root)
  for (const component of components) {
    path = join(path, component)
    if (create) {
      try { mkdirSync(path) } catch (error) {
        if ((error as NodeJS.ErrnoException).code !== "EEXIST") throw error
      }
    }
    const stat = lstatSync(path)
    if (!stat.isDirectory() || stat.isSymbolicLink()) throw new Error("插件目录必须是实际目录，不能是符号链接")
  }
  return path
}

function readRegularFile(path: string, maxBytes: number, allowPrefix = false) {
  if (!lstatSync(path).isFile()) throw new Error("插件来源必须是普通文件")
  const fd = openSync(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK)
  try {
    const stat = fstatSync(fd)
    if (!stat.isFile()) throw new Error("插件来源必须是普通文件")
    if (!allowPrefix && stat.size > maxBytes) throw new Error("插件文件超过 2 MiB")
    const bytes = Buffer.alloc(Math.min(stat.size, maxBytes))
    let offset = 0
    while (offset < bytes.length) {
      const count = readSync(fd, bytes, offset, bytes.length - offset, null)
      if (!count) break
      offset += count
    }
    return bytes.toString("utf8", 0, offset)
  } finally {
    closeSync(fd)
  }
}

function scan(directory?: string | null) {
  const dirs = paths(directory)
  const items = []
  for (const scope of ["global", "project"] as const) {
    let dir: string | null
    let names: string[]
    try {
      dir = checkedDirectory(dirs, scope)
      if (!dir) continue
      names = readdirSync(dir)
    } catch {
      continue
    }
    for (const entry of names) {
      const enabled = !entry.endsWith(".disabled")
      const filename = enabled ? entry : entry.slice(0, -".disabled".length)
      if (!pluginFilename(filename)) continue
      const path = join(dir, entry)
      try {
        const stat = lstatSync(path)
        if (!stat.isFile()) continue
        const builtin = sourceInfo(path, filename, scope)
        const header = readRegularFile(path, 4096, true)
        const name = /(?:^\s*\/\/\s*Name:|@name\s+)([^\r\n*]+)/im.exec(header)?.[1]?.trim()
        const description = /(?:^\s*\/\/\s*Description:|@description\s+)([^\r\n*]+)/im.exec(header)?.[1]?.trim()
        items.push({
          id: scope + ":" + filename, filename, scope, enabled, path,
          builtin: builtin !== undefined, core: builtin?.core ?? false,
          name: name || builtin?.name || filename.replace(/\.(?:js|ts)$/i, ""),
          description: !builtin && builtins.has(bundledName(filename))
            ? ["与内置插件同名，已保留用户文件", description].filter(Boolean).join(" · ")
            : description || builtin?.description || "",
          sizeBytes: stat.size, updatedAt: stat.mtimeMs,
        })
      } catch { /* A file may disappear or become unavailable while scanning. */ }
    }
  }
  items.sort((a, b) => Number(b.builtin) - Number(a.builtin) || a.name.localeCompare(b.name) || a.id.localeCompare(b.id))
  return { plugins: items, globalDir: dirs.globalDir, projectDir: dirs.projectDir }
}

function exists(path: string) {
  try { lstatSync(path); return true } catch (error) {
    if (isMissing(error)) return false
    throw error
  }
}

function selectPlugin(id: string, directory?: string | null) {
  const match = /^(global|project):([^:]+)$/.exec(id)
  if (!match || !pluginFilename(match[2])) throw new Error("插件 ID 无效")
  const matches = scan(directory).plugins.filter((plugin) => plugin.id === id)
  if (matches.length !== 1) throw new Error(matches.length ? "启用与停用文件同时存在，请先处理重名文件" : "找不到插件")
  return matches[0]
}

function writePlugin(path: string, code: string) {
  const temp = path + ".tmp." + process.pid + "." + randomBytes(6).toString("hex")
  try {
    writeFileSync(temp, code, { encoding: "utf8", flag: "wx", mode: 0o600 })
    // Create the final entry atomically and refuse to overwrite an existing plugin.
    linkSync(temp, path)
  } finally {
    rmSync(temp, { force: true })
  }
}

function templateCode(filename: string, template: Template) {
  const stem = basename(filename).replace(/\.(?:ts|js)$/i, "")
  const pluginId = JSON.stringify("weilai.local." + stem)
  const toolName = JSON.stringify(stem.replace(/[^a-z0-9_]/gi, "_"))
  const localRPC = JSON.stringify("weilai.local." + stem)
  const header = "// Name: " + stem + "\n"
  if (template === "hook") return header + `// Description: 在会话收到消息时记录会话 ID。
import { Plugin } from "@opencode/plugin"

export default Plugin.define({
  id: ${pluginId},
  async setup(ctx) {
    // 钩子接收本次输入事件，可在此实现会话级功能。
    await ctx.session.hook("prompt", ({ sessionID }) => {
      console.info("收到新消息", sessionID)
    })
  },
})
`
  if (template === "rpc") return header + `// Description: 提供一个返回问候语的 RPC。
import { Plugin, Rpc } from "@opencode/plugin"

const api = Rpc.define({
  id: ${localRPC},
  methods: {
    hello: {
      input: { type: "object", additionalProperties: false },
      output: {
        type: "object",
        properties: { greeting: { type: "string" } },
        required: ["greeting"],
        additionalProperties: false,
      },
    },
  },
  events: {},
})

export default Plugin.define({
  id: ${pluginId},
  async setup(ctx) {
    // 桌面端可按此命名空间调用 hello。
    await ctx.rpc.register(api, { hello: async () => ({ greeting: "你好，WeiLai！" }) })
  },
})
`
  return header + `// Description: 给代理添加一个返回问候语的工具。
import { Plugin } from "@opencode/plugin"
import { Schema } from "effect"

export default Plugin.define({
  id: ${pluginId},
  async setup(ctx) {
    // 声明工具参数并返回可供模型读取的正文。
    await ctx.tool.transform((editor) => {
      editor.add({
        name: ${toolName},
        description: "向指定用户问好",
        input: Schema.Struct({ name: Schema.String }),
        execute: async ({ name }) => ({ content: "你好，" + name + "！" }),
      })
    })
  },
})
`
}

function errorMessage(error: unknown) {
  return error instanceof Error ? error.message : "插件操作失败"
}

export default globalManagerLoaded() ? Plugin.define({
  id: "rune.weilai-plugins.project",
  async setup() {},
}) : Plugin.define({
  id: "rune.weilai-plugins",
  async setup(ctx) {
    const mutate = (directory: string | null | undefined, operation: () => boolean) => {
      try {
        const restartRequired = operation()
        return { ok: true, restartRequired, plugins: scan(directory).plugins }
      } catch (error) {
        return { ok: false, restartRequired: false, error: errorMessage(error), plugins: scan(directory).plugins }
      }
    }

    await ctx.rpc.register(pluginRPC, {
      listPlugins: async (raw) => scan((raw as { directory?: string | null }).directory),
      togglePlugin: async (raw) => {
        const { id, enabled, directory } = raw as { id: string; enabled: boolean; directory?: string | null }
        return mutate(directory, () => {
          const item = selectPlugin(id, directory)
          if (!enabled && item.core) {
            throw new Error(bundledName(item.filename) === "weilai-plugins.ts" ? "核心插件管理器不可禁用" : "核心插件不可禁用")
          }
          if (item.enabled === enabled) return false
          const target = join(dirname(item.path), item.filename + (enabled ? "" : ".disabled"))
          if (exists(target)) throw new Error("目标文件已存在")
          renameSync(item.path, target)
          return true
        })
      },
      installPlugin: async (raw) => {
        const { name, scope, directory, code, sourcePath, template } = raw as {
          name: string; scope?: Scope; directory?: string | null; code?: string | null
          sourcePath?: string | null; template?: Template | null
        }
        let id: string | undefined
        const result = mutate(directory, () => {
          const filename = installFilename(name)
          const dirs = paths(directory)
          const targetScope = scope === "project" && dirs.projectDir ? "project" : "global"
          const dir = checkedDirectory(dirs, targetScope, true)
          if (!dir) throw new Error("插件目录不可用")
          const target = join(dir, filename)
          if (exists(target) || exists(target + ".disabled")) throw new Error("同名插件已存在")
          let source = code?.trim() ? code : undefined
          if (source === undefined && sourcePath?.trim()) {
            if (!/\.(?:ts|js)$/i.test(sourcePath)) throw new Error("插件来源必须是 .ts 或 .js 文件")
            source = readRegularFile(resolve(sourcePath), 2 * 1024 * 1024)
          }
          writePlugin(target, source ?? templateCode(filename, template ?? "tool"))
          id = targetScope + ":" + filename
          return true
        })
        return { ...result, plugin: result.plugins.find((item) => item.id === id) ?? null }
      },
      deletePlugin: async (raw) => {
        const { id, directory } = raw as { id: string; directory?: string | null }
        return mutate(directory, () => {
          const item = selectPlugin(id, directory)
          if (item.builtin) throw new Error("内置插件不可删除")
          unlinkSync(item.path)
          return true
        })
      },
    })
  },
})
