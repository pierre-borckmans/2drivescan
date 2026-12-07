//! Saves scans to disk and loads them again.
//!
//! File layout:
//!
//! ```text
//! "2DSCAN" u16-version  u32 header-length  header   (little endian, uncompressed)
//! LZ4 frame: one record per node in pre-order (parents before children)
//! ```
//!
//! The header holds the summary shown in lists (root, time, totals), so saved
//! scans can be listed without reading the tree. Records store a folder's own
//! size only; totals, file counts and per-type sums are recomputed on load.
//! Hidden space is not stored: it depends on the volume at the time it is
//! shown.
//!
//! Version 2 (2DriveScan 0.5) adds the modification time of every file and,
//! at the end of the header, flags and the folders the scan excluded.
//! Version 1 files still load; their files have no dates.
//!
//! Since 2DriveScan 0.6 a version 2 header may end with where the file
//! system's change history stood when the scan started (flag
//! `HEADER_HISTORY`): the event id and the volume UUIDs. Readers that do not
//! know it ignore those trailing bytes, so the version number stays 2.
//!
//! Since 2DriveScan 0.6 the LZ4 frame may also end with the clone
//! information of files (APFS, flag `HEADER_CLONES`), after the last node
//! record: a count, then per file its record number (as the difference with
//! the previous one), shared bytes, clone id, logical length, and its mark
//! (low bits: 0 none, 1 exact clone of the record number that follows, 2
//! original of the number of clones that follows; bit 0x80: all blocks
//! shared). Older readers stop after the last record and never see it.
//!
//! Since 2DriveScan 0.6 the clone information may be followed by where clones
//! share blocks (flag `HEADER_SHARING`, see `sharing.rs`): a count of sets,
//! per set its bytes, its number of files and their record numbers
//! (ascending, each as the difference with the previous one); then the
//! clone ids of exact clones whose blocks were mapped (a count, then the
//! ids); then the record numbers of files that could not be mapped (a count,
//! then ascending differences). Without it, changed clones are estimated.

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::category::{Category, CATEGORY_COUNT};
use crate::history::HistoryMark;
use crate::sharing::{SharedSet, Sharing};
use crate::tree::{dominant, CloneInfo, CloneMark, IdMap, Kind, Node, NodeId, Tree, NO_PARENT};

const MAGIC: &[u8; 6] = b"2DSCAN";
const VERSION: u16 = 2;
const OLDEST_VERSION: u16 = 1;

const HEADER_FILE_DATES: u8 = 1;
const HEADER_HISTORY: u8 = 2;
const HEADER_CLONES: u8 = 4;
const HEADER_CLONE_AWARE: u8 = 8;
const HEADER_SHARING: u8 = 16;
const CLONE_ALL: u8 = 0x80;

const FLAG_UNREADABLE: u8 = 1;
const FLAG_COMPLETE: u8 = 2;

/// Summary of a saved scan.
#[derive(Clone, Debug, Serialize)]
pub struct SavedScan {
    pub root_path: String,
    /// When the scan started, in milliseconds since the Unix epoch.
    pub scanned_at_ms: i64,
    pub elapsed_ms: u64,
    pub complete: bool,
    /// Size on disk: blocks clones share count once; hidden space left out.
    pub size: u64,
    pub files: u64,
    pub dirs: u64,
    pub unreadable: u64,
    /// Number of stored nodes.
    pub nodes: u64,
    /// Files carry modification times (version 2).
    #[serde(skip)]
    pub file_dates: bool,
    /// Folders the scan excluded (version 2).
    #[serde(skip)]
    pub excluded: Vec<String>,
    /// Where the change history stood when the scan started.
    #[serde(skip)]
    pub history: Option<HistoryMark>,
    /// The file ends with clone information.
    #[serde(skip)]
    pub clones: bool,
    /// The scan looked for clones (files without clone information have none).
    #[serde(skip)]
    pub clone_aware: bool,
    /// The clone information is followed by where clones share blocks.
    #[serde(skip)]
    pub sharing: bool,
}

fn kind_code(kind: Kind) -> u8 {
    match kind {
        Kind::Dir => 0,
        Kind::File => 1,
        Kind::Link => 2,
        Kind::Other => 3,
        Kind::Hidden => 4,
    }
}

fn kind_from(code: u8) -> io::Result<Kind> {
    Ok(match code {
        0 => Kind::Dir,
        1 => Kind::File,
        2 => Kind::Link,
        3 => Kind::Other,
        _ => return Err(bad("unknown node kind")),
    })
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

fn write_varint(w: &mut impl Write, mut v: u64) -> io::Result<()> {
    let mut buf = [0u8; 10];
    let mut i = 0;
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            buf[i] = byte;
            i += 1;
            break;
        }
        buf[i] = byte | 0x80;
        i += 1;
    }
    w.write_all(&buf[..i])
}

fn read_varint(r: &mut impl Read) -> io::Result<u64> {
    let mut v = 0u64;
    let mut shift = 0;
    loop {
        let mut b = [0u8; 1];
        r.read_exact(&mut b)?;
        if shift >= 64 {
            return Err(bad("varint too long"));
        }
        v |= ((b[0] & 0x7f) as u64) << shift;
        if b[0] & 0x80 == 0 {
            return Ok(v);
        }
        shift += 7;
    }
}

fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

fn unzigzag(v: u64) -> i64 {
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}

fn write_str(w: &mut impl Write, s: &str) -> io::Result<()> {
    write_varint(w, s.len() as u64)?;
    w.write_all(s.as_bytes())
}

fn read_str(r: &mut impl Read, max: u64) -> io::Result<Box<str>> {
    read_str_with(r, max, &mut Vec::new())
}

/// [`read_str`] with a reusable buffer, so each string allocates only once.
fn read_str_with(r: &mut impl Read, max: u64, buf: &mut Vec<u8>) -> io::Result<Box<str>> {
    let len = read_varint(r)?;
    if len > max {
        return Err(bad("string too long"));
    }
    buf.clear();
    buf.resize(len as usize, 0);
    r.read_exact(buf)?;
    Ok(match std::str::from_utf8(buf) {
        Ok(s) => s.into(),
        Err(_) => String::from_utf8_lossy(buf).into(),
    })
}

fn encode_header(s: &SavedScan, version: u16) -> io::Result<Vec<u8>> {
    let mut h = Vec::new();
    write_str(&mut h, &s.root_path)?;
    h.write_all(&s.scanned_at_ms.to_le_bytes())?;
    h.write_all(&s.elapsed_ms.to_le_bytes())?;
    h.push(s.complete as u8);
    for v in [s.size, s.files, s.dirs, s.unreadable, s.nodes] {
        h.write_all(&v.to_le_bytes())?;
    }
    if version < 2 {
        return Ok(h);
    }
    // Version 2 additions; older readers ignore trailing header bytes.
    let mut flags = if s.file_dates { HEADER_FILE_DATES } else { 0 };
    if s.history.is_some() {
        flags |= HEADER_HISTORY;
    }
    if s.clones {
        flags |= HEADER_CLONES;
    }
    if s.clone_aware {
        flags |= HEADER_CLONE_AWARE;
    }
    if s.sharing {
        flags |= HEADER_SHARING;
    }
    h.push(flags);
    write_varint(&mut h, s.excluded.len() as u64)?;
    for e in &s.excluded {
        write_str(&mut h, e)?;
    }
    if let Some(mark) = &s.history {
        h.write_all(&mark.event_id.to_le_bytes())?;
        write_varint(&mut h, mark.volumes.len() as u64)?;
        for v in &mark.volumes {
            h.write_all(v)?;
        }
    }
    Ok(h)
}

fn decode_header(h: &[u8]) -> io::Result<SavedScan> {
    let mut r = h;
    let root_path = read_str(&mut r, 64 * 1024)?.into_string();
    let mut b8 = [0u8; 8];
    let mut next_u64 = |r: &mut &[u8]| -> io::Result<u64> {
        r.read_exact(&mut b8)?;
        Ok(u64::from_le_bytes(b8))
    };
    let scanned_at_ms = next_u64(&mut r)? as i64;
    let elapsed_ms = next_u64(&mut r)?;
    let mut flag = [0u8; 1];
    r.read_exact(&mut flag)?;
    let mut summary = SavedScan {
        root_path,
        scanned_at_ms,
        elapsed_ms,
        complete: flag[0] != 0,
        size: next_u64(&mut r)?,
        files: next_u64(&mut r)?,
        dirs: next_u64(&mut r)?,
        unreadable: next_u64(&mut r)?,
        nodes: next_u64(&mut r)?,
        file_dates: false,
        excluded: Vec::new(),
        history: None,
        clones: false,
        clone_aware: false,
        sharing: false,
    };
    // Version 2 additions (absent in version 1 headers).
    if !r.is_empty() {
        r.read_exact(&mut flag)?;
        summary.file_dates = flag[0] & HEADER_FILE_DATES != 0;
        summary.clones = flag[0] & HEADER_CLONES != 0;
        summary.clone_aware = flag[0] & HEADER_CLONE_AWARE != 0;
        summary.sharing = summary.clones && flag[0] & HEADER_SHARING != 0;
        let count = read_varint(&mut r)?;
        if count > 10_000 {
            return Err(bad("too many excluded folders"));
        }
        for _ in 0..count {
            summary
                .excluded
                .push(read_str(&mut r, 64 * 1024)?.into_string());
        }
        if flag[0] & HEADER_HISTORY != 0 {
            r.read_exact(&mut b8)?;
            let event_id = u64::from_le_bytes(b8);
            let count = read_varint(&mut r)?;
            if count > 64 {
                return Err(bad("too many volumes"));
            }
            let mut volumes = Vec::with_capacity(count as usize);
            for _ in 0..count {
                let mut uuid = [0u8; 16];
                r.read_exact(&mut uuid)?;
                volumes.push(uuid);
            }
            summary.history = Some(HistoryMark { event_id, volumes });
        }
    }
    Ok(summary)
}

/// Live (not removed, not hidden-space) children of a node.
fn stored_children<'a>(tree: &'a Tree, id: NodeId) -> impl Iterator<Item = NodeId> + 'a {
    tree.raw(id).children.iter().copied().filter(move |&c| {
        let n = tree.raw(c);
        !n.removed && n.kind != Kind::Hidden
    })
}

/// Writes `tree` to `path` (atomically, through a temporary file).
pub fn save(tree: &Tree, path: &Path, elapsed_ms: u64) -> io::Result<SavedScan> {
    write(tree, path, elapsed_ms, VERSION)
}

fn write(tree: &Tree, path: &Path, elapsed_ms: u64, version: u16) -> io::Result<SavedScan> {
    let stats = tree.stats();
    let mut count = 0u64;
    let mut stack = vec![tree.root()];
    while let Some(id) = stack.pop() {
        count += 1;
        stack.extend(stored_children(tree, id));
    }
    let summary = SavedScan {
        root_path: stats.root_path.clone(),
        scanned_at_ms: stats.scanned_at_ms,
        elapsed_ms,
        complete: stats.complete,
        // On disk: blocks that clones share count once, as the chart shows.
        size: stats
            .size
            .saturating_sub(stats.overlap)
            .saturating_sub(stats.hidden),
        files: stats.files,
        dirs: stats.dirs,
        unreadable: stats.unreadable,
        nodes: count,
        file_dates: tree.has_file_dates() && version >= 2,
        excluded: tree
            .excluded()
            .iter()
            .map(|p| p.display().to_string())
            .collect(),
        history: tree.history().cloned().filter(|_| version >= 2),
        clones: version >= 2 && !tree.clone_entries().is_empty(),
        clone_aware: version >= 2 && tree.is_clone_aware(),
        sharing: false,
    };
    let summary = SavedScan {
        sharing: summary.clones && tree.sharing().is_some(),
        ..summary
    };

    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    {
        let mut out = BufWriter::new(File::create(&tmp)?);
        let header = encode_header(&summary, version)?;
        out.write_all(MAGIC)?;
        out.write_all(&version.to_le_bytes())?;
        out.write_all(&(header.len() as u32).to_le_bytes())?;
        out.write_all(&header)?;
        out.write_all(&tree.scanned_at().to_le_bytes())?;

        let mut body = lz4_flex::frame::FrameEncoder::new(out);
        let clones = tree.clone_entries();
        // Record numbers of the files with clone information.
        let mut record_of: IdMap<u32> = IdMap::default();
        let mut record = 0u32;
        let mut stack = vec![tree.root()];
        while let Some(id) = stack.pop() {
            if summary.clones && clones.contains_key(&id) {
                record_of.insert(id, record);
            }
            record += 1;
            let n = tree.raw(id);
            let children: Vec<NodeId> = stored_children(tree, id).collect();
            let mut flags = 0u8;
            if n.unreadable {
                flags |= FLAG_UNREADABLE;
            }
            if n.complete {
                flags |= FLAG_COMPLETE;
            }
            body.write_all(&[kind_code(n.kind), flags, n.category as u8])?;
            write_str(&mut body, if id == tree.root() { "" } else { &n.name })?;
            if n.kind == Kind::Dir {
                let below: u64 = n.children.iter().map(|&c| tree.raw(c).size).sum();
                write_varint(&mut body, n.size.saturating_sub(below))?;
                write_varint(&mut body, zigzag(n.mtime))?;
                write_varint(&mut body, children.len() as u64)?;
            } else {
                write_varint(&mut body, n.size)?;
                if version >= 2 {
                    write_varint(&mut body, zigzag(n.mtime))?;
                }
            }
            // Pre-order: push in reverse so the largest child is written first.
            stack.extend(children.into_iter().rev());
        }
        if summary.clones {
            write_clones(&mut body, clones, &record_of)?;
        }
        if let (true, Some(sharing)) = (summary.sharing, tree.sharing()) {
            write_sharing(&mut body, sharing, &record_of)?;
        }
        let mut out = body.finish().map_err(io::Error::other)?;
        out.flush()?;
        out.get_ref().sync_all()?;
    }
    fs::rename(&tmp, path)?;
    Ok(summary)
}

fn write_clones(
    w: &mut impl Write,
    clones: &IdMap<CloneInfo>,
    record_of: &IdMap<u32>,
) -> io::Result<()> {
    let mut entries: Vec<(u32, CloneInfo)> = record_of
        .iter()
        .filter_map(|(id, &r)| Some((r, *clones.get(id)?)))
        .collect();
    entries.sort_unstable_by_key(|&(r, _)| r);
    write_varint(w, entries.len() as u64)?;
    let mut last = 0u32;
    for (r, info) in entries {
        write_varint(w, (r - last) as u64)?;
        last = r;
        write_varint(w, info.shared)?;
        write_varint(w, info.id)?;
        write_varint(w, info.len)?;
        let all = if info.all { CLONE_ALL } else { 0 };
        match info.mark {
            CloneMark::Of(k) => match record_of.get(&k) {
                Some(&kr) => {
                    w.write_all(&[1 | all])?;
                    write_varint(w, kr as u64)?;
                }
                None => w.write_all(&[all])?,
            },
            CloneMark::Copies(n) => {
                w.write_all(&[2 | all])?;
                write_varint(w, n as u64)?;
            }
            CloneMark::None => w.write_all(&[all])?,
        }
    }
    Ok(())
}

/// Writes ascending record numbers as differences.
fn write_records(w: &mut impl Write, mut records: Vec<u32>) -> io::Result<()> {
    records.sort_unstable();
    records.dedup();
    write_varint(w, records.len() as u64)?;
    let mut last = 0u32;
    for r in records {
        write_varint(w, (r - last) as u64)?;
        last = r;
    }
    Ok(())
}

/// Reads what [`write_records`] wrote; numbers that are not files of the
/// tree are left out.
fn read_records(r: &mut impl Read, nodes: &[Node]) -> io::Result<Vec<NodeId>> {
    let count = read_varint(r)?;
    if count > nodes.len() as u64 {
        return Err(bad("too many records"));
    }
    let mut out = Vec::with_capacity(count as usize);
    let mut record = 0u64;
    for _ in 0..count {
        record = record.saturating_add(read_varint(r)?);
        if (record as usize) < nodes.len() && nodes[record as usize].kind != Kind::Dir {
            out.push(record as NodeId);
        }
    }
    Ok(out)
}

fn write_sharing(w: &mut impl Write, sharing: &Sharing, record_of: &IdMap<u32>) -> io::Result<()> {
    let sets: Vec<(Vec<u32>, u64)> = sharing
        .sets
        .iter()
        .map(|s| {
            let records = s.members.iter().filter_map(|m| record_of.get(m).copied());
            (records.collect::<Vec<u32>>(), s.bytes)
        })
        .filter(|(records, _)| records.len() > 1)
        .collect();
    write_varint(w, sets.len() as u64)?;
    for (records, bytes) in sets {
        write_varint(w, bytes)?;
        write_records(w, records)?;
    }
    let mut ids: Vec<u64> = sharing.mapped_ids.iter().copied().collect();
    ids.sort_unstable();
    write_varint(w, ids.len() as u64)?;
    for id in ids {
        write_varint(w, id)?;
    }
    let failed = sharing
        .failed
        .iter()
        .filter_map(|f| record_of.get(f).copied());
    write_records(w, failed.collect())
}

fn read_sharing(r: &mut impl Read, nodes: &[Node]) -> io::Result<Sharing> {
    let count = read_varint(r)?;
    if count > nodes.len() as u64 {
        return Err(bad("too many sets of clones"));
    }
    let mut sharing = Sharing::default();
    for _ in 0..count {
        let bytes = read_varint(r)?;
        let members = read_records(r, nodes)?;
        if members.len() > 1 {
            sharing.sets.push(SharedSet {
                members: members.into_boxed_slice(),
                bytes,
            });
        }
    }
    let ids = read_varint(r)?;
    if ids > nodes.len() as u64 {
        return Err(bad("too many clone ids"));
    }
    for _ in 0..ids {
        sharing.mapped_ids.insert(read_varint(r)?);
    }
    sharing.failed = read_records(r, nodes)?;
    Ok(sharing)
}

/// Reads the clone information written by [`write_clones`]. Entries that do
/// not fit the tree are skipped.
fn read_clones(r: &mut impl Read, nodes: &[Node]) -> io::Result<IdMap<CloneInfo>> {
    let count = read_varint(r)?;
    if count > nodes.len() as u64 {
        return Err(bad("too many clone records"));
    }
    let mut out = IdMap::default();
    out.reserve(count as usize);
    let mut record = 0u64;
    let fits = |r: u64| (r as usize) < nodes.len() && nodes[r as usize].kind != Kind::Dir;
    for _ in 0..count {
        record += read_varint(r)?;
        let shared = read_varint(r)?;
        let id = read_varint(r)?;
        let len = read_varint(r)?;
        let mut kind = [0u8; 1];
        r.read_exact(&mut kind)?;
        let all = kind[0] & CLONE_ALL != 0;
        let mark = match kind[0] & !CLONE_ALL {
            0 => CloneMark::None,
            1 => {
                let k = read_varint(r)?;
                if !fits(k) {
                    continue;
                }
                CloneMark::Of(k as NodeId)
            }
            2 => CloneMark::Copies(read_varint(r)?.min(u32::MAX as u64) as u32),
            _ => return Err(bad("unknown clone mark")),
        };
        if fits(record) {
            let shared = shared.min(nodes[record as usize].size);
            out.insert(
                record as NodeId,
                CloneInfo {
                    shared,
                    mark,
                    id,
                    len,
                    all,
                },
            );
        }
    }
    Ok(out)
}

fn open_checked(path: &Path) -> io::Result<(BufReader<File>, SavedScan, u16)> {
    let mut r = BufReader::new(File::open(path)?);
    let mut magic = [0u8; 6];
    r.read_exact(&mut magic)?;
    if &magic != MAGIC {
        return Err(bad("not a 2DriveScan scan file"));
    }
    let mut v = [0u8; 2];
    r.read_exact(&mut v)?;
    let version = u16::from_le_bytes(v);
    if !(OLDEST_VERSION..=VERSION).contains(&version) {
        return Err(bad("unsupported scan file version"));
    }
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > 1024 * 1024 {
        return Err(bad("header too large"));
    }
    let mut header = vec![0u8; len];
    r.read_exact(&mut header)?;
    Ok((r, decode_header(&header)?, version))
}

/// Reads only the summary of a saved scan.
pub fn read_summary(path: &Path) -> io::Result<SavedScan> {
    open_checked(path).map(|(_, s, _)| s)
}

/// Decompressed bytes parsed at a time. Tests use a tiny buffer so that
/// records cut off at its end (the slow path) are covered.
const LOAD_BUFFER: usize = if cfg!(test) { 61 } else { 256 * 1024 };

/// One node as stored.
struct Record {
    head: [u8; 3],
    kind: Kind,
    name: Box<str>,
    size: u64,
    mtime: i64,
    child_count: u64,
}

fn read_record(r: &mut impl Read, version: u16, name_buf: &mut Vec<u8>) -> io::Result<Record> {
    let mut head = [0u8; 3];
    r.read_exact(&mut head)?;
    let kind = kind_from(head[0])?;
    let name = read_str_with(r, 64 * 1024, name_buf)?;
    let size = read_varint(r)?;
    let (mtime, child_count) = if kind == Kind::Dir {
        (unzigzag(read_varint(r)?), read_varint(r)?)
    } else if version >= 2 {
        (unzigzag(read_varint(r)?), 0)
    } else {
        (0, 0)
    };
    Ok(Record {
        head,
        kind,
        name,
        size,
        mtime,
        child_count,
    })
}

/// Loads a saved scan.
pub fn load(path: &Path) -> io::Result<Tree> {
    let (mut r, summary, version) = open_checked(path)?;
    let mut ts = [0u8; 8];
    r.read_exact(&mut ts)?;
    let scanned_at = i64::from_le_bytes(ts);
    let mut body = BufReader::with_capacity(LOAD_BUFFER, lz4_flex::frame::FrameDecoder::new(r));
    let mut name_buf = Vec::new();

    let capacity = summary.nodes.min(50_000_000) as usize;
    let mut nodes: Vec<Node> = Vec::with_capacity(capacity);
    // (node, children still to read)
    let mut open: Vec<(NodeId, u64)> = Vec::new();
    loop {
        let parent = match open.last_mut() {
            Some((id, left)) if *left > 0 => {
                *left -= 1;
                *id
            }
            Some(_) => {
                open.pop();
                continue;
            }
            None if nodes.is_empty() => NO_PARENT,
            None => break,
        };
        // Parse straight from the decoder's buffer; a record cut off at the
        // end of the buffer is read again through the stream.
        let fast = {
            let avail = body.fill_buf()?;
            let mut rest = avail;
            read_record(&mut rest, version, &mut name_buf)
                .map(|rec| (rec, avail.len() - rest.len()))
        };
        let Record {
            head,
            kind,
            name,
            size,
            mtime,
            child_count,
        } = match fast {
            Ok((rec, used)) => {
                body.consume(used);
                rec
            }
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                read_record(&mut body, version, &mut name_buf)?
            }
            Err(e) => return Err(e),
        };
        let id = nodes.len() as NodeId;
        if id == NO_PARENT {
            return Err(bad("too many nodes"));
        }
        nodes.push(Node {
            name,
            size,
            items: if kind == Kind::Dir { 0 } else { 1 },
            parent,
            kind,
            category: Category::from_index(head[2] as usize),
            unreadable: head[1] & FLAG_UNREADABLE != 0,
            removed: false,
            complete: head[1] & FLAG_COMPLETE != 0,
            mtime,
            // The count comes from the file: only a hint, capped.
            children: Vec::with_capacity(child_count.min(4096) as usize),
            cats: (kind == Kind::Dir).then(|| Box::new([0u64; CATEGORY_COUNT])),
        });
        if parent != NO_PARENT {
            nodes[parent as usize].children.push(id);
        }
        if kind == Kind::Dir && child_count > 0 {
            open.push((id, child_count));
        }
    }
    if nodes.is_empty() || nodes[0].kind != Kind::Dir {
        return Err(bad("empty scan file"));
    }
    let clones = if summary.clones {
        read_clones(&mut body, &nodes)?
    } else {
        IdMap::default()
    };
    let sharing = if summary.sharing {
        Some(read_sharing(&mut body, &nodes)?)
    } else {
        None
    };

    // Totals bottom-up: in pre-order every node comes after its parent.
    for i in (1..nodes.len()).rev() {
        let (size, items, kind, category) = {
            let n = &nodes[i];
            (n.size, n.items, n.kind, n.category)
        };
        let child_cats = (kind == Kind::Dir).then(|| *nodes[i].cats.as_deref().unwrap());
        if kind == Kind::Dir {
            let n = &mut nodes[i];
            n.category = dominant(n.cats.as_deref().unwrap());
        }
        let p = nodes[i].parent as usize;
        let parent = &mut nodes[p];
        parent.size += size;
        parent.items += items;
        let pc = parent.cats.as_deref_mut().expect("parents are folders");
        match child_cats {
            Some(c) => pc.iter_mut().zip(c.iter()).for_each(|(d, s)| *d += *s),
            None => pc[category.index()] += size,
        }
    }
    let root_cats = *nodes[0].cats.as_deref().unwrap();
    nodes[0].category = dominant(&root_cats);

    let unreadable = summary.unreadable;
    let excluded = summary.excluded.iter().map(PathBuf::from).collect();
    Ok(Tree::from_nodes(
        PathBuf::from(summary.root_path),
        nodes,
        unreadable,
        scanned_at,
        summary.complete,
    )
    .with_meta(summary.file_dates, excluded)
    .with_history(summary.history)
    .with_clone_aware(summary.clone_aware)
    .with_clone_data(clones, sharing))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Writes a scan in an older format, for compatibility tests.
    pub(crate) fn save_version(tree: &Tree, path: &Path, version: u16) -> io::Result<SavedScan> {
        write(tree, path, 0, version)
    }

    #[test]
    fn varints_and_zigzag_roundtrip() {
        for v in [0u64, 1, 127, 128, 300, u32::MAX as u64, u64::MAX] {
            let mut buf = Vec::new();
            write_varint(&mut buf, v).unwrap();
            assert_eq!(read_varint(&mut buf.as_slice()).unwrap(), v);
        }
        for v in [0i64, 1, -1, 1_700_000_000_000_000_000, i64::MIN, i64::MAX] {
            assert_eq!(unzigzag(zigzag(v)), v);
        }
    }
}
