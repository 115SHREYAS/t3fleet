import {describe,expect,it,vi} from 'vitest'
import {invoke} from '@tauri-apps/api/core'
import {read,readLeases,releaseLease,review,type Lease} from './model'

vi.mock('@tauri-apps/api/core',()=>({invoke:vi.fn()}))
const lease:Lease={
  acquired_at:100,released_at:null,
  request:{
    job_id:'00000000-0000-0000-0000-000000000001',duration_secs:60,
    mapping:{machine:'box',origin:'local',project:'project',remote:'remote',path:'/src',source:'git'},
    key:{provider:'instabox',account:'owner',resource:'box1'},environment:'env'
  }
}

describe('Activity recovery',()=>{
  it('keeps overdue jobs outstanding and displays age across clock changes',()=>{
    expect(review(lease,90).age).toBe('0s')
    expect(review(lease,159)).toEqual({age:'59s',overdue:false,due:160})
    expect(review(lease,160)).toEqual({age:'1m',overdue:true,due:160})
    expect(review(lease,3760).age).toBe('1h 1m')
  })
  it('reads only local data and requires confirmation for the selected owner',async()=>{
    const ipc=vi.mocked(invoke)
    ipc.mockResolvedValueOnce({machines:[],journal:[],paused:true,mappings:[]}).mockResolvedValueOnce([lease])
    await read()
    expect(await readLeases()).toEqual([lease])
    await expect(releaseLease(lease,false)).rejects.toMatch(/Confirm/)
    expect(ipc.mock.calls).toEqual([['cached'],['outstanding_leases']])
    await releaseLease(lease,true)
    expect(ipc).toHaveBeenLastCalledWith('release_lease',{owner:{
      job_id:lease.request.job_id,origin:'local',project:'project'
    }})
  })
  it('rejects invalid rows instead of presenting them for release',async()=>{
    vi.mocked(invoke).mockResolvedValueOnce([{...lease,released_at:120}])
    await expect(readLeases()).rejects.toThrow()
  })
})
