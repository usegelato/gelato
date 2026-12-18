//! Archive extraction with Scoop's rules: which files get extracted, `extract_dir` picks a
//! folder inside the archive, `extract_to` a folder in the app.
//!
//! zip, 7z, tar.* and single compressed files are extracted natively, refusing entries that
//! would land outside the target. MSI uses `msiexec /a` (built into Windows), Inno Setup
//! `innounp`, and anything else 7-Zip, like Scoop.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::os::windows::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use anyhow::{Context, Result, bail, ensure};

use crate::layout::Layout;
use crate::output;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Zip,
    SevenZip,
    Tar(Compression),
    /// A single compressed file, like `tool.exe.gz`.
    Single(Compression),
    Msi,
    Inno,
    /// Formats only 7-Zip handles (rar, iso, split archives, self-extracting 7z, ...).
    External7z,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    None,
    Gzip,
    Xz,
    Lzma,
    Bzip2,
    Zstd,
}

/// Helper apps some methods need, by Scoop app name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Helper {
    SevenZip,
    Innounp,
    Dark,
}

impl Helper {
    #[must_use]
    pub fn app(self) -> &'static str {
        match self {
            Helper::SevenZip => "7zip",
            Helper::Innounp => "innounp",
            Helper::Dark => "dark",
        }
    }

    /// The helper's executable, if installed.
    #[must_use]
    pub fn path(self, layout: &Layout) -> Option<PathBuf> {
        let candidates: &[(&str, &str)] = match self {
            Helper::SevenZip => &[("7zip", "7z.exe")],
            Helper::Innounp => &[
                ("innounp-unicode", "innounp.exe"),
                ("innounp", "innounp.exe"),
            ],
            Helper::Dark => &[("dark", "dark.exe"), ("wixtoolset", "wix.exe")],
        };
        candidates
            .iter()
            .map(|(app, exe)| layout.current(app).join(exe))
            .find(|p| p.is_file())
    }
}

/// How Scoop would extract a downloaded file, if at all.
#[must_use]
pub fn method(file_name: &str, innosetup: bool) -> Option<Method> {
    let name = file_name.to_ascii_lowercase();
    let ext = |e: &str| name.ends_with(e);
    let method = if ext(".zip") || ext(".nupkg") {
        Method::Zip
    } else if ext(".msi") {
        Method::Msi
    } else if ext(".exe") && innosetup {
        Method::Inno
    } else if ext(".7z") || ext(".7z.exe") {
        Method::SevenZip
    } else if ext(".tar") {
        Method::Tar(Compression::None)
    } else if ext(".tar.gz") || ext(".tgz") {
        Method::Tar(Compression::Gzip)
    } else if ext(".tar.xz") || ext(".txz") {
        Method::Tar(Compression::Xz)
    } else if ext(".tar.lzma") {
        Method::Tar(Compression::Lzma)
    } else if ext(".tar.bz2") || ext(".tbz") || ext(".tbz2") {
        Method::Tar(Compression::Bzip2)
    } else if ext(".tar.zst") || ext(".tzst") {
        Method::Tar(Compression::Zstd)
    } else if ext(".gz") {
        Method::Single(Compression::Gzip)
    } else if ext(".xz") {
        Method::Single(Compression::Xz)
    } else if ext(".lzma") {
        Method::Single(Compression::Lzma)
    } else if ext(".bz2") {
        Method::Single(Compression::Bzip2)
    } else if ext(".zst") {
        Method::Single(Compression::Zstd)
    } else if needs_7zip(&name) {
        Method::External7z
    } else {
        return None;
    };
    Some(method)
}

/// Scoop's `Test-7zipRequirement`, for what's left after the native formats.
fn needs_7zip(name: &str) -> bool {
    static PATTERN: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"\.(001|7z|bz(ip)?2?|gz|img|iso|lzma|lzh|nupkg|rar|tar|t[abgpx]z2?|t?zst|xz)(\.[^\d.]+)?$",
        )
        .expect("valid regex")
    });
    PATTERN.is_match(name)
}

impl Method {
    #[must_use]
    pub fn helper(self) -> Option<Helper> {
        match self {
            Method::External7z => Some(Helper::SevenZip),
            Method::Inno => Some(Helper::Innounp),
            _ => None,
        }
    }
}

/// The helper app extracting the download from `url`, saved as `file_name`, may need. A
/// download renamed to `.7z` (`#/dl.7z`) can be anything 7-Zip reads (see [`sniff`]), so it
/// needs 7-Zip unless the URL's own file name is a format gelato extracts itself.
#[must_use]
pub fn helper(url: &str, file_name: &str, innosetup: bool) -> Option<Helper> {
    match method(file_name, innosetup)? {
        Method::SevenZip => {
            let path = url.split(['#', '?']).next().unwrap_or(url);
            let own_name = path.rsplit('/').next().unwrap_or(path);
            match method(own_name, innosetup) {
                Some(native) if native.helper().is_none() => None,
                _ => Some(Helper::SevenZip),
            }
        }
        other => other.helper(),
    }
}

/// The method for what `archive` actually holds. Scoop extracts every `.7z` with 7-Zip, which
/// goes by the content, and manifests rely on that: they rename zips and installers to
/// `#/dl.7z`. So a `.7z` that is a zip is unzipped, and one that is neither a 7z archive nor a
/// self-extracting one goes to 7-Zip.
fn sniff(archive: &Path, method: Method) -> Result<Method> {
    if method != Method::SevenZip {
        return Ok(method);
    }
    let mut magic = Vec::new();
    File::open(archive)?
        .take(SEVEN_ZIP_SIGNATURE.len() as u64)
        .read_to_end(&mut magic)?;
    Ok(if magic.starts_with(b"PK\x03\x04") {
        Method::Zip
    } else if magic.starts_with(&SEVEN_ZIP_SIGNATURE)
        || (magic.starts_with(b"MZ") && open_7z(archive).is_ok())
    {
        Method::SevenZip
    } else {
        Method::External7z
    })
}

/// Extracts `archive` into `dest`, taking only `extract_dir` from it, then deletes `archive`.
/// `progress` hears (entries done, entries in total) where the format says how many there are.
pub fn extract(
    layout: &Layout,
    method: Method,
    archive: &Path,
    dest: &Path,
    extract_dir: Option<&str>,
    progress: &dyn Fn(u64, u64),
) -> Result<()> {
    let method =
        sniff(archive, method).with_context(|| format!("can't read {}", archive.display()))?;
    let extract_dir = extract_dir.filter(|d| !d.is_empty());

    // Formats that filter `extract_dir` inline write straight into `dest`, skipping unwanted
    // entries and the `.gelato-extract` staging + merge dance.
    match method {
        Method::Zip => {
            unzip(archive, dest, extract_dir, progress)
                .with_context(|| format!("can't extract {}", archive.display()))?;
            std::fs::remove_file(archive)?;
            return Ok(());
        }
        Method::Tar(compression) => {
            untar(decompressor(archive, compression)?, dest, extract_dir)
                .with_context(|| format!("can't extract {}", archive.display()))?;
            std::fs::remove_file(archive)?;
            return Ok(());
        }
        Method::SevenZip => match un7z(archive, dest, extract_dir, progress) {
            Ok(()) => {
                std::fs::remove_file(archive)?;
                return Ok(());
            }
            Err(err) if Helper::SevenZip.path(layout).is_some() => {
                output::detail(format!(
                    "native 7z extraction failed ({err:#}); falling back to 7-Zip"
                ));
                return extract_via_temp(layout, Method::External7z, archive, dest, extract_dir);
            }
            Err(err) => {
                return Err(err).with_context(|| format!("can't extract {}", archive.display()));
            }
        },
        Method::Single(_) | Method::Msi | Method::External7z | Method::Inno => {}
    }

    extract_via_temp(layout, method, archive, dest, extract_dir)
}

fn extract_via_temp(
    layout: &Layout,
    method: Method,
    archive: &Path,
    dest: &Path,
    mut extract_dir: Option<&str>,
) -> Result<()> {
    let parent = archive
        .parent()
        .context("archive has no parent directory")?;
    let temp = parent.join(".gelato-extract");
    if temp.exists() {
        std::fs::remove_dir_all(&temp)?;
    }
    std::fs::create_dir_all(&temp)?;

    let root = match method {
        Method::Single(compression) => {
            let name = archive.file_stem().context("no file name")?;
            let mut out = File::create(temp.join(name))?;
            std::io::copy(&mut decompressor(archive, compression)?, &mut out)?;
            Ok(temp.clone())
        }
        Method::Msi => msi(archive, &temp),
        Method::External7z => seven_zip(layout, archive, &temp).map(|()| temp.clone()),
        // innounp applies `extract_dir` itself.
        Method::Inno => innounp(layout, archive, &temp, extract_dir.take()).map(|()| temp.clone()),
        Method::Zip | Method::SevenZip | Method::Tar(_) => unreachable!("handled inline"),
    }
    .with_context(|| format!("can't extract {}", archive.display()))?;

    let source = match extract_dir {
        Some(dir) => safe_join(&root, dir).and_then(|p| {
            ensure!(p.is_dir(), "'{dir}' (extract_dir) isn't in the archive");
            Ok(p)
        })?,
        None => root,
    };
    merge_into(&source, dest)?;
    std::fs::remove_dir_all(&temp)?;
    std::fs::remove_file(archive)?;
    Ok(())
}

const IO_BUF_SIZE: usize = 64 * 1024;

/// A validated, case-insensitive `extract_dir` prefix used to filter archive entries inline.
struct ExtractPrefix(Vec<String>);

impl ExtractPrefix {
    fn new(base: &Path, dir: &str) -> Result<Self> {
        safe_join(base, dir)?;
        Ok(Self(
            dir.split(['/', '\\'])
                .filter(|p| !p.is_empty() && *p != ".")
                .map(str::to_lowercase)
                .collect(),
        ))
    }

    fn strip(&self, raw_name: &str) -> Option<String> {
        let parts: Vec<&str> = raw_name
            .split(['/', '\\'])
            .filter(|p| !p.is_empty() && *p != ".")
            .collect();
        if parts.len() < self.0.len()
            || !parts[..self.0.len()]
                .iter()
                .zip(&self.0)
                .all(|(a, b)| a.to_lowercase() == *b)
        {
            return None;
        }
        Some(parts[self.0.len()..].join("/"))
    }
}

/// Unzips on several threads: decompressing is CPU-bound and creating files on Windows is
/// slow, so one thread leaves most of the machine idle. The calling thread works too and is
/// the only one reporting progress.
fn unzip(
    archive: &Path,
    dest: &Path,
    extract_dir: Option<&str>,
    progress: &dyn Fn(u64, u64),
) -> Result<()> {
    let open = || -> Result<_> {
        Ok(zip::ZipArchive::new(BufReader::with_capacity(
            IO_BUF_SIZE,
            File::open(archive)?,
        ))?)
    };
    let entries = zip_entries(&mut open()?, dest, extract_dir)?;
    std::fs::create_dir_all(dest)?;
    // Pre-create every unique target directory once so workers don't repeat `create_dir_all`
    // (multiple stat syscalls on Windows) for every extracted file.
    let mut created_dirs = std::collections::HashSet::new();
    for entry in &entries {
        let dir = if entry.is_dir {
            Some(entry.path.as_path())
        } else {
            entry.path.parent()
        };
        if let Some(dir) = dir
            && dir != dest
            && created_dirs.insert(dir.to_path_buf())
        {
            std::fs::create_dir_all(dir)?;
        }
    }

    let files: Vec<&ZipTarget> = entries.iter().filter(|e| !e.is_dir).collect();
    let total = files.len() as u64;
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    // Each thread takes the next entry until none are left or one has failed.
    let work = |report: &dyn Fn(u64)| -> Result<()> {
        let mut zip = open()?;
        let mut buf = vec![0u8; IO_BUF_SIZE];
        loop {
            let i = next.fetch_add(1, Ordering::Relaxed);
            let Some(target) = files.get(i) else {
                return Ok(());
            };
            if failed.load(Ordering::Relaxed) {
                return Ok(());
            }
            report(i as u64);
            if let Err(err) = unzip_file(&mut zip, target, &mut buf) {
                failed.store(true, Ordering::Relaxed);
                return Err(err);
            }
        }
    };
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get().min(8))
        .min(files.len().max(1));
    let helpers = workers - 1;
    if helpers == 0 {
        return work(&|i| progress(i, total));
    }
    std::thread::scope(|scope| {
        let others: Vec<_> = (0..helpers)
            .map(|_| scope.spawn(|| work(&|_| {})))
            .collect();
        let mine = work(&|i| progress(i, total));
        others
            .into_iter()
            .map(|t| t.join().expect("unzip thread panicked"))
            .fold(mine, Result::and)
    })
}

struct ZipTarget {
    index: usize,
    path: PathBuf,
    is_dir: bool,
}

/// The entries to extract, in archive order, filtered by `extract_dir` if given. A name listed
/// twice is taken from its last entry, as extracting one after the other would leave it, so no
/// two threads write the same file.
fn zip_entries(
    zip: &mut zip::ZipArchive<impl Read + Seek>,
    dest: &Path,
    extract_dir: Option<&str>,
) -> Result<Vec<ZipTarget>> {
    let prefix = extract_dir
        .map(|d| ExtractPrefix::new(dest, d))
        .transpose()?;
    let mut matched_prefix = prefix.is_none();
    let mut last: std::collections::HashMap<String, ZipTarget> = std::collections::HashMap::new();
    for i in 0..zip.len() {
        let raw_name = zip.name_for_index(i).context("zip entry out of range")??;
        let is_dir = raw_name.ends_with('/') || raw_name.ends_with('\\');
        let rel = if let Some(prefix) = &prefix {
            let Some(stripped) = prefix.strip(&raw_name) else {
                continue;
            };
            matched_prefix = true;
            if stripped.is_empty() {
                continue;
            }
            stripped
        } else {
            raw_name.into_owned()
        };
        let path = safe_join(dest, &rel)?;
        let key = rel.replace('\\', "/").to_lowercase();
        last.insert(
            key,
            ZipTarget {
                index: i,
                path,
                is_dir,
            },
        );
    }
    if let Some(dir) = extract_dir {
        ensure!(matched_prefix, "'{dir}' (extract_dir) isn't in the archive");
    }
    let mut entries: Vec<ZipTarget> = last.into_values().collect();
    entries.sort_unstable_by_key(|e| e.index);
    Ok(entries)
}

fn unzip_file(
    zip: &mut zip::ZipArchive<impl Read + Seek>,
    target: &ZipTarget,
    buf: &mut [u8],
) -> Result<()> {
    let mut entry = zip.by_index(target.index)?;
    if entry.is_symlink() || entry.is_dir() {
        return Ok(());
    }
    let mut file = File::create(&target.path)
        .with_context(|| format!("can't create {}", target.path.display()))?;
    copy_buffered(&mut entry, &mut file, buf)?;
    Ok(())
}

fn copy_buffered(
    reader: &mut (impl Read + ?Sized),
    writer: &mut impl std::io::Write,
    buf: &mut [u8],
) -> std::io::Result<()> {
    loop {
        let n = reader.read(buf)?;
        if n == 0 {
            return Ok(());
        }
        writer.write_all(&buf[..n])?;
    }
}

/// Resolves where each 7z entry goes under `dest`, filtering `extract_dir` inline and dropping
/// shadowed earlier entries so no two threads write the same file.
fn sevenz_targets(
    files: &[sevenz_rust2::ArchiveEntry],
    dest: &Path,
    extract_dir: Option<&str>,
) -> Result<Vec<Option<PathBuf>>> {
    let prefix = extract_dir
        .map(|d| ExtractPrefix::new(dest, d))
        .transpose()?;
    let mut matched_prefix = prefix.is_none();
    let mut targets: Vec<Option<PathBuf>> = Vec::with_capacity(files.len());
    let mut last = std::collections::HashMap::new();
    for (i, entry) in files.iter().enumerate() {
        let rel = if let Some(prefix) = &prefix {
            let Some(stripped) = prefix.strip(entry.name()) else {
                targets.push(None);
                continue;
            };
            matched_prefix = true;
            if stripped.is_empty() {
                targets.push(None);
                continue;
            }
            stripped
        } else {
            entry.name().to_owned()
        };
        let path = safe_join(dest, &rel)?;
        if let Some(earlier) = last.insert(rel.replace('\\', "/").to_lowercase(), i) {
            targets[earlier] = None;
        }
        targets.push((!entry.is_anti_item()).then_some(path));
    }
    if let Some(dir) = extract_dir {
        ensure!(matched_prefix, "'{dir}' (extract_dir) isn't in the archive");
    }
    Ok(targets)
}

/// Extracts a 7z archive: its blocks (solid runs of files) decode in parallel when there are
/// several, and the files are written on worker threads (see [`crate::writer`]).
/// Only one 7z unpacks at a time because a single `un7z` already saturates CPU cores and NTFS
/// writers; overlapping two large 7z extractions causes severe CPU/disk contention.
fn un7z(
    archive: &Path,
    dest: &Path,
    extract_dir: Option<&str>,
    progress: &dyn Fn(u64, u64),
) -> Result<()> {
    static ACTIVE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = ACTIVE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (reader, start) = open_7z_at(archive)?;
    let meta = reader.archive();
    let files = &meta.files;
    let targets = sevenz_targets(files, dest, extract_dir)?;
    // Every folder up front, once, so the writers only create files.
    let mut dirs = std::collections::BTreeSet::new();
    for (entry, target) in files.iter().zip(&targets) {
        let Some(path) = target else { continue };
        if entry.is_directory() {
            dirs.insert(path.clone());
        } else if let Some(parent) = path.parent() {
            dirs.insert(parent.to_path_buf());
        }
    }
    std::fs::create_dir_all(dest)?;
    for dir in &dirs {
        std::fs::create_dir_all(dir)?;
    }

    let total = files.len() as u64;
    let blocks = meta.blocks.len();
    let cores = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    let decoders = blocks.clamp(1, (cores / 2).clamp(1, 4));
    // One block may decode on several threads (multi-threaded LZMA2); several share the cores.
    let codec_threads = u32::try_from(if decoders == 1 { cores } else { 1 }).unwrap_or(1);
    let next_block = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let password = sevenz_rust2::Password::empty();

    crate::writer::with_writers(|writers| {
        let decode = |report: &dyn Fn()| -> Result<()> {
            let mut source = Offset::new(
                BufReader::with_capacity(IO_BUF_SIZE, File::open(archive)?),
                start,
            )?;
            loop {
                let block = next_block.fetch_add(1, Ordering::Relaxed);
                if block >= blocks || failed.load(Ordering::Relaxed) {
                    return Ok(());
                }
                let first = meta.stream_map.block_first_file_index[block];
                let mut index = first;
                let mut failure = None;
                sevenz_rust2::BlockDecoder::new(codec_threads, block, meta, &password, &mut source)
                    .for_each_entries(&mut |entry, data| {
                        let target = &targets[index];
                        index += 1;
                        report();
                        let Some(path) = target else { return Ok(true) };
                        if entry.is_directory() {
                            return Ok(true);
                        }
                        match writers.write_from(path.clone(), entry.size(), data) {
                            Ok(()) => Ok(!failed.load(Ordering::Relaxed)),
                            Err(err) => {
                                failure = Some(err);
                                Ok(false)
                            }
                        }
                    })
                    .map_err(anyhow::Error::from)
                    .and_then(|_| failure.map_or(Ok(()), Err))
                    .inspect_err(|_| failed.store(true, Ordering::Relaxed))?;
            }
        };
        std::thread::scope(|scope| {
            let others: Vec<_> = (1..decoders)
                .map(|_| scope.spawn(|| decode(&|| {})))
                .collect();
            let mine = decode(&|| progress(writers.written(), total));
            others
                .into_iter()
                .map(|t| t.join().expect("7z thread panicked"))
                .fold(mine, Result::and)
        })?;
        // Empty files, which belong to no block.
        for (i, entry) in files.iter().enumerate() {
            if meta.stream_map.file_block_index[i].is_none()
                && !entry.is_directory()
                && let Some(path) = &targets[i]
            {
                writers.write(path.clone(), Vec::new())?;
            }
        }
        writers.check()
    })
}

const SEVEN_ZIP_SIGNATURE: [u8; 6] = [b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C];

/// SFX program stubs are well under this size.
const MAX_SFX_STUB: u64 = 4 << 20;

/// What follows an NSIS installer's stub: its first header's `0xDEADBEEF` and name.
const NSIS_SIGNATURE: &[u8] = b"\xEF\xBE\xAD\xDENullsoftInst";

type SevenZipReader = sevenz_rust2::ArchiveReader<Offset<BufReader<File>>>;

/// Opens a 7z archive, or the one inside a self-extracting `.exe` (such as Git for Windows'
/// `PortableGit-*.7z.exe`). The stub's code contains the signature too, so each candidate
/// offset is tried until one parses as an archive. An NSIS installer is not one: it may store
/// a 7z archive uncompressed (Electron apps' `$PLUGINSDIR\app-64.7z`), and manifests expect
/// 7-Zip's view of the installer, with that archive as a file in it.
fn open_7z(archive: &Path) -> Result<SevenZipReader> {
    open_7z_at(archive).map(|(reader, _)| reader)
}

/// [`open_7z`], plus where the archive starts in the file.
fn open_7z_at(archive: &Path) -> Result<(SevenZipReader, u64)> {
    let mut file = File::open(archive)?;
    let mut magic = [0u8; 2];
    let is_sfx = file.read_exact(&mut magic).is_ok() && &magic == b"MZ";
    let candidates: Vec<u64> = if is_sfx {
        let mut head = Vec::with_capacity(256 * 1024);
        head.extend_from_slice(&magic);
        file.take(MAX_SFX_STUB - 2).read_to_end(&mut head)?;
        if head
            .windows(NSIS_SIGNATURE.len())
            .any(|w| w == NSIS_SIGNATURE)
        {
            bail!("an NSIS installer, not a self-extracting 7z archive");
        }
        head.windows(SEVEN_ZIP_SIGNATURE.len())
            .enumerate()
            .filter(|(_, w)| *w == SEVEN_ZIP_SIGNATURE)
            .map(|(i, _)| i as u64)
            .collect()
    } else {
        vec![0]
    };
    let mut last_error = None;
    for start in candidates {
        let source = Offset::new(
            BufReader::with_capacity(IO_BUF_SIZE, File::open(archive)?),
            start,
        )?;
        match sevenz_rust2::ArchiveReader::new(source, sevenz_rust2::Password::empty()) {
            Ok(reader) => return Ok((reader, start)),
            Err(err) => last_error = Some(err),
        }
    }
    match last_error {
        Some(err) => Err(err.into()),
        None => bail!("self-extracting archive without a 7z archive inside"),
    }
}

/// A reader that sees `inner` from `start` on, as if it began there.
struct Offset<R> {
    inner: R,
    start: u64,
}

impl<R: Seek> Offset<R> {
    fn new(mut inner: R, start: u64) -> std::io::Result<Self> {
        inner.seek(SeekFrom::Start(start))?;
        Ok(Self { inner, start })
    }
}

impl<R: Read> Read for Offset<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf)
    }
}

impl<R: Seek> Seek for Offset<R> {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        let pos = match pos {
            SeekFrom::Start(n) => SeekFrom::Start(self.start + n),
            other => other,
        };
        let absolute = self.inner.seek(pos)?;
        absolute.checked_sub(self.start).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "seek before the archive start",
            )
        })
    }
}

/// Cap on archive path keys tracked while tar workers catch up, so memory stays bounded.
const MAX_PENDING_TAR_FILES: usize = 4096;

/// Normalizes an archive path as Windows sees it and reports whether it or an ancestor has a
/// queued tar write that must finish first.
fn tar_path_key(pending: &std::collections::HashSet<String>, rel: &str) -> (String, bool) {
    let mut key = String::new();
    let mut conflict = false;
    for part in rel
        .split(['/', '\\'])
        .filter(|p| !p.is_empty() && *p != ".")
    {
        if !key.is_empty() {
            key.push('/');
        }
        key.push_str(&part.trim_end_matches(['.', ' ']).to_ascii_lowercase());
        conflict |= pending.contains(&key);
    }
    (key, conflict)
}

/// Extracts a tar through the bounded writer pool. Before a later entry touches a path (or an
/// ancestor) that still has a queued write, the pool drains, preserving sequential
/// last-entry-wins and directory/file conflict behavior.
fn untar(reader: Box<dyn Read>, dest: &Path, extract_dir: Option<&str>) -> Result<()> {
    let prefix = extract_dir
        .map(|d| ExtractPrefix::new(dest, d))
        .transpose()?;
    let mut matched_prefix = prefix.is_none();
    let mut tar = tar::Archive::new(reader);
    tar.set_preserve_permissions(false);
    tar.set_overwrite(true);
    let mut created_dirs = std::collections::HashSet::new();
    std::fs::create_dir_all(dest)?;
    crate::writer::with_writers(|writers| {
        let mut pending_files = std::collections::HashSet::new();
        for entry in tar.entries()? {
            writers.check()?;
            let mut entry = entry?;
            let kind = entry.header().entry_type();
            if !matches!(
                kind,
                tar::EntryType::Regular | tar::EntryType::Directory | tar::EntryType::Continuous
            ) {
                continue; // links, devices and metadata entries
            }
            let name = entry.path()?.to_string_lossy().into_owned();
            let rel = if let Some(prefix) = &prefix {
                let Some(stripped) = prefix.strip(&name) else {
                    continue;
                };
                matched_prefix = true;
                if stripped.is_empty() {
                    continue;
                }
                stripped
            } else {
                name
            };
            let path = safe_join(dest, &rel)?;
            let (key, conflict) = tar_path_key(&pending_files, &rel);
            // Unicode casing and DOS short names can alias otherwise distinct keys.
            let serialize = !rel.is_ascii() || rel.contains('~');
            if conflict || serialize {
                writers.flush()?;
                pending_files.clear();
            }
            if kind == tar::EntryType::Directory {
                if created_dirs.insert(path.clone()) {
                    std::fs::create_dir_all(&path)?;
                }
            } else {
                if let Some(parent) = path.parent()
                    && parent != dest
                    && created_dirs.insert(parent.to_path_buf())
                {
                    std::fs::create_dir_all(parent)?;
                }
                writers.write_from(path.clone(), entry.size(), &mut entry)?;
                pending_files.insert(key);
                if serialize || pending_files.len() >= MAX_PENDING_TAR_FILES {
                    writers.flush()?;
                    pending_files.clear();
                }
            }
        }
        if let Some(dir) = extract_dir {
            ensure!(matched_prefix, "'{dir}' (extract_dir) isn't in the archive");
        }
        writers.flush()?;
        writers.check()
    })
}

fn decompressor(archive: &Path, compression: Compression) -> Result<Box<dyn Read>> {
    let file = BufReader::with_capacity(IO_BUF_SIZE, File::open(archive)?);
    Ok(match compression {
        Compression::None => Box::new(file),
        Compression::Gzip => Box::new(flate2::read::MultiGzDecoder::new(file)),
        Compression::Xz => Box::new(lzma_rust2::XzReader::new(file, true)),
        Compression::Lzma => Box::new(lzma_rust2::LzmaReader::new_mem_limit(file, u32::MAX, None)?),
        Compression::Bzip2 => Box::new(bzip2::read::MultiBzDecoder::new(file)),
        Compression::Zstd => Box::new(ruzstd::decoding::StreamingDecoder::new(file)?),
    })
}

/// Unpacks an MSI as an administrative install does, into `temp\SourceDir`: natively when
/// [`crate::msi`] can, else with msiexec. Returns the unpacked root.
pub fn msi(archive: &Path, temp: &Path) -> Result<PathBuf> {
    let target = temp.join("SourceDir");
    match crate::msi::extract(archive, &target) {
        Ok(()) => return Ok(target),
        Err(err) => {
            crate::output::detail(format_args!(
                "{}: {err:#}; unpacking it with msiexec",
                archive.display()
            ));
            if target.exists() {
                std::fs::remove_dir_all(&target)?;
            }
        }
    }
    msiexec(archive, temp)
}

/// The named mutex held around msiexec, by gelato and by its manifest scripts' fallback:
/// Windows runs one installation at a time and fails the others (error 1618).
pub const MSIEXEC_LOCK: &str = r"Local\gelato-msiexec";

/// `msiexec /a`: an administrative install, which only unpacks. Returns the unpacked root.
fn msiexec(archive: &Path, temp: &Path) -> Result<PathBuf> {
    let target = temp.join("SourceDir");
    let log = temp.join("msi.log");
    let _lock = crate::sys::NamedLock::acquire(MSIEXEC_LOCK)?;
    let status = Command::new("msiexec.exe")
        .arg("/a")
        .arg(archive)
        .arg("/qn")
        .raw_arg(format!("TARGETDIR=\"{}\"", target.display()))
        .arg("/lwe")
        .arg(&log)
        .status()
        .context("can't run msiexec")?;
    if !status.success() {
        let details =
            std::fs::read(&log).map_or_default(|b| String::from_utf8_lossy(&b).into_owned());
        bail!("msiexec failed ({status}){}", tail(&details));
    }
    let _ = std::fs::remove_file(&log);
    if let Some(name) = archive.file_name() {
        let _ = std::fs::remove_file(target.join(name));
    }
    Ok(target)
}

fn seven_zip(layout: &Layout, archive: &Path, dest: &Path) -> Result<()> {
    let exe = Helper::SevenZip
        .path(layout)
        .context("7-Zip is needed: `gelato install 7zip`")?;
    run(Command::new(exe)
        .arg("x")
        .arg(archive)
        .arg(format!("-o{}", dest.display()))
        .args(["-xr!*.nsis", "-y"]))?;
    // Compressed tarballs come out of 7-Zip as a single .tar.
    let entries: Vec<_> = std::fs::read_dir(dest)?.collect::<Result<_, _>>()?;
    if let [single] = entries.as_slice()
        && single
            .path()
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("tar"))
    {
        let tarball = single.path();
        untar(decompressor(&tarball, Compression::None)?, dest, None)?;
        std::fs::remove_file(tarball)?;
    }
    Ok(())
}

fn innounp(layout: &Layout, archive: &Path, dest: &Path, extract_dir: Option<&str>) -> Result<()> {
    let exe = Helper::Innounp
        .path(layout)
        .context("innounp is needed: `gelato install innounp`")?;
    let root = match extract_dir {
        Some(dir) if dir.starts_with('{') => dir.to_owned(),
        Some(dir) => format!("{{app}}\\{dir}"),
        None => "{app}".to_owned(),
    };
    run(Command::new(exe)
        .arg("-x")
        .arg(format!("-d{}", dest.display()))
        .arg(archive)
        .arg("-y")
        .arg(format!("-c{root}")))
}

/// Runs a helper, putting its output into the error if it fails.
fn run(command: &mut Command) -> Result<()> {
    let program = Path::new(command.get_program()).display().to_string();
    let output = command
        .output()
        .with_context(|| format!("can't run {program}"))?;
    if !output.status.success() {
        let log = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
        bail!("{program} failed ({}){}", output.status, tail(&log));
    }
    Ok(())
}

fn tail(log: &str) -> String {
    let lines: Vec<_> = log.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(10);
    if lines.is_empty() {
        String::new()
    } else {
        format!(":\n{}", lines[start..].join("\n"))
    }
}

/// Joins an archive entry name to `base`, refusing anything that could land outside it.
pub fn safe_join(base: &Path, name: &str) -> Result<PathBuf> {
    let mut path = base.to_path_buf();
    for part in name
        .split(['/', '\\'])
        .filter(|p| !p.is_empty() && *p != ".")
    {
        let mut components = Path::new(part).components();
        ensure!(
            matches!(
                (components.next(), components.next()),
                (Some(Component::Normal(_)), None)
            ) && !part.contains(':'),
            "unsafe path '{name}' in archive"
        );
        path.push(part);
    }
    Ok(path)
}

/// Moves everything in `source` into `dest`, merging directories and replacing files.
pub fn merge_into(source: &Path, dest: &Path) -> Result<()> {
    std::fs::create_dir_all(dest)?;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        let target = dest.join(entry.file_name());
        let is_dir = entry.file_type()?.is_dir();
        if target.is_dir() && is_dir {
            merge_into(&entry.path(), &target)?;
            continue;
        }
        if target.is_dir() {
            std::fs::remove_dir_all(&target)?;
        } else if target.exists() {
            std::fs::remove_file(&target)?;
        }
        std::fs::rename(entry.path(), &target).with_context(|| {
            format!(
                "can't move {} to {}",
                entry.path().display(),
                target.display()
            )
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn offset_reader_hides_the_stub() {
        let mut reader = Offset::new(std::io::Cursor::new(b"stubARCHIVE".to_vec()), 4).unwrap();
        let mut text = String::new();
        reader.read_to_string(&mut text).unwrap();
        assert_eq!(text, "ARCHIVE");
        assert_eq!(reader.seek(SeekFrom::Start(2)).unwrap(), 2);
        assert_eq!(reader.seek(SeekFrom::End(-1)).unwrap(), 6);
        assert!(reader.seek(SeekFrom::Current(-10)).is_err());
    }

    #[test]
    fn methods_follow_scoop() {
        assert_eq!(method("a.zip", false), Some(Method::Zip));
        assert_eq!(
            method("A.TAR.GZ", false),
            Some(Method::Tar(Compression::Gzip))
        );
        assert_eq!(method("setup.exe", false), None);
        assert_eq!(method("setup.exe", true), Some(Method::Inno));
        assert_eq!(method("PortableGit.7z.exe", false), Some(Method::SevenZip));
        assert_eq!(method("dl.7z_", false), None);
        assert_eq!(
            method("tool.exe.gz", false),
            Some(Method::Single(Compression::Gzip))
        );
        assert_eq!(method("x.rar", false), Some(Method::External7z));
    }

    #[test]
    fn safe_join_refuses_escapes() {
        let base = Path::new("C:\\base");
        assert_eq!(
            safe_join(base, "a/b\\c.txt").unwrap(),
            Path::new("C:\\base\\a\\b\\c.txt")
        );
        assert!(safe_join(base, "../x").is_err());
        assert!(safe_join(base, "a/../../x").is_err());
        assert!(safe_join(base, "C:/Windows/x").is_err());
        assert!(
            safe_join(base, "\\\\server\\share")
                .is_ok_and(|p| p == Path::new("C:\\base\\server\\share"))
        );
    }

    #[test]
    fn zip_with_extract_dir() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("app.zip");
        let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("app-1.0/bin/app.exe", options).unwrap();
        zip.write_all(b"exe").unwrap();
        zip.start_file("app-1.0/readme.txt", options).unwrap();
        zip.write_all(b"hi").unwrap();
        zip.finish().unwrap();

        let dest = dir.path().join("dest");
        let layout = Layout {
            root: dir.path().into(),
            cache: dir.path().into(),
        };
        extract(
            &layout,
            Method::Zip,
            &archive,
            &dest,
            Some("app-1.0"),
            &|_, _| {},
        )
        .unwrap();
        assert_eq!(std::fs::read(dest.join("bin/app.exe")).unwrap(), b"exe");
        assert!(dest.join("readme.txt").is_file());
        assert!(!archive.exists());
        assert!(!dir.path().join(".gelato-extract").exists());
    }

    /// Extracts `bytes` saved as `name` with the method Scoop would pick; returns the scratch
    /// folder (deleted on drop) and the target in it.
    fn extract_bytes(
        name: &str,
        bytes: &[u8],
        extract_dir: Option<&str>,
    ) -> Result<(tempfile::TempDir, PathBuf)> {
        let scratch = tempfile::tempdir()?;
        let dir = scratch.path().to_path_buf();
        let archive = dir.join(name);
        std::fs::write(&archive, bytes)?;
        let layout = Layout {
            root: dir.clone(),
            cache: dir.clone(),
        };
        let dest = dir.join("dest");
        let method = method(name, false).context("no method")?;
        extract(
            &layout,
            method,
            &archive,
            &dest,
            extract_dir,
            &|done, total| assert!(done < total),
        )?;
        assert!(!archive.exists(), "the archive is deleted");
        Ok((scratch, dest))
    }

    fn tar(files: &[(&str, &[u8])]) -> Vec<u8> {
        let entries: Vec<_> = files
            .iter()
            .map(|&(name, data)| (name, ::tar::EntryType::Regular, data))
            .collect();
        tar_entries(&entries)
    }

    fn tar_entries(entries: &[(&str, ::tar::EntryType, &[u8])]) -> Vec<u8> {
        let mut builder = ::tar::Builder::new(Vec::new());
        for &(name, kind, data) in entries {
            let mut header = ::tar::Header::new_gnu();
            header.set_entry_type(kind);
            header.set_size(data.len() as u64);
            header.set_mode(if kind == ::tar::EntryType::Directory {
                0o755
            } else {
                0o644
            });
            header.set_cksum();
            builder.append_data(&mut header, name, data).unwrap();
        }
        builder.into_inner().unwrap()
    }

    fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, data) in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn xz(data: &[u8]) -> Vec<u8> {
        let mut writer =
            lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::with_preset(1)).unwrap();
        writer.write_all(data).unwrap();
        writer.finish().unwrap()
    }

    fn lzma(data: &[u8]) -> Vec<u8> {
        let options = lzma_rust2::LzmaOptions::with_preset(1);
        let mut writer =
            lzma_rust2::LzmaWriter::new(Vec::new(), &options, true, true, None).unwrap();
        writer.write_all(data).unwrap();
        writer.finish().unwrap()
    }

    fn bzip2(data: &[u8]) -> Vec<u8> {
        let mut encoder = ::bzip2::write::BzEncoder::new(Vec::new(), ::bzip2::Compression::fast());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn zstd(data: &[u8]) -> Vec<u8> {
        ruzstd::encoding::compress_to_vec(data, ruzstd::encoding::CompressionLevel::Fastest)
    }

    fn seven_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let source = tempfile::tempdir().unwrap();
        for (name, data) in files {
            let path = source.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, data).unwrap();
        }
        let out = sevenz_rust2::compress(source.path(), std::io::Cursor::new(Vec::new())).unwrap();
        out.into_inner()
    }

    const FILES: [(&str, &[u8]); 2] = [
        ("app-1/bin/app.cmd", b"@echo app"),
        ("app-1/readme.txt", b"hi"),
    ];

    /// Many entries spread over the threads all arrive; of two entries for the same file (names
    /// differing only in case are one file on Windows), the last one wins, as it would one after
    /// the other.
    #[test]
    fn zips_extract_in_parallel_with_the_last_duplicate_winning() {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("app/README.txt", options).unwrap();
        zip.write_all(b"old").unwrap();
        for i in 0..300 {
            zip.start_file(format!("app/lib/{i}.txt"), options).unwrap();
            zip.write_all(i.to_string().as_bytes()).unwrap();
        }
        zip.start_file("app/readme.txt", options).unwrap();
        zip.write_all(b"new").unwrap();
        let bytes = zip.finish().unwrap().into_inner();

        let (_scratch, dest) = extract_bytes("a.zip", &bytes, Some("app")).unwrap();
        for i in 0..300 {
            assert_eq!(
                std::fs::read_to_string(dest.join(format!(r"lib\{i}.txt"))).unwrap(),
                i.to_string()
            );
        }
        assert_eq!(std::fs::read(dest.join("readme.txt")).unwrap(), b"new");
    }

    /// Tars stream their files to the writer pool; many small files all arrive and, on Windows,
    /// later entries win even when their names differ only in case or in the `extract_dir` prefix.
    #[test]
    fn tars_extract_with_workers_and_last_duplicate_wins() {
        let mut builder = ::tar::Builder::new(Vec::new());
        let mut append = |name: &str, data: &[u8]| {
            let mut header = ::tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, name, data).unwrap();
        };
        append("app/README.txt", b"old");
        for i in 0..300 {
            append(&format!("app/lib/{i}.txt"), i.to_string().as_bytes());
        }
        append("app/readme.txt", b"new");
        let bytes = builder.into_inner().unwrap();

        let (_scratch, dest) = extract_bytes("a.tar", &bytes, Some("APP")).unwrap();
        for i in 0..300 {
            assert_eq!(
                std::fs::read_to_string(dest.join(format!(r"lib\{i}.txt"))).unwrap(),
                i.to_string()
            );
        }
        assert_eq!(std::fs::read(dest.join("readme.txt")).unwrap(), b"new");
    }

    #[test]
    fn tar_windows_aliases_conflict_before_dispatch() {
        let pending = std::collections::HashSet::from([String::from("example.txt")]);
        for alias in ["EXAMPLE.txt.", "example.txt ", "example.txt. /child"] {
            assert!(tar_path_key(&pending, alias).1, "{alias}");
        }
    }

    #[test]
    fn tar_duplicates_wait_for_queued_small_writes_before_inline_big_ones() {
        let big = vec![b'L'; (8 << 20) + 1];
        let bytes = tar_entries(&[
            ("x", ::tar::EntryType::Regular, b"small"),
            ("X", ::tar::EntryType::Regular, &big),
        ]);
        let (_scratch, dest) = extract_bytes("a.tar", &bytes, None).unwrap();
        let extracted = std::fs::read(dest.join("x")).unwrap();
        assert_eq!(extracted.len(), big.len());
        assert!(extracted.iter().all(|&b| b == b'L'));
    }

    /// Directory and file entries sharing a path, case-insensitively, either conflict as they
    /// would one after the other, or merge when the directory comes first.
    #[test]
    fn tar_directory_and_file_handling_matches_sequential_extraction() {
        type Entry<'a> = (&'a str, ::tar::EntryType, &'a [u8]);
        let dir = ::tar::EntryType::Directory;
        let file = ::tar::EntryType::Regular;
        let conflicting: [(&str, Vec<Entry<'_>>); 4] = [
            (
                "file then directory",
                vec![("a", file, b"x"), ("a/", dir, b"")],
            ),
            (
                "directory then file",
                vec![("a/", dir, b""), ("a", file, b"x")],
            ),
            (
                "file then child",
                vec![("a", file, b"x"), ("a/b", file, b"y")],
            ),
            (
                "case alias file then directory",
                vec![("a", file, b"x"), ("A/", dir, b"")],
            ),
        ];
        for (what, entries) in conflicting {
            let bytes = tar_entries(&entries);
            let result = extract_bytes("a.tar", &bytes, None);
            assert!(result.is_err(), "{what}");
        }

        let bytes = tar_entries(&[("a/", dir, b""), ("A/", dir, b""), ("a/b.txt", file, b"y")]);
        let (_scratch, dest) = extract_bytes("a.tar", &bytes, None).unwrap();
        assert_eq!(std::fs::read(dest.join(r"a\b.txt")).unwrap(), b"y");
    }

    #[test]
    fn every_native_format_extracts() {
        let tarball = tar(&FILES);
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("a.tar", tarball.clone()),
            ("a.tar.gz", gzip(&tarball)),
            ("a.tgz", gzip(&tarball)),
            ("a.tar.xz", xz(&tarball)),
            ("a.tar.lzma", lzma(&tarball)),
            ("a.tar.bz2", bzip2(&tarball)),
            ("a.tar.zst", zstd(&tarball)),
            ("a.7z", seven_zip(&FILES)),
        ];
        for (name, bytes) in cases {
            let (_scratch, dest) = extract_bytes(name, &bytes, Some("app-1"))
                .unwrap_or_else(|e| panic!("{name}: {e:#}"));
            assert_eq!(
                std::fs::read(dest.join(r"bin\app.cmd")).unwrap(),
                b"@echo app",
                "{name}"
            );
            assert_eq!(
                std::fs::read(dest.join("readme.txt")).unwrap(),
                b"hi",
                "{name}"
            );
        }
    }

    #[test]
    fn single_compressed_files_lose_their_extension() {
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("tool.exe.gz", gzip(b"tool")),
            ("tool.exe.xz", xz(b"tool")),
            ("tool.exe.lzma", lzma(b"tool")),
            ("tool.exe.bz2", bzip2(b"tool")),
            ("tool.exe.zst", zstd(b"tool")),
        ];
        for (name, bytes) in cases {
            let (_scratch, dest) =
                extract_bytes(name, &bytes, None).unwrap_or_else(|e| panic!("{name}: {e:#}"));
            assert_eq!(
                std::fs::read(dest.join("tool.exe")).unwrap(),
                b"tool",
                "{name}"
            );
        }
    }

    #[test]
    fn self_extracting_7z_is_found_behind_its_stub() {
        // The stub contains the signature too, as real SFX stubs do.
        let mut sfx = b"MZ fake stub ".to_vec();
        sfx.extend_from_slice(&SEVEN_ZIP_SIGNATURE);
        sfx.extend_from_slice(&[0; 64]);
        sfx.extend(seven_zip(&FILES));
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("PortableGit.7z.exe");
        std::fs::write(&archive, &sfx).unwrap();
        let reader = open_7z(&archive).unwrap();
        assert_eq!(
            reader
                .archive()
                .files
                .iter()
                .filter(|f| f.has_stream())
                .count(),
            2
        );

        std::fs::write(&archive, b"MZ no archive here").unwrap();
        assert!(open_7z(&archive).is_err());
    }

    /// Manifests rename downloads to `#/dl.7z` so Scoop hands them to 7-Zip, whatever they hold
    /// (VS Code's zip, NSIS installers).
    #[test]
    fn renamed_archives_go_by_their_content() {
        for (what, bytes) in [("zip", zip(&FILES)), ("7z", seven_zip(&FILES))] {
            let (_scratch, dest) = extract_bytes("dl.7z", &bytes, Some("app-1"))
                .unwrap_or_else(|e| panic!("{what}: {e:#}"));
            assert_eq!(
                std::fs::read(dest.join("readme.txt")).unwrap(),
                b"hi",
                "{what}"
            );
        }
        // An installer 7-Zip unpacks; without 7-Zip installed, extraction says it's needed.
        let err = extract_bytes("dl.7z", b"MZ an NSIS installer", None).unwrap_err();
        assert!(
            format!("{err:#}").contains("gelato install 7zip"),
            "{err:#}"
        );
    }

    /// Electron apps' NSIS installers store `$PLUGINSDIR\app-64.7z` uncompressed, so the 7z
    /// signature shows behind the stub as in a self-extracting archive. Manifests (t3code)
    /// expect 7-Zip's view, with `$PLUGINSDIR` in it: gelato must not unpack the inner archive.
    #[test]
    fn nsis_installers_holding_a_7z_go_to_7zip() {
        let mut installer = b"MZ fake stub ".to_vec();
        installer.extend_from_slice(&[0, 0, 0, 0]);
        installer.extend_from_slice(NSIS_SIGNATURE);
        installer.extend_from_slice(&[0; 64]);
        installer.extend(seven_zip(&FILES));
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("dl.7z");
        std::fs::write(&archive, &installer).unwrap();
        assert!(open_7z(&archive).is_err());
        assert_eq!(
            sniff(&archive, Method::SevenZip).unwrap(),
            Method::External7z
        );
        let err = extract_bytes("dl.7z", &installer, None).unwrap_err();
        assert!(
            format!("{err:#}").contains("gelato install 7zip"),
            "{err:#}"
        );
    }

    #[test]
    fn renamed_downloads_may_need_7zip() {
        let seven = Some(Helper::SevenZip);
        assert_eq!(helper("https://x/setup.exe#/dl.7z", "dl.7z", false), seven);
        assert_eq!(
            helper("https://x/win32-archive/stable#/dl.7z", "dl.7z", false),
            seven
        );
        assert_eq!(
            helper("https://x/PortableGit.7z.exe#/dl.7z", "dl.7z", false),
            None
        );
        assert_eq!(
            helper("https://x/PortableGit.7z.exe", "PortableGit.7z.exe", false),
            None
        );
        assert_eq!(helper("https://x/a.rar?dl=1#/dl.7z", "dl.7z", false), seven);
        assert_eq!(helper("https://x/a.zip#/dl.7z", "dl.7z", false), None);
        assert_eq!(helper("https://x/a.7z?dl=1", "a.7z", false), None);
        assert_eq!(helper("https://x/a.zip", "a.zip", false), None);
        assert_eq!(helper("https://x/a.rar", "a.rar", false), seven);
        assert_eq!(helper("https://x/setup.exe", "setup.exe", false), None);
        assert_eq!(
            helper("https://x/setup.exe", "setup.exe", true),
            Some(Helper::Innounp)
        );
    }

    #[test]
    fn broken_and_hostile_archives_fail() {
        assert!(extract_bytes("a.zip", b"not a zip", None).is_err());
        assert!(extract_bytes("a.7z", b"not a 7z", None).is_err());
        assert!(extract_bytes("a.tar.gz", b"not gzip", None).is_err());
        assert!(extract_bytes("a.tar.zst", b"not zstd", None).is_err());
        let err = extract_bytes("a.tar", &tar(&FILES), Some("missing")).unwrap_err();
        assert!(
            format!("{err:#}").contains("isn't in the archive"),
            "{err:#}"
        );
        assert!(extract_bytes("a.tar", &tar(&FILES), Some("../..")).is_err());

        // tar::Builder refuses `..` names, so write the header by hand.
        let mut header = ::tar::Header::new_old();
        header.as_mut_bytes()[..9].copy_from_slice(b"../x.txt\0");
        header.set_size(1);
        header.set_entry_type(::tar::EntryType::Regular);
        header.set_cksum();
        let mut evil = header.as_bytes().to_vec();
        evil.extend_from_slice(&[b'x'; 512]);
        evil.extend_from_slice(&[0; 1024]);
        assert!(extract_bytes("evil.tar", &evil, None).is_err());
    }

    #[test]
    fn external_tools_must_be_installed() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout {
            root: dir.path().into(),
            cache: dir.path().into(),
        };
        assert_eq!(Helper::SevenZip.path(&layout), None);
        let archive = dir.path().join("a.rar");
        std::fs::write(&archive, b"rar").unwrap();
        let err = extract(
            &layout,
            Method::External7z,
            &archive,
            &dir.path().join("d"),
            None,
            &|_, _| {},
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("7zip"), "{err:#}");
        let err = extract(
            &layout,
            Method::Inno,
            &archive,
            &dir.path().join("d"),
            None,
            &|_, _| {},
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("innounp"), "{err:#}");

        let seven = layout.current("7zip");
        std::fs::create_dir_all(&seven).unwrap();
        std::fs::write(seven.join("7z.exe"), b"").unwrap();
        assert_eq!(Helper::SevenZip.path(&layout), Some(seven.join("7z.exe")));
        assert_eq!(Method::External7z.helper(), Some(Helper::SevenZip));
        assert_eq!(Method::Zip.helper(), None);
    }

    proptest::proptest! {
        #[test]
        fn safe_join_stays_inside(name in r"[a-zA-Z0-9._/\\:-]{0,24}") {
            let base = Path::new(r"C:\base");
            if let Ok(joined) = safe_join(base, &name) {
                proptest::prop_assert!(joined.starts_with(base));
                proptest::prop_assert!(joined.components().all(|c| !matches!(c, Component::ParentDir)));
            }
        }

        #[test]
        fn offset_reader_is_the_tail(data in proptest::collection::vec(proptest::num::u8::ANY, 0..256), start in 0usize..300, at in 0u64..300) {
            let start = start.min(data.len());
            let mut reader = Offset::new(std::io::Cursor::new(data.clone()), start as u64).unwrap();
            let mut tail = Vec::new();
            reader.read_to_end(&mut tail).unwrap();
            proptest::prop_assert_eq!(&tail[..], &data[start..]);
            proptest::prop_assert_eq!(reader.seek(SeekFrom::Start(at)).unwrap(), at);
            proptest::prop_assert_eq!(reader.seek(SeekFrom::End(0)).unwrap(), (data.len() - start) as u64);
        }
    }

    #[test]
    fn zip_slip_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("evil.zip");
        let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
        zip.start_file("../evil.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"x").unwrap();
        zip.finish().unwrap();
        let layout = Layout {
            root: dir.path().into(),
            cache: dir.path().into(),
        };
        assert!(
            extract(
                &layout,
                Method::Zip,
                &archive,
                &dir.path().join("dest"),
                None,
                &|_, _| {}
            )
            .is_err()
        );
        assert!(!dir.path().join("evil.txt").exists());
    }
}
