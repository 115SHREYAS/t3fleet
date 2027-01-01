use std::sync::Arc;
use t3fleet_core::*;
use t3fleet_local::Database;
use uuid::Uuid;

struct NoCalls;
#[async_trait::async_trait]
impl Provider for NoCalls {
    async fn inspect(&self, _: &Machine) -> Result<Observation, Reason> {
        panic!("verification must not inspect power")
    }
    async fn wake(&self, _: &Machine) -> Result<(), Reason> {
        panic!("verification must not wake")
    }
}

fn fixture() -> (Arc<Coordinator>, ReadinessTarget) {
    let store = Arc::new(Database::open(std::path::Path::new(":memory:")).unwrap());
    let core = Coordinator::open(store, Arc::new(NoCalls)).unwrap();
    let mut m = core.snapshot().unwrap().machines.remove(1).machine;
    m.key.resource = "bx_fixture".into();
    m.key.account = "account".into();
    m.environment = "there".into();
    core.save_machine(m.clone()).unwrap();
    (
        core,
        ReadinessTarget {
            machine: m.name,
            key: m.key,
            environment: m.environment,
            origin: "here".into(),
        },
    )
}

fn request(v: &Verification) -> ReadinessRequest {
    ReadinessRequest {
        id: v.id,
        origin: v.target.origin.clone(),
        report: None,
    }
}

#[test]
fn one_use_link_only_never_changes_settings() {
    let (core, t) = fixture();
    let saved = serde_json::to_value(core.snapshot().unwrap()).unwrap();
    let v = core.begin_verification(t.clone()).unwrap();
    let list = serde_json::to_string(&core.call(Call::List(Filter::default()))).unwrap();
    assert!(!list.contains(&v.id.to_string()));
    let send = |r| core.call(Call::Readiness(r));
    assert!(matches!(
        send(request(&v)),
        Reply::Blocked(Reason::Declined)
    ));
    assert!(core.allow_link_read(v.id, "wrong").is_err());
    core.allow_link_read(v.id, "here").unwrap();
    assert!(core.allow_link_read(v.id, "here").is_err());
    let mut r = request(&v);
    r.report = Some(LinkReport {
        target: t.clone(),
        observation: LinkObservation::Answered {
            environment: t.environment.clone(),
        },
    });
    assert!(matches!(send(r.clone()), Reply::Blocked(_)));
    assert!(matches!(
        send(ReadinessRequest {
            origin: "other".into(),
            ..request(&v)
        }),
        Reply::Blocked(_)
    ));
    assert!(matches!(send(request(&v)),Reply::Readiness(target) if target==t));
    assert!(matches!(send(request(&v)), Reply::Blocked(_)));
    for field in [
        "machine",
        "origin",
        "environment",
        "account",
        "resource",
        "provider",
        "answer",
        "id",
    ] {
        let mut bad = r.clone();
        let report = bad.report.as_mut().unwrap();
        match field {
            "machine" => report.target.machine.push('x'),
            "origin" => report.target.origin.push('x'),
            "environment" => report.target.environment.push('x'),
            "account" => report.target.key.account.push('x'),
            "resource" => report.target.key.resource.push('x'),
            "provider" => report.target.key.provider = Kind::Instabox,
            "answer" => {
                report.observation = LinkObservation::Answered {
                    environment: "other".into(),
                }
            }
            _ => bad.id = Uuid::new_v4(),
        }
        assert!(matches!(send(bad), Reply::Blocked(_)), "{field}");
    }
    assert!(matches!(send(r.clone()), Reply::Recorded));
    assert!(matches!(send(r), Reply::Blocked(_)));
    assert!(core.verification(v.id, "elsewhere").is_err());
    assert!(matches!(
        core.verification(v.id, "here").unwrap().link,
        Some(LinkObservation::Answered { .. })
    ));
    assert_eq!(
        saved,
        serde_json::to_value(core.snapshot().unwrap()).unwrap()
    );
}

#[test]
fn cancelled_replaced_or_reassigned_requests_do_not_survive() {
    let (core, t) = fixture();
    let begin = || core.begin_verification(t.clone()).unwrap();
    let v = begin();
    let next = begin();
    assert!(core.verification(v.id, "here").is_err());
    core.end_verification(v.id).unwrap();
    assert!(core.verification(next.id, "here").is_ok());
    core.end_verification(next.id).unwrap();
    assert!(matches!(
        core.call(Call::Readiness(request(&next))),
        Reply::Blocked(_)
    ));
    let v = begin();
    let m = core
        .snapshot()
        .unwrap()
        .entry(&t.machine)
        .unwrap()
        .machine
        .clone();
    core.save_machine(Machine {
        environment: "changed".into(),
        ..m.clone()
    })
    .unwrap();
    core.save_machine(m).unwrap();
    assert!(core.verification(v.id, "here").is_err());
    let v = begin();
    core.map(
        Mapping {
            machine: t.machine.clone(),
            origin: "other".into(),
            project: "p".into(),
            remote: "r".into(),
            path: "/src".into(),
            source: Source::Git,
        },
        false,
    )
    .unwrap();
    assert!(core.verification(v.id, "here").is_err());
    assert!(core.begin_verification(t).is_err());
}
