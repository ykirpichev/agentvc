import type {
  AiReview,
  AgentToolCall,
  ActionResponse,
  ApiErrorBody,
  AttemptStats,
  Blame,
  QueryParams,
  QueryRow,
  CompareResponse,
  InboxItem,
  LiveAttempt,
  StopResponse,
  Attempt,
  AttemptDetail,
  DiffResponse,
  FileResponse,
  RebaseOptions,
  RebaseResponse,
  Ref,
  Snapshot,
  SpaceInfo,
  TakeOptions,
  TakeResponse,
  TaskDetail,
  TaskSummary,
  ConflictsResponse,
  Graph,
  HunkTake,
  PrResponse,
  RebasePreview,
  ResolveResponse,
  UndoResponse,
  BranchDetail,
  WorkspaceList,
  WsConflicts,
  WsEditOutcome,
  WsFinish,
  WsResolve,
  WsOp,
  WsRequest,
  Agent,
  AgentList,
  AgentStep,
  StartAgent,
  AgentSettings,
  WorkspaceAgentSettings,
  AgentModels,
  PermissionsReport,
  CommentThread,
  CommentSync,
  CommentTarget,
  NewComment,
  SubmittedReview,
  TreeResponse,
  SearchResponse,
  SwarmAction,
  SwarmDetail,
  SwarmList,
} from './types'
import { apiUrl } from '../core/base'
import { tokenHeaders } from '../core/token'

/** An error from the daemon, carrying its stable `code`. */
export class ApiError extends Error {
  readonly code: string
  readonly status: number
  /** Extra fields of the error object, e.g. `paths` for `conflict`. */
  readonly details: Record<string, unknown>
  constructor(status: number, code: string, message: string, details: Record<string, unknown> = {}) {
    super(message)
    this.name = 'ApiError'
    this.status = status
    this.code = code
    this.details = details
  }
}

async function get<T>(path: string, params?: Record<string, string | undefined>): Promise<T> {
  const qs = new URLSearchParams()
  for (const [k, v] of Object.entries(params ?? {})) if (v !== undefined) qs.set(k, v)
  const url = `${apiUrl(path)}${qs.size ? `?${qs}` : ''}`
  // Several components ask for the same thing when a page opens or changes.
  // Reads made in the same moment share one request; a later one, which may
  // follow a write, gets its own.
  const same = asked.get(url)
  if (same) return same as Promise<T>
  const answer = request<T>(url)
  asked.set(url, answer)
  setTimeout(() => asked.delete(url), 0)
  return answer
}

const asked = new Map<string, Promise<unknown>>()

async function post<T>(path: string, body?: unknown): Promise<T> {
  return request<T>(apiUrl(path), {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
  })
}

async function del<T>(path: string): Promise<T> {
  return request<T>(apiUrl(path), { method: 'DELETE' })
}

async function request<T>(url: string, init: RequestInit = {}): Promise<T> {
  let res: Response
  try {
    // Reads go without the token; anything that changes the space needs it.
    const auth = (init.method ?? 'GET') === 'GET' ? {} : tokenHeaders()
    res = await fetch(url, { ...init, headers: { accept: 'application/json', ...auth, ...init.headers } })
  } catch (e) {
    throw new ApiError(0, 'offline', `cannot reach agentvcd (${String(e)})`)
  }
  const body: unknown = await res.json().catch(() => null)
  if (!res.ok) {
    const err = (body as ApiErrorBody | null)?.error
    const { code, message, ...details } = err ?? { code: 'http', message: res.statusText }
    throw new ApiError(res.status, code, message, details)
  }
  return body as T
}

export const api = {
  space: () => get<SpaceInfo>('/space'),
  tasks: () => get<TaskSummary[]>('/tasks'),
  task: (id: number) => get<TaskDetail>(`/tasks/${id}`),
  attempts: (task?: number) =>
    get<Attempt[]>('/attempts', { task: task === undefined ? undefined : String(task) }),
  attempt: (id: number) => get<AttemptDetail>(`/attempts/${id}`),
  snapshots: (attempt: number) => get<Snapshot[]>(`/attempts/${attempt}/snapshots`),
  snapshot: (id: number) => get<Snapshot>(`/snapshots/${id}`),
  /** Without `a`, diffs against the snapshot `b` was forked from. */
  diff: (b: Ref, a?: Ref) => get<DiffResponse>('/diff', { a, b }),
  file: (ref: Ref, path: string) => get<FileResponse>('/file', { ref, path }),
  taskStats: (task: number) => get<AttemptStats[]>(`/tasks/${task}/stats`),
  inbox: () => get<InboxItem[]>('/inbox'),
  compare: (attempts: number[]) =>
    get<CompareResponse>('/compare', { attempts: attempts.map((a) => `a${a}`).join(',') }),
  live: () => get<LiveAttempt[]>('/live'),
  stop: (id: number) => post<StopResponse>(`/attempts/${id}/stop`),
  promote: (id: number) => post<ActionResponse>(`/attempts/${id}/promote`),
  abandon: (id: number, reason: string) => post<ActionResponse>(`/attempts/${id}/abandon`, { reason }),
  /** Rebase onto `onto`, by default the remote's default branch (fetched). */
  rebase: (id: number, opts: RebaseOptions = {}) => post<RebaseResponse>(`/attempts/${id}/rebase`, opts),
  /** Take files (or hunks) of `opts.source`'s changes into attempt `id`. */
  take: (id: number, opts: TakeOptions) => post<TakeResponse>(`/attempts/${id}/take`, opts),
  /** Attempts matching every filter, oldest first. */
  query: (q: QueryParams) =>
    get<QueryRow[]>('/query', {
      task: q.task === undefined ? undefined : `t${q.task}`,
      status: q.status?.length ? q.status.join(',') : undefined,
      actor: q.actor || undefined,
      model: q.model || undefined,
      touched: q.touched?.length ? q.touched.join(',') : undefined,
      since: q.since || undefined,
      meta: q.meta?.length ? q.meta.join(',') : undefined,
      grep: q.grep || undefined,
    }),
  /** Who wrote each line of `path` in attempt `id`. */
  blame: (id: number, path: string, working = true) =>
    get<Blame>('/blame', { attempt: `a${id}`, path, working: String(working) }),
  /** Trunk commits and every attempt, for the branch graph. */
  graph: () => get<Graph>('/graph'),
  /** What a rebase onto `onto` would do; changes nothing. */
  rebasePreview: (id: number, onto?: string) =>
    post<{ rebase: RebasePreview }>(`/attempts/${id}/rebase`, { onto, preview: true }),
  conflicts: (id: number) => get<ConflictsResponse>(`/attempts/${id}/conflicts`),
  resolve: (id: number, path: string, hunks: { index: number; take: HunkTake; text?: string }[]) =>
    post<ResolveResponse>(`/attempts/${id}/conflicts/resolve`, { path, hunks }),
  /** Reverse `op`, or the newest undoable operation. */
  undo: (op?: number) => post<UndoResponse>('/undo', op === undefined ? {} : { op }),
  /** Export, push and open (or update) the attempt's PR. */
  openPr: (id: number, draft = false) => post<PrResponse>(`/attempts/${id}/pr`, { draft }),
  /** Every workspace (worktree) of the repo with its stack. */
  workspaces: () => get<WorkspaceList>('/workspaces'),
  /** Change a workspace's stack from here: applied now, or queued while its agent works. */
  /** `resolve`: conflicts go where the workspace's Conflicts setting says (an agent by default); `keep`: stop in the workspace. */
  stackEdit: (workspace: string, op: WsOp, conflicts: false | 'resolve' | 'keep' = false) =>
    post<WsEditOutcome>(
      `/workspaces/${encodeURIComponent(workspace)}/stack`,
      conflicts === 'resolve' ? { ...op, resolve: true } : conflicts === 'keep' ? { ...op, keep_conflicts: true } : op,
    ),
  /** One stacked branch: its own commits and files. */
  branch: (workspace: string, name: string) =>
    get<BranchDetail>(`/workspaces/${encodeURIComponent(workspace)}/branches/${encodeURIComponent(name)}`),
  /** The conflicts of a restack stopped in a workspace. */
  wsConflicts: (workspace: string) => get<WsConflicts>(`/workspaces/${encodeURIComponent(workspace)}/conflicts`),
  wsResolve: (workspace: string, path: string, hunks: { index: number; take: HunkTake; text?: string }[]) =>
    post<WsResolve>(`/workspaces/${encodeURIComponent(workspace)}/conflicts/resolve`, { path, hunks }),
  wsContinue: (workspace: string) => post<WsFinish>(`/workspaces/${encodeURIComponent(workspace)}/continue`),
  wsAbort: (workspace: string) => post<WsFinish>(`/workspaces/${encodeURIComponent(workspace)}/abort`),
  cancelRequest: (id: string) => post<{ request: WsRequest }>(`/requests/${encodeURIComponent(id)}/cancel`),
  /** Agents started on the workspaces' stacks (landed and discarded ones with `all`). */
  agents: (all = false) => get<AgentList>('/agents', { all: all ? '1' : undefined }),
  agent: (id: string) => get<{ agent: Agent; steps: AgentStep[] }>(`/agents/${encodeURIComponent(id)}`),
  startAgent: (body: StartAgent) => post<{ agent: Agent }>('/agents', body),
  agentReply: (id: string, text: string, now = false) => post<{ agent: Agent }>(`/agents/${encodeURIComponent(id)}/reply`, now ? { text, now } : { text }),
  agentApprove: (id: string) => post<{ agent: Agent }>(`/agents/${encodeURIComponent(id)}/approve`),
  agentDeny: (id: string, reason?: string) => post<{ agent: Agent }>(`/agents/${encodeURIComponent(id)}/deny`, reason ? { reason } : {}),
  agentTool: (id: string, tool: string) => get<AgentToolCall>(`/agents/${encodeURIComponent(id)}/tools/${encodeURIComponent(tool)}`),
  agentStop: (id: string) => post<{ agent: Agent }>(`/agents/${encodeURIComponent(id)}/stop`),
  agentFixChecks: (workspace: string, branch: string) => post<{ agent: Agent }>('/agents/fix-checks', { workspace, branch }),
  agentLand: (id: string) => post<{ agent: Agent; edit: WsEditOutcome }>(`/agents/${encodeURIComponent(id)}/land`),
  agentDiscard: (id: string) => post<{ agent: Agent }>(`/agents/${encodeURIComponent(id)}/discard`),
  swarms: () => get<SwarmList>('/swarms'),
  swarm: (id: string) => get<SwarmDetail>(`/swarms/${encodeURIComponent(id)}`),
  /** `isPublic`: fine that everyone who can read the repo can read the swarm. */
  startSwarm: (goal: string, tasks: string[], isPublic: boolean) =>
    post<SwarmDetail>('/swarms', { goal, tasks, public: isPublic }),
  swarmAct: <A extends keyof SwarmAction>(id: string, action: A, body: SwarmAction[A]) =>
    post<SwarmDetail>(`/swarms/${encodeURIComponent(id)}/${action}`, body),
  /** What agents may do: per workspace, per open agent, and agentvc's guard rails. */
  agentPermissions: () => get<PermissionsReport>('/agent-permissions'),
  /** The models each installed tool offers (Claude Code, Codex, Cursor); `refresh` asks the tools again. */
  agentModels: (refresh = false) => get<AgentModels>('/agent-models', { refresh: refresh ? '1' : undefined }),
  agentSettings: (workspace: string) => get<WorkspaceAgentSettings>(`/workspaces/${encodeURIComponent(workspace)}/agent-settings`),
  setAgentSettings: (workspace: string, s: AgentSettings) =>
    post<WorkspaceAgentSettings>(`/workspaces/${encodeURIComponent(workspace)}/agent-settings`, s),
  mark: (id: number, status: 'passed' | 'failed' | 'exploring') =>
    post<ActionResponse>(`/attempts/${id}/mark`, { status }),
  /** Review threads on a target, re-anchored to its tip; your drafts with `drafts`. */
  comments: (target: CommentTarget, drafts = true) =>
    get<{ threads: CommentThread[]; ai_review?: AiReview }>('/comments', { target, drafts: drafts ? '1' : undefined }),
  addComment: (c: NewComment) => post<{ thread: CommentThread }>('/comments', c),
  replyComment: (id: string, body: string) => post<{ thread: CommentThread }>(`/comments/${encodeURIComponent(id)}/reply`, { body }),
  resolveComment: (id: string) => post<{ thread: CommentThread }>(`/comments/${encodeURIComponent(id)}/resolve`),
  reopenComment: (id: string) => post<{ thread: CommentThread }>(`/comments/${encodeURIComponent(id)}/reopen`),
  deleteDraft: (id: string) => del<{ thread: CommentThread }>(`/comments/${encodeURIComponent(id)}`),
  /** Send your drafts on `target` as one review, to the agent working on it and/or GitHub. */
  submitReview: (target: CommentTarget, to: 'agent' | 'github' | 'both' | 'none') =>
    post<SubmittedReview>('/reviews/submit', { target, to }),
  /** Your comments on `target` that are not on its GitHub PR yet, posted there as one review. */
  publishReview: (target: CommentTarget) => post<SubmittedReview>('/reviews/publish', { target }),
  /** Have a second agent review the target; it writes comments when it is done. */
  askReview: (target: CommentTarget) => post<{ review: AiReview }>('/reviews/ai', { target }),
  /** Its open comments go to the agent working on the target. */
  fixReview: (target: CommentTarget) => post<SubmittedReview>('/reviews/fix', { target }),
  discardDrafts: (target: CommentTarget) => post<{ discarded: string[] }>('/reviews/discard', { target }),
  /** One directory of any ref, marked against `changed` (`auto`: the ref's own base). */
  tree: (r: string, path = '', changed: string | undefined = 'auto') => get<TreeResponse>('/tree', { ref: r, path, changed }),
  /** Every file path of a ref, for go-to-file. */
  paths: (r: string, changed: string | undefined = 'auto') =>
    get<TreeResponse>('/tree', { ref: r, recursive: '1', paths_only: '1', changed }),
  search: (r: string, q: string, opts: { regex?: boolean; case?: boolean; path?: string; limit?: number } = {}) =>
    get<SearchResponse>('/search', {
      ref: r,
      q,
      regex: opts.regex ? '1' : undefined,
      case: opts.case ? '1' : undefined,
      path: opts.path || undefined,
      limit: opts.limit === undefined ? undefined : String(opts.limit),
    }),
  /** Blame at any browse ref: git's for commits and working trees, the attempt's for versions. */
  blameAt: (r: string, path: string) => get<Blame>('/blame', { ref: r, path }),
  syncComments: (target: CommentTarget) => post<CommentSync>('/comments/sync', { target }),
}

export const ref = {
  attempt: (id: number): Ref => `a${id}`,
  snapshot: (id: number): Ref => `s${id}`,
  /** A commit an attempt was rebased onto. */
  git: (commit: string): Ref => `git:${commit}`,
}
