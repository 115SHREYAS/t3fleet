import { z } from 'zod'
import {invoke} from '@tauri-apps/api/core'

export const key = z.object({provider:z.enum(['instabox','boat']),account:z.string(),resource:z.string()})
const machine = z.object({ name:z.string(), key, environment:z.string(), enabled:z.boolean(),
  automatic:z.boolean(),cli:z.string(), service:z.boolean(),linked:z.boolean(),login:z.boolean(),
  stable:z.boolean(),allow_snapshot:z.boolean() })
const observation = z.object({power:z.enum(['running','starting','auto_paused','snapshot','stopped','cooldown','unknown']),at:z.number(),expires:z.number().nullable()})
const entry = z.object({machine,observed:observation.nullable(),connected:z.number().nullable(),uncertain:z.boolean(),cooldown:z.number()})
const mapping = z.object({machine:z.string(), origin:z.string(), project:z.string(),remote:z.string(),path:z.string(),source:z.enum(['git','copy'])})
const lease = z.object({
  request:z.object({job_id:z.guid(),mapping,key,environment:z.string(),duration_secs:z.int().positive()}),
  acquired_at:z.int().nonnegative(),released_at:z.null()
})
export type Lease = z.infer<typeof lease>
export const readLeases = async () => z.array(lease).parse(await invoke<unknown>('outstanding_leases'))
export async function releaseLease({request}:Lease,confirmed:boolean) {
  if(!confirmed)throw 'Confirm the job ended or never started in T3.'
  const {job_id,mapping:{origin,project}}=request
  await invoke('release_lease',{owner:{job_id,origin,project}})
}
export function review(lease:Lease,now=Math.floor(Date.now()/1000)){
  const elapsed=Math.max(0,now-lease.acquired_at)
  const minutes=Math.floor(elapsed/60)
  const age=minutes>=60?Math.floor(minutes/60)+'h '+minutes%60+'m':minutes?minutes+'m':elapsed+'s'
  return {age,overdue:elapsed>=lease.request.duration_secs,due:lease.acquired_at+lease.request.duration_secs}
}
const phase = z.union([z.object({status:z.literal('blocked'),reason:z.string()}),z.object({status:z.enum(['approval','waking','inspecting','starting','running'])})])
const ticket = z.object({id:z.string(),operation:z.string(),machine:z.string(),origin:z.string(),project:z.string(),
  phase,shared:z.boolean(),issued:z.boolean(),updated:z.number(),started:z.number(),deadline:z.number()})
export const snapshot = z.object({machines:z.array(entry),mappings:z.array(mapping),paused:z.boolean(),journal:z.array(ticket)})
export type Machine = z.infer<typeof machine>
export type Entry = z.infer<typeof entry>
export type Mapping = z.infer<typeof mapping>
export type Ticket = z.infer<typeof ticket>
export type Snapshot = z.infer<typeof snapshot>
export const read = async () => snapshot.parse(await invoke<unknown>('cached'))
async function machineCommand(command:'probe'|'configure',machine:Machine) {
  const checksInstaBox=machine.key.provider==='instabox'&&(command==='probe'||machine.enabled)
  try {
    return await invoke<unknown>(command,{machine})
  } catch(error) {
    if(checksInstaBox&&error==='deadline')
      throw 'The InstaBox check timed out. The 30-second limit includes Ubuntu startup. Check that Ubuntu opens in WSL, then try again.'
    throw error
  }
}
export const probe = async (machine:Machine) => z.tuple([key,observation]).parse(await machineCommand('probe',machine))
export const configure = (machine:Machine) => machineCommand('configure',machine)
export const signIn = async (enabled:boolean|null) => z.boolean().parse(await invoke<unknown>('launch',{enabled}))
export function emptyMachine(): Machine {
  return {name:'',key:{provider:'instabox',account:'',resource:''}, environment:'',cli:'',
    enabled:false,automatic:false,service:false,linked:false,login:false,stable:false,allow_snapshot:false}
}
export function date(at:number|null|undefined) {
  return at?new Date(at*1000).toLocaleString(undefined,{dateStyle:'medium',timeStyle:'short'}):'Never'
}
export function setup(m: Machine){
  if(!m.key.resource || !m.key.account) return 'Check provider identity'
  if(!m.service) return 'Set up the T3 service'
  if(!m.environment || !m.linked) return 'Repair T3 link'
  if(!m.login) return 'Sign in to the agent'
  if(!m.stable) return 'Confirm resume address'
  return m.enabled?'Enabled':'Disabled'
}
export const powerLabels = {running:'Running',starting:'Starting',auto_paused:'Auto-paused',snapshot:'Stopped with snapshot',
  stopped:'Stopped',cooldown:'Cooling down',unknown:'Unknown'}
export function describe(error:unknown):string {
  if(typeof error!=='string')return 'Could not read local state. Check that T3 Fleet is running.'
  const messages:Record<string,string>={
    in_use:'An outstanding job lease protects this destination. Review it in Activity before changing the mapping or machine.',
    busy:'A request is in progress. Wait for it to finish.',missing_cli:'Check the signed-in CLI path and Ubuntu installation.',
    signed_out:'Sign in to the provider CLI, then test again.',invalid_metadata:'Provider metadata was incomplete or unfamiliar. Check the CLI version.',
    provider_failed:'The provider request failed. Check the CLI session and resource ID.',
    setup_required:'Complete the setup checks before enabling this machine.',paused:'Wakes are paused.',
    cooldown:'The machine is cooling down. Try again later.',unknown_outcome:'The wake may have been sent. Check the provider before retrying.',
    stopped:'The machine was stopped. Automatic wake is unavailable.',insufficient_runtime:'The timer is too short for this job.',
    runtime_unknown:'A reliable runtime budget is required.',deadline:'The operation timed out.',
    identity_mismatch:'Provider identity changed. Verify the account and resource ID.',invalid_input:'Check IDs and the absolute remote path.',
    id_conflict:'That resource or request is already registered.',storage:'The registry could not be saved.',
    unmapped:'Map this project first.',local_unavailable:'Check the Windows sign-in setting and local coordinator.'
  }
  return messages[error]??error.replaceAll('_',' ')
}
export function activity(t:Ticket){
  switch(t.phase.status){
    case 'blocked':return describe(t.phase.reason)
    case 'approval':return 'Waiting for your approval'
    case 'waking':return 'Wake sent'
    case 'starting':return 'Waiting for provider'
    case 'inspecting':return 'Checking metadata'
    case 'running':return t.issued?'Running after wake':'Already running'
  }
}
export const active=(t:Ticket)=>!['running','blocked'].includes(t.phase.status)
