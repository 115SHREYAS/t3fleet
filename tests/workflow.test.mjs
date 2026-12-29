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
      machines:[{machine:{name:'box',key:{provider:'instabox'},enabled:true,login:true,linked:true,service:true,stable:true,environment:'env'}}],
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
test('stale workspace and missing revision guard fail closed',async()=>{
  const {host,options}=fake('reachable')
  await assert.rejects(dispatchOnce({...job,revision:'a'.repeat(40)},host,options),/revision_guard_required/)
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
