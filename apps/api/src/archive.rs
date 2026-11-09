//! Package archives (`.tar.gz` / `.tgz` / `.zip` with a root `manifest.json`)
//! and record-level file slicing, for the "Upload a file" flow (WS2).
//!
//! The orchestrator owns running a package (`internal/batch`); the API only
//! reads an archive to suggest a template per file, and rewrites the
//! manifest when the operator chose different templates. Limits and path
//! rules mirror `internal/batch/unpack.go` so an archive the API accepts is
//! one the orchestrator will unpack.

use std::io::{Cursor, Read, Write};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Same caps as the orchestrator's `DefaultUnpackLimits`.
pub const MAX_COMPRESSED_BYTES: usize = 256 << 20;
pub const MAX_UNCOMPRESSED_BYTES: u64 = 1 << 30;
pub const MAX_ENTRIES: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveKind {
    TarGz,
    Zip,
}

pub fn archive_kind(name: &str) -> Option<ArchiveKind> {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        Some(ArchiveKind::TarGz)
    } else if lower.ends_with(".zip") {
        Some(ArchiveKind::Zip)
    } else {
        None
    }
}

/// One file of an archive. `data` holds at most the `keep` bytes the caller
/// asked for; `size` is the entry's full size.
#[derive(Debug, Clone)]
pub struct Entry {
    pub path: String,
    pub size: u64,
    pub data: Vec<u8>,
}

impl Entry {
    pub fn complete(&self) -> bool {
        self.data.len() as u64 >= self.size
    }
}

/// `internal/batch.ValidateRelPath`: relative, no empty, `.` or `..` parts.
pub fn valid_rel_path(p: &str) -> bool {
    let p = p.replace('\\', "/");
    let p = p.trim();
    !p.is_empty()
        && !p.starts_with('/')
        && !p.contains(':')
        && p.split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn normalize(name: &str) -> String {
    name.replace('\\', "/").trim_start_matches("./").to_string()
}

/// macOS resource forks and similar noise that is not package content.
fn is_noise(path: &str) -> bool {
    path.starts_with("__MACOSX/") || path.rsplit('/').next().is_some_and(|b| b.starts_with("._"))
}

/// Reads every regular file of an archive, keeping at most `keep` bytes of
/// each (None keeps everything).
pub fn read_archive(
    kind: ArchiveKind,
    bytes: &[u8],
    keep: Option<usize>,
) -> Result<Vec<Entry>, String> {
    if bytes.len() > MAX_COMPRESSED_BYTES {
        return Err(format!(
            "the package is larger than {} MiB",
            MAX_COMPRESSED_BYTES >> 20
        ));
    }
    let entries = match kind {
        ArchiveKind::TarGz => {
            let mut gz = flate2::read::MultiGzDecoder::new(Cursor::new(bytes))
                .take(MAX_UNCOMPRESSED_BYTES + 1);
            read_tar(&mut gz, keep)?
        }
        ArchiveKind::Zip => read_zip(bytes, keep)?,
    };
    let mut seen = std::collections::HashSet::new();
    for e in &entries {
        if !seen.insert(e.path.clone()) {
            return Err(format!("duplicate archive entry {:?}", e.path));
        }
    }
    Ok(entries)
}

fn octal(field: &[u8]) -> Result<u64, String> {
    // GNU base-256 for sizes that do not fit in octal.
    if field.first().is_some_and(|b| b & 0x80 != 0) {
        let mut n: u64 = (field[0] & 0x7f) as u64;
        for b in &field[1..] {
            n = n
                .checked_mul(256)
                .and_then(|n| n.checked_add(*b as u64))
                .ok_or("tar size overflows")?;
        }
        return Ok(n);
    }
    let s: String = field
        .iter()
        .take_while(|b| **b != 0)
        .map(|b| *b as char)
        .collect();
    let s = s.trim();
    if s.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(s, 8).map_err(|_| format!("bad tar number {s:?}"))
}

fn cstr(field: &[u8]) -> String {
    let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

/// A minimal ustar/GNU/pax reader: regular files only, long names from GNU
/// `L` entries and pax `path=` records.
fn read_tar(r: &mut impl Read, keep: Option<usize>) -> Result<Vec<Entry>, String> {
    let mut out = Vec::new();
    let mut total: u64 = 0;
    let mut long_name: Option<String> = None;
    let mut header = [0u8; 512];
    loop {
        if let Err(e) = r.read_exact(&mut header) {
            if e.kind() == std::io::ErrorKind::UnexpectedEof && out.is_empty() && total == 0 {
                return Err("the package is not a valid .tar.gz archive".into());
            }
            break; // tolerate a missing end-of-archive marker
        }
        if header.iter().all(|b| *b == 0) {
            break;
        }
        let size = octal(&header[124..136])?;
        let flag = header[156];
        let padded = size.div_ceil(512) * 512;
        total += size;
        if total > MAX_UNCOMPRESSED_BYTES {
            return Err(format!(
                "the package expands to more than {} MiB",
                MAX_UNCOMPRESSED_BYTES >> 20
            ));
        }
        let read_body = |r: &mut dyn Read, limit: u64| -> Result<Vec<u8>, String> {
            let mut buf = Vec::with_capacity(limit.min(1 << 20) as usize);
            r.take(limit)
                .read_to_end(&mut buf)
                .map_err(|e| format!("tar read: {e}"))?;
            Ok(buf)
        };
        let skip = |r: &mut dyn Read, n: u64| -> Result<(), String> {
            std::io::copy(&mut r.take(n), &mut std::io::sink())
                .map(|_| ())
                .map_err(|e| format!("tar read: {e}"))
        };
        match flag {
            b'L' => {
                let body = read_body(r, size)?;
                skip(r, padded - size)?;
                long_name = Some(cstr(&body));
            }
            b'x' => {
                let body = read_body(r, size)?;
                skip(r, padded - size)?;
                // Records: "<len> key=value\n".
                for rec in String::from_utf8_lossy(&body).split('\n') {
                    if let Some((_, kv)) = rec.split_once(' ') {
                        if let Some(path) = kv.strip_prefix("path=") {
                            long_name = Some(path.to_string());
                        }
                    }
                }
            }
            b'0' | 0 | b'7' => {
                let name = long_name.take().unwrap_or_else(|| {
                    let prefix = cstr(&header[345..500]);
                    let name = cstr(&header[0..100]);
                    if prefix.is_empty() || &header[257..262] != b"ustar" {
                        name
                    } else {
                        format!("{prefix}/{name}")
                    }
                });
                let path = normalize(&name);
                let want = keep.map_or(size, |k| (k as u64).min(size));
                let data = read_body(r, want)?;
                skip(r, padded - want)?;
                if path.is_empty() || path.ends_with('/') || is_noise(&path) {
                    continue;
                }
                if !valid_rel_path(&path) {
                    return Err(format!("unsafe archive entry {name:?}"));
                }
                out.push(Entry { path, size, data });
                if out.len() > MAX_ENTRIES {
                    return Err(format!("the package has more than {MAX_ENTRIES} files"));
                }
            }
            b'2' | b'1' => return Err("links are not allowed in a package".into()),
            _ => {
                long_name = None;
                skip(r, padded)?;
            }
        }
    }
    Ok(out)
}

fn read_zip(bytes: &[u8], keep: Option<usize>) -> Result<Vec<Entry>, String> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| format!("the package is not a valid .zip archive: {e}"))?;
    if zip.len() > MAX_ENTRIES {
        return Err(format!("the package has more than {MAX_ENTRIES} files"));
    }
    let mut out = Vec::new();
    let mut total: u64 = 0;
    for i in 0..zip.len() {
        let mut f = zip.by_index(i).map_err(|e| format!("zip entry: {e}"))?;
        if f.is_dir() {
            continue;
        }
        if f.is_symlink() {
            return Err(format!("symlinks are not allowed: {:?}", f.name()));
        }
        let path = normalize(f.name());
        if path.is_empty() || path.ends_with('/') || is_noise(&path) {
            continue;
        }
        if !valid_rel_path(&path) {
            return Err(format!("unsafe archive entry {:?}", f.name()));
        }
        let size = f.size();
        total += size;
        if total > MAX_UNCOMPRESSED_BYTES {
            return Err(format!(
                "the package expands to more than {} MiB",
                MAX_UNCOMPRESSED_BYTES >> 20
            ));
        }
        let want = keep.map_or(size, |k| (k as u64).min(size));
        let mut data = Vec::with_capacity(want.min(1 << 20) as usize);
        (&mut f)
            .take(want)
            .read_to_end(&mut data)
            .map_err(|e| format!("zip read {path}: {e}"))?;
        out.push(Entry { path, size, data });
    }
    Ok(out)
}

/// Builds a `.zip` package from (path, bytes) pairs.
pub fn write_zip(files: &[(String, Vec<u8>)]) -> Result<Vec<u8>, String> {
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .large_file(files.iter().any(|(_, b)| b.len() as u64 >= u32::MAX as u64));
    for (path, data) in files {
        w.start_file(path.as_str(), opts)
            .map_err(|e| format!("zip {path}: {e}"))?;
        w.write_all(data).map_err(|e| format!("zip {path}: {e}"))?;
    }
    Ok(w.finish().map_err(|e| format!("zip: {e}"))?.into_inner())
}

// ---------------------------------------------------------------------------
// Manifest
// ---------------------------------------------------------------------------

/// One file of a package as its manifest declares it (v1 stage or v2 file).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ManifestFile {
    pub id: String,
    pub path: String,
    pub template_key: Option<String>,
    pub depends_on: Vec<String>,
    pub on_failure: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Manifest {
    pub version: i64,
    pub package_key: Option<String>,
    pub on_stage_failure: String,
    pub files: Vec<ManifestFile>,
}

#[derive(Deserialize)]
struct RawV1 {
    #[serde(rename = "batchId")]
    batch_id: Option<String>,
    #[serde(rename = "onStageFailure")]
    on_stage_failure: Option<String>,
    #[serde(default)]
    stages: Vec<RawStage>,
}

#[derive(Deserialize)]
struct RawStage {
    id: String,
    file: String,
    #[serde(rename = "templateKey")]
    template_key: Option<String>,
    #[serde(rename = "onStageFailure")]
    on_stage_failure: Option<String>,
    #[serde(rename = "dependsOn", default)]
    depends_on: Vec<String>,
}

#[derive(Deserialize)]
struct RawV2 {
    #[serde(rename = "packageKey")]
    package_key: Option<String>,
    #[serde(default)]
    files: Vec<RawV2File>,
}

#[derive(Deserialize)]
struct RawV2File {
    id: String,
    path: String,
    template: Option<RawPin>,
    #[serde(rename = "onFailure")]
    on_failure: Option<String>,
}

#[derive(Deserialize)]
struct RawPin {
    key: String,
}

/// Reads `manifest.json` leniently: enough to show the operator what the
/// package declares. The orchestrator validates it strictly at admission.
pub fn parse_manifest(raw: &[u8]) -> Result<Manifest, String> {
    let v: Value = serde_json::from_slice(raw).map_err(|e| format!("manifest.json: {e}"))?;
    match v.get("version").and_then(Value::as_i64) {
        Some(1) => {
            let m: RawV1 = serde_json::from_value(v).map_err(|e| format!("manifest.json: {e}"))?;
            Ok(Manifest {
                version: 1,
                package_key: m.batch_id,
                on_stage_failure: m.on_stage_failure.unwrap_or_else(|| "stop".into()),
                files: m
                    .stages
                    .into_iter()
                    .map(|s| ManifestFile {
                        id: s.id,
                        path: normalize(&s.file),
                        template_key: s.template_key.filter(|k| !k.trim().is_empty()),
                        depends_on: s.depends_on,
                        on_failure: s.on_stage_failure,
                    })
                    .collect(),
            })
        }
        Some(2) => {
            let m: RawV2 = serde_json::from_value(v).map_err(|e| format!("manifest.json: {e}"))?;
            Ok(Manifest {
                version: 2,
                package_key: m.package_key,
                on_stage_failure: "stop".into(),
                files: m
                    .files
                    .into_iter()
                    .map(|f| ManifestFile {
                        id: f.id,
                        path: normalize(&f.path),
                        template_key: f.template.map(|t| t.key),
                        depends_on: Vec::new(),
                        on_failure: f.on_failure,
                    })
                    .collect(),
            })
        }
        Some(n) => Err(format!(
            "manifest.json version {n} is not supported (1 or 2)"
        )),
        None => Err("manifest.json has no version".into()),
    }
}

/// A stage id the orchestrator accepts (`safeStageID`), derived from a path.
pub fn stage_id_for(path: &str, taken: &mut std::collections::HashSet<String>) -> String {
    let base = path.rsplit('/').next().unwrap_or(path);
    let stem = base.split('.').next().unwrap_or(base);
    let mut id: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if !id.chars().next().is_some_and(|c| c.is_ascii_alphanumeric()) {
        id = format!("f{id}");
    }
    id.truncate(100);
    let mut candidate = id.clone();
    let mut n = 2;
    while !taken.insert(candidate.clone()) {
        candidate = format!("{id}-{n}");
        n += 1;
    }
    candidate
}

/// One stage of a rewritten v1 manifest.
#[derive(Debug, Clone)]
pub struct StagePlan {
    pub id: String,
    pub path: String,
    pub template_key: String,
    pub depends_on: Vec<String>,
    pub on_failure: Option<String>,
}

/// A v1 manifest (only the fields the orchestrator's strict decoder knows).
pub fn manifest_v1(
    package_key: Option<&str>,
    on_stage_failure: &str,
    stages: &[StagePlan],
) -> Value {
    let mut m = json!({
        "version": 1,
        "onStageFailure": on_stage_failure,
        "stages": stages.iter().map(|s| {
            let mut st = json!({"id": s.id, "file": s.path, "templateKey": s.template_key});
            if !s.depends_on.is_empty() {
                st["dependsOn"] = json!(s.depends_on);
            }
            if let Some(f) = &s.on_failure {
                st["onStageFailure"] = json!(f);
            }
            st
        }).collect::<Vec<_>>(),
    });
    if let Some(k) = package_key.filter(|k| !k.is_empty()) {
        m["batchId"] = json!(k);
    }
    m
}

// ---------------------------------------------------------------------------
// First N records of a file (test runs)
// ---------------------------------------------------------------------------

/// The first `n` records of a source file, in the same format, so a test
/// run reads exactly those records. `truncated` says `bytes` is only the
/// start of the file: a trailing partial record is then dropped.
pub fn head_records(
    format: &str,
    bytes: &[u8],
    n: usize,
    record_tag: &str,
    truncated: bool,
) -> Result<(Vec<u8>, usize), String> {
    match format {
        "json" => head_json(bytes, n, truncated),
        "xml" => head_xml(bytes, n, record_tag),
        _ => head_csv(bytes, n, truncated),
    }
}

fn head_csv(bytes: &[u8], n: usize, truncated: bool) -> Result<(Vec<u8>, usize), String> {
    let delim = crate::sampling::csv::detect_delimiter(bytes);
    let mut rdr = ::csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .delimiter(delim)
        .from_reader(Cursor::new(bytes));
    let mut rec = ::csv::ByteRecord::new();
    // Record start offsets: [header, r1, r2, ...] and the end of the last.
    let mut ends = Vec::new();
    while ends.len() <= n {
        match rdr.read_byte_record(&mut rec) {
            Ok(true) => ends.push(rdr.position().byte() as usize),
            Ok(false) => break,
            Err(e) if truncated => {
                tracing::debug!(error = %e, "csv head: stopping at a partial record");
                break;
            }
            Err(e) => return Err(format!("csv: {e}")),
        }
    }
    if ends.is_empty() {
        return Err("the file has no header row".into());
    }
    // On a truncated read the last record seen may be cut off.
    if truncated && ends.len() <= n && ends.len() > 1 && *ends.last().unwrap() >= bytes.len() {
        ends.pop();
    }
    let end = *ends.last().unwrap();
    let mut out = bytes[..end.min(bytes.len())].to_vec();
    if !out.ends_with(b"\n") {
        out.push(b'\n');
    }
    Ok((out, ends.len() - 1))
}

fn head_json(bytes: &[u8], n: usize, truncated: bool) -> Result<(Vec<u8>, usize), String> {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace() && *b != 0xEF && *b != 0xBB && *b != 0xBF)
        .ok_or("the file is empty")?;
    let array = bytes[start] == b'[';
    let mut pos = if array { start + 1 } else { start };
    let mut items: Vec<&[u8]> = Vec::new();
    while items.len() < n {
        while pos < bytes.len() && (bytes[pos].is_ascii_whitespace() || bytes[pos] == b',') {
            pos += 1;
        }
        if pos >= bytes.len() || (array && bytes[pos] == b']') {
            break;
        }
        let mut it = serde_json::Deserializer::from_slice(&bytes[pos..]).into_iter::<Value>();
        match it.next() {
            Some(Ok(_)) => {
                let end = pos + it.byte_offset();
                items.push(&bytes[pos..end]);
                pos = end;
            }
            Some(Err(_)) | None if truncated => break,
            Some(Err(e)) => return Err(format!("json: {e}")),
            None => break,
        }
    }
    let mut out = Vec::new();
    if array {
        out.extend_from_slice(b"[\n");
        for (i, item) in items.iter().enumerate() {
            if i > 0 {
                out.extend_from_slice(b",\n");
            }
            out.extend_from_slice(item.trim_ascii());
        }
        out.extend_from_slice(b"\n]\n");
    } else {
        for item in &items {
            out.extend_from_slice(item.trim_ascii());
            out.push(b'\n');
        }
    }
    Ok((out, items.len()))
}

fn head_xml(bytes: &[u8], n: usize, record_tag: &str) -> Result<(Vec<u8>, usize), String> {
    use quick_xml::events::Event;
    let tag = if record_tag.is_empty() {
        "record"
    } else {
        record_tag
    };
    let mut reader = quick_xml::Reader::from_reader(bytes);
    let mut writer = quick_xml::Writer::new(Vec::new());
    let mut buf = Vec::new();
    let mut open: Vec<Vec<u8>> = Vec::new();
    let mut records = 0usize;
    // Depth of the record element being skipped (records after the n-th).
    let mut skipping: Option<usize> = None;
    loop {
        let ev = match reader.read_event_into(&mut buf) {
            Ok(Event::Eof) => break,
            Ok(ev) => ev,
            // A truncated read ends mid-document; close what is open.
            Err(_) => break,
        };
        let mut write = skipping.is_none();
        match &ev {
            Event::Start(e) => {
                let name = e.name().as_ref().to_vec();
                if skipping.is_none() && name == tag.as_bytes() && records >= n {
                    skipping = Some(open.len());
                    write = false;
                }
                open.push(name);
            }
            Event::End(e) => {
                open.pop();
                if skipping == Some(open.len()) {
                    skipping = None;
                    write = false;
                } else if write && e.name().as_ref() == tag.as_bytes() {
                    records += 1;
                }
            }
            Event::Empty(e) if write && e.name().as_ref() == tag.as_bytes() => {
                if records >= n {
                    write = false;
                } else {
                    records += 1;
                }
            }
            _ => {}
        }
        if write {
            writer.write_event(ev).map_err(|e| format!("xml: {e}"))?;
        } else {
            drop(ev);
        }
        buf.clear();
    }
    // Close anything a truncated read left open.
    while let Some(name) = open.pop() {
        if skipping.is_some_and(|d| open.len() >= d) {
            continue;
        }
        let name = String::from_utf8_lossy(&name).into_owned();
        writer
            .write_event(Event::End(quick_xml::events::BytesEnd::new(name)))
            .map_err(|e| format!("xml: {e}"))?;
    }
    let mut out = writer.into_inner();
    out.push(b'\n');
    Ok((out, records))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tar_entry(name: &str, data: &[u8]) -> Vec<u8> {
        let mut h = [0u8; 512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        h[100..107].copy_from_slice(b"0000644");
        let size = format!("{:011o}", data.len());
        h[124..135].copy_from_slice(size.as_bytes());
        h[156] = b'0';
        h[257..262].copy_from_slice(b"ustar");
        h[148..156].copy_from_slice(b"        ");
        let sum: u32 = h.iter().map(|b| *b as u32).sum();
        h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
        let mut out = h.to_vec();
        out.extend_from_slice(data);
        out.resize(out.len() + (512 - data.len() % 512) % 512, 0);
        out
    }

    pub fn tar_gz(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut tar = Vec::new();
        for (n, d) in files {
            tar.extend(tar_entry(n, d));
        }
        tar.extend([0u8; 1024]);
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(&tar).unwrap();
        gz.finish().unwrap()
    }

    #[test]
    fn reads_tar_gz_and_zip_packages() {
        let files: &[(&str, &[u8])] = &[
            ("manifest.json", br#"{"version":1,"stages":[{"id":"g","file":"data/guests.csv","templateKey":"rt_g"}]}"#),
            ("./data/guests.csv", b"email,name\na@x,A\n"),
            ("__MACOSX/._guests.csv", b"junk"),
        ];
        let tgz = tar_gz(files);
        let e = read_archive(ArchiveKind::TarGz, &tgz, Some(5)).unwrap();
        assert_eq!(e.len(), 2);
        assert_eq!(e[1].path, "data/guests.csv");
        assert_eq!(e[1].data, b"email");
        assert_eq!(e[1].size, 17);
        assert!(!e[1].complete());

        let zip = write_zip(&[
            ("manifest.json".into(), files[0].1.to_vec()),
            ("data/guests.csv".into(), files[1].1.to_vec()),
        ])
        .unwrap();
        let e = read_archive(ArchiveKind::Zip, &zip, None).unwrap();
        assert_eq!(e.len(), 2);
        assert_eq!(e[1].data, files[1].1);
        let m = parse_manifest(&e[0].data).unwrap();
        assert_eq!(m.files[0].template_key.as_deref(), Some("rt_g"));
    }

    #[test]
    fn rejects_unsafe_paths() {
        let tgz = tar_gz(&[("../etc/passwd", b"x")]);
        assert!(read_archive(ArchiveKind::TarGz, &tgz, None).is_err());
        assert!(!valid_rel_path("/abs"));
        assert!(valid_rel_path("a/b.csv"));
    }

    #[test]
    fn stage_ids_are_safe_and_unique() {
        let mut taken = Default::default();
        assert_eq!(stage_id_for("data/guests.csv", &mut taken), "guests");
        assert_eq!(stage_id_for("other/guests.csv", &mut taken), "guests-2");
        assert_eq!(stage_id_for("_x y.json", &mut taken), "f_x_y");
    }

    #[test]
    fn head_keeps_the_first_records() {
        let csv = b"id,note\n1,\"multi\nline\"\n2,b\n3,c\n";
        let (out, n) = head_records("csv", csv, 2, "", false).unwrap();
        assert_eq!(n, 2);
        assert_eq!(out, b"id,note\n1,\"multi\nline\"\n2,b\n");

        let (out, n) =
            head_records("json", br#"[{"a":1}, {"a":2},{"a":3}]"#, 2, "", false).unwrap();
        assert_eq!(n, 2);
        let v: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(v, json!([{"a":1},{"a":2}]));

        let (out, n) =
            head_records("json", b"{\"a\":1}\n{\"a\":2}\n{\"a\":3}\n", 1, "", false).unwrap();
        assert_eq!((out.as_slice(), n), (&b"{\"a\":1}\n"[..], 1));

        let xml = b"<rates><rate><c>A</c></rate><rate><c>B</c></rate><rate/></rates>";
        let (out, n) = head_records("xml", xml, 1, "rate", false).unwrap();
        assert_eq!(n, 1);
        assert_eq!(
            String::from_utf8(out).unwrap().trim(),
            "<rates><rate><c>A</c></rate></rates>"
        );
    }

    #[test]
    fn head_of_a_truncated_csv_drops_the_partial_record() {
        let (out, n) = head_records("csv", b"a,b\n1,2\n3,", 5, "", true).unwrap();
        assert_eq!(n, 1);
        assert_eq!(out, b"a,b\n1,2\n");
    }
}
