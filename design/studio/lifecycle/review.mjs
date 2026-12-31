// Optional review captures, separate from the DOM tests.
import {browser} from './browser.mjs'
import {mkdtemp, writeFile} from 'node:fs/promises'
import {join} from 'node:path'
import {tmpdir} from 'node:os'

const dir = await mkdtemp(join(tmpdir(), 'studio-review-'))
console.log(dir)
await browser(async ({send, click, evaluate, resize}) => {
  const capture = async name => {
    await evaluate(`Promise.all(Array.from(document.querySelectorAll('[style*=".webp"]'), el => {
      const image = new Image()
      image.src = el.style.backgroundImage.split('"')[1]
      return image.decode()
    }))`)
    const {data} = await send('Page.captureScreenshot', {format: 'png'})
    await writeFile(join(dir, name + '.png'), Buffer.from(data, 'base64'))
  }
  await capture('simulator')
  await click('#chrome')
  await capture('clean')
  await click('#chrome')
  await click('#edit')
  await capture('lifecycle')
  await click('[data-select=unlock]')
  await capture('transition')
  await click('#sim')
  await click('[data-action=retry]')
  await capture('retry')
  await click('[data-action=login]')
  await capture('desktop')
  await click('[data-action=lock]')
  await capture('locked')
  await click('[data-action=unlock]')
  await capture('resumed')
  await click('#collapse')
  await capture('collapsed')
  await click('#collapse')
  await click('[data-action=logout]')
  for (const [w,h] of [[640,1080], [1024,480], [390,844], [1920,1080]]) {
    await resize(w,h)
    await capture(w + 'x' + h)
    if (w <= 1024) {
      await click('#edit')
      await capture('map-' + w + 'x' + h)
      await click('#sim')
    }
  }
})
