const {create, active, frame, states, edges, actions, label, record, retime, duration, warnings} = Journey
const $ = id => document.getElementById(id)
const asset = id => 'assets/' + id + '.webp'
const icons = ['term', 'code', 'folder', 'settings', 'undo', 'redo', 'inspector', 'full',
  'prev', 'rev', 'play', 'pause', 'next', 'back', 'forward', 'loop', 'enter', 'cube',
  'Boot', 'LUKS', 'Greeter', 'Desktop', 'Lock', 'Unlock', 'Shutdown']
const icon = name => `<i data-icon="${name}" aria-hidden="true"></i>`
const stateIcon = id => icon(id === 'locked' ? 'Lock' : states[id])
const time = ms => String(Math.floor(ms / 60000)).padStart(2, '0') + ':' +
  ((ms % 60000) / 1000).toFixed(3).padStart(6, '0')
function paintIcons() {
  document.querySelectorAll('i[data-icon]').forEach(el => {
    el.style.setProperty('--cell', icons.indexOf(el.dataset.icon))
  })
}

let project = create()
let editing = false, chromeVisible = true
let selected = {id: 'desktop', isEdge: false}
const past = [], future = []
const path = () => active(project)
const current = () => frame(path())
const key = 'halmasuit.studio.lifecycle.mock'
function message(text) { $('status').textContent = text }

function change(edit, feedback) {
  pause()
  const before = structuredClone(project)
  try {
    edit()
    past.push(before)
    future.length = 0
    render()
    if (feedback) message(feedback)
  } catch (error) {
    project = before
    render()
    message(error.message)
  }
}
function restore(from, to) {
  pause()
  to.push(project)
  project = from.pop()
  render()
}
$('undo').onclick = () => restore(past, future)
$('redo').onclick = () => restore(future, past)
$('save').onclick = () => {
  try {
    localStorage.setItem(key, JSON.stringify(project))
    $('open').disabled = false
    message('Journeys and edits saved in this browser.')
  } catch {
    message('Browser storage unavailable. Edits remain in this tab.')
  }
}
try { $('open').disabled = !localStorage.getItem(key) } catch { $('open').disabled = true }
$('open').onclick = () => change(() => {
  project = JSON.parse(localStorage.getItem(key))
}, 'Local save reopened.')
$('path').onchange = () => {
  pause()
  project.index = $('path').selectedIndex
  render()
}
$('new').onclick = () => change(() => {
  project.index = project.paths.push({
    name: 'Take ' + project.paths.length, events: [{at: 0, type: 'boot'}],
    cursor: 3000, end: 3000
  }) - 1
  editing = false
})

function artwork(state, still = state) {
  return project.targets[state] === 'solid' ? 'none' : `url("${asset(still)}")`
}
const turns = {decrypt: 'decrypt', login: 'login', lock: 'locking', unlock: 'unlock'}
function windows(session) {
  return `<div class="desk"><span>Studio preview &nbsp; · &nbsp; Desktop ${session} &nbsp; · &nbsp; 12:48</span>
    ${['Files', 'Notes'].map(name => `<div class="window">${name}<b>● ● ●</b>
      <div>${[34, 70, 84, 55, 74, 50].map(w => `<hr style="width:${w}%">`).join('')}</div>
    </div>`).join('')}</div>`
}
function promptCard(state, failures) {
  const [title, subtitle] = {
    greeter: ['Sign in', 'Studio guest'], luks: ['Unlock disk', 'Encrypted volume'],
    locked: ['12:48', 'Session locked']
  }[state]
  return `<div class="prompt ${failures ? 'failed' : ''}">
      <small>Simulated prompt</small>
      <div class="avatar">${stateIcon(state)}</div>
      <strong>${title}</strong><span>${subtitle}</span>
      <div class="dots" aria-hidden="true">•••••••• <b>→</b></div>
      ${failures ? `<em>Attempt ${failures} failed · Try again</em>` : ''}
    </div>`
}
function inTurn(entry, ms) {
  return ms - entry.at < duration(project, entry.type)
}
function preview() {
  const {state, entry, failures, session} = current()
  const turning = inTurn(entry, path().cursor)
  const closed = state === 'shutdown' && !turning && project.targets[state] === 'hexrain'
  const still = (turning && turns[entry.type]) || state
  $('scene').style.backgroundImage = closed ? 'none' : artwork(state, still)
  $('scene').style.backgroundColor = closed ? 'black' : ''
  $('title').innerHTML = `${icon('cube')} Hexrain <span>/</span> ${states[state]}`
  const overlay = $('overlay')
  overlay.hidden = !chromeVisible
  const desktop = ['locked', 'desktop'].includes(state) ? windows(session) : ''
  const prompt = Journey.prompts.includes(state) ? promptCard(state, failures) : ''
  const splash = state === 'boot' || (state === 'shutdown' && turning) ?
    `<div class="splash"><img src="../artwork/wordmark.svg" alt="Halmasuit">
      <small>Simulation · ${state === 'boot' ? 'Starting' : 'Shutting down'}</small></div>` : ''
  overlay.innerHTML = desktop + (state === 'locked' ? '<div class="veil"></div>' : '') + prompt + splash
}

function simulator() {
  const {state, session, entry} = current()
  const desc = {
    boot: 'Starting the system', luks: 'Encrypted volume', greeter: 'Waiting for sign-in',
    desktop: (entry.type === 'unlock' ? 'Resumed' : 'New') + ' session · Desktop ' + session,
    locked: 'Desktop ' + session + ' underneath', shutdown: 'End of session'
  }
  $('actions').innerHTML = `<div class="summary"><div>${stateIcon(state)}</div>
    <div><h2>${states[state]}</h2>${desc[state]}</div></div>
    <div class="choices">${actions(state).map(type => `
      <button data-action="${type}">${type === 'retry' ? 'Simulate failure' : label(type)}
        <b>${type === 'retry' ? '↻' : '→'}</b></button>`).join('')}</div>`
  $('actions').querySelectorAll('button').forEach(button => {
    button.onclick = () => change(() => record(project, button.dataset.action))
  })
}

function revealEvent() {
  const log = $('log')
  const row = log.querySelector('[aria-current=true]')
  if (!row || !log.clientHeight) return
  if (row.offsetTop < log.scrollTop || row.offsetTop + row.offsetHeight > log.scrollTop + log.clientHeight) {
    log.scrollTop = row.offsetTop - log.clientHeight / 2
  }
}
new ResizeObserver(revealEvent).observe($('log'))

function eventLog() {
  const {events, cursor} = path()
  const index = events.findLastIndex(e => e.at <= cursor)
  $('log').innerHTML = events.map(({at, type}, i) => {
    const state = type === 'boot' ? 'boot' : edges[type]?.[1]
    const text = type === 'retry' ? 'Retry' : type === 'boot' ? 'Boot' : label(type)
    return `<button data-index="${i}" class="${type}" aria-current="${i === index}">
      <time>${time(at)}</time>${state ? stateIcon(state) : '<b>↻</b>'}${text}</button>`
  }).join('')
  $('log').querySelectorAll('button').forEach(b => {
    b.onclick = () => seek(events[b.dataset.index].at)
  })
  revealEvent()
  $('eventTime').value = events[index].at
  $('eventTime').disabled = $('retime').querySelector('button').disabled = !index
  $('retime').onsubmit = e => {
    e.preventDefault()
    change(() => retime(path(), index, $('eventTime').valueAsNumber))
  }
}

// Graph layout follows the two directions of the desktop loop separately.
function graph() {
  $('title').innerHTML = icon('cube') + 'Hexrain <span>/</span> Lifecycle'
  const node = id => `<button class="node" data-select="${id}">
    <div style='background-image:${artwork(id)}'>${stateIcon(id)}</div>
    <strong>${states[id]}</strong></button>`
  const arrow = (type, name, direction = '→') => {
    const [from, to] = edges[type]
    return `<button data-select="${type}" class="edge" title="${states[from]} → ${states[to]}">
      <span>${name}</span> <b>${direction}</b></button>`
  }
  $('map').innerHTML = `<div class="graph">
    <div class="bypass">${arrow('skip', 'Skip disk')}</div>
    ${node('boot')}${arrow('disk', 'Prompt')}${node('luks')}${arrow('decrypt', 'Decrypt')}${node('greeter')}
    <div class="vertical">${arrow('login', 'Sign in', '↓')}${arrow('logout', 'Sign out', '↑')}</div>
    ${node('shutdown')}${arrow('power', 'Power off', '←')}${node('locked')}
    <div class="pair">${arrow('lock', 'Lock', '←')}${arrow('unlock', 'Resume')}</div>${node('desktop')}
    <div class="bypass bottom">${arrow('shutdown', 'Shut down', '←')}</div>
  </div>`
  $('map').querySelectorAll('[data-select]').forEach(b => {
    const id = b.dataset.select
    const isEdge = b.matches('.edge')
    b.setAttribute('aria-pressed', id === selected.id && isEdge === selected.isEdge)
    b.onclick = () => {
      selected = {id, isEdge}
      if (matchMedia('(max-width: 850px)').matches) document.body.classList.add('inspect')
      render()
    }
  })
  properties(selected)
}

function properties({id, isEdge}) {
  const [from, to] = isEdge ? edges[id] : [null, id]
  const issues = warnings(project)
  const turn = isEdge ? project.turns[id] : null
  const heading = isEdge ? states[from] + ' → ' + states[to] : states[to]
  $('properties').innerHTML = `
    <small>${isEdge ? 'Transition' : 'State backdrop'}</small><h2>${heading}</h2>
    <div class="sample" style='background-image:${artwork(to, isEdge ? turns[id] : to)}'></div>
    ${isEdge ? `<label>Timing
      <select id="mode"><option>Native turn</option><option>Linear ramp</option></select></label>
      <label>Duration (ms)<input type="number" min="0" max="60000" step="1" id="duration"
        value="${duration(project, id)}" ${turn === null ? 'disabled' : ''}></label>`
    : `<label>Backdrop<select id="target"><option value="hexrain">Hexrain</option>
      <option value="solid">Solid · ink</option></select></label>`}
    ${issues.map(issue => `<p>${issue}</p>`).join('')}
    <div class="binding"><small>Runtime binding</small>
      <code>halmasuit.${to === 'luks' ? 'luks.prompt' : 'visual.' + to}</code>
      ${to === 'desktop' ? 'Sign in starts a desktop. Unlock resumes it. Both share one backdrop and must match timing for export.' :
        'Incoming transitions to this state share one runtime event. Only the visual settings change.'}
    </div>`
  if (isEdge) {
    $('mode').selectedIndex = Number(turn !== null)
    $('mode').onchange = () => change(() => {
      project.turns[id] = $('mode').selectedIndex ? duration(project, id) : null
    })
    $('duration').onchange = () => change(() => {
      if (!$('duration').checkValidity() || !$('duration').value) throw Error('Enter 0–60000 whole milliseconds.')
      project.turns[id] = $('duration').valueAsNumber
    })
  } else {
    $('target').value = project.targets[to]
    $('target').onchange = () => change(() => { project.targets[to] = $('target').value })
  }
}

function timeline() {
  const {end, events} = path()
  const pos = ms => 100 * ms / end + '%'
  $('path').replaceChildren(...project.paths.map(p => new Option(p.name)))
  $('path').selectedIndex = project.index
  $('length').textContent = '/ ' + time(end)
  $('scrub').max = end
  const step = Math.max(1, Math.ceil(end / 1000 / Math.max(2, Math.floor($('rail').clientWidth / 94))))
  let ticks = ''
  for (let s = 0; s < end / 1000; s += step) {
    ticks += `<span style="left:${pos(s * 1000)}">${s}s</span>`
  }
  $('ruler').innerHTML = ticks
  const entries = events.filter(e => e.type !== 'retry')
  $('bands').innerHTML = entries.map(({at, type}, i) => {
    const state = edges[type]?.[1] ?? 'boot'
    const width = (entries[i + 1]?.at ?? end) - at
    const name = type === 'unlock' ? 'Resume' : states[state]
    return `<div class="span ${state}" title="${name} · ${time(at)}" style="width:${pos(width)}">
      <div class="turn" style="width:${100 * Math.min(width, duration(project, type)) / (width || 1)}%"></div>
      <strong>${stateIcon(state)}<span>${name}</span></strong></div>`
  }).join('')
  const retries = events.filter(e => e.type === 'retry')
  const px = $('rail').clientWidth / end
  $('markers').innerHTML = retries.map(({at}, i) => {
    const gap = Math.min(at - (retries[i - 1]?.at ?? 0), (retries[i + 1]?.at ?? end) - at)
    return `<button style="left:${pos(at)}" data-at="${at}" title="Retry at ${time(at)}">↻${gap * px > 60 ? ' Retry' : ''}</button>`
  }).join('')
  if (path().parent) {
    const {forkAt} = path()
    $('markers').insertAdjacentHTML('beforeend', `<button class="fork" style="left:${pos(forkAt)}"
      data-at="${forkAt}" title="Fork at ${time(forkAt)}">${document.querySelector('.paths svg').outerHTML}</button>`)
  }
  $('markers').querySelectorAll('button').forEach(b => b.onclick = () => seek(+b.dataset.at))
  updateClock()
}
function updateClock() {
  const {cursor, end} = path()
  $('head').style.left = 100 * cursor / end + '%'
  $('seek').value = time(cursor)
  $('scrub').value = cursor
}

function render() {
  $('undo').disabled = !past.length
  $('redo').disabled = !future.length
  $('sim').setAttribute('aria-pressed', !editing)
  $('edit').setAttribute('aria-pressed', editing)
  $('canvas').hidden = $('chrome').hidden = $('actions').hidden = $('events').hidden = editing
  $('map').hidden = $('properties').hidden = !editing
  if (editing) graph()
  else {
    preview()
    simulator()
    eventLog()
  }
  timeline()
  paintIcons()
  const {cursor, end, parent, forkAt} = path()
  const origin = parent ? `From ${parent} at ${time(forkAt)}. ` : ''
  if (editing) message(warnings(project)[0] || 'Select a state to edit its backdrop or an arrow to edit timing.')
  else message(origin + (cursor < end ? 'Act here to fork and keep the original future.' : 'Recording actions on ' + path().name + '.'))
}
function seek(ms) {
  pause()
  path().cursor = Math.min(path().end, Math.max(0, Math.round(ms)))
  render()
}
$('scrub').oninput = () => seek($('scrub').valueAsNumber)
$('seek').onfocus = () => { pause(); $('seek').select() }
$('seek').onchange = () => {
  const match = /^(?:(\d+):)?(\d+(?:\.\d{1,3})?)$/.exec($('seek').value.trim())
  if (match) seek((Number(match[1] || 0) * 60 + Number(match[2])) * 1000)
  else {
    updateClock()
    message('Use mm:ss.mmm or seconds.')
  }
}
$('seek').onkeydown = e => { if (e.key === 'Enter') $('seek').blur() }
$('start').onclick = () => seek(0)
$('end').onclick = () => seek(path().end)
const step = n => seek(Math.round((Math.round(path().cursor * 60 / 1000) + n) * 1000 / 60))
$('back').onclick = () => step(-1)
$('forward').onclick = () => step(1)
let animation
function pause() {
  cancelAnimationFrame(animation)
  animation = null
  $('play').innerHTML = icon('play')
  $('play').title = 'Play (Space)'
  paintIcons()
}
$('play').onclick = () => {
  if (animation) return pause()
  if (path().cursor === path().end) seek(0)
  const start = performance.now() - path().cursor
  $('play').innerHTML = icon('pause')
  $('play').title = 'Pause (Space)'
  paintIcons()
  function tick(now) {
    const p = path()
    if (now - start >= p.end) return seek(p.end)
    const before = current()
    const wasTurning = inTurn(before.entry, p.cursor)
    p.cursor = Math.max(p.cursor, Math.floor(now - start))
    const after = current()
    if (before.entry !== after.entry || before.failures !== after.failures) render()
    else {
      if (!editing && wasTurning && !inTurn(after.entry, p.cursor)) {
        preview()
        paintIcons()
      }
      updateClock()
    }
    animation = requestAnimationFrame(tick)
  }
  animation = requestAnimationFrame(tick)
}

function view(edit) {
  pause()
  editing = edit
  document.body.classList.remove('focus', 'inspect')
  render()
}
$('sim').onclick = () => view(false)
$('edit').onclick = () => view(true)
$('chrome').onclick = () => {
  chromeVisible = !chromeVisible
  $('chrome').setAttribute('aria-pressed', chromeVisible)
  $('chrome').querySelector('span').textContent = chromeVisible ? 'Hide chrome' : 'Show chrome'
  $('overlay').hidden = !chromeVisible
}
$('inspector').onclick = () => document.body.classList.toggle('inspect')
$('focus').onclick = () => document.body.classList.toggle('focus')
$('collapse').onclick = () => {
  $('tracks').hidden = !$('tracks').hidden
  $('collapse').setAttribute('aria-expanded', !$('tracks').hidden)
  timeline()
  paintIcons()
}
document.addEventListener('keydown', e => {
  if (e.key === 'Escape') document.body.classList.remove('focus', 'inspect')
  if (e.target.matches('input, select') || e.altKey || e.ctrlKey || e.metaKey) return
  if (e.key === 'f') $('focus').click()
  if (e.key === 'ArrowLeft') step(-1)
  if (e.key === 'ArrowRight') step(1)
  if (e.key === ' ' && !e.target.matches('button')) {
    e.preventDefault()
    $('play').click()
  }
})
new ResizeObserver(() => { timeline(); paintIcons() }).observe($('rail'))
render()
