// WeiLai bundled: weilai-team.ts
import { createHash, randomBytes } from "node:crypto"
import { closeSync, lstatSync, mkdirSync, openSync, readFileSync, realpathSync, renameSync, rmSync, writeFileSync } from "node:fs"
import { fileURLToPath } from "node:url"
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
  queueState?: string
  pauseNote?: string | null
  taskId?: string | null
  receipt?: string | null
  queueToken?: string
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
  queueState: string, pauseNote: nullableString, taskId: nullableString, receipt: nullableString, queueToken: string,
  progress: object({
    currentOrder: number, startedAt: number, nextOrder: number,
    recent: { type: "array", items: object({ order: number, at: number, outcome: string }, ["order", "at", "outcome"]) },
  }, ["recent"]),
}, ["id", "sessionId", "label", "role", "modelKey", "variant", "status", "worktree", "queuedCount", "lastSummary", "lastReportId", "updatedAt"])
const teamView = object({
  id: string, leadSessionId: string, leadTitle: nullableString, status: { enum: ["active", "ended"] },
  leadModelKey: string, leadVariant: nullableString,
  createdAt: number, updatedAt: number, workers: { type: "array", items: workerView },
}, ["id", "leadSessionId", "leadTitle", "status", "createdAt", "updatedAt", "workers"])
const nullableTeam = { anyOf: [teamView, nullType] } as const
const result = object({ ok: boolean, team: nullableTeam, error: string }, ["ok", "team"])
const interruptStates = ["interrupted", "notInterrupted", "unconfirmed", "failed"] as const
const workerResult = object(
  { ok: boolean, team: nullableTeam, worker: { anyOf: [workerView, nullType] }, error: string,
    acceptedTaskId: string, notice: string, interruptStatus: { enum: interruptStates } },
  ["ok", "team", "worker"],
)
const accessRPC = Rpc.define({
  id: "rune.weilai-chat",
  methods: {
    modelAccess: {
      input: object({ provider: string, model: string }, ["provider", "model"]),
      output: object({ available: boolean, owner: string }, ["available", "owner"]),
    },
  },
  events: {},
})
const customRPC = Rpc.define({
  id: "rune.custom-openai",
  methods: {
    list: {
      input: object({}, []),
      output: object({ providers: { type: "array", items: { type: "object" } } }, ["providers"]),
    },
  },
  events: {},
})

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
    controlWorker: {
      input: object({ workerId: string, token: string, modelKey: string, action: { enum: ["stop", "resume", "clear", "reviewed", "recheck", "cancelled"] } },
        ["workerId", "token", "action"]), output: workerResult,
    },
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

// Session.prompt accepts the final message ID. Keep the same ID across the
// durable intent, inbox receipt, delivered user message and the terminal turn.
type ModelBinding = { modelKey: string; variant: string | null; owner: string; endpoint?: string | null }
type Scope = { service: string; project: string; directory: string; session: string; worker: string }
type Task = ModelBinding & { id: string; order: number; text: string; created: number }
type Attempt = { task: Task; started: number; receipt: "claimed" | "accepted" | "delivered" }
// Only one in-flight correction may be waiting on the original turn. Both
// prompt IDs must survive restart, even when they share one terminal record.
type Run = Attempt & { prior?: Attempt }
type Pause = "manual" | "unknown" | "legacy" | "model" | "stopFailed" | "failed"
type Interruption = { busy?: number; idle: number }
type WorkerPhase =
  | { type: "idle"; acknowledged?: Interruption }
  | { type: "external" | "archived" }
  | { type: "active"; run: Run }
  | { type: "stopping"; run?: Run; requested: number }
  | { type: "paused"; reason: Pause; note: string; run?: Run }
type Outcome = "succeeded" | "failed" | "interrupted" | "cancelled" | "reviewed" | "cleared"
type Decision = { id: string; order: number; outcome: Outcome; at: number }
interface WorkerRuntime {
  scope?: Scope
  phase: WorkerPhase
  queue: Task[]
  sequence: number
  decisions: Decision[]
  missing?: number
  approval?: string
  change?: string
}
type WorkerEvent =
  | { type: "claim"; run: Run }
  | { type: "receipt"; id: string; receipt: "accepted" | "delivered" }
  | { type: "external" | "free" | "archive" }
  | { type: "resume"; acknowledged?: Interruption }
  | { type: "guide"; next: Attempt }
  | { type: "running"; id: string }
  | { type: "stop"; requested: number }
  | { type: "pause"; reason: Pause; note: string }
  | { type: "settle"; id: string; outcome: Outcome; note: string; modelFailure: boolean }

function current(phase: WorkerPhase) { return "run" in phase ? phase.run : undefined }
const stopped = (note = "已暂停，后续任务等待手动继续。"): WorkerPhase =>
  ({ type: "paused", reason: "manual", note })

// No terminal event carries a task ID (packages/schema/src/session.ts).
// Only a verified turn or an explicit resolution can settle the current claim.
function step(phase: WorkerPhase, event: WorkerEvent): WorkerPhase {
  if (phase.type === "archived") return phase
  const run = current(phase)
  switch (event.type) {
    case "archive": return { type: "archived" }
    case "claim": return phase.type === "idle" ? { type: "active", run: event.run } : phase
    case "guide":
      return phase.type === "active" && !phase.run.prior
        ? { type: "active", run: { ...event.next, prior: phase.run } } : phase
    case "running":
      return phase.type === "paused" && phase.reason === "unknown" && run?.task.id === event.id
        ? { type: "active", run: { ...run, receipt: "delivered" } } : phase
    case "receipt":
      return run?.task.id === event.id && run.receipt !== "delivered" && run.receipt !== event.receipt
        ? { ...phase, run: { ...run, receipt: event.receipt } } : phase
    case "external": return phase.type === "idle" ? { type: "external" } : phase
    case "free": return phase.type === "external" ? { type: "idle" } : phase
    case "stop": return { type: "stopping", run, requested: event.requested }
    case "pause": return { type: "paused", reason: event.reason, note: event.note, run }
    case "resume": return phase.type === "paused" && !run ? { type: "idle", acknowledged: event.acknowledged } : phase
    case "settle":
      if (event.id !== run?.task.id) return phase
      if (run.prior && event.outcome === "cancelled") {
        return { type: "paused", run: run.prior, reason: "stopFailed", note: "纠偏消息已撤回，原任务仍需核对。" }
      }
      if (phase.type === "stopping" || (phase.type === "paused" && phase.reason !== "unknown")
          || ["interrupted", "cancelled", "reviewed"].includes(event.outcome)) return stopped()
      if (event.modelFailure) return { type: "paused", reason: "model", note: event.note }
      return { type: "idle" }
  }
}

function reflect(worker: TeamWorkerView, state: WorkerRuntime) {
  const phase = state.phase
  const run = current(phase)
  worker.queuedCount = state.queue.length + (state.missing ?? 0)
  // Old clients only know the five original values. Never expose paused as idle.
  worker.status = phase.type === "archived" ? "archived"
    : phase.type === "paused" || phase.type === "stopping" ? "error"
    : state.queue.length ? "queued" : phase.type === "idle" ? "idle" : "busy"
  worker.queueState = phase.type === "paused" ? phase.reason : phase.type
  worker.pauseNote = phase.type === "paused" ? phase.note : phase.type === "stopping" ? "正在核对停止结果" : null
  worker.taskId = run?.task.id ?? null
  worker.receipt = run?.receipt ?? null
  worker.queueToken = hash([worker.id, worker.updatedAt, phase.type, worker.queueState, worker.taskId, worker.receipt, state.sequence,
    state.queue.map((t) => t.id), state.missing, state.change, state.approval, worker.modelKey, worker.variant])
}

function hash(value: unknown) { return createHash("sha256").update(JSON.stringify(value)).digest("hex") }
function serviceIdentity() {
  const env = process.env
  return hash([env.OPENCODE_DB || "", resolve(env.XDG_DATA_HOME || join(homedir(), ".local", "share")), env.OPENCODE_DATABASE || ""])
}
function scopeOf(worker: TeamWorkerView, session: SessionInfo): Scope {
  return { service: serviceIdentity(), project: session.projectID, directory: session.location.directory,
    session: session.id, worker: worker.id }
}
function taskOf(state: WorkerRuntime, text: string, binding: ModelBinding): Task {
  const created = Date.now()
  const order = ++state.sequence
  const prefix = (BigInt(created) * 4096n + BigInt(order % 4096)).toString(16).slice(-12)
  const alphabet = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz"
  const id = "msg_" + prefix + Array.from(randomBytes(14), (b) => alphabet[b % alphabet.length]).join("")
  return { ...binding, id, order, created, text }
}
function record(state: WorkerRuntime, task: Task, outcome: Outcome) {
  state.decisions.push({ id: task.id, order: task.order, outcome, at: Date.now() })
  if (state.decisions.length > 128) state.decisions.splice(0, state.decisions.length - 128)
}
type Control = { workerId: string; token: string; modelKey?: string; action: "stop" | "resume" | "clear" | "reviewed" | "recheck" | "cancelled" }
type WorkerRef = { team: TeamView; worker: TeamWorkerView }
type Context = Parameters<Parameters<typeof Plugin.define>[0]["setup"]>[0]
type SessionInfo = Awaited<ReturnType<Context["session"]["get"]>>
type WorkerReply = {
  ok: boolean; team: TeamView | null; worker: TeamWorkerView | null; error?: string
  acceptedTaskId?: string; notice?: string; interruptStatus?: typeof interruptStates[number]
}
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
  const temp = path + shortId(".tmp.")
  try {
    mkdirSync(directory, { recursive: true })
    writeFileSync(temp, JSON.stringify(value, null, 2) + "\n", { encoding: "utf8", flag: "wx", mode: 0o600 })
    renameSync(temp, path)
  } catch (error) {
    try { rmSync(temp, { force: true }) } catch { /* Preserve the original error. */ }
    throw error
  }
}

function legacyArray(file: string): unknown[] {
  try {
    if (!lstatSync(file).isFile()) throw new Error("协作文件不是普通文件")
    const data = JSON.parse(readFileSync(file, "utf8"))
    if (!Array.isArray(data)) throw new Error("旧版协作文件格式有误，已保留原文件")
    return data
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") return []
    throw error
  }
}

function readTeams(file: string): TeamView[] {
  const data = legacyArray(file)
  return (data as TeamView[]).filter((team) => team && typeof team.id === "string" &&
    typeof team.leadSessionId === "string" && (team.status === "active" || team.status === "ended") &&
    Array.isArray(team.workers))
    .map((team) => ({
      ...team,
      workers: team.workers.filter((worker) => worker && typeof worker.id === "string" && typeof worker.sessionId === "string"),
    }))
}

function readReports(file: string) {
  const data = legacyArray(file)
  const reports = Array.isArray(data) ? (data as Report[]).filter((entry) =>
    entry && typeof entry.id === "string" && typeof entry.teamId === "string" && typeof entry.text === "string") : []
  return new Map(reports.slice(-200).map((report) => [report.id, report]))
}

function normalized(value?: string | null) { return !value || value === "default" ? null : value }

function modelRef(key: string, variant?: string | null) {
  const match = /^([^:\s]+):(.+)$/.exec(key)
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
  const roles = (config?.roles ?? config) as Record<string, unknown> | undefined
  return typeof roles?.[id] === "string" ? modelRef(roles[id]) : undefined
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

// A bundled plugin is shipped as one file. Use the host runtime's SQLite
// binding so the configuration directory, not a JS process, owns the lock.
// No database transaction spans a call to OpenCode.
interface Database {
  exec(sql: string): void
  prepare(sql: string): {
    get(...params: unknown[]): unknown
    run(...params: unknown[]): unknown
    finalize?(): void
  }
  close(): void
}
// Bun can retain the last row and its read lock until a statement is
// finalized. In particular a failed compare-and-swap must release its write
// lock before the next process can claim work, even if the GC never runs.
function get(db: Database, sql: string, ...args: unknown[]) {
  const statement = db.prepare(sql)
  try { return statement.get(...args) }
  finally { statement.finalize?.() }
}
function transaction(db: Database, write: () => void) {
  db.exec("BEGIN IMMEDIATE")
  try {
    write()
    db.exec("COMMIT")
  } catch (error) {
    try { db.exec("ROLLBACK") } catch { /* SQLite already rolled back the failed write. */ }
    throw error
  }
}
type DatabaseClass = new (file: string) => Database
type Snapshot = {
  version: 1
  teams: TeamView[]
  owners: [string, string][]
  states: [string, WorkerRuntime][]
  reports: Report[]
}

async function openStore(dir: string) {
  const driver = process.versions.bun ? "bun:sqlite" : "node:sqlite"
  const sqlite = await import(driver)
  const Driver: DatabaseClass = sqlite.DatabaseSync ?? sqlite.Database
  const file = join(dir, "weilai-team-queue.sqlite3")
  const teams: TeamView[] = []
  const owners = new Map<string, string>()
  const reports = new Map<string, Report>()
  const runtime = new Map<string, WorkerRuntime>()
  const bySession = new Map<string, WorkerRef>()
  const recentEvents = new Set<string>()
  const service = serviceIdentity()
  let operations: Promise<unknown> = Promise.resolve()
  let revision = -1
  let dirty = true

  function connect() {
    mkdirSync(dir, { recursive: true, mode: 0o700 })
    try { closeSync(openSync(file, "wx", 0o600)) }
    catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "EEXIST") throw error
    }
    if (!lstatSync(file).isFile()) throw new Error("协作数据文件不是常规文件")
    const db = new Driver(file)
    try {
      db.exec("PRAGMA busy_timeout=1200; PRAGMA synchronous=FULL")
      if (!get(db, "SELECT 1 FROM sqlite_master WHERE type='table' AND name='journal'")) {
        db.exec("CREATE TABLE IF NOT EXISTS journal (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL)")
      }
      return db
    } catch (error) { db.close(); throw error }
  }

  function legacy(): Snapshot {
    const all = readTeams(join(dir, teamFile))
    const states: Snapshot["states"] = []
    for (const team of all) {
      for (const worker of team.workers) {
        const missing = Math.max(0, Math.trunc(worker.queuedCount || 0))
        const archived = team.status === "ended" || worker.status === "archived"
        const phase: WorkerPhase = archived ? { type: "archived" }
          : missing || worker.status === "busy" || worker.status === "queued" || worker.status === "error"
          ? { type: "paused", reason: "legacy", note: missing
            ? "旧版只记录了 " + missing + " 条待发任务的数量，正文无法还原。请核对后重新提交。"
            : "旧版没有保存上一轮的任务 ID，请先核对会话记录。" }
          : { type: "idle" }
        states.push([worker.id, { phase, queue: [], decisions: [], sequence: 0, missing }])
      }
    }
    return { version: 1, teams: all, states, owners: [], reports: [...readReports(join(dir, reportFile)).values()] }
  }

  function load() {
    const db = connect()
    try {
      const row = get(db, "SELECT revision FROM journal WHERE id=1") as { revision: number } | undefined
      if (!dirty && (row?.revision ?? 0) === revision) return
      if (!row && revision > 0) throw new Error("协作队列文件已更换，请核对备份")
      const stored = row ? get(db, "SELECT revision,payload FROM journal WHERE id=1") as
        { revision: number; payload: string } : undefined
      const snapshot: Snapshot = stored ? JSON.parse(stored.payload) : legacy()
      if (snapshot.version !== 1) throw new Error("协作数据版本不兼容，请升级插件，原文件已保留")
      dirty = true
      teams.length = 0
      reports.clear()
      owners.clear()
      runtime.clear()
      bySession.clear()
      for (const [id, owner] of snapshot.owners) owners.set(id, owner)
      for (const [id, state] of snapshot.states) runtime.set(id, state)
      for (const report of snapshot.reports) reports.set(report.id, report)
      for (const team of snapshot.teams) {
        teams.push(team)
        for (const worker of team.workers) {
          const state = runtime.get(worker.id)
          if (!state || !Array.isArray(state.queue) || state.queue.length > 64 ||
              (state.scope && (state.scope.worker !== worker.id || state.scope.session !== worker.sessionId))) {
            throw new Error("协作任务数据不一致，已保留原文件，请核对备份")
          }
          if (team.status === "ended") state.phase = { type: "archived" }
          reflect(worker, state)
          if (worker.status !== "archived" && owns(team)) bySession.set(worker.sessionId, { team, worker })
        }
      }
      revision = stored?.revision ?? 0
      dirty = false
    } finally { db.close() }
  }

  const owns = (team: TeamView) => (owners.get(team.id) ?? service) === service
  function saveTeams() {
    dirty = true
    const db = connect()
    try {
      const data: Snapshot = { version: 1, teams, states: [...runtime], owners: [...owners], reports: [...reports.values()] }
      const payload = JSON.stringify(data)
      transaction(db, () => {
        const row = get(db, "SELECT revision FROM journal WHERE id=1") as { revision: number } | undefined
        if ((row?.revision ?? 0) !== revision) throw new Error("另一窗口已更新协作任务，请刷新后重试")
        const statement = db.prepare("INSERT OR REPLACE INTO journal VALUES(1, ?, ?)")
        try { statement.run(revision + 1, payload) }
        finally { statement.finalize?.() }
      })
      revision++
      dirty = false
      // Compatibility exports contain no pending bodies and never overwrite the journal on upgrade.
      try {
        transaction(db, () => {
          if (get(db, "SELECT 1 FROM journal WHERE id=1 AND revision=?", revision)) {
            writeJSON(dir, teamFile, teams)
            writeJSON(dir, reportFile, data.reports)
          }
        })
      } catch (error) { console.warn("WeiLai 兼容导出失败，队列已保存：", errorText(error)) }
    } catch (error) {
      throw new Error("协作队列保存失败：" + errorText(error))
    } finally { db.close() }
  }
  const serial = <T>(operation: () => Promise<T> | T): Promise<T> => {
    const next = operations.then(async () => {
      try { load(); return await operation() }
      catch (error) { dirty = true; throw error }
    })
    operations = next.catch(() => undefined)
    return next
  }
  return { dir, teams, reports, runtime, bySession, recentEvents, serial, saveTeams, owns, owners, service }
}

// Local server plugins are standalone files. Discovery loads both scopes before deduplicating
// IDs (packages/core/src/plugin/supervisor.ts). Only one managed copy may own the hooks.
function usesGlobalCopy() {
  const history = [
    "2034591983b03aae453f03f68bf42cb48e671e14bc30f3b3e66acbee2889fec5"
  ]
  for (const suffix of ["", ".disabled"]) {
    const path = join(configDir(), "plugins", "weilai-team.ts" + suffix)
    try {
      const stat = lstatSync(path)
      if (!stat.isFile() || stat.size > 2 * 1024 * 1024) continue
      if (realpathSync(fileURLToPath(import.meta.url)) === realpathSync(path)) return false
      const source = readFileSync(path, "utf8").replaceAll("\r\n", "\n")
      const digest = createHash("sha256").update(source).digest("hex")
      if (history.includes(digest)) return true
      const receipts = join(configDir(), ".weilai-bundled")
      if (lstatSync(receipts, { throwIfNoEntry: false })?.isDirectory()
        && lstatSync(join(receipts, "weilai-team.ts." + digest), { throwIfNoEntry: false })?.isFile()) return true
      // Uninstalled source copies have no receipts. Match the actual entry, as the manager does.
      if (source.startsWith("// WeiLai bundled: weilai-team.ts\n")
        && source.includes('Plugin.define({\n  id: "rune.weilai-team",')
        && source.includes("\n    await ctx.rpc.register(teamRPC,")) return true
    } catch { /* This file can also be installed without a global copy. */ }
  }
  return false
}

export default usesGlobalCopy() ? Plugin.define({
  id: "rune.weilai-team.project",
  async setup() {},
}) : Plugin.define({
  id: "rune.weilai-team",
  async setup(ctx) {
    const { dir, teams, reports, runtime, bySession, recentEvents, serial, saveTeams, owns, owners, service } =
      await openStore(configDir())
    const controller = new AbortController()
    const background = (operation: () => Promise<void> | void) => {
      void serial(operation).catch((error) => console.warn("WeiLai team:", errorText(error)))
    }

    const activeTeam = (leadSessionId: string) => teams.find((team) =>
      owns(team) && team.status === "active" && team.leadSessionId === leadSessionId)
    const sortedTeams = (includeEnded: boolean) => teams.filter((team) =>
      owns(team) && (includeEnded || team.status === "active")).sort((a, b) => b.updatedAt - a.updatedAt)
    const matchingTeam = (sessionId: string) => {
      const matching = sortedTeams(true).filter((team) => team.leadSessionId === sessionId ||
        team.workers.some((worker) => worker.sessionId === sessionId))
      return matching.find((team) => team.status === "active") ?? matching[0] ?? null
    }
    // Only listTeams gets this read-only projection. Never add task text, binding
    // details or a second copy of the journal to the team or compatibility export.
    const forOverview = (worker: TeamWorkerView) => {
      const state = runtime.get(worker.id)
      if (!state || state.phase.type === "archived") return worker
      const run = current(state.phase)
      const recent = (state.decisions ?? []).filter((entry) => entry.outcome !== "cleared").slice(-8)
        .map(({ order, at, outcome }) => ({ order, at, outcome }))
      const progress = {
        ...(run ? { currentOrder: run.task.order, startedAt: run.started } : {}),
        ...(state.queue.length ? { nextOrder: state.queue[0].order } : {}),
        recent,
      }
      return { ...worker, progress }
    }
    const refreshTitle = async (team: TeamView, overview = false) => {
      let model: SessionInfo["model"] | undefined
      try {
        const session = await ctx.session.get({ sessionID: team.leadSessionId })
        team.leadTitle = session.title ?? null
        model = session.model
      } catch { /* Keep the last known title when the session is unavailable. */ }
      if (!overview) return team
      return {
        ...team, workers: team.workers.map(forOverview),
        ...(model ? { leadModelKey: model.providerID + ":" + model.id, leadVariant: normalized(model.variant) } : {}),
      }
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
      // Even a pause → resume → pause cycle can return to the same visible
      // queue. A confirmation opened before the cycle must stay obsolete.
      worker.updatedAt = team.updatedAt = Math.max(Date.now(), (team.updatedAt || 0) + 1)
      reflect(worker, state)
      saveTeams()
      if (state.phase.type !== "idle" || discovering.get(worker.sessionId)?.task !== state.queue[0]?.id) {
        stopDiscovery(worker.sessionId)
      }
    }

    const getWorker = async (ref: WorkerRef, state: WorkerRuntime) => {
      const session = await ctx.session.get({ sessionID: ref.worker.sessionId })
      const scope = scopeOf(ref.worker, session)
      if (!owns(ref.team) || session.parentID !== ref.team.leadSessionId ||
          (state.scope && hash(scope) !== hash(state.scope))) {
        throw new Error("服务、项目或会话归属已改变，请在原服务核对")
      }
      return session
    }
    const requireState = (ref: WorkerRef) => {
      const state = runtime.get(ref.worker.id)
      if (!state || state.phase.type === "archived" || !owns(ref.team)) throw new Error("Worker 已归档或属于其他服务")
      return state
    }

    // Match the desktop admission check. A refreshed credential, a re-created
    // endpoint or an old catalog cannot authorize an earlier queued prompt.
    class CatalogPending extends Error {}
    async function bindingFor(location: SessionInfo["location"], model: SessionInfo["model"]): Promise<ModelBinding> {
      if (!model) throw new Error("请先为 Worker 选择对话模型")
      const { providerID, id } = model
      const catalog = await ctx.model.list({ location, types: ["chat"] })
      const info = catalog.data.find((m) => m.id === id && m.providerID === providerID)
      if (!info) throw new CatalogPending("当前对话模型不可用，请刷新或手动切换")
      if (info.enabled === false || (normalized(model.variant) && !info.variants?.some((v) => v.id === model.variant))) {
        throw new Error("当前对话模型或推理档位不可用，请手动切换")
      }
      let owner = providerID
      let endpoint: string | null = null
      if (providerID === "weilai-chat" || providerID.startsWith("weilai-chat-group-")) {
        const access = await ctx.rpc(accessRPC).modelAccess({ provider: providerID, model: id })
        if (!access.available || !access.owner) throw new CatalogPending("WeiLai.Chat 授权或模型未确认，请同步或切换模型")
        owner = access.owner
      } else if (providerID.startsWith("custom-openai-")) {
        const entries = (await ctx.rpc(customRPC).list({})).providers as {
          id: string; revision?: string; remoteModels?: string[]; unverifiedModels?: string[]; discovery?: string
          baseURL?: string; protocol?: string
        }[]
        const entry = entries.find((p) => p.id === providerID)
        if (entry?.discovery === "loading") throw new CatalogPending("自定义接口正在加载，请稍后重试")
        if (!entry?.revision || !entry.baseURL || (entry.protocol && entry.protocol !== "compatible") ||
            entry.discovery === "unauthorized" || entry.discovery === "changed" ||
            !(entry.remoteModels?.includes(id) || entry.unverifiedModels?.includes(id))) {
          throw new Error("自定义接口或模型未确认，请刷新或手动切换")
        }
        owner = entry.revision
        // Keep only a fingerprint. An older custom task without a recorded
        // destination needs explicit confirmation before it can be rebound.
        endpoint = hash([providerID, entry.protocol ?? "compatible", entry.baseURL])
      }
      return { modelKey: providerID + ":" + id, variant: normalized(model.variant), owner, endpoint }
    }
    function sameOwner(task: ModelBinding, binding: ModelBinding) {
      if (task.modelKey.startsWith("custom-openai-") && !task.endpoint) return false
      return task.owner === binding.owner && (task.endpoint ?? null) === (binding.endpoint ?? null)
    }
    function sameBinding(a: ModelBinding, b: ModelBinding) {
      return a.modelKey === b.modelKey && a.variant === b.variant && sameOwner(a, b)
    }
    function stillSelected(session: SessionInfo, binding: ModelBinding) {
      const model = session.model
      return model && model.providerID + ":" + model.id === binding.modelKey && normalized(model.variant) === binding.variant
    }
    // A crash can leave time.busy ahead of time.idle indefinitely. The runtime's
    // wait API observes the actual executor (packages/plugin/src/promise/session.ts).
    // Resolve outside serial(), then re-read the journal AND the exact turn. The
    // wait result alone never settles a message or authorizes replay.
    type Watch = { stamp: number; state: "watching" | "settled" }
    const watches = new Map<string, Watch>()
    function busy(session: SessionInfo) {
      const id = session.id
      const stamp = session.time.busy ?? 0
      if (stamp <= (session.time.idle ?? 0)) {
        watches.delete(id)
        return false
      }
      const previous = watches.get(id)
      if (previous?.stamp === stamp) return previous.state === "watching"
      if (watches.size > 256) {
        for (const [key, value] of watches) {
          if (value.state === "settled" || !bySession.has(key)) watches.delete(key)
          if (watches.size <= 192) break
        }
      }
      const watch: Watch = { stamp, state: "watching" }
      watches.set(id, watch)
      void ctx.session.wait({ sessionID: id }, { signal: controller.signal }).then(() => {
        if (controller.signal.aborted || watches.get(id) !== watch) return
        watch.state = "settled"
        schedule(id, "recovery")
      }).catch(() => {
        if (watches.get(id) !== watch) return
        watches.delete(id)
        if (!controller.signal.aborted) background(async () => {
          const ref = bySession.get(id)
          if (!ref) return
          const state = requireState(ref)
          const now = await getWorker(ref, state)
          if (now.time.busy === stamp && !manual(state.phase) && current(state.phase)) {
            pause(ref, state, "unknown", "无法核对本轮执行状态，待发任务已保留。")
          }
        })
      })
      return true
    }
    const manual = (phase: WorkerPhase) => phase.type === "stopping" ||
      (phase.type === "paused" && phase.reason !== "unknown")
    const pause = (ref: WorkerRef, state: WorkerRuntime, reason: Pause, note: string) => {
      if (state.phase.type === "paused" && state.phase.reason === reason && state.phase.note === note) return
      state.phase = step(state.phase, { type: "pause", reason, note })
      publishWorker(ref, state)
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
      owners.set(team.id, service)
      try { saveTeams() } catch (error) { teams.pop(); throw error }
      return team
    }

    const report = (ref: WorkerRef, text: string) => {
      const { team, worker } = ref
      const id = shortId("r_")
      reports.set(id, { id, teamId: team.id, workerId: worker.id, text, createdAt: Date.now() })
      if (reports.size > 200) {
        const oldest = reports.keys().next().value
        if (oldest !== undefined) reports.delete(oldest)
      }
      worker.lastSummary = summarize(text)
      worker.lastReportId = id
      const body = text.length > 1500 ? worker.lastSummary + "\n完整报告请调用 team_read_report，reportId: " + id : text
      const heading = "[From Worker " + worker.role + " (" + worker.label + ", worker_id: " + worker.id + ", session_id: " + worker.sessionId + ")]"
      return () => {
        void ctx.session.synthetic({
          sessionID: team.leadSessionId, text: heading + "\n" + body,
          description: "WeiLai Worker 回报", delivery: "queue", resume: true,
        }).catch(() => { /* The Lead may have been removed. The report remains readable. */ })
      }
    }

    // Both bundled providers load their model catalogs asynchronously. Only
    // pre-existing, unclaimed tasks may wait for this process's cold start.
    // No wait holds the serial queue, a SQLite lock or a copy of the prompt.
    const boot = Date.now()
    const discoveryBackoff = [250, 750, 2000, 4000, 7000]
    type Discovery = { task: string; attempt: number } &
      ({ type: "waiting"; timer: ReturnType<typeof setTimeout> } | { type: "retry" })
    const discovering = new Map<string, Discovery>()
    function stopDiscovery(id: string) {
      const item = discovering.get(id)
      if (item?.type === "waiting") clearTimeout(item.timer)
      discovering.delete(id)
    }
    function waitForCatalog(id: string, task: Task, attempt: number) {
      const remaining = boot + 15_000 - Date.now()
      const delay = discoveryBackoff[attempt]
      if (task.created > boot || remaining <= 0 || !delay ||
          !/^(weilai-chat:|weilai-chat-group-|custom-openai-)/.test(task.modelKey)) return false
      const timer = setTimeout(() => {
        if (controller.signal.aborted || discovering.get(id) !== pending) return
        discovering.set(id, { type: "retry", task: pending.task, attempt: pending.attempt })
        schedule(id, "catalog")
      }, Math.min(remaining, delay))
      const pending: Discovery = { type: "waiting", task: task.id, attempt: attempt + 1, timer }
      discovering.set(id, pending)
      return true
    }

    type Check = { mode: "event" | "recovery" | "catalog" }
    const scheduled = new Map<string, Check>()
    const backoff = [150, 550, 1700]
    function schedule(id: string, mode: Check["mode"] = "event", attempt = 0) {
      if (controller.signal.aborted) return
      const pending = scheduled.get(id)
      if (pending) {
        if (mode === "recovery" || pending.mode === "catalog") pending.mode = mode
        return
      }
      const check: Check = { mode }
      scheduled.set(id, check)
      void serial(async () => {
        scheduled.delete(id)
        if (controller.signal.aborted) return
        const ref = bySession.get(id)
        if (!ref) { stopDiscovery(id); return }
        const state = requireState(ref)
        if (state.phase.type !== "idle" || discovering.get(id)?.task !== state.queue[0]?.id) stopDiscovery(id)
        // A peer may already have claimed, paused or cleared this exact task.
        if (check.mode === "catalog" && discovering.get(id)?.type !== "retry") return
        if (current(state.phase) || state.phase.type === "external" || state.phase.type === "stopping") {
          await reconcile(ref, state, check.mode === "recovery")
        } else if (state.phase.type === "idle" && state.queue.length) {
          await dispatch(ref, state)
        }
      }).catch((error) => {
        if (scheduled.get(id) === check) scheduled.delete(id)
        if (controller.signal.aborted) return
        // Always reload the journal before retrying. An existing claim goes to
        // reconciliation, never back to prompt(), even on an ambiguous commit.
        if (attempt < backoff.length) {
          setTimeout(() => schedule(id, "recovery", attempt + 1), backoff[attempt])
        } else {
          stopDiscovery(id)
          console.warn("WeiLai team:", errorText(error))
        }
      })
    }

    function settle(ref: WorkerRef, state: WorkerRuntime, id: string, outcome: Outcome, note: string,
      evidence: { priorOutcome?: Outcome; modelFailure?: boolean; interruptedAfter?: boolean } = {}) {
      const run = current(state.phase)
      if (!run || run.task.id !== id) return
      const { priorOutcome, modelFailure = false, interruptedAfter } = evidence
      if (run.prior && outcome !== "cancelled") record(state, run.prior.task, priorOutcome ?? outcome)
      record(state, run.task, outcome)
      state.phase = step(state.phase, { type: "settle", id, outcome, note, modelFailure })
      if (priorOutcome === "interrupted") state.phase = stopped()
      if (interruptedAfter && state.phase.type === "idle") {
        state.phase = stopped("本轮完成后，会话中的另一项任务已中断。后续任务等待手动继续。")
      }
      const send = report(ref, note)
      // A competing window may also have seen the terminal event. Only the
      // transaction winner reports the result and schedules the following item.
      publishWorker(ref, state)
      send()
      if (state.phase.type === "idle" && state.queue.length) schedule(ref.worker.sessionId)
    }

    // Session.Info.outcome belongs to time.idle, not a later live execution
    // (packages/schema/src/session.ts). This evidence only gates the next
    // claim. It never establishes the outcome of an earlier Worker task.
    function lastInterruption(session: SessionInfo): Interruption | undefined {
      const { busy, idle } = session.time
      if (session.outcome === "interrupted" && idle !== undefined && idle >= (busy ?? 0)) return { busy, idle }
    }

    async function availableSession(ref: WorkerRef, state: WorkerRuntime) {
      const session = await getWorker(ref, state).catch(() => undefined)
      if (!session) return pause(ref, state, "unknown", "无法核对 Worker 所属会话，待发内容已保留。")
      if (session.time.archived) return markArchived(ref, state)
      if (!busy(session)) {
        const stop = lastInterruption(session)
        const acknowledged = state.phase.type === "idle" ? state.phase.acknowledged : undefined
        if (stop && (acknowledged?.idle !== stop.idle || acknowledged?.busy !== stop.busy) &&
            state.queue.some((task) => task.created <= stop.idle)) {
          return pause(ref, state, "manual", "会话已中断，后续任务等待手动继续。")
        }
        return session
      }
      state.phase = step(state.phase, { type: "external" })
      publishWorker(ref, state)
    }

    async function dispatch(ref: WorkerRef, state: WorkerRuntime) {
      if (state.phase.type !== "idle" || !state.queue.length) return
      const task = state.queue[0]
      const id = ref.worker.sessionId
      const discovery = discovering.get(id)
      if (discovery?.type === "waiting") return
      discovering.delete(id)
      const session = await availableSession(ref, state)
      if (!session) return
      let binding: ModelBinding
      try {
        binding = await bindingFor(session.location, session.model)
      } catch (error) {
        const loading = error instanceof CatalogPending || /rpc is unavailable/i.test(errorText(error))
        if (loading && stillSelected(session, task) && waitForCatalog(id, task, discovery?.attempt ?? 0)) return
        return pause(ref, state, "model", errorText(error))
      }
      if (!sameBinding(task, binding)) return pause(ref, state, "model", "模型、接口配置或授权已改变，请核对后手动继续")
      // Session.prompt has no model argument. Re-read the session after the
      // catalog and credential RPCs, before removing anything from the queue.
      const latest = await availableSession(ref, state)
      if (!latest || controller.signal.aborted) return
      if (latest.time.idle !== session.time.idle && latest.outcome === "interrupted") {
        return pause(ref, state, "manual", "会话已中断，后续任务等待手动继续。")
      }
      if (!stillSelected(latest, task)) return pause(ref, state, "model", "会话模型已改变，请核对后手动继续。")
      state.queue.shift()
      state.phase = step(state.phase, { type: "claim", run: { task, started: Date.now(), receipt: "claimed" } })
      publishWorker(ref, state)
      await deliver(ref, state, task, "queue")
    }

    async function deliver(ref: WorkerRef, state: WorkerRuntime, task: Task, delivery: "queue" | "steer") {
      // The claim is the crash boundary. Any missing or unexpected response
      // after this point requires evidence; it is never retried as a new prompt.
      let accepted
      try {
        accepted = await ctx.session.prompt({ id: task.id, sessionID: ref.worker.sessionId, text: task.text, delivery, resume: true })
      } catch {
        return pause(ref, state, "unknown", "派发未取得回执，请核对本轮消息。不会自动重发。")
      }
      if (accepted.id !== task.id) return pause(ref, state, "unknown", "回执 ID 与任务不一致，等待核对。")
      state.phase = step(state.phase, { type: "receipt", id: task.id, receipt: "accepted" })
      publishWorker(ref, state)
    }

    // Match the exact delivered user and stop at the next user. An interrupt,
    // timestamp or session-wide outcome on its own cannot identify a turn.
    async function reconcile(ref: WorkerRef, state: WorkerRuntime, recovering: boolean) {
      const phase = state.phase
      const run = current(phase)
      const session = await getWorker(ref, state).catch(() => undefined)
      if (!session) {
        if (phase.type === "stopping") return pause(ref, state, "stopFailed", "无法核对停止结果，后续任务保持暂停。")
        if (manual(phase)) return
        return pause(ref, state, "unknown", "无法读取所属会话，请恢复原服务后重新核对。")
      }
      if (session.time.archived) return markArchived(ref, state)
      if (!run) {
        if (phase.type === "external" && !busy(session)) {
          const last = (await ctx.session.context({ sessionID: session.id }).catch(() => [])).at(-1)
          // packages/schema/src/session.ts: idle belongs to the previous run
          // until the next terminal transition. wait() can also return after a
          // crash without a new idle marker (session-message.ts).
          const started = session.time.busy ?? 0
          if (state.queue.length && (last?.type !== "idle" || last.time.created < started ||
              (session.time.idle ?? 0) < started)) {
            return pause(ref, state, "unknown", "无法核对外部执行结果，请检查会话。")
          }
          if (last?.type === "idle" && last.outcome === "interrupted") {
            return pause(ref, state, "manual", "会话已中断，后续任务等待手动继续。")
          }
          state.phase = step(phase, { type: "free" })
          publishWorker(ref, state)
          if (state.queue.length) schedule(ref.worker.sessionId)
        } else if (phase.type === "stopping") {
          pause(ref, state, busy(session) ? "stopFailed" : "manual",
            busy(session) ? "会话仍在运行，请重新中断。" : "已暂停，后续任务等待手动继续。")
        }
        return
      }
      const id = run.task.id
      const history = await ctx.session.context({ sessionID: session.id }).catch(() => [])
      const index = history.findIndex((message) => message.type === "user" && message.id === id)
      let text = ""
      if (index >= 0) {
        let previous: Outcome | undefined
        if (run.prior) {
          const before = history.findIndex((message) => message.type === "user" && message.id === run.prior?.task.id)
          const between = history.slice(before + 1, index)
          if (before < 0 || before >= index || between.some((m) => m.type === "user")) {
            if (!manual(phase) || phase.type === "stopping") {
              pause(ref, state, manual(phase) ? "stopFailed" : "unknown", "无法核对纠偏前的原任务，请检查两条消息的执行记录。")
            }
            return
          }
          previous = between.find((message) => message.type === "idle")?.outcome
        }
        for (let cursor = index + 1; cursor < history.length; cursor++) {
          const message = history[cursor]
          if (message.type === "user") break
          if (message.type === "assistant") {
            const part = message.content.flatMap((p) => p.type === "text" ? [p.text] : []).join("\n").trim()
            if (part) text = part
          }
          if (message.type === "idle") {
            const modelFailure = message.outcome === "failed" && /model|provider|credential|unauthorized|forbidden|api.?key|access.denied|generation thread|模型|接口|权限|鉴权|余额|额度|401|403/i.test(
              JSON.stringify("error" in message ? message.error : ""),
            )
            const note = modelFailure ? "模型或服务授权异常，请核对模型后手动继续。"
              : message.outcome === "failed" ? "Worker 本轮执行失败，请检查对应会话。"
              : message.outcome === "interrupted" ? "Worker 本轮执行已中断，后续任务已暂停。"
              : text || "Worker 已完成本轮执行，未取得可汇报的正文。"
            // Only this first idle belongs to the claimed task. A later
            // ordinary prompt may have been interrupted while we were offline.
            // Commit the real report and the pause in the same transaction.
            const interruptedAfter = history.slice(cursor + 1).some((m) => m.type === "idle" && m.outcome === "interrupted")
            return settle(ref, state, id, message.outcome, note, { priorOutcome: previous, modelFailure, interruptedAfter })
          }
        }
        if (busy(session) && !history.slice(index + 1).some((m) => m.type === "user")) {
          if (phase.type === "stopping" && Date.now() - (phase.requested ?? 0) > 5000) {
            return pause(ref, state, "stopFailed", "已请求中断，但会话仍在执行。请重新核对或中断。")
          }
          const next = step(step(phase, { type: "running", id }), { type: "receipt", id, receipt: "delivered" })
          if (next !== phase) { state.phase = next; publishWorker(ref, state) }
          return
        }
      }
      if (!recovering && phase.type === "active" && (busy(session) || run.receipt !== "delivered")) return
      const note = index < 0 ? "没有找到本轮消息，请核对待投递项及历史记录。" : "已找到本轮消息，尚未确认对应的结束记录。"
      if (phase.type === "stopping") pause(ref, state, "stopFailed", "停止结果待核对。" + note)
      else if (!manual(phase)) pause(ref, state, "unknown", note)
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
        const configured = explicit ? undefined : roleModel(dir, label, role)
        const bound = explicit ?? configured ?? lead.model
        const model = bound && variant ? { ...bound, variant } : bound
        const binding = await bindingFor(lead.location, model)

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
          modelKey: selected ? selected.providerID + ":" + selected.id : "", variant: normalized(selected?.variant),
          status: "idle", worktree, queuedCount: 0, lastSummary: fallback, lastReportId: null, updatedAt: Date.now(),
        }
        const state: WorkerRuntime = {
          phase: { type: "idle" }, queue: [], decisions: [], sequence: 0, scope: scopeOf(worker, session),
        }
        const task = input.initialTask?.trim()
        if (task) state.queue.push(taskOf(state, task, binding))
        const ref = { team, worker }
        team.workers.push(worker)
        owners.set(team.id, service)
        runtime.set(id, state)
        bySession.set(sessionId, ref)
        publishWorker(ref, state)
        if (task) schedule(worker.sessionId)
        return { ok: true, team, worker }
      } catch (error) {
        if (sessionId) {
          await ctx.session.update({ sessionID: sessionId, archived: true }).catch(() => undefined)
        }
        if (worktree && lead && !sessionId) {
          await ctx.worktree.remove({ projectID: lead.projectID, directory: worktree, force: false }).catch(() => undefined)
        }
        return workerFailure(error)
      }
    }

    // Called only after the claim or replacement and stop intent committed.
    // A later write conflict cannot undo admission. Do not expose a locally
    // mutated, uncommitted worker or tell the sender to submit a new task.
    function pendingReply(ref: WorkerRef, task: Task | undefined, notice: string,
      interruptStatus?: "failed" | "unconfirmed"): WorkerReply {
      schedule(ref.worker.sessionId, "recovery")
      return {
        team: null, worker: null,
        ...(interruptStatus ? { interruptStatus } : {}),
        ...(task ? { ok: true, acceptedTaskId: task.id, notice } : { ok: false, error: notice }),
      }
    }

    const sendToWorker = async (input: SendInput, scope?: TeamView | null): Promise<WorkerReply> => {
      let ref: WorkerRef | undefined
      try {
        ref = workerRef(input.workerId, scope)
        const state = requireState(ref)
        const message = input.message.trim()
        if (!message) throw new Error("请输入 Worker 消息")
        if (state.queue.length >= 64) throw new Error("Worker 的 64 条待发任务已满，本次未加入")
        const session = await getWorker(ref, state)
        if (session.time.archived) throw new Error("Worker 已归档")
        const binding = await bindingFor(session.location, session.model)
        const steer = input.delivery === "steer" && state.phase.type === "active" &&
          !state.phase.run.prior && state.phase.run.receipt === "delivered" && sameBinding(state.phase.run.task, binding)
        const latest = steer ? await getWorker(ref, state) : undefined
        if (latest?.time.archived) throw new Error("Worker 已归档")
        state.scope ??= scopeOf(ref.worker, session)
        owners.set(ref.team.id, service)
        const task = taskOf(state, message, binding)
        if (latest && latest.time.busy === session.time.busy && stillSelected(latest, binding) && busy(latest)) {
          state.phase = step(state.phase, { type: "guide", next: { task, started: Date.now(), receipt: "claimed" } })
          publishWorker(ref, state)
          try {
            await deliver(ref, state, task, "steer")
          } catch {
            return pendingReply(ref, task, "协作队列已接纳纠偏指令，正在核对投递记录。请勿重复发送。")
          }
          if (state.phase.type === "paused") {
            return pendingReply(ref, task, "纠偏指令已登记，尚未确认投递回执。请核对本轮消息，勿重复发送。")
          }
          return { ok: true, ...ref, acceptedTaskId: task.id }
        }
        if (input.delivery === "steer") state.queue.unshift(task)
        else state.queue.push(task)
        publishWorker(ref, state)
        if (state.phase.type === "idle") schedule(ref.worker.sessionId)
        const note = input.delivery === "steer" && state.phase.type !== "idle" ? "指令已放到队首，当前轮次结束且队列继续后派发" : ""
        return { ok: true, ...ref, acceptedTaskId: task.id, ...(note ? { notice: note } : {}) }
      } catch (error) {
        return workerFailure(error)
      }
    }

    const interruptWorker = async (input: InterruptInput, scope?: TeamView | null): Promise<WorkerReply> => {
      let ref: WorkerRef | undefined
      try {
        ref = workerRef(input.workerId, scope)
        const state = requireState(ref)
        if (state.phase.type === "stopping") throw new Error("已请求中断，请等待停止结果")
        if (state.phase.type === "paused" && state.phase.reason === "legacy") {
          throw new Error("请先核对旧版任务记录，队列仍保持暂停")
        }
        const session = await getWorker(ref, state)
        const message = input.message?.trim()
        if (message && state.queue.length >= 64) throw new Error("待发任务已满，请单独中断，未加入替换指令")
        const replacement = message ? taskOf(state, message, await bindingFor(session.location, session.model)) : undefined
        if (replacement) state.queue.unshift(replacement)
        const active = current(state.phase)?.task.id
        state.scope ??= scopeOf(ref.worker, session)
        owners.set(ref.team.id, service)
        delete state.approval
        state.phase = step(state.phase, { type: "stop", requested: Date.now() })
        publishWorker(ref, state)
        const retry = replacement ? "替换指令已排队。请核对会话，如需重试请只执行中断，不要再次提交替换指令。" :
          "请核对会话，如仍在运行请只重试中断。"
        let result
        try {
          result = await ctx.session.interrupt({ sessionID: ref.worker.sessionId, resume: false })
        } catch {
          const notice = "中断请求失败，当前任务可能仍在运行。" + retry
          try { pause(ref, state, "stopFailed", notice) }
          catch { /* Recovery reloads the durable stop intent on a competing write. */ }
          return pendingReply(ref, replacement, notice, "failed")
        }
        try {
          await reconcile(ref, state, true)
        } catch {
          return pendingReply(ref, replacement, "中断结果待核对。" + retry, "unconfirmed")
        }
        const confirmed = active ? state.decisions.some((d) => d.id === active && d.outcome === "interrupted")
          : result?.interrupted === true && ref.worker.queueState === "manual"
        const reply = { ok: true, ...ref, ...(replacement ? { acceptedTaskId: replacement.id } : {}) }
        if (confirmed) return { ...reply, interruptStatus: "interrupted",
          notice: replacement ? "当前任务已中断，替换指令已排队，等待手动继续。" : "当前任务已中断，后续队列等待手动继续。" }
        if (ref.worker.queueState === "manual") {
          return { ...reply, interruptStatus: "notInterrupted", notice: "未记录本次中断，后续队列已暂停。" +
            (replacement ? "替换指令已排队，请勿重复发送。" : "") }
        }
        schedule(ref.worker.sessionId, "recovery")
        return { ...reply, interruptStatus: "unconfirmed", notice: "中断结果待核对。" + retry }
      } catch (error) { return workerFailure(error) }
    }

    const controlWorker = async (input: Control, scope?: TeamView | null): Promise<WorkerReply> => {
      try {
        const ref = workerRef(input.workerId, scope)
        const state = requireState(ref)
        if (input.token !== ref.worker.queueToken) throw new Error("队列已改变，请刷新后重新确认")
        if (input.action === "stop") return interruptWorker({ workerId: input.workerId }, scope)
        const run = current(state.phase)
        if (input.action === "clear") {
          for (const task of state.queue) record(state, task, "cleared")
          state.queue.length = 0
          delete state.approval
          publishWorker(ref, state)
          return { ok: true, ...ref }
        }
        const session = await getWorker(ref, state)
        if (session.time.archived) throw new Error("Worker 已归档")
        if (input.action === "recheck") {
          await reconcile(ref, state, true)
          return { ok: true, ...ref }
        }
        if (busy(session)) throw new Error("会话仍在执行，暂不能继续或确认处理")
        if (state.phase.type !== "paused") throw new Error("队列尚未暂停，请刷新后重试")
        const review = ["unknown", "legacy", "stopFailed"].includes(state.phase.reason)
        if (input.action === "reviewed" || input.action === "cancelled") {
          if (!review || (input.action === "cancelled" && !run)) throw new Error("没有待核对的任务")
          if (run) {
            const note = input.action === "cancelled" ? "已撤回待投递任务，后续任务保持暂停。" : "用户已核对当前任务，跳过重放。"
            settle(ref, state, run.task.id, input.action, note)
          } else {
            state.missing = 0
            state.phase = stopped("已核对，等待手动继续。")
            publishWorker(ref, state)
          }
          return { ok: true, ...ref }
        }
        if (input.action !== "resume" || run || state.missing || review) {
          throw new Error("请先核对上一轮执行结果，待发队列尚未启动")
        }
        const actual = session.model
        if (actual && (actual.providerID + ":" + actual.id !== ref.worker.modelKey ||
            normalized(actual.variant) !== normalized(ref.worker.variant))) {
          ref.worker.modelKey = actual.providerID + ":" + actual.id
          ref.worker.variant = normalized(actual.variant)
          delete state.approval
          publishWorker(ref, state)
          throw new Error("模型已变更，请核对新的模型并重新确认")
        }
        // Selecting the current model must retain its actual reasoning variant.
        const target = actual && input.modelKey === ref.worker.modelKey ? undefined : input.modelKey
        const replacement = target ? modelRef(target) : undefined
        if (target && !replacement) throw new Error("模型标识无效，请重新选择")
        const binding = await bindingFor(session.location, replacement ?? actual)
        const approval = hash([session.id, binding, state.queue.map((task) => task.id)])
        if (replacement) {
          // Persist the manual intent before switching. If the switch succeeds
          // but its reply is lost, the queue stays paused for reconciliation.
          state.change = shortId("m_")
          delete state.approval
          state.phase = step(state.phase, { type: "pause", reason: "model", note: "正在核对新模型，队列保持暂停。" })
          publishWorker(ref, state)
          await ctx.session.switchModel({ sessionID: session.id, model: replacement })
          const changed = await getWorker(ref, state)
          if (busy(changed) || !sameBinding(binding, await bindingFor(changed.location, changed.model))) {
            throw new Error("未确认模型切换结果，请刷新后重试")
          }
          ref.worker.modelKey = binding.modelKey
          ref.worker.variant = binding.variant
        } else if (state.queue.some((task) => !sameOwner(task, binding)) && state.approval !== approval) {
          state.approval = approval
          state.phase = step(state.phase, { type: "pause", reason: "model", note: "授权或接口已改变，请核对当前账号和模型后确认继续。" })
          publishWorker(ref, state)
          throw new Error("授权已改变，请核对后重新确认")
        }
        delete state.approval
        delete state.change
        for (const task of state.queue) Object.assign(task, binding)
        state.phase = step(state.phase, { type: "resume", acknowledged: lastInterruption(session) })
        publishWorker(ref, state)
        if (state.queue.length) schedule(ref.worker.sessionId)
        return { ok: true, ...ref }
      } catch (error) { return workerFailure(error) }
    }

    function markArchived(ref: WorkerRef, state: WorkerRuntime) {
      state.phase = step(state.phase, { type: "archive" })
      bySession.delete(ref.worker.sessionId)
      watches.delete(ref.worker.sessionId)
      publishWorker(ref, state)
    }

    const archive = async (ref: WorkerRef) => {
      const state = runtime.get(ref.worker.id)
      if (!state || state.phase.type === "archived") return
      const session = await getWorker(ref, state)
      if (!session.time.archived) {
        state.phase = step(state.phase, { type: "stop", requested: Date.now() })
        publishWorker(ref, state)
        const sessionID = ref.worker.sessionId
        await ctx.session.interrupt({ sessionID, resume: false })
        await ctx.session.update({ sessionID, archived: true })
      }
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

    // Terminal notifications can arrive late, more than once, or after a
    // different worker ran. They only request a fresh, ID-bound reconciliation.
    const subscribe = async () => {
      for await (const event of ctx.event.subscribe({
        types: ["session.inbox.delivered", "session.inbox.cancelled", "session.execution.started",
          "session.execution.succeeded", "session.execution.failed", "session.execution.interrupted",
          "session.model.selected", "session.archived", "session.deleted"],
        signal: controller.signal,
      })) {
        const id = event.data.sessionID
        if (!bySession.has(id) || recentEvents.has(event.id)) continue
        background(async () => {
          const ref = bySession.get(id)
          if (!ref || recentEvents.has(event.id)) return
          const state = requireState(ref)
          recentEvents.add(event.id)
          if (recentEvents.size > 1024) {
            const oldest = recentEvents.values().next().value
            if (oldest !== undefined) recentEvents.delete(oldest)
          }
          if (event.type === "session.archived" || event.type === "session.deleted") {
            markArchived(ref, state)
          } else if (event.type === "session.model.selected") {
            const session = await getWorker(ref, state)
            if (!session.model) return
            const key = session.model.providerID + ":" + session.model.id
            const variant = normalized(session.model.variant)
            if (ref.worker.modelKey === key && ref.worker.variant === variant) return
            ref.worker.modelKey = key
            ref.worker.variant = variant
            delete state.approval
            publishWorker(ref, state)
          } else if (event.type === "session.inbox.delivered") {
            const next = step(state.phase, { type: "receipt", id: event.data.inboxID, receipt: "delivered" })
            if (next !== state.phase) {
              state.phase = next
              publishWorker(ref, state)
            }
          } else if (event.type === "session.inbox.cancelled") {
            settle(ref, state, event.data.inboxID, "cancelled", "任务已从收件箱撤回，后续任务已暂停。")
          } else if (event.type === "session.execution.started") {
            if (state.phase.type === "idle") {
              // A late start must not resurrect a turn that already finished.
              if (!busy(await getWorker(ref, state))) return
              state.phase = step(state.phase, { type: "external" })
              publishWorker(ref, state)
            } else if (state.phase.type === "paused" && state.phase.reason === "unknown" && current(state.phase)) {
              schedule(id)
            }
          } else {
            // This notification may belong to the previous run. In particular
            // it cannot make a newly accepted, not-yet-delivered prompt unknown.
            schedule(id)
          }
        })
      }
    }

    const recover = () => {
      for (const [id, ref] of bySession) {
        const state = runtime.get(ref.worker.id)
        if (!state || (state.phase.type === "paused" && !current(state.phase))) continue
        if (state.phase.type !== "idle" || state.queue.length) schedule(id, "recovery")
      }
    }
    await ctx.rpc.register(teamRPC, {
      listTeams: async (raw) => serial(async () => {
        recover()
        const { includeEnded } = raw as { includeEnded?: boolean }
        return { teams: await Promise.all(sortedTeams(includeEnded ?? false).map((team) => refreshTitle(team, true))) }
      }),
      getTeamState: async (raw) => serial(async () => {
        const { sessionId } = raw as { sessionId: string }
        const team = matchingTeam(sessionId)
        return { team: team ? await refreshTitle(team) : null }
      }),
      startTeam: async (raw) => serial(() => startTeam((raw as { leadSessionId: string }).leadSessionId)),
      createWorker: async (raw) => {
        const input = raw as NewWorker & { leadSessionId: string }
        return serial(() => createWorker(input.leadSessionId, input))
      },
      sendToWorker: async (raw) => serial(() => sendToWorker(raw as SendInput)),
      interruptWorker: async (raw) => serial(() => interruptWorker(raw as InterruptInput)),
      controlWorker: async (raw) => serial(() => controlWorker(raw as Control)),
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
      endTeam: async (raw) => serial(() => endTeam(teams.find((team) => owns(team) && team.id === (raw as { teamId: string }).teamId))),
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
        name: "team_send_to_worker", description: "按 ID 或名称追加任务。steer 在当前轮次纠偏，无法安全插入时排到队首。queue 追加到队尾",
        input: sendToolInput,
        execute: async (input, context) =>
          toolOutput(await serial(() => sendToWorker(input, activeTeam(context.sessionID) ?? null))),
      })
      editor.add({
        name: "team_interrupt_worker", description: "请求中断并保留队列。可选 message 排到队首。ok 表示已受理，是否中断看 interruptStatus。重试中断时不再传 message",
        input: interruptToolInput,
        execute: async (input, context) =>
          toolOutput(await serial(() => interruptWorker(input, activeTeam(context.sessionID) ?? null))),
      })
      editor.add({
        name: "team_list_workers", description: "查看当前团队的 Worker 会话、模型、队列和回报摘要", input: Schema.Struct({}),
        execute: async (_, context) => serial(() => {
          const team = activeTeam(context.sessionID) ?? matchingTeam(context.sessionID)
          return toolOutput({ team, workers: team?.workers ?? [] })
        }),
      })
      editor.add({
        name: "team_read_report", description: "按报告 ID 读取当前团队的一份完整历史回报",
        input: Schema.Struct({ reportId: Schema.String }),
        execute: async ({ reportId }, context) => serial(() => {
          const entry = reports.get(reportId)
          const team = teams.find((team) => owns(team) && team.id === entry?.teamId && team.leadSessionId === context.sessionID)
          return toolOutput(team && entry ? { ok: true, report: entry } : { ok: false, error: "找不到该团队报告" })
        }),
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
        "4. **事件驱动监督与纠偏**：收到 `[From Worker ...]` 后核对结果，长报告用 `team_read_report` 读全文；发现偏离或新要求时用 `team_send_to_worker(delivery: \"steer\")` 纠偏或 `team_interrupt_worker` 中断并暂停，保留后续任务，等待用户继续。",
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
          const existing = await serial(() => matchingTeam(sessionID))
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
    background(recover)
    return () => {
      controller.abort()
      for (const id of discovering.keys()) stopDiscovery(id)
    }
  },
})
