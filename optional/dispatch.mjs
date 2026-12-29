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
  const first=await cached()
  const {machine:config,target}=first
  const env=config.environment
  const args={machine,project,origin,runtime_secs:job.runtime_secs??0}
  async function operation(action) {
    const request={...args,action,request_id:randomUUID()}
    const end=clock()+(config.key.provider==='boat'?120000:55000)
    try {
      for (;;) {
        signal?.throwIfAborted()
        const r=await host.prepare(request)
        requireThat(r.result==='ticket',r.data??'unavailable')
        const t=r.data
        requireThat(t.id===request.request_id && t.machine===machine && t.origin===origin && t.project===project,'request_mismatch')
        if(t.phase.status==='running')return t
        requireThat(['approval','inspecting','waking','starting'].includes(t.phase.status),t.phase.reason??'blocked')
        requireThat(clock()<end,'deadline')
        await wait(1000,undefined,{signal})
      }
    } catch (error) {
      // Best effort, including interruption before the first acknowledgement.
      try {await host.prepare({...request,action:'cancel'})} catch {}
      throw error
    }
  }
  const link=async()=>{
    signal?.throwIfAborted()
    const result=await host.environment(env)
    requireThat(result.environmentId===env,'environment_mismatch')
    if(result.status==='reachable')return true
    requireThat(result.status==='unreachable' && result.valid===true,'repair_link')
    return false
  }
  let power
  if(!await link()){
    power=await operation('prepare')
    const end=clock()+60000
    while(!await link()){
      requireThat(clock()<end,'t3_timeout')
      await wait(5000,undefined,{signal})
    }
  }
  const projectInfo=await host.project(env,target.remote)
  requireThat(projectInfo.id===target.remote && !projectInfo.deletedAt && !projectInfo.archivedAt && projectInfo.workspaceRoot===target.path,'workspace_mismatch')
  requireThat(await host.agentAvailable(env,job.provider)===true,'agent_unavailable')
  const latest=await cached()
  requireThat(JSON.stringify(first)===JSON.stringify(latest),'mapping_changed')
  await host.prepare({...args,request_id:randomUUID(),action:'connected'})
  if(config.key.provider==='boat'){
    const t=await operation('runtime')
    requireThat(Number.isSafeInteger(t.expires) && t.expires>=Math.ceil(clock()/1000)+job.runtime_secs+60,'runtime_insufficient')
  }
  signal?.throwIfAborted()
  return {environmentId:env,projectId:target.remote,workspace:target.path,
    login:'unverified',revision:job.revision?'pending':'unspecified',expectedRevision:job.revision,
    shared:power?.shared??false,wakeIssued:power?.issued??false,operation:power?.operation}
}

// Claim must be an atomic, durable insert keyed by the caller's stable job ID.
// The native host owns delegation, pending first-step checks and reconciliation.
export async function dispatchOnce(job,host,options) {
  requireThat(options?.enabled===true && job.intent==='dispatch' && !!job.clientRequestId,'disabled')
  if(!await host.claim(job.clientRequestId))return host.reconcile(job.clientRequestId)
  const destination=await beforeDispatch(job,host,options)
  if(job.revision)requireThat(host.enforcesCleanRevision===true,'revision_guard_required')
  try {
    const result=await host.delegate(job.clientRequestId,destination)
    await host.record(job.clientRequestId,result.taskId)
    return result
  } catch {
    return host.reconcile(job.clientRequestId)
  }
}
