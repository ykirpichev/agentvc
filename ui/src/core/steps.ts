// Agent steps in words a person reads: paths in the agent's worktree
// shortened, and the files a command mentions.

/** `text` with the agent's worktree left out of paths: `cd <wt> && ` and `<wt>/`. */
export function shortenPaths(text: string, worktree: string): string {
  if (!worktree) return text
  const wt = worktree.replace(/\\/g, '/').replace(/\/+$/, '')
  const esc = wt.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
  return text
    .replace(new RegExp(`(^|\\n|\\s)cd\\s+["']?${esc}["']?\\s*(&&|;)\\s*`, 'g'), '$1')
    .replace(new RegExp(`${esc}/`, 'g'), '')
    .replace(new RegExp(`${esc}(?=$|[\\s"'])`, 'g'), '.')
}

const PATH_RE = /(?:^|[\s'"=>(<:])((?:\.{0,2}\/)?[\w@+.-]+(?:\/[\w@+.-]+)*\.[A-Za-z][A-Za-z0-9]{0,7})(?=$|[\s'";|)&,:>])/g

/** Relative file paths a command mentions (`artifacts/x/probe12.log`, `scripts/run.py`). */
export function mentionedFiles(text: string): string[] {
  const out = new Set<string>()
  for (const m of text.matchAll(PATH_RE)) {
    const p = m[1]!.replace(/^\.\//, '')
    // Not a URL, an absolute path outside the worktree, a number or a flag.
    if (p.startsWith('/') || p.startsWith('-') || /^\d+(\.\d+)+$/.test(p) || /^[\w-]+\.(com|org|io|net)$/.test(p)) continue
    out.add(p)
  }
  return [...out].slice(0, 12)
}
