//! A separately launched, local-only coordinator for an authorized always-on host.
use std::{path::PathBuf, sync::Arc};
use t3fleet_core::Coordinator;
use t3fleet_local::Database;
use t3fleet_providers::Cli;

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
pub async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::args_os()
        .nth(2)
        .map(PathBuf::from)
        .ok_or("supply a private, absolute host directory")?;
    if !dir.is_absolute() {
        return Err("host directory must be absolute".into());
    }
    #[cfg(unix)]
    let listener = t3fleet_local::socket::Listener::bind(&dir).await?;
    #[cfg(windows)]
    let listener = t3fleet_local::pipe::Listener::bind()?;
    let db = Database::open_registry(&dir, &dir)?;
    let core = Coordinator::open(Arc::new(db), Arc::new(Cli))?;
    // Explicit first-run import only. Subsequent boots use durable state, including uncertain wakes.
    let registry = dir.join("bootstrap.json");
    if registry.exists() {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Import {
            machines: Vec<t3fleet_core::Machine>,
            mappings: Vec<t3fleet_core::Mapping>,
        }
        let import: Import = serde_json::from_slice(&std::fs::read(&registry)?)?;
        for mut machine in import.machines {
            if !machine.ready() || !machine.automatic {
                return Err(
                    "headless machines require explicit automatic policy and completed onboarding"
                        .into(),
                );
            }
            machine.cli = t3fleet_providers::trusted_cli(machine.key.provider, &machine.cli)?;
            core.save_machine(machine)?;
        }
        for mapping in import.mappings {
            core.map(mapping, false)?
        }
        std::fs::rename(
            &registry,
            dir.join(format!("imported-{}.json", uuid::Uuid::new_v4())),
        )?;
    }
    listener.serve(core).await?;
    Ok(())
}
