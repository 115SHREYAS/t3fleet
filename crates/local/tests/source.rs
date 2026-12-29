use git2::{Oid, Repository, Signature};
use std::{fs, path::PathBuf};
use t3fleet_core::{Kind, Money, Rate, Reason, ReservationRequest, RunBudget, RunOwner};
use t3fleet_local::{
    Database,
    source::{Input, Job, Snapshot, SourceHost, snapshot_digest},
    temporary::SimulatedFleet,
};
use uuid::Uuid;

struct Run {
    _tmp: tempfile::TempDir,
    db: Database,
    path: PathBuf,
    origin: Repository,
    work: PathBuf,
    owner: RunOwner,
    jobs: [Job; 3],
    base: String,
}

fn commit(repo: &Repository, name: &str, data: &str) -> String {
    let path = std::path::Path::new(name);
    fs::write(repo.workdir().unwrap().join(path), data).unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(path).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let parent = repo.head().ok().map(|h| h.peel_to_commit().unwrap());
    let who = Signature::now("Fixture", "test@localhost").unwrap();
    repo.commit(
        Some("HEAD"),
        &who,
        &who,
        name,
        &tree,
        &parent.iter().collect::<Vec<_>>(),
    )
    .unwrap()
    .to_string()
}

impl Run {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("fleet.sqlite");
        let db = Database::open(&path).unwrap();
        let owner = RunOwner {
            run_id: Uuid::new_v4(),
            origin: "local".into(),
            project: "fleet".into(),
        };
        let usd = |micros| Money {
            currency: "USD".into(),
            micros,
        };
        let _ = db
            .open_run(
                RunBudget {
                    owner: owner.clone(),
                    max_resources: 3,
                    duration_secs: 300,
                    limit: usd(60),
                },
                10,
            )
            .unwrap();
        let fleet = SimulatedFleet::new(&db, Kind::Boat, "account").unwrap();
        let batch = fleet
            .allocate(
                &owner,
                &[1, 2, 3].map(Uuid::from_u128),
                ReservationRequest {
                    provider: Kind::Boat,
                    account: "account".into(),
                    duration_secs: 120,
                    rate: Some(Rate {
                        price: usd(10),
                        unit_secs: 60,
                    }),
                },
                20,
            )
            .unwrap();
        let jobs = std::array::from_fn(|i| Job {
            job_id: Uuid::new_v4(),
            target: batch.allocations[i].target.clone(),
            duration_secs: 60,
        });
        let origin = Repository::init(tmp.path().join("origin")).unwrap();
        let base = commit(&origin, "base", "base\n");
        let work = tmp.path().join("work");
        fs::create_dir(&work).unwrap();
        Self {
            _tmp: tmp,
            db,
            path,
            origin,
            work,
            owner,
            jobs,
            base,
        }
    }

    fn host(&self) -> SourceHost<'_> {
        SourceHost::new(&self.db, &self.owner, self.origin.workdir(), &self.work).unwrap()
    }
}

#[test]
fn separate_pinned_repositories_do_not_copy_history_config_or_local_edits() {
    let mut run = Run::new();
    let revision = commit(&run.origin, "base", "pinned");
    let origin = run.origin.workdir().unwrap();
    fs::write(origin.join("base"), "unstaged").unwrap();
    fs::write(origin.join(".env"), "private fixture").unwrap();
    run.origin.remote("origin", "unused").unwrap();
    let host = run.host();
    let [a, b, _] = &run.jobs;
    let left = host.prepare(a, Input::Git(&revision), 21).unwrap();
    let right = host.prepare(b, Input::Git(&revision), 21).unwrap();
    assert_ne!(left.directory, right.directory);
    assert_eq!(host.verify(a).unwrap(), left);
    for w in [&left, &right] {
        let repo = Repository::open(&w.directory).unwrap();
        assert_eq!(repo.head().unwrap().target().unwrap().to_string(), revision);
        assert!(repo.find_commit(Oid::from_str(&run.base).unwrap()).is_err());
        assert!(repo.remotes().unwrap().is_empty());
        assert!(!w.directory.join(".env").exists());
    }
    fs::write(left.directory.join("base"), "writer's changes").unwrap();
    assert!(host.verify(a).is_err());
    assert_eq!(
        host.prepare(a, Input::Git(&revision), 22),
        Err(Reason::IdConflict)
    );
    assert_eq!(
        fs::read_to_string(left.directory.join("base")).unwrap(),
        "writer's changes"
    );
    assert_eq!(
        fs::read_to_string(right.directory.join("base")).unwrap(),
        "pinned"
    );
    assert_eq!(fs::read_to_string(origin.join("base")).unwrap(), "unstaged");
    run.db = Database::open(&run.path).unwrap();
    assert_eq!(run.host().verify(b).unwrap(), right);
    assert_eq!(run.db.outstanding_leases().unwrap().len(), 2);
}

#[test]
fn require_exact_active_destination_lease_and_repository() {
    let run = Run::new();
    let host = run.host();
    let [job, other, _] = &run.jobs;
    let prepare = |j: &Job| host.prepare(j, Input::Git(&run.base), 21);
    for pin in ["HEAD", &run.base[..8], &"0".repeat(40)] {
        assert!(host.prepare(job, Input::Git(pin), 21).is_err());
    }
    let mut wrong = job.clone();
    wrong.target.environment = other.target.environment.clone();
    assert_eq!(prepare(&wrong), Err(Reason::IdentityMismatch));
    wrong = job.clone();
    wrong.target.owner.project = "other".into();
    assert_eq!(prepare(&wrong), Err(Reason::IdentityMismatch));
    assert!(SourceHost::new(&run.db, &run.owner, Some(&run.work), &run.work).is_err());
    let fleet = SimulatedFleet::new(&run.db, Kind::Boat, "account").unwrap();
    fleet.cleanup(&other.target, true, 21).unwrap();
    assert_eq!(prepare(other), Err(Reason::NotRunning));
    assert!(run.db.outstanding_leases().unwrap().is_empty());
    assert_eq!(fs::read_dir(&run.work).unwrap().count(), 0);
    let w = prepare(job).unwrap();
    assert_eq!(fleet.cleanup(&job.target, true, 24), Err(Reason::InUse));
    wrong = job.clone();
    wrong.job_id = other.job_id;
    assert_eq!(prepare(&wrong), Err(Reason::InUse));
    fs::write(w.directory.join(".git/fleet-job"), other.job_id.to_string()).unwrap();
    assert_eq!(host.verify(job), Err(Reason::IdentityMismatch));
}

#[test]
fn snapshot_is_explicit_digest_bound_and_confined() {
    let run = Run::new();
    let host = SourceHost::new(&run.db, &run.owner, None, &run.work).unwrap();
    let job = &run.jobs[0];
    let input = |files: &Snapshot, digest| host.prepare(job, Input::Snapshot { files, digest }, 21);
    for name in [
        "../escape",
        "/absolute",
        "a//b",
        "a/./b",
        "C:\\file",
        "a/.GiT/config",
        ".env.local",
        "src/id_rsa",
        "x.key",
    ] {
        let files = Snapshot::from([(name.into(), vec![1])]);
        assert_eq!(
            input(&files, snapshot_digest(&files)),
            Err(Reason::InvalidInput)
        );
    }
    assert!(!run.work.join("escape").exists());
    let files = Snapshot::from([("src/bytes".into(), vec![0, 255, 1])]);
    assert_eq!(input(&files, [0; 32]), Err(Reason::IdentityMismatch));
    let w = input(&files, snapshot_digest(&files)).unwrap();
    assert_eq!(
        fs::read(w.directory.join("src/bytes")).unwrap(),
        [0, 255, 1]
    );
    assert_eq!(host.verify(job).unwrap(), w);
    assert!(!w.directory.join("base").exists());
}

#[test]
fn unsafe_tree_or_failed_journal_never_publishes_a_destination() {
    let run = Run::new();
    let host = run.host();
    let job = &run.jobs[0];
    let secret = commit(&run.origin, ".env", "fixture");
    assert_eq!(
        host.prepare(job, Input::Git(&secret), 21),
        Err(Reason::InvalidInput)
    );
    rusqlite::Connection::open(&run.path).unwrap().execute_batch(
        "CREATE TRIGGER fail BEFORE INSERT ON source_jobs BEGIN SELECT RAISE(ABORT,'full'); END;").unwrap();
    assert_eq!(
        host.prepare(job, Input::Git(&run.base), 21),
        Err(Reason::Storage)
    );
    assert!(run.db.outstanding_leases().unwrap().is_empty());
    assert_eq!(fs::read_dir(&run.work).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn symlink_in_a_git_tree_never_reaches_the_workspace() {
    let run = Run::new();
    std::os::unix::fs::symlink("../outside", run.origin.workdir().unwrap().join("link")).unwrap();
    let mut index = run.origin.index().unwrap();
    index.add_path("link".as_ref()).unwrap();
    index.write().unwrap();
    let pin = commit(&run.origin, "base", "contains link");
    assert_eq!(
        run.host().prepare(&run.jobs[0], Input::Git(&pin), 21),
        Err(Reason::InvalidInput)
    );
    assert_eq!(fs::read_dir(&run.work).unwrap().count(), 0);
}
