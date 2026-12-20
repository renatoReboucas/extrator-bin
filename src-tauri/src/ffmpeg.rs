use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};

/// Esconde a janela do console ao executar um processo no Windows.
#[cfg(windows)]
fn sem_janela(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn sem_janela(_cmd: &mut Command) {}

/// Verifica se o `ffmpeg` está disponível no PATH.
pub fn is_available() -> bool {
    let mut cmd = Command::new("ffmpeg");
    cmd.arg("-version").stdout(Stdio::null()).stderr(Stdio::null());
    sem_janela(&mut cmd);
    cmd.status().map(|status| status.success()).unwrap_or(false)
}

/// Decodifica `input` (ex.: WAV ATRAC3+) para WAV PCM 16 bits via ffmpeg.
/// O resultado é gravado em um arquivo temporário e renomeado para `output`.
pub fn decode_to_pcm_wav(input: &Path, output: &Path) -> Result<()> {
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let temp = temp_path(output);

    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "error", "-y", "-i"])
        .arg(input)
        .args(["-vn", "-c:a", "pcm_s16le", "-f", "wav"])
        .arg(&temp);
    cmd.stdout(Stdio::null()).stderr(Stdio::piped());
    sem_janela(&mut cmd);

    let saida = cmd.output().context("não foi possível executar o ffmpeg")?;
    if !saida.status.success() {
        let _ = std::fs::remove_file(&temp);
        let stderr = String::from_utf8_lossy(&saida.stderr);
        let mensagem = stderr.trim();
        bail!(
            "ffmpeg falhou ao decodificar {}: {}",
            input.display(),
            if mensagem.is_empty() { "erro desconhecido" } else { mensagem }
        );
    }

    std::fs::rename(&temp, output).with_context(|| {
        format!(
            "não foi possível mover o arquivo decodificado para {}",
            output.display()
        )
    })?;
    Ok(())
}

fn temp_path(output: &Path) -> PathBuf {
    let nome = output
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "audio.wav".to_string());
    output.with_file_name(format!(".decodificando-{}-{nome}", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodifica_para_pcm_quando_ffmpeg_existe() {
        if !is_available() {
            eprintln!("ffmpeg ausente no PATH; teste de decodificação pulado");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let entrada = dir.path().join("tom.wav");
        let saida = dir.path().join("tom-pcm.wav");

        // Gera um WAV PCM de 0,2 s com o próprio ffmpeg e "decodifica" de volta.
        let gerar = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "sine=frequency=440:duration=0.2"])
            .arg(&entrada)
            .status()
            .unwrap();
        assert!(gerar.success());

        decode_to_pcm_wav(&entrada, &saida).unwrap();
        let bytes = std::fs::read(&saida).unwrap();
        assert!(bytes.starts_with(b"RIFF"));
        assert_eq!(&bytes[8..12], b"WAVE");
        assert!(bytes.len() > 44);
        assert!(!temp_path(&saida).exists());
    }

    #[test]
    fn erro_do_ffmpeg_vira_mensagem_legivel() {
        if !is_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let entrada = dir.path().join("invalido.wav");
        std::fs::write(&entrada, b"isto nao e um audio").unwrap();
        let saida = dir.path().join("saida.wav");
        let erro = decode_to_pcm_wav(&entrada, &saida).unwrap_err().to_string();
        assert!(erro.contains("ffmpeg falhou"), "erro: {erro}");
        assert!(!saida.exists());
    }
}
