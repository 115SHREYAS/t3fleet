mod common;
use common::idle;
use git2::{Oid, Repository, Signature};
use std::{
    fs,
    path::{Path, PathBuf},
};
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
    artifacts: PathBuf,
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
        let artifacts = tmp.path().join("artifacts");
        fs::create_dir(&artifacts).unwrap();
        Self {
            _tmp: tmp,
            db,
            path,
            origin,
            work,
            artifacts,
            owner,
            jobs,
            base,
        }
    }

    fn with_repo(&self, repo: Option<&Path>) -> Result<SourceHost<'_>, Reason> {
        SourceHost::new(&self.db, &self.owner, repo, &self.work, &self.artifacts)
    }

    fn host(&self) -> SourceHost<'_> {
        self.with_repo(self.origin.workdir()).unwrap()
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
    assert!(run.with_repo(Some(&run.work)).is_err());
    let fleet = SimulatedFleet::new(&run.db, Kind::Boat, "account").unwrap();
    fleet
        .observe(&other.target, &idle(&other.target, 21, &[]), false, 21)
        .unwrap();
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
    let host = run.with_repo(None).unwrap();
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
    let collision = Snapshot::from([("a".into(), vec![1]), ("a/b".into(), vec![2])]);
    assert!(input(&collision, snapshot_digest(&collision)).is_err());
    let files = Snapshot::from([
        ("src/bytes".into(), vec![0, 255, 1]),
        (
            ".gitattributes".into(),
            b"*.txt text\n*.lf text eol=lf\n*.win text eol=crlf\n*.auto text=auto\n".to_vec(),
        ),
        ("src/crlf.auto".into(), b"first\r\nsecond\r\n".to_vec()),
        ("crlf.txt".into(), b"always\r\n".to_vec()),
        ("src/crlf.lf".into(), b"unix\r\n".to_vec()),
        ("src/crlf.win".into(), b"windows\r\n".to_vec()),
    ]);
    assert_eq!(input(&files, [0; 32]), Err(Reason::IdentityMismatch));
    let w = input(&files, snapshot_digest(&files)).unwrap();
    for (name, bytes) in &files {
        assert_eq!(&fs::read(w.directory.join(name)).unwrap(), bytes);
    }
    assert_eq!(host.verify(job).unwrap(), w);
    assert!(!w.directory.join("base").exists());
    let file = w.directory.join("crlf.txt");
    fs::write(&file, b"always\n").unwrap();
    assert!(host.verify(job).is_err());
    fs::write(&file, &files["crlf.txt"]).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(host.verify(job), Err(Reason::InUse));
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    }
    assert_eq!(host.verify(job).unwrap(), w);
    let repo = Repository::open(&w.directory).unwrap();
    let mut index = repo.index().unwrap();
    index.remove_path(Path::new("crlf.txt")).unwrap();
    index.write().unwrap();
    assert_eq!(host.export(job, &w.revision), Err(Reason::InUse));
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

fn scope(job: &Job) -> t3fleet_core::LeaseScope<'_> {
    t3fleet_core::LeaseScope {
        job_id: job.job_id,
        origin: &job.target.owner.origin,
        project: &job.target.owner.project,
    }
}

fn import(repo: &Repository, bytes: &[u8]) {
    use std::io::Write;
    let odb = repo.odb().unwrap();
    let mut writer = odb.packwriter().unwrap();
    writer.write_all(bytes).unwrap();
    writer.commit().unwrap();
}

#[test]
fn lost_export_receipt_recovers_without_the_writer_and_protects_retirement() {
    let mut run = Run::new();
    let job = &run.jobs[0];
    let w = run.host().prepare(job, Input::Git(&run.base), 21).unwrap();
    let head = commit(
        &Repository::open(&w.directory).unwrap(),
        "result",
        "retained",
    );
    let sql = rusqlite::Connection::open(&run.path).unwrap();
    sql.execute_batch(
        "CREATE TRIGGER lose BEFORE UPDATE ON source_exports
        BEGIN SELECT RAISE(ABORT,'lost receipt'); END;",
    )
    .unwrap();
    assert_eq!(run.host().export(job, &head), Err(Reason::Storage));
    assert!(w.artifact.is_file());
    assert_eq!(run.db.release_lease(scope(job), 32), Err(Reason::InUse));
    assert_eq!(
        SimulatedFleet::new(&run.db, Kind::Boat, "account")
            .unwrap()
            .cleanup(&job.target, true, 33),
        Err(Reason::InUse)
    );
    sql.execute_batch("DROP TRIGGER lose").unwrap();
    drop(sql);
    fs::remove_dir_all(&w.directory).unwrap();
    run.db = Database::open(&run.path).unwrap();
    // The original Git repository is unavailable on the recovery host.
    let host = run.with_repo(None).unwrap();
    let (saved, pending) = host.recovery(job).unwrap();
    assert_eq!(saved, w);
    let pending = pending.unwrap();
    assert_eq!(pending.revision, head);
    assert!(!pending.verified);
    assert_eq!(host.export(job, &run.base), Err(Reason::IdConflict));
    let output = host.export(job, &head).unwrap();
    assert!(output.verified);
    assert_eq!(output.digest, pending.digest);
    let bytes = host.read_output(job).unwrap();
    let restore = Repository::init_bare(run.work.join("restore")).unwrap();
    import(&restore, &bytes);
    let commit = restore.find_commit(Oid::from_str(&head).unwrap()).unwrap();
    assert_eq!(commit.parent(0).unwrap().id().to_string(), run.base);
    let tree = commit.tree().unwrap();
    assert_eq!(
        restore
            .find_blob(tree.get_name("result").unwrap().id())
            .unwrap()
            .content(),
        b"retained"
    );
    fs::write(&w.artifact, "corrupt").unwrap();
    assert_eq!(host.read_output(job), Err(Reason::IdentityMismatch));
    assert_eq!(
        run.db.release_lease(scope(job), 40),
        Err(Reason::IdentityMismatch)
    );
    fs::write(&w.artifact, &bytes).unwrap();
    run.db.release_lease(scope(job), 40).unwrap();
    let fleet = SimulatedFleet::new(&run.db, Kind::Boat, "account").unwrap();
    let t = &job.target;
    assert_eq!(
        fleet.observe(t, &idle(t, 40, &[]), false, 40),
        Err(Reason::InUse)
    );
    fleet
        .observe(t, &idle(t, 41, &[job.job_id]), false, 41)
        .unwrap();
    fs::remove_file(&w.artifact).unwrap();
    assert_eq!(fleet.cleanup(&job.target, true, 41), Err(Reason::Storage));
    fs::write(&w.artifact, &bytes).unwrap();
    fleet.cleanup(&job.target, true, 42).unwrap();
    fleet
        .observe(t, &idle(t, 43, &[job.job_id]), false, 43)
        .unwrap();
    fs::write(&w.artifact, "changed after stop").unwrap();
    assert_eq!(fleet.delete(t, true, 43), Err(Reason::IdentityMismatch));
    fs::write(&w.artifact, &bytes).unwrap();
    fleet.delete(t, true, 44).unwrap();
    assert_eq!(host.export(job, &head).unwrap(), output);
}

#[test]
fn dirty_wrong_or_unrelated_output_never_authorizes_release() {
    let run = Run::new();
    let host = run.host();
    let job = &run.jobs[0];
    let w = host.prepare(job, Input::Git(&run.base), 21).unwrap();
    let repo = Repository::open(&w.directory).unwrap();
    let mut other = job.clone();
    other.target = run.jobs[1].target.clone();
    assert_eq!(
        host.export(&other, &run.base),
        Err(Reason::IdentityMismatch)
    );
    fs::write(w.directory.join("pending"), "untracked").unwrap();
    assert_eq!(host.export(job, &run.base), Err(Reason::InUse));
    let head = commit(&repo, "pending", "committed");
    assert_eq!(host.export(job, &run.base), Err(Reason::IdentityMismatch));
    let tree = repo
        .find_commit(Oid::from_str(&head).unwrap())
        .unwrap()
        .tree()
        .unwrap();
    let who = Signature::now("Fixture", "test@localhost").unwrap();
    let orphan = repo
        .commit(None, &who, &who, "unrelated", &tree, &[])
        .unwrap();
    repo.set_head_detached(orphan).unwrap();
    assert_eq!(
        host.export(job, &orphan.to_string()),
        Err(Reason::IdentityMismatch)
    );
    assert_eq!(host.recovery(job).unwrap(), (w, None));
    assert_eq!(run.db.release_lease(scope(job), 30), Err(Reason::InUse));
}

#[test]
fn cannot_overwrite_an_existing_artifact_or_follow_it_outside_storage() {
    let run = Run::new();
    let job = &run.jobs[0];
    let files = Snapshot::from([("data".into(), b"example".to_vec())]);
    let host = run.host();
    let w = host
        .prepare(
            job,
            Input::Snapshot {
                files: &files,
                digest: snapshot_digest(&files),
            },
            21,
        )
        .unwrap();
    fs::write(&w.artifact, b"existing").unwrap();
    assert_eq!(host.export(job, &w.revision), Err(Reason::IdentityMismatch));
    assert_eq!(fs::read(&w.artifact).unwrap(), b"existing");
    assert!(!host.recovery(job).unwrap().1.unwrap().verified);
    fs::remove_file(&w.artifact).unwrap();
    let output = host.export(job, &w.revision).unwrap();
    assert!(output.verified);
    #[cfg(unix)]
    {
        let outside = run.work.join("other");
        fs::rename(&w.artifact, &outside).unwrap();
        std::os::unix::fs::symlink(outside, &w.artifact).unwrap();
        assert_eq!(host.read_output(job), Err(Reason::IdentityMismatch));
    }
}

// T3, independently of Fleet, chooses the commit. This fixture can also
// deliberately drop one change while retaining both parent IDs.
fn select(run: &Run, drop_right: bool) -> String {
    let repo = &run.origin;
    let load = |job| {
        let host = run.host();
        let bytes = host.read_output(job).unwrap();
        let receipt = host.recovery(job).unwrap().1.unwrap();
        let id = Oid::from_str(&receipt.revision).unwrap();
        if !repo.odb().unwrap().exists(id) {
            import(repo, &bytes);
        }
        repo.find_commit(id).unwrap()
    };
    let a = load(&run.jobs[0]);
    let b = load(&run.jobs[1]);
    let tree = if drop_right {
        a.tree().unwrap()
    } else {
        let base = a.parent(0).unwrap().tree().unwrap();
        let mut index = repo
            .merge_trees(&base, &a.tree().unwrap(), &b.tree().unwrap(), None)
            .unwrap();
        assert!(!index.has_conflicts());
        repo.find_tree(index.write_tree_to(repo).unwrap()).unwrap()
    };
    let who = Signature::now("T3", "test@localhost").unwrap();
    repo.commit(None, &who, &who, "integration", &tree, &[&a, &b])
        .unwrap()
        .to_string()
}

impl Run {
    fn writer(&self, n: usize, file: &str, data: &str) -> PathBuf {
        let job = &self.jobs[n];
        let host = self.host();
        let w = host.prepare(job, Input::Git(&self.base), 21).unwrap();
        let head = commit(&Repository::open(&w.directory).unwrap(), file, data);
        host.export(job, &head).unwrap();
        self.db.release_lease(scope(job), 31).unwrap();
        fs::remove_dir_all(w.directory).unwrap();
        w.artifact
    }

    fn tester(
        &self,
        base: &str,
        revision: &str,
    ) -> Result<t3fleet_local::source::Workspace, Reason> {
        let [a, b, t] = &self.jobs;
        self.host().prepare(
            t,
            Input::Integration {
                base,
                writers: [a, b],
                revision,
            },
            32,
        )
    }
}

#[test]
fn tester_requires_both_durable_outputs_the_requested_base_and_exact_combined_revision() {
    let run = Run::new();
    let path = run.writer(0, "backend", "one");
    assert_eq!(run.tester(&run.base, &run.base), Err(Reason::InvalidInput));
    run.writer(1, "frontend", "two");
    let selected = select(&run, false);
    let dropped = select(&run, true);
    assert_eq!(
        run.tester(&run.base, &dropped),
        Err(Reason::IdentityMismatch)
    );
    assert_eq!(
        run.tester(&run.base, &run.base),
        Err(Reason::IdentityMismatch)
    );
    assert_eq!(
        run.tester(&selected, &selected),
        Err(Reason::IdentityMismatch)
    );
    let bytes = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    assert!(run.tester(&run.base, &selected).is_err());
    assert!(run.db.outstanding_leases().unwrap().is_empty());
    fs::write(path, bytes).unwrap();
    let w = run.tester(&run.base, &selected).unwrap();
    assert_eq!(w.revision, selected);
    assert_eq!(w.writers, Some([run.jobs[0].job_id, run.jobs[1].job_id]));
    assert_eq!(
        fs::read_to_string(w.directory.join("backend")).unwrap(),
        "one"
    );
    assert_eq!(
        fs::read_to_string(w.directory.join("frontend")).unwrap(),
        "two"
    );
    let tester = &run.jobs[2];
    assert_eq!(run.host().verify(tester).unwrap(), w);
    run.host().export(tester, &selected).unwrap();
    run.db.release_lease(scope(tester), 40).unwrap();
}

#[test]
fn merge_conflict_blocks_tester_even_if_a_resolution_commit_was_supplied() {
    let run = Run::new();
    run.writer(0, "base", "one");
    run.writer(1, "base", "two");
    let resolved = select(&run, true);
    assert_eq!(
        run.tester(&run.base, &resolved),
        Err(Reason::IdentityMismatch)
    );
    assert!(run.db.outstanding_leases().unwrap().is_empty());
    assert_eq!(fs::read_dir(&run.work).unwrap().count(), 0);
}

#[test]
fn snapshot_writers_can_feed_a_separately_authorized_integration_repository() {
    let run = Run::new();
    let host = run.with_repo(None).unwrap();
    let files = Snapshot::from([("base".into(), b"snapshot".to_vec())]);
    let mut base = String::new();
    for (job, name) in run.jobs.iter().zip(["left", "right"]) {
        let w = host
            .prepare(
                job,
                Input::Snapshot {
                    files: &files,
                    digest: snapshot_digest(&files),
                },
                21,
            )
            .unwrap();
        base = w.revision;
        let head = commit(&Repository::open(w.directory).unwrap(), name, name);
        host.export(job, &head).unwrap();
    }
    let selected = select(&run, false);
    let tester = run.tester(&base, &selected).unwrap();
    assert_eq!(
        fs::read(tester.directory.join("base")).unwrap(),
        b"snapshot"
    );
}

#[test]
fn one_unchanged_writer_permits_only_the_exact_fast_forward() {
    let run = Run::new();
    let host = run.host();
    let [a, b, _] = &run.jobs;
    host.prepare(a, Input::Git(&run.base), 21).unwrap();
    host.export(a, &run.base).unwrap();
    run.writer(1, "result", "changed");
    let head = host.recovery(b).unwrap().1.unwrap().revision;
    import(&run.origin, &host.read_output(b).unwrap());
    assert_eq!(
        run.tester(&run.base, &run.base),
        Err(Reason::IdentityMismatch)
    );
    assert_eq!(run.tester(&run.base, &head).unwrap().revision, head);
}

#[test]
fn unchanged_writers_can_both_retain_the_same_pack() {
    let run = Run::new();
    let host = run.host();
    for job in &run.jobs[..2] {
        host.prepare(job, Input::Git(&run.base), 21).unwrap();
        host.export(job, &run.base).unwrap();
    }
    assert_eq!(
        host.read_output(&run.jobs[0]).unwrap(),
        host.read_output(&run.jobs[1]).unwrap()
    );
    assert_eq!(run.tester(&run.base, &run.base).unwrap().revision, run.base);
}

#[test]
fn linked_worktree_is_an_authorized_input_but_not_a_fleet_destination() {
    let run = Run::new();
    let linked = run._tmp.path().join("linked");
    run.origin.worktree("linked", &linked, None).unwrap();
    let job = &run.jobs[0];
    let host = run.with_repo(Some(&linked)).unwrap();
    let w = host.prepare(job, Input::Git(&run.base), 21).unwrap();
    assert_eq!(w.repository, Some(linked.canonicalize().unwrap()));
    fs::remove_dir_all(w.directory.join(".git")).unwrap();
    fs::copy(linked.join(".git"), w.directory.join(".git")).unwrap();
    assert!(host.verify(job).is_err());
}

#[test]
fn ignored_build_products_block_initial_verification_but_stay_out_of_export() {
    let run = Run::new();
    let job = &run.jobs[0];
    let host = run.host();
    let pin = commit(&run.origin, ".gitignore", "target/\n");
    let w = host.prepare(job, Input::Git(&pin), 21).unwrap();
    fs::create_dir(w.directory.join("target")).unwrap();
    fs::write(w.directory.join("target/log"), "output").unwrap();
    assert_eq!(host.verify(job), Err(Reason::InUse));
    host.export(job, &pin).unwrap();
    let restore = Repository::init_bare(run.work.join("restore")).unwrap();
    import(&restore, &host.read_output(job).unwrap());
    assert!(
        !restore
            .odb()
            .unwrap()
            .exists(Oid::hash_object(git2::ObjectType::Blob, b"output").unwrap())
    );
}

#[test]
fn edits_after_export_block_both_watchdog_and_deletion() {
    let run = Run::new();
    let job = &run.jobs[0];
    let host = run.host();
    let w = host.prepare(job, Input::Git(&run.base), 21).unwrap();
    host.export(job, &run.base).unwrap();
    run.db.release_lease(scope(job), 22).unwrap();
    let fleet = SimulatedFleet::new(&run.db, Kind::Boat, "account").unwrap();
    let t = &job.target;
    for at in [82, 97, 112] {
        let mut sample = idle(t, at, &[job.job_id]);
        sample.last_activity = 22;
        fleet.observe(t, &sample, true, at).unwrap();
    }
    let late = w.directory.join("late");
    fs::write(&late, "new work").unwrap();
    assert_eq!(fleet.stop_if_idle(t, 112), Err(Reason::InUse));
    fs::remove_file(&late).unwrap();
    fleet
        .observe(t, &idle(t, 113, &[job.job_id]), false, 113)
        .unwrap();
    fleet.cleanup(t, true, 113).unwrap();
    fleet
        .observe(t, &idle(t, 114, &[job.job_id]), false, 114)
        .unwrap();
    commit(
        &Repository::open(&w.directory).unwrap(),
        "late",
        "unexported",
    );
    assert_eq!(fleet.delete(t, true, 114), Err(Reason::IdentityMismatch));
}
