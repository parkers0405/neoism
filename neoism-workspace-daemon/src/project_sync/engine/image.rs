//! No Git writes through filesystem paths. The only writable backend is memory;
//! the local object store is a read-only alternate, never a peer-provided path.
use super::*;
use flate2::{write::ZlibEncoder, Compression};
use sha1::Sha1;

pub(super) fn quarantine(repo: &Repository) -> Result<Repository> {
    let odb = git2::Odb::new()?;
    odb.add_new_mempack_backend(1000)?;
    let objects = repo.path().join("objects");
    odb.add_disk_alternate(objects.to_str().context("Invalid object store")?)?;
    Ok(Repository::from_odb(odb)?)
}

// Only collect the verified commits, changed blobs and their ancestor trees.
// In particular, never enumerate/export the alternate's unrelated history.
pub(super) fn objects(
    stage: &Repository,
    edits: &[Commit],
    mut tip: Oid,
    base: Oid,
) -> Result<BTreeMap<Oid, Vec<u8>>> {
    let mut ids = BTreeSet::new();
    for change in edits.iter().rev() {
        let commit = stage.find_commit(tip)?;
        let tree = commit.tree()?;
        ids.extend([tip, tree.id()]);
        for path in change.edits.keys() {
            for part in Path::new(path)
                .ancestors()
                .filter(|p| !p.as_os_str().is_empty())
            {
                match tree.get_path(part) {
                    Ok(entry) => {
                        ids.insert(entry.id());
                    }
                    Err(e) if e.code() == git2::ErrorCode::NotFound => (),
                    Err(e) => return Err(e.into()),
                }
            }
            ensure!(ids.len() <= 4096, "Too many loose objects");
        }
        tip = commit.parent_id(0)?;
    }
    ensure!(tip == base, "Unexpected parent");
    let odb = stage.odb()?;
    let mut output = BTreeMap::new();
    let mut total = 0;
    for id in ids {
        let object = odb.read(id)?;
        total += object.len();
        ensure!(
            total <= TOTAL
                && object.len() <= FILE
                && Oid::hash_object(object.kind(), object.data())? == id,
            "Invalid Git object"
        );
        let mut z = ZlibEncoder::new(Vec::new(), Compression::fast());
        write!(z, "{} {}\0", object.kind().str(), object.len())?;
        z.write_all(object.data())?;
        output.insert(id, z.finish()?);
    }
    Ok(output)
}

// A v2 index with invalidated stat cache. No peer-supplied paths, extension
// blocks or flags are copied into the binary representation unchecked.
pub(in super::super) fn index(repo: &Repository, target: Oid) -> Result<Vec<u8>> {
    let mut index = Index::new()?;
    index.read_tree(&repo.find_commit(target)?.tree()?)?;
    ensure!(index.len() <= COUNT, "Large Git index");
    let mut paths = Vec::new();
    let mut data = b"DIRC\0\0\0\x02".to_vec();
    data.extend((index.len() as u32).to_be_bytes());
    for e in index.iter() {
        ensure!(
            matches!(e.mode, 0o100644 | 0o100755) && e.path.len() < 240,
            "Unsupported Git index entry"
        );
        let path = String::from_utf8(e.path)?;
        let start = data.len();
        data.extend([0; 24]);
        data.extend(e.mode.to_be_bytes());
        data.extend([0; 12]);
        data.extend(e.id.as_bytes());
        data.extend((path.len() as u16).to_be_bytes());
        data.extend(path.as_bytes());
        data.resize(start + (data.len() - start + 1).next_multiple_of(8), 0);
        paths.push(path);
    }
    // Existing ignored metadata (.gitignore, etc.) may be in the base tree.
    // Validate its Windows spelling too, without treating it as a transfer.
    names::index_paths(&paths)?;
    let checksum = Sha1::digest(&data);
    data.extend(checksum);
    Ok(data)
}
