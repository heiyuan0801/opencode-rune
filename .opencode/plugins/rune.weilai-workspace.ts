// WeiLai bundled: weilai-workspace.ts
import { createHash, randomBytes } from "node:crypto"
import { lstatSync, readFileSync, realpathSync } from "node:fs"
import { homedir } from "node:os"
import { join, resolve } from "node:path"
import { fileURLToPath } from "node:url"
import { Plugin, Rpc } from "@opencode/plugin"
import { shape, type Category, type Memory, type Mode, type Profile, type Result } from "../lib/weilai/context.ts"

const string = { type: "string" } as const
const boolean = { type: "boolean" } as const
const number = { type: "number" } as const
const modes = ["auto", "light", "full"] as const
const categories = ["habit", "style", "architecture", "decision"] as const
const mode = { enum: modes } as const
const category = { enum: categories } as const
function object<const P, const K extends readonly (keyof P & string)[]>(properties: P, required: K) {
  return { type: "object", properties, required, additionalProperties: false } as const
}
const note = object({ id: string, category, text: string, pinned: boolean, updated: number }, ["id", "category", "text", "pinned", "updated"])
const stats = object({
  route: string, available: number, shown: number, before: number, after: number, memories: number,
  names: { type: "array", items: string },
}, ["route", "available", "shown", "before", "after", "names", "memories"])
const output = object({
  revision: string, mode, enabled: boolean, memories: { type: "array", items: note },
  error: string, stats, project: string,
}, ["revision", "mode", "enabled", "memories", "project"])
const workspaceRPC = Rpc.define({
  id: "rune.weilai-workspace",
  methods: {
    read: { input: object({ sessionID: string }, []), output },
    change: {
      input: object({
        action: { enum: ["mode", "enable", "save", "delete", "pin"] },
        revision: string, sessionID: string, mode, enabled: boolean, id: string, category, text: string,
      }, ["action", "revision"]),
      output,
    },
  },
  events: {},
})

function usesGlobalCopy() {
  const config = resolve(process.env.OPENCODE_CONFIG_DIR?.trim()
    || join(process.env.XDG_CONFIG_HOME?.trim() || join(homedir(), ".config"), "opencode"))
  const file = "weilai-workspace.ts"
  for (const suffix of ["", ".disabled"]) {
    const path = join(config, "plugins", file + suffix)
    try {
      const stat = lstatSync(path)
      if (!stat.isFile() || stat.size > 2 * 1024 * 1024) continue
      if (realpathSync(fileURLToPath(import.meta.url)) === realpathSync(path)) return false
      const source = readFileSync(path, "utf8").replaceAll("\r\n", "\n")
      if (source.startsWith("// WeiLai bundled: weilai-workspace.ts\n")
        && source.includes('Plugin.define({\n  id: "rune.weilai-workspace",')
        && source.includes("\n    await ctx.rpc.register(workspaceRPC,")) return true
      const receipt = file + "." + createHash("sha256").update(source).digest("hex")
      if (lstatSync(join(config, ".weilai-bundled", receipt), { throwIfNoEntry: false })?.isFile()) return true
    } catch { /* A standalone project copy may have no global counterpart. */ }
  }
  return false
}

const initial: Profile = { mode: "auto", enabled: true, memories: [], revision: "0" }
const id = () => randomBytes(12).toString("hex")
const valid = (item: Memory) => item && typeof item.id === "string" && /^[a-f0-9]{24}$/.test(item.id)
  && categories.includes(item.category) && typeof item.pinned === "boolean" && Number.isFinite(item.updated)
  && typeof item.text === "string" && item.text.length <= 600
function decode(value: unknown): Profile {
  if (value === undefined) return initial
  const data = value as Profile
  if (data && modes.includes(data.mode) && typeof data.enabled === "boolean" && typeof data.revision === "string"
    && Array.isArray(data.memories) && data.memories.length <= 32 && data.memories.every(valid)) return data
  throw new Error("项目记忆格式无效，已保留原记录")
}

type Change = {
  action: string; revision: string; mode?: Mode; enabled?: boolean; id?: string; category?: Category; text?: string
}
const sensitive = /(?:-----BEGIN [A-Z ]*PRIVATE KEY-----|(?:^|[^a-z])(?:sk-[a-z0-9_-]{14,}|gh[pousr]_[a-z0-9]{20,}|github_pat_\w+|AKIA[A-Z0-9]{16})|Bearer\s+[a-z0-9._~+/-]{8,}|(?:password|api[-_ ]?key|token|secret|密码|密钥|令牌)\s*["']?\s*[:=：]\s*\S+|:\/\/[^\s/]+:[^\s/]+@)/i
function update(profile: Profile, input: Change): Profile | string {
  if (profile.revision !== input.revision) return "项目设置已在其他窗口更新，请核对后重试"
  const next = { ...profile, revision: id() }
  if (input.action === "mode" && input.mode) return { ...next, mode: input.mode }
  if (input.action === "enable" && typeof input.enabled === "boolean") return { ...next, enabled: input.enabled }
  const existing = profile.memories.find(m => m.id === input.id)
  if (input.id && !existing) return "找不到该条记忆，请刷新"
  const rest = profile.memories.filter(m => m !== existing)
  if (existing && input.action === "delete") return { ...next, memories: rest }
  if (existing && input.action === "pin") {
    if (!existing.pinned && rest.filter(m => m.pinned).length >= 4) return "最多置顶 4 条记忆"
    return { ...next, memories: profile.memories.map(m => m === existing ? { ...m, pinned: !m.pinned } : m) }
  }
  if (input.action !== "save" || !input.category) return "请选择记忆类型"
  const text = input.text?.trim().replace(/\s+/g, " ")
  if (!text || text.length > 600 || Array.from(text).length > 300) return "每条记忆请填写 1 到 300 个字"
  if (sensitive.test(text)) return "内容可能包含凭据，请移除后再保存"
  if (rest.some(m => m.category === input.category && m.text === text)) return "已保存相同的项目记忆"
  if (rest.length >= 32) return "本项目已保存 32 条记忆，请先合并或删除旧记录"
  const value = { id: existing?.id ?? id(), category: input.category, text, pinned: existing?.pinned ?? false, updated: Date.now() }
  return { ...next, memories: [value, ...rest] }
}

// A single service may host several windows or subdirectories of a project.
// Serialize read–modify–write and check revisions to catch stale edits.
let writing = Promise.resolve()
function serialize<T>(operation: () => Promise<T>) {
  const result = writing.then(operation)
  writing = result.then(() => {}, () => {})
  return result
}

export default usesGlobalCopy() ? Plugin.define({
  id: "rune.weilai-workspace.project",
  async setup() {},
}) : Plugin.define({
  id: "rune.weilai-workspace",
  async setup(ctx) {
    // A clone may share the upstream project ID with another checkout.
    // Scope to the resolved checkout, or the opened directory outside a repo.
    const project = ctx.location.project.directory || ctx.location.directory
    const key = "profile/v1/" + createHash("sha256").update(project).digest("hex")
    const read = async () => decode(await ctx.storage.get(key))
    const latest = new Map<string, Result>()
    function view(profile: Profile, sessionID?: string, error?: string) {
      const stats = sessionID ? latest.get(sessionID) : undefined
      return { ...profile, project, ...(stats && { stats }), ...(error && { error }) }
    }
    await ctx.rpc.register(workspaceRPC, {
      read: async input => view(await read(), input.sessionID),
      change: async input => serialize(async () => {
        const current = await read()
        const next = update(current, input)
        if (typeof next === "string") return view(current, input.sessionID, next)
        await ctx.storage.set(key, next)
        return view(next, input.sessionID)
      }),
    })

    await ctx.session.hook("prompt", event => {
      // Distinguish user turns from tool notices without storing a second copy
      // of the text. Core strips this metadata before transmission.
      event.metadata = { ...event.metadata, weilaiPrompt: 1 }
    })
    await ctx.session.hook("context", async event => {
      try {
        const result = shape(event, await read().catch(() => initial), true)
        // Bounded per-location diagnostics: no prompt, note or skill contents.
        latest.delete(event.sessionID)
        latest.set(event.sessionID, result)
        if (latest.size > 24) latest.delete(latest.keys().next().value!)
      } catch { /* A new SDK shape must never prevent sending a message. */ }
    })
    for (const kind of ["generate", "compaction"] as const) {
      await ctx.session.hook(kind, async event => {
        try { shape(event, await read().catch(() => initial), false) } catch { /* keep the original context */ }
      })
    }

    try {
      const { setupSnapshots } = await import("../lib/weilai/snapshots.ts")
      await setupSnapshots(ctx)
    } catch {
      console.warn("WeiLai: 项目快照模块未加载，已保留技能筛选与项目记忆")
    }
  },
})
