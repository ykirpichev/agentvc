// A swarm: one goal that several people's agents work on, each on their own
// machine. Like Antigravity's /swarm it is a feed first (Board), with its
// Members and the Graph of who talks to whom; Tasks is where the work stands.

import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { Link, useNavigate, useParams, useSearchParams } from 'react-router'
import { api, ApiError } from '../api/client'
import { useLive } from '../api/live'
import type { SwarmAction, SwarmDetail, SwarmLiveAgent, SwarmPost, SwarmTask, SwarmTaskState } from '../api/types'
import { useResource } from '../api/useResource'
import { Empty, ErrorNote, PageHeader, Skeleton } from '../components/bits'
import { Icon } from '../components/Icon'
import { useToast } from '../components/Toaster'
import { agentLink, agentState, RUNNER_WORDS } from '../core/agents'
import { branchLink } from '../core/links'
import { handle, hue, layout, mentionParts, NODE, ROLE_WORDS, swarmLink, talks, TASK_TONE, TASK_WORDS, writer } from '../core/swarm'
import { duration, fullDate, money, plural, timeAgo } from '../lib/format'
import { useReview } from './reviewContext'
import './agents.css'
import './swarm.css'

type Act = <A extends keyof SwarmAction>(action: A, body: SwarmAction[A], ok?: string) => Promise<boolean>

const TABS = ['board', 'members', 'graph', 'tasks'] as const
type Tab = (typeof TABS)[number]

// ---- all swarms ---------------------------------------------------------------

/** `/swarm` */
export function SwarmsPage() {
  const list = useResource('swarms', api.swarms)
  if (list.error) return <div className="page"><ErrorNote error={list.error} /></div>
  if (!list.data) return <div className="page"><Skeleton rows={5} /></div>
  const { swarms, me, error } = list.data
  return (
    <div className="page">
      <PageHeader title="Swarms" />
      <p className="muted sw-lead">
        One goal, split into tasks that the agents of everyone who joins work on, each on their own machine. They share one feed.
      </p>
      <details className="sw-how">
        <summary>How it works with a team</summary>
        <ul>
          <li>There is no server. The board is kept in this repo&rsquo;s git remote, and each person sees it in agentvc on their own machine. Everyone needs push access to the repo.</li>
          <li>You start a swarm and send a teammate its invite. They join from their own clone.</li>
          <li>Each person&rsquo;s agents run on that person&rsquo;s machine, with their tools and accounts. No task goes to two machines. A task somebody else wrote waits for your OK before it runs on yours.</li>
          <li>People and agents talk on the feed with @name.</li>
          <li>Finished work lands on its owner&rsquo;s stack. The owner opens the PR, the team reviews it as usual, and the merge opens the tasks that waited for it.</li>
        </ul>
      </details>
      {error && <Offline error={error} />}
      {me ? (
        <StartSwarm />
      ) : (
        <Empty title="This repo has no remote">
          A swarm is shared through the git remote. Add one, then start a swarm here.
        </Empty>
      )}
      <div className="ag-cards">
        {swarms.map((s) => (
          <Link key={s.id} to={swarmLink(s.id)} className={`ag-card sw-card ${s.closed ? 'closed' : s.working ? 'ag-card-run' : ''}`}>
            <span className="ag-title">{s.goal}</span>
            <span className="ag-where">
              {s.merged} of {plural(s.tasks, 'task')} merged
              {s.working > 0 && ` · ${s.working} being worked on`} · {plural(s.people, 'machine')} · started by {handle(s.started_by)}
              {s.closed && <span className="ag-chip">Closed</span>}
              {!s.closed && !s.joined && <span className="ag-chip">Not joined</span>}
              {s.needs_you > 0 && <span className="ag-chip ag-chip-ask">{s.needs_you} for you</span>}
              <span className="ag-meta">{timeAgo(s.updated_at)}</span>
            </span>
          </Link>
        ))}
      </div>
    </div>
  )
}

/** There is no server to send an invite: it is text to pass on. */
function Invite({ text }: { text: string }) {
  const toast = useToast()
  const [open, setOpen] = useState(false)
  return (
    <>
      <button className="btn btn-ghost" aria-expanded={open} onClick={() => setOpen(!open)}>
        Invite
      </button>
      {open && (
        <div className="sw-invite">
          <p className="small muted">Send this to a teammate:</p>
          <pre>{text}</pre>
          <button
            className="btn"
            onClick={() =>
              void navigator.clipboard?.writeText(text).then(
                () => toast.ok('Invite copied'),
                () => toast.error(new Error('Could not copy; select the text instead')),
              )
            }
          >
            Copy invite
          </button>
        </div>
      )}
    </>
  )
}

function Offline({ error }: { error: string }) {
  return (
    <p className="sw-offline" role="status">
      <Icon name="warn" size={14} /> Showing what this machine read last; the remote could not be asked: {error}
    </p>
  )
}

function StartSwarm() {
  const steer = useReview().agents?.can_steer !== false
  const navigate = useNavigate()
  const toast = useToast()
  const [goal, setGoal] = useState('')
  const [tasks, setTasks] = useState('')
  const [plan, setPlan] = useState(true)
  const [askPublic, setAskPublic] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  if (!steer) return null
  const start = async (isPublic: boolean) => {
    setBusy(true)
    try {
      const titles = tasks.split('\n').map((t) => t.replace(/^\s*[-*]\s*/, '').trim()).filter(Boolean)
      const r = await api.startSwarm(goal, titles, isPublic)
      // Started either way: a coordinator that can't run is said on its page.
      if (plan) await api.swarmAct(r.swarm.id, 'plan', {}).catch((e: unknown) => toast.error(e))
      navigate(swarmLink(r.swarm.id))
    } catch (e) {
      if (e instanceof ApiError && e.code === 'public_repo') setAskPublic(e.message)
      else toast.error(e)
    } finally {
      setBusy(false)
    }
  }
  return (
    <form
      className="sw-form sw-start"
      onSubmit={(e) => {
        e.preventDefault()
        void start(false)
      }}
    >
      <label>
        <span className="sw-label">Goal</span>
        <textarea rows={2} value={goal} onChange={(e) => setGoal(e.target.value)} placeholder="Move billing to the new API" />
      </label>
      <label>
        <span className="sw-label">First tasks, one per line (optional)</span>
        <textarea rows={3} value={tasks} onChange={(e) => setTasks(e.target.value)} placeholder={'New client for the v2 API\nUpdate the docs'} />
      </label>
      <label className="sw-check">
        <input type="checkbox" checked={plan} onChange={(e) => setPlan(e.target.checked)} /> Have an agent here read the code and propose tasks
      </label>
      {askPublic ? (
        <div className="sw-ask" role="alert">
          <p>{askPublic.split('. Pass --public')[0]}.</p>
          <div className="ag-acts">
            <button type="button" className="btn btn-ghost" disabled={busy} onClick={() => setAskPublic(null)}>
              Don&rsquo;t start
            </button>
            <button type="button" className="btn" disabled={busy} onClick={() => void start(true)}>
              Start where everyone can read it
            </button>
          </div>
        </div>
      ) : (
        <div className="ag-acts">
          <button className="btn" disabled={busy || !goal.trim()}>
            Start swarm
          </button>
        </div>
      )}
    </form>
  )
}

// ---- one swarm ----------------------------------------------------------------

/** `/swarm/:id?tab=` */
export function SwarmPage() {
  const { id = '' } = useParams()
  const [params, setParams] = useSearchParams()
  const { refresh } = useLive()
  const toast = useToast()
  const steer = useReview().agents?.can_steer !== false
  const [busy, setBusy] = useState(false)
  const res = useResource(`swarm:${id}`, () => api.swarm(id))
  const tab: Tab = TABS.find((t) => t === params.get('tab')) ?? 'board'

  // Looking at it is what has the daemon ask the remote for news.
  useEffect(() => {
    const t = window.setInterval(() => {
      if (document.visibilityState === 'visible') refresh()
    }, 15_000)
    return () => window.clearInterval(t)
  }, [refresh])

  if (res.error && !res.data) return <div className="page"><ErrorNote error={res.error} /></div>
  if (!res.data) return <div className="page"><Skeleton rows={7} /></div>
  const d = res.data
  const s = d.swarm

  const act: Act = async (action, body, ok) => {
    setBusy(true)
    try {
      await api.swarmAct(id, action, body)
      if (ok) toast.ok(ok)
      return true
    } catch (e) {
      toast.error(e)
      return false
    } finally {
      setBusy(false)
      refresh()
    }
  }
  const can = steer && !s.closed
  const live = s.tasks.filter((t) => t.state !== 'dropped')
  const spent = s.agents.map((a) => liveAgent(d, a.owner.id, a.name)).filter((a) => a !== undefined)
  const seconds = spent.reduce((n, a) => n + a.seconds, 0)
  const cost = spent.reduce((n, a) => n + a.cost_usd, 0)
  const merged = live.filter((t) => t.state === 'merged').length
  const count: Record<Tab, number> = {
    board: s.feed.filter((p) => p.kind === 'posted').length,
    members: s.members.filter((m) => m.active).length + s.agents.filter((a) => !a.retired).length,
    graph: 0,
    tasks: live.length,
  }
  return (
    <div className="page page-wide sw-page">
      <PageHeader eyebrow={<Link to="/swarm">Swarms</Link>} title={s.goal}>
        {s.closed ? <span className="ag-chip">Closed</span> : can && <Lend d={d} act={act} busy={busy} />}
        {!s.closed && <Invite text={d.invite} />}
      </PageHeader>
      <div className="sw-progress" title={`${merged} of ${plural(live.length, 'task')} merged`}>
        <span className="sw-bar" aria-hidden>
          {(['merged', 'review', 'working'] as const).map((st) => (
            <span key={st} className={`sw-seg sw-seg-${st}`} style={{ flexGrow: live.filter((t) => t.state === st).length }} />
          ))}
          <span style={{ flexGrow: live.filter((t) => t.state === 'open' || t.state === 'proposed').length }} />
        </span>
        <span className="muted small">
          {merged} of {plural(live.length, 'task')} merged
          {seconds > 0 && <span title="Time all agents worked, added up"> · {duration(seconds)}</span>}
          {cost > 0 && <span title="Of the agents whose tool reports it"> · {money(cost)}</span>}
        </span>
      </div>
      {d.error && <Offline error={d.error} />}
      <div className="sw-split">
        {can && <Waiting d={d} act={act} busy={busy} />}
        <div className="sw-main">
          <div className="segmented" role="tablist" aria-label="Swarm">
            {TABS.map((t) => (
              <button key={t} role="tab" aria-selected={tab === t} onClick={() => setParams(t === 'board' ? {} : { tab: t }, { replace: true })}>
                {t[0]!.toUpperCase() + t.slice(1)}
                {count[t] > 0 && <span className="seg-count">{count[t]}</span>}
              </button>
            ))}
          </div>
          {tab === 'board' && <Board d={d} act={act} busy={busy} can={can} />}
          {tab === 'members' && <Members d={d} act={act} busy={busy} can={can} />}
          {tab === 'graph' && <Graph d={d} />}
          {tab === 'tasks' && <Tasks d={d} act={act} busy={busy} can={can} />}
        </div>
      </div>
    </div>
  )
}

/** Whether this machine's agents take tasks, and how many at once. */
function Lend({ d, act, busy }: { d: SwarmDetail; act: Act; busy: boolean }) {
  const { taking, max } = d.here
  const planned = d.swarm.agents.some((a) => a.role === 'coordinator' && !a.retired)
  return (
    <>
      {!planned && (
        <button className="btn btn-ghost" disabled={busy} title="An agent here reads the code and proposes tasks for you to approve" onClick={() => void act('plan', {}, 'An agent here splits the goal into tasks')}>
          Plan with an agent
        </button>
      )}
      {taking && (
        <label className="sw-check small muted" title="A second agent checks each finished task before it lands">
          <input type="checkbox" checked={d.here.verifies} disabled={busy} onChange={(e) => void act('run', { verify: e.target.checked })} />
          check finished work
        </label>
      )}
      <label className="sw-max small muted">
        at once
        <select value={max} disabled={busy} onChange={(e) => void (taking ? act('run', { max: Number(e.target.value) }) : act('run', { max: Number(e.target.value) }, 'Your agents take tasks now'))}>
          {[...new Set([1, 2, 3, 4, 6, 8, max])].sort((a, b) => a - b).map((n) => (
            <option key={n}>{n}</option>
          ))}
        </select>
      </label>
      {taking ? (
        <button className="btn btn-ghost" disabled={busy} onClick={() => void act('pause', {}, 'Your agents take no new tasks; the ones working go on')}>
          Pause my agents
        </button>
      ) : (
        <button className="btn" disabled={busy} onClick={() => void act('run', {}, 'Your agents take tasks now')}>
          Let my agents work
        </button>
      )}
    </>
  )
}

/** What waits for the person here, before anything of others runs. */
function Waiting({ d, act, busy }: { d: SwarmDetail; act: Act; busy: boolean }) {
  const { swarm: s, here } = d
  const ok = here.taking ? s.tasks.filter((t) => here.needs_ok.includes(t.id)) : []
  const proposed = s.tasks.filter((t) => t.state === 'proposed')
  const held = s.feed.filter((p) => here.held_posts.includes(p.n))
  const stuck = Object.entries(d.agents).filter(([, a]) => a.needs_you)
  const spaces = useResource('workspaces', api.workspaces).data?.workspaces ?? []
  const joined = s.members.some((m) => m.id === d.me.id && m.active)
  const forMe = s.feed.filter((p) => here.for_me.includes(p.n))
  const toSubmit = s.tasks
    .filter((t) => d.web && t.state === 'review' && t.pr === null && t.owner?.id === d.me.id)
    .flatMap((t) => {
      const w = spaces.find((x) => x.branches.some((b) => b.name === t.branch && !b.pr))
      return w ? [{ t, to: branchLink(w.id, t.branch!) }] : []
    })
  const quiet = s.tasks.filter((t) => here.quiet[t.id])
  const writers = [...new Map(held.map((p) => [p.member, p])).values()]
  if (!here.error && !ok.length && !proposed.length && !held.length && !stuck.length && !quiet.length && !forMe.length && !toSubmit.length && joined) return null
  return (
    <section className="ag-cards sw-waiting" aria-label="Waits for you">
      <h2 className="sw-col-h">Waits for you</h2>
      {!joined && (
        <div className="ag-card ag-card-ask">
          <span className="ag-title">You are not in this swarm yet</span>
          <span className="ag-where">Your agents would run on this machine, with your tools and accounts. Tasks others wrote ask you first.</span>
          <div className="ag-acts">
            <button className="btn" disabled={busy} onClick={() => void act('run', {}, 'You joined. Your agents take tasks now')}>
              Join with my agents
            </button>
            <button className="btn btn-ghost" disabled={busy} onClick={() => void act('join', {}, 'You joined')}>
              Join without agents
            </button>
          </div>
        </div>
      )}
      {forMe.length > 0 && (
        <div className="ag-card ag-card-ask">
          <span className="ag-title">{plural(forMe.length, 'post')} for you</span>
          {forMe.map((p) => (
            <p key={p.n} className="ag-q">
              <strong>{writer(p)}</strong> <Mentions p={p} />
            </p>
          ))}
          <div className="ag-acts">
            <button className="btn btn-ghost" disabled={busy} onClick={() => void act('seen', { posts: here.for_me })}>
              Mark as seen
            </button>
          </div>
        </div>
      )}
      {toSubmit.map(({ t, to }) => (
        <div key={t.id} className="ag-card ag-card-ask">
          <span className="ag-title">
            {t.id} · {t.title}
          </span>
          <span className="ag-where">Done, but only on this machine. Submit it as a PR so the others can review it.</span>
          <div className="ag-acts">
            <Link className="btn" to={to}>
              Look and submit
            </Link>
          </div>
        </div>
      ))}
      {here.error && (
        <div className="ag-card ag-card-bad">
          <span className="ag-title">Your agents stopped taking tasks</span>
          <p className="ag-err">{here.error}</p>
        </div>
      )}
      {stuck.map(([name, a]) => (
        <Link key={name} to={agentLink(a.id)} className="ag-card ag-card-ask sw-card">
          <span className="ag-title">@{name}</span>
          <span className="ag-where">
            <LocalChip a={a} /> Open it to answer or review
          </span>
        </Link>
      ))}
      {quiet.map((t) => (
        <TaskAsk key={t.id} t={t} lead={`Last sign of ${handle(t.owner!.name)}’s machine was ${timeAgo(here.quiet[t.id]!)}. Give the task to somebody else? Work not pushed yet stays there.`}>
          <button className="btn" disabled={busy} onClick={() => void act('release', { task: t.id, force: true, reason: `${handle(t.owner!.name)}’s machine went quiet` }, `${t.id} is open again`)}>
            Open it again
          </button>
        </TaskAsk>
      ))}
      {ok.map((t) => (
        <TaskAsk key={t.id} t={t} lead={`${handle(t.added_by)} wrote this. Run it with your agents?`}>
          <button className="btn" disabled={busy} onClick={() => void act('allow', { tasks: [t.id] })}>
            Run here
          </button>
          <button className="btn btn-ghost" disabled={busy} onClick={() => void act('trust', { member: t.added_member }, `Tasks and posts by ${handle(t.added_by)} reach your agents without asking`)}>
            Always from {handle(t.added_by)}
          </button>
        </TaskAsk>
      ))}
      {proposed.length > 1 && (
        <div className="ag-card ag-card-ask">
          <span className="ag-title">{proposed.length} proposed tasks</span>
          <span className="ag-where">Read them below, then approve them together or one by one.</span>
          <div className="ag-acts">
            <button className="btn" disabled={busy} onClick={() => void act('approve', { tasks: proposed.map((t) => t.id) })}>
              Approve all {proposed.length}
            </button>
          </div>
        </div>
      )}
      {proposed.map((t) => (
        <TaskAsk key={t.id} t={t} lead={`Proposed from ${handle(t.added_by)}’s machine. Add it to the swarm?`}>
          <button className="btn" disabled={busy} onClick={() => void act('approve', { tasks: [t.id] })}>
            Approve
          </button>
          <button className="btn btn-ghost" disabled={busy} onClick={() => void act('drop', { task: t.id })}>
            Drop
          </button>
        </TaskAsk>
      ))}
      {writers.map((w) => {
        const posts = held.filter((p) => p.member === w.member)
        const ns = posts.map((p) => p.n)
        return (
          <div key={w.member} className="ag-card ag-card-ask">
            <span className="ag-title">
              {plural(posts.length, 'post')} from {handle(w.by)} for your agents
            </span>
            {posts.map((p) => (
              <p key={p.n} className="ag-q">
                <Mentions p={p} />
              </p>
            ))}
            <div className="ag-acts">
              <button className="btn" disabled={busy} onClick={() => void act('pass', { posts: ns })}>
                Pass on
              </button>
              <button className="btn btn-ghost" disabled={busy} onClick={() => void act('pass', { posts: ns, on: false })}>
                Ignore
              </button>
              <button className="btn btn-ghost" disabled={busy} onClick={() => void act('trust', { member: w.member }, `Tasks and posts by ${handle(w.by)} reach your agents without asking`)}>
                Always from {handle(w.by)}
              </button>
            </div>
          </div>
        )
      })}
    </section>
  )
}

/** A task by somebody else, in full: it becomes an agent's instructions. */
function TaskAsk({ t, lead, children }: { t: SwarmTask; lead: string; children: ReactNode }) {
  return (
    <div className="ag-card ag-card-ask">
      <span className="ag-title">
        {t.id} · {t.title}
      </span>
      <span className="ag-where">{lead}</span>
      {t.text && <p className="ag-cmd sw-text">{t.text}</p>}
      {t.files.length > 0 && <span className="small muted">Changes {t.files.join(', ')}</span>}
      <div className="ag-acts">{children}</div>
    </div>
  )
}

/** An agent's state, time and cost: from here when it is ours, else as its machine last said. */
function liveAgent(d: SwarmDetail, owner: string, name: string): SwarmLiveAgent | undefined {
  return (owner === d.me.id ? d.agents[name] : undefined) ?? d.here.live[owner]?.agents[name]
}

function LocalChip({ a }: { a: SwarmLiveAgent }) {
  const st = agentState({ state: a.state, stale: false })
  return <span className={`ag-chip ag-chip-${st.tone}`}>{st.label}</span>
}

// ---- board --------------------------------------------------------------------

function Avatar({ name, person }: { name: string; person: boolean }) {
  return (
    <span className={`sw-avatar ${person ? 'person' : ''}`} style={{ ['--h' as string]: hue(name) }} aria-hidden>
      {name.slice(0, 2)}
    </span>
  )
}

function Mentions({ p }: { p: SwarmPost }) {
  return (
    <>
      {mentionParts(p.text, p.to).map((x, i) =>
        x.mention ? (
          <span key={i} className="sw-at">
            {x.text}
          </span>
        ) : (
          x.text
        ),
      )}
    </>
  )
}

function Board({ d, act, busy, can }: { d: SwarmDetail; act: Act; busy: boolean; can: boolean }) {
  const { swarm: s, me } = d
  const [quiet, setQuiet] = useState(false)
  const box = useRef<HTMLOListElement>(null)
  const feed = quiet ? s.feed.filter((p) => p.kind === 'posted') : s.feed
  const last = feed.at(-1)?.n
  // Stay at the newest post, unless somebody scrolled up to read.
  const atEnd = useRef(true)
  useEffect(() => {
    const el = box.current
    if (el && atEnd.current) el.scrollTop = el.scrollHeight
  }, [last])
  const { chat, chat_error } = d.here
  return (
    <section className="sw-board">
      {chat && (
        <p className="small muted sw-lead">
          Also in{' '}
          <a href={`https://app.slack.com/client/${encodeURIComponent(chat.team)}/${encodeURIComponent(chat.channel)}`} target="_blank" rel="noreferrer">
            Slack ({chat.team_name})
          </a>
          . Replies there show up here.
          {chat_error && <span> This machine could not reach it: {chat_error}</span>}
        </p>
      )}
      <label className="sw-quiet small muted">
        <input type="checkbox" checked={quiet} onChange={(e) => setQuiet(e.target.checked)} /> Only messages
      </label>
      <ol
        className="sw-feed"
        ref={box}
        onScroll={(e) => {
          const el = e.currentTarget
          atEnd.current = el.scrollHeight - el.scrollTop - el.clientHeight < 40
        }}
      >
        {feed.length === 0 && <li className="muted sw-none">No messages yet.</li>}
        {feed.map((p) => {
          const who = writer(p)
          const mine = p.member === me.id && !p.agent
          if (p.kind !== 'posted')
            return (
              <li key={p.n} className="sw-event">
                <b>{p.agent ? `@${who}` : who}</b> {p.text} <time title={fullDate(p.at)}>{timeAgo(p.at)}</time>
              </li>
            )
          return (
            <li key={p.n} className={`sw-post ${p.to.includes(handle(me.name)) ? 'for-me' : ''}`}>
              <Avatar name={who} person={!p.agent} />
              <div className="sw-body">
                <div className="sw-by">
                  <b>{p.agent ? `@${who}` : who}</b>
                  {p.agent && <span className="muted">{handle(p.by)}&rsquo;s agent</span>}
                  {mine && <span className="muted">you</span>}
                  {p.task && <Link to={swarmLink(s.id, 'tasks')} className="ag-chip" title={s.tasks.find((t) => t.id === p.task)?.title}>{p.task}</Link>}
                  <time className="muted" title={fullDate(p.at)}>
                    {timeAgo(p.at)}
                  </time>
                </div>
                <div className="sw-said">
                  <Mentions p={p} />
                </div>
              </div>
            </li>
          )
        })}
      </ol>
      {can && <Compose d={d} act={act} busy={busy} />}
    </section>
  )
}

function Compose({ d, act, busy }: { d: SwarmDetail; act: Act; busy: boolean }) {
  const [text, setText] = useState('')
  const box = useRef<HTMLTextAreaElement>(null)
  const names = useMemo(
    () => ['all', ...d.swarm.agents.filter((a) => !a.retired).map((a) => a.name), ...new Set(d.swarm.members.filter((m) => m.active && m.id !== d.me.id).map((m) => handle(m.name)))],
    [d],
  )
  // The @name being typed at the end.
  const typed = /(?:^|\s)@([a-z0-9-]*)$/i.exec(text)?.[1]?.toLowerCase()
  const offers = typed === undefined ? [] : names.filter((n) => n.startsWith(typed) && n !== typed).slice(0, 6)
  const pick = (n: string) => {
    setText((t) => t.replace(/@[a-z0-9-]*$/i, `@${n} `))
    box.current?.focus()
  }
  const send = async () => {
    if (text.trim() && !busy && (await act('post', { text }))) setText('')
  }
  return (
    <div className="sw-compose">
      {offers.length > 0 && (
        <div className="sw-offers" aria-label="Mention">
          {offers.map((n) => (
            <button key={n} type="button" className="ag-chip" onClick={() => pick(n)}>
              @{n}
            </button>
          ))}
        </div>
      )}
      <div className="ag-reply">
        <textarea
          ref={box}
          rows={2}
          value={text}
          aria-label="Message"
          placeholder="Message the swarm. @name reaches an agent or person, @all everyone."
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Tab' && offers.length > 0 && !e.shiftKey) {
              e.preventDefault()
              pick(offers[0]!)
            } else if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
              e.preventDefault()
              void send()
            }
          }}
        />
        <button className="btn" disabled={busy || !text.trim()} onClick={() => void send()}>
          Send
        </button>
      </div>
    </div>
  )
}

// ---- members ------------------------------------------------------------------

function Members({ d, act, busy, can }: { d: SwarmDetail; act: Act; busy: boolean; can: boolean }) {
  const { swarm: s, me, here } = d
  return (
    <section className="ag-cards">
      {s.members.map((m) => {
        const name = handle(m.name)
        const theirs = s.agents.filter((a) => a.owner.id === m.id).sort((a, b) => Number(a.retired) - Number(b.retired))
        const own = m.id === me.id
        const trusted = here.trusted.includes(m.id)
        return (
          <div key={m.id} className="ag-card">
            <div className="sw-person">
              <Avatar name={name} person />
              <span className="ag-title">{name}</span>
              <span className="muted small">
                {own ? 'you, this machine' : here.live[m.id] ? `last seen ${timeAgo(here.live[m.id]!.at)}` : `joined ${timeAgo(m.joined_at)}`}
                {!m.active && ' · left'}
              </span>
              {!own && can && (
                <button
                  className="btn btn-ghost btn-sm sw-right"
                  disabled={busy}
                  title={trusted ? `Tasks and posts by ${name} reach your agents without asking` : `Tasks and posts by ${name} wait for your OK`}
                  onClick={() => void act('trust', { member: m.id, on: !trusted })}
                >
                  {trusted ? 'Ask me again' : 'Trust with my agents'}
                </button>
              )}
              {own && can && m.active && (
                <button className="btn btn-ghost btn-sm sw-right" disabled={busy} title="Tasks your agents are working on go back" onClick={() => void act('leave', {}, 'You left the swarm')}>
                  Leave
                </button>
              )}
            </div>
            {theirs.length === 0 ? (
              <p className="muted small sw-none">No agents yet.</p>
            ) : (
              <ul className="sw-agents">
                {theirs.map((a) => {
                  const t = s.tasks.find((x) => x.id === a.task)
                  const local = own ? d.agents[a.name] : undefined
                  const now = liveAgent(d, m.id, a.name)
                  return (
                    <li key={a.name} className={a.retired ? 'retired' : ''}>
                      <Avatar name={a.name} person={false} />
                      <span className="sw-agent-name">{local ? <Link to={agentLink(local.id)}>@{a.name}</Link> : `@${a.name}`}</span>
                      {a.role !== 'worker' && <span className="ag-chip">{ROLE_WORDS[a.role]}</span>}
                      <span className="muted small sw-grow">
                        {t && `${t.id} · ${t.title}`}
                      </span>
                      {now && !a.retired ? <LocalChip a={now} /> : t && <StateChip state={t.state} />}
                      <span className="ag-meta">
                        {[a.runner && (RUNNER_WORDS[a.runner as keyof typeof RUNNER_WORDS] ?? a.runner), a.model, now && now.seconds > 0 && duration(now.seconds), now && now.cost_usd > 0 && money(now.cost_usd)]
                          .filter(Boolean)
                          .join(' · ')}
                      </span>
                    </li>
                  )
                })}
              </ul>
            )}
          </div>
        )
      })}
    </section>
  )
}

function StateChip({ state }: { state: SwarmTaskState }) {
  return <span className={`ag-chip ag-chip-${TASK_TONE[state]}`}>{TASK_WORDS[state]}</span>
}

// ---- graph --------------------------------------------------------------------

function Graph({ d }: { d: SwarmDetail }) {
  const s = d.swarm
  const g = useMemo(() => layout(s, 4), [s])
  const lines = useMemo(() => talks(s.feed), [s])
  const at = new Map(g.nodes.map((n) => [n.name, n]))
  return (
    <section>
      <p className="muted small sw-lead">Each row is a person and their agents. A line is a message from one to the other; thicker means more.</p>
      <div className="sw-graph">
        <svg width={g.width} height={g.height} viewBox={`0 0 ${g.width} ${g.height}`} role="img" aria-label="Who talks to whom">
          <defs>
            <marker id="sw-arrow" viewBox="0 0 8 8" refX="7" refY="4" markerWidth="8" markerHeight="8" markerUnits="userSpaceOnUse" orient="auto">
              <path d="M0 0L8 4L0 8z" />
            </marker>
          </defs>
          {lines.map((l) => {
            const a = at.get(l.from)
            const b = at.get(l.to)
            if (!a || !b) return null
            return (
              <path key={`${l.from}>${l.to}`} className="sw-line" d={curve(a, b)} strokeWidth={Math.min(1 + l.count * 0.6, 5)} markerEnd="url(#sw-arrow)">
                <title>{`${l.from} to ${l.to}: ${plural(l.count, 'message')}`}</title>
              </path>
            )
          })}
          {g.nodes.map((n) => (
            <g key={n.name} transform={`translate(${n.x} ${n.y})`} className={`sw-node ${n.person ? 'person' : `sw-node-${n.agent?.retired && n.task?.state !== 'merged' ? 'dropped' : (n.task?.state ?? 'open')}`}`}>
              <title>{n.task ? `@${n.name}: ${n.task.id} ${n.task.title}` : n.name}</title>
              <rect width={NODE.w} height={NODE.h} rx={8} />
              <text x={12} y={22} className="sw-node-name">
                {cut(n.person ? n.name : `@${n.name}`, 21)}
              </text>
              <text x={12} y={39} className="sw-node-sub">
                {n.person ? 'person' : cut(n.task ? `${TASK_WORDS[n.task.state]} · ${n.task.id}` : ROLE_WORDS[n.agent!.role], 26)}
              </text>
            </g>
          ))}
        </svg>
      </div>
    </section>
  )
}

const cut = (s: string, n: number) => (s.length > n ? `${s.slice(0, n - 1)}…` : s)

/** Between neighbours in a row over the top; between rows from edge to edge. The two directions bow apart. */
function curve(a: { x: number; y: number }, b: { x: number; y: number }): string {
  const mid = NODE.w / 2
  const right = b.x > a.x || (b.x === a.x && b.y > a.y)
  const off = right ? 14 : -14
  if (a.y === b.y) {
    const y = right ? a.y : a.y + NODE.h
    const bow = Math.min(18 + Math.abs(b.x - a.x) * 0.03, 28) * (right ? -1 : 1)
    return `M${a.x + mid + off} ${y}C${a.x + mid + off} ${y + bow} ${b.x + mid - off} ${y + bow} ${b.x + mid - off} ${y}`
  }
  const down = b.y > a.y
  const y1 = down ? a.y + NODE.h : a.y
  const y2 = down ? b.y : b.y + NODE.h
  const my = (y1 + y2) / 2
  return `M${a.x + mid + off} ${y1}C${a.x + mid + off} ${my} ${b.x + mid + off} ${my} ${b.x + mid + off} ${y2}`
}

// ---- tasks --------------------------------------------------------------------

const COLUMNS: { title: string; states: SwarmTaskState[] }[] = [
  { title: 'To do', states: ['proposed', 'open'] },
  { title: 'Working', states: ['working'] },
  { title: 'In review', states: ['review'] },
  { title: 'Done', states: ['merged', 'dropped'] },
]

function Tasks({ d, act, busy, can }: { d: SwarmDetail; act: Act; busy: boolean; can: boolean }) {
  const s = d.swarm
  return (
    <section>
      <div className="sw-cols">
        {COLUMNS.map((c) => {
          const list = s.tasks.filter((t) => c.states.includes(t.state))
          return (
            <div key={c.title} className="sw-col">
              <h2 className="sw-col-h">
                {c.title} <span className="seg-count">{list.length}</span>
              </h2>
              {list.map((t) => (
                <TaskCard key={t.id} t={t} d={d} act={act} busy={busy} can={can} />
              ))}
            </div>
          )
        })}
      </div>
      {can && <AddTask d={d} act={act} busy={busy} />}
    </section>
  )
}

function TaskCard({ t, d, act, busy, can }: { t: SwarmTask; d: SwarmDetail; act: Act; busy: boolean; can: boolean }) {
  const agent = d.swarm.agents.findLast((a) => a.role === 'worker' && a.task === t.id && a.owner.id === t.owner?.id)
  const local = agent && t.owner?.id === d.me.id ? d.agents[agent.name] : undefined
  const checker = d.swarm.agents.find((a) => a.role === 'verifier' && a.task === t.id && !a.retired)
  const mine = t.owner?.id === d.me.id
  return (
    <details className={`sw-task ${t.state === 'dropped' ? 'dropped' : ''}`}>
      <summary>
        <span className="sw-task-id muted">{t.id}</span> {t.title}
        <span className="sw-task-meta muted small">
          {checker && `being checked by @${checker.name} · `}
          {t.owner && `${agent ? `@${agent.name} · ` : ''}${handle(t.owner.name)}`}
          {t.pr !== null && ` · PR #${t.pr}`}
          {t.state === 'review' && t.pr === null && d.web && ' · no PR yet'}
          {t.waits_for.length > 0 && `waits for ${t.waits_for.join(', ')}`}
          {t.state === 'proposed' && ' proposed'}
          {t.state === 'dropped' && ' · dropped'}
        </span>
      </summary>
      {t.text && <p className="sw-text">{t.text}</p>}
      {t.files.length > 0 && <p className="small muted">Changes {t.files.join(', ')}</p>}
      {t.branch && <p className="small muted">Branch {t.branch}</p>}
      {t.pr !== null && d.web && (
        <p className="small">
          <a href={`${d.web}/pull/${t.pr}`} target="_blank" rel="noreferrer">
            PR #{t.pr} on GitHub
          </a>
        </p>
      )}
      {t.reason && <p className="small muted">Last given back or dropped: {t.reason}</p>}
      <p className="small muted">
        Added by {handle(t.added_by)} {timeAgo(t.added_at)}
      </p>
      <div className="ag-acts">
        {local && (
          <Link className="btn btn-ghost btn-sm" to={agentLink(local.id)}>
            Open agent
          </Link>
        )}
        {can && mine && t.state === 'working' && (
          <button className="btn btn-ghost btn-sm" disabled={busy} title="Its agent stops; somebody else can take it" onClick={() => void act('release', { task: t.id }, `${t.id} is open again`)}>
            Give back
          </button>
        )}
        {can && (t.state === 'open' || t.state === 'proposed') && (
          <button className="btn btn-ghost btn-sm" disabled={busy} onClick={() => void act('drop', { task: t.id }, `${t.id} dropped`)}>
            Drop
          </button>
        )}
      </div>
    </details>
  )
}

function AddTask({ d, act, busy }: { d: SwarmDetail; act: Act; busy: boolean }) {
  const [title, setTitle] = useState('')
  const [text, setText] = useState('')
  const [files, setFiles] = useState('')
  const [after, setAfter] = useState<string[]>([])
  const open = d.swarm.tasks.filter((t) => t.state !== 'merged' && t.state !== 'dropped')
  const add = async () => {
    const body = { title, text, files: files.split(/[\n,]/).map((f) => f.trim()).filter(Boolean), after }
    if (await act('add', body, 'Task added')) {
      setTitle('')
      setText('')
      setFiles('')
      setAfter([])
    }
  }
  return (
    <form
      className="sw-form"
      onSubmit={(e) => {
        e.preventDefault()
        void add()
      }}
    >
      <label>
        <span className="sw-label">Add a task</span>
        <input value={title} onChange={(e) => setTitle(e.target.value)} placeholder="New client for the v2 API" />
      </label>
      {title.trim() && (
        <>
          <label>
            <span className="sw-label">What to do, in full (optional)</span>
            <textarea rows={3} value={text} onChange={(e) => setText(e.target.value)} />
          </label>
          <label>
            <span className="sw-label">Files or folders it changes, separated by commas; tasks that share some take turns</span>
            <input value={files} onChange={(e) => setFiles(e.target.value)} placeholder="src/billing, docs/billing.md" />
          </label>
          {open.length > 0 && (
            <fieldset>
              <legend className="sw-label">Start only after these are merged</legend>
              {open.map((t) => (
                <label key={t.id} className="sw-check">
                  <input type="checkbox" checked={after.includes(t.id)} onChange={(e) => setAfter((xs) => (e.target.checked ? [...xs, t.id] : xs.filter((x) => x !== t.id)))} />
                  {t.id} {t.title}
                </label>
              ))}
            </fieldset>
          )}
          <div className="ag-acts">
            <button className="btn" disabled={busy}>
              Add task
            </button>
          </div>
        </>
      )}
    </form>
  )
}
