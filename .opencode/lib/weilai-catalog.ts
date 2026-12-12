// WeiLai.Chat can publish an OpenAI group's inventory only in its Codex manifest.
// Both provider plugins use this fallback only after a successful, empty OpenAI list.
import { Model, type Provider } from "@opencode/plugin"

const base = "https://weilai.chat/v1"
type Inventory =
  | { type: "needs_auth" }
  | { type: "ready"; models: Model.Info[]; providerName?: string }

type CodexEntry = {
  slug?: string
  display_name?: string
  visibility?: string
  supported_in_api?: boolean
  context_window?: number
  max_output_tokens?: number
  input_modalities?: string[]
  supported_reasoning_levels?: { effort?: string }[]
}

function positive(value: number | undefined, fallback: number) {
  return typeof value === "number" && Number.isSafeInteger(value) && value > 0 ? value : fallback
}

function label(value: unknown) {
  if (typeof value !== "string" || /[\x00-\x1f\x7f]/.test(value)) return ""
  return value.trim().slice(0, 128)
}

function variants(entry: CodexEntry): Model.Info["variants"] {
  if (!Array.isArray(entry.supported_reasoning_levels)) return []
  const levels = new Set<string>()
  for (const level of entry.supported_reasoning_levels) {
    const id = level?.effort
    if (typeof id === "string" && /^(none|minimal|low|medium|high|xhigh|max)$/.test(id)) levels.add(id)
  }
  if (levels.size === 1 && levels.has("none")) return []
  return [...levels].map((level) => ({
    id: Model.VariantID.make(level),
    settings: { reasoningEffort: level },
  }))
}

async function providerLabel(headers: Record<string, string>, signal: AbortSignal, name: string) {
  // The key's group label is optional. Never use billing metadata to decide access.
  try {
    const res = await fetch(base + "/sub2api/billing?include=group", {
      headers, redirect: "error", signal: AbortSignal.any([signal, AbortSignal.timeout(3_000)]),
    })
    if (!res.ok) return
    const group = label(((await res.json()) as { group_name?: string })?.group_name)
    if (group && !name.includes(group)) return name + " · " + group
  } catch { /* A missing label must not discard a valid catalog. */ }
}

export async function readCodexCatalog(
  providerID: Provider.ID, apiKey: string, signal: AbortSignal, name?: string,
): Promise<Inventory> {
  const headers = { Authorization: "Bearer " + apiKey, Accept: "application/json", "Accept-Language": "zh-CN" }
  const response = await fetch(base + "/models?format=codex", { headers, redirect: "error", signal })
  if (response.status === 401 || response.status === 403) return { type: "needs_auth" }
  if ([400, 404, 405, 501].includes(response.status)) return { type: "ready", models: [] }
  if (!response.ok) throw new Error("WeiLai.Chat Codex catalog returned HTTP " + response.status)
  const data = (await response.json()) as { models?: CodexEntry[] }
  if (!Array.isArray(data?.models)) throw new SyntaxError("无效的 Codex 模型目录")
  const models = new Map<string, Model.Info>()
  for (const item of data.models) {
    if (item?.visibility !== "list" || item.supported_in_api !== true) continue
    const id = typeof item.slug === "string" ? item.slug.trim() : ""
    if (!id || /[\s\x00-\x1f\x7f]/.test(id) || models.has(id)) continue
    const modalities = item.input_modalities
    if (Array.isArray(modalities) && !modalities.includes("text")) continue
    const model = Model.Info.default(providerID, Model.ID.make(id))
    const context = positive(item.context_window, 400_000)
    // Only consume catalog metadata. Codex-specific prompts and instructions are not model settings.
    models.set(id, {
      ...model,
      name: label(item.display_name) || id,
      capabilities: { ...model.capabilities, tools: true, input: Array.isArray(modalities) && modalities.includes("image") ? ["text", "image"] : ["text"] },
      limit: { context, output: Math.min(positive(item.max_output_tokens, 32_768), context) },
      variants: variants(item),
    })
  }
  const providerName = models.size && name ? await providerLabel(headers, signal, name) : undefined
  return { type: "ready", models: [...models.values()], providerName }
}
