//! An export is a standalone pack containing only the pinned base and the
//! job's linear commits. SQLite holds provenance and the SHA-256 receipt.
use super::*;
use git2::Oid;
use std::io::Write;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    pub revision: String,
    pub digest: [u8; 32],
    /// False until the published file has been independently imported.
    pub verified: bool,
}

fn output(db: &Connection, id: Uuid) -> Result<Option<Output>, Reason> {
    db.query_row(
        "SELECT revision, digest, verified FROM source_exports WHERE job_id=?1",
        [id.to_string()],
        |r| {
            Ok(Output {
                revision: r.get(0)?,
                digest: r.get(1)?,
                verified: r.get(2)?,
            })
        },
    )
    .optional()
    .map_err(storage)
}

fn read(w: &Workspace, receipt: &Output) -> Result<Vec<u8>, Reason> {
    let path = &w.artifact;
    if path.canonicalize().map_err(storage)? != *path || !path.is_file() {
        return Err(Reason::IdentityMismatch);
    }
    let bytes = fs::read(path).map_err(storage)?;
    if Sha256::digest(&bytes)[..] != receipt.digest {
        return Err(Reason::IdentityMismatch);
    }
    Ok(bytes)
}

fn retained(db: &Connection, w: &Workspace) -> Result<Output, Reason> {
    let receipt = output(db, w.job.job_id)?
        .filter(|o| o.verified)
        .ok_or(Reason::InUse)?;
    read(w, &receipt)?;
    Ok(receipt)
}

pub(crate) fn check_release(db: &Connection, id: Uuid) -> Result<(), Reason> {
    if let Some(w) = lookup(db, id)? {
        retained(db, &w)?;
    }
    Ok(())
}

/// A lost or corrupted export blocks retirement even after lease release.
pub(crate) fn check_retirement(
    db: &Connection,
    target: &Target,
) -> Result<std::collections::BTreeSet<Uuid>, Reason> {
    let mut jobs = std::collections::BTreeSet::new();
    let mut stmt = db
        .prepare("SELECT job_id, workspace FROM source_jobs WHERE operation=?1")
        .map_err(storage)?;
    let rows = stmt
        .query_map([target.operation.to_string()], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(storage)?;
    for row in rows {
        let (id, json) = row.map_err(storage)?;
        let w: Workspace = serde_json::from_str(&json).map_err(storage)?;
        if w.job.target != *target || w.job.job_id.to_string() != id {
            return Err(Reason::IdentityMismatch);
        }
        let receipt = retained(db, &w)?;
        // The checkout may already have been removed after export. If it
        // remains, do not discard edits made after the selected final commit.
        if w.directory.try_exists().map_err(storage)? {
            git::clean(
                &git::open(&w.directory)?,
                git::oid(&receipt.revision)?,
                w.job.job_id,
                false,
            )?;
        }
        jobs.insert(w.job.job_id);
    }
    Ok(jobs)
}

fn lineage(repo: &Repository, base: &str, head: &str) -> Result<Vec<Oid>, Reason> {
    let base = git::oid(base)?;
    let mut id = git::oid(head)?;
    let mut ids = vec![id];
    while id != base {
        let commit = repo.find_commit(id).map_err(storage)?;
        if commit.parent_count() != 1 {
            return Err(Reason::IdentityMismatch);
        }
        id = commit.parent_id(0).map_err(storage)?;
        ids.push(id);
    }
    Ok(ids)
}

fn capture(w: &Workspace, revision: &str) -> Result<git2::Buf, Reason> {
    let repo = git::open(&w.directory)?;
    git::clean(&repo, git::oid(revision)?, w.job.job_id, false)?;
    git::pack(&repo, &lineage(&repo, &w.revision, revision)?)
}

impl SourceHost<'_> {
    /// A missing receipt means the original checkout still needs export.
    /// A pending receipt pins the one exact pack that may complete the job.
    pub fn recovery(&self, job: &Job) -> Result<(Workspace, Option<Output>), Reason> {
        self.db.transaction(|db| {
            let w = self.bound(db, job)?;
            let receipt = output(db, job.job_id)?;
            let lease = lease::lookup(db, job.job_id)?.ok_or(Reason::Storage)?;
            let source = if w.snapshot_digest.is_some() {
                Source::Copy
            } else {
                Source::Git
            };
            if lease.request != job.request(source)
                || (lease.released_at.is_some() && !receipt.as_ref().is_some_and(|o| o.verified))
            {
                return Err(Reason::IdentityMismatch);
            }
            Ok((w, receipt))
        })
    }

    /// The host must quiesce the writer and explicitly select its final commit.
    /// A replay can finish from the durable pack even if the workspace is gone.
    pub fn export(&self, job: &Job, revision: &str) -> Result<Output, Reason> {
        let (w, prior) = self.recovery(job)?;
        let id = job.job_id.to_string();
        let (mut receipt, bytes) = match prior {
            Some(prior) if prior.revision != revision => return Err(Reason::IdConflict),
            Some(prior) if prior.verified => {
                read(&w, &prior)?;
                return Ok(prior);
            }
            Some(prior) => (prior, None),
            None => {
                let pack = capture(&w, revision)?;
                let digest: [u8; 32] = Sha256::digest(&*pack).into();
                self.db.transaction(|db| {
                    crate::scheduler::check_finished(db, job.job_id)?;
                    let changed = db
                        .execute(
                            "INSERT INTO source_exports(job_id, revision, digest) VALUES(?1, ?2, ?3)
                             ON CONFLICT(job_id) DO NOTHING",
                            params![id, revision, digest],
                        )
                        .map_err(storage)?;
                    if changed != 1 {
                        return Err(Reason::IdConflict);
                    }
                    Ok(())
                })?;
                let receipt = Output {
                    revision: revision.to_owned(),
                    digest,
                    verified: false,
                };
                (receipt, Some(pack))
            }
        };

        if root(&self.artifacts)? != self.artifacts {
            return Err(Reason::IdentityMismatch);
        }
        if !w.artifact.try_exists().map_err(storage)? {
            let pack = match bytes {
                Some(b) => b,
                None => {
                    let pack = capture(&w, revision)?;
                    if Sha256::digest(&*pack)[..] != receipt.digest {
                        return Err(Reason::IdentityMismatch);
                    }
                    pack
                }
            };
            let mut file = tempfile::NamedTempFile::new_in(&self.artifacts).map_err(storage)?;
            file.write_all(&pack).map_err(storage)?;
            file.as_file().sync_all().map_err(storage)?;
            file.persist_noclobber(&w.artifact).map_err(storage)?;
        }
        #[cfg(unix)]
        fs::File::open(&self.artifacts)
            .and_then(|d| d.sync_all())
            .map_err(storage)?;
        let (_scratch, repo) = self.stage()?;
        git::unpack(&repo, &read(&w, &receipt)?)?;
        for oid in lineage(&repo, &w.revision, revision)? {
            git::files(&repo, oid)?;
        }
        self.db.transaction(|db| {
            let changed = db.execute(
                "UPDATE source_exports SET verified=1 WHERE job_id=?1 AND revision=?2 AND digest=?3",
                params![id, revision, receipt.digest],
            ).map_err(storage)?;
            if changed != 1 {
                return Err(Reason::Storage);
            }
            Ok(())
        })?;
        receipt.verified = true;
        Ok(receipt)
    }

    /// Verified bytes for independent restoration or T3's integration repository.
    pub fn read_output(&self, job: &Job) -> Result<Vec<u8>, Reason> {
        let (w, receipt) = self.recovery(job)?;
        read(&w, &receipt.filter(|o| o.verified).ok_or(Reason::InUse)?)
    }

    pub(super) fn integration(
        &self,
        selected: &Repository,
        id: Oid,
        tester: &Job,
        base: &str,
        writers: [&Job; 2],
    ) -> Result<(), Reason> {
        let [a, b] = writers;
        if a.target == b.target || writers.iter().any(|w| w.target == tester.target) {
            return Err(Reason::IdentityMismatch);
        }
        // Recompute in a scratch repository. Neither writer checkouts nor the
        // origin's merge result are proof of what the retained outputs contain.
        let (_dir, repo) = self.stage()?;
        let mut imported_digest = None;
        let mut import = |job| {
            let (w, receipt) = self.recovery(job)?;
            let receipt = receipt.filter(|o| o.verified).ok_or(Reason::InUse)?;
            if w.revision != base || w.writers.is_some() {
                return Err(Reason::IdentityMismatch);
            }
            // Windows cannot replace a pack that libgit2 has mapped.
            let bytes = read(&w, &receipt)?;
            if imported_digest != Some(receipt.digest) {
                git::unpack(&repo, &bytes)?;
                imported_digest = Some(receipt.digest);
            }
            repo.find_commit(git::oid(&receipt.revision)?)
                .map_err(storage)
        };
        let left = import(a)?;
        let right = import(b)?;
        let commit = selected.find_commit(id).map_err(storage)?;
        let parents = commit.parent_ids().collect::<Vec<_>>();
        let base = git::oid(base)?;
        let heads = [left.id(), right.id()];
        let fast_forward = heads.contains(&id) && heads.iter().all(|&h| h == base || h == id);
        if !fast_forward && parents != heads && parents != [right.id(), left.id()] {
            return Err(Reason::IdentityMismatch);
        }
        let ancestor = repo
            .find_commit(base)
            .and_then(|c| c.tree())
            .map_err(storage)?;
        let mut merged = repo
            .merge_trees(
                &ancestor,
                &left.tree().map_err(storage)?,
                &right.tree().map_err(storage)?,
                None,
            )
            .map_err(storage)?;
        if merged.has_conflicts()
            || merged.write_tree_to(&repo).map_err(storage)? != commit.tree_id()
        {
            return Err(Reason::IdentityMismatch);
        }
        Ok(())
    }
}
