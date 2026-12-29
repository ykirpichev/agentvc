// The one next step to ship a stacked branch, for the branch page's
// "Commit · Submit for review · Merge" box. Pure, so every surface says the
// same thing for the same state.

import type { AutoMerge, WorkspaceInfo, WsBranch } from '../api/types'

export type ShipStage = 'commit' | 'review' | 'merge'

export type ShipStep =
  /** Edits in the folder that are not committed yet. */
  | { kind: 'commit'; count: number; files: string[] }
  /** Its parent moved; Sync / Restack first. */
  | { kind: 'restack' }
  /** Not on GitHub yet: Submit opens a PR for it and for each branch below without one. */
  | { kind: 'submit'; branches: string[]; above: string[] }
  /** Has a PR, but local commits are not pushed. `above`: branches stacked on it with open PRs, restacked and pushed with it. */
  | { kind: 'push'; branches: string[]; above: string[] }
  /** A PR in the way is a draft. */
  | { kind: 'draft'; branch: string; number: number }
  /** Checks still run on a PR in the way. */
  | { kind: 'wait'; branch: string; number: number }
  /** Failing checks, requested changes or a conflict on a PR in the way. */
  | { kind: 'fix'; branch: string; number: number; why: string }
  /** Ready: Merge lands `chain` (bottom first); `above` moves onto the trunk. */
  | { kind: 'merge'; chain: string[]; above: string[] }
  | { kind: 'merged'; number: number }

/** `b` and the branches of its workspace below it, bottom first. */
export function chainOf(w: WorkspaceInfo, b: WsBranch): WsBranch[] {
  const out: WsBranch[] = []
  for (let at: WsBranch | undefined = b; at; at = w.branches.find((x) => x.name === at?.parent)) out.unshift(at)
  return out
}

/** Every branch stacked above `b` in its workspace. */
export function aboveOf(w: WorkspaceInfo, b: WsBranch): string[] {
  const out: string[] = []
  const todo = [...b.children]
  while (todo.length) {
    const n = todo.shift()!
    if (out.includes(n)) continue
    out.push(n)
    todo.push(...(w.branches.find((x) => x.name === n)?.children ?? []))
  }
  return out
}

/** The branches above `b` with an open PR: Push / Submit restacks and pushes them with it. */
export function openAbove(w: WorkspaceInfo, b: WsBranch): string[] {
  return aboveOf(w, b).filter((n) => {
    const x = w.branches.find((y) => y.name === n)
    return !!x && open(x)
  })
}

/** "Then s2 and s3 above it are restacked onto it and pushed, so their PRs stay current." */
export function aboveText(above: string[]): string {
  if (!above.length) return ''
  const names = above.length === 1 ? above[0] : `${above.slice(0, -1).join(', ')} and ${above[above.length - 1]}`
  return ` ${names} above it ${above.length === 1 ? 'is' : 'are'} restacked onto it and pushed too, so ${above.length === 1 ? 'its PR stays' : 'their PRs stay'} current.`
}

const open = (b: WsBranch) => !!b.pr && b.pr.state !== 'merged' && b.pr.state !== 'closed'
/** Local commits not on its PR: it was pushed, but not this tip. */
export const unpushed = (b: WsBranch) => open(b) && !!b.tip && !!b.pushed && b.pushed !== b.tip

/** Uncommitted edits that belong to `b`: it is checked out in its folder. */
export function uncommittedOn(w: WorkspaceInfo, b: WsBranch | null): number {
  if (w.kind === 'remote' || !(w.uncommitted_count ?? 0)) return 0
  const onTrunk = !w.current || w.current === w.trunk || w.current === w.trunk.replace(/^origin\//, '')
  if (b === null) return onTrunk ? (w.uncommitted_count ?? 0) : 0
  return b.current ? (w.uncommitted_count ?? 0) : 0
}

export function shipStep(w: WorkspaceInfo, b: WsBranch): ShipStep {
  if (b.pr?.state === 'merged') return { kind: 'merged', number: b.pr.number }
  const n = uncommittedOn(w, b)
  if (n > 0) return { kind: 'commit', count: n, files: w.uncommitted ?? [] }
  const chain = chainOf(w, b)
  if (chain.some((x) => x.needs_restack)) return { kind: 'restack' }
  const noPr = chain.filter((x) => !open(x)).map((x) => x.name)
  if (noPr.length) return { kind: 'submit', branches: noPr, above: openAbove(w, b) }
  const behind = chain.filter(unpushed).map((x) => x.name)
  if (behind.length) return { kind: 'push', branches: behind, above: openAbove(w, b) }
  for (const x of chain) {
    const pr = x.pr!
    if (pr.state === 'draft') return { kind: 'draft', branch: x.name, number: pr.number }
    const st = pr.status
    if (!st) continue
    if (st.checks === 'fail') return { kind: 'fix', branch: x.name, number: pr.number, why: st.failing?.length ? `checks fail: ${st.failing.join(', ')}` : 'checks fail' }
    if (st.review === 'changes_requested') return { kind: 'fix', branch: x.name, number: pr.number, why: 'changes were requested' }
    if (st.mergeable === false || st.mergeable_state === 'dirty') return { kind: 'fix', branch: x.name, number: pr.number, why: `it conflicts with its base; Sync, then Push` }
    if (st.checks === 'pending') return { kind: 'wait', branch: x.name, number: pr.number }
  }
  return { kind: 'merge', chain: chain.map((x) => x.name), above: aboveOf(w, b) }
}

/** Which of the three stages a step belongs to. */
export function stageOf(s: ShipStep): ShipStage {
  switch (s.kind) {
    case 'commit':
      return 'commit'
    case 'restack':
    case 'submit':
    case 'push':
      return 'review'
    default:
      return 'merge'
  }
}

/** A branch name from a commit message: `Fix the parser` -> `fix-the-parser`. */
export function branchFromMessage(message: string): string {
  return message
    .split('\n')[0]!
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 40)
    .replace(/-+$/g, '')
}

/** The merge asked for ahead of time that `b` is part of. */
export function autoMergeOf(w: WorkspaceInfo, b: WsBranch): AutoMerge | undefined {
  const all = (w.auto_merge ?? []).filter((a) => a.branch === b.name || b.name in a.pins)
  return all.find((a) => a.branch === b.name) ?? all[0]
}

const WAITS: Record<string, string> = {
  checks_pending: 'waiting for the checks',
  checks_failed: 'checks fail',
  changes_requested: 'changes were requested',
  blocked: 'waiting for a required review or check',
  pr_draft: 'still a draft',
  merge_pending: 'GitHub is merging it',
}

/** "Merges by itself when ready. Now: PR #12 of api, waiting for the checks." */
export function autoMergeText(a: AutoMerge, b: WsBranch): string {
  const s = a.stopped ?? a.waiting
  const pr = s ? `${s.number ? `PR #${s.number} of ` : ''}${s.branch}` : ''
  if (a.stopped) return `The merge you asked for stopped at ${pr}: ${a.stopped.message}`
  const what = a.branch === b.name ? 'Merges by itself when ready.' : `Merges by itself when ready, with ${a.branch} above it.`
  return s ? `${what} Now: ${pr}, ${WAITS[s.code] ?? s.message}.` : what
}

/** What Merge does, before it does it. */
export function mergeText(chain: string[], above: string[], trunk: string): string {
  const first = chain.length > 1 ? `Merges ${chain.join(', then ')} into ${trunk} on GitHub, bottom first.` : `Merges ${chain[0]} into ${trunk} on GitHub.`
  if (!above.length) return first
  return `${first} Then ${above.join(', ')} move${above.length === 1 ? 's' : ''} onto the new ${trunk}, ${above.length === 1 ? 'its PR is' : 'their PRs are'} pushed again and retargeted, so ${above.length === 1 ? 'it shows' : 'each shows'} only its own change.`
}
