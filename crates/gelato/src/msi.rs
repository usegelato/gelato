//! Unpacks an MSI as `msiexec /a` (an administrative install) lays it out, without msiexec.
//!
//! Windows runs one installation at a time, and every `msiexec /a` is one: unpacking Python
//! means about ten of them in a row, each taking a second or more. Reading the package directly
//! takes a fraction of that and can run alongside other installs.
//!
//! An administrative image puts each file under its directory's *source* name (the part of
//! `DefaultDir` after a `:`), long names, with `TARGETDIR` as the root. Packages this doesn't
//! cover (files outside cabinets, cabinets spanning several files, Quantum compression,
//! directories named by properties) return [`Unsupported`], and the caller uses msiexec.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use crate::extract::safe_join;

/// A package that only msiexec can unpack.
#[derive(Debug)]
pub struct Unsupported(pub String);

impl std::fmt::Display for Unsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unsupported MSI: {}", self.0)
    }
}

impl std::error::Error for Unsupported {}

macro_rules! unsupported {
    ($($arg:tt)*) => {
        return Err(Unsupported(format!($($arg)*)).into())
    };
}

/// `File` table attribute: the file is not in a cabinet.
const FILE_NONCOMPRESSED: i32 = 0x2000;
/// `File` table attribute: the file is in a cabinet.
const FILE_COMPRESSED: i32 = 0x4000;
/// Summary information word count bit: files are compressed unless marked otherwise.
const WORD_COUNT_COMPRESSED: i32 = 2;

/// Unpacks `msi` into `target`, which takes the place of `TARGETDIR`.
pub fn extract(msi: &Path, target: &Path) -> Result<()> {
    let mut package =
        msi::open(msi).with_context(|| format!("can't read {} as an MSI", msi.display()))?;
    let compressed_by_default =
        package.summary_info().word_count().unwrap_or(0) & WORD_COUNT_COMPRESSED != 0;

    let dirs = directories(&mut package)?;
    let mut resolved = HashMap::new();
    let mut component_dirs = HashMap::new();
    for row in package.select_rows(msi::Select::table("Component"))? {
        let (Some(component), Some(dir)) = (
            column(&row, "Component").as_str(),
            column(&row, "Directory_").as_str(),
        ) else {
            continue;
        };
        component_dirs.insert(component.to_owned(), dir.to_owned());
    }

    // Each file's key (its name in the cabinet) and where it goes. Two keys can land on one
    // path (say a 32- and a 64-bit copy for different conditions); as msiexec, which copies in
    // `Sequence` order, the last one stays, and only it is written, so no two writers race.
    let mut files: HashMap<String, PathBuf> = HashMap::new();
    let mut by_path: HashMap<String, (i32, String)> = HashMap::new();
    for row in package.select_rows(msi::Select::table("File"))? {
        let sequence = column(&row, "Sequence").as_int().unwrap_or(0);
        let key = column(&row, "File")
            .as_str()
            .context("a file without a key")?
            .to_owned();
        let component = column(&row, "Component_").as_str().unwrap_or_default();
        let name = long_name(column(&row, "FileName").as_str().unwrap_or_default());
        let attributes = column(&row, "Attributes").as_int().unwrap_or(0);
        let compressed = if attributes & FILE_NONCOMPRESSED != 0 {
            false
        } else {
            attributes & FILE_COMPRESSED != 0 || compressed_by_default
        };
        if !compressed {
            unsupported!("'{name}' is not in a cabinet");
        }
        let dir = component_dirs
            .get(component)
            .with_context(|| format!("'{name}' belongs to the unknown component '{component}'"))?;
        let dir = resolve(&dirs, dir, &mut resolved, 0)?;
        let path = safe_join(target, &join(&dir, &name))?;
        let lower = path.to_string_lossy().to_lowercase();
        match by_path.get(&lower) {
            Some((kept, _)) if *kept > sequence => continue,
            Some((_, replaced)) => {
                files.remove(&replaced.clone());
            }
            None => {}
        }
        by_path.insert(lower, (sequence, key.clone()));
        files.insert(key, path);
    }

    let mut cabinets = Vec::new();
    for row in package.select_rows(msi::Select::table("Media"))? {
        if let Some(cabinet) = column(&row, "Cabinet").as_str().filter(|c| !c.is_empty()) {
            cabinets.push(cabinet.to_owned());
        }
    }

    std::fs::create_dir_all(target)?;
    let mut created = std::collections::HashSet::new();
    for path in files.values() {
        if let Some(parent) = path.parent()
            && created.insert(parent.to_path_buf())
        {
            std::fs::create_dir_all(parent)?;
        }
    }
    let mut written = std::collections::HashSet::new();
    crate::writer::with_writers(|writers| {
        for cabinet in &cabinets {
            let each = &mut |key: &str, size: u64, data: &mut dyn Read| -> Result<()> {
                if let Some(path) = files.get(key) {
                    writers.write_from(path.clone(), size, data)?;
                    written.insert(key.to_owned());
                }
                Ok(())
            };
            if let Some(stream) = cabinet.strip_prefix('#') {
                let mut bytes = Vec::new();
                package
                    .read_stream(stream)
                    .with_context(|| format!("can't read the cabinet {stream}"))?
                    .read_to_end(&mut bytes)?;
                cab::for_each_file(&mut Cursor::new(bytes), each)?;
            } else {
                let path = msi.parent().context("no folder")?.join(cabinet);
                if !path.is_file() {
                    unsupported!("the cabinet {cabinet} is missing");
                }
                cab::for_each_file(&mut BufReader::new(File::open(&path)?), each)?;
            }
            writers.check()?;
        }
        Ok(())
    })?;
    if let Some(missing) = files.keys().find(|key| !written.contains(*key)) {
        unsupported!("'{missing}' is in none of the cabinets");
    }
    Ok(())
}

/// A row's value in `name`, or null if the table lacks that column (indexing would panic).
fn column<'r>(row: &'r msi::Row, name: &str) -> &'r msi::Value {
    static NULL: msi::Value = msi::Value::Null;
    if row.has_column(name) {
        &row[name]
    } else {
        &NULL
    }
}

/// The `Directory` table: each directory's parent and source name.
fn directories(
    package: &mut msi::Package<File>,
) -> Result<HashMap<String, (Option<String>, String)>> {
    let mut dirs = HashMap::new();
    for row in package.select_rows(msi::Select::table("Directory"))? {
        let Some(id) = column(&row, "Directory").as_str() else {
            continue;
        };
        let parent = column(&row, "Directory_Parent")
            .as_str()
            .filter(|p| !p.is_empty() && *p != id)
            .map(str::to_owned);
        let default = column(&row, "DefaultDir").as_str().unwrap_or(".");
        let source = default
            .split_once(':')
            .map_or(default, |(_, source)| source);
        dirs.insert(id.to_owned(), (parent, long_name(source)));
    }
    Ok(dirs)
}

/// The path of directory `id` under `TARGETDIR`, `/`-separated.
fn resolve(
    dirs: &HashMap<String, (Option<String>, String)>,
    id: &str,
    resolved: &mut HashMap<String, String>,
    depth: usize,
) -> Result<String> {
    if let Some(path) = resolved.get(id) {
        return Ok(path.clone());
    }
    ensure!(depth < 64, "the Directory table loops");
    let (parent, name) = dirs
        .get(id)
        .with_context(|| format!("unknown directory '{id}'"))?;
    let path = match parent {
        None if id == "TARGETDIR" => String::new(),
        None => unsupported!("the root directory '{id}' isn't TARGETDIR"),
        Some(parent) => {
            if name.contains(['[', ']']) {
                unsupported!("the directory '{id}' is named by a property");
            }
            let parent = resolve(dirs, parent, resolved, depth + 1)?;
            if name == "." {
                parent
            } else {
                join(&parent, name)
            }
        }
    };
    resolved.insert(id.to_owned(), path.clone());
    Ok(path)
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_owned()
    } else {
        format!("{dir}/{name}")
    }
}

/// `SHORT~1.TXT|Long name.txt` -> `Long name.txt`
fn long_name(name: &str) -> String {
    name.rsplit('|').next().unwrap_or(name).to_owned()
}

/// Reads Windows cabinets (`.cab`) front to back: each folder (a run of files compressed as
/// one stream) is decompressed once, handing out its files in order.
pub mod cab {
    use super::{Read, Result, Seek, SeekFrom, Unsupported, bail, ensure};

    const SIGNATURE: &[u8; 4] = b"MSCF";
    const PREVIOUS_CABINET: u16 = 1;
    const NEXT_CABINET: u16 = 2;
    const RESERVE_PRESENT: u16 = 4;
    /// Files numbered from here on continue from or into another cabinet.
    const CONTINUED: u16 = 0xFFFD;
    const MSZIP_DICTIONARY: usize = 0x8000;

    struct Folder {
        data_offset: u32,
        blocks: u16,
        compression: u16,
    }

    struct Entry {
        name: String,
        size: u32,
        offset: u32,
        folder: u16,
    }

    /// Calls `each` with every file's name, size and data, in the order they are stored.
    pub fn for_each_file(
        cab: &mut (impl Read + Seek),
        each: &mut dyn FnMut(&str, u64, &mut dyn Read) -> Result<()>,
    ) -> Result<()> {
        let mut header = [0u8; 36];
        cab.read_exact(&mut header)?;
        ensure!(&header[..4] == SIGNATURE, "not a cabinet");
        let files_offset = u32le(&header[16..]);
        let folder_count = u16le(&header[26..]);
        let file_count = u16le(&header[28..]);
        let flags = u16le(&header[30..]);
        if flags & (PREVIOUS_CABINET | NEXT_CABINET) != 0 {
            return Err(Unsupported("a cabinet that spans several files".into()).into());
        }
        let (folder_reserve, data_reserve) = if flags & RESERVE_PRESENT != 0 {
            let mut sizes = [0u8; 4];
            cab.read_exact(&mut sizes)?;
            cab.seek(SeekFrom::Current(i64::from(u16le(&sizes))))?;
            (i64::from(sizes[2]), i64::from(sizes[3]))
        } else {
            (0, 0)
        };
        let mut folders = Vec::with_capacity(usize::from(folder_count));
        for _ in 0..folder_count {
            let mut raw = [0u8; 8];
            cab.read_exact(&mut raw)?;
            cab.seek(SeekFrom::Current(folder_reserve))?;
            folders.push(Folder {
                data_offset: u32le(&raw),
                blocks: u16le(&raw[4..]),
                compression: u16le(&raw[6..]),
            });
        }
        cab.seek(SeekFrom::Start(u64::from(files_offset)))?;
        let mut entries = Vec::with_capacity(usize::from(file_count));
        for _ in 0..file_count {
            let mut raw = [0u8; 16];
            cab.read_exact(&mut raw)?;
            let mut name = Vec::new();
            loop {
                let mut byte = [0u8];
                cab.read_exact(&mut byte)?;
                if byte[0] == 0 {
                    break;
                }
                name.push(byte[0]);
            }
            let folder = u16le(&raw[8..]);
            if folder >= CONTINUED {
                return Err(Unsupported("a file continued in another cabinet".into()).into());
            }
            ensure!(
                usize::from(folder) < folders.len(),
                "a file in a missing folder"
            );
            entries.push(Entry {
                name: String::from_utf8_lossy(&name).into_owned(),
                size: u32le(&raw),
                offset: u32le(&raw[4..]),
                folder,
            });
        }
        entries.sort_by_key(|e| (e.folder, e.offset, e.size));

        let mut entries = entries.into_iter().peekable();
        for (index, folder) in folders.iter().enumerate() {
            let mut stream = FolderStream::new(cab, folder, data_reserve)?;
            while let Some(entry) = entries.next_if(|e| usize::from(e.folder) == index) {
                // Identical files may be stored once, with several names pointing at the data.
                let mut same = Vec::new();
                while let Some(twin) = entries.next_if(|e| {
                    e.folder == entry.folder && e.offset == entry.offset && e.size == entry.size
                }) {
                    same.push(twin.name);
                }
                if entry.size == 0 {
                    for name in std::iter::once(&entry.name).chain(&same) {
                        each(name, 0, &mut std::io::empty())?;
                    }
                    continue;
                }
                stream.skip_to(u64::from(entry.offset))?;
                let size = u64::from(entry.size);
                let mut data = (&mut stream).take(size);
                if same.is_empty() {
                    each(&entry.name, size, &mut data)?;
                    // Whatever `each` left unread.
                    std::io::copy(&mut data, &mut std::io::sink())?;
                } else {
                    let mut bytes = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
                    data.read_to_end(&mut bytes)?;
                    for name in std::iter::once(&entry.name).chain(&same) {
                        each(name, size, &mut bytes.as_slice())?;
                    }
                }
                ensure!(
                    stream.position == u64::from(entry.offset) + size,
                    "'{}' is cut short",
                    entry.name
                );
            }
        }
        Ok(())
    }

    enum Decoder {
        Stored,
        MsZip {
            inflate: flate2::Decompress,
            dictionary: Vec<u8>,
        },
        Lzx(Box<lzxd::Lzxd>),
    }

    /// A folder's decompressed data, block by block.
    struct FolderStream<'a, R> {
        cab: &'a mut R,
        decoder: Decoder,
        blocks_left: u16,
        data_reserve: i64,
        /// Where the next block starts in the cabinet.
        next_block: u64,
        block: Vec<u8>,
        in_block: usize,
        /// Decompressed bytes handed out so far.
        position: u64,
    }

    impl<'a, R: Read + Seek> FolderStream<'a, R> {
        fn new(cab: &'a mut R, folder: &Folder, data_reserve: i64) -> Result<Self> {
            let decoder = match folder.compression & 0x000F {
                0 => Decoder::Stored,
                1 => Decoder::MsZip {
                    inflate: flate2::Decompress::new(false),
                    dictionary: Vec::with_capacity(MSZIP_DICTIONARY),
                },
                3 => {
                    let window = match (folder.compression >> 8) & 0x1F {
                        15 => lzxd::WindowSize::KB32,
                        16 => lzxd::WindowSize::KB64,
                        17 => lzxd::WindowSize::KB128,
                        18 => lzxd::WindowSize::KB256,
                        19 => lzxd::WindowSize::KB512,
                        20 => lzxd::WindowSize::MB1,
                        21 => lzxd::WindowSize::MB2,
                        bits => bail!("an LZX window of 2^{bits} bytes"),
                    };
                    Decoder::Lzx(Box::new(lzxd::Lzxd::new(window)))
                }
                2 => return Err(Unsupported("Quantum compression".into()).into()),
                other => bail!("unknown cabinet compression {other}"),
            };
            Ok(Self {
                cab,
                decoder,
                blocks_left: folder.blocks,
                data_reserve,
                next_block: u64::from(folder.data_offset),
                block: Vec::new(),
                in_block: 0,
                position: 0,
            })
        }

        fn next_block(&mut self) -> Result<bool> {
            if self.blocks_left == 0 {
                return Ok(false);
            }
            self.blocks_left -= 1;
            self.cab.seek(SeekFrom::Start(self.next_block))?;
            let mut header = [0u8; 8];
            self.cab.read_exact(&mut header)?;
            let compressed = usize::from(u16le(&header[4..]));
            let uncompressed = usize::from(u16le(&header[6..]));
            self.cab.seek(SeekFrom::Current(self.data_reserve))?;
            let mut data = vec![0u8; compressed];
            self.cab.read_exact(&mut data)?;
            self.next_block = self.cab.stream_position()?;
            self.block = match &mut self.decoder {
                Decoder::Stored => data,
                Decoder::MsZip {
                    inflate,
                    dictionary,
                } => mszip(inflate, dictionary, &data, uncompressed)?,
                Decoder::Lzx(lzx) => lzx
                    .decompress_next(&data, uncompressed)
                    .map_err(|err| anyhow::anyhow!("LZX: {err}"))?
                    .to_vec(),
            };
            ensure!(
                self.block.len() == uncompressed,
                "a cabinet block decompressed to the wrong size"
            );
            self.in_block = 0;
            Ok(true)
        }

        /// Skips ahead to `offset` in the folder's data (files can leave gaps).
        fn skip_to(&mut self, offset: u64) -> Result<()> {
            ensure!(offset >= self.position, "cabinet files overlap");
            let gap = offset - self.position;
            std::io::copy(&mut self.take(gap), &mut std::io::sink())?;
            ensure!(self.position == offset, "a cabinet folder is cut short");
            Ok(())
        }
    }

    impl<R: Read + Seek> Read for FolderStream<'_, R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            while self.in_block == self.block.len() {
                if !self.next_block().map_err(std::io::Error::other)? {
                    return Ok(0);
                }
            }
            let n = buf.len().min(self.block.len() - self.in_block);
            buf[..n].copy_from_slice(&self.block[self.in_block..self.in_block + n]);
            self.in_block += n;
            self.position += n as u64;
            Ok(n)
        }
    }

    /// One MSZIP block: `CK`, then a deflate stream that may refer back to the previous 32 KiB.
    /// Feeding those back as a stored block first primes the window, with any deflate backend.
    fn mszip(
        inflate: &mut flate2::Decompress,
        dictionary: &mut Vec<u8>,
        data: &[u8],
        uncompressed: usize,
    ) -> Result<Vec<u8>> {
        ensure!(
            data.starts_with(b"CK"),
            "an MSZIP block without its signature"
        );
        inflate.reset(false);
        if !dictionary.is_empty() {
            let len = u16::try_from(dictionary.len()).expect("at most 32 KiB");
            let mut primer = Vec::with_capacity(dictionary.len() + 5);
            primer.push(0);
            primer.extend_from_slice(&len.to_le_bytes());
            primer.extend_from_slice(&(!len).to_le_bytes());
            primer.extend_from_slice(dictionary);
            let mut discard = Vec::with_capacity(dictionary.len());
            inflate.decompress_vec(&primer, &mut discard, flate2::FlushDecompress::Sync)?;
        }
        let mut out = Vec::with_capacity(uncompressed);
        inflate.decompress_vec(&data[2..], &mut out, flate2::FlushDecompress::Finish)?;
        let keep = out.len().min(MSZIP_DICTIONARY);
        let total = dictionary.len() + keep;
        if total > MSZIP_DICTIONARY {
            dictionary.drain(..total - MSZIP_DICTIONARY);
        }
        dictionary.extend_from_slice(&out[out.len() - keep..]);
        Ok(out)
    }

    fn u16le(b: &[u8]) -> u16 {
        u16::from_le_bytes([b[0], b[1]])
    }

    fn u32le(b: &[u8]) -> u32 {
        u32::from_le_bytes([b[0], b[1], b[2], b[3]])
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    /// Data that doesn't compress to nothing and repeats far apart, so MSZIP blocks refer back
    /// into earlier ones.
    fn data(seed: u8, len: usize) -> Vec<u8> {
        (0..len)
            .map(|i| {
                seed.wrapping_add(u8::try_from(i % 251).unwrap())
                    ^ u8::try_from(i / 7000 % 3).unwrap()
            })
            .collect()
    }

    /// A cabinet folder: its compression and its files' names and contents.
    type TestFolder<'a> = (::cab::CompressionType, Vec<(&'a str, Vec<u8>)>);

    fn build(folders: &[TestFolder<'_>]) -> Vec<u8> {
        let mut builder = ::cab::CabinetBuilder::new();
        for (compression, files) in folders {
            let folder = builder.add_folder(*compression);
            for (name, _) in files {
                folder.add_file(*name);
            }
        }
        let mut writer = builder.build(Cursor::new(Vec::new())).unwrap();
        for (_, files) in folders {
            for (_, bytes) in files {
                writer
                    .next_file()
                    .unwrap()
                    .unwrap()
                    .write_all(bytes)
                    .unwrap();
            }
        }
        assert!(writer.next_file().unwrap().is_none());
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn cabinets_read_front_to_back() {
        let folders = vec![
            (
                ::cab::CompressionType::None,
                vec![
                    ("a.txt", data(1, 10)),
                    ("empty", Vec::new()),
                    ("b.bin", data(2, 70_000)),
                ],
            ),
            (
                ::cab::CompressionType::MsZip,
                vec![
                    ("c.bin", data(3, 200_000)),
                    ("d.txt", b"hello".to_vec()),
                    ("e.bin", data(4, 40_000)),
                ],
            ),
        ];
        let bytes = build(&folders);
        let mut seen = Vec::new();
        cab::for_each_file(&mut Cursor::new(bytes), &mut |name, size, reader| {
            let mut got = Vec::new();
            // Read only some of one file: the rest must be skipped, not handed to the next.
            if name == "c.bin" {
                reader.take(1000).read_to_end(&mut got)?;
            } else {
                reader.read_to_end(&mut got)?;
            }
            assert_eq!(got.len() as u64, if name == "c.bin" { 1000 } else { size });
            seen.push((name.to_owned(), got));
            Ok(())
        })
        .unwrap();
        let expected: Vec<(String, Vec<u8>)> = folders
            .into_iter()
            .flat_map(|(_, files)| files)
            .map(|(name, mut bytes)| {
                if name == "c.bin" {
                    bytes.truncate(1000);
                }
                (name.to_owned(), bytes)
            })
            .collect();
        assert_eq!(seen, expected);
    }

    #[test]
    fn broken_cabinets_fail() {
        let mut bytes = build(&[(
            ::cab::CompressionType::MsZip,
            vec![("a.bin", data(5, 100_000))],
        )]);
        let mut none = |_: &str, _: u64, _: &mut dyn Read| Ok(());
        assert!(cab::for_each_file(&mut Cursor::new(b"MSCX".to_vec()), &mut none).is_err());
        let len = bytes.len();
        bytes.truncate(len - 100);
        assert!(cab::for_each_file(&mut Cursor::new(bytes), &mut none).is_err());
    }

    #[test]
    fn directories_resolve_to_their_source_names() {
        let dir = |parent: Option<&str>, name: &str| (parent.map(str::to_owned), name.to_owned());
        let dirs: HashMap<String, (Option<String>, String)> = [
            ("TARGETDIR", dir(None, "SourceDir")),
            ("ProgramFiles64Folder", dir(Some("TARGETDIR"), "Files")),
            ("INSTALLDIR", dir(Some("ProgramFiles64Folder"), "7-Zip")),
            ("Lang", dir(Some("INSTALLDIR"), "Lang")),
            ("Same", dir(Some("INSTALLDIR"), ".")),
            ("Prop", dir(Some("TARGETDIR"), "[ProductName]")),
            ("Loop", dir(Some("Loop2"), "a")),
            ("Loop2", dir(Some("Loop"), "b")),
        ]
        .into_iter()
        .map(|(id, d)| (id.to_owned(), d))
        .collect();
        let mut memo = HashMap::new();
        let mut path = |id: &str| resolve(&dirs, id, &mut memo, 0);
        assert_eq!(path("TARGETDIR").unwrap(), "");
        assert_eq!(path("Lang").unwrap(), "Files/7-Zip/Lang");
        assert_eq!(path("Same").unwrap(), "Files/7-Zip");
        assert!(path("Prop").unwrap_err().is::<Unsupported>());
        assert!(path("Loop").is_err());
        assert!(path("Missing").is_err());
        assert_eq!(long_name("PYTHON~1.EXE|python.exe"), "python.exe");
        assert_eq!(long_name("README.txt"), "README.txt");
    }

    /// A `File` row: key, component, file name, attributes and sequence.
    type TestFile<'a> = (&'a str, &'a str, &'a str, i32, i32);

    /// Writes an MSI with two directories (`App Dir` and `App Dir\bin`) and their components
    /// `Main` and `Tools`, the given files, and one cabinet: `#name` is embedded as a stream
    /// holding `cabinet`, any other name is only referenced (it goes next to the MSI).
    fn write_msi(path: &Path, files: &[TestFile<'_>], cabinet_name: &str, cabinet: &[u8]) {
        use msi::{Column, Insert, Value};
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
            .unwrap();
        let mut package = msi::Package::create(msi::PackageType::Installer, file).unwrap();
        package
            .summary_info_mut()
            .set_word_count(WORD_COUNT_COMPRESSED);
        let text = |s: &str| Value::from(s);
        package
            .create_table(
                "Directory",
                vec![
                    Column::build("Directory").primary_key().id_string(72),
                    Column::build("Directory_Parent").nullable().id_string(72),
                    Column::build("DefaultDir").text_string(255),
                ],
            )
            .unwrap();
        package
            .insert_rows(Insert::into("Directory").rows(vec![
                vec![text("TARGETDIR"), Value::Null, text("SourceDir")],
                vec![text("APP"), text("TARGETDIR"), text("APPDIR~1|App Dir")],
                vec![text("BIN"), text("APP"), text("bin")],
            ]))
            .unwrap();
        package
            .create_table(
                "Component",
                vec![
                    Column::build("Component").primary_key().id_string(72),
                    Column::build("Directory_").id_string(72),
                ],
            )
            .unwrap();
        package
            .insert_rows(Insert::into("Component").rows(vec![
                vec![text("Main"), text("APP")],
                vec![text("Tools"), text("BIN")],
            ]))
            .unwrap();
        package
            .create_table(
                "File",
                vec![
                    Column::build("File").primary_key().id_string(72),
                    Column::build("Component_").id_string(72),
                    Column::build("FileName").text_string(255),
                    Column::build("Attributes").nullable().int16(),
                    Column::build("Sequence").int16(),
                ],
            )
            .unwrap();
        package
            .insert_rows(
                Insert::into("File").rows(
                    files
                        .iter()
                        .map(|(key, component, name, attributes, sequence)| {
                            vec![
                                text(key),
                                text(component),
                                text(name),
                                Value::from(*attributes),
                                Value::from(*sequence),
                            ]
                        })
                        .collect(),
                ),
            )
            .unwrap();
        package
            .create_table(
                "Media",
                vec![
                    Column::build("DiskId").primary_key().int16(),
                    Column::build("Cabinet").nullable().string(255),
                ],
            )
            .unwrap();
        package
            .insert_rows(Insert::into("Media").row(vec![Value::from(1), text(cabinet_name)]))
            .unwrap();
        if let Some(stream) = cabinet_name.strip_prefix('#') {
            package
                .write_stream(stream)
                .unwrap()
                .write_all(cabinet)
                .unwrap();
        }
        package.flush().unwrap();
    }

    #[test]
    fn msis_unpack_their_files() {
        let dir = tempfile::tempdir().unwrap();
        let cabinet = build(&[(
            ::cab::CompressionType::MsZip,
            vec![
                ("readme", b"read me".to_vec()),
                ("tool32", data(6, 30_000)),
                ("tool64", data(7, 50_000)),
                ("empty", Vec::new()),
            ],
        )]);
        // tool32 and tool64 land on one path (names differ in case only): the later one stays.
        let files = [
            ("readme", "Main", "README~1.TXT|readme.txt", 0, 1),
            ("tool32", "Tools", "tool.exe", 0, 2),
            ("tool64", "Tools", "TOOL.EXE", 0, 3),
            ("empty", "Main", "empty.dat", 0, 4),
        ];
        let check = |out: &Path| {
            let app = out.join("App Dir");
            assert_eq!(std::fs::read(app.join("readme.txt")).unwrap(), b"read me");
            assert_eq!(
                std::fs::read(app.join(r"bin\tool.exe")).unwrap(),
                data(7, 50_000)
            );
            assert_eq!(std::fs::read(app.join("empty.dat")).unwrap(), b"");
        };

        let embedded = dir.path().join("embedded.msi");
        write_msi(&embedded, &files, "#data.cab", &cabinet);
        extract(&embedded, &dir.path().join("a")).unwrap();
        check(&dir.path().join("a"));

        let external = dir.path().join("external.msi");
        write_msi(&external, &files, "data1.cab", &[]);
        let missing = extract(&external, &dir.path().join("b")).unwrap_err();
        assert!(missing.is::<Unsupported>(), "{missing:#}");
        std::fs::write(dir.path().join("data1.cab"), &cabinet).unwrap();
        extract(&external, &dir.path().join("b")).unwrap();
        check(&dir.path().join("b"));
    }

    #[test]
    fn msis_extract_cant_handle_fail() {
        let dir = tempfile::tempdir().unwrap();
        let cabinet = build(&[(
            ::cab::CompressionType::None,
            vec![("readme", b"read me".to_vec())],
        )]);
        let fails = |name: &str, files: &[TestFile<'_>]| {
            let msi = dir.path().join(format!("{name}.msi"));
            write_msi(&msi, files, "#data.cab", &cabinet);
            extract(&msi, &dir.path().join(name)).unwrap_err()
        };

        let uncompressed = fails(
            "loose",
            &[("readme", "Main", "readme.txt", FILE_NONCOMPRESSED, 1)],
        );
        assert!(uncompressed.is::<Unsupported>(), "{uncompressed:#}");
        let unknown = fails("unknown", &[("readme", "Nowhere", "readme.txt", 0, 1)]);
        assert!(!unknown.is::<Unsupported>(), "{unknown:#}");
        assert!(format!("{unknown:#}").contains("Nowhere"), "{unknown:#}");
        let ghost = fails(
            "ghost",
            &[
                ("readme", "Main", "readme.txt", 0, 1),
                ("ghost", "Main", "ghost.txt", 0, 2),
            ],
        );
        // Perhaps on another disk: msiexec may know where, so it gets to try.
        assert!(ghost.is::<Unsupported>(), "{ghost:#}");
    }

    #[test]
    fn non_msi_files_fail() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("fake.msi");
        std::fs::write(&fake, b"not an msi").unwrap();
        assert!(extract(&fake, &dir.path().join("out")).is_err());
    }
}
