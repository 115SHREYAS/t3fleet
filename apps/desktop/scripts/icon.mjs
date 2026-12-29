// Original rising sun and two reflected bands, rasterized at build time for Windows.
import { PNG } from 'pngjs'
import { mkdirSync, writeFileSync } from 'node:fs'
mkdirSync('icons', {recursive:true})
const render = size => {
  const png = new PNG({width:size, height:size})
  for(let y=0;y<size;y++) for(let x=0;x<size;x++){
    let channels=[0,0,0,0]
    for(let i=0;i<4;i++) for(let j=0;j<4;j++){
      const a = (x+(i+0.5)/4)*64/size-32, b = (y+(j+0.5)/4)*64/size-32
      if(Math.hypot(Math.max(0,Math.abs(a)-17),Math.max(0,Math.abs(b)-17))>15)continue
      const arc = b<1 && Math.hypot(a,b-1)<17 && Math.hypot(a,b-1)>10
      const bar = Math.hypot(Math.max(Math.abs(a)-18,0),b-5)<2.7
      const wave = Math.hypot(Math.max(Math.abs(a)-10,0),b-14)<2.4
      const color = arc?[255,212,130]:bar||wave?[255,255,255]:[96,69,184]
      for(let k=0;k<3;k++)channels[k]+=color[k]
      channels[3]++
    }
    const offset=(y*size+x)*4
    for(let k=0;k<3;k++)png.data[offset+k]=Math.round(channels[k]/(channels[3]||1))
    png.data[offset+3]=Math.round(channels[3]*255/16)
  }
  return PNG.sync.write(png)
}
const sizes=[16,24,32,48,64,128,256]
const images=sizes.map(render)
const info=Buffer.alloc(6+16*sizes.length)
info.writeUInt16LE(1,2)
info.writeUInt16LE(sizes.length,4)
let start=info.length
images.forEach((image,i)=>{
  const p=6+i*16
  info[p]=info[p+1]=sizes[i]%256
  info.writeUInt16LE(1,p+4)
  info.writeUInt16LE(32,p+6)
  info.writeUInt32LE(image.length,p+8)
  info.writeUInt32LE(start,p+12)
  start+=image.length
})
writeFileSync('icons/icon.ico',Buffer.concat([info,...images]))
writeFileSync('icons/icon.png',images.at(-1))
