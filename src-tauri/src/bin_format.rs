use std::io::{Read, Write};

use anyhow::{anyhow, bail, Context, Result};
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use sha2::{Digest, Sha256};

use crate::batch::MAX_UNPACK_BYTES;

/// Assinatura do envelope individual: 8 bytes "EXTRBIN1".
pub const MAGIC: &[u8; 8] = b"EXTRBIN1";
/// Assinatura do envelope de lote (vários arquivos em um único `.bin`).
pub const BUNDLE_MAGIC: &[u8; 8] = b"EXTRBIN2";

const FLAG_COMPRESSED: u8 = 1;
/// magic (8) + flags (1) + name_len (2)
const FIXED_HEADER_LEN: usize = 8 + 1 + 2;
/// original_size (8) + sha256 (32)
const TRAILER_LEN: usize = 8 + 32;
/// magic (8) + flags (1) + file_count (4)
const BUNDLE_HEADER_LEN: usize = 8 + 1 + 4;

/// Conteúdo de um arquivo restaurado de um envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unpacked {
    pub name: String,
    pub data: Vec<u8>,
}

/// Layout do envelope individual (`EXTRBIN1`):
/// ```text
/// [0..8]    magic "EXTRBIN1"
/// [8]       flags (bit 0 = payload comprimido com deflate)
/// [9..11]   name_len (u16 LE)
/// [11..]    original_name (UTF-8, apenas o nome do arquivo)
/// [...]     original_size (u64 LE)
/// [...]     sha256 do conteúdo original (32 bytes)
/// [...]     payload (cru ou deflate)
/// ```
///
/// Layout do envelope de lote (`EXTRBIN2`, usado pelo modo "Converter para .bin"):
/// ```text
/// [0..8]    magic "EXTRBIN2"
/// [8]       flags (bit 0 = payload comprimido com deflate)
/// [9..13]   file_count (u32 LE, >= 1)
/// [13..]    payload (cru ou deflate), com file_count registros:
///             name_len (u16 LE) | name (UTF-8) | size (u64 LE)
///             | sha256 (32 bytes) | data (size bytes)
/// ```
pub fn is_envelope(bytes: &[u8]) -> bool {
    has_magic(bytes, MAGIC) || has_magic(bytes, BUNDLE_MAGIC)
}

fn has_magic(bytes: &[u8], magic: &[u8; 8]) -> bool {
    bytes.len() >= magic.len() && &bytes[..magic.len()] == magic
}

/// Quantidade de arquivos contida no envelope (1 para `EXTRBIN1`, N para `EXTRBIN2`).
pub fn file_count(bytes: &[u8]) -> Option<usize> {
    if has_magic(bytes, MAGIC) {
        return Some(1);
    }
    if bytes.len() >= BUNDLE_HEADER_LEN && has_magic(bytes, BUNDLE_MAGIC) {
        let count = u32::from_le_bytes(bytes[9..13].try_into().ok()?) as usize;
        return (count > 0).then_some(count);
    }
    None
}

/// Empacota `data` em um envelope individual reversível com o nome original.
#[allow(dead_code)]
pub fn pack(name: &str, data: &[u8]) -> Result<Vec<u8>> {
    let name = sanitize_name(name)?;
    let name_bytes = name.as_bytes();
    if name_bytes.len() > u16::MAX as usize {
        bail!("nome do arquivo é longo demais para o cabeçalho");
    }

    let compressed = deflate(data)?;
    let (flags, payload) = if compressed.len() < data.len() {
        (FLAG_COMPRESSED, compressed)
    } else {
        (0u8, data.to_vec())
    };

    let mut out = Vec::with_capacity(FIXED_HEADER_LEN + name_bytes.len() + TRAILER_LEN + payload.len());
    out.extend_from_slice(MAGIC);
    out.push(flags);
    out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
    out.extend_from_slice(name_bytes);
    out.extend_from_slice(&(data.len() as u64).to_le_bytes());
    out.extend_from_slice(&Sha256::digest(data));
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Empacota vários arquivos `(nome, conteúdo)` em um único envelope `EXTRBIN2`.
/// O payload inteiro é comprimido com deflate apenas se isso o deixar menor.
pub fn pack_bundle(files: &[(String, Vec<u8>)]) -> Result<Vec<u8>> {
    if files.is_empty() {
        bail!("nenhum arquivo para empacotar");
    }
    let count = u32::try_from(files.len()).context("quantidade de arquivos grande demais para o lote")?;

    let mut raw = Vec::new();
    raw.extend_from_slice(&count.to_le_bytes());
    for (name, data) in files {
        let name = sanitize_name(name)?;
        let name_bytes = name.as_bytes();
        if name_bytes.len() > u16::MAX as usize {
            bail!("nome do arquivo é longo demais para o cabeçalho: {name}");
        }
        raw.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        raw.extend_from_slice(name_bytes);
        raw.extend_from_slice(&(data.len() as u64).to_le_bytes());
        raw.extend_from_slice(&Sha256::digest(data));
        raw.extend_from_slice(data);
    }

    let compressed = deflate(&raw)?;
    let (flags, payload) = if compressed.len() < raw.len() {
        (FLAG_COMPRESSED, compressed)
    } else {
        (0u8, raw)
    };

    let mut out = Vec::with_capacity(BUNDLE_HEADER_LEN + payload.len());
    out.extend_from_slice(BUNDLE_MAGIC);
    out.push(flags);
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Lê o nome original de um envelope individual sem descompactar o conteúdo.
#[allow(dead_code)]
pub fn peek_name(bytes: &[u8]) -> Option<String> {
    if !has_magic(bytes, MAGIC) || bytes.len() < FIXED_HEADER_LEN {
        return None;
    }
    let name_len = u16::from_le_bytes([bytes[9], bytes[10]]) as usize;
    let end = FIXED_HEADER_LEN + name_len;
    if end > bytes.len() {
        return None;
    }
    let raw = std::str::from_utf8(&bytes[FIXED_HEADER_LEN..end]).ok()?;
    sanitize_name(raw).ok()
}

/// Desempacota qualquer envelope (`EXTRBIN1` ou `EXTRBIN2`) e devolve todos os
/// arquivos contidos, validando tamanho e SHA-256 de cada um.
pub fn unpack_files(bytes: &[u8]) -> Result<Vec<Unpacked>> {
    if has_magic(bytes, BUNDLE_MAGIC) {
        unpack_bundle(bytes)
    } else {
        Ok(vec![unpack(bytes)?])
    }
}

/// Desempacota um envelope individual `EXTRBIN1`.
pub fn unpack(bytes: &[u8]) -> Result<Unpacked> {
    if bytes.len() < FIXED_HEADER_LEN + TRAILER_LEN {
        bail!("arquivo muito curto para conter um envelope EXTRBIN1");
    }
    if !has_magic(bytes, MAGIC) {
        bail!("cabeçalho do envelope inválido (magic diferente de EXTRBIN1)");
    }

    let flags = bytes[8];
    if flags & !FLAG_COMPRESSED != 0 {
        bail!("envelope com flags desconhecidas: 0x{flags:02x}");
    }

    let name_len = u16::from_le_bytes([bytes[9], bytes[10]]) as usize;
    let name_start = FIXED_HEADER_LEN;
    let trailer_start = name_start + name_len;
    if trailer_start + TRAILER_LEN > bytes.len() {
        bail!("cabeçalho do envelope truncado");
    }

    let raw_name = std::str::from_utf8(&bytes[name_start..trailer_start])
        .context("nome original no cabeçalho não é UTF-8 válido")?;
    let name = sanitize_name(raw_name)?;

    let original_size = u64::from_le_bytes(
        bytes[trailer_start..trailer_start + 8]
            .try_into()
            .expect("8 bytes"),
    );
    let expected_hash = &bytes[trailer_start + 8..trailer_start + TRAILER_LEN];
    let payload = &bytes[trailer_start + TRAILER_LEN..];
    if original_size > MAX_UNPACK_BYTES {
        bail!("conteúdo do envelope excede o limite de 5 GB para extração");
    }

    let data = if flags & FLAG_COMPRESSED != 0 {
        let decoder = DeflateDecoder::new(payload);
        let mut limited = decoder.take(original_size.saturating_add(1));
        let mut out = Vec::with_capacity(original_size.min(64 * 1024 * 1024) as usize);
        limited
            .read_to_end(&mut out)
            .context("falha ao descomprimir o conteúdo do envelope")?;
        if out.len() as u64 > MAX_UNPACK_BYTES {
            bail!("conteúdo do envelope excede o limite de 5 GB para extração");
        }
        out
    } else {
        if payload.len() as u64 > MAX_UNPACK_BYTES {
            bail!("conteúdo do envelope excede o limite de 5 GB para extração");
        }
        payload.to_vec()
    };

    if data.len() as u64 != original_size {
        bail!(
            "tamanho do conteúdo não confere: esperado {original_size}, obtido {}",
            data.len()
        );
    }

    let actual_hash = Sha256::digest(&data);
    if actual_hash.as_slice() != expected_hash {
        bail!("SHA-256 não confere: arquivo corrompido ou adulterado");
    }

    Ok(Unpacked { name, data })
}

fn unpack_bundle(bytes: &[u8]) -> Result<Vec<Unpacked>> {
    if bytes.len() < BUNDLE_HEADER_LEN {
        bail!("arquivo muito curto para conter um envelope EXTRBIN2");
    }
    let flags = bytes[8];
    if flags & !FLAG_COMPRESSED != 0 {
        bail!("envelope com flags desconhecidas: 0x{flags:02x}");
    }
    let count = u32::from_le_bytes(bytes[9..13].try_into().expect("4 bytes")) as usize;
    if count == 0 {
        bail!("envelope de lote sem arquivos");
    }

    let payload = &bytes[BUNDLE_HEADER_LEN..];
    let raw = if flags & FLAG_COMPRESSED != 0 {
        let mut limited = DeflateDecoder::new(payload).take(MAX_UNPACK_BYTES + 1);
        let mut out = Vec::new();
        limited
            .read_to_end(&mut out)
            .context("falha ao descomprimir o conteúdo do envelope")?;
        if out.len() as u64 > MAX_UNPACK_BYTES {
            bail!("conteúdo do envelope excede o limite de 5 GB para extração");
        }
        out
    } else {
        if payload.len() as u64 > MAX_UNPACK_BYTES {
            bail!("conteúdo do envelope excede o limite de 5 GB para extração");
        }
        payload.to_vec()
    };

    parse_bundle(&raw, count)
}

fn parse_bundle(raw: &[u8], count: usize) -> Result<Vec<Unpacked>> {
    let mut pos = 0usize;
    let declared = read_u32(raw, &mut pos)? as usize;
    if declared != count {
        bail!("cabeçalho do lote inconsistente: {count} arquivos declarados, {declared} no conteúdo");
    }

    let mut files = Vec::with_capacity(count.min(1024));
    for _ in 0..count {
        let name_len = read_u16(raw, &mut pos)? as usize;
        let name_bytes = take(raw, &mut pos, name_len)?;
        let raw_name = std::str::from_utf8(name_bytes)
            .context("nome de arquivo no lote não é UTF-8 válido")?;
        let name = sanitize_name(raw_name)?;

        let size_raw = read_u64(raw, &mut pos)?;
        let size = usize::try_from(size_raw).map_err(|_| anyhow!("tamanho de arquivo inválido no lote"))?;
        let expected_hash = take(raw, &mut pos, 32)?;
        let data = take(raw, &mut pos, size)?;

        if Sha256::digest(data).as_slice() != expected_hash {
            bail!("SHA-256 não confere para \"{name}\": arquivo corrompido ou adulterado");
        }
        files.push(Unpacked {
            name,
            data: data.to_vec(),
        });
    }

    if pos != raw.len() {
        bail!("dados extras ao final do lote ({} bytes)", raw.len() - pos);
    }
    Ok(files)
}

fn take<'a>(raw: &'a [u8], pos: &mut usize, len: usize) -> Result<&'a [u8]> {
    let end = pos.checked_add(len).ok_or_else(|| anyhow!("envelope truncado"))?;
    if end > raw.len() {
        bail!("envelope truncado");
    }
    let slice = &raw[*pos..end];
    *pos = end;
    Ok(slice)
}

fn read_u16(raw: &[u8], pos: &mut usize) -> Result<u16> {
    let bytes: [u8; 2] = take(raw, pos, 2)?.try_into().expect("2 bytes");
    Ok(u16::from_le_bytes(bytes))
}

fn read_u32(raw: &[u8], pos: &mut usize) -> Result<u32> {
    let bytes: [u8; 4] = take(raw, pos, 4)?.try_into().expect("4 bytes");
    Ok(u32::from_le_bytes(bytes))
}

fn read_u64(raw: &[u8], pos: &mut usize) -> Result<u64> {
    let bytes: [u8; 8] = take(raw, pos, 8)?.try_into().expect("8 bytes");
    Ok(u64::from_le_bytes(bytes))
}

fn deflate(data: &[u8]) -> Result<Vec<u8>> {
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(data)
        .context("falha ao comprimir o conteúdo")?;
    encoder
        .finish()
        .context("falha ao finalizar a compressão")
}

/// Aceita apenas o nome do arquivo: remove diretórios e caracteres inválidos no Windows.
pub fn sanitize_name(raw: &str) -> Result<String> {
    let normalized = raw.replace('\\', "/");
    let last = normalized.rsplit('/').next().unwrap_or("");
    let mut name: String = last
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    while name.ends_with('.') || name.ends_with(' ') {
        name.pop();
    }
    let name = name.trim_start_matches(' ').to_string();
    if name.is_empty() || name == "." || name == ".." {
        return Err(anyhow!("nome de arquivo inválido"));
    }
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arquivos_exemplo() -> Vec<(String, Vec<u8>)> {
        vec![
            ("foto.jpg".to_string(), (0..=255u8).cycle().take(5000).collect()),
            ("nota.txt".to_string(), "linha repetida\n".repeat(500).into_bytes()),
            ("vazio.dat".to_string(), Vec::new()),
        ]
    }

    #[test]
    fn round_trip_texto_e_nome_com_acento() {
        let packed = pack("relatório final.txt", "olá, mundo! ação".as_bytes()).unwrap();
        assert!(is_envelope(&packed));
        let unpacked = unpack(&packed).unwrap();
        assert_eq!(unpacked.name, "relatório final.txt");
        assert_eq!(unpacked.data, "olá, mundo! ação".as_bytes());
    }

    #[test]
    fn round_trip_binario_incomprimivel_fica_cru() {
        let mut data = Vec::with_capacity(4096);
        let mut estado: u32 = 0x1234_5678;
        for _ in 0..4096 {
            estado = estado.wrapping_mul(1664525).wrapping_add(1013904223);
            data.push((estado >> 24) as u8);
        }
        let packed = pack("dados.dat", &data).unwrap();
        assert_eq!(packed[8], 0, "payload aleatório não deveria ser comprimido");
        let unpacked = unpack(&packed).unwrap();
        assert_eq!(unpacked.data, data);
    }

    #[test]
    fn round_trip_conteudo_compressivel_usa_deflate() {
        let data = vec![b'A'; 10_000];
        let packed = pack("grande.txt", &data).unwrap();
        assert_eq!(packed[8], FLAG_COMPRESSED);
        assert!(packed.len() < data.len());
        assert_eq!(unpack(&packed).unwrap().data, data);
    }

    #[test]
    fn round_trip_arquivo_vazio() {
        let packed = pack("vazio.bin", b"").unwrap();
        let unpacked = unpack(&packed).unwrap();
        assert_eq!(unpacked.name, "vazio.bin");
        assert!(unpacked.data.is_empty());
    }

    #[test]
    fn sanitiza_caminhos_e_caracteres_invalidos() {
        assert_eq!(sanitize_name("../../evil.txt").unwrap(), "evil.txt");
        assert_eq!(
            sanitize_name("C:\\Users\\rebou\\foto.jpg").unwrap(),
            "foto.jpg"
        );
        assert_eq!(sanitize_name("a<b>c:d?.txt").unwrap(), "a_b_c_d_.txt");
        assert_eq!(sanitize_name("  nome...  ").unwrap(), "nome");
        assert!(sanitize_name("..").is_err());
        assert!(sanitize_name("").is_err());
        assert!(sanitize_name("pasta/").is_err());
    }

    #[test]
    fn pack_remove_diretorios_do_nome() {
        let packed = pack("C:\\tmp\\../../malicioso.txt", b"abc").unwrap();
        assert_eq!(peek_name(&packed).unwrap(), "malicioso.txt");
    }

    #[test]
    fn rejeita_magic_invalido() {
        let mut packed = pack("a.txt", b"abc").unwrap();
        packed[0] = b'X';
        let erro = unpack(&packed).unwrap_err().to_string();
        assert!(erro.contains("magic"), "erro: {erro}");
        assert!(!is_envelope(&packed));
    }

    #[test]
    fn rejeita_cabecalho_truncado() {
        let packed = pack("a.txt", b"abc").unwrap();
        let erro = unpack(&packed[..12]).unwrap_err().to_string();
        assert!(erro.contains("curto") || erro.contains("truncado"), "erro: {erro}");
    }

    #[test]
    fn rejeita_nome_truncado() {
        let packed = pack("nome-grande.txt", b"abc").unwrap();
        // magic + flags + name_len diz 15 bytes, mas cortamos no meio do nome
        let erro = unpack(&packed[..FIXED_HEADER_LEN + 4]).unwrap_err().to_string();
        assert!(erro.contains("curto") || erro.contains("truncado"), "erro: {erro}");
    }

    #[test]
    fn rejeita_payload_adulterado_sha256() {
        let mut packed = pack("a.txt", b"conteudo original").unwrap();
        let last = packed.len() - 1;
        packed[last] ^= 0xFF;
        let erro = unpack(&packed).unwrap_err().to_string();
        assert!(erro.contains("SHA-256"), "erro: {erro}");
    }

    #[test]
    fn rejeita_payload_comprimido_adulterado() {
        let mut packed = pack("zeros.txt", &vec![b'Z'; 5000]).unwrap();
        assert_eq!(packed[8], FLAG_COMPRESSED);
        let pos = packed.len() / 2;
        packed[pos] ^= 0x55;
        assert!(unpack(&packed).is_err());
    }

    #[test]
    fn rejeita_flags_desconhecidas() {
        let mut packed = pack("a.txt", b"abc").unwrap();
        packed[8] = 0x80;
        let erro = unpack(&packed).unwrap_err().to_string();
        assert!(erro.contains("flags"), "erro: {erro}");
    }

    #[test]
    fn rejeita_tamanho_adulterado() {
        let mut packed = pack("a.txt", b"conteudo").unwrap();
        let name_len = u16::from_le_bytes([packed[9], packed[10]]) as usize;
        let trailer = FIXED_HEADER_LEN + name_len;
        packed[trailer] ^= 0x01; // muda original_size
        let erro = unpack(&packed).unwrap_err().to_string();
        assert!(erro.contains("tamanho") || erro.contains("conteúdo"), "erro: {erro}");
    }

    // --- Envelope de lote (EXTRBIN2) ---

    #[test]
    fn round_trip_lote_preserva_todos_os_arquivos() {
        let arquivos = arquivos_exemplo();
        let packed = pack_bundle(&arquivos).unwrap();
        assert!(is_envelope(&packed));
        assert_eq!(file_count(&packed), Some(3));
        let unpacked = unpack_files(&packed).unwrap();
        assert_eq!(unpacked.len(), arquivos.len());
        for (restaurado, (nome, dados)) in unpacked.iter().zip(&arquivos) {
            assert_eq!(&restaurado.name, nome);
            assert_eq!(&restaurado.data, dados);
        }
    }

    #[test]
    fn lote_compressivel_usa_deflate_e_fica_menor() {
        let arquivos = vec![
            ("a.txt".to_string(), vec![b'A'; 20_000]),
            ("b.txt".to_string(), vec![b'B'; 20_000]),
        ];
        let packed = pack_bundle(&arquivos).unwrap();
        assert_eq!(packed[8], FLAG_COMPRESSED);
        assert!(packed.len() < 10_000, "lote deveria comprimir bem");
        assert_eq!(unpack_files(&packed).unwrap().len(), 2);
    }

    #[test]
    fn lote_incomprimivel_fica_cru() {
        // Bytes pseudoaleatórios: deflate não reduz e o payload fica sem compressão.
        let mut dados = Vec::with_capacity(8192);
        let mut estado: u32 = 0x9E37_79B9;
        for _ in 0..8192 {
            estado = estado.wrapping_mul(1664525).wrapping_add(1013904223);
            dados.push((estado >> 24) as u8);
        }
        let packed = pack_bundle(&[("ruido.bin".to_string(), dados.clone())]).unwrap();
        assert_eq!(packed[8], 0);
        assert_eq!(unpack_files(&packed).unwrap()[0].data, dados);
    }

    #[test]
    fn lote_rejeita_lista_vazia() {
        assert!(pack_bundle(&[]).is_err());
    }

    #[test]
    fn lote_sanitiza_nomes_maliciosos() {
        let arquivos = vec![
            ("../../evil.txt".to_string(), b"a".to_vec()),
            ("C:\\Users\\rebou\\foto.jpg".to_string(), b"b".to_vec()),
            ("a<b>c:d?.txt".to_string(), b"c".to_vec()),
        ];
        let packed = pack_bundle(&arquivos).unwrap();
        let nomes: Vec<String> = unpack_files(&packed)
            .unwrap()
            .into_iter()
            .map(|f| f.name)
            .collect();
        assert_eq!(nomes, vec!["evil.txt", "foto.jpg", "a_b_c_d_.txt"]);
    }

    #[test]
    fn lote_rejeita_conteudo_adulterado() {
        let arquivos = arquivos_exemplo();
        let mut packed = pack_bundle(&arquivos).unwrap();
        let last = packed.len() - 1;
        packed[last] ^= 0xFF;
        let erro = unpack_files(&packed).unwrap_err().to_string();
        assert!(
            erro.contains("SHA-256") || erro.contains("descomprimir") || erro.contains("truncado"),
            "erro: {erro}"
        );
    }

    #[test]
    fn lote_rejeita_hash_adulterado_de_um_arquivo() {
        // Lote cru (sem compressão) com um arquivo: adultera 1 byte do hash.
        let mut dados = Vec::with_capacity(4096);
        let mut estado: u32 = 0x1234_5678;
        for _ in 0..4096 {
            estado = estado.wrapping_mul(1664525).wrapping_add(1013904223);
            dados.push((estado >> 24) as u8);
        }
        let mut packed = pack_bundle(&[("dados.bin".to_string(), dados)]).unwrap();
        assert_eq!(packed[8], 0);
        // payload: count(4) + name_len(2) + "dados.bin"(9) + size(8) + sha256(32) + data
        let hash_pos = BUNDLE_HEADER_LEN + 4 + 2 + 9 + 8;
        packed[hash_pos] ^= 0xFF;
        let erro = unpack_files(&packed).unwrap_err().to_string();
        assert!(erro.contains("SHA-256"), "erro: {erro}");
    }

    #[test]
    fn lote_rejeita_contagem_adulterada_e_flags_desconhecidas() {
        let arquivos = arquivos_exemplo();
        let mut packed = pack_bundle(&arquivos).unwrap();
        packed[8] = 0x80;
        let erro = unpack_files(&packed).unwrap_err().to_string();
        assert!(erro.contains("flags"), "erro: {erro}");

        let mut packed = pack_bundle(&arquivos).unwrap();
        packed[12] = 9; // file_count = 9, mas o payload tem 3
        assert!(unpack_files(&packed).is_err());
    }

    #[test]
    fn lote_rejeita_arquivo_truncado() {
        let packed = pack_bundle(&arquivos_exemplo()).unwrap();
        let erro = unpack_files(&packed[..BUNDLE_HEADER_LEN + 2]).unwrap_err().to_string();
        assert!(erro.contains("truncado") || erro.contains("descomprimir"), "erro: {erro}");
        let curto = unpack_files(&packed[..10]).unwrap_err().to_string();
        assert!(curto.contains("curto"), "erro: {curto}");
    }

    #[test]
    fn rejeita_envelope_individual_acima_do_limite_de_5_gb() {
        let mut packed = Vec::new();
        packed.extend_from_slice(MAGIC);
        packed.push(0);
        packed.extend_from_slice(&1u16.to_le_bytes());
        packed.push(b'a');
        packed.extend_from_slice(&(MAX_UNPACK_BYTES + 1).to_le_bytes());
        packed.extend_from_slice(&[0u8; 32]);
        let erro = unpack(&packed).unwrap_err().to_string();
        assert!(erro.contains("limite") && erro.contains("5 GB"), "erro: {erro}");
        assert_eq!(MAX_UNPACK_BYTES, 5 * 1024 * 1024 * 1024);
    }

    #[test]
    fn unpack_files_le_envelope_individual() {
        let packed = pack("unico.txt", b"conteudo").unwrap();
        assert_eq!(file_count(&packed), Some(1));
        let arquivos = unpack_files(&packed).unwrap();
        assert_eq!(arquivos.len(), 1);
        assert_eq!(arquivos[0].name, "unico.txt");
        assert_eq!(arquivos[0].data, b"conteudo");
    }
}
