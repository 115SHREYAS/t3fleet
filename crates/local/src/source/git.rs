//! Transfer just the selected commit and tree. Never clone the working copy,
//! history, remotes, hooks, local configuration or untracked files.
use super::*;
use git2::{Buf, Index, Oid, Repository, RepositoryState, Signature, Time};
use std::io::Write;

fn invalid<T>(_: T) -> Reason {
    Reason::InvalidInput
}

pub(super) fn oid(pin: &str) -> Result<Oid, Reason> {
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

pub(super) fn open(path: &Path) -> Result<Repository, Reason> {
    let git = path.join(".git");
    if path.canonicalize().map_err(storage)? != path
        || git.canonicalize().map_err(storage)? != git
        || !git.is_dir()
    {
        return Err(Reason::IdentityMismatch);
    }
    let repo = Repository::open(path).map_err(invalid)?;
    if repo.workdir() != Some(path) || repo.path() != git {
        return Err(Reason::IdentityMismatch);
    }
    Ok(repo)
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
    let mut index = repo.index().map_err(storage)?;
    for (name, contents) in files {
        validate(name)?;
        let path = Path::new(name);
        let dest = repo.workdir().unwrap().join(path);
        fs::create_dir_all(dest.parent().unwrap()).map_err(storage)?;
        fs::File::create_new(dest)
            .and_then(|mut f| f.write_all(contents))
            .map_err(storage)?;
        index.add_path(path).map_err(invalid)?;
        // Do not let attributes or platform line endings change signed bytes.
        if index.get_path(path, 0).ok_or(Reason::InvalidInput)?.id
            != Oid::hash_object(git2::ObjectType::Blob, contents).map_err(storage)?
        {
            return Err(Reason::IdentityMismatch);
        }
    }
    index.write().map_err(storage)?;
    let tree = repo
        .find_tree(index.write_tree().map_err(storage)?)
        .map_err(storage)?;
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
    clean(repo, id, job)
}

pub(super) fn clean(repo: &Repository, id: Oid, job: Uuid) -> Result<(), Reason> {
    if repo.head().map_err(invalid)?.target() != Some(id)
        || fs::read_to_string(repo.path().join("fleet-job")).map_err(storage)? != job.to_string()
    {
        return Err(Reason::IdentityMismatch);
    }
    let mut options = git2::StatusOptions::new();
    options
        .include_untracked(true)
        .include_ignored(true)
        .recurse_untracked_dirs(true);
    if repo.state() != RepositoryState::Clean
        || !repo
            .statuses(Some(&mut options))
            .map_err(storage)?
            .is_empty()
    {
        return Err(Reason::InUse);
    }
    // Status can trust cached stat bits, filters and assume-unchanged flags.
    // Verify the exact bytes independently, including on acknowledgement replay.
    for entry in files(repo, id)?.iter() {
        let path = repo
            .workdir()
            .unwrap()
            .join(std::str::from_utf8(&entry.path).map_err(invalid)?);
        if path.canonicalize().map_err(storage)? != path
            || !path.is_file()
            || Oid::hash_file(git2::ObjectType::Blob, &path).map_err(storage)? != entry.id
        {
            return Err(Reason::IdentityMismatch);
        }
    }
    Ok(())
}
