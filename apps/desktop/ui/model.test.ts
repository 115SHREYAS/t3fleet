import {describe,expect,it} from 'vitest'
import {active,activity,describe as message,emptyMachine,setup,snapshot,type Ticket} from './model'
describe('machine evidence',()=>{
  it('requires stage-specific checks',()=>{
    const m=emptyMachine()
    expect(setup(m)).toBe('Check provider identity')
    m.key.account='a';m.key.resource='b';m.service=true
    expect(setup(m)).toBe('Repair T3 link')
    m.linked=true;m.environment='env'
    expect(setup(m)).toBe('Sign in to the agent')
    m.login=true;m.stable=true
    expect(setup(m)).toBe('Disabled')
    m.enabled=true
    expect(setup(m)).toBe('Enabled')
  })
  it('rejects malformed IPC replies',()=>{
    expect(snapshot.safeParse({machines:[],journal:[],paused:'false',mappings:[]}).success).toBe(false)
  })
  it('separates a wake from an existing running machine',()=>{
    const t:Ticket={id:'id',operation:'op',machine:'box',origin:'local',project:'p',phase:{status:'running'},shared:false,issued:false,started:0,updated:5,deadline:55}
    expect(active(t)).toBe(false)
    expect(activity(t)).toBe('Already running')
    t.issued=true
    expect(activity(t)).toBe('Running after wake')
    t.phase={status:'approval'}
    expect(active(t)).toBe(true)
    expect(message('unknown_outcome')).toContain('may have been sent')
  })
})
