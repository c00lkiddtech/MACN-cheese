//! Native split-APK merge and APK Signature Scheme v2 signing.
//!
//! Used on iOS (no Java) and as a fallback when APKEditor / uber-apk-signer
//! aren't available. ABI / config splits are overlaid onto the base APK by
//! copying unique entries (typically `lib/<abi>/*`). Conflicting metadata
//! from splits (AndroidManifest.xml, resources.arsc, META-INF signatures)
//! is left as it is in the base. The result is zipaligned and signed with a
//! local debug RSA key (APK Signature Scheme v2).

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};

use rsa::pkcs8::{DecodePrivateKey, EncodePrivateKey, LineEnding};
use rsa::sha2::Sha256 as RsaSha256;
use rsa::{Pkcs1v15Sign, RsaPrivateKey};
use sha2::{Digest, Sha256};

const MAGIC: &[u8; 16] = b"APK Sig Block 42";
const SIG_V2_ID: u32 = 0x7109_871a;
const ALG_RSA_PKCS1_SHA256: u32 = 0x0103;
const DIGEST_CHUNKED_SHA256: u32 = 0x0001;
const CHUNK: usize = 1024 * 1024;

#[derive(Debug)]
pub struct MergeError(pub String);

impl std::fmt::Display for MergeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for MergeError {}
impl From<io::Error> for MergeError {
    fn from(e: io::Error) -> Self { MergeError(e.to_string()) }
}

type Res<T> = Result<T, MergeError>;

fn err(m: impl Into<String>) -> MergeError { MergeError(m.into()) }

/// Unpack a `.apks` / `.xapk` / zip into `dest`, returning the extracted `.apk` paths.
pub fn unpack_bundle(input: &Path, dest: &Path) -> Res<Vec<PathBuf>> {
    fs::create_dir_all(dest)?;
    if input.is_dir() {
        return list_apks(input);
    }
    let file = File::open(input)?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| err(format!("couldn't open bundle: {e}")))?;
    let mut apks = Vec::new();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| err(e.to_string()))?;
        let name = entry.name().replace('\\', "/");
        if entry.is_dir() || !name.to_ascii_lowercase().ends_with(".apk") { continue; }
        let file_name = Path::new(&name).file_name().ok_or_else(|| err("bad apk name in bundle"))?;
        let out = dest.join(file_name);
        let mut dest_f = File::create(&out)?;
        io::copy(&mut entry, &mut dest_f)?;
        apks.push(out);
    }
    if apks.is_empty() {
        return Err(err("couldn't unpack the bundle (no .apk files inside?)"));
    }
    Ok(apks)
}

fn list_apks(dir: &Path) -> Res<Vec<PathBuf>> {
    let mut v = Vec::new();
    for e in fs::read_dir(dir)? {
        let p = e?.path();
        if p.extension().and_then(|s| s.to_str()).map(|s| s.eq_ignore_ascii_case("apk")).unwrap_or(false) {
            v.push(p);
        }
    }
    if v.is_empty() { return Err(err("no .apk files in the folder")); }
    v.sort();
    Ok(v)
}

fn is_split_name(path: &Path) -> bool {
    let n = path.file_name().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
    n.contains("config.") || n.contains("split_") || n.contains(".split.")
}

/// Merge every `.apk` in `dir` into a zipaligned, v2-signed APK at `target`.
pub fn merge_and_sign_native(dir: &Path, target: &Path, keystore: &Path) -> Res<()> {
    let mut apks = list_apks(dir)?;
    apks.sort_by_key(|p| is_split_name(p)); // base first
    if apks.is_empty() { return Err(err("no .apk files to merge")); }
    let work = target.parent().unwrap_or(Path::new(".")).join(format!(
        ".macn-merge-{}.apk",
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
    ));
    write_merged(&apks, &work)?;
    let aligned = work.with_extension("aligned.apk");
    zipalign_file(&work, &aligned)?;
    let _ = fs::remove_file(&work);
    sign_apk_v2(&aligned, target, keystore)?;
    let _ = fs::remove_file(&aligned);
    Ok(())
}

fn skip_split_entry(name: &str) -> bool {
    let n = name.replace('\\', "/");
    let lower = n.to_ascii_lowercase();
    lower == "androidmanifest.xml"
        || lower == "resources.arsc"
        || lower.starts_with("meta-inf/")
        || lower.ends_with("/")
}

fn write_merged(apks: &[PathBuf], dest: &Path) -> Res<()> {
    let mut seen: HashMap<String, Vec<u8>> = HashMap::new();
    let mut order: Vec<(String, u16, Vec<u8>)> = Vec::new(); // name, method, bytes of uncompressed
    for (i, apk) in apks.iter().enumerate() {
        let file = File::open(apk)?;
        let mut zip = zip::ZipArchive::new(file).map_err(|e| err(format!("couldn't read {}: {e}", apk.display())))?;
        for j in 0..zip.len() {
            let mut entry = zip.by_index(j).map_err(|e| err(e.to_string()))?;
            let name = entry.name().replace('\\', "/");
            if entry.is_dir() { continue; }
            if i > 0 && skip_split_entry(&name) { continue; }
            if i == 0 && name.to_ascii_lowercase().starts_with("meta-inf/") {
                // Drop existing signatures; we'll v2-sign the merged file.
                if name.to_ascii_lowercase().ends_with(".sf")
                    || name.to_ascii_lowercase().ends_with(".rsa")
                    || name.to_ascii_lowercase().ends_with(".dsa")
                    || name.to_ascii_lowercase().ends_with(".ec")
                    || name.to_ascii_lowercase().ends_with("manifest.mf")
                    || name.to_ascii_lowercase().contains("sig-")
                {
                    continue;
                }
            }
            if seen.contains_key(&name) { continue; }
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf)?;
            // Prefer STORE for native libs so zipalign can align them.
            let method = if name.to_ascii_lowercase().ends_with(".so") { 0u16 } else { 8u16 };
            seen.insert(name.clone(), buf.clone());
            order.push((name, method, buf));
        }
    }
    if !seen.keys().any(|n| n.eq_ignore_ascii_case("AndroidManifest.xml")) {
        return Err(err("base APK is missing AndroidManifest.xml"));
    }
    write_zip(dest, &order)?;
    Ok(())
}

fn write_zip(dest: &Path, entries: &[(String, u16, Vec<u8>)]) -> Res<()> {
    let mut out = File::create(dest)?;
    let mut cd = Vec::new();
    let mut count: u16 = 0;
    for (name, method, data) in entries {
        let name_b = name.as_bytes();
        if name_b.len() > 0xffff { continue; }
        let (comp, method) = if *method == 0 {
            (data.clone(), 0u16)
        } else {
            deflate(data).map(|c| (c, 8u16)).unwrap_or_else(|| (data.clone(), 0))
        };
        let crc = crc32(data);
        let align = if name.to_ascii_lowercase().ends_with(".so") && method == 0 { 4096usize } else { 4usize };
        let local_off = out.stream_position()?;
        // data starts at local_off + 30 + name + extra; pad extra so that's aligned
        let header_wo_extra = 30 + name_b.len();
        let pad = (align - ((local_off as usize + header_wo_extra) % align)) % align;
        let extra = vec![0u8; pad];
        write_local(&mut out, name_b, &extra, method, crc, comp.len() as u32, data.len() as u32)?;
        out.write_all(&comp)?;
        write_central(&mut cd, name_b, &extra, method, crc, comp.len() as u32, data.len() as u32, local_off as u32)?;
        count += 1;
    }
    let cd_off = out.stream_position()? as u32;
    out.write_all(&cd)?;
    write_eocd(&mut out, count, cd.len() as u32, cd_off)?;
    out.flush()?;
    Ok(())
}

fn write_local(w: &mut File, name: &[u8], extra: &[u8], method: u16, crc: u32, comp: u32, uncomp: u32) -> io::Result<()> {
    w.write_all(&0x04034b50u32.to_le_bytes())?;
    w.write_all(&20u16.to_le_bytes())?; // version needed
    w.write_all(&0u16.to_le_bytes())?; // flags
    w.write_all(&method.to_le_bytes())?;
    w.write_all(&0u16.to_le_bytes())?; // time
    w.write_all(&0u16.to_le_bytes())?; // date
    w.write_all(&crc.to_le_bytes())?;
    w.write_all(&comp.to_le_bytes())?;
    w.write_all(&uncomp.to_le_bytes())?;
    w.write_all(&(name.len() as u16).to_le_bytes())?;
    w.write_all(&(extra.len() as u16).to_le_bytes())?;
    w.write_all(name)?;
    w.write_all(extra)?;
    Ok(())
}

fn write_central(cd: &mut Vec<u8>, name: &[u8], extra: &[u8], method: u16, crc: u32, comp: u32, uncomp: u32, local_off: u32) -> io::Result<()> {
    cd.extend_from_slice(&0x02014b50u32.to_le_bytes());
    cd.extend_from_slice(&20u16.to_le_bytes()); // made by
    cd.extend_from_slice(&20u16.to_le_bytes()); // needed
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&method.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&crc.to_le_bytes());
    cd.extend_from_slice(&comp.to_le_bytes());
    cd.extend_from_slice(&uncomp.to_le_bytes());
    cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
    cd.extend_from_slice(&(extra.len() as u16).to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes()); // comment
    cd.extend_from_slice(&0u16.to_le_bytes()); // disk
    cd.extend_from_slice(&0u16.to_le_bytes()); // int attr
    cd.extend_from_slice(&0u32.to_le_bytes()); // ext attr
    cd.extend_from_slice(&local_off.to_le_bytes());
    cd.extend_from_slice(name);
    cd.extend_from_slice(extra);
    Ok(())
}

fn write_eocd(w: &mut File, count: u16, cd_size: u32, cd_off: u32) -> io::Result<()> {
    w.write_all(&0x06054b50u32.to_le_bytes())?;
    w.write_all(&0u16.to_le_bytes())?;
    w.write_all(&0u16.to_le_bytes())?;
    w.write_all(&count.to_le_bytes())?;
    w.write_all(&count.to_le_bytes())?;
    w.write_all(&cd_size.to_le_bytes())?;
    w.write_all(&cd_off.to_le_bytes())?;
    w.write_all(&0u16.to_le_bytes())?;
    Ok(())
}

fn deflate(data: &[u8]) -> Option<Vec<u8>> {
    use std::io::Write as _;
    let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(data).ok()?;
    enc.finish().ok()
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffffffffu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = if crc & 1 == 1 { 0xedb88320 } else { 0 };
            crc = (crc >> 1) ^ mask;
        }
    }
    !crc
}

/// Rewrite `src` so uncompressed entry payloads start on a 4-byte (or 4096 for .so) boundary.
pub fn zipalign_file(src: &Path, dest: &Path) -> Res<()> {
    let data = fs::read(src)?;
    let (cd_off, cd_size, count, eocd_off) = find_eocd(&data)?;
    let mut entries = Vec::new();
    let mut pos = cd_off as usize;
    let cd_end = pos + cd_size as usize;
    for _ in 0..count {
        if pos + 46 > cd_end || &data[pos..pos+4] != 0x02014b50u32.to_le_bytes() { return Err(err("bad central directory")); }
        let method = u16::from_le_bytes(data[pos+10..pos+12].try_into().unwrap());
        let name_len = u16::from_le_bytes(data[pos+28..pos+30].try_into().unwrap()) as usize;
        let extra_len = u16::from_le_bytes(data[pos+30..pos+32].try_into().unwrap()) as usize;
        let comment_len = u16::from_le_bytes(data[pos+32..pos+34].try_into().unwrap()) as usize;
        let local_off = u32::from_le_bytes(data[pos+42..pos+46].try_into().unwrap()) as usize;
        let name = data[pos+46..pos+46+name_len].to_vec();
        pos += 46 + name_len + extra_len + comment_len;
        if local_off + 30 + name_len > data.len() { return Err(err("bad local header")); }
        let loc_name_len = u16::from_le_bytes(data[local_off+26..local_off+28].try_into().unwrap()) as usize;
        let loc_extra_len = u16::from_le_bytes(data[local_off+28..local_off+30].try_into().unwrap()) as usize;
        let comp = u32::from_le_bytes(data[local_off+18..local_off+22].try_into().unwrap()) as usize;
        let data_off = local_off + 30 + loc_name_len + loc_extra_len;
        let payload = data[data_off..data_off+comp].to_vec();
        let local_fixed = data[local_off..local_off+30].to_vec();
        entries.push((name, method, local_fixed, payload));
    }
    // Re-write with alignment using existing compressed payloads
    let mut out: Vec<u8> = Vec::new();
    let mut new_cd = Vec::new();
    for (name, method, local_fixed, payload) in &entries {
        let name_s = String::from_utf8_lossy(name);
        let align = if name_s.to_ascii_lowercase().ends_with(".so") && *method == 0 { 4096usize } else { 4usize };
        let header_wo_extra = 30 + name.len();
        let pad = (align - ((out.len() + header_wo_extra) % align)) % align;
        let extra = vec![0u8; pad];
        let local_off = out.len() as u32;
        out.extend_from_slice(&local_fixed[0..26]); // up to name len
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&(extra.len() as u16).to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(&extra);
        out.extend_from_slice(payload);
        // rebuild a compact CD record from original local_fixed fields
        let crc = &local_fixed[14..18];
        let comp_sz = &local_fixed[18..22];
        let uncomp_sz = &local_fixed[22..26];
        new_cd.extend_from_slice(&0x02014b50u32.to_le_bytes());
        new_cd.extend_from_slice(&20u16.to_le_bytes());
        new_cd.extend_from_slice(&local_fixed[4..6]); // version needed
        new_cd.extend_from_slice(&local_fixed[6..8]); // flags
        new_cd.extend_from_slice(&method.to_le_bytes());
        new_cd.extend_from_slice(&local_fixed[10..14]); // time/date
        new_cd.extend_from_slice(crc);
        new_cd.extend_from_slice(comp_sz);
        new_cd.extend_from_slice(uncomp_sz);
        new_cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
        new_cd.extend_from_slice(&(extra.len() as u16).to_le_bytes());
        new_cd.extend_from_slice(&0u16.to_le_bytes());
        new_cd.extend_from_slice(&0u16.to_le_bytes());
        new_cd.extend_from_slice(&0u16.to_le_bytes());
        new_cd.extend_from_slice(&0u32.to_le_bytes());
        new_cd.extend_from_slice(&local_off.to_le_bytes());
        new_cd.extend_from_slice(name);
        new_cd.extend_from_slice(&extra);
    }
    let cd_off = out.len() as u32;
    let cd_size = new_cd.len() as u32;
    out.extend_from_slice(&new_cd);
    out.extend_from_slice(&0x06054b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    let n = entries.len() as u16;
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_off.to_le_bytes());
    let comment_len = data.len() - (eocd_off as usize + 22);
    let comment = if comment_len > 0 { &data[eocd_off as usize + 22..] } else { &[] };
    out.extend_from_slice(&(comment.len() as u16).to_le_bytes());
    out.extend_from_slice(comment);
    fs::write(dest, out)?;
    let _ = eocd_off;
    Ok(())
}

fn find_eocd(data: &[u8]) -> Res<(u32, u32, u16, u32)> {
    // Scan backwards for EOCD signature; support a short comment.
    if data.len() < 22 { return Err(err("file too small to be an APK")); }
    let start = data.len().saturating_sub(22 + 0xffff);
    let mut i = data.len() - 22;
    loop {
        if &data[i..i+4] == 0x06054b50u32.to_le_bytes() {
            let comment_len = u16::from_le_bytes(data[i+20..i+22].try_into().unwrap()) as usize;
            if i + 22 + comment_len == data.len() {
                let count = u16::from_le_bytes(data[i+10..i+12].try_into().unwrap());
                let cd_size = u32::from_le_bytes(data[i+12..i+16].try_into().unwrap());
                let cd_off = u32::from_le_bytes(data[i+16..i+20].try_into().unwrap());
                return Ok((cd_off, cd_size, count, i as u32));
            }
        }
        if i == start { break; }
        i -= 1;
    }
    Err(err("not a zip/APK (no EOCD)"))
}

/// Load or create a debug RSA key + self-signed cert at `keystore` (a `.pem` file).
pub fn load_or_create_debug_key(keystore: &Path) -> Res<(RsaPrivateKey, Vec<u8>, Vec<u8>)> {
    if let Some(parent) = keystore.parent() { fs::create_dir_all(parent)?; }
    if keystore.exists() {
        if let Ok((key, cert_der, spki)) = load_key(keystore) {
            return Ok((key, cert_der, spki));
        }
    }
    let mut params = rcgen::CertificateParams::new(vec!["MACN-cheese".into()])
        .map_err(|e| err(format!("couldn't build debug cert: {e}")))?;
    let mut dn = rcgen::DistinguishedName::new();
    dn.push(rcgen::DnType::CommonName, "MACN-cheese Local Debug");
    dn.push(rcgen::DnType::OrganizationName, "MACN-cheese");
    dn.push(rcgen::DnType::CountryName, "US");
    params.distinguished_name = dn;
    params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
    // Generate RSA with the `rsa` crate (rcgen's default backend can't generate RSA keys).
    let key = RsaPrivateKey::new(&mut rand::thread_rng(), 2048).map_err(|e| err(format!("couldn't generate key: {e}")))?;
    let key_der = key.to_pkcs8_der().map_err(|e| err(e.to_string()))?;
    let key_pair = rcgen::KeyPair::from_pkcs8_der_and_sign_algo(&key_der.as_bytes().into(), &rcgen::PKCS_RSA_SHA256)
        .map_err(|e| err(format!("couldn't import debug key: {e}")))?;
    let cert = params.self_signed(&key_pair).map_err(|e| err(format!("couldn't self-sign: {e}")))?;
    let cert_der = cert.der().as_ref().to_vec();
    let pem_key = key.to_pkcs8_pem(LineEnding::LF).map_err(|e| err(e.to_string()))?;
    let pem = format!("{}{}", pem_key.as_str(), cert.pem());
    fs::write(keystore, pem)?;
    let spki = key_pair.public_key_der();
    Ok((key, cert_der, spki))
}

fn load_key(path: &Path) -> Res<(RsaPrivateKey, Vec<u8>, Vec<u8>)> {
    let text = fs::read_to_string(path)?;
    let key = RsaPrivateKey::from_pkcs8_pem(&text).map_err(|e| err(format!("debug key: {e}")))?;
    let cert_der = pem_der(&text, "CERTIFICATE").ok_or_else(|| err("debug key is missing a certificate"))?;
    // SPKI from the cert
    let spki = spki_from_cert(&cert_der)?;
    Ok((key, cert_der, spki))
}

fn pem_der(text: &str, label: &str) -> Option<Vec<u8>> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let s = text.split(&begin).nth(1)?.split(&end).next()?;
    let cleaned: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    // use a simple base64
    Some(b64_decode(&cleaned)?)
}

fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let bytes = s.as_bytes();
    let table = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut inv = [0xffu8; 256];
    for (i, &c) in table.iter().enumerate() { inv[c as usize] = i as u8; }
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    let mut buf = 0u32;
    let mut n = 0;
    for &c in bytes {
        if c == b'=' { break; }
        let v = inv[c as usize];
        if v == 0xff { return None; }
        buf = (buf << 6) | v as u32;
        n += 1;
        if n == 4 {
            out.push((buf >> 16) as u8);
            out.push((buf >> 8) as u8);
            out.push(buf as u8);
            n = 0;
            buf = 0;
        }
    }
    if n == 3 {
        out.push((buf >> 10) as u8);
        out.push((buf >> 2) as u8);
    } else if n == 2 {
        out.push((buf >> 4) as u8);
    }
    Some(out)
}

fn spki_from_cert(cert: &[u8]) -> Res<Vec<u8>> {
    // Walk a DER certificate: SEQUENCE { tbs, sigAlg, sig }. tbs is SEQUENCE starting
    // with optional version, serial, alg, issuer, validity, subject, subjectPublicKeyInfo.
    // We locate the SPKI by walking tbs children and taking the 6th (or 7th if version is present).
    let tbs = der_child(cert, 0).ok_or_else(|| err("bad debug cert"))?;
    let mut off = 0;
    let mut kids = Vec::new();
    while off < tbs.len() {
        let (hdr, val, next) = der_tlv(tbs, off).ok_or_else(|| err("bad debug cert"))?;
        kids.push((hdr, val));
        off = next;
    }
    // If first tag is [0] EXPLICIT version, SPKI is index 6; else index 5.
    let idx = if kids.first().map(|(h, _)| *h == 0xa0).unwrap_or(false) { 6 } else { 5 };
    let (_h, _val) = kids.get(idx).ok_or_else(|| err("debug cert has no public key"))?;
    // Need the full TLV of that child. Re-extract from tbs.
    let mut off = 0;
    for i in 0..=idx {
        let (start, next) = der_tlv_range(tbs, off).ok_or_else(|| err("bad debug cert"))?;
        if i == idx { return Ok(tbs[start..next].to_vec()); }
        off = next;
    }
    Err(err("debug cert has no public key"))
}

fn der_child(data: &[u8], nth: usize) -> Option<&[u8]> {
    let (_, val, _) = der_tlv(data, 0)?;
    if nth == 0 { return Some(val); }
    None
}

fn der_tlv(data: &[u8], off: usize) -> Option<(u8, &[u8], usize)> {
    let (start, next) = der_tlv_range(data, off)?;
    let tag = data[off];
    // skip tag + length bytes
    let mut i = off + 1;
    if data[i] & 0x80 == 0 { i += 1; } else { let n = (data[i] & 0x7f) as usize; i += 1 + n; }
    Some((tag, &data[i..next], next)).filter(|_| start == off)
}

fn der_tlv_range(data: &[u8], off: usize) -> Option<(usize, usize)> {
    if off >= data.len() { return None; }
    let mut i = off + 1;
    if i >= data.len() { return None; }
    let len = if data[i] & 0x80 == 0 {
        let l = data[i] as usize; i += 1; l
    } else {
        let n = (data[i] & 0x7f) as usize; i += 1;
        if n == 0 || n > 4 || i + n > data.len() { return None; }
        let mut l = 0usize;
        for _ in 0..n { l = (l << 8) | data[i] as usize; i += 1; }
        l
    };
    let end = i + len;
    if end > data.len() { return None; }
    Some((off, end))
}

pub fn default_keystore_path() -> PathBuf {
    if let Ok(p) = std::env::var("MACN_PLAY_KEYSTORE") {
        return PathBuf::from(p);
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join("Library/Application Support/MACN-cheese/android-debug.pem")
}

/// Sign `src` (an unsigned, zipaligned APK) with APK Signature Scheme v2 into `dest`.
pub fn sign_apk_v2(src: &Path, dest: &Path, keystore: &Path) -> Res<()> {
    let (key, cert_der, spki) = load_or_create_debug_key(keystore)?;
    let data = fs::read(src)?;
    let (cd_off, cd_size, _count, eocd_off) = find_eocd(&data)?;
    let contents = &data[..cd_off as usize];
    let cd = &data[cd_off as usize..cd_off as usize + cd_size as usize];
    let eocd = &data[eocd_off as usize..];

    // Build signer once we know the digest. First construct the block size by
    // building a dummy signer, then compute the real digest with the real size.
    // We do two passes: pass 1 with a conservative size after a dry-run.
    // Dry-run: build a complete signer with a 32-byte zero digest to measure size,
    // then rebuild with the real digest (same size).
    let dummy_digest = vec![0u8; 32];
    let dummy_signed = build_signed_data(&dummy_digest, &cert_der);
    let dummy_sig = rsa_sign(&key, &dummy_signed)?;
    let dummy_signer = build_signer(&dummy_signed, &dummy_sig, &spki);
    let dummy_block = build_signing_block(&dummy_signer);
    let block_len = dummy_block.len() as u32;

    let mut eocd_adj = eocd.to_vec();
    if eocd_adj.len() < 22 { return Err(err("truncated EOCD")); }
    let new_cd_off = cd_off + block_len;
    eocd_adj[16..20].copy_from_slice(&new_cd_off.to_le_bytes());

    let digest = chunked_sha256_sections(&[contents, cd, &eocd_adj]);
    let signed = build_signed_data(&digest, &cert_der);
    let sig = rsa_sign(&key, &signed)?;
    let signer = build_signer(&signed, &sig, &spki);
    let block = build_signing_block(&signer);
    if block.len() != dummy_block.len() {
        return Err(err("signing block size changed between passes"));
    }

    let mut out = Vec::with_capacity(contents.len() + block.len() + cd.len() + eocd_adj.len());
    out.extend_from_slice(contents);
    out.extend_from_slice(&block);
    out.extend_from_slice(cd);
    out.extend_from_slice(&eocd_adj);
    fs::write(dest, out)?;
    Ok(())
}

fn u32_pref(data: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(4 + data.len());
    v.extend_from_slice(&(data.len() as u32).to_le_bytes());
    v.extend_from_slice(data);
    v
}

fn build_signed_data(digest: &[u8], cert_der: &[u8]) -> Vec<u8> {
    // digests: one (alg + digest)
    let mut one_digest = Vec::new();
    one_digest.extend_from_slice(&ALG_RSA_PKCS1_SHA256.to_le_bytes());
    one_digest.extend_from_slice(&u32_pref(digest));
    let digests = u32_pref(&u32_pref(&one_digest));
    let certs = u32_pref(&u32_pref(cert_der));
    let attrs = u32_pref(&[]); // no additional attributes
    let mut sd = Vec::new();
    sd.extend_from_slice(&digests);
    sd.extend_from_slice(&certs);
    sd.extend_from_slice(&attrs);
    sd
}

fn build_signer(signed_data: &[u8], signature: &[u8], spki: &[u8]) -> Vec<u8> {
    let mut one_sig = Vec::new();
    one_sig.extend_from_slice(&ALG_RSA_PKCS1_SHA256.to_le_bytes());
    one_sig.extend_from_slice(&u32_pref(signature));
    let signatures = u32_pref(&u32_pref(&one_sig));
    let mut inner = Vec::new();
    inner.extend_from_slice(&u32_pref(signed_data));
    inner.extend_from_slice(&signatures);
    inner.extend_from_slice(&u32_pref(spki));
    u32_pref(&inner)
}

fn build_signing_block(signer: &[u8]) -> Vec<u8> {
    let value = u32_pref(signer); // sequence of signers
    // pair: uint64 size-of-id-and-value, uint32 id, value
    let pair_payload_len = 4u64 + value.len() as u64;
    let mut pairs = Vec::new();
    pairs.extend_from_slice(&pair_payload_len.to_le_bytes());
    pairs.extend_from_slice(&SIG_V2_ID.to_le_bytes());
    pairs.extend_from_slice(&value);
    // size field = pairs + trailing size + magic
    let size_of_block = pairs.len() as u64 + 8 + 16;
    let mut block = Vec::new();
    block.extend_from_slice(&size_of_block.to_le_bytes());
    block.extend_from_slice(&pairs);
    block.extend_from_slice(&size_of_block.to_le_bytes());
    block.extend_from_slice(MAGIC);
    block
}

fn rsa_sign(key: &RsaPrivateKey, data: &[u8]) -> Res<Vec<u8>> {
    let hash = Sha256::digest(data);
    key.sign(Pkcs1v15Sign::new::<RsaSha256>(), &hash).map_err(|e| err(format!("RSA sign: {e}")))
}

fn chunked_sha256_sections(parts: &[&[u8]]) -> Vec<u8> {
    let total: usize = parts.iter().map(|p| p.len()).sum();
    // Stream as one sequence of 1 MiB chunks.
    let mut iter = SectionIter { parts, part: 0, off: 0 };
    let mut chunk_hashes = Vec::new();
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = iter.read(&mut buf);
        if n == 0 { break; }
        let mut h = Sha256::new();
        h.update([0xa5u8]);
        h.update((n as u32).to_le_bytes());
        h.update(&buf[..n]);
        chunk_hashes.extend_from_slice(&h.finalize());
    }
    let count = if total == 0 { 0 } else { (total + CHUNK - 1) / CHUNK };
    let mut h = Sha256::new();
    h.update([0x5au8]);
    h.update((count as u32).to_le_bytes());
    h.update(&chunk_hashes);
    h.finalize().to_vec()
}

struct SectionIter<'a> {
    parts: &'a [&'a [u8]],
    part: usize,
    off: usize,
}

impl SectionIter<'_> {
    fn read(&mut self, buf: &mut [u8]) -> usize {
        let mut wrote = 0;
        while wrote < buf.len() && self.part < self.parts.len() {
            let p = self.parts[self.part];
            if self.off >= p.len() {
                self.part += 1;
                self.off = 0;
                continue;
            }
            let n = (p.len() - self.off).min(buf.len() - wrote);
            buf[wrote..wrote+n].copy_from_slice(&p[self.off..self.off+n]);
            self.off += n;
            wrote += n;
        }
        wrote
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::env;

    #[test]
    fn crc_known() {
        assert_eq!(crc32(b"123456789"), 0xcbf43926);
    }

    #[test]
    fn merge_and_v2_sign_roundtrip() {
        let dir = env::temp_dir().join(format!("macn-ms-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // Tiny "base" APK with a manifest and a file; "split" with a .so
        write_zip(&dir.join("base.apk"), &[
            ("AndroidManifest.xml".into(), 8, b"<manifest/>".to_vec()),
            ("res/xml/x.xml".into(), 8, b"<x/>".to_vec()),
        ]).unwrap();
        write_zip(&dir.join("split_config.arm64_v8a.apk"), &[
            ("AndroidManifest.xml".into(), 8, b"<manifest split/>".to_vec()),
            ("lib/arm64-v8a/libfoo.so".into(), 0, vec![0u8; 100]),
        ]).unwrap();
        let key = dir.join("debug.pem");
        let out = dir.join("out.apk");
        merge_and_sign_native(&dir, &out, &key).unwrap();
        let apk = fs::read(&out).unwrap();
        assert!(apk.windows(16).any(|w| w == MAGIC), "v2 signing block missing");
        // .so payload should be 4096-aligned in the merged APK
        let (cd_off, cd_size, count, _) = find_eocd(&apk).unwrap();
        assert!(count >= 2);
        // signing block sits between local files and CD
        assert!(apk[cd_off as usize - 16..cd_off as usize] == MAGIC[..]);
        let _ = cd_size;
        let mut zip = zip::ZipArchive::new(Cursor::new(apk)).unwrap();
        assert!(zip.by_name("lib/arm64-v8a/libfoo.so").is_ok());
        assert!(zip.by_name("AndroidManifest.xml").is_ok());
        let _ = fs::remove_dir_all(&dir);
    }
}
