// Simulated T3 host storage. A restarted host can reopen the same rows.
export function claimStore(rows=new Map()) {
  return {
    claim:async(id,binding)=>{
      if(!rows.has(id))rows.set(id,{binding,phase:'preflight'})
      return structuredClone(rows.get(id))
    },
    beginSubmission:async id=>{
      const row=rows.get(id)
      if(row.phase!=='preflight')return false
      row.phase='submitting'
      return true
    },
    resetSubmission:async id=>{rows.get(id).phase='preflight'},
    record:async(id,taskId)=>{
      const row=rows.get(id)
      if(taskId===null)row.phase='refused'
      else row.taskId=taskId
    }
  }
}
