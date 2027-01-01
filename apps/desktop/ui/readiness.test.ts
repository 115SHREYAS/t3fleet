import {describe,it,expect,vi} from 'vitest'
import {invoke} from '@tauri-apps/api/core'
import {emptyMachine} from './model'
import {clearChecks,command,detected,evidence,identity,parseResult,prompt,verify,type Verification} from './readiness'
vi.mock('@tauri-apps/api/core',()=>({invoke:vi.fn()}))
const ipc=vi.mocked(invoke)
const machine={...emptyMachine(),name:'box',key:{provider:'boat' as const,account:'ac',resource:'bx_test'},environment:'dest'}
const now=Math.floor(Date.now()/1000)
const v:Verification={id:crypto.randomUUID(),expires:now+590,reported:null,link:null,
  target:{machine:'box',origin:'here',key:machine.key,environment:'dest'}}
const answer={...v,link:{answered:{environment:'dest'}},reported:now}
const linux={id:v.id,environment:'dest',service:'enabled_active_linger',login:'credentials'} as const

describe('readiness review',()=>{
  it('uses only local commands, accepts one link and leaves the other checks unknown',async()=>{
    ipc.mockResolvedValueOnce(v).mockResolvedValueOnce(answer)
    const session=await verify(machine)
    const result=evidence(await verify(machine,session))
    expect(result.linked[0]).toBe('Agent reported')
    expect(result.service[0]).toBe('Unknown')
    expect(result.login[0]).toBe('Unknown')
    expect(result.stable[0]).toBe('Manual check')
    expect(evidence(v).linked[0]).toBe('Unknown')
    expect(evidence(v,undefined,true).linked[0]).toBe('Waiting')
    expect(detected(answer)).toEqual(['linked'])
    expect(detected(answer,linux)).toEqual(['service','linked'])
    expect(detected(v,{...linux,service:'unknown'})).toEqual([])
    expect(ipc.mock.calls).toEqual([
      ['begin_verification',{machine:'box',key:machine.key,environment:'dest'}],['verification',{id:v.id}]
    ])
    expect(machine).toMatchObject({linked:false,enabled:false,automatic:false,allow_snapshot:false})
    expect(prompt(v)).toContain('may wake')
    expect(prompt(v)).toContain(JSON.stringify(v.target))
    expect(command(v)).toContain(v.id)
    expect(command(v)).not.toContain('__ENVIRONMENT__')
  })
  it('rejects stale, malformed and redirected results',async()=>{
    for(const change of [
      {id:crypto.randomUUID()},{target:{...v.target,origin:'different'}},
      {expires:now-1},{reported:now-900},{link:{answered:{environment:'wrong'}}},{link:true}
    ]){
      ipc.mockResolvedValueOnce({...answer,...change})
      await expect(verify(machine,v)).rejects.toBeDefined()
    }
    for(const change of [{name:'new'},{environment:'new'},...[
      {account:'new'},{resource:'new'},{provider:'instabox' as const}
    ].map(p=>({key:{...machine.key,...p}}))]){
      const edited={...machine,...change}
      expect(identity(edited)).not.toBe(identity(machine))
      ipc.mockResolvedValueOnce(answer)
      await expect(verify(edited,v)).rejects.toBe('identity_mismatch')
    }
  })
  it('scopes the redacted Linux result and distinguishes credentials from a working login',()=>{
    expect(parseResult(v,JSON.stringify(linux))).toEqual(linux)
    for(const change of [{id:crypto.randomUUID()},{environment:'wrong'},{login:true},{text:'other data'}]){
      expect(parseResult(v,JSON.stringify({...linux,...change}))).toBeUndefined()
    }
    expect(parseResult({...v,expires:now-1},JSON.stringify(linux))).toBeUndefined()
    expect(parseResult(v,'garbage')).toBeUndefined()
    const partial=evidence({...v,link:'denied',reported:now},linux)
    expect(partial.linked[0]).toBe('Access denied')
    expect(partial.service[0]).toBe('Configured')
    expect(partial.login[0]).toBe('Credentials found')
    expect(evidence(v,{...linux,service:'no_linger',login:'unknown'}).service[0]).toBe('Needs attention')
    expect(evidence(v,{...linux,service:'inactive'}).service[0]).toBe('Needs attention')
    expect(evidence(v,{...linux,service:'not_enabled'}).service[0]).toBe('Needs attention')
    expect(evidence({...v,link:'unknown',reported:now}).linked[0]).toBe('Unknown')
  })
  it('clears old confirmations and wake permissions on reassignment',()=>{
    const draft={...machine,linked:true,login:true,service:true,stable:true,enabled:true,automatic:true,allow_snapshot:true}
    clearChecks(draft)
    expect(draft).toEqual(machine)
  })
})
