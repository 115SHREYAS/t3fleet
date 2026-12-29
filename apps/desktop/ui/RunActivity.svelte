<script lang="ts">
  import {amount,allocationStates,reviewReasons,type RunActivity} from './budgets'
  import {date} from './model'
  let {run}:{run:RunActivity}=$props()
  const money=(value:string)=>amount(run.currency,value)
</script>

<section class="record">
  <div class="row">
    <strong>{run.owner.project} · {run.occupied} of {run.max_resources} slots in use</strong>
    <small>Run deadline {date(run.deadline)}</small>
  </div>
  <small>Owner {run.owner.origin} · Run {run.owner.run_id}</small>
  {#if run.review}
    <p class="notice">{reviewReasons[run.review]} New work is blocked. Review active resources and open reservations.</p>
  {/if}
  <p>
    <strong>{money(run.cost.outstanding)} reserved</strong> · {money(run.cost.confirmed)} confirmed · {money(run.limit_micros)} limit
    <small>Estimated from observed runtime {money(run.cost.estimated)}. The estimate is separate from the budget total.</small>
  </p>
  {#each run.reservations as r (r.id)}
    <details>
      <summary>
        {r.provider} · {r.resource??r.account} · {#if !r.resource && (r.state==='ended'||r.state==='settled')}No resource created · {/if}{allocationStates[r.state]} · {money(r.cost.outstanding)} reserved
        {#if r.unknown_liability} · <strong>Remaining cost unknown</strong>{/if}
        {#if r.unknown_secs} · {r.unknown_secs}s unobserved{/if}
      </summary>
      <small>Account {r.account} · Reservation {r.id}</small>
      <small>{r.duration_secs}s maximum{#if r.issued_at!==null} · Issued {date(r.issued_at)}{/if} · {money(r.unit_micros)} per started {r.unit_secs}s</small>
      <small>{r.runtime_secs}s billable · {money(r.cost.estimated)} estimated · {r.billed?money(r.cost.confirmed)+' confirmed':'No bill recorded'}</small>
    </details>
  {/each}
</section>

<style>
  details{padding:7px 0}
  summary{cursor:pointer;font-size:14px}
  summary:focus-visible{outline:3px solid #947be8;outline-offset:2px}
  details small{padding-left:16px}
</style>
