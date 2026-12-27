// The swarms that are going on, above the stack in the sidebar.

import { NavLink } from 'react-router'
import { api } from '../api/client'
import { useResource } from '../api/useResource'
import { swarmLink } from '../core/swarm'
import { Icon } from './Icon'
import '../pages/swarm.css'

export function SwarmLinks() {
  const { data } = useResource('swarms', api.swarms)
  // Nothing to share one on: no entry that leads nowhere.
  if (!data?.me) return null
  const open = data.swarms.filter((s) => !s.closed)
  return (
    <nav className="sw-links" aria-label="Swarms">
      <NavLink to="/swarm" end className="sw-link">
        <Icon name="comment" size={14} />
        <span>Swarms</span>
      </NavLink>
      {open.slice(0, 4).map((s) => (
        <NavLink key={s.id} to={swarmLink(s.id)} className="sw-link sw-link-one" title={s.goal}>
          <span className="sw-link-goal">{s.goal}</span>
          {s.needs_you > 0 ? (
            <span className="ag-count sw-need" title="Waits for you">
              {s.needs_you}
            </span>
          ) : (
            <span className="muted sw-link-n">
              {s.merged}/{s.tasks}
            </span>
          )}
        </NavLink>
      ))}
    </nav>
  )
}
