//! Reads and writes Finder `.DS_Store` files.
//!
//! The file is a buddy allocator holding a B-tree of records. Writing uses the
//! same block layout Finder does for a small folder: the allocator root block,
//! the `DSDB` tree header and one leaf node.

use anyhow::{Context, Result, bail, ensure};

#[derive(Clone, Debug, PartialEq)]
pub enum Data {
    Bool(bool),
    Long(u32),
    Shor(u16),
    Type([u8; 4]),
    Blob(Vec<u8>),
    Ustr(String),
    Comp(u64),
    Dutc(u64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub name: String,
    pub code: [u8; 4],
    pub data: Data,
}

impl Record {
    pub fn new(name: &str, code: &[u8; 4], data: Data) -> Self {
        Self { name: name.into(), code: *code, data }
    }

    /// An icon position in Finder's `Iloc` format.
    pub fn icon_location(name: &str, (x, y): (u32, u32)) -> Self {
        let mut blob = Vec::with_capacity(16);
        for value in [x, y, 0xFFFF_FFFF, 0xFFFF_0000] {
            blob.extend(value.to_be_bytes());
        }
        Self::new(name, b"Iloc", Data::Blob(blob))
    }

    /// A blob holding a binary property list, such as `bwsp` or `icvp`.
    pub fn plist(name: &str, code: &[u8; 4], value: &plist::Value) -> Result<Self> {
        let mut blob = Vec::new();
        value.to_writer_binary(&mut blob)?;
        Ok(Self::new(name, code, Data::Blob(blob)))
    }
}

pub fn find<'a>(records: &'a [Record], name: &str, code: &[u8; 4]) -> Option<&'a Data> {
    records.iter().find(|record| record.name == name && &record.code == code).map(|record| &record.data)
}

pub fn icon_location(records: &[Record], name: &str) -> Option<(u32, u32)> {
    match find(records, name, b"Iloc")? {
        Data::Blob(blob) if blob.len() >= 8 => Some((
            u32::from_be_bytes(blob[0..4].try_into().ok()?),
            u32::from_be_bytes(blob[4..8].try_into().ok()?),
        )),
        _ => None,
    }
}

pub fn plist(records: &[Record], name: &str, code: &[u8; 4]) -> Result<plist::Dictionary> {
    let Some(Data::Blob(blob)) = find(records, name, code) else {
        bail!("{name} has no {} property list", String::from_utf8_lossy(code));
    };
    plist::Value::from_reader(std::io::Cursor::new(blob))?
        .into_dictionary()
        .context("Finder settings are not a dictionary")
}

// Allocator offsets; the file stores each one 4 bytes further in.
const ROOT_OFFSET: u32 = 0x1000;
const ROOT_LOG: u32 = 11;
const DSDB_OFFSET: u32 = 0x40;
const DSDB_LOG: u32 = 5;
const LEAF_OFFSET: u32 = 0x2000;
const LEAF_LOG: u32 = 12;
const HEADER_LOG: u32 = 5;
const PAGE_SIZE: u32 = 0x1000;
// Unused header bytes, copied from Finder.
const HEADER_TAIL: [u8; 16] = [0, 0, 0x10, 0x0C, 0, 0, 0, 0x87, 0, 0, 0x20, 0x0B, 0, 0, 0, 0];

fn put(out: &mut Vec<u8>, value: u32) {
    out.extend(value.to_be_bytes());
}

fn put_utf16(out: &mut Vec<u8>, text: &str) {
    let units: Vec<u16> = text.encode_utf16().collect();
    put(out, units.len() as u32);
    for unit in units {
        out.extend(unit.to_be_bytes());
    }
}

fn write_record(out: &mut Vec<u8>, record: &Record) {
    put_utf16(out, &record.name);
    out.extend(record.code);
    match &record.data {
        Data::Bool(value) => {
            out.extend(b"bool");
            out.push(u8::from(*value));
        }
        Data::Long(value) => {
            out.extend(b"long");
            put(out, *value);
        }
        Data::Shor(value) => {
            out.extend(b"shor");
            put(out, u32::from(*value));
        }
        Data::Type(value) => {
            out.extend(b"type");
            out.extend(value);
        }
        Data::Blob(value) => {
            out.extend(b"blob");
            put(out, value.len() as u32);
            out.extend(value);
        }
        Data::Ustr(value) => {
            out.extend(b"ustr");
            put_utf16(out, value);
        }
        Data::Comp(value) | Data::Dutc(value) => {
            out.extend(if matches!(record.data, Data::Comp(_)) { b"comp" } else { b"dutc" });
            out.extend(value.to_be_bytes());
        }
    }
}

/// Collects the free buddy blocks of the 2^31 byte address space, given the
/// allocated blocks as (offset, log2 size).
fn free_lists(used: &[(u32, u32)]) -> Vec<Vec<u32>> {
    fn visit(offset: u64, log: u32, used: &[(u32, u32)], lists: &mut [Vec<u32>]) {
        if used.iter().any(|&(o, l)| u64::from(o) == offset && l == log) {
            return;
        }
        let end = offset + (1 << log);
        if !used.iter().any(|&(o, _)| (offset..end).contains(&u64::from(o))) {
            lists[log as usize].push(offset as u32);
            return;
        }
        visit(offset, log - 1, used, lists);
        visit(offset + (1 << (log - 1)), log - 1, used, lists);
    }
    let mut lists = vec![Vec::new(); 32];
    visit(0, 31, used, &mut lists);
    lists
}

/// Serialises records into a complete `.DS_Store` file.
pub fn encode(mut records: Vec<Record>) -> Result<Vec<u8>> {
    // Finder looks records up by binary search on a case-insensitive name.
    records.sort_by_key(|record| (record.name.to_lowercase(), record.code));

    let mut leaf = Vec::new();
    put(&mut leaf, 0); // no rightmost child: this node is a leaf
    put(&mut leaf, records.len() as u32);
    for record in &records {
        write_record(&mut leaf, record);
    }
    ensure!(leaf.len() <= 1 << LEAF_LOG, "Finder settings do not fit in one B-tree node");

    let mut dsdb = Vec::new();
    for value in [2, 0, records.len() as u32, 1, PAGE_SIZE] {
        put(&mut dsdb, value); // root node block, levels, records, nodes, page size
    }

    let blocks = [(ROOT_OFFSET, ROOT_LOG), (DSDB_OFFSET, DSDB_LOG), (LEAF_OFFSET, LEAF_LOG)];
    let mut root = Vec::new();
    put(&mut root, blocks.len() as u32);
    put(&mut root, 0);
    for slot in 0..256 {
        put(&mut root, blocks.get(slot).map_or(0, |&(offset, log)| offset | log));
    }
    put(&mut root, 1);
    root.push(4);
    root.extend(b"DSDB");
    put(&mut root, 1); // block 1 holds the tree header
    let mut used = vec![(0, HEADER_LOG)];
    used.extend(blocks);
    for list in free_lists(&used) {
        put(&mut root, list.len() as u32);
        for offset in list {
            put(&mut root, offset);
        }
    }
    ensure!(root.len() <= 1 << ROOT_LOG, "Allocator root block overflowed");

    let mut file = vec![0; 4 + (LEAF_OFFSET as usize) + (1 << LEAF_LOG)];
    let mut header = Vec::new();
    put(&mut header, 1);
    header.extend(b"Bud1");
    for value in [ROOT_OFFSET, 1 << ROOT_LOG, ROOT_OFFSET] {
        put(&mut header, value);
    }
    header.extend(HEADER_TAIL);
    file[..header.len()].copy_from_slice(&header);
    for (offset, block) in [(ROOT_OFFSET, &root), (DSDB_OFFSET, &dsdb), (LEAF_OFFSET, &leaf)] {
        let start = 4 + offset as usize;
        file[start..start + block.len()].copy_from_slice(block);
    }
    Ok(file)
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn at(bytes: &'a [u8], offset: u32) -> Self {
        Self { bytes, at: 4 + offset as usize }
    }

    fn take(&mut self, length: usize) -> Result<&'a [u8]> {
        let end = self.at.checked_add(length).filter(|&end| end <= self.bytes.len());
        let slice = self.bytes.get(self.at..end.context("Truncated .DS_Store")?).context("Truncated .DS_Store")?;
        self.at += length;
        Ok(slice)
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into()?))
    }

    fn code(&mut self) -> Result<[u8; 4]> {
        Ok(self.take(4)?.try_into()?)
    }

    fn utf16(&mut self) -> Result<String> {
        let length = self.u32()? as usize;
        let units: Vec<u16> =
            self.take(length * 2)?.as_chunks::<2>().0.iter().map(|&pair| u16::from_be_bytes(pair)).collect();
        Ok(String::from_utf16(&units)?)
    }

    fn record(&mut self) -> Result<Record> {
        let name = self.utf16()?;
        let code = self.code()?;
        let data = match &self.code()? {
            b"bool" => Data::Bool(self.take(1)?[0] != 0),
            b"long" => Data::Long(self.u32()?),
            b"shor" => Data::Shor(self.u32()? as u16),
            b"type" => Data::Type(self.code()?),
            b"blob" => {
                let length = self.u32()? as usize;
                Data::Blob(self.take(length)?.to_vec())
            }
            b"ustr" => Data::Ustr(self.utf16()?),
            b"comp" => Data::Comp(u64::from_be_bytes(self.take(8)?.try_into()?)),
            b"dutc" => Data::Dutc(u64::from_be_bytes(self.take(8)?.try_into()?)),
            other => bail!("Unknown .DS_Store value type {}", String::from_utf8_lossy(other)),
        };
        Ok(Record { name, code, data })
    }
}

fn read_node(bytes: &[u8], blocks: &[u32], id: u32, depth: u32, out: &mut Vec<Record>) -> Result<()> {
    ensure!(depth < 32, "Corrupt .DS_Store tree");
    let address = *blocks.get(id as usize).context("Missing .DS_Store block")?;
    let mut reader = Reader::at(bytes, address & !0x1F);
    let rightmost = reader.u32()?;
    let count = reader.u32()?;
    for _ in 0..count {
        if rightmost != 0 {
            let child = reader.u32()?;
            read_node(bytes, blocks, child, depth + 1, out)?;
        }
        out.push(reader.record()?);
    }
    if rightmost != 0 {
        read_node(bytes, blocks, rightmost, depth + 1, out)?;
    }
    Ok(())
}

/// Parses every record of a `.DS_Store` file.
pub fn decode(bytes: &[u8]) -> Result<Vec<Record>> {
    ensure!(bytes.len() >= 36 && bytes[..4] == [0, 0, 0, 1] && &bytes[4..8] == b"Bud1", "Not a .DS_Store file");
    let mut header = Reader { bytes, at: 8 };
    let root_offset = header.u32()?;
    let mut root = Reader::at(bytes, root_offset);
    let count = root.u32()?;
    root.u32()?;
    let blocks = (0..count).map(|_| root.u32()).collect::<Result<Vec<_>>>()?;
    let padding = (256 - count % 256) % 256;
    root.take(padding as usize * 4)?;
    let mut tree = None;
    for _ in 0..root.u32()? {
        let length = root.take(1)?[0] as usize;
        let name = root.take(length)?;
        let block = root.u32()?;
        if name == b"DSDB" {
            tree = Some(block);
        }
    }
    let tree = *blocks.get(tree.context("No DSDB tree")? as usize).context("Missing DSDB block")?;
    let node = Reader::at(bytes, tree & !0x1F).u32()?;
    let mut records = Vec::new();
    read_node(bytes, &blocks, node, 0, &mut records)?;
    Ok(records)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_and_used_blocks_cover_the_address_space_exactly_once() {
        let used = [(0, HEADER_LOG), (ROOT_OFFSET, ROOT_LOG), (DSDB_OFFSET, DSDB_LOG), (LEAF_OFFSET, LEAF_LOG)];
        let lists = free_lists(&used);
        let mut spans: Vec<(u64, u64)> = used.iter().map(|&(o, l)| (u64::from(o), 1 << l)).collect();
        for (log, list) in lists.iter().enumerate() {
            spans.extend(list.iter().map(|&offset| (u64::from(offset), 1 << log)));
        }
        spans.sort();
        let mut next = 0;
        for (offset, size) in spans {
            assert_eq!(offset, next);
            assert_eq!(offset % size, 0, "buddy blocks are aligned to their size");
            next += size;
        }
        assert_eq!(next, 1 << 31);
        assert_eq!(lists[5], [0x20, 0x60]);
    }

    #[test]
    fn records_round_trip_in_finder_order() {
        let mut view = plist::Dictionary::new();
        view.insert("iconSize".into(), 112.0.into());
        let records = vec![
            Record::icon_location("Zeta", (1, 2)),
            Record::new(".", b"vSrn", Data::Long(1)),
            Record::plist(".", b"icvp", &view.into()).unwrap(),
            Record::new(".", b"icvl", Data::Type(*b"icv4")),
            Record::icon_location("applications", (528, 236)),
            Record::new("b", b"ustr", Data::Ustr("Ünïcode".into())),
        ];
        let bytes = encode(records.clone()).unwrap();
        let decoded = decode(&bytes).unwrap();
        let names: Vec<_> = decoded.iter().map(|r| (r.name.as_str(), r.code)).collect();
        assert_eq!(
            names,
            [(".", *b"icvl"), (".", *b"icvp"), (".", *b"vSrn"), ("applications", *b"Iloc"), ("b", *b"ustr"), ("Zeta", *b"Iloc")]
        );
        for record in &records {
            assert!(decoded.contains(record));
        }
        assert_eq!(icon_location(&decoded, "applications"), Some((528, 236)));
        assert_eq!(plist(&decoded, ".", b"icvp").unwrap()["iconSize"].as_real(), Some(112.0));
    }

    #[test]
    fn truncated_files_are_rejected() {
        let bytes = encode(vec![Record::icon_location("a", (1, 2))]).unwrap();
        assert!(decode(&bytes[..0x1100]).is_err());
        assert!(decode(b"not a store").is_err());
    }
}
