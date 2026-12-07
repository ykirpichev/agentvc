import * as assert from 'node:assert/strict'
import { machineLabel, remoteHost, resolveBinary, resolveDaemon, parseVersion, staleDaemon } from '../../src/setup'

const fs = (...files: string[]) => (f: string) => files.includes(f)

describe('setup', () => {
  it('finds a bare name on PATH first', () => {
    const exists = fs('/usr/bin/agentvc', '/h/.local/bin/agentvc')
    assert.equal(resolveBinary('agentvc', { PATH: '/bin:/usr/bin', HOME: '/h', platform: 'linux', exists }), '/usr/bin/agentvc')
  })

  it('falls back to ~/.local/bin when PATH misses it (Remote-SSH, dock launches)', () => {
    const exists = fs('/h/.local/bin/agentvc')
    assert.equal(resolveBinary('agentvc', { PATH: '/usr/bin', HOME: '/h', platform: 'linux', exists }), '/h/.local/bin/agentvc')
  })

  it('uses an explicit cliPath as is, expanding ~', () => {
    const exists = fs('/opt/x/agentvc', '/h/bin/agentvc')
    const env = { PATH: '', HOME: '/h', platform: 'linux' as const, exists }
    assert.equal(resolveBinary('/opt/x/agentvc', env), '/opt/x/agentvc')
    assert.equal(resolveBinary('~/bin/agentvc', env), '/h/bin/agentvc')
    assert.equal(resolveBinary('/missing/agentvc', env), undefined)
  })

  it('reports a missing CLI', () => {
    assert.equal(resolveBinary('agentvc', { PATH: '/usr/bin', HOME: '/h', platform: 'linux', exists: fs() }), undefined)
  })

  it('finds agentvcd next to the CLI', () => {
    const exists = fs('/opt/x/agentvc', '/opt/x/agentvcd')
    assert.equal(resolveDaemon('agentvcd', '/opt/x/agentvc', { PATH: '', HOME: '/h', platform: 'linux', exists }), '/opt/x/agentvcd')
  })

  it('reads the host of a remote folder', () => {
    assert.equal(remoteHost('ssh-remote+spark'), 'spark')
    const hex = Buffer.from(JSON.stringify({ hostName: 'spark' })).toString('hex')
    assert.equal(remoteHost(`ssh-remote+${hex}`), 'spark')
  })

  it('names the machine the panel talks about', () => {
    assert.equal(machineLabel(undefined, 'mac'), 'this computer')
    assert.equal(machineLabel('ssh-remote', 'spark'), 'spark')
    assert.equal(machineLabel('dev-container', 'abc123'), 'this container')
  })

  it('reads the version out of --version', () => {
    assert.equal(parseVersion('agentvcd 0.2.13\n'), '0.2.13')
    assert.equal(parseVersion('agentvcd 1.0.0-rc.1'), '1.0.0-rc.1')
    assert.equal(parseVersion('agentvcd'), undefined)
  })

  it('calls a daemon stale only when it is older than the installed one', () => {
    assert.equal(staleDaemon('0.2.9', '0.2.13'), true)
    assert.equal(staleDaemon(undefined, '0.2.13'), true)
    assert.equal(staleDaemon('0.2.13', '0.2.13'), false)
    assert.equal(staleDaemon('0.3.0', '0.2.13'), false)
    assert.equal(staleDaemon('0.2.9', undefined), false)
    assert.equal(staleDaemon('cli', '0.2.13'), false)
  })
})
