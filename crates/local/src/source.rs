//! Host-only local source simulation. The trusted caller authorizes the project,
//! repository, pin and private storage roots. No filesystem operation is on MCP.
pub(super) mod git;
mod output;
pub use output::Output;
pub(super) use output::{check_release, check_retirement};

use crate::{
    Database, lease,
    temporary::{SimulatedFleet, Target},
};
use git2::Repository;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};
use t3fleet_core::{Lease, LeaseRequest, Mapping, Reason, RunOwner, Source};
use uuid::Uuid;

pub type Snapshot = BTreeMap<String, Vec<u8>>;

/// Length-frame paths and contents in UTF-8 path order.
pub fn snapshot_digest(files: &Snapshot) -> [u8; 32] {
    let mut hash = Sha256::new();
    for (name, data) in files {
        for bytes in [name.as_bytes(), data.as_slice()] {
            hash.update((bytes.len() as u64).to_be_bytes());
            hash.update(bytes);
        }
    }
    hash.finalize().into()
}

pub enum Input<'a> {
    Git(&'a str),
    /// A T3-selected integration of the two exact writer outputs.
    Integration {
        base: &'a str,
        writers: [&'a Job; 2],
        revision: &'a str,
    },
    Snapshot {
        files: &'a Snapshot,
        digest: [u8; 32],
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub job_id: Uuid,
    pub target: Target,
    pub duration_secs: u32,
}

impl Job {
    pub(super) fn request(&self, source: Source) -> LeaseRequest {
        let t = &self.target;
        LeaseRequest {
            job_id: self.job_id,
            key: t.key.clone(),
            environment: t.environment.clone(),
            duration_secs: self.duration_secs.into(),
            // These are simulated destination IDs and a virtual mount. Never
            // accept a host path through the registry or expose one in a lease.
            mapping: Mapping {
                machine: t.key.resource.clone(),
                origin: t.owner.origin.clone(),
                project: t.owner.project.clone(),
                remote: self.job_id.to_string(),
                path: "/workspace".into(),
                source,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workspace {
    pub job: Job,
    pub directory: PathBuf,
    /// Input provenance only. Recovery never reopens the input repository.
    pub repository: Option<PathBuf>,
    pub revision: String,
    pub snapshot_digest: Option<[u8; 32]>,
    pub writers: Option<[Uuid; 2]>,
    pub artifact: PathBuf,
}

pub struct SourceHost<'a> {
    db: &'a Database,
    owner: &'a RunOwner,
    repository: Option<PathBuf>,
    workspaces: PathBuf,
    artifacts: PathBuf,
}

fn storage<T>(_: T) -> Reason {
    Reason::Storage
}

pub(super) fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS source_jobs(
            job_id TEXT PRIMARY KEY NOT NULL REFERENCES job_leases(job_id),
            operation TEXT NOT NULL REFERENCES temporary_operations(operation),
            workspace TEXT NOT NULL
        ) STRICT;
        CREATE INDEX IF NOT EXISTS source_target ON source_jobs(operation);
        CREATE TABLE IF NOT EXISTS source_exports(
            job_id TEXT PRIMARY KEY NOT NULL REFERENCES source_jobs(job_id),
            revision TEXT NOT NULL,
            digest BLOB NOT NULL,
            verified INTEGER NOT NULL DEFAULT 0
        ) STRICT;",
    )
}

pub(super) fn lookup(db: &Connection, id: Uuid) -> Result<Option<Workspace>, Reason> {
    let json: Option<String> = db
        .query_row(
            "SELECT workspace FROM source_jobs WHERE job_id=?1",
            [id.to_string()],
            |r| r.get(0),
        )
        .optional()
        .map_err(storage)?;
    json.map(|s| serde_json::from_str(&s).map_err(storage))
        .transpose()
}

fn root(path: &Path) -> Result<PathBuf, Reason> {
    if !path.is_absolute() || !path.is_dir() {
        return Err(Reason::InvalidInput);
    }
    path.canonicalize().map_err(storage)
}

impl<'a> SourceHost<'a> {
    /// Use disjoint, existing private roots outside the authorized repository.
    /// Snapshot-only hosts need no input repository.
    pub fn new(
        db: &'a Database,
        owner: &'a RunOwner,
        repository: Option<&Path>,
        workspaces: &Path,
        artifacts: &Path,
    ) -> Result<Self, Reason> {
        let workspaces = root(workspaces)?;
        let artifacts = root(artifacts)?;
        let overlaps = |a: &Path, b: &Path| a.starts_with(b) || b.starts_with(a);
        if overlaps(&artifacts, &workspaces) {
            return Err(Reason::InvalidInput);
        }
        let repository = repository.map(root).transpose()?;
        if let Some(path) = &repository {
            if overlaps(path, &workspaces) || overlaps(path, &artifacts) {
                return Err(Reason::InvalidInput);
            }
            git::origin(path)?;
        }
        Ok(Self {
            db,
            owner,
            repository,
            workspaces,
            artifacts,
        })
    }

    fn destination(&self, db: &Connection, job: &Job, now: u64) -> Result<(), Reason> {
        let t = &job.target;
        if t.owner != *self.owner {
            return Err(Reason::IdentityMismatch);
        }
        let fleet = SimulatedFleet::new(self.db, t.key.provider, &t.key.account)?;
        if fleet.checked_destination(db, self.owner, t.operation, job.duration_secs, now)? != *t {
            return Err(Reason::IdentityMismatch);
        }
        Ok(())
    }

    fn artifact(&self, id: Uuid) -> PathBuf {
        self.artifacts.join(format!("{id}.pack"))
    }

    fn bound(&self, db: &Connection, job: &Job) -> Result<Workspace, Reason> {
        let w = lookup(db, job.job_id)?.ok_or(Reason::InvalidInput)?;
        if w.job != *job
            || job.target.owner != *self.owner
            || w.directory.parent() != Some(&self.workspaces)
            || w.artifact != self.artifact(job.job_id)
        {
            return Err(Reason::IdentityMismatch);
        }
        Ok(w)
    }

    /// Reconcile a lost acknowledgement. Never reset, replace or clean a
    /// previously published workspace.
    pub fn verify(&self, job: &Job) -> Result<Workspace, Reason> {
        let w = self.db.transaction(|db| {
            let w = self.bound(db, job)?;
            let l = lease::lookup(db, job.job_id)?.ok_or(Reason::Storage)?;
            if l.released_at.is_some() {
                return Err(Reason::InUse);
            }
            Ok(w)
        })?;
        git::clean(
            &git::open(&w.directory)?,
            git::oid(&w.revision)?,
            job.job_id,
            true,
        )?;
        Ok(w)
    }

    fn stage(&self) -> Result<(tempfile::TempDir, Repository), Reason> {
        if root(&self.workspaces)? != self.workspaces {
            return Err(Reason::IdentityMismatch);
        }
        let dir = tempfile::tempdir_in(&self.workspaces).map_err(storage)?;
        let repo = Repository::init_opts(
            dir.path(),
            git2::RepositoryInitOptions::new()
                .external_template(false)
                .no_reinit(true),
        )
        .map_err(storage)?;
        Ok((dir, repo))
    }

    /// Only the explicit allocation is eligible. Staging is private until the
    /// lease and source binding have committed together.
    pub fn prepare(&self, job: &Job, input: Input<'_>, now: u64) -> Result<Workspace, Reason> {
        self.db.transaction(|db| self.destination(db, job, now))?;
        let (dir, repo) = self.stage()?;
        let mut writers = None;
        let (id, snapshot_digest) = match input {
            Input::Git(revision) | Input::Integration { revision, .. } => {
                let id = git::oid(revision)?;
                let origin = git::origin(self.repository.as_deref().ok_or(Reason::Unmapped)?)?;
                git::unpack(&repo, &git::pack(&origin, &[id])?)?;
                if let Input::Integration {
                    base,
                    writers: jobs,
                    ..
                } = input
                {
                    self.integration(&repo, id, job, base, jobs)?;
                    writers = Some(jobs.map(|w| w.job_id));
                }
                (id, None)
            }
            Input::Snapshot { files, digest } => {
                if snapshot_digest(files) != digest {
                    return Err(Reason::IdentityMismatch);
                }
                (git::snapshot(&repo, files)?, Some(digest))
            }
        };
        git::checkout(&repo, id, job.job_id)?;
        drop(repo);
        let workspace = Workspace {
            job: job.clone(),
            directory: dir.path().to_owned(),
            repository: if snapshot_digest.is_some() {
                None
            } else {
                self.repository.clone()
            },
            revision: id.to_string(),
            snapshot_digest,
            writers,
            artifact: self.artifact(job.job_id),
        };
        let source = if snapshot_digest.is_some() {
            Source::Copy
        } else {
            Source::Git
        };
        let lease = Lease {
            request: job.request(source),
            acquired_at: now,
            released_at: None,
        };
        lease.validate()?;
        self.db.transaction(|db| {
            self.destination(db, job, now)?;
            let existing = lease::lookup(db, job.job_id)?;
            if let Some(p) = crate::scheduler::lookup(db, job.job_id)? {
                let scheduled = existing.ok_or(Reason::IdConflict)?;
                crate::scheduler::check_workspace(&p, &scheduled, &workspace)?;
                if scheduled.status(now) != t3fleet_core::LeaseStatus::Active
                    || now < scheduled.acquired_at
                {
                    return Err(Reason::Deadline);
                }
                if lookup(db, job.job_id)?.is_some() {
                    return Err(Reason::IdConflict);
                }
            } else {
                if existing.is_some() {
                    return Err(Reason::IdConflict);
                }
                if Database::outstanding(db)?.iter().any(|l| {
                    l.request.key == job.target.key
                        || l.request.environment == job.target.environment
                }) {
                    return Err(Reason::InUse);
                }
                lease::insert(db, &lease)?;
            }
            let changed = db
                .execute(
                    "INSERT INTO source_jobs(job_id, operation, workspace) VALUES(?1, ?2, ?3)",
                    params![
                        job.job_id.to_string(),
                        job.target.operation.to_string(),
                        serde_json::to_string(&workspace).map_err(storage)?
                    ],
                )
                .map_err(storage)?;
            if changed != 1 {
                return Err(Reason::Storage);
            }
            // Even an ambiguous commit must leave the published directory intact.
            let _ = dir.keep();
            Ok(workspace)
        })
    }
}
