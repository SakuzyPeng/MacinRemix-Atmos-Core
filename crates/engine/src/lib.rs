use anyhow::{Result, ensure};
use mr_dsp::decompose::{self, Split};
use mr_io as io;
use mr_spec::frozen::Manifest;
use std::{fs, path::Path};

pub fn separate(manifest: &Path, m: &Manifest, keys: &[String], method: &str) -> Result<Split> {
    m.disjoint(keys)?;
    let source = m.read(manifest, None)?;
    let inputs = keys
        .iter()
        .map(|k| m.read(manifest, Some(k)))
        .collect::<Result<Vec<_>>>()?;
    decompose::split(&source, &inputs, method)
}
pub fn save_split(dir: &Path, keys: &[String], s: &Split) -> Result<()> {
    ensure!(keys.len() == s.stems.len(), "stem count mismatch");
    fs::create_dir(dir)?;
    for (k, x) in keys.iter().zip(&s.stems) {
        x.write(&dir.join(format!("{k}.wav")))?
    }
    s.residual.write(&dir.join("residual.wav"))
}
pub fn audio_hash(x: &[Vec<f32>]) -> Result<String> {
    use std::io::Read;
    struct Planar<'a>(std::iter::Flatten<std::slice::Iter<'a, Vec<f32>>>);
    impl Read for Planar<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let mut len = 0;
            for (b, v) in buf.as_chunks_mut::<4>().0.iter_mut().zip(self.0.by_ref()) {
                b.copy_from_slice(&v.to_le_bytes());
                len += 4
            }
            Ok(len)
        }
    }
    io::digest(Planar(x.iter().flatten()))
}
pub mod adm;
mod aux;
mod channels;
pub mod delivery;
pub mod mix;
pub mod spatial;
