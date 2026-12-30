import test from 'node:test'
import assert from 'node:assert/strict'
import {beforeDispatch,dispatchOnce} from '../optional/dispatch.mjs'
import {evaluate} from '../optional/watchdog.mjs'
import {claimStore} from './claims.mjs'
const job={machine:'box',origin:'local',project:'one',intent:'dispatch',clientRequestId:'9d24ff3b-e0ab-46ff-9cce-c4a915d550ec',duration_secs:120}
function fake(status,rows) {
  let t=0,lease
  const host={
    wakes:0,dispatches:0,
    list:async()=>({result:'cached',data:{
      machines:[{machine:{name:'box',key:{provider:'instabox',account:'owner',resource:'box1'},enabled:true,login:true,linked:true,service:true,stable:true,environment:'env'}}],
      mappings:[{machine:'box',project:'one',origin:'local',remote:'remote',path:'/src',source:'git'}]
    }}),
    prepare:async r=>{
      if(r.action==='prepare')host.wakes++
      return {result:'ticket',data:{...r,id:r.request_id,phase:{status:'running'},issued:true}}
    },
    environment:async()=>({environmentId:'env',valid:true,status}),
    project:async()=>({id:'remote',workspaceRoot:'/src'}),
    agentAvailable:async()=>true,
    canDelegate:async()=>true,
    leaseAcquire:async request=>lease={result:'lease',data:{request,status:'active',acquired_at:0}},
    leaseStatus:async()=>lease,
    ...claimStore(rows),
    reconcile:async()=>({taskId:'existing'}),
    delegate:async()=>({taskId:String(++host.dispatches)})
  }
  return {host,options:{enabled:true,clock:()=>t,wait:async ms=>{t+=ms}}}
}
for(const status of ['expired','denied','missing','unknown']){
  test(status+' never wakes or dispatches',async()=>{
    const {host,options}=fake(status)
    await assert.rejects(dispatchOnce(job,host,options),/repair_link/)
    assert.equal(host.wakes+host.dispatches,0)
  })
}
test('reachable skips wake and reconciles duplicate dispatch',async()=>{
  const {host,options}=fake('reachable')
  await dispatchOnce(job,host,options)
  await dispatchOnce(job,host,options)
  assert.equal(host.wakes,0);assert.equal(host.dispatches,1)
})
test('a repaired link can retry the same unsubmitted job',async()=>{
  const {host,options}=fake('expired')
  await assert.rejects(dispatchOnce(job,host,options),/repair_link/)
  host.environment=async()=>({environmentId:'env',status:'reachable'})
  await dispatchOnce(job,host,options)
  assert.equal(host.dispatches,1)
})
async function busyBoat() {
  const {host,options}=fake('reachable')
  const cache=await host.list()
  const key={provider:'boat',account:'owner',resource:'bx_1'}
  cache.data.machines[0].machine.key=key
  host.list=async()=>cache
  const requests=[]
  host.prepare=async r=>{
    if(r.action==='connected')return {result:'recorded'}
    requests.push(r)
    if(requests.length===1)return {result:'blocked',data:'busy'}
    return {result:'ticket',data:{...r,id:r.request_id,expires:1000,phase:{status:requests.length===2?'inspecting':'running'}}}
  }
  return {host,options,cache,requests,key}
}
test('a busy Boat runtime check retries its UUID and then only polls',async()=>{
  const {host,options,requests,key}=await busyBoat()
  await dispatchOnce({...job,runtime_secs:100},host,options)
  assert.deepEqual(requests.map(r=>r.action),['runtime','runtime','poll'])
  assert.equal(new Set(requests.map(r=>r.request_id)).size,1)
  assert.deepEqual(requests[0].expected_key,key)
  assert.equal(requests[0].expected_environment,'env')
  assert.equal(host.dispatches,1)
})
test('remapping during a busy Boat runtime check prevents dispatch',async()=>{
  const {host,options,cache}=await busyBoat()
  const wait=options.wait
  options.wait=async ms=>{
    cache.data.mappings[0].remote='replacement'
    await wait(ms)
  }
  await assert.rejects(dispatchOnce({...job,runtime_secs:100},host,options),/mapping_changed/)
  assert.equal(host.dispatches,0)
})
test('lost acknowledgement never creates a replacement',async()=>{
  const {host,options}=fake('reachable')
  host.delegate=async()=>{host.dispatches++;throw Error('lost')}
  assert.deepEqual(await dispatchOnce(job,host,options),{taskId:'existing'})
  await dispatchOnce(job,host,options);assert.equal(host.dispatches,1)
})
test('broken T3 times out after one wake',async()=>{
  const {host,options}=fake('unreachable')
  await assert.rejects(beforeDispatch(job,host,options),/t3_timeout/)
  assert.equal(host.wakes,1);assert.equal(host.dispatches,0)
})
test('a late successful reconnect cannot authorize delegation',async()=>{
  const {host,options}=fake('unreachable')
  const initial=host.environment
  host.environment=async()=>{
    if(!host.wakes)return initial()
    await options.wait(65000)
    return {environmentId:'env',status:'reachable'}
  }
  await assert.rejects(dispatchOnce(job,host,options),/t3_timeout/)
  assert.equal(host.dispatches,0)
})
test('missing revision guard prevents even a wake',async()=>{
  const {host,options}=fake('unreachable')
  await assert.rejects(dispatchOnce({...job,revision:'a'.repeat(40)},host,options),/revision_guard_required/)
  assert.equal(host.wakes,0)
})
test('stale workspace fails closed',async()=>{
  const {host,options}=fake('reachable')
  host.project=async()=>({id:'remote',workspaceRoot:'/other'})
  await assert.rejects(beforeDispatch(job,host,options),/workspace_mismatch/)
  assert.equal(host.dispatches,0)
})
test('watchdog requires continuous idle evidence and honors cancellation',()=>{
  const s={verified:true,owned:true,outputsVerified:true,outstandingLeases:0,run:'run',operation:'id',account:'account',environment:'env',provider:'boat',machine:'box',lastActivity:0,expires:4000,runningTasks:0,pendingTasks:0,activeConnections:0,cancelled:false}
  const c={enabled:true,graceSeconds:30}
  const a=evaluate({...s,at:1000,tasksAt:1000},null,1000,c)
  const b=evaluate({...s,at:1015,tasksAt:1015},a,1015,c)
  assert.equal(evaluate({...s,at:1030,tasksAt:1030},b,1030,c).state,'review')
  assert.equal(evaluate({...s,at:1030,tasksAt:1030,cancelled:true},b,1030,c).state,'hold')
  for(const change of [{owned:false},{outputsVerified:false},{outstandingLeases:1},{activeConnections:1},
    {tasksAt:1014},{tasksAt:1031},{pendingTasks:1},{runningTasks:1},{operation:''}])
    assert.equal(evaluate({...s,at:1030,tasksAt:1030,...change},b,1030,c).state,'hold')
  for(const change of [{account:'other'},{lastActivity:1},{expires:5000},{tasksAt:1029}])
    assert.equal(evaluate({...s,at:1030,tasksAt:1030,...change},b,1030,c).state,'grace')
  assert.equal(evaluate({...s,at:1040,tasksAt:1040},b,1040,c).state,'grace')
})

test('denied access, stale targets and unconfirmed leases prevent dispatch',async()=>{
  for(const failure of ['denied','missing','other','released','overdue']){
    const {host,options}=fake('reachable')
    host.canDelegate=async()=>failure!=='denied'
    host.leaseAcquire=async request=>{
      assert.notEqual(failure,'denied')
      if(failure==='missing')return {result:'blocked',data:'local_unavailable'}
      if(failure==='other')return {result:'lease',data:{status:'active',request:{...request,environment:'elsewhere'}}}
      return {result:'lease',data:{status:failure,request}}
    }
    host.leaseStatus=async()=>({result:'blocked',data:'invalid_input'})
    await assert.rejects(dispatchOnce(job,host,options),failure==='denied'?/access_denied/:/lease_unconfirmed/)
    assert.equal(host.dispatches,0)
  }
})
test('unresolved submission keeps the lease and the original client request ID',async()=>{
  const {host,options}=fake('reachable')
  host.delegate=async()=>{host.dispatches++;throw Error('timeout')}
  host.reconcile=async id=>{assert.equal(id,job.clientRequestId);return {status:'unknown'}}
  host.leaseRelease=async()=>assert.fail('possibly running')
  for(let i=0;i<2;i++)assert.deepEqual(await dispatchOnce(job,host,options),{status:'unknown'})
  assert.equal(host.dispatches,1)
})
test('a failed preflight permits a fresh access check',async()=>{
  const {host,options}=fake('reachable')
  let checks=0
  host.canDelegate=async()=>++checks>1
  await assert.rejects(dispatchOnce(job,host,options),/access_denied/)
  assert.equal(host.dispatches,0)
  assert.deepEqual(await dispatchOnce(job,host,options),{taskId:'1'})
  await dispatchOnce(job,host,options)
  assert.equal(checks,2)
  assert.equal(host.dispatches,1)
})
test('abort or Boat expiry before submission allows retry without reopening the lease',async()=>{
  for(const cancel of [true,false]){
    const {host,options}=fake('reachable')
    const controller=new AbortController()
    options.signal=controller.signal
    const list=host.list, prepare=host.prepare
    host.list=async()=>{const r=await list();r.data.machines[0].machine.key.provider='boat';return r}
    host.prepare=async args=>{const r=await prepare(args);r.data.expires=180;return r}
    const begin=host.beginSubmission
    host.beginSubmission=async id=>{
      if(cancel)controller.abort()
      else await options.wait(1000)
      return begin(id)
    }
    host.leaseRelease=async()=>assert.fail('retry still possible')
    await assert.rejects(dispatchOnce({...job,runtime_secs:120},host,options),cancel?/AbortError/:/runtime_insufficient/)
    assert.equal(host.dispatches,0)
    host.beginSubmission=begin
    host.prepare=async args=>{const r=await prepare(args);r.data.expires=300;return r}
    await dispatchOnce({...job,runtime_secs:120},host,{...options,signal:undefined})
    assert.equal(host.dispatches,1)
  }
})

test('interrupted preflight is resumable and only one caller can commit submission',async()=>{
  const rows=new Map(), first=fake('reachable',rows), retry=fake('reachable',rows)
  const reached=Promise.withResolvers(), resume=Promise.withResolvers()
  first.host.canDelegate=async()=>{reached.resolve();return resume.promise}
  const interrupted=dispatchOnce(job,first.host,first.options)
  await reached.promise
  assert.equal(rows.get(job.clientRequestId).phase,'preflight')
  await dispatchOnce(job,retry.host,retry.options)
  assert.equal(rows.get(job.clientRequestId).phase,'submitting')
  resume.resolve(true)
  await interrupted
  assert.equal(first.host.dispatches,0)
  assert.equal(retry.host.dispatches,1)
})
test('conflicting scope or destination never sees the original task',async()=>{
  const {host,options}=fake('reachable')
  await dispatchOnce(job,host,options)
  host.reconcile=async()=>assert.fail('wrong job')
  const list=host.list
  for(const other of [{origin:'other'},{project:'other'},{machine:'other'},{}]){
    host.list=async()=>{
      const r=await list()
      Object.assign(r.data.mappings[0],other)
      r.data.machines[0].machine.name=other.machine??job.machine
      if(!Object.keys(other).length)r.data.mappings[0].path='/new'
      return r
    }
    await assert.rejects(dispatchOnce({...job,...other},host,options),/id_conflict/)
  }
})
test('direct and reconciled refusals survive a failed scoped release',async()=>{
  for(const lost of [false,true]){
    const rows=new Map(), {host,options}=fake('reachable',rows)
    host.delegate=async()=>{if(lost)throw Error('lost');return {submitted:false}}
    host.reconcile=async()=>({submitted:false})
    host.leaseRelease=async()=>({result:'blocked',data:'storage'})
    await assert.rejects(dispatchOnce(job,host,options),/release_unconfirmed/)
    const retry=fake('reachable',rows)
    retry.host.reconcile=async()=>assert.fail('definitive refusal already recorded')
    let released
    retry.host.leaseRelease=async scope=>{released=scope;return {result:'lease',data:{status:'released'}}}
    assert.deepEqual(await dispatchOnce(job,retry.host,retry.options),{submitted:false})
    assert.deepEqual(released,{job_id:job.clientRequestId,origin:job.origin,project:job.project})
    assert.equal(retry.host.dispatches,0)
  }
})
test('the winner rechecks policy and the exact lease after persisting intent',async()=>{
  for(const change of ['disabled','released','overdue','mismatch','delayed']){
    const rows=new Map(), {host,options}=fake('reachable',rows)
    const {list,leaseStatus,beginSubmission}=host
    host.beginSubmission=async id=>{
      const won=await beginSubmission(id)
      if(change==='disabled'){
        host.list=async()=>{const r=await list();r.data.machines[0].machine.enabled=false;return r}
      } else {
        const {data}=await leaseStatus()
        if(change==='delayed')await options.wait(job.duration_secs*1000)
        else if(change==='mismatch')data.request={...data.request,environment:'other'}
        else data.status=change
      }
      return won
    }
    await assert.rejects(dispatchOnce(job,host,options),change==='disabled'?/mapping_changed/:/lease_unconfirmed/)
    assert.equal(rows.get(job.clientRequestId).phase,'preflight')
    assert.equal(host.dispatches,0)
  }
})
