use super::*;

pub(super) fn read(input: &mut File, blobs: &mut Blobs) -> Result<Manifest> {
    let mut header = [0; 4];
    input.read_exact(&mut header)?;
    let len = u32::from_be_bytes(header) as usize;
    ensure!(len <= META, "Invalid baseline");
    let mut json = vec![0; len];
    input.read_exact(&mut json)?;
    let manifest: Manifest = serde_json::from_slice(&json)?;
    let mut total = 0;
    for entry in manifest.values() {
        ensure!(entry.len <= FILE, "Oversized baseline entry");
        total += entry.len;
        ensure!(total <= TOTAL, "Oversized baseline");
        let mut data = vec![0; entry.len];
        input.read_exact(&mut data)?;
        ensure!(digest(&data) == entry.hash, "Damaged baseline");
        blobs
            .entry(entry.hash.clone())
            .or_insert_with(|| data.into());
    }
    Ok(manifest)
}

pub(super) fn write(
    file: &mut impl Write,
    target: &Manifest,
    blobs: &Blobs,
) -> Result<()> {
    let meta = serde_json::to_vec(target)?;
    ensure!(meta.len() <= META, "Oversized baseline");
    file.write_all(&(meta.len() as u32).to_be_bytes())?;
    file.write_all(&meta)?;
    for entry in target.values() {
        file.write_all(&blobs[&entry.hash])?;
    }
    Ok(())
}
