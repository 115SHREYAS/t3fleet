// Run from bridge.py against its private coordinator and simulated Boat CLI.
import assert from 'node:assert/strict'
import {spawn} from 'node:child_process'
import {randomUUID} from 'node:crypto'
import {existsSync,writeFileSync} from 'node:fs'
import {createInterface} from 'node:readline'
import {setTimeout as delay} from 'node:timers/promises'
import {dispatchOnce,releaseJob} from '../optional/dispatch.mjs'

const options={enabled:true,wait:()=>delay(25)}
const clients=[], tickets=new Map(), tasks=new Map(), recorded=new Map(), claims=new Set()
const reconciled=[], checked=[]
async function connect(project,loseReply) {
  const child=spawn(process.argv[2],[],{stdio:['pipe','pipe','inherit']})
  clients.push(child)
  const lines=createInterface({input:child.stdout})[Symbol.asyncIterator]()
  async function rpc(method,params,id=randomUUID()){
    child.stdin.write(JSON.stringify({jsonrpc:'2.0',id,method,params})+'\n')
    const reply=JSON.parse((await lines.next()).value)
    assert.equal(reply.id,id)
    assert.ok(reply.result,JSON.stringify(reply.error))
    return reply.result
  }
  await rpc('initialize',{protocolVersion:'2025-06-18',capabilities:{},clientInfo:{name:'fixture',version:'1'}})
  child.stdin.write('{"jsonrpc":"2.0","method":"notifications/initialized"}\n')
  const tool=async(name,args)=>(await rpc('tools/call',{name,arguments:args})).structuredContent
  const job={machine:'test',intent:'dispatch',origin:'here',project,runtime_secs:100,clientRequestId:randomUUID()}
  const owner={job_id:job.clientRequestId,origin:job.origin,project}
  const host={
    list:args=>tool('sandbox_list',args),
    prepare:async args=>{
      const r=await tool('sandbox_prepare',args)
      if(args.action==='prepare'){
        tickets.set(project,r.data)
        if(tickets.size===2)writeFileSync('ready','')
      }
      return r
    },
    leaseAcquire:async args=>{
      const r=await tool('sandbox_lease_acquire',args)
      if(loseReply && args.job_id===owner.job_id)throw Error('lost acquisition reply')
      return r
    },
    leaseStatus:args=>tool('sandbox_lease_status',args),
    leaseRelease:args=>tool('sandbox_lease_release',args),
    environment:async environmentId=>({environmentId,valid:true,status:existsSync('awake')?'reachable':'unreachable'}),
    project:async()=>({id:project,workspaceRoot:'/'+project}),
    agentAvailable:async()=>true,
    canDelegate:async(env,id)=>{checked.push(id);return env==='fixture' && id===project},
    claim:async id=>{if(claims.has(id))return false;claims.add(id);return true},
    releaseClaim:async id=>claims.delete(id),
    record:async(id,taskId)=>recorded.set(id,taskId),
    reconcile:async id=>{reconciled.push(id);return tasks.get(id)},
    delegate:async(id,destination)=>{
      assert.equal(id,owner.job_id)
      assert.equal(destination.projectId,project)
      assert.equal(destination.environmentId,'fixture')
      assert.equal((await host.leaseStatus(owner)).data.status,'active')
      assert.ok(!tasks.has(id))
      const task={taskId:randomUUID()}
      tasks.set(id,task)
      if(loseReply)throw Error('lost submission reply')
      return task
    }
  }
  return {job,owner,host}
}

try {
  const a=await connect('one',false), b=await connect('two',true)
  const run=({job,host})=>dispatchOnce(job,host,options)
  const results=await Promise.all([run(a),run(b)])
  assert.equal(tickets.get('one').operation,tickets.get('two').operation)
  assert.ok([...tickets.values()].every(t=>t.shared && t.issued))
  assert.deepEqual(checked.sort(),['one','two'])
  assert.equal(tasks.size,2)
  assert.notEqual(results[0].taskId,results[1].taskId)
  assert.equal(recorded.get(a.owner.job_id),results[0].taskId)
  assert.equal(recorded.get(b.owner.job_id),results[1].taskId)
  assert.deepEqual(reconciled,[b.owner.job_id])
  assert.deepEqual(await run(b),results[1])
  assert.deepEqual(reconciled,[b.owner.job_id,b.owner.job_id])
  assert.equal(tasks.size,2)
  for(const method of ['leaseStatus','leaseRelease']){
    assert.deepEqual(await a.host[method]({...a.owner,project:'two'}),{result:'blocked',data:'identity_mismatch'})
    assert.deepEqual(await a.host[method]({...a.owner,job_id:randomUUID()}),{result:'blocked',data:'invalid_input'})
  }
  // Simulated T3 completion of one job cannot release the other.
  await releaseJob(a.job,a.host)
  assert.equal((await a.host.leaseStatus(a.owner)).data.status,'released')
  assert.equal((await b.host.leaseStatus(b.owner)).data.status,'active')
  await releaseJob(b.job,b.host)
  assert.equal((await b.host.leaseStatus(b.owner)).data.status,'released')

  // Already running. An explicit refusal after admission releases just this job.
  const failed={...a.job,clientRequestId:randomUUID()}
  const scope={...a.owner,job_id:failed.clientRequestId}
  a.host.delegate=async()=>{
    assert.equal((await a.host.leaseStatus(scope)).data.status,'active')
    return {submitted:false}
  }
  assert.deepEqual(await dispatchOnce(failed,a.host,options),{submitted:false})
  assert.equal((await a.host.leaseStatus(scope)).data.status,'released')
  assert.equal(checked.length,3)
} finally {
  for(const child of clients)child.kill()
}
