//! Transfer just the selected commit and tree. Never clone the working copy,
//! history, remotes, hooks, local configuration or untracked files.
use super::*;
use git2::{Buf, Index, Oid, Repository, RepositoryState, Signature, Time};
use std::io::Write;

fn invalid<T>(_: T) -> Reason {
    Reason::InvalidInput
}

pub(crate) fn oid(pin: &str) -> Result<Oid, Reason> {
    let id = Oid::from_str(pin).map_err(invalid)?;
    if id.to_string() != pin {
        return Err(Reason::InvalidInput);
    }
    Ok(id)
}

fn validate(path: &str) -> Result<(), Reason> {
    for name in path.split('/') {
        let lower = name.to_ascii_lowercase();
        if name.is_empty()
            || name.ends_with(['.', ' '])
            || name
                .chars()
                .any(|c| c.is_control() || r#"\:*?"<>|"#.contains(c))
            || matches!(
                lower.as_str(),
                ".git"
                    | "git~1"
                    | ".ssh"
                    | ".aws"
                    | ".gnupg"
                    | ".netrc"
                    | ".npmrc"
                    | ".git-credentials"
                    | "id_rsa"
                    | "id_ed25519"
                    | ".env"
            )
            || lower.starts_with(".env.") && lower != ".env.example"
            || [".pem", ".key", ".pfx", ".p12"]
                .iter()
                .any(|ext| lower.ends_with(ext))
        {
            return Err(Reason::InvalidInput);
        }
    }
    Ok(())
}

pub(super) fn origin(path: &Path) -> Result<Repository, Reason> {
    let git = path.join(".git");
    if path.canonicalize().map_err(storage)? != path || git.canonicalize().map_err(storage)? != git
    {
        return Err(Reason::IdentityMismatch);
    }
    let repo = Repository::open(path).map_err(invalid)?;
    // libgit2 returns Windows paths without the extended-length prefix.
    let workdir = repo.workdir().ok_or(Reason::IdentityMismatch)?;
    if workdir.canonicalize().map_err(storage)? != path
        || (!repo.is_worktree() && repo.path().canonicalize().map_err(storage)? != git)
    {
        return Err(Reason::IdentityMismatch);
    }
    Ok(repo)
}

/// Fleet creates standalone repositories. Never follow a replacement gitfile.
pub(super) fn open(path: &Path) -> Result<Repository, Reason> {
    if !path.join(".git").is_dir() {
        return Err(Reason::IdentityMismatch);
    }
    origin(path)
}

pub(super) fn files(repo: &Repository, revision: Oid) -> Result<Index, Reason> {
    let tree = repo
        .find_commit(revision)
        .and_then(|c| c.tree())
        .map_err(invalid)?;
    let mut index = Index::new().map_err(storage)?;
    index.read_tree(&tree).map_err(invalid)?;
    for item in index.iter() {
        // Reject links, submodules, non-portable paths and credential files
        // before any working tree writes or export.
        validate(std::str::from_utf8(&item.path).map_err(invalid)?)?;
        if !matches!(item.mode, 0o100644 | 0o100755) {
            return Err(Reason::InvalidInput);
        }
    }
    Ok(index)
}

pub(super) fn pack(repo: &Repository, revisions: &[Oid]) -> Result<Buf, Reason> {
    let mut builder = repo.packbuilder().map_err(storage)?;
    for &revision in revisions {
        files(repo, revision)?;
        builder.insert_commit(revision).map_err(invalid)?;
    }
    let mut buf = Buf::new();
    builder.write_buf(&mut buf).map_err(storage)?;
    Ok(buf)
}

pub(super) fn unpack(repo: &Repository, bytes: &[u8]) -> Result<(), Reason> {
    let odb = repo.odb().map_err(storage)?;
    let mut writer = odb.packwriter().map_err(storage)?;
    writer.write_all(bytes).map_err(storage)?;
    writer.commit().map_err(storage)?;
    Ok(())
}

pub(super) fn snapshot(repo: &Repository, files: &Snapshot) -> Result<Oid, Reason> {
    // Build from raw blobs so attributes cannot transform digest-pinned bytes.
    let mut update = git2::build::TreeUpdateBuilder::new();
    for (name, contents) in files {
        validate(name)?;
        let blob = repo.blob(contents).map_err(storage)?;
        update.upsert(name.as_str(), blob, git2::FileMode::Blob);
    }
    let empty = repo
        .treebuilder(None)
        .and_then(|b| b.write())
        .map_err(storage)?;
    let tree = update
        .create_updated(repo, &repo.find_tree(empty).map_err(storage)?)
        .map_err(invalid)?;
    let tree = repo.find_tree(tree).map_err(storage)?;
    let who = Signature::new("Fleet", "fleet@localhost", &Time::new(0, 0)).map_err(storage)?;
    repo.commit(None, &who, &who, "Explicit snapshot", &tree, &[])
        .map_err(storage)
}

pub(super) fn checkout(repo: &Repository, id: Oid, job: Uuid) -> Result<(), Reason> {
    files(repo, id)?;
    fs::write(repo.path().join("fleet-job"), job.to_string()).map_err(storage)?;
    fs::write(repo.path().join("shallow"), format!("{id}\n")).map_err(storage)?;
    repo.set_head_detached(id).map_err(storage)?;
    repo.checkout_head(Some(
        git2::build::CheckoutBuilder::new()
            .force()
            .disable_filters(true),
    ))
    .map_err(storage)?;
    clean(repo, id, job, true)
}

pub(super) fn clean(
    repo: &Repository,
    id: Oid,
    job: Uuid,
    include_ignored: bool,
) -> Result<(), Reason> {
    if repo.head().map_err(invalid)?.target() != Some(id)
        || fs::read_to_string(repo.path().join("fleet-job")).map_err(storage)? != job.to_string()
    {
        return Err(Reason::IdentityMismatch);
    }
    let mut options = git2::StatusOptions::new();
    options
        .include_untracked(true)
        .include_ignored(include_ignored)
        .recurse_untracked_dirs(true);
    // Clean filters can report a content-only modification even when the
    // raw bytes match the pinned blob. Defer only that check to the hashes below.
    let statuses = repo.statuses(Some(&mut options)).map_err(storage)?;
    if repo.state() != RepositoryState::Clean
        || statuses.iter().any(|entry| {
            entry.status() != git2::Status::WT_MODIFIED
                || entry
                    .index_to_workdir()
                    .is_none_or(|d| d.old_file().mode() != d.new_file().mode())
        })
    {
        return Err(Reason::InUse);
    }
    let workdir = repo
        .workdir()
        .ok_or(Reason::IdentityMismatch)?
        .canonicalize()
        .map_err(storage)?;
    for entry in files(repo, id)?.iter() {
        let path = workdir.join(std::str::from_utf8(&entry.path).map_err(invalid)?);
        if path.canonicalize().map_err(storage)? != path
            || !path.is_file()
            || Oid::hash_file(git2::ObjectType::Blob, &path).map_err(storage)? != entry.id
        {
            return Err(Reason::IdentityMismatch);
        }
    }
    Ok(())
}
