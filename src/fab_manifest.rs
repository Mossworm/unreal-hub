use anyhow::{Context as _, Result, anyhow, bail, ensure};
use flate2::read::ZlibDecoder;
use serde::Deserialize;
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::io::Read;

const BINARY_MANIFEST_MAGIC: u32 = 0x44BE_C00C;
const CHUNK_MAGIC: u32 = 0xB1FE_3AA2;
const MAX_MANIFEST_BODY: usize = 512 * 1024 * 1024;
const MAX_CHUNK_DATA: usize = 64 * 1024 * 1024;
const STORED_COMPRESSED: u8 = 0x01;
const STORED_ENCRYPTED: u8 = 0x02;

pub type Sha1Hash = [u8; 20];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChunkInfo {
    pub guid: String,
    pub hash: u64,
    pub sha1: Option<Sha1Hash>,
    pub group: u8,
    pub download_size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChunkPart {
    pub guid: String,
    pub offset: u32,
    pub size: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestFile {
    pub name: String,
    pub sha1: Sha1Hash,
    pub parts: Vec<ChunkPart>,
    pub is_symlink: bool,
}

impl ManifestFile {
    pub fn size(&self) -> u64 {
        self.parts.iter().map(|part| u64::from(part.size)).sum()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub feature_level: u32,
    pub chunks: HashMap<String, ChunkInfo>,
    pub files: Vec<ManifestFile>,
}

impl Manifest {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let without_bom = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(bytes);
        let first = without_bom.iter().find(|byte| !byte.is_ascii_whitespace());
        if first == Some(&b'{') {
            return parse_json_manifest(bytes);
        }
        parse_binary_manifest(bytes)
    }

    pub fn chunk_directory(&self) -> &'static str {
        match self.feature_level {
            level if level >= 15 => "ChunksV4",
            level if level >= 6 => "ChunksV3",
            level if level >= 3 => "ChunksV2",
            _ => "Chunks",
        }
    }

    pub fn chunk_url(&self, base_url: &str, chunk: &ChunkInfo) -> String {
        format!(
            "{}/{}/{:02}/{:016X}_{}.chunk",
            base_url.trim_end_matches('/'),
            self.chunk_directory(),
            chunk.group,
            chunk.hash,
            chunk.guid
        )
    }
}

fn normalize_guid(guid: &str) -> String {
    guid.trim().to_ascii_uppercase()
}

fn decode_blob(text: &str) -> Result<Vec<u8>> {
    let digits = text.as_bytes();
    ensure!(
        digits.len().is_multiple_of(3),
        "Manifest number blob has an invalid length"
    );
    digits
        .chunks(3)
        .map(|triplet| {
            std::str::from_utf8(triplet)
                .ok()
                .and_then(|value| value.parse::<u8>().ok())
                .ok_or_else(|| anyhow!("Manifest number blob is malformed"))
        })
        .collect()
}

fn blob_number(text: &str) -> Result<u64> {
    let bytes = decode_blob(text)?;
    ensure!(bytes.len() <= 8, "Manifest number blob is too long");
    Ok(bytes
        .iter()
        .rev()
        .fold(0u64, |value, byte| (value << 8) | u64::from(*byte)))
}

fn blob_u32(text: &str) -> Result<u32> {
    u32::try_from(blob_number(text)?).context("Manifest number does not fit in 32 bits")
}

fn blob_sha1(text: &str) -> Result<Sha1Hash> {
    decode_blob(text)?
        .try_into()
        .map_err(|_| anyhow!("Manifest file hash is not 20 bytes"))
}

fn hex_sha1(text: &str) -> Option<Sha1Hash> {
    let text = text.trim();
    if text.len() != 40 {
        return None;
    }
    let mut hash = [0u8; 20];
    for (index, byte) in hash.iter_mut().enumerate() {
        let pair = text.get(index * 2..index * 2 + 2)?;
        *byte = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(hash)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct JsonManifest {
    manifest_file_version: String,
    #[serde(default)]
    file_manifest_list: Vec<JsonFile>,
    #[serde(default)]
    chunk_hash_list: HashMap<String, String>,
    #[serde(default)]
    chunk_sha_list: HashMap<String, String>,
    #[serde(default)]
    data_group_list: HashMap<String, String>,
    #[serde(default)]
    chunk_filesize_list: HashMap<String, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct JsonFile {
    filename: String,
    file_hash: String,
    #[serde(default)]
    file_chunk_parts: Vec<JsonChunkPart>,
    #[serde(default)]
    symlink_target: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct JsonChunkPart {
    guid: String,
    offset: String,
    size: String,
}

fn parse_json_manifest(bytes: &[u8]) -> Result<Manifest> {
    let text = std::str::from_utf8(bytes).context("Manifest is not valid UTF-8")?;
    let raw: JsonManifest = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .context("Manifest JSON is malformed")?;
    let feature_level = blob_u32(&raw.manifest_file_version)?;
    let shas: HashMap<String, Sha1Hash> = raw
        .chunk_sha_list
        .iter()
        .filter_map(|(guid, sha)| Some((normalize_guid(guid), hex_sha1(sha)?)))
        .collect();
    let groups: HashMap<String, &String> = raw
        .data_group_list
        .iter()
        .map(|(guid, group)| (normalize_guid(guid), group))
        .collect();
    let sizes: HashMap<String, &String> = raw
        .chunk_filesize_list
        .iter()
        .map(|(guid, size)| (normalize_guid(guid), size))
        .collect();
    let mut chunks = HashMap::new();
    for (raw_guid, hash) in &raw.chunk_hash_list {
        let guid = normalize_guid(raw_guid);
        let group = groups
            .get(&guid)
            .with_context(|| format!("Manifest has no data group for chunk {guid}"))?;
        let group = u8::try_from(blob_number(group)?).context("Chunk data group is too large")?;
        let download_size = match sizes.get(&guid) {
            Some(size) => blob_number(size)?,
            None => 0,
        };
        chunks.insert(
            guid.clone(),
            ChunkInfo {
                hash: blob_number(hash)?,
                sha1: shas.get(&guid).copied(),
                group,
                download_size,
                guid,
            },
        );
    }
    let files = raw
        .file_manifest_list
        .into_iter()
        .map(|file| {
            let parts = file
                .file_chunk_parts
                .iter()
                .map(|part| {
                    Ok(ChunkPart {
                        guid: normalize_guid(&part.guid),
                        offset: blob_u32(&part.offset)?,
                        size: blob_u32(&part.size)?,
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            Ok(ManifestFile {
                sha1: blob_sha1(&file.file_hash)?,
                is_symlink: file.symlink_target.is_some_and(|target| !target.is_empty()),
                name: file.filename,
                parts,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Manifest {
        feature_level,
        chunks,
        files,
    })
}

struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    fn take(&mut self, length: usize) -> Result<&'a [u8]> {
        let end = self
            .position
            .checked_add(length)
            .filter(|end| *end <= self.bytes.len())
            .ok_or_else(|| anyhow!("Manifest data ended unexpectedly"))?;
        let slice = self
            .bytes
            .get(self.position..end)
            .ok_or_else(|| anyhow!("Manifest data ended unexpectedly"))?;
        self.position = end;
        Ok(slice)
    }

    fn array<const LENGTH: usize>(&mut self) -> Result<[u8; LENGTH]> {
        self.take(LENGTH)?
            .try_into()
            .map_err(|_| anyhow!("Manifest data ended unexpectedly"))
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.array()?))
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    fn i64(&mut self) -> Result<i64> {
        Ok(i64::from_le_bytes(self.array()?))
    }

    fn count(&mut self) -> Result<usize> {
        let count = usize::try_from(self.u32()?)?;
        ensure!(
            count <= self.bytes.len().saturating_sub(self.position),
            "Manifest element count is larger than the data"
        );
        Ok(count)
    }

    fn guid(&mut self) -> Result<String> {
        let mut text = String::with_capacity(32);
        for _ in 0..4 {
            text.push_str(&format!("{:08X}", self.u32()?));
        }
        Ok(text)
    }

    fn string(&mut self) -> Result<String> {
        let length = self.i32()?;
        if length == 0 {
            return Ok(String::new());
        }
        if length < 0 {
            let units = usize::try_from(length.unsigned_abs())?;
            let bytes = self.take(units.checked_mul(2).context("String is too long")?)?;
            let wide: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_le_bytes(*pair))
                .collect();
            return Ok(String::from_utf16_lossy(&wide)
                .trim_end_matches('\0')
                .to_string());
        }
        let bytes = self.take(usize::try_from(length)?)?;
        Ok(String::from_utf8_lossy(bytes)
            .trim_end_matches('\0')
            .to_string())
    }

    fn seek(&mut self, position: usize) -> Result<()> {
        ensure!(
            position >= self.position && position <= self.bytes.len(),
            "Manifest section size is invalid"
        );
        self.position = position;
        Ok(())
    }

    fn section_end(&mut self) -> Result<usize> {
        let start = self.position;
        let size = usize::try_from(self.u32()?)?;
        start
            .checked_add(size)
            .filter(|end| *end <= self.bytes.len() && *end >= self.position)
            .ok_or_else(|| anyhow!("Manifest section size is invalid"))
    }
}

fn inflate(data: &[u8], expected_size: usize, limit: usize) -> Result<Vec<u8>> {
    ensure!(expected_size <= limit, "Compressed data is too large");
    let mut output = Vec::with_capacity(expected_size);
    ZlibDecoder::new(data)
        .take(u64::try_from(limit)?)
        .read_to_end(&mut output)
        .context("Cannot decompress data")?;
    Ok(output)
}

fn parse_binary_manifest(bytes: &[u8]) -> Result<Manifest> {
    let mut header = Reader::new(bytes);
    ensure!(
        header.u32()? == BINARY_MANIFEST_MAGIC,
        "The file is not an Unreal build manifest"
    );
    let header_size = usize::try_from(header.u32()?)?;
    let uncompressed_size = usize::try_from(header.u32()?)?;
    let compressed_size = usize::try_from(header.u32()?)?;
    let expected_sha: Sha1Hash = header.array()?;
    let stored_as = header.u8()?;
    let stored = bytes
        .get(header_size..)
        .and_then(|rest| rest.get(..compressed_size))
        .context("Manifest data ended unexpectedly")?;
    if stored_as & STORED_ENCRYPTED != 0 {
        bail!("Encrypted manifests are not supported");
    }
    let body = if stored_as & STORED_COMPRESSED != 0 {
        inflate(stored, uncompressed_size, MAX_MANIFEST_BODY)?
    } else {
        stored.to_vec()
    };
    ensure!(
        Sha1::digest(&body).as_slice() == expected_sha,
        "Manifest checksum does not match"
    );
    let mut reader = Reader::new(&body);

    let meta_end = reader.section_end()?;
    let _data_version = reader.u8()?;
    let feature_level = reader.u32()?;
    reader.seek(meta_end)?;

    let chunks_end = reader.section_end()?;
    let _chunk_list_version = reader.u8()?;
    let chunk_count = reader.count()?;
    let guids = (0..chunk_count)
        .map(|_| reader.guid())
        .collect::<Result<Vec<_>>>()?;
    let hashes = (0..chunk_count)
        .map(|_| reader.u64())
        .collect::<Result<Vec<_>>>()?;
    let shas = (0..chunk_count)
        .map(|_| reader.array::<20>())
        .collect::<Result<Vec<_>>>()?;
    let groups = (0..chunk_count)
        .map(|_| reader.u8())
        .collect::<Result<Vec<_>>>()?;
    for _ in 0..chunk_count {
        reader.u32()?;
    }
    let download_sizes = (0..chunk_count)
        .map(|_| reader.i64())
        .collect::<Result<Vec<_>>>()?;
    reader.seek(chunks_end)?;
    let chunks = guids
        .into_iter()
        .zip(hashes)
        .zip(shas)
        .zip(groups)
        .zip(download_sizes)
        .map(|((((guid, hash), sha1), group), download_size)| {
            (
                guid.clone(),
                ChunkInfo {
                    guid,
                    hash,
                    sha1: Some(sha1),
                    group,
                    download_size: u64::try_from(download_size).unwrap_or(0),
                },
            )
        })
        .collect();

    let files_end = reader.section_end()?;
    let _file_list_version = reader.u8()?;
    let file_count = reader.count()?;
    let names = (0..file_count)
        .map(|_| reader.string())
        .collect::<Result<Vec<_>>>()?;
    let symlinks = (0..file_count)
        .map(|_| reader.string())
        .collect::<Result<Vec<_>>>()?;
    let hashes = (0..file_count)
        .map(|_| reader.array::<20>())
        .collect::<Result<Vec<_>>>()?;
    for _ in 0..file_count {
        reader.u8()?;
    }
    for _ in 0..file_count {
        let tag_count = reader.count()?;
        for _ in 0..tag_count {
            reader.string()?;
        }
    }
    let mut part_lists = Vec::with_capacity(file_count);
    for _ in 0..file_count {
        let part_count = reader.count()?;
        let mut parts = Vec::with_capacity(part_count);
        for _ in 0..part_count {
            let part_end = reader.section_end()?;
            parts.push(ChunkPart {
                guid: reader.guid()?,
                offset: reader.u32()?,
                size: reader.u32()?,
            });
            reader.seek(part_end)?;
        }
        part_lists.push(parts);
    }
    reader.seek(files_end)?;
    let files = names
        .into_iter()
        .zip(symlinks)
        .zip(hashes)
        .zip(part_lists)
        .map(|(((name, symlink), sha1), parts)| ManifestFile {
            name,
            sha1,
            parts,
            is_symlink: !symlink.is_empty(),
        })
        .collect();
    Ok(Manifest {
        feature_level,
        chunks,
        files,
    })
}

pub fn decode_chunk(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut reader = Reader::new(bytes);
    ensure!(
        reader.u32()? == CHUNK_MAGIC,
        "Downloaded chunk has an invalid header"
    );
    let _version = reader.u32()?;
    let header_size = usize::try_from(reader.u32()?)?;
    let stored_size = usize::try_from(reader.u32()?)?;
    reader.take(16)?;
    reader.u64()?;
    let stored_as = reader.u8()?;
    let stored = bytes
        .get(header_size..)
        .and_then(|rest| rest.get(..stored_size))
        .context("Downloaded chunk is truncated")?;
    if stored_as & STORED_ENCRYPTED != 0 {
        bail!("Encrypted chunks are not supported");
    }
    if stored_as & STORED_COMPRESSED != 0 {
        return inflate(stored, 1024 * 1024, MAX_CHUNK_DATA);
    }
    Ok(stored.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    const JSON_MANIFEST: &[u8] = include_bytes!("../tests/fixtures/fab/manifest.json");
    const BINARY_MANIFEST: &[u8] = include_bytes!("../tests/fixtures/fab/manifest.bin");
    const COMPRESSED_CHUNK: &[u8] = include_bytes!("../tests/fixtures/fab/chunk_compressed.chunk");
    const PLAIN_CHUNK: &[u8] = include_bytes!("../tests/fixtures/fab/chunk_plain.chunk");
    const COMPRESSED_GUID: &str = "0123456789ABCDEF0123456789ABCDEF";
    const PLAIN_GUID: &str = "FEDCBA9876543210FEDCBA9876543210";

    fn assemble(manifest: &Manifest, file: &ManifestFile) -> Vec<u8> {
        let compressed = decode_chunk(COMPRESSED_CHUNK).unwrap();
        let plain = decode_chunk(PLAIN_CHUNK).unwrap();
        let mut output = Vec::new();
        for part in &file.parts {
            assert!(manifest.chunks.contains_key(&part.guid));
            let data = if part.guid == COMPRESSED_GUID {
                &compressed
            } else {
                &plain
            };
            let start = part.offset as usize;
            output.extend_from_slice(&data[start..start + part.size as usize]);
        }
        output
    }

    fn check_manifest(manifest: &Manifest) {
        let names: Vec<&str> = manifest
            .files
            .iter()
            .map(|file| file.name.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "Content/Pack/Mesh.uasset",
                "Content/Pack/Sub Dir/텍스처.uasset",
                "Content/Pack/Empty.uasset",
                "Pack.png"
            ]
        );
        let mesh = &manifest.files[0];
        assert_eq!(mesh.size(), 3200);
        assert_eq!(mesh.parts.len(), 2);
        for file in &manifest.files {
            assert!(!file.is_symlink);
            let content = assemble(manifest, file);
            assert_eq!(
                Sha1::digest(&content).as_slice(),
                file.sha1,
                "{}",
                file.name
            );
        }
        let compressed = &manifest.chunks[COMPRESSED_GUID];
        assert_eq!(compressed.hash, 0x1122_3344_5566_7788);
        assert_eq!(compressed.group, 7);
        assert_eq!(compressed.download_size, COMPRESSED_CHUNK.len() as u64);
        let decoded = decode_chunk(COMPRESSED_CHUNK).unwrap();
        assert_eq!(compressed.sha1, Some(Sha1::digest(&decoded).into()));
        assert_eq!(manifest.chunks[PLAIN_GUID].group, 42);
    }

    #[test]
    fn parses_json_manifest() {
        let manifest = Manifest::parse(JSON_MANIFEST).unwrap();
        assert_eq!(manifest.feature_level, 13);
        assert_eq!(manifest.chunk_directory(), "ChunksV3");
        check_manifest(&manifest);
    }

    #[test]
    fn parses_binary_manifest() {
        let manifest = Manifest::parse(BINARY_MANIFEST).unwrap();
        assert_eq!(manifest.feature_level, 21);
        assert_eq!(manifest.chunk_directory(), "ChunksV4");
        check_manifest(&manifest);
    }

    #[test]
    fn builds_chunk_urls() {
        let manifest = Manifest::parse(JSON_MANIFEST).unwrap();
        let chunk = &manifest.chunks[PLAIN_GUID];
        assert_eq!(
            manifest.chunk_url("https://cdn.example/Builds/Pack/CloudDir/", chunk),
            "https://cdn.example/Builds/Pack/CloudDir/ChunksV3/42/0000000000ABCDEF_FEDCBA9876543210FEDCBA9876543210.chunk"
        );
    }

    #[test]
    fn rejects_corrupted_data() {
        let mut manifest = BINARY_MANIFEST.to_vec();
        let last = manifest.len() - 1;
        manifest[last] ^= 0xFF;
        assert!(Manifest::parse(&manifest).is_err());
        assert!(Manifest::parse(&BINARY_MANIFEST[..60]).is_err());
        assert!(Manifest::parse(b"{\"ManifestFileVersion\": \"abc\"}").is_err());
        assert!(decode_chunk(&COMPRESSED_CHUNK[..50]).is_err());
        let mut chunk = PLAIN_CHUNK.to_vec();
        chunk[0] = 0;
        assert!(decode_chunk(&chunk).is_err());
    }

    #[test]
    fn decodes_number_blobs() {
        assert_eq!(blob_number("013000000000").unwrap(), 13);
        assert_eq!(blob_number("023172001000").unwrap(), 109_591);
        assert!(blob_number("99").is_err());
        assert!(blob_number("256000").is_err());
    }
}
