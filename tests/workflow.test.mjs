import test from 'node:test'
import assert from 'node:assert/strict'
import {beforeDispatch,dispatchOnce} from '../optional/dispatch.mjs'
import {evaluate} from '../optional/watchdog.mjs'
const job={machine:'box',origin:'local',project:'one',intent:'dispatch',clientRequestId:'unique'}
function fake(status) {
  let t=0
  const claimed=new Set()
  const host={
    wakes:0,dispatches:0,
    list:async()=>({result:'cached',data:{
      machines:[{machine:{name:'box',key:{provider:'instabox',account:'owner',resource:'vm_1'},enabled:true,login:true,linked:true,service:true,stable:true,environment:'env'}}],
      mappings:[{machine:'box',project:'one',origin:'local',remote:'remote',path:'/src',source:'git'}]
    }}),
    prepare:async r=>{
      if(r.action==='prepare')host.wakes++
      return {result:'ticket',data:{...r,id:r.request_id,phase:{status:'running'},issued:true}}
    },
    environment:async()=>({environmentId:'env',valid:true,status}),
    project:async()=>({id:'remote',workspaceRoot:'/src'}),
    agentAvailable:async()=>true,
    claim:async id=>{if(claimed.has(id))return false;claimed.add(id);return true},
    release:async id=>claimed.delete(id),
    record:async()=>{},reconcile:async()=>({taskId:'existing'}),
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
  const s={verified:true,provider:'boat',machine:'box',lastActivity:0,expires:4000,runningTasks:0,pendingTasks:0,activeConnections:0,cancelled:false}
  const c={enabled:true,graceSeconds:30}
  const a=evaluate({...s,at:1000},null,1000,c)
  const b=evaluate({...s,at:1015},a,1015,c)
  assert.equal(evaluate({...s,at:1030},b,1030,c).state,'review')
  assert.equal(evaluate({...s,at:1030,cancelled:true},b,1030,c).state,'hold')
  assert.equal(evaluate({...s,at:1040},b,1040,c).state,'grace')
})
