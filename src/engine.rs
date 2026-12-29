//! Lógica: empareja cada foto/video con su JSON de Google Takeout y le copia la metadata.
//! Escribe solo lo que falta o es distinto. Una fecha que difiere en horas exactas se toma por un
//! cambio de zona horaria y no se toca. Antes de sustituir una foto se comprueba que la imagen
//! sigue idéntica.

use crate::lang::{t, tf};
use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Local, TimeZone, Utc};
use little_exif::exif_tag::ExifTag;
use little_exif::filetype::FileExtension;
use little_exif::metadata::Metadata;
use little_exif::rational::uR64;
use rayon::prelude::*;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering::Relaxed};

/// Bytes leídos y escritos por la app (para el medidor de MB/s).
pub static BYTES_READ: AtomicU64 = AtomicU64::new(0);
pub static BYTES_WRITTEN: AtomicU64 = AtomicU64::new(0);
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

// ---------------------------------------------------------------- JSON de Google

#[derive(Deserialize, Default)]
struct Sidecar {
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: String,
    #[serde(rename = "photoTakenTime")]
    taken: Option<Ts>,
    #[serde(rename = "creationTime")]
    created: Option<Ts>,
    #[serde(rename = "geoData")]
    geo: Option<Geo>,
    #[serde(rename = "geoDataExif")]
    geo_exif: Option<Geo>,
    #[serde(default)]
    people: Vec<Person>,
}
#[derive(Deserialize, Default)]
struct Person {
    #[serde(default)]
    name: String,
}
#[derive(Deserialize)]
struct Ts {
    timestamp: String,
}
#[derive(Deserialize, Clone, Copy)]
struct Geo {
    latitude: f64,
    longitude: f64,
    #[serde(default)]
    altitude: f64,
}

impl Sidecar {
    fn time(&self) -> Option<DateTime<Utc>> {
        let t = self.taken.as_ref().or(self.created.as_ref())?;
        let secs: i64 = t.timestamp.trim().parse().ok()?;
        if secs <= 0 {
            return None;
        }
        Utc.timestamp_opt(secs, 0).single()
    }
    /// Nombres de las personas etiquetadas en Google Fotos (sin repetir).
    fn people(&self) -> Vec<String> {
        let mut v: Vec<String> = Vec::new();
        for n in self.people.iter().map(|x| x.name.trim()).filter(|n| !n.is_empty()) {
            if !v.iter().any(|x| x == n) {
                v.push(n.to_string());
            }
        }
        v
    }
    fn geo(&self) -> Option<Geo> {
        [self.geo, self.geo_exif].into_iter().flatten().find(|g| g.latitude != 0.0 || g.longitude != 0.0)
    }
}

fn read_sidecar(p: &Path) -> Result<Sidecar> {
    let bytes = fs::read(p)?;
    BYTES_READ.fetch_add(bytes.len() as u64, Relaxed);
    Ok(serde_json::from_slice(&bytes)?)
}

// ---------------------------------------------------------------- emparejar archivo ↔ JSON

const EDIT_SUFFIXES: [&str; 6] = ["-edited", "-editado", "-editada", "-bearbeitet", "-modifié", "-modificato"];

fn trunc(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Recorta contando como Google: en unidades UTF-16 (un emoji cuenta 2).
fn trunc16(s: &str, n: usize) -> String {
    let mut used = 0;
    let mut out = String::new();
    for c in s.chars() {
        used += c.len_utf16();
        if used > n {
            break;
        }
        out.push(c);
    }
    out
}

/// Separa "nombre(3)" en ("nombre", Some("3")).
fn split_dup(stem: &str) -> (&str, Option<&str>) {
    if let Some(stripped) = stem.strip_suffix(')')
        && let Some(i) = stripped.rfind('(')
    {
        let n = &stripped[i + 1..];
        if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) {
            return (&stem[..i], Some(n));
        }
    }
    (stem, None)
}

fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

/// Nombres de JSON posibles para un archivo, en orden de preferencia.
/// Google recorta el nombre del JSON a 51 caracteres (46 + ".json") y pone el "(n)"
/// de los duplicados justo antes de ".json".
fn candidates(name: &str) -> Vec<String> {
    let (stem, ext) = split_ext(name);
    let (base, dup) = split_dup(stem);
    // El "(n)" de los duplicados va antes de ".json"; a veces con un espacio delante:
    // "x (2).jpg" -> "x.jpg.supplemen (2).json".
    let dups: Vec<String> = match dup {
        Some(n) if base.ends_with(' ') => vec![format!(" ({n})"), format!("({n})")],
        Some(n) => vec![format!("({n})"), format!(" ({n})")],
        None => vec![],
    };
    let base_t = base.trim_end();
    let mut originals: Vec<(String, String)> = vec![(name.to_string(), String::new())];
    for d in dups.iter().rev() {
        originals.insert(0, (format!("{base_t}{ext}"), d.clone()));
    }
    let with_dup = |o: String, v: &mut Vec<(String, String)>| {
        for d in &dups {
            v.push((o.clone(), d.clone()));
        }
        if dups.is_empty() {
            v.push((o, String::new()));
        }
    };
    for suf in EDIT_SUFFIXES {
        if let Some(b) = base_t.strip_suffix(suf) {
            with_dup(format!("{b}{ext}"), &mut originals);
            originals.push((format!("{b}{ext}"), String::new()));
        }
    }
    // Archivos sin extensión: Google a veces los deja junto al ".jpg" que tiene el JSON.
    if ext.is_empty() {
        for e in [".jpg", ".jpeg", ".heic", ".mp4", ".png"] {
            with_dup(format!("{base_t}{e}"), &mut originals);
        }
    }
    // Google a veces nombra el JSON con el título sin extensión.
    let no_ext: Vec<(String, String)> = originals
        .iter()
        .filter_map(|(o, n)| {
            let (s, e) = split_ext(o);
            (!e.is_empty()).then(|| (s.to_string(), n.clone()))
        })
        .collect();
    originals.extend(no_ext);
    let mut out = Vec::new();
    for (orig, n) in &originals {
        for suffix in [".supplemental-metadata", ""] {
            let full = format!("{orig}{suffix}");
            for k in [46, 47] {
                for t in [trunc(&full, k), trunc16(&full, k)] {
                    // Google quita los espacios del final: "titulo .mp4" -> "titulo.json"
                    out.push(format!("{}{n}.json", t.trim_end()));
                    out.push(format!("{t}{n}.json"));
                }
            }
            out.push(format!("{}{n}.json", full.trim_end()));
            out.push(format!("{full}{n}.json"));
        }
    }
    let mut seen = HashSet::new();
    out.retain(|c| seen.insert(c.to_lowercase()));
    out
}

// ---------------------------------------------------------------- tipos de archivo

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Jpeg,
    Png,
    Webp,
    Heif,
    Gif,
    Video,
    Other,
}

fn sniff(p: &Path) -> Kind {
    let mut b = [0u8; 16];
    let n = File::open(p).and_then(|mut f| f.read(&mut b)).unwrap_or(0);
    if n < 12 {
        return Kind::Other;
    }
    if b[0] == 0xFF && b[1] == 0xD8 {
        Kind::Jpeg
    } else if &b[..4] == b"\x89PNG" {
        Kind::Png
    } else if &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Kind::Webp
    } else if &b[..6] == b"GIF89a" || &b[..6] == b"GIF87a" {
        Kind::Gif
    } else if &b[4..8] == b"ftyp" {
        match &b[8..12] {
            b"heic" | b"heix" | b"mif1" | b"msf1" | b"heim" | b"heis" | b"avif" => Kind::Heif,
            _ => Kind::Video,
        }
    } else {
        Kind::Other
    }
}

// ---------------------------------------------------------------- comparar fechas

/// Resultado de comparar la fecha que ya tiene el archivo con la del JSON.
enum DateCmp {
    Same,
    /// Distinta en segundos o minutos: se corrige.
    Differs,
    /// Distinta en horas exactas (o cuartos de hora): seguramente la zona horaria. No se toca.
    Zone(i64),
}

/// `diff` = segundos entre la fecha del archivo y la del JSON.
fn classify(diff: i64) -> DateCmp {
    let d = diff.abs();
    if d == 0 {
        return DateCmp::Same; // aunque sea 1 segundo de diferencia, se corrige
    }
    let r = d % 900; // las zonas horarias van en múltiplos de 15 min
    if (900..=26 * 3600).contains(&d) && (r <= 1 || r >= 899) { DateCmp::Zone(diff) } else { DateCmp::Differs }
}

/// Desempate de zona horaria con la fecha del nombre del archivo: si el nombre coincide
/// con Google (±2 min) y no con la hora interna, la interna está mal y se corrige.
fn google_wins(hint: Option<DateTime<Utc>>, google: DateTime<Utc>, own: DateTime<Utc>) -> bool {
    hint.is_some_and(|n| (n - google).num_seconds().abs() <= 120 && (n - own).num_seconds().abs() > 120)
}

/// "2 h", "5 h 30 min", "-1 h"
fn zone_text(diff: i64) -> String {
    let m = (diff.abs() + 450) / 900 * 15;
    let sign = if diff < 0 { "-" } else { "+" };
    if m % 60 == 0 { format!("{sign}{} h", m / 60) } else { format!("{sign}{} h {} min", m / 60, m % 60) }
}

// ---------------------------------------------------------------- EXIF (JPG/PNG/WebP)

#[derive(Default)]
struct Wrote {
    date: bool,     // fecha añadida (no tenía)
    date_fix: bool, // fecha corregida (era distinta)
    gps: bool,      // lugar añadido o corregido
    desc: bool,     // descripción añadida o corregida
    people: bool,   // personas añadidas
    /// Hay personas en el .json que no se pueden guardar dentro de este archivo.
    people_out: bool,
    zone: Option<(DateTime<Utc>, String)>, // zona horaria distinta: (fecha propia, texto)
}

impl Wrote {
    fn any(&self) -> bool {
        self.date || self.date_fix || self.gps || self.desc || self.people
    }
    fn exif(&self) -> bool {
        self.date || self.date_fix || self.gps || self.desc
    }
}

fn dms(v: f64) -> Vec<uR64> {
    let v = v.abs();
    let d = v.floor();
    let mf = (v - d) * 60.0;
    let mi = mf.floor();
    let s = (mf - mi) * 60.0;
    vec![
        uR64 { nominator: d as u32, denominator: 1 },
        uR64 { nominator: mi as u32, denominator: 1 },
        uR64 { nominator: (s * 10000.0).round() as u32, denominator: 10000 },
    ]
}

fn exif_str(m: &Metadata, t: ExifTag) -> Option<String> {
    let s = match m.get_tag(&t).next()? {
        ExifTag::DateTimeOriginal(s)
        | ExifTag::OffsetTimeOriginal(s)
        | ExifTag::ImageDescription(s)
        | ExifTag::GPSLatitudeRef(s)
        | ExifTag::GPSLongitudeRef(s) => s.clone(),
        _ => return None,
    };
    let s = s.trim_matches(|c: char| c == '\0' || c.is_whitespace()).to_string();
    (!s.is_empty()).then_some(s)
}

fn exif_coord(m: &Metadata, t: ExifTag, r: ExifTag, neg: &str) -> Option<f64> {
    let v = match m.get_tag(&t).next()? {
        ExifTag::GPSLatitude(v) | ExifTag::GPSLongitude(v) => v.clone(),
        _ => return None,
    };
    if v.len() < 3 || v.iter().any(|x| x.denominator == 0) {
        return None;
    }
    let f = |x: &uR64| x.nominator as f64 / x.denominator as f64;
    let deg = f(&v[0]) + f(&v[1]) / 60.0 + f(&v[2]) / 3600.0;
    let sign = if exif_str(m, r).is_some_and(|s| s.eq_ignore_ascii_case(neg)) { -1.0 } else { 1.0 };
    Some(deg * sign)
}

/// Fecha de captura que ya tiene la foto, en UTC (None si no tiene o no es válida).
fn exif_time(m: &Metadata) -> Option<DateTime<Utc>> {
    let s = exif_str(m, ExifTag::DateTimeOriginal(String::new()))?;
    let naive = chrono::NaiveDateTime::parse_from_str(s.get(..19)?, "%Y:%m:%d %H:%M:%S").ok()?;
    if naive.and_utc().timestamp() <= 0 {
        return None; // "0000:00:00 00:00:00" y similares
    }
    if let Some(off) = exif_str(m, ExifTag::OffsetTimeOriginal(String::new()))
        && let Ok(dt) = DateTime::parse_from_str(&format!("{s} {off}"), "%Y:%m:%d %H:%M:%S %:z")
    {
        return Some(dt.with_timezone(&Utc));
    }
    // Sin zona: se interpreta con la hora de este PC (igual que al escribirla).
    Local.from_local_datetime(&naive).earliest().map(|d| d.with_timezone(&Utc))
}

/// WebP "simple" (un solo bloque VP8/VP8L) -> WebP "extendido" (con cabecera VP8X),
/// el único que admite EXIF. La imagen no cambia: solo se añade la cabecera.
fn webp_extend(b: &[u8]) -> Option<Vec<u8>> {
    if b.len() < 30 || &b[..4] != b"RIFF" || &b[8..12] != b"WEBP" {
        return None;
    }
    let d = &b[20..];
    let (w, h, alpha) = match &b[12..16] {
        b"VP8 " => {
            // 3 bytes de etiqueta, código 9d 01 2a, ancho y alto de 14 bits
            if d.len() < 10 || d[3..6] != [0x9d, 0x01, 0x2a] {
                return None;
            }
            let w = u16::from_le_bytes([d[6], d[7]]) as u32 & 0x3fff;
            let h = u16::from_le_bytes([d[8], d[9]]) as u32 & 0x3fff;
            (w, h, false)
        }
        b"VP8L" => {
            if d.len() < 5 || d[0] != 0x2f {
                return None;
            }
            let bits = u32::from_le_bytes([d[1], d[2], d[3], d[4]]);
            (1 + (bits & 0x3fff), 1 + ((bits >> 14) & 0x3fff), (bits >> 28) & 1 == 1)
        }
        _ => return None, // ya es extendido (VP8X) u otra cosa
    };
    if w == 0 || h == 0 {
        return None;
    }
    let mut out = Vec::with_capacity(b.len() + 18);
    out.extend_from_slice(b"RIFF\0\0\0\0WEBPVP8X");
    out.extend_from_slice(&10u32.to_le_bytes());
    out.push(if alpha { 0x10 } else { 0 });
    out.extend_from_slice(&[0, 0, 0]);
    out.extend_from_slice(&(w - 1).to_le_bytes()[..3]);
    out.extend_from_slice(&(h - 1).to_le_bytes()[..3]);
    out.extend_from_slice(&b[12..]);
    let size = (out.len() - 8) as u32;
    out[4..8].copy_from_slice(&size.to_le_bytes());
    Some(out)
}

fn exif_edit(
    p: &Path,
    kind: Kind,
    sc: &Sidecar,
    when: DateTime<Utc>,
    hint: Option<DateTime<Utc>>,
    apply: bool,
) -> Result<Wrote> {
    let ft = match kind {
        Kind::Jpeg => FileExtension::JPEG,
        Kind::Png => FileExtension::PNG { as_zTXt_chunk: true },
        Kind::Webp => FileExtension::WEBP,
        Kind::Heif => FileExtension::HEIF,
        _ => bail!(t("tipo no soportado", "unsupported file type")),
    };
    let mut buf = fs::read(p)?;
    BYTES_READ.fetch_add(buf.len() as u64, Relaxed);
    if kind == Kind::Webp
        && let Some(x) = webp_extend(&buf)
    {
        buf = x; // solo se guarda si luego hay algo que escribir
    }
    // Sin EXIF previo little_exif puede fallar al leer: empezamos con metadata vacía.
    // Pero si el archivo SÍ tiene EXIF y no se puede leer, no se toca: se perdería el de la cámara.
    let mut m = match Metadata::new_from_vec(&buf, ft) {
        Ok(m) => m,
        Err(_) if kind == Kind::Jpeg && buf[..buf.len().min(262_144)].windows(6).any(|x| x == b"Exif\0\0") => {
            bail!(t(
                "tiene EXIF pero no se puede leer bien; no se toca",
                "it has EXIF data that can't be read properly; left untouched"
            ))
        }
        Err(_) => Metadata::new(),
    };
    let mut w = Wrote::default();

    // Fecha: se añade si falta; se corrige si difiere; si difiere en horas exactas, no se toca.
    let write_date = match exif_time(&m) {
        None => {
            w.date = true;
            true
        }
        Some(old) => match classify(old.timestamp() - when.timestamp()) {
            DateCmp::Same => false,
            DateCmp::Differs => {
                w.date_fix = true;
                true
            }
            DateCmp::Zone(_) if google_wins(hint, when, old) => {
                w.date_fix = true;
                true
            }
            DateCmp::Zone(d) => {
                let cam = exif_str(&m, ExifTag::DateTimeOriginal(String::new())).unwrap_or_default();
                let goo = when.with_timezone(&Local).format("%Y:%m:%d %H:%M:%S");
                w.zone = Some((
                    old,
                    tf!("foto: {cam}  ·  Google: {goo}  ({})", "photo: {cam}  ·  Google: {goo}  ({})", zone_text(d)),
                ));
                false
            }
        },
    };
    if write_date {
        let local = when.with_timezone(&Local);
        let s = local.format("%Y:%m:%d %H:%M:%S").to_string();
        m.set_tag(ExifTag::DateTimeOriginal(s.clone()));
        m.set_tag(ExifTag::CreateDate(s.clone()));
        m.set_tag(ExifTag::OffsetTimeOriginal(local.format("%:z").to_string()));
        if w.date && m.get_tag(&ExifTag::ModifyDate(String::new())).next().is_none() {
            m.set_tag(ExifTag::ModifyDate(s));
        }
    }

    // Lugar: se añade si falta; se corrige si está a más de ~2 m.
    if let Some(g) = sc.geo() {
        let old = exif_coord(&m, ExifTag::GPSLatitude(Vec::new()), ExifTag::GPSLatitudeRef(String::new()), "S")
            .zip(exif_coord(&m, ExifTag::GPSLongitude(Vec::new()), ExifTag::GPSLongitudeRef(String::new()), "W"));
        let same = old.is_some_and(|(la, lo)| (la - g.latitude).abs() < 0.00002 && (lo - g.longitude).abs() < 0.00002);
        if !same {
            m.set_tag(ExifTag::GPSVersionID(vec![2, 3, 0, 0]));
            m.set_tag(ExifTag::GPSLatitudeRef(if g.latitude < 0.0 { "S" } else { "N" }.into()));
            m.set_tag(ExifTag::GPSLatitude(dms(g.latitude)));
            m.set_tag(ExifTag::GPSLongitudeRef(if g.longitude < 0.0 { "W" } else { "E" }.into()));
            m.set_tag(ExifTag::GPSLongitude(dms(g.longitude)));
            // La altitud solo si Google la tiene (si no, se respeta la de la cámara).
            if g.altitude != 0.0 || old.is_none() {
                m.set_tag(ExifTag::GPSAltitudeRef(vec![if g.altitude < 0.0 { 1 } else { 0 }]));
                m.set_tag(ExifTag::GPSAltitude(vec![uR64 {
                    nominator: (g.altitude.abs() * 100.0).round() as u32,
                    denominator: 100,
                }]));
            }
            w.gps = true;
        }
    }

    // Descripción: se añade o se corrige si es distinta.
    let desc = sc.description.trim();
    if !desc.is_empty() && exif_str(&m, ExifTag::ImageDescription(String::new())).as_deref() != Some(desc) {
        m.set_tag(ExifTag::ImageDescription(desc.to_string()));
        w.desc = true;
    }

    // Solo se reescribe la foto si de verdad cambia algo.
    let orig = buf.clone();
    if apply && w.exif() {
        m.write_to_vec(&mut buf, ft).context(t("escribiendo EXIF", "writing EXIF"))?;
    }
    // Personas etiquetadas -> XMP (Iptc4xmpExt:PersonInImage)
    let names = sc.people();
    if !names.is_empty() {
        match xmp_people_edit(kind, &buf, &names)? {
            XmpPeople::Same => {}
            XmpPeople::New(nb) => {
                w.people = true;
                if apply {
                    buf = nb;
                }
            }
            XmpPeople::Unsupported => w.people_out = true,
        }
    }
    if apply && w.any() {
        // Comprobaciones antes de guardar: el EXIF se relee…
        let back = Metadata::new_from_vec(&buf, ft)
            .context(t("el resultado no se puede releer", "the result can't be read back"))?;
        if exif_time(&back).is_none() {
            bail!(t(
                "la fecha escrita no se puede releer; no se toca",
                "the written date can't be read back; left untouched"
            ));
        }
        // …las personas también…
        if w.people {
            let back = xmp_people_get(&xmp_packet(kind, &buf).unwrap_or_default());
            if !names.iter().all(|n| back.contains(n)) {
                bail!(t(
                    "las personas escritas no se pueden releer; no se toca",
                    "the written people can't be read back; left untouched"
                ));
            }
        }
        // …y la imagen tiene que quedar idéntica.
        match kind {
            Kind::Heif => heif_verify(&orig, &buf)?,
            _ => image_data_same(kind, &orig, &buf)?,
        }
        atomic_replace(p, &buf)?;
    }
    Ok(w)
}

// ---------------------------------------------------------------- XMP: personas (JPG, PNG, WebP)

const XMP_NS_IPTC: &str = "http://iptc.org/std/Iptc4xmpExt/2008-02-29/";
const JPEG_XMP: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const JPEG_XMP_EXT: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";

enum XmpPeople {
    Same,
    New(Vec<u8>),
    Unsupported,
}

/// Nombres de Iptc4xmpExt:PersonInImage (con cualquier prefijo).
fn xmp_people_get(x: &str) -> Vec<String> {
    let mut out = Vec::new();
    let Some(i) = x.find(":PersonInImage>") else { return out };
    let open_start = x[..i].rfind('<').unwrap_or(0);
    if x[open_start..].starts_with("</") {
        return out;
    }
    let tag = &x[open_start + 1..i + ":PersonInImage".len()];
    let body_start = i + ":PersonInImage>".len();
    let Some(end) = x[body_start..].find(&format!("</{tag}>")) else { return out };
    let mut body = &x[body_start..body_start + end];
    while let Some(a) = body.find("<rdf:li") {
        let r = &body[a..];
        let (Some(gt), Some(close)) = (r.find('>'), r.find("</rdf:li>")) else { break };
        if gt < close {
            out.push(xml_unesc(r[gt + 1..close].trim()));
        }
        body = &r[close + 9..];
    }
    out
}

fn people_bag(names: &[String]) -> String {
    let lis: String = names.iter().map(|n| format!("<rdf:li>{}</rdf:li>", xml_esc(n))).collect();
    format!("<Iptc4xmpExt:PersonInImage><rdf:Bag>{lis}</rdf:Bag></Iptc4xmpExt:PersonInImage>")
}

/// Paquete XMP con las personas añadidas (conservando todo lo demás). None si no se sabe hacer.
fn xmp_with_people(old: Option<&str>, names: &[String]) -> Option<String> {
    let desc = format!(
        "<rdf:Description rdf:about=\"\" xmlns:Iptc4xmpExt=\"{XMP_NS_IPTC}\">{}</rdf:Description>",
        people_bag(names)
    );
    match old {
        None => Some(format!(
            "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?><x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\
<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">{desc}</rdf:RDF></x:xmpmeta><?xpacket end=\"w\"?>"
        )),
        Some(x) => {
            let have = xmp_people_get(x);
            if x.contains(":PersonInImage>") {
                // ya hay lista: se sustituye por la unión (lo que había + lo nuevo)
                let mut all = have.clone();
                for n in names {
                    if !all.contains(n) {
                        all.push(n.clone());
                    }
                }
                let i = x.find(":PersonInImage>")?;
                let open_start = x[..i].rfind('<')?;
                let tag = &x[open_start + 1..i + ":PersonInImage".len()];
                let close = format!("</{tag}>");
                let end = x[open_start..].find(&close)? + open_start + close.len();
                let prefix = tag.split(':').next()?;
                let lis: String = all.iter().map(|n| format!("<rdf:li>{}</rdf:li>", xml_esc(n))).collect();
                let new_el = format!("<{prefix}:PersonInImage><rdf:Bag>{lis}</rdf:Bag></{prefix}:PersonInImage>");
                Some(format!("{}{}{}", &x[..open_start], new_el, &x[end..]))
            } else {
                // se añade un rdf:Description propio antes de </rdf:RDF> (válido en XMP)
                let i = x.rfind("</rdf:RDF>")?;
                Some(format!("{}{}{}", &x[..i], desc, &x[i..]))
            }
        }
    }
}

/// Segmentos de un JPEG hasta el inicio de la imagen (SOS): (marcador, inicio, fin).
fn jpeg_segments(b: &[u8]) -> Option<Vec<(u8, usize, usize)>> {
    if b.get(..2)? != [0xFF, 0xD8] {
        return None;
    }
    let mut out = Vec::new();
    let mut p = 2;
    loop {
        if *b.get(p)? != 0xFF {
            return None;
        }
        let m = *b.get(p + 1)?;
        if m == 0xFF {
            p += 1;
            continue;
        }
        if (0xD0..=0xD9).contains(&m) || m == 0x01 {
            out.push((m, p, p + 2));
            p += 2;
            continue;
        }
        let len = u16::from_be_bytes([*b.get(p + 2)?, *b.get(p + 3)?]) as usize;
        if len < 2 || p + 2 + len > b.len() {
            return None; // JPEG dañado: no se toca
        }
        out.push((m, p, p + 2 + len));
        if m == 0xDA {
            return Some(out);
        }
        p += 2 + len;
    }
}

/// Fragmentos (chunks) de PNG: (tipo, inicio, fin) — inicio/fin del chunk completo.
fn png_chunks(b: &[u8]) -> Option<Vec<([u8; 4], usize, usize)>> {
    if b.get(..8)? != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let mut out = Vec::new();
    let mut p = 8;
    while p + 12 <= b.len() {
        let len = u32::from_be_bytes(b[p..p + 4].try_into().ok()?) as usize;
        let t: [u8; 4] = b[p + 4..p + 8].try_into().ok()?;
        let end = p + 12 + len;
        if end > b.len() {
            return None;
        }
        out.push((t, p, end));
        p = end;
        if &t == b"IEND" {
            break;
        }
    }
    Some(out)
}

/// Fragmentos de WebP (RIFF): (tipo, inicio, fin con relleno).
fn webp_chunks(b: &[u8]) -> Option<Vec<([u8; 4], usize, usize)>> {
    if b.len() < 12 || &b[..4] != b"RIFF" || &b[8..12] != b"WEBP" {
        return None;
    }
    let mut out = Vec::new();
    let mut p = 12;
    while p + 8 <= b.len() {
        let t: [u8; 4] = b[p..p + 4].try_into().ok()?;
        let len = u32::from_le_bytes(b[p + 4..p + 8].try_into().ok()?) as usize;
        let end = p + 8 + len + (len & 1);
        if p + 8 + len > b.len() {
            return None;
        }
        out.push((t, p, end.min(b.len())));
        p = end;
    }
    Some(out)
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &x in data {
        c ^= x as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

/// Texto del paquete XMP que ya tiene el archivo (si tiene).
fn xmp_packet(kind: Kind, b: &[u8]) -> Option<String> {
    match kind {
        Kind::Jpeg => {
            let segs = jpeg_segments(b)?;
            let &(_, s, e) = segs.iter().find(|x| x.0 == 0xE1 && b[x.1 + 4..x.2].starts_with(JPEG_XMP))?;
            Some(String::from_utf8_lossy(&b[s + 4 + JPEG_XMP.len()..e]).into_owned())
        }
        Kind::Png => {
            let ch = png_chunks(b)?;
            let &(_, s, e) =
                ch.iter().find(|x| &x.0 == b"iTXt" && b[x.1 + 8..x.2 - 4].starts_with(b"XML:com.adobe.xmp\0"))?;
            let d = &b[s + 8..e - 4];
            // palabra clave \0, compresión, método, idioma \0, traducción \0, texto
            let mut q = 18;
            if d.get(q) != Some(&0) {
                return None; // comprimido: no lo tocamos
            }
            q += 2;
            q += d.get(q..)?.iter().position(|&c| c == 0)? + 1;
            q += d.get(q..)?.iter().position(|&c| c == 0)? + 1;
            Some(String::from_utf8_lossy(d.get(q..)?).into_owned())
        }
        Kind::Webp => {
            let ch = webp_chunks(b)?;
            let &(_, s, _) = ch.iter().find(|x| &x.0 == b"XMP ")?;
            let len = u32::from_le_bytes(b[s + 4..s + 8].try_into().ok()?) as usize;
            Some(String::from_utf8_lossy(&b[s + 8..s + 8 + len]).into_owned())
        }
        _ => None,
    }
}

/// Añade las personas al XMP del archivo (en memoria). Same si ya estaban todas.
fn xmp_people_edit(kind: Kind, b: &[u8], names: &[String]) -> Result<XmpPeople> {
    let old = xmp_packet(kind, b);
    if let Some(x) = &old {
        let have = xmp_people_get(x);
        if names.iter().all(|n| have.contains(n)) {
            return Ok(XmpPeople::Same);
        }
    }
    let Some(packet) = xmp_with_people(old.as_deref(), names) else { return Ok(XmpPeople::Unsupported) };
    let pk = packet.as_bytes();
    let out = match kind {
        Kind::Jpeg => {
            let Some(segs) = jpeg_segments(b) else { return Ok(XmpPeople::Unsupported) };
            if segs.iter().any(|x| x.0 == 0xE1 && b[x.1 + 4..x.2].starts_with(JPEG_XMP_EXT)) {
                return Ok(XmpPeople::Unsupported); // XMP extendido: no lo tocamos
            }
            let len = 2 + JPEG_XMP.len() + pk.len();
            if len > 0xFFFF {
                return Ok(XmpPeople::Unsupported);
            }
            let mut seg = vec![0xFF, 0xE1];
            seg.extend_from_slice(&(len as u16).to_be_bytes());
            seg.extend_from_slice(JPEG_XMP);
            seg.extend_from_slice(pk);
            let xmp = segs.iter().find(|x| x.0 == 0xE1 && b[x.1 + 4..x.2].starts_with(JPEG_XMP));
            let (cut_a, cut_b) = match xmp {
                Some(&(_, s, e)) => (s, e),
                None => {
                    // después del EXIF (APP1) o del JFIF (APP0), si hay; si no, tras el inicio
                    let after = segs.iter().take_while(|x| x.0 == 0xE0 || x.0 == 0xE1).map(|x| x.2).last().unwrap_or(2);
                    (after, after)
                }
            };
            [&b[..cut_a], &seg[..], &b[cut_b..]].concat()
        }
        Kind::Png => {
            let Some(ch) = png_chunks(b) else { return Ok(XmpPeople::Unsupported) };
            let mut data = b"XML:com.adobe.xmp\0\0\0\0\0".to_vec();
            data.extend_from_slice(pk);
            let mut chunk = (data.len() as u32).to_be_bytes().to_vec();
            chunk.extend_from_slice(b"iTXt");
            chunk.extend_from_slice(&data);
            let crc = crc32(&chunk[4..]);
            chunk.extend_from_slice(&crc.to_be_bytes());
            let old_c = ch.iter().find(|x| &x.0 == b"iTXt" && b[x.1 + 8..x.2 - 4].starts_with(b"XML:com.adobe.xmp\0"));
            if old_c.is_some() && old.is_none() {
                return Ok(XmpPeople::Unsupported); // XMP comprimido: no lo pisamos
            }
            let (cut_a, cut_b) = match old_c {
                Some(&(_, s, e)) => (s, e),
                None => {
                    let Some(&(_, iend, _)) = ch.iter().find(|x| &x.0 == b"IEND") else {
                        return Ok(XmpPeople::Unsupported);
                    };
                    (iend, iend)
                }
            };
            [&b[..cut_a], &chunk[..], &b[cut_b..]].concat()
        }
        Kind::Webp => {
            let ext;
            let b = if b.get(12..16) == Some(b"VP8X") {
                b
            } else {
                let Some(x) = webp_extend(b) else { return Ok(XmpPeople::Unsupported) };
                ext = x;
                &ext[..]
            };
            if b.len() < 30 {
                return Ok(XmpPeople::Unsupported);
            }
            let Some(ch) = webp_chunks(b) else { return Ok(XmpPeople::Unsupported) };
            let mut chunk = b"XMP ".to_vec();
            chunk.extend_from_slice(&(pk.len() as u32).to_le_bytes());
            chunk.extend_from_slice(pk);
            if pk.len() % 2 == 1 {
                chunk.push(0);
            }
            let mut out = match ch.iter().find(|x| &x.0 == b"XMP ") {
                Some(&(_, s, e)) => [&b[..s], &chunk[..], &b[e..]].concat(),
                None => [b, &chunk[..]].concat(),
            };
            out[20] |= 0x04; // bandera "tiene XMP" en VP8X
            let size = (out.len() - 8) as u32;
            out[4..8].copy_from_slice(&size.to_le_bytes());
            out
        }
        _ => return Ok(XmpPeople::Unsupported),
    };
    Ok(XmpPeople::New(out))
}

/// Comprobación: los datos de la imagen (no los metadatos) siguen idénticos.
fn image_data_same(kind: Kind, old: &[u8], new: &[u8]) -> Result<()> {
    let same = match kind {
        Kind::Jpeg => {
            let f = |b: &[u8]| jpeg_segments(b).and_then(|s| s.last().map(|x| x.1)).map(|i| b[i..].to_vec());
            let g = |b: &[u8]| -> Vec<Vec<u8>> {
                jpeg_segments(b)
                    .map(|s| {
                        s.iter()
                            .filter(|x| !(0xE0..=0xEF).contains(&x.0) && x.0 != 0xFE)
                            .map(|x| b[x.1..x.2].to_vec())
                            .collect()
                    })
                    .unwrap_or_default()
            };
            f(old).is_some() && f(old) == f(new) && g(old) == g(new)
        }
        Kind::Png => {
            let f = |b: &[u8]| -> Option<Vec<Vec<u8>>> {
                Some(
                    png_chunks(b)?
                        .iter()
                        .filter(|x| matches!(&x.0, b"IHDR" | b"PLTE" | b"IDAT" | b"tRNS" | b"acTL" | b"fcTL" | b"fdAT"))
                        .map(|x| b[x.1..x.2].to_vec())
                        .collect(),
                )
            };
            f(old).is_some() && f(old) == f(new)
        }
        Kind::Webp => {
            let f = |b: &[u8]| -> Option<Vec<Vec<u8>>> {
                Some(
                    webp_chunks(b)?
                        .iter()
                        .filter(|x| matches!(&x.0, b"VP8 " | b"VP8L" | b"ALPH" | b"ANIM" | b"ANMF"))
                        .map(|x| b[x.1..x.2].to_vec())
                        .collect(),
                )
            };
            f(old).is_some() && f(old) == f(new)
        }
        _ => true,
    };
    if same {
        Ok(())
    } else {
        bail!(t("la imagen cambiaría al escribir; no se toca", "writing would change the image; left untouched"))
    }
}

// ---------------------------------------------------------------- HEIC: comprobación

/// Cajas ISO-BMFF dentro de b[start..end]: (tipo, inicio del contenido, fin).
fn bmff(b: &[u8], start: usize, end: usize) -> Vec<([u8; 4], usize, usize)> {
    let mut out = Vec::new();
    let mut p = start;
    while p + 8 <= end {
        let size32 = u32::from_be_bytes(b[p..p + 4].try_into().unwrap()) as usize;
        let typ: [u8; 4] = b[p + 4..p + 8].try_into().unwrap();
        let (size, hdr) = match size32 {
            1 if p + 16 <= end => (u64::from_be_bytes(b[p + 8..p + 16].try_into().unwrap()) as usize, 16),
            0 => (end - p, 8),
            n => (n, 8),
        };
        if size < hdr || p + size > end {
            break;
        }
        out.push((typ, p + hdr, p + size));
        p += size;
    }
    out
}

/// Bytes de cada elemento por su número, y los números de los que son EXIF.
type HeifItems = (HashMap<u32, Vec<u8>>, HashSet<u32>);

/// Bytes de cada elemento (item) de un HEIC y cuáles son EXIF. None si no se entiende la estructura.
fn heif_items(b: &[u8]) -> Option<HeifItems> {
    let (_, ms, me) = *bmff(b, 0, b.len()).iter().find(|x| &x.0 == b"meta")?;
    let kids = bmff(b, ms + 4, me); // meta es "full box": 4 bytes de versión/flags
    let rd = |pos: &mut usize, n: usize| -> Option<u64> {
        let v = match n {
            0 => 0,
            2 => u16::from_be_bytes(b.get(*pos..*pos + 2)?.try_into().ok()?) as u64,
            4 => u32::from_be_bytes(b.get(*pos..*pos + 4)?.try_into().ok()?) as u64,
            8 => u64::from_be_bytes(b.get(*pos..*pos + 8)?.try_into().ok()?),
            _ => return None,
        };
        *pos += n;
        Some(v)
    };
    // tipos de cada item (iinf/infe)
    let mut exif = HashSet::new();
    if let Some(&(_, is, ie)) = kids.iter().find(|x| &x.0 == b"iinf") {
        let v = b[is];
        let mut q = is + 4;
        rd(&mut q, if v == 0 { 2 } else { 4 })?;
        for (t, cs, _) in bmff(b, q, ie) {
            if &t != b"infe" || b[cs] < 2 {
                continue;
            }
            let mut r = cs + 4;
            let id = rd(&mut r, if b[cs] == 2 { 2 } else { 4 })? as u32;
            r += 2; // protection index
            if b.get(r..r + 4)? == b"Exif" {
                exif.insert(id);
            }
        }
    }
    let idat = kids.iter().find(|x| &x.0 == b"idat").map(|x| x.1);
    let &(_, ls, _) = kids.iter().find(|x| &x.0 == b"iloc")?;
    let v = b[ls];
    let mut q = ls + 4;
    let (os, lsz) = ((b[q] >> 4) as usize, (b[q] & 15) as usize);
    let (bs, isz) = ((b[q + 1] >> 4) as usize, if v == 1 || v == 2 { (b[q + 1] & 15) as usize } else { 0 });
    q += 2;
    let count = rd(&mut q, if v < 2 { 2 } else { 4 })?;
    let mut items = HashMap::new();
    for _ in 0..count {
        let id = rd(&mut q, if v < 2 { 2 } else { 4 })? as u32;
        let method = if v == 1 || v == 2 { rd(&mut q, 2)? & 15 } else { 0 };
        rd(&mut q, 2)?; // data_reference_index
        let base = rd(&mut q, bs)?;
        let n = rd(&mut q, 2)?;
        let mut data = Vec::new();
        for _ in 0..n {
            rd(&mut q, isz)?;
            let off = rd(&mut q, os)?;
            let len = rd(&mut q, lsz)?;
            let origin = match method {
                0 => 0u64,
                1 => idat? as u64,
                _ => return None, // construcción por referencia: no la verificamos
            };
            let a = (origin + base + off) as usize;
            let e = if len == 0 { b.len() } else { a + len as usize };
            data.extend_from_slice(b.get(a..e)?);
        }
        items.insert(id, data);
    }
    Some((items, exif))
}

/// Tras escribir el EXIF en un HEIC: todos los elementos que no son EXIF (la imagen, las
/// miniaturas…) deben seguir byte a byte iguales. Si no, no se guarda nada.
fn heif_verify(old: &[u8], new: &[u8]) -> Result<()> {
    let (a, ex_a) =
        heif_items(old).ok_or_else(|| anyhow!(t("HEIC: estructura no reconocida", "HEIC: unknown structure")))?;
    let (b, _) = heif_items(new).ok_or_else(|| {
        anyhow!(t("HEIC: el resultado no tiene una estructura válida", "HEIC: the result has no valid structure"))
    })?;
    for (id, data) in &a {
        if ex_a.contains(id) {
            continue;
        }
        if b.get(id) != Some(data) {
            bail!(tf!(
                "HEIC: la imagen cambiaría al escribir (elemento {id}); no se toca",
                "HEIC: writing would change the image (item {id}); left untouched"
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- GIF: XMP

const XMP_APP: &[u8; 11] = b"XMP DataXMP";
const XMP_TOOL: &str = "takeout-meta";

/// Estructura de un GIF: (bloque XMP [inicio, fin) si hay, posición del final 0x3B).
fn gif_blocks(b: &[u8]) -> Result<(Option<(usize, usize)>, usize)> {
    let bad =
        || anyhow!(t("GIF con estructura no reconocida; no se toca", "GIF with an unknown structure; left untouched"));
    if b.len() < 14 {
        return Err(bad());
    }
    let mut p = 13;
    if b[10] & 0x80 != 0 {
        p += 3 << ((b[10] & 7) + 1);
    }
    let skip_sub = |mut q: usize| -> Option<usize> {
        loop {
            let n = *b.get(q)? as usize;
            q += 1;
            if n == 0 {
                return Some(q);
            }
            q += n;
        }
    };
    let mut xmp = None;
    loop {
        match *b.get(p).ok_or_else(bad)? {
            0x3B => return Ok((xmp, p)),
            0x21 => {
                let start = p;
                let is_xmp = b.get(p + 1) == Some(&0xFF)
                    && b.get(p + 2) == Some(&11)
                    && b.get(p + 3..p + 14) == Some(&XMP_APP[..]);
                // extensión: etiqueta + sub-bloques (el XMP lleva un "remate mágico" que hace que esto funcione)
                p = skip_sub(p + 2).ok_or_else(bad)?;
                if is_xmp {
                    xmp = Some((start, p));
                }
            }
            0x2C => {
                let d = b.get(p..p + 10).ok_or_else(bad)?;
                p += 10;
                if d[9] & 0x80 != 0 {
                    p += 3 << ((d[9] & 7) + 1);
                }
                p = skip_sub(p + 1).ok_or_else(bad)?; // +1: tamaño mínimo de código LZW
            }
            _ => return Err(bad()),
        }
    }
}

fn xml_esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}
fn xml_unesc(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// Valor de una propiedad XMP, como atributo (`exif:X="…"`) o como elemento (`<exif:X>…</exif:X>`).
fn xmp_prop(x: &str, name: &str) -> Option<String> {
    for q in ['"', '\''] {
        if let Some(i) = x.find(&format!("{name}={q}")) {
            let r = &x[i + name.len() + 2..];
            return Some(xml_unesc(&r[..r.find(q)?]));
        }
    }
    let i = x.find(&format!("<{name}>"))?;
    let r = &x[i + name.len() + 2..];
    let inner = &r[..r.find(&format!("</{name}>"))?];
    // dc:description viene como <rdf:Alt><rdf:li xml:lang="x-default">texto</rdf:li></rdf:Alt>
    let inner = match inner.find("<rdf:li") {
        Some(j) => {
            let t = &inner[j..];
            let a = t.find('>')? + 1;
            &t[a..t.find("</rdf:li>")?]
        }
        None => inner,
    };
    Some(xml_unesc(inner.trim()))
}

/// "1,14.07402S" (grados,minutos.decimales + N/S/E/O) -> grados con signo
fn xmp_coord(v: &str) -> Option<f64> {
    let (num, r) = v.split_at(v.len().checked_sub(1)?);
    let (d, m) = num.split_once(',')?;
    let x = d.parse::<f64>().ok()? + m.parse::<f64>().ok()? / 60.0;
    Some(if r == "S" || r == "W" { -x } else { x })
}
fn xmp_coord_fmt(v: f64, pos: char, neg: char) -> String {
    let a = v.abs();
    format!("{},{:.6}{}", a.floor() as u32, (a - a.floor()) * 60.0, if v < 0.0 { neg } else { pos })
}

struct GifXmp {
    text: String,
    ours: bool,
}

fn gif_xmp(b: &[u8]) -> Option<GifXmp> {
    let (Some((s, e)), _) = gif_blocks(b).ok()? else { return None };
    let raw = &b[s + 14..e];
    let end = raw.windows(2).position(|w| w == [0x01, 0xFF]).unwrap_or(raw.len());
    let text = String::from_utf8_lossy(&raw[..end]).into_owned();
    let ours = text.contains(XMP_TOOL);
    Some(GifXmp { text, ours })
}

fn xmp_time(x: &str) -> Option<DateTime<Utc>> {
    let v = xmp_prop(x, "exif:DateTimeOriginal").or_else(|| xmp_prop(x, "xmp:CreateDate"))?;
    if let Ok(d) = DateTime::parse_from_rfc3339(&v) {
        return Some(d.with_timezone(&Utc));
    }
    let n = chrono::NaiveDateTime::parse_from_str(v.get(..19)?, "%Y-%m-%dT%H:%M:%S").ok()?;
    Local.from_local_datetime(&n).earliest().map(|d| d.with_timezone(&Utc))
}

/// Fecha guardada en el XMP de un GIF (si tiene).
fn gif_time(p: &Path) -> Option<DateTime<Utc>> {
    let b = fs::read(p).ok()?;
    BYTES_READ.fetch_add(b.len() as u64, Relaxed);
    xmp_time(&gif_xmp(&b)?.text)
}

/// Fecha, lugar y descripción del JSON en un bloque XMP del GIF (el formato no tiene EXIF).
/// Solo se escribe si falta o es distinto, y solo el final del archivo: la animación no se toca.
fn gif_edit(p: &Path, sc: &Sidecar, when: DateTime<Utc>, hint: Option<DateTime<Utc>>, apply: bool) -> Result<Wrote> {
    let old = fs::read(p)?;
    BYTES_READ.fetch_add(old.len() as u64, Relaxed);
    let (xmp_range, trailer) = gif_blocks(&old)?;
    let cur = gif_xmp(&old);
    let text = cur.as_ref().map(|c| c.text.as_str()).unwrap_or("");
    let mut w = Wrote::default();

    // fecha (mismas reglas que en las fotos)
    let mut date = when;
    match xmp_time(text) {
        None => w.date = true,
        Some(o) => match classify(o.timestamp() - when.timestamp()) {
            DateCmp::Same => date = o,
            DateCmp::Differs => w.date_fix = true,
            DateCmp::Zone(_) if google_wins(hint, when, o) => w.date_fix = true,
            DateCmp::Zone(d) => {
                let f = |t: DateTime<Utc>| t.with_timezone(&Local).format("%Y:%m:%d %H:%M:%S").to_string();
                w.zone = Some((o, format!("GIF: {}  ·  Google: {}  ({})", f(o), f(when), zone_text(d))));
                date = o;
            }
        },
    }
    // lugar
    let geo = sc.geo();
    if let Some(g) = geo {
        let same = xmp_prop(text, "exif:GPSLatitude")
            .and_then(|v| xmp_coord(&v))
            .zip(xmp_prop(text, "exif:GPSLongitude").and_then(|v| xmp_coord(&v)))
            .is_some_and(|(a, o)| (a - g.latitude).abs() < 0.00002 && (o - g.longitude).abs() < 0.00002);
        w.gps = !same;
    }
    // descripción
    let desc = sc.description.trim();
    if !desc.is_empty() && xmp_prop(text, "dc:description").as_deref() != Some(desc) {
        w.desc = true;
    }
    // personas
    let have = xmp_people_get(text);
    let names = sc.people();
    let mut people = have.clone();
    for n in &names {
        if !people.contains(n) {
            people.push(n.clone());
        }
    }
    w.people = people.len() != have.len();
    if !w.any() || !apply {
        return Ok(w);
    }
    if cur.as_ref().is_some_and(|c| !c.ours) {
        bail!(t(
            "el GIF ya tiene datos XMP de otro programa; no se toca",
            "the GIF already has XMP data from another program; left untouched"
        ));
    }

    // nuevo paquete XMP: conserva lo que ya tenía (nuestro) y cambia lo necesario
    let keep_geo =
        if w.gps { None } else { xmp_prop(text, "exif:GPSLatitude").zip(xmp_prop(text, "exif:GPSLongitude")) };
    let keep_desc = if w.desc { None } else { xmp_prop(text, "dc:description") };
    let local = date.with_timezone(&Local).format("%Y-%m-%dT%H:%M:%S%:z").to_string();
    let mut attrs = format!(
        " xmp:CreatorTool=\"{XMP_TOOL}\" xmp:CreateDate=\"{local}\" exif:DateTimeOriginal=\"{local}\" photoshop:DateCreated=\"{local}\""
    );
    let gps = match (w.gps, geo) {
        (true, Some(g)) => Some((xmp_coord_fmt(g.latitude, 'N', 'S'), xmp_coord_fmt(g.longitude, 'E', 'W'))),
        _ => keep_geo,
    };
    if let Some((la, lo)) = gps {
        attrs += &format!(" exif:GPSVersionID=\"2.3.0.0\" exif:GPSLatitude=\"{la}\" exif:GPSLongitude=\"{lo}\"");
    }
    let d = if w.desc { Some(desc.to_string()) } else { keep_desc };
    let mut desc_xml = d
        .map(|d| {
            format!(
                "<dc:description><rdf:Alt><rdf:li xml:lang=\"x-default\">{}</rdf:li></rdf:Alt></dc:description>",
                xml_esc(&d)
            )
        })
        .unwrap_or_default();
    if !people.is_empty() {
        desc_xml += &people_bag(&people);
    }
    let packet = format!(
        "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?><x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\
<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description rdf:about=\"\" \
xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" xmlns:exif=\"http://ns.adobe.com/exif/1.0/\" \
xmlns:photoshop=\"http://ns.adobe.com/photoshop/1.0/\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
xmlns:Iptc4xmpExt=\"{XMP_NS_IPTC}\"{attrs}>{desc_xml}\
</rdf:Description></rdf:RDF></x:xmpmeta><?xpacket end=\"w\"?>"
    );
    if packet.as_bytes().contains(&0) {
        bail!(t("texto no válido para XMP", "text not valid for XMP"));
    }
    // bloque: extensión de aplicación "XMP DataXMP" + paquete + remate mágico de 258 bytes
    let mut block = vec![0x21, 0xFF, 11];
    block.extend_from_slice(XMP_APP);
    block.extend_from_slice(packet.as_bytes());
    block.push(0x01);
    block.extend((0..=255u8).rev());
    block.push(0x00);

    // archivo nuevo = todo sin el XMP viejo + XMP nuevo + final (0x3B)
    let mut new = Vec::with_capacity(old.len() + block.len());
    match xmp_range {
        Some((s, e)) => {
            new.extend_from_slice(&old[..s]);
            new.extend_from_slice(&old[e..trailer]);
        }
        None => new.extend_from_slice(&old[..trailer]),
    }
    if &new[..6] == b"GIF87a" {
        new[4] = b'9'; // las extensiones de aplicación son de GIF89a
    }
    new.extend_from_slice(&block);
    new.push(0x3B);
    // comprobación antes de tocar nada
    match gif_xmp(&new).and_then(|x| xmp_time(&x.text)) {
        Some(t) if t.timestamp() == date.timestamp() => {}
        _ => bail!(t("el XMP nuevo no se puede releer; no se toca", "the new XMP can't be read back; left untouched")),
    }
    // Solo se escribe desde el primer byte distinto (normalmente, solo el final del archivo).
    let from = old.iter().zip(&new).position(|(a, b)| a != b).unwrap_or(old.len().min(new.len()));
    let mut f = OpenOptions::new().write(true).open(p)?;
    f.seek(SeekFrom::Start(from as u64))?;
    f.write_all(&new[from..])?;
    f.set_len(new.len() as u64)?;
    f.sync_all()?;
    BYTES_WRITTEN.fetch_add((new.len() - from) as u64, Relaxed);
    Ok(w)
}

/// Escribe en un temporal junto al archivo y luego lo sustituye: si algo falla a mitad,
/// el original queda intacto.
fn atomic_replace(p: &Path, data: &[u8]) -> Result<()> {
    let tmp = p.with_file_name(format!(".{}.takeout-meta.tmp", p.file_name().unwrap().to_string_lossy()));
    {
        let mut f = File::create(&tmp)?;
        f.write_all(data)?;
        BYTES_WRITTEN.fetch_add(data.len() as u64, Relaxed);
        f.sync_all()?;
    }
    fs::rename(&tmp, p).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        anyhow!(e)
    })
}

// ---------------------------------------------------------------- MP4 / MOV

const MAC_EPOCH: i64 = 2_082_844_800; // segundos entre 1904 y 1970

#[derive(Default)]
struct Mp4 {
    changed: bool, // se añadió o corrigió alguna fecha
    zone: Option<(DateTime<Utc>, String)>,
}

/// Fecha de creación en mvhd/tkhd/mdhd: se pone si está a cero y se corrige si difiere
/// (salvo diferencias de horas exactas: zona horaria). Edita en el sitio unos pocos bytes.
fn mp4_edit(p: &Path, when: DateTime<Utc>, hint: Option<DateTime<Utc>>, apply: bool) -> Result<Mp4> {
    let mut f = OpenOptions::new().read(true).write(apply).open(p)?;
    let len = f.metadata()?.len();
    let secs = (when.timestamp() + MAC_EPOCH) as u64;
    let mut changed = false;
    let mut zone = None;
    // ¿Hay que escribir esta caja? (valor actual en segundos desde 1904)
    let mut decide = |old: u64| -> bool {
        if old == 0 {
            return true;
        }
        match classify(old as i64 - secs as i64) {
            DateCmp::Same => false,
            DateCmp::Differs => true,
            DateCmp::Zone(d) => {
                let own_t = DateTime::<Utc>::from_timestamp(old as i64 - MAC_EPOCH, 0);
                if own_t.is_some_and(|o| google_wins(hint, when, o)) {
                    return true;
                }
                if let Some(own) = own_t {
                    zone.get_or_insert_with(|| {
                        let cam = own.with_timezone(&Local).format("%Y:%m:%d %H:%M:%S");
                        let goo = when.with_timezone(&Local).format("%Y:%m:%d %H:%M:%S");
                        (
                            own,
                            tf!(
                                "video: {cam}  ·  Google: {goo}  ({})",
                                "video: {cam}  ·  Google: {goo}  ({})",
                                zone_text(d)
                            ),
                        )
                    });
                }
                false
            }
        }
    };
    // localizar moov entre las cajas de primer nivel
    let mut pos = 0u64;
    let mut moov = None;
    while pos + 8 <= len {
        let (size, typ, hdr) = box_header(&mut f, pos, len)?;
        if &typ == b"moov" {
            moov = Some((pos + hdr, pos + size));
            break;
        }
        if size == 0 {
            break;
        }
        pos += size;
    }
    let Some((start, end)) = moov else { bail!(t("sin caja moov", "no moov box")) };
    let mut stack = vec![(start, end)];
    while let Some((mut p0, e)) = stack.pop() {
        while p0 + 8 <= e {
            let (size, typ, hdr) = box_header(&mut f, p0, e)?;
            if size < hdr {
                break;
            }
            match &typ {
                b"trak" | b"mdia" => stack.push((p0 + hdr, p0 + size)),
                b"mvhd" | b"tkhd" | b"mdhd" => {
                    f.seek(SeekFrom::Start(p0 + hdr))?;
                    let mut v = [0u8; 4];
                    f.read_exact(&mut v)?;
                    let at = p0 + hdr + 4;
                    f.seek(SeekFrom::Start(at))?;
                    if v[0] == 1 {
                        let mut c = [0u8; 16];
                        f.read_exact(&mut c)?;
                        if decide(u64::from_be_bytes(c[..8].try_into().unwrap())) {
                            changed = true;
                            if apply {
                                f.seek(SeekFrom::Start(at))?;
                                f.write_all(&secs.to_be_bytes())?;
                                f.write_all(&secs.to_be_bytes())?;
                            }
                        }
                    } else {
                        let mut c = [0u8; 8];
                        f.read_exact(&mut c)?;
                        if decide(u32::from_be_bytes(c[..4].try_into().unwrap()) as u64) {
                            changed = true;
                            if apply {
                                let t32 = (secs as u32).to_be_bytes();
                                f.seek(SeekFrom::Start(at))?;
                                f.write_all(&t32)?;
                                f.write_all(&t32)?;
                            }
                        }
                    }
                }
                _ => {}
            }
            p0 += size;
        }
    }
    if apply && changed {
        f.sync_all()?;
    }
    Ok(Mp4 { changed, zone })
}

/// Ubicación ISO 6709 que guardan los móviles en moov/udta/©xyz: "-01.2345-012.3456/".
fn parse_iso6709(s: &str) -> Option<(f64, f64)> {
    let s = s.trim_end_matches(['/', '\0']);
    let cut: Vec<usize> = s.char_indices().filter(|(i, c)| *i > 0 && (*c == '+' || *c == '-')).map(|x| x.0).collect();
    let lat = s.get(..*cut.first()?)?.parse().ok()?;
    let lon = s.get(cut[0]..*cut.get(1).unwrap_or(&s.len()))?.parse().ok()?;
    Some((lat, lon))
}

/// (posición, tamaño, tipo, bytes de cabecera, tamaño escrito)
type Mp4Box = (u64, u64, [u8; 4], u64, u32);

/// Cajas de primer nivel de un MP4 con su tamaño tal como está escrito (0 = "hasta el final").
fn mp4_top(f: &mut File) -> Result<Vec<Mp4Box>> {
    let len = f.metadata()?.len();
    let mut out = Vec::new();
    let mut pos = 0u64;
    while pos + 8 <= len {
        f.seek(SeekFrom::Start(pos))?;
        let mut h = [0u8; 8];
        f.read_exact(&mut h)?;
        let raw = u32::from_be_bytes(h[..4].try_into().unwrap());
        let (size, typ, hdr) = box_header(f, pos, len)?;
        out.push((pos, size, typ, hdr, raw));
        if size == 0 {
            break;
        }
        pos += size;
    }
    Ok(out)
}

/// La ubicación que ya tiene el video dentro (si tiene).
fn mp4_gps(p: &Path) -> Option<(f64, f64)> {
    let mut f = File::open(p).ok()?;
    let top = mp4_top(&mut f).ok()?;
    let &(pos, size, _, hdr, _) = top.iter().find(|x| &x.2 == b"moov")?;
    let mut moov = vec![0u8; (size - hdr) as usize];
    f.seek(SeekFrom::Start(pos + hdr)).ok()?;
    f.read_exact(&mut moov).ok()?;
    let (_, us, ue) = *bmff(&moov, 0, moov.len()).iter().find(|x| &x.0 == b"udta")?;
    let (_, xs, xe) = *bmff(&moov, us, ue).iter().find(|x| x.0 == *b"\xa9xyz")?;
    let txt = String::from_utf8_lossy(moov.get(xs + 4..xe)?);
    parse_iso6709(&txt)
}

fn bmff_box(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(body.len() + 16);
    if body.len() + 8 <= u32::MAX as usize {
        v.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
        v.extend_from_slice(typ);
    } else {
        v.extend_from_slice(&1u32.to_be_bytes());
        v.extend_from_slice(typ);
        v.extend_from_slice(&((body.len() + 16) as u64).to_be_bytes());
    }
    v.extend_from_slice(body);
    v
}

/// Pone la ubicación en el video (moov/udta/©xyz) sin reescribir el video:
/// 1) añade al final del archivo una copia de la cabecera (moov) con el GPS;
/// 2) marca la cabecera vieja como espacio libre ("free").
///
/// Los datos del video no se mueven, así que el archivo es válido en todo momento.
fn mp4_set_gps(p: &Path, lat: f64, lon: f64, alt: f64) -> Result<()> {
    let mut f = OpenOptions::new().read(true).write(true).open(p)?;
    let top = mp4_top(&mut f)?;
    if top.iter().any(|x| x.4 == 0) {
        bail!(t(
            "video con una caja que llega hasta el final; no se toca",
            "video with a box that runs to the end of the file; left untouched"
        ));
    }
    let &(pos, size, _, hdr, _) =
        top.iter().find(|x| &x.2 == b"moov").ok_or_else(|| anyhow!(t("sin caja moov", "no moov box")))?;
    let mut moov = vec![0u8; (size - hdr) as usize];
    f.seek(SeekFrom::Start(pos + hdr))?;
    f.read_exact(&mut moov)?;
    BYTES_READ.fetch_add(moov.len() as u64, Relaxed);

    let mut iso = format!("{lat:+08.4}{lon:+09.4}");
    if alt != 0.0 {
        iso += &format!("{alt:+.3}");
    }
    iso.push('/');
    let mut xyz_body = Vec::new();
    xyz_body.extend_from_slice(&(iso.len() as u16).to_be_bytes());
    xyz_body.extend_from_slice(&0x15c7u16.to_be_bytes()); // idioma "und", como los móviles
    xyz_body.extend_from_slice(iso.as_bytes());
    let xyz = bmff_box(b"\xa9xyz", &xyz_body);

    let kids = bmff(&moov, 0, moov.len());
    let mut body = Vec::with_capacity(moov.len() + xyz.len() + 8);
    let mut had_udta = false;
    let mut cur = 0usize;
    for (t, cs, ce) in &kids {
        // inicio real de la caja = fin de la anterior
        let bstart = cur;
        cur = *ce;
        if t == b"udta" {
            had_udta = true;
            let mut ub = Vec::new();
            for (t2, s2, e2) in bmff(&moov, *cs, *ce) {
                if t2 == *b"\xa9xyz" {
                    continue; // se sustituye
                }
                let hdr2 = if u32::from_be_bytes(moov[s2 - 8..s2 - 4].try_into().unwrap()) == 1 { 16 } else { 8 };
                ub.extend_from_slice(&moov[s2 - hdr2..e2]);
            }
            ub.extend_from_slice(&xyz);
            body.extend_from_slice(&bmff_box(b"udta", &ub));
        } else {
            body.extend_from_slice(&moov[bstart..*ce]);
        }
    }
    if cur != moov.len() {
        bail!(t("cabecera del video con datos sueltos; no se toca", "video header with stray data; left untouched"));
    }
    if !had_udta {
        body.extend_from_slice(&bmff_box(b"udta", &xyz));
    }
    let new_moov = bmff_box(b"moov", &body);

    // 1) nueva cabecera al final
    let end = f.metadata()?.len();
    f.seek(SeekFrom::Start(end))?;
    f.write_all(&new_moov)?;
    f.sync_all()?;
    // 2) la vieja pasa a ser espacio libre
    f.seek(SeekFrom::Start(pos + 4))?;
    f.write_all(b"free")?;
    f.sync_all()?;
    BYTES_WRITTEN.fetch_add(new_moov.len() as u64 + 4, Relaxed);
    drop(f);

    // Comprobación
    match mp4_gps(p) {
        Some((a, o)) if (a - lat).abs() < 1e-4 && (o - lon).abs() < 1e-4 => Ok(()),
        _ => bail!(t("el GPS escrito no se puede releer", "the written GPS can't be read back")),
    }
}

/// Fecha de creación interna de un MP4/MOV (caja mvhd), si no está a cero.
fn mp4_time(p: &Path) -> Option<DateTime<Utc>> {
    let mut f = File::open(p).ok()?;
    let len = f.metadata().ok()?.len();
    let mut pos = 0u64;
    while pos + 8 <= len {
        let (size, typ, hdr) = box_header(&mut f, pos, len).ok()?;
        if &typ == b"moov" {
            let (mut q, end) = (pos + hdr, pos + size);
            while q + 8 <= end {
                let (s2, t2, h2) = box_header(&mut f, q, end).ok()?;
                if &t2 == b"mvhd" {
                    f.seek(SeekFrom::Start(q + h2)).ok()?;
                    let mut v = [0u8; 12];
                    f.read_exact(&mut v).ok()?;
                    let c = if v[0] == 1 {
                        u64::from_be_bytes(v[4..12].try_into().ok()?)
                    } else {
                        u32::from_be_bytes(v[4..8].try_into().ok()?) as u64
                    };
                    return (c > MAC_EPOCH as u64).then(|| DateTime::from_timestamp(c as i64 - MAC_EPOCH, 0)).flatten();
                }
                if s2 < h2 {
                    return None;
                }
                q += s2;
            }
            return None;
        }
        if size == 0 {
            return None;
        }
        pos += size;
    }
    None
}

fn box_header(f: &mut File, pos: u64, limit: u64) -> Result<(u64, [u8; 4], u64)> {
    f.seek(SeekFrom::Start(pos))?;
    let mut h = [0u8; 8];
    f.read_exact(&mut h)?;
    let mut size = u32::from_be_bytes(h[..4].try_into().unwrap()) as u64;
    let typ: [u8; 4] = h[4..8].try_into().unwrap();
    let mut hdr = 8;
    if size == 1 {
        let mut s = [0u8; 8];
        f.read_exact(&mut s)?;
        size = u64::from_be_bytes(s);
        hdr = 16;
    } else if size == 0 {
        size = limit - pos;
    }
    if pos + size > limit {
        bail!(tf!("caja {} corrupta", "damaged {} box", String::from_utf8_lossy(&typ)));
    }
    Ok((size, typ, hdr))
}

// ---------------------------------------------------------------- fechas del archivo

/// ¿Las fechas de Windows (modificado y creado) ya son las correctas? (margen de 2 s)
fn file_times_ok(p: &Path, when: DateTime<Utc>) -> bool {
    let Ok(md) = fs::metadata(p) else { return false };
    let close = |t: std::io::Result<SystemTime>| {
        t.ok()
            .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
            .is_some_and(|d| (d.as_secs() as i64 - when.timestamp()).abs() <= 2)
    };
    close(md.modified()) && close(md.created())
}

fn set_file_times(p: &Path, when: DateTime<Utc>) -> Result<()> {
    let st = SystemTime::UNIX_EPOCH + Duration::from_secs(when.timestamp().max(0) as u64);
    let f = OpenOptions::new().write(true).open(p)?;
    let mut times = fs::FileTimes::new().set_modified(st).set_accessed(st);
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTimesExt;
        times = times.set_created(st);
    }
    f.set_times(times)?;
    Ok(())
}

// ---------------------------------------------------------------- recorrido

const MEDIA_EXT: [&str; 24] = [
    "jpg", "jpeg", "png", "webp", "heic", "heif", "avif", "gif", "bmp", "tif", "tiff", "dng", "cr2", "nef", "arw",
    "mp4", "mov", "m4v", "3gp", "avi", "mkv", "webm", "mts", "m2ts",
];

/// Fotos y videos (y archivos sin extensión, que Google a veces deja). Lo demás (.log, .txt…) se ignora.
fn is_media(name: &str) -> bool {
    let l = name.to_lowercase();
    if l.starts_with('.') || l.ends_with(".takeout-meta.tmp") {
        return false;
    }
    let (_, ext) = split_ext(&l);
    ext.is_empty() || MEDIA_EXT.contains(&&ext[1..])
}

// ---------------------------------------------------------------- fecha en el nombre del archivo

/// Fecha que muchos móviles ponen en el nombre (hora local):
/// "20200102_030405", "IMG_20200102_030405", "Screenshot_20200102-030405_App",
/// "Collage_2020-01-02_03_04_05", o milisegundos desde 1970: "FB_IMG_1577934245678".
fn name_time(name: &str) -> Option<DateTime<Utc>> {
    // tramos de dígitos: (inicio, fin)
    let b = name.as_bytes();
    let mut runs = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_digit() {
            let s = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            runs.push((s, i));
        } else {
            i += 1;
        }
    }
    let num = |r: (usize, usize)| name[r.0..r.1].parse::<u32>().ok();
    let local = |y: u32, mo: u32, d: u32, h: u32, mi: u32, se: u32| -> Option<DateTime<Utc>> {
        if !(1990..=2035).contains(&y) {
            return None;
        }
        let nd = chrono::NaiveDate::from_ymd_opt(y as i32, mo, d)?.and_hms_opt(h, mi, se)?;
        Local.from_local_datetime(&nd).earliest().map(|x| x.with_timezone(&Utc))
    };
    // separador de un solo carácter entre dos tramos
    let sep1 = |a: (usize, usize), c: (usize, usize)| c.0 == a.1 + 1 && matches!(b[a.1], b'_' | b'-' | b'.' | b' ');
    for k in 0..runs.len() {
        let r = runs[k];
        // AAAAMMDD + sep + HHMMSS
        if r.1 - r.0 == 8 && k + 1 < runs.len() && runs[k + 1].1 - runs[k + 1].0 == 6 && sep1(r, runs[k + 1]) {
            let (d, t) = (num(r)?, num(runs[k + 1])?);
            if let Some(x) = local(d / 10000, d / 100 % 100, d % 100, t / 10000, t / 100 % 100, t % 100) {
                return Some(x);
            }
        }
        // AAAA-MM-DD HH-MM-SS
        if r.1 - r.0 == 4 && k + 5 < runs.len() {
            let w: Vec<_> = runs[k..k + 6].to_vec();
            let lens_ok = w[1..].iter().all(|x| x.1 - x.0 == 2);
            let seps_ok = (0..5).all(|j| sep1(w[j], w[j + 1]));
            if lens_ok && seps_ok {
                let v: Vec<u32> = w.iter().filter_map(|x| num(*x)).collect();
                if v.len() == 6
                    && let Some(x) = local(v[0], v[1], v[2], v[3], v[4], v[5])
                {
                    return Some(x);
                }
            }
        }
        // 13 dígitos: milisegundos desde 1970 (2005-2035)
        if r.1 - r.0 == 13 {
            let ms: i64 = name[r.0..r.1].parse().ok()?;
            if (1_104_537_600_000..2_051_222_400_000).contains(&ms) {
                return DateTime::<Utc>::from_timestamp(ms / 1000, 0);
            }
        }
    }
    None
}

/// De dónde sale la fecha de cada archivo.
enum Src {
    /// Su propio .json.
    Json(PathBuf),
    /// Video de "foto en movimiento": el .json de su foto gemela.
    TwinJson(PathBuf),
    /// Video de "foto en movimiento" cuyo .json ya no está: la fecha interna de su foto gemela.
    TwinPhoto(PathBuf),
    /// Sin .json en ningún sitio: su propia fecha interna o la del nombre.
    NoJson,
}

struct Job {
    media: PathBuf,
    src: Src,
}

impl Job {
    /// El .json propio (solo estos cuentan para borrar .json).
    fn own_json(&self) -> Option<&Path> {
        match &self.src {
            Src::Json(j) => Some(j),
            _ => None,
        }
    }
}

fn is_video_name(name: &str) -> bool {
    let l = name.to_lowercase();
    [".mp4", ".mov", ".m4v", ".3gp"].iter().any(|e| l.ends_with(e))
}

fn is_photo_name(name: &str) -> bool {
    let l = name.to_lowercase();
    [".jpg", ".jpeg", ".heic", ".heif", ".png", ".webp"].iter().any(|e| l.ends_with(e))
}

// Índices de los contadores del progreso
pub const C_DATE: usize = 0;
pub const C_GPS: usize = 1;
pub const C_DESC: usize = 2;
pub const C_VIDEO: usize = 3;
pub const C_FILETIME: usize = 4;
pub const C_ERR: usize = 5;
pub const C_NODATE: usize = 6;
pub const C_OTHER: usize = 7;
/// .json cuyos datos ya están dentro del archivo (se pueden borrar / se borraron).
pub const C_JSON_DEL: usize = 8;
/// .json que se conservan porque algún dato no cabe dentro del archivo.
pub const C_JSON_KEEP: usize = 9;
/// Fotos/videos con la fecha corregida porque era distinta.
pub const C_DATE_FIX: usize = 10;
/// Archivos que ya estaban al día: no se escribió nada.
pub const C_UPTODATE: usize = 11;
/// Hora distinta en horas exactas (zona horaria): no se tocan.
pub const C_ZONE: usize = 12;
/// Videos de "foto en movimiento" que toman la fecha de su foto gemela.
pub const C_TWIN: usize = 13;
/// Sin .json: fecha tomada de la propia foto/video.
pub const C_OWN: usize = 14;
/// Sin .json ni fecha interna: fecha sacada del nombre del archivo.
pub const C_NAME: usize = 15;
/// Videos a los que se añade o corrige el lugar (GPS).
pub const C_VGPS: usize = 16;
/// Fotos a las que se añaden las personas etiquetadas.
pub const C_PEOPLE: usize = 17;

/// Estado compartido entre el trabajo y la ventana.
#[derive(Default)]
pub struct Progress {
    pub phase: Mutex<String>,
    pub dirs: AtomicUsize,
    pub total: AtomicUsize,
    pub done: AtomicUsize,
    pub c: [AtomicUsize; 18],
    pub errors: Mutex<Vec<(PathBuf, String)>>,
    pub zone: Mutex<Vec<(PathBuf, String)>>,
    pub unmatched: Mutex<Vec<PathBuf>>,
    pub cancel: AtomicBool,
    pub finished: AtomicBool,
    pub fatal: Mutex<Option<String>>,
}

impl Progress {
    pub fn get(&self, i: usize) -> usize {
        self.c[i].load(Relaxed)
    }
    fn set_phase(&self, s: &str) {
        *self.phase.lock().unwrap() = s.to_string();
    }
}

/// Lo que `collect` va juntando de todas las carpetas.
#[derive(Default)]
struct Found {
    jobs: Vec<Job>,
    /// todos los .json del Takeout: nombre (minúsculas) -> rutas
    all_json: HashMap<String, Vec<PathBuf>>,
    /// archivos sin .json en su carpeta
    orphans: Vec<PathBuf>,
}

fn collect(root: &Path, f: &mut Found, p: &Progress) -> Result<()> {
    if p.cancel.load(Relaxed) {
        return Ok(());
    }
    let mut files: Vec<String> = Vec::new();
    for e in fs::read_dir(root).with_context(|| tf!("leyendo {}", "reading {}", root.display()))? {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        if e.file_type()?.is_dir() {
            collect(&e.path(), f, p)?;
        } else {
            files.push(name);
        }
    }
    p.dirs.fetch_add(1, Relaxed);
    let jobs = &mut f.jobs;
    for n in files.iter().filter(|n| n.to_lowercase().ends_with(".json")) {
        f.all_json.entry(n.to_lowercase()).or_default().push(root.join(n));
    }
    let jsons: HashMap<String, String> =
        files.iter().filter(|n| n.to_lowercase().ends_with(".json")).map(|n| (n.to_lowercase(), n.clone())).collect();
    let mut used: HashSet<String> = HashSet::new();
    let mut pending = Vec::new();
    // nombre de archivo (minúsculas) -> su .json, para los videos gemelos
    let mut matched: HashMap<String, PathBuf> = HashMap::new();
    // foto sin extensión (minúsculas) -> su nombre, para reconocer las "fotos en movimiento"
    let photos: HashMap<String, &String> =
        files.iter().filter(|n| is_photo_name(n)).map(|n| (split_ext(n).0.to_lowercase(), n)).collect();
    let mut clips: Vec<(String, &String)> = Vec::new();
    for name in files.iter().filter(|n| is_media(n)) {
        // "X" (un MP4 sin extensión) junto a "X.jpg": es el clip de esa foto, y el .json es de la foto.
        if split_ext(name).1.is_empty()
            && let Some(photo) = photos.get(&name.to_lowercase())
            && sniff(&root.join(name)) == Kind::Video
        {
            clips.push((name.clone(), photo));
            continue;
        }
        match candidates(name).into_iter().find_map(|c| jsons.get(&c.to_lowercase())) {
            Some(j) => {
                used.insert(j.to_lowercase());
                matched.insert(name.to_lowercase(), root.join(j));
                jobs.push(Job { media: root.join(name), src: Src::Json(root.join(j)) });
            }
            None => pending.push(name.clone()),
        }
    }
    // Último recurso: el campo "title" de los JSON que nadie reclamó.
    if !pending.is_empty() {
        let mut by_title: HashMap<String, Vec<String>> = HashMap::new();
        for (low, real) in &jsons {
            if used.contains(low) || low.starts_with("metadat") {
                continue;
            }
            if let Ok(sc) = read_sidecar(&root.join(real))
                && !sc.title.is_empty()
            {
                by_title.entry(sc.title.to_lowercase()).or_default().push(real.clone());
            }
        }
        let mut still = Vec::new();
        for name in pending {
            match by_title.get(&name.to_lowercase()) {
                Some(v) if v.len() == 1 => {
                    matched.insert(name.to_lowercase(), root.join(&v[0]));
                    jobs.push(Job { media: root.join(&name), src: Src::Json(root.join(&v[0])) })
                }
                _ => still.push(name),
            }
        }
        // Videos de "foto en movimiento": "X.MP4" junto a "X.jpg" / "X.heic".
        for name in still {
            match photos.get(&split_ext(&name).0.to_lowercase()) {
                Some(photo) if is_video_name(&name) => clips.push((name, photo)),
                _ => f.orphans.push(root.join(&name)),
            }
        }
    }
    for (name, photo) in clips {
        let src = match matched.get(&photo.to_lowercase()) {
            Some(j) => Src::TwinJson(j.clone()),
            None => Src::TwinPhoto(root.join(photo)),
        };
        jobs.push(Job { media: root.join(&name), src });
    }
    Ok(())
}

/// Para los archivos sin .json en su carpeta: busca su .json en todo el Takeout
/// (solo si es único y su "title" coincide con el archivo); si no, se queda sin .json.
fn resolve_orphans(f: &mut Found) {
    for media in std::mem::take(&mut f.orphans) {
        let name = media.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let (stem, _) = split_ext(&name);
        let stem_l = split_dup(stem).0.trim_end().to_lowercase();
        let found = candidates(&name).into_iter().find_map(|c| match f.all_json.get(&c.to_lowercase()) {
            Some(v) if v.len() == 1 => {
                let title = read_sidecar(&v[0]).ok()?.title.to_lowercase();
                let t_stem = split_ext(&title).0.to_string();
                (title == name.to_lowercase() || t_stem == stem_l).then(|| v[0].clone())
            }
            _ => None,
        });
        let src = match found {
            Some(j) => Src::Json(j),
            None => Src::NoJson,
        };
        f.jobs.push(Job { media, src });
    }
}

/// Qué hacer con los .json cuyos datos ya quedaron dentro de sus archivos.
#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub enum Remove {
    #[default]
    Keep,
    RecycleBin,
    Forever,
}

/// Recorre la carpeta y, si `apply`, escribe la metadata. Informa en `p`.
/// Con `apply`, `remove` dice qué hacer con los .json cuyos datos ya quedaron dentro de sus archivos.
pub fn run(root: &Path, apply: bool, remove: Remove, threads: usize, p: &Progress) {
    if let Err(e) = run_inner(root, apply, remove, threads, p) {
        *p.fatal.lock().unwrap() = Some(format!("{e:#}"));
    }
    p.finished.store(true, Relaxed);
}

// Estado de cada archivo para decidir si su .json se puede borrar.
const S_PENDING: u8 = 0; // no se llegó a procesar (Detener)
const S_INSIDE: u8 = 1; // todos los datos del .json están dentro del archivo
const S_KEEP: u8 = 2; // algo no cabe dentro, o hubo un error: el .json se conserva

fn run_inner(root: &Path, apply: bool, remove: Remove, threads: usize, p: &Progress) -> Result<()> {
    p.set_phase(t("Buscando fotos, videos y sus archivos .json…", "Looking for photos, videos and their .json files…"));
    let mut found = Found::default();
    collect(root, &mut found, p)?;
    resolve_orphans(&mut found);
    let jobs = found.jobs;
    p.total.store(jobs.len(), Relaxed);
    p.set_phase(if apply {
        t("Escribiendo la metadata en los archivos…", "Writing the metadata into the files…")
    } else {
        t("Revisando qué le falta a cada archivo…", "Checking what each file is missing…")
    });

    let state: Vec<AtomicU8> = jobs.iter().map(|_| AtomicU8::new(S_PENDING)).collect();
    let pool = rayon::ThreadPoolBuilder::new().num_threads(threads.max(1)).build()?;
    pool.install(|| {
        jobs.par_iter().zip(state.par_iter()).for_each(|(job, st)| {
            if p.cancel.load(Relaxed) {
                return;
            }
            match process(job, apply, p) {
                Ok(inside) => st.store(if inside { S_INSIDE } else { S_KEEP }, Relaxed),
                Err(e) => {
                    st.store(S_KEEP, Relaxed);
                    p.c[C_ERR].fetch_add(1, Relaxed);
                    p.errors.lock().unwrap().push((job.media.clone(), format!("{e:#}")));
                }
            }
            p.done.fetch_add(1, Relaxed);
        })
    });

    // Un .json puede servir a varios archivos (original y editado): solo se borra
    // si TODOS sus archivos tienen ya sus datos dentro.
    let mut by_json: HashMap<&Path, bool> = HashMap::new();
    for (job, st) in jobs.iter().zip(&state) {
        let Some(json) = job.own_json() else { continue }; // los gemelos no deciden
        let ok = st.load(Relaxed) == S_INSIDE;
        by_json.entry(json).and_modify(|v| *v &= ok).or_insert(ok);
    }
    let (done, keep): (Vec<_>, Vec<_>) = by_json.into_iter().partition(|x| x.1);
    p.c[C_JSON_KEEP].fetch_add(keep.len(), Relaxed);
    if apply && remove != Remove::Keep && !p.cancel.load(Relaxed) {
        p.set_phase(t("Quitando los .json que ya no hacen falta…", "Removing the .json files you no longer need…"));
        let files: Vec<&Path> = done.iter().map(|x| x.0).collect();
        remove_files(&files, remove, p);
    } else {
        p.c[C_JSON_DEL].fetch_add(done.len(), Relaxed);
    }
    p.set_phase(if p.cancel.load(Relaxed) { t("Detenido.", "Stopped.") } else { t("Terminado.", "Finished.") });
    Ok(())
}

/// Envía los archivos a la Papelera o los borra. Un archivo que no cabe en la Papelera se queda
/// donde está: nunca se borra del todo si no se pidió.
fn remove_files(files: &[&Path], how: Remove, p: &Progress) {
    let fail = |f: &Path, msg: String| {
        p.c[C_ERR].fetch_add(1, Relaxed);
        p.errors.lock().unwrap().push((f.to_path_buf(), msg));
    };
    let mut removed = 0;
    for part in files.chunks(200) {
        if p.cancel.load(Relaxed) {
            return;
        }
        if how == Remove::Forever {
            for f in part {
                match fs::remove_file(f) {
                    Ok(()) => _ = p.c[C_JSON_DEL].fetch_add(1, Relaxed),
                    Err(e) => fail(f, tf!("no se pudo borrar el .json: {e}", "couldn't delete the .json: {e}")),
                }
            }
            continue;
        }
        let res = trash::delete_all(part);
        let left: Vec<&&Path> = part.iter().filter(|f| f.exists()).collect();
        removed += part.len() - left.len();
        p.c[C_JSON_DEL].fetch_add(part.len() - left.len(), Relaxed);
        if removed == 0 {
            // Ni uno: la Papelera no está disponible en esta unidad. Un solo aviso para todos.
            p.c[C_JSON_KEEP].fetch_add(files.len(), Relaxed);
            let folder = files[0].parent().unwrap_or(files[0]);
            fail(
                folder,
                tf!(
                    "la Papelera no está disponible en esta unidad: se conservan los {} archivos .json",
                    "the Recycle Bin isn't available on this drive: all {} .json files were kept",
                    files.len()
                ),
            );
            return;
        }
        let why = res.err().map(|e| e.to_string()).unwrap_or_default();
        for f in left {
            fail(
                f,
                tf!(
                    "no se pudo enviar el .json a la Papelera: {why}",
                    "couldn't send the .json to the Recycle Bin: {why}"
                ),
            );
        }
    }
}

fn count_wrote(w: &Wrote, p: &Progress) {
    for (on, c) in [(w.date, C_DATE), (w.date_fix, C_DATE_FIX), (w.gps, C_GPS), (w.desc, C_DESC), (w.people, C_PEOPLE)]
    {
        if on {
            p.c[c].fetch_add(1, Relaxed);
        }
    }
}

/// Fecha de Windows: solo se escribe si es distinta. Devuelve si hubo que cambiarla.
fn fix_times(media: &Path, when: DateTime<Utc>, force: bool, apply: bool, p: &Progress) -> Result<bool> {
    let need = force || !file_times_ok(media, when);
    if need {
        if apply {
            set_file_times(media, when)?;
        }
        p.c[C_FILETIME].fetch_add(1, Relaxed);
    }
    Ok(need)
}

/// Fecha interna de una foto (para los videos gemelos cuyo .json ya no está).
fn photo_time(photo: &Path) -> Option<DateTime<Utc>> {
    let ft = match sniff(photo) {
        Kind::Jpeg => FileExtension::JPEG,
        Kind::Png => FileExtension::PNG { as_zTXt_chunk: true },
        Kind::Webp => FileExtension::WEBP,
        Kind::Heif => FileExtension::HEIF,
        _ => return None,
    };
    let buf = fs::read(photo).ok()?;
    BYTES_READ.fetch_add(buf.len() as u64, Relaxed);
    exif_time(&Metadata::new_from_vec(&buf, ft).ok()?)
}

/// Archivo sin .json: 1) su propia fecha interna -> solo la fecha de Windows;
/// 2) si no tiene, la fecha del nombre -> se guarda dentro (si se puede) y en Windows;
/// 3) si tampoco, se lista como "sin fecha en ningún sitio".
fn process_no_json(job: &Job, apply: bool, p: &Progress) -> Result<bool> {
    let kind = sniff(&job.media);
    let own = match kind {
        Kind::Jpeg | Kind::Png | Kind::Webp | Kind::Heif => photo_time(&job.media),
        Kind::Video => mp4_time(&job.media),
        Kind::Gif => gif_time(&job.media),
        _ => None,
    };
    if let Some(t) = own {
        p.c[C_OWN].fetch_add(1, Relaxed);
        if !fix_times(&job.media, t, false, apply, p)? {
            p.c[C_UPTODATE].fetch_add(1, Relaxed);
        }
        return Ok(false);
    }
    let name = job.media.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let Some(t) = name_time(&name) else {
        p.unmatched.lock().unwrap().push(job.media.clone());
        return Ok(false);
    };
    p.c[C_NAME].fetch_add(1, Relaxed);
    let wrote = match kind {
        k @ (Kind::Jpeg | Kind::Png | Kind::Webp) => {
            exif_edit(&job.media, k, &Sidecar::default(), t, None, apply)?.any()
        }
        Kind::Heif => exif_edit(&job.media, Kind::Heif, &Sidecar::default(), t, None, apply).is_ok_and(|w| w.any()),
        Kind::Video => mp4_edit(&job.media, t, None, apply)?.changed,
        Kind::Gif => gif_edit(&job.media, &Sidecar::default(), t, None, apply)?.any(),
        _ => false,
    };
    let times = fix_times(&job.media, t, wrote, apply, p)?;
    if !wrote && !times {
        p.c[C_UPTODATE].fetch_add(1, Relaxed);
    }
    Ok(false)
}

/// Devuelve `true` si, tras aplicar, todos los datos útiles del .json están dentro del archivo.
/// Solo escribe lo que falta o es distinto: un archivo al día no se toca.
fn process(job: &Job, apply: bool, p: &Progress) -> Result<bool> {
    // Video de "foto en movimiento": ya trae su fecha interna de la cámara;
    // solo se le pone la fecha de Windows de su foto.
    if let Src::NoJson = job.src {
        return process_no_json(job, apply, p);
    }
    let twin_when = match &job.src {
        Src::Json(_) | Src::NoJson => None,
        Src::TwinJson(j) => Some(read_sidecar(j).with_context(|| format!("JSON {}", j.display()))?.time()),
        Src::TwinPhoto(ph) => Some(photo_time(ph)),
    };
    if let Some(w) = twin_when {
        let Some(when) = w else {
            p.c[C_NODATE].fetch_add(1, Relaxed);
            return Ok(false);
        };
        p.c[C_TWIN].fetch_add(1, Relaxed);
        if !fix_times(&job.media, when, false, apply, p)? {
            p.c[C_UPTODATE].fetch_add(1, Relaxed);
        }
        return Ok(false);
    }
    let Src::Json(json) = &job.src else { unreachable!() };

    let sc = read_sidecar(json).with_context(|| format!("JSON {}", json.display()))?;
    let hint = job.media.file_name().and_then(|n| name_time(&n.to_string_lossy()));
    let Some(when) = sc.time() else {
        p.c[C_NODATE].fetch_add(1, Relaxed);
        return Ok(false);
    };
    let (inside, wrote, zone) = match sniff(&job.media) {
        k @ (Kind::Jpeg | Kind::Png | Kind::Webp) => {
            let w = exif_edit(&job.media, k, &sc, when, hint, apply)?;
            count_wrote(&w, p);
            (w.zone.is_none() && !w.people_out, w.any(), w.zone)
        }
        Kind::Video => {
            let v = mp4_edit(&job.media, when, hint, apply)?;
            if v.changed {
                p.c[C_VIDEO].fetch_add(1, Relaxed);
            }
            // Lugar: se compara con el que ya trae el video (±11 m, la precisión de ©xyz).
            let mut gps = false;
            if v.zone.is_none()
                && let Some(g) = sc.geo()
            {
                let same = mp4_gps(&job.media)
                    .is_some_and(|(a, o)| (a - g.latitude).abs() < 1e-4 && (o - g.longitude).abs() < 1e-4);
                if !same {
                    if apply {
                        mp4_set_gps(&job.media, g.latitude, g.longitude, g.altitude)?;
                    }
                    p.c[C_VGPS].fetch_add(1, Relaxed);
                    gps = true;
                }
            }
            // La descripción y las personas no se guardan dentro de los videos.
            let inside = v.zone.is_none() && sc.description.trim().is_empty() && sc.people.is_empty();
            (inside, v.changed || gps, v.zone)
        }
        Kind::Heif => match exif_edit(&job.media, Kind::Heif, &sc, when, hint, apply) {
            Ok(w) => {
                count_wrote(&w, p);
                (w.zone.is_none() && !w.people_out, w.any(), w.zone)
            }
            Err(e) => {
                // No se pudo escribir dentro con seguridad: queda como antes (solo fecha de Windows).
                p.c[C_ERR].fetch_add(1, Relaxed);
                p.errors.lock().unwrap().push((
                    job.media.clone(),
                    tf!("{e:#} (se deja la foto como estaba)", "{e:#} (the photo is left as it was)"),
                ));
                p.c[C_OTHER].fetch_add(1, Relaxed);
                (false, false, None)
            }
        },
        Kind::Gif => {
            let w = gif_edit(&job.media, &sc, when, hint, apply)?;
            count_wrote(&w, p);
            (w.zone.is_none() && !w.people_out, w.any(), w.zone)
        }
        Kind::Other => {
            // Solo cambia la fecha de Windows, que se pierde fácil: el .json se conserva.
            p.c[C_OTHER].fetch_add(1, Relaxed);
            (false, false, None)
        }
    };
    if let Some((own, text)) = zone {
        // Hora distinta por zona horaria: el contenido no se toca y la fecha de Windows
        // se toma de la propia foto/video (la de Google está desplazada).
        p.c[C_ZONE].fetch_add(1, Relaxed);
        p.zone.lock().unwrap().push((job.media.clone(), text));
        fix_times(&job.media, own, wrote, apply, p)?;
        return Ok(false);
    }
    // Si se reescribió la foto, sus fechas de Windows cambiaron: hay que ponerlas.
    let times = fix_times(&job.media, when, wrote, apply, p)?;
    if !wrote && !times {
        p.c[C_UPTODATE].fetch_add(1, Relaxed);
    }
    Ok(inside)
}

/// Informe CSV (se abre con Excel): archivos sin JSON y errores.
pub fn write_report(path: &Path, p: &Progress) -> Result<()> {
    let mut out = format!("\u{feff}{}\r\n", t("tipo;archivo;detalle", "type;file;detail"));
    for u in p.unmatched.lock().unwrap().iter() {
        out += &tf!("sin fecha en ningún sitio;{};\r\n", "no date anywhere;{};\r\n", u.display());
    }
    for (f, e) in p.zone.lock().unwrap().iter() {
        out += &tf!(
            "zona horaria distinta (no se tocó);{};{}\r\n",
            "different time zone (left untouched);{};{}\r\n",
            f.display(),
            e
        );
    }
    for (f, e) in p.errors.lock().unwrap().iter() {
        out += &format!("error;{};{}\r\n", f.display(), e.replace(';', ","));
    }
    fs::write(path, out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn zona_horaria() {
        assert!(matches!(classify(0), DateCmp::Same));
        assert!(matches!(classify(1), DateCmp::Differs)); // 1 segundo de diferencia: se corrige
        assert!(matches!(classify(-1), DateCmp::Differs));
        assert!(matches!(classify(-75), DateCmp::Differs));
        assert!(matches!(classify(7200), DateCmp::Zone(7200)));
        assert!(matches!(classify(-5 * 3600 - 1800), DateCmp::Zone(_))); // -5:30
        assert!(matches!(classify(5 * 3600 + 2700), DateCmp::Zone(_))); // +5:45 Nepal
        assert!(matches!(classify(3600 + 120), DateCmp::Differs));
        assert!(matches!(classify(30 * 86400), DateCmp::Differs)); // días: no es zona
        assert_eq!(zone_text(-5 * 3600 - 1800), "-5 h 30 min");
        assert_eq!(zone_text(7200), "+2 h");
    }

    /// Prueba sobre una carpeta real (sin ventana):
    /// TAKEOUT_DIR=... TAKEOUT_APPLY=1 cargo test --release -- --ignored --nocapture carpeta
    #[test]
    #[ignore]
    fn carpeta() {
        let dir = std::env::var("TAKEOUT_DIR").expect("TAKEOUT_DIR");
        let apply = std::env::var("TAKEOUT_APPLY").is_ok();
        let delete = match std::env::var("TAKEOUT_REMOVE").as_deref() {
            Ok("bin") => Remove::RecycleBin,
            Ok("forever") => Remove::Forever,
            _ => Remove::Keep,
        };
        let p = Progress::default();
        run(Path::new(&dir), apply, delete, 4, &p);
        let names = [
            "fecha",
            "gps",
            "desc",
            "video",
            "fecha_windows",
            "errores",
            "sin_fecha",
            "otros",
            "json_borrables",
            "json_conservados",
            "fecha_corregida",
            "al_dia",
            "zona",
            "gemelos",
            "fecha_propia",
            "fecha_nombre",
            "gps_video",
            "personas",
        ];
        for (i, n) in names.iter().enumerate() {
            println!("{n}: {}", p.get(i));
        }
        println!("sin_fecha_en_ningun_sitio: {}", p.unmatched.lock().unwrap().len());
        for u in p.unmatched.lock().unwrap().iter().take(30) {
            println!("SIN FECHA: {}", u.display());
        }
        for (f, e) in p.errors.lock().unwrap().iter() {
            println!("ERROR: {} -> {e}", f.display());
        }
        for (f, e) in p.zone.lock().unwrap().iter() {
            println!("ZONA: {} -> {e}", f.display());
        }
        println!("fatal: {:?}", p.fatal.lock().unwrap());
    }

    /// Necesita una unidad con la Papelera activada, así que no se ejecuta por defecto.
    #[test]
    #[ignore]
    fn papelera() {
        let f = std::env::temp_dir().join(format!("takeout-meta-{}.json", std::process::id()));
        fs::write(&f, "{}").unwrap();
        let p = Progress::default();
        remove_files(&[&f], Remove::RecycleBin, &p);
        assert!(!f.exists(), "{:?}", p.errors.lock().unwrap());
        assert_eq!(p.get(C_JSON_DEL), 1);
    }

    #[test]
    fn borrar_para_siempre() {
        let f = std::env::temp_dir().join(format!("takeout-meta-del-{}.json", std::process::id()));
        fs::write(&f, "{}").unwrap();
        let p = Progress::default();
        remove_files(&[&f, Path::new("no-existe.json")], Remove::Forever, &p);
        assert!(!f.exists());
        assert_eq!((p.get(C_JSON_DEL), p.get(C_ERR)), (1, 1));
    }

    #[test]
    fn clip_sin_extension() {
        let d = std::env::temp_dir().join(format!("takeout-meta-clip-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        let clip = b"\0\0\0\x18ftypmp42\0\0\0\0mp42isom";
        fs::write(d.join("20200102_030405.jpg"), [0xFF, 0xD8, 0xFF, 0xD9, 0, 0, 0, 0, 0, 0, 0, 0]).unwrap();
        fs::write(d.join("20200102_030405"), clip).unwrap(); // clip de la foto
        fs::write(d.join("20200102_030405.jpg.supplemental-metadata.json"), "{}").unwrap();
        fs::write(d.join("20200102_030406"), clip).unwrap(); // video suelto con su propio .json
        fs::write(d.join("20200102_030406.supplemental-metadata.json"), "{}").unwrap();
        let mut f = Found::default();
        collect(&d, &mut f, &Progress::default()).unwrap();
        fs::remove_dir_all(&d).unwrap();
        let src = |n: &str| &f.jobs.iter().find(|j| j.media.file_name().unwrap() == n).unwrap().src;
        assert_eq!(f.jobs.len(), 3);
        assert!(matches!(src("20200102_030405.jpg"), Src::Json(_)));
        assert!(matches!(src("20200102_030405"), Src::TwinJson(_))); // el .json es solo de la foto
        assert!(matches!(src("20200102_030406"), Src::Json(_)));
    }

    #[test]
    fn personas_xmp() {
        let n = vec!["Persona Uno".to_string(), "Persona & Dos".to_string()];
        let nuevo = xmp_with_people(None, &n).unwrap();
        assert_eq!(xmp_people_get(&nuevo), n);
        // XMP ajeno (como el de las fotos en movimiento): se conserva y se añade lo nuestro
        let ajeno = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:GCamera="http://ns.google.com/photos/1.0/camera/" GCamera:MotionPhoto="1"/></rdf:RDF></x:xmpmeta>"#;
        let m = xmp_with_people(Some(ajeno), &n).unwrap();
        assert!(m.contains(r#"GCamera:MotionPhoto="1""#));
        assert_eq!(xmp_people_get(&m), n);
        // lista existente: se une sin repetir
        let m2 = xmp_with_people(Some(&m), &["Persona Tres".to_string(), "Persona & Dos".to_string()]).unwrap();
        assert_eq!(xmp_people_get(&m2), vec!["Persona Uno", "Persona & Dos", "Persona Tres"]);
        assert_eq!(crc32(b"IEND"), 0xAE42_6082);
    }

    #[test]
    fn xmp_gif() {
        assert_eq!(xmp_coord("1,14.074020S").map(|v| (v * 1e6).round() / 1e6), Some(-1.234567));
        assert_eq!(xmp_coord(&xmp_coord_fmt(-12.3456789, 'E', 'W')).map(|v| (v * 1e6).round() / 1e6), Some(-12.345679));
        let x = r#"<rdf:Description exif:DateTimeOriginal="2020-01-02T03:04:05+02:00"><dc:description><rdf:Alt><rdf:li xml:lang="x-default">Hola &amp; adiós</rdf:li></rdf:Alt></dc:description>"#;
        assert_eq!(xmp_time(x).map(|t| t.timestamp()), Some(1_577_927_045));
        assert_eq!(xmp_prop(x, "dc:description").as_deref(), Some("Hola & adiós"));
        assert_eq!(
            xmp_prop("<d exif:DateTimeOriginal='2020-01-02T03:04:05'/>", "exif:DateTimeOriginal").as_deref(),
            Some("2020-01-02T03:04:05")
        );
        assert!(xmp_time("<exif:DateTimeOriginal>2020-01-02T03:04:05</exif:DateTimeOriginal>").is_some());
    }

    #[test]
    fn iso6709() {
        assert_eq!(parse_iso6709("-01.2345-012.3456/"), Some((-1.2345, -12.3456)));
        assert_eq!(parse_iso6709("-1.2345-12.3456/"), Some((-1.2345, -12.3456)));
        assert_eq!(parse_iso6709("+12.3456-098.7654+010.000/"), Some((12.3456, -98.7654)));
        assert_eq!(format!("{:+08.4}{:+09.4}", -1.2345f64, -12.3456f64), "-01.2345-012.3456");
    }

    #[test]
    fn desempate_zona() {
        let t = |s: i64| DateTime::<Utc>::from_timestamp(s, 0).unwrap();
        let g = t(1_577_934_245); // Google
        let own = t(1_577_934_245 - 3 * 3600); // interna desplazada -3 h
        assert!(google_wins(Some(t(1_577_934_225)), g, own)); // nombre = Google (20 s) -> gana Google
        assert!(!google_wins(Some(own), g, own)); // nombre = interna -> se respeta la interna
        assert!(!google_wins(None, g, own)); // sin nombre con fecha -> se respeta la interna
    }

    #[test]
    fn fecha_en_nombre() {
        let f = |n: &str| name_time(n).map(|t| t.with_timezone(&Local).format("%Y-%m-%d %H:%M:%S").to_string());
        assert_eq!(f("20200102_030405.heic").as_deref(), Some("2020-01-02 03:04:05"));
        assert_eq!(f("IMG_20200102_030405.jpg").as_deref(), Some("2020-01-02 03:04:05"));
        assert_eq!(f("Screenshot_20200102-030405_App.jpg").as_deref(), Some("2020-01-02 03:04:05"));
        assert_eq!(f("Screen_Recording_20200102_030405_Una App.mp4").as_deref(), Some("2020-01-02 03:04:05"));
        assert_eq!(f("Collage_2020-01-02_03_04_05.jpg").as_deref(), Some("2020-01-02 03:04:05"));
        assert!(f("FB_IMG_1577934245678.jpg").is_some());
        assert!(f("Clip-1577934245.mp4").is_none()); // 10 dígitos: puede ser un número cualquiera
        assert!(f("0a1b2c3d4e5f60718293a4b5c6d7e8f9.jpg").is_none());
        assert!(f("IMG-20200102-WA0001.jpg").is_none()); // solo fecha, sin hora
        assert!(!is_media("registro-2020-01-02.log"));
        assert!(is_media("20200102_030405"));
    }

    #[test]
    fn nombres_nuevos() {
        let has = |m: &str, j: &str| candidates(m).iter().any(|c| c.eq_ignore_ascii_case(j));
        assert!(has(
            "Video de ejemplo con un título inventado\u{1F389} _abc.mp4",
            "Video de ejemplo con un título inventado\u{1F389} _ab.json"
        ));
        assert!(has(
            "\u{1F525}Otro título inventado que comienza con emojis.mp4",
            "\u{1F525}Otro título inventado que comienza con emoji.json"
        ));
        assert!(has(
            "fedcba9876543210fedcba9876543210 (2).jpg",
            "fedcba9876543210fedcba9876543210.jpg.supplemen (2).json"
        ));
        assert!(has("20200102_030405(0).jpg", "20200102_030405.jpg.supplemental-metadata(0).json"));
        assert!(has(
            "\u{1F7E0} Tercer título inventado, acaba en espacio 1 .mp4",
            "\u{1F7E0} Tercer título inventado, acaba en espacio 1.json"
        ));
    }

    #[test]
    fn nombres() {
        let has = |n: &str, j: &str| assert!(candidates(n).iter().any(|c| c == j), "{n} -> {j}\n{:?}", candidates(n));
        has("20200102_030405.jpg", "20200102_030405.jpg.supplemental-metadata.json");
        has("IMG_20200102_030405678.jpg", "IMG_20200102_030405678.jpg.supplemental-metada.json");
        has("Screenshot_20200102-030405_Calculator.jpg", "Screenshot_20200102-030405_Calculator.jpg.supp.json");
        has("0123456789abcdef0123456789abcdef(1).jpg", "0123456789abcdef0123456789abcdef.jpg.supplemen(1).json");
        has(
            "Screenshot_2020-01-02-03-04-05-678_com.ejemplos.android.jpg",
            "Screenshot_2020-01-02-03-04-05-678_com.ejemplo.json",
        );
        has("20200102_030405-editado.jpg", "20200102_030405.jpg.supplemental-metadata.json");
        has("20200102_030405", "20200102_030405.supplemental-metadata.json");
        has("20200102_030405", "20200102_030405.jpg.supplemental-metadata.json");
        has("01234567-89ab-4cde-8f01-23456789abcd-editada.jpg", "01234567-89ab-4cde-8f01-23456789abcd.supplemen.json");
    }
}
