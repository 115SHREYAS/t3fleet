// Host integration contract. No network listener, credential forwarding or T3 interception.
// Call from a trusted pre-dispatch integration only when the host explicitly opts in.
import {randomUUID} from 'node:crypto'
import {isDeepStrictEqual} from 'node:util'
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
  let expires
  if(config.key.provider==='boat'){
    const t=await operation('runtime')
    expires=t.expires
    requireThat(Number.isSafeInteger(t.expires) && t.expires>=Math.ceil(clock()/1000)+job.runtime_secs+60,'runtime_insufficient')
  }
  signal?.throwIfAborted()
  return {mapping:target,key:config.key,expires,environmentId:env,projectId:target.remote,workspace:target.path,
    login:'unverified',revision:job.revision?'pending':'unspecified',expectedRevision:job.revision,
    shared:power?.shared??false,wakeIssued:power?.issued??false,operation:power?.operation}
}

function owner(job) {
  return {job_id:job.clientRequestId,origin:job.origin,project:job.project}
}

// Call only after T3 confirms the job ended or never started. A lost release can be retried.
export async function releaseJob(job,host) {
  const reply=await host.leaseRelease(owner(job))
  requireThat(reply?.result==='lease' && reply.data.status==='released','release_unconfirmed')
}

async function admit(job,host,options,duration_secs) {
  const {mapping,key,expires,...destination}=await beforeDispatch(job,host,options)
  if(job.revision)requireThat(host.enforcesCleanRevision===true,'revision_guard_required')
  requireThat(await host.canDelegate(destination.environmentId,destination.projectId,job.provider)===true,'access_denied')
  options.signal?.throwIfAborted()
  const request={job_id:job.clientRequestId,mapping,key,environment:destination.environmentId,duration_secs}
  let reply
  try {reply=await host.leaseAcquire(request)} catch { /* Reconcile a lost local reply by UUID. */ }
  if(!reply || (reply.result==='blocked' && reply.data==='local_unavailable')){
    reply=await host.leaseStatus(owner(job))
  }
  requireThat(reply?.result==='lease' && reply.data.status==='active' &&
    isDeepStrictEqual(reply.data.request,request),'lease_unconfirmed')
  options.signal?.throwIfAborted()
  if(key.provider==='boat'){
    requireThat(expires>=Math.ceil((options.clock??Date.now)()/1000)+job.runtime_secs+60,'runtime_insufficient')
  }
  return destination
}

// Claim must be an atomic, durable insert keyed by the caller's stable job ID.
// The native host owns delegation, pending first-step checks and reconciliation.
export async function dispatchOnce(job,host,options) {
  requireThat(options?.enabled===true && job.intent==='dispatch' && !!job.clientRequestId,'disabled')
  const id=job.clientRequestId
  requireThat(/^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(id) && /[1-9a-f]/.test(id),'invalid_job_id')
  const duration_secs=job.duration_secs??job.runtime_secs
  requireThat(Number.isSafeInteger(duration_secs) && duration_secs>0 && duration_secs<=86400,'invalid_duration')
  async function reconcile() {
    const result=await host.reconcile(id)
    if(result?.taskId)await host.record(id,result.taskId)
    return result
  }
  requireThat(typeof host.releaseClaim==='function','claim_recovery_required')
  if(!await host.claim(id))return reconcile()
  let destination
  try {
    destination=await admit(job,host,options,duration_secs)
  } catch(error) {
    // No submission was attempted. Preserve any lease for an exact retry.
    await host.releaseClaim(id)
    throw error
  }
  let result
  try {
    result=await host.delegate(id,destination)
    if(result?.taskId)await host.record(id,result.taskId)
    else if(result?.submitted!==false)throw Error('unknown_submission')
  } catch {
    return reconcile()
  }
  // Only an authoritative refusal can establish that no task was created.
  if(!result.taskId)await releaseJob(job,host)
  return result
}
