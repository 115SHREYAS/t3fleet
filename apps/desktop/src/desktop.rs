use std::{sync::Arc, time::Duration};
use t3fleet_core::{
    Coordinator, Key, Lease, LeaseOwner, Machine, Mapping, Observation, Reason, RunActivity, State,
};
use t3fleet_core::{ReadinessTarget, Verification};
use t3fleet_local::{Database, pipe::Listener};
use t3fleet_providers::{Cli, trusted_cli};
use tauri::{
    AppHandle, Manager, WindowEvent,
    menu::{Menu, MenuItem},
    tray::TrayIconBuilder,
};
use tauri_plugin_autostart::ManagerExt;
use uuid::Uuid;

type Core<'a> = tauri::State<'a, Arc<Coordinator>>;

// Only read the local server's non-secret ID. Settings, credentials and the
// encrypted connection catalog are neither needed nor evidence of a link.
fn origin_id() -> Result<String, Reason> {
    use std::{io::Read, path::PathBuf};
    let home = std::env::var_os("T3CODE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join(".t3")))
        .filter(|p| p.is_absolute())
        .ok_or(Reason::SetupRequired)?;
    let mut id = String::new();
    std::fs::File::open(home.join("userdata/environment-id"))
        .and_then(|file| file.take(131).read_to_string(&mut id))
        .map_err(|_| Reason::SetupRequired)?;
    let id = id.trim_end_matches(['\r', '\n']);
    if !t3fleet_core::valid_id(id) {
        return Err(Reason::SetupRequired);
    }
    Ok(id.into())
}

#[tauri::command]
fn begin_verification(
    core: Core<'_>,
    machine: String,
    key: Key,
    environment: String,
) -> Result<Verification, Reason> {
    core.begin_verification(ReadinessTarget {
        machine,
        key,
        environment,
        origin: origin_id()?,
    })
}

#[tauri::command]
fn allow_link_read(core: Core<'_>, id: Uuid) -> Result<(), Reason> {
    core.allow_link_read(id, &origin_id()?)
}

#[tauri::command]
fn verification(core: Core<'_>, id: Uuid) -> Result<Verification, Reason> {
    core.verification(id, &origin_id()?)
}

#[tauri::command]
fn end_verification(core: Core<'_>, id: Uuid) -> Result<(), Reason> {
    core.end_verification(id)
}
#[tauri::command]
fn cached(core: Core<'_>) -> Result<State, Reason> {
    core.snapshot()
}
#[tauri::command]
fn outstanding_leases(core: Core<'_>) -> Result<Vec<Lease>, Reason> {
    core.outstanding_leases()
}
#[tauri::command]
fn run_activity(db: tauri::State<'_, Arc<Database>>) -> Result<Vec<RunActivity>, Reason> {
    db.run_activity(t3fleet_core::now())
}
#[tauri::command]
fn release_lease(core: Core<'_>, owner: LeaseOwner) -> Result<(), Reason> {
    core.release_lease(owner).map(|_| ())
}
#[tauri::command]
fn pause(core: Core<'_>, paused: bool) -> Result<(), Reason> {
    core.pause(paused)
}
#[tauri::command]
fn mapping(core: Core<'_>, value: Mapping, remove: bool) -> Result<(), Reason> {
    core.map(value, remove)
}
#[tauri::command]
fn detach(core: Core<'_>, request_id: Uuid) -> Result<(), Reason> {
    core.detach(request_id)
}
#[tauri::command]
fn decide(core: Core<'_>, operation: Uuid, approve: bool) -> Result<(), Reason> {
    core.decide(operation, approve)
}
#[tauri::command]
fn launch(app: AppHandle, enabled: Option<bool>) -> Result<bool, Reason> {
    let manager = app.autolaunch();
    match enabled {
        None => (),
        Some(true) => manager.enable().map_err(|_| Reason::LocalUnavailable)?,
        Some(false) => manager.disable().map_err(|_| Reason::LocalUnavailable)?,
    }
    manager.is_enabled().map_err(|_| Reason::LocalUnavailable)
}
#[tauri::command]
async fn probe(core: Core<'_>, mut machine: Machine) -> Result<(Key, Observation), Reason> {
    machine.cli = trusted_cli(machine.key.provider, &machine.cli)?;
    let (key, observation) = Cli::check_connection(&machine).await?;
    if core
        .snapshot()?
        .entry(&machine.name)
        .is_ok_and(|e| e.machine.key == key)
    {
        core.observe(&machine.name, &key, observation)?;
    }
    Ok((key, observation))
}
#[tauri::command]
async fn configure(core: Core<'_>, mut machine: Machine) -> Result<(), Reason> {
    if machine.enabled {
        machine.cli = trusted_cli(machine.key.provider, &machine.cli)?;
        if !machine.configured() {
            return Err(Reason::SetupRequired);
        }
        // Confirm the identity using provider metadata before enabling automation.
        let (key, observation) = Cli::check_connection(&machine).await?;
        let name = machine.name.clone();
        core.save_machine(machine)?;
        return core.observe(&name, &key, observation);
    } else {
        machine.automatic = false;
    }
    core.save_machine(machine)
}
fn show(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}
fn menu(app: &AppHandle, s: &State) -> tauri::Result<Menu<tauri::Wry>> {
    let menu = Menu::new(app)?;
    let item = |id: &str, label: &str| -> tauri::Result<()> {
        menu.append(&MenuItem::with_id(app, id, label, true, None::<&str>)?)
    };
    item("open", "Open T3 Fleet")?;
    for (i, e) in s.machines.iter().enumerate() {
        let active = s
            .journal
            .iter()
            .filter(|t| t.machine == e.machine.name && t.phase.active())
            .collect::<Vec<_>>();
        let state = if let Some(t) = active.first() {
            format!("{:?} · {} requests", t.phase, active.len())
        } else if let Some(o) = e.observed {
            format!(
                "{:?} · {} min ago",
                o.power,
                t3fleet_core::now().saturating_sub(o.at) / 60
            )
        } else if e.machine.ready() {
            "No observation".into()
        } else {
            "Setup required".into()
        };
        item(
            &format!("machine-{i}"),
            &format!("{}   {state}", e.machine.name),
        )?;
    }
    item(
        "pause",
        if s.paused {
            "Resume wakes"
        } else {
            "Pause automatic wakes"
        },
    )?;
    item("quit", "Quit T3 Fleet")?;
    Ok(menu)
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let background = std::env::args().any(|s| s == "--background");
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _| {
            if !args.iter().any(|s| s == "--background") {
                show(app)
            }
        }))
        .plugin(
            tauri_plugin_autostart::Builder::new()
                .arg("--background")
                .build(),
        )
        .invoke_handler(tauri::generate_handler![
            begin_verification,
            allow_link_read,
            verification,
            end_verification,
            cached,
            outstanding_leases,
            run_activity,
            release_lease,
            pause,
            mapping,
            decide,
            detach,
            launch,
            probe,
            configure
        ])
        .on_window_event(|w, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = w.hide();
            }
        })
        .setup(move |app| {
            let listener = tauri::async_runtime::block_on(async { Listener::bind() })?;
            let dir = app.path().app_local_data_dir()?;
            std::fs::create_dir_all(&dir)?;
            let log = tracing_appender::rolling::Builder::new()
                .rotation(tracing_appender::rolling::Rotation::DAILY)
                .filename_prefix("fleet")
                .max_log_files(5)
                .build(dir.join("logs"))?;
            tracing_subscriber::fmt()
                .with_ansi(false)
                .with_writer(log)
                .with_target(false)
                .with_max_level(tracing::Level::INFO)
                .init();
            let db = Arc::new(Database::open_registry(
                &dir,
                &dir.with_file_name("dev.t3wake.desktop"),
            )?);
            let core = Coordinator::open(db.clone(), Arc::new(Cli))?;
            app.manage(db);
            app.manage(core.clone());
            let handle = app.handle().clone();
            let c = core.clone();
            tauri::async_runtime::spawn(async move {
                if listener.serve(c).await.is_err() {
                    tracing::error!("local transport stopped");
                    handle.exit(1);
                }
            });
            let initial = menu(app.handle(), &core.snapshot()?)?;
            let tray = TrayIconBuilder::with_id("fleet")
                .icon(app.default_window_icon().ok_or("missing app icon")?.clone())
                .tooltip("T3 Fleet")
                .menu(&initial)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "quit" => app.exit(0),
                    "pause" => {
                        let core = app.state::<Arc<Coordinator>>();
                        if let Ok(s) = core.snapshot() {
                            let _ = core.pause(!s.paused);
                        }
                    }
                    _ => show(app),
                })
                .build(app)?;
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let mut previous = Vec::new();
                let mut last_minute = 0;
                let mut pending = Vec::new();
                loop {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    let Ok(s) = core.snapshot() else { continue };
                    let minute = t3fleet_core::now() / 60;
                    let fingerprint = serde_json::to_vec(&s).unwrap_or_default();
                    if previous == fingerprint && last_minute == minute {
                        continue;
                    }
                    last_minute = minute;
                    previous = fingerprint;
                    let approvals = s
                        .journal
                        .iter()
                        .filter(|t| t.phase == t3fleet_core::Phase::Approval)
                        .map(|t| t.operation)
                        .collect::<Vec<_>>();
                    if approvals.iter().any(|op| !pending.contains(op)) {
                        show(&handle)
                    }
                    pending = approvals;
                    if let Ok(items) = menu(&handle, &s) {
                        let _ = tray.set_menu(Some(items));
                    }
                }
            });
            if !background {
                show(app.handle())
            }
            Ok(())
        })
        .run(tauri::generate_context!())?;
    Ok(())
}
