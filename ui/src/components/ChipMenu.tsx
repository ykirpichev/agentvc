// A small chip that opens a menu, like the model and mode pickers under the
// prompt box of Cursor, Claude Code and Codex: the current choice as the
// label, a checkmark on it in the menu, one line of detail per item.

import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react'
import { Icon, type IconName } from './Icon'
import './chipMenu.css'

export type MenuEntry =
  | { kind: 'header'; text: string }
  | { kind: 'sep' }
  | {
      kind?: 'item'
      key: string
      label: ReactNode
      detail?: ReactNode
      checked?: boolean
      /** A toggle (checkbox) rather than one of a group (radio). */
      toggle?: boolean
      title?: string
      /** Shown dimmed and skipped by the arrow keys; its title still shows on hover. */
      disabled?: boolean
      /** `warn`: something the person should fix, e.g. "Not signed in". */
      tone?: 'warn'
      /** Picking it leaves the menu open, e.g. "Refresh model list". */
      keepOpen?: boolean
      /** The menu opens scrolled to this one, with focus on it (else on the first checked one). */
      anchor?: boolean
      onSelect?: () => void
    }
  /** A row of small choices of one group, e.g. effort levels: "Effort  Default Low Med High". */
  | {
      kind: 'segments'
      key: string
      label: ReactNode
      title?: string
      options: { key: string; label: ReactNode; title?: string; checked?: boolean; onSelect: () => void }[]
    }

/** Room kept between the menu and the window's edge, in px. */
const EDGE = 8
/** The tallest a menu gets: most of the window, but not a wall of rows. */
const maxHeight = () => Math.min(window.innerHeight * 0.7, 520)

const ITEMS = '[role^="menuitem"]:not([aria-disabled="true"])'

export function ChipMenu({
  icon,
  label,
  ariaLabel,
  title,
  entries,
  disabled,
}: {
  icon?: IconName
  label: ReactNode
  /** What the chip picks, for screen readers: "Model", "Permissions". */
  ariaLabel: string
  title?: string
  entries: MenuEntry[]
  disabled?: boolean
}) {
  const [open, setOpen] = useState(false)
  const box = useRef<HTMLSpanElement>(null)
  const menu = useRef<HTMLDivElement>(null)
  const chip = useRef<HTMLButtonElement>(null)

  useEffect(() => {
    if (!open) return
    const away = (e: MouseEvent) => {
      if (box.current && !box.current.contains(e.target as Node)) setOpen(false)
    }
    document.addEventListener('mousedown', away)
    return () => document.removeEventListener('mousedown', away)
  }, [open])

  // Before it paints: fit the menu in the window (upward when there's more
  // room above), then scroll to the current choice and focus it so arrows
  // and Enter work at once, like a native picker.
  useLayoutEffect(() => {
    const pop = menu.current
    const at = box.current?.getBoundingClientRect()
    if (!open || !pop || !at) return
    const below = window.innerHeight - at.bottom - EDGE
    const above = at.top - EDGE
    const up = pop.scrollHeight > below && above > below
    pop.classList.toggle('up', up)
    pop.style.maxHeight = `${Math.max(120, Math.min(maxHeight(), up ? above : below))}px`
    const over = at.left + pop.offsetWidth - (window.innerWidth - EDGE)
    pop.style.left = over > 0 ? `${-Math.min(over, at.left - EDGE)}px` : ''
    const items = [...pop.querySelectorAll<HTMLElement>(ITEMS)]
    const target =
      items.find((i) => i.dataset.anchor === 'true') ??
      items.find((i) => i.getAttribute('aria-checked') === 'true' && i.getAttribute('role') === 'menuitemradio') ??
      items[0]
    if (!target) return
    target.focus({ preventScroll: true })
    const row = target.closest<HTMLElement>('.cm-seg') ?? target
    if (row.offsetTop + row.offsetHeight > pop.clientHeight) pop.scrollTop = row.offsetTop - (pop.clientHeight - row.offsetHeight) / 2
  }, [open])

  const close = () => {
    setOpen(false)
    chip.current?.focus()
  }
  const onKey = (e: React.KeyboardEvent) => {
    const items = [...(menu.current?.querySelectorAll<HTMLElement>(ITEMS) ?? [])]
    const at = items.indexOf(document.activeElement as HTMLElement)
    const go = (i: number) => items[(i + items.length) % items.length]?.focus()
    if (e.key === 'ArrowDown' || e.key === 'ArrowRight') go(at + 1)
    else if (e.key === 'ArrowUp' || e.key === 'ArrowLeft') go(at - 1)
    else if (e.key === 'Home') go(0)
    else if (e.key === 'End') go(items.length - 1)
    else if (e.key === 'Escape' || e.key === 'Tab') {
      if (e.key === 'Escape') e.stopPropagation()
      close()
      if (e.key === 'Tab') return
    } else return
    e.preventDefault()
  }

  return (
    <span className="cm-menu" ref={box}>
      <button
        ref={chip}
        type="button"
        className={`cm-chip${open ? ' open' : ''}`}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-label={`${ariaLabel}: ${typeof label === 'string' ? label : ''}`.replace(/: $/, '')}
        title={title}
        disabled={disabled}
        onClick={() => setOpen((o) => !o)}
        onKeyDown={(e) => {
          if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
            e.preventDefault()
            setOpen(true)
          }
        }}
      >
        {icon && <Icon name={icon} size={13} />}
        <span className="cm-label">{label}</span>
        <Icon name="down" size={12} className="cm-caret" />
      </button>
      {open && (
        <div className="cm-pop" role="menu" aria-label={ariaLabel} ref={menu} onKeyDown={onKey}>
          {entries.map((x, i) => {
            if (x.kind === 'header')
              return (
                <div key={`h${i}`} className="cm-head" role="presentation">
                  {x.text}
                </div>
              )
            if (x.kind === 'sep') return <div key={`s${i}`} className="cm-sep" role="separator" />
            if (x.kind === 'segments')
              return (
                <div key={x.key} className="cm-seg" role="group" aria-label={typeof x.label === 'string' ? x.label : undefined} title={x.title}>
                  <span className="cm-seg-label">{x.label}</span>
                  <span className="cm-seg-opts">
                    {x.options.map((o) => (
                      <button
                        key={o.key}
                        type="button"
                        role="menuitemradio"
                        aria-checked={!!o.checked}
                        className={`cm-seg-opt${o.checked ? ' on' : ''}`}
                        title={o.title}
                        tabIndex={-1}
                        onClick={() => o.onSelect()}
                      >
                        {o.label}
                      </button>
                    ))}
                  </span>
                </div>
              )
            return (
              <button
                key={x.key}
                type="button"
                role={x.toggle ? 'menuitemcheckbox' : 'menuitemradio'}
                aria-checked={!!x.checked}
                aria-disabled={x.disabled || undefined}
                data-anchor={x.anchor || undefined}
                className={`cm-item${x.checked ? ' on' : ''}${x.disabled ? ' off' : ''}${x.tone ? ` ${x.tone}` : ''}`}
                title={x.title}
                tabIndex={-1}
                onClick={() => {
                  if (x.disabled) return
                  x.onSelect?.()
                  if (!x.keepOpen) close()
                }}
              >
                <span className="cm-tick">{x.checked ? <Icon name="check" size={13} /> : x.tone === 'warn' ? <Icon name="warn" size={13} /> : null}</span>
                <span className="cm-item-label">{x.label}</span>
                {x.detail && <span className="cm-item-detail">{x.detail}</span>}
              </button>
            )
          })}
        </div>
      )}
    </span>
  )
}
