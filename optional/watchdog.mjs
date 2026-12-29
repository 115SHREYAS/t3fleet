// Advisory watchdog for use on an independently authorized remote host.
// It has no command or network execution capability. No decision here stops a machine.
export function evaluate(sample, previous, now, config) {
  const {enabled,idleSeconds=900,graceSeconds=120,maxSampleAge=15}=config
  const reset=reason=>({state:'hold',reason})
  if(enabled!==true)return reset('disabled')
  if(![now,idleSeconds,graceSeconds,maxSampleAge].every(Number.isSafeInteger) ||
     idleSeconds<60 || graceSeconds<30 || maxSampleAge<1)return reset('invalid_config')
  if(!sample?.machine || sample.verified!==true || !Number.isSafeInteger(sample.at) ||
     now<sample.at || now-sample.at>maxSampleAge)return reset('stale_sample')
  if(sample.runningTasks!==0 || sample.pendingTasks!==0 || sample.activeConnections!==0 ||
     sample.cancelled!==false)return reset('activity_or_cancellation')
  if(!Number.isSafeInteger(sample.lastActivity) || sample.lastActivity>sample.at ||
     now-sample.lastActivity<idleSeconds)return reset('recent_activity')
  if(sample.provider==='boat' && (!Number.isSafeInteger(sample.expires) ||
     sample.expires<=now+graceSeconds))return reset('provider_timer')
  const same=previous?.machine===sample.machine && previous.lastActivity===sample.lastActivity &&
     previous.state==='grace' && sample.at>previous.sampleAt && sample.at-previous.sampleAt<=maxSampleAge
  const until=same ? previous.until : now+graceSeconds
  return {state:sample.at>=until?'review':'grace',machine:sample.machine,
    sampleAt:sample.at,lastActivity:sample.lastActivity,until}
}
