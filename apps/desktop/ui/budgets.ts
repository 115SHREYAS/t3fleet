import {invoke} from '@tauri-apps/api/core'
import {z} from 'zod'

// Keep micros exact across IPC, even for amounts above Number.MAX_SAFE_INTEGER.
const micros = z.string().regex(/^(0|[1-9][0-9]*)$/)
const cost = z.object({estimated:micros,confirmed:micros,outstanding:micros})
const reservation = z.object({
  id:z.guid(),provider:z.enum(['boat','instabox']),account:z.string(),resource:z.string().nullable(),
  state:z.enum(['reserved','pending','active','unused','ended','settled']),
  duration_secs:z.int().positive(),issued_at:z.int().nonnegative().nullable(),
  unit_secs:z.int().positive(),unit_micros:micros,
  runtime_secs:z.int().nonnegative(),unknown_secs:z.int().nonnegative(),billed:z.boolean(),unknown_liability:z.boolean(),cost
})
const run = z.object({
  owner:z.object({run_id:z.guid(),origin:z.string(),project:z.string()}),
  deadline:z.int().positive(),max_resources:z.int().positive(),occupied:z.int().nonnegative(),
  currency:z.string().regex(/^[A-Z]{3}$/),limit_micros:micros,cost,
  review:z.enum(['clock','price','duration','spend']).nullable(),
  reservations:z.array(reservation)
})
export type RunActivity = z.infer<typeof run>
export const readRuns = async () => z.array(run).parse(await invoke<unknown>('run_activity'))

export function amount(currency:string,value:string){
  const digits=value.padStart(7,'0')
  const fraction=digits.slice(-6).replace(/0+$/,'')
  return currency+' '+digits.slice(0,-6)+(fraction?'.'+fraction:'')
}
export const reviewReasons = {
  clock:'The clock is behind the last recorded event.',
  price:'The partial bill exceeds the quoted rate. The remaining cost is unknown.',
  duration:'A time limit has been reached.',
  spend:'Confirmed charges and outstanding reservations exceed the run limit.'
}
export const allocationStates = {
  reserved:'Reserved',pending:'Allocation outcome unknown',active:'Active',unused:'Unused',
  ended:'Ended · Awaiting final bill',settled:'Settled'
}
