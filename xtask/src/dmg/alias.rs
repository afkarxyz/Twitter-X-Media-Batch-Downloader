//! Classic Mac OS alias records (version 2), which Finder resolves to find a
//! folder's background picture.

/// Seconds between the Mac epoch (1904-01-01) and the Unix epoch.
pub const MAC_EPOCH_OFFSET: f64 = 2_082_844_800.0;

const KIND_FILE: i16 = 0;
const FIXED_DISK: i16 = 0;
const TAG_FOLDER_NAME: i16 = 0;
const TAG_CARBON_PATH: i16 = 2;
const TAG_UNICODE_FILENAME: i16 = 14;
const TAG_UNICODE_VOLUME_NAME: i16 = 15;
const TAG_VOLUME_CREATED: i16 = 16;
const TAG_CREATED: i16 = 17;
const TAG_POSIX_PATH: i16 = 18;
const TAG_MOUNT_POINT: i16 = 19;

/// A file in the root folder of a mounted HFS+ volume.
pub struct Alias<'a> {
    /// The volume name as shown in POSIX paths, with ':' for '/'.
    pub volume_name: &'a str,
    pub mount_point: &'a str,
    /// Seconds since the Mac epoch.
    pub volume_created: f64,
    pub file_name: &'a str,
    pub cnid: u32,
    pub folder_cnid: u32,
    /// Seconds since the Mac epoch.
    pub created: f64,
}

/// Carbon names use ':' as the separator, so a '/' in a name is literal.
fn carbon(name: &str) -> String {
    name.replace(':', "/")
}

fn pascal(out: &mut Vec<u8>, text: &str, width: usize) {
    let bytes = text.as_bytes();
    let length = bytes.len().min(width - 1);
    out.push(length as u8);
    out.extend(&bytes[..length]);
    out.extend(std::iter::repeat_n(0, width - 1 - length));
}

fn tagged(out: &mut Vec<u8>, tag: i16, value: &[u8]) {
    out.extend(tag.to_be_bytes());
    out.extend((value.len() as u16).to_be_bytes());
    out.extend(value);
    if value.len() % 2 == 1 {
        out.push(0);
    }
}

fn unicode(out: &mut Vec<u8>, tag: i16, text: &str) {
    let units: Vec<u16> = carbon(text).encode_utf16().collect();
    let mut value = (units.len() as u16).to_be_bytes().to_vec();
    for unit in units {
        value.extend(unit.to_be_bytes());
    }
    tagged(out, tag, &value);
}

impl Alias<'_> {
    pub fn encode(&self) -> Vec<u8> {
        let volume = carbon(self.volume_name);
        let file = carbon(self.file_name);
        let mut out = Vec::new();
        out.extend([0; 4]); // application info
        out.extend([0; 2]); // record length, filled in below
        out.extend(2i16.to_be_bytes());
        out.extend(KIND_FILE.to_be_bytes());
        pascal(&mut out, &volume, 28);
        out.extend((self.volume_created as u32).to_be_bytes());
        out.extend(b"H+");
        out.extend(FIXED_DISK.to_be_bytes());
        out.extend(self.folder_cnid.to_be_bytes());
        pascal(&mut out, &file, 64);
        out.extend(self.cnid.to_be_bytes());
        out.extend((self.created as u32).to_be_bytes());
        out.extend([0; 8]); // creator and type codes
        out.extend((-1i16).to_be_bytes()); // levels from
        out.extend((-1i16).to_be_bytes()); // levels to
        out.extend([0; 4]); // volume attributes
        out.extend([0; 2]); // file system ID
        out.extend([0; 10]);

        // A file in the volume root lives in the folder named after the volume.
        tagged(&mut out, TAG_FOLDER_NAME, volume.as_bytes());
        tagged(&mut out, TAG_VOLUME_CREATED, &((self.volume_created * 65536.0) as u64).to_be_bytes());
        tagged(&mut out, TAG_CREATED, &((self.created * 65536.0) as u64).to_be_bytes());
        tagged(&mut out, TAG_CARBON_PATH, format!("{volume}:{file}").as_bytes());
        unicode(&mut out, TAG_UNICODE_FILENAME, self.file_name);
        unicode(&mut out, TAG_UNICODE_VOLUME_NAME, self.volume_name);
        tagged(&mut out, TAG_POSIX_PATH, format!("/{}", self.file_name).as_bytes());
        tagged(&mut out, TAG_MOUNT_POINT, self.mount_point.as_bytes());
        out.extend((-1i16).to_be_bytes());
        out.extend(0u16.to_be_bytes());

        let length = out.len() as u16;
        out[4..6].copy_from_slice(&length.to_be_bytes());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(record: &[u8]) -> Vec<(i16, Vec<u8>)> {
        let mut found = Vec::new();
        let mut at = 150;
        loop {
            let tag = i16::from_be_bytes([record[at], record[at + 1]]);
            let length = u16::from_be_bytes([record[at + 2], record[at + 3]]) as usize;
            if tag == -1 {
                assert_eq!(at + 4, record.len());
                return found;
            }
            found.push((tag, record[at + 4..at + 4 + length].to_vec()));
            at += 4 + length + length % 2;
        }
    }

    #[test]
    fn background_alias_matches_the_version_2_layout() {
        let alias = Alias {
            volume_name: "Twitter:X Media Batch Downloader",
            mount_point: "/Volumes/Twitter:X Media Batch Downloader",
            volume_created: 3_900_000_000.5,
            file_name: ".background.tiff",
            cnid: 23,
            folder_cnid: 2,
            created: 3_900_000_001.0,
        };
        let record = alias.encode();
        assert_eq!(u16::from_be_bytes([record[4], record[5]]) as usize, record.len());
        assert_eq!(&record[6..8], &[0, 2]);
        // The 28-byte volume name keeps the first 27 bytes in Carbon form.
        assert_eq!(record[10], 27);
        assert_eq!(&record[11..38], b"Twitter/X Media Batch Downl");
        assert_eq!(&record[42..44], b"H+");
        assert_eq!(&record[46..50], &2u32.to_be_bytes());
        assert_eq!(record[50] as usize, ".background.tiff".len());
        assert_eq!(&record[114..118], &23u32.to_be_bytes());
        let tags = tags(&record);
        let value = |tag| tags.iter().find(|(t, _)| *t == tag).map(|(_, v)| v.clone()).unwrap();
        assert_eq!(value(TAG_CARBON_PATH), b"Twitter/X Media Batch Downloader:.background.tiff");
        assert_eq!(value(TAG_POSIX_PATH), b"/.background.tiff");
        assert_eq!(value(TAG_VOLUME_CREATED), ((3_900_000_000.5 * 65536.0) as u64).to_be_bytes());
        let name = value(TAG_UNICODE_VOLUME_NAME);
        assert_eq!(u16::from_be_bytes([name[0], name[1]]) as usize, "Twitter/X Media Batch Downloader".len());
    }
}
