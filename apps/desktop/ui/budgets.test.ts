import {expect,it,vi} from 'vitest'
import {invoke} from '@tauri-apps/api/core'
import {amount,readRuns,reviewReasons,type RunActivity} from './budgets'

vi.mock('@tauri-apps/api/core',()=>({invoke:vi.fn()}))
const cost={estimated:'0',confirmed:'0',outstanding:'300000'}
const run:RunActivity={
  owner:{run_id:'00000000-0000-0000-0000-000000000001',origin:'local',project:'project'},
  deadline:160,max_resources:2,occupied:1,currency:'USD',limit_micros:'500000',cost,review:'duration',
  reservations:[{
    id:'00000000-0000-0000-0000-000000000002',provider:'boat',account:'owner',resource:null,
    state:'pending',issued_at:100,duration_secs:60,unit_secs:60,unit_micros:'300000',
    runtime_secs:0,unknown_secs:60,billed:false,unknown_liability:false,cost
  }]
}

it('reads pending exposure and review reasons only from local Activity',async()=>{
  vi.mocked(invoke).mockResolvedValueOnce([run])
  expect(await readRuns()).toEqual([run])
  expect(vi.mocked(invoke).mock.calls).toEqual([['run_activity']])
  expect(reviewReasons.duration).toContain('time limit')
})
it('preserves exact micro amounts and rejects lossy IPC numbers',async()=>{
  expect(amount('USD','1')).toBe('USD 0.000001')
  expect(amount('EUR','1000000')).toBe('EUR 1')
  expect(amount('USD','18446744073709551615')).toBe('USD 18446744073709.551615')
  vi.mocked(invoke).mockResolvedValueOnce([{...run,cost:{...cost,confirmed:0}}])
  await expect(readRuns()).rejects.toThrow()
})
it('preserves unknown remaining costs alongside a spend warning and zero hold',async()=>{
  const cost={estimated:'0',confirmed:'600000',outstanding:'0'}
  const reservation={...run.reservations[0],state:'active',resource:'box',billed:true,unknown_liability:true,cost}
  vi.mocked(invoke).mockResolvedValueOnce([{...run,review:'spend',cost,reservations:[reservation]}])
  const [activity]=await readRuns()
  expect(activity?.review).toBe('spend')
  expect(activity?.reservations[0]?.unknown_liability).toBe(true)
})
