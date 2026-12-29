// Host integration contract. No network listener, credential forwarding or T3 interception.
// Call from a trusted pre-dispatch integration only when the host explicitly opts in.
import {randomUUID} from 'node:crypto'
import {isDeepStrictEqual} from 'node:util'
import {setTimeout as delay} from 'node:timers/promises'

function requireThat(condition, reason) {
  if (!condition) throw new Error(reason)
}
async function mapped(job,host) {
  const cache=await host.list({origin:job.origin,project:job.project})
  requireThat(cache.result==='cached','registry_unavailable')
  const match=cache.data.mappings.filter(m=>m.origin===job.origin && m.project===job.project && m.machine===job.machine)
  const machine=cache.data.machines.find(e=>e.machine.name===job.machine)?.machine
  requireThat(machine && match.length===1,'unmapped')
  return {machine,target:match[0]}
}

// Native callbacks must classify errors from trusted results. A network exception is never authority to wake.
export async function beforeDispatch(job,host,options={}) {
  requireThat(options.enabled===true && job.intent==='dispatch','disabled')
  return preflight(job,host,options,await mapped(job,host))
}

async function preflight(job,host,{signal,wait=delay,clock=Date.now},first) {
  const {machine,project,origin}=job
  const {machine:config,target}=first
  requireThat(config.enabled && config.service && config.linked && config.stable && config.login && config.environment,'setup_required')
  if(job.revision)requireThat(target.source==='git' && /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(job.revision),'revision_unverified')
  if(config.key.provider==='boat')requireThat(Number.isSafeInteger(job.runtime_secs)&&job.runtime_secs>0,'runtime_unknown')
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
  requireThat(isDeepStrictEqual(first,await mapped(job,host)),'mapping_changed')
  await host.prepare({...args,request_id:randomUUID(),action:'connected'})
  let expires
  if(config.key.provider==='boat'){
    const t=await operation('runtime')
    expires=t.expires
    requireThat(Number.isSafeInteger(t.expires) && t.expires>=Math.ceil(clock()/1000)+job.runtime_secs+60,'runtime_insufficient')
  }
  signal?.throwIfAborted()
  return {expires,environmentId:env,projectId:target.remote,workspace:target.path,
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

function requireActive(reply,request) {
  requireThat(reply?.result==='lease' && reply.data.status==='active' &&
    isDeepStrictEqual(reply.data.request,request),'lease_unconfirmed')
}

async function admit(job,host,options,first,request) {
  const destination=await preflight(job,host,options,first)
  if(job.revision)requireThat(host.enforcesCleanRevision===true,'revision_guard_required')
  requireThat(await host.canDelegate(destination.environmentId,destination.projectId,job.provider)===true,'access_denied')
  options.signal?.throwIfAborted()
  let reply
  try {reply=await host.leaseAcquire(request)} catch { /* Reconcile a lost local reply by UUID. */ }
  if(!reply || (reply.result==='blocked' && reply.data==='local_unavailable')){
    reply=await host.leaseStatus(owner(job))
  }
  requireActive(reply,request)
  return destination
}

// claim returns the original durable binding. Only beginSubmission may advance
// preflight to submitting, atomically and once, even after a caller restarts.
// The native host owns delegation, pending first-step checks and reconciliation.
export async function dispatchOnce(job,host,options) {
  requireThat(options?.enabled===true && job.intent==='dispatch' && !!job.clientRequestId,'disabled')
  const id=job.clientRequestId
  requireThat(/^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(id) && /[1-9a-f]/.test(id),'invalid_job_id')
  const duration_secs=job.duration_secs??job.runtime_secs
  requireThat(Number.isSafeInteger(duration_secs) && duration_secs>0 && duration_secs<=86400,'invalid_duration')
  const first=await mapped(job,host)
  const {machine,target}=first
  const request={job_id:id,mapping:target,key:machine.key,environment:machine.environment,duration_secs}
  const binding={request,revision:job.revision??null,provider:job.provider??null,runtime_secs:job.runtime_secs??0}
  const claim=await host.claim(id,binding)
  requireThat(isDeepStrictEqual(claim.binding,binding),'id_conflict')

  async function finish(result) {
    if(result?.taskId)await host.record(id,result.taskId)
    else if(result?.submitted===false){
      // Persist a definitive refusal before release so a failed release can be retried.
      if(claim.phase!=='refused')await host.record(id,null)
      await releaseJob(job,host)
    }
    return result
  }
  if(claim.phase==='refused')return finish({submitted:false})
  if(claim.phase==='submitting')return finish(await host.reconcile(id))
  requireThat(claim.phase==='preflight','unknown_claim')
  const {expires,...destination}=await admit(job,host,options,first,request)
  if(await host.beginSubmission(id)!==true)return finish(await host.reconcile(id))
  try {
    // Policy and lease state can change while the host persists submission intent.
    requireThat(isDeepStrictEqual(first,await mapped(job,host)),'mapping_changed')
    const lease=await host.leaseStatus(owner(job))
    requireActive(lease,request)
    options.signal?.throwIfAborted()
    const seconds=(options.clock??Date.now)()/1000
    requireThat(Number.isSafeInteger(lease.data.acquired_at) && seconds<lease.data.acquired_at+duration_secs,'lease_unconfirmed')
    if(machine.key.provider==='boat'){
      requireThat(expires>=Math.ceil(seconds)+job.runtime_secs+60,'runtime_insufficient')
    }
  } catch(error) {
    // Only the winner can prove it has not called delegate yet.
    await host.resetSubmission(id)
    throw error
  }
  let result
  try {result=await host.delegate(id,destination)} catch { /* Submission may have succeeded. */ }
  if(!result?.taskId && result?.submitted!==false)result=await host.reconcile(id)
  return finish(result)
}
