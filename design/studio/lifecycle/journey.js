// Classic scripts keep the prototype usable directly from a file URL.
globalThis.Journey = (() => {
  const states = {
    boot: 'Boot', luks: 'LUKS', greeter: 'Greeter',
    desktop: 'Desktop', locked: 'Locked', shutdown: 'Shutdown'
  }
  // Incoming turns are editable. Retries only affect simulated chrome.
  const edges = {
    disk: ['boot', 'luks', 'Show disk prompt'],
    skip: ['boot', 'greeter', 'Go to greeter'],
    decrypt: ['luks', 'greeter', 'Unlock disk'],
    login: ['greeter', 'desktop', 'Sign in'],
    lock: ['desktop', 'locked', 'Lock'],
    unlock: ['locked', 'desktop', 'Unlock'],
    logout: ['desktop', 'greeter', 'Sign out'],
    shutdown: ['desktop', 'shutdown', 'Shut down'],
    power: ['locked', 'shutdown', 'Shut down']
  }
  const prompts = ['luks', 'greeter', 'locked']
  const label = type => edges[type][2]
  function actions(state) {
    const choices = Object.keys(edges).filter(id => edges[id][0] === state)
    if (prompts.includes(state)) choices.splice(1, 0, 'retry')
    return choices
  }

  function create() {
    const events = [
      [0, 'boot'], [3000, 'disk'], [3750, 'retry'], [5000, 'decrypt'],
      [9000, 'login'], [14000, 'lock'], [17250, 'retry'], [18500, 'unlock'],
      [23000, 'shutdown']
    ].map(([at, type]) => ({at, type}))
    return {
      paths: [{name: 'Main', cursor: 8500, end: 25500, events}],
      index: 0,
      targets: Object.fromEntries(Object.keys(states).map(id => [id, 'hexrain'])),
      turns: Object.fromEntries(Object.keys(edges).map(id => [id, null]))
    }
  }

  const active = project => project.paths[project.index]
  function frame(path, ms = path.cursor) {
    let state, session = 0, failures = 0, entry
    for (const event of path.events) {
      if (event.at > ms) break
      if (event.type === 'retry') {
        failures++
      } else {
        entry = event
        failures = 0
        state = event.type === 'boot' ? 'boot' : edges[event.type][1]
        if (event.type === 'login') session++
      }
    }
    return {state, session, failures, entry}
  }

  function duration(project, type) {
    if (type === 'retry' || type === 'disk') return project.turns[type] ?? 0
    // Both routes close in Hexrain's CLOSE_DURATION unless explicitly retimed.
    return project.turns[type] ?? (edges[type]?.[1] === 'shutdown' ? 1800 : 3000)
  }

  function record(project, type) {
    let path = active(project)
    if (!actions(frame(path).state).includes(type)) throw Error('Unavailable action')
    if (path.cursor < path.end) {
      const events = path.events.filter(event => event.at <= path.cursor)
      path = {
        name: 'Fork ' + project.paths.length, parent: path.name, forkAt: path.cursor,
        cursor: path.cursor, events: structuredClone(events)
      }
      project.index = project.paths.push(path) - 1
    }
    path.events.push({at: path.cursor, type})
    // Leave a short hold at the end so the result is visible immediately.
    path.cursor += duration(project, type) + 1000
    path.end = path.cursor
  }

  function retime(path, index, at) {
    const previous = path.events[index - 1]
    const next = path.events[index + 1]
    if (!previous || !Number.isSafeInteger(at) || at <= previous.at || at >= next?.at) {
      throw Error('Keep the event between its neighbors.')
    }
    if (!next) path.end += at - path.events[index].at
    path.events[index].at = at
    path.cursor = at
  }

  function warnings({targets, turns}) {
    const issues = []
    if (Object.values(targets).includes('solid')) issues.push('A solid backdrop is draft only.')
    for (const [a, b, state] of [
      ['login', 'unlock', 'Desktop'], ['decrypt', 'logout', 'Greeter'],
      ['skip', 'decrypt', 'Greeter'], ['power', 'shutdown', 'Shutdown']
    ]) {
      if (turns[a] === turns[b]) continue
      const sources = [a, b].map(type => states[edges[type][0]])
      issues.push(state + ' needs matching timing from ' + sources.join(' and ') + '.')
    }
    return issues
  }

  return {states, edges, prompts, actions, label, create, active, frame, duration, record, retime, warnings}
})()
