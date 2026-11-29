// "Browse code" for a branch, workspace, agent or version. In a browser it
// opens the built-in Code tab; inside VS Code / Cursor the editor itself is
// the code browser: files on this machine open as their folder (this
// window's in the Explorer, another in a new window), anything else as a
// read-only Code view in agentvc's own side bar (integrations/vscode/src/browse.ts).

import { Link } from 'react-router'
import { editorBrowseLabel, inEditor, isHostFolder } from '../core/editor'
import { toHost } from '../core/embed'
import { codeLink } from '../core/links'

export function BrowseCode({
  codeRef,
  folder,
  label = 'Browse code',
  title,
}: {
  /** The ref the Code tab and the editor's code view read: `branch:ws/name`, `agent:id`, `aN`, … */
  codeRef: string
  /** The ref's files as a folder on this machine, when they are checked out there. */
  folder?: string
  /** The link text in a browser. */
  label?: string
  title?: string
}) {
  if (!inEditor)
    return (
      <Link className="rv-code-link" to={codeLink(codeRef)} title={title}>
        {label}
      </Link>
    )
  const text = editorBrowseLabel(folder)
  const tip = folder
    ? isHostFolder(folder)
      ? `Show ${folder} in the Explorer (a Back to agentvc button brings you back)`
      : `Open ${folder} in a new editor window`
    : 'Browse every file in the agentvc side bar, read-only, changes marked'
  return (
    <button type="button" className="link-btn rv-code-link" title={tip} onClick={() => toHost({ type: 'agentvc.browse', ref: codeRef, folder })}>
      {text}
    </button>
  )
}
