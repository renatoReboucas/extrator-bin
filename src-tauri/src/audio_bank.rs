use anyhow::{anyhow, bail, Result};

/// Banco de áudio: tabela de offsets `u32 LE` no início do arquivo, cada um
/// apontando para um WAV (`RIFF....WAVE`). Exemplo real: `VOICEALL.BIN`
/// (312 entradas, 259 WAVs ATRAC3plus únicos).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioBank {
    /// Offsets únicos, ordenados em ordem crescente.
    pub offsets: Vec<usize>,
}

/// Detecta um banco RIFF/WAVE pela tabela de offsets no começo do arquivo.
///
/// A tabela termina no primeiro `u32` que não aponta para um `RIFF....WAVE`
/// válido; são exigidas pelo menos duas entradas e todos os offsets devem vir
/// depois da própria tabela.
pub fn detect(bytes: &[u8]) -> Option<AudioBank> {
    let mut offsets = Vec::new();
    let mut pos = 0usize;

    while pos + 4 <= bytes.len() {
        let value = u32::from_le_bytes(bytes[pos..pos + 4].try_into().ok()?) as usize;
        let eh_wav = value
            .checked_add(12)
            .map(|fim| fim <= bytes.len())
            .unwrap_or(false)
            && &bytes[value..value + 4] == b"RIFF"
            && &bytes[value + 8..value + 12] == b"WAVE";
        if !eh_wav {
            break;
        }
        offsets.push(value);
        pos += 4;
    }

    if offsets.len() < 2 {
        return None;
    }
    let table_end = offsets.len() * 4;
    if offsets.iter().any(|&offset| offset < table_end) {
        return None;
    }

    offsets.sort_unstable();
    offsets.dedup();
    Some(AudioBank { offsets })
}

/// Recorta o WAV completo (cabeçalho + payload) no offset informado.
pub fn wav_slice<'a>(bytes: &'a [u8], offset: usize) -> Result<&'a [u8]> {
    let cabecalho = offset
        .checked_add(12)
        .map(|fim| fim <= bytes.len())
        .unwrap_or(false);
    if !cabecalho || &bytes[offset..offset + 4] != b"RIFF" || &bytes[offset + 8..offset + 12] != b"WAVE" {
        bail!("offset 0x{offset:x} não aponta para um WAV RIFF válido");
    }

    let riff_size = u32::from_le_bytes(
        bytes[offset + 4..offset + 8]
            .try_into()
            .expect("4 bytes"),
    ) as usize;

    let end = offset
        .checked_add(8)
        .and_then(|v| v.checked_add(riff_size))
        .ok_or_else(|| anyhow!("tamanho de WAV inválido no offset 0x{offset:x}"))?;
    if end > bytes.len() {
        bail!("WAV no offset 0x{offset:x} está truncado (fim 0x{end:x}, arquivo 0x{:x})", bytes.len());
    }
    Ok(&bytes[offset..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav_falso(marcador: u8) -> Vec<u8> {
        let dados = vec![marcador; 16];
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&((4 + 8 + dados.len()) as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(dados.len() as u32).to_le_bytes());
        wav.extend_from_slice(&dados);
        wav
    }

    /// Monta um banco sintético: tabela de offsets + padding + WAVs.
    fn banco_sintetico() -> Vec<u8> {
        let wav1 = wav_falso(0x11);
        let wav2 = wav_falso(0x22);
        let wav3 = wav_falso(0x33);

        let table_len = 5 * 4; // 5 entradas (com duplicatas)
        let off1 = table_len + 4; // 0x18
        let off2 = off1 + wav1.len() + 8;
        // alinha o terceiro em múltiplo de 0x10
        let off3 = (off2 + wav2.len() + 0x0f) & !0x0f;
        let total = off3 + wav3.len();

        let mut buf = vec![0u8; total];
        let entradas = [off2, off1, off3, off2, off2];
        for (i, entrada) in entradas.iter().enumerate() {
            buf[i * 4..i * 4 + 4].copy_from_slice(&(*entrada as u32).to_le_bytes());
        }
        buf[off1..off1 + wav1.len()].copy_from_slice(&wav1);
        buf[off2..off2 + wav2.len()].copy_from_slice(&wav2);
        buf[off3..off3 + wav3.len()].copy_from_slice(&wav3);
        buf
    }

    #[test]
    fn detecta_banco_e_deduplica_offsets() {
        let banco = banco_sintetico();
        let detectado = detect(&banco).expect("banco deveria ser detectado");
        assert_eq!(detectado.offsets.len(), 3);
        let mut ordenados = detectado.offsets.clone();
        ordenados.sort_unstable();
        assert_eq!(detectado.offsets, ordenados);
        assert!(detectado.offsets.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn extrai_os_wavs_nos_offsets() {
        let banco = banco_sintetico();
        let detectado = detect(&banco).unwrap();
        let wavs: Vec<&[u8]> = detectado
            .offsets
            .iter()
            .map(|&offset| wav_slice(&banco, offset).unwrap())
            .collect();
        assert_eq!(wavs.len(), 3);
        // ordenados por offset: wav1 (0x11), wav2 (0x22), wav3 (0x33)
        for (wav, marcador) in wavs.iter().zip([0x11u8, 0x22, 0x33]) {
            assert!(wav.starts_with(b"RIFF"));
            assert_eq!(wav[wav.len() - 1], marcador);
        }
    }

    #[test]
    fn nao_detecta_arquivo_qualquer_ou_wav_unico() {
        assert!(detect(&wav_falso(0x11)).is_none());
        assert!(detect(b"EXTRBIN1 dados aleatorios").is_none());
        assert!(detect(b"").is_none());
        assert!(detect(&[0u8; 64]).is_none());
    }

    #[test]
    fn rejeita_wav_truncado() {
        let mut banco = banco_sintetico();
        let detectado = detect(&banco).unwrap();
        let ultimo = *detectado.offsets.last().unwrap();
        banco.truncate(ultimo + 12);
        let erro = wav_slice(&banco, ultimo).unwrap_err().to_string();
        assert!(erro.contains("truncado"), "erro: {erro}");
    }

    #[test]
    fn rejeita_offset_que_nao_e_wav() {
        let banco = banco_sintetico();
        let erro = wav_slice(&banco, 4).unwrap_err().to_string();
        assert!(erro.contains("não aponta"), "erro: {erro}");
    }

    #[test]
    fn banco_real_quando_disponivel() {
        let Ok(caminho) = std::env::var("EXTRABIN_SAMPLE") else {
            return;
        };
        let bytes = std::fs::read(&caminho).expect("ler amostra real");
        let banco = detect(&bytes).expect("amostra real deveria ser detectada como banco");
        assert_eq!(banco.offsets.len(), 259);
        let mut total = 0usize;
        for &offset in &banco.offsets {
            let wav = wav_slice(&bytes, offset).unwrap();
            assert!(wav.starts_with(b"RIFF") && &wav[8..12] == b"WAVE");
            total += wav.len();
        }
        println!("amostra real: {} WAVs, {} bytes", banco.offsets.len(), total);
    }
}
