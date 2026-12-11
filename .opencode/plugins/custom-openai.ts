import { randomBytes } from "node:crypto"
import { mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs"
import { homedir } from "node:os"
import { dirname, join } from "node:path"
import { Integration, Model, Plugin, Provider, Rpc } from "@opencode/plugin"

const integrationID = Integration.ID.make("custom-openai")
const INTEGRATION_NAME = "自定义 OpenAI 兼容"
const PREFIX = "custom-openai-"

type StoredProvider = {
  id: string
  name: string
  baseURL: string
  apiKey: string
  models: string[]
}

type ProviderRuntime = {
  entry: StoredProvider
  info: Provider.Info
  models: readonly Model.Info[]
  error?: string
}

type RemoteModel = {
  id?: string
  name?: string
  context_length?: number
  max_output_tokens?: number
}

const providerItemSchema = {
  type: "object",
  properties: {
    id: { type: "string" },
    name: { type: "string" },
    baseURL: { type: "string" },
    hasKey: { type: "boolean" },
    maskedKey: { type: "string" },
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
        properties: { id: { type: "string" } },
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

function normalizeBaseURL(raw: string): { ok: true; url: string } | { ok: false; error: string } {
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
  const pathname = parsed.pathname.replace(/\/+$/, "")
  const normalized = pathname === "" ? `${parsed.origin}/v1` : `${parsed.origin}${pathname}`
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

function makeProviderId(name: string, existing: readonly StoredProvider[]): string {
  const base = PREFIX + slugify(name)
  if (!existing.some((p) => p.id === base)) return base
  for (let i = 2; i < 1000; i++) {
    const candidate = `${base}-${i}`
    if (!existing.some((p) => p.id === candidate)) return candidate
  }
  return PREFIX + randomBytes(4).toString("hex")
}

function maskKey(key: string): string {
  const k = key.trim()
  if (!k) return ""
  if (k.length <= 8) return "••••"
  return `${k.slice(0, 4)}••••${k.slice(-4)}`
}

function parseModelList(raw: unknown): string[] {
  if (!Array.isArray(raw)) return []
  const seen = new Set<string>()
  const out: string[] = []
  for (const item of raw) {
    if (typeof item !== "string") continue
    for (const part of item.split(/[\n,;]+/)) {
      const id = part.trim()
      if (id && !seen.has(id)) {
        seen.add(id)
        out.push(id)
      }
    }
  }
  return out
}

function loadStore(): StoredProvider[] {
  try {
    const raw = JSON.parse(readFileSync(storeFilePath(), "utf8")) as unknown
    if (!Array.isArray(raw)) return []
    const out: StoredProvider[] = []
    const seen = new Set<string>()
    for (const item of raw) {
      if (!item || typeof item !== "object") continue
      const rec = item as Record<string, unknown>
      const id = typeof rec.id === "string" && rec.id.startsWith(PREFIX) ? rec.id.trim() : ""
      const name = typeof rec.name === "string" ? rec.name.trim() : ""
      const baseURL = typeof rec.baseURL === "string" ? rec.baseURL.trim() : ""
      const apiKey = typeof rec.apiKey === "string" ? rec.apiKey : ""
      const models = parseModelList(rec.models)
      if (!id || !name || !baseURL || seen.has(id)) continue
      seen.add(id)
      out.push({ id, name, baseURL, apiKey, models })
    }
    return out
  } catch {
    return []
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
  item: RemoteModel,
  overrides: Record<string, number>,
): Model.Info | undefined {
  const id = typeof item.id === "string" ? item.id.trim() : ""
  if (!id) return undefined
  const base = Model.Info.default(pid, Model.ID.make(id))
  const defaults = defaultLimits(id)
  const custom = customLimitFor(overrides, pid, id)
  const context = custom ?? tokenLimit(item.context_length, defaults.context)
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
  overrides: Record<string, number>,
): Promise<{ models: Model.Info[]; warning?: string; error?: string }> {
  const pid = Provider.ID.make(entry.id)
  const discovered = new Map<string, Model.Info>()
  let fetchError: string | undefined

  try {
    const headers: Record<string, string> = { Accept: "application/json" }
    if (entry.apiKey.trim()) headers.Authorization = "Bearer " + entry.apiKey.trim()
    const response = await fetch(entry.baseURL + "/models", {
      headers,
      signal: AbortSignal.any([signal, AbortSignal.timeout(12_000)]),
    })
    if (response.status === 401 || response.status === 403) {
      fetchError = `API Key 无效或无权限 (HTTP ${response.status})`
    } else if (!response.ok) {
      fetchError = `拉取模型列表失败 (HTTP ${response.status})`
    } else {
      const payload = (await response.json()) as { data?: RemoteModel[]; models?: RemoteModel[] } | RemoteModel[]
      const list = Array.isArray(payload)
        ? payload
        : Array.isArray(payload?.data)
          ? payload.data
          : Array.isArray(payload?.models)
            ? payload.models
            : []
      for (const raw of list) {
        const built = buildModelInfo(pid, raw, overrides)
        if (built && !discovered.has(built.id)) discovered.set(built.id, built)
      }
      if (discovered.size === 0 && entry.models.length === 0) {
        fetchError = "接口未返回可用模型，请手动填写至少一个模型 ID"
      }
    }
  } catch (err) {
    const detail = err instanceof Error ? err.message : String(err)
    fetchError = `无法连接接口地址（${detail}），请检查 Base URL 或手动填写模型 ID`
  }

  // Always merge manually specified models (preserving user order first when specified).
  const merged = new Map<string, Model.Info>()
  for (const manualId of entry.models) {
    const existing = discovered.get(manualId)
    if (existing) {
      merged.set(manualId, existing)
    } else {
      const built = buildModelInfo(pid, { id: manualId, name: manualId }, overrides)
      if (built) merged.set(manualId, built)
    }
  }
  for (const [id, model] of discovered) {
    if (!merged.has(id)) merged.set(id, model)
  }

  const models = [...merged.values()]
  if (models.length === 0) {
    return { models: [], error: fetchError ?? "未发现可用模型，请填写模型 ID" }
  }
  return {
    models,
    warning: fetchError ? `${fetchError}，已使用手动填写的 ${models.length} 个模型` : undefined,
  }
}

function makeProviderInfo(entry: StoredProvider): Provider.Info {
  const pid = Provider.ID.make(entry.id)
  return {
    ...Provider.Info.empty(pid),
    name: entry.name,
    package: "@opencode/ai/providers/openai-compatible",
    activation: "enabled",
    integrationID,
    settings: { baseURL: entry.baseURL, apiKey: false },
  }
}

export default Plugin.define({
  id: "custom-openai",
  init: async (ctx) => {
    const controller = new AbortController()
    const { signal } = controller

    let entries: StoredProvider[] = loadStore()
    let runtimes = new Map<string, ProviderRuntime>()

    const syncRuntimeEntry = async (entry: StoredProvider) => {
      const overrides = loadCustomLimits()
      const result = await discoverModels(entry, signal, overrides)
      const runtime: ProviderRuntime = {
        entry,
        info: makeProviderInfo(entry),
        models: result.models,
        error: result.error,
      }
      runtimes.set(entry.id, runtime)
      return result
    }

    const syncAll = async () => {
      const overrides = loadCustomLimits()
      const next = new Map<string, ProviderRuntime>()
      await Promise.all(
        entries.map(async (entry) => {
          const result = await discoverModels(entry, signal, overrides)
          next.set(entry.id, {
            entry,
            info: makeProviderInfo(entry),
            models: result.models,
            error: result.error,
          })
        }),
      )
      runtimes = next
      if (!signal.aborted) await ctx.provider.reload()
    }

    const serializeList = () =>
      entries.map((entry) => {
        const rt = runtimes.get(entry.id)
        return {
          id: entry.id,
          name: entry.name,
          baseURL: entry.baseURL,
          hasKey: Boolean(entry.apiKey.trim()),
          maskedKey: maskKey(entry.apiKey),
          manualModels: entry.models,
          modelCount: rt?.models.length ?? 0,
          error: rt?.error ?? null,
        }
      })

    await ctx.provider.transform((editor) => {
      const overrides = loadCustomLimits()
      for (const entry of entries) {
        const rt = runtimes.get(entry.id)
        const models = (rt?.models ?? []).map((m) => {
          const override = customLimitFor(overrides, entry.id, m.id)
          if (!override) return m
          return { ...m, limit: { context: override, output: Math.min(m.limit.output, override) } }
        })
        editor.add({ info: makeProviderInfo(entry), models })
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
      const entry = entries.find((item) => item.id === pid)
      if (!entry) {
        event.response = new Response("Custom OpenAI provider not found", { status: 404 })
        return
      }
      const reqUrl = new URL(event.request.url)
      const targetUrl = new URL(entry.baseURL)
      if (reqUrl.origin !== targetUrl.origin) {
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
      list: async () => ({ providers: serializeList() }),
      save: async (raw) => {
        const input = (raw ?? {}) as {
          id?: string | null
          name?: string
          baseURL?: string
          apiKey?: string | null
          models?: string[] | null
        }
        const name = (input.name ?? "").trim()
        if (!name) {
          return { ok: false, providers: serializeList(), modelCount: 0, warning: null, error: "请输入供应商名称" }
        }
        const normalized = normalizeBaseURL(input.baseURL ?? "")
        if (!normalized.ok) {
          return { ok: false, providers: serializeList(), modelCount: 0, warning: null, error: normalized.error }
        }
        const editId = typeof input.id === "string" && input.id.startsWith(PREFIX) ? input.id.trim() : ""
        const existing = editId ? entries.find((e) => e.id === editId) : undefined
        const id = existing ? existing.id : makeProviderId(name, entries)
        const rawKey = typeof input.apiKey === "string" ? input.apiKey.trim() : ""
        // When editing an existing provider, leaving apiKey blank preserves the stored key.
        const apiKey = rawKey || (existing ? existing.apiKey : "")
        const models = parseModelList(input.models)
        const candidate: StoredProvider = { id, name, baseURL: normalized.url, apiKey, models }

        const discovery = await discoverModels(candidate, signal, loadCustomLimits())
        if (discovery.models.length === 0) {
          return {
            ok: false,
            providers: serializeList(),
            modelCount: 0,
            warning: null,
            error: discovery.error ?? "未获取到可用模型",
          }
        }

        const nextEntries = existing
          ? entries.map((e) => (e.id === id ? candidate : e))
          : [...entries, candidate]
        try {
          saveStore(nextEntries)
        } catch (err) {
          return {
            ok: false,
            providers: serializeList(),
            modelCount: 0,
            warning: null,
            error: `保存配置失败：${err instanceof Error ? err.message : String(err)}`,
          }
        }
        entries = nextEntries
        runtimes.set(id, {
          entry: candidate,
          info: makeProviderInfo(candidate),
          models: discovery.models,
          error: undefined,
        })
        await ctx.provider.reload()
        return {
          ok: true,
          providers: serializeList(),
          modelCount: discovery.models.length,
          warning: discovery.warning ?? null,
          error: null,
        }
      },
      remove: async (raw) => {
        const id = typeof (raw as { id?: unknown })?.id === "string" ? (raw as { id: string }).id.trim() : ""
        if (!id || !entries.some((e) => e.id === id)) {
          return { ok: false, providers: serializeList(), modelCount: 0, warning: null, error: "未找到该自定义供应商" }
        }
        const nextEntries = entries.filter((e) => e.id !== id)
        saveStore(nextEntries)
        entries = nextEntries
        runtimes.delete(id)
        await ctx.provider.reload()
        return { ok: true, providers: serializeList(), modelCount: 0, warning: null, error: null }
      },
      refresh: async (raw) => {
        const targetId = typeof (raw as { id?: unknown })?.id === "string" ? (raw as { id: string }).id.trim() : ""
        if (targetId) {
          const entry = entries.find((e) => e.id === targetId)
          if (!entry) {
            return { ok: false, providers: serializeList(), modelCount: 0, warning: null, error: "未找到该自定义供应商" }
          }
          const res = await syncRuntimeEntry(entry)
          await ctx.provider.reload()
          return {
            ok: res.models.length > 0,
            providers: serializeList(),
            modelCount: res.models.length,
            warning: res.warning ?? null,
            error: res.error ?? null,
          }
        }
        await syncAll()
        const total = [...runtimes.values()].reduce((acc, r) => acc + r.models.length, 0)
        return { ok: true, providers: serializeList(), modelCount: total, warning: null, error: null }
      },
    })

    if (entries.length > 0) {
      void syncAll()
    }

    return () => {
      controller.abort()
    }
  },
})
