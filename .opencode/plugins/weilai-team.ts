import { randomBytes } from "node:crypto"
import { mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs"
import { homedir } from "node:os"
import { join, resolve } from "node:path"
import { Plugin, Rpc } from "@opencode/plugin"
import { Schema } from "effect"

const statuses = ["idle", "busy", "queued", "error", "archived"] as const
type WorkerStatus = typeof statuses[number]
interface TeamWorkerView {
  id: string
  sessionId: string
  label: string
  role: string
  modelKey: string
  variant: string | null
  status: WorkerStatus
  worktree: string | null
  queuedCount: number
  lastSummary: string | null
  lastReportId: string | null
  updatedAt: number
}
interface TeamView {
  id: string
  leadSessionId: string
  leadTitle: string | null
  status: "active" | "ended"
  createdAt: number
  updatedAt: number
  workers: TeamWorkerView[]
}
interface NewWorker {
  label: string
  role: string
  modelKey?: string | null
  variant?: string | null
  initialTask?: string | null
  useWorktree?: boolean
}
interface SendInput {
  workerId: string
  message: string
  delivery?: "queue" | "steer"
}
interface InterruptInput {
  workerId: string
  message?: string | null
}
interface Report {
  id: string
  teamId: string
  workerId: string
  text: string
  createdAt: number
}

const string = { type: "string" } as const
const nullableString = { type: ["string", "null"] } as const
const boolean = { type: "boolean" } as const
const number = { type: "number" } as const
const nullType = { type: "null" } as const
function object<const P, const K extends readonly (keyof P & string)[]>(properties: P, required: K) {
  return { type: "object", properties, required, additionalProperties: false } as const
}

const workerView = object({
  id: string, sessionId: string, label: string, role: string, modelKey: string, variant: nullableString,
  status: { enum: statuses }, worktree: nullableString, queuedCount: number, lastSummary: nullableString,
  lastReportId: nullableString, updatedAt: number,
}, ["id", "sessionId", "label", "role", "modelKey", "variant", "status", "worktree", "queuedCount", "lastSummary", "lastReportId", "updatedAt"])
const teamView = object({
  id: string, leadSessionId: string, leadTitle: nullableString, status: { enum: ["active", "ended"] },
  createdAt: number, updatedAt: number, workers: { type: "array", items: workerView },
}, ["id", "leadSessionId", "leadTitle", "status", "createdAt", "updatedAt", "workers"])
const nullableTeam = { anyOf: [teamView, nullType] } as const
const result = object({ ok: boolean, team: nullableTeam, error: string }, ["ok", "team"])
const workerResult = object(
  { ok: boolean, team: nullableTeam, worker: { anyOf: [workerView, nullType] }, error: string },
  ["ok", "team", "worker"],
)
const teamRPC = Rpc.define({
  id: "rune.weilai-team",
  methods: {
    listTeams: {
      input: object({ includeEnded: boolean }, []),
      output: object({ teams: { type: "array", items: teamView } }, ["teams"]),
    },
    getTeamState: { input: object({ sessionId: string }, ["sessionId"]), output: object({ team: nullableTeam }, ["team"]) },
    startTeam: { input: object({ leadSessionId: string }, ["leadSessionId"]), output: result },
    createWorker: {
      input: object({
        leadSessionId: string, label: string, role: string, modelKey: nullableString, variant: nullableString,
        initialTask: nullableString, useWorktree: boolean,
      }, ["leadSessionId", "label", "role"]),
      output: workerResult,
    },
    sendToWorker: {
      input: object({ workerId: string, message: string, delivery: { enum: ["queue", "steer"] } }, ["workerId", "message"]),
      output: workerResult,
    },
    interruptWorker: { input: object({ workerId: string, message: nullableString }, ["workerId"]), output: workerResult },
    archiveWorker: { input: object({ workerId: string }, ["workerId"]), output: result },
    endTeam: { input: object({ teamId: string }, ["teamId"]), output: result },
  },
  events: {},
})

const optionalText = Schema.optional(Schema.NullOr(Schema.String))
const workerFields = {
  label: Schema.String, role: Schema.String, modelKey: optionalText, variant: optionalText,
  useWorktree: Schema.optional(Schema.Boolean),
}
const createToolInput = Schema.Struct({ workers: Schema.Array(Schema.Struct({ ...workerFields, initialTask: Schema.String })) })
const sendToolInput = Schema.Struct({
  workerId: Schema.String, message: Schema.String, delivery: Schema.optional(Schema.Literals(["queue", "steer"])),
})
const interruptToolInput = Schema.Struct({ workerId: Schema.String, message: optionalText })

type WorkerPhase =
  | { type: "idle" | "error" | "archived" }
  | { type: "submitting"; startedAt: number }
  | { type: "pending"; startedAt: number; inboxId: string }
  | { type: "running"; startedAt: number }

type WorkerEvent =
  | { type: "submit" | "externalStart"; at: number }
  | { type: "accepted" | "delivered"; inboxId: string }
  | { type: "finish"; failed: boolean }
  | { type: "interrupt" | "archive" }

// Callers run the I/O effects after changing phase. The pending inbox ID ignores
// terminal events from an earlier execution when a new prompt is still queued.
function step(phase: WorkerPhase, event: WorkerEvent): WorkerPhase {
  if (phase.type === "archived") return phase
  switch (event.type) {
    case "submit": return { type: "submitting", startedAt: event.at }
    case "accepted": return phase.type === "submitting"
      ? { type: "pending", startedAt: phase.startedAt, inboxId: event.inboxId } : phase
    case "delivered": return phase.type === "pending" && phase.inboxId === event.inboxId
      ? { type: "running", startedAt: phase.startedAt } : phase
    case "externalStart": return phase.type === "idle" || phase.type === "error"
      ? { type: "running", startedAt: event.at } : phase
    case "finish": return { type: event.failed ? "error" : "idle" }
    case "interrupt": return { type: "idle" }
    case "archive": return { type: "archived" }
  }
}

interface WorkerRuntime {
  phase: WorkerPhase
  queue: string[]
}
type WorkerRef = { team: TeamView; worker: TeamWorkerView }
type Context = Parameters<Parameters<typeof Plugin.define>[0]["setup"]>[0]
type SessionInfo = Awaited<ReturnType<Context["session"]["get"]>>
type WorkerReply = { ok: boolean; team: TeamView | null; worker: TeamWorkerView | null; error?: string }
type TeamReply = { ok: boolean; team: TeamView | null; error?: string }

function configDir() {
  const xdg = process.env.XDG_CONFIG_HOME?.trim()
  return resolve(process.env.OPENCODE_CONFIG_DIR?.trim() || (xdg ? join(xdg, "opencode") : join(homedir(), ".config", "opencode")))
}

function readJSON(file: string): unknown {
  try { return JSON.parse(readFileSync(file, "utf8")) } catch { return undefined }
}

function writeJSON(directory: string, name: string, value: unknown) {
  const path = join(directory, name)
  const temp = path + ".tmp." + process.pid
  try {
    mkdirSync(directory, { recursive: true })
    rmSync(temp, { force: true })
    writeFileSync(temp, JSON.stringify(value, null, 2) + "\n", { encoding: "utf8", flag: "wx", mode: 0o600 })
    renameSync(temp, path)
  } catch (error) {
    try { rmSync(temp, { force: true }) } catch { /* Preserve the original error. */ }
    throw error
  }
}

function readTeams(file: string): TeamView[] {
  const data = readJSON(file)
  if (!Array.isArray(data)) return []
  return (data as TeamView[]).filter((team) => team && typeof team.id === "string" &&
    typeof team.leadSessionId === "string" && (team.status === "active" || team.status === "ended") &&
    Array.isArray(team.workers))
    .map((team) => ({
      ...team,
      workers: team.workers.filter((worker) => worker && typeof worker.id === "string" && typeof worker.sessionId === "string"),
    }))
}

function readReports(file: string) {
  const data = readJSON(file)
  const reports = Array.isArray(data) ? (data as Report[]).filter((entry) =>
    entry && typeof entry.id === "string" && typeof entry.teamId === "string" && typeof entry.text === "string") : []
  return new Map(reports.slice(-200).map((report) => [report.id, report]))
}

function modelRef(key: string, variant?: string | null) {
  const match = /^([^:\s]+):([^\s]+)$/.exec(key)
  if (!match) return undefined
  return { providerID: match[1], id: match[2], ...(variant ? { variant } : {}) }
}

function roleModel(directory: string, label: string, role: string) {
  const name = label + " " + role
  const id = /front.?end|前端/i.test(name) ? "weilai-frontend"
    : /back.?end|后端/i.test(name) ? "weilai-backend"
    : /review|复核|审查/i.test(name) ? "weilai-reviewer"
    : /research|调研/i.test(name) ? "weilai-researcher" : "orchestrate"
  const config = readJSON(join(directory, "weilai-orchestrate.json")) as Record<string, unknown> | undefined
  return typeof config?.[id] === "string" ? modelRef(config[id]) : undefined
}

function shortId(prefix: string) { return prefix + randomBytes(9).toString("hex") }
function errorText(error: unknown) { return error instanceof Error ? error.message : "操作失败" }
function summarize(text: string) { return Array.from(text.replace(/\s+/g, " ").trim()).slice(0, 160).join("") }
function toolOutput(value: unknown) { return { content: JSON.stringify(value) } }
function workerFailure(error: unknown, ref?: WorkerRef): WorkerReply {
  return { ok: false, team: ref?.team ?? null, worker: ref?.worker ?? null, error: errorText(error) }
}

const teamFile = "weilai-teams.json"
const reportFile = "weilai-team-reports.json"

function openStore(dir: string) {
  const teams = readTeams(join(dir, teamFile))
  const reports = readReports(join(dir, reportFile))
  const runtime = new Map<string, WorkerRuntime>()
  const bySession = new Map<string, WorkerRef>()
  const recentEvents = new Set<string>()
  let operations: Promise<unknown> = Promise.resolve()

  const serial = <T>(operation: () => Promise<T> | T): Promise<T> => {
    const next = operations.then(operation)
    operations = next.catch(() => undefined)
    return next
  }
  for (const team of teams) {
    for (const worker of team.workers) {
      if (team.status === "ended") worker.status = "archived"
      if (worker.status === "busy" || worker.status === "queued") {
        worker.status = "error"
        worker.lastSummary = "服务重新加载，上一轮执行状态未确认，内存队列已清空。"
        worker.updatedAt = team.updatedAt = Date.now()
      }
      worker.queuedCount = 0
      if (worker.status !== "archived") {
        runtime.set(worker.id, { phase: { type: worker.status === "error" ? "error" : "idle" }, queue: [] })
        bySession.set(worker.sessionId, { team, worker })
      }
    }
  }
  return { dir, teams, reports, runtime, bySession, recentEvents, serial }
}

// A global plugin may be loaded in several locations on one server.
let store: ReturnType<typeof openStore> | undefined

export default Plugin.define({
  id: "rune.weilai-team",
  async setup(ctx) {
    const { dir, teams, reports, runtime, bySession, recentEvents, serial } = store ??= openStore(configDir())
    const controller = new AbortController()
    const background = (operation: () => Promise<void> | void) => {
      void serial(operation).catch((error) => console.warn("WeiLai team:", errorText(error)))
    }
    const saveTeams = () => writeJSON(dir, teamFile, teams)
    const persist = () => {
      try { saveTeams() } catch (error) { console.warn("WeiLai team persistence:", errorText(error)) }
    }

    const activeTeam = (leadSessionId: string) => teams.find((team) =>
      team.status === "active" && team.leadSessionId === leadSessionId)
    const sortedTeams = (includeEnded: boolean) => teams.filter((team) =>
      includeEnded || team.status === "active").sort((a, b) => b.updatedAt - a.updatedAt)
    const matchingTeam = (sessionId: string) => {
      const matching = sortedTeams(true).filter((team) => team.leadSessionId === sessionId ||
        team.workers.some((worker) => worker.sessionId === sessionId))
      return matching.find((team) => team.status === "active") ?? matching[0] ?? null
    }
    const refreshTitle = async (team: TeamView) => {
      try {
        const { title } = await ctx.session.get({ sessionID: team.leadSessionId })
        team.leadTitle = title ?? null
      } catch { /* Keep the last known title when the session is unavailable. */ }
      return team
    }
    const workerRef = (workerId: string, scope?: TeamView | null): WorkerRef => {
      const matches = (scope === undefined ? sortedTeams(false) : scope ? [scope] : [])
        .flatMap((team) => team.workers.map((worker) => ({ team, worker })))
      const id = matches.find(({ worker }) => worker.id === workerId)
      if (id) return id
      const labels = matches.filter(({ worker }) => worker.label === workerId && worker.status !== "archived")
      if (labels.length > 1) throw new Error("多个 Worker 使用该名称，请传入 Worker ID")
      if (!labels.length) throw new Error("找不到 Worker")
      return labels[0]
    }

    const publishWorker = ({ worker, team }: WorkerRef, state: WorkerRuntime) => {
      const phase = state.phase.type
      worker.queuedCount = state.queue.length
      worker.status = phase === "idle" || phase === "error" || phase === "archived"
        ? phase : state.queue.length ? "queued" : "busy"
      worker.updatedAt = team.updatedAt = Date.now()
      persist()
    }

    const ensureTeam = async (leadSessionId: string, lead?: SessionInfo) => {
      const existing = activeTeam(leadSessionId)
      if (existing) return existing
      if (teams.some((team) => team.workers.some((worker) => worker.sessionId === leadSessionId))) {
        throw new Error("请在主控会话中创建团队")
      }
      const session = lead ?? await ctx.session.get({ sessionID: leadSessionId })
      const stamp = Date.now()
      const team: TeamView = {
        id: shortId("t_"), leadSessionId, leadTitle: session.title ?? null,
        status: "active", createdAt: stamp, updatedAt: stamp, workers: [],
      }
      teams.push(team)
      try { saveTeams() } catch (error) { teams.pop(); throw error }
      return team
    }

    const latestText = async (worker: TeamWorkerView, startedAt: number) => {
      try {
        const history = await ctx.session.context({ sessionID: worker.sessionId })
        for (let i = history.length - 1; i >= 0; i--) {
          const message = history[i]
          if (message.type !== "assistant" || message.time.created < startedAt) continue
          const text = message.content.flatMap((part) => part.type === "text" ? [part.text] : []).join("\n").trim()
          if (text) return text
        }
      } catch { /* A completed execution can still have no readable assistant text. */ }
      return "Worker 已完成本轮执行，未取得可汇报的正文。"
    }

    const report = (ref: WorkerRef, text: string) => {
      const { team, worker } = ref
      const id = shortId("r_")
      const entry: Report = { id, teamId: team.id, workerId: worker.id, text, createdAt: Date.now() }
      reports.set(id, entry)
      if (reports.size > 200) {
        const oldest = reports.keys().next().value
        if (oldest !== undefined) reports.delete(oldest)
      }
      try { writeJSON(dir, reportFile, [...reports.values()]) }
      catch (error) { console.warn("WeiLai team report persistence:", errorText(error)) }
      worker.lastSummary = summarize(text)
      worker.lastReportId = id
      const body = text.length > 1500
        ? worker.lastSummary + "\n完整报告请调用 team_read_report，reportId: " + id
        : text
      const heading = `[From Worker ${worker.role} (${worker.label}, worker_id: ${worker.id}, session_id: ${worker.sessionId})]`
      // OpenCode's synthetic inbox supports queue delivery and waking an idle Session.
      void ctx.session.synthetic({
        sessionID: team.leadSessionId, text: heading + "\n" + body,
        description: "WeiLai Worker 回报", delivery: "queue", resume: true,
      }).catch(() => { /* The Lead may have been removed. */ })
    }

    const dispatchNext = (ref: WorkerRef, state: WorkerRuntime, message: string) => {
      state.phase = step(state.phase, { type: "submit", at: Date.now() })
      publishWorker(ref, state)
      const submitted = state.phase
      background(async () => {
        if (controller.signal.aborted || submitted !== state.phase) return
        try {
          const accepted = await ctx.session.prompt({
            sessionID: ref.worker.sessionId, text: message, delivery: "queue", resume: true,
          })
          state.phase = step(state.phase, { type: "accepted", inboxId: accepted.id })
        } catch (error) {
          state.phase = step(state.phase, { type: "finish", failed: true })
          report(ref, "Worker 派发失败：" + errorText(error))
          advance(ref, state)
        }
      })
    }

    const advance = (ref: WorkerRef, state: WorkerRuntime) => {
      const next = state.queue.shift()
      if (next !== undefined) dispatchNext(ref, state, next)
      else publishWorker(ref, state)
    }

    const createWorker = async (leadSessionId: string, input: NewWorker): Promise<WorkerReply> => {
      let team: TeamView | undefined
      let sessionId: string | undefined
      let worktree: string | null = null
      let lead: SessionInfo | undefined
      try {
        const label = input.label.trim()
        const role = input.role.trim()
        if (!label || !role || /[\r\n]/.test(label + role)) throw new Error("Worker 名称和角色必须是非空的单行文字")
        const key = input.modelKey?.trim()
        const variant = input.variant?.trim() || undefined
        const explicit = key ? modelRef(key, variant) : undefined
        if (key && !explicit) throw new Error("模型 key 必须采用 providerID:modelID 格式")
        lead = await ctx.session.get({ sessionID: leadSessionId })
        team = await ensureTeam(leadSessionId, lead)
        if (team.workers.some((worker) => worker.label === label && worker.status !== "archived")) {
          throw new Error("团队已有同名 Worker")
        }
        const id = shortId("w_")
        let configured = explicit ? undefined : roleModel(dir, label, role)
        if (configured) {
          const candidate = configured
          const catalog = await ctx.model.list({ location: lead.location, types: ["chat"] }).catch(() => undefined)
          if (!catalog?.data.some((model) => model.id === candidate.id && model.providerID === candidate.providerID)) {
            configured = undefined
          }
        }
        const bound = explicit ?? configured ?? lead.model
        const model = bound && variant ? { ...bound, variant } : bound

        let fallback: string | null = null
        if (input.useWorktree) {
          try {
            const created = await ctx.worktree.create({ projectID: lead.projectID, name: id })
            worktree = created.directory
            if (!worktree) throw new Error("服务未返回 worktree 路径")
          } catch (error) {
            fallback = summarize("无法创建独立 worktree，改用共享目录：" + errorText(error))
          }
        }
        const session = await ctx.session.create({
          parentID: leadSessionId, title: `[Worker] ${label} · ${role}`, model,
          location: worktree ? { directory: worktree } : lead.location,
          metadata: { weilaiTeam: { teamId: team.id, workerId: id, role, worktreeFallback: fallback } },
        })
        sessionId = session.id
        const selected = session.model ?? model
        const worker: TeamWorkerView = {
          id, sessionId, label, role,
          modelKey: selected ? selected.providerID + ":" + selected.id : "", variant: selected?.variant ?? null,
          status: "idle", worktree, queuedCount: 0, lastSummary: fallback, lastReportId: null, updatedAt: Date.now(),
        }
        const state: WorkerRuntime = { phase: { type: "idle" }, queue: [] }
        const ref = { team, worker }
        team.workers.push(worker)
        team.updatedAt = worker.updatedAt
        try { saveTeams() } catch (error) { team.workers.pop(); throw error }
        runtime.set(id, state)
        bySession.set(sessionId, ref)
        const task = input.initialTask?.trim()
        if (task) dispatchNext(ref, state, task)
        return { ok: true, team, worker }
      } catch (error) {
        if (sessionId) {
          await ctx.session.update({ sessionID: sessionId, archived: true }).catch(() => undefined)
        }
        if (worktree && lead && !sessionId) {
          await ctx.worktree.remove({ projectID: lead.projectID, directory: worktree, force: false }).catch(() => undefined)
        }
        return { ok: false, team: team ?? null, worker: null, error: errorText(error) }
      }
    }

    const sendToWorker = async (input: SendInput, scope?: TeamView | null): Promise<WorkerReply> => {
      let ref: WorkerRef | undefined
      try {
        ref = workerRef(input.workerId, scope)
        const state = runtime.get(ref.worker.id)
        const message = input.message.trim()
        if (!state) throw new Error("Worker 已归档")
        if (!message) throw new Error("请输入 Worker 消息")
        if (state.phase.type === "idle" || state.phase.type === "error") {
          dispatchNext(ref, state, message)
          return { ok: true, ...ref }
        }
        if (input.delivery === "steer" && state.phase.type === "running") {
          try {
            await ctx.session.prompt({ sessionID: ref.worker.sessionId, text: message, delivery: "steer", resume: true })
            return { ok: true, ...ref }
          } catch { /* Use the local queue when direct steering is unavailable. */ }
        }
        if (state.queue.length >= 64) throw new Error("Worker 的待发队列已满")
        if (input.delivery === "steer") state.queue.unshift(message)
        else state.queue.push(message)
        publishWorker(ref, state)
        return input.delivery === "steer"
          ? { ok: true, ...ref, error: "当前无法直接调整执行，指令已放到队首" }
          : { ok: true, ...ref }
      } catch (error) {
        return workerFailure(error, ref)
      }
    }

    const interruptWorker = async (input: InterruptInput, scope?: TeamView | null): Promise<WorkerReply> => {
      let ref: WorkerRef | undefined
      try {
        ref = workerRef(input.workerId, scope)
        const state = runtime.get(ref.worker.id)
        if (!state) throw new Error("Worker 已归档")
        await ctx.session.interrupt({ sessionID: ref.worker.sessionId, resume: false })
        state.queue.length = 0
        state.phase = step(state.phase, { type: "interrupt" })
        const message = input.message?.trim()
        if (message) dispatchNext(ref, state, message)
        else publishWorker(ref, state)
        return { ok: true, ...ref }
      } catch (error) {
        return workerFailure(error, ref)
      }
    }

    const markArchived = (ref: WorkerRef, state: WorkerRuntime) => {
      state.queue.length = 0
      state.phase = step(state.phase, { type: "archive" })
      runtime.delete(ref.worker.id)
      bySession.delete(ref.worker.sessionId)
      publishWorker(ref, state)
    }

    const archive = async (ref: WorkerRef) => {
      const state = runtime.get(ref.worker.id)
      if (!state) return
      const sessionID = ref.worker.sessionId
      await ctx.session.interrupt({ sessionID, resume: false })
      await ctx.session.update({ sessionID, archived: true })
      markArchived(ref, state)
    }

    const startTeam = async (leadSessionId: string): Promise<TeamReply> => {
      try { return { ok: true, team: await ensureTeam(leadSessionId) } }
      catch (error) { return { ok: false, team: null, error: errorText(error) } }
    }

    const endTeam = async (team: TeamView | undefined): Promise<TeamReply> => {
      try {
        if (!team) throw new Error("找不到团队")
        if (team.status === "ended") return { ok: true, team }
        for (const worker of team.workers) await archive({ team, worker })
        const previous = team.updatedAt
        team.status = "ended"
        team.updatedAt = Date.now()
        try { saveTeams() } catch (error) {
          team.status = "active"
          team.updatedAt = previous
          throw error
        }
        return { ok: true, team }
      } catch (error) {
        return { ok: false, team: team ?? null, error: errorText(error) }
      }
    }

    // OpenCode v2 publishes durable execution terminal events; idle notifications
    // may be absent (specs/v2/session.md).
    const subscribe = async () => {
      for await (const event of ctx.event.subscribe({
        types: ["session.inbox.delivered", "session.inbox.cancelled", "session.execution.started",
          "session.execution.succeeded", "session.execution.failed", "session.execution.interrupted",
          "session.model.selected", "session.archived", "session.deleted"],
        signal: controller.signal,
      })) {
        if (!bySession.has(event.data.sessionID)) continue
        background(async () => {
          const ref = bySession.get(event.data.sessionID)
          if (!ref) return
          const state = runtime.get(ref.worker.id)
          if (!state || recentEvents.has(event.id)) return
          recentEvents.add(event.id)
          if (recentEvents.size > 1024) {
            const oldest = recentEvents.values().next().value
            if (oldest !== undefined) recentEvents.delete(oldest)
          }
          if (event.type === "session.archived" || event.type === "session.deleted") {
            markArchived(ref, state)
          } else if (event.type === "session.model.selected") {
            ref.worker.modelKey = event.data.model.providerID + ":" + event.data.model.id
            ref.worker.variant = event.data.model.variant ?? null
            publishWorker(ref, state)
          } else if (event.type === "session.execution.started") {
            const next = step(state.phase, { type: "externalStart", at: event.created })
            if (next !== state.phase) {
              state.phase = next
              publishWorker(ref, state)
            }
          } else if (event.type === "session.inbox.delivered") {
            state.phase = step(state.phase, { type: "delivered", inboxId: event.data.inboxID })
          } else if (event.type === "session.inbox.cancelled") {
            if (state.phase.type === "pending" && state.phase.inboxId === event.data.inboxID) {
              state.phase = step(state.phase, { type: "interrupt" })
              advance(ref, state)
            }
          } else if (state.phase.type === "running") {
            const text = event.type === "session.execution.failed" ? "Worker 执行失败：" + event.data.error.message
              : event.type === "session.execution.interrupted" ? "Worker 本轮执行已中断。"
              : await latestText(ref.worker, state.phase.startedAt)
            state.phase = step(state.phase, { type: "finish", failed: event.type === "session.execution.failed" })
            report(ref, text)
            advance(ref, state)
          }
        })
      }
    }
    await ctx.rpc.register(teamRPC, {
      listTeams: async (raw) => {
        const { includeEnded } = raw as { includeEnded?: boolean }
        return { teams: await Promise.all(sortedTeams(includeEnded ?? false).map(refreshTitle)) }
      },
      getTeamState: async (raw) => {
        const { sessionId } = raw as { sessionId: string }
        const team = matchingTeam(sessionId)
        return { team: team ? await refreshTitle(team) : null }
      },
      startTeam: async (raw) => serial(() => startTeam((raw as { leadSessionId: string }).leadSessionId)),
      createWorker: async (raw) => {
        const input = raw as NewWorker & { leadSessionId: string }
        return serial(() => createWorker(input.leadSessionId, input))
      },
      sendToWorker: async (raw) => serial(() => sendToWorker(raw as SendInput)),
      interruptWorker: async (raw) => serial(() => interruptWorker(raw as InterruptInput)),
      archiveWorker: async (raw) => serial(async () => {
        let ref: WorkerRef | undefined
        try {
          ref = workerRef((raw as { workerId: string }).workerId)
          await archive(ref)
          return { ok: true, team: ref.team }
        } catch (error) {
          return { ok: false, team: ref?.team ?? null, error: errorText(error) }
        }
      }),
      endTeam: async (raw) => serial(() => endTeam(teams.find((team) => team.id === (raw as { teamId: string }).teamId))),
    })

    await ctx.tool.transform((editor) => {
      editor.add({
        name: "team_start", description: "为当前主控会话开启或恢复持久团队", input: Schema.Struct({}),
        execute: async (_, context) => toolOutput(await serial(() => startTeam(context.sessionID))),
      })
      editor.add({
        name: "team_create_workers", description: "创建一个或多个持久 Worker 会话并异步派发初始简报",
        input: createToolInput,
        execute: async ({ workers }, context) => {
          if (!workers.length) return toolOutput({ ok: false, error: "至少提供一个 Worker" })
          const results = []
          for (const spec of workers) {
            const { ok, worker, error } = await serial(() => createWorker(context.sessionID, spec))
            results.push({
              ok, workerId: worker?.id, sessionId: worker?.sessionId, status: worker?.status,
              worktree: worker?.worktree, worktreeFallback: worker?.worktree === null ? worker.lastSummary : null, error,
            })
          }
          return toolOutput({ ok: results.every((item) => item.ok), workers: results })
        },
      })
      editor.add({
        name: "team_send_to_worker", description: "按 ID 或名称追加任务；steer 尽快纠偏，queue 等待当前轮次结束",
        input: sendToolInput,
        execute: async (input, context) =>
          toolOutput(await serial(() => sendToWorker(input, activeTeam(context.sessionID) ?? null))),
      })
      editor.add({
        name: "team_interrupt_worker", description: "中断 Worker 当前执行，清空待发队列，可随后派发替换指令",
        input: interruptToolInput,
        execute: async (input, context) =>
          toolOutput(await serial(() => interruptWorker(input, activeTeam(context.sessionID) ?? null))),
      })
      editor.add({
        name: "team_list_workers", description: "查看当前团队的 Worker 会话、模型、队列和回报摘要", input: Schema.Struct({}),
        execute: async (_, context) => {
          const team = activeTeam(context.sessionID) ?? matchingTeam(context.sessionID)
          return toolOutput({ team, workers: team?.workers ?? [] })
        },
      })
      editor.add({
        name: "team_read_report", description: "按报告 ID 读取当前团队的一份完整历史回报",
        input: Schema.Struct({ reportId: Schema.String }),
        execute: async ({ reportId }, context) => {
          const entry = reports.get(reportId)
          const team = teams.find((team) => team.id === entry?.teamId && team.leadSessionId === context.sessionID)
          return toolOutput(team && entry ? { ok: true, report: entry } : { ok: false, error: "找不到该团队报告" })
        },
      })
      editor.add({
        name: "team_end", description: "归档 Worker 会话并结束当前团队", input: Schema.Struct({}),
        execute: async (_, context) => toolOutput(await serial(() => endTeam(activeTeam(context.sessionID)))),
      })
    })

    const orchestrationPrompt = (team: TeamView | null, userTask: string) => {
      const existing = team?.workers.filter((w) => w.status !== "archived") ?? []
      const roster = existing.length
        ? existing.map((w) => `- ${w.label}（角色: ${w.role}，workerId: ${w.id}，状态: ${w.status}，模型: ${w.modelKey || "默认"}）`).join("\n")
        : "（当前暂无活跃 Worker）"
      const rawCfg = readJSON(join(dir, "weilai-orchestrate.json"))
      const cfgObj = rawCfg && typeof rawCfg === "object"
        ? ((rawCfg as { roles?: unknown }).roles && typeof (rawCfg as { roles?: unknown }).roles === "object"
            ? (rawCfg as { roles: Record<string, unknown> }).roles
            : (rawCfg as Record<string, unknown>))
        : {}
      const roleBindings = Object.entries(cfgObj)
        .filter(([, value]) => typeof value === "string" && value.includes(":"))
        .map(([k, v]) => `- ${k}: ${v as string}`)
        .join("\n")
      const bindingBlock = roleBindings ? `\n已配置的角色模型偏好（默认优先沿用）：\n${roleBindings}\n` : ""
      if (!userTask) {
        return [
          "【/orchestration 多 Worker 协同模式】",
          "请先调用 `team_list_workers` 检查当前团队状态，向用户简要汇报现有 Worker 情况，并询问本次需要拆解协同的目标任务。",
          `当前团队 Worker：\n${roster}`,
        ].join("\n\n")
      }
      return [
        "【/orchestration 多 Worker 编排任务 — 按 Orca 协同规范执行】",
        "你现在是本团队的 Lead（主控），请严格按以下 5 步拆解并调度持久 Worker，不要自己包办已分派的实现工作：",
        "1. **先看依赖，再定分工**：先用只读工具摸清现状与接口边界，定好共享接口契约（方法、字段、类型、错误）和互不重叠的可写文件归属（同一文件只指定唯一写入者，强依赖按阶段串行）。优先复用当前已有 Worker，或按模块/角色创建 1..N 个持久 Worker。",
        "   - 独立调研：每人一个具体问题、共用证据标准；",
        "   - 独立模块实现：约定共享契约后并行派工（如 `frontend` / `backend`），每批验收集成后再放行依赖项；",
        "   - 共享文件或前后依赖：串行实现 → 独立只读复核 → 修正；",
        "   - 多角度审查：各自只读检查同一版本。",
        "2. **写 Worker 能独立执行的完整派工简报**：每份 `initialTask` 必须写明：任务编号、用户原话与约束、工作目录/基线、共享接口契约、严格可写路径边界、禁止越界事项、验收命令与回报格式。",
        "3. **并行派工后立刻结束本轮等待自动回报**：一次批里调用 `team_create_workers`（新建 Worker）和/或 `team_send_to_worker`（复用已有 Worker）。派发成功后**立即停止本轮调用、不要轮询**，Worker 完成后系统会自动发送 `[From Worker ...]` 唤醒你。",
        "4. **事件驱动监督与纠偏**：收到 `[From Worker ...]` 后核对结果，长报告用 `team_read_report` 读全文；发现偏离或新要求时用 `team_send_to_worker(delivery: \"steer\")` 纠偏或 `team_interrupt_worker` 中断替换。",
        "5. **集成、只读复核与实机验收**：收齐所有 Worker 回报后检查实际 diff 与接口一致性，跨边界/高风险改动派独立只读 `reviewer` Worker 复核，最后在集成版本运行验收命令并向用户汇报结果。",
        `当前团队已有 Worker：\n${roster}${bindingBlock}`,
        `用户原始需求：\n${userTask}`,
      ].join("\n\n")
    }

    await ctx.command.transform((editor) => {
      editor.add({
        name: "orchestration",
        description: "Orca 式多 Worker 协同：拆解任务、并行派工、自动回报与只读复核",
        execute: async ({ sessionID, prompt, delivery }) => {
          const userTask = prompt.text.trim()
          const existing = matchingTeam(sessionID)
          const team = existing ?? (await serial(() => startTeam(sessionID))).team
          const text = orchestrationPrompt(team, userTask)
          await ctx.session.prompt({
            sessionID,
            text,
            delivery: delivery === "steer" ? "steer" : "queue",
            resume: true,
          })
        },
      })
    })

    void subscribe().catch((error) => {
      if (!controller.signal.aborted) console.warn("WeiLai team event subscription:", errorText(error))
    })
    return () => controller.abort()
  },
})
