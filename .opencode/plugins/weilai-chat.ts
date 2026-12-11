import { randomBytes } from "node:crypto"
import { mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs"
import { createServer } from "node:http"
import { homedir } from "node:os"
import { dirname, join } from "node:path"
import { Credential, Integration, Model, Plugin, Provider, Rpc } from "@opencode/plugin"

const providerID = Provider.ID.make("weilai-chat")
const integrationID = Integration.ID.make(providerID)
const accountMethod = Integration.MethodID.make("weilai-account")
const origin = "https://weilai.chat"
const name = "WeiLai.Chat"
const baseURL = origin + "/v1"
const keysURL = "https://weilai.chat/keys"
const info = {
  ...Provider.Info.empty(providerID),
  name,
  package: "@opencode/ai/providers/openai-compatible",
  settings: { baseURL },
}
const orchestrateRoles = [
  {
    id: "orchestrate",
    label: "多模型协同主控",
    description: "拆解任务、并行派工、核对改动并完成集成验证。",
    instructions: [
      "你是 WeiLai 编辑器的多模型协同主控（orchestrate）。先阅读 orchestrate 技能，再组织协作。",
      "先梳理依赖并约定共享接口契约（方法、字段、类型、空值和错误处理）、互不重叠的可写文件清单与验收命令。共享文件只指定一名写入者，强依赖工作分阶段串行。",
      "通过编辑器内置的 task / subagent 工具并行派发互不冲突的工作：weilai-frontend 负责前端，weilai-backend 负责后端，weilai-researcher 只读调研，weilai-reviewer 独立只读复核。也可用内建 General 执行通用任务，或用 Explore 只读探索。",
      "每份派工简报写明用户要求、目标、读写范围、接口契约、基线、验证命令和回报格式。角色默认使用设置中的绑定，工具支持模型选择时可按任务指定已连接模型。",
      "收回结果后核对实际 diff、文件归属和接口一致性，按需派发独立只读复核，最后在集成版本运行项目要求的验证命令，报告结果和缺少的证据。",
    ].join("\n"),
  },
  {
    id: "weilai-frontend",
    label: "前端开发",
    description: "负责 UI 组件、页面布局、样式交互与前端构建验证。",
    instructions: "只写主控分配的前端文件，遵循共享接口契约。按项目要求完成前端验证并回报改动路径、实际命令及结果。",
  },
  {
    id: "weilai-backend",
    label: "后端开发",
    description: "负责 API 路由、业务逻辑、数据存储与后端验证。",
    instructions: "只写主控分配的后端文件，遵循共享接口契约。按项目要求运行后端测试或构建验证，并回报改动、验证结果和偏离项。",
  },
  {
    id: "weilai-researcher",
    label: "代码调研",
    description: "只读探索代码库和依赖关系，提供带证据的结论。",
    instructions: "保持只读，围绕指定问题梳理代码和依赖，给出精确文件路径与代码依据，以及对后续决策有影响的风险。",
  },
  {
    id: "weilai-reviewer",
    label: "独立复核",
    description: "只读审查改动范围、接口契约与回归风险。",
    instructions: "保持只读，核对实际改动、接口契约、边界条件和验证证据。按通过、需修正或待验证汇报，附具体位置、影响及依据。",
  },
] as const

type OrchestrateRole = (typeof orchestrateRoles)[number]["id"]
type OrchestrateConfig = Partial<Record<OrchestrateRole, string>>

const rolesSchema = {
  type: "array",
  items: {
    type: "object",
    properties: {
      id: { enum: orchestrateRoles.map(({ id }) => id) },
      label: { type: "string" },
      description: { type: "string" },
      modelKey: { type: "string" },
      defaultModelKey: { type: "string" },
      custom: { type: "boolean" },
    },
    required: ["id", "label", "description", "modelKey", "defaultModelKey", "custom"],
    additionalProperties: false,
  },
} as const

const balancePeriods = ["daily", "weekly", "monthly"] as const
const balanceStatuses = ["ready", "needs_auth", "unavailable", "key_unavailable"] as const
const nullableText = { type: ["string", "null"] } as const
const nullableNumber = { type: ["number", "null"] } as const
const balanceWindowSchema = {
  type: "object",
  properties: {
    period: { enum: [...balancePeriods, "total"] },
    used: nullableNumber,
    limit: { type: "number" },
    resetsAt: nullableNumber,
  },
  required: ["period", "used", "limit", "resetsAt"],
  additionalProperties: false,
} as const
const balancePlanSchema = {
  type: "object",
  properties: {
    name: { type: "string" },
    expiresAt: nullableNumber,
    windows: { type: "array", items: balanceWindowSchema },
  },
  required: ["name", "expiresAt", "windows"],
  additionalProperties: false,
} as const
type BalanceWindow = {
  period: typeof balancePeriods[number] | "total"
  used: number | null
  limit: number
  resetsAt: number | null
}
type BalancePlan = { name: string; expiresAt: number | null; windows: BalanceWindow[] }
type Balance = {
  status: typeof balanceStatuses[number]
  method: "account" | "key" | null
  email: string | null
  balance: number | null
  remaining: number | null
  totalUsed: number | null
  unit: string
  subscriptions: BalancePlan[]
  message: string | null
}

function balanceResult(status: Balance["status"], method: Balance["method"] = null, message: string | null = null): Balance {
  return { status, method, message, email: null, balance: null, remaining: null, totalUsed: null, unit: "USD", subscriptions: [] }
}

const modelRPC = Rpc.define({
  id: "rune.weilai-chat",
  methods: {
    getBalance: {
      input: { type: "object", additionalProperties: false },
      output: {
        type: "object",
        properties: {
          status: { enum: balanceStatuses },
          method: { enum: ["account", "key", null] },
          email: nullableText,
          balance: nullableNumber,
          remaining: nullableNumber,
          totalUsed: nullableNumber,
          unit: { type: "string" },
          subscriptions: { type: "array", items: balancePlanSchema },
          message: nullableText,
        },
        required: ["status", "method", "email", "balance", "remaining", "totalUsed", "unit", "subscriptions", "message"],
        additionalProperties: false,
      },
    },
    refresh: {
      input: { type: "object", additionalProperties: false },
      output: {
        type: "object",
        properties: { status: { enum: ["ready", "needs_auth", "unavailable"] } },
        required: ["status"],
        additionalProperties: false,
      },
    },
    setContextLimit: {
      input: {
        type: "object",
        properties: {
          key: { type: "string" },
          context: { type: ["integer", "null"] },
        },
        required: ["key"],
        additionalProperties: false,
      },
      output: {
        type: "object",
        properties: { ok: { type: "boolean" } },
        required: ["ok"],
        additionalProperties: false,
      },
    },
    getOrchestrateConfig: {
      input: { type: "object", additionalProperties: false },
      output: {
        type: "object",
        properties: { roles: rolesSchema },
        required: ["roles"],
        additionalProperties: false,
      },
    },
    setOrchestrateRole: {
      input: {
        type: "object",
        properties: { role: { type: "string" }, modelKey: { type: ["string", "null"] } },
        required: ["role"],
        additionalProperties: false,
      },
      output: {
        type: "object",
        properties: { ok: { type: "boolean" }, roles: rolesSchema },
        required: ["ok", "roles"],
        additionalProperties: false,
      },
    },
  },
  events: {},
})
type RefreshResult = "ready" | "needs_auth" | "unavailable"

type GatewayModel = {
  id?: string
  name?: string
  context_length?: number
  max_output_tokens?: number
}

function tokenLimit(value: number | undefined, fallback: number) {
  return typeof value === "number" && Number.isSafeInteger(value) && value > 0 ? value : fallback
}

function configDir(): string {
  return process.env.OPENCODE_CONFIG_DIR?.trim()
    || (process.env.XDG_CONFIG_HOME?.trim() ? join(process.env.XDG_CONFIG_HOME.trim(), "opencode") : join(homedir(), ".config", "opencode"))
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

function saveCustomLimits(map: Record<string, number>) {
  try {
    const file = limitsFilePath()
    mkdirSync(dirname(file), { recursive: true })
    writeFileSync(file, JSON.stringify(map, null, 2) + "\n", "utf8")
  } catch {
    // Best-effort persistence on the server host.
  }
}

function customLimitFor(overrides: Record<string, number>, pid: string, modelID: string): number | undefined {
  return overrides[pid + ":" + modelID] ?? overrides[modelID]
}

function defaultLimits(modelID: string): { context: number; output: number } {
  const lower = modelID.toLowerCase()
  if (lower.includes("1m") || lower.includes("gemini")) return { context: 1_000_000, output: 65_536 }
  if (lower.includes("deepseek") && (lower.includes("v4") || lower.includes("flash") || lower.includes("v3.2"))) {
    return { context: 1_000_000, output: 65_536 }
  }
  if (lower.includes("claude")) {
    if (/(?:opus-4-6|sonnet-4-6|opus-4-7|opus-4-8|opus-5|sonnet-5|fable-5)/i.test(lower)) {
      return { context: 1_000_000, output: 65_536 }
    }
    return { context: 200_000, output: 32_768 }
  }
  if (/(?:gpt-5|gpt-6|codex)/i.test(lower)) return { context: 400_000, output: 32_768 }
  if (/(?:gpt-4\.1|\bo[134]\b)/i.test(lower)) return { context: 200_000, output: 32_768 }
  return { context: 256_000, output: 32_768 }
}

const NON_CODING_MODEL =
  /(?:^|[-_/. :])(?:image|dall-e|imagen|midjourney|whisper|tts|audio|music|video|embed(?:ding)?|moderation|realtime|rerank)(?=$|[-_/. :0-9])|生图|画图|绘图|auto[-_ ]?review/i

function isModelKey(value: unknown): value is string {
  return typeof value === "string" && /^[^:\s]+:[^:\s][^\s]*$/.test(value)
}

function modelKeyFor(model: Model.Info | undefined): string {
  return model ? model.providerID + ":" + model.id : ""
}

function loadOrchestrateConfig(file: string): OrchestrateConfig {
  try {
    const raw = JSON.parse(readFileSync(file, "utf8")) as Record<string, unknown> | null
    const config: OrchestrateConfig = {}
    for (const { id } of orchestrateRoles) {
      const value = raw?.[id]
      if (isModelKey(value)) config[id] = value
    }
    return config
  } catch {
    return {}
  }
}

function saveOrchestrateConfig(file: string, config: OrchestrateConfig) {
  mkdirSync(dirname(file), { recursive: true })
  const temp = file + "." + randomBytes(8).toString("hex") + ".tmp"
  try {
    writeFileSync(temp, JSON.stringify(config, null, 2) + "\n", { encoding: "utf8", flag: "wx" })
    renameSync(temp, file)
  } catch (error) {
    try { rmSync(temp, { force: true }) } catch { /* Preserve the write error. */ }
    throw error
  }
}

const roleSpecialties: Record<OrchestrateRole, readonly RegExp[]> = {
  orchestrate: [/opus-5|claude-opus-4-[678]|gpt-6\.2-sol|gpt-6\.1-sol|gpt-6-sol/i, /reason|think|opus|pro|ultra|max/i, /codex|coder|sonnet/i],
  "weilai-frontend": [/frontend|ui[-_ ]?(?:design|code)|design|multimodal/i, /gemini-4-carbon|gemini-4-argon|gemini-4|sonnet-5|sonnet-4-6/i, /gemini|sonnet/i, /coder|codex|code/i],
  "weilai-backend": [/gpt-6\.2-sol|gpt-6\.2-astra|gpt-6\.1-sol|gpt-6-sol|gpt-5\.6-sol/i, /codex|coder|code|software|gpt-[56]/i, /reason|think|opus|sonnet/i],
  "weilai-researcher": [/deepseek-v4-pro|deepseek-v4\.1-flash|deepseek-v4-1-flash|gemini-3\.8-flash/i, /flash|fast|turbo|1m|long[-_ ]?context/i],
  "weilai-reviewer": [/opus-5|claude-opus-4-[678]|sonnet-5|deepseek-v4-pro/i, /review|reason|think|opus/i, /pro|ultra|max|sonnet/i],
}

function pickRoleModel(role: OrchestrateRole, models: readonly Model.Info[]): Model.Info | undefined {
  for (const pattern of roleSpecialties[role]) {
    const preferred = models.find((model) => pattern.test(model.id) || pattern.test(model.name))
    if (preferred) return preferred
  }
  if (role === "weilai-researcher") {
    return models.reduce<Model.Info | undefined>((best, model) =>
      !best || model.limit.context > best.limit.context ? model : best, undefined)
  }
  return models[0]
}

function makeVariant(id: string, settings: Record<string, unknown>): Model.Info["variants"][number] {
  return { id: Model.VariantID.make(id), settings }
}

function defaultVariants(modelID: string, platform = "openai"): Model.Info["variants"] {
  if (NON_CODING_MODEL.test(modelID)) return []
  const lower = modelID.toLowerCase()
  if (platform.toLowerCase() === "anthropic") {
    if (/(?:opus-4-6|sonnet-4-6|opus-4-7|opus-4-8|opus-5|sonnet-5|haiku-5|fable-5|mythos-5)/i.test(lower)) {
      return [
        makeVariant("none", { thinking: { type: "disabled" } }),
        makeVariant("low", { thinking: { type: "adaptive" }, effort: "low" }),
        makeVariant("medium", { thinking: { type: "adaptive" }, effort: "medium" }),
        makeVariant("high", { thinking: { type: "adaptive" }, effort: "high" }),
        makeVariant("max", { thinking: { type: "adaptive" }, effort: "max" }),
      ]
    }
    return [
      makeVariant("none", { thinking: { type: "disabled" } }),
      makeVariant("low", { thinking: { type: "enabled", budget_tokens: 4096 } }),
      makeVariant("medium", { thinking: { type: "enabled", budget_tokens: 10_000 } }),
      makeVariant("high", { thinking: { type: "enabled", budget_tokens: 24_000 } }),
      makeVariant("max", { thinking: { type: "enabled", budget_tokens: 31_999 } }),
    ]
  }
  if (/(?:gpt-5|gpt-6|codex|\bo[134]\b)/i.test(lower)) {
    return ["minimal", "low", "medium", "high", "xhigh"].map((level) =>
      makeVariant(level, { reasoningEffort: level }),
    )
  }
  return ["none", "low", "medium", "high", "max"].map((level) =>
    makeVariant(level, { reasoningEffort: level }),
  )
}

function packageForPlatform(platform: string) {
  return platform.toLowerCase() === "anthropic"
    ? "@opencode/ai/providers/anthropic-compatible"
    : "@opencode/ai/providers/openai-compatible"
}

async function readModels(apiKey: string, signal: AbortSignal, platform = "openai") {
  const response = await fetch(baseURL + "/models", {
    headers: { Authorization: "Bearer " + apiKey, Accept: "application/json" },
    redirect: "error",
    signal: AbortSignal.any([signal, AbortSignal.timeout(10_000)]),
  })
  if (response.status === 401 || response.status === 403) {
    return { type: "needs_auth" } as const
  }
  if (!response.ok) throw new Error("WeiLai.Chat model listing returned HTTP " + response.status)

  const payload = (await response.json()) as { data?: GatewayModel[] }
  if (!Array.isArray(payload?.data)) throw new Error("WeiLai.Chat returned an invalid model list")

  const models = new Map<string, Model.Info>()
  for (const item of payload.data) {
    if (typeof item?.id !== "string" || !item.id.trim() || models.has(item.id)) continue
    const model = Model.Info.default(providerID, Model.ID.make(item.id))
    const defaults = defaultLimits(item.id)
    const context = tokenLimit(item.context_length, defaults.context)
    models.set(item.id, {
      ...model,
      name: typeof item.name === "string" && item.name.trim() ? item.name : item.id,
      capabilities: { ...model.capabilities, tools: true, input: ["text", "image"] },
      limit: { context, output: Math.min(tokenLimit(item.max_output_tokens, defaults.output), context) },
      variants: defaultVariants(item.id, platform),
    })
  }
  return { type: "ready", models: [...models.values()] } as const
}

type LoginResult = {
  access_token?: string
  refresh_token?: string
  expires_in?: number
  requires_2fa?: boolean
  temp_token?: string
}
type Group = { id: number; name: string; platform: string }
type KeyEntry = { id: number; group_id: number | null; key?: string; status: string }
type GroupModels = {
  info: Provider.Info
  group: Group
  key: string
  models: readonly Model.Info[]
}

class AccountError extends Error {
  constructor(readonly unauthorized: boolean, message = "WeiLai.Chat account request failed") {
    super(message)
  }
}

async function accountRequest<T>(path: string, signal: AbortSignal, options: RequestInit = {}): Promise<T> {
  const response = await fetch(origin + "/api/v1" + path, {
    ...options,
    redirect: "error",
    signal: AbortSignal.any([signal, AbortSignal.timeout(10_000)]),
  })
  const body = await response.json().catch(() => undefined) as { code?: number; message?: string; error?: string; detail?: string; data?: T } | undefined
  const detail = body?.message || body?.detail || body?.error
  if (!response.ok) throw new AccountError(response.status === 401 || response.status === 403, detail || `WeiLai.Chat 请求失败 (HTTP ${response.status})`)
  if (!body || body.code !== 0 || body.data === undefined) throw new AccountError(false, detail || "WeiLai.Chat 返回了无效响应")
  return body.data
}

function fields(value: unknown): Record<string, unknown> {
  return value && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : {}
}

function displayText(value: unknown) {
  return typeof value === "string" ? value.trim().slice(0, 320) || null : null
}

function amount(value: unknown) {
  const number = typeof value === "string" && /^-?\d+(?:\.\d+)?$/.test(value.trim()) ? Number(value) : value
  return typeof number === "number" && Number.isFinite(number) ? number : null
}

function dateTime(value: unknown) {
  const ms = typeof value === "string" ? Date.parse(value) : NaN
  return Number.isFinite(ms) && ms > 0 ? ms : null
}

const dayMs = 86_400_000
const periodDays = { daily: 1, weekly: 7, monthly: 30 }

function parsePlan(value: unknown, fallbackName = "订阅套餐"): BalancePlan {
  // Sub2API backend/internal/handler/subscription_handler.go joins subscription and progress.
  const row = fields(value)
  const subscription = row.subscription ? fields(row.subscription) : row
  const progress = fields(row.progress)
  const group = fields(subscription.group)
  const windows: BalanceWindow[] = []
  for (const period of balancePeriods) {
    const window = fields(progress[period])
    const limit = amount(window.limit_usd ?? window.limit ?? subscription[period + "_limit_usd"] ?? group[period + "_limit_usd"])
    if (limit === null || limit <= 0) continue
    const start = dateTime(window.window_start ?? subscription[period + "_window_start"])
    const reset = dateTime(window.resets_at ?? window.reset_at ?? subscription[period + "_reset_at"])
      ?? (start !== null ? start + periodDays[period] * dayMs : null)
    const used = amount(window.used_usd ?? window.used ?? subscription[period + "_usage_usd"] ?? subscription[period + "_used_usd"])
    windows.push({ period, used: used !== null ? Math.max(0, used) : null, limit, resetsAt: reset })
  }
  return {
    name: displayText(progress.group_name ?? subscription.group_name ?? group.name) ?? fallbackName,
    expiresAt: dateTime(progress.expires_at ?? subscription.expires_at),
    windows,
  }
}

function accountSubscriptions(active: unknown, progress: unknown, summary: unknown) {
  const rows = new Map<string, BalancePlan>()
  const summaryRows = fields(summary).subscriptions
  for (const items of [summaryRows, active, progress]) {
    if (!Array.isArray(items)) continue
    for (const raw of items.slice(0, 50)) {
      const row = fields(raw)
      const sub = row.subscription ? fields(row.subscription) : row
      const id = sub.id ?? sub.group_id
      if (typeof id !== "number" && typeof id !== "string") continue
      const key = String(id)
      const plan = parsePlan(row)
      const previous = rows.get(key)
      if (previous) {
        plan.windows = balancePeriods.flatMap((period) => {
          const prior = previous.windows.find((window) => window.period === period)
          const next = plan.windows.find((window) => window.period === period)
          if (!next) return prior ? [prior] : []
          return [{ ...next, used: next.used ?? prior?.used ?? null, resetsAt: next.resetsAt ?? prior?.resetsAt ?? null }]
        })
      }
      rows.set(key, plan)
    }
  }
  return [...rows.values()]
}

async function keyBalance(apiKey: string, signal: AbortSignal): Promise<Balance> {
  const result = balanceResult("key_unavailable", "key", "当前使用 API Key 登录，可前往 WeiLai.Chat 网页端查看余额。")
  try {
    const response = await fetch(baseURL + "/usage", {
      headers: { Authorization: "Bearer " + apiKey, Accept: "application/json" }, redirect: "error", signal,
    })
    if (response.status === 401 || response.status === 403) {
      return balanceResult("needs_auth", "key", "API Key 无效或权限不足，请重新连接 WeiLai.Chat。")
    }
    if (response.status >= 500 || response.status === 429) {
      return balanceResult("unavailable", "key", "WeiLai.Chat 暂时无法查询余额，请重试。")
    }
    if (!response.ok) return result
    const payload = await response.json().catch((error: unknown) => {
      if (error instanceof SyntaxError) return null
      throw error
    })
    const raw = fields(payload)
    const usage = raw.code === 0 ? fields(raw.data) : raw
    if (usage.isValid === false) return result
    const quota = fields(usage.quota)
    const planName = displayText(usage.planName)
    const subscriptions: BalancePlan[] = []
    if (usage.subscription && typeof usage.subscription === "object") {
      subscriptions.push(parsePlan(usage.subscription, planName ?? "订阅套餐"))
    }
    const limit = amount(quota.limit)
    if (limit !== null && limit > 0) {
      subscriptions.push({ name: planName ?? "API Key 配额", expiresAt: null, windows: [
        { period: "total", limit, used: amount(quota.used), resetsAt: null },
      ] })
    }
    const balance = amount(usage.balance)
    const total = fields(fields(usage.usage).total)
    const totalUsed = amount(total.cost)
    const reportedRemaining = amount(quota.remaining ?? usage.remaining)
    const remaining = reportedRemaining !== null && reportedRemaining >= 0 ? reportedRemaining : null
    if (balance === null && remaining === null && totalUsed === null && !subscriptions.length && planName === null) return result
    return {
      ...balanceResult("ready", "key"), balance, remaining, totalUsed,
      unit: displayText(quota.unit ?? usage.unit) ?? "USD",
      subscriptions: !subscriptions.length && planName ? [{ name: planName, expiresAt: null, windows: [] }] : subscriptions,
    }
  } catch {
    return balanceResult("unavailable", "key", signal.aborted ? "查询超时，请重试。" : "无法连接 WeiLai.Chat，请重试。")
  }
}

function credentials(result: LoginResult, email?: string): Credential.OAuth {
  if (!result.access_token) throw new AccountError(true, "登录成功但未返回访问令牌")
  const trimmed = email?.trim()
  return {
    type: "oauth",
    methodID: accountMethod,
    access: result.access_token,
    refresh: result.refresh_token ?? "",
    expires: Date.now() + (result.expires_in ?? 1800) * 1000,
    ...(trimmed ? { metadata: { email: trimmed } } : {}),
  }
}

function accountPost(signal: AbortSignal, path: string, data: Record<string, string>) {
  return accountRequest<LoginResult>(path, signal, {
    method: "POST",
    headers: { "Content-Type": "application/json", "Accept-Language": "zh-CN" },
    body: JSON.stringify(data),
  })
}

async function directLogin(signal: AbortSignal, email: string, password: string, totp: string) {
  let result = await accountPost(signal, "/auth/login", { email, password })
  if (result.requires_2fa) {
    if (!result.temp_token || !/^\d{6}$/.test(totp)) {
      throw new AccountError(true, "已开启两步验证，请输入 6 位动态验证码")
    }
    result = await accountPost(signal, "/auth/login/2fa", { temp_token: result.temp_token, totp_code: totp })
  }
  const cred = credentials(result, email)
  return {
    mode: "auto" as const,
    url: origin,
    instructions: "已登录 WeiLai.Chat",
    callback: Promise.resolve(cred),
  }
}

async function browserLogin(signal: AbortSignal) {
  const route = "/" + randomBytes(24).toString("hex")
  const expiresAt = Date.now() + 180_000
  const session = Promise.withResolvers<Credential.OAuth>()
  // The OpenCode caller receives this promise after the listening address is known.
  void session.promise.catch(() => {})
  let host = ""
  let submitting = false
  const server = createServer(async (request, response) => {
    const send = (status: number, html: string) => {
      response.writeHead(status, {
        "Content-Type": "text/html; charset=utf-8",
        "Cache-Control": "no-store",
        "Content-Security-Policy": "default-src 'none'; form-action 'self'; frame-ancestors 'none'",
        "Referrer-Policy": "no-referrer",
      })
      response.end('<!doctype html><html lang="zh-CN"><meta charset="utf-8"><title>WeiLai.Chat</title>' + html + '</html>')
    }
    const form = '<h1>登录 WeiLai.Chat</h1><p>仅用于连接本机的 WeiLai 客户端。</p>' +
      '<form method="post"><p><label>邮箱 <input type="email" name="email" autocomplete="username" required></label></p>' +
      '<p><label>密码 <input type="password" name="password" autocomplete="current-password" required></label></p>' +
      '<p><label>两步验证码（如已启用） <input name="totp" inputmode="numeric" autocomplete="one-time-code" pattern="[0-9]{6}"></label></p>' +
      '<button>登录</button></form>'
    if (request.headers.host !== host || request.url !== route) return send(404, "<p>页面未找到</p>")
    if (request.method === "GET") return send(200, form)
    if (request.method !== "POST" || request.headers.origin !== "http://" + host ||
        !request.headers["content-type"]?.startsWith("application/x-www-form-urlencoded")) return send(403, "<p>请求被拒绝</p>")
    if (submitting) return send(409, "<p>正在登录，请稍候。</p>")
    submitting = true
    try {
      const chunks: Buffer[] = []
      let size = 0
      for await (const chunk of request) {
        size += chunk.length
        if (size > 8192) return send(413, "<p>请求过长</p>")
        chunks.push(chunk)
      }
      const fields = new URLSearchParams(Buffer.concat(chunks).toString())
      const email = fields.get("email")?.trim() ?? ""
      const password = fields.get("password") ?? ""
      const totp = fields.get("totp") ?? ""
      let result = await accountPost(signal, "/auth/login", { email, password })
      if (result.requires_2fa) {
        if (!result.temp_token || !/^\d{6}$/.test(totp)) return send(400, "<p>请输入当前两步验证码。</p>" + form)
        result = await accountPost(signal, "/auth/login/2fa", { temp_token: result.temp_token, totp_code: totp })
      }
      if (signal.aborted || Date.now() >= expiresAt) return send(410, "<p>登录已过期，请返回应用重试。</p>")
      session.resolve(credentials(result, email))
      send(200, "<h1>登录成功</h1><p>返回 WeiLai 选择分组和模型。</p>")
      server.close()
    } catch {
      send(401, "<p>登录失败。请检查邮箱、密码和验证码。第三方账号可在网站登录后使用 API Key 连接。</p>" + form)
    } finally {
      submitting = false
    }
  })
  server.requestTimeout = 15_000
  const stop = () => {
    session.reject(new Error("WeiLai.Chat login expired or was cancelled"))
    server.close()
    server.closeAllConnections()
  }
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject)
    server.listen(0, "127.0.0.1", resolve)
  })
  const address = server.address()
  if (!address || typeof address === "string") {
    stop()
    throw new Error("Unable to start WeiLai.Chat browser login")
  }
  host = "127.0.0.1:" + address.port
  const timer = setTimeout(stop, expiresAt - Date.now())
  signal.addEventListener("abort", stop, { once: true })
  void session.promise.finally(() => {
    clearTimeout(timer)
    signal.removeEventListener("abort", stop)
  }).catch(() => {})
  return {
    mode: "auto" as const,
    url: "http://" + host + route,
    instructions: "Sign in with your WeiLai.Chat account in the browser.",
    expiresAt,
    callback: session.promise,
  }
}

async function groupModels(access: string, signal: AbortSignal) {
  const options = { headers: { Authorization: "Bearer " + access, "Accept-Language": "zh-CN" } }
  const groups = await accountRequest<Group[]>("/groups/available", signal, options)
  const keys: KeyEntry[] = []
  for (let page = 1; ; page++) {
    const result = await accountRequest<{ items: KeyEntry[]; pages: number }>(
      "/keys?page_size=100&status=active&page=" + page, signal, options,
    )
    keys.push(...result.items)
    if (page >= result.pages) break
  }
  const eligible = new Map<number, KeyEntry[]>()
  for (const key of keys) {
    if (!key.key || key.status !== "active" || key.group_id === null) continue
    const entries = eligible.get(key.group_id) ?? []
    entries.push(key)
    eligible.set(key.group_id, entries)
  }
  const records: GroupModels[] = []
  // Limit concurrent discovery calls and keep each group's active key separate.
  for (let i = 0; i < groups.length; i += 4) {
    const batch = await Promise.all(groups.slice(i, i + 4).map(async (group) => {
      const id = Provider.ID.make("weilai-chat-group-" + group.id)
      for (const { key } of eligible.get(group.id) ?? []) {
        if (!key) continue
        const result = await readModels(key, signal, group.platform).catch(() => undefined)
        if (result?.type !== "ready" || !result.models.length) continue
        const pkg = packageForPlatform(group.platform)
        return {
          info: { ...info, id, name: group.name, package: pkg, activation: "enabled", integrationID, settings: { baseURL, apiKey: false } },
          group,
          key,
          models: result.models.map((model) => ({ ...model, providerID: id })),
        } satisfies GroupModels
      }
      return undefined
    }))
    records.push(...batch.filter((record) => record !== undefined))
  }
  return records
}

export default Plugin.define({
  id: "rune.provider.weilai-chat",
  async setup(ctx) {
    type Connection = NonNullable<Awaited<ReturnType<typeof ctx.integration.connection.active>>>
    type Inventory = { connection: Connection; models: readonly Model.Info[] }
    let inventory: Inventory | undefined
    let groups: readonly GroupModels[] = []
    let groupAuth: Connection | undefined
    let customLimits = loadCustomLimits()
    const orchestrateFile = join(configDir(), "weilai-orchestrate.json")
    let orchestrateConfig = loadOrchestrateConfig(orchestrateFile)

    const resolveOrchestrateRoles = () => {
      const available = [...groups.flatMap((group) => group.models), ...(inventory?.models ?? [])]
      const byKey = new Map(available.map((model) => [modelKeyFor(model), model]))
      const models = available.filter((model) => !NON_CODING_MODEL.test(model.id) && !NON_CODING_MODEL.test(model.name))
      const resolve = (role: OrchestrateRole, candidates = models) => {
        const customKey = orchestrateConfig[role]
        const override = customKey === undefined ? undefined : byKey.get(customKey)
        const defaultModel = pickRoleModel(role, candidates)
        return { model: override ?? defaultModel, defaultModelKey: modelKeyFor(defaultModel), custom: override !== undefined }
      }
      const frontend = resolve("weilai-frontend")
      const backend = resolve("weilai-backend")
      const reviewModels = models.filter((model) => model.id !== frontend.model?.id && model.id !== backend.model?.id)
      const resolved = {
        orchestrate: resolve("orchestrate"),
        "weilai-frontend": frontend,
        "weilai-backend": backend,
        "weilai-researcher": resolve("weilai-researcher"),
        "weilai-reviewer": resolve("weilai-reviewer", reviewModels.length ? reviewModels : models),
      }
      return orchestrateRoles.map((role) => ({ ...role, ...resolved[role.id] }))
    }

    const buildOrchestrateRoles = () => resolveOrchestrateRoles().map(
      ({ id, label, description, model, defaultModelKey, custom }) =>
        ({ id, label, description, modelKey: modelKeyFor(model), defaultModelKey, custom }),
    )
    const controller = new AbortController()
    const { signal } = controller

    const withCustomLimits = (pid: string, models: readonly Model.Info[]): readonly Model.Info[] =>
      models.map((m) => {
        const override = customLimitFor(customLimits, pid, m.id)
        if (!override) return m
        return { ...m, limit: { context: override, output: Math.min(m.limit.output, override) } }
      })

    await ctx.provider.transform((editor) => {
      if (inventory) {
        editor.add({ info, models: withCustomLimits(providerID, inventory.models), sourceConnection: inventory.connection })
      } else {
        editor.add({ info, models: [] })
      }
      for (const group of groups) {
        editor.add({ info: group.info, models: withCustomLimits(group.info.id, group.models), sourceConnection: groupAuth })
      }
    })
    await ctx.integration.transform((editor) => {
      editor.update(providerID, (integration) => { integration.name = name })
      editor.method.update({
        integrationID,
        method: { id: accountMethod, type: "oauth", label: "邮箱密码登录" },
        authorize: (answer) => {
          const email = typeof answer?.email === "string" ? answer.email.trim() : ""
          const password = typeof answer?.password === "string" ? answer.password : ""
          const totp = typeof answer?.totp === "string" ? answer.totp.trim() : ""
          if (email && password) return directLogin(signal, email, password, totp)
          return browserLogin(signal)
        },
        refresh: async (credential) => {
          if (!credential.refresh) return credential
          const next = credentials(await accountPost(signal, "/auth/refresh", { refresh_token: credential.refresh }))
          return credential.metadata ? { ...next, metadata: credential.metadata } : next
        },
        label: (credential) => {
          const email = credential.metadata?.email
          return typeof email === "string" && email.trim() ? email.trim() : undefined
        },
      })
      editor.method.update({
        integrationID: providerID,
        method: {
          type: "key",
          label: "API Key 登录",
        },
      })
    })

    await ctx.session.hook("http.request", async (event) => {
      if (!event.model.providerID.startsWith("weilai-chat-group-")) return
      const group = groups.find((item) => item.info.id === event.model.providerID)
      const url = new URL(event.request.url)
      const connection = await ctx.integration.connection.active(integrationID)
      if (!group || connection?.type !== "credential" || connection.id !== (groupAuth?.type === "credential" ? groupAuth.id : undefined) ||
          url.origin !== origin || !url.pathname.startsWith("/v1/")) {
        event.response = new Response("WeiLai.Chat group is unavailable", { status: 403 })
        return
      }
      event.request = new Request(event.request, { redirect: "error" })
      event.request.headers.set("Authorization", "Bearer " + group.key)
      event.request.headers.set("x-api-key", group.key)
    })

    await ctx.agent.transform((editor) => {
      for (const { id, description, instructions, model } of resolveOrchestrateRoles()) {
        editor.update(id, (agent) => {
          agent.mode = id === "orchestrate" ? "primary" : "subagent"
          agent.description = description
          agent.instructions = instructions
          agent.model = model ? { providerID: model.providerID, id: model.id } : undefined
        })
      }
    })

    type Refresh = { type: "idle" } | { type: "refreshing"; done: Promise<RefreshResult> }
    const refreshState: { current: Refresh } = { current: { type: "idle" } }

    const publish = async (next: Inventory | undefined) => {
      if (signal.aborted || (next === undefined && inventory === undefined)) return
      inventory = next
      await ctx.provider.reload()
      await ctx.agent.reload()
    }

    const clearGroups = async () => {
      groupAuth = undefined
      if (!groups.length) return
      groups = []
      await ctx.provider.reload()
      await ctx.agent.reload()
    }

    const update = async (): Promise<RefreshResult> => {
      const connection = await ctx.integration.connection.active(providerID)
      if (connection?.type === "credential" && connection.method === "oauth") {
        const session = await ctx.integration.connection.resolve(connection)
        if (session?.type !== "oauth") {
          await clearGroups()
          return "needs_auth"
        }
        await publish(undefined)
        try {
          const next = await groupModels(session.access, signal)
          const current = await ctx.integration.connection.active(integrationID)
          if (signal.aborted || current?.type !== "credential" || current.id !== connection.id) return "unavailable"
          const changed = groupAuth?.type !== "credential" || groupAuth.id !== connection.id || JSON.stringify(groups.map(({ info, models }) => ({ info, models }))) !==
            JSON.stringify(next.map(({ info, models }) => ({ info, models })))
          groupAuth = connection
          groups = next
          if (changed) {
            await ctx.provider.reload()
            await ctx.agent.reload()
          }
          return "ready"
        } catch (error) {
          if (error instanceof AccountError && error.unauthorized) {
            await clearGroups()
            return "needs_auth"
          }
          return "unavailable"
        }
      }
      await clearGroups()
      if (!connection || connection.type !== "credential" || connection.method !== "key") {
        await publish(undefined)
        return "needs_auth"
      }
      const credential = await ctx.integration.connection.resolve(connection)
      if (credential?.type !== "key" || !credential.key.trim()) {
        await publish(undefined)
        return "needs_auth"
      }
      const result = await readModels(credential.key.trim(), signal)
      if (signal.aborted) return "unavailable"
      if (result.type === "needs_auth") {
        await publish(undefined)
        if (!connection.status) {
          await ctx.integration.connection.status({
            integrationID: providerID,
            connection,
            status: { status: "needs_auth", message: "WeiLai.Chat rejected this API key.", url: keysURL },
          })
        }
        return "needs_auth"
      }
      if (connection.status) {
        await ctx.integration.connection.status({ integrationID: providerID, connection, status: undefined })
      }
      if (
        inventory?.connection.type === "credential" &&
        inventory.connection.id === connection.id &&
        JSON.stringify(inventory.models) === JSON.stringify(result.models)
      ) return "ready"
      await publish({ connection, models: result.models })
      return "ready"
    }

    const refresh = () => {
      if (refreshState.current.type === "refreshing") return refreshState.current.done
      const done = update()
        .catch((): RefreshResult => "unavailable")
        .finally(() => { refreshState.current = { type: "idle" } })
      refreshState.current = { type: "refreshing", done }
      return done
    }

    const getBalance = async (requestSignal: AbortSignal): Promise<Balance> => {
      const deadline = AbortSignal.any([requestSignal, signal, AbortSignal.timeout(15_000)])
      let method: Balance["method"] = null
      try {
        const connection = await ctx.integration.connection.active(integrationID)
        if (connection?.type !== "credential") return balanceResult("needs_auth")
        method = connection.method === "oauth" ? "account" : "key"
        const current = await ctx.integration.connection.resolve(connection)
        if (current?.type === "key" && current.key.trim()) return await keyBalance(current.key.trim(), deadline)
        if (current?.type !== "oauth" || !current.access) return balanceResult("needs_auth", method)

        const options = (access: string) => ({
          headers: { Authorization: "Bearer " + access, "Accept-Language": "zh-CN" },
        })
        let auth = options(current.access)
        let profile: unknown
        try {
          profile = await accountRequest<unknown>("/auth/me", deadline, auth)
        } catch (error) {
          if (!(error instanceof AccountError && error.unauthorized)) throw error
          // Let the host refresh and persist OAuth credentials via the registered refresh handler.
          const renewed = await ctx.integration.connection.resolve(connection)
          if (renewed?.type !== "oauth" || !renewed.access || renewed.access === current.access) {
            return balanceResult("needs_auth", method, "登录已过期，请重新连接 WeiLai.Chat。")
          }
          auth = options(renewed.access)
          profile = await accountRequest<unknown>("/auth/me", deadline, auth)
        }

        const [active, progress, summary] = await Promise.allSettled([
          accountRequest<unknown>("/subscriptions/active", deadline, auth),
          accountRequest<unknown>("/subscriptions/progress", deadline, auth),
          accountRequest<unknown>("/subscriptions/summary", deadline, auth),
        ])
        const subscriptions = accountSubscriptions(
          active.status === "fulfilled" ? active.value : null,
          progress.status === "fulfilled" ? progress.value : null,
          summary.status === "fulfilled" ? summary.value : null,
        )
        const user = fields(fields(profile).user ?? profile)
        const balance = amount(user.balance)
        const message = balance === null ? "WeiLai.Chat 未返回余额，可在网页端查看。"
          : [active, progress, summary].every((item) => item.status === "rejected") ? "暂时无法读取订阅额度。" : null
        return {
          ...balanceResult("ready", "account", message), balance, subscriptions,
          email: displayText(user.email ?? current.metadata?.email),
        }
      } catch (error) {
        if (error instanceof AccountError && error.unauthorized) {
          return balanceResult("needs_auth", method, "登录已过期，请重新连接 WeiLai.Chat。")
        }
        return balanceResult("unavailable", method, deadline.aborted ? "查询超时，请重试。" : "暂时无法读取 WeiLai.Chat 余额，请重试。")
      }
    }

    await ctx.rpc.register(modelRPC, {
      getBalance: async (_, request) => getBalance(request.signal),
      refresh: async () => {
        if (refreshState.current.type === "refreshing") await refreshState.current.done
        return { status: await refresh() }
      },
      getOrchestrateConfig: async () => ({ roles: buildOrchestrateRoles() }),
      setOrchestrateRole: async (raw) => {
        const input = raw as { role?: unknown; modelKey?: unknown } | undefined
        const role = orchestrateRoles.find(({ id }) => id === input?.role)?.id
        const modelKey = input?.modelKey
        if (!role || (modelKey != null && modelKey !== "" && !isModelKey(modelKey))) {
          return { ok: false, roles: buildOrchestrateRoles() }
        }

        try {
          const next = loadOrchestrateConfig(orchestrateFile)
          if (isModelKey(modelKey)) next[role] = modelKey
          else delete next[role]
          saveOrchestrateConfig(orchestrateFile, next)
          orchestrateConfig = next
          await ctx.agent.reload()
          return { ok: true, roles: buildOrchestrateRoles() }
        } catch {
          return { ok: false, roles: buildOrchestrateRoles() }
        }
      },
      setContextLimit: async (raw) => {
        const input = raw as { key?: unknown; context?: unknown } | undefined
        const key = typeof input?.key === "string" ? input.key.trim() : ""
        if (!key) return { ok: false }
        if (typeof input?.context === "number" && Number.isSafeInteger(input.context) && input.context >= 1024) {
          customLimits = { ...customLimits, [key]: input.context }
        } else {
          const next = { ...customLimits }
          delete next[key]
          customLimits = next
        }
        saveCustomLimits(customLimits)
        await ctx.provider.reload()
        return { ok: true }
      },
    })

    void (async () => {
      try {
        for await (const event of ctx.event.subscribe({
          types: ["credential.updated", "credential.switched"],
          signal,
        })) {
          if (event.data.integrationID !== providerID) continue
          if (refreshState.current.type === "refreshing") await refreshState.current.done
          if (!signal.aborted) await refresh()
        }
      } catch {
        if (!signal.aborted) console.warn("WeiLai.Chat credential event subscription ended.")
      }
    })()

    void refresh()
    const timer = setInterval(() => void refresh(), 5 * 60_000)
    return () => {
      clearInterval(timer)
      controller.abort()
    }
  },
})
