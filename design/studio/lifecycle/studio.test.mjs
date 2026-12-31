import {test} from 'node:test'
import assert from 'node:assert/strict'
import {browser} from './browser.mjs'

test('offline Studio navigation and recording', () => browser(async ({click, evaluate, resize, send}) => {
  const read = selector => evaluate(`document.querySelector('${selector}').innerText`)
  const value = selector => evaluate(`document.querySelector('${selector}').value`)
  const set = (selector, input, event = 'change') => evaluate(`{
    const field = document.querySelector('${selector}')
    field.value = ${JSON.stringify(input)}
    field.dispatchEvent(new Event('${event}'))
    void 0
  }`)
  const act = name => click('[data-action=' + name + ']')
  const choose = name => click('[data-select=' + name + ']')
  const visible = selector => evaluate(`document.querySelector('${selector}').checkVisibility()`)
  const nextFrame = () => evaluate('new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve(true))))')

  assert.equal(await read('#actions h2'), 'Greeter')
  assert.equal(await value('#seek'), '00:08.500')
  assert.equal(await evaluate("document.querySelectorAll('#screen :is(input,textarea,[contenteditable])').length"), 0)
  const rail = await evaluate("document.querySelector('#bands').getBoundingClientRect().toJSON()")
  for (const fraction of [0.7, 0.2]) {
    const point = {x: rail.x + rail.width * fraction, y: rail.y + rail.height / 2}
    for (const type of ['mousePressed', 'mouseReleased']) {
      await send('Input.dispatchMouseEvent', {type, ...point, button: 'left', clickCount: 1})
    }
    assert.ok(Math.abs(+await value('#scrub') / 25500 - fraction) < 1 / rail.width)
  }
  await set('#seek', '8.500')
  await click('#chrome')
  await click('#edit')
  assert.equal(await visible('#map'), true)
  assert.equal(await evaluate("document.querySelectorAll('.node').length"), 6)
  await choose('locked')
  await set('#target', 'solid')
  assert.match(await read('#properties'), /solid backdrop/)
  await click('#undo')
  await choose('unlock')
  assert.equal(await read('#properties h2'), 'Locked → Desktop')
  await set('#mode', 'Linear ramp')
  await set('#duration', '725')
  assert.match(await read('#properties'), /Desktop needs matching timing/)
  await click('#undo')
  assert.equal(await value('#duration'), '3000')
  await click('#redo')
  assert.equal(await value('#duration'), '725')
  await click('#undo')
  await click('#undo')

  await click('#collapse')
  await click('#sim')
  assert.equal(await visible('#tracks'), false)
  assert.equal(await visible('#overlay'), false)
  await click('#chrome')
  await click('#collapse')
  await act('retry')
  assert.match(await read('.prompt'), /Attempt 1 failed/)
  assert.equal(await value('#path'), 'Fork 1')
  await set('#eventTime', '8461')
  await click('#retime button')
  assert.equal(await value('#seek'), '00:08.461')
  await click('#end')
  await act('login')
  const desktop = await read('.desk')
  await act('lock')
  assert.equal(await read('.desk'), desktop)
  assert.match(await read('.prompt'), /Session locked/)
  await act('retry')
  await act('unlock')
  assert.equal(await read('.desk'), desktop)
  await click('#save')
  await click('#new')
  assert.equal(await read('#actions h2'), 'Boot')
  await click('#open')
  assert.equal(await read('.desk'), desktop)
  await set('#path', 'Main')
  assert.equal(await value('#seek'), '00:08.500')
  await set('#seek', '00:09.001')
  assert.match(await evaluate("document.getElementById('scene').style.backgroundImage"), /login.webp/)
  await set('#scrub', '3750', 'input')
  assert.match(await read('.prompt'), /Unlock disk/)
  await click('#back')
  assert.doesNotMatch(await read('.prompt'), /failed/)
  await click('#forward')
  assert.match(await read('.prompt'), /failed/)
  await click('#play')
  assert.equal(await evaluate("document.querySelector('#play').title"), 'Pause (Space)')
  await click('#play')
  await click('#end')
  assert.equal(await read('#actions h2'), 'Shutdown')
  await set('#path', 'Fork 1')
  await act('logout')

  for (const [width, height] of [[1920,1080], [640,1080], [390,844], [1024,480], [800,500]]) {
    await resize(width, height)
    await nextFrame()
    const dimensions = await evaluate(`[document.documentElement.scrollWidth, document.documentElement.scrollHeight,
      document.querySelector('#screen').clientWidth, document.querySelector('#screen').clientHeight]`)
    assert.deepEqual(dimensions.slice(0, 2), [width, height])
    assert.ok(dimensions[2] > 320 && dimensions[3] > 180, dimensions.join(' × '))
    if (!await visible('#actions')) await click('#inspector')
    await nextFrame()
    assert.equal(await visible('[data-action=login]'), true)
    assert.equal(await evaluate(`(() => {
      const log = document.querySelector('#log').getBoundingClientRect()
      const row = document.querySelector('[aria-current=true]').getBoundingClientRect()
      return row.top >= log.top - 1 && row.bottom <= log.bottom + 1
    })()`), true, 'selected event visible at ' + width)
    await click('#edit')
    await nextFrame()
    assert.equal(await evaluate(`(() => {
      const map = document.querySelector('#map').getBoundingClientRect()
      return Array.from(document.querySelectorAll('[data-select]')).every(button => {
        const b = button.getBoundingClientRect()
        return b.top >= map.top && b.left >= map.left && b.bottom <= map.bottom && b.right <= map.right
      })
    })()`), true, 'complete graph at ' + width)
    await choose('login')
    assert.equal(await visible('#mode'), true)
    await click('#sim')
  }
  await send('Input.dispatchKeyEvent', {type: 'keyDown', key: 'Escape'})
  await click('#focus')
  assert.equal(await visible('#timeline'), true) // remains mounted under the focused workspace
  assert.equal(await evaluate("document.querySelector('main').clientHeight"), 500)
  await click('#focus')
}))
