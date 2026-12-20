use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::{audio_bank, bin_format, fallback, ffmpeg};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Extract,
    Pack,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchRequest {
    pub source_dir: String,
    pub dest_dir: String,
    pub mode: Mode,
    #[serde(default)]
    pub decode_pcm: bool,
    /// Nome de um `.bin` específico da pasta de origem (só no modo extração).
    /// `None` ou vazio processa todos os `.bin` da pasta em lote.
    #[serde(default)]
    pub selected_file: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BatchProgress {
    pub processed: usize,
    pub total: usize,
    pub current_file: String,
    pub successes: usize,
    pub failed: usize,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct FileError {
    pub file: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchResult {
    pub total: usize,
    pub successes: usize,
    pub failed: usize,
    pub errors: Vec<FileError>,
    pub notes: Vec<String>,
    /// Nome do `.bin` gerado no modo de conversão, quando houver.
    pub output: Option<String>,
    /// Quantidade de arquivos incluídos no `.bin` gerado.
    pub bundled: usize,
}

#[derive(Debug, Clone)]
enum JobKind {
    /// Todos os arquivos da origem → um único envelope `.bin`.
    PackBundle(Vec<PathBuf>),
    /// Envelope `.bin` → arquivo(s) original(is); o valor é a quantidade de saídas.
    Envelope(usize),
    /// `.bin` de terceiros reconhecido por assinatura/invólucro.
    Foreign,
    /// Banco RIFF/WAVE com a lista de offsets únicos dos WAVs.
    Bank(Vec<usize>),
}

#[derive(Debug, Clone)]
struct Job {
    path: PathBuf,
    name: String,
    kind: JobKind,
}

impl Job {
    fn outputs(&self) -> usize {
        match &self.kind {
            JobKind::Bank(offsets) => offsets.len(),
            JobKind::Envelope(quantidade) => *quantidade,
            _ => 1,
        }
    }
}

/// Executa o lote: planeja os trabalhos, processa um a um e reporta progresso.
pub fn run(
    request: &BatchRequest,
    mut on_progress: impl FnMut(BatchProgress),
) -> Result<BatchResult> {
    let source_raw = request.source_dir.trim();
    let dest_raw = request.dest_dir.trim();
    if source_raw.is_empty() || dest_raw.is_empty() {
        bail!("selecione as pastas de origem e destino");
    }

    let source = PathBuf::from(source_raw);
    let dest = PathBuf::from(dest_raw);
    if !source.is_dir() {
        bail!("pasta de origem não encontrada: {}", source.display());
    }
    if same_dir(&source, &dest) {
        bail!("a pasta de destino precisa ser diferente da pasta de origem");
    }
    fs::create_dir_all(&dest).with_context(|| {
        format!(
            "não foi possível criar a pasta de destino: {}",
            dest.display()
        )
    })?;
    if same_dir(&source, &dest) {
        bail!("a pasta de destino precisa ser diferente da pasta de origem");
    }

    let mut files = list_files(&source)?;
    if request.mode == Mode::Extract {
        if let Some(selecionado) = request
            .selected_file
            .as_deref()
            .map(str::trim)
            .filter(|nome| !nome.is_empty())
        {
            files = vec![selecionar_arquivo(&files, selecionado)?];
        }
    }
    let jobs = plan_jobs(files, request.mode, &source);
    let total: usize = jobs.iter().map(Job::outputs).sum();

    let mut result = BatchResult {
        total,
        successes: 0,
        failed: 0,
        errors: Vec::new(),
        notes: Vec::new(),
        output: None,
        bundled: 0,
    };
    let mut progress = BatchProgress {
        processed: 0,
        total,
        current_file: String::new(),
        successes: 0,
        failed: 0,
    };
    on_progress(progress.clone());

    // Decodificação PCM só faz sentido para bancos de áudio no modo de extração.
    let quer_decodificar = request.mode == Mode::Extract && request.decode_pcm;
    let tem_banco = jobs.iter().any(|job| matches!(job.kind, JobKind::Bank(_)));
    let ffmpeg_pronto = if quer_decodificar && tem_banco {
        if ffmpeg::is_available() {
            true
        } else {
            result.notes.push(
                "ffmpeg não foi encontrado no PATH; os WAVs ATRAC3+ foram extraídos sem decodificar."
                    .to_string(),
            );
            false
        }
    } else {
        false
    };

    for (job_index, job) in jobs.iter().enumerate() {
        match &job.kind {
            JobKind::PackBundle(files) => {
                progress.current_file = job.name.clone();
                on_progress(progress.clone());
                match pack_bundle(files, &dest, &job.name) {
                    Ok((saida, quantidade)) => {
                        result.output = Some(saida);
                        result.bundled = quantidade;
                        registrar(&mut result, &mut progress, &job.name, Ok(()), &mut on_progress);
                    }
                    Err(erro) => {
                        registrar(&mut result, &mut progress, &job.name, Err(erro), &mut on_progress);
                    }
                }
            }
            JobKind::Envelope(quantidade) => {
                progress.current_file = job.name.clone();
                on_progress(progress.clone());
                let conteudo = (|| -> Result<Vec<bin_format::Unpacked>> {
                    let bytes = ler_arquivo(&job.path)?;
                    bin_format::unpack_files(&bytes)
                })();
                match conteudo {
                    Ok(arquivos) => {
                        for arquivo in arquivos {
                            let escrita = (|| -> Result<()> {
                                let destino = unique_path(&dest, &arquivo.name);
                                escrever_arquivo(&destino, &arquivo.data)
                            })();
                            registrar(
                                &mut result,
                                &mut progress,
                                &arquivo.name,
                                escrita,
                                &mut on_progress,
                            );
                        }
                    }
                    Err(erro) => {
                        // O envelope não pôde ser aberto: conta como uma única falha.
                        let extra = quantidade.saturating_sub(1);
                        if extra > 0 {
                            result.total -= extra;
                            progress.total -= extra;
                        }
                        registrar(
                            &mut result,
                            &mut progress,
                            &job.name,
                            Err(erro),
                            &mut on_progress,
                        );
                    }
                }
            }
            JobKind::Foreign => {
                progress.current_file = job.name.clone();
                on_progress(progress.clone());
                let res = (|| -> Result<()> {
                    let bytes = ler_arquivo(&job.path)?;
                    let detectado = fallback::detect_foreign(&bytes).ok_or_else(|| {
                        anyhow!(
                            "formato não reconhecido (início em hex: {})",
                            hex_prefix(&bytes, 16)
                        )
                    })?;
                    let base = Path::new(&job.name)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("arquivo");
                    let saida = format!("{base}.{}", detectado.extension);
                    let destino = unique_path(&dest, &saida);
                    escrever_arquivo(&destino, &detectado.data)
                })();
                registrar(&mut result, &mut progress, &job.name, res, &mut on_progress);
            }
            JobKind::Bank(offsets) => {
                let base = Path::new(&job.name)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("audio")
                    .to_string();

                let bytes = match ler_arquivo(&job.path) {
                    Ok(bytes) => bytes,
                    Err(erro) => {
                        let mensagem = format!("{erro:#}");
                        for _ in offsets {
                            progress.processed += 1;
                            progress.failed += 1;
                            result.failed += 1;
                        }
                        result.errors.push(FileError {
                            file: job.name.clone(),
                            message: mensagem,
                        });
                        on_progress(progress.clone());
                        continue;
                    }
                };

                for (indice, &offset) in offsets.iter().enumerate() {
                    let saida = format!("{base}_{:03}.wav", indice + 1);
                    progress.current_file = saida.clone();
                    on_progress(progress.clone());

                    let res = (|| -> Result<()> {
                        let wav = audio_bank::wav_slice(&bytes, offset)?;
                        let destino = unique_path(&dest, &saida);
                        if ffmpeg_pronto {
                            let temporario = std::env::temp_dir().join(format!(
                                "extrator-bin-{}-{}-{}.wav",
                                std::process::id(),
                                job_index,
                                indice
                            ));
                            fs::write(&temporario, wav).with_context(|| {
                                format!(
                                    "não foi possível gravar o temporário {}",
                                    temporario.display()
                                )
                            })?;
                            let decodificacao = ffmpeg::decode_to_pcm_wav(&temporario, &destino);
                            let _ = fs::remove_file(&temporario);
                            decodificacao
                        } else {
                            escrever_arquivo(&destino, wav)
                        }
                    })();
                    registrar(&mut result, &mut progress, &saida, res, &mut on_progress);
                }
            }
        }
    }

    progress.current_file.clear();
    on_progress(progress);
    Ok(result)
}

fn registrar(
    result: &mut BatchResult,
    progress: &mut BatchProgress,
    arquivo: &str,
    res: Result<()>,
    on_progress: &mut impl FnMut(BatchProgress),
) {
    progress.processed += 1;
    match res {
        Ok(()) => {
            result.successes += 1;
            progress.successes += 1;
        }
        Err(erro) => {
            result.failed += 1;
            progress.failed += 1;
            result.errors.push(FileError {
                file: arquivo.to_string(),
                message: format!("{erro:#}"),
            });
        }
    }
    on_progress(progress.clone());
}

/// Lê todos os arquivos e grava um único envelope `.bin` no destino.
/// Devolve o nome final do `.bin` (pode ganhar sufixo de colisão) e a
/// quantidade de arquivos empacotados.
fn pack_bundle(files: &[PathBuf], dest: &Path, bundle_name: &str) -> Result<(String, usize)> {
    let mut entries = Vec::with_capacity(files.len());
    for path in files {
        let name = path
            .file_name()
            .map(|nome| nome.to_string_lossy().to_string())
            .unwrap_or_default();
        let data = ler_arquivo(path)?;
        entries.push((name, data));
    }
    let quantidade = entries.len();
    let pacote = bin_format::pack_bundle(&entries)?;
    let destino = unique_path(dest, bundle_name);
    escrever_arquivo(&destino, &pacote)?;
    let saida = destino
        .file_name()
        .map(|nome| nome.to_string_lossy().to_string())
        .unwrap_or_else(|| bundle_name.to_string());
    Ok((saida, quantidade))
}

fn ler_arquivo(path: &Path) -> Result<Vec<u8>> {
    fs::read(path).with_context(|| format!("não foi possível ler {}", path.display()))
}

fn escrever_arquivo(path: &Path, dados: &[u8]) -> Result<()> {
    fs::write(path, dados).with_context(|| format!("não foi possível escrever {}", path.display()))
}

/// Lista os nomes dos `.bin` do nível superior de `source_dir`, ordenados.
/// Usada pela UI para o seletor de um `.bin` específico.
pub fn list_bin_files(source_dir: &str) -> Vec<String> {
    let dir = source_dir.trim();
    if dir.is_empty() {
        return Vec::new();
    }
    let Ok(files) = list_files(Path::new(dir)) else {
        return Vec::new();
    };
    files
        .into_iter()
        .filter_map(|path| path.file_name().map(|nome| nome.to_string_lossy().to_string()))
        .filter(|nome| nome.to_lowercase().ends_with(".bin"))
        .collect()
}

/// Valida o nome escolhido na UI e devolve o caminho correspondente na origem.
fn selecionar_arquivo(files: &[PathBuf], selecionado: &str) -> Result<PathBuf> {
    let nome_simples = Path::new(selecionado)
        .file_name()
        .and_then(|nome| nome.to_str())
        == Some(selecionado)
        && !selecionado.contains(['/', '\\']);
    if !nome_simples || !selecionado.to_lowercase().ends_with(".bin") {
        bail!("arquivo .bin selecionado inválido: {selecionado}");
    }
    let alvo = selecionado.to_lowercase();
    files
        .iter()
        .find(|path| {
            path.file_name()
                .map(|nome| nome.to_string_lossy().to_lowercase() == alvo)
                .unwrap_or(false)
        })
        .cloned()
        .ok_or_else(|| {
            anyhow!("arquivo .bin selecionado não encontrado na pasta de origem: {selecionado}")
        })
}

/// Lista apenas arquivos do nível superior da pasta, ordenados por nome.
fn list_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .with_context(|| format!("não foi possível ler a pasta {}", dir.display()))?
        .filter_map(|entrada| entrada.ok())
        .map(|entrada| entrada.path())
        .filter(|path| path.is_file())
        .collect();
    files.sort_by_key(|path| {
        path.file_name()
            .map(|nome| nome.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    });
    Ok(files)
}

fn plan_jobs(files: Vec<PathBuf>, mode: Mode, source: &Path) -> Vec<Job> {
    if mode == Mode::Pack {
        // Todos os arquivos do nível superior viram um único `.bin`, nomeado
        // a partir da pasta de origem (ex.: `C:\...\origem` → `origem.bin`).
        if files.is_empty() {
            return Vec::new();
        }
        let base = source
            .file_name()
            .and_then(|nome| nome.to_str())
            .filter(|nome| !nome.is_empty())
            .unwrap_or("arquivos");
        return vec![Job {
            path: source.to_path_buf(),
            name: format!("{base}.bin"),
            kind: JobKind::PackBundle(files),
        }];
    }

    let mut jobs = Vec::new();
    for path in files {
        let name = path
            .file_name()
            .map(|nome| nome.to_string_lossy().to_string())
            .unwrap_or_default();
        if !name.to_lowercase().ends_with(".bin") {
            continue;
        }
        let kind = detectar_tipo(&path);
        jobs.push(Job { path, name, kind });
    }
    jobs
}

fn detectar_tipo(path: &Path) -> JobKind {
    let Ok(bytes) = fs::read(path) else {
        return JobKind::Foreign;
    };
    if bin_format::is_envelope(&bytes) {
        JobKind::Envelope(bin_format::file_count(&bytes).unwrap_or(1))
    } else if let Some(banco) = audio_bank::detect(&bytes) {
        JobKind::Bank(banco.offsets)
    } else {
        JobKind::Foreign
    }
}

/// Evita sobrescrever arquivos existentes: `nome.ext` → `nome (1).ext`.
fn unique_path(dir: &Path, file_name: &str) -> PathBuf {
    let candidato = dir.join(file_name);
    if !candidato.exists() {
        return candidato;
    }
    let path = Path::new(file_name);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("arquivo");
    let ext = path.extension().and_then(|s| s.to_str());
    for n in 1..=9999 {
        let nome = match ext {
            Some(ext) => format!("{stem} ({n}).{ext}"),
            None => format!("{stem} ({n})"),
        };
        let candidato = dir.join(nome);
        if !candidato.exists() {
            return candidato;
        }
    }
    dir.join(file_name)
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let normalizar = |p: &Path| {
        p.to_string_lossy()
            .trim_end_matches(['/', '\\'])
            .to_lowercase()
    };
    if normalizar(a) == normalizar(b) {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn hex_prefix(bytes: &[u8], max: usize) -> String {
    if bytes.is_empty() {
        return "(vazio)".to_string();
    }
    bytes
        .iter()
        .take(max)
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(source: &Path, dest: &Path, mode: Mode) -> BatchRequest {
        BatchRequest {
            source_dir: source.to_string_lossy().to_string(),
            dest_dir: dest.to_string_lossy().to_string(),
            mode,
            decode_pcm: false,
            selected_file: None,
        }
    }

    fn request_com_bin(source: &Path, dest: &Path, selecionado: &str) -> BatchRequest {
        BatchRequest {
            selected_file: Some(selecionado.to_string()),
            ..request(source, dest, Mode::Extract)
        }
    }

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

    fn banco_sintetico() -> Vec<u8> {
        let wav1 = wav_falso(0x11);
        let wav2 = wav_falso(0x22);
        let table_len = 3 * 4;
        let off1 = table_len + 4;
        let off2 = off1 + wav1.len() + 8;
        let total = off2 + wav2.len();
        let mut buf = vec![0u8; total];
        for (i, entrada) in [off2, off1, off2].iter().enumerate() {
            buf[i * 4..i * 4 + 4].copy_from_slice(&(*entrada as u32).to_le_bytes());
        }
        buf[off1..off1 + wav1.len()].copy_from_slice(&wav1);
        buf[off2..off2 + wav2.len()].copy_from_slice(&wav2);
        buf
    }

    #[test]
    fn round_trip_pack_gera_um_bin_e_extract_restaura_tudo() {
        let dir = tempfile::tempdir().unwrap();
        let origem = dir.path().join("origem");
        let pacotes = dir.path().join("pacotes");
        let saida = dir.path().join("saida");
        fs::create_dir_all(origem.join("subpasta")).unwrap();

        let foto: Vec<u8> = (0..=255u8).cycle().take(5000).collect();
        let texto = "linha repetida\n".repeat(500).into_bytes();
        fs::write(origem.join("foto.jpg"), &foto).unwrap();
        fs::write(origem.join("nota.txt"), &texto).unwrap();
        fs::write(origem.join("subpasta").join("ignorado.txt"), b"nao entra").unwrap();

        let r1 = run(&request(&origem, &pacotes, Mode::Pack), |_| {}).unwrap();
        assert_eq!((r1.total, r1.successes, r1.failed), (1, 1, 0));
        assert_eq!(r1.output.as_deref(), Some("origem.bin"));
        assert_eq!(r1.bundled, 2);
        // um único .bin no destino, sem arquivos individuais
        let arquivos: Vec<String> = fs::read_dir(&pacotes)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(arquivos, vec!["origem.bin".to_string()]);
        let pacote = pacotes.join("origem.bin");
        assert!(bin_format::is_envelope(&fs::read(&pacote).unwrap()));
        // conteúdo compressível deve deixar o .bin bem menor que a soma dos originais
        assert!(fs::metadata(&pacote).unwrap().len() < texto.len() as u64);

        // extrair o único .bin restaura todos os arquivos, contando um a um no progresso
        let mut eventos = Vec::new();
        let r2 = run(&request(&pacotes, &saida, Mode::Extract), |p| eventos.push(p)).unwrap();
        assert_eq!((r2.total, r2.successes, r2.failed), (2, 2, 0));
        assert_eq!(r2.output, None);
        assert_eq!(r2.bundled, 0);
        assert_eq!(fs::read(saida.join("foto.jpg")).unwrap(), foto);
        assert_eq!(fs::read(saida.join("nota.txt")).unwrap(), texto);
        assert!(!saida.join("subpasta").exists());
        assert!(!saida.join("ignorado.txt").exists());
        let ultimo = eventos.last().unwrap();
        assert_eq!((ultimo.processed, ultimo.total), (2, 2));
    }

    #[test]
    fn pack_em_pasta_vazia_nao_gera_bin() {
        let dir = tempfile::tempdir().unwrap();
        let origem = dir.path().join("origem");
        let destino = dir.path().join("destino");
        fs::create_dir_all(origem.join("sub")).unwrap();

        let resultado = run(&request(&origem, &destino, Mode::Pack), |_| {}).unwrap();
        assert_eq!((resultado.total, resultado.successes, resultado.failed), (0, 0, 0));
        assert_eq!(resultado.output, None);
        assert_eq!(resultado.bundled, 0);
        assert_eq!(fs::read_dir(&destino).unwrap().count(), 0);
    }

    #[test]
    fn pack_com_colisao_nao_sobrescreve() {
        let dir = tempfile::tempdir().unwrap();
        let origem = dir.path().join("origem");
        let destino = dir.path().join("destino");
        fs::create_dir_all(&origem).unwrap();
        fs::create_dir_all(&destino).unwrap();
        fs::write(destino.join("origem.bin"), b"antigo").unwrap();
        fs::write(origem.join("a.txt"), b"novo").unwrap();

        let resultado = run(&request(&origem, &destino, Mode::Pack), |_| {}).unwrap();
        assert_eq!((resultado.total, resultado.successes, resultado.failed), (1, 1, 0));
        assert_eq!(resultado.output.as_deref(), Some("origem (1).bin"));
        assert_eq!(resultado.bundled, 1);
        assert_eq!(fs::read(destino.join("origem.bin")).unwrap(), b"antigo");
        let restaurado = bin_format::unpack_files(&fs::read(destino.join("origem (1).bin")).unwrap()).unwrap();
        assert_eq!((restaurado[0].name.as_str(), restaurado[0].data.as_slice()), ("a.txt", b"novo".as_slice()));
    }

    #[test]
    fn pack_inclui_arquivos_grandes_e_pequenos() {
        let dir = tempfile::tempdir().unwrap();
        let origem = dir.path().join("lote");
        let destino = dir.path().join("destino");
        fs::create_dir_all(&origem).unwrap();
        fs::write(origem.join("vazio.txt"), b"").unwrap();
        let aleatorio: Vec<u8> = (0..=255u8).cycle().take(3000).collect();
        fs::write(origem.join("audio.mp3"), &aleatorio).unwrap();
        fs::write(origem.join("acentuação ç.txt"), "ação".as_bytes()).unwrap();

        let resultado = run(&request(&origem, &destino, Mode::Pack), |_| {}).unwrap();
        assert_eq!(resultado.bundled, 3);
        let pacote = fs::read(destino.join("lote.bin")).unwrap();
        let arquivos = bin_format::unpack_files(&pacote).unwrap();
        assert_eq!(arquivos.len(), 3);
        assert_eq!(arquivos[0].name, "acentuação ç.txt");
        assert_eq!(arquivos[0].data, "ação".as_bytes());
        assert_eq!(arquivos[1].name, "audio.mp3");
        assert_eq!(arquivos[1].data, aleatorio);
        assert_eq!(arquivos[2].name, "vazio.txt");
        assert!(arquivos[2].data.is_empty());
    }

    #[test]
    fn envelope_de_lote_corrompido_conta_uma_falha() {
        let dir = tempfile::tempdir().unwrap();
        let origem = dir.path().join("origem");
        let destino = dir.path().join("destino");
        let pacotes = dir.path().join("pacotes");
        fs::create_dir_all(&origem).unwrap();
        fs::write(origem.join("a.txt"), "conteudo A".repeat(100)).unwrap();
        fs::write(origem.join("b.txt"), "conteudo B".repeat(100)).unwrap();
        fs::write(origem.join("c.txt"), "conteudo C".repeat(100)).unwrap();

        let r = run(&request(&origem, &pacotes, Mode::Pack), |_| {}).unwrap();
        assert_eq!(r.bundled, 3);
        let mut bytes = fs::read(pacotes.join("origem.bin")).unwrap();
        let pos = bytes.len() / 2;
        bytes[pos] ^= 0xFF;
        fs::write(origem.join("corrompido.bin"), &bytes).unwrap();
        // o lote válido também vai para a origem, para ser extraído no mesmo lote
        fs::copy(pacotes.join("origem.bin"), origem.join("origem.bin")).unwrap();

        let resultado = run(&request(&origem, &destino, Mode::Extract), |_| {}).unwrap();
        // 2 arquivos .bin na origem: o corrompido (1 falha) e o válido (3 sucessos)
        assert_eq!((resultado.total, resultado.successes, resultado.failed), (4, 3, 1), "{:?}", resultado.errors);
        assert_eq!(resultado.errors.len(), 1);
        assert_eq!(resultado.errors[0].file, "corrompido.bin");
        assert_eq!(fs::read(destino.join("a.txt")).unwrap(), "conteudo A".repeat(100).as_bytes());
    }

    #[test]
    fn extrai_banco_riff_wav_e_deduplica() {
        let dir = tempfile::tempdir().unwrap();
        let origem = dir.path().join("origem");
        let destino = dir.path().join("destino");
        fs::create_dir_all(&origem).unwrap();
        fs::write(origem.join("VOICEALL.BIN"), banco_sintetico()).unwrap();
        fs::write(origem.join("ignorar.txt"), b"nao e bin").unwrap();

        let mut eventos = Vec::new();
        let resultado = run(&request(&origem, &destino, Mode::Extract), |p| {
            eventos.push(p);
        })
        .unwrap();

        assert_eq!((resultado.total, resultado.successes, resultado.failed), (2, 2, 0));
        let w1 = fs::read(destino.join("VOICEALL_001.wav")).unwrap();
        let w2 = fs::read(destino.join("VOICEALL_002.wav")).unwrap();
        assert!(w1.starts_with(b"RIFF"));
        assert_eq!(*w1.last().unwrap(), 0x11);
        assert_eq!(*w2.last().unwrap(), 0x22);
        assert!(!destino.join("VOICEALL_003.wav").exists());
        // progresso é monotônico e termina em 2/2
        let ultimo = eventos.last().unwrap();
        assert_eq!((ultimo.processed, ultimo.total), (2, 2));
        assert!(eventos.windows(2).all(|w| w[0].processed <= w[1].processed));
    }

    #[test]
    fn extrai_bin_de_terceiros_por_assinatura() {
        let dir = tempfile::tempdir().unwrap();
        let origem = dir.path().join("origem");
        let destino = dir.path().join("destino");
        fs::create_dir_all(&origem).unwrap();

        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        png.extend_from_slice(&[0u8; 32]);
        fs::write(origem.join("imagem.bin"), &png).unwrap();
        let mut mp3 = vec![0xFF, 0xFB, 0x90, 0x00];
        mp3.extend_from_slice(&[0x11u8; 100]);
        fs::write(origem.join("som.bin"), &mp3).unwrap();
        // zlib de um wav
        let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        use std::io::Write;
        enc.write_all(&wav_falso(0x33)).unwrap();
        fs::write(origem.join("embrulhado.bin"), enc.finish().unwrap()).unwrap();

        let resultado = run(&request(&origem, &destino, Mode::Extract), |_| {}).unwrap();
        assert_eq!((resultado.total, resultado.successes, resultado.failed), (3, 3, 0));
        assert_eq!(fs::read(destino.join("imagem.png")).unwrap(), png);
        assert_eq!(fs::read(destino.join("som.mp3")).unwrap(), mp3);
        assert_eq!(fs::read(destino.join("embrulhado.wav")).unwrap(), wav_falso(0x33));
    }

    #[test]
    fn arquivo_estranho_gera_erro_sem_interromper_lote() {
        let dir = tempfile::tempdir().unwrap();
        let origem = dir.path().join("origem");
        let destino = dir.path().join("destino");
        fs::create_dir_all(&origem).unwrap();

        fs::write(origem.join("a_bom.bin"), bin_format::pack("ok.txt", b"dados").unwrap()).unwrap();
        fs::write(origem.join("b_ruim.bin"), b"texto desconhecido sem assinatura").unwrap();
        fs::write(origem.join("c_bom.bin"), bin_format::pack("ok2.txt", b"dados2").unwrap()).unwrap();

        let resultado = run(&request(&origem, &destino, Mode::Extract), |_| {}).unwrap();
        assert_eq!((resultado.total, resultado.successes, resultado.failed), (3, 2, 1));
        assert_eq!(resultado.errors.len(), 1);
        assert_eq!(resultado.errors[0].file, "b_ruim.bin");
        assert!(resultado.errors[0].message.contains("hex"), "{:?}", resultado.errors);
        assert_eq!(fs::read(destino.join("ok.txt")).unwrap(), b"dados");
        assert_eq!(fs::read(destino.join("ok2.txt")).unwrap(), b"dados2");
    }

    #[test]
    fn colisao_de_nome_nao_sobrescreve() {
        let dir = tempfile::tempdir().unwrap();
        let origem = dir.path().join("origem");
        let destino = dir.path().join("destino");
        fs::create_dir_all(&origem).unwrap();
        fs::create_dir_all(&destino).unwrap();
        fs::write(destino.join("a.txt"), b"antigo").unwrap();
        fs::write(origem.join("a.bin"), bin_format::pack("a.txt", b"novo").unwrap()).unwrap();

        let resultado = run(&request(&origem, &destino, Mode::Extract), |_| {}).unwrap();
        assert_eq!(resultado.failed, 0);
        assert_eq!(fs::read(destino.join("a.txt")).unwrap(), b"antigo");
        assert_eq!(fs::read(destino.join("a (1).txt")).unwrap(), b"novo");
    }

    #[test]
    fn extract_ignora_nao_bin_e_subpastas() {
        let dir = tempfile::tempdir().unwrap();
        let origem = dir.path().join("origem");
        let destino = dir.path().join("destino");
        fs::create_dir_all(origem.join("sub")).unwrap();
        fs::write(origem.join("nota.txt"), b"texto").unwrap();
        fs::write(origem.join("sub").join("x.bin"), b"qualquer").unwrap();

        let resultado = run(&request(&origem, &destino, Mode::Extract), |_| {}).unwrap();
        assert_eq!((resultado.total, resultado.successes, resultado.failed), (0, 0, 0));
        assert_eq!(fs::read_dir(&destino).unwrap().count(), 0);
    }

    #[test]
    fn list_bin_files_lista_somente_bin_do_nivel_superior() {
        let dir = tempfile::tempdir().unwrap();
        let origem = dir.path().join("origem");
        fs::create_dir_all(origem.join("sub")).unwrap();
        fs::write(origem.join("b.BIN"), b"x").unwrap();
        fs::write(origem.join("a.bin"), b"x").unwrap();
        fs::write(origem.join("nota.txt"), b"x").unwrap();
        fs::write(origem.join("sub").join("c.bin"), b"x").unwrap();

        let lista = list_bin_files(&origem.to_string_lossy());
        assert_eq!(lista, vec!["a.bin".to_string(), "b.BIN".to_string()]);
        assert!(list_bin_files("").is_empty());
        assert!(list_bin_files(&dir.path().join("nao_existe").to_string_lossy()).is_empty());
    }

    #[test]
    fn extrai_somente_o_bin_selecionado() {
        let dir = tempfile::tempdir().unwrap();
        let origem = dir.path().join("origem");
        let destino = dir.path().join("destino");
        fs::create_dir_all(&origem).unwrap();
        fs::write(
            origem.join("a_um.bin"),
            bin_format::pack("um.txt", b"conteudo um").unwrap(),
        )
        .unwrap();
        fs::write(
            origem.join("b_dois.bin"),
            bin_format::pack("dois.txt", b"conteudo dois").unwrap(),
        )
        .unwrap();
        fs::write(
            origem.join("c_tres.bin"),
            bin_format::pack("tres.txt", b"conteudo tres").unwrap(),
        )
        .unwrap();

        let resultado = run(&request_com_bin(&origem, &destino, "b_dois.bin"), |_| {}).unwrap();
        assert_eq!((resultado.total, resultado.successes, resultado.failed), (1, 1, 0));
        assert_eq!(fs::read(destino.join("dois.txt")).unwrap(), b"conteudo dois");
        assert!(!destino.join("um.txt").exists());
        assert!(!destino.join("tres.txt").exists());

        // comparação de nome sem diferenciar maiúsculas/minúsculas
        let outro = dir.path().join("outro");
        let r2 = run(&request_com_bin(&origem, &outro, "B_DOIS.BIN"), |_| {}).unwrap();
        assert_eq!((r2.total, r2.successes, r2.failed), (1, 1, 0));
        assert_eq!(fs::read(outro.join("dois.txt")).unwrap(), b"conteudo dois");
    }

    #[test]
    fn bin_selecionado_tambem_pode_ser_lote_ou_banco() {
        let dir = tempfile::tempdir().unwrap();
        let origem = dir.path().join("origem");
        let destino = dir.path().join("destino");
        fs::create_dir_all(&origem).unwrap();
        let pacote = bin_format::pack_bundle(&[
            ("x.txt".to_string(), b"x".to_vec()),
            ("y.txt".to_string(), b"y".to_vec()),
        ])
        .unwrap();
        fs::write(origem.join("lote.bin"), pacote).unwrap();
        fs::write(origem.join("banco.bin"), banco_sintetico()).unwrap();

        let resultado = run(&request_com_bin(&origem, &destino, "lote.bin"), |_| {}).unwrap();
        assert_eq!((resultado.total, resultado.successes, resultado.failed), (2, 2, 0));
        assert!(destino.join("x.txt").exists() && destino.join("y.txt").exists());
        assert!(!destino.join("banco_001.wav").exists());
    }

    #[test]
    fn bin_selecionado_invalido_ou_inexistente_gera_erro() {
        let dir = tempfile::tempdir().unwrap();
        let origem = dir.path().join("origem");
        let destino = dir.path().join("destino");
        fs::create_dir_all(&origem).unwrap();
        fs::create_dir_all(origem.join("sub")).unwrap();
        fs::write(origem.join("a.bin"), bin_format::pack("a.txt", b"a").unwrap()).unwrap();
        fs::write(origem.join("sub").join("oculto.bin"), bin_format::pack("o.txt", b"o").unwrap()).unwrap();
        fs::write(origem.join("nota.txt"), b"texto").unwrap();

        let inexistente = run(&request_com_bin(&origem, &destino, "nao_existe.bin"), |_| {})
            .unwrap_err()
            .to_string();
        assert!(inexistente.contains("não encontrado"), "erro: {inexistente}");

        for invalido in ["../fora.bin", "sub/oculto.bin", "sub\\oculto.bin", "nota.txt", "C:\\a.bin"] {
            let erro = run(&request_com_bin(&origem, &destino, invalido), |_| {})
                .unwrap_err()
                .to_string();
            assert!(erro.contains("inválido"), "entrada {invalido}: {erro}");
        }
        assert_eq!(fs::read_dir(&destino).unwrap().count(), 0);
    }

    #[test]
    fn valida_pastas_iguais_e_origem_inexistente() {
        let dir = tempfile::tempdir().unwrap();
        let origem = dir.path().join("origem");
        fs::create_dir_all(&origem).unwrap();
        assert!(run(&request(&origem, &origem, Mode::Pack), |_| {}).is_err());
        let inexistente = dir.path().join("nao_existe");
        assert!(run(&request(&inexistente, &dir.path().join("dest"), Mode::Pack), |_| {}).is_err());
        let vazio = BatchRequest {
            source_dir: " ".into(),
            dest_dir: origem.to_string_lossy().to_string(),
            mode: Mode::Pack,
            decode_pcm: false,
            selected_file: None,
        };
        assert!(run(&vazio, |_| {}).is_err());
    }

    #[test]
    fn banco_real_quando_disponivel() {
        let Ok(caminho) = std::env::var("EXTRABIN_SAMPLE") else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let origem = dir.path().join("origem");
        let destino = dir.path().join("destino");
        fs::create_dir_all(&origem).unwrap();
        fs::copy(&caminho, origem.join("VOICEALL.BIN")).unwrap();

        let usar_ffmpeg = std::env::var("EXTRABIN_SAMPLE_FFMPEG").is_ok() && ffmpeg::is_available();
        let req = BatchRequest {
            source_dir: origem.to_string_lossy().to_string(),
            dest_dir: destino.to_string_lossy().to_string(),
            mode: Mode::Extract,
            decode_pcm: usar_ffmpeg,
            selected_file: None,
        };
        let resultado = run(&req, |_| {}).unwrap();
        assert_eq!((resultado.total, resultado.successes, resultado.failed), (259, 259, 0), "{:?}", resultado.errors);
        let primeiro = fs::read(destino.join("VOICEALL_001.wav")).unwrap();
        assert!(primeiro.starts_with(b"RIFF"));
        let fmt_tag = u16::from_le_bytes([primeiro[20], primeiro[21]]);
        if usar_ffmpeg {
            assert_eq!(fmt_tag, 1, "esperado WAV PCM (formato 1) após decodificar");
        } else {
            assert_eq!(fmt_tag, 0xFFFE, "esperado WAVE_FORMAT_EXTENSIBLE (ATRAC3+)");
        }
        println!(
            "amostra real: {} arquivos extraídos em {} (ffmpeg: {})",
            resultado.successes,
            destino.display(),
            usar_ffmpeg
        );
    }
}
