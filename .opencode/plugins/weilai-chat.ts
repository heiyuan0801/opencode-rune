// WeiLai bundled: weilai-chat.ts
import { createHash, createHmac, randomBytes } from "node:crypto"
import { closeSync, constants, fstatSync, lstatSync, mkdirSync, openSync, readFileSync, readSync, realpathSync, renameSync, rmSync, writeFileSync } from "node:fs"
import { lookup } from "node:dns/promises"
import { createServer } from "node:http"
import { request as httpsRequest } from "node:https"
import { isIP } from "node:net"
import { fileURLToPath } from "node:url"
import { homedir } from "node:os"
import { dirname, isAbsolute, join, resolve } from "node:path"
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

type ImageModel = {
  protocol: "weilai" | "openai" | "gemini"
  binding: string
  key: string
  providerID: string
  groupName: string
  modelID: string
  name: string
  dedicated: boolean
}
type ImageRecord = ImageTurn & {
  modelKey: string
  binding: string
  id: string
  createdAt: number
  prompt: string
  revisedPrompt: string | null
  modelID: string
  groupName: string
  size: string
  mime: string
  filePath: string
  bytesSize: number
}

const rpcString = { type: "string" } as const
const rpcNumber = { type: "number" } as const
const rpcBool = { type: "boolean" } as const
function rpcObject<const P, const K extends readonly (keyof P & string)[]>(properties: P, required: K) {
  return { type: "object", properties, required, additionalProperties: false } as const
}
const imageModelSchema = rpcObject({
  protocol: rpcString, binding: rpcString,
  key: rpcString, providerID: rpcString, groupName: rpcString, modelID: rpcString, name: rpcString, dedicated: rpcBool,
}, ["key", "providerID", "groupName", "modelID", "name", "dedicated"])
const imageRecordSchema = rpcObject({
  threadID: rpcString, turnID: rpcString, parentID: nullableText, quality: rpcString, origin: { enum: ["local"] },
  modelKey: rpcString, binding: rpcString, responseText: nullableText,
  id: rpcString, createdAt: rpcNumber, prompt: rpcString, revisedPrompt: nullableText, modelID: rpcString,
  groupName: rpcString, size: rpcString, mime: rpcString, filePath: rpcString, bytesSize: rpcNumber,
}, ["id", "createdAt", "prompt", "revisedPrompt", "modelID", "groupName", "size", "mime", "filePath", "bytesSize"])
const imageHistorySchema = { type: "array", items: imageRecordSchema } as const
const imageResultSchema = rpcObject({
  ok: rpcBool, status: { enum: ["ready", "needs_auth", "error"] }, images: imageHistorySchema, message: nullableText,
  unconfirmed: rpcBool, archiveVersion: rpcString, archiveTotal: rpcNumber,
}, ["ok", "status", "images", "message"])

const modelRPC = Rpc.define({
  id: "rune.weilai-chat",
  methods: {
    listImageModels: {
      input: rpcObject({ limit: { type: "integer" } }, []),
      output: rpcObject({
        status: { enum: ["ready", "needs_auth", "unavailable"] },
        models: { type: "array", items: imageModelSchema }, history: imageHistorySchema, message: nullableText,
        storageDir: nullableText, archiveTotal: rpcNumber, archiveVersion: rpcString, canImport: rpcBool,
      }, ["status", "models", "history", "message", "storageDir"]),
    },
    generateImage: {
      input: rpcObject({
        modelKey: rpcString, prompt: rpcString, size: rpcString, n: { type: "integer" },
        quality: rpcString, referenceImagePath: nullableText, referenceBase64: nullableText,
        binding: nullableText, threadID: nullableText, turnID: rpcString, referenceID: nullableText, allowTransfer: rpcBool,
      }, ["modelKey", "prompt"]),
      output: imageResultSchema,
    },
    importImage: {
      input: rpcObject({
        turnID: rpcString, threadID: nullableText, referenceBase64: rpcString, label: rpcString,
      }, ["turnID", "referenceBase64", "label"]),
      output: imageResultSchema,
    },
    cancelImage: {
      input: rpcObject({ turnID: rpcString }, ["turnID"]),
      output: rpcObject({ ok: rpcBool }, ["ok"]),
    },
    readImage: {
      input: rpcObject({ id: rpcString }, ["id"]),
      output: rpcObject({
        ok: rpcBool, mime: nullableText, dataBase64: nullableText, filePath: nullableText, message: nullableText,
      }, ["ok", "mime", "dataBase64", "filePath", "message"]),
    },
    deleteImageHistory: {
      input: rpcObject({ id: nullableText, clearAll: rpcBool, archiveVersion: rpcString }, []),
      output: rpcObject({ ok: rpcBool }, ["ok"]),
    },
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
    modelAccess: {
      input: rpcObject({ provider: rpcString, model: rpcString }, ["provider", "model"]),
      output: rpcObject({ available: rpcBool, owner: rpcString }, ["available", "owner"]),
    },
    refresh: {
      input: { type: "object", additionalProperties: false },
      output: {
        type: "object",
        properties: {
          status: { enum: ["ready", "needs_auth", "unavailable"] },
          identity: { enum: ["connected", "needs_auth", "unconfirmed"] },
          modelCount: rpcNumber, failedGroups: { type: "array", items: rpcString },
          reason: rpcString, stale: rpcBool, message: rpcString,
        },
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
type RefreshResult = {
  status: "ready" | "needs_auth" | "unavailable"
  identity: "connected" | "needs_auth" | "unconfirmed"
  modelCount: number
  failedGroups: string[]
  reason: string
  stale: boolean
  message: string
}

function failureReason(error: unknown) {
  return error instanceof Error && (error.name === "TimeoutError" || error.name === "AbortError") ? "timeout" : "offline"
}

function refreshResult(reason: string, count = 0, failedGroups: string[] = [], stale = false): RefreshResult {
  const messages: Record<string, string> = {
    ready: "已同步 " + count + " 个模型",
    partial: "已同步 " + count + " 个模型，以下分组未加载：" + failedGroups.slice(0, 6).join("、") + "。可重新刷新",
    needs_auth: "凭据已失效或无权限，请重新登录",
    no_groups: "当前账号没有可用分组，请检查账号权限",
    no_keys: "没有有效的分组密钥，请在 WeiLai.Chat 启用后刷新",
    rejected: "分组密钥无效或无权限，请检查后刷新",
    empty: "接口返回的模型列表为空，请检查模型权限后刷新",
    timeout: "获取模型超时，请重新刷新",
    offline: "暂时无法获取模型，请检查网络后刷新",
    changed: "登录凭据已变更，请刷新当前账号",
  }
  const status = reason === "needs_auth" ? "needs_auth" : count && !stale ? "ready" : "unavailable"
  return {
    status, modelCount: count, failedGroups, reason, stale,
    identity: status === "needs_auth" ? "needs_auth" : ["changed", "offline", "timeout"].includes(reason) ? "unconfirmed" : "connected",
    message: (messages[reason] ?? messages.offline) + (stale ? "。上次目录已过期，仅供查看" : ""),
  }
}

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
  return typeof value === "string" && /^[^:\s]+:[^:\s][^\r\n\0]*$/.test(value) && value === value.trim()
}

function modelKeyFor(model: Pick<Model.Info, "providerID" | "id"> | undefined): string {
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

function saveOverrides(file: string, config: OrchestrateConfig | Record<string, number>) {
  mkdirSync(dirname(file), { recursive: true })
  const temp = file + "." + randomBytes(8).toString("hex") + ".tmp"
  try {
    writeFileSync(temp, JSON.stringify(config, null, 2) + "\n", { encoding: "utf8", flag: "wx", mode: 0o600 })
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

async function readModels(apiKey: string, signal: AbortSignal, group?: Group) {
  const platform = group?.platform ?? "openai"
  const request = AbortSignal.any([signal, AbortSignal.timeout(10_000)])
  const response = await fetch(baseURL + "/models", {
    headers: { Authorization: "Bearer " + apiKey, Accept: "application/json" },
    redirect: "error",
    signal: request,
  })
  if (response.status === 401 || response.status === 403) {
    return { type: "needs_auth" } as const
  }
  if (!response.ok) throw new Error("WeiLai.Chat model listing returned HTTP " + response.status)

  const payload = (await response.json()) as { data?: GatewayModel[] }
  if (!Array.isArray(payload?.data)) throw new Error("WeiLai.Chat returned an invalid model list")
  if (!payload.data.length && ["openai", "composite"].includes(platform.toLowerCase())) {
    const { readCodexCatalog } = await import("../lib/weilai-catalog.ts")
    return readCodexCatalog(providerID, apiKey, request, group ? undefined : name)
  }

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
  return { type: "ready", models: [...models.values()], providerName: undefined } as const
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
  const body = await response.json().catch(() => undefined) as { code?: number; reason?: string; data?: T } | undefined
  // Never forward a response body that could echo a password, OTP or token.
  if (!response.ok || !body || body.code !== 0 || body.data == null) {
    const status = response.ok ? body?.code : response.status
    const unauthorized = status === 401 || status === 403
    if (status === 429) throw new AccountError(false, "请求过于频繁，请稍后重试")
    if (path === "/auth/login") {
      switch (body?.reason) {
        case "TURNSTILE_VERIFICATION_FAILED":
        case "TENCENT_CAPTCHA_VERIFICATION_FAILED":
        case "ALIYUN_CAPTCHA_VERIFICATION_FAILED":
          throw new AccountError(false, "网站要求人机验证，请改用 API Key 登录或联系站点管理员")
        case "INVALID_CREDENTIALS":
          throw new AccountError(true, "邮箱或密码错误，请检查后重试")
        case "INVALID_EMAIL":
          throw new AccountError(false, "请检查邮箱格式")
      }
      if (unauthorized) throw new AccountError(true, "登录未获授权，请检查邮箱、密码和账号状态")
    }
    if (path === "/auth/login/2fa" && (unauthorized || status === 400)) {
      throw new AccountError(true, "两步验证码无效或已过期，请输入新的 6 位动态验证码")
    }
    throw new AccountError(unauthorized, response.ok ? "WeiLai.Chat 返回了无效响应" : `WeiLai.Chat 请求失败 (HTTP ${response.status})`)
  }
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

function credentials(result: LoginResult, email?: string, previousRefresh = ""): Credential.OAuth {
  if (typeof result.access_token !== "string" || !result.access_token.trim()) throw new AccountError(true, "登录成功但未返回访问令牌")
  const trimmed = email?.trim()
  return {
    type: "oauth",
    methodID: accountMethod,
    access: result.access_token,
    refresh: typeof result.refresh_token === "string" && result.refresh_token.trim() ? result.refresh_token : previousRefresh,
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

async function emailCredential(signal: AbortSignal, email: string, password: string, totp: string) {
  if (!/^[^@\s]+@[^@\s]+$/.test(email)) throw new AccountError(false, "请检查邮箱格式")
  let result = await accountPost(signal, "/auth/login", { email, password })
  if (result.requires_2fa) {
    if (!result.temp_token || !/^\d{6}$/.test(totp)) {
      throw new AccountError(true, "已开启两步验证，请输入 6 位动态验证码")
    }
    result = await accountPost(signal, "/auth/login/2fa", { temp_token: result.temp_token, totp_code: totp })
  }
  return credentials(result, email)
}

function loginFailure(error: unknown) {
  // AccountError messages are local constants. Never return a raw response, fetch error or form answer.
  if (error instanceof AccountError) return error.message
  if (error instanceof Error && error.name === "TimeoutError") return "连接 WeiLai.Chat 超时，请重试"
  return "无法连接到 WeiLai.Chat，请检查网络后重试"
}

async function directLogin(signal: AbortSignal, email: string, password: string, totp: string) {
  const callback = emailCredential(signal, email, password, totp).catch((error) => {
    throw new Error(loginFailure(error))
  })
  // Older desktops start their short polling window as soon as authorize returns.
  // Settle first, but report login failures via the attempt (packages/core/src/integration.ts).
  // Throwing from authorize turns all provider errors into the same local HTTP 400.
  await callback.catch(() => {})
  return {
    mode: "auto" as const,
    url: origin,
    instructions: "请返回 WeiLai 查看登录结果",
    callback,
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
      const credential = await emailCredential(signal, email, password, totp)
      if (signal.aborted || Date.now() >= expiresAt) return send(410, "<p>登录已过期，请返回应用重试。</p>")
      session.resolve(credential)
      send(200, "<h1>登录成功</h1><p>返回 WeiLai 选择分组和模型。</p>")
      server.close()
    } catch (error) {
      const message = loginFailure(error).replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;")
      send(error instanceof AccountError && error.unauthorized ? 401 : 400, "<p>" + message + "</p>" + form)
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
  if (!Array.isArray(groups)) throw new AccountError(false)
  for (let page = 1; groups.length; page++) {
    signal.throwIfAborted()
    const result = await accountRequest<{ items: KeyEntry[]; pages: number }>(
      "/keys?page_size=100&status=active&page=" + page, signal, options,
    )
    if (!Array.isArray(result?.items)) throw new AccountError(false)
    keys.push(...result.items)
    if (!result.items.length || page >= result.pages) break
    if (!Number.isSafeInteger(result.pages)) throw new AccountError(false)
  }
  const eligible = new Map<number, KeyEntry[]>()
  for (const key of keys) {
    if (!key.key || key.status !== "active" || key.group_id === null) continue
    const entries = eligible.get(key.group_id) ?? []
    entries.push(key)
    eligible.set(key.group_id, entries)
  }
  const records: GroupModels[] = []
  const failures = new Map<number, string>()
  // Limit concurrent discovery calls and keep each group's active key separate.
  for (let i = 0; i < groups.length; i += 4) {
    const batch = await Promise.all(groups.slice(i, i + 4).map(async (group) => {
      const id = Provider.ID.make("weilai-chat-group-" + group.id)
      let reason = "no_keys"
      for (const { key } of eligible.get(group.id) ?? []) {
        signal.throwIfAborted()
        if (!key) continue
        const result = await readModels(key, signal, group).catch((error) => {
          reason = failureReason(error)
          return undefined
        })
        if (!result) continue
        if (result.type !== "ready" || !result.models.length) {
          reason = result.type === "needs_auth" ? "rejected" : "empty"
          continue
        }
        const pkg = packageForPlatform(group.platform)
        return {
          info: { ...info, id, name: group.name, package: pkg, activation: "enabled", integrationID, settings: { baseURL, apiKey: false } },
          group,
          key,
          models: result.models.map((model) => ({ ...model, providerID: id })),
        } satisfies GroupModels
      }
      failures.set(group.id, reason)
      return undefined
    }))
    records.push(...batch.filter((record) => record !== undefined))
  }
  const bad = groups.filter((group) => failures.has(group.id))
  const names = bad.map((group) => group.name)
  const reasons = [...failures.values()]
  const reason = !groups.length ? "no_groups" : records.length ? (bad.length ? "partial" : "ready")
    : ["timeout", "offline", "rejected", "empty", "no_keys"].find((value) => reasons.includes(value)) ?? "empty"
  return { records, reason, names, eligible, failures }
}

const IMAGE_MODEL = /(?:^|[-_/. :])(?:image|imagen|dall-e|flux|seedream|midjourney|grok-imagine|recraft|ideogram|cogview|wanx|kolors|sdxl|sd3|banana|kontext|jimeng|pixart|hi[-_ ]?dream|bagel|step[-_ ]?1x|mj)(?=$|[-_/. :0-9])|生图|画图|绘图/i
const IMAGE_GROUP = /生图|画图|绘图|image/i
const IMAGE_ID = /^img-[a-zA-Z0-9_-]{4,64}$/
const IMAGE_SIZES = new Set(["1024x1024", "1536x1024", "1024x1536", "1792x1024", "1024x1792", "auto"])
const IMAGE_QUALITIES = new Set(["auto", "low", "medium", "high"])
const IMAGE_EXT = { "image/png": "png", "image/jpeg": "jpg", "image/webp": "webp", "image/gif": "gif" } as const
const IMAGE_LIMIT = 30 * 1024 * 1024
const REFERENCE_LIMIT = 20 * 1024 * 1024
const IMAGE_HISTORY_LIMIT = 60
const BASE64_LIMIT = Math.ceil(IMAGE_LIMIT / 3) * 4
const IMAGE_FLAGSHIPS = ["gpt-image-2.5-flare", "gpt-image-2.6-flare", "gpt-image-2.5", "gpt-image-2.6-sunburst", "gpt-image-2.5-sunburst", "gpt-image-2"]
type ImageMime = keyof typeof IMAGE_EXT
type ImageBytes = { bytes: Buffer; mime: ImageMime; frames: number }
type ImageData = ImageBytes & { revisedPrompt: string | null }

function imageModel(model: Model.Info, groupName: string, binding: string): ImageModel | undefined {
  const dedicated = IMAGE_GROUP.test(groupName)
  if (!dedicated && !IMAGE_MODEL.test(model.id) && !IMAGE_MODEL.test(model.name)) return undefined
  return { key: modelKeyFor(model), protocol: "weilai", binding, providerID: model.providerID, groupName, modelID: model.id, name: model.name, dedicated }
}

function imageRank(id: string) {
  const index = IMAGE_FLAGSHIPS.indexOf(id.toLowerCase().split("/").pop() ?? id)
  return index === -1 ? IMAGE_FLAGSHIPS.length : index
}

function compareImageModels(a: ImageModel, b: ImageModel) {
  return Number(b.dedicated) - Number(a.dedicated) || Number(b.groupName.includes("请选择")) - Number(a.groupName.includes("请选择"))
    || a.groupName.localeCompare(b.groupName, "zh-CN") || imageRank(a.modelID) - imageRank(b.modelID)
    || a.name.localeCompare(b.name, "zh-CN") || a.key.localeCompare(b.key)
}

// The list RPC is the authority for discovery, including explicit manual models.
// Read the credential only on dispatch, on the server, for that exact version
// of the local settings. Neither a user prompt nor a client can supply an origin.
const customImageRPC = Rpc.define({
  id: "rune.custom-openai",
  methods: {
    list: {
      input: rpcObject({}, []),
      output: rpcObject({ providers: { type: "array", items: { type: "object" } } }, ["providers"]),
    },
  },
  events: {},
})

type ImageProvider = {
  id: string
  name: string
  baseURL: string
  revision: string
  protocol: "compatible" | "openai-images" | "gemini"
  imageModels: string[]
  discovery: string
  unverifiedModels: string[]
}

function providerModels(providers: ImageProvider[]): ImageModel[] {
  const result: ImageModel[] = []
  for (const entry of providers) {
    if (!entry.id?.startsWith("custom-openai-") || !entry.revision || !Array.isArray(entry.imageModels)
      || ["loading", "unauthorized", "changed"].includes(entry.discovery)) continue
    const protocol = entry.protocol === "gemini" ? "gemini" : "openai"
    const groupName = (protocol === "gemini" ? "Gemini" : "OpenAI") + " · " + entry.name
    // A manual edit can change the destination without rotating the revision.
    const binding = createHash("sha256").update(JSON.stringify([entry.id, entry.revision, entry.protocol, entry.baseURL])).digest("hex")
    for (const modelID of entry.imageModels) {
      const key = entry.id + ":" + modelID
      if (!isModelKey(key) || modelID.length > 512) continue
      const manual = entry.unverifiedModels?.includes(modelID)
      result.push({ key, modelID, name: modelID + (manual ? "（手填，未验证）" : ""), providerID: entry.id,
        groupName, protocol, binding, dedicated: entry.protocol !== "compatible" })
    }
  }
  return result
}

type ImageTarget = { model: ImageModel; url: string; key: string }
function resolveCustomImage(model: ImageModel, provider: ImageProvider): ImageTarget | undefined {
  const file = join(configDir(), "weilai-custom-providers.json")
  const stat = lstatSync(file)
  const rows: unknown = JSON.parse(readImageFile(file, 4 * 1024 * 1024).toString("utf8"))
  if (!Array.isArray(rows)) return
  const entries = rows.filter((entry) => entry?.id === model.providerID)
  if (entries.length !== 1) return
  const row = fields(entries[0])
  const stamp = [stat.dev, stat.ino, stat.size, stat.mtimeMs, stat.ctimeMs].join(":")
  const revision = typeof row.revision === "string" && /^[a-f0-9]{32}$/.test(row.revision)
    ? row.revision : createHash("sha256").update(model.providerID + stamp).digest("hex").slice(0, 32)
  if ((row.protocol ?? "compatible") !== provider.protocol
    || typeof row.baseURL !== "string" || (row.apiKey != null && typeof row.apiKey !== "string")) return
  const url = new URL(row.baseURL.trim())
  if (!["http:", "https:"].includes(url.protocol) || url.username || url.password || url.search || url.hash) return
  let pathname = url.pathname.replace(/\/+$/, "")
  if (provider.protocol === "openai-images") pathname = pathname.replace(/\/images\/(?:generations|edits)$/i, "")
  if (provider.protocol === "gemini") pathname = pathname.replace(/\/models(?:\/[^/]+:generateContent)?$/i, "")
  const root = url.origin + (pathname || (model.protocol === "gemini" ? "/v1beta" : "/v1"))
  if (root !== provider.baseURL) return
  const key = typeof row.apiKey === "string" ? row.apiKey.trim() : ""
  const publicRevision = createHmac("sha256", revision)
    .update(JSON.stringify([model.providerID, provider.protocol, root, key])).digest("hex")
  if (provider.revision !== publicRevision) return
  return { model, url: root, key }
}

type ImageRequest = { prompt: string; size: string; n: number; quality: string; reference?: ImageBytes }

// https://developers.openai.com/api/reference/resources/images/methods/generate
// https://developers.openai.com/api/reference/resources/images/methods/edit
function openAIImages(target: ImageTarget, input: ImageRequest, signal: AbortSignal) {
  const { prompt, size, n, quality, reference } = input
  const headers = new Headers({ Accept: "application/json" })
  if (target.key) headers.set("Authorization", "Bearer " + target.key)
  const data = {
    model: target.model.modelID, prompt, n,
    ...(size === "auto" ? {} : { size }),
    ...(quality === "auto" ? {} : { quality }),
    // GPT Image always responds with b64_json. Only ask older compatible
    // transports for a response format when they accept that parameter.
    ...(target.model.protocol === "weilai" && !/gpt-image/i.test(target.model.modelID) ? { response_format: "b64_json" } : {}),
  }
  let body: string | FormData
  if (reference) {
    const form = new FormData()
    for (const [key, value] of Object.entries(data)) form.append(key, String(value))
    form.append("image", new Blob([Uint8Array.from(reference.bytes)], { type: reference.mime }),
      "reference." + IMAGE_EXT[reference.mime])
    body = form
  } else {
    headers.set("Content-Type", "application/json")
    body = JSON.stringify(data)
  }
  return fetch(target.url + (reference ? "/images/edits" : "/images/generations"), {
    method: "POST", headers, body, redirect: "error", signal,
  })
}

// https://ai.google.dev/api/generate-content · Gemini Developer API.
// Send a fresh multimodal turn with the selected image. Do not replay private
// responses, model thought parts or a different provider's conversation.
function geminiImages(target: ImageTarget, input: ImageRequest, signal: AbortSignal) {
  const { prompt, size, reference } = input
  const id = target.model.modelID
  if (!/^[A-Za-z0-9][A-Za-z0-9._-]{0,159}$/.test(id)) throw new Error("Invalid Gemini model")
  const parts: unknown[] = []
  if (reference) parts.push({ inlineData: { mimeType: reference.mime, data: reference.bytes.toString("base64") } })
  parts.push({ text: prompt })
  const ratio = size === "1024x1024" ? "1:1" : size === "1536x1024" ? "3:2" : size === "1024x1536" ? "2:3"
    : size === "1792x1024" ? "16:9" : size === "1024x1792" ? "9:16" : undefined
  const headers = new Headers({ "Content-Type": "application/json", Accept: "application/json" })
  if (target.key) headers.set("x-goog-api-key", target.key)
  const body = JSON.stringify({
    contents: [{ role: "user", parts }],
    generationConfig: { responseModalities: ["TEXT", "IMAGE"], ...(ratio ? { imageConfig: { aspectRatio: ratio } } : {}) },
  })
  return fetch(target.url + "/models/" + encodeURIComponent(id) + ":generateContent", {
    method: "POST", headers, body, redirect: "error", signal,
  })
}

function responseText(value: string, key: string, limit: number) {
  return key ? value.slice(0, limit + key.length).replaceAll(key, "••••").slice(0, limit) : value.slice(0, limit)
}

function geminiResult(payload: unknown, key: string) {
  const root = fields(payload)
  const data: { b64_json: string }[] = []
  const text: string[] = []
  const feedback = fields(root.promptFeedback ?? root.prompt_feedback)
  let blocked = Boolean(feedback.blockReason ?? feedback.block_reason)
  for (const item of Array.isArray(root.candidates) ? root.candidates : []) {
    const candidate = fields(item)
    if (["SAFETY", "IMAGE_SAFETY", "PROHIBITED_CONTENT", "IMAGE_PROHIBITED_CONTENT", "BLOCKLIST", "RECITATION"].includes(
      String(candidate.finishReason ?? candidate.finish_reason),
    )) {
      blocked = true
      continue
    }
    const parts = fields(candidate.content).parts
    for (const item of Array.isArray(parts) ? parts : []) {
      const part = fields(item)
      if (part.thought === true) continue
      const inline = fields(part.inlineData ?? part.inline_data)
      if (typeof inline.data === "string" && String(inline.mimeType ?? inline.mime_type).startsWith("image/")) {
        data.push({ b64_json: inline.data })
      } else if (typeof part.text === "string" && text.length < 4) text.push(responseText(part.text, key, 500))
    }
  }
  return { data, text: text.join("\n").trim().slice(0, 1000), blocked }
}

function gifFrames(bytes: Buffer) {
  let offset = 13 + (bytes[10] & 0x80 ? 3 << ((bytes[10] & 7) + 1) : 0)
  let frames = 0
  while (offset < bytes.length) {
    const block = bytes[offset++]
    if (block === 0x3b) return offset === bytes.length ? frames : 0
    if (block === 0x21) {
      offset++ // Extension label.
    } else if (block === 0x2c && offset + 9 <= bytes.length) {
      if (!bytes.readUInt16LE(offset + 4) || !bytes.readUInt16LE(offset + 6)) return 0
      const colors = bytes[offset + 8]
      offset += 9 + (colors & 0x80 ? 3 << ((colors & 7) + 1) : 0)
      offset++ // LZW minimum code size.
      frames++
    } else {
      return 0
    }
    let size: number
    do {
      if (offset >= bytes.length) return 0
      size = bytes[offset++]
      offset += size
    } while (size)
  }
  return 0
}

function validJpeg(bytes: Buffer) {
  if (bytes[0] !== 0xff || bytes[1] !== 0xd8
    || bytes[bytes.length - 2] !== 0xff || bytes[bytes.length - 1] !== 0xd9) return false
  let frame = false
  for (let offset = 2; offset + 4 < bytes.length;) {
    if (bytes[offset++] !== 0xff) return false
    while (bytes[offset] === 0xff) offset++
    const marker = bytes[offset++]
    if (offset + 2 > bytes.length) break
    const size = bytes.readUInt16BE(offset)
    if (size < 2 || offset + size > bytes.length - 2) return false
    if (marker === 0xda) return frame && size >= 6 && offset + size < bytes.length - 2
    if (marker >= 0xc0 && marker <= 0xcf && marker !== 0xc4 && marker !== 0xc8 && marker !== 0xcc) {
      if (size < 8 || !bytes.readUInt16BE(offset + 3) || !bytes.readUInt16BE(offset + 5)) return false
      frame = true
    }
    offset += size
  }
  return false
}

function identifyImage(bytes: Buffer): ImageBytes | undefined {
  if (bytes.length < 12 || bytes.length > IMAGE_LIMIT) return undefined
  const header = bytes.toString("ascii", 0, 6)
  if ((header === "GIF87a" || header === "GIF89a") && bytes.length > 13) {
    const frames = gifFrames(bytes)
    if (frames) return { bytes, mime: "image/gif", frames }
    return undefined
  }
  if (bytes.subarray(0, 8).equals(Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]))) {
    if (bytes.length < 45 || bytes.readUInt32BE(8) !== 13 || bytes.toString("ascii", 12, 16) !== "IHDR"
      || !bytes.readUInt32BE(16) || !bytes.readUInt32BE(20)) return undefined
    let hasImageData = false
    for (let offset = 8; offset + 12 <= bytes.length;) {
      const end = offset + 12 + bytes.readUInt32BE(offset)
      if (end > bytes.length) break
      const chunk = bytes.toString("ascii", offset + 4, offset + 8)
      if (chunk === "IDAT" && end > offset + 12) hasImageData = true
      if (chunk === "IEND") {
        if (end === bytes.length && end === offset + 12 && hasImageData) return { bytes, mime: "image/png", frames: 1 }
        break
      }
      offset = end
    }
    return undefined
  }
  if (validJpeg(bytes)) {
    return { bytes, mime: "image/jpeg", frames: 1 }
  }
  if (bytes.toString("ascii", 0, 4) === "RIFF" && bytes.toString("ascii", 8, 12) === "WEBP"
    && bytes.readUInt32LE(4) + 8 === bytes.length) {
    let frames = 0
    for (let offset = 12; offset < bytes.length;) {
      if (offset + 8 > bytes.length) return undefined
      const chunk = bytes.toString("ascii", offset, offset + 4)
      const size = bytes.readUInt32LE(offset + 4)
      offset += 8 + size + (size & 1)
      if (offset > bytes.length) return undefined
      if (size && ["VP8 ", "VP8L", "ANMF"].includes(chunk)) frames++
    }
    if (frames) return { bytes, mime: "image/webp", frames }
  }
  return undefined
}

function readImageFile(path: string, sizeLimit: number) {
  if (!lstatSync(path).isFile()) throw new Error("请选择存在的普通图片文件。")
  const fd = openSync(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK)
  try {
    const stat = fstatSync(fd)
    if (!stat.isFile() || stat.size <= 0 || stat.size > sizeLimit) throw new Error("文件为空、过大或无法读取。")
    // Bound the read even when another process changes the file while it is open.
    const bytes = Buffer.alloc(stat.size + 1)
    let offset = 0
    while (offset < bytes.length) {
      const read = readSync(fd, bytes, offset, bytes.length - offset, null)
      if (!read) break
      offset += read
    }
    if (offset !== stat.size) throw new Error("图片文件在读取期间发生变化。")
    return bytes.subarray(0, offset)
  } finally {
    closeSync(fd)
  }
}

function publicImageAddress(address: string) {
  if (isIP(address) === 4) {
    const [a, b, c] = address.split(".").map(Number)
    return a > 0 && a < 224 && a !== 10 && a !== 127
      && !(a === 100 && b >= 64 && b <= 127) && !(a === 169 && b === 254)
      && !(a === 172 && b >= 16 && b <= 31) && !(a === 192 && (b === 168 || b === 0 || (b === 88 && c === 99)))
      && !(a === 198 && (b === 18 || b === 19 || (b === 51 && c === 100)))
      && !(a === 203 && b === 0 && c === 113)
  }
  // Global unicast only. Exclude transition and special-purpose networks.
  return /^[23][a-f\d]{3}:/i.test(address) && !/^(?:2001:|2002:|3fff:)/i.test(address)
}

async function imageFromURL(value: string, signal: AbortSignal): Promise<Buffer> {
  const url = new URL(value)
  if (url.protocol !== "https:" || url.username || url.password) throw new Error("图片下载地址必须使用 HTTPS。")
  const host = url.hostname.replace(/^\[|\]$/g, "")
  const addresses = await lookup(host, { all: true })
  signal.throwIfAborted()
  const endpoint = addresses.find(({ address }) => publicImageAddress(address))
  if (!endpoint) throw new Error("网关未提供公开的 HTTPS 图片地址。")
  // Connect to the validated address without resolving the hostname a second time.
  return new Promise((resolveImage, reject) => {
    const request = httpsRequest({
      hostname: endpoint.address,
      servername: isIP(host) ? undefined : host,
      port: url.port || 443,
      path: url.pathname + url.search,
      headers: { Host: url.host, Accept: "image/png,image/jpeg,image/webp,image/gif" },
      signal,
      agent: false,
    }, (response) => {
      if (response.statusCode !== 200 || Number(response.headers["content-length"]) > IMAGE_LIMIT) {
        response.destroy()
        reject(new Error("下载图片失败或图片超过 30 MB。"))
        return
      }
      const chunks: Buffer[] = []
      let length = 0
      response.on("data", (chunk: Buffer) => {
        length += chunk.length
        if (length > IMAGE_LIMIT) {
          response.destroy(new Error("下载图片超过 30 MB。"))
          return
        }
        chunks.push(chunk)
      })
      response.on("error", reject)
      response.on("end", () => resolveImage(Buffer.concat(chunks, length)))
    })
    request.on("error", reject)
    request.end()
  })
}

async function imageResponseJSON(response: Response, maxSize: number): Promise<unknown> {
  if (!response.body) return null
  const reader = response.body.getReader()
  const chunks: Uint8Array[] = []
  let length = 0
  try {
    if (Number(response.headers.get("content-length")) > maxSize) throw new Error("接口返回的图片数据过大。")
    for (;;) {
      const next = await reader.read()
      if (next.done) break
      length += next.value.length
      if (length > maxSize) throw new Error("接口返回的图片数据过大。")
      chunks.push(next.value)
    }
    try { return JSON.parse(Buffer.concat(chunks, length).toString("utf8")) as unknown }
    catch { return null }
  } finally {
    await reader.cancel().catch(() => undefined)
  }
}

async function extractImages(payload: unknown, n: number, animation: boolean, signal: AbortSignal, key: string) {
  const data = fields(payload).data
  const found: ImageData[] = []
  const animationRank = (image: ImageData) => Number(image.frames > 1) * 2 + Number(image.mime === "image/gif")
  if (!Array.isArray(data)) return found
  for (const item of data.slice(0, 12)) {
    signal.throwIfAborted()
    const row = fields(item)
    let image: ImageBytes | undefined
    const encoded = row.b64_json
    if (typeof encoded === "string" && encoded.length <= BASE64_LIMIT
      && /^[A-Za-z0-9+/]+={0,2}$/.test(encoded) && encoded.length % 4 !== 1) {
      image = identifyImage(Buffer.from(encoded, "base64"))
    }
    if (!image && typeof row.url === "string" && !(key && (row.url.includes(key) || row.url.includes(encodeURIComponent(key))))) {
      try { image = identifyImage(await imageFromURL(row.url, signal)) }
      catch { signal.throwIfAborted() }
    }
    if (!image) continue
    found.push({
      ...image,
      revisedPrompt: typeof row.revised_prompt === "string" ? responseText(row.revised_prompt, key, 8000) : null,
    })
    if (animation) {
      found.sort((a, b) => animationRank(b) - animationRank(a))
      if (found.length > n) found.pop()
      if (found.length === n && animationRank(found[n - 1]) === 3) break
    } else if (found.length === n) {
      break
    }
  }
  return found
}

const TURN_ID = /^(?:turn-|msg_)[a-zA-Z0-9_-]{8,80}$/
type ImageTurn = {
  origin?: "local"
  turnID: string
  threadID: string
  parentID: string | null
  quality: string
  responseText: string | null
}
class ArchiveError extends Error {
  constructor(message: string, readonly unconfirmed = false) {
    super(message)
  }
}
type ArchiveDB = {
  exec(sql: string): unknown
  prepare(sql: string): {
    get(id: string): { fingerprint: string } | null | undefined
    run(id: string, fingerprint: string): unknown
  }
  close(): void
}

// The running CLI exposes node:sqlite or bun:sqlite. An OS-backed lock serializes
// the short history.json read/merge/rename across services. Never hold it during
// inference. A killed process cannot leave a permanent lock file.
async function withArchive<T>(operation: (db: ArchiveDB) => T): Promise<T> {
  const driver = process.versions.bun ? "bun:sqlite" : "node:sqlite"
  const sqlite = await import(driver)
  const Lock = sqlite.DatabaseSync ?? sqlite.Database
  const file = join(imageDirectory(true), "archive.sqlite3")
  if (lstatSync(file, { throwIfNoEntry: false })?.isFile() === false) throw new ArchiveError("图库锁必须是本地文件。")
  const lock: ArchiveDB = new Lock(file)
  try {
    lock.exec("PRAGMA busy_timeout = 2500")
    lock.exec("BEGIN IMMEDIATE")
    try {
      const result = operation(lock)
      lock.exec("COMMIT")
      return result
    } catch (error) {
      // Bun may defer close while a statement still exists. Do not hold the
      // write lock until GC after a duplicate, stale reference or write error.
      try { lock.exec("ROLLBACK") } catch { /* already rolled back by SQLite */ }
      throw error
    }
  } finally {
    lock.close()
  }
}

function turnMetadata(row: Record<string, unknown>, id: string) {
  const field = (key: string) => typeof row[key] === "string" ? row[key] as string : ""
  return {
    ...(row.origin === "local" ? { origin: "local" as const } : {}),
    threadID: IMAGE_ID.test(field("threadID")) ? field("threadID") : id,
    turnID: TURN_ID.test(field("turnID")) ? field("turnID") : id,
    parentID: IMAGE_ID.test(field("parentID")) ? field("parentID") : null,
    quality: IMAGE_QUALITIES.has(field("quality")) ? field("quality") : "auto",
    modelKey: field("modelKey"), binding: field("binding"), responseText: field("responseText").slice(0, 1000) || null,
  }
}

function imageStoragePath() {
  return resolve(configDir(), "weilai-images")
}

function imageDirectory(create = false) {
  const path = imageStoragePath()
  if (create) mkdirSync(path, { recursive: true, mode: 0o700 })
  if (!lstatSync(path).isDirectory()) throw new Error("生图存储必须是本地目录。")
  return path
}

function storedImagePath(directory: string, id: string, mime: string): string | undefined {
  if (!IMAGE_ID.test(id) || !Object.hasOwn(IMAGE_EXT, mime)) return undefined
  const file = resolve(directory, id + "." + IMAGE_EXT[mime as ImageMime])
  return dirname(file) === directory ? file : undefined
}

function imageHistory(directory: string): ImageRecord[] {
  const file = join(directory, "history.json")
  let raw: unknown
  try {
    raw = JSON.parse(readImageFile(file, 8 * 1024 * 1024).toString("utf8"))
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") return []
    throw new ArchiveError("图片索引无法读取，已保留原文件。")
  }
  if (!Array.isArray(raw)) throw new ArchiveError("图片索引格式不正确，已保留原文件。")
  const found = new Map<string, ImageRecord>()
  for (const item of raw) {
    const row = fields(item)
    const { id, createdAt, prompt, revisedPrompt, modelID, groupName, size, mime, bytesSize } = row
    if (typeof id !== "string" || typeof mime !== "string" || typeof createdAt !== "number" || !Number.isSafeInteger(createdAt) || createdAt < 0
      || typeof bytesSize !== "number" || !Number.isSafeInteger(bytesSize) || bytesSize <= 0 || bytesSize > IMAGE_LIMIT
      || typeof prompt !== "string" || (revisedPrompt !== null && typeof revisedPrompt !== "string")
      || typeof modelID !== "string" || typeof groupName !== "string" || typeof size !== "string") continue
    const filePath = storedImagePath(directory, id, mime)
    if (!filePath) continue
    try {
      const stat = lstatSync(filePath)
      if (stat.isFile() && stat.size === bytesSize) {
        found.set(id, { id, createdAt, prompt, revisedPrompt, modelID, groupName, size, mime, bytesSize, filePath, ...turnMetadata(row, id) })
      }
    } catch { /* The image may have been removed outside the editor. */ }
  }
  return [...found.values()].sort((a, b) => b.createdAt - a.createdAt)
}

function archiveVersion(history: ImageRecord[]) {
  return createHash("sha256").update(history.map((i) => i.id).join("\n")).digest("hex")
}

function imageResult(images: ImageRecord[], history: ImageRecord[]) {
  return { ok: true, status: "ready" as const, images, message: null,
    archiveVersion: archiveVersion(history), archiveTotal: history.length }
}

function imageFailure(message: string, unconfirmed = false) {
  return { ok: false, status: "error" as const, images: [], message, unconfirmed }
}

function decodeReference(encoded: string) {
  if (encoded.length > Math.ceil(REFERENCE_LIMIT / 3) * 4) throw new ArchiveError("参考图超过 20 MB。")
  if (!/^[A-Za-z0-9+/]+={0,2}$/.test(encoded) || encoded.length % 4 === 1 ||
    (encoded.endsWith("=") && encoded.length % 4 !== 0)) throw new ArchiveError("参考图数据无效。")
  const bytes = Buffer.from(encoded, "base64")
  if (bytes.length > REFERENCE_LIMIT) throw new ArchiveError("参考图超过 20 MB。")
  const image = identifyImage(bytes)
  if (!image || image.mime === "image/gif") throw new ArchiveError("参考图仅支持有效的 PNG、JPEG 或 WebP 文件。")
  return image
}

type ArchiveModel = Pick<ImageModel, "key" | "binding" | "modelID" | "groupName">

// Reserve before dispatch, across all windows and service processes. A crash,
// cancellation or missing local image is never permission to bill the same
// turn again. Only digests survive a history deletion, never prompts or keys.
function claimImage(db: ArchiveDB, turn: ImageTurn, model: ArchiveModel, input: ImageRequest, history = imageHistory(imageDirectory())) {
  const previous = history.filter((item) => item.turnID === turn.turnID)
  const id = createHash("sha256").update(turn.turnID).digest("hex")
  const hash = createHash("sha256").update(JSON.stringify([turn, model.key, model.binding, input.prompt, input.size, input.n]))
  if (input.reference) hash.update(input.reference.bytes)
  const fingerprint = hash.digest("hex")
  db.exec("CREATE TABLE IF NOT EXISTS image_requests (id TEXT PRIMARY KEY, fingerprint TEXT NOT NULL)")
  const claim = db.prepare("SELECT fingerprint FROM image_requests WHERE id = ?").get(id)
  if ((claim && claim.fingerprint !== fingerprint) || previous.some((item) =>
    item.origin !== turn.origin || item.modelKey !== model.key || item.binding !== model.binding || item.prompt !== input.prompt ||
    item.size !== input.size || item.quality !== turn.quality || item.parentID !== turn.parentID ||
    (turn.threadID && item.threadID !== turn.threadID))) {
    if (turn.origin === "local") throw new ArchiveError("本轮已用于其他图片，请核对历史记录后重新导入。")
    throw new ArchiveError("同一轮的生图参数已变化，请核对历史记录后重新发送。", true)
  }
  if (previous.length) return imageResult(previous, history)
  if (claim && turn.origin === "local") throw new ArchiveError("这张图片已导入过，记录已移除，请重新选择。")
  if (claim) throw new ArchiveError("这一轮已提交，结果尚无法确认。请先检查历史或供应商记录，不会重复发送。", true)
  if (turn.threadID && !history.some((item) => item.threadID === turn.threadID)) throw new ArchiveError("原对话已被移除，请新建对话。")
  if (turn.parentID && !history.some((item) => item.id === turn.parentID && item.threadID === turn.threadID)) {
    throw new ArchiveError("参考图已失效，请在当前对话重新选择。")
  }
  db.prepare("INSERT INTO image_requests (id, fingerprint) VALUES (?, ?)").run(id, fingerprint)
}

function imageArchiveView(limit: unknown) {
  const count = typeof limit === "number" ? Math.min(360, Math.max(IMAGE_HISTORY_LIMIT, limit)) : IMAGE_HISTORY_LIMIT
  let storageDir: string | null = null
  let history: ImageRecord[] = []
  try {
    const path = imageStoragePath()
    try {
      if (!lstatSync(path).isDirectory()) return { storageDir, history }
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error
      return { storageDir: path, history, archiveTotal: 0, archiveVersion: archiveVersion(history) }
    }
    storageDir = path
    history = imageHistory(path)
    return { storageDir, history: history.slice(0, count), archiveTotal: history.length, archiveVersion: archiveVersion(history) }
  } catch { /* An unavailable local archive cannot provide a usable directory. */ }
  return { storageDir, history }
}

function atomicImageWrite(file: string, contents: string | Buffer) {
  const temp = file + "." + randomBytes(8).toString("hex") + ".tmp"
  try {
    writeFileSync(temp, contents, { flag: "wx", mode: 0o600 })
    renameSync(temp, file)
  } finally {
    try { rmSync(temp, { force: true }) } catch { /* Preserve the write result. */ }
  }
}

function writeImageHistory(directory: string, history: ImageRecord[]) {
  const encoded = JSON.stringify(history, null, 2) + "\n"
  if (Buffer.byteLength(encoded) > 8 * 1024 * 1024) throw new ArchiveError("图库索引已满，请整理本地历史记录。")
  atomicImageWrite(join(directory, "history.json"), encoded)
}

function storeImages(data: ImageData[], model: ArchiveModel, prompt: string, size: string, turn: ImageTurn,
  existing = imageHistory(imageDirectory())) {
  const directory = imageDirectory()
  if (existing.some((image) => image.turnID === turn.turnID)) throw new ArchiveError("此轮结果已经保存，请刷新对话。")
  const saved: ImageRecord[] = []
  try {
    for (const image of data) {
      const createdAt = Date.now()
      const id = "img-" + createdAt + "-" + randomBytes(10).toString("hex")
      const filePath = storedImagePath(directory, id, image.mime)
      if (!filePath) throw new Error("图片存储路径无效。")
      atomicImageWrite(filePath, image.bytes)
      if (!turn.threadID) turn.threadID = id
      saved.push({
        ...turn, modelKey: model.key, binding: model.binding,
        id, createdAt, prompt, revisedPrompt: image.revisedPrompt, size, mime: image.mime, filePath,
        bytesSize: image.bytes.length, modelID: model.modelID, groupName: model.groupName,
      })
    }
    const combined = [...saved, ...existing].sort((a, b) => b.createdAt - a.createdAt)
    // Only bound the visible gallery. Older originals must not be silently unlinked.
    writeImageHistory(directory, combined)
    return imageResult(saved, combined)
  } catch (error) {
    for (const image of saved) {
      try { rmSync(image.filePath, { force: true }) } catch { /* Preserve the original error. */ }
    }
    throw error
  }
}

// The client reads its own file. Never resolve a path, URL or provider in this RPC.
async function importImage(raw: unknown, signal: AbortSignal) {
  const input = fields(raw)
  const { turnID, threadID, referenceBase64, label } = input
  if (Object.keys(input).some((key) => !["turnID", "threadID", "referenceBase64", "label"].includes(key))) {
    return imageFailure("仅支持导入图片数据，不能指定文件路径。")
  }
  if (typeof turnID !== "string" || !TURN_ID.test(turnID)) return imageFailure("导入轮次无效。")
  if (threadID != null && (typeof threadID !== "string" || !IMAGE_ID.test(threadID))) return imageFailure("生图对话无效。")
  if (typeof label !== "string" || typeof referenceBase64 !== "string") return imageFailure("请选择本地图片。")
  const name = label.slice(Math.max(label.lastIndexOf("/"), label.lastIndexOf("\\")) + 1)
    .replace(/[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/gu, "").trim().replace(/^[a-z]:/i, "").trim()
  const prompt = !name || /^\.+$/.test(name) ? "本地图片" : Array.from(name.slice(0, 320)).slice(0, 160).join("")
  const model: ArchiveModel = { key: "", binding: "", modelID: "本地图片", groupName: "本地导入" }
  const turn: ImageTurn = {
    origin: "local", turnID, threadID: typeof threadID === "string" ? threadID : "",
    parentID: null, quality: "auto", responseText: null,
  }
  try {
    signal.throwIfAborted()
    const reference = decodeReference(referenceBase64)
    const request = { prompt, size: "auto", quality: "auto", n: 1, reference }
    return await withArchive((db) => {
      signal.throwIfAborted()
      const history = imageHistory(imageDirectory())
      return claimImage(db, turn, model, request, history)
        ?? storeImages([{ ...reference, revisedPrompt: null }], model, prompt, request.size, turn, history)
    })
  } catch (error) {
    if (signal.aborted) return imageFailure("已取消导入。")
    if (error instanceof ArchiveError) return imageFailure(error.message, error.unconfirmed)
    return imageFailure("无法保存图片，请检查图库和磁盘空间。")
  }
}

// Local server plugins are standalone files. Discovery loads both scopes before deduplicating
// IDs (packages/core/src/plugin/supervisor.ts). Only one managed copy may own the hooks.
function usesGlobalCopy() {
  const history = [
    "3f9281f6da4974ac5867edd7b780aa09a8c6ddfb385dc7c0e707135ba4a9e9c1",
    "9db36ad316d34dddf370897e7a68b927ef20feec92527bafcf41b445b49319d0",
    "3ab63037886f3055044296c68706c0f60611432b60327b932e8e69c72e769906",
    "4edd17cc78539d2134affe7396a4411ad5b20be9004b921dee9ce171b3ad02a2"
  ]
  for (const suffix of ["", ".disabled"]) {
    const path = join(configDir(), "plugins", "weilai-chat.ts" + suffix)
    try {
      const stat = lstatSync(path)
      if (!stat.isFile() || stat.size > 2 * 1024 * 1024) continue
      if (realpathSync(fileURLToPath(import.meta.url)) === realpathSync(path)) return false
      const source = readFileSync(path, "utf8").replaceAll("\r\n", "\n")
      const digest = createHash("sha256").update(source).digest("hex")
      if (history.includes(digest)) return true
      const receipts = join(configDir(), ".weilai-bundled")
      if (lstatSync(receipts, { throwIfNoEntry: false })?.isDirectory()
        && lstatSync(join(receipts, "weilai-chat.ts." + digest), { throwIfNoEntry: false })?.isFile()) return true
      // Uninstalled source copies have no receipts. Match the actual entry, as the manager does.
      if (source.startsWith("// WeiLai bundled: weilai-chat.ts\n")
        && source.includes('Plugin.define({\n  id: "rune.provider.weilai-chat",')
        && source.includes("\n    await ctx.rpc.register(modelRPC,")) return true
    } catch { /* This file can also be installed without a global copy. */ }
  }
  return false
}

export default usesGlobalCopy() ? Plugin.define({
  id: "rune.provider.weilai-chat.project",
  async setup() {},
}) : Plugin.define({
  id: "rune.provider.weilai-chat",
  async setup(ctx) {
    type Connection = NonNullable<Awaited<ReturnType<typeof ctx.integration.connection.active>>>
    type Inventory = { connection: Connection; models: readonly Model.Info[]; providerName?: string }
    let inventory: Inventory | undefined
    let groups: readonly GroupModels[] = []
    let groupAuth: Connection | undefined
    type Resolved = NonNullable<Awaited<ReturnType<typeof ctx.integration.connection.resolve>>>
    const catalogOwner = (c: Connection, value: Resolved) => createHash("sha256")
      .update(JSON.stringify([c.type === "credential" ? c.id : "", value.type,
        value.type === "key" ? value.key : value.type === "oauth" ? value.access : ""])).digest("hex")
    // OAuth token renewal keeps the account; replacing an API key may change it
    // without replacing the host credential row. Store only a scoped fingerprint.
    const accountBinding = (connection: Extract<Connection, { type: "credential" }>, owner: string) =>
      createHash("sha256").update(connection.method === "key" ? owner : connection.id).digest("hex")
    type Catalog = { type: "empty" } | { type: "live" | "stale"; owner: string }
    let catalog: Catalog = { type: "empty" }
    let customLimits = loadCustomLimits()
    const orchestrateFile = join(configDir(), "weilai-orchestrate.json")
    let orchestrateConfig = loadOrchestrateConfig(orchestrateFile)

    const resolveOrchestrateRoles = () => {
      const available = [
        ...groups.filter((entry) => !IMAGE_GROUP.test(entry.group.name)).flatMap((group) => group.models),
        ...(inventory?.models ?? []),
      ]
      const models = available.filter((model) => !NON_CODING_MODEL.test(model.id) && !NON_CODING_MODEL.test(model.name)
        && !IMAGE_MODEL.test(model.id) && !IMAGE_MODEL.test(model.name))
      const resolve = (role: OrchestrateRole, candidates = models) => {
        const customKey = orchestrateConfig[role]
        const defaultModel = catalog.type === "live" ? pickRoleModel(role, candidates) : undefined
        // The local catalog only contains WeiLai.Chat. A configured reference can
        // belong to another provider or temporarily be offline. Keep the exact
        // binding and let the worker check its own workspace before dispatch.
        const sep = customKey?.indexOf(":") ?? -1
        const model = customKey ? {
          providerID: Provider.ID.make(customKey.slice(0, sep)),
          id: Model.ID.make(customKey.slice(sep + 1)),
        } : defaultModel
        return { model, defaultModelKey: modelKeyFor(defaultModel), custom: !!customKey }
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
      models.map((entry) => {
        const m = catalog.type === "stale" ? { ...entry, name: entry.name + "（目录已过期）" } : entry
        const override = customLimitFor(customLimits, pid, m.id)
        if (!override) return m
        return { ...m, limit: { context: override, output: Math.min(m.limit.output, override) } }
      })

    await ctx.provider.transform((editor) => {
      if (inventory) {
        const provider = inventory.providerName ? { ...info, name: inventory.providerName } : info
        editor.add({ info: provider, models: withCustomLimits(providerID, inventory.models), sourceConnection: inventory.connection })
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
          const result = await accountPost(signal, "/auth/refresh", { refresh_token: credential.refresh })
          // A successful renewal need not rotate the refresh token.
          const next = credentials(result, undefined, credential.refresh)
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
      if (event.model.providerID !== providerID && !event.model.providerID.startsWith("weilai-chat-group-")) return
      const active = await ctx.integration.connection.active(integrationID)
      const value = active?.type === "credential" ? await ctx.integration.connection.resolve(active) : undefined
      if (catalog.type !== "live" || !active || !value || catalogOwner(active, value) !== catalog.owner) {
        event.response = new Response("WeiLai.Chat 模型未确认，请刷新或手动切换", { status: 403 })
        return
      }
      if (event.model.providerID === providerID) return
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

    type Refresh = { type: "idle" } | { type: "refreshing"; done: Promise<RefreshResult>; cancel: AbortController }
    let refreshState: Refresh = { type: "idle" }
    let generation = 0
    const invalidateRefresh = () => {
      generation++
      if (refreshState.type === "refreshing") refreshState.cancel.abort()
      refreshState = { type: "idle" }
    }

    const reload = async () => {
      await ctx.provider.reload()
      await ctx.agent.reload()
    }

    const clearCatalog = async () => {
      const hadModels = !!inventory || groups.length > 0
      inventory = undefined
      groups = []
      groupAuth = undefined
      catalog = { type: "empty" }
      if (hadModels && !signal.aborted) await reload()
    }

    const expire = async (reason: string, failedGroups: string[] = [], removed = false) => {
      const count = inventory?.models.length ?? groups.reduce((n, g) => n + g.models.length, 0)
      if (catalog.type !== "empty" && count && (catalog.type === "live" || removed)) {
        catalog = { type: "stale", owner: catalog.owner }
        await reload()
      }
      return refreshResult(reason, count, failedGroups, count > 0)
    }

    const update = async (epoch: number, request: AbortSignal): Promise<RefreshResult> => {
      const connection = await ctx.integration.connection.active(providerID)
      if (signal.aborted || epoch !== generation) return refreshResult("changed")
      if (connection?.type !== "credential" || !["oauth", "key"].includes(connection.method)) {
        await clearCatalog()
        return refreshResult("needs_auth")
      }
      const credential = await ctx.integration.connection.resolve(connection)
      if (epoch !== generation || signal.aborted) return refreshResult("changed")
      if (!credential || !(credential.type === "oauth" ? credential.access :
        credential.type === "key" ? credential.key.trim() : "")) {
        await clearCatalog()
        return refreshResult("needs_auth")
      }
      const owner = catalogOwner(connection, credential)
      if (catalog.type !== "empty" && catalog.owner !== owner) await clearCatalog()
      if (epoch !== generation || signal.aborted) return refreshResult("changed")
      let ownerConnection = connection
      const current = async () => {
        if (epoch !== generation || signal.aborted) return false
        const active = await ctx.integration.connection.active(providerID)
        if (active?.type !== "credential" || active.id !== connection.id || active.method !== connection.method) return false
        const resolved = await ctx.integration.connection.resolve(active)
        if (!resolved || signal.aborted || generation !== epoch || catalogOwner(active, resolved) !== owner) return false
        ownerConnection = active
        return true
      }
      const setAuthStatus = async (rejected: boolean) => {
        // Only the current credential may be marked expired. Rejections of
        // individual group keys are inventory errors, not a failed sign-in.
        if (!await current()) return false
        if (!!ownerConnection.status === rejected) return true
        const key = connection.method === "key"
        await ctx.integration.connection.status({
          integrationID: providerID, connection: ownerConnection,
          status: rejected ? {
            status: "needs_auth",
            message: key ? "WeiLai.Chat API Key 已失效或无权限" : "WeiLai.Chat 登录已失效或无权限",
            url: key ? keysURL : origin,
          } : undefined,
        })
        // Resolving a credential marked as expired may itself be refused.
        return rejected ? generation === epoch && !signal.aborted : current()
      }
      const rejected = async () => {
        if (epoch !== generation || signal.aborted) return refreshResult("changed")
        await clearCatalog()
        return refreshResult(await setAuthStatus(true) ? "needs_auth" : "changed")
      }
      try {
        if (credential.type === "oauth" && connection.method === "oauth") {
          const next = await groupModels(credential.access, request)
          if (!await setAuthStatus(false) || epoch !== generation || signal.aborted) return refreshResult("changed")
          const transient = (id: number) => ["offline", "timeout"].includes(next.failures.get(id) ?? "")
          if (!next.records.length && ["offline", "timeout"].includes(next.reason)) {
            // Never retain a removed group or an inactive key after a successful account read.
            const retained = groups.filter((item) => transient(item.group.id) &&
              next.eligible.get(item.group.id)?.some((row) => row.key === item.key))
            if (!retained.length) {
              await clearCatalog()
              return refreshResult(next.reason, 0, next.names)
            }
            const removed = retained.length !== groups.length
            groups = retained
            return expire(next.reason, next.names, removed)
          }
          const changed = catalog.type !== "live" || JSON.stringify(groups) !== JSON.stringify(next.records)
          groups = next.records
          groupAuth = ownerConnection
          catalog = { type: "live", owner }
          if (changed) await reload()
          return refreshResult(next.reason, groups.reduce((n, g) => n + g.models.length, 0), next.names)
        }
        if (credential.type !== "key" || connection.method !== "key") {
          await clearCatalog()
          return refreshResult("needs_auth")
        }
        const result = await readModels(credential.key.trim(), request)
        if (result.type === "needs_auth") return await current() ? rejected() : refreshResult("changed")
        if (!await setAuthStatus(false) || epoch !== generation || signal.aborted) return refreshResult("changed")
        const changed = catalog.type !== "live" || inventory?.providerName !== result.providerName
          || JSON.stringify(inventory?.models) !== JSON.stringify(result.models)
        inventory = { connection: ownerConnection, models: result.models, providerName: result.providerName }
        catalog = { type: "live", owner }
        if (changed) await reload()
        return refreshResult(result.models.length ? "ready" : "empty", result.models.length)
      } catch (error) {
        if (!await current() || epoch !== generation || signal.aborted) return refreshResult("changed")
        if (error instanceof AccountError && error.unauthorized) return rejected()
        return expire(failureReason(error))
      }
    }

    const refresh = (): Promise<RefreshResult> => {
      if (refreshState.type === "refreshing") return refreshState.done
      const epoch = generation
      const cancel = new AbortController()
      const request = AbortSignal.any([signal, cancel.signal, AbortSignal.timeout(35_000)])
      const done = update(epoch, request).catch(async (): Promise<RefreshResult> => {
        if (generation !== epoch || signal.aborted) return refreshResult("changed")
        // If the owner itself cannot be resolved we cannot safely present a previous account.
        await clearCatalog().catch(() => {})
        return refreshResult("offline")
      }).then((result) => generation === epoch && !signal.aborted ? result : refreshResult("changed"))
        .finally(() => { if (refreshState.type === "refreshing" && refreshState.done === done) refreshState = { type: "idle" } })
      refreshState = { type: "refreshing", done, cancel }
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
        // An account switch can complete while the old balance, email and subscriptions are in flight.
        const verified = async (result: Balance, expected: Resolved) => {
          const latest = await ctx.integration.connection.active(integrationID)
          if (latest?.type === "credential" && latest.id === connection.id && latest.method === connection.method) {
            const resolved = await ctx.integration.connection.resolve(latest)
            if (resolved && !deadline.aborted && catalogOwner(latest, resolved) === catalogOwner(connection, expected)) return result
          }
          return balanceResult("unavailable", null, deadline.aborted ? "查询超时，请重试。" : "账号已变更，请重新查询。")
        }
        if (current?.type === "key" && current.key.trim()) return await verified(await keyBalance(current.key.trim(), deadline), current)
        if (current?.type !== "oauth" || !current.access) return balanceResult("needs_auth", method)

        const options = (access: string) => ({
          headers: { Authorization: "Bearer " + access, "Accept-Language": "zh-CN" },
        })
        let auth = options(current.access)
        let owner = current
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
          owner = renewed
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
        return await verified({
          ...balanceResult("ready", "account", message), balance, subscriptions,
          email: displayText(user.email ?? owner.metadata?.email),
        }, owner)
      } catch (error) {
        if (error instanceof AccountError && error.unauthorized) {
          return balanceResult("needs_auth", method, "登录已过期，请重新连接 WeiLai.Chat。")
        }
        return balanceResult("unavailable", method, deadline.aborted ? "查询超时，请重试。" : "暂时无法读取 WeiLai.Chat 余额，请重试。")
      }
    }

    const imageCatalog = async () => {
      let connection = await ctx.integration.connection.active(integrationID)
      if (connection?.type !== "credential") {
        return { status: "needs_auth" as const, models: [], connection }
      }
      const sameConnection = (candidate?: Connection) =>
        candidate?.type === "credential" && connection?.type === "credential" && candidate.id === connection.id
      const loaded = connection.method === "oauth" ? sameConnection(groupAuth) : sameConnection(inventory?.connection)
      const current = loaded ? await ctx.integration.connection.resolve(connection) : undefined
      if (!current || catalog.type !== "live" || catalogOwner(connection, current) !== catalog.owner) {
        const result = await refresh()
        if (result.status !== "ready") return { status: result.status, models: [], connection }
        connection = await ctx.integration.connection.active(integrationID)
      }
      if (connection?.type !== "credential") return { status: "needs_auth" as const, models: [], connection }
      if (catalog.type !== "live") return { status: "unavailable" as const, models: [], connection }
      const models: ImageModel[] = []
      const binding = accountBinding(connection, catalog.owner)
      if (connection.method === "oauth" && sameConnection(groupAuth)) {
        for (const group of groups) {
          for (const entry of group.models) {
            const model = imageModel(entry, group.group.name, binding)
            if (model) models.push(model)
          }
        }
      } else if (connection.method === "key" && inventory && sameConnection(inventory.connection)) {
        for (const entry of inventory.models) {
          const model = imageModel(entry, name, binding)
          if (model) models.push(model)
        }
      }
      return { status: "ready" as const, models: models.sort(compareImageModels), connection }
    }

    const customImageProviders = async (): Promise<ImageProvider[]> => {
      const list = await ctx.rpc(customImageRPC).list({})
      return list.providers as ImageProvider[]
    }

    const resolveImage = async (modelKey: string, binding: unknown): Promise<ImageTarget | string> => {
      if (modelKey.startsWith("custom-openai-")) {
        const providers = await customImageProviders()
        const model = providerModels(providers).find((m) => m.key === modelKey)
        const entry = providers.find((p) => p.id === model?.providerID)
        if (!model || !entry || binding !== model.binding) return "生图接口或模型已变更，请刷新后手动选择。"
        return resolveCustomImage(model, entry) ?? "生图接口配置已变更，请刷新后重新选择。"
      }
      const available = await imageCatalog()
      if (available.status === "needs_auth") return "请重新连接 WeiLai.Chat，或选择其他生图接口。"
      const model = available.models.find((m) => m.key === modelKey)
      if (available.status !== "ready" || !model || catalog.type !== "live") return "生图模型不可用，请刷新或手动选择其他模型。"
      const connection = await ctx.integration.connection.active(integrationID)
      if (connection?.type !== "credential" || available.connection?.type !== "credential" ||
          connection.id !== available.connection.id || (binding != null && binding !== model.binding)) {
        return "WeiLai.Chat 账号已切换，请刷新模型后重试。"
      }
      const credential = await ctx.integration.connection.resolve(connection)
      if (!credential || catalogOwner(connection, credential) !== catalog.owner) return "授权已变化，请刷新模型后重试。"
      const key = connection.method === "oauth" && groupAuth?.type === "credential" && connection.id === groupAuth.id
        ? groups.find((group) => group.info.id === model.providerID)?.key
        : connection.method === "key" && model.providerID === providerID && credential.type === "key" ? credential.key.trim() : ""
      if (!key) return "所选分组没有有效的 API Key，请重新连接 WeiLai.Chat。"
      return { model, key, url: baseURL }
    }

    const generating = new Map<string, AbortController>()
    const generateImage = async (raw: unknown, requestSignal: AbortSignal) => {
      const input = fields(raw)
      const fail = imageFailure
      const prompt = typeof input.prompt === "string" ? input.prompt.trim() : ""
      if (!prompt || [...prompt].length > 8000) return fail("请输入 1–8000 个字符的画面描述。")
      const modelKey = input.modelKey
      if (!isModelKey(modelKey)) return fail("请选择可用的生图模型。")
      const size = input.size ?? "1024x1024"
      if (typeof size !== "string" || !IMAGE_SIZES.has(size)) return fail("请选择受支持的图片尺寸。")
      const n = input.n ?? 1
      if (typeof n !== "number" || !Number.isInteger(n) || n < 1 || n > 4) return fail("图片数量必须为 1–4 张。")
      const quality = input.quality ?? "auto"
      if (typeof quality !== "string" || !IMAGE_QUALITIES.has(quality)) return fail("图片质量参数无效。")
      const turn = input.turnID ?? "turn-" + randomBytes(14).toString("hex")
      if (typeof turn !== "string" || !TURN_ID.test(turn)) return fail("生图轮次无效。")
      const thread = input.threadID
      const parent = input.referenceID
      if (thread != null && (typeof thread !== "string" || !IMAGE_ID.test(thread))) return fail("生图对话无效。")
      if (parent != null && (typeof parent !== "string" || !IMAGE_ID.test(parent))) return fail("参考图编号无效。")
      if (generating.has(turn)) return fail("这一轮仍在生成中，请勿重复发送。", true)
      const timeout = AbortSignal.timeout(240_000)
      const cancel = new AbortController()
      const deadline = AbortSignal.any([requestSignal, signal, timeout, cancel.signal])
      generating.set(turn, cancel)
      let submitted = false
      try {
        const target = await resolveImage(modelKey, input.binding)
        if (typeof target === "string") return fail(target)
        const model = target.model
        const gemini = model.protocol === "gemini"
        if (gemini && (n !== 1 || quality !== "auto")) return fail("Gemini 每轮生成一张图片，画质由模型决定。")
        const path = typeof input.referenceImagePath === "string" ? input.referenceImagePath.trim() : ""
        const bytes = input.referenceBase64
        if ([parent, path, bytes].filter(Boolean).length > 1) return fail("请只选用一张参考图。")
        let reference: ImageBytes | undefined
        if (path || parent || bytes) {
          const source = parent ? imageHistory(imageDirectory(true)).find((i) => i.id === parent) : undefined
          if (parent && (!source || source.threadID !== thread)) return fail("参考图已失效，请在当前对话重新选择。")
          if (source && (source.origin === "local" || source.binding !== model.binding || source.modelKey !== modelKey)
            && input.allowTransfer !== true) return fail("请确认将当前参考图发送给新模型。")
          try {
            if (typeof bytes === "string" && bytes) {
              reference = decodeReference(bytes)
            } else {
              const file = source?.filePath ?? path
              if (!isAbsolute(file)) return fail("请选择本地图片文件。")
              reference = identifyImage(readImageFile(file, REFERENCE_LIMIT))
            }
            if (!reference || reference.mime === "image/gif") return fail("参考图仅支持有效的 PNG、JPEG 或 WebP 文件。")
            if (gemini && reference.bytes.length > 14 * 1024 * 1024) return fail("请将 Gemini 参考图压缩到 14 MB 以内。")
          } catch (error) {
            if (error instanceof ArchiveError) return fail(error.message)
            return fail("无法读取参考图，请确认文件存在、可访问且不超过 20 MB。")
          }
        }
        const request = { prompt, size, n, quality, reference }
        const metadata: ImageTurn = {
          threadID: typeof thread === "string" ? thread : "", turnID: turn,
          parentID: typeof parent === "string" ? parent : null, quality, responseText: null,
        }
        deadline.throwIfAborted()
        const previous = await withArchive((db) => {
          deadline.throwIfAborted()
          return claimImage(db, metadata, model, request)
        })
        if (previous) return previous
        deadline.throwIfAborted()
        submitted = true
        const response = await (gemini ? geminiImages : openAIImages)(target, request, deadline)
        if (!response.ok) {
          await response.body?.cancel().catch(() => undefined)
          if (response.status === 401 || response.status === 403) return fail("生图未获授权，请检查当前接口的密钥及模型权限。")
          if (response.status === 402) return fail("当前生图接口的余额或额度不足。")
          if (response.status === 429) return fail("已达到当前接口的请求或额度限制，请稍后再试。")
          if (response.status === 404 || response.status === 405) {
            return fail(reference ? "该模型或接口不支持改图，请核对模型和地址。" : "未找到生图模型或接口，请核对协议和地址。")
          }
          if (response.status === 408 || response.status >= 500) return fail("生图服务暂时不可用，请核对供应商记录后再试。", true)
          return fail("生图请求被拒绝（HTTP " + response.status + "），请检查模型、图片和生成参数。")
        }
        const payload = await imageResponseJSON(response, BASE64_LIMIT * n + 1024 * 1024)
        const result = gemini ? geminiResult(payload, target.key) : undefined
        if (result?.blocked && !result.data.length) return fail("Gemini 未生成图片，内容被拦截。请调整描述或参考图。")
        const valid = await extractImages(result ?? payload, n, /\bgif\b|动图/i.test(prompt), deadline, target.key)
        if (!valid.length) return fail(result?.text ? "模型仅回复了文字。" + result.text : "接口没有返回可用的 PNG、JPEG、WebP 或 GIF 图片。", true)
        deadline.throwIfAborted()
        return await withArchive(() => storeImages(valid, model, prompt, size, {
          ...metadata, responseText: result?.text || null,
        }))
      } catch (error) {
        if (timeout.aborted || deadline.aborted) return fail("等待生成结果已结束，请先刷新历史记录。接口可能已经受理，不会自动重发。", submitted)
        if (error instanceof ArchiveError) return fail(error.message, submitted || error.unconfirmed)
        if (submitted) return fail("未能确认生图结果，请先检查网络、历史和磁盘空间。不会自动重发。", true)
        return fail("无法读取当前接口或本地图库，请检查配置后重试。")
      } finally {
        generating.delete(turn)
      }
    }

    const readStoredImage = (id: unknown) => {
      const fail = (message: string) => ({ ok: false, mime: null, dataBase64: null, filePath: null, message })
      if (typeof id !== "string" || !IMAGE_ID.test(id)) return fail("图片 ID 无效。")
      try {
        const entry = imageHistory(imageDirectory()).find((row) => row.id === id)
        if (!entry) return fail("图片不存在或已从历史记录删除。")
        const bytes = readImageFile(entry.filePath, IMAGE_LIMIT)
        if (identifyImage(bytes)?.mime !== entry.mime) return fail("本地图片格式无效。")
        return { ok: true, mime: entry.mime, dataBase64: bytes.toString("base64"), filePath: entry.filePath, message: null }
      } catch {
        return fail("无法读取本地图片。")
      }
    }

    const deleteStoredImages = (raw: unknown) => {
      const { id, clearAll } = fields(raw)
      if (clearAll !== true && (typeof id !== "string" || !IMAGE_ID.test(id))) return { ok: false }
      try {
        const directory = imageDirectory(clearAll === true)
        const current = imageHistory(directory)
        if (clearAll === true && fields(raw).archiveVersion !== undefined && fields(raw).archiveVersion !== archiveVersion(current)) {
          return { ok: false }
        }
        const removed = current.filter((entry) => clearAll === true || entry.id === id)
        if (!removed.length && clearAll !== true) return { ok: true }
        writeImageHistory(directory, clearAll === true ? [] : current.filter((entry) => entry.id !== id))
        for (const entry of removed) rmSync(entry.filePath, { force: true })
        return { ok: true }
      } catch (error) {
        return { ok: (error as NodeJS.ErrnoException).code === "ENOENT" }
      }
    }

    await ctx.rpc.register(modelRPC, {
      listImageModels: async (input) => {
        const archive = imageArchiveView(fields(input).limit)
        const [account, external] = await Promise.allSettled([imageCatalog(), customImageProviders()])
        const custom = external.status === "fulfilled" ? providerModels(external.value) : []
        const loading = external.status === "fulfilled" && external.value.some((entry) => entry.discovery === "loading")
        const local = account.status === "fulfilled" ? account.value : undefined
        const models = [...(local?.models ?? []), ...custom]
        const status = models.length ? "ready" as const : local?.status ?? "unavailable" as const
        const message = !archive.archiveVersion ? "本地图库暂时无法读取，请检查目录和索引文件。"
          : loading ? "自定义接口正在同步模型，请稍后刷新。"
          : status === "needs_auth" ? "可添加 OpenAI 或 Gemini 接口，也可登录 WeiLai.Chat。"
          : status === "unavailable" ? "暂时无法读取生图模型，请刷新或检查插件。"
          : !models.length ? "当前接口没有可用的生图模型，请核对权限或手填模型 ID。"
          : external.status === "rejected" ? "自定义接口暂时不可用，已显示可用分组。"
          : local?.status === "unavailable" ? "WeiLai.Chat 暂时不可用，已显示其他接口。" : null
        return { status, models, ...archive, message, canImport: true }
      },
      generateImage: async (raw, request) => generateImage(raw, request.signal),
      importImage: async (raw, request) => importImage(raw, AbortSignal.any([signal, request.signal])),
      cancelImage: async (raw) => {
        const id = fields(raw).turnID
        const request = typeof id === "string" && generating.get(id)
        if (request) request.abort()
        return { ok: !!request }
      },
      readImage: async (raw) => readStoredImage(fields(raw).id),
      deleteImageHistory: async (raw) => withArchive(() => deleteStoredImages(raw)).catch(() => ({ ok: false })),
      getBalance: async (_, request) => getBalance(request.signal),
      modelAccess: async (raw) => {
        const input = fields(raw)
        const connection = await ctx.integration.connection.active(providerID)
        const value = connection?.type === "credential" ? await ctx.integration.connection.resolve(connection) : undefined
        if (!connection || connection.type !== "credential" || !value || catalog.type !== "live" ||
            catalogOwner(connection, value) !== catalog.owner) return { available: false, owner: "" }
        const models = input.provider === providerID ? inventory?.models : groups.find((g) => g.info.id === input.provider)?.models
        if (!models?.some((m) => m.id === input.model)) return { available: false, owner: "" }
        return { available: true, owner: accountBinding(connection, catalog.owner) }
      },
      refresh: async () => {
        // A sign-in also emits a credential event. Join its request unless it
        // belonged to a previous account, then resolve the new one once.
        const result = await refresh()
        return result.reason === "changed" && !signal.aborted ? refresh() : result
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
          saveOverrides(orchestrateFile, next)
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
        const next = loadCustomLimits()
        if (input?.context == null) delete next[key]
        else if (typeof input.context === "number" && Number.isSafeInteger(input.context)
            && input.context >= 1024 && input.context <= 100_000_000) next[key] = input.context
        else return { ok: false }
        try {
          saveOverrides(limitsFilePath(), next)
          customLimits = next
          await ctx.provider.reload()
          return { ok: true }
        } catch { return { ok: false } }
      },
    })

    void (async () => {
      try {
        for await (const event of ctx.event.subscribe({
          types: ["credential.updated", "credential.switched"],
          signal,
        })) {
          if (event.data.integrationID !== providerID) continue
          invalidateRefresh()
          await clearCatalog().catch(() => {
            if (!signal.aborted) console.warn("WeiLai.Chat catalog reset failed.")
          })
          if (!signal.aborted) void refresh()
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
