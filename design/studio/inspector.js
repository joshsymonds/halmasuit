// Mount in Studio's Backdrop panel. Rendering stays in the native application.
export function inspector(model, button, phaseNames, openPhase, pause) {
  const dialog = document.createElement('dialog')
  dialog.id = 'parameters'
  dialog.setAttribute('aria-label', 'Hexrain parameters')
  dialog.innerHTML = `
    <div class="row heading"><h2>Hexrain <span> / Parameters</span></h2>
      <div class="spacer"></div><button class="icon" aria-label="Close inspector">✕</button></div>
    <div class="row tools">
      <input type="search" aria-label="Search controls" placeholder="Search">
      <div class="spacer"></div>
      <button id="base">Base</button>
      <select id="scope" aria-label="Override phase"></select>
    </div>
    <div class="columns">
      <nav aria-label="Control groups"></nav>
      <div id="fields"></div>
    </div>
    <div class="row foot"><span>Draft only · Video and GPU readings are recorded.</span>
      <div class="spacer"></div><button class="gold">Done</button></div>`
  document.body.append(dialog)
  const find = selector => dialog.querySelector(selector)
  const list = find('#fields'), nav = find('nav'), search = find('input')
  const base = find('#base'), select = find('#scope')
  const groups = [...new Set(model.entries.map(([, c]) => c.group))]
  let phase = null, group = groups[0]
  select.add(new Option('Phase…', ''))
  phaseNames.forEach(name => select.add(new Option(name, name.toLowerCase())))
  function summary() {
    const n = model.changed()
    button.textContent = 'Shader parameters  ·  ' + (n ? n + ' edited' : model.entries.length)
  }
  function field(key, c) {
    const row = document.createElement('div')
    row.className = 'param'
    row.dataset.key = key
    row.innerHTML = `
      <div class="row"><strong></strong><code></code><div class="spacer"></div><button class="link revert"></button></div>
      <div class="description"></div>
      <div class="row edit"><input type="range"><input class="numeric"><span></span></div>
      <div class="row timing">
        <label>Duration · ms<input type="number" min="0" max="60000"></label>
        <label>Delay · ms<input type="number" min="0" max="60000"></label>
        <label>Easing<select><option value="smoothstep">Smooth</option><option value="linear">Linear</option></select></label>
      </div>`
    const el = selector => row.querySelector(selector)
    el('strong').textContent = c.label
    el('code').textContent = key
    el('.description').textContent = c.description
    const reset = el('button'), slider = el('input'), box = el('.numeric')
    const timing = el('.timing'), [duration, delay, easing] = timing.querySelectorAll('input,select')
    const color = c.type === 'color', factor = c.displayUnit === 'deg' ? 180 / Math.PI : 1
    const display = v => +(v * factor).toFixed(6)
    const editable = phase ? c.animatable : !c.phaseDefaults
    slider.disabled = box.disabled = !editable
    slider.ariaLabel = c.label + ' slider'
    box.ariaLabel = c.label
    if (color) {
      slider.type = 'color'
      box.type = 'text'
    } else {
      Object.assign(slider, {min: c.min, max: c.max, step: c.step})
      Object.assign(box, {type: 'number', min: display(c.min), max: display(c.max), step: c.type === 'integer' ? 1 : 'any'})
      el('.edit span').textContent = c.displayUnit === 'deg' ? '°' : c.unit || ''
    }
    function sync() {
      const {value, target} = model.get(key, phase)
      const changed = phase ? !!target : Object.hasOwn(model.data().base, key)
      reset.textContent = !editable ? (phase ? 'Base only' : 'Select a phase') :
        changed ? 'Reset ↺' : phase ? (c.phaseDefaults ? 'Preset' : 'Inherited') : 'Default'
      reset.disabled = !changed && (!phase || !editable)
      reset.title = changed ? 'Restore inherited value' : phase && editable ? 'Override value and timing' : ''
      if (phase && editable && !changed) reset.textContent += '  +'
      row.classList.toggle('modified', changed)
      box.value = color ? value : display(value)
      slider.value = value
      if (!color) slider.style.setProperty('--pct', (value - c.min) * 100 / (c.max - c.min) + '%')
      duration.required = delay.required = true
      timing.hidden = !target
      if (target) {
        duration.value = target.duration_ms
        delay.value = target.delay_ms
        easing.value = target.easing
      }
      summary()
    }
    function commit(value, options = model.get(key, phase).target) {
      try {
        model.set(key, phase, value, options || {})
        sync()
      } catch (error) {
        sync()
        box.setCustomValidity(error.message)
        box.reportValidity()
        box.setCustomValidity('')
      }
    }
    reset.onclick = () => {
      const {value, target} = model.get(key, phase)
      commit(phase && !target ? value : undefined)
    }
    slider.oninput = () => commit(color ? slider.value : slider.valueAsNumber)
    box.onchange = () => {
      const n = box.valueAsNumber
      commit(color ? box.value : n === display(c.max) ? c.max : n / factor)
    }
    timing.onchange = () => {
      if (!duration.reportValidity() || !delay.reportValidity()) return sync()
      commit(model.get(key, phase).value, {
        duration_ms: duration.valueAsNumber, delay_ms: delay.valueAsNumber, easing: easing.value
      })
    }
    sync()
    return row
  }
  function render() {
    const q = search.value.trim().toLowerCase()
    base.classList.toggle('selected', !phase)
    select.classList.toggle('selected', !!phase)
    select.value = phase || ''
    const offset = nav.scrollLeft
    nav.replaceChildren()
    for (const name of groups) {
      const b = document.createElement('button')
      b.textContent = name
      b.classList.toggle('selected', !q && name === group)
      b.onclick = () => { group = name; search.value = ''; render() }
      nav.append(b)
    }
    nav.scrollLeft = offset
    list.replaceChildren()
    for (const [key, c] of model.entries) {
      if (q ? [key, c.group, c.label].join(' ').toLowerCase().includes(q) : c.group === group) {
        list.append(field(key, c))
      }
    }
    if (!list.children.length) list.textContent = 'No matching controls'
    list.scrollTop = 0
  }
  base.onclick = () => { phase = null; render() }
  select.onchange = () => { phase = select.value || null; render() }
  search.oninput = render
  find('.icon').onclick = find('.gold').onclick = () => dialog.close()
  button.onclick = () => { pause(); phase = openPhase().toLowerCase(); render(); dialog.showModal() }
  summary()
  return summary
}
