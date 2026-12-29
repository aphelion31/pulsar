//! CSVSafe encoding and zero-dependency streaming ZIP writer (flate2 DEFLATE + CRC32).

use std::io::{Read, Seek, SeekFrom, Write};

use chrono::Utc;
use flate2::{Compression, Crc, write::DeflateEncoder};
use serde_json::{Value, json};

pub const UTF8_BOM: &[u8] = "\u{feff}".as_bytes();
const FORMULA_PREFIXES: &[char] = &['=', '+', '-', '@', '\t', '\r'];

pub fn csv_safe_cell(val: &Value) -> String {
    match val {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => escape_csv_field(sanitize_formula(s).as_ref()),
        Value::Array(_) | Value::Object(_) => {
            let s = serde_json::to_string(val).unwrap_or_default();
            escape_csv_field(sanitize_formula(&s).as_ref())
        }
    }
}

fn sanitize_formula(s: &str) -> std::borrow::Cow<'_, str> {
    if s.starts_with(FORMULA_PREFIXES) {
        std::borrow::Cow::Owned(format!("'{s}"))
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

fn escape_csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

pub fn format_csv_line<'a, I>(cells: I) -> String
where
    I: IntoIterator<Item = &'a Value>,
{
    let joined = cells
        .into_iter()
        .map(csv_safe_cell)
        .collect::<Vec<_>>()
        .join(",");
    format!("{joined}\n")
}

pub fn write_csv_headers<W: Write>(w: &mut W, headers: &[&str]) -> std::io::Result<()> {
    w.write_all(UTF8_BOM)?;
    let vals: Vec<Value> = headers
        .iter()
        .map(|h| Value::String((*h).to_string()))
        .collect();
    w.write_all(format_csv_line(vals.iter()).as_bytes())
}

struct ZipCentralEntry {
    name: Vec<u8>,
    crc32: u32,
    comp_size: u32,
    uncomp_size: u32,
    local_offset: u32,
}

/// Minimal streaming ZIP writer backed by a seekable file (`Deflate` + `CRC32`).
pub struct StreamingZipWriter<W: Write + Seek> {
    writer: W,
    entries: Vec<ZipCentralEntry>,
}

impl<W: Write + Seek> StreamingZipWriter<W> {
    pub fn new(writer: W) -> Self {
        Self {
            writer,
            entries: Vec::new(),
        }
    }

    pub fn write_entry_from_reader<R: Read>(
        &mut self,
        name: &str,
        reader: &mut R,
        mut on_chunk: impl FnMut(&[u8]) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let name_bytes = name.as_bytes().to_vec();
        let name_len = u16::try_from(name_bytes.len()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "entry name too long")
        })?;
        let local_offset = u32::try_from(self.writer.stream_position()?).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "zip exceeds 4GB")
        })?;

        // Local file header (30 bytes + filename). CRC/sizes back-patched after deflate finishes.
        let mut lfh = [0u8; 30];
        lfh[0..4].copy_from_slice(&0x0403_4b50u32.to_le_bytes());
        lfh[4..6].copy_from_slice(&20u16.to_le_bytes()); // version needed: 2.0
        lfh[6..8].copy_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 filename flag
        lfh[8..10].copy_from_slice(&8u16.to_le_bytes()); // Deflate
        lfh[12..14].copy_from_slice(&0x0021u16.to_le_bytes()); // valid DOS date (1980-01-01)
        lfh[26..28].copy_from_slice(&name_len.to_le_bytes());
        self.writer.write_all(&lfh)?;
        self.writer.write_all(&name_bytes)?;

        let data_start = self.writer.stream_position()?;
        let mut crc = Crc::new();
        let mut uncomp_total: u64 = 0;
        let mut encoder = DeflateEncoder::new(&mut self.writer, Compression::default());
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            let slice = &buf[..n];
            crc.update(slice);
            uncomp_total += n as u64;
            on_chunk(slice)?;
            encoder.write_all(slice)?;
        }
        encoder.finish()?;

        let data_end = self.writer.stream_position()?;
        let comp_size = u32::try_from(data_end - data_start).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "entry exceeds 4GB")
        })?;
        let uncomp_size = u32::try_from(uncomp_total).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "entry exceeds 4GB")
        })?;
        let crc32 = crc.sum();

        // Back-patch CRC32, compressed size, uncompressed size at offset + 14.
        self.writer
            .seek(SeekFrom::Start(u64::from(local_offset) + 14))?;
        self.writer.write_all(&crc32.to_le_bytes())?;
        self.writer.write_all(&comp_size.to_le_bytes())?;
        self.writer.write_all(&uncomp_size.to_le_bytes())?;
        self.writer.seek(SeekFrom::Start(data_end))?;

        self.entries.push(ZipCentralEntry {
            name: name_bytes,
            crc32,
            comp_size,
            uncomp_size,
            local_offset,
        });
        Ok(())
    }

    pub fn write_entry_bytes(&mut self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
        let mut cur = std::io::Cursor::new(bytes);
        self.write_entry_from_reader(name, &mut cur, |_| Ok(()))
    }

    pub fn finish(mut self) -> std::io::Result<W> {
        let cd_offset = u32::try_from(self.writer.stream_position()?).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "zip exceeds 4GB")
        })?;
        for e in &self.entries {
            let name_len = e.name.len() as u16;
            let mut cdh = [0u8; 46];
            cdh[0..4].copy_from_slice(&0x0201_4b50u32.to_le_bytes());
            cdh[4..6].copy_from_slice(&((3u16 << 8) | 20u16).to_le_bytes());
            cdh[6..8].copy_from_slice(&20u16.to_le_bytes());
            cdh[8..10].copy_from_slice(&0x0800u16.to_le_bytes());
            cdh[10..12].copy_from_slice(&8u16.to_le_bytes());
            cdh[14..16].copy_from_slice(&0x0021u16.to_le_bytes());
            cdh[16..20].copy_from_slice(&e.crc32.to_le_bytes());
            cdh[20..24].copy_from_slice(&e.comp_size.to_le_bytes());
            cdh[24..28].copy_from_slice(&e.uncomp_size.to_le_bytes());
            cdh[28..30].copy_from_slice(&name_len.to_le_bytes());
            cdh[42..46].copy_from_slice(&e.local_offset.to_le_bytes());
            self.writer.write_all(&cdh)?;
            self.writer.write_all(&e.name)?;
        }
        let cd_end = self.writer.stream_position()?;
        let cd_size = u32::try_from(cd_end - u64::from(cd_offset)).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "central dir exceeds 4GB")
        })?;
        let count = u16::try_from(self.entries.len()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "too many entries")
        })?;

        let mut eocd = [0u8; 22];
        eocd[0..4].copy_from_slice(&0x0605_4b50u32.to_le_bytes());
        eocd[8..10].copy_from_slice(&count.to_le_bytes());
        eocd[10..12].copy_from_slice(&count.to_le_bytes());
        eocd[12..16].copy_from_slice(&cd_size.to_le_bytes());
        eocd[16..20].copy_from_slice(&cd_offset.to_le_bytes());
        self.writer.write_all(&eocd)?;
        self.writer.flush()?;
        Ok(self.writer)
    }
}

pub fn build_manifest_json(
    export_id: i64,
    account_id: i64,
    columns: &[String],
    headers: &[&str],
    conversations_count: i64,
    messages_count: u64,
) -> Vec<u8> {
    let manifest = json!({
        "schema_version": 1,
        "export_id": export_id,
        "account_id": account_id,
        "generated_at": Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
        "conversation_columns": columns,
        "conversation_headers": headers,
        "files": {
            "conversations": "conversations.csv",
            "messages": "messages.jsonl",
        },
        "counts": {
            "conversations": conversations_count,
            "messages": messages_count,
        },
    });
    serde_json::to_vec_pretty(&manifest).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Read};

    use flate2::read::DeflateDecoder;
    use serde_json::json;

    use super::*;

    #[test]
    fn csv_safe_escapes_formulas_arrays_and_newlines() {
        assert_eq!(csv_safe_cell(&json!("=1+1")), "'=1+1");
        assert_eq!(csv_safe_cell(&json!("=danger\nline")), "\"'=danger\nline\"");
        assert_eq!(
            csv_safe_cell(&json!(["vip", "support"])),
            "\"[\"\"vip\"\",\"\"support\"\"]\""
        );
        assert_eq!(csv_safe_cell(&Value::Null), "");
        assert_eq!(csv_safe_cell(&json!("+628123")), "'+628123");
        assert_eq!(csv_safe_cell(&json!("\t=1+1")), "'\t=1+1");
    }

    #[test]
    fn zip_writer_creates_valid_deflate_archive() {
        let buf = Cursor::new(Vec::<u8>::new());
        let mut zw = StreamingZipWriter::new(buf);
        let csv = b"\xef\xbb\xbfconversation.display_id\n1\n";
        let jsonl = b"{\"message_id\":1}\n";
        zw.write_entry_bytes("conversations.csv", csv).unwrap();
        zw.write_entry_bytes("messages.jsonl", jsonl).unwrap();
        zw.write_entry_bytes("manifest.json", b"{}").unwrap();
        let data = zw.finish().unwrap().into_inner();

        assert_eq!(&data[0..4], &0x0403_4b50u32.to_le_bytes());
        let comp_size = u32::from_le_bytes(data[18..22].try_into().unwrap()) as usize;
        let name_len = u16::from_le_bytes(data[26..28].try_into().unwrap()) as usize;
        let start = 30 + name_len;
        let mut out = Vec::new();
        DeflateDecoder::new(&data[start..start + comp_size])
            .read_to_end(&mut out)
            .unwrap();
        assert_eq!(out, csv);
    }
}
