import { mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { initWasm, Resvg } from '@resvg/resvg-wasm'

await initWasm(readFileSync(new URL(import.meta.resolve('@resvg/resvg-wasm/index_bg.wasm'))))
const source = readFileSync(new URL('../../../assets/icon.svg', import.meta.url), 'utf8')
const icons = new URL('../icons/', import.meta.url)
mkdirSync(icons, { recursive: true })

const sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
const images = sizes.map(width => {
  // Keep the grain from aliasing into speckles at tray sizes.
  const opacity = Math.min(1, width / 128)
  const artwork = source.replace('id="texture"', `opacity="${opacity}"`)
  const svg = new Resvg(artwork, { fitTo: { mode: 'width', value: width } })
  const image = svg.render()
  const png = image.asPng()
  image.free()
  svg.free()
  return png
})

// ICO directory entries point to the individual PNGs in the same order.
const info = Buffer.alloc(6 + 16 * sizes.length)
info.writeUInt16LE(1, 2)
info.writeUInt16LE(sizes.length, 4)
let start = info.length
images.forEach((image, i) => {
  const p = 6 + i * 16
  info[p] = info[p + 1] = sizes[i] % 256
  info.writeUInt16LE(1, p + 4)
  info.writeUInt16LE(32, p + 6)
  info.writeUInt32LE(image.length, p + 8)
  info.writeUInt32LE(start, p + 12)
  start += image.length
})
writeFileSync(new URL('icon.ico', icons), Buffer.concat([info, ...images]))
writeFileSync(new URL('icon.png', icons), images.at(-1))
