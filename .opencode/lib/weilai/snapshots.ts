// Local per-tool undo journal. No model-facing tools, shell commands, Git operations or network I/O.
import { createCipheriv, createDecipheriv, createHash, createHmac, randomBytes } from "node:crypto"
import {
  closeSync, constants, fchmodSync, fstatSync, fsyncSync, linkSync, lstatSync, mkdirSync,
  openSync, readSync, realpathSync, renameSync, rmdirSync, unlinkSync, writeFileSync,
} from "node:fs"
import { homedir } from "node:os"
import { dirname, isAbsolute, join, relative, resolve, sep } from "node:path"
import { deflateRawSync, inflateRawSync } from "node:zlib"
import { Rpc, type Plugin } from "@opencode/plugin"

const MiB = 1024 * 1024
const maxFile = MiB / 2
const maxGroup = 2 * MiB
const maxFiles = 16
const maxAge = 30 * 24 * 3600 * 1000
const pendingAge = 15 * 60 * 1000
const string = { type: "string" } as const
const boolean = { type: "boolean" } as const
function object<const P, const K extends readonly (keyof P & string)[]>(properties: P, required: K) {
  return { type: "object", properties, required, additionalProperties: false } as const
}
const entry = object({ id: string, title: string, date: string, label: string }, ["id", "title", "date", "label"])
const file = object({ path: string, action: string, conflict: boolean, lines: { type: "array", items: string } },
  ["path", "action", "conflict", "lines"])
const result = object({
  ok: boolean, message: string, token: string, quick: boolean, entries: { type: "array", items: entry },
  files: { type: "array", items: file },
}, ["ok", "message"])
const snapshots = Rpc.define({
  id: "rune.weilai-snapshots",
  methods: {
    list: { input: object({}, []), output: result },
    preview: { input: object({ id: string }, ["id"]), output: result },
    restore: { input: object({ id: string, token: string }, ["id", "token"]), output: result },
  },
  events: {},
})

type Kind = "write" | "edit" | "patch" | "restore"
type Hook = {
  readonly sessionID: string
  readonly messageID: string
  readonly id: string
  readonly tool: string
  readonly info?: { readonly name: string }
  readonly input: unknown
}
type Image = { text: string; mode: number } | null
type Change = { path: string; before: Image; after: Image }
type Snapshot = {
  id: string
  kind: Kind
  phase: "pending" | "overlap" | "ready" | "applying"
  created: number
  payload: Uint8Array
}
type Statement = {
  run(...args: unknown[]): unknown
  get(...args: unknown[]): unknown
  all(...args: unknown[]): unknown[]
  finalize?(): void
}
type Database = { exec(sql: string): void; prepare(sql: string): Statement; close(): void }
type Driver = new (path: string) => Database
type Store = { db: Database; root: string; cwd: string; alias: string; scope: string; key: Buffer }
class Refused extends Error {}
function check(value: unknown, message = "文件超出保护范围或已变更，请检查后刷新。"): asserts value {
  if (!value) throw new Refused(message)
}

function hash(value: string) {
  return createHash("sha256").update(value).digest("hex")
}
function kindOf(event: Hook): Kind | undefined {
  const name = (event.info?.name || event.tool).toLowerCase()
  if (["write", "write_file", "file_write", "writefile"].includes(name)) return "write"
  if (["edit", "edit_file", "file_edit", "editfile", "multiedit"].includes(name)) return "edit"
  if (["patch", "apply_patch", "applypatch"].includes(name)) return "patch"
}

function pathsOf(store: Store, event: Hook, kind: Kind) {
  const data = event.input as Record<string, unknown> | null
  const paths = new Set<string>()
  function add(raw: unknown) {
    check(typeof raw === "string" && raw.length > 0 && raw.length <= 4096)
    check(!raw.split(sep).includes("..") && !raw.startsWith("~"))
    const full = resolve(store.alias, raw)
    const fromAlias = relative(store.alias, full)
    const path = relative(store.root, contained(fromAlias) ? resolve(store.cwd, fromAlias) : full)
    validate(path)
    paths.add(path)
    check(paths.size <= maxFiles)
  }
  if (kind === "patch") {
    const patch = typeof data === "string" ? data : data?.patchText ?? data?.patch
    check(typeof patch === "string" && patch.length <= 4 * MiB)
    let started = false
    for (const match of patch.matchAll(/^[ \t]*\*\*\* (.+?)\s*$/gm)) {
      const line = match[1]!
      if (line === "Begin Patch") { started = true; continue }
      if (!started) continue
      if (line === "End Patch") break
      check(!line.startsWith("Environment ID:"))
      const header = /^(?:Add File|Update File|Delete File|Move to): (.+)$/.exec(line)
      if (header) add(header[1]!.trim())
    }
  } else {
    add(data?.path ?? data?.filePath ?? data?.file_path)
  }
  check(paths.size)
  check(new Set([...paths].map((path) => path.normalize("NFC").toLowerCase())).size === paths.size)
  return [...paths]
}

function contained(path: string) {
  return path !== "" && !isAbsolute(path) && path !== ".." && !path.startsWith(".." + sep)
}
function validate(path: string) {
  check(contained(path) && path.length <= 4096 && !/[\u0000-\u001f\u007f:\u202a-\u202e\u2066-\u2069]/.test(path))
  if (sep === "/") check(!path.includes("\\"))
  for (const part of path.split(sep)) {
    check(part && !part.startsWith(".") && !/[. ]$/.test(part))
    check(!/^(?:node_modules|vendor|target|dist|build|__pycache__|con|prn|aux|nul|com\d|lpt\d)(?:\.|$)/i.test(part))
    check(!/(?:^|[._-])(?:env|credentials?|secrets?|tokens?|passwords?|id_(?:rsa|dsa|ed25519|ecdsa)|auth|private[-_]?key|keychain)(?:[._-]|$)/i.test(part))
    check(!/\.(?:pem|key|crt|cer|pfx|p12|kdbx?|jks|keystore|sqlite\d?|db|der)$/i.test(part))
  }
}

// Refuse sensitive text as a group. Never send unfiltered content or native errors to the client.
function sensitive(text: string) {
  return /-----BEGIN [A-Z ]*PRIVATE KEY-----|(?:bearer\s+|sk-|gh[pousr]_|github_pat_|AKIA|AIza)[a-z0-9_+./=-]{12,}|:\/\/[^\s/:]+:[^\s/@]+@|(?:api[_-]?key|access[_-]?key|password|passwd|secret|token|authorization|private[_-]?key)["']?\s*[:=]\s*["']?[^\s"',;]{6,}/i.test(text)
}
function stat(path: string) {
  return lstatSync(path, { throwIfNoEntry: false })
}
function direct(path: string) {
  const full = realpathSync(path)
  check(relative(path, full) === "")
}
function locate(store: Store, path: string, creating = false): string {
  validate(path)
  direct(store.root)
  const root = lstatSync(store.root)
  check(root.isDirectory() && hash(JSON.stringify([store.root, root.dev, root.ino])) === store.scope)
  const parts = path.split(sep)
  let current = store.root
  for (const part of parts.slice(0, -1)) {
    current = join(current, part)
    const info = stat(current)
    if (!info && !creating) break
    check(info?.isDirectory() && !info.isSymbolicLink())
    direct(current)
  }
  return join(store.root, path)
}
function readBytes(path: string, max: number, links = 1) {
  const current = stat(path)
  if (!current) return null
  check(current.isFile() && current.nlink === links && current.size <= max && !(current.mode & 0o7000))
  direct(path)
  const fd = openSync(path, constants.O_RDONLY | (constants.O_NOFOLLOW ?? 0) | (constants.O_NONBLOCK ?? 0))
  try {
    const info = fstatSync(fd)
    check(info.isFile() && current.dev === info.dev && current.ino === info.ino && current.size === info.size)
    const bytes = Buffer.alloc(info.size)
    let count = 0
    while (count < bytes.length) {
      const len = readSync(fd, bytes, count, bytes.length - count, null)
      check(len > 0)
      count += len
    }
    const last = fstatSync(fd)
    check(last.nlink === links && last.size === count && last.mtimeMs === info.mtimeMs && last.mode === info.mode)
    return { bytes, mode: info.mode & 0o777 }
  } finally {
    closeSync(fd)
  }
}
function image(path: string, links = 1): Image {
  const data = readBytes(path, maxFile, links)
  if (!data) return null
  const text = data.bytes.toString("utf8")
  check(!text.includes("\0") && Buffer.from(text).equals(data.bytes) && !sensitive(text))
  return { text, mode: data.mode }
}
function same(a: Image, b: Image) {
  return a?.text === b?.text && a?.mode === b?.mode
}
function capture(store: Store, paths: string[]) {
  let size = 0
  return paths.map((path) => {
    const value = image(locate(store, path))
    size += value ? Buffer.byteLength(value.text) : 0
    check(size <= maxGroup)
    return value
  })
}

function sql(store: Store, query: string, ...args: unknown[]) {
  const statement = store.db.prepare(query)
  try {
    if (query.startsWith("SELECT")) return statement.all(...args)
    statement.run(...args)
    return []
  } finally {
    statement.finalize?.()
  }
}

function transaction<T>(store: Store, fn: () => T): T {
  store.db.exec("BEGIN IMMEDIATE")
  try {
    const output = fn()
    store.db.exec("COMMIT")
    return output
  } catch (error) {
    store.db.exec("ROLLBACK")
    throw error
  }
}

function journal<T>(ctx: Plugin.Context, Driver: Driver, fn: (store: Store) => T) {
  const alias = ctx.location.directory
  check(!ctx.location.workspaceID && isAbsolute(alias), "仅支持本机项目。")
  const cwd = realpathSync(alias)
  // Share history across sessions in the same checkout, but never across linked worktrees.
  const project = realpathSync(ctx.location.project.directory || alias)
  const root = contained(relative(project, cwd)) ? project : cwd
  const info = lstatSync(root)
  const home = relative(root, realpathSync(homedir()))
  check(info.isDirectory() && root !== dirname(root) && home && !contained(home), "请打开具体的项目目录。")
  check(!root.split(sep).some((part) => /^(?:\.git|\.hg|\.ssh|\.aws|\.gnupg|\.opencode)$/i.test(part)))
  const scope = hash(JSON.stringify([root, info.dev, info.ino]))
  const xdg = process.env.XDG_STATE_HOME
  const base = xdg && isAbsolute(xdg) ? xdg : join(homedir(), ".local", "state")
  const dir = join(base, "opencode", "weilai-snapshots-v1")
  check(!contained(relative(root, dir)) && root !== dir)
  mkdirSync(dir, { recursive: true, mode: 0o700 })
  const owner = lstatSync(dir)
  check(owner.isDirectory() && (process.platform === "win32" || (owner.uid === process.getuid?.() && !(owner.mode & 0o077))))
  const realDir = realpathSync(dir)
  check(!contained(relative(root, realDir)) && !contained(relative(realDir, root)) && root !== realDir)
  const keyPath = join(realDir, "key")
  const dbPath = join(realDir, "history.sqlite")
  if (!stat(keyPath)) {
    check(!stat(dbPath), "本地快照密钥不可用，已保留原始数据。")
    writeFileSync(keyPath, randomBytes(32), { flag: "wx", mode: 0o600 })
  }
  const key = readBytes(keyPath, 32)
  check(key?.bytes.length === 32 && (process.platform === "win32" || !(key.mode & 0o077)))
  for (const suffix of ["", "-journal", "-wal", "-shm"]) {
    const file = stat(dbPath + suffix)
    check(!file || (file.isFile() && file.nlink === 1))
  }
  if (!stat(dbPath)) writeFileSync(dbPath, "", { flag: "wx", mode: 0o600 })
  const db = new Driver(dbPath)
  try {
    db.exec("PRAGMA busy_timeout=250; PRAGMA synchronous=FULL; PRAGMA temp_store=MEMORY")
    db.exec("CREATE TABLE IF NOT EXISTS history (seq INTEGER PRIMARY KEY AUTOINCREMENT, scope TEXT NOT NULL, " +
      "id TEXT UNIQUE NOT NULL, call TEXT, created INTEGER NOT NULL, kind TEXT NOT NULL, phase TEXT NOT NULL, " +
      "label BLOB NOT NULL, payload BLOB NOT NULL)")
    db.exec("CREATE INDEX IF NOT EXISTS by_project ON history(scope,seq)")
    return fn({ db, scope, root, cwd, alias, key: key.bytes })
  } finally {
    db.close()
    key.bytes.fill(0)
  }
}

function seal(store: Store, aad: string, value: unknown) {
  const nonce = randomBytes(12)
  const cipher = createCipheriv("aes-256-gcm", store.key, nonce)
  cipher.setAAD(Buffer.from(store.scope + aad))
  const data = cipher.update(deflateRawSync(JSON.stringify(value), { level: 1 }))
  return Buffer.concat([nonce, data, cipher.final(), cipher.getAuthTag()])
}
function unseal(store: Store, aad: string, bytes: Uint8Array) {
  check(bytes.length >= 28 && bytes.length < 8 * MiB)
  const cipher = createDecipheriv("aes-256-gcm", store.key, bytes.subarray(0, 12))
  cipher.setAAD(Buffer.from(store.scope + aad))
  cipher.setAuthTag(bytes.subarray(-16))
  const data = Buffer.concat([cipher.update(bytes.subarray(12, -16)), cipher.final()])
  return JSON.parse(inflateRawSync(data, { maxOutputLength: 26 * MiB }).toString("utf8"))
}

// Include pending and crash-recovery data in both quotas. Never evict an in-flight restore.
function prune(store: Store, keep = "") {
  sql(store, "DELETE FROM history WHERE (phase IN ('pending','overlap') AND created<?) OR (phase='ready' AND created<? AND id!=?)",
    Date.now() - pendingAge, Date.now() - maxAge, keep)
  for (const project of [true, false]) {
    const filter = project ? "WHERE scope=?" : ""
    const budget = project ? 32 * MiB : 96 * MiB
    const limit = project ? 50 : 500
    const rows = sql(store, "SELECT seq,id,phase,length(payload)+length(label) AS bytes FROM history " +
      filter + " ORDER BY (phase!='ready') DESC,(id=?) DESC,seq DESC", ...(project ? [store.scope, keep] : [keep])) as
      { seq: number; id: string; phase: string; bytes: number }[]
    let used = 0
    for (const [i, row] of rows.entries()) {
      if ((used += row.bytes) <= budget && i < limit) continue
      check(row.phase === "ready" && row.id !== keep, "未完成的快照占满存储，请先处理恢复记录。")
      sql(store, "DELETE FROM history WHERE seq=?", row.seq)
    }
  }
}

// Keep a small private index next to each encrypted caption. Browsing an
// older version should not have to inflate every later file in the project.
type Version = { path: string; before: string; after: string }
type Caption = { label: string; versions: Version[] }
function fingerprint(value: Image) {
  return value ? hash(value.mode + ":" + value.text) : "-"
}
function caption(store: Store, row: { id: string; label: Uint8Array }): Caption {
  const data = unseal(store, row.id + "label", row.label)
  // Previous records still support exact-state restoration. Don't bridge a
  // missing index when jumping across several versions.
  return typeof data === "string" ? { label: data, versions: [] } : data
}

function save(store: Store, kind: Kind, phase: Snapshot["phase"], changes: Change[], call?: string, keep?: string) {
  const id = randomBytes(24).toString("hex")
  const label = changes[0]!.path + (changes.length > 1 ? " 等 " + changes.length + " 个文件" : "")
  const payload = seal(store, id + kind, changes)
  const versions = phase === "pending" || phase === "overlap" ? [] : changes.map(item => ({
    path: item.path, before: fingerprint(item.before), after: fingerprint(item.after),
  }))
  check(payload.length <= 7 * MiB)
  sql(store, "INSERT INTO history(scope,id,call,created,kind,phase,label,payload) VALUES(?,?,?,?,?,?,?,?)",
    store.scope, id, call ?? null, Date.now(), kind, phase, seal(store, id + "label", { label, versions }), payload)
  prune(store, keep)
  check(sql(store, "SELECT id FROM history WHERE id=?", id).length)
  return id
}
function read(store: Store, row: Snapshot): Change[] {
  const changes = unseal(store, row.id + row.kind, row.payload) as Change[]
  check(changes.length && changes.length <= maxFiles)
  for (const change of changes) validate(change.path)
  return changes
}

function overlapping(store: Store, paths: string[]) {
  const busy = sql(store, "SELECT * FROM history WHERE scope=? AND phase IN ('pending','overlap') AND created>?",
    store.scope, Date.now() - pendingAge) as Snapshot[]
  const aliases = new Set(paths.map((path) => path.normalize("NFC").toLowerCase()))
  return busy.filter((row) => read(store, row).some((item) => aliases.has(item.path.normalize("NFC").toLowerCase())))
}

// Keep observations private until the same tool returns success, including when permission is denied.
function observe(store: Store, event: Hook, kind: Kind, stage: "before" | "completed" | "error") {
  const key = hash(JSON.stringify([event.sessionID, event.messageID, event.id]))
  transaction(store, () => {
    const pending = sql(store, "SELECT * FROM history WHERE scope=? AND phase IN ('pending','overlap') AND call=?", store.scope, key)[0] as Snapshot | undefined
    if (pending) sql(store, "DELETE FROM history WHERE id=?", pending.id)
    if (stage === "error") return
    if (stage === "before") {
      const paths = pathsOf(store, event, kind)
      const images = capture(store, paths)
      const changes = paths.map((path, i) => ({ path, before: images[i]!, after: null }))
      // Two overlapping edits can observe the same preimage. Neither owns the other's result.
      const conflicts = overlapping(store, paths)
      for (const row of conflicts) sql(store, "UPDATE history SET phase='overlap' WHERE id=?", row.id)
      save(store, kind, conflicts.length ? "overlap" : "pending", changes, key)
      return
    }
    if (!pending || pending.phase !== "pending" || pending.kind !== kind || pending.created < Date.now() - pendingAge) return
    try {
      const paths = pathsOf(store, event, kind)
      const changes = read(store, pending)
      check(changes.length === paths.length && changes.every((item, i) => item.path === paths[i]))
      const images = capture(store, paths)
      const changed = changes.map((item, i) => ({ ...item, after: images[i]! }))
        .filter((item) => !same(item.before, item.after))
      if (changed.length) save(store, kind, "ready", changed)
    } catch (error) {
      if (!(error instanceof Refused)) throw error
    }
  })
}

const titles = { write: "写入", edit: "编辑", patch: "补丁", restore: "撤销恢复" }
function list(store: Store) {
  transaction(store, () => prune(store))
  const rows = sql(store, "SELECT id,created,kind,phase,label FROM history WHERE scope=? AND phase IN ('ready','applying') ORDER BY seq DESC LIMIT 50", store.scope) as
    (Omit<Snapshot, "payload"> & { label: Uint8Array })[]
  const entries = rows.map((row) => ({
    id: row.id,
    date: new Date(row.created).toLocaleString("zh-CN", { hour12: false }),
    title: row.phase === "applying" ? "中断恢复" : titles[row.kind],
    label: caption(store, row).label,
  }))
  return { ok: true, message: "", entries }
}

function difference(change: Change) {
  const left = change.after?.text.split("\n") ?? []
  const right = change.before?.text.split("\n") ?? []
  let start = 0
  let end = 0
  while (start < Math.min(left.length, right.length) && left[start] === right[start]) start++
  while (end + start < Math.min(left.length, right.length) &&
    left[left.length - end - 1] === right[right.length - end - 1]) end++
  const lines: string[] = []
  if (change.before && change.after && change.before.mode !== change.after.mode) {
    lines.push("权限 " + change.after.mode.toString(8) + " → " + change.before.mode.toString(8))
  }
  const removed = left.length - end - start
  const added = right.length - end - start
  const show = (input: string[], prefix: string, offset: number) => {
    const line = input[start + offset]!
    const value = line.slice(0, 150).replaceAll("\r", "␍").replaceAll("\t", "  ")
      .replace(/[\u0000-\u0008\u000b-\u001f\u007f\u202a-\u202e\u2066-\u2069]/g, "�")
    lines.push(prefix + (start + offset + 1) + "   " + (value || "↵") + (line.length > 150 ? " …" : ""))
  }
  // Bound both LCS memory and the response. Huge spans get an explicitly labelled excerpt.
  if ((removed + 1) * (added + 1) > 65536 || removed + added > 4096) {
    lines.push("修改前后片段，可能包含未改变的行")
    for (let i = 0; i < Math.min(removed, 12); i++) show(left, "− ", i)
    for (let j = 0; j < Math.min(added, 12); j++) show(right, "+ ", j)
    lines.push("… 其余内容已折叠")
    return lines
  }
  const width = added + 1
  const table = new Uint16Array((removed + 1) * width)
  for (let i = removed - 1; i >= 0; i--) {
    for (let j = added - 1; j >= 0; j--) {
      const k = i * width + j
      table[k] = left[start + i] === right[start + j]
        ? 1 + table[k + width + 1]! : Math.max(table[k + 1]!, table[k + width]!)
    }
  }
  let minus = 0
  let plus = 0
  for (let i = 0, j = 0; i < removed || j < added;) {
    const k = i * width + j
    if (i < removed && j < added && left[start + i] === right[start + j]) { i++; j++; continue }
    if (j === added || (i < removed && table[k + width]! >= table[k + 1]!)) {
      if (++minus <= 12) show(left, "− ", i)
      i++
    } else {
      if (++plus <= 12) show(right, "+ ", j)
      j++
    }
  }
  if (minus > 12 || plus > 12) lines.push("… 共移除 " + minus + " 行，写入 " + plus + " 行")
  return lines
}

function staging(path: string, id: string, index: number) {
  check(/^[0-9a-f]{48}$/.test(id))
  return join(dirname(path), ".weilai-" + id + "-" + index)
}

// A crash between link and unlink can leave the published inode with exactly two names.
// Only the journal's own private staging entry may be removed on confirmed recovery.
function stagedLink(path: string, work: string) {
  const file = stat(path)
  if (!file || file.nlink !== 2 || !file.isFile()) return
  direct(work)
  for (const name of ["old", "next"]) {
    const candidate = join(work, name)
    const other = stat(candidate)
    if (other?.isFile() && other.nlink === 2 && file.ino && other.ino === file.ino && other.dev === file.dev)
      return candidate
  }
}

// A jump only affects the selected operation's files. Every later change to
// each of those paths must start at its predecessor's exact bytes and mode.
// A manual edit, pending restore or missing link always breaks the chain.
function descendants(store: Store, id: string, recorded: Change[]) {
  const latest = new Map(recorded.map(item => [item.path, fingerprint(item.after)]))
  const rows = sql(store, "SELECT id,phase,label FROM history WHERE scope=? AND seq>(SELECT seq FROM history WHERE id=?) " +
    "AND phase IN ('ready','applying') ORDER BY seq", store.scope, id) as
    { id: string; phase: string; label: Uint8Array }[]
  for (const row of rows) {
    const { versions } = caption(store, row)
    if (!versions.length) return new Map<string, string>()
    for (const item of versions) {
      if (!latest.has(item.path)) continue
      if (row.phase === "ready" && latest.get(item.path) === item.before) latest.set(item.path, item.after)
      else latest.delete(item.path)
    }
    if (!latest.size) break
  }
  return latest
}

// Interrupted restores can only undo the subset still matching the recorded result.
// A missing file during an exchange also needs the original in its private staging directory.
function plan(store: Store, id: string) {
  check(/^[0-9a-f]{48}$/.test(id))
  const row = sql(store, "SELECT * FROM history WHERE scope=? AND id=? AND phase IN ('ready','applying')", store.scope, id)[0] as Snapshot | undefined
  check(row, "快照已失效，请刷新列表。")
  const changes: Change[] = []
  const conflicts = new Set<string>()
  const recorded = read(store, row)
  let latest: Map<string, string> | undefined
  let combined = false
  let total = 0
  for (const [i, item] of recorded.entries()) {
    try {
      const path = locate(store, item.path, true)
      const duplicate = row.phase === "applying" && stagedLink(path, staging(path, row.id, i))
      const current = image(path, duplicate ? 2 : 1)
      if (row.phase === "applying") {
        if (same(current, item.before)) continue
        if (!current && item.before && item.after) {
          const work = staging(path, row.id, i)
          direct(work)
          check(same(image(join(work, "old")), item.before))
          changes.push({ ...item, after: null })
          continue
        }
      }
      if (row.phase === "ready" && same(current, item.before)) continue
      total += current ? Buffer.byteLength(current.text) : 0
      check(total <= maxGroup)
      if (!same(current, item.after)) {
        check(row.phase === "ready")
        latest ??= descendants(store, id, recorded)
        check(latest.get(item.path) === fingerprint(current))
        changes.push({ ...item, after: current })
        combined = true
        continue
      }
    } catch {
      conflicts.add(item.path)
    }
    changes.push(item)
  }
  return { changes, conflicts, interrupted: row.phase === "applying", recorded, combined }
}

function tokenFor(store: Store, id: string, changes: Change[], expires: number) {
  const last = sql(store, "SELECT max(seq) AS seq FROM history WHERE scope=?", store.scope)[0]
  const signature = createHmac("sha256", store.key).update(JSON.stringify([store.scope, id, expires, last, changes])).digest("hex")
  return expires + "." + signature
}
function preview(store: Store, id: string) {
  const { changes, conflicts, interrupted, combined } = plan(store, id)
  const files = changes.map((item) => ({
    path: item.path,
    action: item.before === null ? "删除" : item.after === null ? "重建" : "还原",
    conflict: conflicts.has(item.path),
    lines: difference(item),
  }))
  const token = conflicts.size || (!changes.length && !interrupted) ? "" : tokenFor(store, id, changes, Date.now() + 5 * 60000)
  const message = conflicts.size ? "文件已更改或路径不安全，无法恢复。请先处理后续修改，再刷新预览。"
    : !changes.length && !interrupted ? "文件已经是这个版本。"
    : !changes.length ? "恢复已中断，原文件未改变。可清理这条中断记录。"
    : interrupted ? "上次恢复中断。可回滚下方已完成的部分。"
    : combined ? "将还原下列文件，包含之后连续记录的修改。其他文件保持不变。恢复后可以撤销。"
    : "请先保存编辑器中的修改。预览显示将移除和写入的内容，恢复后可以撤销。"
  const quick = !!token && !interrupted && changes.length === 1 && !!changes[0]!.before && !!changes[0]!.after
  return { ok: true, message, files, token, quick }
}

// Rename the old entry into a fresh private directory and verify the moved bytes. Publish with
// link(2) so any concurrent re-creation wins. Never recursively remove a directory in the project.
function exchange(store: Store, change: Change, id: string, index: number) {
  const path = locate(store, change.path, true)
  const work = staging(path, id, index)
  const old = join(work, "old")
  const next = join(work, "next")
  mkdirSync(work, { mode: 0o700 })
  let moved = false
  let staged = false
  try {
    direct(work)
    if (change.after) {
      const fd = openSync(next, "wx", 0o600)
      staged = true
      try {
        writeFileSync(fd, change.after.text, { encoding: "utf8" })
        if (process.platform !== "win32") fchmodSync(fd, change.after.mode)
        fsyncSync(fd)
      } finally {
        closeSync(fd)
      }
      check(same(image(next), change.after))
      // Fail before moving a user's file on filesystems that cannot publish without clobbering.
      if (change.before) {
        const reserve = join(work, "reserve")
        linkSync(next, reserve)
        unlinkSync(reserve)
      }
    }
    check(same(image(locate(store, change.path, true)), change.before))
    if (change.before) {
      renameSync(path, old)
      moved = true
      check(same(image(old), change.before))
    }
    if (change.after) {
      locate(store, change.path, true)
      linkSync(next, path)
      unlinkSync(next)
      staged = false
    }
    check(same(image(locate(store, change.path, true)), change.after))
    if (moved) {
      check(same(image(old), change.before))
      unlinkSync(old)
      moved = false
    }
  } finally {
    try {
      direct(work)
      if (moved && !stat(locate(store, change.path, true)) && stat(old)?.isFile()) {
        linkSync(old, path)
        unlinkSync(old)
      }
      if (staged) unlinkSync(next)
      rmdirSync(work)
    } catch {
      // A racing writer may own the new path. Preserve the old entry for manual recovery.
    }
  }
}

function reverse(item: Change): Change {
  return { path: item.path, before: item.after, after: item.before }
}
function discardStage(store: Store, id: string, changes: Change[]) {
  for (const [index, item] of changes.entries()) {
    try {
      const work = staging(locate(store, item.path, true), id, index)
      direct(work)
      for (const [name, value] of [["old", item.before], ["next", item.after]] as const) {
        const path = join(work, name)
        if (value && same(image(path), value)) unlinkSync(path)
      }
      rmdirSync(work)
    } catch {
      // Do not follow changed paths, overwrite another file or remove unrecognized data.
    }
  }
}
function restore(store: Store, id: string, token: string) {
  // This first commit must reach disk before touching the first working file.
  const job = transaction(store, () => {
    const { changes, conflicts, recorded, interrupted } = plan(store, id)
    const expires = Number(token.split(".")[0])
    check(!conflicts.size && (changes.length || interrupted) && expires > Date.now() && token === tokenFor(store, id, changes, expires),
      "文件或快照已变化，或确认已过期。请重新预览。")
    check(!overlapping(store, changes.map((item) => item.path)).length, "AI 正在修改相同文件，请稍后重试。")
    const writes = changes.map(reverse)
    const rollback = writes.length ? save(store, "restore", "applying", writes, undefined, id) : undefined
    return { writes, rollback, recorded, interrupted }
  })
  const { writes, rollback, recorded, interrupted } = job
  transaction(store, () => {
    if (interrupted) {
      for (const [index, item] of recorded.entries()) {
        const path = locate(store, item.path, true)
        const duplicate = stagedLink(path, staging(path, id, index))
        if (!duplicate) continue
        const current = image(path, 2)
        check(same(current, item.before) || same(current, item.after))
        unlinkSync(duplicate)
      }
    }
    if (rollback) {
      // Revalidate the complete set, then each path immediately before publication.
      let applied = 0
      try {
        for (const item of writes) check(same(image(locate(store, item.path, true)), item.before))
        for (const [i, item] of writes.entries()) {
          exchange(store, item, rollback, i)
          applied++
        }
      } catch {
        for (let i = applied - 1; i >= 0; i--) {
          try { exchange(store, reverse(writes[i]!), rollback, i) } catch { /* Preserve conflicting files. */ }
        }
        throw new Refused("恢复中断，已尝试回滚。请刷新并检查「中断恢复」记录。")
      }
      sql(store, "UPDATE history SET phase='ready' WHERE id=?", rollback)
    }
    if (interrupted) sql(store, "DELETE FROM history WHERE scope=? AND id=?", store.scope, id)
  })
  if (interrupted) discardStage(store, id, recorded)
  return { ok: true, message: rollback ? "恢复完成。如需撤销，请打开列表顶部的「撤销恢复」。" : "已清理中断记录。" }
}

export async function setupSnapshots(ctx: Plugin.Context) {
  let sqlite: Promise<Driver> | undefined
  function driver(): Promise<Driver> {
    const moduleName = process.versions.bun ? "bun:sqlite" : "node:sqlite"
    return sqlite ??= import(moduleName).then((module) => module.DatabaseSync ?? module.Database)
  }
  async function request<T>(fn: (store: Store) => T) {
    try {
      return journal(ctx, await driver(), fn)
    } catch (error) {
      return { ok: false, message: error instanceof Refused ? error.message : "无法访问本地快照或项目文件，请检查目录权限并刷新。" }
    }
  }
  async function record(event: Hook, stage: "before" | "completed" | "error") {
    try {
      const kind = kindOf(event)
      if (kind) journal(ctx, await driver(), (store) => observe(store, event, kind, stage))
    } catch {
      // Optional history must neither affect tool execution nor report paths, inputs or file contents.
    }
  }
  await ctx.rpc.register(snapshots, {
    list: async () => request(list),
    preview: async ({ id }: { id: string }) => request((store) => preview(store, id)),
    restore: async ({ id, token }: { id: string; token: string }) => request((store) => restore(store, id, token)),
  })
  await ctx.tool.hook("execute.before", async (event: Hook) => record(event, "before"))
  await ctx.tool.hook("execute.after", async (event: Hook & { status: "completed" | "error" }) => record(event, event.status))
}
