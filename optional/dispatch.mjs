// Host integration contract. No network listener, credential forwarding or T3 interception.
// Call from a trusted pre-dispatch integration only when the host explicitly opts in.
import {randomUUID} from 'node:crypto'
import {setTimeout as delay} from 'node:timers/promises'

function requireThat(condition, reason) {
  if (!condition) throw new Error(reason)
}
function mapping(cache, job) {
  requireThat(cache.result==='cached','registry_unavailable')
  const match=cache.data.mappings.filter(m=>m.origin===job.origin && m.project===job.project && m.machine===job.machine)
  const machine=cache.data.machines.find(e=>e.machine.name===job.machine)?.machine
  requireThat(machine?.enabled && machine.service && machine.linked && machine.stable && machine.login && machine.environment,'setup_required')
  requireThat(match.length===1,'unmapped')
  const target=match[0]
  if(job.revision)requireThat(target.source==='git' && /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(job.revision),'revision_unverified')
  if(machine.key.provider==='boat')requireThat(Number.isSafeInteger(job.runtime_secs)&&job.runtime_secs>0,'runtime_unknown')
  return {machine,target}
}

// Native callbacks must classify errors from trusted results. A network exception is never authority to wake.
export async function beforeDispatch(job,host,{enabled=false,signal,wait=delay,clock=Date.now}={}) {
  requireThat(enabled===true && job.intent==='dispatch','disabled')
  const {machine,project,origin}=job
  const cached=async()=>mapping(await host.list({origin,project}),job)
  const first=structuredClone(await cached())
  const {machine:config,target}=first
  const env=config.environment
  const args={machine,project,origin,runtime_secs:job.runtime_secs??0,
    expected_environment:env,expected_key:config.key}
  async function bounded(call,end,reason) {
    const remaining=end-clock()
    requireThat(remaining>0,reason)
    let timer
    try {
      const timeout=new Promise((_,reject)=>{timer=setTimeout(()=>reject(new Error(reason)),remaining)})
      const result=await Promise.race([call(),timeout])
      requireThat(clock()<end,reason)
      return result
    } finally {clearTimeout(timer)}
  }
  async function operation(action) {
    const request={...args,action,request_id:randomUUID()}
    const end=clock()+(config.key.provider==='boat'?120000:55000)
    try {
      for (;;) {
        signal?.throwIfAborted()
        const r=await bounded(()=>host.prepare({...request}),end,'deadline')
        if(request.action==='runtime' && r.result==='blocked' && r.data==='busy'){
          await wait(Math.min(1000,end-clock()),undefined,{signal})
          continue
        }
        requireThat(r.result==='ticket',r.data??'unavailable')
        const t=r.data
        requireThat(t.id===request.request_id && t.machine===machine && t.origin===origin && t.project===project,'request_mismatch')
        if(t.phase.status==='running')return t
        requireThat(['approval','inspecting','waking','starting'].includes(t.phase.status),t.phase.reason??'blocked')
        request.action='poll'
        await wait(Math.min(1000,end-clock()),undefined,{signal})
      }
    } catch (error) {
      // Best effort, including interruption before the first acknowledgement.
      try {await bounded(()=>host.prepare({...request,action:'cancel'}),clock()+5000,'deadline')} catch {}
      throw error
    }
  }
  const link=async(end)=>{
    signal?.throwIfAborted()
    const result=await bounded(()=>host.environment(env),end,'t3_timeout')
    requireThat(result.environmentId===env,'environment_mismatch')
    if(result.status==='reachable')return true
    requireThat(result.status==='unreachable' && result.valid===true,'repair_link')
    return false
  }
  let power
  if(!await link(clock()+60000)){
    power=await operation('prepare')
    const end=clock()+60000
    while(!await link(end)){
      await wait(Math.min(5000,end-clock()),undefined,{signal})
    }
  }
  const projectInfo=await host.project(env,target.remote)
  requireThat(projectInfo.id===target.remote && !projectInfo.deletedAt && !projectInfo.archivedAt && projectInfo.workspaceRoot===target.path,'workspace_mismatch')
  requireThat(await host.agentAvailable(env,job.provider)===true,'agent_unavailable')
  await host.prepare({...args,request_id:randomUUID(),action:'connected'})
  const runtime=config.key.provider==='boat'?await operation('runtime'):null
  const latest=await cached()
  requireThat(JSON.stringify(first)===JSON.stringify(latest),'mapping_changed')
  if(runtime){
    requireThat(Number.isSafeInteger(runtime.expires) && runtime.expires>=Math.ceil(clock()/1000)+job.runtime_secs+60,'runtime_insufficient')
  }
  signal?.throwIfAborted()
  return {environmentId:env,projectId:target.remote,workspace:target.path,
    login:'unverified',revision:job.revision?'pending':'unspecified',expectedRevision:job.revision,
    shared:power?.shared??false,wakeIssued:power?.issued??false,operation:power?.operation}
}

// Claim must be an atomic, durable insert keyed by the caller's stable job ID.
// Release only an unsubmitted claim. After delegate is called, always reconcile.
// The native host owns delegation, pending first-step checks and reconciliation.
export async function dispatchOnce(job,host,options) {
  requireThat(options?.enabled===true && job.intent==='dispatch' && !!job.clientRequestId,'disabled')
  requireThat(typeof host.release==='function','claim_release_required')
  if(!await host.claim(job.clientRequestId))return host.reconcile(job.clientRequestId)
  let destination
  try {
    if(job.revision)requireThat(host.enforcesCleanRevision===true,'revision_guard_required')
    destination=await beforeDispatch(job,host,options)
  } catch (error) {
    await host.release(job.clientRequestId)
    throw error
  }
  try {
    const result=await host.delegate(job.clientRequestId,destination)
    await host.record(job.clientRequestId,result.taskId)
    return result
  } catch {
    return host.reconcile(job.clientRequestId)
  }
}
