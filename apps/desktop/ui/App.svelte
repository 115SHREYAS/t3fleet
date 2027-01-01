<script lang="ts">
  import { onMount } from 'svelte'
  import { invoke } from '@tauri-apps/api/core'
  import { Monitor, FolderGit2, History, Pause, Play, Settings, Plus, ChevronRight, Server, Pencil, Trash2, X, ShieldCheck, Radio, Power, Clock3, Info } from '@lucide/svelte'
  import RunActivity from './RunActivity.svelte'
  import Readiness from './Readiness.svelte'
  import {identity,clearChecks} from './readiness'
  import {readRuns,type RunActivity as Run} from './budgets'
  import icon from '../icons/icon.png'
  import { read,readLeases,releaseLease,review,type Lease,probe,configure,signIn,setup,date,powerLabels,activity,describe,active,emptyMachine,type Machine,type Mapping,type Snapshot } from './model'
  const pages = [{name:'Machines',icon:Monitor},{name:'Projects',icon:FolderGit2},{name:'Activity',icon:History}]
  let page=$state('Machines')
  let selected=$state('')
  let registry=$state<Snapshot>({machines:[],mappings:[],journal:[],paused:false})
  let leases=$state<Lease[]>(), leaseError=$state(''), selectedLease=$state<Lease>(), confirmed=$state(false)
  let runs=$state<Run[]>(), runError=$state('')
  let current=$derived(registry.machines.find(e=>e.machine.name===selected)??registry.machines[0])
  let rows=$derived(registry.machines.map(({machine:m})=>({m,count:registry.journal.filter(t=>t.machine===m.name&&active(t)).length})))
  let m=$derived(current?.machine)
  let maps=$derived(registry.mappings.filter(p=>p.machine===m?.name))
  let pending=$derived(registry.journal.filter(t=>t.phase.status==='approval').filter((t,i,all)=>all.findIndex(other=>other.operation===t.operation)===i))
  let error=$state(''), busy=$state(false),startup=$state(false)
  let machine=$state<Machine>(emptyMachine()), adding=$state(false), editor=$state('')
  let map=$state<Mapping>({machine:'',project:'',origin:'',remote:'',path:'',source:'git'})
  let dialog:HTMLDialogElement
  let providerInputs=$derived(JSON.stringify([machine.name,machine.cli,machine.key]))
  let saved=$derived(!adding&&registry.machines.some(e=>identity(e.machine)===identity(machine)))
  let lastProbe=$state<{inputs:string,label:string}>()
  async function refresh(){
    try{registry=await read()}catch(e){error=describe(e)}
    if(page==='Activity'){
      try{leases=await readLeases();leaseError=''}
      catch{leaseError='Could not read outstanding job leases. Check the local registry.'}
      try{runs=await readRuns();runError=''}
      catch{runError='Could not read run budgets. Check the local registry before allocating resources.'}
    }
  }
  onMount(()=>{
    void refresh()
    const interval=setInterval(()=>{if(!document.hidden)void refresh()},1500)
    return ()=>clearInterval(interval)
  })
  async function execute(action:()=>Promise<unknown>,close=false){
    if(busy)return
    busy=true;error='';lastProbe=undefined
    try{await action();await refresh();if(close)dialog.close()}catch(e){error=describe(e)}finally{busy=false}
  }
  function open(kind:string){
    lastProbe=undefined;error='';editor=kind;dialog.showModal()
  }
  function edit(value?:Machine){
    machine=value?structuredClone($state.snapshot(value)):emptyMachine()
    adding=!value;open('machine')
  }
  function project(value?:Mapping){
    map=value?structuredClone($state.snapshot(value)):{machine:current?.machine.name??'',project:'',origin:'',remote:'',path:'',source:'git'}
    adding=!value;open('project')
  }
  async function test(){
    const draft=machine, inputs=providerInputs
    const [key,obs]=await probe(draft)
    if(editor!=='machine'||machine!==draft||inputs!==providerInputs)return
    if(identity({...machine,key})!==identity(machine))clearChecks(machine)
    machine.key=key
    lastProbe={inputs:providerInputs,label:powerLabels[obs.power]+' · '+date(obs.at)}
  }
  function save(event:SubmitEvent){
    event.preventDefault()
    if(editor==='machine')void execute(async()=>{
      if(adding&&registry.machines.some(e=>e.machine.name===machine.name))throw 'id_conflict'
      await configure(machine);selected=machine.name
    },true)
    else void execute(()=>invoke('mapping',{value:map,remove:false}),true)
  }
</script>

<header>
  <div class="mark"><img src={icon} alt=""/> T3 Fleet</div>
  <nav>{#each pages as p}
    <button class={{chosen:page===p.name}} onclick={()=>{page=p.name;if(page==='Activity')void refresh()}}><p.icon size={17}/>{p.name}</button>
  {/each}</nav>
  <div class="actions">
    <button class={{paused:registry.paused}} title="Pause or resume wakes" onclick={()=>execute(()=>invoke('pause',{paused:!registry.paused}))}>
      {#if registry.paused}<Play size={15}/> Resume{:else}<Pause size={15}/> Pause wakes{/if}
    </button>
    <button aria-label="Settings" onclick={()=>{open('settings');void execute(async()=>startup=await signIn(null))}}><Settings size={18}/></button>
  </div>
</header>
<main>
  {#if error&&!editor}<div role="alert">{error}<button aria-label="Dismiss" onclick={()=>error=''}><X size={16}/></button></div>{/if}
  {#if registry.paused}<div class="notice">New wakes are paused. Running machines stay online.</div>{/if}
  {#each pending as t}
    <section class="notice row">
      <div><strong>Allow one wake for {t.machine}?</strong>
        <p>Local caller · {t.project} · {t.shared?'Shared request':'Single request'} · expires {new Date(t.deadline*1000).toLocaleTimeString()}</p>
      </div>
      <div class="actions">{#each [false,true] as approve}
        <button class={{primary:approve}} onclick={()=>execute(()=>invoke('decide',{operation:t.operation,approve}))}>{approve?'Allow once':'Decline'}</button>
      {/each}</div>
    </section>
  {/each}
  {#if page==='Machines'}
    <div class="split">
      <aside>
        <div class="row"><h1>Machines</h1><button title="Add machine" aria-label="Add machine" onclick={()=>edit()}><Plus size={19}/></button></div>
        {#each rows as {m,count}}
          <button class={{target:true,chosen:m.name===current?.machine.name}} onclick={()=>selected=m.name}>
            <Server size={20}/><span><strong>{m.name}</strong><small>{count?count+' active':m.key.provider==='boat'?'Boat':'InstaBox'}</small></span><ChevronRight size={16}/>
          </button>
        {/each}
        <p class="muted"><Clock3 size={14}/> Cached observations only</p>
      </aside>
      {#if current && m}
        <section class="detail">
          <div class="row"><h1>{m.name}</h1><button class="outline" onclick={()=>edit(m)}><Pencil size={15}/> Edit setup</button></div>
          <div class="facts">
            <div><span><Power size={16}/> Power</span><strong>{current.observed?powerLabels[current.observed.power]:'Unobserved'}</strong><small>{date(current.observed?.at)}</small></div>
            <div><span><Radio size={16}/> T3 connection</span><strong>{current.connected?'Reported':'Unverified'}</strong><small>{date(current.connected)}</small></div>
            <div><span><ShieldCheck size={16}/> Wake policy</span><strong>{!m.enabled?'Disabled':m.automatic?'Automatic':'Ask every time'}</strong><small>{registry.paused?'Paused globally':'Per machine'}</small></div>
          </div>
          {#if current.uncertain}<div role="alert">{describe('unknown_outcome')}</div>{/if}
          {#if !m.enabled}
            <div class="setup">
              <h2>Setup required</h2>
              <p>{m.key.provider==='boat'?'Confirm the T3 service survives a cold resume, then verify the link and agent sign-in. Keep the existing source copy intact.':'Resolve the machine ID with the Ubuntu CLI, then confirm the T3 service, link and agent sign-in.'}</p>
              <button class="primary" onclick={()=>edit(m)}>{setup(m)==='Disabled'?'Review setup':setup(m)}</button>
            </div>
          {:else}
            <div class="record"><strong>Linked environment</strong><code>{m.environment}</code><small>Last connection is caller-reported. T3 verifies it for each task.</small></div>
          {/if}
          <div class="row"><h2>Mapped projects</h2><button onclick={()=>project()}><Plus size={16}/> Map project</button></div>
          {#each maps as p}
            <button class="target" onclick={()=>project(p)}><FolderGit2 size={18}/><span>{p.project}<small>{p.path}</small></span><ChevronRight size={16}/></button>
          {:else}<p class="empty">Map a local T3 project to its remote workspace before requesting work.</p>{/each}
          {#if registry.journal.some(t=>t.machine===m.name)}
            <h2>Latest request</h2>
            {#each registry.journal.filter(t=>t.machine===m.name).slice(0,1) as t}<p>{activity(t)} · {date(t.updated)}</p>{/each}
          {/if}
        </section>
      {/if}
    </div>
  {:else if page==='Projects'}
    <div class="row"><h1>Projects</h1><button class="primary" onclick={()=>project()}><Plus size={16}/> Map project</button></div>
    {#each registry.mappings as p}
      <div class="row record"><div><strong>{p.project} on {p.machine}</strong><p>{p.origin} / {p.remote}</p><code>{p.path}</code> · {p.source==='git'?'Git checkout':'Source copy'}</div>
        <div class="actions"><button aria-label="Edit project" onclick={()=>project(p)}><Pencil size={16}/></button>
          <button aria-label="Remove mapping" onclick={()=>{map=p;open('remove')}}><Trash2 size={16}/></button></div></div>
    {:else}<p class="empty">No mappings yet. Use the IDs from T3 and the exact remote workspace path.</p>{/each}
  {:else}
    <h1>Activity</h1>
    <p>Requests from this Windows account. T3 owns task IDs and final results.</p>
    <h2>Outstanding job leases</h2>
    {#if leaseError}
      <div role="alert">{leaseError}</div>
    {:else if leases}
      {#each leases as lease (lease.request.job_id)}
        {const {mapping:p,key,environment,job_id}=$derived(lease.request)}
        {const {age,overdue,due}=$derived(review(lease))}
        <div class="record">
          <div class="row">
            <strong>{p.project} on {p.machine} · {age} outstanding</strong>
            <button class="outline" onclick={()=>{selectedLease=lease;confirmed=false;open('release')}}>Review lease</button>
          </div>
          <small>Owner {p.origin} · Job {job_id}</small>
          <small>{key.provider} · Account {key.account} · Resource {key.resource}</small>
          <small>Environment {environment} · Project {p.remote} · {p.source}</small>
          <code>{p.path}</code>
          {#if overdue}
            <p class="notice">Review overdue since {date(due)}. No release recorded. Check the job in T3.</p>
          {:else}
            <small>Awaiting release · Review by {date(due)}</small>
          {/if}
        </div>
      {:else}<p class="empty">No outstanding job leases.</p>{/each}
    {:else}<p>Reading local leases…</p>{/if}
    <h2>Run budgets</h2>
    {#if runError}
      <div role="alert">{runError}</div>
    {:else if runs}
      {#each runs as run (run.owner.run_id)}
        <RunActivity {run}/>
      {:else}<p class="empty">No budgeted runs. Wake requests are tracked separately.</p>{/each}
    {:else}<p>Reading local budgets…</p>{/if}
    <h2>Wake requests</h2>
    {#each registry.journal as t}
      <div class="record">
        <div class="row"><strong>{t.machine} · {t.project}</strong><small>{date(t.updated)}</small></div>
        <p>{activity(t)} · {t.shared?'Shared':'Single caller'} · {t.updated-t.started}s</p>
        <small>Request {t.id}</small><small>Operation {t.operation}</small>
        {#if active(t)}<button class="outline" onclick={()=>execute(()=>invoke('detach',{requestId:t.id}))}>Cancel request</button>{/if}
      </div>
    {:else}<p class="empty">No requests yet. Opening T3 Fleet never contacts a sandbox.</p>{/each}
  {/if}
</main>
<dialog bind:this={dialog} onclose={()=>{if(!dialog.open){editor='';error='';lastProbe=undefined}}}>
  <div class="row"><h2>{editor==='machine'?(adding?'Add machine':'Machine setup'):editor==='project'?'Map project':editor==='remove'?'Remove mapping?':editor==='release'?'Release this job lease?':'Settings'}</h2>
    <button aria-label="Close" onclick={()=>dialog.close()}><X size={18}/></button></div>
  {#if editor==='settings'}
    <label class="check"><input type="checkbox" checked={startup} onchange={()=>execute(async()=>startup=await signIn(!startup))}/> Launch at Windows sign-in</label>
    <p>Closing this window keeps T3 Fleet in the tray. Quit from the tray to exit. Quitting leaves machines running.</p>
    <h3>Agent integration</h3><p>Register the installed t3fleet-mcp.exe at T3 environment scope and install the bundled t3fleet skill. T3 verifies the link, workspace and revision before work.</p>
  {:else if editor==='release' && selectedLease}
    {const lease=$derived(selectedLease)}
    {const {mapping:p,job_id,environment}=$derived(lease.request)}
    <p>{p.origin} / {p.project} on {p.machine} · {environment} / {p.remote}</p>
    <code>{job_id}</code>
    <p>Release marks only this job finished in Fleet. After the last lease, the destination can be reassigned. This does not cancel a task, detach a wake request or stop the machine.</p>
    <label class="check"><input type="checkbox" bind:checked={confirmed}/> I verified in T3 that this job ended or never started.</label>
    <footer>
      <button onclick={()=>dialog.close()}>Cancel</button>
      <button class="primary" disabled={busy||!confirmed} onclick={()=>execute(()=>releaseLease(lease,confirmed),true)}>Release lease</button>
    </footer>
  {:else if editor==='remove'}
    <p>Remove {map.project} from {map.machine}? Files on both machines will stay in place.</p>
    <button class="primary" onclick={()=>execute(()=>invoke('mapping',{value:map,remove:true}),true)}>Remove mapping</button>
  {:else}
    <form onsubmit={save}>
      {#if editor==='machine'}
        <div class="pair">
          <label>Machine name<input required disabled={!adding} oninput={()=>clearChecks(machine)} bind:value={machine.name}/></label>
          <label>Provider<select disabled={!adding} onchange={()=>clearChecks(machine)} bind:value={machine.key.provider}><option value="instabox">InstaBox</option><option value="boat">Boat</option></select></label>
        </div>
        {#if machine.key.provider==='instabox'}
          <label>Ubuntu CLI path<input placeholder="/home/user/.local/bin/instabox" bind:value={machine.cli}/></label>
        {:else}<p>Uses the signed-in Boat CLI in your Windows profile. Include the sandbox ID below.</p>{/if}
        <div class="pair">
          <label>Resource ID<input placeholder="Resolve from name" oninput={()=>clearChecks(machine)} bind:value={machine.key.resource}/></label>
          <label>Account or org ID<input placeholder="Resolve from metadata" oninput={()=>clearChecks(machine)} bind:value={machine.key.account}/></label>
        </div>
        <p class="hint"><Info size={16}/> Testing and enabling contact the provider. Ubuntu may start. No sandbox wake command is sent.</p>
        <button type="button" class="outline" disabled={busy} onclick={()=>execute(test)}>Test provider connection</button>
        {#if lastProbe?.inputs===providerInputs}
          <small role="status">{lastProbe.label} · Provider identity confirmed. Save to keep these IDs.</small>
        {/if}
        <label>T3 environment ID<input oninput={()=>clearChecks(machine)} bind:value={machine.environment}/></label>
        {#key identity(machine)}
          <Readiness bind:machine {saved} {busy}/>
        {/key}
        {#if machine.key.provider==='boat'}
          <label class="check"><input type="checkbox" bind:checked={machine.allow_snapshot}/> Permit paid resume from a stopped snapshot</label>
        {/if}
        <label class="check"><input type="checkbox" bind:checked={machine.enabled}/> Enable this machine</label>
        {#if machine.enabled}<label class="check"><input type="checkbox" bind:checked={machine.automatic}/> Allow all local bridge callers to wake without approval</label>{/if}
        <p>Changing the resource, account or environment resets confirmations and permissions. Saving that change clears mappings.</p>
      {:else}
        <label>Machine<select required disabled={!adding} bind:value={map.machine}>{#each registry.machines as e}<option value={e.machine.name}>{e.machine.name}</option>{/each}</select></label>
        <label>Origin environment ID<input required disabled={!adding} bind:value={map.origin}/></label>
        <label>Local project ID<input required disabled={!adding} bind:value={map.project}/></label>
        <label>Remote project ID<input required bind:value={map.remote}/></label>
        <label>Expected remote workspace<input required placeholder="/home/user/project" bind:value={map.path}/></label>
        <label>Source<select bind:value={map.source}><option value="git">Git checkout</option><option value="copy">Source copy</option></select></label>
        <p>Mapping never copies files. A source copy requires separate verification for a specific revision.</p>
      {/if}
      <footer><button type="button" onclick={()=>dialog.close()}>Cancel</button><button class="primary" disabled={busy}>{busy?'Checking…':editor==='machine'?'Save machine':'Save mapping'}</button></footer>
    </form>
  {/if}
  {#if error}<div role="alert">{error}</div>{/if}
</dialog>
