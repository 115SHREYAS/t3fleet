//! Fixed CLI invocations. Provider output is untrusted and never included in errors or tracing.
use async_trait::async_trait;
use serde_json::Value;
use std::{
    path::PathBuf,
    process::{Output, Stdio},
    time::Duration,
};
use t3fleet_core::*;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
    time::timeout,
};

pub struct Cli;
#[derive(Clone, Copy, PartialEq)]
enum Operation {
    Inspect,
    CheckConnection,
    Wake,
}
impl Operation {
    fn limit_secs(self, provider: Kind) -> u64 {
        match (self, provider) {
            (Self::CheckConnection, Kind::Instabox) if cfg!(windows) => 30,
            (Self::Wake, Kind::Instabox) => 55,
            (Self::Wake, Kind::Boat) => 110,
            _ => 10,
        }
    }
}

#[derive(Debug, PartialEq)]
struct Invocation {
    executable: PathBuf,
    args: Vec<String>,
}
fn boat_path() -> Result<PathBuf, Reason> {
    #[cfg(windows)]
    let path = PathBuf::from(std::env::var_os("USERPROFILE").ok_or(Reason::MissingCli)?)
        .join(".ascii/bin/boat.exe");
    #[cfg(not(windows))]
    let path =
        PathBuf::from(std::env::var_os("HOME").ok_or(Reason::MissingCli)?).join(".ascii/bin/boat");
    if !path.is_absolute() {
        return Err(Reason::MissingCli);
    }
    Ok(path)
}
pub fn trusted_cli(kind: Kind, path: &str) -> Result<String, Reason> {
    if kind == Kind::Boat {
        return Ok(boat_path()?.to_string_lossy().into_owned());
    }
    let user = path
        .strip_prefix("/home/")
        .and_then(|s| s.strip_suffix("/.local/bin/instabox"))
        .ok_or(Reason::MissingCli)?;
    if !valid_id(user) || user.contains(':') {
        return Err(Reason::MissingCli);
    }
    Ok(path.into())
}
fn invocation(m: &Machine, target: &str, op: Operation) -> Result<Invocation, Reason> {
    let wake = op == Operation::Wake;
    if !valid_id(target) {
        return Err(Reason::InvalidInput);
    }
    let cli = trusted_cli(m.key.provider, &m.cli)?;
    if m.cli != cli {
        return Err(Reason::MissingCli);
    }
    match m.key.provider {
        Kind::Boat => {
            if !target.starts_with("bx_") {
                return Err(Reason::InvalidInput);
            }
            Ok(Invocation {
                executable: cli.into(),
                args: vec![
                    "--no-update".into(),
                    "--json".into(),
                    if wake { "resume" } else { "info" }.into(),
                    target.into(),
                ],
            })
        }
        Kind::Instabox => {
            #[cfg(windows)]
            let (executable, mut args) = {
                let root = PathBuf::from(std::env::var_os("SystemRoot").ok_or(Reason::MissingCli)?);
                if !root.is_absolute() {
                    return Err(Reason::MissingCli);
                }
                (
                    root.join("System32/wsl.exe"),
                    vec![
                        "-d".into(),
                        "Ubuntu".into(),
                        "--exec".into(),
                        "/usr/bin/timeout".into(),
                        if wake {
                            "55s".into()
                        } else {
                            format!("{}s", op.limit_secs(Kind::Instabox) - 1)
                        },
                        cli,
                    ],
                )
            };
            #[cfg(not(windows))]
            let (executable, mut args) = (PathBuf::from(cli), Vec::<String>::new());
            args.push(if wake { "wake" } else { "get" }.into());
            args.push(target.into());
            if !wake {
                args.push("--json".into());
            }
            Ok(Invocation { executable, args })
        }
    }
}
async fn bounded(stream: impl AsyncRead + Unpin) -> Result<Vec<u8>, Reason> {
    let mut bytes = vec![];
    stream
        .take(262145)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| Reason::ProviderFailed)?;
    if bytes.len() > 262144 {
        return Err(Reason::InvalidMetadata);
    }
    Ok(bytes)
}
fn classify(bytes: &[u8]) -> Reason {
    let msg = String::from_utf8_lossy(bytes).to_ascii_lowercase();
    if [
        "sign in",
        "signed out",
        "not logged in",
        "unauthorized",
        "session_expired",
        "authentication required",
        "please login",
        "login required",
    ]
    .iter()
    .any(|s| msg.contains(s))
    {
        Reason::SignedOut
    } else if msg.contains("cooldown") {
        Reason::Cooldown
    } else if msg.contains("no such file") || msg.contains("not found in wsl") {
        Reason::MissingCli
    } else {
        Reason::ProviderFailed
    }
}
async fn execute(i: Invocation) -> Result<Output, Reason> {
    let mut cmd = Command::new(i.executable);
    #[cfg(windows)]
    cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    let mut child = cmd
        .args(i.args)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| Reason::MissingCli)?;
    let stdout = child.stdout.take().ok_or(Reason::ProviderFailed)?;
    let stderr = child.stderr.take().ok_or(Reason::ProviderFailed)?;
    let (stdout, stderr, status) = tokio::try_join!(bounded(stdout), bounded(stderr), async {
        child.wait().await.map_err(|_| Reason::ProviderFailed)
    })?;
    Ok(Output {
        stdout,
        stderr,
        status,
    })
}

async fn run(
    m: &Machine,
    target: &str,
    op: Operation,
    launch: impl AsyncFnOnce(Invocation) -> Result<Output, Reason>,
) -> Result<Vec<u8>, Reason> {
    let i = invocation(m, target, op)?;
    // Start the overall deadline before launching WSL. The Linux timer starts only after boot.
    let limit = Duration::from_secs(op.limit_secs(m.key.provider));
    let mut output = timeout(limit, launch(i))
        .await
        .map_err(|_| Reason::Deadline)??;
    if !output.status.success() {
        // GNU timeout reports 124 when the inner CLI deadline expires.
        if cfg!(windows)
            && op == Operation::CheckConnection
            && m.key.provider == Kind::Instabox
            && output.status.code() == Some(124)
        {
            return Err(Reason::Deadline);
        }
        output.stderr.extend(output.stdout);
        return Err(classify(&output.stderr));
    }
    Ok(output.stdout)
}
fn timestamp(v: &Value) -> Result<Option<u64>, Reason> {
    if v.is_null() {
        return Ok(None);
    }
    let date = OffsetDateTime::parse(v.as_str().ok_or(Reason::InvalidMetadata)?, &Rfc3339)
        .map_err(|_| Reason::InvalidMetadata)?;
    Ok(Some(
        date.unix_timestamp()
            .try_into()
            .map_err(|_| Reason::InvalidMetadata)?,
    ))
}

fn parse(provider: Kind, bytes: &[u8], at: u64) -> Result<(Key, Observation), Reason> {
    let root: Value = serde_json::from_slice(bytes).map_err(|_| Reason::InvalidMetadata)?;
    if root["ok"] == false || root["error"].is_object() {
        return Err(classify(bytes));
    }
    let v = root
        .get(match provider {
            Kind::Instabox => "machine",
            Kind::Boat => "sandbox",
        })
        .unwrap_or(&root);
    let field = |name: &str| {
        v[name]
            .as_str()
            .filter(|s| valid_id(s))
            .ok_or(Reason::InvalidMetadata)
    };
    let resource = field("id")?.to_string();
    let account = match provider {
        Kind::Instabox => field("orgId")?,
        Kind::Boat => v["team"]["id"]
            .as_str()
            .or_else(|| v["createdById"].as_str())
            .filter(|s| valid_id(s))
            .ok_or(Reason::InvalidMetadata)?,
    }
    .to_string();
    let state = field("state")?;
    let (power, expires) = match provider {
        Kind::Instabox => {
            let cooldown = timestamp(&v["cooldownUntil"])?;
            let running_until = timestamp(&v["runStartedAt"])?
                .zip(v["maxRunMinutes"].as_u64())
                .map(|(start, minutes)| start.saturating_add(minutes.saturating_mul(60)));
            let power = match state {
                "running" => Power::Running,
                "starting" | "resuming" => Power::Starting,
                "suspended"
                    if cooldown.is_some_and(|until| until > at) || v["maxRunMinutes"] == 0 =>
                {
                    Power::Cooldown
                }
                "suspended"
                    if timestamp(&v["autoSuspendedAt"])?.is_some()
                        && v["operationId"].is_null()
                        && v["desiredState"] == "suspended"
                        && v.get("cooldownUntil").is_some() =>
                {
                    Power::AutoPaused
                }
                "suspended" | "stopped" => Power::Stopped,
                _ => Power::Unknown,
            };
            (power, running_until)
        }
        Kind::Boat => {
            let power = match state {
                _ if v["keyLocked"] == true
                    || v["wipePendingUntilRestart"] == true
                    || !v["dataExpiredAt"].is_null() =>
                {
                    Power::Unknown
                }
                "ready" | "running" | "idle" => Power::Running,
                "init" | "provisioning" | "provisioned" | "cloning" | "resuming" | "starting" => {
                    Power::Starting
                }
                "archived" | "stopped" if v["snapshotAvailable"] == true => Power::Snapshot,
                "archived" | "stopped" => Power::Stopped,
                _ => Power::Unknown,
            };
            let expires = if power == Power::Snapshot {
                v["ttlSeconds"].as_u64().and_then(|ttl| at.checked_add(ttl))
            } else {
                timestamp(&v["archiveAfter"])?
            };
            (power, expires)
        }
    };
    Ok((
        Key {
            provider,
            account,
            resource,
        },
        Observation { power, at, expires },
    ))
}

impl Cli {
    /// Only the desktop's deliberate metadata test can resolve a name into a new immutable key.
    pub async fn check_connection(m: &Machine) -> Result<(Key, Observation), Reason> {
        Self::resolve(m, Operation::CheckConnection).await
    }

    async fn resolve(m: &Machine, op: Operation) -> Result<(Key, Observation), Reason> {
        let target = if m.key.resource.is_empty() {
            &m.name
        } else {
            &m.key.resource
        };
        let bytes = run(m, target, op, execute).await?;
        let (key, o) = parse(m.key.provider, &bytes, now())?;
        if (!m.key.account.is_empty() && key.account != m.key.account)
            || (!m.key.resource.is_empty() && key.resource != m.key.resource)
        {
            return Err(Reason::IdentityMismatch);
        }
        Ok((key, o))
    }
}
#[async_trait]
impl Provider for Cli {
    async fn inspect(&self, m: &Machine) -> Result<Observation, Reason> {
        let (key, o) = Self::resolve(m, Operation::Inspect).await?;
        if key != m.key {
            return Err(Reason::IdentityMismatch);
        }
        Ok(o)
    }
    async fn wake(&self, m: &Machine) -> Result<(), Reason> {
        run(m, &m.key.resource, Operation::Wake, execute)
            .await
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const INSTA: &[u8] = include_bytes!("../../../tests/fixtures/instabox.json");
    const BOAT: &[u8] = include_bytes!("../../../tests/fixtures/boat.json");

    #[test]
    fn only_windows_instabox_setup_gets_extra_time() {
        use Operation::*;
        assert_eq!(
            CheckConnection.limit_secs(Kind::Instabox),
            if cfg!(windows) { 30 } else { 10 }
        );
        assert_eq!(CheckConnection.limit_secs(Kind::Boat), 10);
        assert_eq!(Inspect.limit_secs(Kind::Instabox), 10);
        assert_eq!(Inspect.limit_secs(Kind::Boat), 10);
        assert_eq!(Wake.limit_secs(Kind::Instabox), 55);
        assert_eq!(Wake.limit_secs(Kind::Boat), 110);
    }

    #[cfg(windows)]
    mod wsl {
        use super::*;
        use std::os::windows::process::ExitStatusExt;
        use tokio::time::{Instant, sleep};

        fn machine() -> Machine {
            let mut m = State::defaults().machines.remove(0).machine;
            m.cli = "/home/test/.local/bin/instabox".into();
            m
        }

        #[tokio::test(start_paused = true)]
        async fn slow_connection_check_succeeds() {
            let m = machine();
            let bytes = run(&m, &m.name, Operation::CheckConnection, async |i| {
                assert_eq!(
                    i.args,
                    [
                        "-d",
                        "Ubuntu",
                        "--exec",
                        "/usr/bin/timeout",
                        "29s",
                        "/home/test/.local/bin/instabox",
                        "get",
                        "instabox",
                        "--json"
                    ]
                );
                sleep(Duration::from_secs(20)).await;
                Ok(Output {
                    status: Default::default(),
                    stdout: INSTA.to_vec(),
                    stderr: vec![],
                })
            })
            .await
            .unwrap();
            let (key, _) = parse(Kind::Instabox, &bytes, 10).unwrap();
            assert_eq!(key.resource, "vm_123");
            assert_eq!(key.account, "org_test");
        }

        #[tokio::test(start_paused = true)]
        async fn startup_and_lookup_share_one_deadline() {
            let m = machine();
            let start = Instant::now();
            let result = run(&m, &m.name, Operation::CheckConnection, async |_| {
                sleep(Duration::from_secs(8)).await;
                sleep(Duration::from_secs(25)).await;
                Err(Reason::ProviderFailed)
            })
            .await;
            assert_eq!(result, Err(Reason::Deadline));
            assert_eq!(start.elapsed(), Duration::from_secs(30));
        }

        #[tokio::test]
        async fn inner_timeout_is_specific_to_the_connection_check() {
            let m = machine();
            for (op, inner, reason) in [
                (Operation::CheckConnection, "29s", Reason::Deadline),
                (Operation::Inspect, "9s", Reason::ProviderFailed),
                (Operation::Wake, "55s", Reason::ProviderFailed),
            ] {
                let result = run(&m, "vm_123", op, async |i| {
                    assert_eq!(i.args[4], inner);
                    Ok(Output {
                        status: std::process::ExitStatus::from_raw(124),
                        stdout: vec![],
                        stderr: vec![],
                    })
                })
                .await;
                assert_eq!(result, Err(reason));
            }
        }
    }

    #[test]
    fn auto_suspension_is_required() {
        let (key, o) = parse(Kind::Instabox, INSTA, 10).unwrap();
        assert_eq!(key.resource, "vm_123");
        assert_eq!(o.power, Power::AutoPaused);
        let mut v: Value = serde_json::from_slice(INSTA).unwrap();
        v["autoSuspendedAt"] = Value::Null;
        assert_eq!(
            parse(Kind::Instabox, &serde_json::to_vec(&v).unwrap(), 10)
                .unwrap()
                .1
                .power,
            Power::Stopped
        );
        v["cooldownUntil"] = "2031-01-01T00:00:00Z".into();
        assert_eq!(
            parse(Kind::Instabox, &serde_json::to_vec(&v).unwrap(), 10)
                .unwrap()
                .1
                .power,
            Power::Cooldown
        );
    }
    #[test]
    fn runtime_and_snapshot_are_distinct() {
        let (k, o) = parse(Kind::Boat, BOAT, 100).unwrap();
        assert_eq!(k.account, "owner");
        assert_eq!(o.power, Power::Snapshot);
        assert_eq!(o.expires, Some(1900));
        let mut v: Value = serde_json::from_slice(BOAT).unwrap();
        v["sandbox"]["state"] = "ready".into();
        assert_eq!(
            parse(Kind::Boat, &serde_json::to_vec(&v).unwrap(), 10)
                .unwrap()
                .1
                .expires,
            None
        );
        v["sandbox"]["archiveAfter"] = "1970-01-01T01:00:00Z".into();
        assert_eq!(
            parse(Kind::Boat, &serde_json::to_vec(&v).unwrap(), 10)
                .unwrap()
                .1
                .expires,
            Some(3600)
        );
    }
    #[test]
    fn errors_are_redacted() {
        assert_eq!(classify(b"unauthorized secret=abc"), Reason::SignedOut);
        assert_eq!(classify(b"machine_cooldown"), Reason::Cooldown);
        assert_eq!(
            parse(Kind::Boat, b"token=abc", 0).unwrap_err(),
            Reason::InvalidMetadata
        );
    }
    #[test]
    fn fixed_argv() {
        let mut s = State::defaults();
        let m = &mut s.machines[0].machine;
        m.cli = "/home/test/.local/bin/instabox".into();
        assert!(invocation(m, "--login", Operation::CheckConnection).is_err());
        assert!(invocation(m, "x; echo", Operation::Wake).is_err());
        assert!(
            invocation(m, "vm_1", Operation::Wake)
                .unwrap()
                .args
                .ends_with(&["wake".into(), "vm_1".into()])
        );
        assert!(trusted_cli(Kind::Instabox, "/tmp/script").is_err());
        let m = &mut s.machines[1].machine;
        m.cli = trusted_cli(Kind::Boat, "").unwrap();
        assert_eq!(
            invocation(m, "bx_mock", Operation::Wake).unwrap().args,
            ["--no-update", "--json", "resume", "bx_mock"]
        );
    }
}
