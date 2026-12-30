// Advisory only. A review is never authorization to stop or delete.
export function evaluate(sample, previous, now, config={}) {
  const {enabled,idleSeconds=900,graceSeconds=120,maxSampleAge=15}=config
  const reset=reason=>({state:'hold',reason})
  const time=t=>Number.isSafeInteger(t) && t>=0
  if(enabled!==true)return reset('disabled')
  if(![now,idleSeconds,graceSeconds,maxSampleAge,now+graceSeconds].every(time) ||
     idleSeconds<60 || graceSeconds<30 || maxSampleAge<1 || maxSampleAge>15)return reset('invalid_config')
  const ids=[sample?.provider,sample?.account,sample?.machine,sample?.environment,sample?.operation,sample?.run]
  if(ids.some(id=>typeof id!=='string' || !id.trim()) || sample.owned!==true ||
     sample.verified!==true || sample.outputsVerified!==true)return reset('unverified')
  const fresh=t=>time(t) && t<=now && now-t<=maxSampleAge
  if(!fresh(sample.at) || !fresh(sample.tasksAt))return reset('stale_sample')
  if(sample.runningTasks!==0 || sample.pendingTasks!==0 || sample.activeConnections!==0 ||
     sample.outstandingLeases!==0 || sample.cancelled!==false)return reset('activity_or_cancellation')
  if(!time(sample.lastActivity) || sample.at-sample.lastActivity<idleSeconds)return reset('recent_activity')
  if(sample.provider==='boat' && (!time(sample.expires) ||
     sample.expires<=now+graceSeconds))return reset('provider_timer')
  const identity=JSON.stringify([...ids,sample.expires,idleSeconds,graceSeconds,maxSampleAge])
  const continuous=(at,prior)=>time(prior) && at>prior && at-prior<=maxSampleAge
  const same=previous?.identity===identity && previous.lastActivity===sample.lastActivity &&
     previous.state==='grace' && continuous(sample.at,previous.sampleAt) &&
     continuous(sample.tasksAt,previous.tasksAt) && time(previous.until)
  const until=same ? previous.until : now+graceSeconds
  return {state:Math.min(sample.at,sample.tasksAt)>=until?'review':'grace',identity,machine:sample.machine,
    sampleAt:sample.at,tasksAt:sample.tasksAt,lastActivity:sample.lastActivity,until}
}
