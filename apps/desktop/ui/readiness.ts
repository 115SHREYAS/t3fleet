/// <reference types="vite/client" />
import {invoke} from '@tauri-apps/api/core'
import {z} from 'zod'
import {key,date,type Machine} from './model'
import diagnostic from './diagnostic.py?raw'

const identifier=z.string().regex(/^[a-zA-Z0-9][a-zA-Z0-9._:@-]{0,127}$/)
const verification=z.object({
  id:z.guid(),expires:z.int(),reported:z.int().nullable(),
  target:z.object({machine:identifier,key,environment:identifier,origin:identifier}),
  link:z.union([z.enum(['unknown','denied','unreachable']),z.object({answered:z.object({environment:identifier})})]).nullable()
})
export type Verification=z.infer<typeof verification>
export function identity(m:Machine){
  return JSON.stringify([m.name,m.key.provider,m.key.account,m.key.resource,m.environment])
}
export function clearChecks(m:Machine){
  m.service=m.linked=m.login=m.stable=false
  m.enabled=m.automatic=m.allow_snapshot=false
}
export async function verify(m:Machine,previous?:Verification){
  const v=verification.parse(await (previous
    ? invoke('verification',{id:previous.id})
    : invoke('begin_verification',{machine:m.name,key:m.key,environment:m.environment})))
  const t=v.target, now=Math.floor(Date.now()/1000)
  if(t.machine!==m.name||t.environment!==m.environment||t.origin===m.environment||
     t.key.provider!==m.key.provider||t.key.account!==m.key.account||t.key.resource!==m.key.resource||
     (previous&&(previous.id!==v.id||previous.target.origin!==t.origin||previous.expires!==v.expires))||
     (v.link && typeof v.link==='object' && v.link.answered.environment!==m.environment))throw 'identity_mismatch'
  if(v.expires<=now||v.expires>now+600||
     (v.reported!==null&&(v.reported<v.expires-600||v.reported>now))||
     (v.reported===null)!==(v.link===null))throw 'deadline'
  return v
}
export function prompt(v:Verification){
  return 'Use $t3fleet to verify machine readiness. I authorize one targeted t3_environment_read that may wake this machine and incur charges. No power commands, other probes or jobs. Request '+v.id+' for '+JSON.stringify(v.target)
}
export function command(v:Verification){
  return "python3 -I - <<'PY'\n"+diagnostic.replaceAll('\r','').replace('__ENVIRONMENT__',v.target.environment)
    .replace('__REQUEST__',v.id).trim()+"\nPY"
}
const diagnosticResult=z.strictObject({
  id:z.guid(),environment:identifier,service:z.enum(['unknown','enabled_active_linger','no_linger','not_enabled','inactive']),
  login:z.enum(['credentials','unknown'])
})
export type Diagnostic=z.infer<typeof diagnosticResult>
export function parseResult(v:Verification,text:string){
  if(text.length>512||v.expires*1000<=Date.now())return
  try{
    const d=diagnosticResult.parse(JSON.parse(text))
    if(d.id===v.id&&d.environment===v.target.environment)return d
  }catch{/* Do not display invalid input or command output. */}
}

export const checks=[
  ['service','T3 service starts with the machine'],
  ['linked','Linked from this Windows host'],
  ['login','Agent sign-in verified'],
  ['stable','Destination address survives resume']
] as const
export type Check=typeof checks[number][0]
// A saved check is the user's acknowledgement. Reports alone never modify policy.
export function detected(v:Verification,d?:Diagnostic){
  const fields:Check[]=[]
  if(d?.id===v.id&&d.environment===v.target.environment&&d.service==='enabled_active_linger')fields.push('service')
  if(v.link&&typeof v.link==='object'&&v.link.answered.environment===v.target.environment)fields.push('linked')
  return fields
}
const startupEvidence={
  enabled_active_linger:['Configured','Linux reports an active, enabled T3 service with user lingering on.'],
  no_linger:['Needs attention','User lingering is off. Review startup with the machine administrator.'],
  not_enabled:['Needs attention','The T3 user service is not persistently enabled. Check its systemd startup settings.'],
  inactive:['Needs attention','The T3 user service is inactive. Check its status and service logs.'],
  unknown:['Unknown','Check the destination boot service and whether it starts before login.']
} as const
export function evidence(v?:Verification,d?:Diagnostic,authorized=false){
  const link=v?.link
  return {
    service:startupEvidence[d?.service??'unknown'],
    linked:link&&typeof link==='object'
      ? ['Agent reported','T3 returned '+link.answered.environment+' from '+v.target.origin+' · '+date(v.reported)]
      : link==='denied' ? ['Access denied','Review the link permissions in T3.']
      : link==='unreachable' ? ['Unreachable','Check the address and service when the machine is online.']
      : authorized&&v&&!link ? ['Waiting','Send the copied prompt in local T3 and keep this window open.']
      : ['Unknown','Confirm this destination ID from the initiating T3 host.'],
    login:d?.login==='credentials'
      ? ['Credentials found','Codex reports a login. Confirm T3 uses this account and a recent request succeeded.']
      : ['Unknown','Verify sign-in with the intended agent on this destination. A model list alone is insufficient.'],
    stable:['Manual check','After an authorized resume, check that the same address reaches this environment without relinking.']
  } as const
}
