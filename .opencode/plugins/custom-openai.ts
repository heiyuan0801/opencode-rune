// WeiLai bundled: custom-openai.ts
import { createHash, createHmac, randomBytes } from "node:crypto"
import { closeSync, lstatSync, mkdirSync, openSync, readFileSync, realpathSync, renameSync, rmSync, statSync, unwatchFile, watchFile, writeFileSync } from "node:fs"
import { fileURLToPath } from "node:url"
import { homedir } from "node:os"
import { dirname, join } from "node:path"
import { Integration, Model, Plugin, Provider, Rpc } from "@opencode/plugin"

const integrationID = Integration.ID.make("custom-openai")
const INTEGRATION_NAME = "自定义 OpenAI 兼容"
const PREFIX = "custom-openai-"

type Protocol = "compatible" | "openai-images" | "gemini"
const protocolSchema = { enum: ["compatible", "openai-images", "gemini"] } as const
const imageModelID = /(?:^|[-_/. :])(?:image|dall-e|banana|grok-imagine|flux|sdxl|seedream|recraft|ideogram|jimeng)(?=$|[-_/. :0-9])|生图|画图|绘图/i
const geminiID = /^[a-zA-Z0-9][a-zA-Z0-9._-]{0,159}$/

type StoredProvider = {
  protocol: Protocol
  id: string
  revision: string
  name: string
  baseURL: string
  apiKey: string
  models: string[]
}

type Discovery = {
  providerName?: string
  state: "ready" | "empty" | "unsupported" | "unauthorized" | "timeout" | "offline" | "invalid" | "changed"
  models: readonly Model.Info[]
  remote: readonly string[]
  manual: readonly string[]
  stale: readonly string[]
  warning?: string
  error?: string
}
type ProviderRuntime = Discovery & { entry: StoredProvider }

type RemoteModel = {
  id?: string
  name?: string
  supportedGenerationMethods?: string[]
  supported_generation_methods?: string[]
  context_length?: number
  max_output_tokens?: number
}

const providerItemSchema = {
  type: "object",
  properties: {
    id: { type: "string" },
    name: { type: "string" },
    baseURL: { type: "string" },
    protocol: protocolSchema,
    imageModels: { type: "array", items: { type: "string" } },
    hasKey: { type: "boolean" },
    maskedKey: { type: "string" },
    revision: { type: "string" },
    discovery: { type: "string" },
    remoteModels: { type: "array", items: { type: "string" } },
    unverifiedModels: { type: "array", items: { type: "string" } },
    staleModels: { type: "array", items: { type: "string" } },
    warning: { type: ["string", "null"] },
    manualModels: { type: "array", items: { type: "string" } },
    modelCount: { type: "number" },
    error: { type: ["string", "null"] },
  },
  required: ["id", "name", "baseURL", "hasKey", "maskedKey", "manualModels", "modelCount", "error"],
  additionalProperties: false,
} as const

const listOutputSchema = {
  type: "object",
  properties: {
    providers: { type: "array", items: providerItemSchema },
  },
  required: ["providers"],
  additionalProperties: false,
} as const

const mutationOutputSchema = {
  type: "object",
  properties: {
    ok: { type: "boolean" },
    providers: { type: "array", items: providerItemSchema },
    modelCount: { type: "number" },
    warning: { type: ["string", "null"] },
    error: { type: ["string", "null"] },
  },
  required: ["ok", "providers", "modelCount", "warning", "error"],
  additionalProperties: false,
} as const

const customRPC = Rpc.define({
  id: "rune.custom-openai",
  methods: {
    list: {
      input: { type: "object", properties: {}, additionalProperties: false },
      output: listOutputSchema,
    },
    save: {
      input: {
        type: "object",
        properties: {
          id: { type: ["string", "null"] },
          name: { type: "string" },
          baseURL: { type: "string" },
          apiKey: { type: ["string", "null"] },
          protocol: protocolSchema,
          revision: { type: ["string", "null"] },
          models: { type: ["array", "null"], items: { type: "string" } },
        },
        required: ["name", "baseURL"],
        additionalProperties: false,
      },
      output: mutationOutputSchema,
    },
    remove: {
      input: {
        type: "object",
        properties: { id: { type: "string" }, revision: { type: "string" } },
        required: ["id"],
        additionalProperties: false,
      },
      output: mutationOutputSchema,
    },
    refresh: {
      input: {
        type: "object",
        properties: { id: { type: ["string", "null"] } },
        additionalProperties: false,
      },
      output: mutationOutputSchema,
    },
  },
  events: {},
})

function configDir(): string {
  return process.env.OPENCODE_CONFIG_DIR?.trim()
    || (process.env.XDG_CONFIG_HOME?.trim() ? join(process.env.XDG_CONFIG_HOME.trim(), "opencode") : join(homedir(), ".config", "opencode"))
}

function storeFilePath(): string {
  return join(configDir(), "weilai-custom-providers.json")
}

function limitsFilePath(): string {
  return join(configDir(), "weilai-context-limits.json")
}

function loadCustomLimits(): Record<string, number> {
  try {
    const raw = JSON.parse(readFileSync(limitsFilePath(), "utf8")) as Record<string, unknown>
    const out: Record<string, number> = {}
    if (raw && typeof raw === "object") {
      for (const [k, v] of Object.entries(raw)) {
        if (typeof v === "number" && Number.isSafeInteger(v) && v >= 1024) out[k] = v
      }
    }
    return out
  } catch {
    return {}
  }
}

function customLimitFor(overrides: Record<string, number>, pid: string, modelID: string): number | undefined {
  return overrides[pid + ":" + modelID] ?? overrides[modelID]
}

function normalizeBaseURL(raw: string, legacy = false, protocol: Protocol = "compatible"): { ok: true; url: string } | { ok: false; error: string } {
  const trimmed = raw.trim().replace(/\/+$/, "")
  if (!trimmed) return { ok: false, error: "请输入接口地址（Base URL）" }
  let parsed: URL
  try {
    parsed = new URL(trimmed)
  } catch {
    return { ok: false, error: "接口地址格式无效，请输入完整的 http:// 或 https:// 地址" }
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    return { ok: false, error: "仅支持 http:// 或 https:// 接口地址" }
  }
  if (!legacy && (parsed.username || parsed.password || trimmed.includes("?") || trimmed.includes("#"))) {
    return { ok: false, error: "Base URL 不可包含用户名、密码、查询参数或片段，请仅填写接口根地址" }
  }
  let pathname = parsed.pathname.replace(/\/+$/, "")
  if (protocol === "openai-images") pathname = pathname.replace(/\/images\/(?:generations|edits)$/i, "")
  if (protocol === "gemini") pathname = pathname.replace(/\/models(?:\/[^/]+:generateContent)?$/i, "")
  if (!legacy && /\/(?:chat\/completions|responses|models)$/i.test(pathname)) {
    return { ok: false, error: "请填写接口根地址（例如 /v1），无需附加 /chat/completions、/responses 或 /models" }
  }
  const normalized = parsed.origin + (pathname || (protocol === "gemini" ? "/v1beta" : "/v1"))
  return { ok: true, url: normalized }
}

function slugify(text: string): string {
  const slug = text
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 24)
  return slug || "provider"
}

// Recreating the same display name must never re-authorize an old draft or queue.
function makeProviderId(name: string): string {
  return PREFIX + slugify(name) + "-" + randomBytes(8).toString("hex")
}

// Expose only an opaque version. A manual change to the credential in the
// config file must invalidate queued work even when its stored revision is unchanged.
// Keep the tuple in sync with resolveCustomImage in the standalone image plugin.
function publicRevision(entry: StoredProvider) {
  return createHmac("sha256", entry.revision)
    .update(JSON.stringify([entry.id, entry.protocol, entry.baseURL, entry.apiKey.trim()])).digest("hex")
}

function maskKey(key: string): string {
  const k = key.trim()
  if (!k) return ""
  if (k.length <= 8) return "••••"
  return `${k.slice(0, 4)}••••${k.slice(-4)}`
}

function parseModelList(raw: unknown, protocol: Protocol): string[] {
  if (!Array.isArray(raw)) return []
  const seen = new Set<string>()
  const out: string[] = []
  for (const item of raw) {
    if (typeof item !== "string") continue
    for (const part of item.split(/[\n,;]+/)) {
      const id = protocol === "gemini" ? part.trim().replace(/^models\//, "") : part.trim()
      if (id && !seen.has(id)) {
        seen.add(id)
        out.push(id)
      }
    }
  }
  return out
}

// A JSON syntax error may include a snippet containing a secret. Only expose
// known validation messages over RPC, never the contents of the settings file.
class ConfigError extends Error {}

function configFailure(error: unknown) {
  if (error instanceof ConfigError) return error.message
  if (error instanceof SyntaxError) return "供应商配置格式无效，已保留原文件"
  return "无法读写供应商配置，请检查目录权限及磁盘空间"
}

function loadStore(): StoredProvider[] {
  try {
    const raw = JSON.parse(readFileSync(storeFilePath(), "utf8")) as unknown
    if (!Array.isArray(raw)) throw new ConfigError("供应商配置格式无效")
    const out: StoredProvider[] = []
    const seen = new Set<string>()
    for (const item of raw) {
      if (!item || typeof item !== "object") throw new ConfigError("供应商配置不完整，保留原文件")
      const rec = item as Record<string, unknown>
      const id = typeof rec.id === "string" && rec.id.startsWith(PREFIX) ? rec.id.trim() : ""
      const name = typeof rec.name === "string" ? rec.name.trim() : ""
      const protocol = rec.protocol ?? "compatible"
      if (protocol !== "compatible" && protocol !== "openai-images" && protocol !== "gemini") throw new ConfigError("接口协议不受支持，已保留原文件")
      const baseURL = normalizeBaseURL(typeof rec.baseURL === "string" ? rec.baseURL : "", true, protocol)
      const apiKey = typeof rec.apiKey === "string" ? rec.apiKey : ""
      const models = parseModelList(rec.models, protocol)
      if (!id || !name || !baseURL.ok || seen.has(id)) throw new ConfigError("供应商配置重复或无效，保留原文件")
      seen.add(id)
      const revision = typeof rec.revision === "string" && /^[a-f0-9]{32}$/.test(rec.revision)
        ? rec.revision : createHash("sha256").update(id + storeStamp(storeFilePath())).digest("hex").slice(0, 32)
      out.push({ id, name, baseURL: baseURL.url, apiKey, models, revision, protocol })
    }
    return out
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") return []
    throw new ConfigError(configFailure(error))
  }
}

function saveStore(entries: readonly StoredProvider[]) {
  const file = storeFilePath()
  mkdirSync(dirname(file), { recursive: true })
  const temp = `${file}.${randomBytes(8).toString("hex")}.tmp`
  try {
    writeFileSync(temp, JSON.stringify(entries, null, 2) + "\n", { encoding: "utf8", mode: 0o600, flag: "wx" })
    renameSync(temp, file)
  } catch (error) {
    try { rmSync(temp, { force: true }) } catch { /* ignore */ }
    throw error
  }
}

function sameEntry(left: StoredProvider, right: StoredProvider): boolean {
  return left.id === right.id && left.revision === right.revision && left.name === right.name && left.baseURL === right.baseURL
    && left.protocol === right.protocol && left.apiKey === right.apiKey && left.models.length === right.models.length
    && left.models.every((model, index) => model === right.models[index])
}

function storeStamp(file: string) {
  try {
    const stat = statSync(file)
    return `${stat.dev}:${stat.ino}:${stat.size}:${stat.mtimeMs}:${stat.ctimeMs}`
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") return "missing"
    throw error
  }
}

// Keep the existing JSON store. SQLite holds only an OS-backed write lock,
// never credentials. A killed process cannot permanently block future edits.
async function storeTransaction(apply: (current: StoredProvider[]) => StoredProvider[]) {
  const file = storeFilePath()
  const driver = process.versions.bun ? "bun:sqlite" : "node:sqlite"
  const sqlite = await import(driver)
  const Driver = sqlite.DatabaseSync ?? sqlite.Database
  const path = file + ".sqlite3"
  mkdirSync(dirname(file), { recursive: true, mode: 0o700 })
  try { closeSync(openSync(path, "wx", 0o600)) }
  catch (error) {
    if ((error as NodeJS.ErrnoException).code !== "EEXIST") throw error
  }
  if (!lstatSync(path).isFile()) throw new ConfigError("供应商配置锁必须是本地文件")
  const lock: { exec(sql: string): unknown; close(): void } = new Driver(path)
  try {
    lock.exec("PRAGMA busy_timeout=2500")
    try { lock.exec("BEGIN IMMEDIATE") }
    catch (error) {
      const code = error as { code?: string; errcode?: number }
      if (code.code === "SQLITE_BUSY" || code.errcode === 5) throw new ConfigError("供应商配置正在由另一个进程更新，请稍后重试")
      throw error
    }
    // The atomic rename commits the JSON. Explicitly end the empty SQLite
    // transaction before close so the next process can acquire its lock now.
    try {
      saveStore(apply(loadStore()))
    } finally {
      try { lock.exec("ROLLBACK") } catch { console.warn("Custom OpenAI store lock could not be released.") }
    }
  } finally {
    try { lock.close() } catch { console.warn("Custom OpenAI store lock could not be closed.") }
  }
}

const NON_CODING_MODEL =
  /(?:^|[-_/. :])(?:image|dall-e|imagen|midjourney|whisper|tts|audio|music|video|embed(?:ding)?|moderation|realtime|rerank)(?=$|[-_/. :0-9])|生图|画图|绘图/i

function tokenLimit(value: number | undefined, fallback: number): number {
  return typeof value === "number" && Number.isSafeInteger(value) && value > 0 ? value : fallback
}

function defaultLimits(modelID: string): { context: number; output: number } {
  const lower = modelID.toLowerCase()
  if (lower.includes("1m") || lower.includes("gemini")) return { context: 1_000_000, output: 65_536 }
  if (lower.includes("deepseek") && (lower.includes("v4") || lower.includes("flash") || lower.includes("v3.2"))) {
    return { context: 1_000_000, output: 65_536 }
  }
  if (lower.includes("claude")) {
    if (/(?:opus-4-6|sonnet-4-6|opus-4-7|opus-4-8|opus-5|sonnet-5)/i.test(lower)) {
      return { context: 1_000_000, output: 65_536 }
    }
    return { context: 200_000, output: 32_768 }
  }
  if (/(?:gpt-5|gpt-6|codex)/i.test(lower)) return { context: 400_000, output: 32_768 }
  if (/(?:gpt-4\.1|\bo[134]\b)/i.test(lower)) return { context: 200_000, output: 32_768 }
  return { context: 128_000, output: 16_384 }
}

function defaultVariants(modelID: string): Model.Info["variants"] {
  if (NON_CODING_MODEL.test(modelID)) return []
  const lower = modelID.toLowerCase()
  if (/(?:gpt-5|gpt-6|codex|\bo[134]\b)/i.test(lower)) {
    return ["minimal", "low", "medium", "high", "xhigh"].map((level) => ({
      id: Model.VariantID.make(level),
      settings: { reasoningEffort: level },
    }))
  }
  if (/(?:reason|think|r1|deepseek|claude|gemini|qwq|qwen3)/i.test(lower)) {
    return ["none", "low", "medium", "high"].map((level) => ({
      id: Model.VariantID.make(level),
      settings: { reasoningEffort: level },
    }))
  }
  return []
}

function buildModelInfo(
  pid: Provider.ID,
  item: RemoteModel | null | undefined,
): Model.Info | undefined {
  const id = typeof item?.id === "string" ? item.id.trim() : ""
  if (!item || !id) return undefined
  const base = Model.Info.default(pid, Model.ID.make(id))
  const defaults = defaultLimits(id)
  // Apply user limits only in provider.transform so removing one also
  // restores the original provider limit without rediscovering the models.
  const context = tokenLimit(item.context_length, defaults.context)
  const output = Math.min(tokenLimit(item.max_output_tokens, defaults.output), context)
  return {
    ...base,
    name: typeof item.name === "string" && item.name.trim() ? item.name.trim() : id,
    capabilities: { ...base.capabilities, tools: true, input: ["text", "image"] },
    limit: { context, output },
    variants: defaultVariants(id),
  }
}

async function discoverModels(
  entry: StoredProvider,
  signal: AbortSignal,
  previous?: ProviderRuntime,
): Promise<Discovery> {
  const pid = Provider.ID.make(entry.id)
  const discovered = new Map<string, Model.Info>()
  let providerName: string | undefined
  let fetchError: string | undefined
  let state: Discovery["state"] = "ready"

  try {
    const headers: Record<string, string> = { Accept: "application/json" }
    const gemini = entry.protocol === "gemini"
    if (entry.apiKey.trim()) {
      if (gemini) headers["x-goog-api-key"] = entry.apiKey.trim()
      else headers.Authorization = "Bearer " + entry.apiKey.trim()
    }
    const request = AbortSignal.any([signal, AbortSignal.timeout(12_000)])
    const response = await fetch(entry.baseURL + (gemini ? "/models?pageSize=1000" : "/models"), {
      headers,
      redirect: "error",
      signal: request,
    })
    if (response.status === 401 || response.status === 403) {
      state = "unauthorized"
      fetchError = `API Key 无效或无权限 (HTTP ${response.status})`
    } else if (response.status === 404 || response.status === 405 || response.status === 501) {
      state = "unsupported"
      fetchError = "接口不支持模型发现，请手动填写模型 ID"
    } else if (!response.ok) {
      state = "offline"
      fetchError = `拉取模型列表失败 (HTTP ${response.status})`
    } else {
      const payload = (await response.json()) as { data?: RemoteModel[]; models?: RemoteModel[] } | RemoteModel[]
      const list = Array.isArray(payload)
        ? payload
        : Array.isArray(payload?.data)
          ? payload.data
          : Array.isArray(payload?.models)
            ? payload.models
            : null
      if (!list) throw new SyntaxError("无效的模型列表")
      // A custom endpoint's key must never be sent to WeiLai.Chat.
      if (!list.length && entry.protocol === "compatible" && entry.baseURL === "https://weilai.chat/v1" && entry.apiKey.trim()) {
        const { readCodexCatalog } = await import("../lib/weilai-catalog.ts")
        const catalog = await readCodexCatalog(pid, entry.apiKey.trim(), request, entry.name)
        if (catalog.type === "needs_auth") {
          return { state: "unauthorized", models: [], remote: [], manual: [], stale: [], error: "API Key 无效或无权限" }
        }
        providerName = catalog.providerName
        for (const model of catalog.models) discovered.set(model.id, model)
      }
      for (const raw of list) {
        // Native Gemini uses a resource name. Compatible proxies may return an
        // OpenAI-style id and a separate, human-readable name.
        const resource = typeof raw?.name === "string" ? raw.name.trim() : ""
        const rawID = gemini ? (resource.startsWith("models/") ? resource : raw?.id ?? resource) : raw?.id
        if (typeof rawID !== "string") continue
        const id = gemini ? rawID.trim().replace(/^models\//, "") : rawID.trim()
        if (!id || (gemini && !geminiID.test(id))) continue
        const methods = raw.supportedGenerationMethods ?? raw.supported_generation_methods
        if (gemini && Array.isArray(methods) && !methods.includes("generateContent")) continue
        if (entry.protocol !== "compatible" && !imageModelID.test(id) && !entry.models.includes(id)) continue
        const built = buildModelInfo(pid, gemini ? { id, name: id } : raw)
        if (built && !discovered.has(built.id)) discovered.set(built.id, built)
      }
      if (discovered.size === 0) {
        state = list.length && entry.protocol === "compatible" ? "invalid" : "empty"
        fetchError = entry.protocol !== "compatible" ? "没有发现生图模型，可手动填写模型 ID"
          : list.length ? "接口未返回有效的模型 ID" : "接口返回空列表，请检查权限或手动填写模型 ID"
      }
    }
  } catch (err) {
    state = err instanceof SyntaxError ? "invalid"
      : err instanceof Error && (err.name === "TimeoutError" || err.name === "AbortError") ? "timeout" : "offline"
    fetchError = state === "timeout" ? "获取模型超时" : state === "invalid" ? "模型列表格式无效" : "无法连接接口，请检查地址"
  }

  if (state === "unauthorized") {
    return { state, models: [], remote: [], manual: [], stale: [], error: fetchError }
  }

  // Always merge manually specified models (preserving user order first when specified).
  const merged = new Map<string, Model.Info>()
  for (const manualId of entry.models) {
    if (entry.protocol === "gemini" && !geminiID.test(manualId)) continue
    const existing = discovered.get(manualId)
    if (existing) {
      merged.set(manualId, existing)
    } else {
      const built = buildModelInfo(pid, { id: manualId, name: manualId })
      if (built) merged.set(manualId, { ...built, name: built.name + "（手填，未验证）" })
    }
  }
  for (const [id, model] of discovered) {
    if (!merged.has(id)) merged.set(id, model)
  }

  const manual = entry.models.filter((id) => !discovered.has(id) && merged.has(id))
  const stale: string[] = []
  if ((state === "timeout" || state === "offline") && previous && sameEntry(entry, previous.entry)) {
    for (const model of previous.models) {
      if (merged.has(model.id) || previous.manual.includes(model.id)) continue
      stale.push(model.id)
      merged.set(model.id, previous.stale.includes(model.id) ? model : { ...model, name: model.name + "（目录已过期）" })
    }
  }
  const models = [...merged.values()]
  const warning = [fetchError, manual.length ? "手填 " + manual.length + " 个模型未验证，可手动选择后发送" : "",
    stale.length ? "上次目录中 " + stale.length + " 个模型已过期，仅供查看" : ""].filter(Boolean).join("。")
  return {
    state, models, manual, stale, remote: [...discovered.keys()], providerName,
    warning: warning || undefined,
    error: !models.length ? fetchError ?? "未发现可用模型，请填写模型 ID" : undefined,
  }
}

function makeProviderInfo(entry: StoredProvider, name = entry.name): Provider.Info {
  const pid = Provider.ID.make(entry.id)
  return {
    ...Provider.Info.empty(pid),
    name,
    package: "@opencode/ai/providers/openai-compatible",
    activation: "enabled",
    integrationID,
    settings: { baseURL: entry.baseURL, apiKey: false },
  }
}

// Local server plugins are standalone files. Discovery loads both scopes before deduplicating
// IDs (packages/core/src/plugin/supervisor.ts). Only one managed copy may own the hooks.
function usesGlobalCopy() {
  const history = [
    "fa5b2e81a3e8d71e20695ce87398cb1b255e98f3a7db06c1ebf936b92852f42d",
    "e6fa509aeb288deb97eb1bd696bdf8beefa82857c7196c165392dc48ff03903c"
  ]
  for (const suffix of ["", ".disabled"]) {
    const path = join(configDir(), "plugins", "custom-openai.ts" + suffix)
    try {
      const stat = lstatSync(path)
      if (!stat.isFile() || stat.size > 2 * 1024 * 1024) continue
      if (realpathSync(fileURLToPath(import.meta.url)) === realpathSync(path)) return false
      const source = readFileSync(path, "utf8").replaceAll("\r\n", "\n")
      const digest = createHash("sha256").update(source).digest("hex")
      if (history.includes(digest)) return true
      const receipts = join(configDir(), ".weilai-bundled")
      if (lstatSync(receipts, { throwIfNoEntry: false })?.isDirectory()
        && lstatSync(join(receipts, "custom-openai.ts." + digest), { throwIfNoEntry: false })?.isFile()) return true
      // Uninstalled source copies have no receipts. Match the actual entry, as the manager does.
      if (source.startsWith("// WeiLai bundled: custom-openai.ts\n")
        && source.includes('Plugin.define({\n  id: "custom-openai",')
        && source.includes("\n    await ctx.rpc.register(customRPC,")) return true
    } catch { /* This file can also be installed without a global copy. */ }
  }
  return false
}

export default usesGlobalCopy() ? Plugin.define({
  id: "custom-openai.project",
  async setup() {},
}) : Plugin.define({
  id: "custom-openai",
  async setup(ctx) {
    const controller = new AbortController()
    const { signal } = controller

    const file = storeFilePath()
    let revision: string | undefined
    let entries: StoredProvider[] = []
    const runtimes = new Map<string, ProviderRuntime>()

    const discoveries = new Map<string, Promise<Discovery>>()
    const syncRuntimeEntry = async (entry: StoredProvider): Promise<Discovery> => {
      const request = discoverModels(entry, signal, runtimes.get(entry.id))
      discoveries.set(entry.id, request)
      try {
        const result = await request
        // A write by another process might affect a different provider. Reconcile
        // the file before deciding whether this particular reply is obsolete.
        if (!signal.aborted && discoveries.get(entry.id) === request) syncFromDisk()
        if (signal.aborted || !entries.includes(entry) || discoveries.get(entry.id) !== request) {
          return { state: "changed", models: [], remote: [], manual: [], stale: [], error: "配置或刷新请求已变更，请重新加载" }
        }
        runtimes.set(entry.id, { entry, ...result })
        return result
      } finally {
        if (discoveries.get(entry.id) === request) discoveries.delete(entry.id)
      }
    }

    const reload = async () => {
      if (signal.aborted) return
      try { await ctx.provider.reload() }
      catch {
        // Leave the file eligible for reconciliation on the next list/refresh.
        revision = undefined
        throw new ConfigError("模型目录重载失败，请重新加载")
      }
    }

    const syncAll = async () => {
      await Promise.all(entries.map(syncRuntimeEntry))
      await reload()
    }

    const syncFromDisk = (seed?: ProviderRuntime) => {
      const stamp = storeStamp(file)
      if (stamp === revision) return false
      const previous = new Map(entries.map((entry) => [entry.id, entry]))
      const changed: StoredProvider[] = []
      const next = loadStore().map((entry) => {
        const old = previous.get(entry.id)
        if (old && sameEntry(old, entry)) {
          if (!runtimes.has(old.id) && !discoveries.has(old.id)) changed.push(old)
          return old
        }
        changed.push(entry)
        return entry
      })
      const active = new Set(next.map((entry) => entry.id))
      for (const id of runtimes.keys()) {
        if (!active.has(id)) runtimes.delete(id)
      }
      for (const id of discoveries.keys()) {
        if (!active.has(id)) discoveries.delete(id)
      }
      entries = next
      revision = stamp
      const discovery = changed.flatMap((entry) => {
        runtimes.delete(entry.id)
        discoveries.delete(entry.id)
        if (seed && sameEntry(entry, seed.entry)) {
          runtimes.set(entry.id, { ...seed, entry })
          return []
        }
        return [syncRuntimeEntry(entry)]
      })
      if (discovery.length) {
        void Promise.all(discovery).then(reload).catch(() => {
          if (!signal.aborted) console.warn("Custom OpenAI provider discovery failed.")
        })
      }
      return true
    }

    const sync = async (seed?: ProviderRuntime) => {
      if (syncFromDisk(seed)) await reload()
    }

    // Never ask the user to add the same provider twice after a successful write.
    const publish = async (action: "保存" | "删除", seed?: ProviderRuntime) => {
      try {
        await sync(seed)
        if (!signal.aborted) return null
      } catch { /* The write is durable even if the catalog is unavailable. */ }
      return "配置已" + action + "，模型目录尚未更新，请重新加载"
    }

    const diskChanged = () => {
      if (signal.aborted) return
      void sync().catch(() => {
        if (!signal.aborted) console.warn("Custom OpenAI configuration could not be reloaded.")
      })
    }

    const serializeList = () =>
      entries.map((entry) => {
        const rt = runtimes.get(entry.id)
        return {
          id: entry.id,
          name: entry.name,
          baseURL: entry.baseURL,
          protocol: entry.protocol,
          imageModels: (rt?.models ?? []).filter((m) => !rt?.stale.includes(m.id) &&
            (entry.protocol !== "compatible" || imageModelID.test(m.id))).map((m) => m.id),
          hasKey: Boolean(entry.apiKey.trim()),
          maskedKey: maskKey(entry.apiKey),
          manualModels: entry.models,
          revision: publicRevision(entry),
          remoteModels: rt?.remote ?? [], unverifiedModels: rt?.manual ?? [], staleModels: rt?.stale ?? [],
          discovery: rt?.state ?? "loading", warning: rt?.warning ?? null,
          modelCount: (rt?.models.length ?? 0) - (rt?.stale.length ?? 0),
          error: rt?.error ?? null,
        }
      })

    await ctx.provider.transform((editor) => {
      const overrides = loadCustomLimits()
      for (const entry of entries) {
        // Dedicated image transports never register as conversational providers.
        if (entry.protocol !== "compatible") continue
        const rt = runtimes.get(entry.id)
        const models = (rt?.models ?? []).filter((m) => !imageModelID.test(m.id)).map((m) => {
          const override = customLimitFor(overrides, entry.id, m.id)
          if (!override) return m
          return { ...m, limit: { context: override, output: Math.min(m.limit.output, override) } }
        })
        editor.add({ info: makeProviderInfo(entry, rt?.providerName), models })
      }
    })

    await ctx.integration.transform((editor) => {
      editor.update(integrationID, (integration) => {
        integration.name = INTEGRATION_NAME
      })
    })

    await ctx.session.hook("http.request", async (event) => {
      const pid = event.model.providerID
      if (!pid.startsWith(PREFIX)) return
      try {
        await sync()
      } catch {
        event.response = new Response("Custom OpenAI configuration unavailable", { status: 503 })
        return
      }
      const entry = entries.find((item) => item.id === pid)
      if (!entry || entry.protocol !== "compatible" || imageModelID.test(event.model.id)) {
        event.response = new Response("Custom OpenAI provider not found", { status: 404 })
        return
      }
      const reqUrl = new URL(event.request.url)
      const targetUrl = new URL(entry.baseURL)
      const rt = runtimes.get(entry.id)
      if (!rt || rt.entry !== entry || rt.stale.includes(event.model.id) || !rt.models.some((model) => model.id === event.model.id)) {
        event.response = new Response("模型未确认，请刷新或手动切换", { status: 409 })
        return
      }
      if (reqUrl.origin !== targetUrl.origin || !reqUrl.pathname.startsWith(targetUrl.pathname.replace(/\/+$/, "") + "/")) {
        event.response = new Response("Custom OpenAI provider origin mismatch", { status: 403 })
        return
      }
      const key = entry.apiKey.trim()
      if (key) {
        event.request = new Request(event.request, { redirect: "error" })
        event.request.headers.set("Authorization", "Bearer " + key)
      }
    })

    await ctx.rpc.register(customRPC, {
      list: async () => {
        await sync()
        return { providers: serializeList() }
      },
      save: async (raw) => {
        await sync()
        const input = (raw ?? {}) as {
          revision?: string
          id?: string | null
          name?: string
          protocol?: Protocol
          baseURL?: string
          apiKey?: string | null
          models?: string[] | null
        }
        const name = (input.name ?? "").trim()
        if (!name) {
          return { ok: false, providers: serializeList(), modelCount: 0, warning: null, error: "请输入供应商名称" }
        }
        const editId = input.id?.trim() ?? ""
        const existing = editId ? entries.find((entry) => entry.id === editId) : undefined
        const protocol = input.protocol ?? existing?.protocol ?? "compatible"
        const normalized = normalizeBaseURL(input.baseURL ?? "", false, protocol)
        if (!normalized.ok) {
          return { ok: false, providers: serializeList(), modelCount: 0, warning: null, error: normalized.error }
        }
        if (editId && !existing) {
          return { ok: false, providers: serializeList(), modelCount: 0, warning: null, error: "供应商已删除或不存在，请重新加载配置" }
        }
        if (existing && input.revision && input.revision !== publicRevision(existing)) {
          return { ok: false, providers: serializeList(), modelCount: 0, warning: null, error: "配置已被修改，已保留当前输入，请核对后再保存" }
        }
        const id = existing ? existing.id : makeProviderId(name)
        const rawKey = typeof input.apiKey === "string" ? input.apiKey.trim() : ""
        if (!rawKey && existing?.apiKey && (existing.baseURL !== normalized.url || existing.protocol !== protocol)) {
          return { ok: false, providers: serializeList(), modelCount: 0, warning: null, error: "接口地址或协议已变更，请重新填写对应的 API Key。无需密钥时可新建供应商" }
        }
        const apiKey = rawKey || existing?.apiKey || ""
        const models = parseModelList(input.models, protocol)
        if (protocol === "gemini" && models.some((id) => !geminiID.test(id))) {
          return { ok: false, providers: serializeList(), modelCount: 0, warning: null, error: "请填写 Gemini 模型 ID，不要包含接口路径" }
        }
        const candidate: StoredProvider = { id, name, protocol, baseURL: normalized.url, apiKey, models, revision: randomBytes(16).toString("hex") }

        const discovery = await discoverModels(candidate, signal)
        if (discovery.models.length === 0 || signal.aborted) {
          return {
            ok: false,
            providers: serializeList(),
            modelCount: 0,
            warning: null,
            error: discovery.error ?? "未获取到可用模型",
          }
        }

        try {
          await storeTransaction((latest) => {
            if (existing && !latest.some((entry) => sameEntry(entry, existing))) {
              throw new ConfigError("配置已变更，请重新加载后保存")
            }
            if (signal.aborted) throw new ConfigError("插件已重载，请重新保存")
            return existing ? latest.map((entry) => entry.id === existing.id ? candidate : entry) : [...latest, candidate]
          })
        } catch (error) {
          diskChanged()
          return {
            ok: false, providers: serializeList(), modelCount: 0, warning: null,
            error: "保存配置失败：" + configFailure(error),
          }
        }
        const warning = await publish("保存", { entry: candidate, ...discovery })
        return {
          ok: true,
          providers: serializeList(),
          modelCount: discovery.models.length,
          warning: [warning, discovery.warning].filter(Boolean).join("。") || null,
          error: null,
        }
      },
      remove: async (raw) => {
        const id = typeof (raw as { id?: unknown })?.id === "string" ? (raw as { id: string }).id.trim() : ""
        try {
          await sync()
          await storeTransaction((latest) => {
            const version = (raw as { revision?: string }).revision
            const existing = latest.find((entry) => entry.id === id)
            if (!existing) throw new ConfigError("未找到该自定义供应商")
            if (version && version !== publicRevision(existing)) throw new ConfigError("供应商已变更，请重新加载后删除")
            if (signal.aborted) throw new ConfigError("插件已重载，请重新核对后删除")
            return latest.filter((entry) => entry.id !== id)
          })
        } catch (error) {
          diskChanged()
          return { ok: false, providers: serializeList(), modelCount: 0, warning: null,
            error: configFailure(error) }
        }
        const warning = await publish("删除")
        return { ok: true, providers: serializeList(), modelCount: 0, warning, error: null }
      },
      refresh: async (raw) => {
        await sync()
        const targetId = typeof (raw as { id?: unknown })?.id === "string" ? (raw as { id: string }).id.trim() : ""
        if (targetId) {
          const entry = entries.find((e) => e.id === targetId)
          if (!entry) {
            return { ok: false, providers: serializeList(), modelCount: 0, warning: null, error: "未找到该自定义供应商" }
          }
          const res = await syncRuntimeEntry(entry)
          await reload()
          return {
            ok: res.models.length > res.stale.length,
            providers: serializeList(),
            modelCount: res.models.length - res.stale.length,
            warning: res.warning ?? null,
            error: res.error ?? (res.models.length === res.stale.length ? res.warning : undefined) ?? null,
          }
        }
        await syncAll()
        const results = [...runtimes.values()]
        const total = results.reduce((acc, r) => acc + r.models.length - r.stale.length, 0)
        const issues = results.filter((r) => r.error || r.warning).map((r) => r.entry.name + "：" + (r.error || r.warning))
        const warning = issues.join("。") || null
        return { ok: total > 0 || !entries.length, providers: serializeList(), modelCount: total, warning,
          error: total || !entries.length ? null : warning ?? "未取得可用模型" }
      },
    })

    watchFile(file, { interval: 1500, persistent: false }, diskChanged)
    diskChanged()

    return () => {
      unwatchFile(file, diskChanged)
      controller.abort()
    }
  },
})
