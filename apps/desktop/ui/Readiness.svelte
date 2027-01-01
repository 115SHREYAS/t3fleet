<script lang="ts">
  import {onDestroy} from 'svelte'
  import {invoke} from '@tauri-apps/api/core'
  import {ShieldCheck} from '@lucide/svelte'
  import {date,type Machine} from './model'
  import {verify,checks,command,prompt,parseResult,evidence,detected,type Verification,type Diagnostic} from './readiness'

  let {machine=$bindable(),saved,busy}:{machine:Machine,saved:boolean,busy:boolean}=$props()
  let session=$state<Verification>(), diagnostic=$state<Diagnostic>()
  let loading=$state(false), message=$state(''), consent=$state(false), copied=$state('')
  let results=$derived(evidence(session,diagnostic,consent))
  let found=$derived(session?detected(session,diagnostic).filter(k=>!machine[k]):[])
  let available=$derived(saved&&!!machine.key.resource&&!!machine.key.account&&!!machine.environment)
  let disposed=false

  function cancel(){
    const id=session?.id
    session=undefined;diagnostic=undefined;consent=false;copied='';message=''
    if(id)void invoke('end_verification',{id}).catch(()=>{})
  }
  onDestroy(()=>{disposed=true;cancel()})
  async function confirmDetected(){
    if(!session)return
    const id=session.id, fields=found
    loading=true
    try{
      const current=await verify(machine,session)
      if(disposed||session?.id!==id)return
      for(const field of detected(current,diagnostic)){
        if(fields.includes(field))machine[field]=true
      }
    }catch{
      cancel()
      message='This result is no longer current. Start a new check.'
    }finally{loading=false}
  }
  async function start(){
    loading=true;message=''
    try{
      session=await verify(machine)
      if(disposed)cancel()
    }catch(e){
      message=e==='identity_mismatch'?'Check the saved machine and mapping origins against this T3 host.'
        :'Cannot match this machine to a local T3 origin. Check the IDs and T3 installation or confirm manually.'
    }finally{loading=false}
  }
  // Only poll the local challenge while this editor is open.
  $effect(()=>{
    const id=session?.id
    if(!id)return
    const timer=setTimeout(async()=>{
      if(session?.id!==id)return
      try{
        const current=await verify(machine,session)
        if(session?.id===id)session=current
      }catch{
        if(session?.id!==id)return
        cancel()
        message='Verification expired or changed. Start a new check or confirm manually.'
      }
    },1500)
    return ()=>clearTimeout(timer)
  })
  async function copy(text:string,what:string){
    try{await navigator.clipboard.writeText(text);copied=what}
    catch{message='Clipboard unavailable. Select and copy the text below.'}
  }
  async function authorize(v:Verification){
    loading=true;message=''
    try{
      await invoke('allow_link_read',{id:v.id})
      if(disposed||session?.id!==v.id)return
      consent=true
      await copy(prompt(v),'prompt')
    }catch{
      cancel()
      message='Could not authorize this request. Check your local T3 origin and start again.'
    }finally{loading=false}
  }
  function paste(event:ClipboardEvent){
    event.preventDefault()
    if(!session)return
    diagnostic=parseResult(session,event.clipboardData?.getData('text/plain')??'')
    message=diagnostic?'':'Result does not match this request. Use only the last JSON line from the current check.'
  }
</script>

<section aria-label="Readiness">
  <div class="row">
    <button class="outline" type="button" disabled={busy||loading||!available}
      onclick={()=>session?cancel():start()}>
      <ShieldCheck size={16}/>{session?'End verification':'Verify machine readiness'}
    </button>
    <small>{checks.filter(([k])=>machine[k]).length} of 4 confirmed</small>
  </div>
  {#if !available}
    <small>Save the account, resource and T3 environment IDs first. You can leave this machine disabled.</small>
  {:else if !session}
    <small>Starts locally. You choose which checks to run. No machine is contacted here.</small>
  {/if}
  {#if session}
    {const v=$derived(session)}
    <small>From {v.target.origin} · Expires {date(v.expires)}</small>
    <small>Confirm that {v.target.environment} belongs to {v.target.key.resource}. T3 cannot verify the provider ID.</small>
    {#if !v.link}
      <p class="hint">Sending the prompt in T3 may wake {machine.name} and incur charges. It requests one read of {machine.environment}.</p>
      {#if consent}
        <button class="outline" type="button" onclick={()=>copy(prompt(v),'prompt')}>{copied==='prompt'?'Copied · Paste into local T3':'Copy T3 prompt'}</button>
        <details><summary>Prompt for the updated Fleet skill and MCP bridge</summary><pre>{prompt(v)}</pre></details>
      {:else}
        <button class="outline" type="button" disabled={loading||busy} onclick={()=>authorize(v)}>Allow one live read and copy T3 prompt</button>
      {/if}
    {/if}
    <details>
      <summary>Check Linux startup and Codex login</summary>
      <p>Only in an already open terminal on this machine, as the T3 service user with the same T3 and Codex home. Connecting can wake a sandbox and incur charges. Review the read-only commands first.</p>
      <pre>{command(v)}</pre>
      <button class="outline" type="button" onclick={()=>copy(command(v),'command')}>{copied==='command'?'Copied':'Copy Linux check'}</button>
      <label>Paste only the final JSON line<input autocomplete="off" placeholder={diagnostic?'Result received':'Paste result here'} onpaste={paste} onbeforeinput={e=>e.preventDefault()}/></label>
    </details>
  {/if}
  {#if message}<small role="alert">{message}</small>{/if}
  <p>Review the evidence and confirm what you know. Only your confirmations are saved.</p>
  {#if found.length}
    <button class="outline" type="button" disabled={busy||loading} onclick={confirmDetected}>
      Confirm {found.length===2?'startup and link':found[0]==='service'?'startup':'link'}
    </button>
  {/if}
  <div aria-live="polite">
    {#each checks as [field,label]}
      {const [status,detail]=$derived(results[field])}
      <div class="result">
        <label class="check"><input type="checkbox" bind:checked={machine[field]}/> {label}</label>
        {#if machine[field]&&!session}
          <small>Confirmed by you</small>
        {:else}
          <small><strong>{status}</strong> · {detail}</small>
        {/if}
      </div>
    {/each}
  </div>
</section>

<style>
  section{margin:18px 0;overflow-wrap:anywhere}
  section .row{margin-bottom:5px}
  .result{padding:8px 0;border-top:1px solid var(--line)}
  .result small{padding-left:30px}
  .check{margin:4px 0}
  strong{color:#50369f}
  summary{cursor:pointer;color:var(--violet);font-size:14px;margin:10px 0}
  pre{font-size:12px;white-space:pre-wrap;max-height:140px;overflow:auto;background:var(--soft);padding:10px}
  button:disabled{cursor:default}
</style>
