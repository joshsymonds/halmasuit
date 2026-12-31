import {test} from 'node:test'
import assert from 'node:assert/strict'
import './journey.js'

const {create, active, frame, record, retime, actions, warnings} = globalThis.Journey

test('retry stays in the same prompt and unlock restores the same windows', () => {
  const project = create()
  const now = () => frame(active(project))
  assert.equal(now().state, 'greeter')
  assert.throws(() => record(project, 'lock'))
  record(project, 'retry')
  assert.equal(now().state, 'greeter')
  assert.equal(now().failures, 1)
  record(project, 'login')
  const desktop = now()
  assert.equal(desktop.state, 'desktop')
  record(project, 'lock')
  assert.equal(now().state, 'locked')
  record(project, 'retry')
  assert.equal(now().session, desktop.session)
  record(project, 'unlock')
  assert.equal(now().session, desktop.session)
  assert.equal(now().state, 'desktop')
  assert.equal(now().failures, 0)
  record(project, 'logout')
  record(project, 'login')
  assert.notEqual(now().session, desktop.session)
  record(project, 'shutdown')
  assert.deepEqual(actions(now().state), [])
})

test('an alternate recording preserves both the original future and every earlier millisecond', () => {
  const project = create()
  const main = active(project)
  const original = structuredClone(main)
  record(project, 'retry')
  const fork = active(project)
  assert.notEqual(fork, main)
  assert.deepEqual(main, original)
  for (let ms = 0; ms < main.cursor; ms++) {
    assert.deepEqual(frame(fork, ms), frame(main, ms))
  }
  assert.notDeepEqual(frame(fork, main.cursor), frame(main))
  const last = fork.events.length - 1
  retime(fork, last, 8421)
  assert.equal(frame(fork, 8420).failures, 0)
  assert.equal(frame(fork, 8421).failures, 1)
  assert.throws(() => retime(fork, last, 1))
  assert.deepEqual(main, original)
  assert.deepEqual(JSON.parse(JSON.stringify(project)), project)
})

test('entry and resume are separate edits sharing a runtime event', () => {
  const project = create()
  assert.deepEqual(warnings(project), [])
  project.turns.unlock = 700
  assert.ok(warnings(project).some(s => s.includes('Desktop')))
  project.turns.login = 700
  assert.deepEqual(warnings(project), [])
  project.targets.locked = 'solid'
  assert.ok(warnings(project).some(s => s.includes('solid')))
})
