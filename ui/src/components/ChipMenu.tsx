// A small chip that opens a menu, like the model and mode pickers under the
// prompt box of Cursor, Claude Code and Codex: the current choice as the
// label, a checkmark on it in the menu, one line of detail per item.

import { useEffect, useRef, useState, type ReactNode } from 'react'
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
      onSelect: () => void
    }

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
    // Focus the checked item (or the first) so arrows and Enter work at once.
    const items = [...(menu.current?.querySelectorAll<HTMLElement>('[role^="menuitem"]') ?? [])]
    ;(items.find((i) => i.getAttribute('aria-checked') === 'true' && i.getAttribute('role') === 'menuitemradio') ?? items[0])?.focus()
    return () => document.removeEventListener('mousedown', away)
  }, [open])

  const close = () => {
    setOpen(false)
    chip.current?.focus()
  }
  const onKey = (e: React.KeyboardEvent) => {
    const items = [...(menu.current?.querySelectorAll<HTMLElement>('[role^="menuitem"]') ?? [])]
    const at = items.indexOf(document.activeElement as HTMLElement)
    const go = (i: number) => items[(i + items.length) % items.length]?.focus()
    if (e.key === 'ArrowDown') go(at + 1)
    else if (e.key === 'ArrowUp') go(at - 1)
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
            return (
              <button
                key={x.key}
                type="button"
                role={x.toggle ? 'menuitemcheckbox' : 'menuitemradio'}
                aria-checked={!!x.checked}
                className={`cm-item${x.checked ? ' on' : ''}`}
                title={x.title}
                tabIndex={-1}
                onClick={() => {
                  x.onSelect()
                  close()
                }}
              >
                <span className="cm-tick">{x.checked && <Icon name="check" size={13} />}</span>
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
