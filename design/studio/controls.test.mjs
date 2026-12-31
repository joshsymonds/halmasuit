// Run with node --test design/studio/controls.test.mjs
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {readFileSync} from 'node:fs'
import {controls} from './controls.js'

const manifest = JSON.parse(readFileSync(new URL('../../hexrain/controls.json', import.meta.url)))
const phases = Object.keys(manifest.controls.stage.phaseDefaults)

test('preserve preset precision, storage units and per-phase timing', () => {
  const model = controls(manifest, phases)
  const run = line => JSON.parse(model.command(line))
  assert.deepEqual(run('describe hexrain --json'), manifest)
  assert.equal(run('get frontSunStrength').value, 1.29)
  run('set frontSunCount 6')
  run('set frontSunCount 2 --phase lock --delay-ms 99 --easing linear')
  assert.equal(run('set frontSunCount 3 --phase lock').target.delay_ms, 99)
  assert.equal(run('resolve --phase desktop').frontSunCount, 6)
  assert.equal(run('resolve --phase lock').frontSunCount, 3)
  assert.equal(run('reset frontSunCount --phase lock').value, 6)
  assert.equal(run('set tiltMax 8deg --phase desktop').value, 8 * Math.PI / 180)
  assert.equal(run('get tiltMax').value, 0.19)
  const copy = controls(manifest, phases)
  copy.restore(model.data())
  assert.deepEqual(copy.data(), model.data())
})

test('failed edits leave the draft intact', () => {
  const model = controls(manifest, phases)
  model.command('set colorPrimary #ff0044')
  const saved = model.data()
  for (const line of [
    'set frontSunCount 1.5', 'set frontSunCount 11', 'set speed NaN',
    'set colorPrimary red', 'set tiltMax 8', 'set tiltMax 1px',
    'set stage 1', 'set __proto__ 1', 'set speed 1 --phase bogus',
    'set speed 1 --phase lock --duration-ms 60001', 'set flipDuration 1 --phase lock'
  ]) {
    assert.throws(() => model.command(line), line)
  }
  assert.throws(() => model.restore({base: {}, phases: {desktop: {speed: {value: 1}}}}))
  assert.deepEqual(model.data(), saved)
})
