// A safe markdown renderer for agent replies, close to what Claude Code and
// Cursor show: headings, paragraphs, nested bullet / numbered / task lists,
// tables (with alignment), block quotes, rules, fenced code (highlighted,
// with a copy button), `code`, **bold**, *italic*, ~~strike~~, links and
// bare URLs. It builds React elements only, so raw HTML in the text shows
// as text, and only http(s) links become links.
//
// It tolerates half-written input (an open fence, a table still growing),
// since it also renders a reply while it streams in.

import { useEffect, useState, type ReactNode } from 'react'
import { highlightCode } from '../lib/highlight'

// ---- inline ------------------------------------------------------------------

const INLINE = new RegExp(
  [
    /(`+)([^`]|[^`][\s\S]*?[^`])\1(?!`)/.source, // 1,2 code span
    /\*\*(?=\S)([\s\S]+?)(?<=\S)\*\*/.source, // 3 bold
    /(?<![\w])__(?=\S)([\s\S]+?)(?<=\S)__(?![\w])/.source, // 4 bold
    /~~(?=\S)([\s\S]+?)(?<=\S)~~/.source, // 5 strike
    /\*(?=[^\s*])([\s\S]+?)(?<=[^\s*])\*/.source, // 6 italic
    /(?<![\w])_(?=[^\s_])([\s\S]+?)(?<=[^\s_])_(?![\w])/.source, // 7 italic
    /\[([^\]\n]+)\]\(<?([^)\s>]+)>?(?:\s+"[^"]*")?\)/.source, // 8,9 link
    /<(https?:\/\/[^>\s]+)>/.source, // 10 autolink
    /(https?:\/\/[^\s<>()]*[^\s<>().,;:!?'"*_~`])/.source, // 11 bare url
    /\\([\\`*_{}[\]()#+\-.!~|>])/.source, // 12 escape
  ].join('|'),
  'g',
)

const safeUrl = (u: string) => (/^https?:\/\//i.test(u) ? u : null)

const link = (href: string, body: ReactNode, key: string) => (
  <a key={key} href={href} target="_blank" rel="noreferrer noopener">
    {body}
  </a>
)

/** Inline spans of one block's text. */
function inline(text: string, key: string): ReactNode[] {
  const out: ReactNode[] = []
  const re = new RegExp(INLINE.source, 'g')
  let last = 0
  let i = 0
  for (let m = re.exec(text); m; m = re.exec(text)) {
    if (m.index > last) out.push(text.slice(last, m.index))
    const k = `${key}-${i++}`
    if (m[2] !== undefined) out.push(<code key={k}>{m[2].replace(/^ (.*) $/s, '$1')}</code>)
    else if (m[3] !== undefined) out.push(<strong key={k}>{inline(m[3], k)}</strong>)
    else if (m[4] !== undefined) out.push(<strong key={k}>{inline(m[4], k)}</strong>)
    else if (m[5] !== undefined) out.push(<del key={k}>{inline(m[5], k)}</del>)
    else if (m[6] !== undefined) out.push(<em key={k}>{inline(m[6], k)}</em>)
    else if (m[7] !== undefined) out.push(<em key={k}>{inline(m[7], k)}</em>)
    else if (m[9] !== undefined) {
      const href = safeUrl(m[9])
      out.push(href ? link(href, inline(m[8]!, k), k) : m[0])
    } else if (m[10] !== undefined) out.push(link(m[10], m[10], k))
    else if (m[11] !== undefined) out.push(link(m[11], m[11], k))
    else if (m[12] !== undefined) out.push(m[12])
    else out.push(m[0])
    last = m.index + m[0].length
  }
  if (last < text.length) out.push(text.slice(last))
  return out
}

/** Lines joined with <br>, each with its inline spans. */
function lines(ls: string[], key: string): ReactNode[] {
  return ls.flatMap((l, i) => {
    const spans = inline(l.trim(), `${key}-${i}`)
    return i ? [<br key={`${key}-br${i}`} />, ...spans] : spans
  })
}

// ---- blocks ------------------------------------------------------------------

const FENCE = /^ {0,3}(`{3,}|~{3,})\s*([\w+#.-]*)/
const HEADING = /^ {0,3}(#{1,6})\s+(.*?)\s*#*\s*$/
const RULE = /^ {0,3}([-*_])(\s*\1){2,}\s*$/
const QUOTE = /^ {0,3}> ?/
const ITEM = /^(\s*)([-*+]|\d{1,9}[.)])(\s+|$)/
const TABLE_SEP = /^\s*\|?\s*:?-+:?\s*(\|\s*:?-+:?\s*)*\|?\s*$/

const indentOf = (l: string) => l.replace(/\t/g, '    ').match(/^ */)![0].length
const blank = (l: string | undefined) => l === undefined || l.trim() === ''

/** The cells of one table row; `|` inside `code` or escaped does not split. */
function cells(row: string): string[] {
  let s = row.trim()
  if (s.startsWith('|')) s = s.slice(1)
  if (s.endsWith('|') && !s.endsWith('\\|')) s = s.slice(0, -1)
  const out: string[] = []
  let cur = ''
  let tick = false
  for (let i = 0; i < s.length; i++) {
    const c = s[i]!
    if (c === '\\' && s[i + 1] === '|') {
      cur += '|'
      i++
    } else if (c === '`') {
      tick = !tick
      cur += c
    } else if (c === '|' && !tick) {
      out.push(cur.trim())
      cur = ''
    } else cur += c
  }
  out.push(cur.trim())
  return out
}

const isTableStart = (src: string[], i: number) =>
  (src[i] ?? '').includes('|') && TABLE_SEP.test(src[i + 1] ?? '') && (src[i + 1] ?? '').includes('-')

/** Starts a block other than a paragraph line. */
const startsBlock = (src: string[], i: number) => {
  const l = src[i] ?? ''
  return FENCE.test(l) || HEADING.test(l) || RULE.test(l) || QUOTE.test(l) || ITEM.test(l) || isTableStart(src, i)
}

export function CodeBlock({ code, lang }: { code: string; lang: string }) {
  const [html, setHtml] = useState<{ code: string; html: string } | null>(null)
  const [copied, setCopied] = useState(false)
  useEffect(() => {
    if (!lang) return
    let live = true
    void highlightCode(code, lang).then((h) => live && h !== null && setHtml({ code, html: h }))
    return () => {
      live = false
    }
  }, [code, lang])
  const copy = () => {
    void navigator.clipboard?.writeText(code).then(() => {
      setCopied(true)
      window.setTimeout(() => setCopied(false), 1200)
    })
  }
  return (
    <div className="md-codebox">
      <div className="md-code-bar">
        <span>{lang}</span>
        <button type="button" className="md-copy" onClick={copy} title="Copy">
          {copied ? 'Copied' : 'Copy'}
        </button>
      </div>
      <pre className="md-code hljs-scope">
        {html && html.code === code ? (
          // highlight.js escapes the text; its output is only spans.
          <code className="hljs" dangerouslySetInnerHTML={{ __html: html.html }} />
        ) : (
          <code>{code}</code>
        )}
      </pre>
    </div>
  )
}

/** Render `src` (lines) as blocks. Recursive for quotes and list items. */
function blocks(src: string[], key: string, tight = false): ReactNode[] {
  const out: ReactNode[] = []
  let i = 0
  while (i < src.length) {
    const k = `${key}.${out.length}`
    const l = src[i]!
    if (blank(l)) {
      i++
      continue
    }
    const fence = FENCE.exec(l)
    if (fence) {
      const mark = fence[1]!
      const ind = indentOf(l)
      const body: string[] = []
      i++
      while (i < src.length && !new RegExp(`^ {0,3}${mark[0] === '`' ? '`' : '~'}{${mark.length},}\\s*$`).test(src[i]!)) {
        body.push(src[i]!.replace(new RegExp(`^ {0,${ind}}`), ''))
        i++
      }
      i++ // the closing fence (or past the end while it streams)
      out.push(<CodeBlock key={k} code={body.join('\n')} lang={(fence[2] ?? '').toLowerCase()} />)
      continue
    }
    const h = HEADING.exec(l)
    if (h) {
      const level = h[1]!.length
      const Tag = (['h3', 'h4', 'h5', 'h6', 'h6', 'h6'] as const)[level - 1]!
      out.push(
        <Tag key={k} className={`md-h md-h${level}`}>
          {inline(h[2]!, k)}
        </Tag>,
      )
      i++
      continue
    }
    if (RULE.test(l)) {
      out.push(<hr key={k} />)
      i++
      continue
    }
    if (QUOTE.test(l)) {
      const body: string[] = []
      while (i < src.length && !blank(src[i]) && (QUOTE.test(src[i]!) || !startsBlock(src, i))) {
        body.push(src[i]!.replace(QUOTE, ''))
        i++
      }
      out.push(<blockquote key={k}>{blocks(body, k)}</blockquote>)
      continue
    }
    if (isTableStart(src, i)) {
      const head = cells(l)
      const align = cells(src[i + 1]!).map((c) => (c.startsWith(':') && c.endsWith(':') ? 'center' : c.endsWith(':') ? 'right' : c.startsWith(':') ? 'left' : undefined))
      i += 2
      const rows: string[][] = []
      while (i < src.length && !blank(src[i]) && src[i]!.includes('|')) rows.push(cells(src[i++]!))
      out.push(
        <div key={k} className="md-table">
          <table>
            <thead>
              <tr>
                {head.map((c, j) => (
                  <th key={j} style={{ textAlign: align[j] }}>
                    {inline(c, `${k}h${j}`)}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {rows.map((r, ri) => (
                <tr key={ri}>
                  {head.map((_, j) => (
                    <td key={j} style={{ textAlign: align[j] }}>
                      {inline(r[j] ?? '', `${k}r${ri}c${j}`)}
                    </td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        </div>,
      )
      continue
    }
    const item = ITEM.exec(l)
    if (item) {
      const base = indentOf(item[1]!)
      const ordered = /\d/.test(item[2]!)
      const start = ordered ? parseInt(item[2]!, 10) : 1
      const items: { lines: string[]; gapAfter: boolean }[] = []
      let loose = false
      while (i < src.length) {
        const cur = src[i]!
        const m = ITEM.exec(cur)
        if (!m || indentOf(m[1]!) !== base || /\d/.test(m[2]!) !== ordered) break
        const off = indentOf(m[1]!) + m[2]!.length + Math.min(Math.max(m[3]!.length, 1), 4)
        const body = [cur.slice(m[0].length)]
        i++
        // The item's own lines: indented past the marker, or lazy
        // continuations of its paragraph, across blank lines when the
        // next line is still indented.
        while (i < src.length) {
          const n = src[i]!
          if (blank(n)) {
            let j = i
            while (j < src.length && blank(src[j])) j++
            if (j < src.length && indentOf(src[j]!) >= off) {
              for (; i < j; i++) body.push('')
              continue
            }
            break
          }
          if (indentOf(n) >= off) body.push(n.replace(/\t/g, '    ').slice(off))
          else if (indentOf(n) > base && ITEM.test(n)) body.push(n.replace(/\t/g, '    ').slice(Math.min(indentOf(n), off)))
          else if (!startsBlock(src, i) && !blank(body[body.length - 1])) body.push(n)
          else break
          i++
        }
        let gap = false
        if (blank(src[i]) && i < src.length) {
          let j = i
          while (j < src.length && blank(src[j])) j++
          const nm = ITEM.exec(src[j] ?? '')
          if (nm && indentOf(nm[1]!) === base) {
            gap = true
            loose = true
            i = j
          }
        }
        if (body.slice(1).some((b, bi) => blank(b) && !blank(body[bi + 2]) && !ITEM.test(body[bi + 2] ?? ''))) loose = true
        items.push({ lines: body, gapAfter: gap })
      }
      const lis = items.map((it, j) => {
        const task = /^\[([ xX])\]\s+/.exec(it.lines[0] ?? '')
        const ls = task ? [it.lines[0]!.slice(task[0].length), ...it.lines.slice(1)] : it.lines
        return (
          <li key={j} className={task ? 'md-task' : undefined}>
            {task && <input type="checkbox" checked={task[1] !== ' '} readOnly disabled />}
            {blocks(ls, `${k}-${j}`, !loose)}
          </li>
        )
      })
      out.push(
        ordered ? (
          <ol key={k} start={start === 1 ? undefined : start}>
            {lis}
          </ol>
        ) : (
          <ul key={k}>{lis}</ul>
        ),
      )
      continue
    }
    const para: string[] = []
    while (i < src.length && !blank(src[i]) && (para.length === 0 || !startsBlock(src, i))) para.push(src[i++]!)
    out.push(tight ? <span key={k} className="md-tight">{lines(para, k)}</span> : <p key={k}>{lines(para, k)}</p>)
  }
  return out
}

export function Markdown({ text, className }: { text: string; className?: string }) {
  const src = text.replace(/\r\n?/g, '\n').split('\n')
  return <div className={`md ${className ?? ''}`}>{blocks(src, 'b')}</div>
}
