// The inspector and web console edit the same sparse targets as the Rust CLI.
export function controls(manifest, phases) {
  const spec = manifest.controls
  const entries = Object.entries(spec)
  let edits = {base: {}, phases: {}}
  const ensure = (ok, message = 'Invalid control settings') => {
    if (!ok) throw Error(message)
  }
  const object = value => value && typeof value === 'object' && !Array.isArray(value)
  const check = (key, phase) => {
    ensure(Object.hasOwn(spec, key), 'Unknown control ' + key)
    ensure(phase === null || phases.includes(phase), 'Unknown phase ' + phase)
    return spec[key]
  }
  const validTime = n => Number.isInteger(n) && n >= 0 && n <= manifest.transition.max_ms
  function validate(data) {
    ensure(object(data) && object(data.base) && object(data.phases) && Object.keys(data).length === 2)
    for (const [phase, map] of [[null, data.base], ...Object.entries(data.phases)]) {
      ensure(object(map) && (phase === null || phases.includes(phase)))
      for (const [key, item] of Object.entries(map)) {
        const c = check(key, phase)
        if (phase) {
          ensure(c.animatable, key + ' can only be edited in Base')
          ensure(object(item) && Object.keys(item).length === 4 &&
            validTime(item.duration_ms) && validTime(item.delay_ms) &&
            manifest.transition.easings.includes(item.easing), 'Invalid transition timing')
        } else ensure(!c.phaseDefaults, key + ' requires a phase')
        const v = phase ? item.value : item
        if (c.type === 'color') {
          ensure(typeof v === 'string' && /^#[0-9a-f]{6}$/i.test(v), 'Expected #RRGGBB')
        } else {
          ensure(Number.isFinite(v) && v >= c.min && v <= c.max &&
            (c.type !== 'integer' || Number.isInteger(v)),
            key + ' expects ' + c.type + ' in ' + c.min + '–' + c.max + (c.unit || ''))
        }
      }
    }
  }
  const get = (key, phase) => {
    const c = check(key, phase)
    const target = phase && edits.phases[phase]?.[key] || null
    const value = target?.value ?? c.phaseDefaults?.[phase] ?? edits.base[key] ?? c.default
    return {key, phase, value, unit: c.unit ?? null, target}
  }
  function set(key, phase, value, timing = {}) {
    check(key, phase)
    const next = structuredClone(edits)
    const map = phase ? next.phases[phase] ??= {} : next.base
    if (value === undefined) {
      delete map[key]
      if (phase && !Object.keys(map).length) delete next.phases[phase]
    } else {
      map[key] = phase ? {...manifest.transition.default, ...map[key], ...timing, value} : value
    }
    validate(next)
    edits = next
    return get(key, phase)
  }
  function parse(c, raw) {
    if (c.type === 'color') return raw
    const degrees = c.unit === 'rad' && raw.endsWith('deg')
    const suffix = degrees ? 'deg' : c.unit
    const number = suffix && raw.endsWith(suffix) ? raw.slice(0, -suffix.length) : raw
    ensure(/^[+-]?(?:\d+\.?\d*|\.\d+)(?:e[-+]?\d+)?$/i.test(number), 'Invalid number or unit')
    return degrees ? Number(number) * (Math.PI / 180) : Number(number)
  }
  function command(line) {
    const [op, ...args] = line.trim().replace(/^(?:halmasuit studio|halmasuit-studio|studio)\s+/, '').split(/\s+/)
    if (!['describe', 'get', 'set', 'reset', 'resolve'].includes(op)) return
    const flags = new Map(), words = []
    for (let i = 0; i < args.length; ++i) {
      const arg = args[i]
      if (arg === '--json') continue
      if (!arg.startsWith('--')) words.push(arg)
      else {
        ensure(i + 1 < args.length && !flags.has(arg), 'Missing or duplicate option ' + arg)
        flags.set(arg, args[++i])
      }
    }
    const [key, raw] = words
    if (op === 'describe') {
      ensure(key === manifest.id && words.length === 1 && !flags.size, 'Try describe ' + manifest.id)
      return JSON.stringify(manifest, null, 2)
    }
    const phase = flags.get('--phase') ?? null
    flags.delete('--phase')
    ensure(phase === null || phases.includes(phase), 'Unknown phase ' + phase)
    const timing = {}
    if (op === 'set' && phase) {
      for (const name of ['duration-ms', 'delay-ms', 'easing']) {
        const arg = '--' + name
        if (!flags.has(arg)) continue
        const s = flags.get(arg)
        ensure(name === 'easing' || /^\d+$/.test(s), 'Use whole milliseconds')
        timing[name.replace('-', '_')] = name === 'easing' ? s : Number(s)
        flags.delete(arg)
      }
    }
    ensure(!flags.size && words.length === (op === 'resolve' ? 0 : op === 'set' ? 2 : 1), 'Unexpected arguments')
    if (op === 'resolve') return JSON.stringify(Object.fromEntries(entries.map(([k]) => [k, get(k, phase).value])))
    const c = check(key, phase)
    return JSON.stringify(op === 'get' ? get(key, phase) : set(key, phase, op === 'reset' ? undefined : parse(c, raw), timing))
  }
  return {
    entries, command, set, get,
    data: () => structuredClone(edits),
    changed: () => Object.keys(edits.base).length + Object.values(edits.phases).reduce((n, m) => n + Object.keys(m).length, 0),
    restore(data) {
      validate(data)
      edits = structuredClone(data)
    }
  }
}
