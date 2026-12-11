import { randomBytes } from "node:crypto"
import {
  closeSync, constants, fstatSync, linkSync, lstatSync, mkdirSync, openSync,
  readdirSync, readSync, realpathSync, renameSync, rmSync, statSync, unlinkSync, writeFileSync,
} from "node:fs"
import { homedir } from "node:os"
import { basename, dirname, isAbsolute, join, resolve } from "node:path"
import { Plugin, Rpc } from "@opencode/plugin"

type Scope = "global" | "project"
type Template = "tool" | "hook" | "rpc"
const builtins = new Map([
  ["weilai-chat.ts", { name: "WeiLai.Chat", description: "账号连接与模型发现", core: true }],
  ["custom-openai.ts", { name: "自定义 OpenAI 兼容", description: "自定义地址、Key 与模型", core: true }],
  ["weilai-team.ts", { name: "多 Worker 协作", description: "多 Worker 协作与回报", core: false }],
  ["weilai-plugins.ts", { name: "插件管理", description: "插件安装与启停管理", core: true }],
])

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

function installFilename(name: string) {
  const base = name.trim()
  if (!base) throw new Error("请输入插件文件名")
  const filename = /\.(?:ts|js)$/i.test(base)
    ? base.replace(/\.(?:ts|js)$/i, (extension) => extension.toLowerCase())
    : base + ".ts"
  if (!pluginFilename(filename) || /^(?:con|prn|aux|nul|com[1-9]|lpt[1-9])\./i.test(filename)) {
    throw new Error("插件文件名无效")
  }
  if (builtins.has(filename.toLowerCase())) throw new Error("该文件名由内置插件保留")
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
        const builtin = builtins.get(filename.toLowerCase())
        const header = readRegularFile(path, 4096, true)
        const name = /(?:^\s*\/\/\s*Name:|@name\s+)([^\r\n*]+)/im.exec(header)?.[1]?.trim()
        const description = /(?:^\s*\/\/\s*Description:|@description\s+)([^\r\n*]+)/im.exec(header)?.[1]?.trim()
        items.push({
          id: scope + ":" + filename, filename, scope, enabled, path,
          builtin: builtin !== undefined, core: builtin?.core ?? false,
          name: name || builtin?.name || filename.replace(/\.(?:js|ts)$/i, ""),
          description: description || builtin?.description || "",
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

export default Plugin.define({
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
            throw new Error(item.filename.toLowerCase() === "weilai-plugins.ts" ? "核心插件管理器不可禁用" : "核心插件不可禁用")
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
