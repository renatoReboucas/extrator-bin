use std::io::{Cursor, Read};

use flate2::read::{GzDecoder, ZlibDecoder};

/// Limite de segurança para conteúdo descompactado de invólucros (5 GB).
const MAX_DECOMPRESSED_BYTES: u64 = crate::batch::MAX_UNPACK_BYTES;
const MAX_DEPTH: u8 = 2;

/// GUID do WMA/ASF (primeiros 16 bytes do cabeçalho ASF).
const ASF_GUID: [u8; 16] = [
    0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE,
    0x6C,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detected {
    pub data: Vec<u8>,
    pub extension: String,
}

/// Tenta identificar um `.bin` de terceiros. Se o conteúdo estiver dentro de
/// um invólucro comum (gzip, zlib, zip, bzip2, xz), descompacta e tenta de novo.
pub fn detect_foreign(bytes: &[u8]) -> Option<Detected> {
    detect_bytes(bytes, 0)
}

fn detect_bytes(bytes: &[u8], depth: u8) -> Option<Detected> {
    // 1. Assinaturas de áudio (manuais e `infer` restrito a áudio).
    if let Some(extension) = identify_audio(bytes) {
        return Some(Detected {
            data: bytes.to_vec(),
            extension,
        });
    }

    // 2. Invólucros comuns: descompacta e tenta de novo.
    if depth < MAX_DEPTH {
        if let Some(decompressed) = unwrap_container(bytes) {
            if let Some(found) = detect_bytes(&decompressed, depth + 1) {
                return Some(found);
            }
        }
    }

    // 3. `infer` para imagens, documentos etc. — exceto arquivos compactados,
    //    que já foram tratados no passo 2 (se não deram nada, é desconhecido).
    let kind = infer::get(bytes)?;
    let mime = kind.mime_type();
    if is_archive_mime(mime) {
        return None;
    }
    let extension = preferred_extension(mime).unwrap_or_else(|| kind.extension().to_string());
    Some(Detected {
        data: bytes.to_vec(),
        extension,
    })
}

fn is_archive_mime(mime: &str) -> bool {
    matches!(
        mime,
        "application/gzip"
            | "application/x-gzip"
            | "application/zip"
            | "application/x-zip-compressed"
            | "application/x-bzip2"
            | "application/x-xz"
            | "application/zlib"
    )
}

/// Identifica áudio por assinaturas manuais e, depois, pelo `infer` (apenas
/// tipos `audio/*`).
fn identify_audio(bytes: &[u8]) -> Option<String> {
    if bytes.starts_with(b"#!AMR\n") || bytes.starts_with(b"#!AMR-WB\n") {
        return Some("amr".into());
    }
    if bytes.starts_with(b"MThd") {
        return Some("mid".into());
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"FORM" && (&bytes[8..12] == b"AIFF" || &bytes[8..12] == b"AIFC") {
        return Some("aiff".into());
    }
    if bytes.starts_with(b"fLaC") {
        return Some("flac".into());
    }
    if bytes.starts_with(b"OggS") {
        return Some("ogg".into());
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        return Some("wav".into());
    }
    if bytes.len() >= 12
        && &bytes[4..8] == b"ftyp"
        && (&bytes[8..12] == b"M4A " || &bytes[8..12] == b"M4B ")
    {
        return Some("m4a".into());
    }
    if bytes.starts_with(&ASF_GUID) {
        return Some("wma".into());
    }
    if looks_like_adts(bytes) {
        return Some("aac".into());
    }
    if looks_like_mp3_frame(bytes) {
        return Some("mp3".into());
    }

    let kind = infer::get(bytes)?;
    let mime = kind.mime_type();
    if !mime.starts_with("audio/") {
        return None;
    }
    Some(preferred_extension(mime).unwrap_or_else(|| kind.extension().to_string()))
}

fn preferred_extension(mime: &str) -> Option<String> {
    let ext = match mime {
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/wav" | "audio/x-wav" | "audio/wave" | "audio/vnd.wave" => "wav",
        "audio/ogg" | "video/ogg" | "application/ogg" => "ogg",
        "audio/flac" | "audio/x-flac" => "flac",
        "audio/mp4" | "audio/x-m4a" => "m4a",
        "audio/aac" | "audio/aacp" => "aac",
        "audio/aiff" | "audio/x-aiff" => "aiff",
        "audio/amr" => "amr",
        "audio/midi" | "audio/x-midi" => "mid",
        "audio/opus" => "opus",
        "audio/basic" => "au",
        "audio/x-ms-wma" => "wma",
        _ => return None,
    };
    Some(ext.to_string())
}

/// ADTS (AAC): sync 0xFFF, layer 00 nos bits 2-1 do segundo byte.
fn looks_like_adts(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && bytes[0] == 0xFF && (bytes[1] & 0xF6) == 0xF0
}

/// MP3 sem tag ID3: começa direto em um frame sync (11 bits em 1, layer/versão
/// e bitrate/sample rate válidos).
fn looks_like_mp3_frame(bytes: &[u8]) -> bool {
    if bytes.len() < 4 || bytes[0] != 0xFF || (bytes[1] & 0xE0) != 0xE0 {
        return false;
    }
    let version = (bytes[1] >> 3) & 0x03;
    let layer = (bytes[1] >> 1) & 0x03;
    if version == 0x01 || layer == 0 {
        return false;
    }
    let bitrate = bytes[2] >> 4;
    let sample_rate = (bytes[2] >> 2) & 0x03;
    if bitrate == 0 || bitrate == 0x0F || sample_rate == 0x03 {
        return false;
    }
    true
}

fn unwrap_container(bytes: &[u8]) -> Option<Vec<u8>> {
    // gzip
    if bytes.len() >= 2 && bytes[0] == 0x1F && bytes[1] == 0x8B {
        return read_limited(GzDecoder::new(Cursor::new(bytes)));
    }
    // zlib: CM=8 (deflate) e cabeçalho múltiplo de 31
    if bytes.len() >= 2
        && bytes[0] & 0x0F == 8
        && (((bytes[0] as u16) << 8) | bytes[1] as u16) % 31 == 0
    {
        if let Some(out) = read_limited(ZlibDecoder::new(Cursor::new(bytes))) {
            return Some(out);
        }
    }
    // zip
    if bytes.starts_with(b"PK\x03\x04") {
        return unzip_first_file(bytes);
    }
    // bzip2
    if bytes.starts_with(b"BZh") {
        return read_limited(bzip2::read::BzDecoder::new(Cursor::new(bytes)));
    }
    // xz
    if bytes.starts_with(&[0xFD, 0x37, 0x7A, 0x58, 0x5A, 0x00]) {
        return read_limited(xz2::read::XzDecoder::new(Cursor::new(bytes)));
    }
    None
}

fn read_limited<R: Read>(reader: R) -> Option<Vec<u8>> {
    let mut limited = reader.take(MAX_DECOMPRESSED_BYTES + 1);
    let mut out = Vec::new();
    limited.read_to_end(&mut out).ok()?;
    if out.is_empty() || out.len() as u64 > MAX_DECOMPRESSED_BYTES {
        return None;
    }
    Some(out)
}

fn unzip_first_file(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).ok()?;
    for i in 0..archive.len() {
        let file = archive.by_index(i).ok()?;
        if file.is_dir() {
            continue;
        }
        let mut limited = file.take(MAX_DECOMPRESSED_BYTES + 1);
        let mut out = Vec::new();
        limited.read_to_end(&mut out).ok()?;
        if out.is_empty() || out.len() as u64 > MAX_DECOMPRESSED_BYTES {
            return None;
        }
        return Some(out);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn wav_falso() -> Vec<u8> {
        let dados = vec![0x7Fu8; 64];
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&((4 + 8 + dados.len()) as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(dados.len() as u32).to_le_bytes());
        wav.extend_from_slice(&dados);
        wav
    }

    fn mp3_frame() -> Vec<u8> {
        // MPEG1 Layer III, 128 kbps, 44.1 kHz
        let mut bytes = vec![0xFF, 0xFB, 0x90, 0x00];
        bytes.extend_from_slice(&[0x11u8; 400]);
        bytes
    }

    #[test]
    fn detecta_wav_e_mp3_por_frame_sync() {
        let wav = wav_falso();
        let detectado = detect_foreign(&wav).unwrap();
        assert_eq!(detectado.extension, "wav");
        assert_eq!(detectado.data, wav);

        let mp3 = mp3_frame();
        let detectado = detect_foreign(&mp3).unwrap();
        assert_eq!(detectado.extension, "mp3");
        assert_eq!(detectado.data, mp3);
    }

    #[test]
    fn detecta_aac_adts_amr_midi_aiff_ogg_flac_wma() {
        let casos: Vec<(Vec<u8>, &str)> = vec![
            (vec![0xFF, 0xF1, 0x50, 0x80, 0x00, 0x1F, 0xFC], "aac"),
            (b"#!AMR\n\x00\x01\x02".to_vec(), "amr"),
            (b"MThd\x00\x00\x00\x06".to_vec(), "mid"),
            (b"FORM\x00\x00\x00\x20AIFF\x00\x00".to_vec(), "aiff"),
            (b"OggS\x00\x02\x00\x00\x00\x00\x00\x00\x00\x00".to_vec(), "ogg"),
            (b"fLaC\x00\x00\x00\x22".to_vec(), "flac"),
            ([ASF_GUID.as_slice(), &[0u8; 32]].concat(), "wma"),
            (b"\x00\x00\x00\x18ftypM4A \x00\x00\x00\x00".to_vec(), "m4a"),
        ];
        for (bytes, esperado) in casos {
            let detectado = detect_foreign(&bytes)
                .unwrap_or_else(|| panic!("não detectou {esperado}"));
            assert_eq!(detectado.extension, esperado, "bytes: {bytes:02x?}");
            assert_eq!(detectado.data, bytes);
        }
    }

    #[test]
    fn fallback_infer_detecta_png() {
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        png.extend_from_slice(&[0u8; 32]);
        let detectado = detect_foreign(&png).unwrap();
        assert_eq!(detectado.extension, "png");
        assert_eq!(detectado.data, png);
    }

    #[test]
    fn descompacta_gzip_e_zlib() {
        let wav = wav_falso();

        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(&wav).unwrap();
        let detectado = detect_foreign(&gz.finish().unwrap()).unwrap();
        assert_eq!(detectado.extension, "wav");
        assert_eq!(detectado.data, wav);

        let mut zl = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        zl.write_all(&mp3_frame()).unwrap();
        let detectado = detect_foreign(&zl.finish().unwrap()).unwrap();
        assert_eq!(detectado.extension, "mp3");
        assert_eq!(detectado.data, mp3_frame());
    }

    #[test]
    fn descompacta_bzip2_e_xz() {
        let wav = wav_falso();

        let mut bz = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::default());
        bz.write_all(&wav).unwrap();
        let detectado = detect_foreign(&bz.finish().unwrap()).unwrap();
        assert_eq!(detectado.extension, "wav");
        assert_eq!(detectado.data, wav);

        let mut xz = xz2::write::XzEncoder::new(Vec::new(), 6);
        xz.write_all(&wav).unwrap();
        let detectado = detect_foreign(&xz.finish().unwrap()).unwrap();
        assert_eq!(detectado.extension, "wav");
        assert_eq!(detectado.data, wav);
    }

    #[test]
    fn descompacta_zip_pegando_o_primeiro_arquivo() {
        let wav = wav_falso();
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut cursor);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            writer.start_file("pasta/", options).unwrap();
            writer.start_file("som.wav", options).unwrap();
            writer.write_all(&wav).unwrap();
            writer.finish().unwrap();
        }
        let zip_bytes = cursor.into_inner();
        let detectado = detect_foreign(&zip_bytes).unwrap();
        assert_eq!(detectado.extension, "wav");
        assert_eq!(detectado.data, wav);
    }

    #[test]
    fn limite_de_descompactacao_do_fallback_e_5_gb() {
        assert_eq!(MAX_DECOMPRESSED_BYTES, 5 * 1024 * 1024 * 1024);
    }

    #[test]
    fn retorna_none_para_conteudo_desconhecido_ou_lixo() {
        assert!(detect_foreign(b"").is_none());
        assert!(detect_foreign(b"texto qualquer sem assinatura conhecida").is_none());
        // gzip inválido / truncado
        assert!(detect_foreign(&[0x1F, 0x8B, 0x08, 0x00, 0x01]).is_none());
        // zip contendo conteúdo desconhecido
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut cursor);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            writer.start_file("leiame.txt", options).unwrap();
            writer.write_all(b"conteudo desconhecido sem assinatura").unwrap();
            writer.finish().unwrap();
        }
        assert!(detect_foreign(&cursor.into_inner()).is_none());
    }
}
