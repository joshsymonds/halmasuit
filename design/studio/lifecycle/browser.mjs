// Use Chromium's private DevTools pipe, with no listening port or shared profile.
import {spawn} from 'node:child_process'
import {mkdtemp, rm} from 'node:fs/promises'
import {join} from 'node:path'
import {once} from 'node:events'

export async function browser(run) {
  // Nested Nix shell TMPDIRs can exceed the Unix socket path limit.
  const scratch = await mkdtemp('/tmp/studio-lifecycle-')
  const profile = join(scratch, 'profile')
  const child = spawn('chromium', [
    '--headless', '--disable-background-networking', '--disable-extensions',
    '--no-first-run', '--no-default-browser-check', '--user-data-dir=' + profile,
    '--remote-debugging-pipe', 'about:blank'
  ], {
    env: {...process.env, TMPDIR: scratch},
    stdio: ['ignore', 'ignore', 'inherit', 'pipe', 'pipe']
  })
  const pending = new Map()
  const exited = once(child, 'exit')
  let buffer = '', id = 0, sessionId
  child.stdio[4].setEncoding('utf8').on('data', chunk => {
    const messages = (buffer + chunk).split('\0')
    buffer = messages.pop()
    for (const text of messages) {
      const {id, error, result, method} = JSON.parse(text)
      const key = id ?? method
      const p = pending.get(key)
      if (p) {
        pending.delete(key)
        if (error) p.reject(Error(error.message))
        else p.resolve(result)
      }
    }
  })
  child.on('exit', code => {
    for (const p of pending.values()) p.reject(Error('Chromium exited ' + code))
  })
  const wait = key => new Promise((resolve, reject) => pending.set(key, {resolve, reject}))
  const send = (method, params) => {
    const result = wait(++id)
    child.stdio[3].write(JSON.stringify({method, params, id, sessionId}) + '\0')
    return result
  }
  const evaluate = async expression => {
    const response = await send('Runtime.evaluate', {expression, awaitPromise: true, returnByValue: true})
    if (response.exceptionDetails) throw Error(response.exceptionDetails.exception.description)
    return response.result.value
  }
  const resize = (width, height) => send('Emulation.setDeviceMetricsOverride', {
    width, height, deviceScaleFactor: 1, mobile: false
  })
  const click = selector => evaluate(`document.querySelector(${JSON.stringify(selector)}).click()`)
  try {
    const {targetId} = await send('Target.createTarget', {url: 'about:blank'})
    sessionId = (await send('Target.attachToTarget', {targetId, flatten: true})).sessionId
    await send('Page.enable')
    await resize(1280, 800)
    const loaded = wait('Page.loadEventFired')
    await send('Page.navigate', {url: new URL('index.html', import.meta.url).href})
    await loaded
    await run({send, evaluate, click, resize})
  } finally {
    child.kill()
    await exited
    // A Chromium subprocess can finish writing the profile after the parent exits.
    await rm(scratch, {recursive: true, maxRetries: 3})
  }
}
