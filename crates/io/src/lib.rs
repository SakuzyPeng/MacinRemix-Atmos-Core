//! Checked PCM and transaction boundaries shared by the command processes.
pub mod parallel;
pub mod profile;
use anyhow::{Context, Result, bail, ensure};
pub use macin_bwf as bwf;
use serde::{
    Serialize,
    de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor},
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
};
pub use tempfile::{TempDir, tempdir_in};
/// ADM, renderer and mastering sample rate. Project audio carries its own rate.
pub const RATE: u32 = 48000;
pub fn project_rate(rate: u32) -> bool {
    matches!(rate, 44100 | RATE)
}

pub fn stereo_layout(channels: usize, mask: Option<u32>) -> Result<()> {
    ensure!(
        channels == 2 && matches!(mask, None | Some(0 | 3)),
        "expected stereo L/R"
    );
    Ok(())
}

/// Round absolute sample boundaries, never durations accumulated across blocks.
pub fn frames_at(frame: usize, from: u32, to: u32) -> usize {
    ((frame as u128 * to as u128 + (from / 2) as u128) / from as u128)
        .try_into()
        .unwrap_or(usize::MAX)
}

/// Endpoints of adjacent millisecond windows, including a final partial window.
pub fn ms_ends(n: usize, rate: u32) -> Vec<usize> {
    assert!(project_rate(rate));
    let mut ends = Vec::new();
    for i in 1.. {
        let end = frames_at(i, 1000, rate);
        if end >= n {
            if n > 0 {
                ends.push(n);
            }
            break;
        }
        ends.push(end);
    }
    ends
}

pub fn ms_frames(ms: f64, rate: u32) -> usize {
    (ms * (rate as f64 / 1000.)).round() as usize
}

pub static INTERRUPT: AtomicBool = AtomicBool::new(false);
pub fn check() -> Result<()> {
    ensure!(!INTERRUPT.load(Ordering::Relaxed), "interrupted");
    Ok(())
}
pub fn parent(p: &Path) -> &Path {
    p.parent()
        .filter(|v| !v.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}
pub fn inside(root: &Path, name: &str) -> Result<PathBuf> {
    let p = root
        .join(name)
        .canonicalize()
        .with_context(|| format!("missing input {name}"))?;
    ensure!(
        !Path::new(name).is_absolute() && p.starts_with(root.canonicalize()?) && p.is_file(),
        "reference outside input root: {name}"
    );
    Ok(p)
}
pub fn rel(from: &Path, to: &Path) -> Result<PathBuf> {
    let a = from.canonicalize()?;
    let b = to.canonicalize()?;
    let mut base = a.as_path();
    let mut path = PathBuf::new();
    while !b.starts_with(base) {
        base = base.parent().context("unrelated path roots")?;
        path.push("..");
    }
    Ok(path.join(b.strip_prefix(base)?))
}
pub fn sha(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}
pub fn digest(f: impl Read) -> Result<String> {
    copy_digest(f, io::sink())
}
/// The digest covers precisely the bytes passed to the writer.
pub fn copy_digest(mut f: impl Read, mut dest: impl Write) -> Result<String> {
    let mut hash = Sha256::new();
    let mut buf = vec![0; 262144];
    loop {
        check()?;
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        dest.write_all(&buf[..n])?;
        hash.update(&buf[..n])
    }
    Ok(format!("{:x}", hash.finalize()))
}
pub fn hash(p: impl AsRef<Path>) -> Result<String> {
    let _prof = profile::span("io:file_hash");
    let p = p.as_ref();
    digest(File::open(p).with_context(|| p.display().to_string())?)
}

/// Hash the complete physical file and the exact PCM payload in a single
/// forward pass. RIFF padding and trailing chunks belong only to the former.
pub fn wave_hashes(mut file: File, data: &bwf::Chunk) -> Result<(String, String)> {
    use std::io::Seek;
    let _prof = profile::span("io:wave_hashes");
    file.rewind()?;
    let end = data
        .offset
        .checked_add(data.size)
        .context("invalid data range")?;
    let mut whole = Sha256::new();
    let mut pcm = Sha256::new();
    let mut buf = vec![0; 256 * 1024];
    let mut pos = 0u64;
    loop {
        check()?;
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        whole.update(&buf[..n]);
        let lo = data.offset.saturating_sub(pos).min(n as u64) as usize;
        let hi = end.saturating_sub(pos).min(n as u64) as usize;
        pcm.update(&buf[lo..hi]);
        pos += n as u64;
    }
    ensure!(pos >= end, "truncated PCM data");
    Ok((
        format!("{:x}", whole.finalize()),
        format!("{:x}", pcm.finalize()),
    ))
}

pub fn verify(p: &Path, id: &str) -> Result<()> {
    ensure!(hash(p)? == id, "SHA-256 mismatch: {}", p.display());
    Ok(())
}

// Reject duplicate keys before deserializing tagged/flattened structures.
struct Strict(Value);
impl<'de> Deserialize<'de> for Strict {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Strict;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("JSON with unique keys")
            }
            fn visit_unit<E>(self) -> Result<Strict, E> {
                Ok(Strict(Value::Null))
            }
            fn visit_bool<E>(self, v: bool) -> Result<Strict, E> {
                Ok(Strict(v.into()))
            }
            fn visit_str<E>(self, v: &str) -> Result<Strict, E> {
                Ok(Strict(v.into()))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Strict, E> {
                Ok(Strict(v.into()))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Strict, E> {
                Ok(Strict(v.into()))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Strict, E> {
                if !v.is_finite() {
                    return Err(E::custom("nonfinite float"));
                }
                Ok(Strict((if v == 0.0 { 0.0 } else { v }).into()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Strict, A::Error> {
                let mut vs = vec![];
                while let Some(Strict(v)) = a.next_element()? {
                    vs.push(v)
                }
                Ok(Strict(Value::Array(vs)))
            }
            fn visit_map<M: MapAccess<'de>>(self, mut a: M) -> Result<Strict, M::Error> {
                let mut vs = serde_json::Map::new();
                while let Some(key) = a.next_key::<String>()? {
                    if vs.contains_key(&key) {
                        return Err(de::Error::custom(format!("duplicate key /{key}")));
                    }
                    vs.insert(key, a.next_value::<Strict>()?.0);
                }
                Ok(Strict(Value::Object(vs)))
            }
        }
        de.deserialize_any(V)
    }
}
pub fn json(p: &Path) -> Result<Value> {
    let b = fs::read(p).with_context(|| p.display().to_string())?;
    Ok(serde_json::from_slice::<Strict>(&b)
        .with_context(|| p.display().to_string())?
        .0)
}
pub fn load<T: de::DeserializeOwned>(p: &Path) -> Result<T> {
    serde_json::from_value(json(p)?).with_context(|| p.display().to_string())
}
pub fn save(p: &Path, v: &impl Serialize) -> Result<()> {
    let mut f = File::create_new(p)?;
    serde_json::to_writer_pretty(&mut f, v)?;
    f.write_all(b"\n")?;
    Ok(())
}
pub fn identity(v: &impl Serialize) -> Result<String> {
    Ok(sha(&serde_json::to_vec(&serde_json::to_value(v)?)?))
}
pub fn fresh(p: &Path) -> Result<()> {
    ensure!(
        p.file_name().is_some() && parent(p).is_dir(),
        "missing output parent for {}",
        p.display()
    );
    ensure!(
        matches!(fs::symlink_metadata(p),Err(e) if e.kind()==io::ErrorKind::NotFound),
        "refusing to overwrite {}",
        p.display()
    );
    Ok(())
}

#[derive(Default)]
pub struct Outputs(Vec<(TempDir, PathBuf, PathBuf)>);
impl Outputs {
    pub fn stage(&mut self, dest: &Path) -> Result<PathBuf> {
        fresh(dest)?;
        ensure!(
            !self.0.iter().any(|x| x.2 == dest),
            "duplicate output {}",
            dest.display()
        );
        let dir = tempfile::Builder::new()
            .prefix(".mremix-")
            .tempdir_in(parent(dest))?;
        let src = dir.path().join(dest.file_name().unwrap());
        self.0.push((dir, src.clone(), dest.to_owned()));
        Ok(src)
    }
    pub fn commit(self) -> Result<()> {
        for (i, (_, from, to)) in self.0.iter().enumerate() {
            if let Err(e) = check().and_then(|_| Ok(renamore::rename_exclusive(from, to)?)) {
                for (_, f, t) in self.0[..i].iter().rev() {
                    let _ = renamore::rename_exclusive(t, f);
                }
                return Err(e);
            }
        }
        Ok(())
    }
}
pub fn tool(name: &str) -> PathBuf {
    if let Some(v) = std::env::var_os(format!("MREMIX_{}", name.replace('-', "_").to_uppercase())) {
        return v.into();
    }
    let mut dirs = vec![];
    if let Ok(p) = std::env::current_exe() {
        dirs.push(parent(&p).to_owned())
    }
    if let Some(p) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&p))
    }
    dirs.into_iter()
        .map(|p| p.join(name))
        .find(|p| p.is_file())
        .unwrap_or_else(|| name.into())
}
pub fn python() -> PathBuf {
    std::env::var_os("MREMIX_PYTHON").map_or_else(|| tool("python3"), PathBuf::from)
}
pub fn scripts() -> PathBuf {
    std::env::var_os("MREMIX_TOOLS")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools"))
}
// Long renders can be interrupted by a signal delivered only to mremix.
// Drain both pipes while waiting so a verbose subprocess cannot deadlock.
fn render_output(c: &mut Command) -> io::Result<std::process::Output> {
    use std::{
        process::{Output, Stdio},
        thread,
        time::Duration,
    };
    fn drain(mut stream: impl Read) -> io::Result<Vec<u8>> {
        let mut data = Vec::new();
        stream.read_to_end(&mut data)?;
        Ok(data)
    }
    let mut child = c
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    thread::scope(|scope| {
        let out = scope.spawn(move || drain(stdout));
        let err = scope.spawn(move || drain(stderr));
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if !INTERRUPT.load(Ordering::Relaxed) => {
                    thread::sleep(Duration::from_millis(10))
                }
                result => {
                    let _ = child.kill();
                    let status = child.wait()?;
                    result?;
                    break status;
                }
            }
        };
        Ok(Output {
            status,
            stdout: out.join().unwrap()?,
            stderr: err.join().unwrap()?,
        })
    })
}
pub fn exec(c: &mut Command) -> Result<Vec<u8>> {
    check()?;
    let binary = c.get_program().to_string_lossy().to_string();
    let _prof = profile::enabled().then(|| {
        let base = Path::new(&binary)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&binary);
        let args: Vec<_> = c.get_args().map(|a| a.to_string_lossy()).collect();
        let label = if base == "mradm" {
            if let Some(pos) = args.iter().position(|a| a == "--renderer")
                && let Some(rend) = args.get(pos + 1)
            {
                if args.iter().any(|a| a == "--apac-bitrate") {
                    format!("exec:mradm:{rend}:apac")
                } else {
                    format!("exec:mradm:{rend}")
                }
            } else if let Some(sub) = args.first() {
                format!("exec:mradm:{sub}")
            } else {
                "exec:mradm".to_owned()
            }
        } else if matches!(base, "mfadm" | "mdrmeter" | "mapac" | "macinac4")
            && let Some(sub) = args.first()
        {
            format!("exec:{base}:{sub}")
        } else {
            format!("exec:{base}")
        };
        profile::span(label)
    });
    let r = if c.get_args().next().is_some_and(|arg| arg == "render") {
        render_output(c)
    } else {
        c.output()
    }
    .with_context(|| format!("starting {binary}"))?;
    check()?;
    if !r.status.success() {
        let err = String::from_utf8_lossy(if r.stderr.is_empty() {
            &r.stdout
        } else {
            &r.stderr
        });
        bail!(
            "{} {}: {}",
            binary,
            r.status,
            err.lines()
                .rev()
                .take(5)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("\n")
        )
    }
    Ok(r.stdout)
}
pub fn workdir(s: Option<&str>) -> Result<PathBuf> {
    let root = s
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("MREMIX_WORK_DIR").map(PathBuf::from))
        .filter(|p| !p.as_os_str().is_empty())
        .context("work directory not set, use --work-dir or MREMIX_WORK_DIR")?;
    checked_directory(&root)
        .with_context(|| format!("work directory unavailable: {}", root.display()))
}

/// Resolve an existing work or model directory without accepting a stale mount point.
pub fn checked_directory(root: &Path) -> Result<PathBuf> {
    let root = root.canonicalize()?;
    ensure!(root.is_dir(), "not a directory: {}", root.display());
    #[cfg(unix)]
    mounted(&root, Path::new("/Volumes"))?;
    Ok(root)
}

#[cfg(unix)]
fn mounted(path: &Path, volumes: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let mounts = match fs::metadata(volumes) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    // APFS can expose the same directory through multiple absolute paths.
    for (volume, parent) in path.ancestors().zip(path.ancestors().skip(1)) {
        let meta = fs::metadata(parent)?;
        if (meta.dev(), meta.ino()) == (mounts.dev(), mounts.ino()) {
            ensure!(
                fs::metadata(volume)?.dev() != mounts.dev(),
                "volume not mounted: {}",
                volume.display()
            );
            break;
        }
    }
    Ok(())
}
#[derive(Clone, Debug)]
pub struct Audio {
    pub rate: u32,
    pub mask: Option<u32>,
    pub data: Vec<Vec<f32>>,
}
impl Audio {
    pub fn new(data: Vec<Vec<f32>>) -> Self {
        Self::at_rate(data, RATE)
    }
    pub fn at_rate(data: Vec<Vec<f32>>, rate: u32) -> Self {
        Self {
            rate,
            mask: None,
            data,
        }
    }
    pub fn frames(&self) -> usize {
        self.data.first().map_or(0, Vec::len)
    }
    pub fn channels(&self) -> usize {
        self.data.len()
    }
    pub fn valid(&self) -> Result<()> {
        ensure!(
            self.rate > 0
                && self.frames() > 0
                && self.channels() <= 128
                && self
                    .data
                    .iter()
                    .all(|x| x.len() == self.frames() && x.iter().all(|v| v.is_finite())),
            "empty, nonfinite or unaligned PCM"
        );
        Ok(())
    }
    pub fn project_stereo(&self) -> Result<()> {
        self.stereo()?;
        ensure!(
            project_rate(self.rate),
            "expected 44100 or 48000 Hz, use resample explicitly"
        );
        Ok(())
    }
    pub fn stereo(&self) -> Result<()> {
        self.valid()?;
        stereo_layout(self.channels(), self.mask)
    }
    pub fn section(&self, a: usize, b: usize) -> Result<Self> {
        ensure!(a < b && b <= self.frames(), "invalid interval [{a},{b})");
        Ok(Self {
            rate: self.rate,
            mask: self.mask,
            data: self.data.iter().map(|s| s[a..b].to_vec()).collect(),
        })
    }
    pub fn read(p: &Path) -> Result<Self> {
        let _prof = profile::span("io:audio_read");
        let mut r = bwf::Reader::new(File::open(p).with_context(|| p.display().to_string())?)?;
        let f = r.info().format;
        let c = f.channels as usize;
        ensure!(
            (1..=128).contains(&c) && r.info().frames > 0,
            "invalid PCM shape"
        );
        let mut d = vec![Vec::new(); c];
        for x in &mut d {
            x.try_reserve_exact(r.info().frames.try_into()?)?;
        }
        let mut b = vec![0.; 8192 * c];
        loop {
            check()?;
            let n = r.read_frames(&mut b)? as usize;
            if n == 0 {
                break;
            }
            for (i, x) in d.iter_mut().enumerate() {
                x.extend(b[i..n * c].iter().step_by(c).copied())
            }
        }
        let a = Self {
            rate: f.sample_rate,
            mask: f.channel_mask,
            data: d,
        };
        a.valid()?;
        Ok(a)
    }
    pub fn write(&self, p: &Path) -> Result<()> {
        self.valid()?;
        self.write_wave(p, bwf::SampleFormat::Float32, 1.)
    }
    /// Standalone postprocess accepts only classic RIFF integer stereo.
    pub fn write_pcm32(&self, p: &Path, gain: f32) -> Result<()> {
        self.stereo()?;
        ensure!(
            gain > 0.
                && gain.is_finite()
                && self.data.iter().flatten().all(|x| (x * gain).abs() < 1.),
            "unsafe PCM32 bridge gain"
        );
        self.write_wave(p, bwf::SampleFormat::Pcm32, gain)
    }
    fn write_wave(&self, p: &Path, sample_format: bwf::SampleFormat, gain: f32) -> Result<()> {
        let _prof = profile::span("io:audio_write");
        let pcm = sample_format == bwf::SampleFormat::Pcm32;
        let fmt = bwf::Format {
            channels: self.channels() as u16,
            sample_rate: self.rate,
            sample_format,
            channel_mask: if pcm { None } else { self.mask },
        };
        let mut w = bwf::Writer::new(
            io::BufWriter::new(File::create_new(p)?),
            fmt,
            bwf::WriterOptions {
                container: pcm.then_some(bwf::Container::Riff),
                ..Default::default()
            },
        )?;
        let mut b = Vec::with_capacity(8192 * self.channels());
        for i in (0..self.frames()).step_by(8192) {
            check()?;
            b.clear();
            for k in i..(i + 8192).min(self.frames()) {
                for x in &self.data {
                    b.push(if pcm { x[k] * gain } else { x[k] })
                }
            }
            w.write_frames_nearest(&b)?;
        }
        w.finish()?.flush()?;
        Ok(())
    }
}
pub fn worker(work: &Path, q: Value) -> Result<Value> {
    let tmp = tempdir_in(work)?;
    let result = exec(
        Command::new(python())
            .arg("-B")
            .arg(scripts().join("mremix-triage/backend.py"))
            .arg(q.to_string())
            .env("TMPDIR", tmp.path())
            .env("NUMBA_CACHE_DIR", tmp.path().join("numba"))
            .env("MPLCONFIGDIR", tmp.path().join("mpl"))
            // A parent shell must not opt the worker into Torch CPU fallback.
            .env("PYTORCH_ENABLE_MPS_FALLBACK", "0")
            .env("PYMSS_RNN_FALLBACK", "0")
            .env("HF_HUB_OFFLINE", "1")
            .env("PYMSS_CATALOG_OFFLINE", "1"),
    )?;
    Ok(serde_json::from_slice::<Strict>(&result)
        .context("invalid inference worker output")?
        .0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[test]
    fn stale_volume_via_another_path() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let volumes = dir.path().join("Volumes");
        let alias = dir.path().join("alias");
        let work = volumes.join("offline/work");
        fs::create_dir_all(&work)?;
        std::os::unix::fs::symlink(&volumes, &alias)?;
        for path in [work.as_path(), work.parent().unwrap()] {
            let err = mounted(path, &alias).unwrap_err();
            assert!(err.to_string().contains("volume not mounted"));
        }
        mounted(dir.path(), &alias)?;
        Ok(())
    }

    #[test]
    fn safety() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let p = dir.path().join("a");
        let mut o = Outputs::default();
        let stage = o.stage(&p)?;
        fs::write(&stage, r#"{"a":[{"b":1,"b":2}]}"#)?;
        assert!(json(&stage).is_err());
        fs::write(&p, "orig")?;
        assert!(o.commit().is_err());
        assert_eq!(fs::read_to_string(p)?, "orig");
        Ok(())
    }
    #[test]
    fn wave_hashes_include_only_the_data_region_in_pcm() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("odd.wav");
        let mut audio = Audio::new(vec![vec![0.25; 100001]]);
        audio.mask = Some(4);
        audio.write(&path)?;
        let r = bwf::Reader::new(File::open(&path)?)?;
        let mut chunk = *r.chunks().iter().find(|c| &c.id == b"data").unwrap();
        let mut bytes = fs::read(&path)?;
        bytes.extend_from_slice(b"trailing");
        fs::write(&path, &bytes)?;
        let (full, pcm) = wave_hashes(r.into_inner(), &chunk)?;
        let offset = chunk.offset as usize;
        assert_eq!(full, sha(&bytes));
        assert_eq!(pcm, sha(&bytes[offset..offset + chunk.size as usize]));
        chunk.size += 99;
        assert!(wave_hashes(File::open(path)?, &chunk).is_err());
        Ok(())
    }
    #[test]
    fn float_headroom() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let p = dir.path().join("é.wav");
        let x = Audio::new(vec![vec![0., 1.2, -0.5]; 2]);
        x.write(&p)?;
        assert_eq!(Audio::read(&p)?.data, x.data);
        Ok(())
    }
}

#[test]
fn stereo_pcm32_bridge() -> Result<()> {
    let d = tempdir_in(std::env::temp_dir())?;
    let wav = d.path().join("integer.wav");
    let mut a = Audio::new(vec![vec![-1., 0., 1.], vec![0., 0.125, 1.25]]);
    a.mask = Some(3);
    assert!(a.write_pcm32(&wav, 1.).is_err());
    assert!(!wav.exists());
    a.write_pcm32(&wav, 0.5)?;
    let info = bwf::Reader::new(File::open(&wav)?)?.info();
    assert_eq!(info.container, bwf::Container::Riff);
    assert_eq!(info.format.sample_format, bwf::SampleFormat::Pcm32);
    assert_eq!(info.format.channel_mask, None);
    assert_eq!(
        Audio::read(&wav)?.data,
        [[-0.5, 0., 0.5], [0., 0.0625, 0.625]]
    );
    Ok(())
}

#[test]
fn millisecond_windows_have_no_drift() {
    let ends = ms_ends(44101, 44100);
    assert_eq!(ends.len(), 1001);
    assert_eq!(&ends[999..], &[44100, 44101]);
    assert!(
        ends[..1000]
            .windows(2)
            .all(|w| matches!(w[1] - w[0], 44 | 45))
    );
    assert_eq!(ms_ends(97, 48000), vec![48, 96, 97]);
}
